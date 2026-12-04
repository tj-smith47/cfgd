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
/// ("did not respond to the start request in a timely fashion") and `sc query`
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
    let config_str = crate::strip_windows_verbatim(&config_abs.display().to_string()).to_string();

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
        argv.push(crate::strip_windows_verbatim(&dir.display().to_string()).to_string());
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
    pub profile_override: Option<String>,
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
    let mut profile_override: Option<String> = None;
    let mut scope = crate::Scope::User;
    let mut dirs = DaemonDirOverrides::default();
    let mut i = 0;
    while i < args.len() {
        let value = args.get(i + 1);
        match (args[i].as_str(), value) {
            ("--config", Some(v)) => config_path = Some(PathBuf::from(v)),
            ("--profile", Some(v)) => profile_override = Some(v.clone()),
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
) -> Result<Vec<super::ServiceNote>> {
    if super::manager_withheld_under_test(crate::SC_BIN_ENV) {
        return Ok(Vec::new());
    }
    let binary_str = binary.display().to_string();
    let binary_str = crate::strip_windows_verbatim(&binary_str);

    // Single source of truth for the SCM-launched argv (see service_binpath_argv):
    // rebuild the sc.exe binPath command-line string from those exact tokens so
    // the parsed contract the test pins and the string sc.exe stores never drift.
    let argv = service_binpath_argv(config_path, profile, enable_event_log, scope, dirs);
    let bin_args = service_binpath_command_line(binary_str, &argv);

    let notes = register_windows_service(&bin_args)?;

    // Set service description
    if let Err(e) = crate::command_output(crate::sc_cmd().args([
        "description",
        "cfgd",
        "Declarative machine configuration management daemon",
    ])) {
        tracing::warn!(error = %e, "daemon: failed to set the Windows Service description");
    }

    if enable_event_log {
        register_event_source();
    }

    // Starting is `start_daemon_service`'s job, so it can
    // poll the SCM and report the TRUE post-start state — an install that also
    // fired `sc start` here would swallow the outcome and force callers to
    // over-claim "started".
    tracing::debug!(
        event_log = enable_event_log,
        "daemon: Windows Service install options"
    );
    tracing::info!("daemon: installed Windows Service cfgd");
    Ok(notes)
}

/// The `sc.exe` exit status, and the error number in its message, for a
/// service that is not installed: "The specified service does not exist as
/// an installed service."
#[cfg(any(windows, test))]
const SC_SERVICE_DOES_NOT_EXIST: i32 = 1060;

/// What `sc query cfgd` says about the service.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServicePresence {
    Absent,
    Stopped,
    /// Installed and in any state other than STOPPED: running, or on its way
    /// to or from running.
    Active,
}

/// Ask the SCM whether the `cfgd` service is installed and whether it is
/// stopped.
#[cfg(any(windows, test))]
fn query_windows_service() -> Result<ServicePresence> {
    let output = crate::command_output(crate::sc_cmd().args(["query", "cfgd"])).map_err(|e| {
        DaemonError::ServiceInstallFailed {
            message: format!("sc.exe query failed: {}", e),
        }
    })?;
    let stdout = crate::stdout_lossy_trimmed(&output);
    if output.status.code() == Some(SC_SERVICE_DOES_NOT_EXIST)
        || stdout.contains(&format!("FAILED {SC_SERVICE_DOES_NOT_EXIST}"))
    {
        return Ok(ServicePresence::Absent);
    }
    if !output.status.success() {
        return Err(DaemonError::ServiceInstallFailed {
            message: format!("sc.exe query failed: {}", stdout),
        }
        .into());
    }
    Ok(if stdout.contains("STOPPED") {
        ServicePresence::Stopped
    } else {
        ServicePresence::Active
    })
}

/// The `key= value` pairs every registration of the service passes, the one
/// list `sc create` and `sc config` both take so a reinstall registers exactly
/// what a first install does. No `obj=` is given: `sc create` registers the
/// service as LocalSystem and `sc config` keeps the account it has.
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

