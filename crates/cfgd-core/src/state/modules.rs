use std::io::ErrorKind;
use std::path::Path;

use rusqlite::params;

use super::StateStore;
use super::types::{ModuleFileRecord, ModuleStateRecord};
use crate::errors::{Result, StateError};

impl StateStore {
    /// Insert or update module state.
    ///
    /// `installed_at` is re-stamped on every upsert, not only on the insert.
    /// Every reader labels it `Last Applied` (`cfgd status <module>`,
    /// `cfgd module show`, the `lastApplied` payload key), so a column frozen
    /// at the first apply misdated the machine for the life of the row —
    /// nothing in the workspace reads it as a first-install date.
    pub fn upsert_module_state(
        &self,
        module_name: &str,
        last_applied: Option<i64>,
        packages_hash: &str,
        files_hash: &str,
        git_sources: Option<&str>,
        status: &str,
    ) -> Result<()> {
        let now = crate::utc_now_iso8601();
        self.conn
            .execute(
                "INSERT INTO module_state (module_name, installed_at, last_applied, packages_hash, files_hash, git_sources, status)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(module_name) DO UPDATE SET
                    installed_at = ?2,
                    last_applied = COALESCE(?3, last_applied),
                    packages_hash = ?4,
                    files_hash = ?5,
                    git_sources = ?6,
                    status = ?7",
                params![module_name, now, last_applied, packages_hash, files_hash, git_sources, status],
            )
            ?;
        Ok(())
    }

