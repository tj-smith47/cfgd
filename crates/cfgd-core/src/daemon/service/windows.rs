use super::super::*;

/// Build the service binPath argv — the tokens AFTER the cfgd binary that the
/// SCM re-launches: `daemon service --config <path> [--profile <p>]
/// [--scope system] [--enable-event-log]`.
///
/// Kept pure and platform-independent (not `#[cfg(windows)]`) so the CLI-parse
/// contract can be unit-tested on the Linux CI host, not only on Windows:
/// **every token produced here MUST be accepted by the `daemon service` clap
/// parser.** A flag added here without a matching clap arg makes the
/// SCM-launched process die at argument validation (exit 2) BEFORE the service
/// dispatcher runs, so the service never starts — Windows reports error 1053
/// ("did not respond to the start request in a timely fashion") and `sc.exe query`
/// shows STOPPED. `windows_service_binpath_argv_parses_via_cli` guards this.
pub fn service_binpath_argv(
    config_path: &Path,
    profile: Option<&str>,
    enable_event_log: bool,
    scope: crate::Scope,
    dirs: &DaemonDirOverrides,
) -> Vec<String> {
    let config_abs =
        std::fs::canonicalize(config_path).unwrap_or_else(|_| config_path.to_path_buf());
    // native-ok: argv tokens the SCM hands back to this host's own binary, so
    // they must carry this host's separators — the one place a cfgd path
    // string is deliberately NOT folded to `/`.
    let config_str = crate::strip_windows_verbatim(&config_abs.display().to_string()).into_owned();

    let mut argv = vec![
        "daemon".to_string(),
        "service".to_string(),
        "--config".to_string(),
        config_str,
    ];
    if let Some(p) = profile {
        argv.push("--profile".to_string());
        argv.push(p.to_string());
    }
    if scope == crate::Scope::System {
        argv.push("--scope".to_string());
        argv.push("system".to_string());
    }
    for (flag, dir) in super::service_dir_flags(dirs) {
        argv.push(flag.to_string());
        // native-ok: argv token for this host (see `config_str` above)
        argv.push(crate::strip_windows_verbatim(&dir.display().to_string()).into_owned());
    }
    if enable_event_log {
        argv.push("--enable-event-log".to_string());
    }
    argv
}

/// What the SCM-launched `daemon service` process reads back off its argv.
#[cfg(any(windows, test))]
pub(crate) struct ServiceLaunch {
    pub config_path: PathBuf,
    pub profile_override: Option<crate::config::ProfileOverride>,
    pub scope: crate::Scope,
    pub dirs: DaemonDirOverrides,
}

/// The inverse of [`service_binpath_argv`]: the service settings its tokens
/// carry, read off the process argv the SCM hands back.
///
/// Platform-independent for the same reason as its twin, so a token the
/// install bakes in and the service never reads back fails on the Linux CI
/// host.
#[cfg(any(windows, test))]
pub(crate) fn parse_service_argv(args: &[String]) -> crate::errors::Result<ServiceLaunch> {
    let mut config_path: Option<PathBuf> = None;
    let mut profile_override: Option<crate::config::ProfileOverride> = None;
    let mut scope = crate::Scope::User;
    let mut dirs = DaemonDirOverrides::default();
    let mut i = 0;
    while i < args.len() {
        let value = args.get(i + 1);
        match (args[i].as_str(), value) {
            ("--config", Some(v)) => config_path = Some(PathBuf::from(v)),
            ("--profile", Some(v)) => {
                profile_override = Some(crate::config::ProfileOverride::Flag(v.clone()))
            }
            ("--scope", Some(v)) => scope = crate::Scope::from_system_flag(v == "system"),
            ("--state-dir", Some(v)) => dirs.state_dir = Some(PathBuf::from(v)),
            ("--runtime-dir", Some(v)) => dirs.runtime_dir = Some(PathBuf::from(v)),
            ("--cache-dir", Some(v)) => dirs.cache_dir = Some(PathBuf::from(v)),
            _ => {
                i += 1;
                continue;
            }
        }
        i += 2;
    }
    let config_path = match config_path {
        Some(path) => path,
        None => crate::config::config_document_in(&crate::default_config_dir()?),
    };
    Ok(ServiceLaunch {
        config_path,
        profile_override,
        scope,
        dirs,
    })
}

/// The binPath string `sc.exe create` stores: `binary`, then each
/// [`service_binpath_argv`] token, every one quoted so the SCM-launched
/// process's argv split hands back the tokens that were written.
///
/// The binary goes through the same quoter although the split reads argv[0]
/// by a simpler rule (up to the closing quote, no escapes): a Windows path
/// holds no `"` and does not end in `\`, the two cases where the rules differ.
#[cfg(any(windows, test))]
pub(crate) fn service_binpath_command_line(binary: &str, argv: &[String]) -> String {
    std::iter::once(binary)
        .chain(argv.iter().map(String::as_str))
        .map(crate::msvc_argv_quoted)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Install cfgd as a Windows Service via sc.exe, or, when the service is
/// already installed, update it in place ([`register_windows_service`]).
///
/// `enable_event_log` controls whether the Windows Event Log subscriber is
/// installed alongside the file appender. When `true`, `--enable-event-log`
/// is baked into the service's binPath and the `cfgd` event source is
/// registered under
/// `HKLM\SYSTEM\CurrentControlSet\Services\EventLog\Application\cfgd`.
#[cfg(any(windows, test))]
pub(crate) fn install_windows_service(
    binary: &Path,
    config_path: &Path,
    profile: Option<&str>,
    enable_event_log: bool,
    scope: crate::Scope,
    dirs: &DaemonDirOverrides,
) -> Result<Registered> {
    if super::manager_withheld_under_test(crate::SC_BIN_ENV) {
        return Ok(Registered::default());
    }
    let binary_str = binary.display().to_string();
    let binary_str = crate::strip_windows_verbatim(&binary_str);

    // Single source of truth for the SCM-launched argv (see service_binpath_argv):
    // rebuild the sc.exe binPath command-line string from those exact tokens so
    // the parsed contract the test pins and the string sc.exe stores never drift.
    let argv = service_binpath_argv(config_path, profile, enable_event_log, scope, dirs);
    let bin_args = service_binpath_command_line(&binary_str, &argv);

    let registered = register_windows_service(&bin_args)?;

    // Set service description
    if let Err(unanswered) = run_sc(&[
        "description",
        "cfgd",
        "Declarative machine configuration management daemon",
    ]) {
        tracing::warn!(error = %unanswered.reason, "daemon: failed to set the Windows Service description");
    }

    if enable_event_log {
        register_event_source();
    }

    // Starting is `start_daemon_service`'s job, so it can
    // poll the SCM and report the TRUE post-start state — an install that also
    // fired `sc.exe start` here would swallow the outcome and force callers to
    // over-claim "started".
    tracing::debug!(
        event_log = enable_event_log,
        "daemon: Windows Service install options"
    );
    tracing::info!("daemon: installed Windows Service cfgd");
    Ok(registered)
}

/// The `sc.exe` exit status, and the error number in its message, for a
/// service that is not installed: "The specified service does not exist as
/// an installed service."
#[cfg(any(windows, test))]
const SC_SERVICE_DOES_NOT_EXIST: i32 = 1060;

/// What `sc.exe query cfgd` says about the service.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServicePresence {
    Absent,
    Stopped,
    /// Installed and in any state other than STOPPED: running, or on its way
    /// to or from running.
    Active,
}

/// What [`register_windows_service`] did beyond registering the service.
#[cfg(any(windows, test))]
#[derive(Debug, Default)]
pub(crate) struct Registered {
    /// The warning about a stop that did not happen, when there was one.
    pub(crate) notes: Vec<super::ServiceNote>,
    /// The stop that did not finish, when the service was running and
    /// could not be stopped.
    pub(crate) failed_stop: Option<FailedStop>,
    /// Whether the `sc.exe queryex` after `sc.exe config` failed while the one
    /// before it found the service not running, so no stop was issued and
    /// nobody knows whether a process started on the previous command line
    /// in between. The start then reads a service already running as one
    /// whose command line cfgd could not tell.
    pub(crate) registration_unconfirmed: bool,
}

/// Why an `sc.exe` call gave no answer.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct ScUnanswered {
    /// The line naming the sc verb and why.
    reason: String,
    /// Whether sc.exe ran and was ended for not answering in time, in which
    /// case the request may have reached Windows; false when it could not be
    /// run at all.
    timed_out: bool,
}

#[cfg(any(windows, test))]
impl From<ScUnanswered> for String {
    fn from(unanswered: ScUnanswered) -> String {
        unanswered.reason
    }
}

/// Run `sc.exe` with `args`, given [`crate::COMMAND_TIMEOUT`] to answer, as
/// every other service manager call cfgd makes is ([`run_sc_within`]).
#[cfg(any(windows, test))]
fn run_sc(args: &[&str]) -> std::result::Result<std::process::Output, ScUnanswered> {
    run_sc_within(args, crate::COMMAND_TIMEOUT)
}

/// Run `sc.exe` with `args`, given `timeout` to answer: what it printed and
/// how it exited, or why it gave no answer (it could not be run, or it did
/// not answer in time and was ended).
#[cfg(any(windows, test))]
fn run_sc_within(
    args: &[&str],
    timeout: std::time::Duration,
) -> std::result::Result<std::process::Output, ScUnanswered> {
    let verb = args.first().copied().unwrap_or_default();
    let mut cmd = crate::sc_cmd();
    cmd.args(args);
    match crate::command_output_with_timeout_outcome(&mut cmd, timeout) {
        Err(e) => Err(ScUnanswered {
            reason: format!("sc.exe {verb} could not be run: {e}"),
            timed_out: false,
        }),
        Ok(outcome) if outcome.timed_out => Err(ScUnanswered {
            reason: format!(
                "sc.exe {verb} did not answer within {}s",
                timeout.as_secs_f64().ceil()
            ),
            timed_out: true,
        }),
        Ok(outcome) => Ok(outcome.output),
    }
}

/// The least time an `sc.exe query` inside a wait is given, so the last query
/// before the wait's deadline can still run.
#[cfg(any(windows, test))]
const WAIT_QUERY_FLOOR: std::time::Duration = std::time::Duration::from_secs(1);

/// The time an `sc.exe query` asked inside a wait ending at `deadline` is given:
/// what is left of the wait, and at least [`WAIT_QUERY_FLOOR`]. A query given
/// the full [`crate::COMMAND_TIMEOUT`] would let one hung query carry the
/// wait two minutes past the budget it states.
#[cfg(any(windows, test))]
fn wait_query_timeout(deadline: std::time::Instant) -> std::time::Duration {
    deadline
        .saturating_duration_since(std::time::Instant::now())
        .max(WAIT_QUERY_FLOOR)
}

/// Ask the SCM whether the `cfgd` service is installed and whether it is
/// stopped, or why the answer could not be read ([`queried_service`]'s
/// reasons).
#[cfg(any(windows, test))]
fn query_windows_service(
    timeout: std::time::Duration,
) -> std::result::Result<ServicePresence, String> {
    Ok(queried_service("query", timeout)?.state.presence())
}

/// The `key= value` pairs every registration of the service passes, the one
/// list `sc.exe create` and `sc.exe config` both take so a reinstall registers exactly
/// what a first install does. No `obj=` is given: `sc.exe create` registers the
/// service as LocalSystem and `sc.exe config` keeps the account it has.
#[cfg(any(windows, test))]
fn service_registration_args(bin_args: &str) -> [&str; 6] {
    [
        "binPath=",
        bin_args,
        "start=",
        "auto",
        "DisplayName=",
        "cfgd Configuration Manager",
    ]
}

/// Register the `cfgd` service with the command line `bin_args`: `sc.exe config`
/// with the arguments a first install passes, and `sc.exe create` with the same
/// arguments when `sc.exe config` answers that the service is not installed
/// (1060). Ahead of an `sc.exe config`, one `sc.exe queryex` reads the state and the
/// process id; a failure there ends the install with nothing changed. After a
/// successful `sc.exe config`, a second `sc.exe queryex` reads them again, and a
/// service that read finds running is then stopped and waited on until
/// STOPPED, so the start that follows the install launches the new command
/// line. One Windows refused to stop, or whose stop did not finish within
/// [`super::SERVICE_TRANSITION_TIMEOUT`], is reported in the returned warning
/// and as `failed_stop`, which the start reads.
#[cfg(any(windows, test))]
fn register_windows_service(bin_args: &str) -> Result<Registered> {
    register_windows_service_within(
        bin_args,
        super::SERVICE_TRANSITION_TIMEOUT,
        crate::COMMAND_TIMEOUT,
    )
}

/// [`register_windows_service`], waiting at most `timeout` for the stop and
/// giving each registration and `sc.exe queryex` `sc_timeout` to answer.
///
/// The process id a failed stop is later compared against is the one both
/// `sc.exe queryex` reads agree on. The service manager can start a process
/// between the first read and `sc.exe config` (a recovery action, a start from
/// another tool), which then runs the command line the service had before,
/// or between `sc.exe config` and the second read, which then runs the new one.
/// A process id seen before the reconfiguration and still there after it is
/// the earlier process; when the two reads disagree, or either names no
/// process, no process id is kept and a later RUNNING claims neither command
/// line. When the second read fails, the registration has already been
/// rewritten, so the install goes on: the first read decides whether to
/// stop, no process id is kept, and a warning says the state could not be
/// read again. A first read that found the service not running then leaves
/// `registration_unconfirmed` set, since a process the service manager
/// started before `sc.exe config` would still run the previous command line.
#[cfg(any(windows, test))]
fn register_windows_service_within(
    bin_args: &str,
    timeout: std::time::Duration,
    sc_timeout: std::time::Duration,
) -> Result<Registered> {
    let register = |verb: &str| {
        // sc.exe requires key= and value as separate arguments
        let mut args = vec![verb, "cfgd"];
        args.extend(service_registration_args(bin_args));
        run_sc_within(&args, sc_timeout).map_err(|unanswered| DaemonError::ServiceInstallFailed {
            message: unanswered.reason,
        })
    };
    let before = queried_service("queryex", sc_timeout)
        .map_err(|message| DaemonError::ServiceInstallFailed { message })?;
    let mut verb = "config";
    let mut output = register(verb)?;
    if sc_failed_with(&output, SC_SERVICE_DOES_NOT_EXIST) {
        verb = "create";
        output = register(verb)?;
    }

    if sc_failed_with(&output, SC_SERVICE_MARKED_FOR_DELETE) {
        return Err(DaemonError::ServiceInstallFailed {
            message: marked_for_deletion_refusal(
                verb,
                queried_service("query", sc_timeout).map(|answer| answer.state),
            ),
        }
        .into());
    }
    if !output.status.success() {
        return Err(DaemonError::ServiceInstallFailed {
            message: format!("sc.exe {verb} failed: {}", sc_failure_text(&output)),
        }
        .into());
    }
    if verb == "create" {
        return Ok(Registered::default());
    }

    let (state, previous_pid, reread, mut notes) = match queried_service("queryex", sc_timeout) {
        Ok(after) => {
            let pid_of = |query: &ScQuery| {
                query
                    .pid
                    .filter(|pid| *pid != 0 && query.state.presence() == ServicePresence::Active)
            };
            let previous_pid = match (pid_of(&before), pid_of(&after)) {
                (Some(first), Some(second)) if first == second => Some(first),
                _ => None,
            };
            (after.state, previous_pid, true, Vec::new())
        }
        Err(reason) => (
            before.state,
            None,
            false,
            vec![windows_reread_failed_note(reason)],
        ),
    };
    if state.presence() != ServicePresence::Active {
        return Ok(Registered {
            notes,
            failed_stop: None,
            registration_unconfirmed: !reread,
        });
    }
    let stop = stop_windows_service_within(timeout);
    notes.extend(windows_stop_report(&stop, timeout));
    Ok(Registered {
        notes,
        failed_stop: stop.failed().then_some(FailedStop { stop, previous_pid }),
        registration_unconfirmed: false,
    })
}

/// The warning a reinstall gives when the `sc.exe queryex cfgd` after its
/// `sc.exe config` could not be read (`reason`): the registration was rewritten,
/// and the service's state is unknown from then on.
pub fn windows_reread_failed_note(reason: impl Into<String>) -> super::ServiceNote {
    super::ServiceNote::new(
        crate::output::Role::Warn,
        "Updated the cfgd service registration, but could not read the service's state again",
    )
    .detail(reason)
}

/// A stop the install could not finish, and the process id the earlier
/// process runs under, when both `sc.exe queryex` reads of the install agree on one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedStop {
    /// How the stop ended.
    pub stop: WindowsStop,
    /// The process id the earlier process runs under: the one the
    /// `sc.exe queryex cfgd` before the reconfiguration and the one after it both
    /// answered. `None` when the two disagree, when either named none, or when
    /// the second could not be read. A start that then fails compares it with
    /// the process id running afterwards.
    pub previous_pid: Option<u32>,
}

/// Why `sc.exe config` or `sc.exe create` (`verb`) could not register a service
/// Windows has marked for deletion, with the step that gets past it, chosen
/// by `state`, what `sc.exe query` answered next. A service still running is
/// removed once it stops, so the step is `sc.exe stop cfgd` and then the install
/// again. One already stopping takes no stop (it answers 1061 to one):
/// Windows removes it once it has stopped. One that is not running is
/// removed when the last handle to it closes or when Windows restarts, after
/// which the install runs again. One still starting is removed once it has
/// stopped, and is stopped first if it comes up RUNNING. Any other state is
/// named with the same steps, and with the state unreadable (an answer with
/// no state word included), every step is named.
#[cfg(any(windows, test))]
fn marked_for_deletion_refusal(verb: &str, state: std::result::Result<ScState, String>) -> String {
    let marked =
        format!("sc.exe {verb} answered that Windows has marked the cfgd service for deletion");
    let state = match state {
        Ok(ScState::Other(word)) if word.is_empty() => {
            Err("sc.exe query printed no STATE line".to_string())
        }
        state => state,
    };
    match state {
        Ok(ScState::Running) => format!(
            "{marked}, and it is still running; stop it with `sc.exe stop cfgd`, \
             then run `cfgd daemon install` again once it has stopped"
        ),
        Ok(ScState::StopPending) => format!(
            "{marked}, and it is already stopping; Windows removes it once it has stopped. \
             Run `cfgd daemon install` again after that"
        ),
        Ok(ScState::Stopped { .. } | ScState::Absent) => format!(
            "{marked}; Windows removes it when the last handle to it closes, or when Windows \
             restarts. Run `cfgd daemon install` again after that"
        ),
        Ok(ScState::StartPending) => format!(
            "{marked}, and it is starting; Windows removes it once it has stopped. If \
             `sc.exe query cfgd` then reads RUNNING, stop it with `sc.exe stop cfgd`, and run \
             `cfgd daemon install` again once Windows has removed it"
        ),
        Ok(ScState::Other(word)) => format!(
            "{marked}, and `sc.exe query cfgd` answered {word}; Windows removes it once it has \
             stopped. If it is running, stop it with `sc.exe stop cfgd`, and run \
             `cfgd daemon install` again once Windows has removed it"
        ),
        Err(reason) => format!(
            "{marked}, and its state could not be read ({reason}); if `sc.exe query cfgd` shows it \
             running, stop it with `sc.exe stop cfgd`. Windows removes it once nothing holds it, \
             and `cfgd daemon install` runs again after that"
        ),
    }
}

/// The reason a start reports when `sc.exe <verb>` answered that the cfgd
/// service is not installed: `query` while the start was waited on, or
/// `queryex` after a stop the install could not finish.
#[cfg(any(windows, test))]
fn not_installed_answer(verb: &str) -> String {
    format!(
        "sc.exe {verb} answered that the cfgd service is not installed (error {SC_SERVICE_DOES_NOT_EXIST})"
    )
}

/// The `sc.exe` exit status, and the error number in its message, for a
/// control the service cannot take right now, in a passing state such as
/// START_PENDING or STOP_PENDING.
#[cfg(any(windows, test))]
const SC_SERVICE_CANNOT_ACCEPT_CTRL: i32 = 1061;

/// The `sc.exe` exit status, and the error number in its message, for a
/// start of a service that is already running.
#[cfg(any(windows, test))]
const SC_SERVICE_ALREADY_RUNNING: i32 = 1056;

/// The `sc.exe` exit status, and the error number in its message, for a stop
/// of a service that is not running.
#[cfg(any(windows, test))]
const SC_SERVICE_NOT_ACTIVE: i32 = 1062;

/// The `sc.exe` exit status, and the error number in its message, for a
/// `config`, `create` or `delete` of a service Windows has already marked for
/// deletion (ERROR_SERVICE_MARKED_FOR_DELETE). Windows removes such a service
/// once its process ends, or when Windows restarts.
#[cfg(any(windows, test))]
const SC_SERVICE_MARKED_FOR_DELETE: i32 = 1072;

/// What a failed `sc.exe` call printed: stdout, where sc writes its
/// `[SC] ...` line and the message under it, or stderr when stdout is empty.
#[cfg(any(windows, test))]
fn sc_output_text(output: &std::process::Output) -> String {
    let stdout = crate::stdout_lossy_trimmed(output);
    if stdout.is_empty() {
        crate::stderr_lossy_trimmed(output)
    } else {
        stdout
    }
}

/// The Win32 error number on sc.exe's `[SC] <call> FAILED <code>:` line. The
/// word before the number is translated on a localized Windows
/// (`[SC] StartService FEHLER 1056:`), so the number is read as the token
/// that ends in `:` and is all digits, whatever word comes before it.
#[cfg(any(windows, test))]
fn sc_line_code(text: &str) -> Option<i32> {
    text.lines()
        .map(str::trim_start)
        .filter(|line| line.starts_with("[SC]"))
        .find_map(|line| {
            line.split_whitespace()
                .find_map(|word| word.strip_suffix(':')?.parse().ok())
        })
}

/// Whether an sc.exe call that exited with `status` and printed `text`
/// answered with error `code`: by its exit status, which is the Win32 error
/// on Windows, or by the number on its `[SC]` line.
#[cfg(any(windows, test))]
fn sc_answered(status: Option<i32>, text: &str, code: i32) -> bool {
    status == Some(code) || sc_line_code(text) == Some(code)
}

/// Whether a failed `sc.exe` call answered with error `code`
/// ([`sc_answered`]).
#[cfg(any(windows, test))]
fn sc_failed_with(output: &std::process::Output, code: i32) -> bool {
    sc_answered(output.status.code(), &sc_output_text(output), code)
}

/// Windows' own message for the Win32 error `code`, in the system's language.
/// sc.exe writes its message in the console's OEM code page, which reads back
/// as replacement characters once decoded as UTF-8; the system message comes
/// back as Unicode. `None` off Windows, where there is no system message.
#[cfg(windows)]
fn win32_message(code: i32) -> Option<String> {
    win32_message_text(code, &std::io::Error::from_raw_os_error(code).to_string())
}

/// The message in `display`, std's rendering of the Win32 error `code`:
/// the text before its ` (os error N)` suffix, or `None` when Windows has no
/// message for the number. std then renders its own stand-in, `OS Error N
/// (FormatMessageW() returned error M)`, which names no cause.
#[cfg(any(windows, test))]
fn win32_message_text(code: i32, display: &str) -> Option<String> {
    let message = display
        .strip_suffix(&format!(" (os error {code})"))
        .unwrap_or(display)
        .trim();
    let unknown = message.starts_with(&format!(
        "OS Error {code} (FormatMessageW() returned error "
    ));
    (!message.is_empty() && !unknown).then(|| message.to_string())
}