/// Register the `cfgd` service with the command line `bin_args`: `sc create`
/// when it is not installed, otherwise `sc config` with the same arguments.
/// A service that is running is then stopped and waited on until STOPPED, so
/// the start that follows the install launches the new command line. One
/// still running after [`super::SERVICE_TRANSITION_TIMEOUT`] keeps its previous
/// command line, which the returned warning says.
#[cfg(any(windows, test))]
fn register_windows_service(bin_args: &str) -> Result<Vec<super::ServiceNote>> {
    let presence = query_windows_service()?;
    let verb = if presence == ServicePresence::Absent {
        "create"
    } else {
        "config"
    };
    // sc.exe requires key= and value as separate arguments
    let output = crate::command_output(
        crate::sc_cmd()
            .args([verb, "cfgd"])
            .args(service_registration_args(bin_args)),
    )
    .map_err(|e| DaemonError::ServiceInstallFailed {
        message: format!("sc.exe {verb} failed: {}", e),
    })?;

    if !output.status.success() {
        return Err(DaemonError::ServiceInstallFailed {
            message: format!(
                "sc.exe {verb} failed: {}",
                crate::stdout_lossy_trimmed(&output)
            ),
        }
        .into());
    }

    if presence != ServicePresence::Active {
        return Ok(Vec::new());
    }
    Ok(stop_windows_service().into_iter().collect())
}

/// The `sc.exe` exit status, and the error number in its message, for a
/// start of a service that is already running.
#[cfg(any(windows, test))]
const SC_SERVICE_ALREADY_RUNNING: i32 = 1056;

/// The `sc.exe` exit status, and the error number in its message, for a stop
/// of a service that is not running.
#[cfg(any(windows, test))]
const SC_SERVICE_NOT_ACTIVE: i32 = 1062;

/// Whether a failed `sc.exe` call answered with error `code`, by its exit
/// status or by the `FAILED <code>` its message carries.
#[cfg(any(windows, test))]
fn sc_failed_with(output: &std::process::Output, code: i32) -> bool {
    output.status.code() == Some(code)
        || crate::stdout_lossy_trimmed(output).contains(&format!("FAILED {code}:"))
}

/// What a failed `sc.exe` call printed: its `[SC] ... FAILED <code>:` line and
/// the message Windows printed under it, which sc writes to stdout (stderr
/// when stdout is empty), blank lines dropped and bounded for a detail slot.
#[cfg(any(windows, test))]
fn sc_failure_text(output: &std::process::Output) -> String {
    let stdout = crate::stdout_lossy_trimmed(output);
    let text = if stdout.is_empty() {
        crate::stderr_lossy_trimmed(output)
    } else {
        stdout
    };
    if text.is_empty() {
        return match output.status.code() {
            Some(code) => format!("sc.exe exited with status {code}"),
            None => "sc.exe ended without an exit status".to_string(),
        };
    }
    crate::output::captured_output_detail(text)
}

/// What `sc stop cfgd` answered.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
enum ScStop {
    /// The SCM accepted the stop.
    Issued,
    /// The service was not running, or is not installed.
    NotRunning,
    /// Windows refused the stop, or sc.exe could not be run; sc's own line,
    /// or why it could not run.
    Refused(String),
}

