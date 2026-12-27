//! Which source content the user approved, and what a newer commit asks for on
//! top of it.
//!
//! The approved commit is the one `sources.lock` records for the source; a
//! source with no record is approved at the commit its cache holds. Everything
//! here reads manifests out of git objects, so a commit is judged before any
//! checkout moves to it.

use std::collections::HashSet;
use std::path::{Component, Path};

use git2::{Object, Oid, Repository, Tree, TreeEntry};

use super::{MODULES_DIR, PROFILES_DIR, SOURCE_MANIFEST_FILE, parse_manifest_text};
use crate::composition::{
    CompositionInput, NamedItems, PermissionChange, TierItem, detect_permission_changes, growth,
    tier_items,
};
use crate::config::{ConfigSourceDocument, ConfigSourcePolicy, PROFILE_FILENAME};
use crate::errors::{Result, SourceError};

const MODULE_FILENAME: &str = "module.yaml";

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
    let tree = tree_of(repo, name, commit)?;
    let blob = follow(repo, &tree, Path::new(SOURCE_MANIFEST_FILE))
        .and_then(|found| found.into_blob().ok())
        .ok_or_else(|| {
            invalid(match tree.get_name(SOURCE_MANIFEST_FILE) {
                Some(_) => format!("{SOURCE_MANIFEST_FILE} is a link that never reaches a file"),
                None => format!("{SOURCE_MANIFEST_FILE} not found"),
            })
        })?;
    let text = std::str::from_utf8(blob.content()).map_err(|e| invalid(e.to_string()))?;
    parse_manifest_text(name, text)
}

fn tree_of<'r>(repo: &'r Repository, name: &str, commit: Oid) -> Result<Tree<'r>> {
    repo.find_commit(commit)
        .and_then(|c| c.tree())
        .map_err(|e| {
            SourceError::InvalidManifest {
                name: name.to_string(),
                message: e.message().to_string(),
            }
            .into()
        })
}

/// What a checkout of `root` opens at `path`: a file or a directory, reached
/// through any committed links on the way. `None` when nothing is there, when a
/// link leaves the repository, and when the links never end.
fn follow<'r>(repo: &'r Repository, root: &Tree<'r>, path: &Path) -> Option<Object<'r>> {
    const MAX_LINKS: usize = 16;
    let parts = |path: &Path| -> Option<Vec<String>> {
        path.components()
            .rev()
            .filter(|part| *part != Component::CurDir)
            .map(|part| match part {
                Component::Normal(name) => name.to_str().map(str::to_owned),
                Component::ParentDir => Some("..".to_owned()),
                _ => None,
            })
            .collect()
    };
    let mut ahead = parts(path)?;
    let mut trees = vec![root.clone()];
    let mut links = 0;
    while let Some(part) = ahead.pop() {
        if part == ".." {
            trees.pop();
            trees.last()?;
            continue;
        }
        let dir = trees.last()?;
        // A system that ignores case opens the name spelled any way.
        let named_entry = dir
            .get_name(&part)
            .or_else(|| dir.iter().find(|entry| named(entry, &part)));
        let Some(entry) = named_entry.map(|entry| entry.to_owned()) else {
            // Windows folds `missing/..` away before it looks.
            if ahead.last().is_some_and(|next| next == "..") {
                ahead.pop();
                continue;
            }
            return None;
        };
        let mode = entry.filemode();
        let object = entry.to_object(repo).ok()?;
        if mode == i32::from(git2::FileMode::Link) {
            links += 1;
            if links > MAX_LINKS {
                return None;
            }
            let blob = object.into_blob().ok()?;
            ahead.extend(parts(Path::new(std::str::from_utf8(blob.content()).ok()?))?);
            continue;
        }
        match object.into_tree() {
            Ok(tree) => trees.push(tree),
            Err(file) => return ahead.is_empty().then_some(file),
        }
    }
    trees.pop().map(Tree::into_object)
}

fn named(entry: &TreeEntry<'_>, name: &str) -> bool {
    entry
        .name()
        .is_ok_and(|entry| entry.eq_ignore_ascii_case(name))
}

/// What every profile file `commit` carries declares. Names are matched in any
/// case, so a file only some systems open as a profile is compared on all of them.
fn profiles_at(repo: &Repository, name: &str, commit: Oid) -> Result<NamedItems> {
    let root = tree_of(repo, name, commit)?;
    let mut found = NamedItems::new();
    let mut note = |profile: &str, entry: &TreeEntry<'_>, file: Option<Object<'_>>| {
        // What stands behind a link that cannot be followed is unknown, so any
        // change to the repository may have changed it.
        let id = if file.is_some() {
            entry.id()
        } else {
            root.id()
        };
        let items = file
            .and_then(|file| file.into_blob().ok())
            .and_then(|blob| profile_items(blob.content()))
            .unwrap_or_else(|| HashSet::from([TierItem::unreadable(id.to_string())]));
        found.entry(profile.to_owned()).or_default().extend(items);
    };
    for dir in root.iter().filter(|entry| named(entry, PROFILES_DIR)) {
        let Ok(dir_name) = dir.name() else { continue };
        let dir_path = Path::new(dir_name);
        let Some(opened) = follow(repo, &root, dir_path) else {
            note(dir_name, &dir, None);
            continue;
        };
        let Ok(profiles) = opened.into_tree() else {
            continue;
        };
        for entry in profiles.iter() {
            let Ok(entry_name) = entry.name() else {
                continue;
            };
            let path = dir_path.join(entry_name);
            let flat = path
                .extension()
                .is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml")
                })
                .then(|| path.file_stem().and_then(|stem| stem.to_str()))
                .flatten();
            let opened = follow(repo, &root, &path);
            match opened.as_ref().map(|object| object.as_tree()) {
                Some(Some(bundle)) => {
                    for file in bundle.iter().filter(|file| named(file, PROFILE_FILENAME)) {
                        let Ok(file_name) = file.name() else { continue };
                        note(
                            entry_name,
                            &file,
                            follow(repo, &root, &path.join(file_name)),
                        );
                    }
                }
                Some(None) => {
                    if let Some(profile) = flat {
                        note(profile, &entry, opened);
                    }
                }
                None => note(flat.unwrap_or(entry_name), &entry, None),
            }
        }
    }
    Ok(found)
}

