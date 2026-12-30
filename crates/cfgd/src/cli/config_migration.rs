//! One-time macOS config-location migration prompt.
//!
//! The native macOS config location is `~/Library/Application Support/cfgd`, but
//! builds that used `~/.config/cfgd` left existing users' config there. Config
//! resolution keeps reading the legacy dir in place (never breaking), and this
//! module offers an interactive, one-time choice on the first TTY run after an
//! upgrade: move the dir to the native location, or keep it and persist
//! `XDG_CONFIG_HOME` so future shells resolve there explicitly.

use std::path::{Path, PathBuf};

use cfgd_core::PathDisplayExt;
use cfgd_core::output::{Printer, Role, collapse_to_subject_line};

/// `export` written to a POSIX (bash/zsh) rc. `$HOME` stays unexpanded so the
/// shell resolves it at source time and the line is portable across machines.
const XDG_EXPORT_LINE: &str = r#"export XDG_CONFIG_HOME="$HOME/.config""#;

/// fish equivalent (fish has its own assignment syntax and never reads POSIX rc
/// files).
const FISH_XDG_LINE: &str = r#"set -gx XDG_CONFIG_HOME "$HOME/.config""#;

/// Substring marking an existing `XDG_CONFIG_HOME` assignment, so a second
/// (possibly conflicting) one is never appended regardless of the exact
/// syntax the user already used.
// home-env-ok: the name written into the user's shell rc, read back via xdg_home_cfgd
const XDG_VAR_MARKER: &str = "XDG_CONFIG_HOME";

/// Sentinel filename recording that the user chose "keep ~/.config" on the macOS
/// config-location prompt. A state-dir migration sidecar artifact.
const MACOS_CONFIG_PINNED_SENTINEL: &str = "macos-config-pinned";

/// Offer the macOS config-location migration when applicable. Returns the new
/// config directory when the user chose to move (so the caller re-resolves the
/// config path), otherwise `None`.
///
/// No-op (returns `None`) when: not macOS; `XDG_CONFIG_HOME` or an explicit
/// `--config`/`CFGD_CONFIG` already pins the location; the user already chose
/// "keep" on a prior run (sentinel); there is no legacy dir to migrate; or the
/// session is non-interactive (`--yes`/`CFGD_YES`, no TTY, or structured `-o`
/// output) — in which case resolution keeps using the legacy dir in place and
/// the prompt fires on a later interactive run.
///
/// An error is a prompt interrupted with Ctrl-C, which moves and records
/// nothing.
pub fn maybe_migrate_macos_config(
    printer: &Printer,
    explicit_config: bool,
    assume_yes: bool,
) -> anyhow::Result<Option<PathBuf>> {
    // Behavior is macOS-only; the function compiles everywhere so it stays
    // type-checked in CI.
    if !cfg!(target_os = "macos") {
        return Ok(None);
    }
    if explicit_config || cfgd_core::xdg_home_cfgd(XDG_VAR_MARKER).is_some() || assume_yes {
        return Ok(None);
    }
    // A prior "keep" recorded the user's choice; don't re-prompt in shells whose
    // env predates the rc change.
    if pin_sentinel().is_some_and(|m| m.exists()) {
        return Ok(None);
    }

    // home-optional-ok: with no home there is no legacy ~/.config directory to move
    let Ok(home) = cfgd_core::home_dir() else {
        return Ok(None);
    };
    let Some((legacy, native)) = cfgd_core::macos_legacy_config_migration(&home) else {
        return Ok(None);
    };

    let move_opt = format!(
        "Move it to {}",
        cfgd_core::fold_home_in_text(&native.display_posix())
    );
    let keep_opt = "Keep it at ~/.config (set XDG_CONFIG_HOME in your shell config)".to_string();
    let options = vec![move_opt.clone(), keep_opt];
    let message = format!(
        "Your cfgd config is at {}, but the native macOS location is now {}. \
         How would you like to proceed?",
        cfgd_core::fold_home_in_text(&legacy.display_posix()),
        cfgd_core::fold_home_in_text(&native.display_posix()),
    );

    // Nobody to ask keeps the legacy dir in place for this run.
    let choice = match printer.prompt_select(&message, &options) {
        Err(_) if !printer.can_prompt() => return Ok(None),
        answer => answer?,
    };

    if *choice == move_opt {
        Ok(migrate_move(printer, &legacy, &native))
    } else {
        keep_at_dotconfig(printer, &home);
        Ok(None)
    }
}

/// Move the legacy config dir to the native location. Returns the native dir on
/// success (so the caller re-resolves), `None` on failure (the legacy dir stays
/// in place and is read as before).
fn migrate_move(printer: &Printer, legacy: &Path, native: &Path) -> Option<PathBuf> {
    match cfgd_core::move_dir(legacy, native) {
        Ok(()) => {
            printer.status_simple(
                Role::Ok,
                format!(
                    "Moved config to {}",
                    cfgd_core::fold_home_in_text(&native.display_posix())
                ),
            );
            Some(native.to_path_buf())
        }
        Err(e) => {
            printer.status_simple(
                Role::Warn,
                format!(
                    "Could not move config ({}); continuing from {}",
                    collapse_to_subject_line(&e),
                    cfgd_core::fold_home_in_text(&legacy.display_posix())
                ),
            );
            None
        }
    }
}

