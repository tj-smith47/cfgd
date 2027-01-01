//! Shared helpers used across package manager implementations.
//!
//! Process execution wrappers (`run_pkg_cmd*`), sudo helpers, brew detection +
//! invocation, generic system bootstrap routines, post-install caveat extraction,
//! and small string-trimming helpers for package name normalization.

use std::path::PathBuf;
use std::process::{Command, Output};

use cfgd_core::command_available;
use cfgd_core::errors::{PackageError, Result};
use cfgd_core::output::{CommandOutput, Role, collapse_to_subject_line};
use cfgd_core::providers::{ActionNote, PackageContext};

/// Compute the canonical env-var seam name for a package-manager binary.
/// Pattern: `CFGD_<NAME>_BIN`, with hyphens turned into underscores so
/// `brew-cask` maps to `CFGD_BREW_CASK_BIN`.
pub fn tool_seam_var(name: &str) -> String {
    format!("CFGD_{}_BIN", name.to_uppercase().replace('-', "_"))
}

/// Canonical package name for the managers whose package ids are matched
/// case-INSENSITIVELY (Windows: chocolatey, scoop, winget). `choco list` /
/// `scoop export` / `winget list` echo an id in its REGISTERED case (e.g. `Wget`,
/// `Cosign`), while a user writes `wget` in the profile. Folding both the
/// installed-side parse AND `package_identity` (desired side) through this makes
/// install-idempotency, prune, and per-package tracking keys agree regardless of
/// case. Must NOT be applied to the case-sensitive Unix managers (apt/dnf/brew/…),
/// where distinct-case names can be distinct packages.
pub(super) fn canonical_ci_pkg_name(name: &str) -> String {
    name.to_ascii_lowercase()
}

/// Locate a package-manager binary: the `CFGD_<NAME>_BIN` seam, then `$PATH`,
/// then the first entry of `fallbacks` that exists. `None` when nothing is
/// found, matching the `find_X() -> Option<PathBuf>` shape the cargo, pipx and
/// go managers had open-coded.
///
/// A SET seam answers alone, the file it names being absent included, the same
/// rule [`cfgd_core::command_available_with_seam`] and [`brew_available`] hold
/// to. The fallbacks are absolute paths a manager keeps its toolchain at
/// (`/usr/local/go/bin/go`), so a seam that fell through to them when the file
/// it names is absent is a seam that cannot say this host has no go — and a
/// test emptying `PATH` to mean "no manager here" then puts the host's real
/// toolchain to work.
pub(super) fn resolve_tool_with_fallbacks(name: &str, fallbacks: &[PathBuf]) -> Option<PathBuf> {
    // The seam read and the PATH fallback are one step: a sibling test pinning
    // the seam under the PATH lock must not land between them. Re-entrant with
    // `command_path`'s own guard.
    #[cfg(test)]
    let _path_guard = cfgd_core::test_helpers::path_env_read_guard();
    if let Some(custom) = cfgd_core::tool_override(&tool_seam_var(name)) {
        let p = PathBuf::from(custom);
        return p.is_file().then_some(p);
    }
    if let Some(p) = cfgd_core::command_path(name) {
        return Some(p);
    }
    fallbacks.iter().find(|p| p.exists()).cloned()
}

/// Compute the leading argv for invoking a package-manager binary `name` given
/// its resolved full path (`None` when it was not found on `$PATH`) — the program
/// plus any fixed pre-arguments, WITHOUT the subcommand the caller appends.
///
/// On Windows a script shim cannot be launched by `Command::new(name)` (that only
/// finds `name.exe`), so a PowerShell shim is run via `powershell -File` and a
/// `.cmd`/`.bat` shim via `cmd /c` — both propagate the tool's real exit code so a
/// failed install is never mistaken for success. A `.exe`/`.com` (or any Unix
/// binary) is launched directly by its resolved path. When the tool was not found,
/// fall back to the bare name so the caller surfaces the normal "not found" error.
///
/// Pure and platform-neutral so it is unit-testable off Windows; the Windows-only
/// wiring lives in [`tool_cmd_at`].
#[cfg(any(windows, test))]
pub(super) fn windows_pkg_argv(name: &str, resolved: Option<&std::path::Path>) -> Vec<String> {
    let Some(path) = resolved else {
        return vec![name.to_string()];
    };
    let p = path.to_string_lossy().into_owned(); // native-ok: Windows CreateProcess argv, which takes the backslash path
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("ps1") => vec![
            "powershell".into(),
            "-NoProfile".into(),
            "-ExecutionPolicy".into(),
            "Bypass".into(),
            "-File".into(),
            p,
        ],
        // Pass the shim path UNQUOTED and behind `call`: Rust wraps a space-bearing
        // argv token in quotes itself, but cmd.exe keeps those quotes only under its
        // "the first token after /c opens with a quote, carries exactly two of them
        // and none of &<>()@^| between them" rule, which `C:\Program Files (x86)\…`
        // fails outright. `call` takes that first position instead, leaving the
        // quoted path alone, and propagates the shim's own exit code.
        Some("cmd") | Some("bat") => vec!["cmd".into(), "/c".into(), "call".into(), p],
        _ => vec![p],
    }
}

/// Build a base `Command` for a package-manager binary at the path its resolver
/// already answered with, falling back to the bare name when the resolver found
/// nothing so the caller surfaces the normal "not found" error.
///
/// The resolver reads the `CFGD_<NAME>_BIN` seam itself and judges the file it
/// names, which is why this factory reads no seam of its own: a second read
/// under a weaker standard would spawn a path the resolver had already declined
/// while the run reported the tool the resolver did choose.
///
/// A Windows script shim (`.ps1`/`.cmd`) is invoked through its interpreter
/// rather than dying with "program not found" (see `windows_pkg_argv`). On
/// non-Windows this is just `Command::new(<resolved-or-name>)`.
pub(super) fn tool_cmd_at(name: &str, resolved: Option<PathBuf>) -> Command {
    #[cfg(windows)]
    {
        let argv = windows_pkg_argv(name, resolved.as_deref());
        let mut it = argv.into_iter();
        let prog = it.next().unwrap_or_else(|| name.to_string());
        let mut cmd = Command::new(prog);
        cmd.args(it);
        cmd
    }
    #[cfg(not(windows))]
    {
        Command::new(resolved.unwrap_or_else(|| PathBuf::from(name)))
    }
}

/// The leading self-tag a manager stamps on its own advisory lines, stripped
/// before the line becomes a caveat body.
///
/// Every caveat already renders under the `[<manager>]` owner tag
/// `ActionNote::body` composes, so a body that opens with the manager's own
/// word says it twice: `⚠ [cargo] warning: be sure to add …`. Matched
/// case-insensitively and only at the START — a marker in the middle of a
/// sentence is part of what the manager is saying.
const CAVEAT_SELF_TAGS: &[&str] = &["warning:", "warn:", "caveat:", "caveats:", "note:"];

/// One advisory line, with the manager's own tag taken off the front.
fn strip_caveat_self_tag(line: &str) -> &str {
    let trimmed = line.trim();
    let lower = trimmed.to_ascii_lowercase();
    for tag in CAVEAT_SELF_TAGS {
        if let Some(rest) = lower.strip_prefix(tag) {
            return trimmed[trimmed.len() - rest.len()..].trim_start();
        }
    }
    trimmed
}

/// npm's per-line advisory shape: `npm warn <code> <text>`, one line per
/// physical line of ONE message.
///
/// Returns `(code, text)`. npm repeats the prefix and the code on every line it
/// wraps, so four lines of a single `install-scripts` advisory arrived as four
/// caveats — one of them the blank spacer line npm puts in the middle, which
/// rendered as a bare `⚠ [npm] npm warn install-scripts` with nothing after it.
fn npm_warn_parts(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim_end();
    let rest = trimmed
        .trim_start()
        .strip_prefix("npm warn ")
        .or_else(|| trimmed.trim_start().strip_prefix("npm WARN "))?;
    let rest = rest.trim_start();
    match rest.split_once(char::is_whitespace) {
        Some((code, text)) => Some((code, text)),
        // The spacer line: the code alone, with nothing said under it.
        None => Some((rest, "")),
    }
}

/// Extract caveats/warnings from package manager output.
///
/// Every arm yields BODIES; the tail is what turns one into an [`ActionNote`],
/// so the "no empty caveat, ever" rule is stated once instead of per manager. A
/// blank body paints a lone glyph beside an owner tag and tells a reader
/// nothing — see `no_manager_can_emit_an_empty_caveat`.
pub(super) fn extract_caveats(manager: &str, output: &CommandOutput) -> Vec<ActionNote> {
    let brew = cfgd_core::manager_family(manager) == "brew";
    extract_caveat_bodies(manager, output)
        .into_iter()
        .filter(|body| !body.trim().is_empty())
        .map(|body| {
            let body = body.trim_end();
            // A line a tool itself labelled `warning:` / `WARNING:` / `npm
            // warn` keeps that severity. Brew's `==> Caveats` is a SECTION,
            // not a severity — it holds "installed to:" reports beside "run
            // `brew link`" instructions — so a brew body is read for which.
            if brew && !brew_caveat_asks_the_reader_to_act(body) {
                ActionNote::info(manager, body)
            } else {
                ActionNote::warn(manager, body)
            }
        })
        .collect()
}

