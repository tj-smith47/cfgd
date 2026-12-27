use super::*;

#[cfg(unix)]
mod launchd;
#[cfg(unix)]
mod systemd;
mod windows;
#[cfg(windows)]
mod windows_eventlog;

#[cfg(unix)]
pub(crate) use launchd::*;
#[cfg(unix)]
pub(crate) use systemd::*;
// Private glob: brings the Windows service internals (install/start/uninstall_
// windows_service, windows_service_main) into scope for the cfg(windows) wrapper
// bodies below without re-exporting them. A `pub(crate)` re-export here would
// give `run_as_windows_service` / `service_binpath_argv` two visibilities (this
// glob's crate-scope vs the `pub use` lines just below), which the
// ambiguous-import-visibilities lint (rust #149145) hard-errors on under
// `-D warnings`. The two externally-visible symbols are re-exported once, below.
#[cfg(windows)]
use windows::*;

pub use windows::run_as_windows_service;
// Pure, platform-independent binPath argv builder — re-exported unconditionally
// (not gated like `windows::*`) so the Linux CI host can unit-test the
// clap-parse contract for the SCM-launched service argv.
pub use windows::service_binpath_argv;
// The start and stop outcomes and their reports are pure, so the CLI's goldens
// render the Windows install's and uninstall's lines on any host.
pub use windows::{
    FailedStop, WINDOWS_SERVICE_RESTART, WindowsStart, WindowsStop,
    windows_marked_for_deletion_note, windows_reread_failed_note, windows_start_report,
    windows_stop_report,
};

// --- Service Management ---
// launchd on macOS, systemd on Linux, Windows Service on Windows.

/// The detail line every platform's start path shows when the unit landed on
/// disk but nothing is running yet.
///
/// Three start paths reach it — systemd with no `systemctl`, systemd with no
/// user session bus, launchd with no `launchctl` — and each pairs it with its
/// own subject and its own hint. Only the middle clause, the state of the
/// machine, is shared, and a user comparing two hosts must read the same
/// words for the same state. Unix-only: the Windows installer never reports
/// this state statically — it polls the SCM and states the real post-start
/// outcome instead.
#[cfg(unix)]
pub(crate) const INSTALLED_NOT_STARTED: &str = "daemon installed but not started";

/// The line a launchd reinstall reports when its bootstrap failed (`failure`,
/// the `launchctl bootstrap failed: ...` line) while launchd still has the
/// earlier job loaded, so the daemon runs the definition it had before the
/// install. Its hint boots the job out by its service target, worded for
/// `scope`, and then installs again.
#[cfg(unix)]
pub fn launchd_running_previous_note(
    failure: impl Into<String>,
    scope: crate::Scope,
) -> ServiceNote {
    with_unload_then_install_hint(
        ServiceNote::new(crate::output::Role::Warn, failure)
            .detail("launchd is still running the job's previous definition"),
        scope,
    )
}

/// The line a start reports when launchd refused the bootstrap (`failure`,
/// the `launchctl bootstrap failed: ...` line) because it has the job marked
/// disabled: the bootstrap at the next login fails the same way, so its hint
/// marks the job enabled by its service target, worded for `scope`, and then
/// installs again.
#[cfg(unix)]
pub fn launchd_disabled_note(failure: impl Into<String>, scope: crate::Scope) -> ServiceNote {
    ServiceNote::new(crate::output::Role::Warn, failure)
        .detail("launchd has the job marked disabled")
        .hint(
            crate::output::HintCommands::new(
                "Mark it enabled, then install again:",
                [
                    format!("launchctl enable {}", shown_service_target(scope)),
                    "cfgd daemon install".to_string(),
                ],
            )
            .ungated(),
        )
}

/// How long a service manager is given to finish taking a service up or
/// down (a Windows start or stop, launchd unloading a job it was told to
/// boot out) before its answer is taken as final.
pub(crate) const SERVICE_TRANSITION_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(20);

