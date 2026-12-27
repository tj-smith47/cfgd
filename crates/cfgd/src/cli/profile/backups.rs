use std::collections::HashSet;

use cfgd_core::PathDisplayExt;
use cfgd_core::output::Role;
use cfgd_core::reconciler::{
    KeptFile, NOT_THE_ORIGINAL, Sidecars, TOO_LARGE_TO_RECORD, Withdrawn, is_not_cleared,
    put_back_sidecar, withdraw_deployed_file,
};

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
        let shown = cfgd_core::fold_home_in_text(file_path);
        let row = |role, subject: &str| section.status(role, subject).qualifier(shown.as_str());
        let finished =
            withdraw_deployed_file(state, file_path, spared, own, printer, kept, |outcome| {
                match outcome {
                    Withdrawn::Removed => drop(row(Role::Ok, "Removed")),
                    Withdrawn::RemovedOwnFiles => drop(row(Role::Ok, "Removed cfgd's files from")),
                    Withdrawn::Restored => drop(row(Role::Ok, "Restored")),
                    Withdrawn::LinkAlone => {
                        row(Role::Warn, "Restored the link alone").detail(TOO_LARGE_TO_RECORD);
                    }
                    Withdrawn::Left(why) => {
                        row(Role::Warn, "Left in place").detail(why);
                    }
                    Withdrawn::RemoveFailed(e) => {
                        section
                            // name-row-ok: the row names the phase and reports no outcome
                            .status(Role::Warn, "rollback")
                            .qualifier(format!("failed to remove {shown}: {e}"));
                    }
                }
            });
        if !finished {
            failed.push(file_path.to_string());
        }
    }
    failed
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

/// After removing a module, check if any of its file targets have a `.cfgd-backup` copy of what
/// cfgd last replaced there and restore each one the user, or `--yes`, approves. Any other copy is
/// named and stays, and so do the files in `spared`.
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
        let copies = Sidecars::of(state, target)?;
        for copy in &copies.others {
            let shown = cfgd_core::fold_home_in_text(&copy.display_posix());
            printer
                .status(Role::Warn, format!("Left backup {shown} in place"))
                .detail(NOT_THE_ORIGINAL);
        }
        if let Some(backup_path) = copies.original {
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
