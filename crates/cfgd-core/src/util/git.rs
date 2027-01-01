use super::constants::GIT_NETWORK_TIMEOUT;
use super::process::{
    command_output_with_timeout_outcome, command_path, exit_status_reason, stderr_lossy_trimmed,
    stdout_lossy_trimmed,
};
use crate::config;

/// Resolve the `git` program both factories below spawn.
///
/// `command_available("git")` answers from `$PATH` *plus* the directories of a
/// package manager cfgd bootstrapped this run, but a bare `Command::new("git")`
/// only walks `$PATH`. Resolving through the same lookup keeps availability and
/// spawn from disagreeing — otherwise a git installed by a manager bootstrapped
/// moments ago reports as present and then fails to spawn. Falls back to the
/// bare name so the OS still performs its own lookup when resolution misses.
fn git_program() -> std::ffi::OsString {
    command_path("git")
        .map(std::path::PathBuf::into_os_string)
        .unwrap_or_else(|| std::ffi::OsString::from("git"))
}

/// The object id `hex` spells: SHA-256 when it has 64 digits, SHA-1 otherwise.
pub(crate) fn parse_object_id(hex: &str) -> std::result::Result<git2::Oid, git2::Error> {
    let format = match hex.len() {
        64 => git2::ObjectFormat::Sha256,
        _ => git2::ObjectFormat::Sha1,
    };
    git2::Oid::from_str_ext(hex, format)
}

/// Prepare a `git` CLI command with SSH hang protection.
///
/// Sets `GIT_TERMINAL_PROMPT=0` to prevent interactive prompts and, for SSH URLs,
/// sets `GIT_SSH_COMMAND` with `BatchMode=yes` and configurable `StrictHostKeyChecking`
/// to prevent hangs in non-interactive contexts (piped install scripts, daemons).
///
/// The user's git config is honored, so `url.<base>.insteadOf` rewrite rules,
/// `http.proxy`, and similar settings apply to every remote operation. Only the
/// credential-helper list is cleared (see below).
///
/// Git's messages come back in English whatever the user's locale is, because
/// callers match on their text. The user's character set is kept: `LC_ALL=C`
/// would replace it too, and git then refuses an `https://` URL whose host is
/// not ASCII.
///
/// The `ssh_policy` parameter controls the `StrictHostKeyChecking` value:
/// - `None` uses the default (`accept-new`)
/// - `Some(policy)` uses the specified policy
pub fn git_cmd_safe(
    url: Option<&str>,
    ssh_policy: Option<config::SshHostKeyPolicy>,
) -> std::process::Command {
    let mut cmd = std::process::Command::new(git_program());
    // git spawns credential-helper grandchildren (osxkeychain on macOS,
    // git-credential-manager-core on Windows) that inherit the child's stderr
    // pipe and outlive the watchdog's SIGKILL of the immediate `git`, so the
    // captured stderr this function's callers report on is whatever the pipe
    // readers managed to drain before they were abandoned. `-c credential.helper=`
    // resets the accumulated helper list (system + global + local) to empty so no
    // such grandchild launches — without discarding the rest of the user's git
    // config the way nulling GIT_CONFIG_GLOBAL/GIT_CONFIG_NOSYSTEM would, which
    // also threw away `url.insteadOf` rewrites and proxy settings the remote op
    // depends on. Prompt-free auth is still guaranteed by the askpass/terminal
    // env below, so the helper is the only interactive surface left to suppress.
    cmd.arg("-c").arg("credential.helper=");
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "true")
        .env("SSH_ASKPASS", "true")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    ask_for_english_messages(&mut cmd, std::env::var_os("LC_ALL"));
    if url.is_some_and(|u| u.starts_with("git@") || u.starts_with("ssh://")) {
        let policy = ssh_policy.unwrap_or_default();
        cmd.env(
            "GIT_SSH_COMMAND",
            format!(
                "ssh -o BatchMode=yes -o StrictHostKeyChecking={}",
                policy.as_ssh_option()
            ),
        );
    }
    cmd
}

/// Have `cmd` write its messages in English and keep the user's character set.
/// `inherited_lc_all` is the `LC_ALL` this process runs with.
fn ask_for_english_messages(
    cmd: &mut std::process::Command,
    inherited_lc_all: Option<std::ffi::OsString>,
) {
    // `LC_ALL` overrides both categories set here, and gettext reads `LANGUAGE`
    // ahead of `LC_MESSAGES`.
    cmd.env_remove("LC_ALL")
        .env_remove("LANGUAGE")
        .env("LC_MESSAGES", "C");
    // An empty `LC_ALL` counts as unset.
    if let Some(locale) = inherited_lc_all.filter(|value| !value.is_empty()) {
        cmd.env("LC_CTYPE", locale);
    }
}