/// How often [`wait_for_transition`] asks again.
const SERVICE_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

/// Ask `done` until it answers true or `timeout` has passed, sleeping
/// [`SERVICE_POLL_INTERVAL`] between asks; whether it answered true. A
/// service manager reports a transition finished only when asked, so every
/// wait for one polls.
pub(crate) fn wait_for_transition(
    timeout: std::time::Duration,
    mut done: impl FnMut() -> bool,
) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if done() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(SERVICE_POLL_INTERVAL);
    }
}

/// The `--state-dir` / `--runtime-dir` / `--cache-dir` tokens an installed
/// service must carry, in a fixed order, for whichever were set.
///
/// One source of truth for all three generators: the systemd unit, the launchd
/// plist, and the Windows binPath must agree on which flags are baked in, or
/// the same `cfgd daemon install` produces a differently-configured daemon per
/// platform.
pub(crate) fn service_dir_flags(dirs: &DaemonDirOverrides) -> Vec<(&'static str, &Path)> {
    let mut flags: Vec<(&'static str, &Path)> = Vec::new();
    if let Some(dir) = dirs.state_dir.as_deref() {
        flags.push(("--state-dir", dir));
    }
    if let Some(dir) = dirs.runtime_dir.as_deref() {
        flags.push(("--runtime-dir", dir));
    }
    if let Some(dir) = dirs.cache_dir.as_deref() {
        flags.push(("--cache-dir", dir));
    }
    flags
}

/// The result of a service verb: what it did, or the failure with the lines
/// it had already collected.
pub type ServiceResult<T> = std::result::Result<T, crate::errors::ServiceVerbError>;

/// What [`install_daemon_service`] put on the machine.
#[derive(Debug, Clone)]
pub struct InstalledService {
    /// The file to report for the installed service: the systemd unit on Linux
    /// and the BSDs, the launchd plist on macOS, and on Windows, where the
    /// service lives in the Service Control Manager, the log file the service
    /// writes.
    pub path: std::path::PathBuf,
    /// Whether the service manager loads what was installed. False only for a
    /// systemd user unit placed where the user manager's unit search path does
    /// not reach, which nothing can start; [`start_daemon_service`] then starts
    /// nothing.
    pub manager_loads: bool,
    /// Whether the service manager answered that the service was running
    /// when the install rewrote its definition. When it is true,
    /// [`start_daemon_service`] restarts the service onto the new definition
    /// in place of a plain start. Only a systemd install whose manager
    /// answered sets it; the launchd and Windows installs bring a running
    /// service down themselves.
    pub was_running: bool,
    /// The stop that did not finish, when the install found the service
    /// running and could not stop it (Windows refused the stop, sc.exe gave
    /// no answer, the service did not stop in time, or its state could not
    /// be read), so it may still run its previous definition, with the
    /// process id that earlier process runs under, when the reads before and
    /// after the reconfiguration agree on one. Only the Windows
    /// install sets it; a start that then does not succeed asks
    /// `sc.exe queryex` once: the service is still on its previous command line
    /// while it is stopping or runs under that same process id, runs the new
    /// one under any other process id, and is started again once it has
    /// stopped.
    pub failed_stop: Option<FailedStop>,
    /// Whether the install rewrote the Windows registration of a service it
    /// found stopped and could not read the service's state again, so a
    /// process started on the previous command line before the rewrite would
    /// go unseen. Only the Windows install sets it; a start that `sc.exe start`
    /// answers with 1056 or 1061 and that then reads RUNNING is reported as
    /// running on a command line cfgd could not tell.
    pub registration_unconfirmed: bool,
    /// What the install has to say beyond writing the file, in order: where a
    /// systemd user unit was placed when the user manager did not name the
    /// directory, then what became of an earlier unit it found.
    pub notes: Vec<ServiceNote>,
}

/// What [`start_daemon_service`] did.
#[derive(Debug, Clone)]
pub struct StartedService {
    /// Whether the service is running the definition this install wrote.
    /// False when it is not running, when it still runs the definition it
    /// had before the install ([`StartedService::running_previous`]), and
    /// when a Windows service runs under a process id cfgd could not compare
    /// with the one before the install's stop, so nobody can say which
    /// definition it runs (then `running_previous` is false too).
    pub started: bool,
    /// Whether the service is still running the definition it had before the
    /// install, because the install could not take it down and the start of
    /// the new one did not happen: a Windows service whose stop did not
    /// finish and that `sc.exe queryex` still answers RUNNING under its earlier
    /// process id or STOP_PENDING, a launchd job whose
    /// bootout did not unload it before the bootstrap failed, or a systemd
    /// unit whose restart never stopped the running service.
    pub running_previous: bool,
    /// Whether the service manager refused the start outright (a disabled
    /// Windows service, an account that cannot log on, a launchd job whose
    /// bootstrap failed while `launchctl print` shows it not loaded and
    /// `launchctl print-disabled` lists it disabled), so the same cause keeps
    /// it from starting at the next boot or login as well. Always false on systemd: a masked unit, its one
    /// permanent refusal, is refused at install time, before anything is
    /// written or started.
    pub refused: bool,
    /// What the start has to say: that it started, or why it could not and
    /// what to run instead.
    pub notes: Vec<ServiceNote>,
}

/// What [`uninstall_daemon_service`] did.
#[derive(Debug, Clone)]
pub struct UninstalledService {
    /// Whether there was a service to remove: a unit or plist file, an
    /// earlier copy of the unit, a running service the manager still had
    /// loaded from a unit or plist cfgd wrote after that file was deleted by
    /// hand (stopped by name), or a dangling enablement link. False only when
    /// the teardown found none of these; a service run from a file cfgd did
    /// not write (a packaged unit) and a systemd mask left in the unit's place
    /// are never one of them.
    pub removed: bool,
    /// Whether the teardown stopped the installed service through its unit,
    /// plist or Windows service: only when one was there for the manager to
    /// have loaded, and only when the stop succeeded (a service that was not
    /// running counts). False when the stop failed, Windows refused it, or
    /// the service did not stop in time, so it may still be running.
    pub stopped: bool,
    /// Whether the teardown stopped by name a running service whose unit or
    /// plist had been deleted by hand while the manager still had it loaded.
    /// The line saying so is in [`UninstalledService::notes`].
    pub stopped_by_name: bool,
    /// What the teardown has to say beyond the removal, in order: a systemd
    /// mask it left in the unit's place, a stop that failed or a service
    /// stopped by name, what became of a second copy of the unit or of an
    /// earlier unit it found, a dangling link it removed, a reload that
    /// failed, and, when it found nothing while the systemd user manager could
    /// not be asked where it loads units, the one directory it looked in.
    pub notes: Vec<ServiceNote>,
}

/// One line a service verb reports about what it did, for the caller to
/// render under the command's own heading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceNote {
    /// `Warn` when the reader has something to do, `Ok` or `Info` otherwise.
    pub role: crate::output::Role,
    /// What happened.
    pub subject: String,
    /// Why, when the subject alone does not say.
    pub detail: Option<String>,
    /// What to run next, rendered under the line.
    pub hint: Option<crate::output::HintCommands>,
    /// Whether the line tells the reader what to run next, in its hint or in
    /// its own words. A caller that would add a remedy of its own leaves it
    /// out when one of these already gives one.
    pub remedy: bool,
}