/// Windows' own message for a Win32 error: none off Windows.
#[cfg(all(test, not(windows)))]
fn win32_message(_code: i32) -> Option<String> {
    None
}

/// The reason a failed `sc.exe` call reports, bounded for a detail slot. On
/// Windows it is the error number (from sc's `[SC]` line, or its exit status)
/// with Windows' own message for it (`error 1058: The service cannot be
/// started, ...`); off Windows, and for a number Windows has no message for,
/// it is what sc printed ([`sc_output_text`]), or its exit status when it
/// printed nothing.
#[cfg(any(windows, test))]
fn sc_failure_text(output: &std::process::Output) -> String {
    let text = sc_output_text(output);
    let code = sc_line_code(&text).or_else(|| output.status.code().filter(|c| *c != 0));
    if let Some((code, message)) = code.and_then(|c| Some((c, win32_message(c)?))) {
        return format!("error {code}: {message}");
    }
    if text.is_empty() {
        return match output.status.code() {
            Some(code) => format!("sc.exe exited with status {code}"),
            None => "sc.exe ended without an exit status".to_string(),
        };
    }
    crate::output::captured_output_detail(text)
}

/// What `sc.exe stop cfgd` answered.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
enum ScStop {
    /// The SCM accepted the stop.
    Issued,
    /// The service was not running, or is not installed.
    NotRunning,
    /// Windows refused the stop; why ([`sc_failure_text`]).
    Refused(String),
    /// sc.exe gave no answer; why ([`run_sc`]).
    NotRun(ScUnanswered),
}

/// Ask the SCM to stop the `cfgd` service.
#[cfg(any(windows, test))]
fn issue_sc_stop() -> ScStop {
    match run_sc(&["stop", "cfgd"]) {
        Err(unanswered) => ScStop::NotRun(unanswered),
        Ok(output) if output.status.success() => ScStop::Issued,
        Ok(output)
            if sc_failed_with(&output, SC_SERVICE_NOT_ACTIVE)
                || sc_failed_with(&output, SC_SERVICE_DOES_NOT_EXIST) =>
        {
            ScStop::NotRunning
        }
        Ok(output) => ScStop::Refused(sc_failure_text(&output)),
    }
}

/// How a stop of the `cfgd` Windows Service ended, on a reinstall over a
/// running service or on an uninstall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsStop {
    /// The stop was accepted and the SCM then reported the service STOPPED,
    /// or gone.
    Stopped,
    /// There was nothing to stop: `sc.exe stop` answered that the service is not
    /// running (1062) or not installed (1060).
    NotRunning,
    /// Windows refused the stop. Nothing is on its way to STOPPED, so
    /// nothing was waited on.
    Refused {
        /// Why Windows refused the stop: the error number with Windows'
        /// message for it on Windows, what sc.exe printed elsewhere.
        reason: String,
    },
    /// sc.exe gave no answer: it could not be run, so Windows was never asked
    /// to stop the service, or it did not answer within
    /// [`crate::COMMAND_TIMEOUT`] (`timed_out`), so the request may have
    /// reached Windows and the service may be stopping.
    NotRun {
        /// Why sc.exe gave no answer.
        reason: String,
        /// Whether sc.exe ran and did not answer in time.
        timed_out: bool,
    },
    /// The stop was accepted but the service was still not STOPPED when the
    /// wait ended.
    TimedOut,
    /// The stop was accepted, but `sc.exe query cfgd` could not say whether the
    /// service had stopped, so the wait ended at the first query that failed.
    Unreadable {
        /// Why the state could not be read.
        reason: String,
    },
}

impl WindowsStop {
    /// Whether the service may still be running after the stop: every
    /// ending but a stop that finished and a service that was not running.
    pub fn failed(&self) -> bool {
        !matches!(self, WindowsStop::Stopped | WindowsStop::NotRunning)
    }
}

/// Stop the `cfgd` service and wait at most `timeout` until the SCM reports
/// it STOPPED. A query that cannot be read ends the wait at once: waiting on
/// an answer nothing can give would end in a timeout nobody observed. Each
/// query is given what is left of `timeout` ([`wait_query_timeout`]).
#[cfg(any(windows, test))]
fn stop_windows_service_within(timeout: std::time::Duration) -> WindowsStop {
    match issue_sc_stop() {
        ScStop::Refused(reason) => return WindowsStop::Refused { reason },
        ScStop::NotRun(unanswered) => {
            return WindowsStop::NotRun {
                reason: unanswered.reason,
                timed_out: unanswered.timed_out,
            };
        }
        ScStop::NotRunning => return WindowsStop::NotRunning,
        ScStop::Issued => {}
    }
    let deadline = std::time::Instant::now() + timeout;
    let mut unreadable = None;
    let stopped = super::wait_for_transition(timeout, || {
        match query_windows_service(wait_query_timeout(deadline)) {
            Ok(ServicePresence::Stopped | ServicePresence::Absent) => true,
            Ok(ServicePresence::Active) => false,
            Err(reason) => {
                unreadable = Some(reason);
                true
            }
        }
    });
    match unreadable {
        Some(reason) => WindowsStop::Unreadable { reason },
        None if stopped => WindowsStop::Stopped,
        None => WindowsStop::TimedOut,
    }
}

/// [`crate::COMMAND_TIMEOUT`] in words, for a line saying sc.exe did not
/// answer within it.
fn sc_timeout_words() -> String {
    let secs = crate::COMMAND_TIMEOUT.as_secs();
    if secs.is_multiple_of(60) {
        crate::pluralize((secs / 60) as usize, "minute")
    } else {
        crate::pluralize(secs as usize, "second")
    }
}

/// The warning a stop that did not happen gets, the same on install and
/// uninstall: Windows refused it, sc.exe could not ask, sc.exe did not
/// answer in time (the service may still be stopping, so the line points at
/// `sc.exe query cfgd`), the service did not stop within `timeout`, or its state
/// could not be read, each with why when there is one. What that leaves
/// running is the next line's to say.
pub fn windows_stop_report(
    stop: &WindowsStop,
    timeout: std::time::Duration,
) -> Option<super::ServiceNote> {
    match stop {
        WindowsStop::Stopped | WindowsStop::NotRunning => None,
        WindowsStop::NotRun {
            timed_out: true, ..
        } => Some(
            super::ServiceNote::new(
                crate::output::Role::Warn,
                // name-row-ok: the service manager's own tool name, which is lowercase
                format!(
                    "sc.exe did not answer within {}; the cfgd service may still be stopping",
                    sc_timeout_words()
                ),
            )
            .hint(
                crate::output::HintCommands::new(
                    "See whether it has stopped with:",
                    ["sc.exe query cfgd"],
                )
                .ungated(),
            ),
        ),
        WindowsStop::NotRun { reason, .. } => Some(
            super::ServiceNote::new(
                crate::output::Role::Warn,
                "Could not ask Windows to stop the cfgd service",
            )
            .detail(reason.clone()),
        ),
        WindowsStop::Unreadable { reason } => Some(
            super::ServiceNote::new(
                crate::output::Role::Warn,
                "Could not read whether the cfgd service stopped",
            )
            .detail(reason.clone()),
        ),
        WindowsStop::Refused { reason } => Some(
            super::ServiceNote::new(
                crate::output::Role::Warn,
                "Windows refused to stop the cfgd service",
            )
            .detail(reason.clone()),
        ),
        WindowsStop::TimedOut => Some(super::ServiceNote::new(
            crate::output::Role::Warn,
            format!(
                "The cfgd service did not stop within {}s",
                timeout.as_secs()
            ),
        )),
    }
}

/// How a start of the `cfgd` Windows Service ended: as `sc.exe start` answered,
/// or as `sc.exe query cfgd` answered while the start was waited on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsStart {
    /// Windows refused the start (the service is disabled, its account
    /// cannot log on, ...; any `sc.exe start` error but 1056 and 1061, which name
    /// a passing state), so the service did not start and the same cause
    /// keeps it from starting at boot. After a stop the install could not
    /// finish, this is the second start, issued once `sc.exe queryex` answered
    /// STOPPED, failing: the earlier process had exited by then, so the
    /// answer is the new command line's own.
    Refused {
        /// Why Windows refused the start: the error number with Windows'
        /// message for it on Windows, what sc.exe printed elsewhere.
        reason: String,
    },
    /// sc.exe gave no answer: it could not be run, so Windows was never
    /// asked to start the service, or it did not answer within
    /// [`crate::COMMAND_TIMEOUT`] (`timed_out`), so the request may have
    /// reached Windows and the service may be starting.
    NotRun {
        /// Why sc.exe gave no answer.
        reason: String,
        /// Whether sc.exe ran and did not answer in time.
        timed_out: bool,
    },
    /// The install could not stop the service it found running, `sc.exe start`
    /// did not start it, and `sc.exe queryex` then answered RUNNING under the
    /// process id it had before the stop (`stopping` false) or STOP_PENDING
    /// (`stopping` true): the earlier process is still running, or still
    /// stopping, on the command line it had before the install, and the new
    /// one takes effect when the service next starts.
    StillOnPrevious {
        /// Whether `sc.exe queryex` answered STOP_PENDING.
        stopping: bool,
        /// What `sc.exe start` answered, when it was anything but "already
        /// running" (which the line itself says): an error such as 1061
        /// for a service still stopping, or why sc.exe gave no answer.
        start: Option<String>,
    },
    /// The install could not stop the service it found running, `sc.exe start`
    /// did not start it, and `sc.exe queryex` then answered RUNNING while the
    /// process id before the stop or after it could not be read; or the
    /// install found the service stopped, could not read its state again
    /// after `sc.exe config` and so issued no stop, and `sc.exe start` answered 1056
    /// or 1061 before the service read RUNNING. Either way, which command
    /// line the running process carries is unknown.
    RunningUnconfirmed {
        /// What `sc.exe start` answered, as in
        /// [`WindowsStart::StillOnPrevious`].
        start: Option<String>,
        /// Whether Windows refused the stop, so a stop is no step to name.
        stop_refused: bool,
    },
    /// The service reported RUNNING: after a start that succeeded, or, after
    /// a stop the install could not finish, under a process id other than
    /// the one it had before the stop (`sc.exe queryex` answering RUNNING, or
    /// START_PENDING and then RUNNING within the start wait).
    Running,
    /// The service reported STOPPED after the start was issued: it started
    /// and its process ended (a daemon that failed on a missing config file,
    /// say). `exit_code` is the service-specific exit code when
    /// `WIN32_EXIT_CODE` is 1066, the Win32 exit code otherwise, and `None`
    /// when the answer carried neither.
    Stopped {
        /// The exit code the service stopped with.
        exit_code: Option<u32>,
        /// What `sc.exe start` answered when it did not succeed and the state
        /// was waited on all the same (1061 or 1056, a state the service was
        /// passing through), so the run that stopped may not be one cfgd
        /// started; `None` when cfgd's own `sc.exe start` succeeded.
        start: Option<String>,
    },
    /// Neither RUNNING nor STOPPED within the start timeout.
    TimedOut {
        /// What `sc.exe start` answered, as in [`WindowsStart::Stopped`].
        start: Option<String>,
    },
    /// `sc.exe query cfgd` could not say what the service did after the start
    /// was issued, so the wait ended at the first query that failed.
    Unreadable {
        /// Why the state could not be read.
        reason: String,
    },
}

/// The `WIN32_EXIT_CODE` meaning the service returned a service-specific
/// exit code, which `SERVICE_EXIT_CODE` carries.
#[cfg(any(windows, test))]
const ERROR_SERVICE_SPECIFIC_ERROR: u32 = 1066;

/// Start the `cfgd` Windows Service and wait until `sc.exe query` answers that it
/// is RUNNING or STOPPED. `sc.exe start` returns as soon as the SCM accepts the
/// request, before the service transitions, so the state is only knowable by
/// polling. A service that dies at startup (a missing config file, a binPath
/// clap rejects) settles STOPPED, and the wait ends there with the exit code
/// it stopped with; the full timeout is spent only on a service that settles
/// in neither state, and a query that cannot be read ends the wait at once.
/// A start Windows refuses is not polled: the service is still in the state
/// it was in, so a query would report a previous run's exit code. After a
/// stop the install could not finish (`failed_stop`), a start that does not
/// succeed is followed by one `sc.exe queryex` ([`start_after_failed_stop`]),
/// whose answer says whether the earlier process still runs; with no failed
/// stop, an "already running" (1056) or "cannot accept the control now"
/// (1061) answer is waited on as a start, since each names a state the
/// service is passing through, and any other failure is Windows refusing the
/// start. Each query inside the wait is given what is left of `timeout`
/// ([`wait_query_timeout`]). With `registration_unconfirmed` (the install
/// could not read the state again after `sc.exe config` and issued no stop), a
/// 1056 or 1061 whose wait reads RUNNING settles as
/// [`WindowsStart::RunningUnconfirmed`]: the running process may have been
/// started on the previous command line before the registration changed.
#[cfg(any(windows, test))]
pub(crate) fn start_windows_service(
    failed_stop: Option<&FailedStop>,
    registration_unconfirmed: bool,
) -> WindowsStart {
    start_windows_service_within(
        super::SERVICE_TRANSITION_TIMEOUT,
        failed_stop,
        registration_unconfirmed,
    )
}

/// [`start_windows_service`], waiting at most `timeout`.
#[cfg(any(windows, test))]
fn start_windows_service_within(
    timeout: std::time::Duration,
    failed_stop: Option<&FailedStop>,
    registration_unconfirmed: bool,
) -> WindowsStart {
    start_windows_service_answering(
        timeout,
        crate::COMMAND_TIMEOUT,
        failed_stop,
        registration_unconfirmed,
    )
}

/// [`start_windows_service_within`], giving each `sc.exe start` `sc_timeout` to
/// answer.
#[cfg(any(windows, test))]
fn start_windows_service_answering(
    timeout: std::time::Duration,
    sc_timeout: std::time::Duration,
    failed_stop: Option<&FailedStop>,
    registration_unconfirmed: bool,
) -> WindowsStart {
    let output = match (run_sc_within(&["start", "cfgd"], sc_timeout), failed_stop) {
        (Ok(output), _) => output,
        (Err(unanswered), Some(failed)) => {
            return start_after_failed_stop(
                ScStartAnswer::NotRun(unanswered),
                failed,
                timeout,
                sc_timeout,
            );
        }
        (Err(unanswered), None) => {
            return WindowsStart::NotRun {
                reason: unanswered.reason,
                timed_out: unanswered.timed_out,
            };
        }
    };
    if output.status.success() {
        return wait_for_start(timeout, None);
    }
    let already_running = sc_failed_with(&output, SC_SERVICE_ALREADY_RUNNING);
    let passing = already_running || sc_failed_with(&output, SC_SERVICE_CANNOT_ACCEPT_CTRL);
    let text = sc_failure_text(&output);
    match failed_stop {
        Some(failed) => {
            let answer = if already_running {
                ScStartAnswer::AlreadyRunning(text)
            } else {
                ScStartAnswer::Failed(text)
            };
            start_after_failed_stop(answer, failed, timeout, sc_timeout)
        }
        None if !passing => WindowsStart::Refused { reason: text },
        None => match wait_for_start(timeout, Some(sc_start_answered(&text))) {
            WindowsStart::Running if registration_unconfirmed => WindowsStart::RunningUnconfirmed {
                start: (!already_running).then(|| sc_start_answered(&text)),
                stop_refused: false,
            },
            settled => settled,
        },
    }
}

/// The detail a start report carries for an `sc.exe start` that did not succeed,
/// from what [`sc_failure_text`] read of it.
#[cfg(any(windows, test))]
fn sc_start_answered(text: &str) -> String {
    format!("sc.exe start answered {text}")
}

/// Wait at most `timeout` for `sc.exe query cfgd` to answer RUNNING or STOPPED
/// after a start was issued, ending at once on a query that cannot be read.
/// `start` is what `sc.exe start` answered when it did not succeed, carried into
/// a STOPPED or timed-out ending so its report can show it.
#[cfg(any(windows, test))]
fn wait_for_start(timeout: std::time::Duration, start: Option<String>) -> WindowsStart {
    let deadline = std::time::Instant::now() + timeout;
    let mut settled = None;
    super::wait_for_transition(timeout, || {
        settled = match queried_start_state(wait_query_timeout(deadline), &start) {
            Ok(state) => state,
            Err(reason) => Some(WindowsStart::Unreadable { reason }),
        };
        settled.is_some()
    });
    let settled = settled.unwrap_or(WindowsStart::TimedOut { start });
    if matches!(settled, WindowsStart::TimedOut { .. }) {
        // The install's own output says the service is not running.
        tracing::debug!(
            "daemon: Windows Service cfgd reached neither RUNNING nor STOPPED within the start timeout"
        );
    }
    settled
}

/// What `sc.exe start` answered after a stop the install could not finish.
#[cfg(any(windows, test))]
enum ScStartAnswer {
    /// 1056: an instance of the service is already running; what
    /// [`sc_failure_text`] read of it.
    AlreadyRunning(String),
    /// Any other failure, as [`sc_failure_text`] reads it.
    Failed(String),
    /// sc.exe gave no answer.
    NotRun(ScUnanswered),
}

/// Settle a start that did not succeed after a stop the install could not
/// finish (`failed`), from one `sc.exe queryex cfgd`. STOPPED is a service whose
/// earlier process has exited since the start was asked (an answer such as
/// 1061 or 1056 came from that process), so the start is issued again and
/// settled as a first start is, a real cause such as 1069 coming back from it
/// as a refusal. STOP_PENDING is the earlier process still stopping on its
/// previous command line. RUNNING is told apart by the process id: the one
/// before the stop is the earlier process still on its previous command
/// line, any other is a process started since the reconfiguration, so the
/// service runs the new command line, and with either id unknown the service
/// runs on a command line nobody can name. START_PENDING under a process id
/// other than the one before the stop is the new command line starting, and
/// is waited on as a start; under the same id or none, what the start did is
/// unknown. Any other answer, or none, leaves what the start did unknown. A
/// second start after STOPPED, or the wait after START_PENDING, takes at most
/// `timeout`, the second `sc.exe start` `sc_timeout`.
#[cfg(any(windows, test))]
fn start_after_failed_stop(
    answer: ScStartAnswer,
    failed: &FailedStop,
    timeout: std::time::Duration,
    sc_timeout: std::time::Duration,
) -> WindowsStart {
    let start = match &answer {
        ScStartAnswer::AlreadyRunning(_) => None,
        ScStartAnswer::Failed(text) => Some(sc_start_answered(text)),
        ScStartAnswer::NotRun(unanswered) => Some(unanswered.reason.clone()),
    };
    let answered = match queried_service("queryex", crate::COMMAND_TIMEOUT) {
        Ok(answered) => answered,
        Err(reason) => return WindowsStart::Unreadable { reason },
    };
    let pids = (failed.previous_pid, answered.pid.filter(|pid| *pid != 0));
    match answered.state {
        ScState::Running => match pids {
            (Some(before), Some(now)) if before == now => WindowsStart::StillOnPrevious {
                stopping: false,
                start,
            },
            (Some(_), Some(_)) => WindowsStart::Running,
            _ => WindowsStart::RunningUnconfirmed {
                start,
                stop_refused: matches!(failed.stop, WindowsStop::Refused { .. }),
            },
        },
        ScState::StartPending => match pids {
            (Some(before), Some(now)) if before != now => {
                let answered = match answer {
                    ScStartAnswer::AlreadyRunning(text) | ScStartAnswer::Failed(text) => {
                        sc_start_answered(&text)
                    }
                    ScStartAnswer::NotRun(unanswered) => unanswered.reason,
                };
                wait_for_start(timeout, Some(answered))
            }
            _ => WindowsStart::Unreadable {
                reason: "sc.exe queryex answered the state START_PENDING".to_string(),
            },
        },
        ScState::StopPending => WindowsStart::StillOnPrevious {
            stopping: true,
            start,
        },
        ScState::Stopped { .. } => {
            start_windows_service_answering(timeout, sc_timeout, None, false)
        }
        ScState::Absent => WindowsStart::Unreadable {
            reason: not_installed_answer("queryex"),
        },
        ScState::Other(state) => WindowsStart::Unreadable {
            reason: format!("sc.exe queryex answered the state {state}"),
        },
    }
}

/// The state one `sc.exe query cfgd` answers.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
enum ScState {
    /// sc.exe answered that the service is not installed (1060).
    Absent,
    Running,
    StartPending,
    StopPending,
    /// `exit_code` is the service-specific exit code when `WIN32_EXIT_CODE`
    /// is 1066, the Win32 exit code otherwise, and `None` when the answer
    /// carried neither.
    Stopped {
        exit_code: Option<u32>,
    },
    /// Any other state word, or none.
    Other(String),
}

#[cfg(any(windows, test))]
impl ScState {
    /// The state folded to installed, stopped or anything else.
    fn presence(&self) -> ServicePresence {
        match self {
            ScState::Absent => ServicePresence::Absent,
            ScState::Stopped { .. } => ServicePresence::Stopped,
            ScState::Running | ScState::StartPending | ScState::StopPending | ScState::Other(_) => {
                ServicePresence::Active
            }
        }
    }
}

/// What one `sc.exe query cfgd` or `sc.exe queryex cfgd` answers: the state, and,
/// from `queryex`, the process id on its `PID` line (0 while the service has
/// no process).
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct ScQuery {
    state: ScState,
    pid: Option<u32>,
}

/// Ask `sc.exe <verb> cfgd` (`query` or `queryex`, which prints the same block
/// plus the `PID` line), given `timeout` to answer, or why the answer could
/// not be read: sc.exe gave none ([`run_sc_within`]), or the query failed
/// with an error other than "not installed".
#[cfg(any(windows, test))]
fn queried_service(
    verb: &str,
    timeout: std::time::Duration,
) -> std::result::Result<ScQuery, String> {
    let output = run_sc_within(&[verb, "cfgd"], timeout)?;
    if sc_failed_with(&output, SC_SERVICE_DOES_NOT_EXIST) {
        return Ok(ScQuery {
            state: ScState::Absent,
            pid: None,
        });
    }
    if !output.status.success() {
        return Err(format!(
            "sc.exe {verb} failed: {}",
            sc_failure_text(&output)
        ));
    }
    let stdout = crate::stdout_lossy_trimmed(&output);
    Ok(ScQuery {
        state: sc_state_of(&stdout),
        pid: sc_query_code(&stdout, "PID"),
    })
}

/// The state on the `STATE` line of what `sc.exe query` printed.
#[cfg(any(windows, test))]
fn sc_state_of(stdout: &str) -> ScState {
    let Some(state) = stdout
        .lines()
        .map(str::trim_start)
        .find(|line| line.starts_with("STATE"))
    else {
        return ScState::Other(String::new());
    };
    if state.contains("RUNNING") {
        return ScState::Running;
    }
    if state.contains("STOP_PENDING") {
        return ScState::StopPending;
    }
    if state.contains("START_PENDING") {
        return ScState::StartPending;
    }
    if !state.contains("STOPPED") {
        let word = state
            .split_whitespace()
            .find(|word| word.chars().any(|c| c.is_ascii_alphabetic()) && *word != "STATE")
            .unwrap_or_default();
        return ScState::Other(word.to_string());
    }
    let exit_code = match sc_query_code(stdout, "WIN32_EXIT_CODE") {
        Some(ERROR_SERVICE_SPECIFIC_ERROR) => sc_query_code(stdout, "SERVICE_EXIT_CODE"),
        win32 => win32,
    };
    ScState::Stopped { exit_code }
}

