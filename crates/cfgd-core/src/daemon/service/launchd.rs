use super::super::*;
use crate::PathDisplayExt;
use crate::output::Role;

/// Generate launchd plist content for the daemon service.
///
/// `dirs` carries the process-level `--state-dir` / `--runtime-dir` — see
/// [`super::generate_systemd_unit`] for why dropping them silently splits the
/// daemon's state from the CLI's.
// absolute-path-ok: the plist is a file launchd parses, and every path in
// it is an argv token or a log destination this host resolves — a `~/`
// spelling there is a path nothing opens.
#[cfg(unix)]
pub(crate) fn generate_launchd_plist(
    binary: &Path,
    config_path: &Path,
    profile: Option<&str>,
    home: &Path,
    scope: crate::Scope,
    dirs: &DaemonDirOverrides,
) -> String {
    // Every value interpolated into the plist is XML-escaped: a path or
    // profile name carrying `&` or `<` otherwise produces a plist launchd
    // refuses to parse, and the service silently never loads.
    //
    // native-ok: every path below renders as an argv token this host's own
    // binary receives back from launchd, so it carries this host's own
    // separators.
    let mut args = vec![
        format!(
            "<string>{}</string>",
            crate::xml_escape(&binary.display().to_string()) // native-ok: argv token for this host
        ),
        "<string>--config</string>".to_string(),
        format!(
            "<string>{}</string>",
            crate::xml_escape(&config_path.display().to_string()) // native-ok: argv token for this host
        ),
    ];
    if let Some(p) = profile {
        args.push("<string>--profile</string>".to_string());
        args.push(format!("<string>{}</string>", crate::xml_escape(p)));
    }
    if scope == crate::Scope::System {
        args.push("<string>--scope</string>".to_string());
        args.push("<string>system</string>".to_string());
    }
    for (flag, dir) in super::service_dir_flags(dirs) {
        args.push(format!("<string>{}</string>", flag));
        args.push(format!(
            "<string>{}</string>",
            crate::xml_escape(&dir.display().to_string()) // native-ok: argv token for this host
        ));
    }
    args.push("<string>--quiet</string>".to_string());
    args.push("<string>daemon</string>".to_string());

    let args_xml = args.join("\n            ");
    let label = LAUNCHD_LABEL;

    let (stdout_path, stderr_path) = if scope == crate::Scope::System {
        (
            "/var/log/cfgd.log".to_string(),
            "/var/log/cfgd.err".to_string(),
        )
    } else {
        let home_display = home.display();
        (
            format!("{home_display}/Library/Logs/cfgd.log"),
            format!("{home_display}/Library/Logs/cfgd.err"),
        )
    };

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{label}</string>
    <key>ProgramArguments</key>
    <array>
            {args_xml}
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>StandardOutPath</key>
    <string>{stdout_path}</string>
    <key>StandardErrorPath</key>
    <string>{stderr_path}</string>
</dict>
</plist>"#
    )
}

/// The directory the service's plist lives in: `/Library/LaunchDaemons` for
/// the system scope, `~/Library/LaunchAgents` for the user scope.
#[cfg(unix)]
fn launchd_plist_dir(scope: crate::Scope) -> Result<std::path::PathBuf> {
    Ok(match scope {
        crate::Scope::System => std::path::PathBuf::from(LAUNCHD_DAEMONS_DIR),
        crate::Scope::User => crate::home_dir()?.join(LAUNCHD_AGENTS_DIR),
    })
}

/// The service's plist path under [`launchd_plist_dir`].
#[cfg(unix)]
pub(crate) fn launchd_plist_path(scope: crate::Scope) -> Result<std::path::PathBuf> {
    Ok(launchd_plist_dir(scope)?.join(format!("{LAUNCHD_LABEL}.plist")))
}

#[cfg(unix)]
pub(crate) fn install_launchd_service(
    binary: &Path,
    config_path: &Path,
    profile: Option<&str>,
    scope: crate::Scope,
    dirs: &DaemonDirOverrides,
) -> Result<()> {
    // The system plist names no per-user path, so a system install reads no
    // home and needs none set.
    let home = match scope {
        crate::Scope::System => std::path::PathBuf::new(),
        crate::Scope::User => crate::home_dir()?,
    };
    let plist_path = launchd_plist_path(scope)?;
    let plist_dir = launchd_plist_dir(scope)?;
    super::refuse_real_system_service_dir(&plist_dir);

    std::fs::create_dir_all(&plist_dir).map_err(|e| DaemonError::ServiceInstallFailed {
        message: format!("create LaunchAgents/LaunchDaemons dir: {}", e),
    })?;

    let config_abs =
        std::fs::canonicalize(config_path).unwrap_or_else(|_| config_path.to_path_buf());

    let plist = generate_launchd_plist(binary, &config_abs, profile, &home, scope, dirs);

    crate::atomic_write_str(&plist_path, &plist).map_err(|e| {
        DaemonError::ServiceInstallFailed {
            message: format!("write plist: {}", e),
        }
    })?;

    tracing::info!(
        "daemon: installed launchd service at {}",
        plist_path.posix()
    );
    Ok(())
}

/// Build the `launchctl bootstrap` argv that loads the service. Split out so
/// the command construction is testable without invoking `launchctl`.
///
/// User scope targets `gui/<uid>`; system scope targets `system`.
#[cfg(unix)]
pub(crate) fn launchd_bootstrap_argv(
    uid: u32,
    plist_path: &Path,
    scope: crate::Scope,
) -> Vec<String> {
    vec![
        "bootstrap".to_string(),
        launchd_domain(uid, scope),
        plist_path.display().to_string(), // absolute-path-ok: launchctl argv, which takes the absolute path
    ]
}

/// Build the `launchctl enable` argv that marks the service enabled so it
/// survives a later bootout/bootstrap cycle.
///
/// User scope targets `gui/<uid>/...`; system scope targets `system/...`.
#[cfg(unix)]
pub(crate) fn launchd_enable_argv(uid: u32, scope: crate::Scope) -> Vec<String> {
    vec!["enable".to_string(), launchd_service_target(uid, scope)]
}

/// Bootstrap and enable the just-installed launchd service into the appropriate
/// domain so the daemon runs immediately rather than only after the next
/// login/boot. Best-effort: a headless session (no `gui/<uid>` domain, e.g.
/// over plain SSH) cannot host a LaunchAgent, so the failure is surfaced as a
/// warning plus an actionable hint rather than aborting the calling init flow.
///
/// On a reinstall launchd still has the earlier job loaded
/// (`launchctl print <service-target>` exits 0), and a bootstrap of a loaded
/// job fails with exit 5 while launchd keeps the definition it loaded. The
/// job is booted out by its service target first ([`boot_out_for_reload`]),
/// so the bootstrap loads the plist just written; a bootout that fails for
/// any reason but the job being gone is a Warn line, and the bootstrap still
/// runs. launchd tears a booted-out job down after `bootout` returns, and a
/// bootstrap issued before it finishes fails with 5 or 37, so after a
/// successful bootout the start waits, up to
/// [`super::SERVICE_TRANSITION_TIMEOUT`], for `print` to answer
/// [`LAUNCHCTL_PRINT_NOT_FOUND`]; a wait that runs out is a Warn line and the
/// bootstrap is still attempted.
///
/// A bootstrap that fails is followed by one more `launchctl print`, and
/// the outcome is decided from it:
///
/// - The job loaded while the earlier job was not seen to unload (its
///   bootout failed, or the wait ran out): launchd runs the previous
///   definition, which sets [`super::StartedService::running_previous`] and
///   names the bootout by service target followed by `cfgd daemon install`.
/// - The job loaded otherwise: launchd may already have it loaded, and the
///   line names the same bootout and install.
/// - The job not loaded, and `launchctl print-disabled <domain>` listing it
///   `=> disabled`: a refusal, since the bootstrap at the next login fails the
///   same way. The line names `launchctl enable <service-target>` and then
///   `cfgd daemon install`, and [`super::StartedService::refused`] is set.
/// - The job's state unknown while the earlier job may still run: the line
///   says launchd may still have it loaded and names the bootout and install.
/// - The earlier job unloaded and the new one not loaded (or unknown): the
///   daemon was installed but not started.
/// - A job whose state was unknown before the bootstrap and still is, with a
///   bootstrap failing with 5: launchd may already have it loaded.
/// - Anything else keeps the GUI-session hint, the case it explains.
///
/// A `print-disabled` that cannot be read leaves the job not refused.
///
/// `started` is true when the agent was bootstrapped, false when it was
/// installed but could not be started now (the caller reports the real state
/// instead of over-claiming `started`).
#[cfg(unix)]
pub(crate) fn start_launchd_service(scope: crate::Scope) -> Result<super::StartedService> {
    start_launchd_service_within(scope, super::SERVICE_TRANSITION_TIMEOUT)
}