/// Keep config at `~/.config`: set `XDG_CONFIG_HOME` for the current process so
/// this run (and the re-prompt gate) resolve there, and persist it for future
/// shells.
fn keep_at_dotconfig(printer: &Printer, home: &Path) {
    keep_at_dotconfig_with(printer, home, |xdg| {
        // SAFETY: runs during single-threaded CLI startup — the only thread/runtime
        // sources (the `mcp` tokio arm and `Printer::run`) are unreachable before
        // this point, so there is no concurrent getenv to race.
        unsafe {
            std::env::set_var(XDG_VAR_MARKER, xdg);
        }
    });
}

/// [`keep_at_dotconfig`] with the write of `XDG_CONFIG_HOME` handed to
/// `export`, which receives the `~/.config` directory the variable is to name.
fn keep_at_dotconfig_with(printer: &Printer, home: &Path, export: impl FnOnce(&Path)) {
    let xdg = home.join(".config");
    export(&xdg);
    match persist_xdg_pin(home) {
        Ok(Some(rc)) => printer.status_simple(
            Role::Ok,
            format!(
                "Set XDG_CONFIG_HOME in {}",
                cfgd_core::fold_home_in_text(&rc.display_posix())
            ),
        ),
        Ok(None) => printer.note(
            "Set XDG_CONFIG_HOME for this session; add \
             `export XDG_CONFIG_HOME=\"$HOME/.config\"` to your shell config to persist it.",
        ),
        Err(e) => printer.status_simple(
            Role::Warn,
            format!(
                "Set XDG_CONFIG_HOME for this session, but could not update your shell config: {}",
                collapse_to_subject_line(&e)
            ),
        ),
    }
    // Record the choice so already-open shells (whose env predates the rc write)
    // don't re-prompt on their next cfgd run. Best-effort: never block keep on a
    // sentinel-write failure.
    if let Some(marker) = pin_sentinel() {
        let _ = cfgd_core::ensure_parent_dir(&marker);
        // unrecorded-write-ok: an empty marker in the state directory
        let _ = cfgd_core::atomic_write_str(&marker, "");
    }
}

/// Sentinel marking that the user chose "keep ~/.config" — lives in the state
/// dir (machine-local, never part of the git-synced config).
fn pin_sentinel() -> Option<PathBuf> {
    // home-optional-ok: the prompt it answers needs a home, so no state dir
    // means no prompt to remember
    cfgd_core::state::default_state_dir()
        .ok()
        .map(|d| d.join(MACOS_CONFIG_PINNED_SENTINEL))
}

/// rc target for persisting `XDG_CONFIG_HOME`, by shell family.
enum XdgRcTarget {
    /// POSIX `export` line into this file (bash/zsh).
    PosixExport(PathBuf),
    /// fish `set -gx` line into this file.
    Fish(PathBuf),
    /// Unrecognized shell — don't guess a file; the caller prints manual steps.
    None,
}

/// Persist `XDG_CONFIG_HOME=~/.config` to the user's shell config. Returns the
/// file it lives in (newly written or already present), or `None` when the shell
/// is unrecognized.
fn persist_xdg_pin(home: &Path) -> cfgd_core::errors::Result<Option<PathBuf>> {
    let shell = std::env::var("SHELL").unwrap_or_default();
    let name = Path::new(&shell).file_name().and_then(|n| n.to_str());
    match xdg_rc_target(home, name) {
        XdgRcTarget::PosixExport(rc) => {
            append_line_once(&rc, XDG_EXPORT_LINE, XDG_VAR_MARKER)?;
            Ok(Some(rc))
        }
        XdgRcTarget::Fish(rc) => {
            append_line_once(&rc, FISH_XDG_LINE, XDG_VAR_MARKER)?;
            Ok(Some(rc))
        }
        XdgRcTarget::None => Ok(None),
    }
}

/// Map a shell name to the file that makes an exported env var visible to **all**
/// of its future invocations (not just interactive ones):
/// - zsh → `~/.zshenv` (sourced by every zsh: interactive, login, scripts);
/// - bash → `~/.profile` (the shared login file; never create `.bash_profile`,
///   which would shadow `.profile`);
/// - fish → `~/.config/fish/conf.d/cfgd-xdg.fish`.
///
/// Mirrors the login/all-scope targeting in `reconciler::env_engine`; a direct
/// export is written rather than routing through `~/.cfgd.env` (which the env
/// engine regenerates wholesale from `spec.env`, and would clobber here).
// basename-ok: writes an rc file, classifies no recorded row
fn xdg_rc_target(home: &Path, shell_name: Option<&str>) -> XdgRcTarget {
    match shell_name {
        Some(s) if s.contains("zsh") => XdgRcTarget::PosixExport(home.join(".zshenv")),
        Some(s) if s.contains("bash") => XdgRcTarget::PosixExport(home.join(".profile")),
        Some(s) if s.contains("fish") => {
            XdgRcTarget::Fish(home.join(".config/fish/conf.d/cfgd-xdg.fish"))
        }
        _ => XdgRcTarget::None,
    }
}

