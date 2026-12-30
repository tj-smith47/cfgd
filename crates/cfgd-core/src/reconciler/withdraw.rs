//! Taking back a file cfgd deployed that the config no longer declares, by a
//! removal command or by the next full apply.

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::PathDisplayExt;
use crate::config::{LOCAL_LAYER, ResolvedProfile};
use crate::errors::{CfgdError, FileError, Result, StateError};
use crate::modules::{ResolvedModule, resolve_profile_module_name};
use crate::output::{Printer, Role, collapse_to_subject_line};
use crate::providers::{FileAction, NoteSink};
use crate::state::{FileBackupRecord, StateStore};

use super::restore::RestoreOutcome;
use super::tree::{
    DeploySources, KeptFile, TOO_LARGE_TO_RECORD, clear_for_copy, files_under, is_real_dir,
    note_restored, remove_deployed_entry, restore_recorded_file, withdraw_deployed_dir,
};
use super::whole_files::{WholeFiles, WholeWrites};

/// Why a deployed file outlives its declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stays {
    /// The bytes on disk are no longer the ones cfgd recorded.
    Modified,
    /// cfgd holds no record of the bytes it deployed.
    Unrecorded,
}

impl std::fmt::Display for Stays {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Modified => "modified since cfgd deployed it",
            Self::Unrecorded => "cfgd has no record of the content it deployed",
        })
    }
}

/// What taking back a set of deployed files does with each one.
#[derive(Debug, Default)]
pub struct Judged {
    /// Files still holding what cfgd deployed, to delete or restore.
    pub going: Vec<String>,
    pub kept: Vec<(String, Stays)>,
    /// Files the rest of the config declares.
    pub wanted: Vec<String>,
    /// Files inside a directory in `going` that stay where they are.
    pub spared: HashSet<String>,
}

impl Judged {
    /// Judge the file or directory cfgd deployed at `id`, touching nothing.
    /// `declared` holds the [`crate::to_posix_fs_key`] of every file that is
    /// still wanted. A link into one of the directories in `own`, which cfgd
    /// deploys from, goes whatever its destination holds now.
    pub fn judge(
        &mut self,
        state: &StateStore,
        declared: &HashSet<String>,
        own: &[PathBuf],
        id: &str,
    ) -> Result<()> {
        let path = Path::new(id);
        let key = crate::to_posix_fs_key(path);
        if path.symlink_metadata().is_err() {
            return Ok(());
        }
        if declared.contains(&key) {
            self.wanted.push(id.to_string());
            return Ok(());
        }
        if is_real_dir(path) {
            for file in state.recorded_paths_under(&key)? {
                if declared.contains(&file) {
                    self.wanted.push(file.clone());
                    self.spared.insert(file);
                } else if !is_real_dir(Path::new(&file)) {
                    let kept = self.kept.len();
                    self.judge(state, declared, own, &file)?;
                    match self.kept.len() > kept {
                        true => drop(self.spared.insert(file)),
                        // It goes with the directory.
                        false => drop(self.going.pop_if(|going| *going == file)),
                    }
                }
            }
            self.going.push(id.to_string());
            return Ok(());
        }
        // Ahead of the hashes: the content such a link leads to changes with every
        // update of the source it came from.
        if own.iter().any(|root| leads_into(path, root)) {
            self.going.push(id.to_string());
            return Ok(());
        }
        let recorded = state.deployed_hashes_for_path(&key)?;
        // Resolved, because the hash recorded for a link is the one of the file
        // it leads to.
        let current = crate::capture_file_resolved_state(path).ok().flatten();
        let stays = match current {
            Some(current) if recorded.contains(&current.content_hash) => None,
            Some(_) if !recorded.is_empty() => Some(Stays::Modified),
            _ => Some(Stays::Unrecorded),
        };
        match stays {
            Some(why) => self.kept.push((id.to_string(), why)),
            None => self.going.push(id.to_string()),
        }
        Ok(())
    }
}

/// Whether `path` is a link whose destination, present or not, is in `root`.
pub fn leads_into(path: &Path, root: &Path) -> bool {
    let Ok(destination) = std::fs::read_link(path) else {
        return false;
    };
    destination.starts_with(root)
        || match (path.canonicalize(), root.canonicalize()) {
            (Ok(destination), Ok(root)) => destination.starts_with(root),
            _ => false,
        }
}

/// The [`crate::to_posix_fs_key`] of every path the profile, its modules and its
/// secrets write.
///
/// # Errors
///
/// A `~` target names a home that does not resolve.
pub fn declared_targets(
    resolved: &ResolvedProfile,
    modules: &[ResolvedModule],
) -> Result<HashSet<String>> {
    let merged = &resolved.merged;
    let managed = merged.files.managed.iter().map(|file| &file.target);
    let secrets = merged.secrets.iter().filter_map(|s| s.target.as_ref());
    let delivered = modules.iter().flat_map(|m| &m.files).map(|f| &f.target);
    managed
        .chain(secrets)
        .chain(delivered)
        .map(|target| {
            let path = crate::expand_tilde(target, crate::FILE_TARGET_ROLE)?;
            Ok(crate::to_posix_fs_key(&path))
        })
        .collect()
}

/// What [`withdraw_deployed_file`] did with a file.
#[derive(Debug)]
pub enum Withdrawn {
    Removed,
    /// The directory stays, with files that are not cfgd's.
    RemovedOwnFiles,
    /// What the file replaced is back.
    Restored,
    /// The link it replaced is back, and the file that one leads to is not.
    LinkAlone,
    /// The file stays, for this reason.
    Left(String),
    RemoveFailed(std::io::Error),
}