impl ServiceNote {
    pub(crate) fn new(role: crate::output::Role, subject: impl Into<String>) -> Self {
        Self {
            role,
            subject: subject.into(),
            detail: None,
            hint: None,
            remedy: false,
        }
    }

    pub(crate) fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub(crate) fn hint(mut self, hint: crate::output::HintCommands) -> Self {
        self.hint = Some(hint);
        self.remedy = true;
        self
    }

    /// Mark a line whose own words name what to run next.
    pub(crate) fn remedy(mut self) -> Self {
        self.remedy = true;
        self
    }

    /// Append the line, and its hint, to `doc`.
    pub fn render(&self, doc: crate::output::Doc) -> crate::output::Doc {
        let doc = match &self.detail {
            Some(detail) => doc.status_with(self.role, self.subject.clone(), |f| {
                f.detail(detail.clone())
            }),
            None => doc.status(self.role, self.subject.clone()),
        };
        match &self.hint {
            Some(hint) => doc.hint(hint.clone()),
            None => doc,
        }
    }

    /// Print the line, and its hint, for a verb that renders as it goes.
    pub fn print(&self, printer: &crate::output::Printer) {
        match &self.detail {
            Some(detail) => {
                printer
                    .status(self.role, self.subject.clone())
                    .detail(detail.clone());
            }
            None => printer.status_simple(self.role, self.subject.clone()),
        }
        if let Some(hint) = &self.hint {
            printer.hint(hint.clone());
        }
    }
}

