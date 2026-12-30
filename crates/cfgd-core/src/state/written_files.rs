use std::collections::HashMap;
use std::path::Path;

use rusqlite::{OptionalExtension, params};

use super::StateStore;
use crate::UNRECORDED;
use crate::errors::Result;

/// The rows for the path `?1` and for everything below it.
const AT_OR_BELOW: &str = "file_path = ?1 OR substr(file_path, 1, length(?1) + 1) = ?1 || '/'";

/// How many versions of one document [`WrittenRecord::needs_one_of`] names. One
/// dropped from it costs a snapshot more than was needed.
const VERSIONS_NAMED: usize = 32;

/// What the store records of the last write cfgd made at a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenRecord {
    /// The hash of the bytes written. `None` for a link, for a path a restore
    /// has since emptied, and for a secret whose hash may not be stored.
    pub hash: Option<String>,
    /// Whether a secret's value went into those bytes. `None` when unknown.
    pub holds_secret: Option<bool>,
    /// The hashes of which a snapshot has to hold one before a backup may leave
    /// the file out: each version that has the content no config can write again.
    /// `None` for a deploy of the whole file; empty when that content has no hash
    /// on record.
    pub needs_one_of: Option<Vec<String>>,
}

/// The [`WrittenRecord::needs_one_of`] of content hashing to `hash`, made of what
/// hashed to `before` where cfgd's `earlier` write was the last on record.
///
/// What is made of an earlier version keeps what was in it, so a snapshot of any
/// version since the last hand edit has the edit. A hand edit starts the list
/// again, and so does the first change to a deployed file.
fn versions_needed(
    earlier: Option<WrittenRecord>,
    before: Option<&str>,
    hash: &str,
) -> Option<Vec<String>> {
    if let Some(WrittenRecord {
        hash: Some(recorded),
        needs_one_of,
        ..
    }) = earlier
    {
        if recorded == hash {
            return needs_one_of;
        }
        if let Some(mut needs) = needs_one_of.filter(|_| before == Some(recorded.as_str())) {
            needs.push(hash.to_string());
            return Some(needs.split_off(needs.len().saturating_sub(VERSIONS_NAMED)));
        }
    }
    let before = before.filter(|before| *before != hash);
    Some(before.into_iter().chain([hash]).map(String::from).collect())
}

impl Drop for StateStore {
    /// Record what [`crate::write_recorded`] wrote on this thread. One that cannot be
    /// written to, or that no file holds, leaves that to the next store.
    fn drop(&mut self) {
        // The thread may be past the point where its own values are dropped.
        let none = UNRECORDED.try_with(|files| files.borrow().is_empty());
        if none.unwrap_or(true)
            || self.db_path().is_none()
            || !self.conn.is_autocommit()
            || self.conn.is_readonly("main").unwrap_or(true)
        {
            return;
        }
        let files = UNRECORDED.take();
        let recorded = self.in_transaction(|| {
            files.iter().try_for_each(|(key, file)| {
                self.record_undeclared_file(Path::new(key), file.before.as_deref(), &file.hash)
            })
        });
        if let Err(e) = recorded {
            // tracing-ok: the files are written; the next backup copies them once more
            tracing::warn!("failed to record the files this run wrote: {}", e);
        }
    }
}

impl StateStore {
    /// Record what cfgd has just written at `path`, the whole of it from the
    /// config: called beside the write with the hash the write returned, because
    /// an edit saved while the run goes on is not cfgd's. A `holds_secret` of
    /// `None` keeps what is known.
    pub fn record_written_file(
        &self,
        path: &Path,
        hash: Option<&str>,
        holds_secret: Option<bool>,
    ) -> Result<()> {
        self.record_declared(path, hash, holds_secret, None)
    }

    /// [`Self::record_written_file`] for a write that kept part of the content
    /// hashing to `before`. That part has to be in a snapshot before a backup
    /// leaves the file out, unless a deploy of the whole file put it there.
    pub(crate) fn record_edited_file(
        &self,
        path: &Path,
        before: &str,
        hash: &str,
        holds_secret: Option<bool>,
    ) -> Result<()> {
        let earlier = self.written_file(path)?;
        let on_record = earlier
            .as_ref()
            .filter(|file| file.hash.as_deref() == Some(before));
        let needs = if on_record.is_some_and(|file| file.needs_one_of.is_none()) {
            None
        } else {
            // What is not on record yet may be a secret's.
            let named = on_record.is_some() || self.keeps_hash_of_secret(path);
            versions_needed(earlier, named.then_some(before), hash)
        };
        self.record_declared(path, Some(hash), holds_secret, needs)
    }

