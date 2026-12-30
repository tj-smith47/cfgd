//! Directories deployed as copies: what each copy replaced, and taking one away
//! again without touching the files the user keeps beside it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::PathDisplayExt;
use crate::composition::{Followed, real_place};
use crate::config::FileStrategy;
use crate::errors::{CfgdError, FileError, Result, StateError};
use crate::output::{Printer, Role};
use crate::state::{FileBackupRecord, StateStore};

use super::restore::{RestoreOutcome, restore_file_from_backup};

/// Why a file whose original was not captured stays.
pub const TOO_LARGE_TO_RECORD: &str = "the file it replaced was too large to record";

/// A file a removal leaves on purpose, and why. Running the removal again would
/// leave it again.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeptFile {
    pub path: String,
    pub reason: String,
}

impl KeptFile {
    pub fn new(path: impl Into<String>, reason: impl std::fmt::Display) -> Self {
        Self {
            path: path.into(),
            reason: crate::output::collapse_to_subject_line(reason),
        }
    }
}

/// Whether `path` itself is a directory, a link to one excluded.
pub fn is_real_dir(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_dir())
}

/// Whether deploying `source` under `strategy` copies a directory file by file.
pub(super) fn copies_dir(source: &Path, strategy: FileStrategy) -> bool {
    !matches!(strategy, FileStrategy::Symlink | FileStrategy::Patch) && source.is_dir()
}

/// Refuse, with [`FileError::TargetIsSource`], a `target` that is the very file
/// or directory `source` names, reached by another path. Deploying one removes
/// what stands at the target first, which would delete the source.
///
/// Asked before every deploy that does not merge into the target
/// (`strategy: Patch` has no source). A link AT the target is not its source:
/// removing it leaves the source alone.
pub fn refuse_target_that_is_source(source: &Path, target: &Path) -> Result<()> {
    let (Some(source_dir), Some(target_dir)) = (source.parent(), target.parent()) else {
        return Ok(());
    };
    let (Some(source_name), Some(target_name)) = (source.file_name(), target.file_name()) else {
        return Ok(());
    };
    // One entry of a case-insensitive filesystem answers to both spellings.
    let same_name = source_name == target_name
        // same-path-ok: the names differ, so only the inode tells.
        || (source_name.eq_ignore_ascii_case(target_name) && crate::is_same_inode(source, target));
    if !same_name
        || crate::resolve_existing_ancestor(source_dir)
            != crate::resolve_existing_ancestor(target_dir)
    {
        return Ok(());
    }
    let link = target_dir
        .ancestors()
        .find(|dir| dir.is_symlink() && !source.starts_with(dir));
    Err(FileError::TargetIsSource {
        target: target.to_path_buf(),
        source_path: source.to_path_buf(),
        link: link.map(Path::to_path_buf),
    }
    .into())
}

/// Remove the file, link or empty directory at `path`. A directory that still
/// holds files is refused with [`FileError::DirectoryNotCleared`] naming them.
pub fn remove_deployed_entry(path: &Path) -> Result<()> {
    if is_real_dir(path) {
        let files = files_under(path)?.0;
        if !files.is_empty() {
            return Err(FileError::DirectoryNotCleared {
                path: path.to_path_buf(),
                files,
            }
            .into());
        }
        return Ok(remove_empty_dirs(path)?);
    }
    // Windows unlinks a directory link with `remove_dir` only. Asked of the link:
    // its destination may be gone.
    #[cfg(windows)]
    if std::os::windows::fs::FileTypeExt::is_symlink_dir(&path.symlink_metadata()?.file_type()) {
        return Ok(std::fs::remove_dir(path)?);
    }
    Ok(std::fs::remove_file(path)?)
}

