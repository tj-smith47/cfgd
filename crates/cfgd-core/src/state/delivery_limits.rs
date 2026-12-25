use std::path::Path;

use cfgd_schema::DeliveryLimits;
use rusqlite::{OptionalExtension, params};

use super::StateStore;
use crate::composition::{Followed, check_place};
use crate::errors::{Result, StateError};

impl StateStore {
    /// Record what the source that delivered the file at `path` may write to,
    /// or drop the record when no source limits it any more.
    pub fn record_delivery_limits(
        &self,
        path: &Path,
        limits: Option<&DeliveryLimits>,
    ) -> Result<()> {
        let key = crate::to_posix_fs_key(path);
        let limits = limits.filter(|limits| !limits.allowed_target_paths.is_empty());
        let Some(limits) = limits else {
            self.conn.execute(
                "DELETE FROM delivery_limits WHERE file_path = ?1",
                params![key],
            )?;
            return Ok(());
        };
        let allowed = serde_json::to_string(&limits.allowed_target_paths)
            .map_err(|e| StateError::Database(e.to_string()))?;
        self.conn.execute(
            "INSERT OR REPLACE INTO delivery_limits (file_path, source, allowed_target_paths)
             VALUES (?1, ?2, ?3)",
            params![key, limits.source_name, allowed],
        )?;
        Ok(())
    }

    /// Refuse to restore or remove the file at `path` when a source delivered
    /// it, or a directory above it, and a symlinked directory now leads it out
    /// of what that source may write to.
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
        Ok(())
    }
}
