use std::fs;
use std::path::{Path, PathBuf};

use similar::TextDiff;

use cfgd_core::PathDisplayExt;
use cfgd_core::config::{
    EncryptionMode, FileStrategy, LOCAL_LAYER, ManagedFileSpec, MergedProfile, PatchSpec,
};
use cfgd_core::errors::{FileError, Result};
use cfgd_core::expand_tilde;
use cfgd_core::output::{Printer, Role};
use cfgd_core::providers::{FileAction, FileDriftResult, FoundFile};
use cfgd_core::reconciler::{
    DeclaredEdits, PatchBinding, PatchOutcome, ReconcileContext, evaluate_patch,
    patch_failure_detail,
};

use super::template::is_tera_template;

/// Whether `target_path` is linked to `source_path` under `strategy` —
/// symlink identity for [`FileStrategy::Symlink`], same inode for
/// [`FileStrategy::Hardlink`], `false` for anything else (Copy/Template
/// convergence is a content question — see [`directories_content_equal`]).
///
/// The single home for this check: `plan()` used to branch on the same two
/// predicates directly, once per strategy, and the diff-side directory guard
/// duplicated the pair again to cover the case `plan()` never reaches (a
/// directory-shaped SOURCE — never true of a profile file, which
/// `scan_directory` expands one file at a time, but routine for a module
/// file: a whole `lua/`/`after/` tree deployed by symlink).
///
/// `is_same_inode` follows symlinks (`std::fs::metadata`), so on Unix a
/// RELATIVE directory symlink resolves to the source's inode and this arm
/// correctly reports it converged even though `read_link() == source_path`
/// just rejected the relative target string — it is not dead weight next to
/// the symlink check, it is what rescues that case (and bind mounts). On
/// Windows the inode arm is inert for a directory: opening one without
/// `FILE_FLAG_BACKUP_SEMANTICS` fails, so a relative directory symlink there
/// reports false drift and only an absolute link converges.
fn is_linked_to(source_path: &Path, target_path: &Path, strategy: FileStrategy) -> bool {
    match strategy {
        FileStrategy::Symlink => target_path
            .read_link()
            .map(|link| link == source_path)
            .unwrap_or(false),
        // Two DISTINCT paths sharing an inode.
        // same-path-ok: a hardlink convergence check.
        FileStrategy::Hardlink => cfgd_core::is_same_inode(source_path, target_path),
        _ => false,
    }
}

/// Describe why a directory-shaped target is not linked to its source
/// (Symlink/Hardlink strategy), for the `actual` field of a drifted
/// [`FileDriftResult`] (and the matching status line `diff_one` prints).
/// Never reads either side's content.
fn describe_unlinked(target_path: &Path) -> String {
    if target_path.symlink_metadata().is_err() {
        "missing".to_string()
    } else if target_path.is_symlink() {
        "symlink points elsewhere".to_string()
    } else {
        "present but not linked to managed source".to_string()
    }
}

/// [`describe_unlinked`]'s counterpart for a Copy/Template directory: the
/// target is never expected to BE a link, so "not linked" would misdescribe
/// what actually differs.
fn describe_directory_unequal(source_path: &Path, target_path: &Path) -> String {
    if !source_path.is_dir() {
        "a directory where a file is expected".to_string()
    } else if target_path.symlink_metadata().is_err() {
        "missing".to_string()
    } else if !cfgd_core::reconciler::is_real_dir(target_path) {
        "present but not a directory".to_string()
    } else {
        "directory content differs from source".to_string()
    }
}