/// Whether a path stays on purpose: a directory that holds files that are not
/// cfgd's, or a file whose original cfgd no longer knows. Running the command
/// again would change neither.
pub fn is_not_cleared(e: &CfgdError) -> bool {
    matches!(
        e,
        CfgdError::File(FileError::DirectoryNotCleared { .. })
            | CfgdError::State(StateError::OriginalUnknown { .. })
    )
}

/// Take back the file, link or copied directory at `file_path`: what it replaced
/// is restored through the path `rollback` restores by, and without a record of
/// that the file is removed. The files in `spared` stay.
///
/// `settled` hears each outcome, a second one when a directory stood at the path
/// before. Nothing is said of a file that already is what it would be restored
/// to. Returns whether it is finished: a delete or restore that failed, one a
/// link leads elsewhere included, can succeed later. A file left on purpose is
/// added to `kept`.
pub fn withdraw_deployed_file(
    state: &StateStore,
    file_path: &str,
    spared: &HashSet<String>,
    own: &DeploySources,
    printer: &Printer,
    kept: &mut Vec<KeptFile>,
    mut settled: impl FnMut(Withdrawn),
) -> bool {
    let path = Path::new(file_path);
    let left = |e: CfgdError, kept: &mut Vec<KeptFile>, settled: &mut dyn FnMut(Withdrawn)| {
        let stays = is_not_cleared(&e);
        if stays {
            kept.push(KeptFile::new(file_path, &e));
        }
        settled(Withdrawn::Left(collapse_to_subject_line(&e)));
        stays
    };
    if let Err(e) = state.check_recorded_place(path, &own.sources) {
        settled(Withdrawn::Left(collapse_to_subject_line(&e)));
        return false;
    }
    if is_real_dir(path) {
        return match withdraw_deployed_dir(state, path, spared, own, printer, kept) {
            Ok(()) => {
                settled(match path.exists() {
                    true => Withdrawn::RemovedOwnFiles,
                    false => Withdrawn::Removed,
                });
                true
            }
            Err(e) => left(e, kept, &mut settled),
        };
    }
    let mut finished = true;
    match state.displaced_backup_for_path(file_path) {
        Err(e) => return left(e, kept, &mut settled),
        Ok(Some(backup)) => match restore_recorded_file(state, own, &backup, printer) {
            RestoreOutcome::Restored => settled(Withdrawn::Restored),
            RestoreOutcome::Removed => settled(Withdrawn::Removed),
            RestoreOutcome::TooLarge => {
                kept.push(KeptFile::new(file_path, TOO_LARGE_TO_RECORD));
                settled(Withdrawn::Left(TOO_LARGE_TO_RECORD.to_string()));
            }
            RestoreOutcome::LinkAlone => {
                kept.push(KeptFile::new(file_path, TOO_LARGE_TO_RECORD));
                settled(Withdrawn::LinkAlone);
            }
            RestoreOutcome::Skipped => {}
            // The restore printed why.
            RestoreOutcome::Failed => finished = false,
        },
        Ok(None) if path.symlink_metadata().is_ok() => match remove_deployed_entry(path) {
            Ok(()) => settled(Withdrawn::Removed),
            Err(CfgdError::Io(e)) => {
                finished = false;
                settled(Withdrawn::RemoveFailed(e));
            }
            Err(e) => finished = left(e, kept, &mut settled),
        },
        Ok(None) => {}
    }
    // Files a directory held here before a link or file took its place. The
    // copy of that directory, when there is one, holds all of them.
    if path.symlink_metadata().is_err() {
        let below = Sidecars::of(state, path).and_then(|copies| {
            let key = crate::to_posix_fs_key(path);
            let dir_was_here = match last_replaced(state, &key)? {
                Some(record) => replaced_dir(state, &record, &key)?,
                None => true,
            };
            match copies.original.is_none() && dir_was_here {
                true => withdraw_deployed_dir(state, path, spared, own, printer, kept),
                false => Ok(()),
            }
        });
        if let Err(e) = below {
            finished &= left(e, kept, &mut settled);
        }
    }
    finished
}

/// Why a removal leaves a copy beside a target where it is.
pub const NOT_THE_ORIGINAL: &str = "it does not hold what cfgd last replaced there";

/// The copies cfgd made beside a target, as a removal takes them.
#[derive(Debug, Default)]
pub struct Sidecars {
    /// The one that holds what cfgd last replaced at the target. Without a record
    /// of that, the `<target>.cfgd-backup` that is there.
    pub original: Option<PathBuf>,
    /// The ones that stay, because of [`NOT_THE_ORIGINAL`].
    pub others: Vec<PathBuf>,
}

impl Sidecars {
    /// Tell the copies beside `target` apart by what the store recorded there.
    pub fn of(state: &StateStore, target: &Path) -> Result<Self> {
        let primary = super::cfgd_backup_path(target, "");
        // A stamped copy is made only while the first one is there.
        if primary.symlink_metadata().is_err() {
            return Ok(Self::default());
        }
        let key = crate::to_posix_fs_key(target);
        let replaced = last_replaced(state, &key)?;
        let mut others = super::sidecar::stamped_sidecars(target);
        others.push(primary);
        let mut original = None;
        for (at, copy) in others.iter().enumerate() {
            let holds = match &replaced {
                None if at + 1 < others.len() => false,
                None => !is_real_dir(copy) || holds_replaced_dir(state, copy, &key)?,
                Some(record) if is_real_dir(copy) => {
                    !record.existed
                        && replaced_dir(state, record, &key)?
                        && holds_replaced_dir(state, copy, &key)?
                }
                Some(record) => holds_replaced(copy, record),
            };
            if holds {
                original = Some(at);
                break;
            }
        }
        Ok(Self {
            original: original.map(|at| others.remove(at)),
            others,
        })
    }
}