/// Append `line` to `path` unless a non-comment line already assigns `var_marker`
/// (any syntax). Follows a symlinked rc (e.g. `~/.zshenv` → a dotfiles repo) so
/// the target file is updated in place and the link stays. Creates the file (and
/// parent dirs) when absent, and the file a dangling link names when its
/// directory exists. The rest of the file is kept byte for byte, and one that
/// cannot be read, or written in place, is left as it is.
fn append_line_once(path: &Path, line: &str, var_marker: &str) -> cfgd_core::errors::Result<()> {
    let mut content = match std::fs::read(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        read => read.unwrap_or_default(),
    };
    let already = String::from_utf8_lossy(&content).lines().any(|l| {
        let t = l.trim_start();
        !t.starts_with('#') && t.contains(var_marker)
    });
    if already {
        return Ok(());
    }
    cfgd_core::reconciler::guard_rc_write(path, &content)?;
    if !content.is_empty() && !content.ends_with(b"\n") {
        content.push(b'\n');
    }
    content.extend_from_slice(line.as_bytes());
    content.push(b'\n');
    cfgd_core::ensure_parent_dir(path)?;
    // The resolved write replaces a link that names no file, so give it one.
    let created = create_link_target(path)?;
    if let Err(e) = cfgd_core::write_recorded_resolved(path, &content) {
        if let Some(created) = created {
            // The write error is the one to report, even if this fails too.
            let _ = std::fs::remove_file(created);
        }
        return Err(e.into());
    }
    Ok(())
}

/// Create the empty file the dangling link at `path` leads to, through any links
/// in between, and return its path. `None` when `path` is no dangling link.
fn create_link_target(path: &Path) -> std::io::Result<Option<PathBuf>> {
    if !path.is_symlink() || path.try_exists()? {
        return Ok(None);
    }
    let mut target = path.to_path_buf();
    while let Ok(next) = std::fs::read_link(&target) {
        target = target.parent().unwrap_or(Path::new("")).join(next);
    }
    // The atomic write would make a missing directory wherever the link points.
    if let Some(dir) = target.parent() {
        std::fs::metadata(dir)?;
    }
    // unrecorded-write-ok: empty until the recorded write that comes next
    cfgd_core::atomic_write(&target, b"")?;
    Ok(Some(target))
}

/// Silently migrate a legacy combined data dir (state DB + `sources/` cache) to
/// the split state and cache roots. A no-op when no home is resolvable or the
/// new roots can't be resolved. Runs on every startup (idempotent); the heavy
/// lifting and all output live in `migrate_legacy_data_dirs_at`.
pub fn migrate_legacy_data_dirs(printer: &Printer) {
    let Some(legacy) = cfgd_core::legacy_data_dir() else {
        return;
    };
    // home-optional-ok: the legacy directory resolved, so the new roots can
    // only fail on an unusable XDG override, which the run's own state open
    // reports
    let Ok(new_state) = cfgd_core::state::default_state_dir() else {
        return;
    };
    // home-optional-ok: the same, for the cache root the run's own cache resolution reports
    let Ok(new_sources) = cfgd_core::default_cache_dir().map(|c| c.join("sources")) else {
        return;
    };
    migrate_legacy_data_dirs_at(printer, &legacy, &new_state, &new_sources);
}