/// Whether `target_dir` holds a byte-identical copy of every file under
/// `source_dir` — the Copy/Template counterpart to [`is_linked_to`], for a
/// directory-shaped managed entry deployed by `copy_dir_recursive` rather
/// than symlinked (the usual Windows choice when Developer Mode is off, and
/// any profile with `files.strategy: copy` globally). Recurses into
/// subdirectories; skips symlinks on the SOURCE side, mirroring
/// `copy_dir_recursive` itself, which never follows one out of the source
/// tree — a symlinked source entry is never something a copy claims to have
/// written, so it is not something convergence checks either. A target entry
/// with no counterpart in `source_dir` is NOT drift: a recursive copy never
/// removes what it did not put there, so this only requires that everything
/// `source_dir` names is present in `target_dir` with matching bytes, not
/// that the two trees are identically shaped.
///
/// A link on the TARGET side is never a copy, even one leading back into the
/// source with the same bytes behind it: the deploy replaces it with a file or
/// directory of its own.
///
/// Errors on the SOURCE side propagate — cfgd owns that tree, so an I/O
/// failure reading it is a real problem, not a convergence answer. A missing
/// or unreadable TARGET entry is reported as `false` (drift), matching every
/// other missing-target case in this file.
///
/// A file the config also edits is equal with those `edits` in it.
fn directories_content_equal(
    source_dir: &Path,
    target_dir: &Path,
    edits: &DeclaredEdits,
) -> Result<bool> {
    if !source_dir.is_dir() || !cfgd_core::reconciler::is_real_dir(target_dir) {
        return Ok(false);
    }
    for entry in fs::read_dir(source_dir).map_err(|e| FileError::Io {
        path: source_dir.to_path_buf(),
        source: e,
    })? {
        let entry = entry.map_err(|e| FileError::Io {
            path: source_dir.to_path_buf(),
            source: e,
        })?;
        let file_type = entry.file_type().map_err(|e| FileError::Io {
            path: entry.path(),
            source: e,
        })?;
        if file_type.is_symlink() {
            continue;
        }
        let target_entry = target_dir.join(entry.file_name());
        if file_type.is_dir() {
            if !directories_content_equal(&entry.path(), &target_entry, edits)? {
                return Ok(false);
            }
        } else {
            let source_bytes = fs::read(entry.path()).map_err(|e| FileError::Io {
                path: entry.path(),
                source: e,
            })?;
            if target_entry.is_symlink() {
                return Ok(false);
            }
            let Ok(target_bytes) = fs::read(&target_entry) else {
                return Ok(false);
            };
            if !edits.settled(&target_entry, &source_bytes, &target_bytes) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Whether `target_path` is the source file itself, through a symlink or a hard
/// link: content that always matches, and never the copy that was declared.
fn shares_source(source_path: &Path, target_path: &Path) -> bool {
    // same-path-ok: a copy has an inode of its own.
    cfgd_core::is_same_inode(source_path, target_path)
}

/// The drift record of a target that is the source file or directory itself,
/// `None` for every other. Its content always matches, and no apply deploys it.
fn target_is_source(source_path: &Path, target_path: &Path) -> Option<FileDriftResult> {
    let refused =
        cfgd_core::reconciler::refuse_target_that_is_source(source_path, target_path).err()?;
    Some(FileDriftResult {
        // absolute-path-ok: the drift row id, matched against stored rows
        target: target_path.display_posix(),
        matches: false,
        expected: "deployed from source".to_string(),
        actual: refused.to_string(),
        unmanaged: false,
    })
}

/// The drift operand of a copy that is a link to its source.
const LINKED_TO_SOURCE: &str = "linked to the source";
/// The drift operand of a copy that is a link to a file with the same content.
const LINKED_ELSEWHERE: &str = "linked to another file";

/// The limits of the source behind `target` when they bar it from secrets.
fn barred_from_secrets<'a>(
    profile: &'a MergedProfile,
    target: &Path,
) -> Option<&'a cfgd_schema::DeliveryLimits> {
    profile
        .limits_at(target)
        .iter()
        .find(|limits| limits.no_secrets_read)
}

/// Refuse a secret reference in `content`, asked of the rendered content because
/// the source's own variables can spell one.
fn refuse_secret_reference(
    limits: &cfgd_schema::DeliveryLimits,
    managed: &ManagedFileSpec,
    content: &str,
) -> Result<()> {
    if !content.contains("${secret:") {
        return Ok(());
    }
    Err(cfgd_core::errors::CompositionError::SecretsNotAllowed {
        source_name: limits.source_name.clone(),
        kind: format!("a secret reference in {}", managed.target.posix()),
    }
    .into())
}

/// Whether a source could not be read because it is no text, which has no
/// secret reference in it.
fn is_no_text(e: &cfgd_core::errors::CfgdError) -> bool {
    use cfgd_core::errors::CfgdError;
    matches!(e, CfgdError::File(FileError::Io { source, .. })
        if source.kind() == std::io::ErrorKind::InvalidData)
}

impl super::CfgdFileManager {
    /// The file at `target`, found holding content hashing to `hash`. `None` when
    /// a layer writes it from a source that cannot be read, which leaves open
    /// whether that names a secret.
    fn found_file(&self, target: &Path, hash: String) -> Option<FoundFile> {
        let mut holds_secret = false;
        for file in &self.layered {
            // home-optional-ok: with no home the plan refuses this file by name
            let at = expand_tilde(&file.target, cfgd_core::FILE_TARGET_ROLE).ok()?;
            if cfgd_core::to_posix_fs_key(&at) != cfgd_core::to_posix_fs_key(target) {
                continue;
            }
            holds_secret |= match &file.source {
                None => true,
                Some(source) => {
                    let source = self.resolve_source_path(source).ok()?;
                    let origin = (file.layer != LOCAL_LAYER).then_some(file.layer.as_str());
                    match self.effective_strategy(&source, file.strategy) {
                        // A link deploys the reference as it is written, and a
                        // patch reads no source.
                        FileStrategy::Symlink | FileStrategy::Hardlink | FileStrategy::Patch => {
                            false
                        }
                        FileStrategy::Copy | FileStrategy::Template => {
                            match self.source_content(&source, origin) {
                                Ok(content) => content.contains("${secret:"),
                                Err(e) if is_no_text(&e) => false,
                                Err(_) => return None,
                            }
                        }
                    }
                }
            };
        }
        Some(FoundFile {
            path: target.to_path_buf(),
            hash,
            holds_secret,
            patched: false,
        })
    }

    /// What the file at `source` deploys: its bytes, or a template rendered for
    /// the layer `origin` names.
    fn source_content(&self, source: &Path, origin: Option<&str>) -> Result<String> {
        if is_tera_template(source) {
            return self.render_template(source, origin);
        }
        Ok(fs::read_to_string(source).map_err(|e| FileError::Io {
            path: source.to_path_buf(),
            source: e,
        })?)
    }

    /// The refusal of each file that [`Self::plan`] would refuse for a secret
    /// reference its source may not make, running no patch script. A file that
    /// cannot be read is left to the plan to name.
    pub(crate) fn barred_secrets(
        &self,
        profile: &MergedProfile,
    ) -> Vec<cfgd_core::errors::CfgdError> {
        let refusals = profile.files.managed.iter().filter_map(|managed| {
            // home-optional-ok: with no home the plan refuses this file by name
            let target = expand_tilde(&managed.target, cfgd_core::FILE_TARGET_ROLE).ok()?;
            self.secret_reference(profile, managed, &target).ok()?.err()
        });
        refusals.collect()
    }

    /// `Err` is the drift record of an entry that [`Self::plan`] refuses for a
    /// secret reference its source may not make: a record, so that the refused
    /// entry does not hide the drift of the others. `Ok` holds the content the
    /// entry deploys where that had to be rendered to answer.
    fn barred_secret_reference(
        &self,
        profile: &MergedProfile,
        managed: &ManagedFileSpec,
    ) -> Result<std::result::Result<Option<String>, FileDriftResult>> {
        let target = expand_tilde(&managed.target, cfgd_core::FILE_TARGET_ROLE)?;
        let checked = self.secret_reference(profile, managed, &target)?;
        Ok(checked.map_err(|why| FileDriftResult {
            // absolute-path-ok: the drift row id, matched against stored rows
            target: target.display_posix(),
            matches: false,
            expected: "content its source may deploy".to_string(),
            actual: why.to_string(),
            unmanaged: false,
        }))
    }

    /// The refusal of a secret reference in what `managed` deploys, or the content
    /// where it had to be rendered to answer.
    fn secret_reference(
        &self,
        profile: &MergedProfile,
        managed: &ManagedFileSpec,
        target: &Path,
    ) -> Result<Result<Option<String>>> {
        let Some(limits) = barred_from_secrets(profile, target) else {
            return Ok(Ok(None));
        };
        if managed.strategy == Some(FileStrategy::Patch) {
            return Ok(Ok(None));
        }
        let source = self.resolve_source_path(&managed.source)?;
        let strategy = self.effective_strategy(&source, managed.strategy);
        if !source.is_file() || !matches!(strategy, FileStrategy::Copy | FileStrategy::Template) {
            return Ok(Ok(None));
        }
        let content = self.source_content(&source, managed.origin.as_deref())?;
        Ok(refuse_secret_reference(limits, managed, &content).map(|()| Some(content)))
    }

    /// Resolve the effective strategy for a managed file.
    /// Template files always use Copy (can't symlink unrendered templates).
    pub(super) fn effective_strategy(
        &self,
        source: &Path,
        per_file: Option<FileStrategy>,
    ) -> FileStrategy {
        // `Patch` edits the target in place and never reads the source, so a
        // `.tera` source path must not silently downgrade it to a whole-file
        // Copy — that would overwrite exactly the content it promises to keep.
        if per_file == Some(FileStrategy::Patch) {
            return FileStrategy::Patch;
        }
        if is_tera_template(source) {
            return FileStrategy::Copy;
        }
        match per_file.unwrap_or(self.global_strategy) {
            // No filesystem hard-links a directory, so its files are copied, as a
            // module's directory entry already is.
            FileStrategy::Hardlink if source.is_dir() => FileStrategy::Copy,
            strategy => strategy,
        }
    }

    /// What stands where an entry deployed as a copy should be, when that is a
    /// link: the next apply replaces it whatever its content.
    fn copy_is_a_link(
        &self,
        source: &Path,
        target: &Path,
        per_file: Option<FileStrategy>,
    ) -> Option<&'static str> {
        let strategy = self.effective_strategy(source, per_file);
        if !matches!(strategy, FileStrategy::Copy | FileStrategy::Template) {
            return None;
        }
        if shares_source(source, target) {
            return Some(LINKED_TO_SOURCE);
        }
        target.is_symlink().then_some(LINKED_ELSEWHERE)
    }

    /// Whether `held` is what deploying `whole` to `target` leaves, with the edits
    /// the config makes to that file.
    fn holds(&self, target: &Path, whole: &str, held: &str) -> bool {
        self.edits
            .settled(target, whole.as_bytes(), held.as_bytes())
    }

    /// `whole` as `target` holds it after the edits the config makes to it, which
    /// is what a diff shows. An edit that cannot be made reports that itself.
    pub(crate) fn edited(&self, target: &Path, whole: &str) -> String {
        self.edits
            .over(target, whole)
            .unwrap_or_else(|| whole.to_string())
    }

    /// Script-execution binding for a profile-declared `Patch` file: a relative
    /// `patch.script` resolves against the config directory.
    fn patch_binding(&self, context: ReconcileContext) -> Result<PatchBinding> {
        PatchBinding::profile(&self.config_dir, &self.profile_name, context)
    }

    /// Current-vs-patched content for a profile-declared `Patch` file.
    ///
    /// The single evaluation entry point for the profile paths (`plan`, `diff`,
    /// `file_drift_results`) so all three agree on what "up to date" means.
    fn evaluate(
        &self,
        managed: &ManagedFileSpec,
        target: &Path,
        context: ReconcileContext,
    ) -> Result<PatchOutcome> {
        self.evaluate_spec(Self::patch_spec(managed, target)?, target, context)
    }

    /// [`Self::evaluate`] for callers that already hold the `patch` block —
    /// the apply path (which reads it off the planned action) and the dry-run
    /// preview.
    pub(crate) fn evaluate_spec(
        &self,
        spec: &PatchSpec,
        target: &Path,
        context: ReconcileContext,
    ) -> Result<PatchOutcome> {
        evaluate_patch(spec, target, &self.patch_binding(context)?.context())
    }

    /// The `patch` block a `Patch` entry must carry (guaranteed by
    /// `validate_managed_file_specs`; re-checked here because this module is
    /// reachable from callers that build specs programmatically).
    fn patch_spec<'s>(managed: &'s ManagedFileSpec, target: &Path) -> Result<&'s PatchSpec> {
        managed.patch.as_ref().ok_or_else(|| {
            FileError::PatchBlockMissing {
                path: target.to_path_buf(),
            }
            .into()
        })
    }

    /// Build a plan of file actions by comparing desired state (from profile) to actual state (on
    /// disk).
    pub fn plan(&self, profile: &MergedProfile) -> Result<Vec<FileAction>> {
        let mut actions = Vec::new();
        let mut found = Vec::new();

        for managed in &profile.files.managed {
            let target_path = expand_tilde(&managed.target, cfgd_core::FILE_TARGET_ROLE)?;

            // Branch on the declared strategy before resolving `source` at all:
            // a `Patch` entry has no source (an empty one would resolve to the
            // config directory itself, which `resolve_source_path` would hand
            // back as an "existing" path and the content comparison below would
            // then try to read as a file).
            if managed.strategy == Some(FileStrategy::Patch) {
                let origin = managed
                    .origin
                    .clone()
                    .unwrap_or_else(|| LOCAL_LAYER.to_string());
                let outcome = self.evaluate(managed, &target_path, ReconcileContext::Apply)?;
                // A converged target needs no write, but its declared mode can
                // still drift, so the permission check below runs either way.
                if !outcome.is_up_to_date() {
                    actions.push(if target_path.exists() {
                        FileAction::Update {
                            source: PathBuf::new(),
                            target: target_path.clone(),
                            diff: patch_unified_diff(&target_path, &outcome),
                            origin,
                            strategy: FileStrategy::Patch,
                            // Apply re-evaluates the merge against whatever the
                            // target holds at write time, so there is no planned
                            // content to invalidate: an out-of-band edit between
                            // plan and apply is folded in, not overwritten.
                            source_hash: None,
                            patch: managed.patch.clone(),
                        }
                    } else {
                        FileAction::Create {
                            source: PathBuf::new(),
                            target: target_path.clone(),
                            origin,
                            strategy: FileStrategy::Patch,
                            source_hash: None,
                            patch: managed.patch.clone(),
                        }
                    });
                } else if target_path.is_file() && !target_path.is_symlink() {
                    let hash = cfgd_core::sha256_hex(outcome.current.as_bytes());
                    let file = self.found_file(&target_path, hash);
                    found.extend(file.map(|file| FoundFile {
                        patched: true,
                        ..file
                    }));
                }
                if let Some(action) = self.check_permissions(
                    &target_path,
                    managed,
                    profile,
                    FileStrategy::Patch,
                    None,
                )? {
                    actions.push(action);
                }
                continue;
            }

            let source_path = self.resolve_source_path(&managed.source)?;

            if !source_path.exists() {
                if managed.private {
                    // Private files are local-only — skip silently on other machines
                    actions.push(FileAction::Skip {
                        target: target_path,
                        reason: "private (local only)".to_string(),
                        origin: managed
                            .origin
                            .clone()
                            .unwrap_or_else(|| LOCAL_LAYER.to_string()),
                    });
                    continue;
                }
                return Err(FileError::SourceNotFound { path: source_path }.into());
            }

            cfgd_core::reconciler::refuse_target_that_is_source(&source_path, &target_path)?;

            let strategy = self.effective_strategy(&source_path, managed.strategy);

            // Validate encryption requirements before planning.
            if let Some(enc) = &managed.encryption {
                // Always mode is incompatible with Symlink/Hardlink strategies because
                // those strategies expose the unencrypted source file on disk directly.
                if enc.mode == EncryptionMode::Always
                    && matches!(strategy, FileStrategy::Symlink | FileStrategy::Hardlink)
                {
                    return Err(FileError::EncryptionStrategyIncompatible {
                        path: source_path.clone(),
                        strategy: format!("{:?}", strategy),
                    }
                    .into());
                }

                // For InRepo (and Always) mode: the source file in the repo must be
                // encrypted with the declared backend.
                let encrypted = cfgd_core::is_file_encrypted(&source_path, &enc.backend)?;
                if !encrypted {
                    return Err(FileError::NotEncrypted {
                        path: source_path.clone(),
                        backend: enc.backend.clone(),
                    }
                    .into());
                }
            }
            let origin = managed
                .origin
                .clone()
                .unwrap_or_else(|| LOCAL_LAYER.to_string());

            // For symlink/hardlink: check if the target is already the correct link
            if matches!(strategy, FileStrategy::Symlink | FileStrategy::Hardlink) {
                let is_current = is_linked_to(&source_path, &target_path, strategy)
                    || strategy == FileStrategy::Hardlink
                        && self.edits.unlinked(&source_path, &target_path);

                if is_current {
                    if let Some(action) = self.check_permissions(
                        &target_path,
                        managed,
                        profile,
                        strategy,
                        Some(&source_path),
                    )? {
                        actions.push(action);
                    }
                } else if target_path.exists() || target_path.symlink_metadata().is_ok() {
                    actions.push(FileAction::Update {
                        source: source_path.clone(),
                        target: target_path.clone(),
                        diff: format!("target will be re-linked ({:?})", strategy),
                        origin,
                        strategy,
                        source_hash: None,
                        patch: None,
                    });
                    if let Some(action) = self.planned_permissions(
                        &target_path,
                        managed,
                        profile,
                        strategy,
                        Some(&source_path),
                    )? {
                        actions.push(action);
                    }
                } else {
                    actions.push(FileAction::Create {
                        source: source_path.clone(),
                        target: target_path.clone(),
                        origin,
                        strategy,
                        source_hash: None,
                        patch: None,
                    });
                    if let Some(action) = self.check_permissions(
                        &target_path,
                        managed,
                        profile,
                        strategy,
                        Some(&source_path),
                    )? {
                        actions.push(action);
                    }
                }
                continue;
            }

            // A directory is copied file by file, its files as they are.
            if source_path.is_dir() {
                let present = target_path.symlink_metadata().is_ok();
                if !present || !directories_content_equal(&source_path, &target_path, &self.edits)?
                {
                    actions.push(if present {
                        FileAction::Update {
                            source: source_path.clone(),
                            target: target_path.clone(),
                            diff: describe_directory_unequal(&source_path, &target_path),
                            origin,
                            strategy,
                            source_hash: None,
                            patch: None,
                        }
                    } else {
                        FileAction::Create {
                            source: source_path.clone(),
                            target: target_path.clone(),
                            origin,
                            strategy,
                            source_hash: None,
                            patch: None,
                        }
                    });
                }
                if let Some(action) = self.check_permissions(
                    &target_path,
                    managed,
                    profile,
                    strategy,
                    Some(&source_path),
                )? {
                    actions.push(action);
                }
                continue;
            }

            // Copy/Template strategy: compare rendered content
            let rendered_content = self.source_content(&source_path, managed.origin.as_deref())?;
            // An apply refuses content that changed since.
            if let Some(limits) = barred_from_secrets(profile, &target_path) {
                refuse_secret_reference(limits, managed, &rendered_content)?;
            }

            if target_path.is_dir() || shares_source(&source_path, &target_path) {
                let diff = if target_path.is_dir() {
                    describe_directory_unequal(&source_path, &target_path)
                } else {
                    LINKED_TO_SOURCE.to_string()
                };
                actions.push(FileAction::Update {
                    source: source_path.clone(),
                    target: target_path.clone(),
                    diff,
                    origin,
                    strategy,
                    source_hash: Some(cfgd_core::sha256_hex(rendered_content.as_bytes())),
                    patch: None,
                });
                if let Some(action) = self.planned_permissions(
                    &target_path,
                    managed,
                    profile,
                    strategy,
                    Some(&source_path),
                )? {
                    actions.push(action);
                }
            } else if target_path.exists() {
                let target_content =
                    fs::read_to_string(&target_path).map_err(|e| FileError::Io {
                        path: target_path.clone(),
                        source: e,
                    })?;

                let same_content = self.holds(&target_path, &rendered_content, &target_content);
                if same_content && !target_path.is_symlink() {
                    let hash = cfgd_core::sha256_hex(target_content.as_bytes());
                    found.extend(self.found_file(&target_path, hash));
                    if let Some(action) = self.check_permissions(
                        &target_path,
                        managed,
                        profile,
                        strategy,
                        Some(&source_path),
                    )? {
                        actions.push(action);
                    }
                } else {
                    let unified = if same_content {
                        LINKED_ELSEWHERE.to_string()
                    } else {
                        TextDiff::from_lines(
                            &target_content,
                            self.edited(&target_path, &rendered_content),
                        )
                        .unified_diff()
                        .header(&target_path.display_posix(), &source_path.display_posix())
                        .to_string()
                    };

                    let content_hash = cfgd_core::sha256_hex(rendered_content.as_bytes());
                    actions.push(FileAction::Update {
                        source: source_path.clone(),
                        target: target_path.clone(),
                        diff: unified,
                        origin,
                        strategy,
                        source_hash: Some(content_hash),
                        patch: None,
                    });

                    if let Some(action) = self.check_permissions(
                        &target_path,
                        managed,
                        profile,
                        strategy,
                        Some(&source_path),
                    )? {
                        actions.push(action);
                    }
                }
            } else {
                let content_hash = cfgd_core::sha256_hex(rendered_content.as_bytes());
                actions.push(FileAction::Create {
                    source: source_path.clone(),
                    target: target_path.clone(),
                    origin,
                    strategy,
                    source_hash: Some(content_hash),
                    patch: None,
                });

                if let Some(action) = self.check_permissions(
                    &target_path,
                    managed,
                    profile,
                    strategy,
                    Some(&source_path),
                )? {
                    actions.push(action);
                }
            }
        }

        // A file deployed whole and patched holds nothing but declared content.
        let whole: std::collections::HashSet<PathBuf> = found
            .iter()
            .filter(|file| !file.patched)
            .map(|file| file.path.clone())
            .collect();
        found.retain(|file| !file.patched || !whole.contains(&file.path));
        *self.found.lock().unwrap_or_else(|e| e.into_inner()) = found;
        Ok(actions)
    }

    /// Show diffs for all managed files, with syntax highlighting.
    /// The `(target, content hash)` pair of every managed file this profile
    /// deploys by Symlink/Hardlink whose target is converged on disk — the
    /// backing implementation of
    /// [`FileManager::link_deployed_content_hashes`](cfgd_core::providers::FileManager::link_deployed_content_hashes).
    ///
    /// A directory-shaped entry (a whole `lua/` tree deployed by one link)
    /// records the digest of every file under it, through the same
    /// [`cfgd_core::reconciler::link_deployed_digest`] a module's aggregate
    /// reads, so an edit anywhere under the link moves the row.
    pub(super) fn link_deployed_content(
        &self,
        profile: &MergedProfile,
    ) -> Result<Vec<cfgd_core::providers::LinkDeployedRow>> {
        let mut deployed = Vec::new();

        for managed in &profile.files.managed {
            if managed.strategy == Some(FileStrategy::Patch) {
                continue;
            }
            let source_path = self.resolve_source_path(&managed.source)?;
            let strategy = self.effective_strategy(&source_path, managed.strategy);
            if !matches!(strategy, FileStrategy::Symlink | FileStrategy::Hardlink) {
                continue;
            }
            let target_path = expand_tilde(&managed.target, cfgd_core::FILE_TARGET_ROLE)?;
            if !is_linked_to(&source_path, &target_path, strategy) {
                continue;
            }
            // A source that exists but cannot be read leaves the question
            // unanswered, which is not the same as an answer of "unchanged":
            // report nothing for it and let the recorded hash stand.
            match cfgd_core::reconciler::link_deployed_digest(&source_path, &target_path) {
                Some(digest) => deployed.push(cfgd_core::providers::LinkDeployedRow {
                    target: target_path,
                    hash: digest.hash,
                    file_hashes: digest.file_hashes,
                }),
                None => tracing::debug!("cannot hash {}", source_path.posix()),
            }
        }

        Ok(deployed)
    }

    /// Render and print file diffs for the profile, returning one
    /// [`FileDriftResult`] per managed file. The caller reports drift when any
    /// record does not match, and serializes the records on the structured
    /// path so `-o json` carries the same per-file detail the terminal shows.
    pub fn diff(&self, profile: &MergedProfile, printer: &Printer) -> Result<Vec<FileDriftResult>> {
        let mut results = Vec::new();

        for managed in Self::sorted_managed_specs(profile) {
            results.push(self.diff_managed_one(profile, managed, printer)?);
        }

        Ok(results)
    }

    /// The profile's managed entries in target order — the ONE ordering every
    /// diff render walks. Declaration order says nothing about the machine:
    /// two profiles that deploy the same files report the same drift, in
    /// target order, so a reader compares two runs rather than two spellings
    /// of one config. Crate-public so a caller re-rendering a drifted subset
    /// reads the same list in the same order.
    pub(crate) fn sorted_managed_specs(profile: &MergedProfile) -> Vec<&ManagedFileSpec> {
        let mut managed_files: Vec<&_> = profile.files.managed.iter().collect();
        managed_files.sort_by(|a, b| a.target.cmp(&b.target));
        managed_files
    }

    /// Render one managed entry's inline diff and return its drift record —
    /// the per-entry body of [`Self::diff`], public to the crate so a caller
    /// that already knows WHICH entries drifted (a non-printing check ran
    /// first) re-renders only those instead of re-comparing every file.
    pub(crate) fn diff_managed_one(
        &self,
        profile: &MergedProfile,
        managed: &ManagedFileSpec,
        printer: &Printer,
    ) -> Result<FileDriftResult> {
        let rendered = match self.barred_secret_reference(profile, managed)? {
            Ok(rendered) => rendered,
            Err(refused) => {
                printer
                    .status(Role::Warn, cfgd_core::fold_home_in_text(&refused.target))
                    .detail(refused.actual.clone());
                return Ok(refused);
            }
        };
        if managed.strategy == Some(FileStrategy::Patch) {
            let target_path = expand_tilde(&managed.target, cfgd_core::FILE_TARGET_ROLE)?;
            let evaluated = self.evaluate(managed, &target_path, ReconcileContext::Reconcile);
            return Ok(render_patch_diff(&target_path, evaluated, printer));
        }

        let source_path = self.resolve_source_path(&managed.source)?;
        self.diff_rendered(
            &source_path,
            &managed.target,
            managed.origin.as_deref(),
            managed.strategy,
            rendered,
            printer,
        )
    }

    /// Render the inline content diff for a single source/target pair and
    /// return its drift record. `source_path` must already be resolved; `target` is
    /// `~`-expanded internally. A drifted target shows a unified diff; a missing
    /// target shows the would-be-created content syntax-highlighted; a missing
    /// source emits a warning and reports a non-matching record naming it. The
    /// record shape matches `Self::file_drift_one`. Shared by the profile-file path
    /// ([`Self::diff`]) and the module-file path so both render identically.
    ///
    /// `per_file_strategy` is the entry's own strategy override, if any — it is
    /// resolved to an effective [`FileStrategy`] internally via
    /// `Self::effective_strategy`, the same resolution `plan()` performs, so
    /// this and the plan agree on what "converged" means for the same entry.
    pub fn diff_one(
        &self,
        source_path: &Path,
        target: &Path,
        origin: Option<&str>,
        per_file_strategy: Option<FileStrategy>,
        printer: &Printer,
    ) -> Result<FileDriftResult> {
        self.diff_rendered(
            source_path,
            target,
            origin,
            per_file_strategy,
            None,
            printer,
        )
    }

    /// [`Self::diff_one`] over the source content where the caller has it.
    fn diff_rendered(
        &self,
        source_path: &Path,
        target: &Path,
        origin: Option<&str>,
        per_file_strategy: Option<FileStrategy>,
        rendered: Option<String>,
        printer: &Printer,
    ) -> Result<FileDriftResult> {
        let target_path = expand_tilde(target, cfgd_core::FILE_TARGET_ROLE)?;
        // absolute-path-ok: the drift row id, matched against stored rows
        let target_id = target_path.display_posix();

        if !source_path.exists() {
            printer.status_simple(
                Role::Warn,
                format!(
                    "Source not found: {}",
                    cfgd_core::fold_home_in_text(&source_path.display_posix())
                ),
            );
            // Reported as a non-match, not as "no drift": the desired content
            // could not be determined, which is never the same as convergence.
            return Ok(FileDriftResult {
                target: target_id,
                matches: false,
                expected: cfgd_core::providers::SOURCE_MISSING_EXPECTED.to_string(),
                // absolute-path-ok: a recorded drift operand and the `-o json`
                // field; the human line above folds its own copy
                actual: format!("source not found: {}", source_path.posix()),
                unmanaged: false,
            });
        }

        if let Some(refused) = target_is_source(source_path, &target_path) {
            printer.status_simple(Role::Warn, cfgd_core::fold_home_in_text(&refused.actual));
            return Ok(refused);
        }

        // A directory-shaped managed entry (a module's whole `lua/` tree
        // deployed by symlink OR copy) has no single-file content to render —
        // the `fs::read_to_string` calls below error "Is a directory" the
        // instant either side is one. Content equality is also the wrong
        // question for a Symlink/Hardlink strategy: convergence there is link
        // identity. For Copy/Template it genuinely IS a content question, just
        // over every file in the tree rather than one — `directories_content_equal`
        // answers that. Branching on the entry's OWN resolved strategy (not a
        // blanket link-identity check) is what keeps a `files.strategy: copy`
        // profile — the usual Windows choice when Developer Mode is off — from
        // reporting a converged directory permanently drifted.
        if source_path.is_dir() || target_path.is_dir() {
            let strategy = self.effective_strategy(source_path, per_file_strategy);
            let uses_link_identity =
                matches!(strategy, FileStrategy::Symlink | FileStrategy::Hardlink);
            let matches = if uses_link_identity {
                is_linked_to(source_path, &target_path, strategy)
            } else {
                directories_content_equal(source_path, &target_path, &self.edits)?
            };
            let expected = if uses_link_identity {
                "linked to managed source"
            } else {
                "directory content matches source"
            };
            let actual = if matches {
                expected.to_string()
            } else if uses_link_identity {
                describe_unlinked(&target_path)
            } else {
                describe_directory_unequal(source_path, &target_path)
            };
            if !matches {
                printer.status_simple(
                    Role::Info,
                    format!(
                        "{} ({})",
                        cfgd_core::fold_home_in_text(&target_path.display_posix()),
                        actual
                    ),
                );
            }
            return Ok(FileDriftResult {
                target: target_id,
                matches,
                expected: expected.to_string(),
                actual,
                unmanaged: false,
            });
        }

        let rendered_content = match rendered {
            Some(content) => content,
            None => self.source_content(source_path, origin)?,
        };

        if target_path.exists() {
            let target_content = fs::read_to_string(&target_path).map_err(|e| FileError::Io {
                path: target_path.clone(),
                source: e,
            })?;

            let linked = self.copy_is_a_link(source_path, &target_path, per_file_strategy);
            let same_content = self.holds(&target_path, &rendered_content, &target_content);
            let matches = same_content && linked.is_none();
            if !matches {
                printer.status_simple(
                    Role::Info,
                    cfgd_core::fold_home_in_text(&target_path.display_posix()),
                );
                printer.diff(
                    &target_content,
                    &self.edited(&target_path, &rendered_content),
                );
            }
            Ok(FileDriftResult {
                target: target_id,
                matches,
                expected: "content matches source".to_string(),
                actual: if matches {
                    "content matches source".to_string()
                } else if let Some(linked) = linked.filter(|_| same_content) {
                    linked.to_string()
                } else {
                    "content differs from source".to_string()
                },
                unmanaged: false,
            })
        } else {
            printer.status_simple(
                Role::Info,
                format!(
                    "{} (new file)",
                    cfgd_core::fold_home_in_text(&target_path.display_posix())
                ),
            );
            let lang = detect_language(&target_path);
            printer.syntax_highlight(&self.edited(&target_path, &rendered_content), &lang);
            Ok(FileDriftResult {
                target: target_id,
                matches: false,
                expected: "present".to_string(),
                actual: "missing".to_string(),
                unmanaged: false,
            })
        }
    }

    /// Compute per-file content-drift results without rendering anything.
    ///
    /// Each managed file yields the strategy it declares and one
    /// [`FileDriftResult`] describing whether the
    /// on-disk target matches the rendered source content (presence AND bytes).
    /// This is the non-printing counterpart to [`Self::diff`]; it reuses the same
    /// source-render and target-compare logic so `verify` and the `status`/`verify`
    /// `--exit-code` gate share one content-aware detector instead of a presence-only
    /// check. A source that cannot be found is reported as a non-matching result
    /// rather than an error so a single bad entry can't mask drift elsewhere.
    pub(crate) fn file_drift_results(
        &self,
        profile: &MergedProfile,
    ) -> Result<Vec<(Option<FileStrategy>, FileDriftResult)>> {
        let mut results = Vec::new();

        for managed in &profile.files.managed {
            let rendered = match self.barred_secret_reference(profile, managed)? {
                Ok(rendered) => rendered,
                Err(refused) => {
                    results.push((managed.strategy, refused));
                    continue;
                }
            };
            if managed.strategy == Some(FileStrategy::Patch) {
                let target_path = expand_tilde(&managed.target, cfgd_core::FILE_TARGET_ROLE)?;
                let evaluated = self.evaluate(managed, &target_path, ReconcileContext::Reconcile);
                let drift = patch_drift_result(&target_path, evaluated);
                results.push((managed.strategy, drift));
                continue;
            }

            let drift = self.rendered_file_drift(
                &self.resolve_source_path(&managed.source)?,
                &managed.target,
                managed.origin.as_deref(),
                managed.strategy,
                rendered,
            )?;
            results.push((managed.strategy, drift));
        }

        Ok(results)
    }

    /// Content-drift outcome for a single source/target pair.
    ///
    /// `source_path` must already be resolved (relative entries are resolved by
    /// the caller via [`Self::resolve_source_path`]); `target` is expanded for
    /// `~` internally. The source is rendered (tera template when the extension
    /// matches `origin`'s context, otherwise read as-is) and byte-compared to the
    /// on-disk target, yielding present/missing/differs. A source that cannot be
    /// found is reported as a non-matching result rather than an error so a single
    /// bad entry can't mask drift elsewhere. Shared by both the profile-file path
    /// ([`Self::file_drift_results`]) and the module-file path so every managed
    /// file is content-aware, not presence-only.
    ///
    /// `per_file_strategy` — see [`Self::diff_one`]'s doc; same resolution, same
    /// reason.
    pub(crate) fn file_drift_one(
        &self,
        source_path: &Path,
        target: &Path,
        origin: Option<&str>,
        per_file_strategy: Option<FileStrategy>,
    ) -> Result<FileDriftResult> {
        self.rendered_file_drift(source_path, target, origin, per_file_strategy, None)
    }

    /// [`Self::file_drift_one`] over the source content where the caller has it.
    fn rendered_file_drift(
        &self,
        source_path: &Path,
        target: &Path,
        origin: Option<&str>,
        per_file_strategy: Option<FileStrategy>,
        rendered: Option<String>,
    ) -> Result<FileDriftResult> {
        let target_path = expand_tilde(target, cfgd_core::FILE_TARGET_ROLE)?;
        let target_id = target_path.display_posix();

        if !source_path.exists() {
            return Ok(FileDriftResult {
                target: target_id,
                matches: false,
                expected: cfgd_core::providers::SOURCE_MISSING_EXPECTED.to_string(),
                actual: format!("source not found: {}", source_path.posix()),
                unmanaged: false,
            });
        }

        if let Some(refused) = target_is_source(source_path, &target_path) {
            return Ok(refused);
        }

        // Same directory guard as `diff_one` — see its comment. `verify`,
        // `status --scan` and compliance all resolve through this
        // function, so a module's directory-strategy files (a whole `lua/`
        // tree deployed by symlink OR copy) would otherwise crash every one of
        // them with "Is a directory" the instant either side is one.
        if source_path.is_dir() || target_path.is_dir() {
            let strategy = self.effective_strategy(source_path, per_file_strategy);
            let uses_link_identity =
                matches!(strategy, FileStrategy::Symlink | FileStrategy::Hardlink);
            let matches = if uses_link_identity {
                is_linked_to(source_path, &target_path, strategy)
            } else {
                directories_content_equal(source_path, &target_path, &self.edits)?
            };
            let expected = if uses_link_identity {
                "linked to managed source"
            } else {
                "directory content matches source"
            };
            let actual = if matches {
                expected.to_string()
            } else if uses_link_identity {
                describe_unlinked(&target_path)
            } else {
                describe_directory_unequal(source_path, &target_path)
            };
            return Ok(FileDriftResult {
                target: target_id,
                matches,
                expected: expected.to_string(),
                actual,
                unmanaged: false,
            });
        }

        let rendered_content = match rendered {
            Some(content) => content,
            None => self.source_content(source_path, origin)?,
        };

        if target_path.exists() {
            let target_content = fs::read_to_string(&target_path).map_err(|e| FileError::Io {
                path: target_path.clone(),
                source: e,
            })?;
            let linked = self.copy_is_a_link(source_path, &target_path, per_file_strategy);
            let same_content = self.holds(&target_path, &rendered_content, &target_content);
            let matches = same_content && linked.is_none();
            Ok(FileDriftResult {
                target: target_id,
                matches,
                expected: "content matches source".to_string(),
                actual: if matches {
                    "content matches source".to_string()
                } else if let Some(linked) = linked.filter(|_| same_content) {
                    linked.to_string()
                } else {
                    "content differs from source".to_string()
                },
                unmanaged: false,
            })
        } else {
            Ok(FileDriftResult {
                target: target_id,
                matches: false,
                expected: "present".to_string(),
                actual: "missing".to_string(),
                unmanaged: false,
            })
        }
    }

    /// Check if permissions need to be changed for a target file.
    ///
    /// `strategy` and `source` name the file the declared mode is FOR: see
    /// [`cfgd_core::providers::FileAction::SetPermissions::chmod_path`]. A target
    /// that does not exist yet has no mode to compare against, so the chmod is
    /// planned from the declaration alone, as [`Self::planned_permissions`] does
    /// for a target this run is about to re-link.
    pub(super) fn check_permissions(
        &self,
        target: &Path,
        managed: &ManagedFileSpec,
        profile: &MergedProfile,
        strategy: FileStrategy,
        source: Option<&Path>,
    ) -> Result<Option<FileAction>> {
        let Some(desired_mode) = self.declared_mode(target, managed, profile)? else {
            return Ok(None);
        };

        // A copy replaces a link at its target, so the mode behind one is not the
        // mode of the file the copy leaves.
        let replaced =
            matches!(strategy, FileStrategy::Copy | FileStrategy::Template) && target.is_symlink();
        if target.exists() && !replaced {
            let metadata = fs::metadata(target).map_err(|e| FileError::Io {
                path: target.to_path_buf(),
                source: e,
            })?;
            if cfgd_core::file_permissions_mode(&metadata) == Some(desired_mode) {
                return Ok(None);
            }
        }

        Ok(Some(Self::set_permissions_action(
            target,
            desired_mode,
            strategy,
            source,
            managed,
        )))
    }

    /// The chmod a declared mode calls for, without reading the target's current
    /// one.
    ///
    /// What sits at the target now is the OLD destination of a link this run
    /// replaces, so its mode answers nothing about the entry: comparing against
    /// it would enforce the declaration one run late.
    pub(super) fn planned_permissions(
        &self,
        target: &Path,
        managed: &ManagedFileSpec,
        profile: &MergedProfile,
        strategy: FileStrategy,
        source: Option<&Path>,
    ) -> Result<Option<FileAction>> {
        Ok(self
            .declared_mode(target, managed, profile)?
            .map(|mode| Self::set_permissions_action(target, mode, strategy, source, managed)))
    }

    /// The chmod action for a declared mode, naming the file that mode is for.
    ///
    /// The layer comes off the entry, exactly as the `Create` and `Update`
    /// beside it take theirs: the chmod names the same target those actions do
    /// and records the same tracking row, so a hardcoded layer here overwrites
    /// the one the deploy just recorded.
    fn set_permissions_action(
        target: &Path,
        mode: u32,
        strategy: FileStrategy,
        source: Option<&Path>,
        managed: &ManagedFileSpec,
    ) -> FileAction {
        FileAction::SetPermissions {
            target: target.to_path_buf(),
            mode,
            origin: managed
                .origin
                .clone()
                .unwrap_or_else(|| LOCAL_LAYER.to_string()),
            chmod_path: match strategy {
                FileStrategy::Symlink => source.map(Path::to_path_buf),
                FileStrategy::Patch => {
                    Some(cfgd_core::merged_write_target(target)).filter(|file| file != target)
                }
                _ => None,
            },
        }
    }

    /// The octal mode this entry declares for `target`, parsed.
    fn declared_mode(
        &self,
        target: &Path,
        managed: &ManagedFileSpec,
        profile: &MergedProfile,
    ) -> Result<Option<u32>> {
        // Per-file permissions take priority (intended for managed files).
        // Global files.permissions map is a fallback (intended for unmanaged paths,
        // but can also be used for managed files by target or source path).
        let mode_str = managed
            .permissions
            .as_ref()
            .or_else(|| declared_permission(&profile.files.permissions, target))
            .or_else(|| declared_permission(&profile.files.permissions, &managed.source));

        if let Some(mode_str) = mode_str {
            // On Windows, file permissions are not applicable (NTFS uses inherited ACLs).
            // Skip generating SetPermissions actions and warn once. `warn!`, not
            // `info!`: a declared `mode:` being ignored is something the author
            // has to act on, and the default filter shows `warn` and above.
            #[cfg(windows)]
            {
                use std::sync::Once;
                static WARN_ONCE: Once = Once::new();
                WARN_ONCE.call_once(|| {
                    tracing::warn!(
                        "file permissions are not applicable on Windows (NTFS uses inherited ACLs); \
                         permissions settings will be ignored"
                    );
                });
                let _ = mode_str;
                return Ok(None);
            }
            #[cfg(not(windows))]
            {
                return cfgd_core::parse_octal_mode(mode_str)
                    .map(Some)
                    .map_err(|_| {
                        FileError::TemplateError {
                            path: target.to_path_buf(),
                            message: format!("invalid permission mode: {}", mode_str),
                        }
                        .into()
                    });
            }
        }

        Ok(None)
    }

    /// Resolve a source path relative to the config directory.
    pub(crate) fn resolve_source_path(
        &self,
        source: &str,
    ) -> std::result::Result<PathBuf, FileError> {
        // The shared resolver, so the row `cfgd decide` renders for a withheld
        // `files.*` item describes the same bytes this action would write.
        cfgd_core::resolve_managed_file_source(source, &self.config_dir).ok_or_else(|| {
            FileError::PathTraversal {
                path: self.config_dir.join(source),
                root: self.config_dir.clone(),
            }
        })
    }
}

