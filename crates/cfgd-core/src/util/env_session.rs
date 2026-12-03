//! Live-session environment refresh — the controlled shell-out layer for
//! making the current user's already-running session managers spawn new
//! processes with updated environment variables, without a re-login.
//!
//! This is the single home for the per-platform shell-outs (`launchctl`,
//! `systemctl --user`, `setx`) so both `spec.env` (user scope, via the
//! reconciler) and `spec.system.environment` (the system configurator) share
//! one implementation rather than open-coding it twice. The per-tool setters
//! are not `#[cfg]`-gated so they stay directly testable on any host: every
//! command here is built through [`crate::tool_cmd`], so a test points the
//! matching `CFGD_*_BIN` variable at a shim and observes the argv instead of
//! reaching the real session. See `.claude/rules/module-boundaries.md`.

use std::collections::BTreeMap;
use std::process::Command;
use std::time::Duration;

use crate::SYSTEMCTL_BIN_ENV;

/// Live-refresh shell-outs are local and fast; bound them anyway so a wedged
/// session bus (`systemctl --user` with no user D-Bus) can't hang an apply.
const ENV_REFRESH_TIMEOUT: Duration = Duration::from_secs(10);

/// What one live-session setter did.
///
/// The setters REPORT nothing themselves. Where a diagnostic belongs — attached
/// under an open action line, or settled on its own — is a question only the
/// caller can answer, and `util/` is the leaf every other module imports: a leaf
/// that reaches up into `providers` for a sink would invert that direction to
/// answer a question that is not its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionSet {
    /// The session manager accepted the value.
    Applied,
    /// There is no session manager to talk to; nothing was attempted, and
    /// nothing is worth telling the user.
    Unavailable,
    /// The setter ran and failed. The string is its one-line diagnostic, already
    /// collapsed, ready for the caller to report.
    Failed(String),
}

impl SessionSet {
    /// The diagnostic the caller should narrate, if there is one.
    pub fn failure(self) -> Option<String> {
        match self {
            SessionSet::Failed(message) => Some(message),
            _ => None,
        }
    }
}

/// What a whole [`refresh_session_env`] pass did, so its caller narrates the
/// failures under whichever action line is open.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SessionRefresh {
    /// Variables whose live value actually changed.
    pub changed: usize,
    /// Variables left alone because no session manager answered — distinct
    /// from a variable already at its desired value, so the caller can tell
    /// "nothing to do" from "nothing was possible" (see `SessionSet::Unavailable`).
    /// On Linux the probe is per-dispatch, so one run's unavailable count is
    /// all-or-nothing, but counting rather than flagging needs no such
    /// assumption from its caller.
    pub unavailable: usize,
    /// One already-collapsed diagnostic per setter that failed.
    pub failures: Vec<String>,
}

/// Test seams for the session managers. Unlike every other target cfgd writes,
/// these commands address a running session manager and the Windows registry —
/// neither is a path, so no test home, temp dir or `XDG_*` override can contain
/// them. Redirecting the binary is the only sandbox available.
///
/// `systemctl`'s and `reg`'s seams are named in `util/process.rs` rather than
/// here, because the system configurators spawn both too and one spelling has
/// to cover each.
///
/// Tool-override entry point: public so a consumer's tests can name the
/// variable that redirects `launchctl`; [`launchctl_cmd`] is the factory that
/// reads it.
pub const LAUNCHCTL_BIN_ENV: &str = "CFGD_LAUNCHCTL_BIN";
/// The `setx` seam, the Windows counterpart of [`LAUNCHCTL_BIN_ENV`].
///
/// Tool-override entry point: public so a consumer's tests can name the
/// variable that redirects `setx`; [`setx_cmd`] is the factory that reads it.
pub const SETX_BIN_ENV: &str = "CFGD_SETX_BIN";

/// The one-line detail every surface uses for a session refresh that had
/// nothing to talk to. The planner renders it ahead of the run, the apply
/// settles with it, and the status dashboard reports it — three surfaces, one
/// sentence.
pub const NO_SESSION_MANAGER: &str = "no session manager";