/// Build a `Command` for git suitable for LOCAL operations (config get/set,
/// tag verify, add, commit, log). Sets `GIT_TERMINAL_PROMPT=0` to prevent
/// any prompt-driven hang, but does NOT set `GIT_SSH_COMMAND` because no
/// network is involved. Use [`git_cmd_safe`] for any operation that talks to
/// a remote.
pub fn git_cmd_local() -> std::process::Command {
    let mut cmd = std::process::Command::new(git_program());
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

/// Refuse a revision operand that git would read as an OPTION, naming the value.
///
/// The documented guard for this is `--end-of-options`, and it is the one guard
/// `git reset` and `git checkout` did not honour on the gits still in the field:
/// both REFUSE the whole invocation when it appears (`fatal: option
/// '--end-of-options' must come before non-option arguments`; `fatal: git
/// checkout: --detach does not take a path argument '--end-of-options'`).
/// Probed: refused by 2.34.1, 2.39.5 and 2.43.0 (upstream and the
/// `1:2.43.0-1ubuntu7.3` Ubuntu 24.04 LTS ships alike), accepted from 2.43.7 on
/// — the fix landed in the 2.43.x maintenance line, and no release note names
/// it. So on the commonest Linux host every such invocation failed before it
/// ran, which cost the source cache its verify-then-publish rollback, the one
/// thing standing between a refused fetch and a discarded checkout. A revision
/// argv therefore carries a TRAILING `--` (which separates a revision from a
/// pathspec on every git) and this refusal. The refusal is narrower than the
/// option it replaces — `--end-of-options` would have PERMITTED a ref literally
/// named `-foo`, which no git will mint through `tag` or `branch` — and that is
/// the whole of the difference. `clone`, `fetch` and `ls-remote` accept the
/// option on every probed git and keep it.
pub fn refuse_option_like_revision(revision: &str) -> std::result::Result<(), String> {
    if revision.starts_with('-') {
        return Err(format!(
            "refusing to run git against revision '{revision}': a revision must not begin with '-'"
        ));
    }
    Ok(())
}

/// Why a git CLI attempt did not succeed, for a message that also says what it
/// was for or why the libgit2 retry failed. `url` is the remote it was given,
/// whose userinfo git repeats.
pub(crate) fn git_cli_failure(
    url: &str,
    attempt: &std::io::Result<crate::output::CommandOutput>,
) -> String {
    match attempt {
        Ok(output) => git_cli_refusal(Some(url), &output.status, &output.stderr),
        Err(e) => git_cli_unavailable(e),
    }
}

fn git_cli_unavailable(error: &std::io::Error) -> String {
    format!("git CLI unavailable: {error}")
}

fn git_cli_refusal(url: Option<&str>, status: &std::process::ExitStatus, stderr: &str) -> String {
    // git opens a clone's stderr with this progress line, which names the clone
    // destination: for a source, a staging directory already deleted.
    let reason: Vec<&str> = stderr
        .trim()
        .lines()
        .filter(|line| !line.starts_with("Cloning into "))
        .collect();
    let ended = format!("git CLI {}", exit_status_reason(status));
    if reason.is_empty() {
        return ended;
    }
    let reason = super::strings::display_output_naming(url, &reason.join("\n"));
    format!("{ended}: {reason}")
}

/// The output of `cmd`, a git command that asks a remote, once it succeeded.
/// `Err` says why it did not, in the words of [`git_cli_failure`]. `url` is the
/// remote, where the caller knows it.
pub(crate) fn git_network_output(
    url: Option<&str>,
    cmd: &mut std::process::Command,
) -> std::result::Result<std::process::Output, String> {
    git_output_within(url, cmd, GIT_NETWORK_TIMEOUT)
}

fn git_output_within(
    url: Option<&str>,
    cmd: &mut std::process::Command,
    timeout: std::time::Duration,
) -> std::result::Result<std::process::Output, String> {
    let outcome =
        command_output_with_timeout_outcome(cmd, timeout).map_err(|e| git_cli_unavailable(&e))?;
    if outcome.timed_out {
        return Err(format!("git CLI timed out after {}s", timeout.as_secs()));
    }
    let output = outcome.output;
    if output.status.success() {
        return Ok(output);
    }
    Err(git_cli_refusal(
        url,
        &output.status,
        &stderr_lossy_trimmed(&output),
    ))
}

/// Try a git CLI command via [`git_cmd_safe`]. `Err` says why it did not
/// succeed, for a caller whose libgit2 retry fails too; it is also logged at
/// debug level, which is all a caller whose retry succeeds leaves of it.
pub fn try_git_cmd(
    url: Option<&str>,
    args: &[&str],
    label: &str,
    ssh_policy: Option<config::SshHostKeyPolicy>,
) -> std::result::Result<(), String> {
    // Hold the PATH read-lock across resolution + spawn: a concurrent test
    // emptying `PATH` is a data race on `environ` that surfaces here as a git
    // child that mysteriously fails to run. Compiled out of release builds.
    #[cfg(any(test, feature = "test-helpers"))]
    let _path_guard = crate::test_helpers::path_env_read_guard();

    let mut cmd = git_cmd_safe(url, ssh_policy);
    cmd.args(args);
    git_network_output(url, &mut cmd)
        .map(drop)
        .inspect_err(|reason| tracing::debug!("git {label}: {reason}"))
}

/// Env-var seam name for the cosign binary path. See [`crate::tool_binary_name`].
pub const COSIGN_BIN_ENV: &str = "CFGD_COSIGN_BIN";

/// Build a base `cosign` `Command` — the shared factory for signature / attestation
/// operations across `oci.rs`, `cli/module.rs`, and `upgrade.rs`.
///
/// Rationale: cosign is cfgd's controlled shell-out for Sigstore signature
/// verification, the same architectural category as [`git_cmd_safe`] for git.
/// Centralising the factory keeps invocation-site assumptions (stderr capture,
/// future env / timeout hardening) uniform and lets the module-boundary audit
/// point at one place instead of tracking every caller.
///
/// The binary name honors `CFGD_COSIGN_BIN` for tests via [`crate::tool_cmd`].
///
/// Callers add their own subcommand (`sign`, `verify-blob`, `verify-attestation`,
/// `attest`, etc.) and any additional flags.
pub fn cosign_cmd() -> std::process::Command {
    super::process::tool_cmd(COSIGN_BIN_ENV, "cosign")
}

/// Run a command [`cosign_cmd`] built under [`crate::COMMAND_TIMEOUT`].
///
/// `Err` is the message for the caller's own error type: the spawn failure, or
/// for a run the bound killed, the subcommand and the bound. A killed cosign's
/// partial stderr says nothing about why it stopped, so it is left out.
pub fn cosign_output_with_timeout(
    cmd: &mut std::process::Command,
    subcommand: &str,
) -> std::result::Result<std::process::Output, String> {
    cosign_output_within(cmd, subcommand, super::constants::COMMAND_TIMEOUT)
}

/// [`cosign_output_with_timeout`] under `timeout`.
pub(crate) fn cosign_output_within(
    cmd: &mut std::process::Command,
    subcommand: &str,
    timeout: std::time::Duration,
) -> std::result::Result<std::process::Output, String> {
    let outcome = super::process::command_output_with_timeout_outcome(cmd, timeout)
        .map_err(|e| format!("failed to run cosign {subcommand}: {e}"))?;
    if outcome.timed_out {
        return Err(format!(
            "cosign {subcommand} timed out after {}s",
            timeout.as_secs()
        ));
    }
    Ok(outcome.output)
}

/// Verify cosign is available, honoring the `CFGD_COSIGN_BIN` test seam.
/// Delegates to [`crate::require_tool_with_seam`] to share the env-var-override logic
/// with every other shimmable tool in cfgd-core.
pub fn require_cosign() -> std::result::Result<(), String> {
    // provision-route: cfgd module keys generate and cfgd module keys rotate
    // install cosign before they sign.
    super::process::require_tool_with_seam(COSIGN_BIN_ENV, "cosign", None)
}

/// Best-effort detection of a local git repo's default branch.
///
/// Tries (in order) `origin/HEAD` symbolic-ref (the remote-tracking default),
/// then the local `HEAD` symbolic-ref. Returns `None` when the directory is not
/// a git repo, both refs are missing, or the `git` binary is unavailable.
///
/// Callers should supply their own fallback (cfgd convention: `"master"`).
pub fn detect_default_branch(repo_dir: &std::path::Path) -> Option<String> {
    // Hold the PATH read-lock across resolution + spawn: a concurrent test
    // emptying `PATH` is a data race on `environ` that surfaces here as a git
    // child that mysteriously fails to run. Compiled out of release builds.
    #[cfg(any(test, feature = "test-helpers"))]
    let _path_guard = crate::test_helpers::path_env_read_guard();

    let dir = repo_dir.display().to_string();

    let mut cmd = git_cmd_local();
    cmd.args([
        "-C",
        &dir,
        "symbolic-ref",
        "--short",
        "refs/remotes/origin/HEAD",
    ])
    .stdout(std::process::Stdio::piped());
    if let Ok(output) = crate::command_output(&mut cmd)
        && output.status.success()
    {
        let raw = stdout_lossy_trimmed(&output);
        let stripped = raw.strip_prefix("origin/").unwrap_or(&raw);
        if !stripped.is_empty() {
            return Some(stripped.to_string());
        }
    }

    let mut cmd = git_cmd_local();
    cmd.args(["-C", &dir, "symbolic-ref", "--short", "HEAD"])
        .stdout(std::process::Stdio::piped());
    if let Ok(output) = crate::command_output(&mut cmd)
        && output.status.success()
    {
        let branch = stdout_lossy_trimmed(&output);
        if !branch.is_empty() {
            return Some(branch);
        }
    }

    None
}

/// What git records a tracked path as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackedKind {
    /// A regular or executable file.
    File,
    /// A symbolic link, whether or not the checkout could create one.
    Symlink,
    /// The commit of a submodule. Git lists no path below it.
    Submodule,
}