/// The octal mode `profile.files.permissions` declares for one path, matching a
/// key by its folded spelling.
///
/// Both sides fold: the map's keys are written by hand in YAML, where a Windows
/// target can be authored with `\` as easily as `/`, and the two spell the same
/// file. Folding the probe alone matched a key only when the author happened to
/// pick the separator cfgd renders, so a declared `mode:` was dropped on the
/// other spelling with no diagnostic. The fold is a comparison, never a value
/// this function returns.
fn declared_permission(
    permissions: &std::collections::HashMap<String, String>,
    path: impl AsRef<Path>,
) -> Option<&String> {
    let wanted = cfgd_core::to_posix_string(path);
    permissions.get(&wanted).or_else(|| {
        permissions
            .iter()
            .find(|(key, _)| cfgd_core::to_posix_string(key) == wanted)
            .map(|(_, mode)| mode)
    })
}

/// Script-execution binding for a module-deployed `Patch` file: a relative
/// `patch.script` resolves against the *module's* directory, and the filter
/// sees the module's `CFGD_MODULE_*` metadata and declared env. Used by the
/// read-only paths (`diff`, `verify`, `status --scan`), hence
/// `CFGD_CONTEXT=reconcile`.
pub(crate) fn module_patch_binding(
    config_dir: &Path,
    resolved: &cfgd_core::config::ResolvedProfile,
    module: &cfgd_core::modules::ResolvedModule,
) -> Result<PatchBinding> {
    PatchBinding::module(
        config_dir,
        resolved.profile_name(),
        ReconcileContext::Reconcile,
        module,
    )
}