/// [`StateStore::displaced_backup_for_path`], with none for a path whose record
/// holds content cfgd deployed.
fn last_replaced(state: &StateStore, key: &str) -> Result<Option<FileBackupRecord>> {
    match state.displaced_backup_for_path(key) {
        Err(CfgdError::State(StateError::OriginalUnknown { .. })) => Ok(None),
        record => record,
    }
}

/// Whether the apply that made `record`, the last one to replace something at
/// `key`, found a directory there. A directory and nothing at all are recorded
/// alike at the key itself, and only a directory has records below it.
fn replaced_dir(state: &StateStore, record: &FileBackupRecord, key: &str) -> Result<bool> {
    // An empty directory leaves no record below.
    Ok(state.recorded_paths_under(key)?.is_empty()
        || state.apply_recorded_under(record.apply_id, key)?)
}

/// Whether the file or link `copy` is what `record` says cfgd replaced.
fn holds_replaced(copy: &Path, record: &FileBackupRecord) -> bool {
    let Ok(Some(found)) = crate::capture_file_state(copy) else {
        return false;
    };
    if !record.existed || found.is_symlink != record.was_symlink {
        return false;
    }
    if !found.is_symlink {
        // An earlier version recorded a file over 10 MB without its hash.
        return record.content_hash.is_empty() || record.content_hash == found.content_hash;
    }
    let link = found.symlink_target.as_ref().map(crate::to_posix_fs_key);
    // cfgd wrote through the link, so the copy of the link lacks what it wrote over.
    let written_through = record.holds_content_behind_link() && !record.from_older;
    link == record.symlink_target
        && (!written_through
            || crate::capture_file_resolved_state(copy).is_ok_and(|behind| {
                behind.is_some_and(|behind| behind.content_hash == record.content_hash)
            }))
}