/// Whether two files hold the same bytes. An unreadable one holds none.
fn same_bytes(a: &Path, b: &Path) -> bool {
    let len = |path: &Path| path.metadata().ok().map(|m| m.len());
    len(a) == len(b)
        && match (std::fs::read(a), std::fs::read(b)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
}

/// Whether deploying `source` over `target` replaces a file over 10 MB that is
/// not the one `source` holds, with no record of what cfgd left there. Such a
/// file may be the one cfgd deployed or an edit of it, so its content goes only
/// where a copy of it is kept.
pub(super) fn replaces_large_file_without_record(
    state: &StateStore,
    source: &Path,
    target: &Path,
    strategy: FileStrategy,
) -> Result<bool> {
    let paths = match copies_dir(source, strategy) {
        true => copied_paths(source, target)?,
        false => vec![(target.to_path_buf(), false)],
    };
    for (path, _) in paths.iter().filter(|(_, is_dir)| !is_dir) {
        let large = path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() > crate::MAX_BACKUP_FILE_SIZE);
        if !large {
            continue;
        }
        let from = match path.strip_prefix(target) {
            Ok(below) if !below.as_os_str().is_empty() => source.join(below),
            _ => source.to_path_buf(),
        };
        let recorded = state.deployed_hashes_for_path(&crate::to_posix_fs_key(path))?;
        if recorded.is_empty() && !same_bytes(&from, path) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Empty the directory `target` so that `copy`, made before cfgd wrote there, can
/// take its place. Every file in it must be one `copy` holds unchanged or one of
/// `deployed` whose original `copy` holds; any other refuses the whole removal
/// with [`FileError::DirectoryNotCleared`].
pub fn clear_for_copy(target: &Path, copy: &Path, deployed: &[KeptFile]) -> Result<()> {
    let (files, _) = files_under(target)?;
    let held = |path: &PathBuf| {
        let Ok(original) = path.strip_prefix(target).map(|below| copy.join(below)) else {
            return false;
        };
        let key = crate::to_posix_fs_key(path);
        match original.symlink_metadata() {
            Err(_) => false,
            Ok(_) if deployed.iter().any(|file| file.path == key) => true,
            Ok(meta) if meta.is_symlink() || path.is_symlink() => {
                std::fs::read_link(&original).ok() == std::fs::read_link(path).ok()
            }
            Ok(_) => same_bytes(&original, path),
        }
    };
    let theirs: Vec<PathBuf> = files.iter().filter(|path| !held(path)).cloned().collect();
    if !theirs.is_empty() {
        return Err(FileError::DirectoryNotCleared {
            path: target.to_path_buf(),
            files: theirs,
        }
        .into());
    }
    files
        .iter()
        .try_for_each(|path| remove_deployed_entry(path))?;
    Ok(remove_empty_dirs(target)?)
}

/// The files and links below `root`, and its directories with `root` first.
pub(super) fn files_under(root: &Path) -> std::io::Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let mut files = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    let mut next = 0;
    while next < dirs.len() {
        for entry in std::fs::read_dir(&dirs[next])? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                dirs.push(entry.path());
            } else {
                files.push(entry.path());
            }
        }
        next += 1;
    }
    files.sort_unstable();
    Ok((files, dirs))
}

fn remove_empty_dirs(root: &Path) -> std::io::Result<()> {
    let (_, dirs) = files_under(root)?;
    dirs.iter().rev().try_for_each(std::fs::remove_dir)
}

