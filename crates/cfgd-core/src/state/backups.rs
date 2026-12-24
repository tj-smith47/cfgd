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
    })
}

/// Which records of a path matter once the others are gone, by row id.
#[derive(Default)]
struct Judged {
    /// The newest that holds what stood there before cfgd wrote.
    displaced: Option<i64>,
    /// The newest of all.
    last: Option<i64>,
}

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

    /// Get a file backup by apply_id and path.
    pub fn get_file_backup(
        &self,
        apply_id: i64,
        file_path: &str,
    ) -> Result<Option<FileBackupRecord>> {
        let result = self.conn.query_row(
            "SELECT id, apply_id, file_path, content_hash, content, permissions, was_symlink, symlink_target, oversized, backed_up_at, existed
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

    /// Get all file backups for a specific apply (for full rollback).
    pub fn get_apply_backups(&self, apply_id: i64) -> Result<Vec<FileBackupRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, apply_id, file_path, content_hash, content, permissions, was_symlink, symlink_target, oversized, backed_up_at, existed
             FROM file_backups WHERE apply_id = ?1 ORDER BY id",
        )?;

        let records = stmt
            .query_map(params![apply_id], backup_record)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(records)
    }

    /// The newest record of what stood at `file_path` before cfgd wrote there:
    /// the content to put back once cfgd stops managing the file, or an absent
    /// marker when cfgd created it. `None` when no apply recorded either.
    ///
    /// An apply records a path twice: before it writes, and again once it is
    /// done. The second record, and a first one still holding what the previous
    /// apply left, are cfgd's own content and are passed over.
    pub fn displaced_backup_for_path(&self, file_path: &str) -> Result<Option<FileBackupRecord>> {
        let Some(id) = self.judge_records(file_path, i64::MAX)?.displaced else {
            return Ok(None);
        };
        Ok(Some(self.conn.query_row(
            "SELECT id, apply_id, file_path, content_hash, content, permissions, was_symlink, symlink_target, oversized, backed_up_at, existed
             FROM file_backups WHERE id = ?1
             UNION ALL
             SELECT id, apply_id, file_path, content_hash, content, permissions, was_symlink, symlink_target, oversized, backed_up_at, existed
             FROM pruned_backups WHERE id = ?1 AND role = 'displaced'
             LIMIT 1",
            params![id],
            backup_record,
        )?))
    }

    /// Read `file_path`'s records from before the apply `before`, oldest first.
    fn judge_records(&self, file_path: &str, before: i64) -> Result<Judged> {
        struct Record {
            apply_id: i64,
            existed: bool,
            content_hash: String,
            was_symlink: bool,
            symlink_target: Option<String>,
        }
        impl Record {
            fn still_holds(&self, previous: &Record) -> bool {
                if !self.existed || !previous.existed {
                    return false;
                }
                // A link is recorded before a write with no content of its own.
                if self.was_symlink && self.content_hash.is_empty() {
                    return self.symlink_target == previous.symlink_target;
                }
                self.content_hash == previous.content_hash
            }
        }

        // One pruned row can hold both roles, so the role breaks the tie.
        let mut stmt = self.conn.prepare(
            "SELECT id, apply_id, existed, content_hash, was_symlink, symlink_target, role
             FROM pruned_backups WHERE file_path = ?1
             UNION ALL
             SELECT id, apply_id, existed, content_hash, was_symlink, symlink_target, NULL
             FROM file_backups WHERE file_path = ?1 AND apply_id < ?2
             ORDER BY 1, 7",
        )?;
        let mut rows = stmt.query(params![file_path, before])?;
        let mut judged = Judged::default();
        let mut previous: Option<Record> = None;
        while let Some(row) = rows.next()? {
            let id = row.get(0)?;
            let record = Record {
                apply_id: row.get(1)?,
                existed: row.get::<_, i64>(2)? != 0,
                content_hash: row.get(3)?,
                was_symlink: row.get::<_, i64>(4)? != 0,
                symlink_target: row.get(5)?,
            };
            let displaced = match row.get::<_, Option<String>>(6)?.as_deref() {
                Some(role) => role == "displaced",
                None => previous
                    .as_ref()
                    .is_none_or(|p| p.apply_id != record.apply_id && !record.still_holds(p)),
            };
            if displaced {
                judged.displaced = Some(id);
            }
            judged.last = Some(id);
            previous = Some(record);
        }
        Ok(judged)
    }

    /// The hash of the content the newest apply to write `file_path` left there.
    /// `None` when no apply finished recording one.
    pub fn deployed_hash_for_path(&self, file_path: &str) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        // An apply's first record of a path is what it found there, so only a
        // later one describes what it deployed.
        Ok(self
            .conn
            .query_row(
                "SELECT content_hash FROM (
                     SELECT content_hash FROM file_backups AS after
                     WHERE file_path = ?1 AND existed = 1 AND content_hash != ''
                       AND EXISTS (SELECT 1 FROM file_backups AS before
                                   WHERE before.file_path = after.file_path
                                     AND before.apply_id = after.apply_id
                                     AND before.id < after.id)
                     ORDER BY id DESC LIMIT 1)
                 UNION ALL
                 SELECT content_hash FROM pruned_backups
                 WHERE file_path = ?1 AND role = 'last' AND settled = 1
                   AND existed = 1 AND content_hash != ''
                 LIMIT 1",
                params![file_path],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Get the earliest file backup for each unique file path from applies after the given ID.
    /// This captures the state that existed right after the target apply completed, for each
    /// file that was subsequently modified. Used by rollback to restore to a prior apply's state.
    pub fn file_backups_after_apply(&self, after_apply_id: i64) -> Result<Vec<FileBackupRecord>> {
        // For each distinct file_path in backups from applies after `after_apply_id`,
        // pick the backup with the smallest apply_id (earliest apply after target).
        let mut stmt = self.conn.prepare(
            "SELECT b.id, b.apply_id, b.file_path, b.content_hash, b.content, b.permissions,
                    b.was_symlink, b.symlink_target, b.oversized, b.backed_up_at, b.existed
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
                for (role, id) in [("displaced", judged.displaced), ("last", judged.last)] {
                    // Selects nothing for a record an earlier prune moved.
                    self.conn.execute(
                        "INSERT OR REPLACE INTO pruned_backups
                             (file_path, role, settled, id, apply_id, content_hash, content, permissions, was_symlink, symlink_target, oversized, backed_up_at, existed)
                         SELECT file_path, ?2,
                                EXISTS (SELECT 1 FROM file_backups AS first
                                        WHERE first.file_path = b.file_path
                                          AND first.apply_id = b.apply_id AND first.id < b.id),
                                id, apply_id, content_hash,
                                CASE ?2 WHEN 'last' THEN x'' ELSE content END,
                                permissions, was_symlink, symlink_target, oversized, backed_up_at, existed
                         FROM file_backups AS b WHERE id = ?1",
                        params![id, role],
                    )?;
                }
            }
            let deleted = self.conn.execute(
                "DELETE FROM file_backups WHERE apply_id < ?1",
                params![before],
            )?;
            self.conn.execute(
                "DELETE FROM pruned_backups AS p
                 WHERE NOT EXISTS (SELECT 1 FROM file_backups AS b WHERE b.file_path = p.file_path)
                   AND NOT EXISTS (
                       SELECT 1 FROM (
                           SELECT resource_id AS path FROM managed_resources WHERE resource_type = 'file'
                           UNION ALL
                           SELECT file_path FROM module_file_manifest) AS managed
                       WHERE p.file_path = managed.path
                          OR substr(p.file_path, 1, length(managed.path) + 1) = managed.path || '/')",
                [],
            )?;
            Ok(deleted)
        })
    }
}
