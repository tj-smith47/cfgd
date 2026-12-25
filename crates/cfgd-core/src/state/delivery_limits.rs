use std::path::{Path, PathBuf};

use cfgd_schema::DeliveryLimits;
use rusqlite::{OptionalExtension, params};

use super::StateStore;
use crate::composition::{Followed, check_place};
use crate::errors::{Result, StateError};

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

    /// Refuse to restore or remove the file at `path` when a source delivered
    /// it, or a directory above it, and a symlinked directory now leads it out
    /// of what that source may write to. With no record of either, any link
    /// above the file refuses it: a source may have delivered both.
    pub fn check_recorded_place(&self, path: &Path) -> Result<()> {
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
                return Ok(check_place(&limits, path, Followed::Parent)?);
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