/// Whether a brew caveat body tells the reader to DO something, rather than
/// reporting where something went. `⚠` means "act on this"; a "here is where
/// it went" note is `◉` whatever section of brew's output it was scraped from.
///
/// Read off the markers brew's own caveat templates use for an instruction —
/// second person (`you`, `your`), an imperative opening (`Add`, `Run`,
/// `Restart`, `Set`, `Source`, `Edit`), a purpose clause (`To start`, `To
/// use`), a service line (`brew services`), or a shell prompt line — none of
/// which a bare `"X has been installed to:\n  <path>"` carries. A body this
/// cannot classify stays a warning: a missed instruction costs the reader a
/// step they had to take, a missed report costs them a glance.
fn brew_caveat_asks_the_reader_to_act(body: &str) -> bool {
    const INSTRUCTION_MARKERS: &[&str] = &[
        "you ",
        "you'",
        "your ",
        "brew services",
        "brew link",
        "to start ",
        "to use ",
        "to enable ",
        "to activate ",
        "to run ",
        "to have ",
        "to load ",
        "need to",
        "needs to",
        "must ",
        "should ",
        "please ",
        "$ ",
        "echo ",
        "export ",
        "source ",
    ];
    const IMPERATIVE_OPENERS: &[&str] = &[
        "add ",
        "run ",
        "restart ",
        "set ",
        "source ",
        "edit ",
        "install ",
        "open ",
        "use ",
        "make sure",
        "ensure ",
        "consider ",
        "see ",
        "enable ",
        "put ",
        "create ",
    ];
    let lower = body.to_lowercase();
    if INSTRUCTION_MARKERS.iter().any(|m| lower.contains(m)) {
        return true;
    }
    lower.lines().any(|line| {
        let line = line.trim_start();
        IMPERATIVE_OPENERS.iter().any(|o| line.starts_with(o))
    })
}

fn extract_caveat_bodies(manager: &str, output: &CommandOutput) -> Vec<String> {
    let combined = output.shown(&format!("{}\n{}", output.stdout, output.stderr));
    let mut notes: Vec<String> = Vec::new();

    // By FAMILY, not by name: `brew-tap` prints the same `==> Caveats` block
    // its formulae and casks do, and matching the two spelled-out names left a
    // tap's caveat to the generic arm, one line at a time.
    match (cfgd_core::manager_family(manager), manager) {
        ("brew", _) => {
            // Homebrew prints "==> Caveats" followed by caveat text until next "==> " or end
            let mut in_caveats = false;
            let mut caveat_lines = Vec::new();
            for line in combined.lines() {
                if line.starts_with("==> Caveats") {
                    in_caveats = true;
                    caveat_lines.clear();
                    continue;
                }
                if in_caveats {
                    if line.starts_with("==> ") {
                        if !caveat_lines.is_empty() {
                            notes.push(caveat_lines.join("\n").trim().to_string());
                        }
                        in_caveats = false;
                    } else {
                        caveat_lines.push(line.to_string());
                    }
                }
            }
            if in_caveats && !caveat_lines.is_empty() {
                notes.push(caveat_lines.join("\n").trim().to_string());
            }
        }
        (_, "npm" | "pnpm") => {
            // One caveat per CODE-run, not per line: npm repeats
            // `npm warn <code>` on every physical line of one message.
            let mut open: Option<(String, Vec<String>)> = None;
            for line in combined.lines() {
                let Some((code, text)) = npm_warn_parts(line) else {
                    continue;
                };
                match &mut open {
                    Some((current, body)) if current == code => body.push(text.to_string()),
                    _ => {
                        if let Some(note) = open.take().map(npm_caveat_body) {
                            notes.push(note);
                        }
                        open = Some((code.to_string(), vec![text.to_string()]));
                    }
                }
            }
            notes.extend(open.map(npm_caveat_body));
        }
        (_, "pip" | "pipx") => {
            for line in combined.lines() {
                let trimmed = line.trim();
                if trimmed.to_ascii_uppercase().starts_with("WARNING:") {
                    notes.push(strip_caveat_self_tag(trimmed).to_string());
                }
            }
        }
        _ => {
            // Generic: capture any line containing warning/caveat/note from stderr
            for line in output.shown(&output.stderr).lines() {
                let trimmed = line.trim();
                let lower = trimmed.to_lowercase();
                if lower.contains("warning:") || lower.contains("caveat") || lower.contains("note:")
                {
                    notes.push(strip_caveat_self_tag(trimmed).to_string());
                }
            }
        }
    }
    notes
}

/// `install-scripts: 1 package has …` plus the run's remaining lines, each
/// indented two columns so the message reads as one advisory. The blank spacer
/// lines npm wraps with are dropped: they carry nothing, and each one painted
/// as a caveat of its own — the empty `⚠ [npm]` row beside three real ones.
///
/// A run that says nothing but its code keeps the code: the spacers that
/// carry no text are the ones REPEATING an open code, so a run reduced to
/// nothing is a line npm printed as `npm warn <text>` with no code at all.
fn npm_caveat_body((code, lines): (String, Vec<String>)) -> String {
    let mut body = String::new();
    for line in lines.iter().map(|l| l.trim()).filter(|l| !l.is_empty()) {
        if body.is_empty() {
            body.push_str(&format!("{code}: {line}"));
        } else {
            body.push_str(&format!("\n  {line}"));
        }
    }
    if body.is_empty() {
        return code;
    }
    body
}

/// Run a command, mapping IO errors to PackageError::CommandFailed and non-zero
/// exit to the appropriate PackageError variant based on `error_kind`.
/// `error_kind` should be one of: "install", "uninstall", "list", "update".
/// For "list", returns ListFailed. For "update", returns RefreshDenied when the
/// command was refused for want of privilege and InstallFailed otherwise. An
/// optional `msg_prefix` is prepended to the error message.
pub(super) fn run_pkg_cmd(
    manager: &str,
    cmd: &mut Command,
    error_kind: &str,
) -> std::result::Result<Output, PackageError> {
    run_pkg_cmd_prefixed(manager, cmd, error_kind, None)
}

/// Like `run_pkg_cmd` but prepends a custom prefix to the error message.
pub(super) fn run_pkg_cmd_msg(
    manager: &str,
    cmd: &mut Command,
    error_kind: &str,
    msg_prefix: &str,
) -> std::result::Result<Output, PackageError> {
    run_pkg_cmd_prefixed(manager, cmd, error_kind, Some(msg_prefix))
}

/// The spawn failure of `cmd`, naming its program when that is what is missing.
///
/// A manager's command can open on another program (`sudo apt-get install`),
/// and the system's own "No such file or directory" names neither. A program
/// given by path, or one PATH does hold, keeps the system's error: there the
/// missing file is a working directory or an interpreter.
fn name_missing_program(cmd: &Command, err: std::io::Error) -> std::io::Error {
    let program = cmd.get_program().to_string_lossy();
    if err.kind() != std::io::ErrorKind::NotFound
        || std::path::Path::new(&*program).components().count() != 1
    {
        return err;
    }
    // no-provision-route-ok: the program is whatever opened a manager's command
    // (`sudo` for most), and installing one goes through that same command.
    match cfgd_core::require_tool(&program, None) {
        Ok(()) => err,
        Err(missing) => std::io::Error::new(std::io::ErrorKind::NotFound, missing),
    }
}

/// Timeout for package manager operations (10 minutes — installs can be slow).
const PKG_CMD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

fn run_pkg_cmd_prefixed(
    manager: &str,
    cmd: &mut Command,
    error_kind: &str,
    msg_prefix: Option<&str>,
) -> std::result::Result<Output, PackageError> {
    hand_child_bootstrapped_path(cmd);
    if error_kind == "update" {
        untranslated(cmd);
    }
    // Ensure stdout/stderr are captured for timeout-based execution
    let output = cfgd_core::command_output_with_timeout(cmd, PKG_CMD_TIMEOUT).map_err(|e| {
        PackageError::CommandFailed {
            manager: manager.into(),
            source: name_missing_program(cmd, e),
        }
    })?;
    if !output.status.success() {
        let stderr = cfgd_core::stderr_lossy_trimmed(&output);
        let message = match msg_prefix {
            Some(prefix) if !prefix.is_empty() => format!("{}: {}", prefix, stderr),
            _ => stderr.clone(),
        };
        return Err(match error_kind {
            "install" => PackageError::InstallFailed {
                manager: manager.into(),
                message,
            },
            "uninstall" => PackageError::UninstallFailed {
                manager: manager.into(),
                message,
            },
            "list" => PackageError::ListFailed {
                manager: manager.into(),
                message,
            },
            "update" => refresh_error(manager, &stderr, message),
            _ => PackageError::InstallFailed {
                manager: manager.into(),
                message,
            },
        });
    }
    Ok(output)
}

/// Run a package-manager *query* command (e.g. `export`, `info`) with the standard
/// timeout, returning its captured output REGARDLESS of exit status. Some managers
/// exit non-zero for a benign result — scoop's `export`/`list` returns 1 when no
/// apps are installed and `info` returns non-zero for an unknown package — so the
/// caller parses stdout and decides what the result means; only a spawn/timeout
/// failure is surfaced as `CommandFailed`. Contrast with
/// `run_pkg_cmd`, which treats any non-zero exit as an error (correct for mutating
/// install/uninstall commands, wrong for a read whose exit code is unreliable).
pub(super) fn run_pkg_query(
    manager: &str,
    cmd: &mut Command,
) -> std::result::Result<Output, PackageError> {
    hand_child_bootstrapped_path(cmd);
    cfgd_core::command_output_with_timeout(cmd, PKG_CMD_TIMEOUT).map_err(|e| {
        PackageError::CommandFailed {
            manager: manager.into(),
            source: name_missing_program(cmd, e),
        }
    })
}

