use cfgd_core::PathDisplayExt;
use cfgd_core::output::Role;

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
        if let Ok(Some(backup)) = state.displaced_backup_for_path(file_path) {
            match cfgd_core::reconciler::restore_file_from_backup(path, &backup, printer) {
                cfgd_core::reconciler::RestoreOutcome::Restored => {
                    section.status(Role::Ok, "Restored").qualifier(*file_path);
                }
                cfgd_core::reconciler::RestoreOutcome::Removed => {
                    section.status(Role::Ok, "Removed").qualifier(*file_path);
                }
                cfgd_core::reconciler::RestoreOutcome::Skipped if backup.oversized => {
                    section
                        .status(Role::Warn, "Left in place")
                        .qualifier(*file_path)
                        .detail("the file it replaced was too large to record");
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

/// Why a question this command asks was not put to anybody.
pub(crate) const NOBODY_TO_ASK: &str =
    "it was not approved: `--yes` was not given and there is no terminal to ask at";

/// The answer to a yes/no question whose refusal the command carries on from:
/// `--yes` answers it, otherwise a person does. `None` means nobody was there to
/// ask, which the caller reports; an interrupted prompt is a no.
pub(crate) fn confirm_unless_unattended(
    yes: bool,
    question: &str,
    printer: &cfgd_core::output::Printer,
) -> Option<bool> {
    if yes {
        return Some(true);
    }
    if !printer.can_prompt() {
        return None;
    }
    Some(printer.prompt_confirm(question).unwrap_or(false))
}

/// After removing a module, check if any of its file targets have `.cfgd-backup` files
/// and restore each one the user, or `--yes`, approves.
pub(crate) fn prompt_restore_backups(
    targets: &[PathBuf],
    yes: bool,
    printer: &cfgd_core::output::Printer,
) -> anyhow::Result<()> {
    for target in targets {
        let backup_path = cfgd_backup_path(target, "");
        if backup_path.exists() {
            let shown = cfgd_core::fold_home_in_text(&backup_path.posix().to_string());
            let question = format!(
                "Restore backup {shown} to {}?",
                cfgd_core::fold_home_in_text(&target.posix().to_string())
            );
            let answer = confirm_unless_unattended(yes, &question, printer);
            if answer.is_none() {
                printer
                    .status(Role::Warn, format!("Left backup {shown} in place"))
                    .detail(NOBODY_TO_ASK);
            }
            if answer == Some(true) {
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