/// Per-artifact migration of the allowlisted state files and the `sources/`
/// cache from `legacy` into `new_state` / `new_sources`.
///
/// Only the named state artifacts and the `sources/` subdir are moved — never a
/// whole-dir move — because the legacy data dir is shared (it also holds config
/// and modules on macOS). Every step is best-effort and never clobbers an
/// existing destination, so a partial earlier run resumes cleanly.
fn migrate_legacy_data_dirs_at(
    printer: &Printer,
    legacy: &Path,
    new_state: &Path,
    new_sources: &Path,
) {
    match cfgd_core::state::migrate_state_db(legacy, new_state) {
        Ok(true) => printer.status_simple(
            Role::Info,
            format!(
                "Migrated state database to {}",
                cfgd_core::fold_home_in_text(&new_state.display_posix())
            ),
        ),
        Ok(false) => {}
        Err(e) => printer.status_simple(
            Role::Warn,
            format!(
                "Could not migrate state database ({}); continuing",
                collapse_to_subject_line(&e)
            ),
        ),
    }

    for name in [
        cfgd_core::state::PENDING_CONFIG_FILENAME,
        cfgd_core::server_client::DEVICE_CREDENTIAL_FILENAME,
        MACOS_CONFIG_PINNED_SENTINEL,
    ] {
        migrate_state_file(printer, legacy, new_state, name);
    }
    // The device credential is sensitive: once it is in the destination dir,
    // only its owner may read it. Unix closes the directory; Windows restricts
    // the file, which kept the access list its old directory gave it.
    let credential = new_state.join(cfgd_core::server_client::DEVICE_CREDENTIAL_FILENAME);
    if credential.exists() {
        let private: &Path = if cfg!(windows) {
            &credential
        } else {
            new_state
        };
        // No-follow: the state dir sits under a HOME the invoking user owns, so
        // a path-based chmod here lands on whatever a link they put in its place
        // resolves to once the migration runs under `sudo`. A refusal is
        // reported rather than dropped, because something replaced the directory
        // the credential was just moved into.
        if let Err(e) = cfgd_core::restrict_to_owner(private) {
            printer.status_simple(
                Role::Warn,
                cfgd_core::fold_home_in_text(&format!(
                    "Could not restrict {} to owner-only access: {e}",
                    private.posix()
                )),
            );
        }
    }

    let legacy_sources = legacy.join("sources");
    if legacy_sources.is_dir() && !new_sources.exists() {
        match cfgd_core::move_dir(&legacy_sources, new_sources) {
            Ok(()) => printer.status_simple(
                Role::Info,
                format!(
                    "Migrated sources cache to {}",
                    cfgd_core::fold_home_in_text(&new_sources.display_posix())
                ),
            ),
            Err(e) => printer.status_simple(
                Role::Warn,
                format!(
                    "Could not migrate sources cache ({}); continuing",
                    collapse_to_subject_line(&e)
                ),
            ),
        }
    }

    // Non-recursive: succeeds only when the legacy dir is now empty (the Linux
    // case where it held only state + sources). On macOS/Windows it still holds
    // config/modules, so this fails and is ignored — never a recursive delete.
    let _ = std::fs::remove_dir(legacy);
}

