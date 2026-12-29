use std::collections::HashSet;

use rusqlite::params;

use super::StateStore;
use super::types::FileBackupRecord;
use crate::errors::{Result, StateError};

/// One `file_backups` row, its columns selected in the order read here.
fn backup_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<FileBackupRecord> {
    Ok(FileBackupRecord {
        id: row.get(0)?,
        apply_id: row.get(1)?,
        file_path: row.get(2)?,
        content_hash: row.get(3)?,
        content: row.get(4)?,
        permissions: row.get::<_, Option<i64>>(5)?.map(|p| p as u32),
        was_symlink: row.get::<_, i64>(6)? != 0,
        symlink_target: row.get(7)?,
        oversized: row.get::<_, i64>(8)? != 0,
        backed_up_at: row.get(9)?,
        existed: row.get::<_, i64>(10)? != 0,
        from_older: row.get::<_, Option<String>>(11)?.as_deref() == Some(OLDER),
    })
}

/// What one record of a path says, without the content.
struct Record {
    id: i64,
    apply_id: i64,
    existed: bool,
    content_hash: String,
    was_symlink: bool,
    symlink_target: Option<String>,
    role: Option<String>,
    owner: Option<String>,
}

impl Record {
    fn still_holds(&self, left: &Record) -> bool {
        if !self.existed || !left.existed {
            return false;
        }
        // A link is recorded before a write with no content of its own.
        if self.was_symlink && self.content_hash.is_empty() {
            return self.symlink_target == left.symlink_target;
        }
        self.content_hash == left.content_hash
    }
}

/// Which records of a path matter once the others are gone.
#[derive(Default)]
struct Judged {
    /// Each that holds what stood there before cfgd wrote, oldest first.
    displaced: Vec<i64>,
    /// The newest of all.
    last: Option<i64>,
    /// Whether the newest displaced one holds content cfgd itself deployed.
    ours: bool,
}

/// `owner` of a record whose content is the user's although an apply left it.
const USERS: &str = "user";
/// `owner` of a record of what cfgd deployed: a displaced one whose own original
/// was pruned, or a directory cfgd made and then replaced.
const CFGDS: &str = "cfgd";
/// `owner` of a record of a link and the content behind it that an earlier
/// version made. It recorded a link cfgd deployed that way too.
const OLDER: &str = "older";

impl StateStore {
    /// Store a file backup before overwriting.
    pub fn store_file_backup(
        &self,
        apply_id: i64,
        file_path: &str,
        state: &crate::FileState,
    ) -> Result<()> {
        let timestamp = crate::utc_now_iso8601();
        self.conn.execute(
            "INSERT INTO file_backups (apply_id, file_path, content_hash, content, permissions, was_symlink, symlink_target, oversized, backed_up_at, existed)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1)",
            params![
                apply_id,
                file_path,
                state.content_hash,
                state.content,
                state.permissions.map(|p| p as i64),
                state.is_symlink as i64,
                state.symlink_target.as_ref().map(crate::to_posix_fs_key),
                state.oversized as i64,
                timestamp,
            ],
        )?;
        Ok(())
    }

    /// Record that a file did not exist at backup time (an absent marker).
    ///
    /// Used as the pre-action backup of a CREATE action: there is no prior
    /// content to capture, so rollback must remove the file rather than
    /// restore it. Stores `existed=0` with empty content and a `sha256("")`
    /// hash so the row is self-consistent with the regular backup shape.
    pub fn store_absent_backup(&self, apply_id: i64, file_path: &str) -> Result<()> {
        let timestamp = crate::utc_now_iso8601();
        self.conn.execute(
            "INSERT INTO file_backups (apply_id, file_path, content_hash, content, permissions, was_symlink, symlink_target, oversized, backed_up_at, existed)
             VALUES (?1, ?2, ?3, ?4, NULL, 0, NULL, 0, ?5, 0)",
            params![
                apply_id,
                file_path,
                crate::sha256_hex(b""),
                Vec::<u8>::new(),
                timestamp,
            ],
        )?;
        Ok(())
    }

    /// Every distinct `file_path` this apply has already backed up.
    ///
    /// The apply's own record of which files it TOUCHED: a backup row is
    /// written immediately before a file action overwrites its target and
    /// immediately before a module file is deployed, and never for a target the
    /// run left alone. Reading it back is what lets the post-apply snapshot
    /// re-read only those files instead of every managed target in the profile.
    pub fn backed_up_paths_for_apply(&self, apply_id: i64) -> Result<HashSet<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT file_path FROM file_backups WHERE apply_id = ?1")?;
        let paths = stmt
            .query_map(params![apply_id], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<HashSet<_>, _>>()?;
        Ok(paths)
    }