/// [`start_launchd_service`], waiting at most `unload_timeout` for a
/// booted-out job to unload.
#[cfg(unix)]
fn start_launchd_service_within(
    scope: crate::Scope,
    unload_timeout: std::time::Duration,
) -> Result<super::StartedService> {
    let not_started = |notes| {
        Ok(super::StartedService {
            started: false,
            refused: false,
            running_previous: false,
            notes,
        })
    };
    if super::manager_withheld_under_test(crate::LAUNCHCTL_BIN_ENV) {
        return not_started(Vec::new());
    }
    if !crate::launchctl_available() {
        return not_started(vec![
            // name-row-ok: the init system's own tool name, which is lowercase
            super::ServiceNote::new(Role::Warn, "launchctl not found")
                .detail(super::INSTALLED_NOT_STARTED)
                .hint(
                    crate::output::HintCommands::new(
                        "Start it later from a GUI login session with:",
                        ["cfgd daemon install"],
                    )
                    .ungated(),
                ),
        ]);
    }

    let plist_path = launchd_plist_path(scope)?;
    let uid = nix::unistd::getuid().as_raw();

    let mut notes = Vec::new();
    let job = launchd_job_state(uid, scope);
    // Whether the job loaded before this start is known to be gone: true for
    // one that was never loaded, and for one the bootout unloaded in time.
    let mut earlier_unloaded = job != JobState::Loaded;
    if job == JobState::Loaded {
        match boot_out_for_reload(uid, scope) {
            BootOut::Unloading => {
                earlier_unloaded = super::wait_for_transition(unload_timeout, || {
                    launchd_job_state(uid, scope) == JobState::NotLoaded
                });
                if !earlier_unloaded {
                    notes.push(
                        super::ServiceNote::new(
                            Role::Warn,
                            format!(
                                // name-row-ok: the init system's own tool name, which is lowercase
                                "launchd had not unloaded the earlier job within {}s",
                                unload_timeout.as_secs()
                            ),
                        )
                        .detail("the bootstrap was attempted anyway"),
                    );
                }
            }
            BootOut::Gone => earlier_unloaded = true,
            BootOut::Failed(note) => notes.push(note),
        }
    }

    let bootstrap = launchd_bootstrap_argv(uid, &plist_path, scope);
    let mut cmd = crate::launchctl_job_cmd();
    cmd.args(&bootstrap);
    if let Some((code, failure)) = launchctl_failure_status("bootstrap", &mut cmd) {
        // Whether the job loaded before this start may still be loaded: it
        // was, and no bootout was seen to unload it.
        let previous_may_run = job == JobState::Loaded && !earlier_unloaded;
        let failed = || super::ServiceNote::new(Role::Warn, failure.clone());
        let (note, running_previous, refused) = match launchd_job_state(uid, scope) {
            JobState::Loaded if previous_may_run => (
                super::launchd_running_previous_note(failure.clone(), scope),
                true,
                false,
            ),
            JobState::Loaded => (
                with_unload_then_install_hint(
                    failed().detail("launchd may already have the job loaded"),
                    scope,
                ),
                false,
                false,
            ),
            // A job marked disabled is refused at every bootstrap, the one at
            // the next login included, until it is enabled again.
            JobState::NotLoaded if launchd_job_disabled(uid, scope) == Some(true) => (
                super::launchd_disabled_note(failure.clone(), scope),
                false,
                true,
            ),
            JobState::Unknown if previous_may_run => (
                with_unload_then_install_hint(
                    failed().detail("launchd may still have the earlier job loaded"),
                    scope,
                ),
                false,
                false,
            ),
            JobState::NotLoaded | JobState::Unknown if job == JobState::Loaded => {
                (failed().detail(super::INSTALLED_NOT_STARTED), false, false)
            }
            JobState::Unknown
                if job == JobState::Unknown && code == Some(LAUNCHCTL_EXIT_ALREADY_LOADED) =>
            {
                (
                    with_unload_then_install_hint(
                        failed().detail("launchd may already have the job loaded"),
                        scope,
                    ),
                    false,
                    false,
                )
            }
            JobState::NotLoaded | JobState::Unknown => (
                failed().hint(
                    crate::output::HintCommands::new(
                        "Run from a GUI login session, or start later with:",
                        ["cfgd daemon install"],
                    )
                    .ungated(),
                ),
                false,
                false,
            ),
        };
        notes.push(note);
        return Ok(super::StartedService {
            started: false,
            refused,
            running_previous,
            notes,
        });
    }

    notes.push(super::ServiceNote::new(Role::Ok, "Daemon service started"));
    let enable = launchd_enable_argv(uid, scope);
    let mut cmd = crate::launchctl_job_cmd();
    cmd.args(&enable);
    if let Some(failure) = launchctl_failure("enable", &mut cmd) {
        // The bootstrap already loaded the job and `RunAtLoad` started it; the
        // enable only keeps a later bootstrap from refusing it as disabled.
        notes.push(
            super::ServiceNote::new(Role::Warn, failure).hint(
                crate::output::HintCommands::new(
                    "Mark it enabled so a later bootstrap loads it:",
                    [format!("launchctl enable {}", shown_service_target(scope))],
                )
                .ungated(),
            ),
        );
    }

    Ok(super::StartedService {
        started: true,
        refused: false,
        running_previous: false,
        notes,
    })
}

/// Build the `launchctl print` argv that asks launchd whether it has the job
/// loaded, by its service target.
#[cfg(unix)]
pub(crate) fn launchd_print_argv(uid: u32, scope: crate::Scope) -> Vec<String> {
    vec!["print".to_string(), launchd_service_target(uid, scope)]
}

/// The exit status `launchctl print <service-target>` gives for a service
/// launchd has not loaded ("Could not find service").
#[cfg(unix)]
const LAUNCHCTL_PRINT_NOT_FOUND: i32 = 113;

/// The exit status `launchctl bootstrap` gives for a job launchd already has
/// loaded ("Input/output error").
#[cfg(unix)]
const LAUNCHCTL_EXIT_ALREADY_LOADED: i32 = 5;

/// What `launchctl print <service-target>` says about the job.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JobState {
    /// Exit 0.
    Loaded,
    /// [`LAUNCHCTL_PRINT_NOT_FOUND`].
    NotLoaded,
    /// Any other exit, or a `launchctl` that could not be run.
    Unknown,
}

/// Ask launchd whether it has the job loaded.
#[cfg(unix)]
fn launchd_job_state(uid: u32, scope: crate::Scope) -> JobState {
    let mut cmd = crate::launchctl_job_cmd();
    cmd.args(launchd_print_argv(uid, scope));
    match crate::command_output_with_timeout(&mut cmd, crate::COMMAND_TIMEOUT) {
        Ok(output) if output.status.success() => JobState::Loaded,
        Ok(output) if output.status.code() == Some(LAUNCHCTL_PRINT_NOT_FOUND) => {
            JobState::NotLoaded
        }
        Ok(output) => {
            tracing::debug!(
                "daemon: launchctl print failed: {}",
                crate::stderr_lossy_trimmed(&output)
            );
            JobState::Unknown
        }
        Err(e) => {
            tracing::debug!("daemon: launchctl print failed: {e}");
            JobState::Unknown
        }
    }
}

/// The launchd domain the job loads into: `gui/<uid>` for the user scope,
/// `system` for the system scope.
#[cfg(unix)]
fn launchd_domain(uid: u32, scope: crate::Scope) -> String {
    if scope == crate::Scope::System {
        "system".to_string()
    } else {
        format!("gui/{uid}")
    }
}

/// Build the `launchctl print-disabled` argv that lists the domain's
/// enabled and disabled overrides.
#[cfg(unix)]
pub(crate) fn launchd_print_disabled_argv(uid: u32, scope: crate::Scope) -> Vec<String> {
    vec!["print-disabled".to_string(), launchd_domain(uid, scope)]
}

/// Whether launchd has the job marked disabled: `Some(true)` when
/// `launchctl print-disabled <domain>` lists `"com.cfgd.daemon" => disabled`
/// (`=> true` before macOS 13),
/// `Some(false)` when it lists the job enabled or not at all (a job with no
/// override), and `None` when the answer could not be read.
#[cfg(unix)]
fn launchd_job_disabled(uid: u32, scope: crate::Scope) -> Option<bool> {
    let mut cmd = crate::launchctl_job_cmd();
    cmd.args(launchd_print_disabled_argv(uid, scope));
    match crate::command_output_with_timeout(&mut cmd, crate::COMMAND_TIMEOUT) {
        Ok(output) if output.status.success() => Some(print_disabled_lists_disabled(
            &String::from_utf8_lossy(&output.stdout),
        )),
        Ok(output) => {
            tracing::debug!(
                "daemon: launchctl print-disabled failed: {}",
                crate::stderr_lossy_trimmed(&output)
            );
            None
        }
        Err(e) => {
            tracing::debug!("daemon: launchctl print-disabled failed: {e}");
            None
        }
    }
}

/// Whether what `launchctl print-disabled` printed lists the job disabled,
/// one `"<label>" => <value>` line per override, matched on the exact quoted
/// label. macOS 13 and later print `disabled` or `enabled`; earlier releases
/// print `true` (disabled) or `false` (enabled).
#[cfg(unix)]
fn print_disabled_lists_disabled(stdout: &str) -> bool {
    let label = format!("\"{LAUNCHD_LABEL}\"");
    stdout.lines().any(|line| {
        line.trim()
            .strip_prefix(&label)
            .and_then(|rest| rest.trim_start().strip_prefix("=>"))
            .is_some_and(|value| matches!(value.trim(), "disabled" | "true"))
    })
}

/// What a bootout ahead of a reinstall did.
#[cfg(unix)]
enum BootOut {
    /// It succeeded; launchd unloads the job after it returns.
    Unloading,
    /// launchd answered that it has no such job loaded.
    Gone,
    /// It failed for another reason, said by the Warn line.
    Failed(super::ServiceNote),
}

