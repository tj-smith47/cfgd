use crate::config::FileStrategy;
use crate::errors::{FileError, Result};
use crate::providers::{FileAction, WrittenFile};

use super::patch::{PatchBinding, evaluate_patch};
use super::types::ReconcileContext;

pub(super) fn apply_file_action_direct(
    action: &FileAction,
    config_dir: &std::path::Path,
    profile_name: &str,
) -> Result<Vec<WrittenFile>> {
    match action {
        FileAction::Create {
            source,
            target,
            strategy,
            patch,
            ..
        }
        | FileAction::Update {
            source,
            target,
            strategy,
            patch,
            ..
        } => {
            if *strategy != FileStrategy::Patch {
                super::tree::refuse_target_that_is_source(source, target)?;
            }
            crate::ensure_parent_dir(target)?;
            if super::tree::copies_dir(source, *strategy) {
                return Ok(crate::backup::copy_tree_over(source, target, &|_| false)?);
            }
            // Remove existing target before deploying. `Patch` is exempt: the
            // removal clears a stale link ahead of `create_symlink`/`hard_link`,
            // while `Patch` writes through `atomic_write_merged`, which replaces
            // by rename and so keeps the target's mode and follows its symlink.
            if *strategy != FileStrategy::Patch && target.symlink_metadata().is_ok() {
                super::tree::remove_deployed_entry(target)?;
            }
            let written = match strategy {
                FileStrategy::Symlink => {
                    crate::create_symlink(source, target)?;
                    WrittenFile::linked(target)
                }
                FileStrategy::Hardlink => {
                    std::fs::hard_link(source, target)?;
                    WrittenFile::linked(target)
                }
                FileStrategy::Copy | FileStrategy::Template => {
                    let meta = std::fs::metadata(source)?;
                    let hash = crate::backup::copy_file_hashed(source, &meta, target)?;
                    WrittenFile::copied(target, hash)
                }
                FileStrategy::Patch => {
                    // `Patch` rewrites the target's own content, so the merge is
                    // computed against the live file rather than against what
                    // planning saw. A failure aborts with the target intact.
                    let spec = patch.as_ref().ok_or_else(|| FileError::PatchBlockMissing {
                        path: target.clone(),
                    })?;
                    let binding = PatchBinding::profile(
                        config_dir,
                        profile_name,
                        ReconcileContext::Reconcile,
                    )?;
                    let merge = evaluate_patch(spec, target, &binding.context())?;
                    let hash = crate::atomic_write_merged(target, &merge.patched)?;
                    WrittenFile::edited(target, &merge.current, hash)
                }
            };
            Ok(vec![written])
        }
        FileAction::Delete { target, .. } => {
            if target.symlink_metadata().is_ok() {
                super::tree::remove_deployed_entry(target)?;
            }
            Ok(Vec::new())
        }
        FileAction::SetPermissions {
            target,
            mode,
            chmod_path,
            ..
        } => {
            crate::set_file_permissions_nofollow(chmod_path.as_deref().unwrap_or(target), *mode)?;
            Ok(Vec::new())
        }
        FileAction::Skip { .. } => Ok(Vec::new()),
    }
}

// Allow FileAction to be cloned for the trait-based apply path
impl FileAction {
    pub(super) fn clone_action(&self) -> FileAction {
        match self {
            FileAction::Create {
                source,
                target,
                origin,
                strategy,
                source_hash,
                patch,
            } => FileAction::Create {
                source: source.clone(),
                target: target.clone(),
                origin: origin.clone(),
                strategy: *strategy,
                source_hash: source_hash.clone(),
                patch: patch.clone(),
            },
            FileAction::Update {
                source,
                target,
                diff,
                origin,
                strategy,
                source_hash,
                patch,
            } => FileAction::Update {
                source: source.clone(),
                target: target.clone(),
                diff: diff.clone(),
                origin: origin.clone(),
                strategy: *strategy,
                source_hash: source_hash.clone(),
                patch: patch.clone(),
            },
            FileAction::Delete { target, origin } => FileAction::Delete {
                target: target.clone(),
                origin: origin.clone(),
            },
            FileAction::SetPermissions {
                target,
                mode,
                origin,
                chmod_path,
            } => FileAction::SetPermissions {
                target: target.clone(),
                mode: *mode,
                origin: origin.clone(),
                chmod_path: chmod_path.clone(),
            },
            FileAction::Skip {
                target,
                reason,
                origin,
            } => FileAction::Skip {
                target: target.clone(),
                // long-line-ok: a hatch is read off its own line, so it cannot wrap
                // file-skip-reason-unreadable-ok: a structural rebuild of a reason judged at the mint that stated it
                reason: reason.clone(),
                origin: origin.clone(),
            },
        }
    }
}
