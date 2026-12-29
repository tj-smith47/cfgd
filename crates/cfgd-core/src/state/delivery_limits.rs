use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use cfgd_schema::DeliveryLimits;
use rusqlite::{OptionalExtension, params};

use super::StateStore;
use super::types::FileBackupRecord;
use crate::composition::{Followed, ListedDirs, NewLinks, check_place, link_key, real_place};
use crate::errors::CompositionError;
use crate::errors::{FileError, Result, StateError};

/// One row of `delivery_limits`.
#[derive(PartialEq, Eq, Hash)]
struct LimitsRow {
    file_path: String,
    source: String,
    allowed: String,
}

impl LimitsRow {
    fn of(path: &Path, limits: Option<&DeliveryLimits>) -> Result<Self> {
        let unlimited = DeliveryLimits::default();
        let limits = limits.unwrap_or(&unlimited);
        Ok(Self {
            file_path: crate::to_posix_fs_key(path),
            source: limits.source_name.clone(),
            allowed: serde_json::to_string(&limits.allowed_target_paths)
                .map_err(|e| StateError::Database(e.to_string()))?,
        })
    }
}

impl StateStore {
    /// Record what the source that delivered the file at `path` may write to,
    /// or that nothing limits it. Without a row, neither is known.
    pub fn record_delivery_limits(
        &self,
        path: &Path,
        limits: Option<&DeliveryLimits>,
    ) -> Result<()> {
        self.store_limits(&LimitsRow::of(path, limits)?)
    }