/// Whether this host has a session manager [`refresh_session_env`] could
/// reach, answered from the same seam the setter spawns through.
///
/// A probe, not an attempt: it is what lets a plan say up front that the
/// publish will be skipped, instead of promising work cfgd already knows it
/// cannot do.
pub fn session_manager_available() -> bool {
    if cfg!(windows) {
        crate::command_available_with_seam(SETX_BIN_ENV, "setx")
    } else if cfg!(target_os = "macos") {
        crate::launchctl_available()
    } else {
        crate::systemctl_available()
    }
}

/// Which output stream a failing setter writes its diagnostic to.
enum ErrStream {
    Stdout,
    Stderr,
}

/// The `launchctl` a session write spawns: the program [`LAUNCHCTL_BIN_ENV`]
/// names, else `launchctl` on the `PATH`. Under test it refuses to hand back
/// the real tool when the seam is unset.
pub fn launchctl_cmd() -> Command {
    refuse_unseamed_session_write(LAUNCHCTL_BIN_ENV);
    crate::tool_cmd(LAUNCHCTL_BIN_ENV, "launchctl")
}

/// The `setx` a session write spawns: the program [`SETX_BIN_ENV`] names,
/// else `setx` on the `PATH`. Under test it refuses to hand back the real tool
/// when the seam is unset.
pub fn setx_cmd() -> Command {
    refuse_unseamed_session_write(SETX_BIN_ENV);
    crate::tool_cmd(SETX_BIN_ENV, "setx")
}

/// macOS: set a variable in the current launchd session (`launchctl setenv`).
pub fn launchctl_setenv(key: &str, value: &str) -> SessionSet {
    launchctl_setenv_with(launchctl_cmd(), key, value)
}

/// [`launchctl_setenv`] spawned through `launchctl`, a `Command` for the
/// program to run.
///
/// Tool-override entry point: a configurator that carries its own
/// `launchctl` hands it in here, and hands in [`launchctl_cmd`] otherwise, so
/// both reach the one setter.
pub fn launchctl_setenv_with(mut launchctl: Command, key: &str, value: &str) -> SessionSet {
    launchctl.args(["setenv", key, value]);
    run_setter(
        launchctl,
        &format!("launchctl setenv {key}"),
        ErrStream::Stderr,
    )
}

/// Windows: persist a user variable to `HKCU\Environment` (`setx`). `setx`
/// reports failures on stdout, not stderr.
pub fn windows_setx(key: &str, value: &str) -> SessionSet {
    windows_setx_with(setx_cmd(), key, value)
}

/// [`windows_setx`] spawned through `setx`, a `Command` for the program to
/// run.
///
/// Tool-override entry point: a configurator that carries its own `setx`
/// hands it in here, and hands in [`setx_cmd`] otherwise, so both reach the
/// one setter.
pub fn windows_setx_with(mut setx: Command, key: &str, value: &str) -> SessionSet {
    setx.args([key, value]);
    run_setter(setx, &format!("setx {key}"), ErrStream::Stdout)
}

/// Linux/BSD: register a variable with the systemd user manager so units it
/// later spawns inherit it. Best-effort — absent `systemctl` is a no-op.
fn systemctl_user_setenv(key: &str, value: &str) -> SessionSet {
    if !crate::systemctl_available() {
        return SessionSet::Unavailable;
    }
    refuse_unseamed_session_write(SYSTEMCTL_BIN_ENV);
    let mut cmd = crate::systemctl_cmd();
    cmd.args(["--user", "set-environment", &format!("{key}={value}")]);
    run_setter(
        cmd,
        &format!("systemctl --user set-environment {key}"),
        ErrStream::Stderr,
    )
}

