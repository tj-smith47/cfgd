use std::collections::HashSet;
use std::path::Path;

use rusqlite::{OptionalExtension, params};

use super::StateStore;
use crate::errors::Result;

/// What the store records of the last write cfgd made at a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenRecord {
    /// The hash of the bytes written. `None` for a link, for a path a restore
    /// has since written over, and for a secret whose hash may not be stored.
    pub hash: Option<String>,
    /// Whether a secret's value went into those bytes. `None` when unknown.
    pub holds_secret: Option<bool>,
}

impl StateStore {
    /// Record what cfgd has just written at `path`: called beside the write with
    /// the hash the write returned, because an edit saved while the run goes on
    /// is not cfgd's. A `holds_secret` of `None` keeps what is known.
    pub fn record_written_file(
        &self,
        path: &Path,
        hash: Option<&str>,
        holds_secret: Option<bool>,
    ) -> Result<()> {
        self.conn.execute(
            // stamp-ok: the table holds no timestamp
            "INSERT INTO written_files VALUES (?1, ?2, ?3) ON CONFLICT (file_path) DO UPDATE SET
                 content_hash = excluded.content_hash,
                 holds_secret = COALESCE(excluded.holds_secret, holds_secret)",
            params![crate::to_posix_fs_key(path), hash, holds_secret],
        )?;
        Ok(())
    }

    /// Record a link made at `path`. A directory copied there before is gone, and
    /// what stands below the link now is the source's.
    pub fn record_linked_file(&self, path: &Path) -> Result<()> {
        self.forget_written_at(&crate::to_posix_fs_key(path))?;
        self.record_written_file(path, None, Some(false))
    }

    /// The last write cfgd made at `path`.
    pub fn written_file(&self, path: &Path) -> Result<Option<WrittenRecord>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT content_hash, holds_secret FROM written_files WHERE file_path = ?1",
            )?
            .query_row(params![crate::to_posix_fs_key(path)], |row| {
                Ok(WrittenRecord {
                    hash: row.get(0)?,
                    holds_secret: row.get(1)?,
                })
            })
            .optional()?)
    }

    /// Drop the hash of what cfgd wrote at `file_path`, which a restore has just
    /// written over.
    pub(crate) fn forget_written_hash(&self, file_path: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE written_files SET content_hash = NULL WHERE file_path = ?1",
            params![file_path],
        )?;
        Ok(())
    }

    /// Drop the record of `file_path` and of everything below it.
    pub(crate) fn forget_written_at(&self, file_path: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM written_files
              WHERE file_path = ?1
                 OR substr(file_path, 1, length(?1) + 1) = ?1 || '/'",
            params![file_path],
        )?;
        Ok(())
    }

    /// The key of every path cfgd's last write is recorded for.
    pub(crate) fn written_paths(&self) -> Result<Vec<String>> {
        Ok(self
            .conn
            .prepare_cached("SELECT file_path FROM written_files")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// The id of each recorded file with a hash that nothing says is free of a
    /// secret's value.
    pub(crate) fn files_of_unknown_content(&self) -> Result<HashSet<String>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT r.resource_id FROM managed_resources AS r
                   LEFT JOIN written_files AS w ON w.file_path = r.resource_id
                  WHERE r.resource_type = 'file' AND r.last_hash != ''
                    AND w.holds_secret IS NULL",
            )?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Record that `file_path` holds content hashing to `hash`, with no secret's
    /// value in it. A hash recorded earlier can be of content that had one.
    pub(crate) fn mark_free_of_secrets(&self, file_path: &str, hash: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE managed_resources SET last_hash = ?2
              WHERE resource_type = 'file' AND resource_id = ?1 AND last_hash != ?2",
            params![file_path, hash],
        )?;
        self.conn.execute(
            // stamp-ok: the table holds no timestamp
            "INSERT INTO written_files VALUES (?1, NULL, 0) ON CONFLICT (file_path) DO UPDATE SET
                 holds_secret = 0",
            params![file_path],
        )?;
        Ok(())
    }
}