/// Move a single allowlisted state file from `legacy` to `new_state` when it is
/// present at the source and absent at the destination. Best-effort: a failure
/// warns and continues rather than aborting the whole migration.
fn migrate_state_file(printer: &Printer, legacy: &Path, new_state: &Path, name: &str) {
    let src = legacy.join(name);
    let dst = new_state.join(name);
    if !src.exists() || dst.exists() {
        return;
    }
    if let Err(e) = std::fs::create_dir_all(new_state) {
        printer.status_simple(
            Role::Warn,
            format!(
                "Could not migrate {name} ({}); continuing",
                collapse_to_subject_line(&e)
            ),
        );
        return;
    }
    match cfgd_core::move_file(&src, &dst) {
        Ok(()) => printer.status_simple(
            Role::Info,
            format!(
                "Migrated {name} to {}",
                cfgd_core::fold_home_in_text(&dst.display_posix())
            ),
        ),
        Err(e) => printer.status_simple(
            Role::Warn,
            format!(
                "Could not migrate {name} ({}); continuing",
                collapse_to_subject_line(&e)
            ),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdg_rc_target_picks_all_context_file_per_shell() {
        let home = Path::new("/home/u");
        assert!(matches!(
            xdg_rc_target(home, Some("zsh")),
            XdgRcTarget::PosixExport(p) if p == home.join(".zshenv")
        ));
        assert!(matches!(
            xdg_rc_target(home, Some("bash")),
            XdgRcTarget::PosixExport(p) if p == home.join(".profile")
        ));
        assert!(matches!(
            xdg_rc_target(home, Some("fish")),
            XdgRcTarget::Fish(p) if p == home.join(".config/fish/conf.d/cfgd-xdg.fish")
        ));
        // Unknown / missing shell → no guess.
        assert!(matches!(xdg_rc_target(home, Some("nu")), XdgRcTarget::None));
        assert!(matches!(xdg_rc_target(home, None), XdgRcTarget::None));
    }

    #[test]
    fn append_line_once_creates_then_dedups() {
        let tmp = tempfile::tempdir().unwrap();
        let rc = tmp.path().join(".zshenv");
        append_line_once(&rc, XDG_EXPORT_LINE, XDG_VAR_MARKER).unwrap();
        // Second call is a no-op — assignment already present.
        append_line_once(&rc, XDG_EXPORT_LINE, XDG_VAR_MARKER).unwrap();
        let body = std::fs::read_to_string(&rc).unwrap();
        assert_eq!(body.matches("XDG_CONFIG_HOME").count(), 1);
        assert!(body.ends_with('\n'));
    }

    #[test]
    fn append_line_once_dedups_on_any_assignment_syntax() {
        let tmp = tempfile::tempdir().unwrap();
        let rc = tmp.path().join(".zshenv");
        // User already has a differently-quoted assignment; don't add a second.
        std::fs::write(&rc, "export XDG_CONFIG_HOME=$HOME/.config\n").unwrap();
        append_line_once(&rc, XDG_EXPORT_LINE, XDG_VAR_MARKER).unwrap();
        let body = std::fs::read_to_string(&rc).unwrap();
        assert_eq!(body.matches("XDG_CONFIG_HOME").count(), 1);
    }

    #[test]
    fn append_line_once_ignores_commented_assignment() {
        let tmp = tempfile::tempdir().unwrap();
        let rc = tmp.path().join(".zshenv");
        std::fs::write(&rc, "# export XDG_CONFIG_HOME=/somewhere\n").unwrap();
        append_line_once(&rc, XDG_EXPORT_LINE, XDG_VAR_MARKER).unwrap();
        let body = std::fs::read_to_string(&rc).unwrap();
        // The commented line doesn't count — a real export is added.
        assert!(body.contains(XDG_EXPORT_LINE));
    }

    #[test]
    fn append_line_once_preserves_existing_and_adds_newline() {
        let tmp = tempfile::tempdir().unwrap();
        let rc = tmp.path().join(".profile");
        std::fs::write(&rc, "alias ll='ls -la'").unwrap(); // no trailing newline
        append_line_once(&rc, XDG_EXPORT_LINE, XDG_VAR_MARKER).unwrap();
        let body = std::fs::read_to_string(&rc).unwrap();
        assert_eq!(body, format!("alias ll='ls -la'\n{XDG_EXPORT_LINE}\n"));
    }

    /// The next backup ahead of an apply can tell the line from an edit, and every
    /// byte around it is the user's.
    #[test]
    fn append_line_once_records_its_write_and_keeps_every_other_byte() {
        let tmp = tempfile::tempdir().unwrap();
        let rc = tmp.path().join(".profile");
        std::fs::write(&rc, b"NAME=\xe9\n").unwrap();

        append_line_once(&rc, XDG_EXPORT_LINE, XDG_VAR_MARKER).unwrap();

        let held = std::fs::read(&rc).unwrap();
        let line = format!("{XDG_EXPORT_LINE}\n");
        assert_eq!(held, [b"NAME=\xe9\n", line.as_bytes()].concat());
        let db = tmp.path().join("state.db");
        drop(StateStore::open(&db).unwrap());
        let written = StateStore::open(&db).unwrap().written_file(&rc).unwrap();
        assert_eq!(
            written.and_then(|file| file.hash),
            Some(cfgd_core::sha256_hex(&held))
        );
    }

    #[cfg(unix)]
    #[test]
    fn append_line_once_follows_symlinked_rc_without_replacing_link() {
        // ~/.zshenv is often a symlink into a dotfiles repo; appending must edit
        // the real file and leave the symlink intact.
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("dotfiles").join("zshenv");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::write(&real, "# dotfiles zshenv\n").unwrap();
        let link = tmp.path().join(".zshenv");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        append_line_once(&link, XDG_EXPORT_LINE, XDG_VAR_MARKER).unwrap();

        // The link is still a symlink, and the export landed in the real file.
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        assert!(
            std::fs::read_to_string(&real)
                .unwrap()
                .contains(XDG_EXPORT_LINE)
        );
    }

    /// A dotfiles repo can link an rc file before it has one, here through a
    /// second link. A backup unit names the file by the link.
    #[cfg(unix)]
    #[test]
    fn append_line_once_creates_the_file_a_dangling_rc_link_names() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("dotfiles");
        std::fs::create_dir(&repo).unwrap();
        let link = tmp.path().join(".zshenv");
        std::os::unix::fs::symlink("dotfiles/current", &link).unwrap();
        std::os::unix::fs::symlink("zshenv", repo.join("current")).unwrap();

        append_line_once(&link, XDG_EXPORT_LINE, XDG_VAR_MARKER).unwrap();

        assert!(link.is_symlink() && repo.join("current").is_symlink());
        let held = std::fs::read_to_string(repo.join("zshenv")).unwrap();
        assert_eq!(held, format!("{XDG_EXPORT_LINE}\n"));
        let db = tmp.path().join("state.db");
        drop(StateStore::open(&db).unwrap());
        let written = StateStore::open(&db).unwrap().written_file(&link).unwrap();
        assert_eq!(
            written.and_then(|file| file.hash),
            Some(cfgd_core::sha256_hex(held.as_bytes()))
        );
    }

    /// The link alone does not get directories made for it, and stays as it was.
    #[cfg(unix)]
    #[test]
    fn append_line_once_leaves_a_link_into_a_missing_directory_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let link = tmp.path().join(".zshenv");
        std::os::unix::fs::symlink("dotfiles/zshenv", &link).unwrap();

        let err = append_line_once(&link, XDG_EXPORT_LINE, XDG_VAR_MARKER).unwrap_err();

        assert!(
            matches!(&err, cfgd_core::errors::CfgdError::Io(e)
                if e.kind() == std::io::ErrorKind::NotFound),
            "{err}"
        );
        assert!(link.is_symlink() && !tmp.path().join("dotfiles").exists());
    }

    /// The write is a rename, which the mode of the file does not stop.
    #[cfg(unix)]
    #[test]
    #[serial]
    fn a_read_only_rc_file_is_left_alone_and_the_warning_says_so() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let _shell = EnvVarGuard::set("SHELL", "/bin/zsh");
        let rc = tmp.path().join(".zshenv");
        std::fs::write(&rc, "mine=1\n").unwrap();
        cfgd_core::set_file_permissions(&rc, 0o444).unwrap();

        append_line_once(&rc, XDG_EXPORT_LINE, XDG_VAR_MARKER).unwrap_err();
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        keep_at_dotconfig_with(&printer, tmp.path(), |_| {});

        assert_eq!(std::fs::read_to_string(&rc).unwrap(), "mine=1\n");
        let mode = std::fs::metadata(&rc).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o444);
        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            out.contains("could not update your shell config") && out.contains("read-only"),
            "{out}"
        );
    }

    /// The rename would succeed in a home the user owns, and the file would become
    /// theirs. The kernel keeps a file system user for each thread, so one thread
    /// can write as somebody else.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_rc_file_another_user_owns_is_left_alone_as_root() {
        if !cfgd_core::is_root() {
            return;
        }
        use std::os::unix::fs::{MetadataExt, chown};
        const SOMEONE_ELSE: u32 = 12345;
        let tmp = tempfile::tempdir().unwrap();
        chown(tmp.path(), Some(SOMEONE_ELSE), Some(SOMEONE_ELSE)).unwrap();
        let rc = tmp.path().join(".zshenv");
        std::fs::write(&rc, "mine=1\n").unwrap();
        cfgd_core::set_file_permissions(&rc, 0o644).unwrap();

        let err = std::thread::scope(|threads| {
            let as_someone_else = threads.spawn(|| {
                // SAFETY: setfsuid(2) reads no memory and changes this thread alone.
                unsafe { libc::setfsuid(SOMEONE_ELSE) };
                std::fs::write(tmp.path().join("theirs"), "").unwrap();
                append_line_once(&rc, XDG_EXPORT_LINE, XDG_VAR_MARKER)
            });
            as_someone_else.join().unwrap().unwrap_err()
        });

        assert!(err.to_string().contains("cannot open the file"), "{err}");
        assert_eq!(std::fs::read_to_string(&rc).unwrap(), "mine=1\n");
        assert_eq!(std::fs::metadata(&rc).unwrap().uid(), 0);
        let theirs = std::fs::metadata(tmp.path().join("theirs")).unwrap();
        assert_eq!(theirs.uid(), SOMEONE_ELSE, "the thread wrote as that user");
    }

    // --- persist_xdg_pin ---

    use cfgd_core::output::{Printer, Verbosity};
    use cfgd_core::state::StateStore;
    use cfgd_core::test_helpers::EnvVarGuard;
    use serial_test::serial;

    #[test]
    #[serial]
    fn persist_xdg_pin_zsh_writes_zshenv_with_export() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let _shell = EnvVarGuard::set("SHELL", "/bin/zsh");

        let result = persist_xdg_pin(home).unwrap();

        assert_eq!(result, Some(home.join(".zshenv")));
        let body = std::fs::read_to_string(home.join(".zshenv")).unwrap();
        assert!(
            body.contains(r#"export XDG_CONFIG_HOME="$HOME/.config""#),
            "zshenv must contain the POSIX export line, got:\n{body}"
        );
    }

    #[test]
    #[serial]
    fn persist_xdg_pin_fish_writes_confd_file_with_set_gx() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let _shell = EnvVarGuard::set("SHELL", "/usr/bin/fish");

        let result = persist_xdg_pin(home).unwrap();

        let expected_rc = home.join(".config/fish/conf.d/cfgd-xdg.fish");
        assert_eq!(result, Some(expected_rc.clone()));
        let body = std::fs::read_to_string(&expected_rc).unwrap();
        assert!(
            body.contains(r#"set -gx XDG_CONFIG_HOME "$HOME/.config""#),
            "fish rc must contain the set -gx line, got:\n{body}"
        );
    }

    #[test]
    #[serial]
    fn persist_xdg_pin_unknown_shell_returns_none() {
        let tmp = tempfile::tempdir().unwrap();
        let _shell = EnvVarGuard::set("SHELL", "/usr/bin/nu");

        let result = persist_xdg_pin(tmp.path()).unwrap();
        assert_eq!(result, None, "unrecognized shell must return None");
    }

    // --- migrate_move ---

    #[test]
    fn migrate_move_success_emits_status_and_returns_native() {
        let tmp = tempfile::tempdir().unwrap();
        let legacy = tmp.path().join("legacy");
        let native = tmp.path().join("native");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("cfgd.yaml"), b"apiVersion: cfgd.io/v1alpha1").unwrap();

        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        let result = migrate_move(&printer, &legacy, &native);

        assert_eq!(
            result,
            Some(native.clone()),
            "must return the native path on success"
        );
        assert!(
            native.join("cfgd.yaml").exists(),
            "file must have moved to native dir"
        );
        assert!(
            !legacy.exists(),
            "legacy dir must no longer exist after move"
        );

        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            out.lines().any(|l| l.contains("Moved config to")),
            "output must contain 'Moved config to', got:\n{out}"
        );
    }

    #[test]
    fn migrate_move_failure_emits_warning_and_returns_none() {
        let tmp = tempfile::tempdir().unwrap();
        let legacy = tmp.path().join("legacy");
        // native already exists as a file — rename-over-existing fails on
        // cross-device or non-empty-dir scenarios; a non-empty directory at the
        // destination causes the OS move to fail reliably.
        let native = tmp.path().join("native");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("cfgd.yaml"), b"x").unwrap();
        // Pre-create native with a child so rename fails (can't merge dirs).
        std::fs::create_dir_all(native.join("existing")).unwrap();

        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        let result = migrate_move(&printer, &legacy, &native);

        assert_eq!(result, None, "must return None on failure");
        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            out.lines().any(|l| l.contains("Could not move config")),
            "output must contain 'Could not move config', got:\n{out}"
        );
    }

    // --- keep_at_dotconfig ---

    #[test]
    #[serial]
    fn keep_at_dotconfig_sets_env_writes_rc_and_creates_sentinel() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();

        // Route the state dir (for pin_sentinel) and shell rc into the tempdir.
        let state_dir = tmp.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let _state = cfgd_core::with_test_dir_env(
            cfgd_core::CFGD_STATE_DIR_ENV,
            Some(state_dir.to_str().unwrap()),
        );
        let _shell = EnvVarGuard::set("SHELL", "/bin/zsh");

        let (printer, _buf) = Printer::for_test_at(Verbosity::Normal);
        let mut exported = None;
        keep_at_dotconfig_with(&printer, home, |xdg| exported = Some(xdg.to_path_buf()));

        assert_eq!(
            exported,
            Some(home.join(".config")),
            "XDG_CONFIG_HOME must be exported as <home>/.config"
        );

        // The zshenv rc must contain the export line.
        let zshenv = home.join(".zshenv");
        assert!(zshenv.exists(), ".zshenv must have been created");
        let body = std::fs::read_to_string(&zshenv).unwrap();
        assert!(
            body.contains(r#"export XDG_CONFIG_HOME="$HOME/.config""#),
            ".zshenv must contain the export, got:\n{body}"
        );

        // The pin sentinel must exist under the state dir.
        let sentinel = state_dir.join(MACOS_CONFIG_PINNED_SENTINEL);
        assert!(
            sentinel.exists(),
            "pin sentinel must exist at {}",
            sentinel.display()
        );
    }

    // --- migrate_legacy_data_dirs (outer resolver) ---

    #[test]
    fn migrate_legacy_data_dirs_no_op_when_no_legacy_dir() {
        let tmp = tempfile::tempdir().unwrap();
        // with_test_home_guard routes legacy_data_dir() → <home>/.local/share/cfgd
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        // Route state + cache to the same tempdir so default_state_dir / default_cache_dir
        // don't touch the real machine.
        let state_dir = tmp.path().join("state");
        let cache_dir = tmp.path().join("cache");
        let _state = cfgd_core::with_test_dir_env(
            cfgd_core::CFGD_STATE_DIR_ENV,
            Some(state_dir.to_str().unwrap()),
        );
        let _cache = cfgd_core::with_test_dir_env(
            cfgd_core::CFGD_CACHE_DIR_ENV,
            Some(cache_dir.to_str().unwrap()),
        );

        // The legacy dir does NOT exist — this is the clean no-op path.
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        migrate_legacy_data_dirs(&printer);

        let out = cfgd_core::test_helpers::captured_text(&buf);
        // No "Migrated" lines should appear — the outer resolver early-returned.
        assert!(
            !out.contains("Migrated"),
            "no migration output expected when legacy dir is absent, got:\n{out}"
        );
        // State and cache dirs must not have been created either (nothing to do).
        assert!(!state_dir.exists(), "state dir must not have been created");
        assert!(!cache_dir.exists(), "cache dir must not have been created");
    }

    // --- migrate_legacy_data_dirs_at ---

    /// Seed a legacy data dir with a schema-bearing state DB and the allowlisted
    /// sidecar artifacts plus a `sources/foo/bar` cache tree.
    fn seed_legacy(legacy: &Path) {
        {
            let store = StateStore::open_in_dir(legacy).unwrap();
            store
                .record_apply("default", "h", cfgd_core::state::ApplyStatus::Success, None)
                .unwrap();
        }
        std::fs::write(
            legacy.join(cfgd_core::server_client::DEVICE_CREDENTIAL_FILENAME),
            b"{\"id\":\"x\"}",
        )
        .unwrap();
        std::fs::write(
            legacy.join(cfgd_core::state::PENDING_CONFIG_FILENAME),
            b"{}",
        )
        .unwrap();
        let nested = legacy.join("sources").join("foo");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("bar"), b"clone").unwrap();
    }

    #[test]
    fn migrates_all_allowlisted_artifacts() {
        let legacy_t = tempfile::tempdir().unwrap();
        let roots = tempfile::tempdir().unwrap();
        let legacy = legacy_t.path();
        let new_state = roots.path().join("state");
        let new_sources = roots.path().join("cache").join("sources");
        seed_legacy(legacy);

        // Normal verbosity so the success Info lines render and can be asserted.
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        migrate_legacy_data_dirs_at(&printer, legacy, &new_state, &new_sources);

        // State DB reopens at the new location.
        let store = StateStore::open_in_dir(&new_state).unwrap();
        assert!(store.last_apply().unwrap().is_some());
        assert!(
            new_state
                .join(cfgd_core::server_client::DEVICE_CREDENTIAL_FILENAME)
                .exists()
        );
        assert!(
            new_state
                .join(cfgd_core::state::PENDING_CONFIG_FILENAME)
                .exists()
        );
        assert!(new_sources.join("foo").join("bar").exists());

        // Originals moved away.
        assert!(
            !legacy
                .join(cfgd_core::server_client::DEVICE_CREDENTIAL_FILENAME)
                .exists()
        );
        assert!(
            !legacy
                .join(cfgd_core::state::PENDING_CONFIG_FILENAME)
                .exists()
        );
        assert!(!legacy.join("sources").exists());
        assert!(!legacy.join(cfgd_core::state::STATE_DB_FILENAME).exists());

        // The credential is sensitive: its destination dir is locked to 0700.
        #[cfg(unix)]
        {
            let meta = std::fs::metadata(&new_state).unwrap();
            assert_eq!(
                cfgd_core::file_permissions_mode(&meta),
                Some(0o700),
                "new state dir must be 0700 after migrating the device credential"
            );
        }
        #[cfg(windows)]
        assert!(cfgd_core::test_helpers::only_its_owner_reads(
            &new_state.join(cfgd_core::server_client::DEVICE_CREDENTIAL_FILENAME)
        ));

        // The success line reads as a full sentence ending in the new state path,
        // not merely a substring — the human-facing status shape is load-bearing.
        let out = cfgd_core::test_helpers::captured_text(&buf);
        // The slot folds the home directory, and a Windows temp dir lies under
        // the home, so an unfolded expectation matches nothing there.
        let expected = format!(
            "Migrated state database to {}",
            cfgd_core::fold_home_in_text(&new_state.display_posix())
        );
        let matched = out.lines().any(|l| l.trim_end().ends_with(&expected));
        assert!(
            matched,
            "expected a status line ending in {expected:?}, got:\n{out}"
        );
    }

    #[test]
    fn is_idempotent_on_second_run() {
        let legacy_t = tempfile::tempdir().unwrap();
        let roots = tempfile::tempdir().unwrap();
        let legacy = legacy_t.path();
        let new_state = roots.path().join("state");
        let new_sources = roots.path().join("cache").join("sources");
        seed_legacy(legacy);

        let (printer, _buf) = Printer::for_test_at(Verbosity::Quiet);
        migrate_legacy_data_dirs_at(&printer, legacy, &new_state, &new_sources);
        // Second run must not panic and must leave everything in place.
        migrate_legacy_data_dirs_at(&printer, legacy, &new_state, &new_sources);

        assert!(new_state.join(cfgd_core::state::STATE_DB_FILENAME).exists());
        assert!(new_sources.join("foo").join("bar").exists());
        let store = StateStore::open_in_dir(&new_state).unwrap();
        assert!(store.last_apply().unwrap().is_some());
    }

    #[test]
    fn never_clobbers_existing_new_state_db() {
        let legacy_t = tempfile::tempdir().unwrap();
        let roots = tempfile::tempdir().unwrap();
        let legacy = legacy_t.path();
        let new_state = roots.path().join("state");
        let new_sources = roots.path().join("cache").join("sources");
        std::fs::create_dir_all(&new_state).unwrap();
        let new_db = new_state.join(cfgd_core::state::STATE_DB_FILENAME);
        std::fs::write(&new_db, b"KEEP-ME").unwrap();
        seed_legacy(legacy);

        let (printer, _buf) = Printer::for_test_at(Verbosity::Quiet);
        migrate_legacy_data_dirs_at(&printer, legacy, &new_state, &new_sources);

        assert_eq!(std::fs::read(&new_db).unwrap(), b"KEEP-ME");
        assert!(
            legacy.join(cfgd_core::state::STATE_DB_FILENAME).exists(),
            "legacy DB stays put when the new DB already exists"
        );
    }

    #[test]
    fn never_sweeps_non_allowlisted_config_file() {
        let legacy_t = tempfile::tempdir().unwrap();
        let roots = tempfile::tempdir().unwrap();
        let legacy = legacy_t.path();
        let new_state = roots.path().join("state");
        let new_sources = roots.path().join("cache").join("sources");
        seed_legacy(legacy);
        // A config file shares the legacy dir on macOS — it must never move.
        let config = legacy.join("cfgd.yaml");
        std::fs::write(&config, b"apiVersion: cfgd.io/v1alpha1").unwrap();

        let (printer, _buf) = Printer::for_test_at(Verbosity::Quiet);
        migrate_legacy_data_dirs_at(&printer, legacy, &new_state, &new_sources);

        assert!(config.exists(), "config file must remain at legacy");
        assert!(!new_state.join("cfgd.yaml").exists());
    }
}