/// Every path under `target` a copy of the directory `source` writes, each
/// directory ahead of what it holds, with whether it is a directory. Links in
/// `source` are left out, as the copy leaves them out.
fn copied_paths(source: &Path, target: &Path) -> std::io::Result<Vec<(PathBuf, bool)>> {
    fn walk(source: &Path, target: PathBuf, out: &mut Vec<(PathBuf, bool)>) -> std::io::Result<()> {
        let entries = std::fs::read_dir(source)?;
        out.push((target.clone(), true));
        for entry in entries {
            let entry = entry?;
            let kind = entry.file_type()?;
            let below = target.join(entry.file_name());
            if kind.is_dir() {
                walk(&entry.path(), below, out)?;
            } else if kind.is_file() {
                out.push((below, false));
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(source, target.to_path_buf(), &mut out)?;
    Ok(out)
}

/// What stands at `path`: with `through_link`, a link and the content of the
/// file it leads to. One that leads nowhere is recorded on its own, because a
/// write replaces it.
pub(super) fn found_at(
    path: &Path,
    through_link: bool,
) -> std::io::Result<Option<crate::FileState>> {
    let found = match through_link {
        true => crate::capture_file_resolved_state(path),
        false => Ok(None),
    };
    match found.and_then(|found| match found {
        Some(found) => Ok(Some(found)),
        None => crate::capture_file_state(path),
    }) {
        // Nothing can stand below a file, and the write names what is in its way.
        Err(e) if e.kind() == std::io::ErrorKind::NotADirectory => Ok(None),
        found => found,
    }
}

impl super::Reconciler<'_> {
    /// Record what stands at `path` ahead of the write that replaces it, or that
    /// nothing does. `through_link` when that write follows a link.
    ///
    /// Without a record of its content the write could not be undone, so a file
    /// that is unreadable or over 10 MB is refused, unless it is `preserved`
    /// elsewhere, is the one cfgd left there, or is the same as `source`.
    pub(super) fn record_found(
        &self,
        apply_id: i64,
        path: &Path,
        through_link: bool,
        source: Option<&Path>,
        preserved: bool,
    ) -> Result<()> {
        self.record_or_refuse(apply_id, path, through_link, source, preserved, |why| {
            FileError::FileNotRecorded {
                path: path.to_path_buf(),
                why,
            }
        })
    }

    /// [`Self::record_found`] for a file cfgd edits in place, which it follows
    /// a link to. Moving it away would leave the edit nothing to go into, so the
    /// refusal says what to change about the file.
    pub(super) fn record_edited(
        &self,
        apply_id: i64,
        path: &Path,
        source: Option<&Path>,
    ) -> Result<()> {
        self.record_or_refuse(apply_id, path, true, source, false, |why| {
            FileError::EditNotRecorded {
                path: path.to_path_buf(),
                why,
            }
        })
    }

    fn record_or_refuse(
        &self,
        apply_id: i64,
        path: &Path,
        through_link: bool,
        source: Option<&Path>,
        preserved: bool,
        refused: impl Fn(String) -> FileError,
    ) -> Result<()> {
        // The key a rollback looks up: every writer of `file_backups.file_path`
        // folds with `to_posix_fs_key`, so a rollback finds the row a Windows
        // apply wrote and reopens the file that was backed up.
        let key = crate::to_posix_fs_key(path);
        let found = match found_at(path, through_link) {
            Ok(found) => found,
            Err(e) if preserved => {
                // tracing-ok: the rollback copy could not be stored; no row states it
                tracing::warn!("failed to record {} for rollback: {}", path.posix(), e);
                return Ok(());
            }
            Err(e) => return Err(refused(e.to_string()).into()),
        };
        let Some(found) = found else {
            return self.state.store_absent_backup(apply_id, &key);
        };
        if found.oversized
            && !preserved
            && !(self.state.deployed_hashes_for_path(&key)?).contains(&found.content_hash)
            && !source.is_some_and(|source| same_bytes(source, path))
        {
            return Err(refused("it is over 10 MB".to_string()).into());
        }
        self.state.store_file_backup(apply_id, &key, &found)
    }

    /// Record what stands where a rollback is about to restore `record`. The
    /// content behind a link is recorded only when the restore writes there.
    /// Otherwise undoing the rollback would write it over a file the rollback
    /// never changed, the source of a link cfgd deployed among them.
    ///
    /// Refused as [`Self::record_found`] is, when the restore writes anything: a
    /// `record` of a file too large to restore leaves the path as it is.
    pub(super) fn record_ahead_of_restore(
        &self,
        apply_id: i64,
        own: &DeploySources,
        record: &FileBackupRecord,
    ) -> Result<()> {
        let through_link = restored_through_link(record, own);
        let path = Path::new(&record.file_path);
        let untouched = record.oversized && !record.was_symlink;
        self.record_found(apply_id, path, through_link, None, untouched)?;
        if through_link && record.from_older {
            self.state
                .mark_backup_as_older(apply_id, &record.file_path)?;
        }
        Ok(())
    }

    /// Record what a rollback left at `path`, unless that is what it `found`.
    /// `users` when the record it restored holds content of the user's own.
    pub(super) fn record_put_back(
        &self,
        apply_id: i64,
        own: &DeploySources,
        restored: &FileBackupRecord,
        users: bool,
    ) -> Result<()> {
        let key = &restored.file_path;
        let path = Path::new(key);
        let through_link = restored_through_link(restored, own);
        let now = match is_real_dir(path) {
            true => None,
            false => found_at(path, through_link)?,
        };
        if now.is_none() {
            self.state.forget_written_hash(key)?;
        }
        let found = self.state.get_file_backup(apply_id, key)?;
        let unchanged = |found: FileBackupRecord| match &now {
            Some(now) => {
                found.existed
                    && found.was_symlink == now.is_symlink
                    && found.content_hash == now.content_hash
                    && found.symlink_target
                        == now.symlink_target.as_ref().map(crate::to_posix_fs_key)
            }
            None => !found.existed,
        };
        if found.is_some_and(unchanged) {
            return Ok(());
        }
        match &now {
            Some(now) => self.state.store_file_backup(apply_id, key, now)?,
            None => self.state.store_absent_backup(apply_id, key)?,
        }
        if through_link && restored.from_older {
            self.state.mark_backup_as_older(apply_id, key)?;
        }
        let as_restored = match &now {
            Some(now) => {
                restored.existed
                    && (restored.content_hash.is_empty()
                        || restored.holds_content_behind_link() && !through_link
                        || restored.content_hash == now.content_hash)
            }
            None => !restored.existed,
        };
        if users && as_restored {
            self.state.mark_backup_as_users(apply_id, key)?;
        }
        Ok(())
    }

    /// Record each path a copy of the directory `source` over `target` writes.
    /// Unless cfgd holds a `preserved` copy of the target, one whose content
    /// cannot be recorded refuses the copy before anything is written.
    pub(super) fn record_found_under(
        &self,
        apply_id: i64,
        source: &Path,
        target: &Path,
        whole: &super::WholeFiles,
        preserved: bool,
    ) -> Result<()> {
        let mut paths = copied_paths(source, target)?;
        paths.retain(|(path, is_dir)| *is_dir || !whole.is_patched_apart(path));
        self.state.in_transaction(|| {
            // A link or file the copy replaces with a directory. Reading on
            // through it would record files the copy never writes to.
            let mut replaced: Option<&Path> = None;
            for (path, is_dir) in &paths {
                if replaced.is_some_and(|r| path.starts_with(r)) {
                    self.state
                        .store_absent_backup(apply_id, &crate::to_posix_fs_key(path))?;
                } else if !is_real_dir(path) {
                    self.record_replaced(apply_id, source, target, path, preserved)?;
                    replaced = is_dir.then_some(path.as_path());
                }
            }
            Ok(())
        })
    }

    /// [`Self::record_found`] for a file in the directory `target`, whose whole
    /// deployment is refused with it.
    fn record_replaced(
        &self,
        apply_id: i64,
        source: &Path,
        target: &Path,
        path: &Path,
        preserved: bool,
    ) -> Result<()> {
        let below = path.strip_prefix(target).map(|below| source.join(below));
        self.record_or_refuse(
            apply_id,
            path,
            false,
            below.ok().as_deref(),
            preserved,
            |why| FileError::NotRecorded {
                dir: target.to_path_buf(),
                path: path.to_path_buf(),
                why,
            },
        )
    }

    /// Take away the directory at `target` so a link or file can stand there,
    /// recording every file for rollback. Files cfgd neither wrote nor holds a
    /// `preserved` copy of are the user's, and one of those refuses the whole
    /// removal before anything is touched, as does one whose content cannot be
    /// recorded.
    pub(super) fn clear_deployed_dir(
        &self,
        apply_id: i64,
        source: &Path,
        target: &Path,
        preserved: bool,
    ) -> Result<()> {
        let (files, _) = files_under(target)?;
        if !preserved {
            let key = crate::to_posix_fs_key(target);
            let mut ours: HashSet<String> =
                self.state.recorded_paths_under(&key)?.into_iter().collect();
            if source.is_dir() {
                ours.extend(
                    copied_paths(source, target)?
                        .iter()
                        .map(|(path, _)| crate::to_posix_fs_key(path)),
                );
            }
            let theirs: Vec<PathBuf> = files
                .iter()
                .filter(|path| !ours.contains(&crate::to_posix_fs_key(path)))
                .cloned()
                .collect();
            if !theirs.is_empty() {
                return Err(FileError::DirectoryNotCleared {
                    path: target.to_path_buf(),
                    files: theirs,
                }
                .into());
            }
        }
        self.state.in_transaction(|| {
            for path in &files {
                self.record_replaced(apply_id, source, target, path, preserved)?;
            }
            // The directory itself comes back with the files recorded in it.
            let key = crate::to_posix_fs_key(target);
            self.state.store_absent_backup(apply_id, &key)?;
            // One that held cfgd's own files alone is no original: what cfgd made
            // it over still is.
            for path in &files {
                let recorded = self
                    .state
                    .get_file_backup(apply_id, &crate::to_posix_fs_key(path))?;
                let displaced = self
                    .state
                    .displaced_backup_ids(&crate::to_posix_fs_key(path))?;
                if recorded.is_some_and(|record| displaced.contains(&record.id)) {
                    return Ok(());
                }
            }
            self.state.mark_backup_as_cfgds(apply_id, &key)
        })?;
        for path in &files {
            remove_deployed_entry(path)?;
        }
        Ok(remove_empty_dirs(target)?)
    }
}

/// Whether an ancestor of `path` is in `paths`.
pub(super) fn is_below(path: &Path, paths: &HashSet<&Path>) -> bool {
    path.ancestors().skip(1).any(|dir| paths.contains(dir))
}

/// Where cfgd reads what it deploys. A restore or a removal that a link leads
/// there would change or delete the original of a file.
#[derive(Debug, Clone, Default)]
pub struct DeploySources {
    /// Every directory a source can lie in: the config directory and the caches.
    pub roots: Vec<PathBuf>,
    /// The sources themselves: the declared files and directories, the module and
    /// profile trees, and the caches. The config directory may be a repository
    /// that holds deployed files as well, and those are not among them.
    pub sources: Vec<PathBuf>,
}

impl DeploySources {
    /// The directories and files a run with this config reads. `declared` holds
    /// the resolved source of every managed file and secret.
    pub fn of(
        config_dir: &Path,
        config_file: Option<&Path>,
        caches: &[PathBuf],
        declared: impl IntoIterator<Item = PathBuf>,
    ) -> Self {
        // module-dir-ok: the modules of the config itself, which may be a link elsewhere
        let modules = config_dir.join("modules");
        let trees = [modules].into_iter().chain(caches.iter().cloned());
        let sources = trees.clone();
        Self {
            roots: [config_dir.to_path_buf()]
                .into_iter()
                .chain(trees)
                .collect(),
            sources: sources
                .chain([config_dir.join("profiles")])
                .chain(config_file.map(Path::to_path_buf))
                .chain(declared)
                .collect(),
        }
    }
}

/// The one of `roots` that the link in `record` leads into. What stands there now
/// is not followed: a source file that became a link lies in one as well.
fn root_linked<'a>(record: &FileBackupRecord, roots: &'a [PathBuf]) -> Option<&'a PathBuf> {
    let place = real_place(&record.link_destination()?, Followed::Parent);
    roots
        .iter()
        .find(|dir| place.starts_with(crate::resolve_existing_ancestor(dir)))
}

