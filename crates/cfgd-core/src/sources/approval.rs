//! Which source content the user approved, and what a newer commit asks for on
//! top of it.
//!
//! The approved commit is the one `sources.lock` records for the source; a
//! source with no record is approved at the commit its cache holds. Everything
//! here reads manifests out of git objects, so a commit is judged before any
//! checkout moves to it.

use std::path::Path;

use git2::{Oid, Repository};

use super::{SOURCE_MANIFEST_FILE, parse_manifest_text};
use crate::composition::{CompositionInput, PermissionChange, detect_permission_changes};
use crate::config::{ConfigSourceDocument, ConfigSourcePolicy};
use crate::errors::{Result, SourceError};

/// A fetched commit held back because it asks for more than the approved one.
#[derive(Debug, Clone)]
pub struct PendingApproval {
    /// The commit that was fetched and not checked out.
    pub commit: String,
    /// The tag it was resolved from, for a source pinned to one.
    pub resolved_ref: Option<String>,
    /// What it asks for on top of the approved content.
    pub changes: Vec<PermissionChange>,
}

impl PendingApproval {
    /// The changes as one clause, for a line that names them inline.
    pub fn summary(&self) -> String {
        summarize(&self.changes)
    }
}

fn summarize(changes: &[PermissionChange]) -> String {
    let clauses: Vec<String> = changes
        .iter()
        .map(|c| crate::escape_control_chars(&c.description))
        .collect();
    crate::join_clauses(&clauses)
}

/// The commit `sources.lock` records for `name`, when it was recorded against
/// the origin the config names now. The credentials in a URL do not name the
/// origin, so a rotated token keeps the approval. A lockfile that cannot be read is an error:
/// reading it as "nothing recorded" would let any fetched content through.
pub(crate) fn recorded_commit(config_dir: &Path, name: &str, url: &str) -> Result<Option<Oid>> {
    let lock = super::load_sources_lockfile(config_dir)?;
    let Some(entry) = lock.sources.iter().find(|entry| {
        entry.name == name && crate::display_url(&entry.url) == crate::display_url(url)
    }) else {
        return Ok(None);
    };
    Oid::from_str(&entry.resolved_commit)
        .map(Some)
        .map_err(|e| {
            SourceError::GitError {
                name: name.to_string(),
                message: format!("the commit recorded in sources.lock cannot be read: {e}"),
            }
            .into()
        })
}

/// The manifest `commit` carries.
pub(super) fn manifest_at(
    repo: &Repository,
    name: &str,
    commit: Oid,
) -> Result<ConfigSourceDocument> {
    let invalid = |message: String| SourceError::InvalidManifest {
        name: name.to_string(),
        message,
    };
    let tree = repo
        .find_commit(commit)
        .and_then(|c| c.tree())
        .map_err(|e| invalid(e.message().to_string()))?;
    let mut path = std::path::PathBuf::from(SOURCE_MANIFEST_FILE);
    // A checkout follows a committed symlink, so reading the tree does too. The
    // bound ends a link that points at itself.
    for _ in 0..8 {
        let entry = tree
            .get_path(&path)
            .map_err(|_| invalid(format!("{SOURCE_MANIFEST_FILE} not found")))?;
        let blob = entry
            .to_object(repo)
            .and_then(|o| o.peel_to_blob())
            .map_err(|e| invalid(e.message().to_string()))?;
        let text = std::str::from_utf8(blob.content()).map_err(|e| invalid(e.to_string()))?;
        if entry.filemode() != i32::from(git2::FileMode::Link) {
            return parse_manifest_text(name, text);
        }
        let target = path.parent().unwrap_or(Path::new("")).join(text);
        path = crate::lexically_normalized(&target);
    }
    Err(invalid(format!(
        "{SOURCE_MANIFEST_FILE} is a link that never reaches a file"
    ))
    .into())
}

/// What `target` asks for on top of `approved`. An approved commit whose
/// manifest cannot be read approved nothing, so `target` counts as asking
/// whatever its manifest says.
pub(super) fn added_permissions(
    repo: &Repository,
    name: &str,
    approved: Oid,
    target: Oid,
) -> Result<Vec<PermissionChange>> {
    if approved == target {
        return Ok(Vec::new());
    }
    let new = manifest_at(repo, name, target)?.spec.policy;
    let old = match manifest_at(repo, name, approved) {
        Ok(doc) => doc.spec.policy,
        Err(e) => {
            return Ok(vec![PermissionChange {
                source: name.to_string(),
                description: format!(
                    "The approved content cannot be read, so nothing in the new one is known to be approved: {}",
                    crate::output::collapse_to_subject_line(&e)
                ),
            }]);
        }
    };
    Ok(detect_permission_changes(
        &[permission_input(name, old)],
        &[permission_input(name, new)],
    ))
}

fn permission_input(name: &str, policy: ConfigSourcePolicy) -> CompositionInput {
    CompositionInput {
        source_name: name.to_string(),
        priority: 0,
        constraints: policy.constraints.clone(),
        policy,
        layers: Vec::new(),
        subscription: Default::default(),
        allow_scripts: false,
    }
}

/// Refuse the commit checked out at `source_dir` when it asks for more than the
/// recorded approval. A recorded commit the checkout does not hold cannot be
/// compared offline and refuses nothing: the lockfile is then ahead of the
/// cache, which the next fetch settles.
pub(super) fn refuse_unapproved_head(name: &str, source_dir: &Path, approved: Oid) -> Result<()> {
    let Ok(repo) = Repository::open(source_dir) else {
        return Ok(());
    };
    let Some(head) = repo.head().ok().and_then(|h| h.target()) else {
        return Ok(());
    };
    if head == approved || repo.find_commit(approved).is_err() {
        return Ok(());
    }
    let changes = added_permissions(&repo, name, approved, head)?;
    if changes.is_empty() {
        return Ok(());
    }
    Err(SourceError::UnapprovedPermissions {
        name: name.to_string(),
        commit: head.to_string(),
        changes: summarize(&changes),
    }
    .into())
}

/// Judge the commit a daemon pull is about to move a source's checkout to:
/// `Some` says what it asks for that nobody approved.
pub(crate) fn unapproved_pull(
    config_dir: &Path,
    name: &str,
    repo: &Repository,
    target: Oid,
) -> Result<Option<String>> {
    let head = repo.head().ok().and_then(|h| h.target());
    let origin = repo
        .find_remote("origin")
        .ok()
        .and_then(|r| r.url().ok().map(str::to_owned));
    let recorded = match origin {
        Some(url) => recorded_commit(config_dir, name, &url)?,
        None => None,
    }
    .filter(|oid| repo.find_commit(*oid).is_ok());
    let Some(approved) = recorded.or(head) else {
        return Ok(None);
    };
    let changes = added_permissions(repo, name, approved, target)?;
    Ok((!changes.is_empty()).then(|| summarize(&changes)))
}