/// Under `cargo test`, writing the live session without a shim is a bug, so it
/// aborts the test instead of proceeding.
///
/// The other destructive surfaces cfgd manages are paths, and a test home takes
/// them out of reach. A session manager cannot be redirected that way, so the
/// discipline of "pin the scope, or point the seam somewhere harmless" is the
/// only thing standing between an unrelated apply-path test and the operator's
/// own login session — and that discipline has already failed once, rewriting
/// this workstation's env surfaces. Refusing by construction is what makes the
/// per-test fixes stay fixed.
#[cfg(any(test, feature = "test-helpers"))]
fn refuse_unseamed_session_write(seam: &str) {
    // A sibling test pins this seam under the PATH lock; the read waits it out.
    let _seam_guard = crate::test_helpers::path_env_read_guard();
    assert!(
        crate::tool_override(seam).is_some(),
        "{seam} must point at a shim before a test reads or writes the live session; \
         a test that does not mean to reach the session should pin its env scope instead"
    );
}

#[cfg(not(any(test, feature = "test-helpers")))]
fn refuse_unseamed_session_write(_seam: &str) {}

/// The seams every tool this host's refresh reads or writes the session
/// through: `setx` and the `reg` read-back on Windows, `launchctl` on macOS,
/// `systemctl --user` everywhere else.
fn session_seams() -> &'static [&'static str] {
    if cfg!(windows) {
        &[SETX_BIN_ENV, crate::REG_BIN_ENV]
    } else if cfg!(target_os = "macos") {
        &[LAUNCHCTL_BIN_ENV]
    } else {
        &[SYSTEMCTL_BIN_ENV]
    }
}

/// Refuse, under test, a session refresh with any of this host's session
/// seams unset, before anything reads the session. Judged on the seam alone,
/// so whether a test is refused never turns on what the developer's own
/// session already holds or on which tools the developer's `PATH` carries.
fn refuse_unseamed_session_access() {
    for seam in session_seams() {
        refuse_unseamed_session_write(seam);
    }
}

fn run_setter(mut cmd: Command, label: &str, err_stream: ErrStream) -> SessionSet {
    match crate::command_output_with_timeout(&mut cmd, ENV_REFRESH_TIMEOUT) {
        Ok(output) if output.status.success() => SessionSet::Applied,
        Ok(output) => {
            let detail = match err_stream {
                ErrStream::Stdout => crate::stdout_lossy_trimmed(&output),
                ErrStream::Stderr => crate::stderr_lossy_trimmed(&output),
            };
            SessionSet::Failed(format!(
                "{label} failed: {}",
                crate::output::collapse_to_subject_line(&detail)
            ))
        }
        Err(e) => SessionSet::Failed(format!(
            "{label} failed: {}",
            crate::output::collapse_to_subject_line(&e)
        )),
    }
}

/// Refresh the current user's live session so newly-spawned processes see
/// `vars` without a re-login. Best-effort and idempotent: a variable already
/// set to the same value is skipped.
///
/// Dispatches to the platform mechanism: macOS `launchctl setenv`, Linux
/// `systemctl --user set-environment`, Windows `setx`. The durable
/// file/registry targets written elsewhere are authoritative, so a failure here
/// never aborts an apply — it comes back in [`SessionRefresh::failures`] for the
/// caller to narrate wherever its own output belongs.
pub fn refresh_session_env(vars: &[(String, String)]) -> SessionRefresh {
    let mut refresh = SessionRefresh::default();
    if vars.is_empty() {
        return refresh;
    }
    refuse_unseamed_session_access();
    let bulk = bulk_session_env();
    for (key, value) in vars {
        let current = bulk.get(key).cloned().or_else(|| read_session_var(key));
        if current.as_deref() == Some(value.as_str()) {
            continue;
        }
        let outcome = if cfg!(windows) {
            windows_setx(key, value)
        } else if cfg!(target_os = "macos") {
            launchctl_setenv(key, value)
        } else {
            systemctl_user_setenv(key, value)
        };
        match outcome {
            SessionSet::Applied => refresh.changed += 1,
            SessionSet::Unavailable => refresh.unavailable += 1,
            SessionSet::Failed(message) => refresh.failures.push(message),
        }
    }
    refresh
}