/// What one `sc.exe query cfgd`, given `timeout`, answers about a start that was
/// issued: RUNNING or STOPPED (carrying `start`, what a start that did not
/// succeed answered), `None` while the service is still on its way, or why
/// the answer could not be read.
#[cfg(any(windows, test))]
fn queried_start_state(
    timeout: std::time::Duration,
    start: &Option<String>,
) -> std::result::Result<Option<WindowsStart>, String> {
    Ok(match queried_service("query", timeout)?.state {
        ScState::Running => Some(WindowsStart::Running),
        ScState::Stopped { exit_code } => Some(WindowsStart::Stopped {
            exit_code,
            start: start.clone(),
        }),
        ScState::Absent => Some(WindowsStart::Unreadable {
            reason: not_installed_answer("query"),
        }),
        ScState::StartPending | ScState::StopPending | ScState::Other(_) => None,
    })
}

/// The number `sc.exe query` prints on its `field` line
/// (`WIN32_EXIT_CODE    : 1066  (0x42a)` gives 1066).
#[cfg(any(windows, test))]
fn sc_query_code(stdout: &str, field: &str) -> Option<u32> {
    stdout
        .lines()
        .map(str::trim_start)
        .find_map(|line| line.strip_prefix(field))
        .and_then(|rest| rest.trim_start().strip_prefix(':'))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|code| code.parse().ok())
}

/// The PowerShell command that restarts the `cfgd` Windows Service, for a hint
/// that tells a person to. It waits for the old process to stop before it
/// starts the new one, and starts a service that is already stopped.
/// `sc.exe stop` returns while the service is still stopping, and a `sc.exe start`
/// right after it is refused with 1061.
pub const WINDOWS_SERVICE_RESTART: &str = "Restart-Service cfgd";

/// What `cfgd daemon install` reports for a start that ended as `start`. A
/// service that started and stopped gets a warning naming its exit code and
/// a line pointing at `sc.exe query cfgd` and the service log; when `sc.exe start`
/// itself did not succeed (1061 or 1056) and the state was waited on anyway,
/// the warning says the service stopped, without claiming cfgd started that
/// run, and carries what `sc.exe start` answered. A start Windows
/// refused gets a warning carrying why and a line naming the start to run
/// once that is fixed, and is the one ending marked `refused`. A start sc.exe
/// could not be run for, or whose state could not be read, gets a warning
/// carrying why and the command to run; one sc.exe did not answer in time
/// says the service may still be starting and points at `sc.exe query cfgd`. A
/// service still on its previous command line gets a warning saying so
/// (with what `sc.exe start` answered, when that adds anything) and what puts it
/// on the new one: while it still runs, that the new command line takes
/// effect when the service next starts, naming no command, since the stop
/// that would was just refused or did not finish; while it is still
/// stopping, `sc.exe query cfgd` to see when it has stopped, then `sc.exe start
/// cfgd`. A service running on a command line cfgd could not tell gets a
/// warning saying so; after a stop Windows refused, the line after it says
/// the new command line is in effect from the service's next start at the
/// latest and names no stop, and after any other stop that did not finish,
/// or behind a registration whose state could not be read again, it names
/// [`WINDOWS_SERVICE_RESTART`], which puts it on the new one. It reports
/// neither `started` nor `running_previous`, since neither was observed. A
/// running start gets no line, and neither does a timed-out one whose
/// `sc.exe start` succeeded: the install's own report says the service is not
/// running. A timed-out start after an `sc.exe start` that answered 1061 or
/// 1056 gets a warning that the service is not yet running, carrying that
/// answer, and the line pointing at `sc.exe query cfgd` and the service log.
pub fn windows_start_report(start: WindowsStart) -> super::StartedService {
    let started = start == WindowsStart::Running;
    let refused = matches!(start, WindowsStart::Refused { .. });
    let running_previous = matches!(start, WindowsStart::StillOnPrevious { .. });
    let notes = match start {
        WindowsStart::Running | WindowsStart::TimedOut { start: None } => Vec::new(),
        WindowsStart::TimedOut { start: Some(start) } => vec![
            super::ServiceNote::new(
                crate::output::Role::Warn,
                "The cfgd service is not yet running",
            )
            .detail(start),
            super::ServiceNote::new(
                crate::output::Role::Info,
                "Find out why it is not running with `sc.exe query cfgd` and the service log",
            )
            .remedy(),
        ],
        WindowsStart::Refused { reason } => vec![
            super::ServiceNote::new(
                crate::output::Role::Warn,
                "Windows refused to start the cfgd service",
            )
            .detail(reason),
            super::ServiceNote::new(
                crate::output::Role::Info,
                "Start it with `sc.exe start cfgd` once the cause Windows reported is fixed",
            )
            .remedy(),
        ],
        WindowsStart::NotRun {
            timed_out: true, ..
        } => vec![
            super::ServiceNote::new(
                crate::output::Role::Warn,
                // name-row-ok: the service manager's own tool name, which is lowercase
                format!(
                    "sc.exe did not answer within {}; the cfgd service may still be starting",
                    sc_timeout_words()
                ),
            ),
            super::ServiceNote::new(
                crate::output::Role::Info,
                "See whether it is running with `sc.exe query cfgd`",
            )
            .remedy(),
        ],
        WindowsStart::NotRun { reason, .. } => vec![
            super::ServiceNote::new(
                crate::output::Role::Warn,
                "Could not ask Windows to start the cfgd service",
            )
            .detail(reason),
            super::ServiceNote::new(
                crate::output::Role::Info,
                "Start it with `sc.exe start cfgd`",
            )
            .remedy(),
        ],
        WindowsStart::Unreadable { reason } => vec![
            super::ServiceNote::new(
                crate::output::Role::Warn,
                "Could not read whether the cfgd service started",
            )
            .detail(reason),
            super::ServiceNote::new(
                crate::output::Role::Info,
                "See whether it is running with `sc.exe query cfgd`",
            )
            .remedy(),
        ],
        WindowsStart::RunningUnconfirmed {
            start,
            stop_refused,
        } => {
            let mut warn = super::ServiceNote::new(
                crate::output::Role::Warn,
                "The cfgd service is running, and cfgd could not tell whether it runs the new command line",
            );
            if let Some(start) = start {
                warn = warn.detail(start);
            }
            if stop_refused {
                vec![
                    warn,
                    super::ServiceNote::new(
                        crate::output::Role::Info,
                        "The new command line is in effect from the service's next start at the latest, as it is after Windows restarts",
                    )
                    .remedy(),
                ]
            } else {
                vec![
                    warn.hint(
                        crate::output::HintCommands::new(
                            "Restart it from an elevated PowerShell so it runs the new command line:",
                            [WINDOWS_SERVICE_RESTART],
                        )
                        .ungated(),
                    ),
                ]
            }
        }
        WindowsStart::StillOnPrevious { stopping, start } => {
            let subject = if stopping {
                "The cfgd service is still stopping on its previous command line"
            } else {
                "The cfgd service is still running its previous command line"
            };
            let mut warn = super::ServiceNote::new(crate::output::Role::Warn, subject);
            if let Some(start) = start {
                warn = warn.detail(start);
            }
            if stopping {
                vec![
                    warn.hint(
                        crate::output::HintCommands::new(
                            "See when it has stopped, then start it on the new command line:",
                            ["sc.exe query cfgd", "sc.exe start cfgd"],
                        )
                        .ungated(),
                    ),
                ]
            } else {
                vec![
                    warn,
                    super::ServiceNote::new(
                        crate::output::Role::Info,
                        "The new command line takes effect when the service next starts, as it does when Windows restarts",
                    )
                    .remedy(),
                ]
            }
        }
        WindowsStart::Stopped { exit_code, start } => {
            let subject = match (exit_code, &start) {
                (Some(code), None) => {
                    format!("Started the cfgd service, but it stopped with exit code {code}")
                }
                (None, None) => "Started the cfgd service, but it stopped".to_string(),
                (Some(code), Some(_)) => {
                    format!("The cfgd service stopped with exit code {code}")
                }
                (None, Some(_)) => "The cfgd service stopped".to_string(),
            };
            let mut warn = super::ServiceNote::new(crate::output::Role::Warn, subject);
            if let Some(start) = start {
                warn = warn.detail(start);
            }
            vec![
                warn,
                super::ServiceNote::new(
                    crate::output::Role::Info,
                    "Find out why it stopped with `sc.exe query cfgd` and the service log",
                )
                .remedy(),
            ]
        }
    };
    super::StartedService {
        started,
        refused,
        running_previous,
        notes,
    }
}

/// Register the `cfgd` source in the Application Event Log so Event Viewer
/// renders ReportEventW messages cleanly. Best-effort — the service install
/// already succeeded by the time this runs, and a missing source only
/// degrades to "the description for Event ID X cannot be found" warnings in
/// Event Viewer rather than dropping events.
///
/// `EventCreate.exe` ships with every supported Windows version and contains
/// generic message templates (`%1`...`%n`) that just echo the inserted
/// strings — giving readable Event Viewer rendering without owning a
/// resource DLL.
#[cfg(any(windows, test))]
fn register_event_source() {
    let key = r"HKLM\SYSTEM\CurrentControlSet\Services\EventLog\Application\cfgd";
    let msg_file = r"%SystemRoot%\System32\EventCreate.exe";

    let _ = crate::command_output_with_timeout(
        crate::reg_cmd().args([
            "add",
            key,
            "/v",
            "EventMessageFile",
            "/t",
            "REG_EXPAND_SZ",
            "/d",
            msg_file,
            "/f",
        ]),
        crate::COMMAND_TIMEOUT,
    );

    // TypesSupported = 0x7 → ERROR | WARNING | INFORMATION (the three the
    // Layer emits). Higher bits would cover audit success/failure if those
    // are ever surfaced.
    let _ = crate::command_output_with_timeout(
        crate::reg_cmd().args([
            "add",
            key,
            "/v",
            "TypesSupported",
            "/t",
            "REG_DWORD",
            "/d",
            "0x7",
            "/f",
        ]),
        crate::COMMAND_TIMEOUT,
    );
}

/// The last line of a Windows uninstall whose stop did not happen: the
/// service is marked for deletion and keeps running until it stops.
/// `already` says Windows had marked it before this run (`sc.exe delete`
/// answered 1072), which the same line says, so the fact is stated once.
pub fn windows_marked_for_deletion_note(already: bool) -> super::ServiceNote {
    let subject = if already {
        "Windows had already marked the cfgd service for deletion; it keeps running until it stops, and Windows removes it then"
    } else {
        "The cfgd service is marked for deletion; it keeps running until it stops, and Windows removes it then"
    };
    super::ServiceNote::new(crate::output::Role::Warn, subject)
}

/// Uninstall cfgd Windows Service via sc.exe: stop it and wait until it
/// reports STOPPED, then delete it. A stop Windows refuses, or one still not
/// done after [`super::SERVICE_TRANSITION_TIMEOUT`], is a warning in the
/// returned notes and the service is not reported stopped: the delete still
/// runs, the SCM removes a service marked for deletion once it stops, and
/// the last note ([`windows_marked_for_deletion_note`]) says so. A service
/// Windows had already marked for deletion before this run (`sc.exe delete`
/// answers 1072, or the stop removed it so `sc.exe delete` answers 1060) is
/// reported removed, with one note saying so, and stopped per this run's
/// stop.
#[cfg(any(windows, test))]
pub(crate) fn uninstall_windows_service() -> super::ServiceResult<super::UninstalledService> {
    uninstall_windows_service_within(super::SERVICE_TRANSITION_TIMEOUT)
}

/// [`uninstall_windows_service`], waiting at most `timeout` for the stop.
#[cfg(any(windows, test))]
fn uninstall_windows_service_within(
    timeout: std::time::Duration,
) -> super::ServiceResult<super::UninstalledService> {
    if super::manager_withheld_under_test(crate::SC_BIN_ENV) {
        return Ok(super::UninstalledService {
            removed: false,
            stopped: false,
            stopped_by_name: false,
            notes: Vec::new(),
        });
    }
    let stop = stop_windows_service_within(timeout);
    let mut notes: Vec<_> = windows_stop_report(&stop, timeout).into_iter().collect();

    let output = match run_sc(&["delete", "cfgd"]) {
        Ok(output) => output,
        Err(unanswered) => {
            return Err(crate::errors::ServiceVerbError::with_notes(
                DaemonError::ServiceError {
                    message: unanswered.reason,
                },
                notes,
            ));
        }
    };

    let already_marked = sc_failed_with(&output, SC_SERVICE_MARKED_FOR_DELETE);
    if already_marked && !stop.failed() {
        notes.push(super::ServiceNote::new(
            crate::output::Role::Info,
            "Windows had already marked the cfgd service for deletion",
        ));
    } else if !already_marked && !output.status.success() {
        // A service marked for deletion before this run goes the moment its
        // process ends, so the stop above can be what removed it.
        if sc_failed_with(&output, SC_SERVICE_DOES_NOT_EXIST) && stop == WindowsStop::Stopped {
            notes.push(super::ServiceNote::new(
                crate::output::Role::Info,
                "Windows had already marked the cfgd service for deletion, and removed it once it stopped",
            ));
            return Ok(super::UninstalledService {
                removed: true,
                stopped: true,
                stopped_by_name: false,
                notes,
            });
        }
        // Uninstalling a service that is not installed is no failure.
        if sc_failed_with(&output, SC_SERVICE_DOES_NOT_EXIST) {
            tracing::debug!("daemon: Windows Service cfgd not found, nothing to remove");
            return Ok(super::UninstalledService {
                removed: false,
                stopped: false,
                stopped_by_name: false,
                notes,
            });
        }
        return Err(crate::errors::ServiceVerbError::with_notes(
            DaemonError::ServiceError {
                message: format!("sc.exe delete failed: {}", sc_failure_text(&output)),
            },
            notes,
        ));
    }

    if stop.failed() {
        notes.push(windows_marked_for_deletion_note(already_marked));
    }

    #[cfg(windows)]
    remove_event_source();

    tracing::info!("daemon: removed Windows Service cfgd");
    Ok(super::UninstalledService {
        removed: true,
        stopped: !stop.failed(),
        stopped_by_name: false,
        notes,
    })
}

/// Drop the Event Log source registration, best-effort: `reg delete` on a key
/// that is not there fails and harms nothing.
#[cfg(windows)]
fn remove_event_source() {
    let _ = crate::command_output_with_timeout(
        crate::reg_cmd().args([
            "delete",
            r"HKLM\SYSTEM\CurrentControlSet\Services\EventLog\Application\cfgd",
            "/f",
        ]),
        crate::COMMAND_TIMEOUT,
    );
}

/// Hooks stored before dispatching to the SCM so `windows_service_main` can retrieve them.
#[cfg(windows)]
static SERVICE_HOOKS: std::sync::OnceLock<Arc<dyn DaemonHooks>> = std::sync::OnceLock::new();

/// Running binary's version, stored beside [`SERVICE_HOOKS`] for the same reason:
/// the SCM re-enters through `ffi_service_main`, which takes no arguments, so
/// everything the daemon loop needs has to cross that boundary through a static.
/// It cannot fall back to this crate's own `CARGO_PKG_VERSION` — cfgd-core
/// versions independently of the binary, and the daemon reports the binary's.
#[cfg(windows)]
static SERVICE_VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Run the daemon as a Windows Service. Called by the SCM (Service Control Manager),
/// not directly by users. `hooks` provides the binary-specific provider implementations,
/// and `cfgd_version` the running binary's `env!("CARGO_PKG_VERSION")`.
#[cfg(windows)]
pub fn run_as_windows_service(hooks: Arc<dyn DaemonHooks>, cfgd_version: &str) -> Result<()> {
    use windows_service::service_dispatcher;
    // Store hooks before dispatching — ffi_service_main retrieves them via OnceLock.
    let _ = SERVICE_HOOKS.set(hooks);
    let _ = SERVICE_VERSION.set(cfgd_version.to_string());
    service_dispatcher::start("cfgd", ffi_service_main).map_err(|e| DaemonError::ServiceError {
        message: format!("failed to start service dispatcher: {}", e),
    })?;
    Ok(())
}

/// Windows Service mode is only available on Windows.
#[cfg(not(windows))]
pub fn run_as_windows_service(_hooks: Arc<dyn DaemonHooks>, _cfgd_version: &str) -> Result<()> {
    Err(DaemonError::ServiceError {
        message: "Windows Service mode is only available on Windows".to_string(),
    }
    .into())
}

#[cfg(windows)]
extern "system" fn ffi_service_main(_argc: u32, _argv: *mut *mut u16) {
    if let Err(e) = windows_service_main() {
        tracing::error!(error = %e, "daemon: Windows Service main failed");
    }
}

/// True when this process should mirror tracing events into the Windows
/// Event Log in addition to the file appender. Set by either:
///
/// * the `--enable-event-log` argument that `install_windows_service` bakes
///   into the service binPath when `daemon.windowsEventLog: true`, or
/// * the `CFGD_WINDOWS_EVENT_LOG=1` environment variable (for ad-hoc testing
///   without reinstalling the service).
///
/// The file appender is always installed; this only adds a *second* sink.
#[cfg(windows)]
fn event_log_requested() -> bool {
    if std::env::var(crate::CFGD_WINDOWS_EVENT_LOG_ENV)
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        return true;
    }
    std::env::args().any(|a| a == "--enable-event-log")
}

/// The file name of the log the Windows service writes.
#[cfg(any(windows, test))]
const DAEMON_LOG_FILE: &str = "daemon.log";

/// The service log under a `LOCALAPPDATA` directory:
/// `<local_app_data>\cfgd\daemon.log`, where [`init_windows_logging`] writes it.
#[cfg(any(windows, test))]
fn daemon_log_under(local_app_data: &Path) -> PathBuf {
    local_app_data.join("cfgd").join(DAEMON_LOG_FILE)
}

/// The `LOCALAPPDATA` of the LocalSystem account, under the Windows directory
/// `system_root`: `<system_root>\System32\config\systemprofile\AppData\Local`,
/// the profile Windows gives that account.
#[cfg(any(windows, test))]
fn local_system_app_data(system_root: &Path) -> PathBuf {
    system_root
        .join("System32")
        .join("config")
        .join("systemprofile")
        .join("AppData")
        .join("Local")
}

/// The log file the installed service writes. The service is registered with
/// no `obj=` account, so it runs as LocalSystem, and [`init_windows_logging`]
/// writes under that account's `LOCALAPPDATA`; the invoking user's own
/// `LOCALAPPDATA` plays no part. The Windows directory is read from
/// `SystemRoot`, which Windows sets in every process.
#[cfg(windows)]
pub(crate) fn installed_service_log_path() -> PathBuf {
    let system_root = system_root_or_default(std::env::var_os("SystemRoot"));
    daemon_log_under(&local_system_app_data(&system_root))
}

/// The Windows directory a `SystemRoot` value names, or `C:\Windows` when the
/// variable is unset or empty: an empty value names no directory, and joined
/// onto it the log path would be relative to the working directory.
#[cfg(any(windows, test))]
fn system_root_or_default(value: Option<std::ffi::OsString>) -> PathBuf {
    value
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}

#[cfg(windows)]
pub(crate) fn init_windows_logging() {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let log_path = match crate::dir_env("LOCALAPPDATA") {
        Some(d) => daemon_log_under(Path::new(&d)),
        None => match crate::default_config_dir() {
            Ok(dir) => dir.join(DAEMON_LOG_FILE),
            // No home to log under either: same outcome as an unopenable log file below.
            Err(_) => return,
        },
    };
    if let Some(log_dir) = log_path.parent() {
        let _ = std::fs::create_dir_all(log_dir);
    }

    // unrecorded-write-ok: the service's own log
    let file = match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        Ok(f) => f,
        // No log destination available — don't install a partial subscriber.
        // tracing macros become no-ops and the daemon continues running.
        Err(_) => return,
    };

    let file_layer = tracing_subscriber::fmt::layer()
        // long-line-ok: a hatch is read off its own line, so it cannot wrap
        // unfolded-writer-ok: a log FILE the service writes under its own state dir, which no terminal shows
        .with_writer(std::sync::Mutex::new(file))
        .with_ansi(false)
        .with_target(false);

    let event_log_layer = if event_log_requested() {
        Some(super::windows_eventlog::EventLogLayer)
    } else {
        None
    };

    let _ = tracing_subscriber::registry()
        .with(file_layer)
        .with(event_log_layer)
        .try_init();
}

/// Why the service's wait ended: the SCM asked it to stop, or the daemon loop
/// returned on its own.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServiceEnd {
    StopRequested,
    DaemonReturned,
    DaemonFailed,
}

/// The service-specific exit code a service whose daemon failed reports with
/// `SERVICE_STOPPED`, so `sc.exe query` shows `SERVICE_EXIT_CODE : 1`. cfgd
/// configures no recovery actions; ones an administrator sets count a stop
/// with a non-zero exit code as a failure.
#[cfg(any(windows, test))]
const DAEMON_FAILED_EXIT_CODE: u32 = 1;

/// What the daemon task's [`tokio::task::JoinHandle`] answered, as the end
/// the service's wait receives: the end the task returned, or
/// [`ServiceEnd::DaemonFailed`] for a task that panicked. A task cancelled by
/// the runtime's shutdown answers nothing; the wait already ended.
#[cfg(any(windows, test))]
fn daemon_task_end(
    joined: std::result::Result<ServiceEnd, tokio::task::JoinError>,
) -> Option<ServiceEnd> {
    match joined {
        Ok(end) => Some(end),
        Err(e) if e.is_panic() => {
            tracing::error!("daemon: the daemon task panicked");
            Some(ServiceEnd::DaemonFailed)
        }
        Err(_) => None,
    }
}

/// The end the service stops with, from what its wait received. A daemon
/// loop that returned with no stop request is logged at error level, since
/// the service then stops with exit code 0 and nothing else says it stopped
/// unasked. A closed channel reads as a stop: every sender lives in the
/// control handler or the daemon's watcher, so both are gone.
#[cfg(any(windows, test))]
fn settled_end(
    received: std::result::Result<ServiceEnd, std::sync::mpsc::RecvError>,
) -> ServiceEnd {
    let end = received.unwrap_or(ServiceEnd::StopRequested);
    if end == ServiceEnd::DaemonReturned {
        tracing::error!(
            "daemon: the daemon loop returned with no stop request; stopping the service"
        );
    }
    end
}

/// The exit code the service reports as it stops: zero when the SCM asked it
/// to stop or the daemon returned cleanly, [`DAEMON_FAILED_EXIT_CODE`] as a
/// service-specific code when the daemon or the service's own start failed.
#[cfg(any(windows, test))]
fn service_specific_exit_code(end: ServiceEnd) -> Option<u32> {
    match end {
        ServiceEnd::StopRequested | ServiceEnd::DaemonReturned => None,
        ServiceEnd::DaemonFailed => Some(DAEMON_FAILED_EXIT_CODE),
    }
}