/// Whether restoring `record` writes to the file that the link now at its path
/// leads to. The content behind any other link stays as it is.
fn restored_through_link(record: &FileBackupRecord, own: &DeploySources) -> bool {
    let same = |to: PathBuf| {
        crate::resolve_existing_ancestor(Path::new(&record.file_path))
            == crate::resolve_existing_ancestor(&to)
    };
    record.holds_content_behind_link()
        && record.link_destination().is_some_and(same)
        && !(record.from_older && root_linked(record, &own.roots).is_some())
}

/// Record that content hashing to `hash` was put back at `path`, or that what is
/// there now has none of cfgd's.
pub(super) fn note_restored(state: &StateStore, path: &Path, hash: Option<&str>) {
    let recorded = match hash {
        Some(hash) => state.record_undeclared_file(path, None, hash),
        None => state.forget_written_hash(&crate::to_posix_fs_key(path)),
    };
    if let Err(e) = recorded {
        // tracing-ok: the file is back; the next backup copies it once more
        tracing::warn!("failed to record {} as put back: {}", path.posix(), e);
    }
}

/// Put the file, link or absence that `record` holds back at its path, and record
/// what is there afterwards.
///
/// Content recorded behind a link is written to the file it leads to, unless the
/// source that wrote there may not. An earlier version recorded a link cfgd
/// deployed with the content of its source, in one of `own`. That content is not
/// written back: cfgd deploys from the file.
///
/// A link that is gone is put back only when the file it leads to holds what
/// cfgd has a record of: the restore would write over anything else.
pub fn restore_recorded_file(
    state: &StateStore,
    own: &DeploySources,
    record: &FileBackupRecord,
    printer: &Printer,
) -> RestoreOutcome {
    let path = Path::new(&record.file_path);
    let shown = crate::fold_home_in_text(&record.file_path);
    if record.from_older
        && let Some(dir) = root_linked(record, &own.roots)
    {
        let mut link = record.clone();
        link.content.clear();
        link.content_hash.clear();
        link.oversized = false;
        let outcome = restore_file_from_backup(path, &link, printer);
        if outcome == RestoreOutcome::Restored {
            note_restored(state, path, None);
        }
        let same = crate::capture_file_resolved_state(path)
            .is_ok_and(|now| now.is_some_and(|now| now.content_hash == record.content_hash));
        if !same && outcome != RestoreOutcome::Failed {
            printer.status_simple(
                Role::Warn,
                format!(
                    "leaving the content {shown} links to as it is: cfgd deploys files from {}",
                    crate::fold_home_in_text(&crate::to_posix_string(dir)),
                ),
            );
        }
        return outcome;
    }
    if let Err(e) = state.check_recorded_link(record) {
        printer.status_simple(
            Role::Warn,
            format!(
                "leaving {shown} in place: {}",
                crate::output::collapse_to_subject_line(&e)
            ),
        );
        return RestoreOutcome::Failed;
    }
    if let Some(dest) = unrecorded_behind_link(state, own, record) {
        printer.status_simple(
            Role::Warn,
            format!(
                "leaving {shown} in place: it was a link to {dest}, which holds content cfgd has \
                 no record of; make {shown} that link again and run this again to finish",
                dest = crate::fold_home_in_text(&crate::to_posix_string(&dest)),
            ),
        );
        return RestoreOutcome::Failed;
    }
    let outcome = restore_file_from_backup(path, record, printer);
    let holds_content = record.existed
        && !record.oversized
        && (!record.was_symlink || record.holds_content_behind_link());
    let hash = holds_content.then_some(record.content_hash.as_str());
    match outcome {
        RestoreOutcome::Restored | RestoreOutcome::Removed | RestoreOutcome::LinkAlone => {
            note_restored(state, path, hash);
        }
        RestoreOutcome::Skipped if hash.is_some() => note_restored(state, path, hash),
        RestoreOutcome::Skipped | RestoreOutcome::TooLarge | RestoreOutcome::Failed => {}
    }
    outcome
}