/// Every path git tracks at or below `dir`, relative to it, in the index's
/// state. Returns `None` when `dir` is in no repository or git is not
/// installed.
///
/// An untracked or ignored path is never in the list, so a caller that starts
/// from it does not read build output or vendored directories.
///
/// # Errors
///
/// Git's own message when it refuses to read the repository: another user owns
/// it and `safe.directory` does not name it, or its config does not parse.
pub fn tracked_paths(
    dir: &std::path::Path,
) -> std::io::Result<Option<Vec<(std::path::PathBuf, TrackedKind)>>> {
    // Each record is `<mode> <object> <stage>\t<path>`.
    let entry = |record: &[u8]| {
        let tab = record.iter().position(|b| *b == b'\t')?;
        let kind = match record.get(..6)? {
            b"120000" => TrackedKind::Symlink,
            b"160000" => TrackedKind::Submodule,
            _ => TrackedKind::File,
        };
        Some((path_from_git(&record[tab + 1..]), kind))
    };
    let listed = git_ls_files(dir, &["--stage"])?;
    Ok(listed.map(|out| out.split(|b| *b == 0).filter_map(entry).collect()))
}

/// Every path at or below `dir`, relative to it, that git neither tracks nor
/// ignores: what `git add` would pick up. Empty when `dir` is in no repository.
///
/// # Errors
///
/// As [`tracked_paths`].
pub fn untracked_paths(dir: &std::path::Path) -> std::io::Result<Vec<std::path::PathBuf>> {
    let listed = git_ls_files(dir, &["--others", "--exclude-standard"])?.unwrap_or_default();
    Ok(listed
        .split(|b| *b == 0)
        .filter(|path| !path.is_empty())
        .map(path_from_git)
        .collect())
}

/// The NUL-separated output of `git ls-files` in `dir`, or `None` when there
/// is no repository or no git.
fn git_ls_files(dir: &std::path::Path, args: &[&str]) -> std::io::Result<Option<Vec<u8>>> {
    // Hold the PATH read-lock across resolution + spawn: a concurrent test
    // emptying `PATH` is a data race on `environ` that surfaces here as a git
    // child that mysteriously fails to run. Compiled out of release builds.
    #[cfg(any(test, feature = "test-helpers"))]
    let _path_guard = crate::test_helpers::path_env_read_guard();

    let output = match crate::command_output(
        git_cmd_local()
            // The message below is matched, and git translates it.
            .env("LC_ALL", "C")
            .arg("-C")
            .arg(dir)
            .args(["ls-files", "-z"])
            .args(args),
    ) {
        Ok(output) => output,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if output.status.success() {
        return Ok(Some(output.stdout));
    }
    let stderr = stderr_lossy_trimmed(&output);
    // Git exits 128 for every fatal error. The parenthesis tells a directory
    // outside any repository apart from a `.git` file naming a missing one.
    if stderr.contains("not a git repository (or any") {
        return Ok(None);
    }
    // The lines after `fatal:` say what to do about it, as the `git config`
    // command that lists a directory in `safe.directory` does.
    let fatal = stderr.find("fatal:").map_or(&*stderr, |at| &stderr[at..]);
    Err(std::io::Error::other(fatal.trim().to_string()))
}

#[cfg(unix)]
fn path_from_git(bytes: &[u8]) -> std::path::PathBuf {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::OsStr::from_bytes(bytes).into()
}

/// Git stores every path as UTF-8 on Windows.
#[cfg(not(unix))]
fn path_from_git(bytes: &[u8]) -> std::path::PathBuf {
    String::from_utf8_lossy(bytes).into_owned().into()
}

/// Run a local git command in the current working directory and return its
/// trimmed stdout, or `None` if git is missing or the command exits non-zero.
fn git_output_cwd(args: &[&str]) -> Option<String> {
    // Hold the PATH read-lock across resolution + spawn: a concurrent test
    // emptying `PATH` is a data race on `environ` that surfaces here as a git
    // child that mysteriously fails to run. Compiled out of release builds.
    #[cfg(any(test, feature = "test-helpers"))]
    let _path_guard = crate::test_helpers::path_env_read_guard();

    let output = crate::command_output(git_cmd_local().args(args)).ok()?;
    if output.status.success() {
        Some(stdout_lossy_trimmed(&output))
    } else {
        None
    }
}

/// Detect the `origin` remote URL of the git repository containing the current
/// working directory. Returns `None` outside a repo or when no `origin` is set.
///
/// Used to stamp provenance (source repo) into pushed artifacts.
pub fn detect_git_remote() -> Option<String> {
    git_output_cwd(&["remote", "get-url", "origin"])
}

/// Detect the `HEAD` commit SHA of the git repository containing the current
/// working directory. Returns `None` outside a repo or in a repo with no commits.
///
/// Used to stamp provenance (source commit) into pushed artifacts.
pub fn detect_git_head() -> Option<String> {
    git_output_cwd(&["rev-parse", "HEAD"])
}

/// Resolve a user-written repository reference into the value git should be
/// handed: an existing local path wins, and anything else routes through
/// [`expand_github_shorthand`].
///
/// `acme/config` is simultaneously a valid GitHub shorthand and a valid
/// relative path, and only the filesystem can say which one the user meant.
/// Every entry point that takes a repository reference from the user resolves
/// it here, so a value naming something on disk is never silently turned into a
/// network fetch of a same-named GitHub repository on one surface and left
/// alone on another.
///
/// Presence is judged with `symlink_metadata`, not `Path::exists`: a dangling
/// symlink is still an entry the user created under that name, and expanding it
/// to a GitHub URL would answer a local name with a remote repository.
///
/// Resolution is idempotent — an expanded URL is neither a path nor a
/// shorthand — so a caller may resolve a value that has already been resolved.
///
/// # Errors
///
/// [`ConfigError::PathHomeUnresolved`](crate::errors::ConfigError::PathHomeUnresolved)
/// when `value` starts with `~` and no home directory is set.
pub fn resolve_repo_reference(value: &str) -> crate::errors::Result<std::borrow::Cow<'_, str>> {
    // home-refusal-ok: a `--from` or source URL argument, resolved before the verb clones, writes
    // or plans anything
    let path = super::paths::expand_tilde(std::path::Path::new(value), "repository reference")?;
    if std::fs::symlink_metadata(&path).is_ok() {
        return Ok(std::borrow::Cow::Borrowed(value));
    }
    Ok(expand_github_shorthand(value))
}