/// Report the failure of a bootstrap step the chain is about to abandon.
///
/// A fallback chain tries methods until one works, so every step but the last
/// has its exit status inspected and discarded — and the error the chain
/// finally returns names only the method it stopped on. With the window
/// collapsing silently under a caller-owned status, this is the one place the
/// abandoned step's diagnostic survives.
pub(super) fn report_abandoned_step(
    cx: &PackageContext<'_>,
    manager: &str,
    method: &str,
    output: &CommandOutput,
) {
    cx.report(
        Role::Warn,
        manager,
        format!(
            "{method} could not install {manager} ({}); trying the next method",
            // The reason sits mid-sentence here, inside parentheses: the one
            // destination of `command_failure_reason` that needs its bounded
            // tail on one physical row rather than as continuation lines.
            collapse_to_subject_line(command_failure_reason(output))
        ),
    );
}

/// One line naming why a package command failed: its exit code, plus the stderr
/// it produced when there is any.
///
/// The `CommandOutput` counterpart of `captured_output_detail`, and the ONE
/// place a package manager's stderr becomes a message. Its destinations are a
/// status detail (`run_pkg_cmd_live`, whose error IS the caller's detail — a
/// downstream branch also matches on its substring, snap's classic-confinement
/// retry) and the tail of a bootstrap-failure sentence, both of which the
/// renderer lays out as continuation lines; the one destination that needs a
/// single physical row collapses it itself. Bounded there too: cargo writes its
/// download progress to stderr, so an uncapped fold put forty `Downloaded
/// <crate>` lines in one action row. The exit code stays in the message so an
/// operator can still tell "unknown failure" from a tool that exited non-zero
/// saying nothing, and the full text survives in the journal and in
/// `-o json`.
pub(super) fn command_failure_reason(output: &CommandOutput) -> String {
    let reason = cfgd_core::exit_status_reason(&output.status);
    let stderr = cfgd_core::output::captured_output_detail(output.shown(&output.stderr).trim());
    let mut message = if stderr.is_empty() {
        reason
    } else {
        format!("{reason}: {stderr}")
    };
    if let Some(hint) = sudo_refusal_hint(&output.stderr) {
        message.push_str("; ");
        message.push_str(hint);
    }
    message
}

/// Whether `stderr` is sudo refusing to run the command. sudo prints its
/// policy refusals with no `sudo:` in front, and sudo-rs words them its own way.
fn sudo_refused(stderr: &str) -> bool {
    stderr.lines().any(|line| {
        let line = line.trim().to_ascii_lowercase();
        line.contains("is not allowed to execute")
            || line.contains("may not run sudo")
            || line.contains("is not in the sudoers file")
            || (line.starts_with("sudo:")
                && (line.contains("a password is required")
                    || line.contains("a terminal is required")
                    || line.contains("i'm afraid i can't do that")
                    || line.contains("authentication is required")
                    || line.contains("authentication failed")
                    || line.contains("incorrect password attempt")))
    })
}

/// Ask an index refresh for untranslated messages: [`refresh_error`] knows a
/// refusal by its English wording. sudo passes `LC_ALL` on to what it runs.
pub(super) fn untranslated(cmd: &mut Command) -> &mut Command {
    cmd.env("LC_ALL", "C")
}

/// The error of an index refresh that exited non-zero: a refusal for want of
/// privilege is told apart from every other failure, which the reconciler
/// treats as best-effort.
fn refresh_error(manager: &str, stderr: &str, message: String) -> PackageError {
    // What a package manager says itself when it was started without root.
    let refused_by_manager = || {
        let stderr = stderr.to_ascii_lowercase();
        [
            "are you root?",
            "unless you are root",
            "superuser privileges",
            "root privileges are required",
            "insufficient privileges",
        ]
        .iter()
        .any(|refusal| stderr.contains(refusal))
            // What a plain user cannot open: apt-get's list lock, apk 2's
            // database lock and apk 3's log.
            || stderr.lines().any(|line| {
                line.contains("permission denied")
                    && (line.contains("could not open lock file")
                        || line.contains("unable to lock database")
                        || line.contains("unable to open log"))
            })
    };
    let manager = manager.to_string();
    if sudo_refused(stderr) || refused_by_manager() {
        PackageError::RefreshDenied { manager, message }
    } else {
        PackageError::InstallFailed { manager, message }
    }
}

/// The error of an index refresh run through a live window that exited
/// non-zero.
pub(super) fn refresh_failure(manager: &str, output: &CommandOutput) -> PackageError {
    refresh_error(manager, &output.stderr, command_failure_reason(output))
}

/// The sentence that turns sudo's refusal into the sudoers change it needs,
/// or `None` when stderr is not sudo refusing.
///
/// A manager that runs as root does so through `sudo env K=V <manager>`, the
/// one form that carries its variables (debconf's frontend, needrestart's
/// mode) past sudo's environment reset without a SETENV tag. A sudoers rule
/// that allows the manager alone refuses `env`, and sudo's own message names
/// the argv without saying what to allow.
pub(super) fn sudo_refusal_hint(stderr: &str) -> Option<&'static str> {
    sudo_refused(stderr).then_some(
        "sudo refused the command. cfgd runs a package manager as `sudo env K=V <manager>` so its variables reach the packages' own scripts; allow `env` for this user in sudoers, or give the manager's rule the SETENV tag and NOPASSWD",
    )
}

/// Run `cmd` through a live output window, letting the CONTEXT decide whether
/// that window settles a status line of its own.
///
/// The one entry point for a package manager's shell-outs. Under the
/// reconciler the action already has exactly one status line, built from the
/// plan and carrying the phase's alignment column, so a window that settled its
/// own would render the same install twice; standalone (`cfgd doctor`, a manual
/// bootstrap) the window IS the only line and must settle.
///
/// A concurrent install lane is checked first: its window already exists,
/// created by the coordinator at the action's depth, and `Printer::run` would
/// open a second one at the ambient depth — which in a concurrent phase is
/// whatever the last renderer state happened to be, shared by every lane.
pub(super) fn pkg_run(
    cx: &PackageContext<'_>,
    cmd: &mut Command,
    label: impl Into<String>,
) -> std::io::Result<CommandOutput> {
    hand_child_bootstrapped_path(cmd);
    let spawned = if let Some(lane) = cx.lane() {
        lane.run(cmd)
    } else if cx.caller_owns_status {
        cx.printer.run_silent(cmd, label)
    } else {
        cx.printer.run(cmd, label)
    };
    spawned.map_err(|e| name_missing_program(cmd, e))
}

/// Give a package-manager child the PATH directories cfgd bootstrapped during
/// this run.
///
/// Resolving the manager's own binary through the registry
/// (`cfgd_core::command_path`) is not enough: npm shells out to `node` and
/// `git`, pipx to a Python, and those grandchildren resolve through the PATH
/// they inherit — which is the one cfgd started with, and which cannot name a
/// prefix that did not exist then. Lifecycle scripts already get this treatment
/// (`reconciler::scripts`), and both compose the string the same way.
///
/// A PATH the command builder set deliberately is left alone: `brew_cmd`'s
/// augmented PATH is how brew finds its own tools, and overwriting it would
/// undo a decision made with more context than this has.
///
/// Every spawn of a manager binary under `packages/` calls it — through
/// `pkg_run`, `run_pkg_cmd*` and `run_pkg_query`, and directly from the two
/// probes that spawn on their own (`tool_version_from`, `pip_python_version`).
/// A manager's install path reaches several of them (npm's `install` asks
/// `npm config get prefix` through `run_pkg_query` before it builds the
/// install command; every `available_version` prices through `run_pkg_query`;
/// a provision's settled row reads `tool_version_from`), so augmenting some
/// and not others leaves the same availability/spawn disagreement live one
/// call earlier — a brew this run had just bootstrapped answered `is_available`
/// and then reported no version, because `brew --version` shells out to a
/// `ruby`/`git` its shim finds through the PATH it inherits. A spawn that is
/// NOT a manager binary (`stat`, `useradd`) says so with `// own-path-ok:` on
/// the line or the line above; `every_manager_spawn_under_packages_inherits_the_bootstrapped_dirs`
/// walks the crate for one that neither routes here nor says why.
fn hand_child_bootstrapped_path(cmd: &mut Command) {
    let dirs = cfgd_core::bootstrapped_path_dirs();
    if dirs.is_empty()
        || cmd
            .get_envs()
            .any(|(key, _)| key.eq_ignore_ascii_case("PATH"))
    {
        return;
    }
    // Through the core reader, which brackets the process `PATH` read with the
    // same guard every other production reader takes: the read happens BEFORE
    // the guarded spawn, so an unsynchronized one re-opens the window the lock
    // exists to close.
    if let Some(joined) = cfgd_core::process_path_with_dirs_prepended(&dirs) {
        cmd.env("PATH", joined);
    }
}