/// Render one `Patch` file's inline diff and report its drift record.
///
/// The counterpart of [`crate::files::CfgdFileManager::diff_one`] for targets cfgd only
/// partially owns: a converged target prints nothing, a drifted one shows
/// current → merged, and a target that does not exist yet shows the content the
/// merge would create. Shared by the profile-file and module-file diff paths.
pub(crate) fn render_patch_diff(
    target: &Path,
    evaluated: Result<PatchOutcome>,
    printer: &Printer,
) -> FileDriftResult {
    match &evaluated {
        Err(e) => printer.status_simple(
            Role::Warn,
            format!(
                "{}: {}",
                cfgd_core::fold_home_in_text(&target.display_posix()),
                patch_failure_detail(e)
            ),
        ),
        Ok(outcome) if !outcome.is_up_to_date() => {
            if target.exists() {
                printer.status_simple(
                    Role::Info,
                    cfgd_core::fold_home_in_text(&target.display_posix()),
                );
                printer.diff(&outcome.current, &outcome.patched);
            } else {
                printer.status_simple(
                    Role::Info,
                    format!(
                        "{} (new file)",
                        cfgd_core::fold_home_in_text(&target.display_posix())
                    ),
                );
                printer.syntax_highlight(&outcome.patched, &detect_language(target));
            }
        }
        Ok(_) => {}
    }
    // One record shape for the rendered and the silent path, so `diff -o json`
    // and `verify -o json` cannot describe the same file differently.
    patch_drift_result(target, evaluated)
}