/// Whether the directory `copy` holds every file cfgd last replaced below `key`.
fn holds_replaced_dir(state: &StateStore, copy: &Path, key: &str) -> Result<bool> {
    for path in state.recorded_paths_under(key)? {
        let Some(record) = last_replaced(state, &path)? else {
            continue;
        };
        let Ok(below) = Path::new(&path).strip_prefix(key) else {
            continue;
        };
        let held = copy.join(below);
        let same = match record.existed {
            true => holds_replaced(&held, &record),
            false => held.symlink_metadata().is_err() || is_real_dir(&held),
        };
        if !same {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Move the copy cfgd made beside `target` back over what it deployed there.
pub fn put_back_sidecar(
    sidecar: &Path,
    target: &Path,
    spared: &HashSet<String>,
    own: &DeploySources,
    state: &StateStore,
    printer: &Printer,
    kept: &mut Vec<KeptFile>,
) -> Result<()> {
    state.check_recorded_place(target, &own.sources)?;
    if is_real_dir(target) {
        let mut left = Vec::new();
        let cleared = withdraw_deployed_dir(state, target, spared, own, printer, &mut left)
            .and_then(|()| match target.exists() {
                true => clear_for_copy(target, sidecar, &left),
                false => Ok(()),
            });
        if let Err(e) = cleared {
            left.retain(|file| !kept.contains(file));
            kept.extend(left);
            return Err(e);
        }
        // Named by an earlier try without the copy, which holds these.
        kept.retain(|file| !left.iter().any(|l| l.path == file.path));
    } else if is_real_dir(sidecar) && target.symlink_metadata().is_ok() {
        // A directory cannot be renamed over a link or a file.
        remove_deployed_entry(target)?;
    }
    // Read ahead of the move: an edit made at `target` afterwards is not cfgd's.
    // One that cannot be read is put back all the same.
    let files = match is_real_dir(sidecar) {
        true => files_under(sidecar).map_or_else(|_| Vec::new(), |(files, _)| files),
        false if sidecar.is_symlink() => Vec::new(),
        false => vec![sidecar.to_path_buf()],
    };
    let hashes: Vec<_> = files
        .iter()
        .filter(|file| !file.is_symlink())
        .filter_map(|file| {
            let at = match file.strip_prefix(sidecar) {
                Ok(below) if below.as_os_str().is_empty() => target.to_path_buf(),
                Ok(below) => target.join(below),
                Err(_) => return None,
            };
            Some((at, crate::hash_of_file(file).ok()?))
        })
        .collect();
    std::fs::rename(sidecar, target)?;
    for (at, hash) in hashes {
        note_restored(state, &at, Some(&hash));
    }
    Ok(())
}

/// What a withdrawal found at a path, for a rollback.
enum Before {
    /// Recorded already, beside this record of what cfgd replaced there.
    Replaced(FileBackupRecord),
    /// Nothing says what stood here before cfgd. A record made ahead of the
    /// removal would read as the answer, so it is made afterwards.
    Unrecorded(Option<crate::FileState>),
}

/// Those of `names` this run finds in no list. None while a source is missing:
/// that source may list any of them.
fn unlisted(
    mut names: Vec<String>,
    resolved: &ResolvedProfile,
    modules: &[ResolvedModule],
) -> Vec<String> {
    let merged = &resolved.merged;
    names.retain(|name| {
        let listed = |reference: &String| resolve_profile_module_name(reference) == name;
        merged.skipped_sources.is_empty()
            && !modules.iter().any(|m| m.name == *name)
            && !merged.modules.iter().any(listed)
    });
    names
}

/// Every layer this run read.
fn loaded_layers<'a>(
    resolved: &'a ResolvedProfile,
    modules: &'a [ResolvedModule],
) -> HashSet<&'a str> {
    let sources = resolved.merged.loaded_sources.iter().map(String::as_str);
    let skipped = &resolved.merged.skipped_sources;
    [LOCAL_LAYER, ""]
        .into_iter()
        .chain(resolved.layers.iter().map(|layer| layer.source.as_str()))
        .chain(modules.iter().filter_map(|m| m.origin.as_deref()))
        .chain(sources)
        .filter(|layer| !skipped.iter().any(|name| name == layer))
        .collect()
}

/// The recorded files the config still has cfgd write, by the path of each file
/// or copied directory, and the ones a restore put back or a command wrote. The
/// default holds none.
#[derive(Debug, Default)]
pub struct StillDeployed {
    files: HashMap<String, bool>,
    /// Those the config only changes part of: a patched file, an rc file.
    edited: HashSet<String>,
}

impl StillDeployed {
    /// Whether the config still deploys the file at `path`, on its own or inside
    /// a directory. The closest recorded path answers.
    pub fn covers(&self, path: &Path) -> bool {
        path.ancestors()
            .find_map(|at| self.files.get(&crate::to_posix_fs_key(at)))
            .is_some_and(|deployed| *deployed)
    }

    /// Whether the config changes part of the file at `path` and deploys nothing
    /// there, so it cannot write the rest again.
    pub(crate) fn only_edits(&self, path: &Path) -> bool {
        self.edited.contains(&crate::to_posix_fs_key(path))
    }
}

/// Which of the files on record the config still deploys: the ones of the profile,
/// its modules and its secrets, the shell files its variables go into and the
/// files its system settings are written to.
///
/// A run that leaves the active profile out is answered by that profile, and a
/// file stays in while the source or listed module it came from was not read.
/// The one of a module that no profile lists stays in too, because the command
/// that applied it by name can write it again. So does every rc file while such
/// a module is recorded as applied: nothing on record says which of them has a
/// variable. A file a restore put back or a command wrote is in whatever the
/// config says.
///
/// The sources in `config_dir` say which files of a copied directory are deployed
/// with it: one that only its user made there is edited at most.
///
/// # Errors
///
/// The state store cannot be read, or a `~` target names a home that does not
/// resolve.
pub fn still_deployed(
    state: &StateStore,
    registry: &crate::providers::ProviderRegistry,
    config_dir: &Path,
    resolved: &ResolvedProfile,
    modules: &[ResolvedModule],
) -> Result<StillDeployed> {
    let left_out = resolved.merged.left_out.as_deref();
    let whole = left_out.map_or(resolved, |left| &left.profile);
    let declared = declared_targets(whole, modules)?;
    let undeclared = super::Reconciler::undeclared_files(state, whole, modules, declared.clone())?;
    let mut deployed: HashMap<String, bool> = undeclared
        .into_iter()
        .map(|file| (file.key, false))
        .collect();

    let unread: HashSet<&str> = whole
        .merged
        .modules
        .iter()
        .map(|reference| resolve_profile_module_name(reference))
        .filter(|name| !modules.iter().any(|module| module.name == *name))
        .collect();
    let patches = crate::config::FileStrategy::Patch;
    let (mut edited, mut deployed_whole) = (HashSet::new(), HashSet::new());
    let mut whole_writes = WholeWrites::default();
    for file in &whole.merged.files.managed {
        let target = crate::expand_tilde(&file.target, crate::FILE_TARGET_ROLE)?;
        match file.strategy == Some(patches) {
            true => edited.insert(crate::to_posix_fs_key(&target)),
            false => {
                let source = crate::resolve_managed_file_source(&file.source, config_dir);
                whole_writes.add(source, &target);
                deployed_whole.insert(crate::to_posix_fs_key(&target))
            }
        };
    }
    for module in modules {
        whole_writes.add_module_files(&module.files);
    }
    for file in state.module_file_manifest()? {
        match file.strategy == patches.as_str() {
            true => edited.insert(file.file_path.clone()),
            false => deployed_whole.insert(file.file_path.clone()),
        };
        let known = deployed.entry(file.file_path).or_insert(true);
        *known |= unread.contains(file.module_name.as_str());
    }

    let loaded = loaded_layers(whole, modules);
    let listed = state.listed_modules()?;
    let by_name = state.module_states()?.into_iter().any(|applied| {
        !listed.contains(&applied.module_name)
            && !modules.iter().any(|m| m.name == applied.module_name)
    });
    let all_read = unread.is_empty() && whole.merged.skipped_sources.is_empty() && !by_name;
    let path_dirs = super::env::recorded_manager_path_dirs(state, &whole.merged, modules);
    let sourcing: HashSet<String> = super::env::source_lines(&path_dirs, whole, modules)?
        .iter()
        .map(|(rc_path, _)| crate::to_posix_string(rc_path))
        .collect();
    for row in state.managed_resources()? {
        let id = row.resource_id.as_str();
        let (path, counts) = match row.resource_type.as_str() {
            "file" => {
                let key = crate::to_posix_fs_key(Path::new(id));
                deployed.entry(key).or_insert(true);
                continue;
            }
            // A secret read from a provider is recorded behind that provider's name.
            "secret" => {
                let unloaded = super::recorded_source_layers(&row.source)
                    .into_iter()
                    .any(|layer| !loaded.contains(layer));
                (super::SecretRowIds::target_in(id), unloaded)
            }
            // cfgd empties a file of its own when the last variable goes, and
            // leaves its line in the user's.
            "env" => {
                let own = super::recorded_env_method(id) == super::ENV_VERB_WRITE;
                if !own {
                    edited.insert(crate::to_posix_fs_key(Path::new(id)));
                }
                (id, own || !all_read || sourcing.contains(id))
            }
            _ => continue,
        };
        *deployed
            .entry(crate::to_posix_fs_key(Path::new(path)))
            .or_insert(false) |= counts;
    }
    deployed.extend(declared.into_iter().map(|key| (key, true)));
    let (system, _) = crate::effective::effective_system_map(&whole.merged, modules);
    for configurator in registry.system_configurators() {
        if let Some(desired) = system.get(configurator.name()) {
            let files = configurator.deployed_files(desired)?;
            deployed.extend(
                files
                    .iter()
                    .map(|file| (crate::to_posix_fs_key(file), true)),
            );
        }
    }
    if !all_read {
        // No row ties a system setting's file to the layer that declared it, so
        // one nothing else accounts for may come from what was not read.
        for file in state.written_paths()? {
            let known = Path::new(&file)
                .ancestors()
                .any(|at| deployed.contains_key(&crate::to_posix_fs_key(at)));
            if !known {
                deployed.insert(file, true);
            }
        }
    }
    // Put back or written outside a deploy, so no change to the config is what
    // takes one of these away.
    deployed.extend(state.kept_files()?.into_iter().map(|file| (file, true)));
    // A copied directory is declared by its own path and deploys the files its
    // source holds, so any other file in it still has a part that is its user's.
    let apart = super::whole_files::patched_apart_keys(
        state,
        config_dir,
        registry.default_file_strategy,
        whole,
        modules,
    )?;
    edited.retain(|file| {
        !deployed_whole.contains(file)
            && (apart.contains(file) || !whole_writes.cover(Path::new(file)))
    });
    Ok(StillDeployed {
        files: deployed,
        edited,
    })
}

/// Every path at or above a declared file that removing a link there would not
/// lead this run to write: one planned as already in place through the link, or
/// one whose deploy is refused because the link makes it its own source.
fn above_unwritten(
    resolved: &ResolvedProfile,
    modules: &[ResolvedModule],
    writes: &[FileAction],
) -> Result<HashSet<PathBuf>> {
    let written: HashSet<&Path> = writes
        .iter()
        .filter_map(|action| match action {
            FileAction::Create { target, .. } | FileAction::Update { target, .. } => {
                Some(target.as_path())
            }
            _ => None,
        })
        .collect();
    let merged = &resolved.merged;
    let managed = merged.files.managed.iter().map(|file| &file.target);
    let secrets = merged.secrets.iter().filter_map(|s| s.target.as_ref());
    let mut unwritten = Vec::new();
    for target in managed.chain(secrets) {
        let target = crate::expand_tilde(target, crate::FILE_TARGET_ROLE)?;
        if !written.contains(target.as_path()) {
            unwritten.push(target);
        }
    }
    let refused = modules
        .iter()
        .flat_map(|m| &m.files)
        .filter(|file| {
            super::tree::refuse_target_that_is_source(&file.source, &file.target).is_err()
        })
        .map(|file| file.target.clone());
    let mut above = HashSet::new();
    for target in unwritten.into_iter().chain(refused) {
        for path in target.ancestors() {
            // Those above a path that is in already are in too.
            if !above.insert(path.to_path_buf()) {
                break;
            }
        }
    }
    Ok(above)
}

/// A file cfgd deployed that nothing declares any more.
struct Undeclared {
    path: PathBuf,
    key: String,
    /// The layers its row names.
    source: String,
    /// Whether what delivered it is on record.
    delivered: bool,
}

/// What one run declares and deploys from, read once however many files it takes
/// back.
pub(super) struct RunHoldings<'r> {
    pub(super) resolved: &'r ResolvedProfile,
    modules: &'r [ResolvedModule],
    read: OnceCell<(HashSet<String>, DeploySources)>,
    whole: OnceCell<WholeFiles>,
}