    fn record_declared(
        &self,
        path: &Path,
        hash: Option<&str>,
        holds_secret: Option<bool>,
        needs: Option<Vec<String>>,
    ) -> Result<()> {
        let key = crate::to_posix_fs_key(path);
        UNRECORDED.with_borrow_mut(|files| files.remove(&key));
        self.conn.execute(
            // stamp-ok: the table holds no timestamp
            "INSERT INTO written_files VALUES (?1, ?2, ?3, 0, ?4) ON CONFLICT (file_path) DO UPDATE SET
                 content_hash = excluded.content_hash,
                 holds_secret = COALESCE(excluded.holds_secret, holds_secret),
                 undeclared = 0,
                 needs_one_of = excluded.needs_one_of",
            params![key, hash, holds_secret, needs.map(|all| all.join("\n"))],
        )?;
        Ok(())
    }

    /// Record a write no config declares: a restore's, or a command's over
    /// content hashing to `before`. It outlives the record of whatever was
    /// deployed at `path`. No hash is kept where that of a secret could not be:
    /// nothing says whether the content holds one.
    pub(crate) fn record_undeclared_file(
        &self,
        path: &Path,
        before: Option<&str>,
        hash: &str,
    ) -> Result<()> {
        let key = crate::to_posix_fs_key(path);
        UNRECORDED.with_borrow_mut(|files| files.remove(&key));
        let kept = self.keeps_hash_of_secret(path);
        let needs = match kept {
            true => versions_needed(self.written_file(path)?, before, hash),
            false => Some(Vec::new()),
        };
        self.conn.execute(
            // stamp-ok: the table holds no timestamp
            "INSERT INTO written_files VALUES (?1, ?2, NULL, 1, ?3) ON CONFLICT (file_path) DO UPDATE SET
                 content_hash = excluded.content_hash,
                 undeclared = 1,
                 needs_one_of = excluded.needs_one_of",
            params![key, kept.then_some(hash), needs.map(|all| all.join("\n"))],
        )?;
        Ok(())
    }

    /// The key of every file whose last write no config declares: one a restore
    /// put back or a command wrote.
    pub(crate) fn kept_files(&self) -> Result<Vec<String>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT file_path FROM written_files
                  WHERE undeclared = 1 AND content_hash IS NOT NULL",
            )?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Record a link made at `path`. A directory copied there before is gone, and
    /// what stands below the link now is the source's.
    pub fn record_linked_file(&self, path: &Path) -> Result<()> {
        self.conn.execute(
            &format!("DELETE FROM written_files WHERE {AT_OR_BELOW}"),
            params![crate::to_posix_fs_key(path)],
        )?;
        self.record_written_file(path, None, Some(false))
    }

    /// The last write cfgd made at `path`.
    pub fn written_file(&self, path: &Path) -> Result<Option<WrittenRecord>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT content_hash, holds_secret, needs_one_of FROM written_files
                  WHERE file_path = ?1",
            )?
            .query_row(params![crate::to_posix_fs_key(path)], |row| {
                Ok(WrittenRecord {
                    hash: row.get(0)?,
                    holds_secret: row.get(1)?,
                    needs_one_of: row
                        .get::<_, Option<String>>(2)?
                        .map(|all| all.lines().map(String::from).collect()),
                })
            })
            .optional()?)
    }

    /// Drop the hash of what cfgd wrote at `file_path`, which a restore has just
    /// taken away.
    pub(crate) fn forget_written_hash(&self, file_path: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE written_files SET content_hash = NULL, needs_one_of = NULL
              WHERE file_path = ?1",
            params![file_path],
        )?;
        Ok(())
    }

    /// Drop the record of what was deployed at `file_path` and everywhere below
    /// it. A file a restore put back there since stays on record.
    pub(crate) fn forget_deployed_writes(&self, file_path: &str) -> Result<()> {
        self.conn.execute(
            &format!("DELETE FROM written_files WHERE undeclared = 0 AND ({AT_OR_BELOW})"),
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

    /// The id and the recorded hash of each file that nothing says is free of a
    /// secret's value.
    pub(crate) fn files_of_unknown_content(&self) -> Result<HashMap<String, String>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT r.resource_id, r.last_hash FROM managed_resources AS r
                   LEFT JOIN written_files AS w ON w.file_path = r.resource_id
                  WHERE r.resource_type = 'file' AND r.last_hash != ''
                    AND w.holds_secret IS NULL",
            )?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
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
        self.record_holds_secret(file_path, false)
    }

    /// Record that a secret's value is in the file at `file_path`.
    pub(crate) fn mark_holding_a_secret(&self, file_path: &str) -> Result<()> {
        self.record_holds_secret(file_path, true)
    }

    fn record_holds_secret(&self, file_path: &str, holds_secret: bool) -> Result<()> {
        self.conn.execute(
            // stamp-ok: the table holds no timestamp
            "INSERT INTO written_files VALUES (?1, NULL, ?2, 0, NULL) ON CONFLICT (file_path) DO UPDATE SET
                 holds_secret = excluded.holds_secret",
            params![file_path, holds_secret],
        )?;
        Ok(())
    }
}
