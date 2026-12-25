use std::cell::OnceCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use cfgd_schema::DeliveryLimits;
use rusqlite::{OptionalExtension, params};

use super::StateStore;
use crate::composition::{Followed, check_place, real_place};
use crate::errors::CompositionError;
use crate::errors::{FileError, Result, StateError};

impl StateStore {
    /// Record what the source that delivered the file at `path` may write to,
    /// or that nothing limits it. Without a row, neither is known.
    pub fn record_delivery_limits(
        &self,
        path: &Path,
        limits: Option<&DeliveryLimits>,
    ) -> Result<()> {
        self.store_limits("REPLACE", path, limits)
    }

    /// Record the limits of each deployed file that has no record yet, which one
    /// that was already in place when limits were first recorded lacks.
    pub fn fill_in_delivery_limits(
        &self,
        files: &[(PathBuf, Option<&DeliveryLimits>)],
    ) -> Result<()> {
        self.in_transaction(|| {
            files
                .iter()
                .try_for_each(|(path, limits)| self.store_limits("IGNORE", path, *limits))
        })
    }

    fn store_limits(
        &self,
        on_conflict: &str,
        path: &Path,
        limits: Option<&DeliveryLimits>,
    ) -> Result<()> {
        let unlimited = DeliveryLimits::default();
        let limits = limits.unwrap_or(&unlimited);
        let allowed = serde_json::to_string(&limits.allowed_target_paths)
            .map_err(|e| StateError::Database(e.to_string()))?;
        self.conn
            .prepare_cached(&format!(
                "INSERT OR {on_conflict} INTO delivery_limits
                     (file_path, source, allowed_target_paths) VALUES (?1, ?2, ?3)"
            ))?
            .execute(params![
                crate::to_posix_fs_key(path),
                limits.source_name,
                allowed
            ])?;
        Ok(())
    }

    /// Refuse a write to `target` that symlinks lead out of `limits`, a listed
    /// directory reached through a link some source delivered included.
    pub(crate) fn check_delivery(
        &self,
        limits: &DeliveryLimits,
        target: &Path,
        followed: Followed,
    ) -> std::result::Result<(), CompositionError> {
        // Read once, and only for a list that a link leads into.
        let links = OnceCell::new();
        check_place(limits, target, followed, &|link| {
            links
                .get_or_init(|| self.delivered_links())
                .as_ref()
                .map_or(true, |links| links.contains(link))
        })
    }

    /// The links on disk that a source delivered, each with its own directory
    /// resolved. A file with no record of limits counts by the layer the apply
    /// recorded for it or for its module.
    fn delivered_links(&self) -> Result<HashSet<PathBuf>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT file_path FROM delivery_limits WHERE source != ''
             UNION
             SELECT resource_id FROM managed_resources
              WHERE resource_type = 'file' AND source != ?1
                AND resource_id NOT IN (SELECT file_path FROM delivery_limits)
             UNION
             SELECT m.file_path FROM module_file_manifest AS m
              WHERE m.file_path NOT IN (SELECT file_path FROM delivery_limits)
                AND EXISTS (
                    SELECT 1 FROM managed_resources AS r
                     WHERE r.resource_type = 'module' AND r.source != ?1
                       AND substr(r.resource_id, 1, length(m.module_name) + 1)
                           = m.module_name || ':')",
        )?;
        let paths = stmt.query_map(params![crate::config::LOCAL_LAYER], |row| {
            row.get::<_, String>(0)
        })?;
        let mut links = HashSet::new();
        for path in paths {
            let path = PathBuf::from(path?);
            if path.is_symlink() {
                links.insert(real_place(&path, Followed::Parent));
            }
        }
        Ok(links)
    }

    /// Refuse to restore or remove the file at `path` when a source delivered
    /// it, or a directory above it, and a symlinked directory now leads it out
    /// of what that source may write to. With no record of either, any link
    /// above the file refuses it: a source may have delivered both.
    ///
    /// Refused as well, whoever declared the file, when a link leads it into one
    /// of `own`, the directories cfgd deploys files from.
    pub fn check_recorded_place(&self, path: &Path, own: &[PathBuf]) -> Result<()> {
        if let Some(link) = link_above(path) {
            let place = real_place(path, Followed::Parent);
            let into = |dir: &&PathBuf| place.starts_with(crate::resolve_existing_ancestor(dir));
            if let Some(dir) = own.iter().find(into) {
                let shown = |path: &Path| crate::fold_home_in_text(&crate::to_posix_string(path));
                return Err(FileError::LeadsToOwnFiles {
                    path: shown(path),
                    link: shown(link),
                    dir: shown(dir),
                }
                .into());
            }
        }
        for delivered in path.ancestors() {
            let row: Option<(String, String)> = self
                .conn
                .query_row(
                    "SELECT source, allowed_target_paths FROM delivery_limits WHERE file_path = ?1",
                    params![crate::to_posix_fs_key(delivered)],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((source_name, allowed)) = row {
                let allowed_target_paths = serde_json::from_str(&allowed)
                    .map_err(|e| StateError::Database(e.to_string()))?;
                let limits = DeliveryLimits {
                    source_name,
                    allowed_target_paths,
                    ..Default::default()
                };
                return Ok(self.check_delivery(&limits, path, Followed::Parent)?);
            }
        }
        match link_above(path) {
            Some(link) => Err(StateError::DeliveryUnknown {
                path: crate::fold_home_in_text(&crate::to_posix_string(path)),
                link: crate::fold_home_in_text(&crate::to_posix_string(link)),
            }
            .into()),
            None => Ok(()),
        }
    }
}

/// The nearest symlinked directory above `path` that is not the system's own:
/// one at the root (`/tmp` on macOS) or on the way to the home directory
/// (`/home` on FreeBSD) is.
fn link_above(path: &Path) -> Option<&Path> {
    // home-optional-ok: with no home directory only the links at the root are the system's
    let home = crate::home_dir().ok();
    path.ancestors().skip(1).find(|dir| {
        let system = dir.parent().is_none_or(|parent| parent.parent().is_none())
            || home.as_ref().is_some_and(|home| home.starts_with(dir));
        !system && dir.is_symlink()
    })
}