/// The file that restoring `record` would write over by putting its link back,
/// when nothing records what that file holds now. A link still at the path is
/// not asked about: a rollback records the content behind it first.
fn unrecorded_behind_link(
    state: &StateStore,
    own: &DeploySources,
    record: &FileBackupRecord,
) -> Option<PathBuf> {
    if !record.holds_content_behind_link() || restored_through_link(record, own) {
        return None;
    }
    let dest = crate::resolve_existing_ancestor(&record.link_destination()?);
    let recorded = match found_at(&dest, false) {
        Ok(None) => true,
        Ok(Some(now)) => {
            now.content_hash == record.content_hash
                || state
                    .is_recorded_behind_link(&record.file_path, &now.content_hash)
                    .unwrap_or(false)
        }
        Err(_) => false,
    };
    (!recorded).then_some(dest)
}

/// Put every recorded path back as `records` hold it, handing each outcome to
/// `settled`, and return the directories that should have gone and still hold
/// files, with those files.
///
/// What did not exist goes first, a parent ahead of its children, so a link
/// standing where a directory was is gone before anything below it is touched.
/// Directories follow, children first, and a directory with content to restore
/// below it stays. Nothing is reached through a link that is itself put back:
/// what lies behind it belongs to the link's destination, and nothing that
/// [`StateStore::check_recorded_place`] refuses is touched.
pub(super) fn put_back(
    state: &StateStore,
    own: &DeploySources,
    records: &[&FileBackupRecord],
    printer: &Printer,
    mut settled: impl FnMut(&FileBackupRecord, RestoreOutcome),
) -> Vec<(PathBuf, Vec<PathBuf>)> {
    let refused = |path: &str| {
        let Err(e) = state.check_recorded_place(Path::new(path), &own.sources) else {
            return false;
        };
        printer.status_simple(
            Role::Warn,
            format!(
                "leaving {} in place: {}",
                crate::fold_home_in_text(path),
                crate::output::collapse_to_subject_line(&e)
            ),
        );
        true
    };
    let mut restores = Vec::with_capacity(records.len());
    let mut removals = Vec::with_capacity(records.len());
    for record in records {
        if record.existed {
            restores.push(*record);
        } else {
            removals.push(*record);
        }
    }
    restores.sort_unstable_by(|a, b| a.file_path.cmp(&b.file_path));
    removals.sort_unstable_by(|a, b| a.file_path.cmp(&b.file_path));

    let held: HashSet<&Path> = restores.iter().map(|r| Path::new(&r.file_path)).collect();
    restores.retain(|r| !is_below(Path::new(&r.file_path), &held));

    let mut dirs = Vec::new();
    for record in removals {
        let path = Path::new(&record.file_path);
        let behind_a_link = || {
            path.ancestors()
                .skip(1)
                .any(|dir| held.contains(dir) && dir.is_symlink())
        };
        if behind_a_link() {
            continue;
        }
        if refused(&record.file_path) {
            settled(record, RestoreOutcome::Failed);
        } else if is_real_dir(path) {
            dirs.push(record);
        } else {
            settled(record, restore_file_from_backup(path, record, printer));
        }
    }
    let mut left: Vec<&Path> = Vec::new();
    for record in dirs.into_iter().rev() {
        let below = format!("{}/", record.file_path);
        let first = restores.partition_point(|r| r.file_path.as_str() < below.as_str());
        if restores
            .get(first)
            .is_some_and(|r| r.file_path.starts_with(&below))
        {
            continue;
        }
        let dir = Path::new(&record.file_path);
        if std::fs::remove_dir(dir).is_err() {
            left.retain(|inner| !inner.starts_with(dir));
            left.push(dir);
        }
    }
    for record in restores {
        if refused(&record.file_path) {
            settled(record, RestoreOutcome::Failed);
            continue;
        }
        let outcome = restore_recorded_file(state, own, record, printer);
        let shown = crate::fold_home_in_text(&record.file_path);
        let unrestored = match outcome {
            RestoreOutcome::TooLarge => Some(format!("leaving {shown} in place")),
            RestoreOutcome::LinkAlone => Some(format!("put back the link {shown} alone")),
            _ => None,
        };
        if let Some(done) = unrestored {
            printer.status_simple(Role::Warn, format!("{done}: {TOO_LARGE_TO_RECORD}"));
        }
        settled(record, outcome);
    }
    left.into_iter()
        .filter_map(|dir| {
            let files = match files_under(dir) {
                Ok((files, _)) if files.is_empty() && remove_empty_dirs(dir).is_ok() => {
                    return None;
                }
                Ok((files, _)) if !files.is_empty() => files,
                // Unreadable or not removable: the directory itself is in the way.
                _ => vec![dir.to_path_buf()],
            };
            Some((dir.to_path_buf(), files))
        })
        .collect()
}

