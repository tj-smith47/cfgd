use std::collections::HashSet;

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
/// line; with no backup, the deployed file is simply removed. A copied
/// directory gives up the files cfgd wrote, those in `spared` excepted. Status
/// lines render inside `section`; restore-path warnings go through `printer`.
///
/// Returns the paths a delete or a restore failed on, one refused because a link
/// leads it elsewhere included: it can be finished once the link is gone. A file
/// left on purpose is not one of them.
pub(crate) fn restore_or_remove_deployed_files(
    paths: &[&str],
    spared: &HashSet<String>,
    own: &[PathBuf],
    state: &cfgd_core::state::StateStore,
    section: &cfgd_core::output::section_guard::SectionGuard<'_>,
    printer: &cfgd_core::output::Printer,
) -> Vec<String> {
    // The restore path warns through `printer` while the caller's section is open.
    let _inherit = printer.depth_inheritance();
    let mut failed = Vec::new();
    for file_path in paths {
        let path = Path::new(file_path);
        let shown = cfgd_core::fold_home_in_text(file_path);
        if let Err(e) = state.check_recorded_place(path, own) {
            failed.push(file_path.to_string());
            section
                .status(Role::Warn, "Left in place")
                .qualifier(shown.as_str())
                .detail(cfgd_core::output::collapse_to_subject_line(&e));
            continue;
        }
        if cfgd_core::reconciler::is_real_dir(path) {
            match cfgd_core::reconciler::withdraw_deployed_dir(state, path, spared, own, printer) {
                Ok(()) if path.exists() => {
                    section
                        .status(Role::Ok, "Removed cfgd's files from")
                        .qualifier(shown.as_str());
                }
                Ok(()) => {
                    section
                        .status(Role::Ok, "Removed")
                        .qualifier(shown.as_str());
                }
                Err(e) => {
                    if !is_not_cleared(&e) {
                        failed.push(file_path.to_string());
                    }
                    section
                        .status(Role::Warn, "Left in place")
                        .qualifier(shown.as_str())
                        .detail(cfgd_core::output::collapse_to_subject_line(&e));
                }
            }
            continue;
        }
        let displaced = match state.displaced_backup_for_path(file_path) {
            Ok(displaced) => displaced,
            Err(e) => {
                if !is_not_cleared(&e) {
                    failed.push(file_path.to_string());
                }
                section
                    .status(Role::Warn, "Left in place")
                    .qualifier(shown.as_str())
                    .detail(cfgd_core::output::collapse_to_subject_line(&e));
                continue;
            }
        };
        if let Some(backup) = displaced {
            match cfgd_core::reconciler::restore_file_from_backup(path, &backup, printer) {
                cfgd_core::reconciler::RestoreOutcome::Restored => {
                    section
                        .status(Role::Ok, "Restored")
                        .qualifier(shown.as_str());
                }
                cfgd_core::reconciler::RestoreOutcome::Removed => {
                    section
                        .status(Role::Ok, "Removed")
                        .qualifier(shown.as_str());
                }
                cfgd_core::reconciler::RestoreOutcome::Skipped if backup.oversized => {
                    section
                        .status(Role::Warn, "Left in place")
                        .qualifier(shown.as_str())
                        .detail("the file it replaced was too large to record");
                }
                // Skipped: target already matched, nothing to report.
                // Failed: a warning was already emitted by the restore path.
                cfgd_core::reconciler::RestoreOutcome::Skipped => {}
                cfgd_core::reconciler::RestoreOutcome::Failed => failed.push(file_path.to_string()),
            }
        } else if path.exists() || path.symlink_metadata().is_ok() {
            // No backup recorded — just remove the deployed file.
            if let Err(e) = cfgd_core::reconciler::remove_deployed_entry(path) {
                failed.push(file_path.to_string());
                section
                    // name-row-ok: the row names the phase and reports no outcome
                    .status(Role::Warn, "rollback")
                    .qualifier(format!("failed to remove {shown}: {e}"));
            } else {
                section
                    .status(Role::Ok, "Removed")
                    .qualifier(shown.as_str());
            }
        }
        // Files a directory held here before a link or file took its place. The
        // copy beside the target, when there is one, holds all of them.
        if path.symlink_metadata().is_err()
            && cfgd_backup_path(path, "").symlink_metadata().is_err()
            && let Err(e) =
                cfgd_core::reconciler::withdraw_deployed_dir(state, path, spared, own, printer)
        {
            if !is_not_cleared(&e) {
                failed.push(file_path.to_string());
            }
            section
                .status(Role::Warn, "Left in place")
                .qualifier(shown.as_str())
                .detail(cfgd_core::output::collapse_to_subject_line(&e));
        }
    }
    failed
}

/// Whether a path stays on purpose: a directory that holds files that are not
/// cfgd's, or a file whose original cfgd no longer knows. Running the command
/// again would change neither.
fn is_not_cleared(e: &cfgd_core::errors::CfgdError) -> bool {
    use cfgd_core::errors::{CfgdError, FileError, StateError};
    matches!(
        e,
        CfgdError::File(FileError::DirectoryNotCleared { .. })
            | CfgdError::State(StateError::OriginalUnknown { .. })
    )
}

/// Move the copy cfgd made beside `target` back over what it deployed there.
pub(crate) fn put_back_sidecar(
    sidecar: &Path,
    target: &Path,
    spared: &HashSet<String>,
    own: &[PathBuf],
    state: &cfgd_core::state::StateStore,
    printer: &cfgd_core::output::Printer,
) -> cfgd_core::errors::Result<()> {
    state.check_recorded_place(target, own)?;
    if cfgd_core::reconciler::is_real_dir(target) {
        cfgd_core::reconciler::withdraw_deployed_dir(state, target, spared, own, printer)?;
        // Still there, so it was the user's directory, holding its own files again.
        if target.exists() {
            cfgd_core::reconciler::remove_deployed_entry(target)?;
        }
    } else if cfgd_core::reconciler::is_real_dir(sidecar) && target.symlink_metadata().is_ok() {
        // A directory cannot be renamed over a link or a file.
        cfgd_core::reconciler::remove_deployed_entry(target)?;
    }
    Ok(std::fs::rename(sidecar, target)?)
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
/// and restore each one the user, or `--yes`, approves. The files in `spared` stay as they are.
pub(crate) fn prompt_restore_backups(
    targets: &[PathBuf],
    spared: &HashSet<String>,
    own: &[PathBuf],
    yes: bool,
    state: &cfgd_core::state::StateStore,
    printer: &cfgd_core::output::Printer,
) {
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
                let put_back = put_back_sidecar(&backup_path, target, spared, own, state, printer);
                if let Err(e) = put_back {
                    printer
                        .status(Role::Warn, format!("Left backup {shown} in place"))
                        .detail(cfgd_core::output::collapse_to_subject_line(&e));
                    continue;
                }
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
}