/// Runs the service: registers the control handler, reports RUNNING, and
/// waits for either a stop request from the SCM or the daemon loop to end.
/// Whatever ends the wait, and any failure after the handler is registered,
/// is reported to the SCM as `SERVICE_STOPPED`, with a service-specific exit
/// code when the daemon failed or panicked: a service left reporting RUNNING
/// after its loop ended would hide the failure from `sc.exe query` and from any
/// recovery actions an administrator configured.
#[cfg(windows)]
pub(crate) fn windows_service_main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use windows_service::service::*;
    use windows_service::service_control_handler::{self, ServiceControlHandlerResult};

    init_windows_logging();

    let (end_tx, end_rx) = std::sync::mpsc::channel();
    let stop_tx = end_tx.clone();

    let event_handler = move |control_event| -> ServiceControlHandlerResult {
        match control_event {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                let _ = stop_tx.send(ServiceEnd::StopRequested);
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        }
    };

    let status_handle = service_control_handler::register("cfgd", event_handler)?;
    let report = |state: ServiceState, end: ServiceEnd, wait_secs: u64| {
        status_handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: if state == ServiceState::Running {
                ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
            } else {
                ServiceControlAccept::empty()
            },
            exit_code: match service_specific_exit_code(end) {
                Some(code) => ServiceExitCode::ServiceSpecific(code),
                None => ServiceExitCode::Win32(0),
            },
            checkpoint: u32::from(matches!(
                state,
                ServiceState::StartPending | ServiceState::StopPending
            )),
            wait_hint: std::time::Duration::from_secs(wait_secs),
            process_id: None,
        })
    };

    let end = match serve_until_the_wait_ends(end_tx, &end_rx, &report) {
        Ok((end, rt)) => {
            report(ServiceState::StopPending, end, 5)?;
            // Gracefully shut down the runtime, giving in-flight operations time to complete
            rt.shutdown_timeout(std::time::Duration::from_secs(5));
            end
        }
        Err(e) => {
            tracing::error!(error = %e, "daemon: Windows Service start failed");
            ServiceEnd::DaemonFailed
        }
    };

    // Drop the Event Log source handle if one was registered this run.
    // No-op if the file-only sink was used.
    super::windows_eventlog::deregister_source();

    report(ServiceState::Stopped, end, 0)?;
    Ok(())
}

