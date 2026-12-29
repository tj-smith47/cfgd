use std::collections::HashSet;

use rusqlite::{OptionalExtension, params};

use super::StateStore;
use super::types::ManagedResource;
use crate::errors::Result;
use crate::providers::OrphanedPackage;

/// What [`StateStore::refresh_managed_resource_hash`] did to the row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HashRefresh {
    /// The recorded hash already described the bytes; nothing written.
    Unchanged,
    /// The hash agreed but the row carried no per-file breakdown; the
    /// breakdown was stored so the next move can be counted. Not news.
    Backfilled,
    /// The hash moved. `previous_files` is the breakdown the row held before,
    /// `None` when it had none to compare against.
    Moved { previous_files: Option<String> },
}

/// The `managed_resources` package row id: `<manager>/<package>`.
///
/// Every package tracking row's `resource_id` is minted here — the apply path
/// composes through this before calling
/// [`StateStore::upsert_package_resource`] — so a reader parsing one back uses
/// [`split_package_resource_id`] and can never disagree with the producer
/// about the separator. (The DRIFT writers spell a package finding
/// `<manager>:<pkg>` — a different id in a different table; this pair owns
/// only the tracking-row grammar.)
pub fn package_resource_id(manager: &str, package: &str) -> String {
    format!("{manager}/{package}")
}

/// The inverse of [`package_resource_id`], kept beside it so the two
/// spellings cannot drift. Splits on the FIRST `/`, so a package name
/// containing `/` keeps its tail intact; `None` for an id missing either
/// half — a row cfgd cannot read degrades to unparsed rather than to a pair
/// claiming a manager it never named.
pub fn split_package_resource_id(id: &str) -> Option<(&str, &str)> {
    // module-id-ok: the package TRACKING grammar `<manager>/<package>`, which
    // this pair owns; a `module` drift row is a different id in another table.
    id.split_once('/')
        .filter(|(manager, package)| !manager.is_empty() && !package.is_empty())
}