/// Run a package manager command with live progress display via Printer.
/// Use for long-running operations (install, uninstall, update, bootstrap).
/// Maps spawn errors to `PackageError::CommandFailed` and non-zero exit to
/// the appropriate variant based on `error_kind`.
pub(super) fn run_pkg_cmd_live(
    cx: &PackageContext<'_>,
    manager: &str,
    cmd: &mut Command,
    label: &str,
    error_kind: &str,
) -> std::result::Result<CommandOutput, PackageError> {
    if error_kind == "update" {
        untranslated(cmd);
    }
    let output = pkg_run(cx, cmd, label).map_err(|e| PackageError::CommandFailed {
        manager: manager.into(),
        source: e,
    })?;
    if !output.status.success() {
        let message = command_failure_reason(&output);
        return Err(match error_kind {
            "install" => PackageError::InstallFailed {
                manager: manager.into(),
                message,
            },
            "uninstall" => PackageError::UninstallFailed {
                manager: manager.into(),
                message,
            },
            "update" => refresh_failure(manager, &output),
            _ => PackageError::InstallFailed {
                manager: manager.into(),
                message,
            },
        });
    }
    // Post-install caveats travel back to the reconciler instead of printing
    // here: `run_pkg_cmd_live` returns before the action's own status line is
    // emitted, so anything printed from inside it lands above the line it
    // belongs to.
    if error_kind == "install" {
        for note in extract_caveats(manager, &output) {
            cx.notes.push(note);
        }
    }
    Ok(output)
}

/// Split an install batch into the packages this manager ALREADY holds and the
/// rest.
///
/// A name reaching `install` is one the plan's elision kept, so an already-held
/// one is there because it sits below a declared `minVersion`. `brew install` /
/// `pipx install` are no-ops on a package that is present, so installing it
/// again reports an action that raised nothing and the floor stays unmet on the
/// next scan. The listing comes from the run's own memo, so this costs no extra
/// spawn; an unreadable listing falls open — everything is treated as fresh,
/// exactly as the planner fails open on a manager it cannot query.
pub(super) fn partition_already_installed(
    mgr: &dyn cfgd_core::providers::PackageManager,
    packages: &[String],
    cx: &PackageContext<'_>,
) -> (Vec<String>, Vec<String>) {
    let Ok(held) = cx.installed_for(mgr) else {
        return (Vec::new(), packages.to_vec());
    };
    packages
        .iter()
        .cloned()
        .partition(|p| held.contains(&mgr.package_identity(p)))
}

/// Raise packages the manager already holds to the version it currently offers,
/// one invocation per package so a failure for one does not withhold the rest.
/// `verb_label` is the command as the reader sees it (`brew upgrade --cask`),
/// and `build_cmd` supplies the matching argv. A manager that cannot raise a
/// package in place at all never reaches here: `PackageManager::upgrade_verb`
/// answering `None` turns a below-floor package into a
/// [`cfgd_core::reconciler::VersionFloor::Unreadable`] check error at PLAN
/// time, where the floor is known. Every caller therefore spells a verb —
/// the family's distinct raise, or its install verb where that already
/// replaces an older copy.
pub(super) fn upgrade_each<F>(
    cx: &PackageContext<'_>,
    manager: &str,
    packages: &[String],
    verb_label: &str,
    build_cmd: F,
) -> std::result::Result<(), PackageError>
where
    F: Fn(&str) -> Command,
{
    for pkg in packages {
        let mut cmd = build_cmd(pkg);
        let label = format!("{verb_label} {pkg}");
        run_pkg_cmd_live(cx, manager, &mut cmd, &label, "upgrade")?;
    }
    Ok(())
}

/// Install `packages` as a single batch; if the batch fails, retry each package
/// on its own so one bad spec (e.g. a name that isn't a real formula) doesn't
/// block the valid ones. `build_cmd` constructs the install `Command` for a
/// given package subset, so the caller controls the exact argv (formula vs
/// `--cask`, extra flags, etc.).
///
/// Returns `Ok(())` when everything installs. When some packages still fail
/// after the per-package retry, the valid ones remain installed and the error
/// names exactly the packages that failed. A single-package batch is not
/// retried — there is nothing to isolate, so its original error is surfaced
/// verbatim.
pub(super) fn install_batch_then_per_package<F>(
    cx: &PackageContext<'_>,
    manager: &str,
    packages: &[String],
    build_cmd: F,
) -> std::result::Result<(), PackageError>
where
    F: Fn(&[String]) -> Command,
{
    if packages.is_empty() {
        return Ok(());
    }

    let batch_label = format!("{} install {}", manager, packages.join(" "));
    let mut batch = build_cmd(packages);
    match run_pkg_cmd_live(cx, manager, &mut batch, &batch_label, "install") {
        Ok(_) => return Ok(()),
        Err(e) => {
            if packages.len() == 1 {
                return Err(e);
            }
            // The batch failure is the reason the retry is happening AND the
            // only place its diagnostic survives: a caller-owned window
            // collapses without printing, and the error below names the
            // packages that failed on their own, not why the batch did.
            cx.report(
                Role::Warn,
                manager,
                format!(
                    "batch install failed; retrying each package individually: {}",
                    collapse_to_subject_line(&e)
                ),
            );
        }
    }

    // Each retry's cause travels into the returned error. Dropping it left the
    // caller's one status line reading `failed to install: a, b` with nothing
    // to act on, because the window that saw the stderr settled silently.
    let mut failed: Vec<String> = Vec::new();
    for pkg in packages {
        let label = format!("{} install {}", manager, pkg);
        let mut cmd = build_cmd(std::slice::from_ref(pkg));
        if let Err(e) = run_pkg_cmd_live(cx, manager, &mut cmd, &label, "install") {
            failed.push(format!("{} ({})", pkg, collapse_to_subject_line(&e)));
        }
    }

    if failed.is_empty() {
        Ok(())
    } else {
        Err(PackageError::InstallFailed {
            manager: manager.into(),
            message: format!("failed to install: {}", failed.join("; ")),
        })
    }
}

const LINUXBREW_PATH: &str = "/home/linuxbrew/.linuxbrew/bin/brew";

/// Env-var seam for the `brew` binary path. Production reads no env var.
/// Tests set this to a `cfgd_core::test_helpers::ToolShim` script path,
/// short-circuiting the linuxbrew detection logic so install/uninstall/etc
/// flows can be exercised without a real Homebrew installation.
pub const BREW_BIN_ENV: &str = "CFGD_BREW_BIN";

/// Check if brew is available, including linuxbrew fallback on Linux.
///
/// A set `CFGD_BREW_BIN` answers alone, missing file included, matching
/// [`cfgd_core::command_available_with_seam`]: a seam that fell through to the
/// host when the file it names is absent is a seam that cannot say this host
/// has no brew, which is exactly what a cascade test needs to say.
pub(super) fn brew_available() -> bool {
    // The seam read and the PATH fallback are one step under the PATH lock.
    #[cfg(test)]
    let _path_guard = cfgd_core::test_helpers::path_env_read_guard();
    if let Some(seam) = cfgd_core::tool_override(BREW_BIN_ENV) {
        return std::path::Path::new(&seam).is_file();
    }
    if command_available("brew") {
        return true;
    }
    // A brew that landed after this process started (a daemon that predates
    // the bootstrap) is not on the inherited PATH; the known prefixes are.
    if cfg!(target_os = "linux") {
        return std::path::Path::new(LINUXBREW_PATH).exists();
    }
    cfg!(target_os = "macos")
        && MACOS_BREW_PREFIXES
            .iter()
            .any(|prefix| brew_prefix_holds_brew(std::path::Path::new(prefix)))
}

/// A system manager a bootstrap cascade can mediate through, as
/// `(plan method, command)`.
///
/// The plan names the MANAGER — `apt` is what the user reads on the line and
/// what the concurrency lane is keyed on — while the binary a bootstrap spawns
/// is `apt-get`. Both halves live in one table so a method and the arm it
/// authorizes cannot drift apart, and so the detector that PICKS a method
/// probes exactly the command that will run it. That pairing is what makes a
/// planned method safe to treat as binding: a plan can only name a mediator
/// execution can spawn.
pub(super) type SystemArm = (&'static str, &'static str);

/// The arms a mediated bootstrap reaches on a Unix host, in the order it tries
/// them. One table rather than a per-cascade one: which mediators a manager
/// offers is the manager's own declaration, so a cascade that reached fewer of
/// them only hid an arm its mediator had already named.
///
/// Read off the family table ([`super::simple::SIMPLE_FAMILIES`], whose row
/// order is this order), each family paired with the program its own install
/// runs, so an arm exists for every family and spawns what that family spawns.
static SYSTEM_MANAGER_ARMS: std::sync::LazyLock<Vec<SystemArm>> = std::sync::LazyLock::new(|| {
    super::simple::SIMPLE_FAMILIES
        .iter()
        .map(|(name, build)| (*name, build().install_program()))
        .collect()
});

/// The arms a mediated bootstrap reaches on Windows, in the order it tries
/// them. winget leads because it ships with Windows 10 and 11, so it is the one
/// a host carries with nothing installed first.
const WINDOWS_MANAGER_ARMS: &[SystemArm] = &[
    ("winget", "winget"),
    ("chocolatey", "choco"),
    ("scoop", "scoop"),
];

