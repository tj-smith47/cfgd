use std::path::Path;

use rusqlite::{OptionalExtension, params};

use super::{StateStore, config_row_key, store_exists};
use crate::PathDisplayExt;
use crate::errors::{CfgdError, Result, StateError};

/// The `spec.hostProfiles` entry a config file's machine is bound to, as the
/// state store records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostBinding {
    /// The bound entry, or `None` when the binding was removed on purpose and
    /// no hostname match may replace it.
    pub name: Option<String>,
    /// The hashed OS machine ID the binding was made on
    /// ([`crate::machine_fingerprint`]), or `None` when that
    /// machine had none to read.
    pub fingerprint: Option<String>,
    /// When the row was last written, ISO 8601.
    pub bound_at: String,
}

impl HostBinding {
    /// Whether the row was made on a machine other than the one whose
    /// fingerprint is `here`: both fingerprints are known and differ. A row
    /// copied from another machine with its state store is read as no binding.
    pub fn made_elsewhere(&self, here: Option<&str>) -> bool {
        matches!((self.fingerprint.as_deref(), here), (Some(stored), Some(here)) if stored != here)
    }
}

/// What [`read_host_binding`] found for a config file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostBindingLookup {
    /// No row: no `state.db`, a store whose schema predates the table, or no
    /// binding recorded for this config file.
    NoRow,
    /// The recorded binding.
    Bound(HostBinding),
    /// A `state.db` exists and could not be read without writing to it; the
    /// message says why.
    Unreadable(String),
}

/// Look a config file's binding up in the store at `db` without creating,
/// migrating or writing anything: a missing `state.db` stays missing, and a
/// store behind the current schema reads as holding no binding.
pub fn read_host_binding(db: &Path, config_path: &Path) -> HostBindingLookup {
    let read = store_exists(db).and_then(|found| match found {
        true => StateStore::open_read_only(db)?.host_binding(config_path),
        false => Ok(None),
    });
    match read {
        Ok(Some(binding)) => HostBindingLookup::Bound(binding),
        Ok(None) => HostBindingLookup::NoRow,
        Err(e @ CfgdError::State(StateError::Database(_))) => {
            HostBindingLookup::unreadable(Some(db), &e)
        }
        // Every other error names the store itself.
        Err(e) => HostBindingLookup::unreadable(None, &e),
    }
}

impl HostBindingLookup {
    /// The lookup of a store whose binding could not be read. Every reader
    /// words it here, because a daemon's tasks read the row through both
    /// [`read_host_binding`] and an open store and log a note once per change
    /// of its text.
    pub fn unreadable(db: Option<&Path>, error: &dyn std::fmt::Display) -> Self {
        Self::Unreadable(match db {
            Some(db) => format!("cannot read the host binding in {}: {error}", db.posix()),
            None => format!("cannot read the host binding: {error}"),
        })
    }
}

impl StateStore {
    /// The binding recorded for `config_path`, or `None` when there is none
    /// or this store's schema predates the table (a store opened through
    /// [`Self::open_read_only`] is read as it is, and nothing creates the
    /// table from here).
    pub fn host_binding(&self, config_path: &Path) -> Result<Option<HostBinding>> {
        if !self.schema_is_current()? {
            return Ok(None);
        }
        Ok(self
            .conn
            .query_row(
                "SELECT name, fingerprint, bound_at FROM host_binding WHERE config_path = ?1",
                params![config_row_key(config_path)],
                |row| {
                    Ok(HostBinding {
                        name: row.get(0)?,
                        fingerprint: row.get(1)?,
                        bound_at: row.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    /// Bind `config_path`'s machine to entry `name`, unless a row already
    /// stands for this machine.
    ///
    /// One statement, so two runs binding at once leave one row. The row is
    /// written when none exists, or when both it and this call carry a
    /// fingerprint and the two differ: the store was copied from another
    /// machine, and that machine's row, an explicit unbinding included, is
    /// replaced by this hostname match. Every other standing row is kept: one
    /// written on this machine (an unbinding [`Self::set_host_binding`]
    /// recorded here carries this machine's fingerprint), and one whose
    /// fingerprint, or this call's, is unknown, since nothing then says the
    /// machine changed.
    /// Returns the name this call wrote, or `None` when the standing row was
    /// kept and is read through [`Self::host_binding`].
    pub fn bind_host(
        &self,
        config_path: &Path,
        name: &str,
        fingerprint: Option<&str>,
    ) -> Result<Option<String>> {
        let written: Option<Option<String>> = self
            .conn
            .query_row(
                "INSERT INTO host_binding (config_path, name, fingerprint, bound_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(config_path) DO UPDATE SET
                         name = excluded.name,
                         fingerprint = excluded.fingerprint,
                         bound_at = excluded.bound_at
                     WHERE host_binding.fingerprint IS NOT NULL
                         AND excluded.fingerprint IS NOT NULL
                         AND host_binding.fingerprint <> excluded.fingerprint
                     RETURNING name",
                params![
                    config_row_key(config_path),
                    name,
                    fingerprint,
                    crate::utc_now_iso8601()
                ],
                |row| row.get(0),
            )
            .optional()?;
        Ok(written.flatten())
    }

    /// Record the binding a reader chose for `config_path`, replacing any row:
    /// `Some(name)` binds that entry, `None` records the machine as unbound on
    /// purpose. The caller passes this machine's fingerprint
    /// ([`crate::machine_fingerprint`]), so the row holds on this machine and
    /// [`Self::bind_host`] replaces it only on a machine whose known
    /// fingerprint differs.
    pub fn set_host_binding(
        &self,
        config_path: &Path,
        name: Option<&str>,
        fingerprint: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO host_binding (config_path, name, fingerprint, bound_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(config_path) DO UPDATE SET
                     name = excluded.name,
                     fingerprint = excluded.fingerprint,
                     bound_at = excluded.bound_at",
            params![
                config_row_key(config_path),
                name,
                fingerprint,
                crate::utc_now_iso8601()
            ],
        )?;
        Ok(())
    }

    /// Remove `config_path`'s binding row, so the next run binds afresh.
    /// Returns whether a row was there.
    pub fn delete_host_binding(&self, config_path: &Path) -> Result<bool> {
        let removed = self.conn.execute(
            "DELETE FROM host_binding WHERE config_path = ?1",
            params![config_row_key(config_path)],
        )?;
        Ok(removed > 0)
    }
}
