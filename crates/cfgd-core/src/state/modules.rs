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

    /// Record that a profile lists each of `names`, itself or through another
    /// module's `depends:`.
    pub(crate) fn mark_modules_listed<'a>(
        &self,
        names: impl IntoIterator<Item = &'a str>,
    ) -> Result<()> {
        let mut stmt = self
            .conn
            .prepare("INSERT OR IGNORE INTO listed_modules (module_name) VALUES (?1)")?;
        let mut no_longer_waiting = self
            .conn
            .prepare("DELETE FROM modules_awaiting_unlock WHERE module_name = ?1")?;
        for name in names {
            stmt.execute(params![name])?;
            no_longer_waiting.execute(params![name])?;
        }
        Ok(())
    }

    /// Record that `name` is off this machine while its `modules.lock` entry is
    /// still in the file.
    pub(crate) fn mark_module_awaiting_unlock(&self, name: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO modules_awaiting_unlock (module_name) VALUES (?1)",
            params![name],
        )?;
        Ok(())
    }

    /// Every module off this machine whose `modules.lock` entry was kept. One
    /// that `--module` has applied since is on it again.
    pub(crate) fn modules_awaiting_unlock(&self) -> Result<Vec<String>> {
        self.module_names(
            "SELECT module_name FROM modules_awaiting_unlock
              WHERE module_name NOT IN (SELECT module_name FROM module_state)
             ORDER BY module_name",
        )
    }

    /// Every module recorded as listed by a profile.
    pub(crate) fn listed_modules(&self) -> Result<Vec<String>> {
        self.module_names("SELECT module_name FROM listed_modules ORDER BY module_name")
    }

    fn module_names(&self, sql: &str) -> Result<Vec<String>> {
        Ok(self
            .conn
            .prepare(sql)?
            .query_map([], |row| row.get(0))?
            .collect::<std::result::Result<_, _>>()?)
    }

    /// Remove module state by name.
    pub fn remove_module_state(&self, module_name: &str) -> Result<()> {
        for table in ["module_state", "listed_modules", "modules_awaiting_unlock"] {
            self.conn.execute(
                &format!("DELETE FROM {table} WHERE module_name = ?1"),
                params![module_name],
            )?;
        }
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
            for (module_name, file_path) in rows {
                stmt.execute(params![module_name, file_path])?;
                self.forget_delivery_if_absent(file_path)?;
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
    /// later is the user's. The rows go together: a `file` row left without its
    /// deliverer reads as one cfgd cannot tell from the user's.
    pub fn forget_deployed_file(&self, file_path: &str) -> Result<()> {
        self.in_one_transaction(|| {
            for table in ["module_file_manifest", "delivery_limits"] {
                self.conn.execute(
                    &format!("DELETE FROM {table} WHERE file_path = ?1"),
                    params![file_path],
                )?;
            }
            self.forget_deployed_writes(file_path)?;
            self.remove_managed_resource("file", file_path)
        })
    }

    /// Delete all manifest entries for a module.
    pub fn delete_module_files(&self, module_name: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM module_file_manifest WHERE module_name = ?1",
            params![module_name],
        )?;
        Ok(())
    }
}