/// Cheap whole-environment read where one call suffices (Linux `systemctl
/// --user show-environment`). macOS/Windows return empty and fall back to the
/// per-variable [`read_session_var`].
fn bulk_session_env() -> BTreeMap<String, String> {
    refuse_unseamed_session_access();
    if cfg!(all(unix, not(target_os = "macos"))) {
        if !crate::systemctl_available() {
            return BTreeMap::new();
        }
        let mut cmd = crate::systemctl_cmd();
        cmd.args(["--user", "show-environment"]);
        match crate::command_output_with_timeout(&mut cmd, ENV_REFRESH_TIMEOUT) {
            Ok(o) if o.status.success() => parse_kv_lines(&String::from_utf8_lossy(&o.stdout)),
            _ => BTreeMap::new(),
        }
    } else {
        BTreeMap::new()
    }
}

/// Per-variable current value, for platforms without a cheap bulk dump.
fn read_session_var(key: &str) -> Option<String> {
    refuse_unseamed_session_access();
    if cfg!(target_os = "macos") {
        let mut cmd = crate::tool_cmd(LAUNCHCTL_BIN_ENV, "launchctl");
        cmd.args(["getenv", key]);
        match crate::command_output_with_timeout(&mut cmd, ENV_REFRESH_TIMEOUT) {
            // launchctl getenv exits 0 with empty stdout when unset.
            Ok(o) if o.status.success() => {
                let v = crate::stdout_lossy_trimmed(&o);
                (!v.is_empty()).then_some(v)
            }
            _ => None,
        }
    } else if cfg!(windows) {
        let mut cmd = crate::reg_cmd();
        cmd.args(["query", r"HKCU\Environment", "/v", key]);
        match crate::command_output_with_timeout(&mut cmd, ENV_REFRESH_TIMEOUT) {
            Ok(o) if o.status.success() => {
                parse_reg_value(&String::from_utf8_lossy(&o.stdout), key)
            }
            _ => None,
        }
    } else {
        // Linux/BSD are covered by the bulk `show-environment` read.
        None
    }
}

/// Parse `KEY=VALUE` lines (e.g. `systemctl --user show-environment`).
fn parse_kv_lines(s: &str) -> BTreeMap<String, String> {
    s.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.to_string()))
        .collect()
}