/// Whether a test build leaves the service manager behind `seam` alone: under
/// test, a verb with no stand-in set for the manager's tool spawns nothing,
/// since the real manager is the host's own and no test home contains it. A
/// test that sets the stand-in drives the real spawn path. A release build
/// always spawns.
pub(crate) fn manager_withheld_under_test(seam: &str) -> bool {
    #[cfg(any(test, feature = "test-helpers"))]
    {
        // A sibling test pins this seam under the PATH lock; the read waits it out.
        let _seam_guard = crate::test_helpers::path_env_read_guard();
        crate::tool_override(seam).is_none()
    }
    #[cfg(not(any(test, feature = "test-helpers")))]
    {
        let _ = seam;
        false
    }
}

/// Under test, abort before a service verb writes or removes a unit or plist
/// in `dir` when `dir` is the host's own system directory
/// (`/etc/systemd/system`, `/Library/LaunchDaemons`). No test home contains
/// either, and a suite run as root would otherwise rewrite the host's service.
/// A release build refuses nothing.
#[cfg(unix)]
pub(crate) fn refuse_real_system_service_dir(dir: &Path) {
    #[cfg(any(test, feature = "test-helpers"))]
    assert!(
        ![SYSTEMD_SYSTEM_DIR, LAUNCHD_DAEMONS_DIR]
            .iter()
            .any(|real| crate::names_the_same_path(Path::new(real), dir)),
        "a test reached a system-scope daemon service install or uninstall, which writes the host's own {}",
        dir.display() // native-ok: a test failure message, read by people
    );
    #[cfg(not(any(test, feature = "test-helpers")))]
    let _ = dir;
}

/// Install cfgd as a platform service.
///
/// `dirs` is the invoking process's `--state-dir` / `--runtime-dir` /
/// `--cache-dir`; all three are baked into the generated unit so the installed
/// daemon resolves the same directories the operator's CLI does. The
/// invocation's `--update-policy` is not: the installed daemon checks under
/// `spec.update.policy`, re-read on every tick. A systemd user unit goes where
/// the user's systemd manager loads units from (see `UnitPlacement`), and the
/// lines about where it went and about an earlier unit install removed or kept
/// come back in [`InstalledService::notes`], or in the error's notes when a
/// later step failed.
pub fn install_daemon_service(
    config_path: &Path,
    profile: Option<&str>,
    scope: crate::Scope,
    dirs: &DaemonDirOverrides,
) -> ServiceResult<InstalledService> {
    let cfgd_binary = std::env::current_exe().map_err(|e| DaemonError::ServiceInstallFailed {
        message: format!("cannot determine binary path: {}", e),
    })?;
    #[cfg(windows)]
    {
        let enable_event_log = read_event_log_flag(config_path);
        let registered = install_windows_service(
            &cfgd_binary,
            config_path,
            profile,
            enable_event_log,
            scope,
            dirs,
        )?;
        Ok(InstalledService {
            path: installed_service_log_path(),
            manager_loads: true,
            was_running: false,
            failed_stop: registered.failed_stop,
            registration_unconfirmed: registered.registration_unconfirmed,
            notes: registered.notes,
        })
    }
    #[cfg(unix)]
    {
        if cfg!(target_os = "macos") {
            install_launchd_service(&cfgd_binary, config_path, profile, scope, dirs)?;
            Ok(InstalledService {
                path: launchd_plist_path(scope)?,
                manager_loads: true,
                was_running: false,
                failed_stop: None,
                registration_unconfirmed: false,
                notes: Vec::new(),
            })
        } else {
            install_systemd_service(&cfgd_binary, config_path, profile, scope, dirs)
        }
    }
}