/// Ask the SCM to stop the `cfgd` service.
#[cfg(any(windows, test))]
fn issue_sc_stop() -> ScStop {
    match crate::command_output(crate::sc_cmd().args(["stop", "cfgd"])) {
        Err(e) => ScStop::Refused(format!("sc.exe could not be run: {e}")),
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

/// Stop the `cfgd` service and wait until the SCM reports it STOPPED. `None`
/// when it stopped; otherwise the warning the reinstall reports: Windows
/// refused the stop (sc's own line), or the service was still not stopped
/// after [`super::SERVICE_TRANSITION_TIMEOUT`]. A refused stop is not waited
/// on, since nothing is on its way to STOPPED.
#[cfg(any(windows, test))]
fn stop_windows_service() -> Option<super::ServiceNote> {
    const KEEPS_RUNNING: &str = "it keeps running its previous command line until it next starts";
    if let ScStop::Refused(why) = issue_sc_stop() {
        return Some(
            super::ServiceNote::new(
                crate::output::Role::Warn,
                format!("Windows refused to stop the cfgd service, so {KEEPS_RUNNING}"),
            )
            .detail(why),
        );
    }
    let stopped = super::wait_for_transition(super::SERVICE_TRANSITION_TIMEOUT, || {
        matches!(
            query_windows_service(),
            Ok(ServicePresence::Stopped | ServicePresence::Absent)
        )
    });
    if stopped {
        return None;
    }
    Some(
        super::ServiceNote::new(
            crate::output::Role::Warn,
            format!(
                "The cfgd service did not stop within {}s",
                super::SERVICE_TRANSITION_TIMEOUT.as_secs()
            ),
        )
        .detail(KEEPS_RUNNING),
    )
}

/// How a start of the `cfgd` Windows Service ended: refused by `sc start`
/// itself, or as `sc query cfgd` answered while the start was waited on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsStart {
    /// `sc start` failed (the service is disabled, its account cannot log
    /// on, ...), or sc.exe could not be run, so the service never started.
    /// `reason` is sc's own `[SC] StartService FAILED <code>:` line with the
    /// message under it, one per line, or why sc.exe could not run.
    Refused {
        /// What sc.exe said, or why it could not be run.
        reason: String,
    },
    /// The service reported RUNNING.
    Running,
    /// The service reported STOPPED after the start was issued: it started
    /// and its process ended (a daemon that failed on a missing config file,
    /// say). `exit_code` is the service-specific exit code when
    /// `WIN32_EXIT_CODE` is 1066, the Win32 exit code otherwise, and `None`
    /// when the answer carried neither.
    Stopped {
        /// The exit code the service stopped with.
        exit_code: Option<u32>,
    },
    /// Neither RUNNING nor STOPPED within the start timeout.
    TimedOut,
}

/// The `WIN32_EXIT_CODE` meaning the service returned a service-specific
/// exit code, which `SERVICE_EXIT_CODE` carries.
#[cfg(any(windows, test))]
const ERROR_SERVICE_SPECIFIC_ERROR: u32 = 1066;

/// Start the `cfgd` Windows Service and wait until `sc query` answers that it
/// is RUNNING or STOPPED. `sc start` returns as soon as the SCM accepts the
/// request, before the service transitions, so the state is only knowable by
/// polling. A service that dies at startup (a missing config file, a binPath
/// clap rejects) settles STOPPED, and the wait ends there with the exit code
/// it stopped with; the full timeout is spent only on a service that settles
/// in neither state. A start Windows refuses (any `sc start` failure but
/// "already running") is not polled: the service is still in the state it
/// was in, so a query would report a previous run's exit code.
#[cfg(any(windows, test))]
pub(crate) fn start_windows_service() -> Result<WindowsStart> {
    start_windows_service_within(super::SERVICE_TRANSITION_TIMEOUT)
}

/// [`start_windows_service`], waiting at most `timeout`.
#[cfg(any(windows, test))]
fn start_windows_service_within(timeout: std::time::Duration) -> Result<WindowsStart> {
    match crate::command_output(crate::sc_cmd().args(["start", "cfgd"])) {
        Err(e) => {
            return Ok(WindowsStart::Refused {
                reason: format!("sc.exe could not be run: {e}"),
            });
        }
        Ok(output)
            if !output.status.success() && !sc_failed_with(&output, SC_SERVICE_ALREADY_RUNNING) =>
        {
            return Ok(WindowsStart::Refused {
                reason: sc_failure_text(&output),
            });
        }
        Ok(_) => {}
    }

    let mut settled = None;
    super::wait_for_transition(timeout, || {
        settled = queried_start_state();
        settled.is_some()
    });
    let start = settled.unwrap_or(WindowsStart::TimedOut);
    if start == WindowsStart::TimedOut {
        // The install's own output says the service is not running.
        tracing::debug!(
            "daemon: Windows Service cfgd reached neither RUNNING nor STOPPED within the start timeout"
        );
    }
    Ok(start)
}

/// What one `sc query cfgd` answers about a start that was issued: RUNNING
/// or STOPPED, or `None` while the service is still on its way (or the query
/// gave no answer).
#[cfg(any(windows, test))]
fn queried_start_state() -> Option<WindowsStart> {
    let output = crate::command_output(crate::sc_cmd().args(["query", "cfgd"])).ok()?;
    let stdout = crate::stdout_lossy_trimmed(&output);
    let state = stdout
        .lines()
        .map(str::trim_start)
        .find(|line| line.starts_with("STATE"))?;
    if state.contains("RUNNING") {
        return Some(WindowsStart::Running);
    }
    if !state.contains("STOPPED") {
        return None;
    }
    let exit_code = match sc_query_code(&stdout, "WIN32_EXIT_CODE") {
        Some(ERROR_SERVICE_SPECIFIC_ERROR) => sc_query_code(&stdout, "SERVICE_EXIT_CODE"),
        win32 => win32,
    };
    Some(WindowsStart::Stopped { exit_code })
}

/// The number `sc query` prints on its `field` line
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

/// What `cfgd daemon install` reports for a start that ended as `start`. A
/// service that started and stopped gets a warning naming its exit code and
/// a line pointing at `sc query cfgd` and the service log; a start Windows
/// refused gets a warning carrying sc's own line and a line naming the start
/// to run once that is fixed; a start that timed out gets no line, and the
/// install's own report says the service is not yet running.
pub fn windows_start_report(start: WindowsStart) -> super::StartedService {
    let started = start == WindowsStart::Running;
    let notes = match start {
        WindowsStart::Running | WindowsStart::TimedOut => Vec::new(),
        WindowsStart::Refused { reason } => vec![
            super::ServiceNote::new(
                crate::output::Role::Warn,
                "Windows refused to start the cfgd service",
            )
            .detail(reason),
            super::ServiceNote::new(
                crate::output::Role::Info,
                "Start it with `sc start cfgd` once the cause sc.exe reported is fixed",
            )
            .remedy(),
        ],
        WindowsStart::Stopped { exit_code } => {
            let subject = match exit_code {
                Some(code) => {
                    format!("Started the cfgd service, but it stopped with exit code {code}")
                }
                None => "Started the cfgd service, but it stopped".to_string(),
            };
            vec![
                super::ServiceNote::new(crate::output::Role::Warn, subject),
                super::ServiceNote::new(
                    crate::output::Role::Info,
                    "Find out why it stopped with `sc query cfgd` and the service log",
                )
                .remedy(),
            ]
        }
    };
    super::StartedService { started, notes }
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

    let _ = crate::command_output(crate::reg_cmd().args([
        "add",
        key,
        "/v",
        "EventMessageFile",
        "/t",
        "REG_EXPAND_SZ",
        "/d",
        msg_file,
        "/f",
    ]));

    // TypesSupported = 0x7 → ERROR | WARNING | INFORMATION (the three the
    // Layer emits). Higher bits would cover audit success/failure if those
    // are ever surfaced.
    let _ = crate::command_output(crate::reg_cmd().args([
        "add",
        key,
        "/v",
        "TypesSupported",
        "/t",
        "REG_DWORD",
        "/d",
        "0x7",
        "/f",
    ]));
}

/// Uninstall cfgd Windows Service via sc.exe: stop it, then delete it. A stop
/// Windows refuses is a warning in the returned notes, and the service is not
/// reported stopped.
#[cfg(windows)]
pub(crate) fn uninstall_windows_service() -> Result<super::UninstalledService> {
    let nothing = || super::UninstalledService {
        removed: false,
        stopped: false,
        notes: Vec::new(),
    };
    if super::manager_withheld_under_test(crate::SC_BIN_ENV) {
        return Ok(nothing());
    }
    // A refused stop does not block the delete: the SCM removes a service
    // marked for deletion once it stops.
    let stop_refused = match issue_sc_stop() {
        ScStop::Refused(why) => Some(why),
        ScStop::Issued | ScStop::NotRunning => None,
    };

    let output = crate::command_output(crate::sc_cmd().args(["delete", "cfgd"])).map_err(|e| {
        DaemonError::ServiceInstallFailed {
            message: format!("sc.exe delete failed: {}", e),
        }
    })?;

    if !output.status.success() {
        let stdout = crate::stdout_lossy_trimmed(&output);
        // Error 1060 = "The specified service does not exist as an installed service."
        // Treat this as a noop — uninstalling a non-existent service is idempotent.
        if stdout.contains("1060") || stdout.contains("does not exist") {
            tracing::debug!("daemon: Windows Service cfgd not found, nothing to remove");
            return Ok(nothing());
        }
        return Err(DaemonError::ServiceInstallFailed {
            message: format!("sc.exe delete failed: {}", stdout),
        }
        .into());
    }

    // Best-effort: drop the Event Log source registration. Idempotent —
    // `reg delete` on a non-existent key returns non-zero but causes no harm.
    let _ = crate::command_output(crate::reg_cmd().args([
        "delete",
        r"HKLM\SYSTEM\CurrentControlSet\Services\EventLog\Application\cfgd",
        "/f",
    ]));

    tracing::info!("daemon: removed Windows Service cfgd");
    Ok(super::UninstalledService {
        removed: true,
        stopped: stop_refused.is_none(),
        notes: stop_refused
            .map(stop_refused_on_uninstall)
            .into_iter()
            .collect(),
    })
}

/// The warning `cfgd daemon uninstall` reports when Windows refused to stop
/// the service it then deleted, carrying sc's own line.
#[cfg(any(windows, test))]
fn stop_refused_on_uninstall(why: String) -> super::ServiceNote {
    super::ServiceNote::new(
        crate::output::Role::Warn,
        "Windows refused to stop the cfgd service, so it keeps running until it stops and Windows removes it then",
    )
    .detail(why)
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
/// `SERVICE_STOPPED`, so `sc query` shows `SERVICE_EXIT_CODE : 1`. cfgd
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
/// after its loop ended would hide the failure from `sc query` and from any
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
        assert_eq!(launch.profile_override.as_deref(), Some("srv"), "--profile");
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
            launch.profile_override.as_deref(),
            Some(profile),
            "--profile"
        );
        assert_eq!(launch.scope, crate::Scope::System, "--scope system");
        assert_eq!(launch.dirs.state_dir, dirs.state_dir, "--state-dir");
        assert_eq!(launch.dirs.runtime_dir, dirs.runtime_dir, "--runtime-dir");
        assert_eq!(launch.dirs.cache_dir, dirs.cache_dir, "--cache-dir");
    }

    /// A stand-in for `sc.exe` that keeps the service's state in a file beside
    /// it, so a stop is seen by the query after it the way the SCM's is.
    /// `state` is `absent`, `STOPPED` or `RUNNING`; `config_exit` is what
    /// `sc config` exits with; `sc start` leaves the service RUNNING
    /// ([`ScStandIn::starting_into`] for any other answer, and
    /// [`ScStandIn::refusing`] for a verb Windows refuses). Every invocation
    /// is appended to `argv.log`.
    #[cfg(unix)]
    struct ScStandIn {
        dir: tempfile::TempDir,
        // Declared after the seam so the seam is removed before the lock is
        // released.
        _seam: crate::test_helpers::EnvVarGuard,
        _lock: crate::test_helpers::ExclusiveEnvGuard,
    }

    #[cfg(unix)]
    impl ScStandIn {
        fn install(state: &str, config_exit: i32) -> Self {
            Self::starting_into(state, config_exit, "RUNNING")
        }

        /// [`ScStandIn::install`], with `sc start` leaving `after_start` as
        /// what the next `sc query` prints after `STATE :`, its following
        /// lines included.
        fn starting_into(state: &str, config_exit: i32, after_start: &str) -> Self {
            Self::build(state, config_exit, after_start, "")
        }

        /// [`ScStandIn::install`], with `sc <verb>` answering as real sc.exe
        /// does when Windows refuses it: `[SC] <call> FAILED <code>:`, a
        /// blank line and `message`, exit status `code`, and the service's
        /// state left as it was.
        fn refusing(state: &str, verb: &str, code: i32, message: &str) -> Self {
            let call = match verb {
                "start" => "StartService",
                _ => "ControlService",
            };
            Self::build(
                state,
                0,
                "RUNNING",
                &format!(
                    "if [ \"$1\" = {verb} ]; then\n\
                     printf '[SC] {call} FAILED {code}:\\n\\n{message}\\n'\n\
                     exit {code}\n\
                     fi\n"
                ),
            )
        }

        fn build(state: &str, config_exit: i32, after_start: &str, refusal: &str) -> Self {
            let dir = tempfile::TempDir::new().unwrap();
            let d = dir.path().display();
            std::fs::write(dir.path().join("state"), state).unwrap();
            let script = format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$*\" >> '{d}/argv.log'\n\
                 {refusal}\
                 state=$(cat '{d}/state')\n\
                 case \"$1\" in\n\
                 query)\n\
                   if [ \"$state\" = absent ]; then\n\
                     printf '[SC] EnumQueryServicesStatus:OpenService FAILED 1060:\\n\\n\
                 The specified service does not exist as an installed service.\\n'\n\
                     exit 36\n\
                   fi\n\
                   printf 'SERVICE_NAME: cfgd\\n        STATE              : %s\\n' \"$state\" ;;\n\
                 create) printf STOPPED > '{d}/state'; printf '[SC] CreateService SUCCESS\\n' ;;\n\
                 config)\n\
                   if [ {config_exit} -ne 0 ]; then\n\
                     printf '[SC] ChangeServiceConfig FAILED 5:\\n\\nAccess is denied.\\n'\n\
                     exit {config_exit}\n\
                   fi\n\
                   printf '[SC] ChangeServiceConfig SUCCESS\\n' ;;\n\
                 stop) printf STOPPED > '{d}/state' ;;\n\
                 start) printf '%s' '{after_start}' > '{d}/state' ;;\n\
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

        fn argv(&self) -> Vec<String> {
            // absent-file-ok: a stand-in nothing ran never wrote its log
            std::fs::read_to_string(self.dir.path().join("argv.log"))
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect()
        }
    }

    #[cfg(unix)]
    const BIN_ARGS: &str = "cfgd.exe daemon service";

    #[cfg(unix)]
    fn registration(verb: &str) -> String {
        std::iter::once(verb)
            .chain(std::iter::once("cfgd"))
            .chain(service_registration_args(BIN_ARGS))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// A start after which `sc query` answers STOPPED ends the wait at that
    /// first query, with the exit code the service stopped with: the
    /// service-specific code when `WIN32_EXIT_CODE` is 1066, the Win32 code
    /// otherwise.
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
            ("STOPPED", None),
        ] {
            let sc = ScStandIn::starting_into("STOPPED", 0, after_start);

            let start = start_windows_service().expect("start");

            assert_eq!(start, WindowsStart::Stopped { exit_code }, "{after_start}");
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

        let start = start_windows_service_within(std::time::Duration::from_secs(1)).expect("start");

        assert_eq!(start, WindowsStart::TimedOut);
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
    /// the query would answer STOPPED with the previous run's exit code. The
    /// outcome carries sc's own FAILED line and the message under it.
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

        let start = start_windows_service().expect("start");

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
        let sc = ScStandIn::refusing(
            "RUNNING",
            "start",
            SC_SERVICE_ALREADY_RUNNING,
            "An instance of the service is already running.",
        );

        let start = start_windows_service().expect("start");

        assert_eq!(start, WindowsStart::Running);
        assert_eq!(sc.argv(), ["start cfgd", "query cfgd"]);
    }

    /// An sc.exe that cannot be run refuses the start with why, and nothing
    /// is polled.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_start_whose_sc_cannot_be_run_is_refused_with_why() {
        let sc = ScStandIn::install("STOPPED", 0);
        std::fs::remove_file(sc.dir.path().join("sc")).unwrap();

        let start = start_windows_service().expect("start");

        assert!(
            matches!(&start, WindowsStart::Refused { reason } if reason.starts_with("sc.exe could not be run: ")),
            "{start:?}"
        );
    }

    /// A reinstall whose stop Windows refuses warns with sc's own line and
    /// waits on nothing; a stop of a service that is not running is no
    /// refusal.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_reinstall_whose_stop_windows_refuses_warns_with_scs_own_line() {
        let invalid = "The requested control is not valid for this service.";
        let sc = ScStandIn::refusing("RUNNING", "stop", 1052, invalid);

        let notes = register_windows_service(BIN_ARGS).expect("the config succeeds");

        let lines: Vec<_> = notes
            .iter()
            .map(|n| (n.role, n.subject.as_str(), n.detail.as_deref()))
            .collect();
        let detail = format!("[SC] ControlService FAILED 1052:\n{invalid}");
        assert_eq!(
            lines,
            [(
                crate::output::Role::Warn,
                "Windows refused to stop the cfgd service, so it keeps running its previous command line until it next starts",
                Some(detail.as_str())
            )]
        );
        assert_eq!(
            sc.argv(),
            ["query cfgd", &registration("config"), "stop cfgd"]
        );
        drop(sc);

        let _sc = ScStandIn::refusing(
            "STOPPED",
            "stop",
            SC_SERVICE_NOT_ACTIVE,
            "The service has not been started.",
        );
        assert_eq!(issue_sc_stop(), ScStop::NotRunning);
    }

    /// The uninstall's warning for a stop Windows refused carries sc's line
    /// and says the service goes once it stops.
    #[test]
    fn a_refused_stop_on_uninstall_warns_with_scs_own_line() {
        let note = stop_refused_on_uninstall("[SC] ControlService FAILED 1052:\nx".to_string());
        assert_eq!(note.role, crate::output::Role::Warn);
        assert_eq!(
            note.subject,
            "Windows refused to stop the cfgd service, so it keeps running until it stops and Windows removes it then"
        );
        assert_eq!(
            note.detail.as_deref(),
            Some("[SC] ControlService FAILED 1052:\nx")
        );
    }

    /// Each way a start ends reports its own lines: a start that stopped
    /// names its exit code and where to find out why, a refused start carries
    /// sc's line and the start to run once it is fixed, and a running or
    /// timed-out start adds none.
    #[test]
    fn each_way_a_start_ends_reports_its_own_lines() {
        let running = windows_start_report(WindowsStart::Running);
        assert!(running.started);
        assert!(running.notes.is_empty());

        let timed_out = windows_start_report(WindowsStart::TimedOut);
        assert!(!timed_out.started);
        assert!(timed_out.notes.is_empty());

        let refused = windows_start_report(WindowsStart::Refused {
            reason: "[SC] StartService FAILED 1058:\ndisabled".to_string(),
        });
        assert!(!refused.started);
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
                    Some("[SC] StartService FAILED 1058:\ndisabled"),
                    false
                ),
                (
                    crate::output::Role::Info,
                    "Start it with `sc start cfgd` once the cause sc.exe reported is fixed",
                    None,
                    true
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
            let stopped = windows_start_report(WindowsStart::Stopped { exit_code });
            assert!(!stopped.started);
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
                        "Find out why it stopped with `sc query cfgd` and the service log",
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
        let notes = register_windows_service(BIN_ARGS).expect("the create succeeds");
        assert_eq!(
            start_windows_service().unwrap(),
            WindowsStart::Running,
            "the service started"
        );

        assert!(notes.is_empty());
        assert_eq!(
            registration("create"),
            "create cfgd binPath= cfgd.exe daemon service start= auto \
             DisplayName= cfgd Configuration Manager"
        );
        assert_eq!(
            sc.argv(),
            [
                "query cfgd",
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

        let notes =
            install_windows_service(binary, config, None, false, crate::Scope::System, &dirs)
                .expect("the config succeeds");
        assert_eq!(
            start_windows_service().unwrap(),
            WindowsStart::Running,
            "the service started"
        );

        assert!(notes.is_empty(), "a reinstall reads as a first install");
        let config_line = std::iter::once("config")
            .chain(std::iter::once("cfgd"))
            .chain(service_registration_args(&bin_args))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            sc.argv(),
            [
                "query cfgd",
                &config_line,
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
        let notes = register_windows_service(BIN_ARGS).expect("the config succeeds");
        assert_eq!(
            start_windows_service().unwrap(),
            WindowsStart::Running,
            "the service started"
        );

        assert!(notes.is_empty());
        assert_eq!(
            sc.argv(),
            [
                "query cfgd",
                &registration("config"),
                "start cfgd",
                "query cfgd"
            ]
        );
    }

    /// A `sc config` that fails is an install error naming `sc.exe config`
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
        assert_eq!(sc.argv(), ["query cfgd", &registration("config")]);
    }
}