/// The part of [`windows_service_main`] between registering the control
/// handler and the stop: reads the service's settings, starts the daemon
/// loop on a runtime it returns, reports RUNNING and blocks until the first
/// [`ServiceEnd`] arrives.
#[cfg(windows)]
fn serve_until_the_wait_ends(
    end_tx: std::sync::mpsc::Sender<ServiceEnd>,
    end_rx: &std::sync::mpsc::Receiver<ServiceEnd>,
    report: &dyn Fn(
        windows_service::service::ServiceState,
        ServiceEnd,
        u64,
    ) -> windows_service::Result<()>,
) -> std::result::Result<(ServiceEnd, tokio::runtime::Runtime), Box<dyn std::error::Error>> {
    use windows_service::service::ServiceState;

    report(ServiceState::StartPending, ServiceEnd::StopRequested, 10)?;

    let ServiceLaunch {
        config_path,
        profile_override,
        scope,
        dirs,
    } = parse_service_argv(&std::env::args().collect::<Vec<_>>())?;

    // Retrieve hooks stored by run_as_windows_service
    let hooks = SERVICE_HOOKS
        .get()
        .ok_or("SERVICE_HOOKS not initialized — run_as_windows_service must be called first")?
        .clone();
    let cfgd_version = SERVICE_VERSION
        .get()
        .ok_or("SERVICE_VERSION not initialized — run_as_windows_service must be called first")?
        .clone();

    // Create the tokio runtime on the main service thread so it can shut down gracefully
    let rt = tokio::runtime::Runtime::new()?;
    let printer = Arc::new(crate::output::Printer::silent());

    let daemon = rt.spawn(async move {
        match run_daemon(
            config_path,
            profile_override,
            dirs,
            printer,
            hooks,
            scope,
            // `install_windows_service` bakes no `--update-policy` into the
            // binPath, so a service's posture is `spec.update.policy`, re-read
            // on every tick.
            None,
            &cfgd_version,
        )
        .await
        {
            Ok(()) => ServiceEnd::DaemonReturned,
            Err(e) => {
                tracing::error!(error = %e, "daemon: run failed");
                ServiceEnd::DaemonFailed
            }
        }
    });
    // The handle answers for a panicking daemon too, which a send from inside
    // the task never would: the control handler's sender lives for the whole
    // process, so the channel would never close and the service would stay
    // RUNNING with nothing behind it.
    rt.spawn(async move {
        if let Some(end) = daemon_task_end(daemon.await) {
            let _ = end_tx.send(end);
        }
    });

    report(ServiceState::Running, ServiceEnd::StopRequested, 0)?;

    Ok((settled_end(end_rx.recv()), rt))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A service whose daemon failed stops with a non-zero service-specific
    /// exit code, and one the SCM stopped, or whose daemon returned cleanly,
    /// stops with none.
    #[test]
    fn only_a_failed_daemon_stops_the_service_with_an_exit_code() {
        assert_eq!(
            service_specific_exit_code(ServiceEnd::DaemonFailed),
            Some(DAEMON_FAILED_EXIT_CODE)
        );
        assert_ne!(DAEMON_FAILED_EXIT_CODE, 0);
        assert_eq!(service_specific_exit_code(ServiceEnd::StopRequested), None);
        assert_eq!(service_specific_exit_code(ServiceEnd::DaemonReturned), None);
    }

    /// The daemon task's join answer maps to the end the service stops with:
    /// the end the task returned, a panic as a failed daemon (so the service
    /// stops with the failure exit code and does not stay RUNNING), and a task
    /// the runtime's shutdown cancelled as nothing.
    #[test]
    fn a_panicking_daemon_task_stops_the_service_as_a_failed_daemon() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let joined = |task: fn() -> ServiceEnd| {
            rt.block_on(async {
                // thread-env-ok: the task resolves no directory
                tokio::spawn(async move { task() }).await
            })
        };

        assert_eq!(
            daemon_task_end(joined(|| ServiceEnd::DaemonReturned)),
            Some(ServiceEnd::DaemonReturned)
        );
        assert_eq!(
            daemon_task_end(joined(|| ServiceEnd::DaemonFailed)),
            Some(ServiceEnd::DaemonFailed)
        );
        let panicked = daemon_task_end(joined(|| panic!("the daemon task panicked")));
        assert_eq!(panicked, Some(ServiceEnd::DaemonFailed));
        assert_eq!(
            panicked.and_then(service_specific_exit_code),
            Some(DAEMON_FAILED_EXIT_CODE)
        );
        let cancelled = rt.block_on(async {
            // thread-env-ok: the task resolves no directory
            let task = tokio::spawn(std::future::pending::<ServiceEnd>());
            task.abort();
            task.await
        });
        assert_eq!(daemon_task_end(cancelled), None);
    }

    /// What the wait received settles the end: a daemon that returned on its
    /// own stops with exit code 0 (and is logged), a stop request is a stop,
    /// and a closed channel reads as one.
    #[test]
    fn the_wait_settles_the_end_it_received() {
        assert_eq!(
            settled_end(Ok(ServiceEnd::DaemonReturned)),
            ServiceEnd::DaemonReturned
        );
        assert_eq!(service_specific_exit_code(ServiceEnd::DaemonReturned), None);
        assert_eq!(
            settled_end(Ok(ServiceEnd::DaemonFailed)),
            ServiceEnd::DaemonFailed
        );
        assert_eq!(
            settled_end(Err(std::sync::mpsc::RecvError)),
            ServiceEnd::StopRequested
        );
    }

    /// The service log sits under the LocalSystem profile of the Windows
    /// directory it is handed, in the `cfgd\daemon.log` tail the logger writes.
    #[test]
    fn the_service_log_sits_in_the_local_system_profile_of_the_windows_directory() {
        assert_eq!(
            crate::to_posix_string(daemon_log_under(&local_system_app_data(Path::new(
                "C:/Windows"
            )))),
            "C:/Windows/System32/config/systemprofile/AppData/Local/cfgd/daemon.log"
        );
    }

    /// A set but empty `SystemRoot` names no directory, so it falls back to
    /// `C:\Windows` as an unset one does; any other value is the directory.
    #[test]
    fn an_empty_system_root_falls_back_to_the_default_windows_directory() {
        for unset in [None, Some(std::ffi::OsString::new())] {
            assert_eq!(
                system_root_or_default(unset.clone()),
                PathBuf::from(r"C:\Windows"),
                "{unset:?}"
            );
        }
        assert_eq!(
            system_root_or_default(Some(r"D:\WINNT".into())),
            PathBuf::from(r"D:\WINNT")
        );
    }

    /// The path `daemon install` reports is the LocalSystem log under this
    /// host's own `SystemRoot`.
    #[cfg(windows)]
    #[test]
    fn the_reported_service_log_is_the_local_system_log_under_system_root() {
        let system_root = PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot"));
        let reported = installed_service_log_path();
        assert!(reported.starts_with(&system_root), "{}", reported.display());
        assert!(
            crate::to_posix_string(&reported)
                .ends_with("/System32/config/systemprofile/AppData/Local/cfgd/daemon.log"),
            "{}",
            reported.display()
        );
    }

    /// Every setting the install bakes into the binPath reaches the service
    /// that reads it back: config, profile, scope and all three directories.
    #[test]
    fn the_service_reads_back_every_setting_its_install_baked_in() {
        let config = PathBuf::from("/srv/cfgd/cfgd.yaml");
        let dirs = DaemonDirOverrides {
            state_dir: Some(PathBuf::from("/srv/cfgd/state")),
            runtime_dir: Some(PathBuf::from("/srv/cfgd/run")),
            cache_dir: Some(PathBuf::from("/srv/cfgd/cache")),
        };
        let argv = service_binpath_argv(&config, Some("srv"), true, crate::Scope::System, &dirs);
        let args: Vec<String> = std::iter::once("cfgd".to_string()).chain(argv).collect();
        let launch = parse_service_argv(&args).unwrap();
        assert_eq!(launch.config_path, config, "--config");
        assert_eq!(
            launch.profile_override.as_ref().map(|o| o.name()),
            Some("srv"),
            "--profile"
        );
        assert_eq!(launch.scope, crate::Scope::System, "--scope system");
        assert_eq!(launch.dirs.state_dir, dirs.state_dir, "--state-dir");
        assert_eq!(launch.dirs.runtime_dir, dirs.runtime_dir, "--runtime-dir");
        assert_eq!(
            launch.dirs.cache_dir, dirs.cache_dir,
            "--cache-dir: the service composes sources from the cache its install named"
        );
    }

    /// The whole producer-to-consumer path on the OS that runs it: the binPath
    /// string `sc.exe` stores, split by the same `CommandLineToArgvW` rules the
    /// SCM-launched process's runtime applies, read back by the service. The
    /// values carry a trailing `\`, spaces and a `"`, the cases a bare wrap in
    /// quotes loses.
    #[cfg(windows)]
    #[test]
    fn the_service_reads_back_every_setting_through_the_binpath_string() {
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::UI::Shell::CommandLineToArgvW;

        let config = PathBuf::from(r"C:\cfgd conf\cfgd.yaml");
        let dirs = DaemonDirOverrides {
            state_dir: Some(PathBuf::from(r"C:\cfgd\state\")),
            runtime_dir: Some(PathBuf::from(r"C:\cfgd run\")),
            cache_dir: Some(PathBuf::from(r"C:\cfgd cache\\")),
        };
        let profile = r#"my "srv" \"#;
        let argv = service_binpath_argv(&config, Some(profile), true, crate::Scope::System, &dirs);
        let line = service_binpath_command_line(r"C:\Program Files\cfgd\cfgd.exe", &argv);

        let wide: Vec<u16> = line.encode_utf16().chain(std::iter::once(0)).collect();
        let mut count = 0i32;
        // SAFETY: `wide` is NUL-terminated and outlives the call; the returned
        // block is read within `count` and freed once with `LocalFree`.
        let split: Vec<String> = unsafe {
            let raw = CommandLineToArgvW(wide.as_ptr(), &mut count);
            assert!(!raw.is_null(), "CommandLineToArgvW failed on {line}");
            let args = (0..count as usize)
                .map(|i| {
                    let p = *raw.add(i);
                    let len = (0..).take_while(|&n| *p.add(n) != 0).count();
                    String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
                })
                .collect();
            LocalFree(raw.cast());
            args
        };

        assert_eq!(
            split[0], r"C:\Program Files\cfgd\cfgd.exe",
            "the binary is argv[0]: {line}"
        );
        assert_eq!(
            split[1..],
            argv[..],
            "every token splits back as written: {line}"
        );
        let launch = parse_service_argv(&split).unwrap();
        assert_eq!(launch.config_path, config, "--config");
        assert_eq!(
            launch.profile_override.as_ref().map(|o| o.name()),
            Some(profile),
            "--profile"
        );
        assert_eq!(launch.scope, crate::Scope::System, "--scope system");
        assert_eq!(launch.dirs.state_dir, dirs.state_dir, "--state-dir");
        assert_eq!(launch.dirs.runtime_dir, dirs.runtime_dir, "--runtime-dir");
        assert_eq!(launch.dirs.cache_dir, dirs.cache_dir, "--cache-dir");
    }

    /// A stand-in for `sc.exe` that keeps the service's state in a file beside
    /// it, so a stop is seen by the query after it the way the SCM's is. Its
    /// process id is kept in a `pid` file beside it the same way: 100 for a
    /// service built RUNNING or STOP_PENDING, 0 otherwise, 200 once `sc.exe
    /// start` succeeds, 0 once a stop leaves it STOPPED; `sc.exe queryex` prints
    /// the `sc.exe query` block plus a `PID` line with it, and no `PID` line
    /// while the file is empty.
    /// `sc.exe query` and `sc.exe queryex` print the block real sc.exe prints, the
    /// state word and its number on the `STATE` line, the exit codes from
    /// `WIN32_EXIT_CODE` and `SERVICE_EXIT_CODE` lines the state file carries
    /// after its first line (0 otherwise), and from `queryex` the `PID` and
    /// `FLAGS` lines.
    /// `state` is `absent`, `STOPPED`, `RUNNING` or any other state word;
    /// `config_exit` is what `sc.exe config` exits with. The verbs answer as real
    /// sc.exe does for the state: `sc.exe start` of a RUNNING service fails with
    /// 1056 and of a STOP_PENDING one with 1061, `sc.exe stop` of a STOPPED one
    /// with 1062, and any verb but `create` on an absent one with 1060; in
    /// the state `UNREADABLE`, `sc.exe query` fails with 5, and in the state
    /// `HANG` it does not answer for 30 seconds. Each failure prints
    /// its `[SC] ... FAILED <code>:`
    /// line and an exit status of the code modulo 256 (all a POSIX exit
    /// status can carry). Otherwise `sc.exe start` leaves `after_start`, `sc.exe stop`
    /// leaves `after_stop` and `sc.exe delete` leaves the service absent. A verb
    /// in `answers` prints the stdout and stderr given and exits as given
    /// instead, leaving the state alone. A verb [`ScStandIn::hang_once`]
    /// names does not answer, once, and a `query` or `queryex` whose
    /// `fail-<verb>` file is in the stand-in's directory fails with 5, once.
    /// A successful `sc.exe config` then runs the
    /// shell lines [`ScStandIn::on_config`] left, with `$D` the stand-in's
    /// directory, as the service manager acting between two reads would.
    /// Every invocation is appended to `argv.log`.
    #[cfg(unix)]
    struct ScStandIn {
        dir: tempfile::TempDir,
        // Declared after the seam so the seam is removed before the lock is
        // released.
        _seam: crate::test_helpers::EnvVarGuard,
        _lock: crate::test_helpers::ExclusiveEnvGuard,
    }

    /// The call real sc.exe names on the `[SC] ... FAILED <code>:` line of a
    /// `query` or `queryex` that fails, for a status query the service's ACL
    /// denies (5) and for a service that is not installed (1060) alike.
    #[cfg(unix)]
    const QUERY_FAILED_CALL: &str = "EnumQueryServicesStatus:OpenService";

    /// One verb a [`ScStandIn`] answers as given: the verb, its exit status,
    /// and what it prints to stdout and to stderr.
    #[cfg(unix)]
    type ScAnswer<'a> = (&'a str, i32, &'a str, &'a str);

    #[cfg(unix)]
    impl ScStandIn {
        fn install(state: &str, config_exit: i32) -> Self {
            Self::starting_into(state, config_exit, "RUNNING")
        }

        /// [`ScStandIn::install`], with `sc.exe start` leaving `after_start` as
        /// what the next `sc.exe query` prints after `STATE :`, its following
        /// lines included.
        fn starting_into(state: &str, config_exit: i32, after_start: &str) -> Self {
            Self::build(state, config_exit, after_start, "STOPPED", &[])
        }

        /// [`ScStandIn::install`], with an accepted `sc.exe stop` leaving
        /// `after_stop`: a service still RUNNING, or STOP_PENDING, has not
        /// stopped when the next query asks.
        fn stopping_into(state: &str, after_stop: &str) -> Self {
            Self::build(state, 0, "RUNNING", after_stop, &[])
        }

        /// [`ScStandIn::install`], with `sc.exe <verb>` answering as real sc.exe
        /// does when Windows refuses it: `[SC] <call> FAILED <code>:`, a
        /// blank line and `message`, exit status `code`, and the service's
        /// state left as it was.
        fn refusing(state: &str, verb: &str, code: i32, message: &str) -> Self {
            let stdout = Self::failed_line(verb, code, message);
            Self::build(state, 0, "RUNNING", "STOPPED", &[(verb, code, &stdout, "")])
        }

        /// The text real sc.exe prints for `sc.exe <verb>` failing with `code`.
        fn failed_line(verb: &str, code: i32, message: &str) -> String {
            let call = match verb {
                "start" => "StartService",
                "delete" => "DeleteService",
                "config" => "ChangeServiceConfig",
                "create" => "CreateService",
                "query" | "queryex" => QUERY_FAILED_CALL,
                _ => "ControlService",
            };
            format!("[SC] {call} FAILED {code}:\n\n{message}\n")
        }

        fn build(
            state: &str,
            config_exit: i32,
            after_start: &str,
            after_stop: &str,
            answers: &[ScAnswer<'_>],
        ) -> Self {
            Self::build_with(state, config_exit, after_start, after_stop, answers, &[])
        }

        /// [`ScStandIn::build`], with `once`: verbs each answered as given
        /// the first time they are run, in order, ahead of `answers` and the
        /// state, and never again.
        fn build_with(
            state: &str,
            config_exit: i32,
            after_start: &str,
            after_stop: &str,
            answers: &[ScAnswer<'_>],
            once: &[ScAnswer<'_>],
        ) -> Self {
            let dir = tempfile::TempDir::new().unwrap();
            let d = dir.path().display();
            std::fs::write(dir.path().join("state"), state).unwrap();
            let pid = if state.starts_with("RUNNING") || state.starts_with("STOP_PENDING") {
                "100"
            } else {
                "0"
            };
            std::fs::write(dir.path().join("pid"), pid).unwrap();
            let mut answered = String::new();
            for (n, (verb, exit, stdout, stderr)) in once.iter().enumerate() {
                std::fs::write(dir.path().join(format!("once{n}.out")), stdout).unwrap();
                std::fs::write(dir.path().join(format!("once{n}.err")), stderr).unwrap();
                answered.push_str(&format!(
                    "if [ \"$1\" = {verb} ] && [ ! -e '{d}/once{n}.used' ]; then : > '{d}/once{n}.used'; cat '{d}/once{n}.out'; cat '{d}/once{n}.err' >&2; exit {exit}; fi\n"
                ));
            }
            for (n, (verb, exit, stdout, stderr)) in answers.iter().enumerate() {
                std::fs::write(dir.path().join(format!("{n}.out")), stdout).unwrap();
                std::fs::write(dir.path().join(format!("{n}.err")), stderr).unwrap();
                answered.push_str(&format!(
                    "if [ \"$1\" = {verb} ]; then cat '{d}/{n}.out'; cat '{d}/{n}.err' >&2; exit {exit}; fi\n"
                ));
            }
            let script = format!(
                "#!/bin/sh\n\
                 D='{d}'\n\
                 printf '%s\\n' \"$*\" >> '{d}/argv.log'\n\
                 if [ -e \"{d}/hang-$1\" ]; then rm \"{d}/hang-$1\"; exec sleep 30; fi\n\
                 {answered}\
                 state=$(cat '{d}/state')\n\
                 fail() {{ printf '[SC] %s FAILED %s:\\n\\n%s\\n' \"$1\" \"$2\" \"$3\"; exit $(($2 % 256)); }}\n\
                 if [ -e \"{d}/fail-$1\" ]; then rm \"{d}/fail-$1\"; fail {QUERY_FAILED_CALL} 5 'Access is denied.'; fi\n\
                 if [ \"$state\" = absent ] && [ \"$1\" != create ]; then\n\
                   case \"$1\" in query|queryex) call={QUERY_FAILED_CALL} ;; *) call=OpenService ;; esac\n\
                   fail \"$call\" 1060 'The specified service does not exist as an installed service.'\n\
                 fi\n\
                 case \"$1\" in\n\
                 query|queryex)\n\
                   case \"$state\" in UNREADABLE) fail {QUERY_FAILED_CALL} 5 'Access is denied.' ;; HANG) exec sleep 30 ;; esac\n\
                   word=$(sed -n 1p '{d}/state')\n\
                   case \"$word\" in STOPPED) n=1 ;; START_PENDING) n=2 ;; STOP_PENDING) n=3 ;; RUNNING) n=4 ;; CONTINUE_PENDING) n=5 ;; PAUSE_PENDING) n=6 ;; PAUSED) n=7 ;; *) n=0 ;; esac\n\
                   case \"$word\" in RUNNING) accepts='(STOPPABLE, NOT_PAUSABLE, ACCEPTS_SHUTDOWN)' ;; *) accepts='(NOT_STOPPABLE, NOT_PAUSABLE, IGNORES_SHUTDOWN)' ;; esac\n\
                   w32=$(sed -n 's/^ *WIN32_EXIT_CODE *: *//p' '{d}/state'); [ -n \"$w32\" ] || w32='0  (0x0)'\n\
                   svc=$(sed -n 's/^ *SERVICE_EXIT_CODE *: *//p' '{d}/state'); [ -n \"$svc\" ] || svc='0  (0x0)'\n\
                   printf 'SERVICE_NAME: cfgd \\n        TYPE               : 10  WIN32_OWN_PROCESS  \\n        STATE              : %s  %s \\n                                %s\\n        WIN32_EXIT_CODE    : %s\\n        SERVICE_EXIT_CODE  : %s\\n        CHECKPOINT         : 0x0\\n        WAIT_HINT          : 0x0\\n' \"$n\" \"$word\" \"$accepts\" \"$w32\" \"$svc\"\n\
                   pid=$(cat '{d}/pid')\n\
                   if [ \"$1\" = queryex ]; then\n\
                     if [ -n \"$pid\" ]; then printf '        PID                : %s\\n' \"$pid\"; fi\n\
                     printf '        FLAGS              : \\n'\n\
                   fi ;;\n\
                 create) printf STOPPED > '{d}/state'; printf '[SC] CreateService SUCCESS\\n' ;;\n\
                 config)\n\
                   if [ {config_exit} -ne 0 ]; then\n\
                     printf '[SC] ChangeServiceConfig FAILED 5:\\n\\nAccess is denied.\\n'\n\
                     exit {config_exit}\n\
                   fi\n\
                   printf '[SC] ChangeServiceConfig SUCCESS\\n'\n\
                   if [ -e '{d}/on-config' ]; then . '{d}/on-config'; fi ;;\n\
                 stop)\n\
                   case \"$state\" in STOPPED*) fail ControlService 1062 'The service has not been started.' ;; esac\n\
                   printf '%s' '{after_stop}' > '{d}/state'\n\
                   case '{after_stop}' in STOPPED*) printf 0 > '{d}/pid' ;; esac ;;\n\
                 start)\n\
                   case \"$state\" in RUNNING*) fail StartService 1056 'An instance of the service is already running.' ;; esac\n\
                   case \"$state\" in STOP_PENDING*) fail StartService 1061 'The service cannot accept control messages at this time.' ;; esac\n\
                   printf '%s' '{after_start}' > '{d}/state'; printf 200 > '{d}/pid' ;;\n\
                 delete) printf absent > '{d}/state'; printf '[SC] DeleteService SUCCESS\\n' ;;\n\
                 esac\n"
            );
            let bin = dir.path().join("sc");
            std::fs::write(&bin, script).unwrap();
            crate::set_file_permissions(&bin, 0o755).unwrap();
            let lock = crate::test_helpers::path_env_mutation_guard();
            let seam =
                crate::test_helpers::EnvVarGuard::set(crate::SC_BIN_ENV, &bin.to_string_lossy());
            Self {
                dir,
                _seam: seam,
                _lock: lock,
            }
        }

        /// Have the next `sc.exe <verb>` print nothing and not answer for 30
        /// seconds, once.
        fn hang_once(&self, verb: &str) {
            std::fs::write(self.dir.path().join(format!("hang-{verb}")), "").unwrap();
        }

        /// Have every successful `sc.exe config` run `lines` (shell, `$D` the
        /// stand-in's directory) after it answers.
        fn on_config(&self, lines: &str) {
            std::fs::write(self.dir.path().join("on-config"), lines).unwrap();
        }

        fn argv(&self) -> Vec<String> {
            // absent-file-ok: a stand-in nothing ran never wrote its log
            std::fs::read_to_string(self.dir.path().join("argv.log"))
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect()
        }

        /// What `sc.exe stop cfgd` answers, as the production code reads it.
        fn stop_output(&self) -> std::process::Output {
            crate::command_output(crate::sc_cmd().args(["stop", "cfgd"])).expect("sc runs")
        }
    }

    #[cfg(unix)]
    const BIN_ARGS: &str = "cfgd.exe daemon service";

    /// How long a test waits for a stop or start that the stand-in never
    /// finishes.
    #[cfg(unix)]
    const SHORT_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

    #[cfg(unix)]
    fn registration(verb: &str) -> String {
        std::iter::once(verb)
            .chain(std::iter::once("cfgd"))
            .chain(service_registration_args(BIN_ARGS))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The role, subject and detail of each line, for comparing notes.
    fn lines_of(
        notes: &[super::super::ServiceNote],
    ) -> Vec<(crate::output::Role, &str, Option<&str>)> {
        notes
            .iter()
            .map(|n| (n.role, n.subject.as_str(), n.detail.as_deref()))
            .collect()
    }

    /// A start after which `sc.exe query` answers STOPPED ends the wait at that
    /// first query, with the exit code the service stopped with: the
    /// service-specific code when `WIN32_EXIT_CODE` is 1066, the Win32 code
    /// otherwise (0 for a service that stopped cleanly, as real sc.exe
    /// prints it).
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_start_that_stops_ends_the_wait_with_the_exit_code_it_stopped_with() {
        for (after_start, exit_code) in [
            (
                "STOPPED\n        WIN32_EXIT_CODE    : 1066  (0x42a)\n        SERVICE_EXIT_CODE  : 1  (0x1)",
                Some(1),
            ),
            (
                "STOPPED\n        WIN32_EXIT_CODE    : 1067  (0x42b)\n        SERVICE_EXIT_CODE  : 0  (0x0)",
                Some(1067),
            ),
            ("STOPPED", Some(0)),
        ] {
            let sc = ScStandIn::starting_into("STOPPED", 0, after_start);

            let start = start_windows_service(None, false);

            assert_eq!(
                start,
                WindowsStart::Stopped {
                    exit_code,
                    start: None
                },
                "{after_start}"
            );
            assert_eq!(sc.argv(), ["start cfgd", "query cfgd"], "{after_start}");
        }
    }

    /// A start the service answers neither RUNNING nor STOPPED to is waited
    /// on to the end of the timeout, asking at every poll.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_start_that_settles_in_neither_state_times_out() {
        let sc = ScStandIn::starting_into("STOPPED", 0, "START_PENDING");

        let start = start_windows_service_within(SHORT_WAIT, None, false);

        assert_eq!(start, WindowsStart::TimedOut { start: None });
        let queries = sc
            .argv()
            .iter()
            .filter(|line| *line == "query cfgd")
            .count();
        assert!(queries >= 2, "polled {queries} times: {:?}", sc.argv());
    }

    /// The 1058 refusal real sc.exe prints for a disabled service, and the
    /// one line it becomes.
    #[cfg(unix)]
    const DISABLED_MESSAGE: &str = "The service cannot be started, either because it is disabled or because it has no enabled devices associated with it.";

    /// A start Windows refuses (1058, the service is disabled) is not polled:
    /// the query would answer STOPPED with the previous run's exit code. Off
    /// Windows the reason is sc's own FAILED line and the message under it.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_start_windows_refuses_is_not_polled_and_carries_scs_own_line() {
        let sc = ScStandIn::refusing(
            "STOPPED\n        WIN32_EXIT_CODE    : 1066  (0x42a)\n        SERVICE_EXIT_CODE  : 1  (0x1)",
            "start",
            1058,
            DISABLED_MESSAGE,
        );

        let start = start_windows_service(None, false);

        assert_eq!(
            start,
            WindowsStart::Refused {
                reason: format!("[SC] StartService FAILED 1058:\n{DISABLED_MESSAGE}"),
            }
        );
        assert_eq!(sc.argv(), ["start cfgd"]);
    }

    /// A start sc answers with 1056 (already running) is waited on as ever,
    /// and the running service reports RUNNING.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_start_of_a_service_already_running_reports_it_running() {
        let sc = ScStandIn::install("RUNNING", 0);

        let start = start_windows_service(None, false);

        assert_eq!(start, WindowsStart::Running);
        assert_eq!(sc.argv(), ["start cfgd", "query cfgd"]);
    }

    /// An sc.exe that cannot be run, with no failed stop before it, is a
    /// start Windows was never asked for: its own ending, carrying why, which
    /// is not a refusal, so the boot start still stands.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_start_whose_sc_cannot_be_run_is_not_asked_and_carries_why() {
        let sc = ScStandIn::install("STOPPED", 0);
        std::fs::remove_file(sc.dir.path().join("sc")).unwrap();

        let start = start_windows_service(None, false);

        assert!(
            matches!(&start, WindowsStart::NotRun { reason, timed_out: false } if reason.starts_with("sc.exe start could not be run: ")),
            "{start:?}"
        );
        let report = windows_start_report(start);
        assert!(!report.started && !report.refused && !report.running_previous);
        assert_eq!(
            report
                .notes
                .iter()
                .map(|n| (n.role, n.subject.as_str(), n.remedy))
                .collect::<Vec<_>>(),
            [
                (
                    crate::output::Role::Warn,
                    "Could not ask Windows to start the cfgd service",
                    false
                ),
                (
                    crate::output::Role::Info,
                    "Start it with `sc.exe start cfgd`",
                    true
                ),
            ]
        );
    }

    /// After a stop the install could not finish, an sc.exe that cannot be
    /// run for the start cannot answer the query that would say where the
    /// earlier process is either: the start's ending is the unreadable one,
    /// carrying why, and nothing claims the service is on either command
    /// line.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_start_whose_sc_cannot_be_run_after_a_failed_stop_cannot_say_where_the_service_is() {
        let sc = ScStandIn::install("RUNNING", 0);
        std::fs::remove_file(sc.dir.path().join("sc")).unwrap();
        let refused = FailedStop {
            stop: WindowsStop::Refused {
                reason: "error 1052: not valid".to_string(),
            },
            previous_pid: Some(100),
        };

        let start = start_windows_service(Some(&refused), false);

        assert!(
            matches!(&start, WindowsStart::Unreadable { reason } if reason.starts_with("sc.exe queryex could not be run: ")),
            "{start:?}"
        );
        let report = windows_start_report(start);
        assert!(!report.started && !report.refused && !report.running_previous);
    }

    /// Every line a start report holds, its hint included, as the reader
    /// sees it.
    #[cfg(unix)]
    fn rendered(notes: &[super::super::ServiceNote]) -> String {
        let (printer, buf) = crate::output::Printer::for_test_at(crate::output::Verbosity::Normal);
        printer.emit(
            notes
                .iter()
                .fold(crate::output::Doc::new(), |doc, note| note.render(doc)),
        );
        drop(printer);
        crate::test_helpers::captured_text(&buf)
    }

    /// A reinstall whose stop Windows refuses, driven through the install and
    /// then the start: the stop warns with why and waits on nothing, the
    /// start meets the old process still running (`sc.exe start` answers 1056),
    /// one `sc.exe query` answers RUNNING, and the report says the service is still on its
    /// previous command line and that the new one takes effect when the
    /// service next starts. It names no command: the stop it would name was
    /// just refused. Not a refused start, so the boot start still stands.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_reinstall_whose_stop_windows_refuses_reports_the_service_still_on_its_previous_command_line()
     {
        let invalid = "The requested control is not valid for this service.";
        let sc = ScStandIn::refusing("RUNNING", "stop", 1052, invalid);

        let registered = register_windows_service(BIN_ARGS).expect("the config succeeds");
        let start = start_windows_service(
            registered.failed_stop.as_ref(),
            registered.registration_unconfirmed,
        );

        let detail = format!("[SC] ControlService FAILED 1052:\n{invalid}");
        let refused = WindowsStop::Refused {
            reason: detail.clone(),
        };
        assert_eq!(
            lines_of(&registered.notes),
            [(
                crate::output::Role::Warn,
                "Windows refused to stop the cfgd service",
                Some(detail.as_str())
            )]
        );
        assert_eq!(
            registered.failed_stop,
            Some(FailedStop {
                stop: refused,
                previous_pid: Some(100)
            })
        );
        assert_eq!(
            start,
            WindowsStart::StillOnPrevious {
                stopping: false,
                start: None
            }
        );
        assert_eq!(
            sc.argv(),
            [
                "queryex cfgd",
                &registration("config"),
                "queryex cfgd",
                "stop cfgd",
                "start cfgd",
                "queryex cfgd"
            ]
        );
        let report = windows_start_report(start);
        assert!(!report.started && !report.refused && report.running_previous);
        assert_eq!(
            rendered(&registered.notes) + &rendered(&report.notes),
            format!(
                "⚠ Windows refused to stop the cfgd service — [SC] ControlService FAILED 1052:\n  {invalid}\n\
                 ⚠ The cfgd service is still running its previous command line\n\
                 ◉ The new command line takes effect when the service next starts, as it does when Windows restarts\n"
            )
        );
    }

    /// A refused stop followed by a refused start (error 5) while `sc.exe query`
    /// still answers RUNNING: the start's answer rides on the
    /// still-on-previous line, and nothing calls it a start Windows refused.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_refused_stop_then_a_refused_start_is_still_on_the_previous_command_line() {
        let refused = ScStandIn::failed_line("stop", 1052, "not valid");
        let denied = ScStandIn::failed_line("start", 5, "Access is denied.");
        let sc = ScStandIn::build(
            "RUNNING",
            0,
            "RUNNING",
            "STOPPED",
            &[("stop", 1052, &refused, ""), ("start", 5, &denied, "")],
        );

        let registered = register_windows_service(BIN_ARGS).expect("the config succeeds");
        let start = start_windows_service(
            registered.failed_stop.as_ref(),
            registered.registration_unconfirmed,
        );

        assert_eq!(
            start,
            WindowsStart::StillOnPrevious {
                stopping: false,
                start: Some(
                    "sc.exe start answered [SC] StartService FAILED 5:\nAccess is denied."
                        .to_string()
                ),
            }
        );
        assert_eq!(sc.argv().last().map(String::as_str), Some("queryex cfgd"));
        let report = windows_start_report(start);
        assert!(!report.started && !report.refused && report.running_previous);
        let text = rendered(&report.notes);
        assert!(!text.contains("refused to start"), "{text}");
        assert!(!text.contains(WINDOWS_SERVICE_RESTART), "{text}");
    }

    /// A reinstall whose stop is accepted but not done when the wait ends
    /// warns that the service did not stop in time. The service is still
    /// STOP_PENDING, so `sc.exe start` answers 1061 and `sc.exe query` answers
    /// STOP_PENDING; the report says it is still stopping on its previous
    /// command line, carries
    /// what `sc.exe start` answered, and points at `sc.exe query cfgd` and then
    /// `sc.exe start cfgd`. Not a refused start.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_reinstall_whose_stop_times_out_reports_the_service_still_on_its_previous_command_line() {
        let sc = ScStandIn::stopping_into("RUNNING", "STOP_PENDING");

        let registered =
            register_windows_service_within(BIN_ARGS, SHORT_WAIT, crate::COMMAND_TIMEOUT)
                .expect("the config succeeds");
        let start = start_windows_service(
            registered.failed_stop.as_ref(),
            registered.registration_unconfirmed,
        );

        assert_eq!(
            lines_of(&registered.notes),
            [(
                crate::output::Role::Warn,
                "The cfgd service did not stop within 1s",
                None
            )]
        );
        assert_eq!(
            registered.failed_stop,
            Some(FailedStop {
                stop: WindowsStop::TimedOut,
                previous_pid: Some(100)
            })
        );
        let answered = "sc.exe start answered [SC] StartService FAILED 1061:\n\
                        The service cannot accept control messages at this time.";
        assert_eq!(
            start,
            WindowsStart::StillOnPrevious {
                stopping: true,
                start: Some(answered.to_string()),
            }
        );
        assert_eq!(sc.argv().last().map(String::as_str), Some("queryex cfgd"));
        let report = windows_start_report(start);
        assert!(!report.started && !report.refused && report.running_previous);
        let [note] = report.notes.as_slice() else {
            panic!("one line: {:?}", report.notes);
        };
        assert_eq!(
            (note.role, note.subject.as_str(), note.detail.as_deref()),
            (
                crate::output::Role::Warn,
                "The cfgd service is still stopping on its previous command line",
                Some(answered)
            )
        );
        let hint = note.hint.as_ref().expect("a remedy hint");
        assert_eq!(hint.commands, ["sc.exe query cfgd", "sc.exe start cfgd"]);
        assert!(!hint.is_gated(), "a remedy no usageHints decision hides");
    }

    /// A reinstall whose stop is accepted, after which `sc.exe query` fails: the
    /// wait ends at that first failed query with its own line carrying why,
    /// and no timeout is claimed. A start that then succeeds runs the new
    /// command line.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_reinstall_whose_stop_wait_cannot_read_the_state_says_so_at_once() {
        let sc = ScStandIn::stopping_into("RUNNING", "UNREADABLE");

        let registered = register_windows_service(BIN_ARGS).expect("the config succeeds");

        let reason = "sc.exe query failed: [SC] EnumQueryServicesStatus:OpenService FAILED 5:\nAccess is denied.";
        assert_eq!(
            lines_of(&registered.notes),
            [(
                crate::output::Role::Warn,
                "Could not read whether the cfgd service stopped",
                Some(reason)
            )]
        );
        assert_eq!(
            registered.failed_stop,
            Some(FailedStop {
                stop: WindowsStop::Unreadable {
                    reason: reason.to_string()
                },
                previous_pid: Some(100)
            })
        );
        assert_eq!(
            sc.argv(),
            [
                "queryex cfgd",
                &registration("config"),
                "queryex cfgd",
                "stop cfgd",
                "query cfgd"
            ],
            "one failed query ends the wait"
        );
        assert_eq!(
            start_windows_service(
                registered.failed_stop.as_ref(),
                registered.registration_unconfirmed,
            ),
            WindowsStart::Running
        );
    }

    /// A start after which `sc.exe query` fails ends the wait at that first
    /// query with its own ending, carrying why, and a line naming
    /// `sc.exe query cfgd`.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_start_whose_wait_cannot_read_the_state_says_so_at_once() {
        let sc = ScStandIn::starting_into("STOPPED", 0, "UNREADABLE");

        let start = start_windows_service(None, false);

        let reason = "sc.exe query failed: [SC] EnumQueryServicesStatus:OpenService FAILED 5:\nAccess is denied.";
        assert_eq!(
            start,
            WindowsStart::Unreadable {
                reason: reason.to_string()
            }
        );
        assert_eq!(sc.argv(), ["start cfgd", "query cfgd"]);
        let report = windows_start_report(start);
        assert!(!report.started && !report.refused && !report.running_previous);
        assert_eq!(
            lines_of(&report.notes),
            [
                (
                    crate::output::Role::Warn,
                    "Could not read whether the cfgd service started",
                    Some(reason)
                ),
                (
                    crate::output::Role::Info,
                    "See whether it is running with `sc.exe query cfgd`",
                    None
                ),
            ]
        );
    }

    /// A service whose stop the install could not finish but that stopped by
    /// the time of the start is started as ever: `sc.exe start` succeeds, so the
    /// process that runs is the one on the new command line.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_service_that_stopped_after_a_failed_stop_is_started_onto_the_new_command_line() {
        let sc = ScStandIn::install("STOPPED", 0);

        let start = start_windows_service(
            Some(&FailedStop {
                stop: WindowsStop::TimedOut,
                previous_pid: Some(100),
            }),
            false,
        );

        assert_eq!(start, WindowsStart::Running);
        assert_eq!(sc.argv(), ["start cfgd", "query cfgd"]);
    }

    /// The first `sc.exe start` after a stop that did not finish, as the start
    /// matrix drives it.
    #[cfg(unix)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum FirstStart {
        /// 1061: the earlier process is still stopping.
        Busy,
        /// 1056: the earlier process is still running.
        AlreadyRunning,
        /// 1069: the account cannot log on.
        Logon,
        /// sc.exe did not answer within its two minutes.
        TimedOut,
        /// sc.exe could not be run.
        Unspawnable,
    }

    /// What `sc.exe queryex` answers after that start, and, once it answers
    /// STOPPED, what the second start does.
    #[cfg(unix)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ThenState {
        StoppedThenStarts,
        StoppedThenLogon,
        RunningSamePid,
        RunningNewPid,
        /// RUNNING, with no process id read before the stop.
        RunningNoPid,
        StopPending,
        Unreadable,
    }

    /// Whether real sc.exe can produce the pair: a 1069 (logon failure)
    /// comes only from a start of a stopped service, so the service it
    /// answers for is not RUNNING or STOP_PENDING afterwards.
    #[cfg(unix)]
    fn cell_is_real(first: FirstStart, then: ThenState) -> bool {
        !(first == FirstStart::Logon
            && matches!(
                then,
                ThenState::RunningSamePid
                    | ThenState::RunningNewPid
                    | ThenState::RunningNoPid
                    | ThenState::StopPending
            ))
    }

    /// The start after a stop that did not finish, cell by cell: {stop
    /// refused, stop timed out} × each way the first `sc.exe start` ends × each
    /// state `sc.exe queryex` answers after it, less the cells real sc.exe cannot
    /// produce ([`cell_is_real`]): 62 cells. The stop and the process id
    /// before it come from the real install against the stand-in; the state
    /// the earlier process leaves is written between the install and the
    /// start. Every first start goes through the real `sc.exe start` wiring: one
    /// sc.exe does not answer is the stand-in hanging once past a 1 second
    /// budget, and one that cannot be run is a spawn failed once. STOPPED
    /// starts the service again and settles it as a first start; RUNNING is
    /// judged by the process id; STOP_PENDING stays still stopping. The
    /// stop's warning is in every report, only the cells that still run the
    /// earlier process say "previous command line", and a service running
    /// under a process id nobody could compare names a stop only when Windows
    /// did not refuse the last one.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_start_after_a_failed_stop_settles_every_cell_from_sc_queryex() {
        const LOGON: &str = "The service did not start due to a logon failure.";
        const BUSY: &str = "The service cannot accept control messages at this time.";
        const ALREADY: &str = "An instance of the service is already running.";
        let logon = ScStandIn::failed_line("start", 1069, LOGON);
        let busy = ScStandIn::failed_line("start", 1061, BUSY);
        let already = ScStandIn::failed_line("start", 1056, ALREADY);
        let stop_refusal = ScStandIn::failed_line("stop", 1052, "not valid");
        let timed_out = "sc.exe start did not answer within 1s";
        let unspawnable = "sc.exe start could not be run: No such file or directory (os error 2)";

        let mut cells = 0;
        let mut failed_cells = Vec::new();
        for stop_refused in [true, false] {
            for first in [
                FirstStart::Busy,
                FirstStart::AlreadyRunning,
                FirstStart::Logon,
                FirstStart::TimedOut,
                FirstStart::Unspawnable,
            ] {
                for then in [
                    ThenState::StoppedThenStarts,
                    ThenState::StoppedThenLogon,
                    ThenState::RunningSamePid,
                    ThenState::RunningNewPid,
                    ThenState::RunningNoPid,
                    ThenState::StopPending,
                    ThenState::Unreadable,
                ] {
                    if !cell_is_real(first, then) {
                        continue;
                    }
                    cells += 1;
                    let case = format!("stop refused {stop_refused}, {first:?}, {then:?}");
                    let cell = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let mut answers: Vec<ScAnswer<'_>> = Vec::new();
                        if stop_refused {
                            answers.push(("stop", 1052, &stop_refusal, ""));
                        }
                        if then == ThenState::StoppedThenLogon {
                            answers.push(("start", 1069, &logon, ""));
                        }
                        let once: Vec<ScAnswer<'_>> = match first {
                            FirstStart::Busy => vec![("start", 1061, &busy, "")],
                            FirstStart::AlreadyRunning => vec![("start", 1056, &already, "")],
                            FirstStart::Logon => vec![("start", 1069, &logon, "")],
                            FirstStart::TimedOut | FirstStart::Unspawnable => Vec::new(),
                        };
                        let sc = ScStandIn::build_with(
                            "RUNNING",
                            0,
                            "RUNNING",
                            "STOP_PENDING",
                            &answers,
                            &once,
                        );
                        if then == ThenState::RunningNoPid {
                            std::fs::write(sc.dir.path().join("pid"), "").unwrap();
                        }

                        let registered = register_windows_service_within(
                            BIN_ARGS,
                            SHORT_WAIT,
                            crate::COMMAND_TIMEOUT,
                        )
                        .expect("the config succeeds");
                        let failed = registered.failed_stop.clone().expect(&case);
                        assert_eq!(
                            failed.stop,
                            if stop_refused {
                                WindowsStop::Refused {
                                    reason: "[SC] ControlService FAILED 1052:\nnot valid"
                                        .to_string(),
                                }
                            } else {
                                WindowsStop::TimedOut
                            },
                            "{case}"
                        );
                        assert_eq!(
                            failed.previous_pid,
                            (then != ThenState::RunningNoPid).then_some(100),
                            "{case}"
                        );
                        let (state, pid) = match then {
                            ThenState::StoppedThenStarts | ThenState::StoppedThenLogon => {
                                ("STOPPED", "0")
                            }
                            ThenState::RunningSamePid => ("RUNNING", "100"),
                            ThenState::RunningNewPid | ThenState::RunningNoPid => {
                                ("RUNNING", "300")
                            }
                            ThenState::StopPending => ("STOP_PENDING", "100"),
                            ThenState::Unreadable => ("UNREADABLE", ""),
                        };
                        std::fs::write(sc.dir.path().join("state"), state).unwrap();
                        std::fs::write(sc.dir.path().join("pid"), pid).unwrap();
                        match first {
                            FirstStart::TimedOut => sc.hang_once("start"),
                            FirstStart::Unspawnable => {
                                crate::test_helpers::fail_one_spawn_of(crate::SC_BIN_ENV, 0)
                            }
                            _ => {}
                        }
                        let before = sc.argv().len();

                        // Only the cell whose subject is sc.exe not answering gets a
                        // short sc.exe budget; every other cell gives each spawn the
                        // production budget, so a slow runner cannot turn it into a
                        // timeout. No cell waits for a transition to run out.
                        let sc_timeout = if first == FirstStart::TimedOut {
                            SHORT_WAIT
                        } else {
                            crate::COMMAND_TIMEOUT
                        };
                        let start = start_windows_service_answering(
                            super::super::SERVICE_TRANSITION_TIMEOUT,
                            sc_timeout,
                            Some(&failed),
                            false,
                        );

                        let detail = match first {
                            FirstStart::Busy => Some(format!(
                                "sc.exe start answered [SC] StartService FAILED 1061:\n{BUSY}"
                            )),
                            FirstStart::AlreadyRunning => None,
                            FirstStart::Logon => Some(format!(
                                "sc.exe start answered [SC] StartService FAILED 1069:\n{LOGON}"
                            )),
                            FirstStart::TimedOut => Some(timed_out.to_string()),
                            FirstStart::Unspawnable => Some(unspawnable.to_string()),
                        };
                        let expected = match then {
                            ThenState::StoppedThenStarts | ThenState::RunningNewPid => {
                                WindowsStart::Running
                            }
                            ThenState::StoppedThenLogon => WindowsStart::Refused {
                                reason: format!("[SC] StartService FAILED 1069:\n{LOGON}"),
                            },
                            ThenState::RunningSamePid => WindowsStart::StillOnPrevious {
                                stopping: false,
                                start: detail,
                            },
                            ThenState::RunningNoPid => WindowsStart::RunningUnconfirmed {
                                start: detail,
                                stop_refused,
                            },
                            ThenState::StopPending => WindowsStart::StillOnPrevious {
                                stopping: true,
                                start: detail,
                            },
                            ThenState::Unreadable => WindowsStart::Unreadable {
                                reason: "sc.exe queryex failed: [SC] EnumQueryServicesStatus:OpenService FAILED 5:\nAccess is denied."
                                    .to_string(),
                            },
                        };
                        assert_eq!(start, expected, "{case}");

                        let mut asked: Vec<&str> = Vec::new();
                        if first != FirstStart::Unspawnable {
                            asked.push("start cfgd");
                        }
                        asked.push("queryex cfgd");
                        match then {
                            ThenState::StoppedThenStarts => {
                                asked.extend(["start cfgd", "query cfgd"])
                            }
                            ThenState::StoppedThenLogon => asked.push("start cfgd"),
                            _ => {}
                        }
                        assert_eq!(sc.argv()[before..], asked, "{case}");

                        let report = windows_start_report(start);
                        let (started, running_previous, refused) = match then {
                            ThenState::StoppedThenStarts | ThenState::RunningNewPid => {
                                (true, false, false)
                            }
                            ThenState::StoppedThenLogon => (false, false, true),
                            ThenState::RunningSamePid | ThenState::StopPending => {
                                (false, true, false)
                            }
                            ThenState::RunningNoPid | ThenState::Unreadable => {
                                (false, false, false)
                            }
                        };
                        assert_eq!(
                            (report.started, report.running_previous, report.refused),
                            (started, running_previous, refused),
                            "{case}"
                        );
                        let text = rendered(&registered.notes) + &rendered(&report.notes);
                        let stop_warning = if stop_refused {
                            "Windows refused to stop the cfgd service"
                        } else {
                            "The cfgd service did not stop within 1s"
                        };
                        assert!(text.contains(stop_warning), "{case}: {text}");
                        assert_eq!(
                            text.contains("previous command line"),
                            running_previous,
                            "{case}: {text}"
                        );
                        assert_eq!(text.contains("refused to start"), refused, "{case}: {text}");
                        if then == ThenState::RunningNoPid {
                            assert_eq!(
                                text.contains(&format!("$ {WINDOWS_SERVICE_RESTART}\n")),
                                !stop_refused,
                                "{case}: {text}"
                            );
                            assert_eq!(
                                text.contains("next start at the latest"),
                                stop_refused,
                                "{case}: {text}"
                            );
                        }
                    }));
                    if cell.is_err() {
                        failed_cells.push(case);
                    }
                }
            }
        }
        assert_eq!(cells, 62);
        assert!(
            failed_cells.is_empty(),
            "{} of {cells} cells failed: {failed_cells:#?}",
            failed_cells.len()
        );
    }

    /// What real sc.exe printed for `sc.exe queryex w32time` on Windows
    /// Server (exit 0), byte for byte: trailing spaces, the accepted-controls
    /// line under `STATE`, and the empty `FLAGS` line.
    const QUERYEX_W32TIME_RUNNING: &str = "SERVICE_NAME: w32time \n        TYPE               : 30  WIN32  \n        STATE              : 4  RUNNING \n                                (STOPPABLE, NOT_PAUSABLE, ACCEPTS_SHUTDOWN)\n        WIN32_EXIT_CODE    : 0  (0x0)\n        SERVICE_EXIT_CODE  : 0  (0x0)\n        CHECKPOINT         : 0x0\n        WAIT_HINT          : 0x0\n        PID                : 2176\n        FLAGS              : \n";

    /// The same block for a stopped service: state 1, the exit code it
    /// stopped with, and `PID : 0`.
    const QUERYEX_STOPPED: &str = "SERVICE_NAME: cfgd \n        TYPE               : 10  WIN32_OWN_PROCESS  \n        STATE              : 1  STOPPED \n                                (NOT_STOPPABLE, NOT_PAUSABLE, IGNORES_SHUTDOWN)\n        WIN32_EXIT_CODE    : 1077  (0x435)\n        SERVICE_EXIT_CODE  : 0  (0x0)\n        CHECKPOINT         : 0x0\n        WAIT_HINT          : 0x0\n        PID                : 0\n        FLAGS              : \n";

    /// The verbatim blocks through the parser alone, on every host.
    #[test]
    fn a_verbatim_queryex_block_parses_to_its_state_and_process_id() {
        assert_eq!(
            sc_state_of(QUERYEX_W32TIME_RUNNING.trim()),
            ScState::Running
        );
        assert_eq!(sc_query_code(QUERYEX_W32TIME_RUNNING, "PID"), Some(2176));
        assert_eq!(
            sc_state_of(QUERYEX_STOPPED.trim()),
            ScState::Stopped {
                exit_code: Some(1077)
            }
        );
        assert_eq!(sc_query_code(QUERYEX_STOPPED, "PID"), Some(0));
    }

    /// The `sc.exe query cfgd` block real sc.exe prints for state `n` `word`.
    #[cfg(unix)]
    fn query_block(n: u32, word: &str) -> String {
        format!(
            "SERVICE_NAME: cfgd \n        TYPE               : 10  WIN32_OWN_PROCESS  \n        STATE              : {n}  {word} \n                                (NOT_STOPPABLE, NOT_PAUSABLE, IGNORES_SHUTDOWN)\n        WIN32_EXIT_CODE    : 0  (0x0)\n        SERVICE_EXIT_CODE  : 0  (0x0)\n        CHECKPOINT         : 0x0\n        WAIT_HINT          : 0x0\n"
        )
    }

    /// The verbatim `sc.exe queryex` blocks read through the real query and
    /// parser: RUNNING under process id 2176, and STOPPED with its exit code
    /// under process id 0. The stand-in prints the same shape.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_verbatim_queryex_block_reads_its_state_and_process_id() {
        for (block, state, pid) in [
            (QUERYEX_W32TIME_RUNNING, ScState::Running, Some(2176)),
            (
                QUERYEX_STOPPED,
                ScState::Stopped {
                    exit_code: Some(1077),
                },
                Some(0),
            ),
        ] {
            let _sc = ScStandIn::build(
                "RUNNING",
                0,
                "RUNNING",
                "STOPPED",
                &[("queryex", 0, block, "")],
            );
            assert_eq!(
                queried_service("queryex", crate::COMMAND_TIMEOUT),
                Ok(ScQuery { state, pid }),
                "{block}"
            );
        }
        let sc = ScStandIn::install("RUNNING", 0);
        let printed =
            crate::command_output(crate::sc_cmd().args(["queryex", "cfgd"])).expect("sc runs");
        let printed = String::from_utf8_lossy(&printed.stdout).into_owned();
        assert_eq!(
            printed,
            QUERYEX_W32TIME_RUNNING
                .replace("w32time", "cfgd")
                .replace("30  WIN32  ", "10  WIN32_OWN_PROCESS  ")
                .replace(": 2176", ": 100"),
            "the stand-in prints the real block shape"
        );
        drop(sc);
    }

    /// With no stop before it, a first `sc.exe start` answering 1061 (the
    /// service cannot take the control right now, a passing state) is no
    /// refusal: the start wait reads the state, here START_PENDING and then
    /// RUNNING, which is a started service. One that stays STOP_PENDING
    /// times out as any start does and keeps the boot start, and its report
    /// says the service is not yet running with what `sc.exe start` answered, and
    /// where to find out why.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_first_start_answering_1061_is_waited_on_and_never_refused() {
        let busy = ScStandIn::failed_line(
            "start",
            1061,
            "The service cannot accept control messages at this time.",
        );
        let starting = query_block(2, "START_PENDING");
        let sc = ScStandIn::build_with(
            "RUNNING",
            0,
            "RUNNING",
            "STOPPED",
            &[],
            &[("start", 1061, &busy, ""), ("query", 0, &starting, "")],
        );
        let start = start_windows_service(None, false);
        assert_eq!(start, WindowsStart::Running);
        assert_eq!(sc.argv(), ["start cfgd", "query cfgd", "query cfgd"]);
        let report = windows_start_report(start);
        assert!(report.started && !report.refused);
        drop(sc);

        let sc = ScStandIn::install("STOP_PENDING", 0);
        let start = start_windows_service_within(SHORT_WAIT, None, false);
        let answered = "sc.exe start answered [SC] StartService FAILED 1061:\n\
                        The service cannot accept control messages at this time.";
        assert_eq!(
            start,
            WindowsStart::TimedOut {
                start: Some(answered.to_string())
            }
        );
        assert_eq!(sc.argv()[0], "start cfgd");
        let report = windows_start_report(start);
        assert!(!report.started && !report.refused && !report.running_previous);
        assert_eq!(
            report
                .notes
                .iter()
                .map(|n| (n.role, n.subject.as_str(), n.detail.as_deref(), n.remedy))
                .collect::<Vec<_>>(),
            [
                (
                    crate::output::Role::Warn,
                    "The cfgd service is not yet running",
                    Some(answered),
                    false
                ),
                (
                    crate::output::Role::Info,
                    "Find out why it is not running with `sc.exe query cfgd` and the service log",
                    None,
                    true
                ),
            ]
        );
    }

    /// A first `sc.exe start` answering 1061 or 1056, whose wait then reads
    /// STOPPED, is a run cfgd's own start did not begin: the report says the
    /// service stopped with its exit code, carries what `sc.exe start` answered,
    /// and never says cfgd started it. A start that succeeded and then
    /// stopped keeps the "Started" wording.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_passing_start_answer_that_then_stops_is_not_reported_as_started() {
        let stopped = query_block(1, "STOPPED")
            .replace(
                "WIN32_EXIT_CODE    : 0  (0x0)",
                "WIN32_EXIT_CODE    : 1066  (0x42a)",
            )
            .replace(
                "SERVICE_EXIT_CODE  : 0  (0x0)",
                "SERVICE_EXIT_CODE  : 4  (0x4)",
            );
        // The stand-in answers the start from its state (STOP_PENDING gives
        // 1061, RUNNING 1056), and the query after it finds the process gone.
        for (state, code, message) in [
            (
                "STOP_PENDING",
                1061,
                "The service cannot accept control messages at this time.",
            ),
            (
                "RUNNING",
                1056,
                "An instance of the service is already running.",
            ),
        ] {
            let sc = ScStandIn::build_with(
                state,
                0,
                "RUNNING",
                "STOPPED",
                &[],
                &[("query", 0, &stopped, "")],
            );

            let start = start_windows_service(None, false);

            let answered =
                format!("sc.exe start answered [SC] StartService FAILED {code}:\n{message}");
            assert_eq!(
                start,
                WindowsStart::Stopped {
                    exit_code: Some(4),
                    start: Some(answered.clone())
                },
                "{code}"
            );
            assert_eq!(sc.argv(), ["start cfgd", "query cfgd"], "{code}");
            let report = windows_start_report(start);
            assert!(!report.started && !report.refused, "{code}");
            assert_eq!(
                lines_of(&report.notes),
                [
                    (
                        crate::output::Role::Warn,
                        "The cfgd service stopped with exit code 4",
                        Some(answered.as_str())
                    ),
                    (
                        crate::output::Role::Info,
                        "Find out why it stopped with `sc.exe query cfgd` and the service log",
                        None
                    ),
                ],
                "{code}"
            );
            assert!(!rendered(&report.notes).contains("Started"), "{code}");
        }

        let none = windows_start_report(WindowsStart::Stopped {
            exit_code: None,
            start: Some("sc.exe start answered x".to_string()),
        });
        assert_eq!(none.notes[0].subject, "The cfgd service stopped");
    }

    /// After a failed stop, a first start answering 1056 and an `sc.exe queryex`
    /// answering STOPPED start the service a second time, and that second
    /// start is settled as a first start: 1061 or 1056 is waited on (RUNNING
    /// here), one that cannot be spawned is not a refusal, and one that
    /// starts and stops reports the exit code. None is a refused start.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_second_start_after_a_stopped_read_is_settled_as_a_first_start() {
        let already = ScStandIn::failed_line(
            "start",
            1056,
            "An instance of the service is already running.",
        );
        let busy = ScStandIn::failed_line(
            "start",
            1061,
            "The service cannot accept control messages at this time.",
        );
        let running = query_block(4, "RUNNING");
        let refused_stop = ScStandIn::failed_line("stop", 1052, "not valid");
        let stopped_with_3 = "STOPPED\n        WIN32_EXIT_CODE    : 1066  (0x42a)\n        SERVICE_EXIT_CODE  : 3  (0x3)";
        for second in ["1061", "1056", "unspawnable", "starts and stops"] {
            let mut once: Vec<ScAnswer<'_>> = vec![("start", 1056, &already, "")];
            match second {
                "1061" => once.extend([
                    ("start", 1061, &busy[..], ""),
                    ("query", 0, &running[..], ""),
                ]),
                "1056" => once.extend([
                    ("start", 1056, &already[..], ""),
                    ("query", 0, &running[..], ""),
                ]),
                _ => {}
            }
            let sc = ScStandIn::build_with(
                "RUNNING",
                0,
                stopped_with_3,
                "STOPPED",
                &[("stop", 1052, &refused_stop, "")],
                &once,
            );
            let registered = register_windows_service(BIN_ARGS).expect("the config succeeds");
            let failed = registered.failed_stop.expect("a refused stop");
            std::fs::write(sc.dir.path().join("state"), "STOPPED").unwrap();
            std::fs::write(sc.dir.path().join("pid"), "0").unwrap();
            if second == "unspawnable" {
                crate::test_helpers::fail_one_spawn_of(crate::SC_BIN_ENV, 2);
            }
            let before = sc.argv().len();

            let start = start_windows_service(Some(&failed), false);

            let (expected, asked): (WindowsStart, &[&str]) = match second {
                "1061" | "1056" => (
                    WindowsStart::Running,
                    &["start cfgd", "queryex cfgd", "start cfgd", "query cfgd"],
                ),
                "unspawnable" => (
                    WindowsStart::NotRun {
                        reason:
                            "sc.exe start could not be run: No such file or directory (os error 2)"
                                .to_string(),
                        timed_out: false,
                    },
                    &["start cfgd", "queryex cfgd"],
                ),
                _ => (
                    WindowsStart::Stopped {
                        exit_code: Some(3),
                        start: None,
                    },
                    &["start cfgd", "queryex cfgd", "start cfgd", "query cfgd"],
                ),
            };
            assert_eq!(start, expected, "{second}");
            assert_eq!(sc.argv()[before..], *asked, "{second}");
            assert!(!windows_start_report(start).refused, "{second}");
        }
    }

    /// After a failed stop, an `sc.exe queryex` answering START_PENDING under a
    /// process id other than the one before the stop is the new command line
    /// starting: the start wait reads RUNNING and the service is started.
    /// Under the same process id, with no process id, or with none read
    /// before the stop, what the start did stays unknown.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn start_pending_after_a_failed_stop_joins_the_start_wait_only_under_a_new_process_id() {
        let already = ScStandIn::failed_line(
            "start",
            1056,
            "An instance of the service is already running.",
        );
        let refused_stop = ScStandIn::failed_line("stop", 1052, "not valid");
        let running = query_block(4, "RUNNING");
        for (before_pid, pid, started) in [
            ("100", "300", true),
            ("100", "100", false),
            ("100", "", false),
            ("", "300", false),
        ] {
            let case = format!("before {before_pid:?}, after {pid:?}");
            let sc = ScStandIn::build_with(
                "RUNNING",
                0,
                "RUNNING",
                "STOPPED",
                &[("stop", 1052, &refused_stop, "")],
                &[("start", 1056, &already, ""), ("query", 0, &running, "")],
            );
            std::fs::write(sc.dir.path().join("pid"), before_pid).unwrap();
            let registered = register_windows_service(BIN_ARGS).expect("the config succeeds");
            let failed = registered.failed_stop.expect("a refused stop");
            assert_eq!(failed.previous_pid, before_pid.parse().ok(), "{case}");
            std::fs::write(sc.dir.path().join("state"), "START_PENDING").unwrap();
            std::fs::write(sc.dir.path().join("pid"), pid).unwrap();
            let before = sc.argv().len();

            let start = start_windows_service(Some(&failed), false);

            if started {
                assert_eq!(start, WindowsStart::Running, "{case}");
                assert_eq!(
                    sc.argv()[before..],
                    ["start cfgd", "queryex cfgd", "query cfgd"],
                    "{case}"
                );
            } else {
                assert_eq!(
                    start,
                    WindowsStart::Unreadable {
                        reason: "sc.exe queryex answered the state START_PENDING".to_string()
                    },
                    "{case}"
                );
                assert_eq!(
                    sc.argv()[before..],
                    ["start cfgd", "queryex cfgd"],
                    "{case}"
                );
            }
        }
    }

    /// A process id read before the stop and none read after it (an
    /// `sc.exe queryex` answering RUNNING with no `PID` line) leaves the command
    /// line unknown. After a refused stop the report names no stop and says
    /// the new command line is in effect from the next start at the latest;
    /// after a stop that timed out it names [`WINDOWS_SERVICE_RESTART`].
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_process_id_known_before_the_stop_and_unread_after_it_is_unconfirmed() {
        let already = ScStandIn::failed_line(
            "start",
            1056,
            "An instance of the service is already running.",
        );
        let refused_stop = ScStandIn::failed_line("stop", 1052, "not valid");
        for stop_refused in [true, false] {
            let answers: Vec<ScAnswer<'_>> = if stop_refused {
                vec![("stop", 1052, &refused_stop, "")]
            } else {
                Vec::new()
            };
            let sc = ScStandIn::build_with(
                "RUNNING",
                0,
                "RUNNING",
                "STOP_PENDING",
                &answers,
                &[("start", 1056, &already, "")],
            );
            let registered =
                register_windows_service_within(BIN_ARGS, SHORT_WAIT, crate::COMMAND_TIMEOUT)
                    .expect("the config succeeds");
            let failed = registered.failed_stop.expect("a failed stop");
            assert_eq!(failed.previous_pid, Some(100));
            std::fs::write(sc.dir.path().join("state"), "RUNNING").unwrap();
            std::fs::write(sc.dir.path().join("pid"), "").unwrap();

            let start = start_windows_service(Some(&failed), false);

            assert_eq!(
                start,
                WindowsStart::RunningUnconfirmed {
                    start: None,
                    stop_refused
                }
            );
            let report = windows_start_report(start);
            assert!(!report.started && !report.running_previous && !report.refused);
            let text = rendered(&report.notes);
            assert_eq!(
                text.contains(WINDOWS_SERVICE_RESTART),
                !stop_refused,
                "{text}"
            );
            assert_eq!(
                text.contains("next start at the latest"),
                stop_refused,
                "{text}"
            );
        }
    }

    /// A process id both `sc.exe queryex` reads answer, the one before `sc.exe config`
    /// and the one after it, is the earlier process: a stop Windows refuses
    /// keeps it as the previous process id, and the reinstall asks sc.exe for
    /// exactly the read, the registration, the second read and the stop.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_process_id_both_reads_answer_is_the_previous_one() {
        let sc = ScStandIn::refusing("RUNNING", "stop", 1052, "not valid");

        let registered = register_windows_service(BIN_ARGS).expect("the config succeeds");

        assert_eq!(
            registered.failed_stop,
            Some(FailedStop {
                stop: WindowsStop::Refused {
                    reason: "[SC] ControlService FAILED 1052:\nnot valid".to_string()
                },
                previous_pid: Some(100),
            })
        );
        assert_eq!(
            sc.argv(),
            [
                "queryex cfgd",
                &registration("config"),
                "queryex cfgd",
                "stop cfgd"
            ]
        );
    }

    /// A process the service manager starts between the two reads (here,
    /// while `sc.exe config` runs) answers a process id the first read did not,
    /// or none, so it is never kept as the previous process: after the
    /// refused stop and a start answering 1056, `sc.exe queryex` reading RUNNING
    /// under that process id is a service running on a command line nobody
    /// can name, and nothing reports it still on its previous one. The same
    /// holds when the first read found the service stopped and the second
    /// finds it running.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_process_started_between_the_reads_is_never_taken_for_the_previous_one() {
        for (first, after_config) in [
            ("RUNNING", "printf 300 > \"$D/pid\""),
            ("RUNNING", ": > \"$D/pid\""),
            (
                "STOPPED",
                "printf RUNNING > \"$D/state\"; printf 300 > \"$D/pid\"",
            ),
        ] {
            let case = format!("{first}, then {after_config}");
            let sc = ScStandIn::refusing(first, "stop", 1052, "not valid");
            sc.on_config(after_config);

            let registered = register_windows_service(BIN_ARGS).expect("the config succeeds");
            let failed = registered.failed_stop.clone().expect(&case);
            assert_eq!(failed.previous_pid, None, "{case}");
            assert_eq!(
                sc.argv(),
                [
                    "queryex cfgd",
                    &registration("config"),
                    "queryex cfgd",
                    "stop cfgd"
                ],
                "{case}"
            );
            std::fs::write(sc.dir.path().join("pid"), "300").unwrap();

            let start = start_windows_service(Some(&failed), false);

            assert_eq!(
                start,
                WindowsStart::RunningUnconfirmed {
                    start: None,
                    stop_refused: true
                },
                "{case}"
            );
            let report = windows_start_report(start);
            assert!(
                !report.started && !report.running_previous && !report.refused,
                "{case}"
            );
            let text = rendered(&registered.notes) + &rendered(&report.notes);
            assert!(!text.contains("previous command line"), "{case}: {text}");
        }
    }

    /// The `sc.exe queryex` ahead of `sc.exe config` failing, or not answering, ends
    /// the install before anything is changed: no registration is issued.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_first_read_that_fails_ends_the_install_with_nothing_changed() {
        let denied = ScStandIn::failed_line("queryex", 5, "Access is denied.");
        let sc = ScStandIn::build_with(
            "RUNNING",
            0,
            "RUNNING",
            "STOPPED",
            &[],
            &[("queryex", 5, &denied, "")],
        );
        let err = register_windows_service(BIN_ARGS).expect_err("the read failed");
        assert!(
            matches!(
                &err,
                crate::errors::CfgdError::Daemon(DaemonError::ServiceInstallFailed { message })
                    if message == "sc.exe queryex failed: [SC] EnumQueryServicesStatus:OpenService FAILED 5:\nAccess is denied."
            ),
            "{err}"
        );
        assert_eq!(sc.argv(), ["queryex cfgd"]);
        drop(sc);

        let budget = std::time::Duration::from_secs(5);
        let sc = ScStandIn::install("RUNNING", 0);
        sc.hang_once("queryex");
        let err = register_windows_service_within(BIN_ARGS, SHORT_WAIT, budget)
            .expect_err("the read did not answer");
        assert!(
            matches!(
                &err,
                crate::errors::CfgdError::Daemon(DaemonError::ServiceInstallFailed { message })
                    if message == "sc.exe queryex did not answer within 5s"
            ),
            "{err}"
        );
        assert_eq!(sc.argv(), ["queryex cfgd"]);
    }

    /// The `sc.exe queryex` after a successful `sc.exe config` failing, or not
    /// answering, does not fail the install: the registration was already
    /// rewritten. A warning says so with the reason, the first read decides
    /// the stop, and no previous process id is kept, so a later RUNNING under
    /// the old process id claims neither command line. A stop that then
    /// succeeds leaves no failed stop.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_second_read_that_fails_or_hangs_still_installs_and_says_so() {
        let reread =
            "Updated the cfgd service registration, but could not read the service's state again";
        let unreadable = "sc.exe queryex failed: [SC] EnumQueryServicesStatus:OpenService FAILED 5:\nAccess is denied.";

        let sc = ScStandIn::stopping_into("RUNNING", "STOPPED");
        sc.on_config("printf UNREADABLE > \"$D/state\"");
        let registered = register_windows_service(BIN_ARGS).expect("the install goes on");
        assert_eq!(
            lines_of(&registered.notes),
            [(crate::output::Role::Warn, reread, Some(unreadable))]
        );
        assert_eq!(registered.failed_stop, None, "the stop finished");
        assert!(
            !registered.registration_unconfirmed,
            "a stop was issued after the rewrite"
        );
        assert_eq!(
            sc.argv(),
            [
                "queryex cfgd",
                &registration("config"),
                "queryex cfgd",
                "stop cfgd",
                "query cfgd"
            ]
        );
        drop(sc);

        let budget = std::time::Duration::from_secs(5);
        let hung = "sc.exe queryex did not answer within 5s";
        for (lines, reason) in [
            ("printf UNREADABLE > \"$D/state\"", unreadable),
            (": > \"$D/hang-queryex\"", hung),
        ] {
            let sc = ScStandIn::refusing("RUNNING", "stop", 1052, "not valid");
            sc.on_config(lines);
            let began = std::time::Instant::now();
            let registered = register_windows_service_within(BIN_ARGS, SHORT_WAIT, budget)
                .expect("the install goes on");
            assert!(
                began.elapsed() < std::time::Duration::from_secs(25),
                "{reason}: took {:?}",
                began.elapsed()
            );
            assert_eq!(
                lines_of(&registered.notes),
                [
                    (crate::output::Role::Warn, reread, Some(reason)),
                    (
                        crate::output::Role::Warn,
                        "Windows refused to stop the cfgd service",
                        Some("[SC] ControlService FAILED 1052:\nnot valid")
                    ),
                ]
            );
            let failed = registered.failed_stop.clone().expect("a refused stop");
            assert_eq!(failed.previous_pid, None, "{reason}");
            assert_eq!(
                sc.argv(),
                [
                    "queryex cfgd",
                    &registration("config"),
                    "queryex cfgd",
                    "stop cfgd"
                ],
                "{reason}"
            );
            std::fs::write(sc.dir.path().join("state"), "RUNNING").unwrap();
            std::fs::write(sc.dir.path().join("pid"), "100").unwrap();

            let start = start_windows_service(Some(&failed), false);

            assert_eq!(
                start,
                WindowsStart::RunningUnconfirmed {
                    start: None,
                    stop_refused: true
                },
                "{reason}"
            );
            let report = windows_start_report(start);
            assert!(
                !report.started && !report.running_previous && !report.refused,
                "{reason}"
            );
        }
    }

    /// A reinstall whose first `sc.exe queryex` found the service STOPPED, while
    /// another agent starts it on the previous command line before
    /// `sc.exe config` and the read after `sc.exe config` fails or hangs, issues no
    /// stop and cannot tell which command line the running process has: the
    /// start's 1056, then RUNNING, settles as running on a command line cfgd
    /// could not tell, claiming neither `started` nor `runningPrevious`, with
    /// the restart named and the reread warning given once.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_service_started_behind_an_unread_registration_is_running_unconfirmed() {
        let reread =
            "Updated the cfgd service registration, but could not read the service's state again";
        let budget = std::time::Duration::from_secs(5);
        for (fails, reason) in [
            (
                ": > \"$D/fail-queryex\"",
                "sc.exe queryex failed: [SC] EnumQueryServicesStatus:OpenService FAILED 5:\nAccess is denied.",
            ),
            (
                ": > \"$D/hang-queryex\"",
                "sc.exe queryex did not answer within 5s",
            ),
        ] {
            let sc = ScStandIn::install("STOPPED", 0);
            sc.on_config(&format!(
                "printf RUNNING > \"$D/state\"; printf 100 > \"$D/pid\"; {fails}"
            ));
            let began = std::time::Instant::now();
            let registered = register_windows_service_within(BIN_ARGS, SHORT_WAIT, budget)
                .expect("the install goes on");
            assert!(
                began.elapsed() < std::time::Duration::from_secs(25),
                "{reason}: took {:?}",
                began.elapsed()
            );
            assert_eq!(
                lines_of(&registered.notes),
                [(crate::output::Role::Warn, reread, Some(reason))],
                "{reason}"
            );
            assert_eq!(registered.failed_stop, None, "{reason}");
            assert!(registered.registration_unconfirmed, "{reason}");

            let start = start_windows_service(
                registered.failed_stop.as_ref(),
                registered.registration_unconfirmed,
            );

            assert_eq!(
                start,
                WindowsStart::RunningUnconfirmed {
                    start: None,
                    stop_refused: false
                },
                "{reason}"
            );
            assert_eq!(
                sc.argv(),
                [
                    "queryex cfgd",
                    &registration("config"),
                    "queryex cfgd",
                    "start cfgd",
                    "query cfgd"
                ],
                "{reason}"
            );
            let report = windows_start_report(start);
            assert!(
                !report.started && !report.running_previous && !report.refused,
                "{reason}"
            );
            assert_eq!(
                lines_of(&report.notes),
                [(
                    crate::output::Role::Warn,
                    "The cfgd service is running, and cfgd could not tell whether it runs the new command line",
                    None
                )],
                "{reason}"
            );
            let text = rendered(&report.notes);
            assert!(text.contains(WINDOWS_SERVICE_RESTART), "{text}");
            assert!(!text.contains(reread), "{text}");
        }
    }

    /// The same unread registration with a 1061 start answer, a service
    /// passing through a state, whose wait then reads RUNNING: the running
    /// process may still be the one started on the previous command line, so
    /// the start settles as running on a command line cfgd could not tell,
    /// carrying what `sc.exe start` answered.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_busy_start_behind_an_unread_registration_is_running_unconfirmed() {
        const BUSY: &str = "The service cannot accept control messages at this time.";
        let busy = ScStandIn::failed_line("start", 1061, BUSY);
        let sc = ScStandIn::build(
            "STOPPED",
            0,
            "RUNNING",
            "STOPPED",
            &[("start", 1061, &busy, "")],
        );
        sc.on_config(
            "printf RUNNING > \"$D/state\"; printf 100 > \"$D/pid\"; : > \"$D/fail-queryex\"",
        );
        let registered = register_windows_service(BIN_ARGS).expect("the install goes on");
        assert!(registered.registration_unconfirmed);

        let start = start_windows_service(
            registered.failed_stop.as_ref(),
            registered.registration_unconfirmed,
        );

        assert_eq!(
            start,
            WindowsStart::RunningUnconfirmed {
                start: Some(format!(
                    "sc.exe start answered [SC] StartService FAILED 1061:\n{BUSY}"
                )),
                stop_refused: false
            }
        );
        assert_eq!(
            sc.argv(),
            [
                "queryex cfgd",
                &registration("config"),
                "queryex cfgd",
                "start cfgd",
                "query cfgd"
            ]
        );
        let report = windows_start_report(start);
        assert!(!report.started && !report.running_previous && !report.refused);
    }

    /// An unread registration over a service that really stayed stopped:
    /// cfgd's own `sc.exe start` succeeds, so the process that runs is the one
    /// it started on the new command line, and the start is reported started.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_start_that_succeeds_behind_an_unread_registration_is_started() {
        let sc = ScStandIn::install("STOPPED", 0);
        sc.on_config(": > \"$D/fail-queryex\"");
        let registered = register_windows_service(BIN_ARGS).expect("the install goes on");
        assert!(registered.registration_unconfirmed);

        let start = start_windows_service(
            registered.failed_stop.as_ref(),
            registered.registration_unconfirmed,
        );

        assert_eq!(start, WindowsStart::Running);
        assert_eq!(
            sc.argv(),
            [
                "queryex cfgd",
                &registration("config"),
                "queryex cfgd",
                "start cfgd",
                "query cfgd"
            ]
        );
        assert!(windows_start_report(start).started);
    }

    /// A query after the failed start answering a state that is none of the
    /// others says which, and claims nothing about either command line.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_start_after_a_failed_stop_names_a_state_it_cannot_settle() {
        let refused = ScStandIn::failed_line("stop", 1052, "not valid");
        let running = ScStandIn::failed_line(
            "start",
            1056,
            "An instance of the service is already running.",
        );
        let sc = ScStandIn::build(
            "RUNNING",
            0,
            "RUNNING",
            "STOPPED",
            &[("stop", 1052, &refused, ""), ("start", 1056, &running, "")],
        );
        let registered = register_windows_service(BIN_ARGS).expect("the config succeeds");
        std::fs::write(sc.dir.path().join("state"), "START_PENDING").unwrap();
        assert_eq!(
            start_windows_service(
                registered.failed_stop.as_ref(),
                registered.registration_unconfirmed,
            ),
            WindowsStart::Unreadable {
                reason: "sc.exe queryex answered the state START_PENDING".to_string()
            }
        );
    }

    /// A query inside a wait is given what is left of the wait, so a query
    /// that hangs ends the wait near its budget: with a 1 second budget the
    /// stop wait and the start wait each end well inside 10 seconds, where a
    /// query given the full two minutes would hold them for 30 (the stand-in's
    /// hang).
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_hanging_query_ends_the_wait_within_its_budget() {
        let bound = std::time::Duration::from_secs(10);

        let sc = ScStandIn::stopping_into("RUNNING", "HANG");
        let began = std::time::Instant::now();
        let stop = stop_windows_service_within(SHORT_WAIT);
        assert!(
            began.elapsed() < bound,
            "the stop wait took {:?}",
            began.elapsed()
        );
        assert_eq!(
            stop,
            WindowsStop::Unreadable {
                reason: "sc.exe query did not answer within 1s".to_string()
            }
        );
        drop(sc);

        let _sc = ScStandIn::starting_into("STOPPED", 0, "HANG");
        let began = std::time::Instant::now();
        let start = start_windows_service_within(SHORT_WAIT, None, false);
        assert!(
            began.elapsed() < bound,
            "the start wait took {:?}",
            began.elapsed()
        );
        assert_eq!(
            start,
            WindowsStart::Unreadable {
                reason: "sc.exe query did not answer within 1s".to_string()
            }
        );
        assert_eq!(
            wait_query_timeout(std::time::Instant::now()),
            WAIT_QUERY_FLOOR
        );
    }

    /// sc.exe that does not answer in time is told apart from one that could
    /// not be run: the first may have delivered the request.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn an_sc_that_does_not_answer_is_told_apart_from_one_that_cannot_run() {
        let sc = ScStandIn::install("HANG", 0);
        let hung = run_sc_within(&["query", "cfgd"], SHORT_WAIT).expect_err("no answer");
        assert!(hung.timed_out, "{hung:?}");
        std::fs::remove_file(sc.dir.path().join("sc")).unwrap();
        let missing = run_sc_within(&["query", "cfgd"], SHORT_WAIT).expect_err("no answer");
        assert!(!missing.timed_out, "{missing:?}");
    }

    /// A stop or start sc.exe did not answer in time says the service may
    /// still be stopping or starting and points at `sc.exe query cfgd`; one sc.exe
    /// could not run says Windows was not asked.
    #[test]
    fn an_unanswered_stop_or_start_says_whether_windows_may_have_been_asked() {
        let timeout = std::time::Duration::from_secs(20);
        let hung = windows_stop_report(
            &WindowsStop::NotRun {
                reason: "sc.exe stop did not answer within 120s".to_string(),
                timed_out: true,
            },
            timeout,
        )
        .expect("a warning");
        assert_eq!(
            hung.subject,
            "sc.exe did not answer within 2 minutes; the cfgd service may still be stopping"
        );
        assert_eq!(hung.hint.expect("hint").commands, ["sc.exe query cfgd"]);
        let missing = windows_stop_report(
            &WindowsStop::NotRun {
                reason: "sc.exe stop could not be run: x".to_string(),
                timed_out: false,
            },
            timeout,
        )
        .expect("a warning");
        assert_eq!(
            missing.subject,
            "Could not ask Windows to stop the cfgd service"
        );

        let hung = windows_start_report(WindowsStart::NotRun {
            reason: "sc.exe start did not answer within 120s".to_string(),
            timed_out: true,
        });
        assert!(!hung.started && !hung.refused && !hung.running_previous);
        assert_eq!(
            hung.notes
                .iter()
                .map(|n| n.subject.as_str())
                .collect::<Vec<_>>(),
            [
                "sc.exe did not answer within 2 minutes; the cfgd service may still be starting",
                "See whether it is running with `sc.exe query cfgd`",
            ]
        );
        let missing = windows_start_report(WindowsStart::NotRun {
            reason: "sc.exe start could not be run: x".to_string(),
            timed_out: false,
        });
        assert_eq!(
            missing.notes[0].subject,
            "Could not ask Windows to start the cfgd service"
        );
    }

    /// A stop of a service that is not running (1062) or not installed
    /// (1060) is no refusal: there was nothing to stop.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_stop_of_a_service_not_running_or_not_installed_is_no_refusal() {
        for state in ["STOPPED", "absent"] {
            let _sc = ScStandIn::install(state, 0);
            assert_eq!(issue_sc_stop(), ScStop::NotRunning, "{state}");
            assert_eq!(
                stop_windows_service_within(SHORT_WAIT),
                WindowsStop::NotRunning,
                "{state}"
            );
        }
    }

    /// std's rendering of a Win32 error is read down to Windows' message,
    /// and its stand-in for a number Windows has no message for is read as
    /// no message, so sc's own text is used instead.
    #[test]
    fn std_s_stand_in_for_an_unknown_error_is_no_message() {
        assert_eq!(
            win32_message_text(5, "Access is denied. (os error 5)").as_deref(),
            Some("Access is denied.")
        );
        assert_eq!(
            win32_message_text(
                12345,
                "OS Error 12345 (FormatMessageW() returned error 317) (os error 12345)"
            ),
            None
        );
        assert_eq!(win32_message_text(7, " (os error 7)"), None);
    }

    /// The exit status alone, with nothing printed, says which error sc
    /// answered: a POSIX stand-in carries a status up to 255, so a small
    /// Win32 code drives the real process.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn sc_failed_with_reads_the_exit_status_with_no_failed_line() {
        let sc = ScStandIn::build("RUNNING", 0, "RUNNING", "STOPPED", &[("stop", 5, "", "")]);
        let output = sc.stop_output();

        assert!(sc_failed_with(&output, 5));
        assert!(!sc_failed_with(&output, SC_SERVICE_NOT_ACTIVE));
    }

    /// A localized `[SC]` line (`FEHLER` for `FAILED`) is read by its number,
    /// and the exit status still answers on its own. A Win32 code above 255
    /// reaches the status arm through [`sc_answered`], since a POSIX exit
    /// status cannot carry it.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_localized_failed_line_is_read_by_its_number_and_its_exit_status() {
        let localized = "[SC] ControlService FEHLER 5:\n\nZugriff verweigert\n";
        let sc = ScStandIn::build(
            "RUNNING",
            0,
            "RUNNING",
            "STOPPED",
            &[("stop", 5, localized, "")],
        );
        assert!(sc_failed_with(&sc.stop_output(), 5));

        let line = "[SC] StartService FEHLER 1056:";
        assert_eq!(sc_line_code(line), Some(1056));
        assert!(sc_answered(Some(1056), line, 1056), "both arms");
        assert!(sc_answered(Some(1056), "", 1056), "the exit status alone");
        assert!(sc_answered(None, line, 1056), "the line alone");
        assert!(!sc_answered(Some(1062), "", 1056));
        assert!(!sc_answered(None, "", 1056));
    }

    /// A `FAILED <code>:` line answers for its code whatever the exit status
    /// says, as `sc.exe query` of a service not installed does on a POSIX
    /// stand-in (1060 exits 36).
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_failed_line_answers_for_its_code_whatever_the_exit_status() {
        let sc = ScStandIn::install("absent", 0);
        let output = sc.stop_output();

        assert_eq!(output.status.code(), Some(36));
        assert!(sc_failed_with(&output, SC_SERVICE_DOES_NOT_EXIST));
    }

    /// With nothing on stdout, sc's message is read off stderr; with nothing
    /// on either, the reason is its exit status.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_failure_reason_falls_back_to_stderr_then_to_the_exit_status() {
        let denied = "[SC] OpenSCManager FAILED 5:\n\nAccess is denied.\n";
        let sc = ScStandIn::build(
            "RUNNING",
            0,
            "RUNNING",
            "STOPPED",
            &[("stop", 1, "", denied)],
        );
        let output = sc.stop_output();
        assert_eq!(
            sc_failure_text(&output),
            "[SC] OpenSCManager FAILED 5:\nAccess is denied."
        );
        assert!(sc_failed_with(&output, 5), "the stderr line is read too");
        drop(sc);

        let sc = ScStandIn::build("RUNNING", 0, "RUNNING", "STOPPED", &[("stop", 7, "", "")]);
        assert_eq!(
            sc_failure_text(&sc.stop_output()),
            "sc.exe exited with status 7"
        );
    }

    /// An sc.exe output built by hand: `status` as the process's exit code.
    fn sc_output(status: u32, stdout: &[u8]) -> std::process::Output {
        #[cfg(unix)]
        let status = std::os::unix::process::ExitStatusExt::from_raw(((status & 0xff) << 8) as i32);
        #[cfg(windows)]
        let status = std::os::windows::process::ExitStatusExt::from_raw(status);
        std::process::Output {
            status,
            stdout: stdout.to_vec(),
            stderr: Vec::new(),
        }
    }

    /// sc.exe writes its message in the console's OEM code page, which reads
    /// back as replacement characters. On Windows the reason is the error
    /// number with Windows' own message for it; elsewhere, with no system
    /// message to ask, it is what sc printed.
    #[test]
    fn a_failure_reason_is_the_error_number_and_windows_own_message() {
        let output = sc_output(
            1058,
            b"[SC] StartService FAILED 1058:\r\n\r\nDer Dienst \x81\x84\r\n",
        );
        let reason = sc_failure_text(&output);

        #[cfg(windows)]
        {
            let message = win32_message(1058).expect("Windows has a message for 1058");
            assert_eq!(reason, format!("error 1058: {message}"));
            assert!(!message.contains("os error"), "{message}");
            assert!(!reason.contains('\u{fffd}'), "{reason}");
        }
        #[cfg(not(windows))]
        {
            assert_eq!(win32_message(1058), None);
            assert!(
                reason.starts_with("[SC] StartService FAILED 1058:\nDer Dienst"),
                "{reason}"
            );
        }
    }

    /// A failed `sc.exe query` / `sc.exe queryex` names the call
    /// `EnumQueryServicesStatus:OpenService`, as real sc.exe prints it for a
    /// status query the service's ACL denies (5) and for a service that is
    /// not installed (1060). The colon inside the call name is not read as
    /// the one ending the error number, so the code and the reason come from
    /// the number.
    #[test]
    fn a_failed_query_line_naming_two_calls_is_read_by_its_number() {
        for (code, block, message) in [
            (
                5,
                "[SC] EnumQueryServicesStatus:OpenService FAILED 5:\r\n\r\nAccess is denied.\r\n\r\n",
                "Access is denied.",
            ),
            (
                SC_SERVICE_DOES_NOT_EXIST,
                "[SC] EnumQueryServicesStatus:OpenService FAILED 1060:\r\n\r\nThe specified service does not exist as an installed service.\r\n\r\n",
                "The specified service does not exist as an installed service.",
            ),
        ] {
            assert_eq!(sc_line_code(block), Some(code), "{block}");
            let output = sc_output(code as u32, block.as_bytes());
            assert!(sc_failed_with(&output, code), "{block}");
            let reason = sc_failure_text(&output);

            #[cfg(windows)]
            {
                let expected = win32_message(code).expect("Windows has a message for the code");
                assert_eq!(reason, format!("error {code}: {expected}"));
            }
            #[cfg(not(windows))]
            assert_eq!(
                reason,
                format!("[SC] EnumQueryServicesStatus:OpenService FAILED {code}:\n{message}")
            );
            assert_eq!(
                win32_message_text(code, &format!("{message} (os error {code})")).as_deref(),
                Some(message)
            );
        }
        let denied = sc_output(
            5,
            b"[SC] EnumQueryServicesStatus:OpenService FAILED 5:\r\n\r\nAccess is denied.\r\n",
        );
        assert!(!sc_failed_with(&denied, SC_SERVICE_DOES_NOT_EXIST));
    }

    /// Each way a stop can fail to happen gets one warning, worded the same on
    /// install and uninstall, and a stop that happened, or had nothing to
    /// stop, gets none.
    #[test]
    fn each_stop_that_did_not_happen_gets_one_warning() {
        let timeout = std::time::Duration::from_secs(20);
        assert_eq!(windows_stop_report(&WindowsStop::Stopped, timeout), None);
        assert_eq!(windows_stop_report(&WindowsStop::NotRunning, timeout), None);
        for (stop, subject) in [
            (
                WindowsStop::NotRun {
                    reason: "sc.exe stop could not be run: x".to_string(),
                    timed_out: false,
                },
                "Could not ask Windows to stop the cfgd service",
            ),
            (
                WindowsStop::Unreadable {
                    reason: "sc.exe query failed: x".to_string(),
                },
                "Could not read whether the cfgd service stopped",
            ),
        ] {
            let note = windows_stop_report(&stop, timeout).expect("a warning");
            assert_eq!(
                (note.role, note.subject.as_str()),
                (crate::output::Role::Warn, subject)
            );
            assert!(note.detail.is_some_and(|d| d.ends_with(": x")));
            assert!(stop.failed());
        }
        assert!(!WindowsStop::Stopped.failed() && !WindowsStop::NotRunning.failed());
        let refused = WindowsStop::Refused {
            reason: "[SC] ControlService FAILED 1052:\nx".to_string(),
        };
        assert_eq!(
            lines_of(
                &windows_stop_report(&refused, timeout)
                    .into_iter()
                    .collect::<Vec<_>>()
            ),
            [(
                crate::output::Role::Warn,
                "Windows refused to stop the cfgd service",
                Some("[SC] ControlService FAILED 1052:\nx")
            )]
        );
        assert_eq!(
            lines_of(
                &windows_stop_report(&WindowsStop::TimedOut, timeout)
                    .into_iter()
                    .collect::<Vec<_>>()
            ),
            [(
                crate::output::Role::Warn,
                "The cfgd service did not stop within 20s",
                None
            )]
        );
    }

    /// Each way a start ends reports its own lines: a start that stopped
    /// names its exit code and where to find out why, a refused start carries
    /// why and the start to run once it is fixed, a service still on its
    /// previous command line after a refused stop says when the new one takes
    /// effect and names no command, and a running or timed-out start adds
    /// none. Only a refusal is `refused`, and only a service still on its
    /// previous command line is `running_previous`.
    #[test]
    fn each_way_a_start_ends_reports_its_own_lines() {
        let running = windows_start_report(WindowsStart::Running);
        assert!(running.started && !running.refused);
        assert!(running.notes.is_empty());

        let timed_out = windows_start_report(WindowsStart::TimedOut { start: None });
        assert!(!timed_out.started && !timed_out.refused);
        assert!(timed_out.notes.is_empty());

        let refused = windows_start_report(WindowsStart::Refused {
            reason: "error 1058: disabled".to_string(),
        });
        assert!(!refused.started && refused.refused);
        let lines: Vec<_> = refused
            .notes
            .iter()
            .map(|n| (n.role, n.subject.as_str(), n.detail.as_deref(), n.remedy))
            .collect();
        assert_eq!(
            lines,
            [
                (
                    crate::output::Role::Warn,
                    "Windows refused to start the cfgd service",
                    Some("error 1058: disabled"),
                    false
                ),
                (
                    crate::output::Role::Info,
                    "Start it with `sc.exe start cfgd` once the cause Windows reported is fixed",
                    None,
                    true
                ),
            ]
        );

        let previous = windows_start_report(WindowsStart::StillOnPrevious {
            stopping: false,
            start: None,
        });
        assert!(!previous.started && !previous.refused && previous.running_previous);
        assert_eq!(
            previous
                .notes
                .iter()
                .map(|n| (n.role, n.subject.as_str(), n.remedy, n.hint.is_some()))
                .collect::<Vec<_>>(),
            [
                (
                    crate::output::Role::Warn,
                    "The cfgd service is still running its previous command line",
                    false,
                    false
                ),
                (
                    crate::output::Role::Info,
                    "The new command line takes effect when the service next starts, as it does when Windows restarts",
                    true,
                    false
                ),
            ]
        );

        for (exit_code, subject) in [
            (
                Some(1),
                "Started the cfgd service, but it stopped with exit code 1",
            ),
            (None, "Started the cfgd service, but it stopped"),
        ] {
            let stopped = windows_start_report(WindowsStart::Stopped {
                exit_code,
                start: None,
            });
            assert!(!stopped.started && !stopped.refused);
            let lines: Vec<_> = stopped
                .notes
                .iter()
                .map(|n| (n.role, n.subject.as_str(), n.remedy))
                .collect();
            assert_eq!(
                lines,
                [
                    (crate::output::Role::Warn, subject, false),
                    (
                        crate::output::Role::Info,
                        "Find out why it stopped with `sc.exe query cfgd` and the service log",
                        true
                    ),
                ]
            );
        }
    }

    /// With no service installed the install creates it with the same
    /// arguments as ever, and the start runs it.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn an_install_with_no_service_creates_it() {
        let sc = ScStandIn::install("absent", 0);
        let registered = register_windows_service(BIN_ARGS).expect("the create succeeds");
        assert_eq!(
            start_windows_service(
                registered.failed_stop.as_ref(),
                registered.registration_unconfirmed,
            ),
            WindowsStart::Running,
            "the service started"
        );

        assert!(registered.notes.is_empty() && registered.failed_stop.is_none());
        assert_eq!(
            registration("create"),
            "create cfgd binPath= cfgd.exe daemon service start= auto \
             DisplayName= cfgd Configuration Manager"
        );
        assert_eq!(
            sc.argv(),
            [
                "queryex cfgd",
                &registration("config"),
                &registration("create"),
                "start cfgd",
                "query cfgd"
            ]
        );
    }

    /// A reinstall over a running service: the install updates it in place
    /// with the create's own arguments and stops it, and the start launches
    /// the new command line.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_reinstall_over_a_running_service_reconfigures_stops_and_starts_it() {
        let sc = ScStandIn::install("RUNNING", 0);
        let binary = Path::new("C:/Program Files/cfgd/cfgd.exe");
        let config = Path::new("C:/ProgramData/cfgd/cfgd.yaml");
        let dirs = DaemonDirOverrides::default();
        let bin_args = service_binpath_command_line(
            &binary.display().to_string(),
            &service_binpath_argv(config, None, false, crate::Scope::System, &dirs),
        );

        let Registered {
            notes,
            failed_stop,
            registration_unconfirmed,
        } = install_windows_service(binary, config, None, false, crate::Scope::System, &dirs)
            .expect("the config succeeds");
        assert!(!registration_unconfirmed, "both reads answered");
        assert_eq!(
            start_windows_service(failed_stop.as_ref(), registration_unconfirmed),
            WindowsStart::Running,
            "the service started"
        );

        assert!(notes.is_empty(), "a reinstall reads as a first install");
        assert!(failed_stop.is_none());
        let config_line = std::iter::once("config")
            .chain(std::iter::once("cfgd"))
            .chain(service_registration_args(&bin_args))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            sc.argv(),
            [
                "queryex cfgd",
                &config_line,
                "queryex cfgd",
                "stop cfgd",
                "query cfgd",
                "description cfgd Declarative machine configuration management daemon",
                "start cfgd",
                "query cfgd"
            ]
        );
    }

    /// A reinstall over a stopped service updates it in place and starts it,
    /// with no stop.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_reinstall_over_a_stopped_service_reconfigures_and_starts_it() {
        let sc = ScStandIn::install("STOPPED", 0);
        let registered = register_windows_service(BIN_ARGS).expect("the config succeeds");
        assert_eq!(
            start_windows_service(
                registered.failed_stop.as_ref(),
                registered.registration_unconfirmed,
            ),
            WindowsStart::Running,
            "the service started"
        );

        assert!(registered.notes.is_empty() && registered.failed_stop.is_none());
        assert_eq!(
            sc.argv(),
            [
                "queryex cfgd",
                &registration("config"),
                "queryex cfgd",
                "start cfgd",
                "query cfgd"
            ]
        );
    }

    /// A `sc.exe config` that fails is an install error naming `sc.exe config`
    /// and what it said, and nothing is stopped.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_reinstall_whose_config_fails_is_an_error_naming_sc_config() {
        let sc = ScStandIn::install("RUNNING", 5);
        let err = register_windows_service(BIN_ARGS).expect_err("the config failed");

        assert!(
            matches!(
                &err,
                crate::errors::CfgdError::Daemon(DaemonError::ServiceInstallFailed { message })
                    if message.starts_with("sc.exe config failed: ")
                        && message.contains("Access is denied")
            ),
            "{err}"
        );
        assert_eq!(
            sc.argv(),
            ["queryex cfgd".to_string(), registration("config")]
        );
    }

    /// An uninstall of a running service stops it, waits until it is
    /// STOPPED, deletes it, and reports it stopped and removed with no line
    /// of its own.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_stops_and_deletes_a_running_service() {
        let sc = ScStandIn::install("RUNNING", 0);

        let uninstalled = uninstall_windows_service().expect("uninstall");

        assert!(uninstalled.removed && uninstalled.stopped && !uninstalled.stopped_by_name);
        assert!(uninstalled.notes.is_empty(), "{:?}", uninstalled.notes);
        assert_eq!(sc.argv(), ["stop cfgd", "query cfgd", "delete cfgd"]);
    }

    /// A stop Windows refuses does not block the delete: the service is
    /// removed (marked for deletion), not reported stopped, and the warning
    /// carrying why rides on the removal.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_whose_stop_windows_refuses_still_deletes_the_service() {
        let invalid = "The requested control is not valid for this service.";
        let sc = ScStandIn::refusing("RUNNING", "stop", 1052, invalid);

        let uninstalled = uninstall_windows_service().expect("uninstall");

        let detail = format!("[SC] ControlService FAILED 1052:\n{invalid}");
        assert!(uninstalled.removed && !uninstalled.stopped);
        assert_eq!(
            lines_of(&uninstalled.notes),
            [
                (
                    crate::output::Role::Warn,
                    "Windows refused to stop the cfgd service",
                    Some(detail.as_str())
                ),
                (crate::output::Role::Warn, MARKED_NOW, None),
            ]
        );
        assert_eq!(sc.argv(), ["stop cfgd", "delete cfgd"]);
    }

    /// A stop that is accepted but not done when the wait ends is reported
    /// the same way: the service is deleted, not reported stopped, and the
    /// warning says it did not stop in time.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_whose_stop_times_out_still_deletes_the_service() {
        let sc = ScStandIn::stopping_into("RUNNING", "STOP_PENDING");

        let uninstalled = uninstall_windows_service_within(SHORT_WAIT).expect("uninstall");

        assert!(uninstalled.removed && !uninstalled.stopped);
        assert_eq!(
            lines_of(&uninstalled.notes),
            [
                (
                    crate::output::Role::Warn,
                    "The cfgd service did not stop within 1s",
                    None
                ),
                (crate::output::Role::Warn, MARKED_NOW, None),
            ]
        );
        assert_eq!(sc.argv().last().map(String::as_str), Some("delete cfgd"));
    }

    /// A stop answered with 1062 (not running) or 1060 (not installed) counts
    /// as stopped: the service is deleted with no line, or, when it is not
    /// installed at all, there is nothing to remove.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_counts_a_stop_of_a_service_not_running_as_stopped() {
        let sc = ScStandIn::install("STOPPED", 0);
        let uninstalled = uninstall_windows_service().expect("uninstall");
        assert!(uninstalled.removed && uninstalled.stopped);
        assert!(uninstalled.notes.is_empty(), "{:?}", uninstalled.notes);
        assert_eq!(sc.argv(), ["stop cfgd", "delete cfgd"]);
        drop(sc);

        let not_installed = ScStandIn::failed_line(
            "stop",
            SC_SERVICE_DOES_NOT_EXIST,
            "The specified service does not exist as an installed service.",
        );
        let sc = ScStandIn::build(
            "STOPPED",
            0,
            "RUNNING",
            "STOPPED",
            &[("stop", SC_SERVICE_DOES_NOT_EXIST, &not_installed, "")],
        );
        let uninstalled = uninstall_windows_service().expect("uninstall");
        assert!(uninstalled.removed && uninstalled.stopped);
        assert!(uninstalled.notes.is_empty(), "{:?}", uninstalled.notes);
        assert_eq!(sc.argv(), ["stop cfgd", "delete cfgd"]);
        drop(sc);

        let sc = ScStandIn::install("absent", 0);
        let uninstalled = uninstall_windows_service().expect("uninstall");
        assert!(!uninstalled.removed && !uninstalled.stopped);
        assert!(uninstalled.notes.is_empty(), "{:?}", uninstalled.notes);
        assert_eq!(sc.argv(), ["stop cfgd", "delete cfgd"]);
    }

    /// An uninstall whose stop is accepted, after which `sc.exe query` fails:
    /// the wait ends at that first query with its own line carrying why, the
    /// service is deleted, and it is not reported stopped.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_whose_stop_wait_cannot_read_the_state_says_so_and_still_deletes() {
        let sc = ScStandIn::stopping_into("RUNNING", "UNREADABLE");

        let uninstalled = uninstall_windows_service().expect("uninstall");

        assert!(uninstalled.removed && !uninstalled.stopped);
        assert_eq!(
            lines_of(&uninstalled.notes),
            [
                (
                    crate::output::Role::Warn,
                    "Could not read whether the cfgd service stopped",
                    Some(
                        "sc.exe query failed: [SC] EnumQueryServicesStatus:OpenService FAILED 5:\nAccess is denied."
                    )
                ),
                (crate::output::Role::Warn, MARKED_NOW, None),
            ]
        );
        assert_eq!(sc.argv(), ["stop cfgd", "query cfgd", "delete cfgd"]);
    }

    /// The text sc.exe prints after its failed line for error 1072.
    #[cfg(unix)]
    const MARKED: &str = "The specified service has been marked for deletion.";

    /// The last line of an uninstall whose stop did not happen and whose
    /// `sc.exe delete` marked the service for deletion.
    #[cfg(unix)]
    const MARKED_NOW: &str = "The cfgd service is marked for deletion; it keeps running until it stops, and Windows removes it then";

    /// A `sc.exe delete` answering 1072 for a service that was not running: the
    /// service is already on its way out, so the uninstall reports it removed
    /// and stopped, exits cleanly, and says Windows had already marked it.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_of_a_service_already_marked_for_deletion_is_removed_with_a_note() {
        let sc = ScStandIn::refusing("STOPPED", "delete", 1072, MARKED);

        let uninstalled = uninstall_windows_service().expect("uninstall");

        assert!(uninstalled.removed && uninstalled.stopped);
        assert_eq!(
            lines_of(&uninstalled.notes),
            [(
                crate::output::Role::Info,
                "Windows had already marked the cfgd service for deletion",
                None
            )]
        );
        assert_eq!(sc.argv(), ["stop cfgd", "delete cfgd"]);
    }

    /// A `sc.exe delete` answering 1072 after a stop Windows refused: removed, not
    /// stopped, with the stop's warning and then one line saying Windows had
    /// already marked the service and that it keeps running until it stops.
    /// No line says it twice.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_marked_for_deletion_after_a_refused_stop_is_removed_and_not_stopped() {
        let refused = ScStandIn::failed_line("stop", 1052, "not valid");
        let marked = ScStandIn::failed_line("delete", 1072, MARKED);
        let _sc = ScStandIn::build(
            "RUNNING",
            0,
            "RUNNING",
            "STOPPED",
            &[("stop", 1052, &refused, ""), ("delete", 1072, &marked, "")],
        );

        let uninstalled = uninstall_windows_service().expect("uninstall");

        assert!(uninstalled.removed && !uninstalled.stopped);
        assert_eq!(
            lines_of(&uninstalled.notes),
            [
                (
                    crate::output::Role::Warn,
                    "Windows refused to stop the cfgd service",
                    Some("[SC] ControlService FAILED 1052:\nnot valid")
                ),
                (
                    crate::output::Role::Warn,
                    "Windows had already marked the cfgd service for deletion; it keeps running until it stops, and Windows removes it then",
                    None
                ),
            ]
        );
        assert_eq!(
            uninstalled
                .notes
                .iter()
                .filter(|n| n.subject.contains("marked"))
                .count(),
            1
        );
    }

    /// A service already marked for deletion goes the moment the uninstall's
    /// stop ends its process, so `sc.exe delete` finds nothing (1060): the
    /// uninstall reports it removed and stopped, with a note saying why.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_whose_stop_removed_a_service_marked_for_deletion_reports_it_removed() {
        let sc = ScStandIn::stopping_into("RUNNING", "absent");

        let uninstalled = uninstall_windows_service().expect("uninstall");

        assert!(uninstalled.removed && uninstalled.stopped);
        assert_eq!(
            lines_of(&uninstalled.notes),
            [(
                crate::output::Role::Info,
                "Windows had already marked the cfgd service for deletion, and removed it once it stopped",
                None
            )]
        );
        assert_eq!(sc.argv(), ["stop cfgd", "query cfgd", "delete cfgd"]);
    }

    /// A reinstall over a service Windows has marked for deletion fails with
    /// a step the reader can take now, chosen by what `sc.exe query` answers
    /// after the refusal: a service still running names `sc.exe stop cfgd` and
    /// the install to run once it has stopped; one already stopping names no
    /// stop, which it would answer with 1061, and says Windows removes it
    /// once it has stopped; one still starting (START_PENDING, the one other
    /// state a service that accepts only STOP and SHUTDOWN passes through)
    /// says Windows removes it once it has stopped and names the stop for if
    /// it comes up RUNNING; one not running (here also the `sc.exe create`
    /// path, where the query answers 1060) says Windows removes it when the
    /// last handle closes or at restart.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn an_install_over_a_service_marked_for_deletion_says_what_makes_it_go() {
        for (state, verb, step) in [
            (
                "RUNNING",
                "config",
                "and it is still running; stop it with `sc.exe stop cfgd`, then run \
                 `cfgd daemon install` again once it has stopped",
            ),
            (
                "STOP_PENDING",
                "config",
                "and it is already stopping; Windows removes it once it has stopped. Run \
                 `cfgd daemon install` again after that",
            ),
            (
                "START_PENDING",
                "config",
                "and it is starting; Windows removes it once it has stopped. If \
                 `sc.exe query cfgd` then reads RUNNING, stop it with `sc.exe stop cfgd`, and run \
                 `cfgd daemon install` again once Windows has removed it",
            ),
            (
                "absent",
                "create",
                "Windows removes it when the last handle to it closes, or when Windows \
                 restarts. Run `cfgd daemon install` again after that",
            ),
            (
                "STOPPED",
                "config",
                "Windows removes it when the last handle to it closes, or when Windows \
                 restarts. Run `cfgd daemon install` again after that",
            ),
        ] {
            let sc = ScStandIn::refusing(state, verb, 1072, MARKED);

            let err = register_windows_service(BIN_ARGS)
                .err()
                .unwrap_or_else(|| panic!("{verb} refuses"));

            let marked = format!(
                "service install failed: sc.exe {verb} answered that Windows has marked the cfgd \
                 service for deletion"
            );
            let text = err.to_string();
            assert!(
                text.contains(&marked) && text.ends_with(step),
                "{state} {verb}: {text}"
            );
            assert_eq!(sc.argv().last().map(String::as_str), Some("query cfgd"));
            if state == "STOP_PENDING" {
                assert!(!text.contains("sc.exe stop"), "{text}");
            }
        }
        assert!(
            marked_for_deletion_refusal("config", Err("sc.exe query failed: x".to_string()))
                .contains("its state could not be read (sc.exe query failed: x)")
        );
        let other = marked_for_deletion_refusal(
            "config",
            Ok(ScState::Other("CONTINUE_PENDING".to_string())),
        );
        assert!(
            other.ends_with(
                "and `sc.exe query cfgd` answered CONTINUE_PENDING; Windows removes it once it has \
                 stopped. If it is running, stop it with `sc.exe stop cfgd`, and run \
                 `cfgd daemon install` again once Windows has removed it"
            ),
            "{other}"
        );
        assert!(!other.contains("once it reads RUNNING"), "{other}");
        let blank = marked_for_deletion_refusal("config", Ok(ScState::Other(String::new())));
        assert!(
            blank.contains("its state could not be read (sc.exe query printed no STATE line)"),
            "{blank}"
        );
        assert!(!blank.contains("no state"), "{blank}");
    }

    /// A `sc.exe delete` Windows refuses is an uninstall error naming
    /// `sc.exe delete` and why, carrying the warning about a stop that did
    /// not happen before it.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_whose_delete_fails_is_an_error_carrying_the_lines_before_it() {
        let refused = ScStandIn::failed_line("stop", 1052, "not valid");
        let denied = ScStandIn::failed_line("delete", 5, "Access is denied.");
        let sc = ScStandIn::build(
            "RUNNING",
            0,
            "RUNNING",
            "STOPPED",
            &[("stop", 1052, &refused, ""), ("delete", 5, &denied, "")],
        );

        let failed = uninstall_windows_service().expect_err("the delete fails");

        assert!(
            matches!(
                failed.error.as_ref(),
                crate::errors::CfgdError::Daemon(DaemonError::ServiceError { message })
                    if message == "sc.exe delete failed: [SC] DeleteService FAILED 5:\nAccess is denied."
            ),
            "{}",
            failed.error
        );
        assert_eq!(
            lines_of(&failed.notes),
            [(
                crate::output::Role::Warn,
                "Windows refused to stop the cfgd service",
                Some("[SC] ControlService FAILED 1052:\nnot valid")
            )]
        );
        assert_eq!(sc.argv(), ["stop cfgd", "delete cfgd"]);
    }

    /// Every page and every hint that tells a person to restart the service
    /// gives [`WINDOWS_SERVICE_RESTART`]. A stop followed by a start is refused
    /// while the service is still stopping.
    #[test]
    fn every_windows_restart_instruction_is_the_one_command_that_waits() {
        use crate::test_helpers::{rust_sources_under, walked_file_body, workspace_root};
        let root = workspace_root();
        let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(root.join("docs"))
            .expect("docs/ is readable")
            .map(|entry| entry.expect("a docs entry").path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
            .collect();
        assert!(files.len() > 20, "{} pages", files.len());
        files.push(root.join("README.md"));
        const FLOOR_SOURCES: [(&str, usize); 2] = [("cfgd/src", 100), ("cfgd-core/src", 100)];
        for (tree, floor) in FLOOR_SOURCES {
            let sources = rust_sources_under(&root.join("crates").join(tree));
            assert!(sources.len() >= floor, "{tree}: {} sources", sources.len());
            files.extend(sources);
        }
        let stop_then_start = regex::Regex::new(
            r"(?s)\b(?:sc|sc\.exe|net) stop cfgd\b.{0,80}?\b(?:sc|sc\.exe|net) start cfgd\b",
        )
        .expect("the pattern compiles");
        let sample = ["stop", "start"].map(|verb| format!("sc.exe {verb} cfgd"));
        assert!(stop_then_start.is_match(&sample.join("\n")));
        let offenders: Vec<_> = files
            .iter()
            // unfloored-slice-ok: an instruction anywhere, tests included, is the subject.
            .filter(|path| stop_then_start.is_match(&walked_file_body(path)))
            .collect();
        assert!(offenders.is_empty(), "{offenders:?}");
        for page in ["docs/daemon.md", "docs/cli-reference.md"] {
            // unfloored-slice-ok: a page is no Rust source.
            let text = walked_file_body(&root.join(page));
            assert!(
                text.contains(WINDOWS_SERVICE_RESTART),
                "{page} never names `{WINDOWS_SERVICE_RESTART}`"
            );
        }
    }
}
