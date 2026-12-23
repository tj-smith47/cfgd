use cfgd_core::PathDisplayExt;
use cfgd_core::output::Role;
use tracing::warn;

use super::*;

/// Where a declared module's files are deployed. Empty when nothing declares
/// `module_name`, or it is locked and the cache does not hold it.
///
/// A module that does not load is the inner error: with its file unreadable its
/// targets are unknown, which a caller has to tell apart from a module with
/// none. The outer error is every other failure (the `modules/` listing, the
/// lockfile, a `~/` target with no home), which stops the command.
pub(crate) fn collect_module_file_targets(
    module_name: &str,
    config_dir: &Path,
    cache_over: Option<&Path>,
    scope: cfgd_core::Scope,
) -> cfgd_core::errors::Result<cfgd_core::errors::Result<Vec<PathBuf>>> {
    // home-optional-ok: a cache with no location holds no cached module to read targets from
    let cache_base = module_cache_dir_for(cache_over, scope).ok();
    let declared = modules::DeclaredModules::open(config_dir, cache_base.as_deref(), &[])?;
    let module = match declared.load_cached(module_name) {
        Ok(Some(module)) => module,
        Ok(None) => return Ok(Ok(Vec::new())),
        Err(e) => return Ok(Err(e)),
    };
    let targets = module
        .spec
        .files
        .iter()
        .map(|f| cfgd_core::expand_tilde(&PathBuf::from(&f.target), cfgd_core::FILE_TARGET_ROLE))
        .collect::<std::result::Result<_, _>>()?;
    Ok(Ok(targets))
}

/// Restore (or remove) each deployed file during module cleanup, routing
/// through the shared reconciler restore path so `existed`/content/symlink
/// semantics stay identical to the `rollback` command.
///
/// For a path with a recorded backup, the restore outcome drives the status
/// line; with no backup, the deployed file is simply removed. Status lines
/// render inside `section`; restore-path warnings go through `printer`.
pub(crate) fn restore_or_remove_deployed_files(
    paths: &[&str],
    state: &cfgd_core::state::StateStore,
    section: &cfgd_core::output::section_guard::SectionGuard<'_>,
    printer: &cfgd_core::output::Printer,
) {
    for file_path in paths {
        let path = Path::new(file_path);
        if let Ok(Some(backup)) = state.latest_backup_for_path(file_path) {
            match cfgd_core::reconciler::restore_file_from_backup(path, &backup, printer) {
                cfgd_core::reconciler::RestoreOutcome::Restored => {
                    section.status(Role::Ok, "Restored").qualifier(*file_path);
                }
                cfgd_core::reconciler::RestoreOutcome::Removed => {
                    section.status(Role::Ok, "Removed").qualifier(*file_path);
                }
                // Skipped: target already matched, nothing to report.
                // Failed: a warning was already emitted by the restore path.
                cfgd_core::reconciler::RestoreOutcome::Skipped
                | cfgd_core::reconciler::RestoreOutcome::Failed => {}
            }
        } else if path.exists() || path.symlink_metadata().is_ok() {
            // No backup recorded — just remove the deployed file.
            if let Err(e) = std::fs::remove_file(path) {
                section
                    // name-row-ok: the row names the phase and reports no outcome
                    .status(Role::Warn, "rollback")
                    .qualifier(format!("failed to remove {file_path}: {e}"));
            } else {
                section.status(Role::Ok, "Removed").qualifier(*file_path);
            }
        }
    }
}

/// After removing a module, check if any of its file targets have `.cfgd-backup` files
/// and prompt the user to restore them.
pub(crate) fn prompt_restore_backups(
    targets: &[PathBuf],
    printer: &cfgd_core::output::Printer,
) -> anyhow::Result<()> {
    for target in targets {
        let backup_path = cfgd_backup_path(target, "");
        if backup_path.exists() {
            // Decline-on-IO-error is the safe default for an unattended path,
            // but the underlying failure is logged so it's not invisible.
            let confirmed = match printer.prompt_confirm(&format!(
                "Restore backup {} to {}?",
                cfgd_core::fold_home_in_text(&backup_path.posix().to_string()),
                cfgd_core::fold_home_in_text(&target.posix().to_string())
            )) {
                Ok(answer) => answer,
                Err(e) => {
                    warn!(
                        target = %target.posix(),
                        backup = %backup_path.posix(),
                        error = %e,
                        "prompt_restore_backups: prompt failed; declining restore"
                    );
                    false
                }
            };
            if confirmed {
                // Remove the cfgd-managed file/symlink if it exists
                if target.symlink_metadata().is_ok() {
                    std::fs::remove_file(target)?;
                }
                std::fs::rename(&backup_path, target)?;
                printer.status_simple(
                    Role::Ok,
                    format!(
                        "Restored {}",
                        cfgd_core::fold_home_in_text(&target.display_posix())
                    ),
                );
            }
        }
    }
    Ok(())
}