    /// Record the limits of each declared file where the record is missing or
    /// says something else: one already in place when limits were first recorded
    /// has none, and one that changed owner without a write names the last owner.
    pub fn fill_in_delivery_limits(
        &self,
        files: &[(PathBuf, Option<&DeliveryLimits>)],
    ) -> Result<()> {
        let recorded: HashSet<LimitsRow> = self
            .conn
            .prepare_cached("SELECT file_path, source, allowed_target_paths FROM delivery_limits")?
            .query_map([], |row| {
                Ok(LimitsRow {
                    file_path: row.get(0)?,
                    source: row.get(1)?,
                    allowed: row.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut stale = Vec::new();
        for (path, limits) in files {
            let row = LimitsRow::of(path, *limits)?;
            if !recorded.contains(&row) {
                stale.push(row);
            }
        }
        if stale.is_empty() {
            return Ok(());
        }
        self.in_transaction(|| stale.iter().try_for_each(|row| self.store_limits(row)))
    }

    /// Every deployed file with no record of its limits, nor of a directory above
    /// it, and the layer recorded as delivering it. A path recorded for two
    /// layers is left out: either may have written it.
    pub fn files_without_limits(&self) -> Result<Vec<(PathBuf, String)>> {
        let files: Vec<(PathBuf, String)> = self
            .conn
            .prepare_cached(
                "SELECT file_path, MIN(source) FROM (
                     SELECT resource_id AS file_path, source FROM managed_resources
                      WHERE resource_type = 'file'
                     UNION
                     SELECT m.file_path, r.source FROM module_file_manifest AS m
                       JOIN managed_resources AS r
                         ON r.resource_type = 'module'
                        AND substr(r.resource_id, 1, length(m.module_name) + 1)
                            = m.module_name || ':')
                  WHERE file_path NOT IN (SELECT file_path FROM delivery_limits)
                  GROUP BY file_path HAVING COUNT(DISTINCT source) = 1",
            )?
            .query_map([], |row| {
                Ok((PathBuf::from(row.get::<_, String>(0)?), row.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut unknown = Vec::new();
        for (path, owner) in files {
            if self.recorded_limits(&path)?.is_none() {
                unknown.push((path, owner));
            }
        }
        Ok(unknown)
    }

    /// The source recorded as delivering the file at `file_path`, empty for one the
    /// local config delivered. `None` when an earlier version deployed it and
    /// recorded neither.
    pub(crate) fn recorded_deliverer(&self, file_path: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .prepare_cached("SELECT source FROM delivery_limits WHERE file_path = ?1")?
            .query_row(params![file_path], |row| row.get(0))
            .optional()?)
    }

    /// [`Self::recorded_deliverer`] of every file that has one.
    pub(crate) fn recorded_deliverers(&self) -> Result<HashMap<String, String>> {
        Ok(self
            .conn
            .prepare_cached("SELECT file_path, source FROM delivery_limits")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn store_limits(&self, row: &LimitsRow) -> Result<()> {
        self.conn
            .prepare_cached(
                "INSERT OR REPLACE INTO delivery_limits
                     (file_path, source, allowed_target_paths) VALUES (?1, ?2, ?3)",
            )?
            .execute(params![row.file_path, row.source, row.allowed])?;
        Ok(())
    }

    /// Drop the record of every file `source` delivered that is gone from disk: a
    /// link made at one of those paths later is the user's.
    pub fn forget_absent_deliveries(&self, source: &str) -> Result<()> {
        let delivered = self
            .conn
            .prepare("SELECT file_path FROM delivery_limits WHERE source = ?1")?
            .query_map(params![source], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        delivered
            .iter()
            .try_for_each(|path| self.forget_delivery_if_absent(path))
    }

    /// Drop the record of what delivered the file at `file_path` when nothing is
    /// left there. A path that cannot be looked at keeps its record.
    pub(super) fn forget_delivery_if_absent(&self, file_path: &str) -> Result<()> {
        let gone = Path::new(file_path)
            .symlink_metadata()
            .is_err_and(|e| matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory));
        if gone {
            self.conn
                .prepare_cached("DELETE FROM delivery_limits WHERE file_path = ?1")?
                .execute(params![file_path])?;
        }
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
        let delivery = Delivery {
            limits: std::slice::from_ref(limits),
            target: target.to_path_buf(),
            followed,
            link_to: None,
        };
        self.delivery_checks()
            .refusals(&[delivery])
            .pop()
            .map_or(Ok(()), |(_, refusal)| Err(refusal))
    }

    /// The links this store records as delivered, for judging what a run would
    /// write.
    pub fn delivery_checks(&self) -> DeliveryChecks<'_> {
        DeliveryChecks::reading(|| self.delivered_links())
    }

    /// Give a store read as an earlier version left it an empty `delivery_limits`
    /// of its own, held in memory, where that version made none.
    fn stand_in_for_missing_limits(&self) -> Result<()> {
        let missing = self.conn.query_row(
            "SELECT NOT EXISTS (SELECT 1 FROM sqlite_master
                                     WHERE type = 'table' AND name = 'delivery_limits')",
            [],
            |row| row.get::<_, bool>(0),
        )?;
        if missing {
            self.conn.execute_batch(
                "PRAGMA temp_store = MEMORY;
                 CREATE TEMP TABLE delivery_limits (file_path TEXT, source TEXT);",
            )?;
        }
        Ok(())
    }

    /// The [`link_key`] of every link on disk that a source delivered. A file with
    /// no record of limits counts by the layer the apply recorded for it or for
    /// its module.
    fn delivered_links(&self) -> Result<HashSet<String>> {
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
                links.insert(link_key(
                    &real_place(&path, Followed::Parent),
                    crate::PATHS_IGNORE_CASE,
                ));
            }
        }
        Ok(links)
    }

    /// Refuse to restore or remove the file at `path` when a source delivered
    /// it, or a directory above it, and a symlinked directory now leads it out
    /// of what that source may write to. With no record of either, any link
    /// above the file refuses it: a source may have delivered both.
    ///
    /// Refused as well, whoever declared the file, when a link leads it to
    /// one of `sources`, the files and directories cfgd deploys from.
    pub fn check_recorded_place(&self, path: &Path, sources: &[PathBuf]) -> Result<()> {
        if let Some(link) = link_above(path) {
            let place = real_place(path, Followed::Parent);
            let inside =
                |source: &&PathBuf| place.starts_with(crate::resolve_existing_ancestor(source));
            if let Some(source) = sources.iter().find(inside) {
                let shown = |path: &Path| crate::fold_home_in_text(&crate::to_posix_string(path));
                return Err(FileError::LeadsToOwnSource {
                    path: shown(path),
                    link: shown(link),
                    source_path: shown(source),
                }
                .into());
            }
        }
        if let Some(limits) = self.recorded_limits(path)? {
            return Ok(self.check_delivery(&limits, path, Followed::Parent)?);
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

    /// Refuse to restore what `record` holds of the file behind a link when that
    /// link leads out of what the source that wrote through it may write to, or
    /// when there is no record of what wrote through it.
    pub(crate) fn check_recorded_link(&self, record: &FileBackupRecord) -> Result<()> {
        if !record.holds_content_behind_link() {
            return Ok(());
        }
        let Some(limits) = self.recorded_limits(Path::new(&record.file_path))? else {
            return Err(StateError::LinkWriterUnknown {
                path: crate::fold_home_in_text(&record.file_path),
            }
            .into());
        };
        if let Some(to) = record.link_destination() {
            self.check_delivery(&limits, &to, Followed::Link)?;
        }
        Ok(())
    }

    /// What was recorded for the file at `path`, or for the nearest directory
    /// above it that has a record.
    fn recorded_limits(&self, path: &Path) -> Result<Option<DeliveryLimits>> {
        let keys: Vec<String> = path.ancestors().map(crate::to_posix_fs_key).collect();
        let keys = serde_json::to_string(&keys).map_err(|e| StateError::Database(e.to_string()))?;
        // Each key continues the one above it, so the longest is the nearest.
        let row: Option<(String, String)> = self
            .conn
            .prepare_cached(
                "SELECT source, allowed_target_paths FROM delivery_limits
                 WHERE file_path IN (SELECT value FROM json_each(?1))
                 ORDER BY length(file_path) DESC LIMIT 1",
            )?
            .query_row(params![keys], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        row.map(|(source_name, allowed)| {
            Ok(DeliveryLimits {
                source_name,
                allowed_target_paths: serde_json::from_str(&allowed)
                    .map_err(|e| StateError::Database(e.to_string()))?,
                ..Default::default()
            })
        })
        .transpose()
    }
}

/// One path a run would write to.
pub(crate) struct Delivery<'l> {
    /// What each source behind it is held to; empty for the user's own.
    pub(crate) limits: &'l [DeliveryLimits],
    /// The path, with `~` expanded.
    pub(crate) target: PathBuf,
    pub(crate) followed: Followed,
    /// Where the link leads when a link is what the run puts there.
    pub(crate) link_to: Option<PathBuf>,
}

/// The links that sources have delivered to this machine, read when a listed
/// directory is first found behind a link. When they cannot be read, every link
/// counts as one of them.
pub struct DeliveryChecks<'a> {
    read: Box<dyn Fn() -> Result<HashSet<String>> + 'a>,
    links: OnceCell<Result<HashSet<String>>>,
}

impl<'a> DeliveryChecks<'a> {
    fn reading(read: impl Fn() -> Result<HashSet<String>> + 'a) -> Self {
        Self {
            read: Box::new(read),
            links: OnceCell::new(),
        }
    }

    /// The links recorded in the state database at `db`, which is neither
    /// created nor changed. `None` and a file that is not there record none.
    pub fn recorded_at(db: Option<PathBuf>) -> Self {
        Self::reading(move || match &db {
            Some(db) if super::store_exists(db)? => {
                let store = StateStore::open_read_only(db)?;
                store.stand_in_for_missing_limits()?;
                store.delivered_links()
            }
            _ => Ok(HashSet::new()),
        })
    }

    /// Why each of `deliveries` that symlinks lead out of its source's list is
    /// refused, beside that source, in their order. The links in the list are
    /// judged as made already, whichever of them the run writes first. A path
    /// refused only because the recorded links cannot be read is refused as
    /// one that could not be checked.
    pub(crate) fn refusals(&self, deliveries: &[Delivery<'_>]) -> Vec<(String, CompositionError)> {
        let new = NewLinks::new(deliveries.iter().filter_map(|delivery| {
            let to = delivery.link_to.clone()?;
            let by_source = !delivery.limits.is_empty();
            Some((delivery.target.clone(), to, by_source))
        }));
        let dirs = ListedDirs::default();
        let delivered = |link: &Path| {
            self.links
                .get_or_init(|| (self.read)())
                .as_ref()
                .map_or(true, |links| {
                    links.contains(&link_key(link, crate::PATHS_IGNORE_CASE))
                })
        };
        let mut refusals = Vec::new();
        for delivery in deliveries {
            let Delivery {
                target, followed, ..
            } = delivery;
            refusals.extend(delivery.limits.iter().filter_map(|limits| {
                let check = |delivered: &dyn Fn(&Path) -> bool| {
                    check_place(limits, target, *followed, &dirs, delivered, &new)
                };
                let refusal = match (check(&delivered).err()?, self.links.get()) {
                    (
                        CompositionError::PathLeadsOutside {
                            source_name,
                            path,
                            place,
                        },
                        Some(Err(e)),
                    ) if check(&|_| false).is_ok() => CompositionError::PathUnchecked {
                        source_name,
                        path,
                        place,
                        reason: e.to_string(),
                    },
                    (refusal, _) => refusal,
                };
                Some((limits.source_name.clone(), refusal))
            }));
        }
        refusals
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

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(source: &str, allowed: &str) -> DeliveryLimits {
        DeliveryLimits {
            source_name: source.to_string(),
            allowed_target_paths: vec![allowed.to_string()],
            ..Default::default()
        }
    }

    #[test]
    fn a_file_without_limits_is_listed_with_the_one_layer_that_delivered_it() {
        let store = StateStore::open_in_memory().unwrap();
        let row = |kind: &str, id: &str, source: &str| {
            store
                .upsert_managed_resource(kind, id, kind, None, source, None, None)
                .unwrap();
        };
        for (path, source) in [
            ("/known", "acme"),
            ("/dir/below", "acme"),
            ("/acme", "acme"),
            ("/mine", "local"),
            ("/both", "local"),
        ] {
            row("file", path, source);
        }
        row("module", "m:files:2", "acme");
        let apply = store.record_apply("test", "hash", crate::state::ApplyStatus::Success, None);
        let apply = apply.unwrap();
        for path in ["/module", "/both"] {
            store
                .upsert_module_file("m", path, "hash", "Copy", apply)
                .unwrap();
        }
        for path in ["/known", "/dir"] {
            store
                .record_delivery_limits(Path::new(path), Some(&limits("acme", "/")))
                .unwrap();
        }
        let mut files = store.files_without_limits().unwrap();
        files.sort();
        let expected = [("/acme", "acme"), ("/mine", "local"), ("/module", "acme")]
            .map(|(path, owner)| (PathBuf::from(path), owner.to_string()));
        assert_eq!(files, expected);
    }

    #[test]
    fn a_delivered_link_is_known_by_every_spelling_that_opens_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::open_in_memory().unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let linked = dir.path().join("ACME");
        crate::create_symlink(&outside, &linked).unwrap();
        let any = limits("acme", "/");
        store.record_delivery_limits(&linked, Some(&any)).unwrap();

        // Listed in lower case. Where paths ignore case that is the link.
        let listed = dir.path().join("acme");
        let list = limits("acme", &format!("{}/", crate::to_posix_string(&listed)));
        let judged = store.check_delivery(&list, &listed.join("f"), Followed::Parent);
        assert_eq!(judged.is_err(), crate::PATHS_IGNORE_CASE, "{judged:?}");
    }

    #[test]
    fn the_nearest_recorded_directory_answers_for_a_file() {
        let store = StateStore::open_in_memory().unwrap();
        let root = Path::new("/srv/app");
        let found = |path: &Path| {
            let limits = store.recorded_limits(path).unwrap();
            limits.map(|limits| limits.source_name)
        };
        store
            .record_delivery_limits(root, Some(&limits("far", "/")))
            .unwrap();
        store
            .record_delivery_limits(&root.join("a/b"), Some(&limits("near", "/")))
            .unwrap();
        assert_eq!(found(&root.join("a/b/c/f")).as_deref(), Some("near"));
        assert_eq!(found(&root.join("a/b")).as_deref(), Some("near"));
        assert_eq!(found(&root.join("a/f")).as_deref(), Some("far"));
        assert_eq!(found(Path::new("/srv/apple")), None);
        assert_eq!(found(Path::new("/srv")), None);
    }

    #[test]
    fn two_spellings_of_a_link_share_a_key_only_where_paths_ignore_case() {
        let [upper, lower] = ["/srv/ACME", "/srv/acme"].map(Path::new);
        assert_eq!(link_key(upper, true), link_key(lower, true));
        assert_ne!(link_key(upper, false), link_key(lower, false));
    }

    /// Inside a batch the rows go with the batch, and on their own all together.
    #[test]
    fn a_file_is_forgotten_whole_or_stays_on_record() {
        let store = StateStore::open_in_memory().unwrap();
        let key = "/home/u/conf";
        let apply = store
            .record_apply("default", "h", crate::state::ApplyStatus::Success, None)
            .unwrap();
        store
            .upsert_module_file("m", key, "h", "Copy", apply)
            .unwrap();
        let any = limits("acme", "/");
        store
            .record_delivery_limits(Path::new(key), Some(&any))
            .unwrap();
        store
            .upsert_managed_resource("file", key, "file", None, "acme", None, None)
            .unwrap();
        let on_record = || {
            let limits = store.recorded_deliverer(key).unwrap().is_some();
            let file = store.managed_resources().unwrap().len() == 1;
            (store.is_module_deployed_file(key).unwrap(), limits, file)
        };

        store
            .conn
            .execute_batch(
                "CREATE TRIGGER refuse BEFORE DELETE ON managed_resources
                 BEGIN SELECT RAISE(ABORT, 'refused'); END",
            )
            .unwrap();
        store.forget_deployed_file(key).unwrap_err();
        assert_eq!(on_record(), (true, true, true));

        store.conn.execute_batch("DROP TRIGGER refuse").unwrap();
        store
            .in_transaction(|| {
                store.forget_deployed_file(key)?;
                Err::<(), _>(crate::errors::CfgdError::from(
                    crate::errors::StateError::Database("stopped".into()),
                ))
            })
            .unwrap_err();
        assert_eq!(on_record(), (true, true, true));

        store.forget_deployed_file(key).unwrap();
        assert_eq!(on_record(), (false, false, false));
    }

    #[test]
    fn a_link_made_where_a_delivered_file_was_taken_back_is_the_users() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::open_in_memory().unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let any = limits("acme", "/");
        for taken_back in [true, false] {
            let target = dir.path().join(format!("conf-{taken_back}"));
            let key = crate::to_posix_fs_key(&target);
            store.record_delivery_limits(&target, Some(&any)).unwrap();
            if taken_back {
                store.forget_deployed_file(&key).unwrap();
            } else {
                // Its module is deleted while the file is gone already.
                store.delete_module_file_rows(&[("m", &key)]).unwrap();
            }
            crate::create_symlink(&outside, &target).unwrap();
            let list = limits("acme", &format!("{}/", crate::to_posix_string(&target)));
            store
                .check_delivery(&list, &target.join("f"), Followed::Parent)
                .unwrap();

            // One still there is the source's, whatever forgets the module.
            store.record_delivery_limits(&target, Some(&any)).unwrap();
            store.delete_module_file_rows(&[("m", &key)]).unwrap();
            store
                .check_delivery(&list, &target.join("f"), Followed::Parent)
                .unwrap_err();
        }
    }

    #[test]
    fn one_plan_reads_the_delivered_links_once_and_the_next_one_again() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::open_in_memory().unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let linked = dir.path().join("linked");
        crate::create_symlink(&outside, &linked).unwrap();
        let list = limits("acme", &format!("{}/", crate::to_posix_string(&linked)));
        let delivery = Delivery {
            limits: std::slice::from_ref(&list),
            target: linked.join("f"),
            followed: Followed::Parent,
            link_to: None,
        };
        let allows = |checks: &DeliveryChecks| {
            let deliveries = std::slice::from_ref(&delivery);
            checks.refusals(deliveries).is_empty()
        };

        let checks = store.delivery_checks();
        assert!(allows(&checks));
        store
            .record_delivery_limits(&linked, Some(&limits("acme", "/")))
            .unwrap();
        assert!(allows(&checks));
        assert!(!allows(&store.delivery_checks()));
    }

    #[test]
    fn a_link_nobody_could_look_up_is_unchecked_and_one_that_leads_out_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let linked = dir.path().join("linked");
        crate::create_symlink(&outside, &linked).unwrap();
        let checks =
            DeliveryChecks::reading(|| Err(StateError::Database("no permission".into()).into()));
        let refusal = |listed: &Path| {
            let list = limits("acme", &format!("{}/", crate::to_posix_string(listed)));
            let delivery = Delivery {
                limits: std::slice::from_ref(&list),
                target: linked.join("f"),
                followed: Followed::Parent,
                link_to: None,
            };
            checks.refusals(&[delivery]).pop().unwrap().1
        };

        let unchecked = refusal(&linked);
        assert!(
            matches!(&unchecked, CompositionError::PathUnchecked { reason, .. }
                if reason.contains("no permission")),
            "{unchecked}"
        );
        let elsewhere = refusal(&dir.path().join("elsewhere"));
        assert!(
            matches!(elsewhere, CompositionError::PathLeadsOutside { .. }),
            "{elsewhere}"
        );
    }

    #[test]
    fn the_limits_of_a_file_follow_its_owner_and_are_written_only_when_they_change() {
        let store = StateStore::open_in_memory().unwrap();
        let path = PathBuf::from("/home/u/conf");
        let recorded = || {
            store
                .conn
                .query_row(
                    "SELECT source, allowed_target_paths FROM delivery_limits",
                    [],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .unwrap()
        };
        let (acme, wider) = (limits("acme", "~/a"), limits("acme", "~/"));
        for (owner, source, allowed) in [
            (None, "", "[]"),
            (Some(&acme), "acme", r#"["~/a"]"#),
            (Some(&wider), "acme", r#"["~/"]"#),
            (None, "", "[]"),
        ] {
            let before = store.conn.total_changes();
            for _ in 0..2 {
                store
                    .fill_in_delivery_limits(&[(path.clone(), owner)])
                    .unwrap();
            }
            assert_eq!(recorded(), (source.to_string(), allowed.to_string()));
            assert_eq!(store.conn.total_changes() - before, 1, "{source}");
        }
    }

    #[test]
    fn a_link_above_a_file_is_the_nearest_one_and_never_the_file_itself() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = crate::resolve_existing_ancestor(tmp.path());
        std::fs::create_dir_all(root.join("real/deep")).unwrap();
        crate::create_symlink(&root.join("real"), &root.join("linked")).unwrap();
        let file = root.join("linked/deep/file");
        assert_eq!(link_above(&file), Some(root.join("linked").as_path()));
        assert_eq!(link_above(&root.join("real/deep/file")), None);
        assert_eq!(link_above(&root.join("linked")), None);

        // The one leading to the home directory is the system's.
        crate::with_test_home(&root.join("linked/deep"), || {
            assert_eq!(link_above(&file), None);
        });
    }
}