/// Take back a directory cfgd deployed as a copy: each file it wrote is deleted
/// or replaced by the one it displaced, then the directories it created are
/// removed. The files in `spared` are left as they are. Nothing is done when a
/// file or link stands at `target`. A file left because its original is unknown
/// or was too large to record is added to `kept`.
///
/// Refused with [`FileError::DirectoryNotCleared`] when a directory cfgd created
/// holds files it has no record of writing; those stay, and cfgd's own are gone.
/// Refused with [`FileError::DirectoryNotWithdrawn`] when one of cfgd's own could
/// not be deleted or replaced.
pub fn withdraw_deployed_dir(
    state: &StateStore,
    target: &Path,
    spared: &HashSet<String>,
    own: &DeploySources,
    printer: &Printer,
    kept: &mut Vec<KeptFile>,
) -> Result<()> {
    if target.symlink_metadata().is_ok() && !is_real_dir(target) {
        return Ok(());
    }
    let key = crate::to_posix_fs_key(target);
    let mut paths = state.recorded_paths_under(&key)?;
    if paths.is_empty() {
        return match is_real_dir(target) {
            true => remove_deployed_entry(target),
            false => Ok(()),
        };
    }
    paths.push(key);
    let mut records = Vec::with_capacity(paths.len());
    let mut unknown = HashSet::new();
    for path in paths.iter().filter(|path| !spared.contains(*path)) {
        match state.displaced_backup_for_path(path) {
            Ok(record) => records.extend(record),
            Err(CfgdError::State(e @ StateError::OriginalUnknown { .. })) => {
                printer.status_simple(
                    Role::Warn,
                    format!("leaving {} in place: {e}", crate::fold_home_in_text(path)),
                );
                kept.push(KeptFile::new(path, &e));
                unknown.insert(path.as_str());
            }
            Err(e) => return Err(e),
        }
    }
    let records: Vec<&FileBackupRecord> = records.iter().collect();
    let mut failed = false;
    let left = put_back(state, own, &records, printer, |record, outcome| {
        failed |= matches!(outcome, RestoreOutcome::Failed);
        if matches!(
            outcome,
            RestoreOutcome::TooLarge | RestoreOutcome::LinkAlone
        ) {
            kept.push(KeptFile::new(&record.file_path, TOO_LARGE_TO_RECORD));
        }
    });
    if failed {
        return Err(FileError::DirectoryNotWithdrawn {
            path: target.to_path_buf(),
        }
        .into());
    }
    let mut files: Vec<PathBuf> = left.into_iter().flat_map(|(_, files)| files).collect();
    files.retain(|path| {
        let key = crate::to_posix_fs_key(path);
        !spared.contains(&key) && !unknown.contains(key.as_str())
    });
    if files.is_empty() {
        return Ok(());
    }
    Err(FileError::DirectoryNotCleared {
        path: target.to_path_buf(),
        files,
    }
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_is_removed_whatever_it_leads_to_and_its_destination_stays() {
        let tmp = tempfile::TempDir::new().unwrap();
        let link = tmp.path().join("link");
        for (dir, dangling) in [(true, false), (true, true), (false, false), (false, true)] {
            let dest = tmp.path().join("dest");
            match dir {
                true => {
                    std::fs::create_dir(&dest).unwrap();
                    std::fs::write(dest.join("file"), "kept").unwrap();
                }
                false => std::fs::write(&dest, "kept").unwrap(),
            }
            crate::create_symlink(&dest, &link).unwrap();
            let remove_dest = || match dir {
                true => std::fs::remove_dir_all(&dest).unwrap(),
                false => std::fs::remove_file(&dest).unwrap(),
            };
            if dangling {
                remove_dest();
            }
            remove_deployed_entry(&link).unwrap();
            assert!(link.symlink_metadata().is_err(), "{dir} {dangling}");
            if !dangling {
                let kept = if dir { dest.join("file") } else { dest.clone() };
                assert_eq!(std::fs::read_to_string(kept).unwrap(), "kept", "{dir}");
                remove_dest();
            }
        }
    }
}
