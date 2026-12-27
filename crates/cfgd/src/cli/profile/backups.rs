use std::collections::HashSet;

use cfgd_core::PathDisplayExt;
use cfgd_core::output::Role;
use cfgd_core::reconciler::{KeptFile, TOO_LARGE_TO_RECORD};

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
/// left on purpose is added to `kept`.
pub(crate) fn restore_or_remove_deployed_files(
    paths: &[&str],
    spared: &HashSet<String>,
    own: &cfgd_core::reconciler::DeploySources,
    state: &cfgd_core::state::StateStore,
    section: &cfgd_core::output::section_guard::SectionGuard<'_>,
    printer: &cfgd_core::output::Printer,
    kept: &mut Vec<KeptFile>,
) -> Vec<String> {
    // The restore path warns through `printer` while the caller's section is open.
    let _inherit = printer.depth_inheritance();
    let mut failed = Vec::new();
    for file_path in paths {
        let path = Path::new(file_path);
        let shown = cfgd_core::fold_home_in_text(file_path);
        if let Err(e) = state.check_recorded_place(path, &own.sources) {
            failed.push(file_path.to_string());
            section
                .status(Role::Warn, "Left in place")
                .qualifier(shown.as_str())
                .detail(cfgd_core::output::collapse_to_subject_line(&e));
            continue;
        }
        if cfgd_core::reconciler::is_real_dir(path) {
            match cfgd_core::reconciler::withdraw_deployed_dir(
                state, path, spared, own, printer, kept,
            ) {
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
                    match is_not_cleared(&e) {
                        true => kept.push(KeptFile::new(*file_path, &e)),
                        false => failed.push(file_path.to_string()),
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
                match is_not_cleared(&e) {
                    true => kept.push(KeptFile::new(*file_path, &e)),
                    false => failed.push(file_path.to_string()),
                }
                section
                    .status(Role::Warn, "Left in place")
                    .qualifier(shown.as_str())
                    .detail(cfgd_core::output::collapse_to_subject_line(&e));
                continue;
            }
        };
        if let Some(backup) = displaced {
            match cfgd_core::reconciler::restore_recorded_file(state, own, &backup, printer) {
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
                cfgd_core::reconciler::RestoreOutcome::TooLarge => {
                    kept.push(KeptFile::new(*file_path, TOO_LARGE_TO_RECORD));
                    section
                        .status(Role::Warn, "Left in place")
                        .qualifier(shown.as_str())
                        .detail(TOO_LARGE_TO_RECORD);
                }
                cfgd_core::reconciler::RestoreOutcome::LinkAlone => {
                    kept.push(KeptFile::new(*file_path, TOO_LARGE_TO_RECORD));
                    section
                        .status(Role::Warn, "Restored the link alone")
                        .qualifier(shown.as_str())
                        .detail(TOO_LARGE_TO_RECORD);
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
            && let Err(e) = cfgd_core::reconciler::withdraw_deployed_dir(
                state, path, spared, own, printer, kept,
            )
        {
            match is_not_cleared(&e) {
                true => kept.push(KeptFile::new(*file_path, &e)),
                false => failed.push(file_path.to_string()),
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
    own: &cfgd_core::reconciler::DeploySources,
    state: &cfgd_core::state::StateStore,
    printer: &cfgd_core::output::Printer,
    kept: &mut Vec<KeptFile>,
) -> cfgd_core::errors::Result<()> {
    state.check_recorded_place(target, &own.sources)?;
    if cfgd_core::reconciler::is_real_dir(target) {
        let mut left = Vec::new();
        let cleared = cfgd_core::reconciler::withdraw_deployed_dir(
            state, target, spared, own, printer, &mut left,
        )
        .and_then(|()| match target.exists() {
            true => cfgd_core::reconciler::clear_for_copy(target, sidecar, &left),
            false => Ok(()),
        });
        if let Err(e) = cleared {
            left.retain(|file| !kept.contains(file));
            kept.extend(left);
            return Err(e);
        }
        // Named by an earlier try without the copy, which holds these.
        kept.retain(|file| !left.iter().any(|l| l.path == file.path));
    } else if cfgd_core::reconciler::is_real_dir(sidecar) && target.symlink_metadata().is_ok() {
        // A directory cannot be renamed over a link or a file.
        cfgd_core::reconciler::remove_deployed_entry(target)?;
    }
    Ok(std::fs::rename(sidecar, target)?)
}

/// What a removal leaves for the next one to finish.
#[derive(Debug, Default)]
pub(crate) struct Unfinished {
    /// The files a delete or a restore failed on.
    pub(crate) failed: Vec<String>,
    /// Whether a copy waits for a directory that holds files of the user's.
    pub(crate) copy_waits: bool,
}

/// The answer to a yes/no question whose refusal the command carries on from:
/// `--yes` answers it, otherwise a person does. With nobody to ask it is a no,
/// and a prompt interrupted with Ctrl-C is the error that stops the command.
pub(crate) fn approved(
    yes: bool,
    question: &str,
    printer: &cfgd_core::output::Printer,
) -> anyhow::Result<bool> {
    if yes {
        return Ok(true);
    }
    match printer.prompt_confirm(question) {
        Err(_) if !printer.can_prompt() => Ok(false),
        answer => Ok(answer?),
    }
}

/// After removing a module, check if any of its file targets have `.cfgd-backup` files
/// and restore each one the user, or `--yes`, approves. The files in `spared` stay as they are.
/// What a replaced directory leaves on purpose is added to `kept`.
pub(crate) fn prompt_restore_backups(
    targets: &[PathBuf],
    spared: &HashSet<String>,
    own: &cfgd_core::reconciler::DeploySources,
    yes: bool,
    state: &cfgd_core::state::StateStore,
    printer: &cfgd_core::output::Printer,
    kept: &mut Vec<KeptFile>,
) -> anyhow::Result<Unfinished> {
    let mut unfinished = Unfinished::default();
    for target in targets {
        let backup_path = cfgd_backup_path(target, "");
        if backup_path.exists() {
            let shown = cfgd_core::fold_home_in_text(&backup_path.posix().to_string());
            let question = format!(
                "Restore backup {shown} to {}?",
                cfgd_core::fold_home_in_text(&target.posix().to_string())
            );
            if approved(yes, &question, printer)? {
                let put_back =
                    put_back_sidecar(&backup_path, target, spared, own, state, printer, kept);
                if let Err(e) = put_back {
                    match is_not_cleared(&e) {
                        true => unfinished.copy_waits = true,
                        false => unfinished.failed.push(cfgd_core::to_posix_fs_key(target)),
                    }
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
    Ok(unfinished)
}
