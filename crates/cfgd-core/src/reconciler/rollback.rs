use std::collections::HashSet;

use crate::errors::{CfgdError, FileError, Result};
use crate::output::{Printer, Role};
use crate::state::{ApplyStatus, FileBackupRecord};

use super::restore::RestoreOutcome;
use super::types::RollbackResult;

impl<'a> super::Reconciler<'a> {
    /// Roll back completed file actions from a previous apply.
    ///
    /// Restores files to the state immediately after the target apply. Files
    /// created by a later apply (recorded as absent markers) are deleted.
    /// The files that set environment variables for the whole system are
    /// restored with them. Package installs, scripts and every system change
    /// that reaches past those files (the Windows registry, the live macOS
    /// session) stay as they are and are listed as requiring manual review.
    ///
    /// A file that a link now leads to one of `own`, the sources of what
    /// cfgd deploys, is left in place and counted as failed, as is one whose
    /// earlier content was too large to record.
    pub fn rollback_apply(
        &self,
        apply_id: i64,
        own: &super::DeploySources,
        printer: &Printer,
    ) -> Result<RollbackResult> {
        // Rollback restores the system to the state that existed AFTER the target apply.
        //
        // Primary source: post-apply snapshots stored with the target apply_id.
        // These capture the resolved content of all managed files (following symlinks)
        // at the moment the target apply completed. For each file path, the LAST
        // backup entry (highest id) for the target apply is the post-apply snapshot.
        //
        // Fallback: for files not covered by the target apply's snapshots, use the
        // earliest backup from applies AFTER the target (pre-action backups from
        // later applies, which represent the state right after the target).
        let target_backups = self.state.get_apply_backups(apply_id)?;
        let after_backups = self.state.file_backups_after_apply(apply_id)?;
        let after_entries = self.state.journal_entries_after_apply(apply_id)?;

        // Build the post-apply snapshot AND fix the restore order in the same
        // pass: `target_backups` is `ORDER BY id` (chronological), so walking
        // it in REVERSE means the first record seen for a path is the one
        // with the highest id — the post-apply snapshot the comment above
        // describes — and every later (older) duplicate for that path is
        // dropped. The resulting `Vec` is therefore already in
        // reverse-apply order: most-recently-written files first, working
        // backward toward the oldest. A `HashMap` here previously threw that
        // order away and restored files in `RandomState` order, which is
        // doubly wrong for a destructive operation — the on-screen warning
        // order reshuffled per run, and so did the order files were actually
        // overwritten or deleted in. Reverse-apply order is chosen to match
        // ordinary undo semantics: if this rollback is interrupted partway
        // through, the newest overwrites are the ones already undone rather
        // than the oldest.
        let mut seen_paths: HashSet<String> = HashSet::new();
        let mut target_snapshot: Vec<&FileBackupRecord> = Vec::new();
        for bk in target_backups.iter().rev() {
            if seen_paths.insert(bk.file_path.clone()) {
                target_snapshot.push(bk);
            }
        }

        // An apply that put a link or file where a directory was recorded that
        // directory's files as it cleared them. They are gone in the state being
        // restored, and what a later apply recorded there decides instead.
        let held: HashSet<&std::path::Path> = target_snapshot
            .iter()
            .filter(|bk| bk.existed)
            .map(|bk| std::path::Path::new(&bk.file_path))
            .collect();
        target_snapshot.retain(|bk| {
            let below_one = super::tree::is_below(std::path::Path::new(&bk.file_path), &held);
            if below_one {
                seen_paths.remove(&bk.file_path);
            }
            !below_one
        });

        let mut files_restored = 0usize;
        let mut files_removed = 0usize;

        // Fall back to the earliest backup after target for remaining paths,
        // walked FORWARD (ascending id) — the opposite of `target_snapshot`
        // above, and deliberately so. `file_backups_after_apply` dedupes
        // ACROSS applies (one apply_id per path: the earliest apply after
        // target) but NOT within that one apply: an apply that both backs up
        // a path pre-write and stores a post-apply resolved snapshot for it
        // contributes two rows here under the same apply_id. The EARLIEST of
        // those (lowest id) is the pre-action backup — the state that
        // existed the instant before that apply touched the path, which is
        // exactly the target apply's own settled output, since nothing ran
        // between target completing and this apply starting. The latest
        // (post-apply) row is that LATER apply's own result and must lose.
        // Walking forward with first-seen-wins picks the earliest row per
        // path; reversing here (as `target_snapshot` correctly does for ITS
        // own, opposite, latest-wins requirement) silently restores files to
        // a later apply's content instead of the target's — observed as
        // `rollback_removes_files_created_by_later_apply` restoring a
        // later-apply's created file instead of removing it. Files created
        // by a later apply surface here as absent markers (existed=0), which
        // restore_file_from_backup removes — undoing the CREATE.
        let mut chosen = target_snapshot;
        for bk in &after_backups {
            if seen_paths.insert(bk.file_path.clone()) {
                chosen.push(bk);
            }
        }

        // Recorded as an apply records what it writes, so that a later apply does
        // not take what this puts back for a file of the user's.
        let rollback_id = self.state.record_apply(
            "rollback",
            &format!("rollback-of-{apply_id}"),
            ApplyStatus::InProgress,
            None,
        )?;
        let mut users = HashSet::new();
        for bk in &chosen {
            users.extend(self.state.displaced_backup_ids(&bk.file_path)?);
        }
        let mut files_failed = 0usize;
        let mut refused = HashSet::new();
        self.state.in_transaction(|| {
            for bk in &chosen {
                if super::tree::is_real_dir(std::path::Path::new(&bk.file_path)) {
                    // Its files are recorded under their own paths.
                    self.state.store_absent_backup(rollback_id, &bk.file_path)?;
                } else {
                    match self.record_ahead_of_restore(rollback_id, own, bk) {
                        Err(e @ CfgdError::File(FileError::FileNotRecorded { .. })) => {
                            printer.status_simple(
                                Role::Warn,
                                crate::fold_home_in_text(&crate::output::collapse_to_subject_line(
                                    &e,
                                )),
                            );
                            refused.insert(bk.id);
                        }
                        recorded => recorded?,
                    }
                }
            }
            Ok::<_, CfgdError>(())
        })?;
        chosen.retain(|bk| !refused.contains(&bk.id));
        files_failed += refused.len();

        let mut restored = HashSet::new();
        let left = super::tree::put_back(self.state, own, &chosen, printer, |bk, outcome| {
            match outcome {
                RestoreOutcome::Restored => files_restored += 1,
                RestoreOutcome::Removed => files_removed += 1,
                RestoreOutcome::Skipped => {}
                RestoreOutcome::TooLarge | RestoreOutcome::LinkAlone | RestoreOutcome::Failed => {
                    files_failed += 1;
                    return;
                }
            }
            restored.insert(bk.file_path.clone());
        });
        files_failed += left.len();
        for (path, files) in left {
            printer
                .status(Role::Warn, "remove a directory")
                .detail(FileError::DirectoryNotCleared { path, files }.to_string());
        }

        // What the later applies did that no restored file undoes.
        let mut non_file_actions: Vec<(String, String)> = Vec::new();
        for entry in &after_entries {
            let already_listed =
                (non_file_actions.iter()).any(|(_, rid)| rid == &entry.resource_id);
            if !entry.is_undone_by(&restored) && !already_listed {
                non_file_actions.push((entry.action_type.clone(), entry.resource_id.clone()));
            }
        }

        let recorded = self.state.in_transaction(|| {
            chosen.iter().try_for_each(|bk| {
                self.record_put_back(rollback_id, own, bk, users.contains(&bk.id))
            })
        });
        self.state.update_apply_status(
            rollback_id,
            match (files_failed, files_restored + files_removed) {
                (0, _) if recorded.is_ok() => ApplyStatus::Success,
                (_, 0) => ApplyStatus::Failed,
                _ => ApplyStatus::Partial,
            },
            Some(
                &crate::state::ApplySummary::Rollback {
                    rollback_of: apply_id,
                    restored: files_restored,
                    removed: files_removed,
                }
                .to_column(),
            ),
        )?;
        recorded?;

        Ok(RollbackResult {
            files_restored,
            files_removed,
            files_failed,
            non_file_actions,
        })
    }
}