/// What one mediator installs through one arm: the arm's plan method paired
/// with the package names that arm installs.
///
/// Per arm rather than one list for every Linux family because one piece of
/// software is spelled differently per repository: node is `nodejs` on Debian
/// and `nodejs24` on openSUSE, and pipx is `python-pipx` on Arch. An EMPTY list
/// is how a mediator declines an arm, and a declined arm says why beside its
/// declaration.
type ArmPackages = (&'static str, &'static [&'static str]);

/// The arms a mediated bootstrap reaches on THIS host: the Windows three there,
/// the Unix families everywhere else.
///
/// Read by every detector and by the cascade's fall-through walk, so a plan
/// built here and the install that runs it consider the same mediators. The
/// PLANNED path deliberately looks in both tables instead (see [`arm_tool`]):
/// a method is binding, and a plan that named an arm answers for it rather
/// than being re-judged against the host's table.
pub(super) fn host_arms() -> &'static [SystemArm] {
    if cfg!(windows) {
        WINDOWS_MANAGER_ARMS
    } else {
        &SYSTEM_MANAGER_ARMS
    }
}

/// Every tool a resolver takes from a table before handing it to a seam
/// reader: both arm tables, whichever host this is, the pip fallback's two
/// names, the program each command of every data-driven family spawns, and
/// every program those families' seam table pairs with a seam (the version
/// queries spawn `apt-cache` and `rpm`). A walk deriving the seam population
/// reads these beside the names it finds spelled at a call.
#[cfg(test)]
pub(crate) fn tabled_seam_tools() -> Vec<&'static str> {
    SYSTEM_MANAGER_ARMS
        .iter()
        .chain(WINDOWS_MANAGER_ARMS)
        .map(|(_, tool)| *tool)
        .chain(super::pipx::pip_tool_order())
        .chain(
            super::simple::SIMPLE_FAMILIES
                .iter()
                .flat_map(|(_, build)| build().spawned_programs()),
        )
        .chain(
            super::simple::PROGRAM_SEAMS
                .iter()
                .map(|(program, _)| *program),
        )
        .collect()
}

/// The command an arm spawns, whichever table holds it, or `None` for a method
/// no arm names.
pub(super) fn arm_tool(method: &str) -> Option<&'static str> {
    SYSTEM_MANAGER_ARMS
        .iter()
        .chain(WINDOWS_MANAGER_ARMS)
        .find(|(arm, _)| *arm == method)
        .map(|(_, tool)| *tool)
}

/// One manager's mediated bootstrap: the packages a mediating manager installs
/// to deliver it, per arm.
///
/// Declared once per manager and read twice — by its `bootstrap`, which hands
/// these lists to the cascade helpers below, and by its
/// [`cfgd_core::providers::PackageManager::mediated_packages`], which answers
/// what a BATCHED provision asks the same mediator to install. Two hand-written
/// copies of the names is how a batch would come to install something the solo
/// bootstrap never does.
pub(super) struct MediatedArms {
    /// The brew formula, or `None` for a manager with no brew arm.
    pub(super) brew: Option<&'static str>,
    /// One entry per arm this manager was asked about, keyed by plan method.
    /// The `pkg` entry names FreeBSD port ORIGINS (`devel/py-pipx`): the ports
    /// tree spells Python packages with a flavour prefix (`py311-pipx`) that no
    /// generic name resolves, while an origin is flavour-free and keeps naming
    /// the right port as the default flavour moves.
    pub(super) arms: &'static [ArmPackages],
}

impl MediatedArms {
    /// The packages the arm `method` installs for this manager, or `None` when
    /// this manager offers that arm nothing to install.
    ///
    /// The one place a mediator becomes a package list, so the cascade that
    /// RUNS an arm and the batch that asks the same mediator for names cannot
    /// answer differently. An empty list is how a manager declines an arm: no
    /// FreeBSD port means no `pkg` arm, not a `pkg install` of the Linux names.
    pub(super) fn system_packages_for(&self, method: &str) -> Option<&'static [&'static str]> {
        self.arms
            .iter()
            .find(|(arm, _)| *arm == method)
            .map(|(_, pkgs)| *pkgs)
            .filter(|pkgs| !pkgs.is_empty())
    }

    /// The arms this manager actually offers ON THIS HOST, as prose an error
    /// names (`apt, dnf, or pkg`). Read off [`host_arms`] through
    /// [`Self::system_packages_for`], so a failure sentence cannot claim a
    /// mediator the cascade never tried.
    ///
    /// `None` for a manager that offers this host no arm at all, so no caller
    /// can compose a sentence that trails off after `via `.
    pub(super) fn offered_arm_names(&self) -> Option<String> {
        let offered: Vec<&str> = host_arms()
            .iter()
            .filter(|(method, _)| self.system_packages_for(method).is_some())
            .map(|(method, _)| *method)
            .collect();
        match offered.split_last() {
            None => None,
            Some((last, [])) => Some((*last).to_string()),
            Some((last, [first])) => Some(format!("{first} or {last}")),
            Some((last, rest)) => Some(format!("{}, or {last}", rest.join(", "))),
        }
    }

    /// The packages `via` installs for this manager, or `None` when `via` is
    /// not a mediator these arms describe. Answered on `via`'s FAMILY, so
    /// `brew-cask` reads as brew — the same collapse the provision lane makes.
    pub(super) fn packages_for(&self, via: &str) -> Option<Vec<String>> {
        let family = cfgd_core::manager_family(via);
        if family == "brew" {
            return self.brew.map(|pkg| vec![pkg.to_string()]);
        }
        self.system_packages_for(family)
            .map(|pkgs| pkgs.iter().map(|p| (*p).to_string()).collect())
    }
}

/// The first arm of `arms` the run can actually use, or `None`: one the run
/// delivers first, else one this host already has.
///
/// `delivered` is asked before the host on every arm, so every detector in
/// this family reads the plan being built the same way; a system manager is
/// never provisioned today, which makes the first half a no-op for these arms
/// and keeps it from being a second rule when one is.
fn detect_system_arm(
    arms: &MediatedArms,
    delivered: &dyn Fn(&str) -> bool,
) -> Option<&'static str> {
    host_arms()
        .iter()
        .filter(|(method, _)| arms.system_packages_for(method).is_some())
        .find(|(method, tool)| delivered(method) || system_tool_available(tool))
        .map(|(method, _)| *method)
}

/// Which manager a brew→apt→dnf cascade would pick, or `fallback` when none of
/// them is available or delivered. The name a `BootstrapPlan` carries as its
/// method. `delivered` is the plan-time question — will the run have put this
/// mediator on the machine — and is asked before the host is probed.
///
/// The answer is BINDING on execution, not a preview of it: the plan line the
/// user reads names this mediator and the action is serialized on this
/// mediator's concurrency lane, so `bootstrap` runs this arm alone (see
/// [`PackageContext::planned_method`] and [`bootstrap_via_brew_then_system`])
/// and fails rather than substituting a manager that became available after
/// planning.
///
/// `fallback` must be the caller's OWN bootstrap arm (npm's `nvm`, pipx's
/// `pip`) — the same string it hands the cascade — because a method naming
/// neither this cascade nor that arm is a provision nothing can run.
pub(super) fn detect_brew_system_method(
    arms: &MediatedArms,
    fallback: &'static str,
    delivered: &dyn Fn(&str) -> bool,
) -> &'static str {
    detect_brew_or_system_method(arms, delivered).unwrap_or(fallback)
}

/// The mediator a brew-then-system bootstrap can actually run on this host, or
/// `None` when none is present.
///
/// The strict counterpart of [`detect_brew_system_method`], for a manager with
/// no bootstrap arm of its own: naming a mediator the host cannot run used to
/// degrade into a cascade that tried something else, and under a binding plan
/// it would be a guaranteed failure instead.
pub(super) fn detect_brew_or_system_method(
    arms: &MediatedArms,
    delivered: &dyn Fn(&str) -> bool,
) -> Option<&'static str> {
    // brew has no Windows build, so a brew arm is not a route there whatever a
    // run claims to deliver: naming it would bind the execution to a mediator
    // `bootstrap_brew_arm` then refuses for being unavailable.
    if arms.brew.is_some() && !cfg!(windows) && (delivered("brew") || brew_available()) {
        return Some("brew");
    }
    detect_system_arm(arms, delivered)
}

/// Which manager an apt→dnf→zypper cascade can run here, or `None` when none of
/// them is present. Linux-only, like the two managers whose plans resolve their
/// method through it. Binding on execution for the same reason
/// [`detect_brew_system_method`] is.
#[cfg(target_os = "linux")]
pub(super) fn detect_system_method(
    arms: &MediatedArms,
    delivered: &dyn Fn(&str) -> bool,
) -> Option<&'static str> {
    detect_system_arm(arms, delivered)
}

/// Which of winget, chocolatey and scoop can run here, or `None` when none of
/// them is present. Windows-only, like the arms it reads. Binding on execution
/// for the same reason [`detect_brew_system_method`] is.
///
/// The counterpart of [`detect_system_method`] for the managers whose own
/// bootstrap arm is POSIX-only: naming that arm on Windows would schedule a
/// provision the apply could only fail, so a manager with no Windows mediator
/// present offers no plan at all.
#[cfg(windows)]
pub(super) fn detect_windows_method(
    arms: &MediatedArms,
    delivered: &dyn Fn(&str) -> bool,
) -> Option<&'static str> {
    detect_system_arm(arms, delivered)
}