/// Expand a GitHub `owner/repo` shorthand into a full HTTPS clone URL.
///
/// `acme/config` becomes `https://github.com/acme/config.git`. Every other
/// shape is returned untouched, so a value that already names a repository —
/// on any host, over any transport — reaches git exactly as it was written.
///
/// Pass-through classes:
/// - explicit schemes: `https://`, `http://`, `ssh://`, `git://`, `file://`
/// - SCP-style remotes (`git@github.com:acme/config.git`)
/// - dot-carrying hosts: `gitlab.com/config`, `git.example.com/acme/config`
/// - path-shaped values: `/etc/cfgd`, `./config`, `~/config`, `C:\src\config`
/// - anything that is not exactly two `/`-separated segments
///
/// The host test is a dot anywhere in the FIRST segment. GitHub logins admit
/// only ASCII alphanumerics and hyphens, so an owner can never carry a dot; a
/// dotted first segment is therefore a hostname, never an owner. That keeps a
/// self-hosted `gitlab.example.com/acme/config` pointed at its own server
/// instead of being silently redirected to github.com. Repository names may
/// contain dots (`acme/acme.github.io`), so the test is confined to the first
/// segment. A `.git` suffix on the second segment is accepted and not doubled.
///
/// A DOTLESS host is indistinguishable from an owner by grammar alone, so
/// `localhost/config` and `gitserver/config` do expand to github.com. Name such
/// a host with a scheme (`http://gitserver/config`) to reach it. This function
/// answers from the string alone; the filesystem question — "does the user
/// already have something by this name?" — belongs to
/// [`resolve_repo_reference`], which every user-facing entry point calls
/// instead of this one.
pub fn expand_github_shorthand(value: &str) -> std::borrow::Cow<'_, str> {
    match split_github_shorthand(value) {
        Some((owner, repo)) => {
            std::borrow::Cow::Owned(format!("https://github.com/{owner}/{repo}.git"))
        }
        None => std::borrow::Cow::Borrowed(value),
    }
}

/// Split a value into `(owner, repo)` when — and only when — it is a GitHub
/// shorthand. The returned repo has any `.git` suffix removed.
fn split_github_shorthand(value: &str) -> Option<(&str, &str)> {
    let (owner, repo) = value.split_once('/')?;
    // A second separator means three or more segments, which no shorthand has.
    if repo.contains('/') {
        return None;
    }
    // The owner charset excludes `.` (host-shaped), `:` (scheme, port, SCP-style
    // remote, Windows drive) and `~` (home-relative path), so every one of those
    // shapes leaves the first segment and is returned to the caller untouched.
    let owner_ok =
        !owner.is_empty() && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if !owner_ok {
        return None;
    }
    let stem = repo.strip_suffix(".git").unwrap_or(repo);
    // A stem of nothing but dots (`.`, `..`) names a directory relative to the
    // owner segment, never a repository — `acme/..` is a path, not a shorthand.
    let repo_ok = !stem.is_empty()
        && stem.chars().any(|c| c != '.')
        && stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !repo_ok {
        return None;
    }
    Some((owner, stem))
}