/// Drift outcome for one `Patch` file: converged when re-running the merge over
/// the target's current content would change nothing.
///
/// An evaluation failure (an unparseable target, a filter that exits non-zero)
/// is reported as drift rather than propagated: read-only surfaces scan every
/// resource, and one broken filter must not blind the operator to unrelated
/// results. Write paths keep propagating the error — nothing may be written on
/// a guess.
pub(crate) fn patch_drift_result(
    target: &Path,
    evaluated: Result<PatchOutcome>,
) -> FileDriftResult {
    let outcome = match evaluated {
        Ok(o) => o,
        Err(e) => {
            return FileDriftResult {
                target: target.display_posix(),
                matches: false,
                expected: "content satisfies patch spec".to_string(),
                actual: patch_failure_detail(&e),
                unmanaged: false,
            };
        }
    };
    let matches = outcome.is_up_to_date();
    FileDriftResult {
        target: target.display_posix(),
        matches,
        expected: "content satisfies patch spec".to_string(),
        actual: if matches {
            "content satisfies patch spec".to_string()
        } else if target.exists() {
            "content differs from patch spec".to_string()
        } else {
            "missing".to_string()
        },
        unmanaged: false,
    }
}

/// Unified diff of a `Patch` target's current content against what the merge
/// would produce. Both sides name the target — unlike every other strategy the
/// "before" and "after" are the same file, not a source and a target.
pub(crate) fn patch_unified_diff(target: &Path, outcome: &PatchOutcome) -> String {
    let label = target.display_posix();
    TextDiff::from_lines(&outcome.current, &outcome.patched)
        .unified_diff()
        .header(&label, &label)
        .to_string()
}