/// The plan named a mediator that cannot deliver on this host any more.
///
/// Never a fall-through: substituting whatever else is available would run the
/// install outside the lane the action was serialized on, and would contradict
/// the line the user approved.
pub(super) fn planned_method_unavailable(manager: &str, method: &str) -> PackageError {
    PackageError::BootstrapFailed {
        manager: manager.into(),
        message: format!(
            "the plan installs {manager} via {method}, which is not available on this host; re-run to re-plan"
        ),
    }
}

/// The plan named a mediator that is on this host but does not package the tool.
///
/// Told apart from [`planned_method_unavailable`] because the reader's next move
/// differs: a mediator that is absent may be installed and the plan re-run, while
/// one that does not carry the package will answer the same way forever, so
/// "re-run to re-plan" would send the reader in a circle.
pub(super) fn planned_method_declined(manager: &str, method: &str) -> PackageError {
    PackageError::BootstrapFailed {
        manager: manager.into(),
        message: format!("the plan installs {manager} via {method}, which does not package it"),
    }
}

/// The mediator the plan named did its half, and the tool behind it failed.
///
/// Told apart from [`planned_method_failed`] because the failing party is not
/// the mediator: winget installs the interpreter it packages and pip is what
/// then installs pipx, so naming winget would send the reader to check a tool
/// that worked. `step` is that second tool, and `detail` is what it said.
pub(super) fn planned_step_failed(
    manager: &str,
    method: &str,
    step: &str,
    detail: &str,
) -> PackageError {
    PackageError::BootstrapFailed {
        manager: manager.into(),
        message: format!(
            "{method} installed its part, but {step} could not finish installing {manager}: {detail}"
        ),
    }
}

/// The mediator the plan named ran and failed. Its diagnostic travels in the
/// error rather than in a note, because there is no next method to narrate
/// toward and a caller-owned window settles no line of its own.
pub(super) fn planned_method_failed(
    manager: &str,
    method: &str,
    output: &CommandOutput,
) -> PackageError {
    PackageError::BootstrapFailed {
        manager: manager.into(),
        message: format!(
            "{method} could not install {manager}: {}",
            command_failure_reason(output)
        ),
    }
}

/// A `~`-relative directory an installer creates, or `None` when no home
/// resolves — a literal `~` handed to a PATH entry names nothing, so a
/// bootstrap plan declares no directory rather than an unusable one.
pub(super) fn home_relative_dir(rel: &str) -> Option<std::path::PathBuf> {
    // home-optional-ok: a bootstrap plan with no home declares no directory
    // home-refusal-ok: the installer answers this path at run time; with no home the plan
    // declares no PATH directory, and a failure is reported on its install action
    cfgd_core::expand_tilde(std::path::Path::new(rel), "installer directory").ok()
}

/// The directory `pip install --user <tool>` writes console scripts into, or
/// `None` when it cannot be named.
///
/// Unix hands every interpreter the same `~/.local/bin`. Windows does not: the
/// scripts land under roaming AppData in a directory carrying the interpreter's
/// OWN version (`%APPDATA%\Python\Python314\Scripts`, CPython's `nt_user`
/// install scheme), so the answer has to come from the pip that will run the
/// install. When the version cannot be read, the plan declares nothing rather
/// than a guess — a declared directory reaches the generated env file, where a
/// wrong one is worse than a missing one.
pub(super) fn pip_user_scripts_dir(pip_tool: &str) -> Option<PathBuf> {
    if cfg!(windows) {
        windows_pip_user_scripts_dir(pip_tool)
    } else {
        home_relative_dir("~/.local/bin")
    }
}

/// The Windows arm of [`pip_user_scripts_dir`], split out so the composition it
/// performs is reachable from a test on any host.
fn windows_pip_user_scripts_dir(pip_tool: &str) -> Option<PathBuf> {
    let appdata = cfgd_core::dir_env("APPDATA")?;
    compose_pip_user_scripts_dir(&appdata, &pip_python_version(pip_tool)?)
}

/// Join the roaming AppData root and a dotted `X.Y` interpreter version into the
/// `nt_user` scripts directory. The version loses its dots there, so `3.14`
/// names `Python314`.
pub(super) fn compose_pip_user_scripts_dir(appdata: &str, python_version: &str) -> Option<PathBuf> {
    let mut parts = python_version.split('.');
    let major = parts.next()?;
    let minor = parts.next()?;
    let numeric = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if appdata.is_empty() || !numeric(major) || !numeric(minor) {
        return None;
    }
    Some(
        PathBuf::from(appdata)
            .join("Python")
            .join(format!("Python{major}{minor}"))
            .join("Scripts"),
    )
}

/// The interpreter version a given pip belongs to, read from its `--version`
/// banner.
///
/// Only a SUCCESSFUL answer is cached, for the process: a plan is derived once
/// per manager on every planning run and again on every doctor pass, and the
/// interpreter behind a resolved pip cannot change while cfgd runs, so the probe
/// is worth exactly one spawn. A failure is deliberately not remembered — a test
/// that empties `PATH` for its own assertion would otherwise pin every later
/// plan in the binary to a dir-less answer it never asked for.
fn pip_python_version(pip_tool: &str) -> Option<String> {
    static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    if let Some(cached) = VERSION.get() {
        return Some(cached.clone());
    }
    // The route's own `find_pip` reads the same list: a pip only one of the two
    // can see makes the plan promise a directory the run never records.
    let mut cmd = tool_cmd_at(
        pip_tool,
        resolve_tool_with_fallbacks(pip_tool, &super::pipx::pip_fallbacks()),
    );
    cmd.arg("--version");
    hand_child_bootstrapped_path(&mut cmd);
    let out = cfgd_core::command_output_with_timeout(&mut cmd, cfgd_core::COMMAND_TIMEOUT).ok()?;
    let probed = parse_pip_python_version(&cfgd_core::stdout_lossy_trimmed(&out))?;
    Some(VERSION.get_or_init(|| probed).clone())
}

/// The `X.Y` inside the `(python X.Y)` tail of a `pip --version` banner
/// (`pip 25.2 from C:\Python314\Lib\site-packages\pip (python 3.14)`).
pub(super) fn parse_pip_python_version(banner: &str) -> Option<String> {
    const MARKER: &str = "(python ";
    let rest = &banner[banner.rfind(MARKER)? + MARKER.len()..];
    let end = rest.find(')')?;
    let version = rest[..end].trim();
    (!version.is_empty()).then(|| version.to_string())
}

/// Return the brew bin/sbin directories for the current platform.
/// Mirrors `BrewManager::path_dirs`; kept here so `path_with_brew` doesn't need
/// to depend on the brew submodule.
///
/// The seam answers alone, as it does for [`brew_available`]: it names where
/// brew IS, so the directories brew puts binaries in are read off the same
/// statement rather than off a prefix the seam contradicts.
pub(super) fn brew_path_dirs() -> Vec<String> {
    if let Some(seam) = cfgd_core::tool_override(BREW_BIN_ENV) {
        return std::path::Path::new(&seam)
            .parent()
            .map(|dir| vec![cfgd_core::to_posix_string(dir)])
            .unwrap_or_default();
    }
    if cfg!(target_os = "linux") {
        vec![
            "/home/linuxbrew/.linuxbrew/bin".to_string(),
            "/home/linuxbrew/.linuxbrew/sbin".to_string(),
        ]
    } else if cfg!(target_os = "macos") {
        let prefix = macos_brew_prefix();
        vec![format!("{prefix}/bin"), format!("{prefix}/sbin")]
    } else {
        Vec::new()
    }
}

/// The macOS Homebrew prefixes, in the order an installed one is looked for.
const MACOS_BREW_PREFIXES: [&str; 2] = ["/opt/homebrew", "/usr/local"];

/// Which macOS prefix brew lives under — the same answer before and after a
/// bootstrap.
///
/// This value is read twice per run, once while the plan is built and once
/// right after brew is installed, and the two reads have to agree or the plan
/// promises one directory while the apply records another. So an installed brew
/// answers for itself (including an Intel-prefix brew running under Rosetta on
/// Apple Silicon), and a machine with no brew answers from the architecture the
/// installer will target rather than from anything the install would change.
fn macos_brew_prefix() -> &'static str {
    macos_brew_prefix_from(&MACOS_BREW_PREFIXES, std::env::consts::ARCH)
}

/// The derivation itself, over the candidates and architecture it is given: the
/// first candidate holding a real brew wins, and a machine holding none answers
/// from `arch`.
///
/// Parameterized so the wiring is drivable on any host. Reading the real
/// absolutes would make the search untestable everywhere except a Mac with the
/// right brew already installed, and the order candidates are tried in is the
/// half of this that decides what an Intel-prefix brew on Apple Silicon
/// answers.
fn macos_brew_prefix_from<'p>(candidates: &[&'p str], arch: &str) -> &'p str {
    candidates
        .iter()
        .copied()
        .find(|prefix| brew_prefix_holds_brew(std::path::Path::new(prefix)))
        .unwrap_or_else(|| macos_brew_prefix_for_arch(arch))
}