impl<'r> RunHoldings<'r> {
    pub(super) fn of(resolved: &'r ResolvedProfile, modules: &'r [ResolvedModule]) -> Self {
        Self {
            resolved,
            modules,
            read: OnceCell::new(),
            whole: OnceCell::new(),
        }
    }
}

impl super::Reconciler<'_> {
    /// The [`declared_targets`] of the run and where it deploys from.
    pub(super) fn read_holdings<'h>(
        &self,
        run: &'h RunHoldings<'_>,
    ) -> Result<&'h (HashSet<String>, DeploySources)> {
        if let Some(read) = run.read.get() {
            return Ok(read);
        }
        let declared = declared_targets(run.resolved, run.modules)?;
        let own = self.own_sources(run.resolved);
        Ok(run.read.get_or_init(|| (declared, own)))
    }

    /// What the run knows of the files it deploys whole. The package managers are
    /// recorded before any file is written, so one reading taken from then on serves
    /// the run.
    pub(super) fn read_whole_files<'h>(&self, run: &'h RunHoldings<'_>) -> Result<&'h WholeFiles> {
        if let Some(read) = run.whole.get() {
            return Ok(read);
        }
        let read = WholeFiles::of_checked(
            self.state,
            self.config_dir.as_deref().unwrap_or(Path::new("")),
            self.registry.default_file_strategy,
            run.resolved,
            run.modules,
        )?;
        Ok(run.whole.get_or_init(|| read))
    }

    /// Where this run deploys from, for a withdrawal to leave alone.
    fn own_sources(&self, resolved: &ResolvedProfile) -> DeploySources {
        let Some(config_dir) = self.config_dir.as_deref() else {
            return DeploySources::default();
        };
        let merged = &resolved.merged;
        let files = merged.files.managed.iter().map(|file| &file.source);
        let secrets = merged.secrets.iter().map(|secret| &secret.source);
        DeploySources::of(
            config_dir,
            self.config_file.as_deref(),
            &self.caches,
            files
                .chain(secrets)
                .filter_map(|source| crate::resolve_managed_file_source(source, config_dir)),
        )
    }

    /// Every module a profile listed that nothing lists any more, with the layers
    /// its rows name. While a source is missing none is known to have left: that
    /// source may list it.
    fn dropped_modules(
        state: &StateStore,
        resolved: &ResolvedProfile,
        modules: &[ResolvedModule],
    ) -> Result<Vec<(String, String)>> {
        let dropped = unlisted(state.listed_modules()?, resolved, modules);
        if dropped.is_empty() {
            return Ok(Vec::new());
        }
        let rows = state.managed_resources()?;
        let loaded = loaded_layers(resolved, modules);
        let named = dropped.into_iter().filter_map(|name| {
            let row = rows
                .iter()
                .filter(|row| row.resource_type == "module")
                .find(|row| super::module_row_owner(&row.resource_id) == name);
            let source = row.map_or(LOCAL_LAYER, |row| row.source.as_str());
            super::recorded_source_layers(source)
                .into_iter()
                .all(|layer| loaded.contains(layer))
                .then(|| (name, source.to_string()))
        });
        Ok(named.collect())
    }

    /// Every file this run may take back: recorded as deployed by the profile, or
    /// by a module, and declared by nothing.
    ///
    /// Left out is a file that a source this run did not load has a part in:
    /// whether that source still declares it is unknown, and a file kept when its
    /// source was removed names that source too.
    fn undeclared_files(
        state: &StateStore,
        resolved: &ResolvedProfile,
        modules: &[ResolvedModule],
        mut declared: HashSet<String>,
    ) -> Result<Vec<Undeclared>> {
        let mut found = Vec::new();
        for row in state.managed_resources()? {
            if row.resource_type == "file" {
                found.push((PathBuf::from(row.resource_id), row.source));
            }
        }
        for (name, source) in Self::dropped_modules(state, resolved, modules)? {
            let deployed = state.module_deployed_files(&name)?.into_iter();
            found.extend(deployed.map(|file| (PathBuf::from(file.file_path), source.clone())));
        }
        for module in modules {
            if module.platform_skip_reason.is_some() {
                continue;
            }
            let mut deployed = state.module_deployed_files(&module.name)?;
            deployed.retain(|file| !declared.contains(&file.file_path));
            if deployed.is_empty() {
                continue;
            }
            // An entry the resolution leaves out, a `private` one without its
            // source, is still declared.
            let Ok(manifest) = crate::modules::load_module_as(&module.name, &module.dir) else {
                continue;
            };
            for entry in &manifest.spec.files {
                let target = Path::new(&entry.target);
                let target = crate::expand_tilde(target, crate::FILE_TARGET_ROLE)?;
                declared.insert(crate::to_posix_fs_key(&target));
            }
            let source = module.origin.as_deref().unwrap_or(LOCAL_LAYER);
            found.extend(
                deployed
                    .into_iter()
                    .map(|file| (PathBuf::from(file.file_path), source.to_string())),
            );
        }

        let loaded = loaded_layers(resolved, modules);
        let deliverers = state.recorded_deliverers()?;
        let mut seen = HashSet::new();
        let mut undeclared = Vec::new();
        for (path, source) in found {
            let key = crate::to_posix_fs_key(&path);
            if declared.contains(&key) || !seen.insert(key.clone()) {
                continue;
            }
            let deliverer = deliverers.get(&key);
            let layers = super::recorded_source_layers(&source);
            if layers
                .into_iter()
                .chain(deliverer.map(String::as_str))
                .any(|layer| !loaded.contains(layer))
            {
                continue;
            }
            undeclared.push(Undeclared {
                path,
                source,
                delivered: deliverer.is_some(),
                key,
            });
        }
        undeclared.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(undeclared)
    }

    /// Judge one undeclared file, a directory with everything recorded in it.
    /// `delivered` is whether what delivered it is on record.
    fn judge_undeclared(
        &self,
        key: &str,
        delivered: bool,
        declared: &HashSet<String>,
        own: &DeploySources,
    ) -> Result<Judged> {
        let mut judged = Judged::default();
        let path = Path::new(key);
        let unknown =
            !delivered || is_real_dir(path) && self.state.recorded_paths_under(key)?.is_empty();
        if unknown && path.symlink_metadata().is_ok() {
            // An earlier version deployed it, or the user put it there since.
            judged.kept.push((key.to_string(), Stays::Unrecorded));
        } else {
            judged.judge(self.state, declared, &own.roots, key)?;
        }
        Ok(judged)
    }

    /// Whether the undeclared file at `key` is there and cfgd cannot tell that it
    /// is the one it deployed.
    pub(super) fn is_kept_as_unrecorded(&self, key: &str, run: &RunHoldings<'_>) -> Result<bool> {
        let (declared, own) = self.read_holdings(run)?;
        let delivered = self.state.recorded_deliverer(key)?.is_some();
        let judged = self.judge_undeclared(key, delivered, declared, own)?;
        let unrecorded = (key.to_string(), Stays::Unrecorded);
        Ok(judged.kept.contains(&unrecorded))
    }

    /// The actions that take back every file the config no longer declares, and
    /// name the ones that stay. A file that is gone already needs neither.
    pub(super) fn plan_withdrawals(
        &self,
        resolved: &ResolvedProfile,
        modules: &[ResolvedModule],
        writes: &[FileAction],
    ) -> Result<Vec<FileAction>> {
        if !self.prune_rows {
            return Ok(Vec::new());
        }
        let declared = declared_targets(resolved, modules)?;
        let mut undeclared =
            Self::undeclared_files(self.state, resolved, modules, declared.clone())?;
        if undeclared.iter().any(|file| file.path.is_symlink()) {
            let held = above_unwritten(resolved, modules, writes)?;
            undeclared.retain(|file| !file.path.is_symlink() || !held.contains(&file.path));
        }
        if undeclared.is_empty() {
            return Ok(Vec::new());
        }
        let own = self.own_sources(resolved);
        let mut actions = Vec::with_capacity(undeclared.len());
        for file in undeclared {
            let judged = self.judge_undeclared(&file.key, file.delivered, &declared, &own)?;
            for (path, why) in judged.kept {
                actions.push(FileAction::Skip {
                    target: PathBuf::from(path),
                    // file-skip-reason-unreadable-ok: `Stays` spells why the file is kept
                    reason: why.to_string(),
                    origin: file.source.clone(),
                });
            }
            if !judged.going.is_empty() {
                actions.push(FileAction::Delete {
                    target: file.path,
                    origin: file.source,
                });
            }
        }
        Ok(actions)
    }

    /// Take back the file at `target`, putting back what it replaced, and record
    /// both sides for a rollback. What stays is named in `notes`.
    pub(super) fn withdraw(
        &self,
        apply_id: i64,
        target: &Path,
        run: &RunHoldings<'_>,
        printer: &Printer,
        notes: &NoteSink,
    ) -> Result<()> {
        let key = crate::to_posix_fs_key(target);
        let (declared, own) = self.read_holdings(run)?;
        let delivered = self.state.recorded_deliverer(&key)?.is_some();
        let judged = self.judge_undeclared(&key, delivered, declared, own)?;
        if judged.kept.iter().any(|(path, _)| *path == key) {
            return Err(FileError::EditedSincePlanned {
                path: target.to_path_buf(),
            }
            .into());
        }
        let spared = &judged.spared;
        // Asked first: what is recorded next is newer than what cfgd replaced.
        let copies = Sidecars::of(self.state, target)?;
        let found = self.record_ahead_of_withdrawal(apply_id, target, own, spared)?;

        let mut kept = Vec::new();
        let mut failure = None;
        if let Some(sidecar) = copies.original {
            let state = self.state;
            let put_back =
                put_back_sidecar(&sidecar, target, spared, own, state, printer, &mut kept);
            match put_back {
                Err(e) if is_not_cleared(&e) => notes.report(
                    printer,
                    Role::Warn,
                    format!(
                        "the original at {} was not put back: {}",
                        crate::fold_home_in_text(&sidecar.display_posix()),
                        crate::fold_home_in_text(&collapse_to_subject_line(&e)),
                    ),
                ),
                Err(e) => failure = Some(collapse_to_subject_line(&e)),
                Ok(()) => {}
            }
        } else {
            let settled = |outcome| {
                if let Withdrawn::Left(why) = outcome {
                    failure = Some(why);
                } else if let Withdrawn::RemoveFailed(e) = outcome {
                    failure = Some(e.to_string());
                }
            };
            if withdraw_deployed_file(self.state, &key, spared, own, printer, &mut kept, settled) {
                failure = None;
            } else {
                failure.get_or_insert_with(|| "what it replaced was not restored".to_string());
            }
        }
        let others = copies.others.iter();
        kept.extend(others.map(|copy| KeptFile::new(copy.display_posix(), NOT_THE_ORIGINAL)));
        for file in &kept {
            let line = format!("left {}: {}", file.path, file.reason);
            notes.report(printer, Role::Warn, crate::fold_home_in_text(&line));
        }
        self.record_withdrawn(apply_id, own, &found)?;
        match failure {
            Some(reason) => Err(FileError::NotWithdrawn {
                path: target.to_path_buf(),
                reason,
            }
            .into()),
            None => Ok(()),
        }
    }

    /// Record what stands at `target`, and at each path cfgd recorded inside it,
    /// ahead of a withdrawal.
    fn record_ahead_of_withdrawal(
        &self,
        apply_id: i64,
        target: &Path,
        own: &DeploySources,
        spared: &HashSet<String>,
    ) -> Result<Vec<(String, Before)>> {
        let key = crate::to_posix_fs_key(target);
        let mut paths = vec![key.clone()];
        paths.extend(self.state.recorded_paths_under(&key)?);
        paths.retain(|path| !spared.contains(path));
        let holds_files = is_real_dir(target);
        self.state.in_transaction(|| {
            let mut found = Vec::with_capacity(paths.len());
            for file in paths {
                let path = Path::new(&file);
                // Below a link stand the files of its destination.
                let no_file = is_real_dir(path) || file != key && !holds_files;
                let original = match self.state.displaced_backup_for_path(&file) {
                    Err(CfgdError::State(StateError::OriginalUnknown { .. })) => None,
                    original => original?,
                };
                let before = match original {
                    None if no_file => Before::Unrecorded(None),
                    None => Before::Unrecorded(super::tree::found_at(path, false)?),
                    Some(original) => {
                        match no_file {
                            true => {
                                self.state.store_absent_backup(apply_id, &file)?;
                                // What cfgd put here hides it, so this is no
                                // original for the restore to read.
                                self.state.mark_backup_as_cfgds(apply_id, &file)?;
                            }
                            false => self.record_ahead_of_restore(apply_id, own, &original)?,
                        }
                        Before::Replaced(original)
                    }
                };
                found.push((file, before));
            }
            Ok(found)
        })
    }

    /// Record what a withdrawal left at each path.
    fn record_withdrawn(
        &self,
        apply_id: i64,
        own: &DeploySources,
        found: &[(String, Before)],
    ) -> Result<()> {
        self.state.in_transaction(|| {
            found.iter().try_for_each(|(file, before)| match before {
                Before::Replaced(original) => self.record_put_back(apply_id, own, original, true),
                Before::Unrecorded(Some(found)) if Path::new(file).symlink_metadata().is_err() => {
                    self.state.store_file_backup(apply_id, file, found)?;
                    self.state.store_absent_backup(apply_id, file)
                }
                Before::Unrecorded(_) => Ok(()),
            })
        })
    }

    /// Drop the record of every undeclared file that is gone from disk, and the
    /// one a module keeps of a file another part of the config declares now.
    pub(super) fn forget_undeclared_files(
        &self,
        resolved: &ResolvedProfile,
        modules: &[ResolvedModule],
    ) -> Result<()> {
        let declared = declared_targets(resolved, modules)?;
        let mut forgotten = false;
        for file in Self::undeclared_files(self.state, resolved, modules, declared.clone())? {
            let gone = file.path.symlink_metadata().is_err_and(|e| {
                use std::io::ErrorKind::{NotADirectory, NotFound};
                matches!(e.kind(), NotFound | NotADirectory)
            });
            if gone {
                self.state.forget_deployed_file(&file.key)?;
                forgotten = true;
            }
        }
        if forgotten {
            self.recount_module_files(modules)?;
        }
        self.forget_dropped_modules(resolved, modules)?;
        for module in modules {
            let own: HashSet<String> = module
                .files
                .iter()
                .map(|file| crate::to_posix_fs_key(&file.target))
                .collect();
            let deployed = self.state.module_deployed_files(&module.name)?;
            let moved: Vec<(&str, &str)> = deployed
                .iter()
                .map(|file| (module.name.as_str(), file.file_path.as_str()))
                .filter(|(_, path)| !own.contains(*path) && declared.contains(*path))
                .collect();
            if !moved.is_empty() {
                self.state.delete_module_file_rows(&moved)?;
            }
        }
        Ok(())
    }

    /// Every module nothing lists any more that has no file left on record, and
    /// whether `modules.lock` still has an entry for it. One whose entry an
    /// earlier apply kept is among them.
    fn withdrawn_modules(
        &self,
        resolved: &ResolvedProfile,
        modules: &[ResolvedModule],
    ) -> Result<Vec<(String, bool)>> {
        let waiting = self.state.modules_awaiting_unlock()?;
        let dropped = Self::dropped_modules(self.state, resolved, modules)?;
        let dropped = dropped.into_iter().map(|(name, _)| name);
        let mut withdrawn = Vec::new();
        for name in dropped.chain(unlisted(waiting, resolved, modules)) {
            if self.state.module_deployed_files(&name)?.is_empty() {
                withdrawn.push(name);
            }
        }
        let config_dir = self.config_dir.as_deref().filter(|_| !withdrawn.is_empty());
        let lock = config_dir.map(crate::modules::load_lockfile).transpose()?;
        let locked = |name: &str| {
            lock.iter()
                .any(|lock| lock.modules.iter().any(|entry| entry.name == name))
        };
        Ok(withdrawn
            .into_iter()
            .map(|name| {
                let locked = locked(&name);
                (name, locked)
            })
            .collect())
    }

    /// Drop what is recorded of each withdrawn module that has no lock entry. The
    /// record of one that has is what tells [`Self::withdrawn_locked_modules`]
    /// that the entry may go.
    pub(super) fn forget_dropped_modules(
        &self,
        resolved: &ResolvedProfile,
        modules: &[ResolvedModule],
    ) -> Result<()> {
        let mut withdrawn = self.withdrawn_modules(resolved, modules)?;
        withdrawn.retain(|(_, locked)| !locked);
        self.forget_modules(
            &withdrawn
                .into_iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>(),
        )
    }

    /// The modules nothing lists any more that have no file left on record and
    /// still have a `modules.lock` entry. None for a run that did not resolve the
    /// whole desired set.
    ///
    /// The lockfile is a file of the config repository, so an unattended run
    /// leaves it alone. The command the user ran drops the entry and then the
    /// record, with [`Self::settle_withdrawn_modules`].
    pub fn withdrawn_locked_modules(
        &self,
        resolved: &ResolvedProfile,
        modules: &[ResolvedModule],
    ) -> Result<Vec<String>> {
        if !self.prune_rows {
            return Ok(Vec::new());
        }
        let mut withdrawn = self.withdrawn_modules(resolved, modules)?;
        withdrawn.retain(|(_, locked)| *locked);
        Ok(withdrawn.into_iter().map(|(name, _)| name).collect())
    }

    /// Drop what is recorded of each of `names`, modules
    /// [`Self::withdrawn_locked_modules`] returned. One whose lock entry stays, so
    /// is not in `unlocked`, is remembered by name alone for the next full apply.
    pub fn settle_withdrawn_modules(&self, names: &[String], unlocked: &[String]) -> Result<()> {
        self.state.in_transaction(|| {
            self.forget_modules(names)?;
            for name in names.iter().filter(|name| !unlocked.contains(name)) {
                self.state.mark_module_awaiting_unlock(name)?;
            }
            Ok(())
        })
    }

    /// Drop what is recorded of each of `names`.
    fn forget_modules(&self, names: &[String]) -> Result<()> {
        if names.is_empty() {
            return Ok(());
        }
        for row in self.state.managed_resources()? {
            let owner = super::module_row_owner(&row.resource_id);
            if row.resource_type == "module" && names.iter().any(|name| name == owner) {
                self.state
                    .remove_managed_resource("module", &row.resource_id)?;
            }
        }
        names
            .iter()
            .try_for_each(|name| self.state.remove_module_state(name))
    }

    /// Bring the row that states how many files a module deployed down to the
    /// number it declares, once a file it no longer declares is forgotten.
    pub(super) fn recount_module_files(&self, modules: &[ResolvedModule]) -> Result<()> {
        for row in self.state.managed_resources()? {
            if row.resource_type != "module" {
                continue;
            }
            let owner = super::module_row_owner(&row.resource_id);
            let count = super::module_row_facet(&row.resource_id)
                .and_then(|facet| facet.strip_prefix("files:")?.parse::<usize>().ok());
            let Some(module) = modules.iter().find(|m| m.name == owner) else {
                continue;
            };
            let declared = module.files.len();
            if module.platform_skip_reason.is_some() || count.is_none_or(|n| n <= declared) {
                continue;
            }
            let id = format!("{owner}:files:{declared}");
            self.state
                .replace_module_files_row(&row.resource_id, (declared > 0).then_some(&id))?;
        }
        Ok(())
    }
}