impl StateStore {
    /// Upsert a managed resource record.
    ///
    /// `kind` is the resource-type token the row is reported under
    /// ([`crate::reconciler::recorded_resource_kind`]) and `manager` the
    /// package manager that installed it, when the writer knows one.
    ///
    /// A `None` manager keeps the one already recorded: a writer that does not
    /// know the manager (a `source remove` re-assigning the row's layer) must
    /// not erase what the install recorded.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_managed_resource(
        &self,
        resource_type: &str,
        resource_id: &str,
        kind: &str,
        manager: Option<&str>,
        source: &str,
        hash: Option<&str>,
        apply_id: Option<i64>,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO managed_resources (resource_type, resource_id, kind, manager, source, last_hash, last_applied)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(resource_type, resource_id) DO UPDATE SET
                    kind = excluded.kind,
                    manager = COALESCE(excluded.manager, managed_resources.manager),
                    source = excluded.source,
                    last_hash = excluded.last_hash,
                    last_applied = excluded.last_applied",
                params![resource_type, resource_id, kind, manager, source, hash, apply_id],
            )
            ?;
        Ok(())
    }

    /// Drop every `resource_type` row whose `resource_id` is not in `declared`.
    ///
    /// [`Self::upsert_managed_resource`] never removes a row, so a per-entry
    /// kind (an env var, an alias) would otherwise answer "every entry the
    /// config has EVER declared" and `cfgd source remove` would offer to keep
    /// a declaration nothing holds any more. Called from the apply that
    /// rewrites the surface those entries live in, where the declared set is
    /// in hand, so the rows mirror what the last apply wrote.
    pub fn prune_managed_resources_except(
        &self,
        resource_type: &str,
        declared: &[String],
    ) -> Result<()> {
        if declared.is_empty() {
            self.conn.execute(
                "DELETE FROM managed_resources WHERE resource_type = ?1",
                params![resource_type],
            )?;
            return Ok(());
        }
        let placeholders = std::iter::repeat_n("?", declared.len())
            .collect::<Vec<_>>()
            .join(", ");
        self.conn.execute(
            &format!(
                "DELETE FROM managed_resources
                 WHERE resource_type = ? AND resource_id NOT IN ({placeholders})"
            ),
            rusqlite::params_from_iter(
                std::iter::once(resource_type).chain(declared.iter().map(String::as_str)),
            ),
        )?;
        Ok(())
    }

    /// Upsert a package tracking row, persisting the manager's uninstall command.
    ///
    /// The row's id is [`package_resource_id`]'s composition of `manager` and
    /// `package`, minted here so the recorded manager and the id's manager
    /// half cannot disagree.
    ///
    /// Like [`upsert_managed_resource`](Self::upsert_managed_resource) but fixed to
    /// `resource_type = "package"` with a NULL `last_hash`, and it records
    /// `uninstall_cmd` — the scripted uninstall template (`Some` only for
    /// user-defined custom managers; `None` for built-ins, whose uninstall derives
    /// from code). On conflict it refreshes source, `last_applied`, AND
    /// `uninstall_cmd`, so a re-install picks up a changed script. This persistence
    /// lets the package still be pruned after its custom-manager block leaves the
    /// config (the script would otherwise vanish with it).
    pub fn upsert_package_resource(
        &self,
        manager: &str,
        package: &str,
        source: &str,
        apply_id: Option<i64>,
        uninstall_cmd: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO managed_resources (resource_type, resource_id, kind, manager, source, last_hash, last_applied, uninstall_cmd)
                 VALUES ('package', ?1, 'package', ?2, ?3, NULL, ?4, ?5)
                 ON CONFLICT(resource_type, resource_id) DO UPDATE SET
                    kind = excluded.kind,
                    manager = excluded.manager,
                    source = excluded.source,
                    last_applied = excluded.last_applied,
                    uninstall_cmd = excluded.uninstall_cmd",
            params![
                package_resource_id(manager, package),
                manager,
                source,
                apply_id,
                uninstall_cmd
            ],
        )?;
        Ok(())
    }

    /// Package tracking rows whose `<manager>` is not in `known_managers` — i.e.
    /// rows for a custom/scripted manager whose definition has left the config.
    ///
    /// The manager is parsed from `resource_id` through
    /// [`split_package_resource_id`]. Built-in
    /// managers are always present in the registry, so they never appear here; the
    /// only orphans are custom-manager packages. Each row carries its persisted
    /// `uninstall_cmd` (`None` for rows tracked before the column existed) so the
    /// caller can run the script and prune, or warn when there is no script.
    ///
    /// A row any of `skipped_sources` has a part in is left out: the source did
    /// not load, so its manager may still be declared there.
    pub fn orphaned_package_resources(
        &self,
        known_managers: &HashSet<String>,
        skipped_sources: &[String],
    ) -> Result<Vec<OrphanedPackage>> {
        let mut stmt = self.conn.prepare(
            "SELECT resource_id, uninstall_cmd, source FROM managed_resources
                 WHERE resource_type = 'package' ORDER BY resource_id",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows
            .into_iter()
            .filter(|(_, _, source)| !recorded_under_any(source, skipped_sources))
            .filter_map(|(id, uninstall_cmd, _)| {
                split_package_resource_id(&id).and_then(|(mgr, pkg)| {
                    (!known_managers.contains(mgr)).then(|| OrphanedPackage {
                        manager: mgr.to_string(),
                        package: pkg.to_string(),
                        uninstall_cmd,
                    })
                })
            })
            .collect())
    }

    /// Refresh a tracked resource's recorded content hash and the per-file
    /// breakdown behind it, leaving every other column alone, and report what
    /// the row did.
    ///
    /// An `UPDATE` rather than an upsert: a resource cfgd has never applied has
    /// no row, and minting one here would claim management of something this run
    /// only looked at. A row whose recorded hash already describes the bytes on
    /// disk costs no write at all — the daemon asks this on every tick — unless
    /// it carries no breakdown yet, in which case the breakdown is stored once
    /// ([`HashRefresh::Backfilled`]) so the NEXT move can be counted. The
    /// previous breakdown comes back with a move, because the caller counts the
    /// entries that differ and the row is the only place it was kept.
    pub fn refresh_managed_resource_hash(
        &self,
        resource_type: &str,
        resource_id: &str,
        hash: &str,
        file_hashes: &str,
    ) -> Result<HashRefresh> {
        let previous: Option<(Option<String>, Option<String>)> = self
            .conn
            .query_row(
                "SELECT last_hash, file_hashes FROM managed_resources
                     WHERE resource_type = ?1 AND resource_id = ?2",
                params![resource_type, resource_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((last_hash, previous_files)) = previous else {
            return Ok(HashRefresh::Unchanged);
        };
        let moved = last_hash.as_deref() != Some(hash);
        if !moved && previous_files.is_some() {
            return Ok(HashRefresh::Unchanged);
        }
        self.conn.execute(
            "UPDATE managed_resources SET last_hash = ?3, file_hashes = ?4
                 WHERE resource_type = ?1 AND resource_id = ?2",
            params![resource_type, resource_id, hash, file_hashes],
        )?;
        Ok(if moved {
            HashRefresh::Moved { previous_files }
        } else {
            HashRefresh::Backfilled
        })
    }

    /// Remove a managed resource record. Idempotent: deleting a row that is not
    /// tracked is a no-op, not an error — so an uninstall of an already-untracked
    /// package succeeds cleanly.
    pub fn remove_managed_resource(&self, resource_type: &str, resource_id: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM managed_resources WHERE resource_type = ?1 AND resource_id = ?2",
            params![resource_type, resource_id],
        )?;
        Ok(())
    }

    /// The tracked packages a full run may uninstall once nothing declares them,
    /// as `<manager>/<package>` ids: every one but those any of
    /// `skipped_sources` has a part in, which did not load and may still
    /// declare them.
    pub fn prunable_package_ids(&self, skipped_sources: &[String]) -> Result<HashSet<String>> {
        Ok(self
            .managed_resources()?
            .into_iter()
            .filter(|r| r.resource_type == "package")
            .filter(|r| split_package_resource_id(&r.resource_id).is_some())
            .filter(|r| !recorded_under_any(&r.source, skipped_sources))
            .map(|r| r.resource_id)
            .collect())
    }

    /// Move a recorded resource to the layers in `source`, leaving every other
    /// column alone. A resource with no row gets none.
    pub fn set_resource_source(
        &self,
        resource_type: &str,
        resource_id: &str,
        source: &str,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE managed_resources SET source = ?3
             WHERE resource_type = ?1 AND resource_id = ?2",
            params![resource_type, resource_id, source],
        )?;
        Ok(())
    }

    /// Record the module that declares a recorded resource, or that none does.
    /// A resource with no row gets none.
    pub fn set_resource_module(
        &self,
        resource_type: &str,
        resource_id: &str,
        module: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE managed_resources SET module = ?3
             WHERE resource_type = ?1 AND resource_id = ?2",
            params![resource_type, resource_id, module],
        )?;
        Ok(())
    }

    /// Move a module's row to the id `new`, unless a row has it already, and drop
    /// the row under `old`.
    pub(crate) fn replace_module_files_row(&self, old: &str, new: Option<&String>) -> Result<()> {
        if let Some(new) = new {
            self.conn.execute(
                "UPDATE OR IGNORE managed_resources SET resource_id = ?2
                 WHERE resource_type = 'module' AND resource_id = ?1",
                params![old, new],
            )?;
        }
        self.remove_managed_resource("module", old)
    }

    /// Check if a resource is tracked in managed_resources.
    pub fn is_resource_managed(&self, resource_type: &str, resource_id: &str) -> Result<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM managed_resources WHERE resource_type = ?1 AND resource_id = ?2",
            params![resource_type, resource_id],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// Get all managed resources.
    pub fn managed_resources(&self) -> Result<Vec<ManagedResource>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT resource_type, resource_id, source, last_hash, last_applied, kind, manager, module, holds_secret \
                 FROM managed_resources LEFT JOIN written_files ON file_path = resource_id \
                 ORDER BY resource_type, resource_id",
            )
            ?;

        let resources = stmt
            .query_map([], |row| {
                Ok(ManagedResource {
                    resource_type: row.get(0)?,
                    resource_id: row.get(1)?,
                    source: row.get(2)?,
                    last_hash: row.get(3)?,
                    last_applied: row.get(4)?,
                    kind: row.get(5)?,
                    manager: row.get(6)?,
                    module: row.get(7)?,
                    holds_secret: row.get(8)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(resources)
    }

    /// Every managed resource this layer contributed to.
    ///
    /// The `source` column holds one layer name or, for a resource several
    /// layers built together, all of them
    /// ([`crate::reconciler::recorded_source_layers`]) — so the match is
    /// membership in that list rather than equality with the whole column, or
    /// a `PATH` a subscription extends beside the local profile would be
    /// invisible to `cfgd source remove`.
    ///
    /// SQLite narrows to the rows whose column carries the name at all, and
    /// the membership question is still answered in Rust: `LIKE` matches a
    /// substring, so `acme` would also claim a row recorded under `acme-dev`.
    pub fn managed_resources_by_source(&self, source_name: &str) -> Result<Vec<ManagedResource>> {
        // A layer name is free text and `%`, `_` and `\` are the pattern's own
        // grammar, so each is escaped and the escape character is declared.
        let pattern = format!(
            "%{}%",
            source_name
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        let mut stmt = self.conn.prepare(
            "SELECT resource_type, resource_id, source, last_hash, last_applied, kind, manager, module, holds_secret \
             FROM managed_resources LEFT JOIN written_files ON file_path = resource_id \
             WHERE source = ?1 OR source LIKE ?2 ESCAPE '\\' \
             ORDER BY resource_type, resource_id",
        )?;
        let resources = stmt
            .query_map(params![source_name, pattern], |row| {
                Ok(ManagedResource {
                    resource_type: row.get(0)?,
                    resource_id: row.get(1)?,
                    source: row.get(2)?,
                    last_hash: row.get(3)?,
                    last_applied: row.get(4)?,
                    kind: row.get(5)?,
                    manager: row.get(6)?,
                    module: row.get(7)?,
                    holds_secret: row.get(8)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(resources
            .into_iter()
            .filter(|r| crate::reconciler::recorded_source_layers(&r.source).contains(&source_name))
            .collect())
    }
}

/// Whether any of `layers` is among those a row's `source` column names.
pub(crate) fn recorded_under_any(source: &str, layers: &[String]) -> bool {
    !layers.is_empty()
        && crate::reconciler::recorded_source_layers(source)
            .iter()
            .any(|recorded| layers.iter().any(|layer| layer == recorded))
}