/// Whether `prefix` holds a real brew. The probe is the `bin/brew` binary and
/// never the bin directory: stock macOS ships a `/usr/local/bin` with no brew
/// in it, so a directory probe would answer `/usr/local` on a bare Apple
/// Silicon machine and `/opt/homebrew` once the installer had run — the moving
/// answer this derivation exists to rule out.
fn brew_prefix_holds_brew(prefix: &std::path::Path) -> bool {
    prefix.join("bin/brew").is_file()
}

/// Where the Homebrew installer puts a prefix on an `arch` machine that has
/// none yet: Apple Silicon gets `/opt/homebrew`, Intel keeps `/usr/local`.
fn macos_brew_prefix_for_arch(arch: &str) -> &'static str {
    if arch == "aarch64" {
        MACOS_BREW_PREFIXES[0]
    } else {
        MACOS_BREW_PREFIXES[1]
    }
}

/// After brew bootstrap, add brew's bin directories to the current process PATH
/// so that brew-installed binaries (and post-apply scripts that use them) work
/// immediately without requiring a new shell session.
///
/// Through the core composer, which dedups by PATH ENTRY: a `PATH` already
/// holding `bin` still gains the `sbin` it lacks, an entry that merely spells
/// one of them as a prefix (`…/bin.bak`) withholds neither, and the read sits
/// inside the guard every other production `PATH` reader takes.
fn path_with_brew() -> Option<String> {
    let dirs: Vec<std::path::PathBuf> = brew_path_dirs().into_iter().map(Into::into).collect();
    cfgd_core::process_path_with_dirs_prepended(&dirs)
}

/// The brew-augmented PATH, cached at first call.
pub(super) fn brew_path() -> Option<&'static str> {
    use std::sync::OnceLock;
    static BREW_PATH: OnceLock<Option<String>> = OnceLock::new();
    BREW_PATH.get_or_init(path_with_brew).as_deref()
}

/// Build a Command for brew, handling linuxbrew paths.
/// On Linux as root, detects the owner of the brew installation and runs via
/// `sudo -u <owner>` since brew refuses to run as root.
/// On Linux as non-root, uses LINUXBREW_PATH directly if brew is not in PATH.
///
/// Honors `CFGD_BREW_BIN` for tests: when set, short-circuits all detection
/// and runs the shim directly. The shim is responsible for any sudo / PATH
/// setup the test cares about.
// seam-read-ok: brew's seam answers alone, missing file included, so this
// factory and `brew_available` judge it under the one standard.
pub(super) fn brew_cmd() -> Command {
    if let Some(custom) = cfgd_core::tool_override(BREW_BIN_ENV) {
        return Command::new(custom);
    }
    if cfg!(target_os = "linux") && std::path::Path::new(LINUXBREW_PATH).exists() {
        if cfgd_core::is_root() {
            if let Some(owner) = brew_owner() {
                let mut cmd = Command::new("sudo");
                cmd.args(["-u", &owner, LINUXBREW_PATH]);
                // cwd must be readable by the brew user — /root is 700
                cmd.current_dir("/tmp");
                return cmd;
            }
            let mut cmd = Command::new(LINUXBREW_PATH);
            cmd.current_dir("/tmp");
            return cmd;
        }
        if !command_available("brew") {
            return Command::new(LINUXBREW_PATH);
        }
    }
    let mut cmd = Command::new("brew");
    // Augment PATH for brew lookups without modifying the global environment
    if let Some(augmented_path) = brew_path() {
        cmd.env("PATH", augmented_path);
    }
    cmd
}

/// Detect the user who owns the brew installation.
fn brew_owner() -> Option<String> {
    let mut stat = Command::new("stat");
    stat.args(["-c", "%U", LINUXBREW_PATH]);
    // own-path-ok: stat ships with coreutils, which no run bootstraps
    let output = cfgd_core::command_output(&mut stat).ok()?;
    let owner = cfgd_core::stdout_lossy_trimmed(&output);
    if owner.is_empty() || owner == "root" {
        None
    } else {
        Some(owner)
    }
}

/// Run the brew arm of a bootstrap cascade, honoring the method the plan chose.
///
/// `Ok(true)` — brew installed `brew_pkg`. `Ok(false)` — the caller continues
/// to its next arm, because brew is absent or the plan named a different
/// mediator. `Err` — the plan named brew and brew could not deliver, which is
/// the end of the attempt rather than the start of a fallback.
pub(super) fn bootstrap_brew_arm(
    cx: &PackageContext<'_>,
    manager_name: &str,
    brew_pkg: &str,
) -> Result<bool> {
    let planned = cx.planned_method();
    if planned.is_some_and(|method| method != "brew") {
        return Ok(false);
    }
    if !brew_available() {
        return match planned {
            Some(method) => Err(planned_method_unavailable(manager_name, method).into()),
            None => Ok(false),
        };
    }
    let result = pkg_run(
        cx,
        brew_cmd().args(["install", brew_pkg]),
        format!("Installing {} via brew", brew_pkg),
    )
    .map_err(|e| PackageError::BootstrapFailed {
        manager: manager_name.into(),
        message: format!("brew install {} failed: {}", brew_pkg, e),
    })?;
    if result.status.success() {
        return Ok(true);
    }
    match planned {
        Some(method) => Err(planned_method_failed(manager_name, method, &result).into()),
        None => {
            report_abandoned_step(cx, manager_name, "brew", &result);
            Ok(false)
        }
    }
}

/// Install `pkgs` from the first of `arms` this host can run — or, when the
/// plan chose one of them, from that one alone.
///
/// `subject` is what the live window says is being installed. `fallback_method`
/// is the caller's OWN bootstrap arm, the one thing this cascade may decline
/// toward: `Ok(false)` under a planned method means the plan named exactly that
/// string, never merely "a method this cascade does not recognize". A method
/// that is neither an arm here nor the caller's own arm is a provision nothing
/// can run, and fails naming itself rather than being answered by whatever the
/// caller happens to try next.
fn bootstrap_system_arms(
    cx: &PackageContext<'_>,
    manager_name: &str,
    subject: &str,
    arms: &MediatedArms,
    fallback_method: Option<&str>,
) -> Result<bool> {
    if let Some(method) = cx.planned_method() {
        if fallback_method == Some(method) {
            return Ok(false);
        }
        // Looked up across both tables rather than this host's: the plan named
        // the arm and the apply answers for that arm, so a method is refused
        // for being unavailable, never for belonging to another platform.
        let Some(tool) = arm_tool(method) else {
            return Err(planned_method_unavailable(manager_name, method).into());
        };
        let Some(pkgs) = arms.system_packages_for(method) else {
            return Err(planned_method_declined(manager_name, method).into());
        };
        if !system_tool_available(tool) {
            return Err(planned_method_unavailable(manager_name, method).into());
        }
        let result = run_system_install(cx, manager_name, subject, pkgs, method, tool)?;
        return if result.status.success() {
            Ok(true)
        } else {
            Err(planned_method_failed(manager_name, method, &result).into())
        };
    }

    for (method, tool) in host_arms() {
        let Some(pkgs) = arms.system_packages_for(method) else {
            continue;
        };
        if system_tool_available(tool) {
            let result = run_system_install(cx, manager_name, subject, pkgs, method, tool)?;
            if result.status.success() {
                return Ok(true);
            }
            report_abandoned_step(cx, manager_name, tool, &result);
        }
    }
    Ok(false)
}

/// Probe a system manager through the same `CFGD_<NAME>_BIN` seam
/// [`sudo_cmd_with_seam`] honors — a seam-shimmed tool must look available on
/// hosts that lack the real binary (see `require_tool_with_seam`'s pairing
/// note), or the probe answers from `$PATH` while the spawn answers from the
/// seam.
pub(super) fn system_tool_available(tool: &str) -> bool {
    cfgd_core::command_available_with_seam(&tool_seam_var(tool), tool)
}

/// The spawns one arm needs to install `pkgs`, each composed from that arm's
/// own manager's install declaration.
///
/// Nothing here spells an install verb: the family table owns how apt, pacman
/// and apk install, and each Windows manager owns its own argv, so a mediated
/// bootstrap cannot spell a verb differently from an ordinary install of the
/// same package. A Windows arm carries no `sudo` either, which is why it is
/// built from the manager's own factory rather than from [`sudo_cmd_with_seam`].
///
/// winget takes one id per spawn, so an arm naming several ids there yields
/// several commands; everything else installs a whole list at once. `None` for
/// a method no manager here can spell.
fn arm_install_commands(method: &str, pkgs: &[&str]) -> Option<Vec<Command>> {
    match method {
        "winget" => Some(
            pkgs.iter()
                .map(|p| super::winget::install_cmd_for(p))
                .collect(),
        ),
        "chocolatey" => Some(vec![super::choco::install_cmd_for(pkgs)]),
        "scoop" => Some(vec![super::scoop::install_cmd_for(pkgs)]),
        _ => super::simple::family_install_command(method, pkgs).map(|cmd| vec![cmd]),
    }
}