/// Best-effort lookup for `daemon.windowsEventLog` in the user config.
/// Failure to read or parse the config silently defaults to `false` —
/// `cfgd daemon install` keeps working when the config has not yet been
/// scaffolded, just without Event Log mirroring.
#[cfg(windows)]
fn read_event_log_flag(config_path: &Path) -> bool {
    use crate::config;
    config::load_config(config_path).is_ok_and(|cfg| cfg.spec.daemon_effective().windows_event_log)
}

/// Enable and start the just-installed service so the daemon runs immediately,
/// not only after the next login or reboot.
///
/// On Linux this enables and starts the systemd user unit; on macOS it
/// bootstraps the LaunchAgent into the user GUI domain. Both degrade to a
/// warning plus an actionable hint (lingering / GUI-login) when the session
/// cannot host the service, so a headless `cfgd init --install-daemon` reports
/// the gap instead of silently leaving the daemon down. On Windows the service
/// is started and polled until the Service Control Manager reports it running.
/// An `installed` service the manager does not load is not started, and the
/// start says nothing: the install's own note already says why.
///
/// [`StartedService::started`] is true when the service runs the definition
/// the install wrote after this call, and false when it was installed but is
/// not running it now ([`StartedService::running_previous`] says whether the
/// earlier definition still runs), so a caller reports the real state; the
/// lines saying which come back in [`StartedService::notes`].
#[cfg(any(unix, windows))]
pub fn start_daemon_service(
    scope: crate::Scope,
    installed: &InstalledService,
) -> ServiceResult<StartedService> {
    if !installed.manager_loads {
        return Ok(StartedService {
            started: false,
            refused: false,
            running_previous: false,
            notes: Vec::new(),
        });
    }
    #[cfg(windows)]
    {
        let _ = scope;
        if manager_withheld_under_test(crate::SC_BIN_ENV) {
            return Ok(StartedService {
                started: false,
                refused: false,
                running_previous: false,
                notes: Vec::new(),
            });
        }
        Ok(windows_start_report(start_windows_service(
            installed.failed_stop.as_ref(),
            installed.registration_unconfirmed,
        )))
    }
    #[cfg(unix)]
    {
        if cfg!(target_os = "macos") {
            Ok(start_launchd_service(scope)?)
        } else {
            Ok(start_systemd_service(scope, installed.was_running))
        }
    }
}

/// Stop and remove the installed service, the inverse of
/// [`install_daemon_service`] followed by [`start_daemon_service`]. The
/// running daemon is stopped BEFORE the unit or plist is removed so no orphan
/// process is left behind. When the unit or plist was already deleted by hand
/// while the manager still runs the service from it, the service is stopped by
/// name, and a dangling enablement link is removed (see
/// [`UninstalledService::removed`]).
/// Stop is best-effort (a warning and a hint in
/// [`UninstalledService::notes`]); only the file removal can hard-fail, and
/// its error carries the lines collected before it.
pub fn uninstall_daemon_service(scope: crate::Scope) -> ServiceResult<UninstalledService> {
    #[cfg(windows)]
    {
        let _ = scope;
        uninstall_windows_service()
    }
    #[cfg(unix)]
    {
        if cfg!(target_os = "macos") {
            uninstall_launchd_service(scope)
        } else {
            uninstall_systemd_service(scope)
        }
    }
}