    /// Every distinct path below the directory `dir_key` an apply wrote to,
    /// pruned applies included while cfgd manages the path.
    pub fn recorded_paths_under(&self, dir_key: &str) -> Result<Vec<String>> {
        let dir = dir_key.trim_end_matches('/');
        // `0` is the character after `/`, so the range is exactly the subtree
        // and is read off the path index.
        let mut stmt = self.conn.prepare(
            "SELECT file_path FROM file_backups WHERE file_path > ?1 AND file_path < ?2
             UNION
             SELECT file_path FROM pruned_backups WHERE file_path > ?1 AND file_path < ?2",
        )?;
        let paths = stmt
            .query_map(params![format!("{dir}/"), format!("{dir}0")], |row| {
                row.get(0)
            })?
            .collect::<std::result::Result<_, _>>()?;
        Ok(paths)
    }

    /// Whether the apply `apply_id` recorded a path below the directory `dir_key`.
    pub(crate) fn apply_recorded_under(&self, apply_id: i64, dir_key: &str) -> Result<bool> {
        let dir = dir_key.trim_end_matches('/');
        Ok(self.conn.query_row(
            "SELECT EXISTS (
                SELECT 1 FROM file_backups
                WHERE file_path > ?1 AND file_path < ?2 AND apply_id = ?3
                UNION ALL
                SELECT 1 FROM pruned_backups
                WHERE file_path > ?1 AND file_path < ?2 AND apply_id = ?3)",
            params![format!("{dir}/"), format!("{dir}0"), apply_id],
            |row| row.get(0),
        )?)
    }

    /// Get a file backup by apply_id and path.
    pub fn get_file_backup(
        &self,
        apply_id: i64,
        file_path: &str,
    ) -> Result<Option<FileBackupRecord>> {
        let result = self.conn.query_row(
            "SELECT id, apply_id, file_path, content_hash, content, permissions, was_symlink, symlink_target, oversized, backed_up_at, existed, owner
             FROM file_backups WHERE apply_id = ?1 AND file_path = ?2",
            params![apply_id, file_path],
            backup_record,
        );

        match result {
            Ok(record) => Ok(Some(record)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(StateError::Database(e.to_string()).into()),
        }
    }

    /// Whether some record holds content hashing to `content_hash`, found behind
    /// a link at `file_path`.
    pub(crate) fn is_recorded_behind_link(
        &self,
        file_path: &str,
        content_hash: &str,
    ) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM file_backups
                 WHERE file_path = ?1 AND content_hash = ?2 AND was_symlink = 1 AND oversized = 0)",
            params![file_path, content_hash],
            |row| row.get(0),
        )?)
    }

    /// Get all file backups for a specific apply (for full rollback).
    pub fn get_apply_backups(&self, apply_id: i64) -> Result<Vec<FileBackupRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, apply_id, file_path, content_hash, content, permissions, was_symlink, symlink_target, oversized, backed_up_at, existed, owner
             FROM file_backups WHERE apply_id = ?1 ORDER BY id",
        )?;

        let records = stmt
            .query_map(params![apply_id], backup_record)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(records)
    }

    /// Say that the newest record of `file_path` under `apply_id` holds the
    /// user's own content, which that run put back.
    pub fn mark_backup_as_users(&self, apply_id: i64, file_path: &str) -> Result<()> {
        self.mark_backup(apply_id, file_path, USERS)
    }

    /// Say that the newest record of `file_path` under `apply_id` was taken
    /// through a link an earlier version recorded, so it is restored as that
    /// record is.
    pub(crate) fn mark_backup_as_older(&self, apply_id: i64, file_path: &str) -> Result<()> {
        self.mark_backup(apply_id, file_path, OLDER)
    }

    /// Say that what the newest record of `file_path` under `apply_id` found there
    /// was cfgd's own, so it is no original to put back.
    pub(crate) fn mark_backup_as_cfgds(&self, apply_id: i64, file_path: &str) -> Result<()> {
        self.mark_backup(apply_id, file_path, CFGDS)
    }

    fn mark_backup(&self, apply_id: i64, file_path: &str, owner: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE file_backups SET owner = ?3
             WHERE id = (SELECT MAX(id) FROM file_backups WHERE apply_id = ?1 AND file_path = ?2)",
            params![apply_id, file_path, owner],
        )?;
        Ok(())
    }

    /// The ids of `file_path`'s records that hold what was not cfgd's.
    pub fn displaced_backup_ids(&self, file_path: &str) -> Result<Vec<i64>> {
        Ok(self.judge_records(file_path, i64::MAX)?.displaced)
    }

    /// The newest record of what stood at `file_path` before cfgd wrote there:
    /// the content to put back once cfgd stops managing the file, or an absent
    /// marker when cfgd created it. `None` when no apply recorded either.
    ///
    /// An apply records a path twice: before it writes, and again once it is
    /// done. The second record, and a first one holding what any earlier apply
    /// left, are cfgd's own content and are passed over.
    ///
    /// # Errors
    ///
    /// [`StateError::OriginalUnknown`] when the record to put back holds content
    /// cfgd deployed, because the one before it was pruned without a trace.
    pub fn displaced_backup_for_path(&self, file_path: &str) -> Result<Option<FileBackupRecord>> {
        let judged = self.judge_records(file_path, i64::MAX)?;
        let Some(id) = judged.displaced.last() else {
            return Ok(None);
        };
        if judged.ours {
            return Err(StateError::OriginalUnknown {
                path: crate::fold_home_in_text(file_path),
            }
            .into());
        }
        Ok(Some(self.conn.query_row(
            "SELECT id, apply_id, file_path, content_hash, content, permissions, was_symlink, symlink_target, oversized, backed_up_at, existed, owner
             FROM file_backups WHERE id = ?1
             UNION ALL
             SELECT id, apply_id, file_path, content_hash, content, permissions, was_symlink, symlink_target, oversized, backed_up_at, existed, owner
             FROM pruned_backups WHERE id = ?1 AND role = 'displaced'
             LIMIT 1",
            params![id],
            backup_record,
        )?))
    }

    /// Read `file_path`'s records from before the apply `before`, oldest first.
    fn judge_records(&self, file_path: &str, before: i64) -> Result<Judged> {
        // One pruned row can hold both roles, so the role breaks the tie.
        let mut stmt = self.conn.prepare(
            "SELECT id, apply_id, existed, content_hash, was_symlink, symlink_target, role, owner
             FROM pruned_backups WHERE file_path = ?1
             UNION ALL
             SELECT id, apply_id, existed, content_hash, was_symlink, symlink_target, NULL, owner
             FROM file_backups WHERE file_path = ?1 AND apply_id < ?2
             ORDER BY 1, 7",
        )?;
        let records = stmt
            .query_map(params![file_path, before], |row| {
                Ok(Record {
                    id: row.get(0)?,
                    apply_id: row.get(1)?,
                    existed: row.get::<_, i64>(2)? != 0,
                    content_hash: row.get(3)?,
                    was_symlink: row.get::<_, i64>(4)? != 0,
                    symlink_target: row.get(5)?,
                    role: row.get(6)?,
                    owner: row.get(7)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let mut judged = Judged::default();
        let mut left: Vec<&Record> = Vec::new();
        let mut previous: Option<&Record> = None;
        let mut newest_displaced = None;
        for record in &records {
            let first = previous.is_none_or(|p| p.apply_id != record.apply_id);
            let displaced = match record.role.as_deref() {
                Some(role) => role == "displaced",
                None if record.owner.as_deref() == Some(USERS) => true,
                None if record.owner.as_deref() == Some(CFGDS) => false,
                None => {
                    first
                        && !previous
                            .into_iter()
                            .chain(left.iter().copied())
                            .any(|earlier| record.still_holds(earlier))
                }
            };
            if displaced {
                judged.displaced.push(record.id);
                newest_displaced = Some(record);
            } else if !first || record.role.is_some() {
                left.push(record);
            }
            judged.last = Some(record.id);
            previous = Some(record);
        }
        judged.ours = match newest_displaced {
            Some(record) if record.owner.as_deref() == Some(CFGDS) => true,
            // Only the oldest record can stand where a pruned one is missing.
            Some(record) if record.existed && record.id == records[0].id => {
                let of_its_apply = |r: &&&Record| r.apply_id == record.apply_id;
                let matching = left.iter().filter(|left| record.still_holds(left));
                matching.clone().next().is_some()
                    && matching.clone().find(of_its_apply).is_none()
                    && self.wrote_before(file_path, record.apply_id)?
            }
            _ => false,
        };
        Ok(judged)
    }

    /// Whether the journal has cfgd writing `file_path`, or a directory above it,
    /// before the apply `apply_id`. A module's files share one row that names none
    /// of them, so that row says nothing of this file.
    fn wrote_before(&self, file_path: &str, apply_id: i64) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM apply_journal AS j
                 WHERE j.apply_id < ?2 AND j.status = 'completed'
                   AND (j.resource_id = ?1
                        OR substr(?1, 1, length(j.resource_id) + 1) = j.resource_id || '/'))",
            params![file_path, apply_id],
            |row| row.get(0),
        )?)
    }

    /// The hash of the content the newest apply to write `file_path` left there.
    /// `None` when no apply finished recording one, or when a version that
    /// recorded no hash of a file over 10 MB was the last to write it, or when that
    /// apply put the user's own content back.
    pub fn deployed_hash_for_path(&self, file_path: &str) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        // An apply's first record of a path is what it found there, so only a
        // later one describes what it deployed.
        let newest: Option<String> = self
            .conn
            .query_row(
                "SELECT content_hash, pruned FROM (
                     SELECT CASE owner WHEN 'user' THEN '' ELSE content_hash END AS content_hash,
                            0 AS pruned FROM file_backups AS after
                     WHERE file_path = ?1 AND existed = 1
                       AND (after.content_hash != '' OR oversized = 1)
                       AND EXISTS (SELECT 1 FROM file_backups AS before
                                   WHERE before.file_path = after.file_path
                                     AND before.apply_id = after.apply_id
                                     AND before.id < after.id)
                     ORDER BY id DESC LIMIT 1)
                 UNION ALL
                 SELECT CASE owner WHEN 'user' THEN '' ELSE content_hash END, 1 FROM pruned_backups
                 WHERE file_path = ?1 AND role = 'last' AND settled = 1
                   AND existed = 1 AND pruned_backups.content_hash != ''
                 ORDER BY pruned LIMIT 1",
                params![file_path],
                |row| row.get(0),
            )
            .optional()?;
        Ok(newest.filter(|hash| !hash.is_empty()))
    }

    /// Every hash the store holds of the content cfgd left at `file_path`: the
    /// newest apply's, and those kept beside the module or profile entry that
    /// deployed it. Empty when nothing says what cfgd left there.
    pub fn deployed_hashes_for_path(&self, file_path: &str) -> Result<Vec<String>> {
        let mut hashes: Vec<String> = self
            .conn
            .prepare(
                "SELECT content_hash FROM module_file_manifest
                 WHERE file_path = ?1 AND content_hash != ''
                 UNION
                 SELECT last_hash FROM managed_resources
                 WHERE resource_type IN ('file', 'env') AND resource_id = ?2 AND last_hash != ''",
            )?
            .query_map(
                params![
                    file_path,
                    crate::to_posix_string(std::path::Path::new(file_path))
                ],
                |row| row.get(0),
            )?
            .collect::<std::result::Result<_, _>>()?;
        hashes.extend(self.deployed_hash_for_path(file_path)?);
        Ok(hashes)
    }

    /// The hash of the content the newest apply to write a secret to `file_path`
    /// left there. Kept apart from [`Self::deployed_hashes_for_path`], whose
    /// callers delete or replace a file on its answer.
    pub fn secret_hash_for_path(&self, file_path: &str) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        let target = crate::to_posix_string(std::path::Path::new(file_path));
        // A decrypted file's row is its path; a provider's opens on its name.
        let ids: Vec<String> = crate::providers::SECRET_REFERENCE_SCHEMES
            .iter()
            .map(|(_, provider)| format!("{provider}:{target}"))
            .chain([target.clone()])
            .collect();
        let newest: Option<Option<String>> = self
            .conn
            .query_row(
                &format!(
                    "SELECT last_hash FROM managed_resources
                     WHERE resource_type = 'secret' AND resource_id IN ({})
                     ORDER BY last_applied DESC LIMIT 1",
                    vec!["?"; ids.len()].join(",")
                ),
                rusqlite::params_from_iter(ids),
                |row| row.get(0),
            )
            .optional()?;
        Ok(newest.flatten())
    }

    /// Get the earliest file backup for each unique file path from applies after the given ID.
    /// This captures the state that existed right after the target apply completed, for each
    /// file that was subsequently modified. Used by rollback to restore to a prior apply's state.
    pub fn file_backups_after_apply(&self, after_apply_id: i64) -> Result<Vec<FileBackupRecord>> {
        // For each distinct file_path in backups from applies after `after_apply_id`,
        // pick the backup with the smallest apply_id (earliest apply after target).
        let mut stmt = self.conn.prepare(
            "SELECT b.id, b.apply_id, b.file_path, b.content_hash, b.content, b.permissions,
                    b.was_symlink, b.symlink_target, b.oversized, b.backed_up_at, b.existed, b.owner
             FROM file_backups b
             INNER JOIN (
                 SELECT file_path, MIN(apply_id) AS min_apply_id
                 FROM file_backups
                 WHERE apply_id > ?1
                 GROUP BY file_path
             ) earliest ON b.file_path = earliest.file_path AND b.apply_id = earliest.min_apply_id
             ORDER BY b.id",
        )?;

        let records = stmt
            .query_map(params![after_apply_id], backup_record)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(records)
    }

    /// Prune old backups, keeping only the last N applies' worth.
    ///
    /// Of each path cfgd still manages, what the pruned applies wrote over and
    /// the hash they left are kept in `pruned_backups`, so
    /// [`Self::displaced_backup_for_path`] answers the same before and after.
    pub fn prune_old_backups(&self, keep_last_n: usize) -> Result<usize> {
        self.in_transaction(|| {
            let before: i64 = self.conn.query_row(
                "SELECT COALESCE(MIN(id), ?2) FROM (SELECT id FROM applies ORDER BY id DESC LIMIT ?1)",
                params![keep_last_n as i64, i64::MAX],
                |row| row.get(0),
            )?;
            let paths = self
                .conn
                .prepare("SELECT DISTINCT file_path FROM file_backups WHERE apply_id < ?1")?
                .query_map(params![before], |row| row.get::<_, String>(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            for path in paths {
                let judged = self.judge_records(&path, before)?;
                let displaced = judged.displaced.last().copied();
                let owner = judged.ours.then_some(CFGDS);
                for (role, id, owner) in
                    [("displaced", displaced, owner), ("last", judged.last, None)]
                {
                    // Selects nothing for a record an earlier prune moved.
                    self.conn.execute(
                        "INSERT OR REPLACE INTO pruned_backups
                             (file_path, role, settled, id, apply_id, content_hash, content, permissions, was_symlink, symlink_target, oversized, backed_up_at, existed, owner)
                         SELECT file_path, ?2,
                                EXISTS (SELECT 1 FROM file_backups AS first
                                        WHERE first.file_path = b.file_path
                                          AND first.apply_id = b.apply_id AND first.id < b.id),
                                id, apply_id, content_hash,
                                CASE ?2 WHEN 'last' THEN x'' ELSE content END,
                                permissions, was_symlink, symlink_target, oversized, backed_up_at, existed, COALESCE(?3, owner)
                         FROM file_backups AS b WHERE id = ?1",
                        params![id, role, owner],
                    )?;
                }
            }
            let deleted = self.conn.execute(
                "DELETE FROM file_backups WHERE apply_id < ?1",
                params![before],
            )?;
            self.forget_unmanaged_originals()?;
            Ok(deleted)
        })
    }

    /// Drop what [`Self::prune_old_backups`] kept for a path that has no record
    /// left and is neither managed nor inside a managed directory.
    fn forget_unmanaged_originals(&self) -> Result<()> {
        let paths = |sql: &str| -> Result<HashSet<String>> {
            let mut rows = self.conn.prepare(sql)?;
            let found = rows.query_map([], |row| row.get(0))?;
            Ok(found.collect::<std::result::Result<_, _>>()?)
        };
        let managed = paths(
            "SELECT resource_id FROM managed_resources WHERE resource_type = 'file'
             UNION SELECT file_path FROM module_file_manifest",
        )?;
        let unrecorded = paths(
            "SELECT file_path FROM pruned_backups
             EXCEPT SELECT file_path FROM file_backups",
        )?;
        let mut delete = self
            .conn
            .prepare("DELETE FROM pruned_backups WHERE file_path = ?1")?;
        for path in &unrecorded {
            let above = path.match_indices('/').map(|(at, _)| &path[..at]);
            if !above.chain([path.as_str()]).any(|p| managed.contains(p)) {
                delete.execute(params![path])?;
            }
        }
        Ok(())
    }
}