/// Boot the loaded job out by its service target ahead of a bootstrap, so
/// the bootstrap loads the plist just written. A bootout answering that the
/// job is not loaded ([`LAUNCHCTL_EXIT_NOT_LOADED`]) went away in between and
/// says nothing; any other failure carries the Warn line, and the bootstrap
/// is still attempted.
#[cfg(unix)]
fn boot_out_for_reload(uid: u32, scope: crate::Scope) -> BootOut {
    let mut cmd = crate::launchctl_job_cmd();
    cmd.args(launchd_bootout_target_argv(uid, scope));
    let why = match crate::command_output_with_timeout(&mut cmd, crate::COMMAND_TIMEOUT) {
        Ok(output) if output.status.success() => return BootOut::Unloading,
        Ok(output) => {
            let why = crate::stderr_lossy_trimmed(&output);
            if bootout_found_nothing(&output, &why) {
                return BootOut::Gone;
            }
            why
        }
        Err(e) => e.to_string(),
    };
    BootOut::Failed(super::ServiceNote::new(
        Role::Warn,
        // name-row-ok: the init system's own tool name, which is lowercase
        format!(
            "launchctl bootout failed: {}",
            crate::output::collapse_to_subject_line(&why)
        ),
    ))
}

/// Whether a failed `launchctl bootout <service-target>` answered that
/// launchd has no such job loaded: exit [`LAUNCHCTL_EXIT_NOT_LOADED`] with
/// `Boot-out failed: 3: No such process`. Only the service-target form
/// answers so; a bootout by path of a job launchd has not loaded fails with
/// exit 5, which is also how it fails for other reasons, so that form is
/// never read through this.
#[cfg(unix)]
fn bootout_found_nothing(output: &std::process::Output, why: &str) -> bool {
    output.status.code() == Some(LAUNCHCTL_EXIT_NOT_LOADED) || why.contains("No such process")
}

/// The launchd service target the job runs under: `gui/<uid>/com.cfgd.daemon`
/// for the user scope, `system/com.cfgd.daemon` for the system scope.
#[cfg(unix)]
pub(crate) fn launchd_service_target(uid: u32, scope: crate::Scope) -> String {
    if scope == crate::Scope::System {
        format!("system/{LAUNCHD_LABEL}")
    } else {
        format!("gui/{uid}/{LAUNCHD_LABEL}")
    }
}

/// The service target as a command a reader can paste on any machine: the
/// user scope's uid is spelled `$(id -u)`.
#[cfg(unix)]
pub(crate) fn shown_service_target(scope: crate::Scope) -> String {
    if scope == crate::Scope::System {
        format!("system/{LAUNCHD_LABEL}")
    } else {
        format!("gui/$(id -u)/{LAUNCHD_LABEL}")
    }
}

/// `note` with the hint for a job launchd may still hold loaded: boot it out
/// by its service target, which unloads a loaded job, then install again.
#[cfg(unix)]
pub(crate) fn with_unload_then_install_hint(
    note: super::ServiceNote,
    scope: crate::Scope,
) -> super::ServiceNote {
    note.hint(
        crate::output::HintCommands::new(
            "Unload it, then install again:",
            [
                format!("launchctl bootout {}", shown_service_target(scope)),
                "cfgd daemon install".to_string(),
            ],
        )
        .ungated(),
    )
}

/// Run one `launchctl` subcommand, answering the line that reports its
/// failure, or `None` when it succeeded.
#[cfg(unix)]
fn launchctl_failure(verb: &str, cmd: &mut std::process::Command) -> Option<String> {
    launchctl_failure_status(verb, cmd).map(|(_, line)| line)
}

/// [`launchctl_failure`], with the exit status of a `launchctl` that ran and
/// failed (`None` for one that could not be run).
#[cfg(unix)]
fn launchctl_failure_status(
    verb: &str,
    cmd: &mut std::process::Command,
) -> Option<(Option<i32>, String)> {
    let (code, why) = match crate::command_output_with_timeout(cmd, crate::COMMAND_TIMEOUT) {
        Ok(output) if output.status.success() => return None,
        Ok(output) => (output.status.code(), crate::stderr_lossy_trimmed(&output)),
        Err(e) => (None, e.to_string()),
    };
    // name-row-ok: the init system's own tool name, which is lowercase
    Some((
        code,
        format!(
            "launchctl {verb} failed: {}",
            crate::output::collapse_to_subject_line(&why)
        ),
    ))
}

/// Build the `launchctl bootout` argv that unloads and stops the service —
/// the inverse of `launchd_bootstrap_argv`. Split out so the command
/// construction is testable without invoking `launchctl`.
///
/// `bootout gui/<uid> <plist>` mirrors the user bootstrap form;
/// `bootout system <plist>` mirrors the system bootstrap form.
#[cfg(unix)]
pub(crate) fn launchd_bootout_argv(
    uid: u32,
    plist_path: &Path,
    scope: crate::Scope,
) -> Vec<String> {
    if scope == crate::Scope::System {
        vec![
            "bootout".to_string(),
            "system".to_string(),
            plist_path.display().to_string(), // absolute-path-ok: launchctl argv, which takes the absolute path
        ]
    } else {
        vec![
            "bootout".to_string(),
            format!("gui/{uid}"),
            plist_path.display().to_string(), // absolute-path-ok: launchctl argv, which takes the absolute path
        ]
    }
}

/// Unload and stop the running launchd service so `uninstall` leaves no orphan
/// daemon process behind — the inverse of `start_launchd_service`. It asks
/// launchd first (`launchctl print` on the service target): a job launchd has
/// not loaded is stopped already, with no line. A loaded job is booted out by
/// its plist path. One whose state could not be read is booted out by its
/// service target, where an answer that there was nothing to unload
/// ([`LAUNCHCTL_EXIT_NOT_LOADED`]) counts as stopped too. Best-effort: a missing
/// `launchctl` or a bootout of a loaded job that fails is a warning in `notes`
/// and the uninstall goes on. Must run while the plist still exists (before
/// removal). Answers whether the service is stopped; a test build with no
/// `launchctl` stand-in spawns nothing and answers that it is.
#[cfg(unix)]
pub(crate) fn stop_launchd_service(
    scope: crate::Scope,
    plist_path: &Path,
    notes: &mut Vec<super::ServiceNote>,
) -> bool {
    if super::manager_withheld_under_test(crate::LAUNCHCTL_BIN_ENV) {
        return true;
    }
    if !crate::launchctl_available() {
        let hint = if scope == crate::Scope::System {
            crate::output::HintCommands::new(
                "Stop it later:",
                ["launchctl bootout system /Library/LaunchDaemons/com.cfgd.daemon.plist"],
            )
        } else {
            crate::output::HintCommands::new(
                "Stop it later, from a GUI login session:",
                ["launchctl bootout gui/$(id -u) ~/Library/LaunchAgents/com.cfgd.daemon.plist"],
            )
        };
        notes.push(
            // name-row-ok: the init system's own tool name, which is lowercase
            super::ServiceNote::new(Role::Warn, "launchctl not found")
                .detail("plist removed but daemon may still be running")
                .hint(hint.ungated()),
        );
        return false;
    }

    let uid = nix::unistd::getuid().as_raw();
    // A bootout by path of a job launchd never loaded fails with an I/O error
    // (exit 5), the same answer as a bootout that failed for another reason,
    // so the path form is used only for a job `print` answered loaded. With
    // the state unknown, the service-target form tells "nothing was loaded"
    // (exit 3) apart from a failure.
    let (bootout, by_target) = match launchd_job_state(uid, scope) {
        JobState::NotLoaded => return true,
        JobState::Loaded => (launchd_bootout_argv(uid, plist_path, scope), false),
        JobState::Unknown => (launchd_bootout_target_argv(uid, scope), true),
    };
    let mut cmd = crate::launchctl_job_cmd();
    cmd.args(&bootout);
    let why = match crate::command_output_with_timeout(&mut cmd, crate::COMMAND_TIMEOUT) {
        Ok(output) if output.status.success() => return true,
        Ok(output) => {
            let why = crate::stderr_lossy_trimmed(&output);
            if by_target && bootout_found_nothing(&output, &why) {
                return true;
            }
            why
        }
        Err(e) => e.to_string(),
    };
    notes.push(super::ServiceNote::new(
        Role::Warn,
        // name-row-ok: the init system's own tool name, which is lowercase
        format!(
            "launchctl bootout failed: {}",
            crate::output::collapse_to_subject_line(&why)
        ),
    ));
    false
}

/// The exit status `launchctl bootout <service-target>` gives for a service
/// launchd has not loaded ("Boot-out failed: 3: No such process").
#[cfg(unix)]
const LAUNCHCTL_EXIT_NOT_LOADED: i32 = 3;

/// Build the `launchctl bootout` argv that unloads the service by its service
/// target, for a job whose plist is gone.
#[cfg(unix)]
pub(crate) fn launchd_bootout_target_argv(uid: u32, scope: crate::Scope) -> Vec<String> {
    vec!["bootout".to_string(), launchd_service_target(uid, scope)]
}

/// Boot out the job launchd still runs after its plist was deleted by hand,
/// adding the line that reports it to `notes`; answers whether launchd had the
/// job loaded.
///
/// launchd keeps a job it loaded with no file on disk, so the daemon goes on
/// running. A bootout of a service launchd has not loaded fails with
/// [`LAUNCHCTL_EXIT_NOT_LOADED`]: that means there was nothing to stop, and it
/// adds no line. Any other failure is a Warn line.
#[cfg(unix)]
fn boot_out_orphaned_launchd_service(
    scope: crate::Scope,
    notes: &mut Vec<super::ServiceNote>,
) -> bool {
    if super::manager_withheld_under_test(crate::LAUNCHCTL_BIN_ENV) || !crate::launchctl_available()
    {
        return false;
    }
    let uid = nix::unistd::getuid().as_raw();
    let mut cmd = crate::launchctl_job_cmd();
    cmd.args(launchd_bootout_target_argv(uid, scope));
    let why = match crate::command_output_with_timeout(&mut cmd, crate::COMMAND_TIMEOUT) {
        Ok(output) if output.status.success() => {
            notes.push(super::ServiceNote::new(
                Role::Info,
                format!("Stopped {LAUNCHD_LABEL}, which launchd still had loaded"),
            ));
            return true;
        }
        Ok(output) => {
            let why = crate::stderr_lossy_trimmed(&output);
            if bootout_found_nothing(&output, &why) {
                return false;
            }
            why
        }
        Err(e) => e.to_string(),
    };
    notes.push(super::ServiceNote::new(
        Role::Warn,
        // name-row-ok: the init system's own tool name, which is lowercase
        format!(
            "launchctl bootout failed: {}",
            crate::output::collapse_to_subject_line(&why)
        ),
    ));
    false
}