/// Extract a single value from `reg query HKCU\Environment /v KEY` output,
/// whose data line is `<indent>KEY    REG_SZ|REG_EXPAND_SZ    value`.
fn parse_reg_value(s: &str, key: &str) -> Option<String> {
    for line in s.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix(key) {
            let rest = rest.trim_start();
            for ty in ["REG_SZ", "REG_EXPAND_SZ"] {
                if let Some(value) = rest.strip_prefix(ty) {
                    return Some(value.trim().to_string());
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_kv_lines_splits_first_equals() {
        let map = parse_kv_lines("PATH=/usr/bin:/bin\nEDITOR=nvim\nLANG=en_US.UTF-8\n");
        assert_eq!(map.get("PATH").map(String::as_str), Some("/usr/bin:/bin"));
        assert_eq!(map.get("EDITOR").map(String::as_str), Some("nvim"));
        assert_eq!(map.get("LANG").map(String::as_str), Some("en_US.UTF-8"));
    }

    #[test]
    fn parse_reg_value_extracts_reg_sz_and_misses_absent() {
        let out = "\r\nHKEY_CURRENT_USER\\Environment\r\n    EDITOR    REG_SZ    nvim\r\n"; // space-run-ok: a fixture reproducing `reg query`'s column-aligned output.
        assert_eq!(parse_reg_value(out, "EDITOR").as_deref(), Some("nvim"));
        assert_eq!(parse_reg_value(out, "MISSING"), None);
    }

    #[test]
    fn refresh_session_env_empty_is_noop() {
        assert_eq!(refresh_session_env(&[]), SessionRefresh::default());
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn launchctl_setenv_sends_the_pair_through_the_seam() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("argv.log");
        let shim = crate::test_helpers::write_tool_shim(
            tmp.path(),
            "launchctl",
            &[crate::test_helpers::ShimArm::always(
                "shim said no\n",
                "",
                0,
            )],
        );
        let shim = shim.to_string_lossy().into_owned();
        let _seam = crate::test_helpers::EnvVarGuard::set(LAUNCHCTL_BIN_ENV, &shim);

        assert_eq!(launchctl_setenv("EDITOR", "nvim"), SessionSet::Applied);
        assert_eq!(
            std::fs::read_to_string(&log).unwrap().trim(),
            "setenv EDITOR nvim"
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn windows_setx_failure_returns_the_tools_own_diagnostic() {
        let tmp = tempfile::tempdir().unwrap();
        let shim = crate::test_helpers::write_tool_shim(
            tmp.path(),
            "setx",
            &[crate::test_helpers::ShimArm::always(
                "shim said no\n",
                "",
                1,
            )],
        );
        let shim = shim.to_string_lossy().into_owned();
        let _seam = crate::test_helpers::EnvVarGuard::set(SETX_BIN_ENV, &shim);

        let failure = windows_setx("EDITOR", "nvim")
            .failure()
            .expect("a non-zero setx must come back as a failure the caller can narrate");
        assert!(
            failure.contains("setx EDITOR failed") && failure.contains("shim said no"),
            "a failing setter must quote the tool's own stdout: {failure}"
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    #[should_panic(expected = "CFGD_LAUNCHCTL_BIN")]
    fn an_unseamed_session_write_is_refused_under_test() {
        let _unset = crate::test_helpers::EnvVarGuard::unset(LAUNCHCTL_BIN_ENV);
        launchctl_setenv("EDITOR", "nvim");
    }

    /// The refusal fires before the session is read, with a value the
    /// session may already hold: whether a test is refused cannot turn on the
    /// developer's own session.
    #[test]
    #[serial_test::serial]
    fn an_unseamed_refresh_is_refused_before_the_session_is_read() {
        let _unset: Vec<_> = session_seams()
            .iter()
            .map(|seam| crate::test_helpers::EnvVarGuard::unset(seam))
            .collect();
        let refused = std::panic::catch_unwind(|| {
            refresh_session_env(&[("PATH".to_string(), String::new())])
        });
        assert!(refused.is_err(), "an unseamed refresh must be refused");
        assert!(std::panic::catch_unwind(bulk_session_env).is_err());
        assert!(std::panic::catch_unwind(|| read_session_var("PATH")).is_err());
    }

    /// Every seam the session shims set is removed while the spawn lock is
    /// still held; `ToolShim`'s drop refuses a removal after the lock went.
    #[test]
    #[serial_test::serial]
    fn the_session_shims_remove_every_seam_under_the_spawn_lock() {
        let seams = [
            SYSTEMCTL_BIN_ENV,
            LAUNCHCTL_BIN_ENV,
            SETX_BIN_ENV,
            crate::REG_BIN_ENV,
        ];
        let shims = crate::test_helpers::SessionManagerShims::install();
        assert!(seams.iter().all(|s| std::env::var_os(s).is_some()));
        drop(shims);
        assert!(seams.iter().all(|s| std::env::var_os(s).is_none()));
    }

    /// The systemd-dispatch branch only exists on Linux/BSD builds:
    /// `refresh_session_env`'s `cfg!(target_os)` arms are compile-time constants
    /// fixed to the build target, so this gate mirrors them explicitly — on a
    /// macOS build the same source would compile to the `launchctl` branch.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    #[serial_test::serial]
    fn refresh_session_env_reports_unavailable_when_no_session_manager_answers() {
        // A path that does not exist: `command_available_with_seam` treats a
        // seam pointed at a missing file as "not available", which is what an
        // unprovisioned machine with no systemd user manager looks like —
        // never an unset seam, which the write path refuses under test.
        let _seam = crate::test_helpers::EnvVarGuard::set(SYSTEMCTL_BIN_ENV, "/no/such/systemctl");

        let refresh = refresh_session_env(&[("EDITOR".to_string(), "nvim".to_string())]);

        assert_eq!(
            refresh.changed, 0,
            "no session manager could apply anything"
        );
        assert!(
            refresh.unavailable >= 1,
            "the unattempted variable must be counted as unavailable, not silently dropped"
        );
        assert!(
            refresh.failures.is_empty(),
            "an absent session manager is not a failure: {:?}",
            refresh.failures
        );
    }
}