/// Detect language from file extension for syntax highlighting.
pub(super) fn detect_language(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("txt")
        .to_string()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    use cfgd_core::config::{
        EncryptionMode, EncryptionSpec, FileStrategy, FilesSpec, LayerPolicy, ManagedFileSpec,
        MergedProfile, ProfileLayer, ProfileSpec, ResolvedProfile,
    };
    use cfgd_core::output::{Printer, Verbosity};
    use cfgd_core::providers::{FileAction, FileManager};

    use super::super::CfgdFileManager;
    use super::detect_language;

    fn make_manager(config_dir: &std::path::Path) -> CfgdFileManager {
        let resolved = make_resolved(FilesSpec::default());
        CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap()
    }

    fn make_resolved(files: FilesSpec) -> ResolvedProfile {
        ResolvedProfile {
            layers: vec![ProfileLayer {
                source: "local".to_string(),
                profile_name: "test".to_string(),
                priority: cfgd_core::config::LOCAL_LAYER_PRIORITY,
                policy: LayerPolicy::Local,
                spec: ProfileSpec::default(),
            }],
            merged: MergedProfile {
                files,
                ..Default::default()
            },
        }
    }

    fn spec(
        source: &str,
        target: std::path::PathBuf,
        strategy: Option<FileStrategy>,
    ) -> ManagedFileSpec {
        ManagedFileSpec {
            patch: None,
            source: source.to_string(),
            target,
            strategy,
            private: false,
            origin: None,
            encryption: None,
            permissions: None,
        }
    }

    #[test]
    fn content_drift_trait_delegates_matching() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();
        let source = config_dir.join("src.txt");
        let target = config_dir.join("target.txt");
        fs::write(&source, "hello world").unwrap();
        fs::write(&target, "hello world").unwrap();

        let fm = make_manager(config_dir);
        let result = FileManager::content_drift(&fm, &source, &target, None, None).unwrap();
        assert!(result.matches);
        assert_eq!(result.actual, "content matches source");
    }

    #[test]
    fn content_drift_trait_delegates_tampered() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();
        let source = config_dir.join("src.txt");
        let target = config_dir.join("target.txt");
        fs::write(&source, "hello world").unwrap();
        fs::write(&target, "tampered").unwrap();

        let fm = make_manager(config_dir);
        let result = FileManager::content_drift(&fm, &source, &target, None, None).unwrap();
        assert!(!result.matches);
        assert!(
            result.actual.contains("differs"),
            "expected 'differs' in actual, got: {}",
            result.actual
        );
    }

    #[test]
    fn content_drift_trait_delegates_missing_target() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();
        let source = config_dir.join("src.txt");
        let target = config_dir.join("absent.txt");
        fs::write(&source, "hello world").unwrap();

        let fm = make_manager(config_dir);
        let result = FileManager::content_drift(&fm, &source, &target, None, None).unwrap();
        assert!(!result.matches);
        assert_eq!(result.actual, "missing");
    }

    #[test]
    fn content_drift_trait_symlinked_directory_reports_no_drift() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();
        let source = config_dir.join("src_dir");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("a.lua"), "return {}").unwrap();
        let target = config_dir.join("target_dir");
        cfgd_core::create_symlink(&source, &target).unwrap();

        let fm = make_manager(config_dir);
        let result = FileManager::content_drift(&fm, &source, &target, None, None).unwrap();
        assert!(
            result.matches,
            "a directory correctly symlinked to its source must report no drift, got: {result:?}"
        );
    }

    #[test]
    fn content_drift_trait_directory_target_not_a_symlink_reports_drift_without_crashing() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();
        let source = config_dir.join("src_dir");
        fs::create_dir(&source).unwrap();
        let target = config_dir.join("target_dir");
        // A real directory, not a symlink — e.g. a Copy-strategy deployment,
        // or a symlink someone replaced by hand. `fs::read_to_string` on
        // either side of this pair is what used to error "Is a directory".
        fs::create_dir(&target).unwrap();

        let fm = make_manager(config_dir);
        let result = FileManager::content_drift(&fm, &source, &target, None, None).unwrap();
        assert!(!result.matches);
        assert_eq!(result.actual, "present but not linked to managed source");
    }

    #[test]
    fn content_drift_trait_directory_source_missing_target_reports_missing() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();
        let source = config_dir.join("src_dir");
        fs::create_dir(&source).unwrap();
        let target = config_dir.join("absent_dir");

        let fm = make_manager(config_dir);
        let result = FileManager::content_drift(&fm, &source, &target, None, None).unwrap();
        assert!(!result.matches);
        assert_eq!(result.actual, "missing");
    }

    #[test]
    fn diff_one_symlinked_directory_reports_no_drift_and_does_not_crash() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();
        let source = config_dir.join("src_dir");
        fs::create_dir(&source).unwrap();
        let target = config_dir.join("target_dir");
        cfgd_core::create_symlink(&source, &target).unwrap();

        let fm = make_manager(config_dir);
        let printer = Printer::for_test().0;
        let result = fm.diff_one(&source, &target, None, None, &printer).unwrap();
        assert!(result.matches);
    }

    #[test]
    fn diff_one_directory_replaced_by_plain_directory_reports_drift_without_crashing() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();
        let source = config_dir.join("src_dir");
        fs::create_dir(&source).unwrap();
        let target = config_dir.join("target_dir");
        fs::create_dir(&target).unwrap();

        let fm = make_manager(config_dir);
        let printer = Printer::for_test().0;
        // The regression this guards: before the directory guard, this call
        // returned `Err(FileError::Io { .. Is a directory .. })` instead of a
        // drift record.
        let result = fm.diff_one(&source, &target, None, None, &printer).unwrap();
        assert!(!result.matches);
    }

    /// A `strategy: copy` directory deployment — the usual Windows choice
    /// when Developer Mode is off — has no symlink and no shared inode by
    /// design, so a converged one must NOT report the permanent false drift
    /// a link-identity-only guard produced.
    #[test]
    fn diff_one_copy_deployed_directory_reports_no_drift_when_converged() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();
        let source = config_dir.join("src_dir");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("a.lua"), "return {}").unwrap();
        fs::create_dir(source.join("sub")).unwrap();
        fs::write(source.join("sub").join("b.lua"), "return 1").unwrap();
        let target = config_dir.join("target_dir");
        // The real deployment path for a Copy-strategy directory (see
        // `reconciler/modules.rs`'s `_ => copy_dir_recursive(...)` arm), not a
        // hand-rolled stand-in.
        cfgd_core::copy_dir_recursive(&source, &target).unwrap();

        let fm = make_manager(config_dir);
        let printer = Printer::for_test().0;
        let result = fm
            .diff_one(&source, &target, None, Some(FileStrategy::Copy), &printer)
            .unwrap();
        assert!(
            result.matches,
            "a converged copy-deployed directory must report no drift, got: {result:?}"
        );
        assert_eq!(result.actual, "directory content matches source");
    }

    /// A file tampered INSIDE a copy-deployed directory must still be
    /// caught — the drift-detection fix above must not trade a false
    /// positive for a false negative.
    #[test]
    fn diff_one_copy_deployed_directory_reports_drift_when_a_file_inside_is_tampered() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();
        let source = config_dir.join("src_dir");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("a.lua"), "return {}").unwrap();
        let target = config_dir.join("target_dir");
        cfgd_core::copy_dir_recursive(&source, &target).unwrap();
        fs::write(target.join("a.lua"), "# not mine").unwrap();

        let fm = make_manager(config_dir);
        let printer = Printer::for_test().0;
        let result = fm
            .diff_one(&source, &target, None, Some(FileStrategy::Copy), &printer)
            .unwrap();
        assert!(
            !result.matches,
            "a tampered file inside the deployed directory must be reported as drift"
        );
        assert_eq!(result.actual, "directory content differs from source");
    }

    #[test]
    fn detect_language_rs() {
        assert_eq!(detect_language(std::path::Path::new("main.rs")), "rs");
    }

    #[test]
    fn detect_language_py() {
        assert_eq!(detect_language(std::path::Path::new("script.py")), "py");
    }

    #[test]
    fn detect_language_sh() {
        assert_eq!(detect_language(std::path::Path::new("run.sh")), "sh");
    }

    #[test]
    fn detect_language_yaml() {
        assert_eq!(detect_language(std::path::Path::new("config.yaml")), "yaml");
        assert_eq!(detect_language(std::path::Path::new("other.yml")), "yml");
    }

    #[test]
    fn detect_language_toml() {
        assert_eq!(detect_language(std::path::Path::new("Cargo.toml")), "toml");
    }

    #[test]
    fn detect_language_md() {
        assert_eq!(detect_language(std::path::Path::new("README.md")), "md");
    }

    #[test]
    fn detect_language_no_extension_returns_txt() {
        assert_eq!(detect_language(std::path::Path::new("Makefile")), "txt");
    }

    #[test]
    fn effective_strategy_tera_forces_copy() {
        let dir = tempfile::tempdir().unwrap();
        let fm = make_manager(dir.path());
        let source = std::path::Path::new("template.conf.tera");
        let result = fm.effective_strategy(source, None);
        assert_eq!(result, FileStrategy::Copy);
    }

    #[test]
    fn effective_strategy_tera_overrides_per_file() {
        let dir = tempfile::tempdir().unwrap();
        let fm = make_manager(dir.path());
        let source = std::path::Path::new("template.conf.tera");
        let result = fm.effective_strategy(source, Some(FileStrategy::Symlink));
        assert_eq!(result, FileStrategy::Copy);
    }

    #[test]
    fn effective_strategy_returns_per_file_when_set() {
        let dir = tempfile::tempdir().unwrap();
        let fm = make_manager(dir.path());
        let source = std::path::Path::new("plain.txt");
        let result = fm.effective_strategy(source, Some(FileStrategy::Hardlink));
        assert_eq!(result, FileStrategy::Hardlink);
    }

    #[test]
    fn effective_strategy_default_when_no_per_file() {
        let dir = tempfile::tempdir().unwrap();
        let fm = make_manager(dir.path());
        let source = std::path::Path::new("plain.txt");
        let result = fm.effective_strategy(source, None);
        assert_eq!(result, FileStrategy::Symlink);
    }

    #[test]
    fn plan_empty_profile_returns_empty_vec() {
        let dir = tempfile::tempdir().unwrap();
        let resolved = make_resolved(FilesSpec::default());
        let fm = CfgdFileManager::new(dir.path(), &resolved, FileStrategy::default()).unwrap();
        let actions = fm.plan(&resolved.merged).unwrap();
        assert!(actions.is_empty());
    }

    #[test]
    fn plan_private_file_with_explicit_origin_skips_and_carries_origin() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();
        let target = config_dir.join("secret.txt");

        let resolved = make_resolved(FilesSpec {
            managed: vec![ManagedFileSpec {
                patch: None,
                source: "nonexistent.txt".to_string(),
                target: target.clone(),
                strategy: Some(FileStrategy::Copy),
                private: true,
                origin: Some("acme-corp".to_string()),
                encryption: None,
                permissions: None,
            }],
            permissions: HashMap::new(),
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();
        let actions = fm.plan(&resolved.merged).unwrap();

        assert_eq!(actions.len(), 1);
        assert!(
            matches!(&actions[0], FileAction::Skip { origin, reason, .. }
                if origin == "acme-corp" && reason.contains("private"))
        );
    }

    #[test]
    fn plan_source_path_traversal_returns_error() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();
        let target = config_dir.join("target.txt");

        let resolved = make_resolved(FilesSpec {
            managed: vec![spec("../../etc/passwd", target, Some(FileStrategy::Copy))],
            permissions: HashMap::new(),
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();
        let err = fm.plan(&resolved.merged).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("escapes root") || msg.contains(".."),
            "error should describe traversal, got: {msg}"
        );
    }

    #[test]
    #[cfg(unix)]
    fn plan_symlink_existing_wrong_link_produces_update() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();

        let files_dir = config_dir.join("files");
        fs::create_dir_all(&files_dir).unwrap();
        fs::write(files_dir.join("real.txt"), "content").unwrap();

        let target = config_dir.join("output").join("real.txt");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        // Create a symlink pointing somewhere else
        let other = config_dir.join("other.txt");
        fs::write(&other, "other").unwrap();
        std::os::unix::fs::symlink(&other, &target).unwrap();

        let resolved = make_resolved(FilesSpec {
            managed: vec![spec(
                "files/real.txt",
                target.clone(),
                Some(FileStrategy::Symlink),
            )],
            permissions: HashMap::new(),
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();
        let actions = fm.plan(&resolved.merged).unwrap();

        assert_eq!(actions.len(), 1);
        assert!(
            matches!(&actions[0], FileAction::Update { target: t, .. } if *t == target),
            "wrong symlink target should produce Update, got: {:?}",
            actions
        );
    }

    #[test]
    #[cfg(unix)]
    fn plan_symlink_is_current_with_permissions_mismatch_produces_set_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();

        let files_dir = config_dir.join("files");
        fs::create_dir_all(&files_dir).unwrap();
        let src = files_dir.join("key.txt");
        fs::write(&src, "secret").unwrap();

        let target = config_dir.join("output").join("key.txt");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&src, &target).unwrap();
        // Give the symlink target file a permissive mode
        fs::set_permissions(&src, fs::Permissions::from_mode(0o644)).unwrap();

        let mut permissions = HashMap::new();
        permissions.insert(cfgd_core::to_posix_string(&target), "600".to_string());

        let resolved = make_resolved(FilesSpec {
            managed: vec![spec(
                "files/key.txt",
                target.clone(),
                Some(FileStrategy::Symlink),
            )],
            permissions,
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();
        let actions = fm.plan(&resolved.merged).unwrap();

        assert_eq!(actions.len(), 1);
        assert!(
            matches!(&actions[0], FileAction::SetPermissions { target: t, mode: 0o600, .. } if *t == target),
            "correct symlink with wrong permissions should produce SetPermissions, got: {:?}",
            actions
        );
    }

    /// A Symlink entry whose target points somewhere else plans the chmod in the
    /// SAME run that re-links it.
    ///
    /// The mode the old destination happens to carry answers nothing about the
    /// entry, so the chmod is planned from the declaration alone. Reading the
    /// current mode here would enforce a declared `permissions:` one run late
    /// whenever the stale destination already matched it.
    #[test]
    #[cfg(unix)]
    fn plan_symlink_relink_with_declared_permissions_plans_the_chmod_in_the_same_run() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();

        let files_dir = config_dir.join("files");
        fs::create_dir_all(&files_dir).unwrap();
        let src = files_dir.join("key.txt");
        fs::write(&src, "secret").unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o644)).unwrap();

        // The target is a link to some OTHER file whose mode already matches the
        // declaration: the old shape planned no chmod at all here.
        let stale = config_dir.join("stale.txt");
        fs::write(&stale, "stale").unwrap();
        fs::set_permissions(&stale, fs::Permissions::from_mode(0o600)).unwrap();
        let target = config_dir.join("output").join("key.txt");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&stale, &target).unwrap();

        let mut permissions = HashMap::new();
        permissions.insert(cfgd_core::to_posix_string(&target), "600".to_string());

        let resolved = make_resolved(FilesSpec {
            managed: vec![spec(
                "files/key.txt",
                target.clone(),
                Some(FileStrategy::Symlink),
            )],
            permissions,
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();
        let actions = fm.plan(&resolved.merged).unwrap();

        assert_eq!(
            actions.len(),
            2,
            "expected Update + SetPermissions: {actions:?}"
        );
        assert!(
            matches!(&actions[0], FileAction::Update { target: t, .. } if *t == target),
            "first action should re-link the target, got: {actions:?}"
        );
        assert!(
            matches!(
                &actions[1],
                FileAction::SetPermissions { target: t, mode: 0o600, chmod_path: Some(c), .. }
                    if *t == target && *c == src
            ),
            "second action should chmod the source the link will point at, got: {actions:?}"
        );
    }

    #[test]
    #[cfg(unix)]
    fn plan_copy_content_match_with_permissions_mismatch_produces_set_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();

        let files_dir = config_dir.join("files");
        fs::create_dir_all(&files_dir).unwrap();
        fs::write(files_dir.join("cfg.txt"), "same content").unwrap();

        let target = config_dir.join("output").join("cfg.txt");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, "same content").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();

        let mut permissions = HashMap::new();
        permissions.insert(cfgd_core::to_posix_string(&target), "600".to_string());

        let resolved = make_resolved(FilesSpec {
            managed: vec![spec(
                "files/cfg.txt",
                target.clone(),
                Some(FileStrategy::Copy),
            )],
            permissions,
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();
        let actions = fm.plan(&resolved.merged).unwrap();

        assert_eq!(actions.len(), 1);
        assert!(
            matches!(&actions[0], FileAction::SetPermissions { target: t, mode: 0o600, .. } if *t == target),
            "content match with wrong permissions should produce SetPermissions, got: {:?}",
            actions
        );
    }

    /// A `files.permissions` key authored with `\` still names its target.
    ///
    /// The map is hand-written YAML, so a Windows path in it can carry either
    /// separator, while the probe cfgd builds always folds to `/`. Matching on
    /// the probe alone silently dropped the declared mode for a key spelled the
    /// other way.
    #[test]
    #[cfg(unix)]
    fn a_permissions_key_declared_with_a_backslash_matches_its_target() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();

        let files_dir = config_dir.join("files");
        fs::create_dir_all(&files_dir).unwrap();
        fs::write(files_dir.join("cfg.txt"), "same content").unwrap();

        let target = config_dir.join("output").join("cfg.txt");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, "same content").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();

        let declared_key = cfgd_core::to_posix_string(&target).replace("output/", "output\\");
        assert!(
            declared_key.contains('\\'),
            "the key under test must carry a backslash: {declared_key}"
        );
        let mut permissions = HashMap::new();
        permissions.insert(declared_key, "600".to_string());

        let resolved = make_resolved(FilesSpec {
            managed: vec![spec(
                "files/cfg.txt",
                target.clone(),
                Some(FileStrategy::Copy),
            )],
            permissions,
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();
        let actions = fm.plan(&resolved.merged).unwrap();

        assert!(
            matches!(actions.first(), Some(FileAction::SetPermissions { target: t, mode: 0o600, .. }) if *t == target),
            "the declared mode must be found through the folded key, got: {actions:?}"
        );
    }

    #[test]
    #[cfg(unix)]
    fn plan_copy_update_with_permissions_mismatch_produces_two_actions() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();

        let files_dir = config_dir.join("files");
        fs::create_dir_all(&files_dir).unwrap();
        fs::write(files_dir.join("cfg.txt"), "new content").unwrap();

        let target = config_dir.join("output").join("cfg.txt");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, "old content").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();

        let mut permissions = HashMap::new();
        permissions.insert(cfgd_core::to_posix_string(&target), "600".to_string());

        let resolved = make_resolved(FilesSpec {
            managed: vec![spec(
                "files/cfg.txt",
                target.clone(),
                Some(FileStrategy::Copy),
            )],
            permissions,
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();
        let actions = fm.plan(&resolved.merged).unwrap();

        assert_eq!(actions.len(), 2, "expected Update + SetPermissions");
        assert!(
            matches!(&actions[0], FileAction::Update { target: t, .. } if *t == target),
            "first action should be Update, got: {:?}",
            actions[0]
        );
        assert!(
            matches!(&actions[1], FileAction::SetPermissions { target: t, mode: 0o600, .. } if *t == target),
            "second action should be SetPermissions, got: {:?}",
            actions[1]
        );
    }

    #[test]
    fn plan_encryption_always_with_symlink_strategy_errors() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();

        let files_dir = config_dir.join("files");
        fs::create_dir_all(&files_dir).unwrap();
        fs::write(files_dir.join("enc.txt"), "data").unwrap();

        let target = config_dir.join("output").join("enc.txt");

        let resolved = make_resolved(FilesSpec {
            managed: vec![ManagedFileSpec {
                patch: None,
                source: "files/enc.txt".to_string(),
                target,
                strategy: Some(FileStrategy::Symlink),
                private: false,
                origin: None,
                encryption: Some(EncryptionSpec {
                    backend: "sops".to_string(),
                    mode: EncryptionMode::Always,
                }),
                permissions: None,
            }],
            permissions: HashMap::new(),
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();
        let err = fm.plan(&resolved.merged).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("Always") || msg.contains("incompatible"),
            "error should mention encryption incompatibility, got: {msg}"
        );
    }

    #[test]
    #[cfg(unix)]
    fn check_permissions_per_file_field_takes_priority() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();

        let target = config_dir.join("file.txt");
        fs::write(&target, "data").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();

        // Per-file permission on managed spec (not in profile.permissions map)
        let managed = ManagedFileSpec {
            patch: None,
            source: "file.txt".to_string(),
            target: target.clone(),
            strategy: Some(FileStrategy::Copy),
            private: false,
            origin: None,
            encryption: None,
            permissions: Some("700".to_string()),
        };
        let resolved = make_resolved(FilesSpec {
            managed: vec![managed.clone()],
            permissions: HashMap::new(),
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();
        let action = fm
            .check_permissions(
                &target,
                &managed,
                &resolved.merged,
                FileStrategy::Copy,
                None,
            )
            .unwrap();

        assert!(action.is_some());
        assert!(
            matches!(
                action.unwrap(),
                FileAction::SetPermissions { mode: 0o700, .. }
            ),
            "per-file permissions field should produce SetPermissions 700"
        );
    }

    /// A chmod names the same target its deploy does and records the same
    /// tracking row, so it carries the entry's own delivering layer.
    ///
    /// `cfgd source remove <name>` finds what a subscription put on the machine
    /// by `managed_resources.source` alone. A chmod minting `local` writes that
    /// column last for a target whose deploy recorded the source, and for an
    /// entry whose link is already correct it is the row's only writer.
    #[test]
    #[cfg(unix)]
    fn a_chmod_carries_the_layer_that_delivered_the_file_it_names() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();

        let target = config_dir.join("netrc");
        fs::write(&target, "machine example").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();

        let managed = ManagedFileSpec {
            patch: None,
            source: "netrc".to_string(),
            target: target.clone(),
            strategy: Some(FileStrategy::Symlink),
            private: false,
            origin: Some("acme".to_string()),
            encryption: None,
            permissions: Some("600".to_string()),
        };
        let resolved = make_resolved(FilesSpec {
            managed: vec![managed.clone()],
            permissions: HashMap::new(),
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();

        // Both producers: the already-linked branch reads the target's mode,
        // the re-link branch plans from the declaration alone.
        for action in [
            fm.check_permissions(
                &target,
                &managed,
                &resolved.merged,
                FileStrategy::Symlink,
                None,
            )
            .unwrap(),
            fm.planned_permissions(
                &target,
                &managed,
                &resolved.merged,
                FileStrategy::Symlink,
                None,
            )
            .unwrap(),
        ] {
            match action.expect("a declared mode plans a chmod") {
                FileAction::SetPermissions { origin, .. } => assert_eq!(
                    origin, "acme",
                    "the chmod records under the layer that delivered the file"
                ),
                other => panic!("expected SetPermissions, got {other:?}"),
            }
        }
    }

    #[test]
    #[cfg(unix)]
    fn check_permissions_target_nonexistent_emits_set_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();

        // Target does not exist yet
        let target = config_dir.join("newfile.txt");

        let mut permissions = HashMap::new();
        permissions.insert(cfgd_core::to_posix_string(&target), "600".to_string());

        let managed = ManagedFileSpec {
            patch: None,
            source: "newfile.txt".to_string(),
            target: target.clone(),
            strategy: Some(FileStrategy::Copy),
            private: false,
            origin: None,
            encryption: None,
            permissions: None,
        };
        let resolved = make_resolved(FilesSpec {
            managed: vec![managed.clone()],
            permissions,
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();
        let action = fm
            .check_permissions(
                &target,
                &managed,
                &resolved.merged,
                FileStrategy::Copy,
                None,
            )
            .unwrap();

        assert!(
            action.is_some(),
            "nonexistent target should still emit SetPermissions"
        );
        assert!(matches!(
            action.unwrap(),
            FileAction::SetPermissions { mode: 0o600, .. }
        ));
    }

    #[test]
    #[cfg(unix)]
    fn check_permissions_invalid_mode_string_returns_error() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();

        let target = config_dir.join("file.txt");
        fs::write(&target, "data").unwrap();

        let managed = ManagedFileSpec {
            patch: None,
            source: "file.txt".to_string(),
            target: target.clone(),
            strategy: Some(FileStrategy::Copy),
            private: false,
            origin: None,
            encryption: None,
            permissions: Some("not-octal".to_string()),
        };
        let resolved = make_resolved(FilesSpec {
            managed: vec![managed.clone()],
            permissions: HashMap::new(),
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();
        let err = fm
            .check_permissions(
                &target,
                &managed,
                &resolved.merged,
                FileStrategy::Copy,
                None,
            )
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("invalid permission mode"),
            "error should describe invalid mode, got: {msg}"
        );
    }

    #[test]
    fn diff_empty_profile_returns_false() {
        let dir = tempfile::tempdir().unwrap();
        let resolved = make_resolved(FilesSpec::default());
        let fm = CfgdFileManager::new(dir.path(), &resolved, FileStrategy::default()).unwrap();
        let printer = Printer::for_test().0;
        let records = fm.diff(&resolved.merged, &printer).unwrap();
        assert!(records.is_empty());
    }

    #[test]
    fn diff_missing_source_warns_and_continues() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();
        let target = config_dir.join("target.txt");

        let resolved = make_resolved(FilesSpec {
            managed: vec![spec("nonexistent.txt", target, Some(FileStrategy::Copy))],
            permissions: HashMap::new(),
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        let records = fm.diff(&resolved.merged, &printer).unwrap();

        assert!(
            records.iter().all(|r| !r.matches),
            "an unresolvable source is drift, matching what verify reports"
        );
        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            output.contains("Source not found") || output.contains("nonexistent"),
            "output should mention missing source, got: {output}"
        );
    }

    /// Managed-file spec for a `Patch` entry with the given `ensure` YAML.
    fn patch_spec(target: std::path::PathBuf, ensure: &str) -> ManagedFileSpec {
        let mut managed = spec("", target, Some(FileStrategy::Patch));
        managed.patch = Some(cfgd_core::config::PatchSpec {
            format: None,
            ensure: Some(serde_yaml::from_str(ensure).unwrap()),
            script: None,
            blocked_by: None,
        });
        managed
    }

    #[test]
    fn plan_patch_creates_a_missing_target() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();
        let target = config_dir.join("settings.json");

        let resolved = make_resolved(FilesSpec {
            managed: vec![patch_spec(target.clone(), "telemetry: false")],
            permissions: HashMap::new(),
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();
        let actions = fm.plan(&resolved.merged).unwrap();

        assert_eq!(actions.len(), 1, "expected one action, got: {actions:?}");
        match &actions[0] {
            FileAction::Create {
                target: t,
                strategy,
                source,
                source_hash,
                patch,
                ..
            } => {
                assert_eq!(t, &target);
                assert_eq!(*strategy, FileStrategy::Patch);
                assert_eq!(source, &std::path::PathBuf::new(), "Patch has no source");
                assert!(
                    source_hash.is_none(),
                    "apply re-evaluates from live content"
                );
                assert!(patch.is_some(), "the merge spec must reach apply");
            }
            other => panic!("expected Create, got: {other:?}"),
        }
        assert!(!target.exists(), "plan must not write the target");
    }

    #[test]
    fn plan_patch_updates_a_drifted_target_with_a_current_to_merged_diff() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();
        let target = config_dir.join("settings.json");
        fs::write(&target, "{\n  \"keep\": 1\n}\n").unwrap();

        let resolved = make_resolved(FilesSpec {
            managed: vec![patch_spec(target.clone(), "telemetry: false")],
            permissions: HashMap::new(),
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();
        let actions = fm.plan(&resolved.merged).unwrap();

        match &actions[0] {
            FileAction::Update { diff, .. } => {
                assert!(
                    diff.contains("+  \"telemetry\": false"),
                    "diff must show the merged addition, got: {diff}"
                );
                assert!(
                    diff.contains("+  \"keep\": 1,"),
                    "an untouched key must survive into the merged content, got: {diff}"
                );
            }
            other => panic!("expected Update, got: {other:?}"),
        }
    }

    #[test]
    fn plan_patch_emits_no_action_when_the_target_already_satisfies_the_spec() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();
        let target = config_dir.join("settings.json");
        fs::write(&target, "{\n  \"telemetry\": false\n}\n").unwrap();

        let resolved = make_resolved(FilesSpec {
            managed: vec![patch_spec(target, "telemetry: false")],
            permissions: HashMap::new(),
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();
        let actions = fm.plan(&resolved.merged).unwrap();

        assert!(
            actions.is_empty(),
            "a converged Patch target is a no-op, got: {actions:?}"
        );
    }

    #[test]
    fn plan_patch_without_a_patch_block_errors() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();
        let target = config_dir.join("settings.json");

        let resolved = make_resolved(FilesSpec {
            managed: vec![spec("", target, Some(FileStrategy::Patch))],
            permissions: HashMap::new(),
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();
        let err = fm.plan(&resolved.merged).unwrap_err();
        assert!(
            err.to_string().contains("requires a 'patch' block"),
            "expected a missing-patch-block error, got: {err}"
        );
    }

    #[test]
    fn effective_strategy_keeps_patch_for_a_tera_source() {
        let dir = tempfile::tempdir().unwrap();
        let fm = make_manager(dir.path());
        assert_eq!(
            fm.effective_strategy(
                std::path::Path::new("shell/.zshrc.tera"),
                Some(FileStrategy::Patch)
            ),
            FileStrategy::Patch,
            "a declared Patch must never be downgraded to a whole-file Copy"
        );
    }

    #[test]
    fn diff_patch_renders_the_merge_and_reports_drift() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();
        let target = config_dir.join("settings.json");
        fs::write(&target, "{\n  \"keep\": 1\n}\n").unwrap();

        let resolved = make_resolved(FilesSpec {
            managed: vec![patch_spec(target, "telemetry: false")],
            permissions: HashMap::new(),
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        assert!(
            fm.diff(&resolved.merged, &printer)
                .unwrap()
                .iter()
                .any(|r| !r.matches)
        );
        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            output.contains("telemetry"),
            "diff must render the merged content, got: {output}"
        );
    }

    #[test]
    fn diff_patch_renders_nothing_when_converged() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();
        let target = config_dir.join("settings.json");
        fs::write(&target, "{\n  \"telemetry\": false\n}\n").unwrap();

        let resolved = make_resolved(FilesSpec {
            managed: vec![patch_spec(target, "telemetry: false")],
            permissions: HashMap::new(),
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        assert!(
            fm.diff(&resolved.merged, &printer)
                .unwrap()
                .iter()
                .all(|r| r.matches)
        );
        assert!(
            cfgd_core::test_helpers::captured_text(&buf).is_empty(),
            "a converged file prints nothing"
        );
    }

    #[test]
    fn file_drift_results_patch_reports_convergence() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();
        let drifted = config_dir.join("drifted.json");
        let converged = config_dir.join("converged.json");
        let missing = config_dir.join("missing.json");
        fs::write(&drifted, "{\n  \"keep\": 1\n}\n").unwrap();
        fs::write(&converged, "{\n  \"telemetry\": false\n}\n").unwrap();

        let resolved = make_resolved(FilesSpec {
            managed: vec![
                patch_spec(drifted, "telemetry: false"),
                patch_spec(converged, "telemetry: false"),
                patch_spec(missing, "telemetry: false"),
            ],
            permissions: HashMap::new(),
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();
        let results = fm.file_drift_results(&resolved.merged).unwrap();

        assert_eq!(results.len(), 3);
        assert!(!results[0].1.matches);
        assert_eq!(results[0].1.actual, "content differs from patch spec");
        assert!(results[1].1.matches);
        assert!(!results[2].1.matches);
        assert_eq!(results[2].1.actual, "missing");
    }

    #[test]
    fn file_drift_results_reports_an_unevaluable_patch_as_drift_not_an_error() {
        // A read-only scan covers every resource: one target cfgd cannot parse
        // must be reported as drift, not abort the run and hide the rest.
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();
        let broken = config_dir.join("broken.json");
        let converged = config_dir.join("converged.json");
        fs::write(&broken, "{ this is not json").unwrap();
        fs::write(&converged, "{\n  \"telemetry\": false\n}\n").unwrap();

        let resolved = make_resolved(FilesSpec {
            managed: vec![
                patch_spec(broken, "telemetry: false"),
                patch_spec(converged, "telemetry: false"),
            ],
            permissions: HashMap::new(),
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();
        let results = fm
            .file_drift_results(&resolved.merged)
            .expect("one unevaluable file must not fail the whole scan");

        assert_eq!(results.len(), 2, "every file still reports a result");
        assert!(!results[0].1.matches);
        assert!(
            results[0]
                .1
                .actual
                .starts_with("cannot evaluate patch spec:"),
            "the failure is surfaced per-file, got: {}",
            results[0].1.actual
        );
        assert!(
            !results[0].1.actual.contains('\n'),
            "the detail is collapsed to one line, got: {}",
            results[0].1.actual
        );
        assert!(results[1].1.matches, "unrelated results stay visible");
    }

    #[test]
    fn diff_reports_an_unevaluable_patch_without_aborting() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path();
        let broken = config_dir.join("broken.json");
        fs::write(&broken, "{ this is not json").unwrap();

        let resolved = make_resolved(FilesSpec {
            managed: vec![patch_spec(broken, "telemetry: false")],
            permissions: HashMap::new(),
        });
        let fm = CfgdFileManager::new(config_dir, &resolved, FileStrategy::default()).unwrap();
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        let records = fm
            .diff(&resolved.merged, &printer)
            .expect("an unevaluable file must not fail the diff");

        assert!(
            records.iter().any(|r| !r.matches),
            "an unevaluable Patch file counts as drift"
        );
        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            output.contains("cannot evaluate patch spec"),
            "the reason is printed, got: {output}"
        );
    }
}