/// Git credential callback for git2 — handles SSH and HTTPS authentication.
/// Used by sources/, modules/, and daemon/ for all git operations.
///
/// Tries in order:
/// 1. SSH agent (for SSH URLs)
/// 2. SSH key files: `~/.ssh/id_ed25519`, `~/.ssh/id_rsa` (for SSH URLs)
/// 3. Git credential helper / GIT_ASKPASS (for HTTPS URLs)
/// 4. Default system credentials
pub fn git_ssh_credentials(
    _url: &str,
    username_from_url: Option<&str>,
    allowed_types: git2::CredentialType,
) -> std::result::Result<git2::Cred, git2::Error> {
    let username = username_from_url.unwrap_or("git");

    if allowed_types.contains(git2::CredentialType::SSH_KEY) {
        if let Ok(cred) = git2::Cred::ssh_key_from_agent(username) {
            return Ok(cred);
        }
        // home-optional-ok: a credential probe; with no home there are no ~/.ssh keys to offer
        if let Ok(ssh) = crate::home_dir().map(|home| home.join(".ssh")) {
            for key_name in ["id_ed25519", "id_rsa", "id_ecdsa"] {
                let key_path = ssh.join(key_name);
                if key_path.exists()
                    && let Ok(cred) = git2::Cred::ssh_key(username, None, &key_path, None)
                {
                    return Ok(cred);
                }
            }
        }
    }

    if allowed_types.contains(git2::CredentialType::USER_PASS_PLAINTEXT) {
        return git2::Cred::credential_helper(
            &git2::Config::open_default()
                .map_err(|e| git2::Error::from_str(&format!("cannot open git config: {e}")))?,
            _url,
            username_from_url,
        );
    }

    if allowed_types.contains(git2::CredentialType::DEFAULT) {
        return git2::Cred::default();
    }

    Err(git2::Error::from_str("no suitable credentials found"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serial_test::serial;
    use std::fs;

    /// A `git reset` / `git checkout` argv ends its revision with a trailing
    /// `--`.
    ///
    /// The two verbs did not honour `--end-of-options` on the gits still in the
    /// field: refused by 2.34.1, 2.39.5 and 2.43.0 (the git Ubuntu 24.04 LTS
    /// ships), accepted only from 2.43.7 on. On the commonest Linux host every
    /// such argv failed before it ran — which is how a refused source fetch lost
    /// its verify-then-publish rollback (`reset_checkout_to`) and every
    /// `pinVersion` lost its detached checkout. `clone`, `fetch` and `ls-remote`
    /// accept the option on every probed git and keep it.
    ///
    /// Pinned as the INVARIANT rather than the retired spelling: an argv naming
    /// either verb must carry a `--` element, so a revision written without one
    /// trips the walk whether or not it reaches for the option that failed.
    #[test]
    fn no_revision_verb_argv_spells_end_of_options() {
        let mut offenders = Vec::new();
        let mut seen = 0usize;
        for path in crate::test_helpers::rust_sources_under(
            &crate::test_helpers::workspace_root().join("crates"),
        ) {
            // A test spawning git runs the same argv, so test code is judged too.
            // unfloored-slice-ok: test regions and test files are in the population.
            let body = crate::test_helpers::walked_file_body(&path);
            // Prose says the words on purpose — the rule is documented where it
            // is enforced, and a comment spawns no process.
            let code = body
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n");
            for (argv, verb) in revision_verb_argvs(&code) {
                seen += 1;
                if !argv.contains("\"--\"") {
                    offenders.push(format!(
                        "{}: git {verb} argv carries no `\"--\"` element",
                        path.display()
                    ));
                }
                if argv.contains("\"--end-of-options\"") {
                    offenders.push(format!(
                        "{}: git {verb} argv names --end-of-options",
                        path.display()
                    ));
                }
            }
        }
        assert!(
            seen > 0,
            "no reset/checkout argv found: the walk stopped seeing its population"
        );
        assert!(
            offenders.is_empty(),
            "a git reset/checkout revision argv ends its revision with a trailing \
             `--`, and never names --end-of-options, which those verbs refuse on \
             git 2.43.0 and older (accepted only from 2.43.7; Ubuntu 24.04 LTS \
             ships 2.43.0). Guard an attacker-influenced revision with \
             refuse_option_like_revision instead:\n{}",
            offenders.join("\n")
        );
    }

    /// The guard refuses exactly a revision git would read as an option.
    #[test]
    fn refuse_option_like_revision_refuses_only_an_option_shaped_revision() {
        for ok in ["HEAD", "v1.2.3", "4e0c5e63", "feature/-dash", "main"] {
            assert!(
                refuse_option_like_revision(ok).is_ok(),
                "{ok} is a revision"
            );
        }
        let refused = refuse_option_like_revision("--upload-pack=touch /tmp/pwn")
            .expect_err("an option-shaped revision is refused");
        assert!(
            refused.contains("--upload-pack=touch /tmp/pwn"),
            "the refusal names the value it refused: {refused}"
        );
    }

    /// Every `reset` / `checkout` argv in `code`, with the verb it names — the
    /// bracketed list form and the `Command` builder chain alike.
    ///
    /// A verb literal that is neither is a word, not an argv — an enum arm
    /// rendering the stage name of a libgit2 pull spells `"checkout"` and runs
    /// nothing — so the chain arm is gated on `.arg(` / `.args(`, the only way
    /// a statement with no list can still hand git a revision. Both forms are
    /// bounded by their own statement, so a distant `[` cannot be read as the
    /// argv's opening and a neighbouring chain cannot lend this one its `--`.
    fn revision_verb_argvs(code: &str) -> Vec<(&str, &str)> {
        let mut out = Vec::new();
        for verb in ["\"reset\"", "\"checkout\""] {
            let mut rest = code;
            while let Some(at) = rest.find(verb) {
                let before = &rest[..at];
                let stmt_start = before.rfind([';', '{', '}']).map_or(0, |o| o + 1);
                let stmt_end = rest[at..].find(';').map_or(rest.len(), |o| at + o);
                match before[stmt_start..].rfind('[') {
                    Some(open) => {
                        let from = stmt_start + open;
                        if let Some(close) = rest[from..].find(']') {
                            out.push((&rest[from..from + close], verb));
                        }
                    }
                    None => {
                        let stmt = &rest[stmt_start..stmt_end];
                        if stmt.contains(".arg(") || stmt.contains(".args(") {
                            out.push((stmt, verb));
                        }
                    }
                }
                rest = &rest[at + verb.len()..];
            }
        }
        out
    }

    /// The walk judges a builder chain, and still leaves a bare verb WORD alone.
    ///
    /// Read for bracketed lists only, a `Command::new("git").arg("reset")…`
    /// chain was invisible: the very shape a caller reaches for when the argv
    /// is built conditionally, and the one no reviewer would think to spell as
    /// an array.
    #[test]
    fn the_argv_walk_judges_a_builder_chain_with_no_array() {
        let chain = revision_verb_argvs(
            "let mut cmd = git_cmd_local();\ncmd.arg(\"reset\").arg(\"--hard\").arg(rev);",
        );
        assert_eq!(chain.len(), 1, "the chain is one argv: {chain:?}");
        assert!(
            !chain[0].0.contains("\"--\""),
            "and it carries no trailing separator, which is what the walk fails on: {chain:?}"
        );
        assert_eq!(
            revision_verb_argvs("cmd.args([\"reset\", \"--hard\", \"--\", rev]);").len(),
            1,
            "the bracketed form still reads as one argv"
        );
        assert!(
            revision_verb_argvs("PullStage::Checkout => \"checkout\",").is_empty(),
            "a verb WORD spawns nothing and is left alone"
        );
    }

    #[test]
    fn git_cmd_local_sets_terminal_prompt_zero_and_no_ssh_env() {
        // fixture-git-ok: reads the command this function builds.
        let cmd = git_cmd_local();
        // `file_stem`, not `file_name`: the program is a resolved absolute path
        // whenever `git` is on PATH, and carries `.exe` on Windows.
        let prog = std::path::Path::new(cmd.get_program())
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        assert_eq!(prog, "git", "program must resolve to `git`");

        let envs: std::collections::HashMap<&std::ffi::OsStr, Option<&std::ffi::OsStr>> =
            cmd.get_envs().collect();
        let term = envs
            .get(std::ffi::OsStr::new("GIT_TERMINAL_PROMPT"))
            .and_then(|v| v.as_deref())
            .and_then(|s| s.to_str());
        assert_eq!(
            term,
            Some("0"),
            "GIT_TERMINAL_PROMPT must be set to 0 to prevent prompt-driven hangs"
        );
        assert!(
            !envs.contains_key(std::ffi::OsStr::new("GIT_SSH_COMMAND")),
            "git_cmd_local is for local-only ops and must not configure GIT_SSH_COMMAND"
        );
    }

    #[test]
    fn both_factories_spawn_the_program_command_path_resolves() {
        // `command_available("git")` answers from `$PATH` plus the directories of
        // a manager cfgd bootstrapped this run, but a bare `Command::new("git")`
        // walks only `$PATH` — so a git installed by a just-bootstrapped manager
        // reports present and then fails to spawn. Both factories must therefore
        // carry whatever `command_path` resolved, never the bare name.
        //
        // Deliberately reads the ambient `$PATH` rather than emptying it: `PATH`
        // is process-global, and the git-spawning tests in this workspace are not
        // serialized, so an empty-`PATH` window here breaks them under
        // `cargo test`'s thread-per-test model (it is invisible under nextest's
        // process-per-test model). The registry-fallback half of `command_path`
        // is pinned by `util::process::tests` against a tool name nothing else
        // spawns.
        //
        // One read guard brackets every resolution below, so the baseline and
        // the two factory resolutions all observe the same `PATH`; without it a
        // writer landing between them flips the answer mid-comparison. Safe to
        // hold: `command_path` and the factories read `PATH` directly and never
        // re-take this lock, and nothing here spawns.
        let _path = crate::test_helpers::path_env_read_guard();

        let Some(resolved) = command_path("git") else {
            // No git on this host: the factories must still hand the OS the bare
            // name so it can perform its own lookup.
            // fixture-git-ok: reads the command this function builds.
            for cmd in [git_cmd_local(), git_cmd_safe(None, None)] {
                assert_eq!(
                    cmd.get_program(),
                    std::ffi::OsStr::new("git"),
                    "with no resolution the factories must fall back to the bare name"
                );
            }
            return;
        };
        // fixture-git-ok: reads the command this function builds.
        for cmd in [git_cmd_local(), git_cmd_safe(None, None)] {
            assert_eq!(
                std::path::Path::new(cmd.get_program()),
                resolved.as_path(),
                "factory must spawn the git that command_path resolved, not the bare name"
            );
        }
    }

    #[test]
    fn git_cmd_safe_clears_credential_helper_but_keeps_user_config() {
        // fixture-git-ok: reads the command this function builds.
        let cmd = git_cmd_safe(None, None);

        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        // The accumulated credential-helper list must be reset to empty so no
        // osxkeychain / GCM grandchild can launch and outlive the watchdog.
        let helper_pos = args.iter().position(|a| a == "credential.helper=");
        assert!(
            helper_pos.is_some_and(|p| p > 0 && args[p - 1] == "-c"),
            "git_cmd_safe must pass `-c credential.helper=`; got args {args:?}"
        );

        // It must NOT discard the user's git config — honoring url.insteadOf /
        // proxy settings is the whole point of the surgical credential-only reset.
        let envs: std::collections::HashMap<&std::ffi::OsStr, Option<&std::ffi::OsStr>> =
            cmd.get_envs().collect();
        assert!(
            !envs.contains_key(std::ffi::OsStr::new("GIT_CONFIG_GLOBAL")),
            "git_cmd_safe must not null GIT_CONFIG_GLOBAL (would drop url.insteadOf)"
        );
        assert!(
            !envs.contains_key(std::ffi::OsStr::new("GIT_CONFIG_NOSYSTEM")),
            "git_cmd_safe must not set GIT_CONFIG_NOSYSTEM (would drop system config)"
        );
        // Prompt-free auth must still be guaranteed.
        for key in ["GIT_TERMINAL_PROMPT", "GIT_ASKPASS", "SSH_ASKPASS"] {
            assert!(
                envs.contains_key(std::ffi::OsStr::new(key)),
                "git_cmd_safe must still set {key} to stay non-interactive"
            );
        }
        for (key, value) in [
            ("LC_ALL", None),
            ("LANGUAGE", None),
            ("LC_MESSAGES", Some(std::ffi::OsStr::new("C"))),
        ] {
            assert_eq!(
                envs.get(std::ffi::OsStr::new(key)),
                Some(&value),
                "git_cmd_safe must ask git for the English text its callers match: {key}"
            );
        }
    }

    /// The command removes `LANGUAGE` whether or not this process has one, so
    /// the case of an inherited one is the removal every row expects.
    #[test]
    fn git_messages_are_asked_for_in_english_and_the_character_set_is_kept() {
        let _path = crate::test_helpers::path_env_read_guard();
        for (inherited, character_set) in [
            (None, None),
            (Some(""), None),
            (Some("de_DE.UTF-8"), Some("de_DE.UTF-8")),
        ] {
            let mut cmd = std::process::Command::new("never-run");
            ask_for_english_messages(&mut cmd, inherited.map(std::ffi::OsString::from));
            let set: std::collections::BTreeMap<_, _> = cmd
                .get_envs()
                .map(|(key, value)| (key.to_str().unwrap(), value.and_then(|v| v.to_str())))
                .collect();
            let mut expected = std::collections::BTreeMap::from([
                ("LANGUAGE", None),
                ("LC_ALL", None),
                ("LC_MESSAGES", Some("C")),
            ]);
            if character_set.is_some() {
                expected.insert("LC_CTYPE", character_set);
            }
            assert_eq!(set, expected, "LC_ALL={inherited:?}");
        }
    }

    #[test]
    #[serial]
    fn require_cosign_with_env_var_pointing_to_real_file_succeeds() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let bin = tmp.path().join("anything");
        fs::write(&bin, "").expect("write");

        let _guard = crate::test_helpers::EnvVarGuard::set(
            crate::COSIGN_BIN_ENV,
            bin.to_str().expect("a temp path is UTF-8"),
        );
        require_cosign().expect("env-var pointing to existing file → Ok");
    }

    #[test]
    #[serial]
    fn require_cosign_with_env_var_pointing_to_missing_file_errors_out() {
        let _guard =
            crate::test_helpers::EnvVarGuard::set(crate::COSIGN_BIN_ENV, "/no/such/file/at/all");
        let err = require_cosign().expect_err("missing file → Err");
        assert!(
            // env-literal-ok: asserts the rendered error text
            err.contains("CFGD_COSIGN_BIN") && err.contains("not a file"),
            "error must call out env-var + missing-file: {err}"
        );
    }

    #[test]
    fn detect_default_branch_resolves_origin_head_on_detached_checkout() {
        // Reproduces the CI checkout shape (actions/checkout = detached HEAD)
        // and proves origin/HEAD still resolves the remote default branch. The
        // local-HEAD fallback is covered by detect_default_branch_on_fresh_init_repo.
        let tmp = tempfile::TempDir::new().unwrap();
        let upstream = tmp.path().join("upstream");
        let work = tmp.path().join("work");
        // Anchor every git child to this test's own tempdir. Without an
        // explicit cwd the child inherits the process cwd, which concurrent
        // #[serial] tests (CwdGuard users) point at short-lived tempdirs;
        // a `git clone` spawned in that window dies with "this operation
        // must be run in a work tree" once the inherited cwd is deleted.
        let anchor = tmp.path().to_path_buf();
        let git = move |args: &[&str]| crate::test_helpers::fixture_git(&anchor, args);
        let up = upstream.to_str().unwrap();
        let wk = work.to_str().unwrap();
        git(&["init", "-b", "trunk", up]);
        git(&["-C", up, "commit", "--allow-empty", "-m", "init"]);
        git(&["clone", up, wk]);
        git(&["-C", wk, "checkout", "--detach", "HEAD", "--"]);
        assert_eq!(
            detect_default_branch(&work).as_deref(),
            Some("trunk"),
            "origin/HEAD must resolve the remote default branch on a detached checkout"
        );
    }

    #[test]
    fn detect_default_branch_returns_none_for_non_repo() {
        let tmp = tempfile::TempDir::new().unwrap();
        let result = detect_default_branch(tmp.path());
        assert!(result.is_none(), "non-git directory must return None");
    }

    #[test]
    fn detect_default_branch_on_fresh_init_repo() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = git2::Repository::init(tmp.path()).unwrap();
        let sig = git2::Signature::now("test", "test@test.com").unwrap();
        let tree_id = repo.index().unwrap().write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
            .unwrap();
        let result = detect_default_branch(tmp.path());
        assert!(result.is_some());
    }

    #[test]
    fn tracked_paths_lists_only_what_git_tracks_and_its_kind() {
        let tmp = tempfile::TempDir::new().unwrap();
        assert_eq!(tracked_paths(tmp.path()).unwrap(), None);
        assert!(untracked_paths(tmp.path()).unwrap().is_empty());

        let repo = git2::Repository::init(tmp.path()).unwrap();
        let mut index = repo.index().unwrap();
        let blob = repo.blob(b"x").unwrap();
        for (path, mode) in [
            ("sub/caf\u{e9} \"x\"", 0o100644),
            ("sub/link", 0o120000),
            ("sub/module", 0o160000),
            ("top", 0o100755),
        ] {
            index
                .add(&git2::IndexEntry {
                    ctime: git2::IndexTime::new(0, 0),
                    mtime: git2::IndexTime::new(0, 0),
                    dev: 0,
                    ino: 0,
                    mode,
                    uid: 0,
                    gid: 0,
                    file_size: 0,
                    id: blob,
                    flags: 0,
                    flags_extended: 0,
                    path: path.as_bytes().to_vec(),
                })
                .unwrap();
        }
        index.write().unwrap();
        fs::create_dir(tmp.path().join("sub")).unwrap();
        fs::write(tmp.path().join("sub/untracked"), "x").unwrap();

        // Relative to the directory asked about, which need not be the top.
        assert_eq!(
            tracked_paths(&tmp.path().join("sub")).unwrap().unwrap(),
            [
                ("caf\u{e9} \"x\"".into(), TrackedKind::File),
                ("link".into(), TrackedKind::Symlink),
                ("module".into(), TrackedKind::Submodule),
            ]
        );
        assert_eq!(tracked_paths(tmp.path()).unwrap().unwrap().len(), 4);
    }

    #[test]
    fn untracked_paths_lists_only_what_git_add_would_pick_up() {
        let tmp = tempfile::TempDir::new().unwrap();
        git2::Repository::init(tmp.path()).unwrap();
        for dir in ["sub/new", "sub/out"] {
            fs::create_dir_all(tmp.path().join(dir)).unwrap();
            fs::write(tmp.path().join(dir).join("f"), "x").unwrap();
        }
        fs::write(tmp.path().join(".gitignore"), "out/\n").unwrap();
        assert_eq!(
            untracked_paths(&tmp.path().join("sub")).unwrap(),
            [std::path::PathBuf::from("new/f")]
        );
    }

    #[test]
    fn a_repository_git_refuses_to_read_is_an_error_with_gits_message() {
        let tmp = tempfile::TempDir::new().unwrap();
        git2::Repository::init(tmp.path()).unwrap();
        fs::write(tmp.path().join(".git/config"), "[core\n").unwrap();
        for e in [
            tracked_paths(tmp.path()).unwrap_err(),
            untracked_paths(tmp.path()).unwrap_err(),
        ] {
            assert!(e.to_string().starts_with("fatal: bad config line 1"), "{e}");
        }

        // A linked worktree or submodule whose repository is gone.
        fs::remove_dir_all(tmp.path().join(".git")).unwrap();
        fs::write(tmp.path().join(".git"), "gitdir: gone\n").unwrap();
        let e = tracked_paths(tmp.path()).unwrap_err();
        // git words this refusal differently from one release to the next.
        assert!(e.to_string().starts_with("fatal: "), "{e}");
    }

    #[test]
    fn a_git_cli_failure_leaves_out_the_line_naming_the_clone_destination() {
        for (stderr, said) in [
            (
                "Cloning into '/staging/x'...\nfatal: first\nfatal: second\n",
                "git CLI exit code 0: fatal: first\nfatal: second",
            ),
            ("Cloning into '/staging/x'...\n", "git CLI exit code 0"),
            ("", "git CLI exit code 0"),
        ] {
            let attempt = Ok(crate::output::CommandOutput {
                status: std::process::ExitStatus::default(),
                stdout: String::new(),
                stderr: stderr.into(),
                duration: std::time::Duration::ZERO,
                urls: Vec::new(),
            });
            assert_eq!(git_cli_failure("https://a.test/x", &attempt), said);
        }
    }

    /// Git for Windows repeats a `file://` remote without its scheme.
    #[test]
    fn a_git_cli_failure_never_repeats_the_remotes_credentials() {
        let attempt = Ok(crate::output::CommandOutput {
            status: std::process::ExitStatus::default(),
            stdout: String::new(),
            stderr: "fatal: '//deploy:s3cr3t@remote.example.test/x.git' does not appear to be a git repository".into(),
            duration: std::time::Duration::ZERO,
            urls: Vec::new(),
        });
        let said = git_cli_failure("file://deploy:s3cr3t@remote.example.test/x.git", &attempt);
        assert_eq!(
            said,
            "git CLI exit code 0: fatal: '//remote.example.test/x.git' does not appear to be a git repository"
        );
    }

    // unix: Windows has no program that only sleeps to run here.
    #[cfg(unix)]
    #[test]
    fn a_git_command_past_its_timeout_says_it_timed_out() {
        let _path = crate::test_helpers::path_env_read_guard();
        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("30");
        assert_eq!(
            git_output_within(None, &mut cmd, std::time::Duration::from_secs(1)).unwrap_err(),
            "git CLI timed out after 1s"
        );
    }

    #[test]
    fn try_git_cmd_succeeds_on_version() {
        assert_eq!(
            try_git_cmd(None, &["--version"], "version-check", None),
            Ok(())
        );
    }

    #[test]
    fn try_git_cmd_fails_on_invalid_subcommand() {
        let reason =
            try_git_cmd(None, &["not-a-real-subcommand-xyz"], "invalid-cmd", None).unwrap_err();
        assert!(reason.starts_with("git CLI exit code 1: "), "{reason}");
    }

    mod cwd_provenance {
        use serial_test::serial;

        use super::{detect_git_head, detect_git_remote};
        use crate::test_helpers::{CwdGuard, fixture_git as git};

        #[test]
        #[serial]
        fn detect_git_remote_returns_url_when_origin_configured() {
            let dir = tempfile::tempdir().expect("tempdir");
            git(dir.path(), &["init"]);
            git(
                dir.path(),
                &[
                    "remote",
                    "add",
                    "origin",
                    "https://example.test/owner/repo.git",
                ],
            );
            let _cwd = CwdGuard::set(dir.path()).expect("cwd guard");
            assert_eq!(
                detect_git_remote().as_deref(),
                Some("https://example.test/owner/repo.git"),
                "should echo configured remote URL"
            );
        }

        #[test]
        #[serial]
        fn detect_git_remote_returns_none_in_fresh_repo() {
            let dir = tempfile::tempdir().expect("tempdir");
            git(dir.path(), &["init"]);
            let _cwd = CwdGuard::set(dir.path()).expect("cwd guard");
            assert!(
                detect_git_remote().is_none(),
                "fresh repo with no remote must return None"
            );
        }

        #[test]
        #[serial]
        fn detect_git_head_returns_sha_after_initial_commit() {
            let dir = tempfile::tempdir().expect("tempdir");
            git(dir.path(), &["init"]);
            std::fs::write(dir.path().join("f.txt"), b"hello").expect("write file");
            git(dir.path(), &["add", "."]);
            git(dir.path(), &["commit", "-m", "init"]);

            let _cwd = CwdGuard::set(dir.path()).expect("cwd guard");
            let sha = detect_git_head().expect("HEAD must be Some after initial commit");
            assert_eq!(sha.len(), 40, "HEAD SHA must be 40 hex chars: {sha}");
            assert!(
                sha.chars().all(|c| c.is_ascii_hexdigit()),
                "HEAD SHA must be hex: {sha}"
            );
        }

        #[test]
        #[serial]
        fn detect_git_head_returns_none_in_empty_repo() {
            let dir = tempfile::tempdir().expect("tempdir");
            git(dir.path(), &["init"]);
            let _cwd = CwdGuard::set(dir.path()).expect("cwd guard");
            assert!(
                detect_git_head().is_none(),
                "empty repo has no HEAD, must return None"
            );
        }
    }

    mod github_shorthand {
        use super::*;

        #[test]
        fn expands_owner_repo() {
            assert_eq!(
                expand_github_shorthand("acme/config"),
                "https://github.com/acme/config.git"
            );
        }

        #[test]
        fn expands_owner_repo_with_hyphens_and_digits() {
            assert_eq!(
                expand_github_shorthand("acme-corp7/dev-config2"),
                "https://github.com/acme-corp7/dev-config2.git"
            );
        }

        #[test]
        fn expands_repo_carrying_dots_without_doubling_git_suffix() {
            assert_eq!(
                expand_github_shorthand("acme/acme.github.io"),
                "https://github.com/acme/acme.github.io.git"
            );
            assert_eq!(
                expand_github_shorthand("acme/config.git"),
                "https://github.com/acme/config.git"
            );
            assert_eq!(
                expand_github_shorthand("acme/my_config"),
                "https://github.com/acme/my_config.git"
            );
        }

        #[test]
        fn passes_through_explicit_schemes() {
            for value in [
                "https://github.com/acme/config",
                "https://github.com/acme/config.git",
                "http://internal.host/acme/config",
                "ssh://git@github.com/acme/config.git",
                "git://github.com/acme/config",
                "file:///srv/git/config.git",
            ] {
                assert_eq!(expand_github_shorthand(value), value, "scheme: {value}");
            }
        }

        #[test]
        fn passes_through_scp_style_remotes() {
            for value in [
                "git@github.com:acme/config.git",
                "git@gitlab.example.com:acme/config.git",
                "deploy@10.0.0.5:srv/config.git",
            ] {
                assert_eq!(expand_github_shorthand(value), value, "scp: {value}");
            }
        }

        #[test]
        fn passes_through_host_shaped_values() {
            for value in [
                "gitlab.com/acme/config",
                "gitlab.com/config",
                "git.example.com/acme/config.git",
                "codeberg.org/acme/config",
                "localhost:3000/acme/config",
            ] {
                assert_eq!(expand_github_shorthand(value), value, "host: {value}");
            }
        }

        #[test]
        fn passes_through_path_shaped_values() {
            for value in [
                "/srv/config",
                "/srv/config.git",
                "./config",
                "../config",
                "~/config",
                "~/dev/config",
                r"C:\src\config",
                r"C:/src/config",
                r".\config",
                "config",
                "",
            ] {
                assert_eq!(expand_github_shorthand(value), value, "path: {value}");
            }
        }

        #[test]
        fn passes_through_values_that_are_not_two_segments() {
            for value in [
                "acme/config/extra",
                "acme//config",
                "acme/",
                "/config",
                "acme/config//modules/tmux",
            ] {
                assert_eq!(expand_github_shorthand(value), value, "segments: {value}");
            }
        }

        #[test]
        fn passes_through_dot_only_repo_stems() {
            for value in ["acme/..", "acme/.", "acme/...", "acme/..git"] {
                assert_eq!(expand_github_shorthand(value), value, "stem: {value}");
            }
        }

        #[test]
        fn passes_through_ref_and_query_suffixes() {
            for value in [
                "acme/config@v1.2.0",
                "acme/config?ref=dev",
                "acme/config#main",
                "acme/con fig",
            ] {
                assert_eq!(expand_github_shorthand(value), value, "suffix: {value}");
            }
        }

        #[test]
        fn expansion_is_idempotent() {
            let once = expand_github_shorthand("acme/config").into_owned();
            assert_eq!(expand_github_shorthand(&once), once);
        }

        #[test]
        fn pass_through_does_not_allocate() {
            assert!(matches!(
                expand_github_shorthand("https://github.com/acme/config.git"),
                std::borrow::Cow::Borrowed(_)
            ));
        }
    }

    mod repo_reference {
        use super::*;
        use crate::test_helpers::CwdGuard;

        #[test]
        #[serial]
        fn expands_a_shorthand_that_names_nothing_on_disk() {
            let dir = tempfile::tempdir().expect("tempdir");
            let _cwd = CwdGuard::set(dir.path()).expect("cwd guard");
            assert_eq!(
                resolve_repo_reference("acme/config").unwrap(),
                "https://github.com/acme/config.git"
            );
        }

        #[test]
        #[serial]
        fn existing_relative_path_wins_over_shorthand() {
            let dir = tempfile::tempdir().expect("tempdir");
            let _cwd = CwdGuard::set(dir.path()).expect("cwd guard");
            fs::create_dir_all(dir.path().join("acme").join("config")).expect("create nested dir");
            assert_eq!(
                resolve_repo_reference("acme/config").unwrap(),
                "acme/config",
                "a relative path that exists must never become a GitHub URL"
            );
        }

        #[test]
        fn existing_absolute_path_wins_over_shorthand() {
            let dir = tempfile::tempdir().expect("tempdir");
            let nested = dir.path().join("acme").join("config");
            fs::create_dir_all(&nested).expect("create nested dir");
            let as_written = nested.to_string_lossy().into_owned();
            assert_eq!(resolve_repo_reference(&as_written).unwrap(), as_written);
        }

        #[cfg(unix)]
        #[test]
        #[serial]
        fn dangling_symlink_wins_over_shorthand() {
            let dir = tempfile::tempdir().expect("tempdir");
            let _cwd = CwdGuard::set(dir.path()).expect("cwd guard");
            fs::create_dir_all(dir.path().join("acme")).expect("create owner dir");
            std::os::unix::fs::symlink("nowhere", dir.path().join("acme").join("config"))
                .expect("plant dangling symlink");
            assert_eq!(
                resolve_repo_reference("acme/config").unwrap(),
                "acme/config",
                "a broken link is still an entry the user named; expanding it answers a \
                 local name with a remote repository"
            );
        }

        #[test]
        fn passes_through_full_urls() {
            for value in [
                "https://gitlab.example.com/acme/config.git",
                "git@github.com:acme/config.git",
                "gitlab.com/acme/config",
            ] {
                assert_eq!(
                    resolve_repo_reference(value).unwrap(),
                    value,
                    "value: {value}"
                );
            }
        }

        #[test]
        #[serial]
        fn resolution_is_idempotent() {
            let dir = tempfile::tempdir().expect("tempdir");
            let _cwd = CwdGuard::set(dir.path()).expect("cwd guard");
            let once = resolve_repo_reference("acme/config").unwrap().into_owned();
            assert_eq!(resolve_repo_reference(&once).unwrap(), once);
        }

        #[test]
        fn pass_through_does_not_allocate() {
            assert!(matches!(
                resolve_repo_reference("https://github.com/acme/config.git").unwrap(),
                std::borrow::Cow::Borrowed(_)
            ));
        }
    }
}