/// Stop the agent and remove its plist, answering whether there was a service
/// to remove. With no plist, a job launchd still has loaded is booted out by
/// its service target ([`boot_out_orphaned_launchd_service`]).
#[cfg(unix)]
pub(crate) fn uninstall_launchd_service(
    scope: crate::Scope,
) -> super::ServiceResult<super::UninstalledService> {
    super::refuse_real_system_service_dir(&launchd_plist_dir(scope)?);
    let plist_path = launchd_plist_path(scope)?;
    let mut notes = Vec::new();

    if std::fs::symlink_metadata(&plist_path).is_err() {
        let stopped = boot_out_orphaned_launchd_service(scope, &mut notes);
        return Ok(super::UninstalledService {
            removed: stopped,
            stopped: false,
            stopped_by_name: stopped,
            notes,
        });
    }

    // Bootout BEFORE removing the plist so launchd can unload the agent/daemon it
    // still knows about — otherwise the running daemon is orphaned.
    let stopped = stop_launchd_service(scope, &plist_path, &mut notes);

    if let Err(e) = std::fs::remove_file(&plist_path) {
        return Err(crate::errors::ServiceVerbError::with_notes(
            DaemonError::ServiceError {
                message: format!("remove plist: {e}"),
            },
            notes,
        ));
    }
    tracing::info!("daemon: removed launchd service at {}", plist_path.posix());
    Ok(super::UninstalledService {
        removed: true,
        stopped,
        stopped_by_name: false,
        notes,
    })
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use tempfile::TempDir;

    #[test]
    #[serial_test::serial]
    fn install_then_uninstall_launchd_service_writes_and_removes_plist() {
        let home_dir = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home_dir.path());

        let config = home_dir.path().join("cfgd.yaml");
        std::fs::write(&config, "apiVersion: cfgd.io/v1alpha1\n").expect("write config");

        install_launchd_service(
            &PathBuf::from("/usr/local/bin/cfgd"),
            &config,
            Some("ws"),
            crate::Scope::User,
            &DaemonDirOverrides::default(),
        )
        .expect("install");

        let plist_path = home_dir
            .path()
            .join(LAUNCHD_AGENTS_DIR)
            .join(format!("{}.plist", LAUNCHD_LABEL));
        let plist = std::fs::read_to_string(&plist_path).expect("read plist");
        assert!(plist.contains("<string>/usr/local/bin/cfgd</string>"));
        assert!(plist.contains("<string>--profile</string>"));
        assert!(plist.contains("<string>ws</string>"));

        let first = uninstall_launchd_service(crate::Scope::User).expect("uninstall");
        assert!(first.removed);
        assert!(!plist_path.exists());

        // Second uninstall is a no-op (file absent).
        let second = uninstall_launchd_service(crate::Scope::User).expect("idempotent uninstall");
        assert!(!second.removed);
    }

    #[test]
    fn generate_launchd_plist_includes_binary_and_config_paths() {
        let plist = generate_launchd_plist(
            &PathBuf::from("/usr/local/bin/cfgd"),
            &PathBuf::from("/etc/cfgd/config.yaml"),
            None,
            &PathBuf::from("/Users/tj"),
            crate::Scope::User,
            &DaemonDirOverrides::default(),
        );
        assert!(plist.contains("<string>/usr/local/bin/cfgd</string>"));
        assert!(plist.contains("<string>/etc/cfgd/config.yaml</string>"));
        assert!(plist.contains("<string>--quiet</string>"));
        assert!(plist.contains("<string>daemon</string>"));
        assert!(plist.contains("/Users/tj/Library/Logs/cfgd.log"));
        assert!(plist.contains("/Users/tj/Library/Logs/cfgd.err"));
        assert!(!plist.contains("--profile"));
    }

    #[test]
    fn generate_launchd_plist_emits_profile_args_when_set() {
        let plist = generate_launchd_plist(
            &PathBuf::from("/usr/local/bin/cfgd"),
            &PathBuf::from("/etc/cfgd/config.yaml"),
            Some("workstation"),
            &PathBuf::from("/Users/tj"),
            crate::Scope::User,
            &DaemonDirOverrides::default(),
        );
        assert!(plist.contains("<string>--profile</string>"));
        assert!(plist.contains("<string>workstation</string>"));
    }

    #[test]
    fn launchd_bootstrap_argv_targets_gui_domain_with_plist() {
        let argv = launchd_bootstrap_argv(
            501,
            &PathBuf::from("/Users/tj/Library/LaunchAgents/x.plist"),
            crate::Scope::User,
        );
        assert_eq!(
            argv,
            [
                "bootstrap",
                "gui/501",
                "/Users/tj/Library/LaunchAgents/x.plist",
            ]
        );
    }

    #[test]
    fn launchd_bootout_argv_targets_gui_domain_with_plist() {
        let argv = launchd_bootout_argv(
            501,
            &PathBuf::from("/Users/tj/Library/LaunchAgents/x.plist"),
            crate::Scope::User,
        );
        assert_eq!(
            argv,
            [
                "bootout",
                "gui/501",
                "/Users/tj/Library/LaunchAgents/x.plist",
            ]
        );
    }

    #[test]
    fn launchd_enable_argv_targets_label_in_gui_domain() {
        let argv = launchd_enable_argv(501, crate::Scope::User);
        assert_eq!(argv, ["enable", &format!("gui/501/{LAUNCHD_LABEL}")]);
    }

    #[test]
    fn generate_launchd_plist_emits_required_launchd_keys() {
        let plist = generate_launchd_plist(
            &PathBuf::from("/cfgd"),
            &PathBuf::from("/c.yaml"),
            None,
            &PathBuf::from("/h"),
            crate::Scope::User,
            &DaemonDirOverrides::default(),
        );
        assert!(plist.contains("<key>Label</key>"));
        assert!(plist.contains("<key>ProgramArguments</key>"));
        assert!(plist.contains("<key>RunAtLoad</key>"));
        assert!(plist.contains("<key>KeepAlive</key>"));
        assert!(plist.contains("<key>StandardOutPath</key>"));
        assert!(plist.contains("<key>StandardErrorPath</key>"));
    }

    #[test]
    fn generate_launchd_plist_system_scope_adds_scope_flag_and_system_log_paths() {
        let plist = generate_launchd_plist(
            &PathBuf::from("/usr/local/bin/cfgd"),
            &PathBuf::from("/etc/cfgd/config.yaml"),
            None,
            &PathBuf::from("/root"),
            crate::Scope::System,
            &DaemonDirOverrides::default(),
        );
        assert!(plist.contains("<string>--scope</string>"));
        assert!(plist.contains("<string>system</string>"));
        assert!(plist.contains("/var/log/cfgd.log"));
        assert!(plist.contains("/var/log/cfgd.err"));
        assert!(!plist.contains("/root/Library/Logs"));
    }

    #[test]
    fn launchd_bootstrap_argv_system_scope_targets_system_domain() {
        let argv = launchd_bootstrap_argv(
            0,
            &PathBuf::from("/Library/LaunchDaemons/com.cfgd.daemon.plist"),
            crate::Scope::System,
        );
        assert_eq!(
            argv,
            [
                "bootstrap",
                "system",
                "/Library/LaunchDaemons/com.cfgd.daemon.plist"
            ]
        );
    }

    #[test]
    fn launchd_bootout_argv_system_scope_targets_system_domain() {
        let argv = launchd_bootout_argv(
            0,
            &PathBuf::from("/Library/LaunchDaemons/com.cfgd.daemon.plist"),
            crate::Scope::System,
        );
        assert_eq!(
            argv,
            [
                "bootout",
                "system",
                "/Library/LaunchDaemons/com.cfgd.daemon.plist"
            ]
        );
    }

    #[test]
    fn launchd_enable_argv_system_scope_targets_system_domain() {
        let argv = launchd_enable_argv(0, crate::Scope::System);
        assert_eq!(argv, ["enable", &format!("system/{LAUNCHD_LABEL}")]);
    }

    /// Same contract as the systemd unit: the plist is the installed daemon's
    /// only source of argv.
    #[test]
    fn the_plist_carries_the_state_and_runtime_dir_flags() {
        let plist = generate_launchd_plist(
            Path::new("/usr/local/bin/cfgd"),
            Path::new("/Users/t/.config/cfgd/cfgd.yaml"),
            None,
            Path::new("/Users/t"),
            crate::Scope::User,
            &DaemonDirOverrides {
                state_dir: Some(PathBuf::from("/Users/t/state")),
                runtime_dir: Some(PathBuf::from("/Users/t/run")),
                ..Default::default()
            },
        );
        assert!(plist.contains("<string>--state-dir</string>"), "{plist}");
        assert!(plist.contains("<string>/Users/t/state</string>"), "{plist}");
        assert!(plist.contains("<string>--runtime-dir</string>"), "{plist}");
        assert!(plist.contains("<string>/Users/t/run</string>"), "{plist}");
    }

    #[test]
    fn the_plist_omits_the_dir_flags_that_were_not_set() {
        let plist = generate_launchd_plist(
            Path::new("/usr/local/bin/cfgd"),
            Path::new("/Users/t/.config/cfgd/cfgd.yaml"),
            None,
            Path::new("/Users/t"),
            crate::Scope::User,
            &DaemonDirOverrides::default(),
        );
        assert!(!plist.contains("--state-dir"));
        assert!(!plist.contains("--runtime-dir"));
    }

    #[test]
    fn plist_values_are_xml_escaped() {
        let plist = generate_launchd_plist(
            Path::new("/usr/local/bin/cfgd"),
            Path::new("/Users/t/a&b/cfgd.yaml"),
            Some("work<1>"),
            Path::new("/Users/t"),
            crate::Scope::User,
            &DaemonDirOverrides::default(),
        );
        // An unescaped `&` makes the plist unparseable, and launchd then fails
        // to load a service that looks installed.
        assert!(plist.contains("/Users/t/a&amp;b/cfgd.yaml"), "{plist}");
        assert!(plist.contains("work&lt;1&gt;"), "{plist}");
    }

    /// The plist the user-scope verbs below read and write in `home`.
    fn user_plist(home: &Path) -> PathBuf {
        home.join(LAUNCHD_AGENTS_DIR)
            .join(format!("{LAUNCHD_LABEL}.plist"))
    }

    /// With no plist, an uninstall boots the job out by its service target in
    /// case the plist was deleted by hand. launchd answering that it has no
    /// such process (exit 3, as measured on macOS) means nothing was there:
    /// no line, nothing removed.
    #[test]
    #[serial_test::serial]
    fn an_uninstall_with_no_plist_and_no_loaded_job_reports_nothing() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let launchctl = crate::test_helpers::ToolShim::install(
            crate::LAUNCHCTL_BIN_ENV,
            3,
            "",
            BOOTOUT_BY_TARGET_NOT_LOADED,
        );

        let uninstalled = uninstall_launchd_service(crate::Scope::User).expect("uninstall");

        assert!(!uninstalled.removed && !uninstalled.stopped);
        assert!(uninstalled.notes.is_empty(), "{:?}", uninstalled.notes);
        let uid = nix::unistd::getuid().as_raw();
        assert_eq!(
            launchctl.argv_log().trim(),
            format!("bootout gui/{uid}/{LAUNCHD_LABEL}")
        );
    }

    /// A plist deleted by hand while launchd still has the job loaded: the
    /// bootout by service target succeeds, one line says so, and the teardown
    /// counts it as a removal.
    #[test]
    #[serial_test::serial]
    fn an_uninstall_boots_out_a_job_whose_plist_was_deleted_by_hand() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _launchctl =
            crate::test_helpers::ToolShim::install(crate::LAUNCHCTL_BIN_ENV, 0, "", "");

        let uninstalled = uninstall_launchd_service(crate::Scope::User).expect("uninstall");

        assert!(uninstalled.removed && !uninstalled.stopped);
        assert_eq!(
            uninstalled.notes,
            [super::super::ServiceNote::new(
                Role::Info,
                "Stopped com.cfgd.daemon, which launchd still had loaded"
            )]
        );
    }

    /// A bootout by service target that fails for another reason is a Warn
    /// line, and nothing counts as removed.
    #[test]
    #[serial_test::serial]
    fn a_bootout_by_service_target_that_fails_otherwise_is_a_warning() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _launchctl = crate::test_helpers::ToolShim::install(
            crate::LAUNCHCTL_BIN_ENV,
            1,
            "",
            "Boot-out failed: 1: Operation not permitted",
        );

        let uninstalled = uninstall_launchd_service(crate::Scope::User).expect("uninstall");

        assert!(!uninstalled.removed);
        assert_eq!(
            uninstalled
                .notes
                .iter()
                .map(|n| n.subject.as_str())
                .collect::<Vec<_>>(),
            ["launchctl bootout failed: Boot-out failed: 1: Operation not permitted"]
        );
    }

    /// An enable that fails after the bootstrap loaded the job: the daemon
    /// is running (the bootstrap started it), and the Warn line carries the
    /// one command that marks it enabled, worded for the scope.
    #[test]
    #[serial_test::serial]
    fn an_enable_failing_after_the_bootstrap_names_the_enable_command() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        // `print` answers 113 (no such job), so no bootout and no unload wait
        // come ahead of the bootstrap.
        let _launchctl = crate::test_helpers::ToolShim::with_arms(
            crate::LAUNCHCTL_BIN_ENV,
            &[
                crate::test_helpers::ShimArm {
                    matches: "print",
                    stdout: "",
                    stderr: "",
                    exit_code: 113,
                },
                crate::test_helpers::ShimArm {
                    matches: "enable",
                    stdout: "",
                    stderr: "Could not enable service: 1: Operation not permitted",
                    exit_code: 1,
                },
                crate::test_helpers::ShimArm::always("", "", 0),
            ],
        );

        let started = start_launchd_service(crate::Scope::User).expect("start");

        assert!(started.started);
        let warn = started
            .notes
            .iter()
            .find(|n| n.role == Role::Warn)
            .expect("the enable failure");
        assert_eq!(
            warn.subject,
            "launchctl enable failed: Could not enable service: 1: Operation not permitted"
        );
        assert!(warn.remedy);
        let hint = warn.hint.as_ref().expect("hint");
        assert_eq!(
            hint.commands,
            ["launchctl enable gui/$(id -u)/com.cfgd.daemon"]
        );
        assert_eq!(
            shown_service_target(crate::Scope::System),
            "system/com.cfgd.daemon"
        );
    }

    /// The service target names the scope's domain.
    #[test]
    fn the_service_target_names_the_scopes_domain() {
        assert_eq!(
            launchd_bootout_target_argv(501, crate::Scope::User),
            ["bootout", "gui/501/com.cfgd.daemon"]
        );
        assert_eq!(
            launchd_bootout_target_argv(501, crate::Scope::System),
            ["bootout", "system/com.cfgd.daemon"]
        );
    }

    /// The text real launchctl prints for a bootout by path of a job it has
    /// not loaded, measured on macOS (exit 5).
    const BOOTOUT_BY_PATH_NOT_LOADED: &str = "Boot-out failed: 5: Input/output error\n\
        Try re-running the command as root for richer errors.";

    /// The text real launchctl prints for a bootout by service target of a
    /// job it has not loaded, measured on macOS (exit 3).
    const BOOTOUT_BY_TARGET_NOT_LOADED: &str = "Boot-out failed: 3: No such process";

    /// The text real launchctl prints for a bootstrap of a job it already
    /// has loaded, measured on macOS (exit 5).
    const BOOTSTRAP_ALREADY_LOADED: &str = "Bootstrap failed: 5: Input/output error\n\
        Try re-running the command as root for richer errors.";

    /// What real launchctl prints for `print-disabled gui/<uid>`, measured on
    /// macOS: one tab-indented `"<label>" => disabled|enabled` line per
    /// override. A label with no override is absent.
    const PRINT_DISABLED_OTHER: &str = "\tdisabled services = {\n\
        \t\t\"at.obdev.MicroSnitchOpenAtLoginHelper\" => disabled\n\
        \t}\n";
    const PRINT_DISABLED_ENABLED: &str = "\tdisabled services = {\n\
        \t\t\"at.obdev.MicroSnitchOpenAtLoginHelper\" => disabled\n\
        \t\t\"com.cfgd.daemon\" => enabled\n\
        \t}\n";
    const PRINT_DISABLED_DISABLED: &str = "\tdisabled services = {\n\
        \t\t\"at.obdev.MicroSnitchOpenAtLoginHelper\" => disabled\n\
        \t\t\"com.cfgd.daemon\" => disabled\n\
        \t}\n";

    /// What real launchctl prints for a bootstrap of a job it has marked
    /// disabled, measured on macOS (exit 5): the same two lines as for a job
    /// it already has loaded.
    const BOOTSTRAP_DISABLED: &str = BOOTSTRAP_ALREADY_LOADED;

    /// A bootout of a LOADED job that fails does not block the removal, and
    /// the service is not reported stopped: the plist is gone, but the job may
    /// still run.
    #[test]
    #[serial_test::serial]
    fn an_uninstall_whose_bootout_fails_removes_the_plist_and_reports_no_stop() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let plist = user_plist(home.path());
        std::fs::create_dir_all(plist.parent().unwrap()).unwrap();
        std::fs::write(&plist, "<plist/>").unwrap();
        let launchctl = launchctl_answering(0, (1, "Boot-out failed: 1: Operation not permitted"));

        let uninstalled = uninstall_launchd_service(crate::Scope::User).expect("uninstall");

        assert!(uninstalled.removed && !uninstalled.stopped && !uninstalled.stopped_by_name);
        assert!(!plist.exists());
        assert_eq!(
            uninstalled.notes,
            [super::super::ServiceNote::new(
                Role::Warn,
                "launchctl bootout failed: Boot-out failed: 1: Operation not permitted"
            )]
        );
        let log = launchctl.argv_log();
        assert!(log.starts_with("print gui/"), "{log}");
        assert!(log.contains("bootout gui/"), "{log}");
    }

    /// A job launchd has not loaded (`print` exits 113) is stopped already:
    /// no bootout runs, so its exit 5 by path never reads as a failed stop,
    /// the plist is removed, and the service is reported stopped with no line.
    #[test]
    #[serial_test::serial]
    fn an_uninstall_of_a_job_launchd_has_not_loaded_is_stopped_with_no_warning() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let plist = user_plist(home.path());
        std::fs::create_dir_all(plist.parent().unwrap()).unwrap();
        std::fs::write(&plist, "<plist/>").unwrap();
        let launchctl = launchctl_answering(113, (5, BOOTOUT_BY_PATH_NOT_LOADED));

        let uninstalled = uninstall_launchd_service(crate::Scope::User).expect("uninstall");

        assert!(uninstalled.removed && uninstalled.stopped);
        assert!(!plist.exists());
        assert_eq!(uninstalled.notes, []);
        let log = launchctl.argv_log();
        assert!(log.contains("print gui/"), "{log}");
        assert!(!log.contains("bootout"), "{log}");
    }

    /// When launchd's answer to `print` cannot be read, the job is booted out
    /// by its service target, never by path, and the stand-in answers that
    /// form as real launchctl does: exit 3 "No such process" for a job it has
    /// not loaded counts as stopped with no line, exit 0 for one it unloaded
    /// counts as stopped, and any other failure is a warning.
    #[test]
    #[serial_test::serial]
    fn an_uninstall_whose_job_state_is_unknown_boots_out_by_service_target() {
        for (bootout, stopped, notes) in [
            ((3, BOOTOUT_BY_TARGET_NOT_LOADED), true, 0),
            ((0, ""), true, 0),
            ((1, "Boot-out failed: 1: Operation not permitted"), false, 1),
        ] {
            let home = TempDir::new().expect("tempdir");
            let _home_g = crate::with_test_home_guard(home.path());
            let plist = user_plist(home.path());
            std::fs::create_dir_all(plist.parent().unwrap()).unwrap();
            std::fs::write(&plist, "<plist/>").unwrap();
            let launchctl = launchctl_answering(5, bootout);

            let uninstalled = uninstall_launchd_service(crate::Scope::User).expect("uninstall");

            assert_eq!(uninstalled.stopped, stopped, "{bootout:?}");
            assert_eq!(uninstalled.notes.len(), notes, "{bootout:?}");
            let uid = nix::unistd::getuid().as_raw();
            assert_eq!(
                launchctl.argv_log(),
                format!("print gui/{uid}/{LAUNCHD_LABEL}\nbootout gui/{uid}/{LAUNCHD_LABEL}\n"),
                "{bootout:?}"
            );
        }
    }

    /// A loaded job is booted out by its plist path, and a failure of that
    /// form is a failure whatever its exit status: exit 5 by path is how a
    /// bootout fails for any reason, so it never reads as "nothing loaded".
    #[test]
    #[serial_test::serial]
    fn a_bootout_by_path_answering_exit_5_is_a_failed_stop() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let plist = user_plist(home.path());
        std::fs::create_dir_all(plist.parent().unwrap()).unwrap();
        std::fs::write(&plist, "<plist/>").unwrap();
        let launchctl = launchctl_answering(0, (5, BOOTOUT_BY_PATH_NOT_LOADED));

        let uninstalled = uninstall_launchd_service(crate::Scope::User).expect("uninstall");

        assert!(uninstalled.removed && !uninstalled.stopped);
        assert_eq!(uninstalled.notes.len(), 1, "{:?}", uninstalled.notes);
        let uid = nix::unistd::getuid().as_raw();
        assert_eq!(
            launchctl.argv_log(),
            format!(
                "print gui/{uid}/{LAUNCHD_LABEL}\nbootout gui/{uid} {}\n",
                plist.display()
            )
        );
    }

    /// A bootout that failed before the plist could not be removed comes back
    /// on the error beside the failure. A directory in the plist's place is
    /// what even root cannot remove as a file.
    #[test]
    #[serial_test::serial]
    fn a_removal_that_fails_after_a_failed_bootout_carries_the_bootout_warning() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        std::fs::create_dir_all(user_plist(home.path())).unwrap();
        let launchctl = launchctl_answering(0, (1, "Boot-out failed: 1: Operation not permitted"));

        let failed = uninstall_launchd_service(crate::Scope::User).expect_err("removal fails");

        assert_eq!(
            failed.notes,
            [super::super::ServiceNote::new(
                Role::Warn,
                "launchctl bootout failed: Boot-out failed: 1: Operation not permitted"
            )]
        );
        assert!(
            failed.error.to_string().contains("remove plist"),
            "{}",
            failed.error
        );
        let log = launchctl.argv_log();
        assert!(log.starts_with("print gui/"), "{log}");
        assert!(log.contains("bootout gui/"), "{log}");
    }

    /// A start through a stand-in drives the real spawn: a failing bootstrap
    /// is a Warn naming the failure, carrying the way out. Here `print`
    /// fails with 5 too, which leaves the job's state unknown, so no bootout
    /// runs and the line says the job may already be loaded.
    #[test]
    #[serial_test::serial]
    fn a_start_through_a_failing_stand_in_reports_the_bootstrap_and_its_remedy() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let launchctl = crate::test_helpers::ToolShim::install(
            crate::LAUNCHCTL_BIN_ENV,
            5,
            "",
            "Bootstrap failed: 125: Domain does not support specified action",
        );

        let start = start_launchd_service(crate::Scope::User).expect("start");

        assert!(!start.started);
        assert_eq!(start.notes.len(), 1, "{:?}", start.notes);
        assert_eq!(
            start.notes[0].subject,
            "launchctl bootstrap failed: Bootstrap failed: 125: Domain does not support specified action"
        );
        assert!(start.notes[0].remedy);
        assert_eq!(
            start.notes[0].detail.as_deref(),
            Some("launchd may already have the job loaded")
        );
        let uid = nix::unistd::getuid().as_raw();
        assert_eq!(
            launchctl.argv_log(),
            format!(
                "print gui/{uid}/{LAUNCHD_LABEL}\nbootstrap gui/{uid} {}\nprint gui/{uid}/{LAUNCHD_LABEL}\n",
                user_plist(home.path()).display()
            ),
            "a print that fails for another reason leaves the state unknown: no bootout, and \
             the print after the failed bootstrap answers unknown too, so no print-disabled"
        );
    }

    /// The `launchctl` stand-in for a start or an uninstall: `print` answers
    /// `print_exit`, `bootout` answers `bootout`'s exit status and stderr,
    /// every other verb succeeds.
    fn launchctl_answering(print_exit: i32, bootout: (i32, &str)) -> crate::test_helpers::ToolShim {
        crate::test_helpers::ToolShim::with_arms(
            crate::LAUNCHCTL_BIN_ENV,
            &[
                crate::test_helpers::ShimArm {
                    matches: "print",
                    stdout: "",
                    stderr: "",
                    exit_code: print_exit,
                },
                crate::test_helpers::ShimArm {
                    matches: "bootout",
                    stdout: "",
                    stderr: bootout.1,
                    exit_code: bootout.0,
                },
                crate::test_helpers::ShimArm::always("", "", 0),
            ],
        )
    }

    /// A `launchctl` stand-in that keeps what it answers in files beside it:
    /// each `print` answers the next exit status of `prints` (the last one
    /// repeating), `bootout` and `bootstrap` answer their exit status and
    /// stderr, `print-disabled` prints [`PRINT_DISABLED_OTHER`] and exits 0
    /// until [`LaunchctlStandIn::print_disabled`] says otherwise, and every
    /// other verb succeeds. Every invocation is appended to `argv.log`.
    struct LaunchctlStandIn {
        dir: TempDir,
        // Declared after the seam so the seam is removed before the lock is
        // released.
        _seam: crate::test_helpers::EnvVarGuard,
        _lock: crate::test_helpers::ExclusiveEnvGuard,
    }

    impl LaunchctlStandIn {
        fn new(prints: &[i32], bootout: (i32, &str), bootstrap: (i32, &str)) -> Self {
            let dir = TempDir::new().unwrap();
            let d = dir.path().display(); // native-ok: a path a POSIX shell stand-in reads on this host
            let codes: Vec<String> = prints.iter().map(i32::to_string).collect();
            std::fs::write(dir.path().join("prints"), codes.join(" ")).unwrap();
            std::fs::write(dir.path().join("disabled"), PRINT_DISABLED_OTHER).unwrap();
            std::fs::write(dir.path().join("disabled_exit"), "0").unwrap();
            let script = format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$*\" >> '{d}/argv.log'\n\
                 case \"$1\" in\n\
                 print)\n\
                   set -- $(cat '{d}/prints')\n\
                   code=$1\n\
                   if [ $# -gt 1 ]; then shift; printf '%s' \"$*\" > '{d}/prints'; fi\n\
                   exit \"$code\" ;;\n\
                 print-disabled) cat '{d}/disabled'; exit \"$(cat '{d}/disabled_exit')\" ;;\n\
                 bootout) printf '%s' '{}' >&2; exit {} ;;\n\
                 bootstrap) printf '%s' '{}' >&2; exit {} ;;\n\
                 esac\n",
                bootout.1, bootout.0, bootstrap.1, bootstrap.0
            );
            let bin = dir.path().join("launchctl");
            std::fs::write(&bin, script).unwrap();
            crate::set_file_permissions(&bin, 0o755).unwrap();
            let lock = crate::test_helpers::path_env_mutation_guard();
            let seam = crate::test_helpers::EnvVarGuard::set(
                crate::LAUNCHCTL_BIN_ENV,
                &bin.to_string_lossy(), // native-ok: the seam names this host's file
            );
            Self {
                dir,
                _seam: seam,
                _lock: lock,
            }
        }

        /// Have `print-disabled` print `stdout` and exit `exit`.
        fn print_disabled(&self, stdout: &str, exit: i32) {
            std::fs::write(self.dir.path().join("disabled"), stdout).unwrap();
            std::fs::write(self.dir.path().join("disabled_exit"), exit.to_string()).unwrap();
        }

        fn argv_log(&self) -> String {
            // absent-file-ok: a stand-in nothing ran never wrote its log
            std::fs::read_to_string(self.dir.path().join("argv.log")).unwrap_or_default()
        }
    }

    /// An install for `home` at user scope, writing the plist a start loads.
    fn install_for(home: &Path) {
        let config = home.join("cfgd.yaml");
        std::fs::write(&config, "apiVersion: cfgd.io/v1alpha1\n").expect("write config");
        install_launchd_service(
            &PathBuf::from("/usr/local/bin/cfgd"),
            &config,
            None,
            crate::Scope::User,
            &DaemonDirOverrides::default(),
        )
        .expect("install");
    }

    /// A reinstall while launchd still has the job loaded: the install
    /// rewrites the plist, the job is booted out by its service target, the
    /// start waits for launchd to finish unloading it (`print` answers loaded
    /// twice more, then 113), and only then bootstraps the plist just
    /// written, so the start reads as a first install's does.
    #[test]
    #[serial_test::serial]
    fn a_reinstall_boots_out_the_loaded_job_and_waits_for_it_to_unload_before_the_bootstrap() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let launchctl = LaunchctlStandIn::new(&[0, 0, 0, 113], (0, ""), (0, ""));

        install_for(home.path());
        let start = start_launchd_service(crate::Scope::User).expect("start");

        assert!(user_plist(home.path()).is_file());
        assert!(start.started, "{:?}", start.notes);
        assert_eq!(
            start.notes,
            [super::super::ServiceNote::new(
                Role::Ok,
                "Daemon service started"
            )]
        );
        let uid = nix::unistd::getuid().as_raw();
        let print = format!("print gui/{uid}/{LAUNCHD_LABEL}\n");
        assert_eq!(
            launchctl.argv_log(),
            format!(
                "{print}bootout gui/{uid}/{LAUNCHD_LABEL}\n{print}{print}{print}bootstrap gui/{uid} {}\nenable gui/{uid}/{LAUNCHD_LABEL}\n",
                user_plist(home.path()).display()
            )
        );
    }

    /// A job launchd never finishes unloading: the wait runs out, a Warn line
    /// says so, and the bootstrap is still attempted.
    #[test]
    #[serial_test::serial]
    fn a_job_that_never_unloads_is_a_warning_and_the_bootstrap_still_runs() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let launchctl = LaunchctlStandIn::new(&[0], (0, ""), (0, ""));

        let start =
            start_launchd_service_within(crate::Scope::User, std::time::Duration::from_secs(1))
                .expect("start");

        assert!(start.started, "{:?}", start.notes);
        assert_eq!(
            start.notes,
            [
                super::super::ServiceNote::new(
                    Role::Warn,
                    "launchd had not unloaded the earlier job within 1s"
                )
                .detail("the bootstrap was attempted anyway"),
                super::super::ServiceNote::new(Role::Ok, "Daemon service started"),
            ]
        );
        assert!(
            launchctl.argv_log().contains("\nbootstrap gui/"),
            "{}",
            launchctl.argv_log()
        );
    }

    /// A `print` exiting 1 says nothing about the job: no bootout runs and
    /// the bootstrap is attempted. A bootstrap that then succeeds starts the
    /// daemon; one that fails with 5 says the job may already be loaded and
    /// names `launchctl bootout`, and does not send the reader to a GUI
    /// session.
    #[test]
    #[serial_test::serial]
    fn a_print_answering_neither_loaded_nor_not_found_leaves_the_job_state_unknown() {
        for (bootstrap, started) in [
            ((0, ""), true),
            ((5, "Bootstrap failed: 5: Input/output error"), false),
        ] {
            let home = TempDir::new().expect("tempdir");
            let _home_g = crate::with_test_home_guard(home.path());
            let launchctl = LaunchctlStandIn::new(&[1], (0, ""), bootstrap);

            let start = start_launchd_service(crate::Scope::User).expect("start");

            assert_eq!(start.started, started, "{:?}", start.notes);
            assert!(
                !launchctl.argv_log().contains("bootout"),
                "{}",
                launchctl.argv_log()
            );
            assert!(
                launchctl.argv_log().contains("\nbootstrap gui/"),
                "{}",
                launchctl.argv_log()
            );
            if !started {
                let note = &start.notes[0];
                assert_eq!(
                    note.subject,
                    "launchctl bootstrap failed: Bootstrap failed: 5: Input/output error"
                );
                assert_eq!(
                    note.detail.as_deref(),
                    Some("launchd may already have the job loaded")
                );
                let hint = format!("{:?}", note.hint);
                assert!(
                    hint.contains(&format!("launchctl bootout gui/$(id -u)/{LAUNCHD_LABEL}")),
                    "{hint}"
                );
                assert!(!hint.contains("GUI login session"), "{hint}");
            }
        }
    }

    /// A first install, where launchd answers that it has no such job (113):
    /// no bootout runs.
    #[test]
    #[serial_test::serial]
    fn a_first_install_runs_no_bootout() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let launchctl = launchctl_answering(113, (0, ""));

        let start = start_launchd_service(crate::Scope::User).expect("start");

        assert!(start.started, "{:?}", start.notes);
        assert!(
            !launchctl.argv_log().contains("bootout"),
            "{}",
            launchctl.argv_log()
        );
    }

    /// A bootout ahead of a reinstall that fails for another reason is a Warn
    /// line, and the bootstrap still runs; one answering that the job went
    /// away in between says nothing.
    #[test]
    #[serial_test::serial]
    fn a_bootout_ahead_of_a_reinstall_that_fails_otherwise_is_a_warning_and_the_bootstrap_runs() {
        for (bootout, warned) in [
            ((1, "Boot-out failed: 1: Operation not permitted"), true),
            ((3, BOOTOUT_BY_TARGET_NOT_LOADED), false),
        ] {
            let home = TempDir::new().expect("tempdir");
            let _home_g = crate::with_test_home_guard(home.path());
            let launchctl = launchctl_answering(0, bootout);

            let start = start_launchd_service(crate::Scope::User).expect("start");

            assert!(start.started, "{:?}", start.notes);
            let subjects: Vec<_> = start.notes.iter().map(|n| n.subject.as_str()).collect();
            if warned {
                assert_eq!(
                    subjects,
                    [
                        "launchctl bootout failed: Boot-out failed: 1: Operation not permitted",
                        "Daemon service started"
                    ]
                );
            } else {
                assert_eq!(subjects, ["Daemon service started"]);
            }
            assert!(
                launchctl.argv_log().contains("\nbootstrap gui/"),
                "{}",
                launchctl.argv_log()
            );
        }
    }

    /// A reinstall over a loaded job whose bootout fails, after which the
    /// bootstrap fails with launchd's measured "already loaded" answer and
    /// `print` still answers loaded: launchd is running the previous
    /// definition. The start says so, names the bootout by service target and
    /// the install to run after it, and reports `running_previous`.
    #[test]
    #[serial_test::serial]
    fn a_reinstall_whose_bootout_fails_and_whose_bootstrap_fails_is_still_on_the_previous_definition()
     {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let launchctl = LaunchctlStandIn::new(
            &[0],
            (1, "Boot-out failed: 1: Operation not permitted"),
            (5, BOOTSTRAP_ALREADY_LOADED),
        );

        let start = start_launchd_service(crate::Scope::User).expect("start");

        assert!(!start.started && !start.refused && start.running_previous);
        let failure = format!(
            "launchctl bootstrap failed: {}",
            crate::output::collapse_to_subject_line(BOOTSTRAP_ALREADY_LOADED)
        );
        assert_eq!(
            start.notes,
            [
                super::super::ServiceNote::new(
                    Role::Warn,
                    "launchctl bootout failed: Boot-out failed: 1: Operation not permitted"
                ),
                super::super::launchd_running_previous_note(failure, crate::Scope::User),
            ]
        );
        let note = &start.notes[1];
        assert_eq!(
            note.detail.as_deref(),
            Some("launchd is still running the job's previous definition")
        );
        assert_eq!(
            note.hint.as_ref().expect("hint").commands,
            [
                format!("launchctl bootout gui/$(id -u)/{LAUNCHD_LABEL}"),
                "cfgd daemon install".to_string()
            ]
        );
        let uid = nix::unistd::getuid().as_raw();
        let print = format!("print gui/{uid}/{LAUNCHD_LABEL}\n");
        assert_eq!(
            launchctl.argv_log(),
            format!(
                "{print}bootout gui/{uid}/{LAUNCHD_LABEL}\nbootstrap gui/{uid} {}\n{print}",
                user_plist(home.path()).display()
            )
        );
    }

    /// A job whose bootout succeeded but which never unloaded within the
    /// wait, followed by a failing bootstrap: still loaded is still the
    /// previous definition.
    #[test]
    #[serial_test::serial]
    fn a_job_that_never_unloads_and_a_failed_bootstrap_is_still_on_the_previous_definition() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _launchctl = LaunchctlStandIn::new(&[0], (0, ""), (5, BOOTSTRAP_ALREADY_LOADED));

        let start =
            start_launchd_service_within(crate::Scope::User, std::time::Duration::from_secs(1))
                .expect("start");

        assert!(
            !start.started && start.running_previous,
            "{:?}",
            start.notes
        );
        assert_eq!(
            start
                .notes
                .iter()
                .map(|n| n.detail.as_deref())
                .collect::<Vec<_>>(),
            [
                Some("the bootstrap was attempted anyway"),
                Some("launchd is still running the job's previous definition"),
            ]
        );
    }

    /// The same failing bootout and bootstrap, where the second `print`
    /// answers that launchd no longer has the job (113) or cannot say (1):
    /// neither is the previous definition running, and only the second keeps
    /// the hint to boot the job out.
    #[test]
    #[serial_test::serial]
    fn a_failed_reinstall_whose_job_is_gone_or_unreadable_is_not_on_the_previous_definition() {
        for (second_print, detail, hinted) in [
            (113, super::super::INSTALLED_NOT_STARTED, false),
            (1, "launchd may still have the earlier job loaded", true),
        ] {
            let home = TempDir::new().expect("tempdir");
            let _home_g = crate::with_test_home_guard(home.path());
            let _launchctl = LaunchctlStandIn::new(
                &[0, second_print],
                (1, "Boot-out failed: 1: Operation not permitted"),
                (5, BOOTSTRAP_ALREADY_LOADED),
            );

            let start = start_launchd_service(crate::Scope::User).expect("start");

            assert!(!start.started && !start.running_previous, "{second_print}");
            let note = start.notes.last().expect("the bootstrap failure");
            assert_eq!(note.detail.as_deref(), Some(detail), "{second_print}");
            assert_eq!(note.hint.is_some(), hinted, "{second_print}");
        }
    }

    /// A bootstrap of a job launchd has marked disabled fails with exit 5,
    /// the same as one of a job already loaded, and `print` then answers 113.
    /// The start reads `print-disabled` and, finding the job `=> disabled`,
    /// reports a refused start on every path to that failure: a first
    /// install, a job whose state `print` could not tell before the
    /// bootstrap, and a reinstall whose bootout unloaded the earlier job. The
    /// line names the enable and the install to run after it, and nothing
    /// names a load or a GUI session.
    #[test]
    #[serial_test::serial]
    fn a_bootstrap_refused_for_a_disabled_job_is_a_refused_start() {
        let uid = nix::unistd::getuid().as_raw();
        let print = format!("print gui/{uid}/{LAUNCHD_LABEL}\n");
        for (path, prints) in [
            ("first install", &[113][..]),
            ("state unknown", &[1, 113][..]),
            ("reinstall unloaded", &[0, 113][..]),
        ] {
            let home = TempDir::new().expect("tempdir");
            let _home_g = crate::with_test_home_guard(home.path());
            let launchctl = LaunchctlStandIn::new(prints, (0, ""), (5, BOOTSTRAP_DISABLED));
            launchctl.print_disabled(PRINT_DISABLED_DISABLED, 0);

            let start = start_launchd_service(crate::Scope::User).expect("start");

            assert!(
                !start.started && start.refused && !start.running_previous,
                "{path}"
            );
            assert_eq!(
                start.notes,
                [super::super::launchd_disabled_note(
                    format!(
                        "launchctl bootstrap failed: {}",
                        crate::output::collapse_to_subject_line(BOOTSTRAP_DISABLED)
                    ),
                    crate::Scope::User,
                )],
                "{path}"
            );
            let note = &start.notes[0];
            assert_eq!(
                note.detail.as_deref(),
                Some("launchd has the job marked disabled"),
                "{path}"
            );
            assert_eq!(
                note.hint.as_ref().expect("hint").commands,
                [
                    format!("launchctl enable gui/$(id -u)/{LAUNCHD_LABEL}"),
                    "cfgd daemon install".to_string()
                ],
                "{path}"
            );
            let log = launchctl.argv_log();
            assert!(
                log.ends_with(&format!(
                    "bootstrap gui/{uid} {}\n{print}print-disabled gui/{uid}\n",
                    user_plist(home.path()).display()
                )),
                "{path}: {log}"
            );
        }
    }

    /// The same failed bootstrap of a job `print` then shows not loaded,
    /// where `print-disabled` lists the job `=> enabled`, does not list it,
    /// or cannot be read: no refusal, and each path keeps the outcome it has
    /// for a failed bootstrap of a job that is not disabled.
    #[test]
    #[serial_test::serial]
    fn a_failed_bootstrap_of_a_job_not_listed_disabled_is_no_refusal() {
        for (listing, exit) in [
            (PRINT_DISABLED_ENABLED, 0),
            (PRINT_DISABLED_OTHER, 0),
            (PRINT_DISABLED_DISABLED, 1),
        ] {
            for (path, prints) in [
                ("first install", &[113][..]),
                ("state unknown", &[1, 113][..]),
                ("reinstall unloaded", &[0, 113][..]),
            ] {
                let case = format!("{path}, print-disabled exit {exit}: {listing:?}");
                let home = TempDir::new().expect("tempdir");
                let _home_g = crate::with_test_home_guard(home.path());
                let launchctl = LaunchctlStandIn::new(prints, (0, ""), (5, BOOTSTRAP_DISABLED));
                launchctl.print_disabled(listing, exit);

                let start = start_launchd_service(crate::Scope::User).expect("start");

                assert!(
                    !start.started && !start.refused && !start.running_previous,
                    "{case}"
                );
                let note = start.notes.last().expect("the bootstrap failure");
                if path == "reinstall unloaded" {
                    assert_eq!(
                        note.detail.as_deref(),
                        Some(super::super::INSTALLED_NOT_STARTED),
                        "{case}"
                    );
                    assert!(note.hint.is_none(), "{case}");
                } else {
                    let hint = format!("{:?}", note.hint);
                    assert!(hint.contains("GUI login session"), "{case}: {hint}");
                }
                assert!(
                    launchctl.argv_log().contains("\nprint-disabled gui/"),
                    "{case}: {}",
                    launchctl.argv_log()
                );
            }
        }
    }

    /// A reinstall whose bootout failed, whose bootstrap then failed, and
    /// after which `print` answers neither loaded nor not found: launchd may
    /// still run the earlier job, so the start says so and names the bootout,
    /// whatever `print-disabled` would list, and does not ask it. A job still
    /// loaded after a failed bootout stays the previous definition.
    #[test]
    #[serial_test::serial]
    fn a_failed_reinstall_launchd_may_still_run_is_never_a_refusal() {
        for (second_print, running_previous) in [(1, false), (0, true)] {
            let home = TempDir::new().expect("tempdir");
            let _home_g = crate::with_test_home_guard(home.path());
            let launchctl = LaunchctlStandIn::new(
                &[0, second_print],
                (1, "Boot-out failed: 1: Operation not permitted"),
                (5, BOOTSTRAP_DISABLED),
            );
            launchctl.print_disabled(PRINT_DISABLED_DISABLED, 0);

            let start = start_launchd_service(crate::Scope::User).expect("start");

            assert!(!start.started && !start.refused, "{second_print}");
            assert_eq!(start.running_previous, running_previous, "{second_print}");
            let note = start.notes.last().expect("the bootstrap failure");
            assert_eq!(
                note.detail.as_deref(),
                Some(if running_previous {
                    "launchd is still running the job's previous definition"
                } else {
                    "launchd may still have the earlier job loaded"
                }),
                "{second_print}"
            );
            assert!(
                !launchctl.argv_log().contains("print-disabled"),
                "{second_print}: {}",
                launchctl.argv_log()
            );
        }
    }

    /// `print-disabled` before macOS 13, which spells the override `true`
    /// (disabled) or `false` (enabled).
    const PRINT_DISABLED_LEGACY_DISABLED: &str = "\tdisabled services = {\n\
        \t\t\"at.obdev.MicroSnitchOpenAtLoginHelper\" => false\n\
        \t\t\"com.cfgd.daemon\" => true\n\
        \t}\n";
    const PRINT_DISABLED_LEGACY_ENABLED: &str = "\tdisabled services = {\n\
        \t\t\"at.obdev.MicroSnitchOpenAtLoginHelper\" => true\n\
        \t\t\"com.cfgd.daemon\" => false\n\
        \t}\n";

    /// Both spellings are read, and only the line of the job's exact label
    /// counts: a label that merely starts with it is another job.
    #[test]
    fn print_disabled_is_read_by_the_jobs_own_line() {
        assert!(print_disabled_lists_disabled(PRINT_DISABLED_DISABLED));
        assert!(!print_disabled_lists_disabled(PRINT_DISABLED_ENABLED));
        assert!(!print_disabled_lists_disabled(PRINT_DISABLED_OTHER));
        assert!(!print_disabled_lists_disabled(""));
        assert!(print_disabled_lists_disabled(
            PRINT_DISABLED_LEGACY_DISABLED
        ));
        assert!(!print_disabled_lists_disabled(
            PRINT_DISABLED_LEGACY_ENABLED
        ));
        for value in ["disabled", "true"] {
            let prefixed = format!(
                "\tdisabled services = {{\n\t\t\"{LAUNCHD_LABEL}.helper\" => {value}\n\t}}\n"
            );
            assert!(!print_disabled_lists_disabled(&prefixed), "{prefixed}");
        }
        assert_eq!(
            launchd_print_disabled_argv(501, crate::Scope::User),
            ["print-disabled", "gui/501"]
        );
        assert_eq!(
            launchd_print_disabled_argv(501, crate::Scope::System),
            ["print-disabled", "system"]
        );
    }

    /// With no `launchctl` stand-in set, a test's start and stop spawn
    /// nothing and say nothing.
    #[test]
    #[serial_test::serial]
    fn start_and_stop_spawn_nothing_with_no_launchctl_stand_in() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let (_bin, _path, log) =
            crate::test_helpers::install_named_path_shim_logged("launchctl", 0, "", "");

        let start = start_launchd_service(crate::Scope::User).expect("start");
        let mut notes = Vec::new();
        stop_launchd_service(crate::Scope::User, &user_plist(home.path()), &mut notes);

        assert!(!start.started && start.notes.is_empty(), "{start:?}");
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(log.invocation_count(), 0, "{}", log.argv_log());
    }
}
