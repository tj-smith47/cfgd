use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use cfgd_core::config::{FileStrategy, LOCAL_LAYER};
use cfgd_core::errors::{FileError, Result};
use cfgd_core::output::Printer;
use cfgd_core::providers::{
    FileAction, FileDiff, FileDiffKind, FileDriftResult, FileEntry, FileLayer, FileTree,
    WrittenFile,
};

use super::template::is_tera_template;

/// The one target `Path` every `FileAction` variant carries — the progress
/// bar's per-step label reads this so an early `?` mid-loop settles naming
/// the file it was on, not just "Applying files".
fn file_action_target(action: &FileAction) -> &Path {
    match action {
        FileAction::Create { target, .. }
        | FileAction::Update { target, .. }
        | FileAction::Delete { target, .. }
        | FileAction::SetPermissions { target, .. }
        | FileAction::Skip { target, .. } => target,
    }
}

/// Implement the FileManager trait for CfgdFileManager.
impl cfgd_core::providers::FileManager for super::CfgdFileManager {
    fn found_as_declared(&self) -> Vec<cfgd_core::providers::FoundFile> {
        self.found.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn scan_source(&self, layers: &[FileLayer]) -> Result<FileTree> {
        let mut files = BTreeMap::new();

        for layer in layers {
            if !layer.source_dir.exists() {
                continue;
            }

            scan_directory(
                &layer.source_dir,
                &layer.source_dir,
                &layer.origin_source,
                &mut files,
            )?;
        }

        Ok(FileTree { files })
    }

    fn scan_target(&self, paths: &[PathBuf]) -> Result<FileTree> {
        let mut files = BTreeMap::new();

        for path in paths {
            if !path.exists() {
                continue;
            }

            let content = fs::read_to_string(path).map_err(|e| FileError::Io {
                path: path.clone(),
                source: e,
            })?;

            let hash = cfgd_core::sha256_hex(content.as_bytes());
            let metadata = fs::metadata(path).map_err(|e| FileError::Io {
                path: path.clone(),
                source: e,
            })?;

            files.insert(
                path.clone(),
                FileEntry {
                    content_hash: hash,
                    permissions: cfgd_core::file_permissions_mode(&metadata),
                    is_template: false,
                    source_path: path.clone(),
                    origin_source: LOCAL_LAYER.to_string(),
                },
            );
        }

        Ok(FileTree { files })
    }

    fn diff(&self, source: &FileTree, target: &FileTree) -> Result<Vec<FileDiff>> {
        let mut diffs = Vec::new();

        for (path, source_entry) in &source.files {
            if let Some(target_entry) = target.files.get(path) {
                if source_entry.content_hash != target_entry.content_hash {
                    diffs.push(FileDiff {
                        target: path.clone(),
                        kind: FileDiffKind::Modified {
                            source: source_entry.source_path.clone(),
                            diff: String::new(),
                        },
                    });
                } else if source_entry.permissions != target_entry.permissions {
                    if let (Some(desired), Some(current)) =
                        (source_entry.permissions, target_entry.permissions)
                    {
                        diffs.push(FileDiff {
                            target: path.clone(),
                            kind: FileDiffKind::PermissionsChanged { current, desired },
                        });
                    }
                } else {
                    diffs.push(FileDiff {
                        target: path.clone(),
                        kind: FileDiffKind::Unchanged,
                    });
                }
            } else {
                diffs.push(FileDiff {
                    target: path.clone(),
                    kind: FileDiffKind::Created {
                        source: source_entry.source_path.clone(),
                    },
                });
            }
        }

        // Deletions: files in target but not in source
        for path in target.files.keys() {
            if !source.files.contains_key(path) {
                diffs.push(FileDiff {
                    target: path.clone(),
                    kind: FileDiffKind::Deleted,
                });
            }
        }

        Ok(diffs)
    }

    fn apply(&self, actions: &[FileAction], printer: &Printer) -> Result<Vec<WrittenFile>> {
        let mut written = Vec::new();
        let mut pb = printer.progress_bar(actions.len() as u64, "Applying files");
        // Every secret this run interpolates, resolved once however many
        // templates name it. Scoped to the call rather than to the manager
        // because a manager can outlive a run — the daemon holds one registry
        // across ticks — and plaintext must not: a rotated secret has to be
        // re-read, and a value nobody is writing right now should not be
        // sitting in memory. See `cfgd_core::providers::SecretCache`.
        let secrets = cfgd_core::providers::SecretCache::new();

        for action in actions {
            // native-ok: progress-bar label, terminal-only display
            pb.set_message(file_action_target(action).display().to_string());
            // Matched exactly once: the per-action work used to run under this
            // loop's own early `?`, so an action that failed mid-loop (a
            // blocked parent directory, a changed source hash) abandoned `pb`
            // without a `finish()` call for the reconciler's own status line
            // to land beside — Drop then settled it as an unwanted
            // "(interrupted)" line ahead of the real failure.
            match apply_one_file_action(self, action, &secrets) {
                Ok(files) => written.extend(files),
                Err(e) => {
                    pb.finish();
                    return Err(e);
                }
            }
            pb.inc(1);
        }

        pb.finish();
        Ok(written)
    }

    fn content_drift(
        &self,
        source: &Path,
        target: &Path,
        origin: Option<&str>,
        strategy: Option<FileStrategy>,
    ) -> Result<FileDriftResult> {
        self.file_drift_one(source, target, origin, strategy)
    }

    fn link_deployed_content_hashes(
        &self,
        profile: &cfgd_core::config::MergedProfile,
    ) -> Result<Vec<cfgd_core::providers::LinkDeployedRow>> {
        self.link_deployed_content(profile)
    }
}

/// One `FileAction`'s worth of `apply`'s work, extracted so its many `?`
/// returns land here rather than abandoning `apply`'s progress bar mid-step
/// — the loop settles `pb` explicitly on both outcomes instead of leaving an
/// unfinished bar to `Drop`.
fn apply_one_file_action(
    manager: &super::CfgdFileManager,
    action: &FileAction,
    secrets: &cfgd_core::providers::SecretCache,
) -> Result<Vec<WrittenFile>> {
    let written = match action {
        FileAction::Create {
            source,
            target,
            strategy,
            patch,
            ..
        }
        | FileAction::Update {
            source,
            target,
            strategy,
            patch,
            ..
        } => {
            let file_origin = match action {
                FileAction::Create { origin, .. } | FileAction::Update { origin, .. } => {
                    if origin == LOCAL_LAYER {
                        None
                    } else {
                        Some(origin.as_str())
                    }
                }
                _ => None,
            };

            if *strategy != FileStrategy::Patch {
                cfgd_core::reconciler::refuse_target_that_is_source(source, target)?;
            }

            // Ensure parent directory exists and is writable
            ensure_target_writable(target)?;

            if matches!(strategy, FileStrategy::Copy | FileStrategy::Template) && source.is_dir() {
                let copied = cfgd_core::backup::copy_tree_over(source, target, &|path| {
                    manager.whole.is_patched_apart(path)
                });
                return Ok(copied.map_err(|e| FileError::Io {
                    path: target.clone(),
                    source: e,
                })?);
            }

            // Remove existing target (symlink, file, etc.) before deploying.
            // `Patch` is exempt: the removal exists to clear a stale
            // link before `create_symlink`/`hard_link`, and `Patch`
            // instead writes through `atomic_write_merged`, which
            // replaces by rename and so carries the target's own mode
            // and follows its symlink. Deleting first would strip both.
            if !matches!(strategy, FileStrategy::Patch)
                && (target.exists() || target.symlink_metadata().is_ok())
            {
                cfgd_core::reconciler::remove_deployed_entry(target)?;
            }

            let written = match strategy {
                FileStrategy::Symlink => {
                    cfgd_core::create_symlink(source, target).map_err(|e| FileError::Io {
                        path: target.clone(),
                        source: e,
                    })?;
                    WrittenFile::linked(target)
                }
                FileStrategy::Hardlink => {
                    fs::hard_link(source, target).map_err(|e| FileError::Io {
                        path: target.clone(),
                        source: e,
                    })?;
                    WrittenFile::linked(target)
                }
                FileStrategy::Patch => {
                    // The merge runs against the live file here — against
                    // whatever the target holds now rather than what
                    // planning saw, so an out-of-band edit between plan
                    // and apply is folded in.
                    let spec = patch.as_ref().ok_or_else(|| FileError::PatchBlockMissing {
                        path: target.clone(),
                    })?;
                    let merge = manager.evaluate_spec(
                        spec,
                        target,
                        cfgd_core::reconciler::ReconcileContext::Apply,
                    )?;
                    let hash =
                        cfgd_core::atomic_write_merged(target, &merge.patched).map_err(|e| {
                            FileError::Io {
                                path: target.clone(),
                                source: e,
                            }
                        })?;
                    WrittenFile::edited(target, &merge.current, hash)
                }
                FileStrategy::Copy | FileStrategy::Template => {
                    let mut content = if is_tera_template(source) {
                        manager.render_template(source, file_origin)?
                    } else {
                        fs::read_to_string(source).map_err(|e| FileError::Io {
                            path: source.clone(),
                            source: e,
                        })?
                    };

                    // TOCTOU check: verify source hasn't changed since planning
                    let expected_hash = match action {
                        FileAction::Create { source_hash, .. }
                        | FileAction::Update { source_hash, .. } => source_hash.as_deref(),
                        _ => None,
                    };
                    if let Some(plan_hash) = expected_hash {
                        let current_hash = cfgd_core::sha256_hex(content.as_bytes());
                        if current_hash != plan_hash {
                            return Err(FileError::SourceChanged {
                                path: source.clone(),
                            }
                            .into());
                        }
                    }

                    let holds_secret = content.contains("${secret:");
                    if holds_secret {
                        let provider_refs: Vec<&dyn cfgd_core::providers::SecretProvider> = manager
                            .secret_providers
                            .iter()
                            .map(|p| p.as_ref())
                            .collect();
                        content = crate::secrets::resolve_secret_refs(
                            &content,
                            &provider_refs,
                            manager.secret_backend.as_deref(),
                            &manager.config_dir,
                            secrets,
                        )?;
                    }

                    let write = if holds_secret {
                        cfgd_core::atomic_write_secret
                    } else {
                        cfgd_core::atomic_write
                    };
                    let hash = write(target, content.as_bytes()).map_err(|e| FileError::Io {
                        path: target.clone(),
                        source: e,
                    })?;
                    WrittenFile {
                        holds_secret,
                        ..WrittenFile::copied(target, hash)
                    }
                }
            };
            vec![written]
        }
        FileAction::Delete { target, .. } => {
            if target.symlink_metadata().is_ok() {
                cfgd_core::reconciler::remove_deployed_entry(target)?;
            }
            Vec::new()
        }
        FileAction::SetPermissions {
            target,
            mode,
            chmod_path,
            ..
        } => {
            set_permissions(chmod_path.as_deref().unwrap_or(target), *mode)?;
            Vec::new()
        }
        FileAction::Skip { .. } => Vec::new(),
    };
    Ok(written)
}

/// Recursively scan a directory and add file entries to the map.
/// Skips symlinks in the source tree to prevent symlink attacks and loops.
fn scan_directory(
    dir: &Path,
    root: &Path,
    origin: &str,
    files: &mut BTreeMap<PathBuf, FileEntry>,
) -> Result<()> {
    let entries = fs::read_dir(dir).map_err(|e| FileError::Io {
        path: dir.to_path_buf(),
        source: e,
    })?;

    for entry in entries {
        let entry = entry.map_err(|e| FileError::Io {
            path: dir.to_path_buf(),
            source: e,
        })?;

        let path = entry.path();

        // Skip symlinks in source tree — prevents symlink attacks and infinite loops
        let file_type = entry.file_type().map_err(|e| FileError::Io {
            path: path.clone(),
            source: e,
        })?;
        if file_type.is_symlink() {
            continue;
        }

        if file_type.is_dir() {
            scan_directory(&path, root, origin, files)?;
            continue;
        }

        let relative = path.strip_prefix(root).unwrap_or(&path).to_path_buf();

        let content = fs::read_to_string(&path).map_err(|e| FileError::Io {
            path: path.clone(),
            source: e,
        })?;

        let hash = cfgd_core::sha256_hex(content.as_bytes());
        let metadata = fs::metadata(&path).map_err(|e| FileError::Io {
            path: path.clone(),
            source: e,
        })?;

        files.insert(
            relative,
            FileEntry {
                content_hash: hash,
                permissions: cfgd_core::file_permissions_mode(&metadata),
                is_template: is_tera_template(&path),
                source_path: path,
                origin_source: origin.to_string(),
            },
        );
    }

    Ok(())
}

/// Ensure the target's parent directory exists and is writable.
///
/// Writability is decided by a real probe (create + remove a transient entry in
/// the parent), not `Permissions::readonly()`. Every apply strategy mutates the
/// parent directory — `remove_file(target)` followed by symlink/hardlink/
/// atomic_write all create or replace an entry there — so the target file's own
/// mode never gates the write; only the parent's writability does. Mode bits are
/// also a poor proxy for access: `readonly()` rejects writes root can perform
/// into a 0550 directory (e.g. Fedora's /root) and accepts writes a non-owner
/// cannot. Probing asks the kernel the real question, honoring uid, root-override,
/// ACLs, and read-only mounts.
pub(super) fn ensure_target_writable(target: &Path) -> Result<()> {
    let Some(parent) = target.parent() else {
        return Ok(());
    };
    fs::create_dir_all(parent).map_err(|e| FileError::Io {
        path: parent.to_path_buf(),
        source: e,
    })?;
    probe_dir_writable(parent, target)
}

/// Probe whether an entry can be created in `dir`, mapping the outcome to this
/// module's typed errors: a permission / read-only-filesystem failure becomes
/// the friendly [`FileError::TargetNotWritable`] for `target`; any other failure
/// surfaces as IO against `dir`. The real-access probe itself is the shared
/// [`cfgd_core::probe_dir_writable`] so every "can I write here?" site agrees.
fn probe_dir_writable(dir: &Path, target: &Path) -> Result<()> {
    match cfgd_core::probe_dir_writable(dir) {
        cfgd_core::DirWritable::Writable => Ok(()),
        cfgd_core::DirWritable::NotWritable => Err(FileError::TargetNotWritable {
            path: target.to_path_buf(),
        }
        .into()),
        cfgd_core::DirWritable::Io(e) => Err(FileError::Io {
            path: dir.to_path_buf(),
            source: e,
        }
        .into()),
    }
}

/// Set file permissions (Unix mode bits). No-op on Windows.
///
/// `path` is the planned action's `chmod_path` where it names one, else its
/// `target`; the chmod itself never resolves a link, so whoever owns the
/// target's directory cannot aim it at another file. See
/// [`cfgd_core::providers::FileAction::SetPermissions::chmod_path`].
pub(super) fn set_permissions(path: &Path, mode: u32) -> Result<()> {
    cfgd_core::set_file_permissions_nofollow(path, mode).map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            FileError::PermissionDenied {
                path: path.to_path_buf(),
                mode,
            }
            .into()
        } else {
            FileError::Io {
                path: path.to_path_buf(),
                source: e,
            }
            .into()
        }
    })
}