/// Run one arm's install. The window's label names the COMMAND that is running
/// (`apt-get`), while a failure names the METHOD (`apt`), the manager the plan
/// line, the concurrency lane and every other binding failure name.
///
/// Several spawns settle as the FIRST failure, or as the last success: an arm
/// whose manager takes one package per spawn has installed nothing useful once
/// one of them fails.
fn run_system_install(
    cx: &PackageContext<'_>,
    manager_name: &str,
    subject: &str,
    pkgs: &[&str],
    method: &str,
    tool: &str,
) -> Result<CommandOutput> {
    let fail = |message: String| PackageError::BootstrapFailed {
        manager: manager_name.into(),
        message,
    };
    let cmds = arm_install_commands(method, pkgs)
        .filter(|cmds| !cmds.is_empty())
        .ok_or_else(|| fail(format!("{method} declares no way to install {subject}")))?;
    let mut last = None;
    for mut cmd in cmds {
        let result = pkg_run(cx, &mut cmd, format!("Installing {} via {}", subject, tool))
            .map_err(|e| fail(format!("{} install failed: {}", method, e)))?;
        let failed = !result.status.success();
        last = Some(result);
        if failed {
            break;
        }
    }
    last.ok_or_else(|| fail(format!("{method} declares no way to install {subject}")).into())
}

/// Try to install a manager through this host's own package managers, in
/// [`host_arms`] order, less the arms the caller's table declines.
/// Returns `Ok(())` on first success, or a `BootstrapFailed` error if all attempts fail.
///
/// There is no fallback arm past this one: a caller reaching here has nothing
/// else to try, so a planned method these arms cannot run fails naming itself.
///
/// The sentence names the mediators THIS manager offers, read off its own arms:
/// a manager with no FreeBSD port never tried `pkg`, and telling its reader it
/// did sends them looking for a failure that never happened.
pub(super) fn bootstrap_via_system_manager(
    cx: &PackageContext<'_>,
    arms: &MediatedArms,
    manager_name: &str,
) -> Result<()> {
    if bootstrap_system_arms(cx, manager_name, manager_name, arms, None)? {
        return Ok(());
    }
    let message = match arms.offered_arm_names() {
        Some(names) => format!("failed to install {manager_name} via {names}"),
        // Unreachable: every manager whose bootstrap reaches here declares a
        // non-empty system list. Worded rather than unwrapped so an arms table
        // that one day declares none says something true — and what would be
        // empty is the manager's own table, not the set of mediators the host
        // carries.
        None => format!("failed to install {manager_name}: it names no mediator to install it"),
    };
    Err(PackageError::BootstrapFailed {
        manager: manager_name.into(),
        message,
    }
    .into())
}

/// Try to install packages via brew first, then fall back to system package managers.
/// `brew_pkg` is the brew formula name, `system_pkgs` are the system package names.
/// Returns `Ok(true)` if installed, `Ok(false)` if no method succeeded (caller should
/// try alternative), or `Err` on command execution failure.
///
/// When the context carries a planned method ([`PackageContext::planned_method`])
/// exactly one arm runs: the one the plan named. `Ok(false)` then means the plan
/// named `fallback_method` — the caller's own arm, which it runs next — never
/// that this cascade tried and gave up. `fallback_method` must be the same
/// string the caller passed `detect_brew_system_method`.
pub(super) fn bootstrap_via_brew_then_system(
    cx: &PackageContext<'_>,
    manager_name: &str,
    arms: &MediatedArms,
    fallback_method: &str,
) -> Result<bool> {
    if let Some(brew_pkg) = arms.brew
        && bootstrap_brew_arm(cx, manager_name, brew_pkg)?
    {
        return Ok(true);
    }
    bootstrap_system_arms(cx, manager_name, manager_name, arms, Some(fallback_method))
}

/// Run a `sh -c <script>` install pipeline and surface non-zero exits as
/// `PackageError::BootstrapFailed`. Used by managers that bootstrap via a
/// vendor-supplied shell-pipe installer (rustup, nix, get-pip, etc.).
///
/// The outer shell is POSIX `sh`, not `bash`: FreeBSD base and minimal
/// containers ship only `/bin/sh`, and every caller's pipeline is POSIX-clean
/// (e.g. `curl … | sh -s`). A manager whose bootstrap genuinely needs bash
/// (npm's nvm path) invokes `bash` inside its own script string rather than
/// relying on this helper's outer interpreter.
pub(super) fn bootstrap_via_shell_script(
    cx: &PackageContext<'_>,
    manager_name: &str,
    label: impl Into<String>,
    script: &str,
) -> Result<()> {
    let result = pkg_run(cx, Command::new("sh").arg("-c").arg(script), label).map_err(|e| {
        PackageError::BootstrapFailed {
            manager: manager_name.into(),
            message: format!("{manager_name} install failed: {e}"),
        }
    })?;
    if !result.status.success() {
        return Err(PackageError::BootstrapFailed {
            manager: manager_name.into(),
            message: format!(
                "{manager_name} install script failed: {}",
                command_failure_reason(&result)
            ),
        }
        .into());
    }
    Ok(())
}

/// Strip trailing "-VERSION" from package names where version starts with a digit.
/// Used by apk, pkg, and nix-env which output "name-version" format.
pub(super) fn strip_version_suffix(name: &str) -> String {
    let bytes = name.as_bytes();
    for i in (0..bytes.len()).rev() {
        if bytes[i] == b'-' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit() {
            return name[..i].to_string();
        }
    }
    name.to_string()
}

/// Strip architecture suffix (e.g., ".x86_64", ".noarch") from package names.
/// Used by dnf and yum which output "name.arch" format.
pub(super) fn strip_arch_suffix(name: &str) -> String {
    name.rsplit_once('.').map_or(name, |(n, _)| n).to_string()
}

/// Strip leading `"sudo"` from a command slice when the wrapper would be
/// redundant or harmful: already running as root, or the wrapped tool's
/// `CFGD_<NAME>_BIN` seam is set (the test shim runs as the test user, and
/// routing through the real sudo would bypass the seam — same rationale as
/// [`sudo_cmd_with_seam`]). Returns the effective command slice.
pub(super) fn strip_sudo_for_exec<'a>(cmd: &'a [&'a str]) -> &'a [&'a str] {
    // A sibling test pins this seam under the PATH lock; the read waits it out.
    #[cfg(test)]
    let _seam_guard = cfgd_core::test_helpers::path_env_read_guard();
    if cmd.first() == Some(&"sudo") {
        if cfgd_core::is_root() {
            return &cmd[1..];
        }
        if let Some(tool) = cmd.get(1)
            && cfgd_core::tool_override(&tool_seam_var(tool)).is_some()
        {
            return &cmd[1..];
        }
    }
    cmd
}

/// Build a Command that prepends `sudo` only when not already running as root.
pub(super) fn sudo_cmd(program: &str) -> Command {
    if cfgd_core::is_root() {
        Command::new(program)
    } else {
        let mut cmd = Command::new("sudo");
        cmd.arg(program);
        cmd
    }
}

/// Build a Command for `program`, reading the `CFGD_<NAME>_BIN` env-var seam
/// itself, unlike [`tool_cmd_at`], which spawns the path its caller's resolver
/// already judged. For tools that normally require `sudo`.
///
/// When the seam is set, returns a direct
/// `Command::new(<seam path>)` (skipping the sudo wrapper entirely — the test
/// shim already runs as the test user). When the seam is unset, falls back
/// to [`sudo_cmd`].
// seam-read-ok: this factory IS the seam reader for a tool no resolver answers
// for, the sudo wrapper being what a resolved path would have to replace.
pub(super) fn sudo_cmd_with_seam(program: &str) -> Command {
    if let Some(custom) = cfgd_core::tool_override(&tool_seam_var(program)) {
        let p = PathBuf::from(custom);
        return Command::new(p);
    }
    sudo_cmd(program)
}

/// The version a manager's own binary reports, for
/// [`cfgd_core::providers::PackageManager::tool_version`]: `cmd` run to completion, its first
/// dotted number taken. `None` on a spawn failure, a non-zero exit or a
/// banner holding no version, so a row that cannot state the fact states
/// nothing rather than a guess.
pub(super) fn tool_version_from(cmd: &mut Command) -> Option<String> {
    hand_child_bootstrapped_path(cmd);
    let out = cfgd_core::command_output_with_timeout(cmd, cfgd_core::COMMAND_TIMEOUT).ok()?;
    if !out.status.success() {
        return None;
    }
    parse_tool_version(&cfgd_core::stdout_lossy_trimmed(&out))
}

/// The first dotted number in a `--version` banner, its `v`/`go` prefix and
/// trailing punctuation dropped: `Homebrew 4.6.3` → `4.6.3`, `go version
/// go1.24.1 linux/amd64` → `1.24.1`, `v1.8.1911` → `1.8.1911`, `apk-tools
/// 2.14.4, compiled for x86_64.` → `2.14.4`. A token with no digit after its
/// letters, or no dot, is a word.
pub(super) fn parse_tool_version(banner: &str) -> Option<String> {
    banner
        .split_whitespace()
        .map(|token| token.trim_matches(|c: char| !c.is_ascii_alphanumeric()))
        .map(|token| token.trim_start_matches(|c: char| c.is_ascii_alphabetic()))
        .find(|token| {
            token.contains('.')
                && token.chars().next().is_some_and(|c| c.is_ascii_digit())
                && token
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
        })
        .map(str::to_string)
}

/// Parse a "Version: X.Y.Z" line from command output.
/// Used by flatpak, winget, and scoop version queries.
pub(super) fn parse_version_field(output: &str) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Version:") {
            return Some(rest.trim().to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests;