    /// Get all module states.
    pub fn module_states(&self) -> Result<Vec<ModuleStateRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT module_name, installed_at, last_applied, packages_hash, files_hash, git_sources, status
                 FROM module_state ORDER BY module_name",
            )
            ?;

        let records = stmt
            .query_map([], |row| {
                Ok(ModuleStateRecord {
                    module_name: row.get(0)?,
                    installed_at: row.get(1)?,
                    last_applied: row.get(2)?,
                    packages_hash: row.get(3)?,
                    files_hash: row.get(4)?,
                    git_sources: row.get(5)?,
                    status: row.get(6)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(records)
    }

    /// Get module state by name.
    pub fn module_state_by_name(&self, module_name: &str) -> Result<Option<ModuleStateRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT module_name, installed_at, last_applied, packages_hash, files_hash, git_sources, status
                 FROM module_state WHERE module_name = ?1",
            )
            ?;

        let mut rows = stmt.query_map(params![module_name], |row| {
            Ok(ModuleStateRecord {
                module_name: row.get(0)?,
                installed_at: row.get(1)?,
                last_applied: row.get(2)?,
                packages_hash: row.get(3)?,
                files_hash: row.get(4)?,
                git_sources: row.get(5)?,
                status: row.get(6)?,
            })
        })?;

        match rows.next() {
            Some(Ok(record)) => Ok(Some(record)),
            Some(Err(e)) => Err(StateError::Database(e.to_string()).into()),
            None => Ok(None),
        }
    }

    /// Remove module state by name.
    pub fn remove_module_state(&self, module_name: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM module_state WHERE module_name = ?1",
            params![module_name],
        )?;
        Ok(())
    }

    /// Record a file deployed by a module.
    pub fn upsert_module_file(
        &self,
        module_name: &str,
        file_path: &str,
        content_hash: &str,
        strategy: &str,
        apply_id: i64,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO module_file_manifest (module_name, file_path, content_hash, strategy, last_applied)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(module_name, file_path) DO UPDATE SET
                content_hash = excluded.content_hash,
                strategy = excluded.strategy,
                last_applied = excluded.last_applied",
            params![module_name, file_path, content_hash, strategy, apply_id],
        )?;
        Ok(())
    }

    /// Get all files deployed by a module.
    pub fn module_deployed_files(&self, module_name: &str) -> Result<Vec<ModuleFileRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT module_name, file_path, content_hash, strategy, last_applied
             FROM module_file_manifest WHERE module_name = ?1 ORDER BY file_path",
        )?;

        let records = stmt
            .query_map(params![module_name], |row| {
                Ok(ModuleFileRecord {
                    module_name: row.get(0)?,
                    file_path: row.get(1)?,
                    content_hash: row.get(2)?,
                    strategy: row.get(3)?,
                    last_applied: row.get(4)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(records)
    }

    /// Every file every module has deployed, the rows of modules no longer
    /// applied included, ordered by module then path.
    pub fn module_file_manifest(&self) -> Result<Vec<ModuleFileRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT module_name, file_path, content_hash, strategy, last_applied
             FROM module_file_manifest ORDER BY module_name, file_path",
        )?;
        let records = stmt
            .query_map([], |row| {
                Ok(ModuleFileRecord {
                    module_name: row.get(0)?,
                    file_path: row.get(1)?,
                    content_hash: row.get(2)?,
                    strategy: row.get(3)?,
                    last_applied: row.get(4)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(records)
    }

    /// Delete the manifest rows named by `(module_name, file_path)` pairs, in
    /// one transaction. Where nothing is left at the path, the record of what
    /// delivered it goes too: a link made there later is the user's.
    pub fn delete_module_file_rows(&self, rows: &[(&str, &str)]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        self.in_transaction(|| {
            let mut stmt = self.conn.prepare(
                "DELETE FROM module_file_manifest WHERE module_name = ?1 AND file_path = ?2",
            )?;
            let mut limits = self
                .conn
                .prepare("DELETE FROM delivery_limits WHERE file_path = ?1")?;
            for (module_name, file_path) in rows {
                stmt.execute(params![module_name, file_path])?;
                let gone = |e: &std::io::Error| {
                    matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
                };
                if Path::new(file_path)
                    .symlink_metadata()
                    .is_err_and(|e| gone(&e))
                {
                    limits.execute(params![file_path])?;
                }
            }
            Ok(())
        })
    }

    /// Whether any module has deployed the file at `file_path`.
    ///
    /// `file_path` is the [`crate::to_posix_fs_key`] form the manifest is
    /// written with; a caller holding a `Path` folds it the same way or the
    /// row a Windows apply wrote is never found.
    pub fn is_module_deployed_file(&self, file_path: &str) -> Result<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM module_file_manifest WHERE file_path = ?1",
            params![file_path],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// Drop the record of one deployed file that was taken back, whichever way
    /// it was declared, and of the source that delivered it: a link made there
    /// later is the user's.
    pub fn forget_deployed_file(&self, file_path: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM module_file_manifest WHERE file_path = ?1",
            params![file_path],
        )?;
        self.conn.execute(
            "DELETE FROM delivery_limits WHERE file_path = ?1",
            params![file_path],
        )?;
        self.remove_managed_resource("file", file_path)
    }

    /// Delete all manifest entries for a module.
    pub fn delete_module_files(&self, module_name: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM module_file_manifest WHERE module_name = ?1",
            params![module_name],
        )?;
        Ok(())
    }

    /// Drop every manifest row of `module_name` whose `file_path` is not in
    /// `declared` (the [`crate::to_posix_fs_key`] forms of the module's
    /// currently declared targets).
    ///
    /// [`Self::upsert_module_file`] alone never removes a row, so without this
    /// the manifest answers "every file the module has EVER deployed" — and a
    /// dropped `files:` declaration leaves a stale row that inflates every
    /// surface counting or listing the manifest. Called from the deploy path,
    /// where the declaration is in hand, so the manifest mirrors the
    /// last-applied declared set.
    pub fn prune_module_files_except(&self, module_name: &str, declared: &[String]) -> Result<()> {
        if declared.is_empty() {
            return self.delete_module_files(module_name);
        }
        let placeholders = std::iter::repeat_n("?", declared.len())
            .collect::<Vec<_>>()
            .join(", ");
        self.conn.execute(
            &format!(
                "DELETE FROM module_file_manifest
                 WHERE module_name = ? AND file_path NOT IN ({placeholders})"
            ),
            rusqlite::params_from_iter(
                std::iter::once(module_name).chain(declared.iter().map(String::as_str)),
            ),
        )?;
        Ok(())
    }
}