fn profile_items(content: &[u8]) -> Option<HashSet<TierItem>> {
    let text = std::str::from_utf8(content).ok()?;
    let doc = crate::config::parse_profile_text(text, Path::new(PROFILE_FILENAME)).ok()?;
    tier_items(&doc.spec).ok()
}

/// What every module `commit` carries declares and every other file it holds.
/// Names are matched in any case, as [`profiles_at`] matches them.
fn modules_at(repo: &Repository, name: &str, commit: Oid) -> Result<NamedItems> {
    let root = tree_of(repo, name, commit)?;
    let mut found = NamedItems::new();
    for dir in root.iter().filter(|entry| named(entry, MODULES_DIR)) {
        let Ok(dir_name) = dir.name() else { continue };
        let dir_path = Path::new(dir_name);
        // Nothing says what a link leading out of the repository holds.
        let unknown = || HashSet::from([TierItem::unreadable(root.id().to_string())]);
        let Some(opened) = follow(repo, &root, dir_path) else {
            found.insert(dir_name.to_owned(), unknown());
            continue;
        };
        let Ok(modules) = opened.into_tree() else {
            continue;
        };
        for entry in modules.iter() {
            let Ok(module) = entry.name() else { continue };
            let path = dir_path.join(module);
            let items = found.entry(module.to_owned()).or_default();
            match follow(repo, &root, &path).map(Object::into_tree) {
                Some(Ok(tree)) => note_module_files(repo, &root, &path, "", &tree, items),
                Some(Err(_)) => {}
                None => items.extend(unknown()),
            }
        }
    }
    // A directory that holds nothing and a stray file are no module.
    found.retain(|_, items| !items.is_empty());
    Ok(found)
}

/// Note what the module directory `module` holds in `dir`, its subdirectory
/// `below`: what its document declares, and each other file by its content.
fn note_module_files(
    repo: &Repository,
    root: &Tree<'_>,
    module: &Path,
    below: &str,
    dir: &Tree<'_>,
    items: &mut HashSet<TierItem>,
) {
    for entry in dir.iter() {
        let entry_name = String::from_utf8_lossy(entry.name_bytes());
        let path = format!("{below}{entry_name}");
        let opened = follow(repo, root, &module.join(&path));
        let linked = entry.filemode() == i32::from(git2::FileMode::Link);
        match opened.map(Object::into_tree) {
            Some(Ok(tree)) if linked => {
                // A link below leads anywhere in the repository, and may lead
                // back here, so any change may have changed what stands behind it.
                let id = match holds_a_link(repo, &tree) {
                    true => root.id(),
                    false => tree.id(),
                };
                items.insert(TierItem::file(path, id.to_string()));
            }
            Some(Ok(tree)) => {
                note_module_files(repo, root, module, &format!("{path}/"), &tree, items);
            }
            Some(Err(file)) if below.is_empty() && named(&entry, MODULE_FILENAME) => {
                let id = file.id().to_string();
                let declared = file
                    .into_blob()
                    .ok()
                    .and_then(|b| module_items(b.content()));
                items.extend(declared.unwrap_or_else(|| HashSet::from([TierItem::unreadable(id)])));
            }
            // The mode is part of it: a file made executable is a new capability.
            Some(Err(file)) => {
                let id = format!("{:o} {}", entry.filemode(), file.id());
                items.insert(TierItem::file(path, id));
            }
            None => {
                items.insert(TierItem::file(path, root.id().to_string()));
            }
        }
    }
}

fn holds_a_link(repo: &Repository, tree: &Tree<'_>) -> bool {
    tree.iter().any(|entry| {
        entry.filemode() == i32::from(git2::FileMode::Link)
            || entry
                .to_object(repo)
                .ok()
                .and_then(|object| object.into_tree().ok())
                .is_some_and(|below| holds_a_link(repo, &below))
    })
}

fn module_items(content: &[u8]) -> Option<HashSet<TierItem>> {
    let doc = crate::config::parse_module(std::str::from_utf8(content).ok()?).ok()?;
    let mut items = tier_items(&doc.spec).ok()?;
    // A module that declares nothing is a module all the same.
    items.insert(TierItem::file(MODULE_FILENAME.to_owned(), String::new()));
    Some(items)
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
    let mut changes = detect_permission_changes(
        &[permission_input(name, old)],
        &[permission_input(name, new)],
    );
    let profiles = growth(
        "Profile",
        &profiles_at(repo, name, approved)?,
        &profiles_at(repo, name, target)?,
    );
    let modules = growth(
        "Module",
        &modules_at(repo, name, approved)?,
        &modules_at(repo, name, target)?,
    );
    let grown = profiles.into_iter().chain(modules);
    changes.extend(grown.map(|description| PermissionChange {
        source: name.to_string(),
        description,
    }));
    Ok(changes)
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
