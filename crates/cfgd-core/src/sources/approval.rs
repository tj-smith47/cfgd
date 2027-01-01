//! Which source content the user approved, and what a newer commit asks for on
//! top of it.
//!
//! The approved commit is the one `sources.lock` records for the source; a
//! source with no record is approved at the commit its cache holds. Everything
//! here reads manifests out of git objects, so a commit is judged before any
//! checkout moves to it.

use std::borrow::Cow;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use git2::{Blob, ObjectType, Oid, Repository, Tree, TreeEntry};

use super::{MODULES_DIR, PROFILES_DIR, SOURCE_MANIFEST_FILE, parse_manifest_text};
use crate::composition::{
    CompositionInput, NamedItems, PermissionChange, TierItem, detect_permission_changes, growth,
    tier_items,
};
use crate::config::{
    ConfigSourceDocument, ConfigSourcePolicy, ModuleSpec, PROFILE_FILENAME, SourceLockEntry,
};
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
    crate::parse_object_id(&entry.resolved_commit)
        .map(Some)
        .map_err(|e| {
            SourceError::GitError {
                name: name.to_string(),
                message: format!("the commit recorded in sources.lock cannot be read: {e}"),
            }
            .into()
        })
}

/// Record in `sources.lock` each of `loaded` that has no record for its origin,
/// for a run that carries out what those commits deliver. Without a record, a
/// run that finds the cache gone approves whatever upstream holds by then.
pub fn record_first_approvals(config_dir: &Path, loaded: &[SourceLockEntry]) -> Result<()> {
    for entry in loaded {
        if recorded_commit(config_dir, &entry.name, &entry.url)?.is_none() {
            super::update_source_lock_entry(config_dir, entry.clone())?;
        }
    }
    Ok(())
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
    let checkout = Checkout::of(repo, name, commit)?;
    let blob = checkout
        .open(Path::new(SOURCE_MANIFEST_FILE))
        .ok()
        .and_then(|opened| checkout.blob(opened.id))
        .ok_or_else(|| {
            invalid(match checkout.root.find(SOURCE_MANIFEST_FILE.as_bytes()) {
                _ if checkout.too_large() => {
                    format!("{SOURCE_MANIFEST_FILE} is too large to read")
                }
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

/// What reading one commit may cost, in about a nanosecond a unit. Nobody has
/// approved the commit yet, and a few kilobytes of trees that share children can
/// name more paths than a machine can hold.
const BUDGET: usize = 1_000_000_000;
/// The cost of looking one name up in a directory.
const LOOKUP: usize = 500;
/// The cost of keeping one path or item in memory, next to its length.
const ENTRY: usize = 1000;
/// The cost of finding a directory of this machine.
const SYSTEM_CALL: usize = 5000;
/// The cost of a byte taken out of the repository.
const READ: usize = 5;
/// The cost of a byte of a document to parse.
const PARSE: usize = 100;

/// The tree of one commit, opened the way a checkout of it opens.
struct Checkout<'r> {
    repo: &'r Repository,
    root: Rc<Dir<'r>>,
    /// Where the work tree is, links resolved. `None` for a bare repository.
    place: Option<PathBuf>,
    /// What is left of [`BUDGET`]. `None` once something asked for more.
    left: Cell<Option<usize>>,
    /// Every directory read so far.
    dirs: RefCell<HashMap<Oid, Rc<Dir<'r>>>>,
    /// What [`Checkout::split_paths`] found, once asked.
    split_paths: OnceCell<Vec<(String, PathBuf)>>,
}

/// One directory of a commit and where each name is in it. Names are looked up
/// so often that a search through a large directory would not end.
struct Dir<'r> {
    tree: Tree<'r>,
    exact: HashMap<Vec<u8>, usize>,
    /// The first entry for each name in lower case, for a system that ignores case.
    any_case: HashMap<Vec<u8>, usize>,
}

impl<'r> Dir<'r> {
    fn of(tree: Tree<'r>) -> Rc<Self> {
        let mut exact = HashMap::new();
        let mut any_case = HashMap::new();
        for (at, entry) in tree.iter().enumerate() {
            let name = entry.name_bytes();
            exact.insert(name.to_vec(), at);
            any_case.entry(name.to_ascii_lowercase()).or_insert(at);
        }
        Rc::new(Self {
            tree,
            exact,
            any_case,
        })
    }

    fn find(&self, name: &[u8]) -> Option<TreeEntry<'_>> {
        let at = self
            .exact
            .get(name)
            .or_else(|| self.any_case.get(&name.to_ascii_lowercase()))?;
        self.tree.get(*at)
    }
}

/// What a path opens: a file or a directory, and where it stands once every
/// link on the way is resolved.
struct Opened<'r> {
    path: PathBuf,
    mode: i32,
    id: Oid,
    /// What it holds, for a directory.
    dir: Option<Rc<Dir<'r>>>,
}

/// A path of git's as this system reads it.
fn os_path(path: &[u8]) -> PathBuf {
    #[cfg(unix)]
    return PathBuf::from(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(path));
    #[cfg(not(unix))]
    PathBuf::from(String::from_utf8_lossy(path).into_owned())
}

impl<'r> Checkout<'r> {
    fn of(repo: &'r Repository, name: &str, commit: Oid) -> Result<Self> {
        Ok(Self {
            repo,
            root: Dir::of(tree_of(repo, name, commit)?),
            place: repo.workdir().and_then(|dir| dir.canonicalize().ok()),
            left: Cell::new(Some(BUDGET)),
            dirs: RefCell::default(),
            split_paths: OnceCell::new(),
        })
    }

    /// Take `cost` out of the budget. False when it does not hold that much, and
    /// for every cost after that.
    fn spend(&self, cost: usize) -> bool {
        let left = self.left.get().and_then(|left| left.checked_sub(cost));
        self.left.set(left);
        left.is_some()
    }

    /// Whether the budget ran out, so that part of the commit was not read.
    fn too_large(&self) -> bool {
        self.left.get().is_none()
    }

    /// Pay for reading the object `id` at `rate` a byte, by the size its header
    /// gives, so that one too large is never read.
    fn spend_on(&self, id: Oid, rate: usize) -> Option<()> {
        let (size, _) = self.repo.odb().ok()?.read_header(id).ok()?;
        self.spend(size.saturating_mul(rate).saturating_add(LOOKUP))
            .then_some(())
    }

    fn blob(&self, id: Oid) -> Option<Blob<'r>> {
        self.spend_on(id, READ)?;
        self.repo.find_blob(id).ok()
    }

    /// The file `id`, read to be parsed.
    fn document(&self, id: Oid) -> Option<Blob<'r>> {
        self.spend_on(id, PARSE)?;
        self.repo.find_blob(id).ok()
    }

    fn dir(&self, id: Oid) -> Option<Rc<Dir<'r>>> {
        if let Some(dir) = self.dirs.borrow().get(&id) {
            return Some(Rc::clone(dir));
        }
        self.spend_on(id, READ)?;
        let dir = Dir::of(self.repo.find_tree(id).ok()?);
        self.dirs.borrow_mut().insert(id, Rc::clone(&dir));
        Some(dir)
    }

    /// Open `path`, following committed links. `Err` names what was read of the
    /// commit on the way to a path that opens nothing in it (nothing is there, a
    /// link leaves the repository for good, or the links never end), so it stays
    /// the same for as long as the commit leads there the same way.
    fn open(&self, path: &Path) -> std::result::Result<Opened<'r>, String> {
        const MAX_LINKS: usize = 16;
        let mut read = Vec::new();
        let unopened = |read: Vec<String>| Err(read.join(" "));
        let mut dirs: Vec<(PathBuf, Rc<Dir<'r>>)> = Vec::new();
        let mut ahead = Vec::new();
        let mut outside = queue(path, &mut ahead);
        loop {
            if let Some(from) = outside.take() {
                dirs.clear();
                if !self.come_back(from, &mut ahead) {
                    return unopened(read);
                }
            }
            let Some(part) = ahead.pop() else { break };
            if !self.spend(LOOKUP) {
                return unopened(read);
            }
            if part == ".." {
                if dirs.pop().is_none() {
                    outside = self.place.as_deref().and_then(Path::parent).map(Into::into);
                    if outside.is_none() {
                        return unopened(read);
                    }
                }
                continue;
            }
            let (above, dir) = dirs
                .last()
                .map_or((Path::new(""), &self.root), |(path, dir)| (path, dir));
            let dir = Rc::clone(dir);
            // A system that ignores case opens the name spelled any way.
            let Some(entry) = dir.find(part.as_encoded_bytes()) else {
                if skip_missing(&mut ahead) {
                    continue;
                }
                return unopened(read);
            };
            let (mode, id, kind) = (entry.filemode(), entry.id(), entry.kind());
            let path = above.join(os_path(entry.name_bytes()));
            read.push(id.to_string());
            if mode == i32::from(git2::FileMode::Link) {
                let links = read.len();
                let Some(link) = self.blob(id) else {
                    return unopened(read);
                };
                if links > MAX_LINKS {
                    return unopened(read);
                }
                outside = queue(&os_path(link.content()), &mut ahead);
                continue;
            }
            match kind {
                Some(ObjectType::Tree) => {
                    let Some(dir) = self.dir(id) else {
                        return unopened(read);
                    };
                    dirs.push((path, dir));
                }
                Some(ObjectType::Blob) if ahead.is_empty() => {
                    return Ok(Opened {
                        path,
                        mode,
                        id,
                        dir: None,
                    });
                }
                Some(ObjectType::Blob) => {
                    read.pop();
                    return unopened(read);
                }
                _ => return unopened(read),
            }
            read.pop();
        }
        let (path, dir) = dirs
            .pop()
            .unwrap_or_else(|| (PathBuf::new(), Rc::clone(&self.root)));
        Ok(Opened {
            path,
            mode: git2::FileMode::Tree.into(),
            id: dir.tree.id(),
            dir: Some(dir),
        })
    }

    /// Follow `ahead` from `place`, a directory of this machine, up to where it
    /// is inside the work tree again. False when it never is.
    fn come_back(&self, mut place: PathBuf, ahead: &mut Vec<OsString>) -> bool {
        let Some(work_tree) = &self.place else {
            return false;
        };
        while let Some(part) = ahead.pop() {
            if !self.spend(SYSTEM_CALL) {
                return false;
            }
            match place.join(part).canonicalize() {
                Ok(next) => place = next,
                Err(_) if skip_missing(ahead) => continue,
                Err(_) => return false,
            }
            if let Ok(inside) = place.strip_prefix(work_tree) {
                queue(inside, ahead);
                return true;
            }
        }
        false
    }

    /// Note every file a copy of `path` holds, under the name `shown` it has in
    /// that copy, by its mode and content. A file made executable is a new
    /// capability.
    fn note_files(&self, path: &Path, shown: &Path, listing: &mut Listing<'_>) {
        /// Links to directories of links can name more files than can be listed.
        /// Past this many, a directory is listed the first time only.
        const MAX_ITEMS: usize = 10_000;
        /// Each level is a call inside the last, and the stack ends before the
        /// budget does.
        const MAX_DEPTH: usize = 200;
        if listing.open.len() > MAX_DEPTH {
            self.left.set(None);
        }
        let opened = self.open(path);
        if !self.spend(ENTRY + path.as_os_str().len() + shown.as_os_str().len()) {
            return;
        }
        let content = match opened {
            Err(read) => read,
            Ok(Opened {
                mode,
                id,
                dir: None,
                ..
            }) => format!("{mode:o} {id}"),
            Ok(Opened {
                path,
                dir: Some(dir),
                ..
            }) => {
                let open = &mut listing.open;
                if let Some(at) = open.iter().position(|dir| *dir == path) {
                    // A link back up. Where it leads is listed already, so
                    // only how far up it goes is noted.
                    format!("{} up", open.len() - at)
                } else if listing.listed.insert(path.clone()) || listing.items.len() < MAX_ITEMS {
                    open.push(path.clone());
                    for entry in dir.tree.iter() {
                        let name = os_path(entry.name_bytes());
                        self.note_files(&path.join(&name), &shown.join(&name), listing);
                        if self.too_large() {
                            break;
                        }
                    }
                    listing.open.pop();
                    return;
                } else {
                    crate::to_posix_string(&path)
                }
            }
        };
        let shown = crate::to_posix_string(shown);
        listing.items.insert(TierItem::file(shown, content));
    }

    /// Note the files outside its own directory `module` that the scripts of
    /// `spec` name: a script to run, and whatever a script's text names in turn.
    /// Text is read for the paths written in it, so a path a script puts together
    /// from parts is not among them.
    fn note_scripts(&self, module: &Path, spec: &ModuleSpec, listing: &mut Listing<'_>) {
        let hooks = spec.scripts.iter().flat_map(|scripts| scripts.hooks());
        let commands = hooks
            .flat_map(|(_, entries)| entries.iter().map(|entry| entry.run_str()))
            .chain(spec.packages.iter().filter_map(|p| p.script.as_deref()))
            .chain(
                spec.files
                    .iter()
                    .filter_map(|file| file.patch.as_ref()?.script.as_deref()),
            );
        let mut tried = HashSet::new();
        let mut written = Written::default();
        written.look_in(self, module);
        for command in commands {
            for name in crate::reconciler::script_file_candidates(command) {
                written.name(self, name);
            }
            written.read(self, command);
        }
        while let Some(path) = written.ahead.pop() {
            if self.too_large() {
                break;
            }
            if !tried.insert(path.clone()) {
                continue;
            }
            let Ok(opened) = self.open(&path) else {
                continue;
            };
            let outside = !opened.path.starts_with(module);
            if opened.dir.is_some() {
                if outside {
                    self.note_files(&opened.path, &opened.path, listing);
                }
                continue;
            }
            let content = format!("{:o} {}", opened.mode, opened.id);
            if outside {
                let shown = crate::to_posix_string(&opened.path);
                listing.items.insert(TierItem::file(shown, content));
            }
            if !tried.insert(opened.path.clone()) && path != opened.path {
                continue;
            }
            let Some(file) = self.blob(opened.id) else {
                continue;
            };
            let text = String::from_utf8_lossy(file.content());
            // A compiled program is not read for names. A script with one byte of
            // another encoding in it still runs, so it is read.
            if file.is_binary() && matches!(text, Cow::Owned(_)) {
                continue;
            }
            written.look_in(self, opened.path.parent().unwrap_or(Path::new("")));
            written.read(self, &text);
        }
    }

    /// Every path of the commit that holds a name [`paths_in`] splits, beside
    /// what [`unquoted`] leaves of a script that writes it from that name on.
    fn split_paths(&self) -> &[(String, PathBuf)] {
        self.split_paths.get_or_init(|| {
            let mut found = Vec::new();
            let mut ahead = vec![(PathBuf::new(), String::new(), Rc::clone(&self.root))];
            while let Some((dir, above, held)) = ahead.pop() {
                for entry in held.tree.iter() {
                    let name = String::from_utf8_lossy(entry.name_bytes());
                    let path = dir.join(os_path(entry.name_bytes()));
                    let text = if name.contains(|c| splits(c) || PATTERN.contains(&c)) {
                        unquoted(&name)
                    } else if above.is_empty() {
                        String::new()
                    } else {
                        format!("{above}{}", unquoted(&name))
                    };
                    if !self.spend(ENTRY + path.as_os_str().len() + text.len()) {
                        return found;
                    }
                    if !text.is_empty() {
                        found.push((text.clone(), path.clone()));
                    }
                    if entry.kind() == Some(ObjectType::Tree)
                        && let Some(held) = self.dir(entry.id())
                    {
                        ahead.push((path, text, held));
                    }
                }
            }
            found
        })
    }
}

/// What the scripts of one module write, and the paths it leads to. A name is
/// looked for in every directory a script was read from, since a script passes
/// its own directory on to the files it sources.
#[derive(Default)]
struct Written<'r> {
    names: HashSet<String>,
    dirs: Vec<(PathBuf, Option<Rc<Dir<'r>>>)>,
    ahead: Vec<PathBuf>,
}

impl<'r> Written<'r> {
    fn look_in(&mut self, checkout: &Checkout<'r>, dir: &Path) {
        checkout.spend(self.dirs.len());
        if self.dirs.iter().any(|(known, _)| known == dir) {
            return;
        }
        let held = checkout.open(dir).ok().and_then(|opened| opened.dir);
        for name in &self.names {
            if checkout.too_large() {
                return;
            }
            if leads_somewhere(checkout, dir, held.as_deref(), name) {
                self.ahead.push(dir.join(name));
            }
        }
        self.dirs.push((dir.to_path_buf(), held));
    }

    fn name(&mut self, checkout: &Checkout<'r>, name: &str) {
        if self.names.contains(name) || !checkout.spend(ENTRY + name.len()) {
            return;
        }
        self.names.insert(name.to_owned());
        for (dir, held) in &self.dirs {
            if leads_somewhere(checkout, dir, held.as_deref(), name) {
                self.ahead.push(dir.join(name));
            }
        }
    }

    fn read(&mut self, checkout: &Checkout<'r>, text: &str) {
        for name in paths_in(text) {
            self.name(checkout, name);
            if checkout.too_large() {
                return;
            }
        }
        let split = checkout.split_paths();
        // A search goes through several bytes in a nanosecond.
        if !split.is_empty() && checkout.spend(text.len().saturating_mul(split.len()) / 4) {
            let text = unquoted(text);
            let named = split.iter().filter(|(name, _)| text.contains(name));
            for (_, path) in named {
                if !checkout.spend(ENTRY + path.as_os_str().len()) {
                    return;
                }
                self.ahead.push(path.clone());
            }
        }
    }
}

/// Whether `name` in the directory `dir`, which holds `held`, is worth opening.
/// Most words of a script are the name of nothing. One with `..` in it may fold
/// a missing name away.
fn leads_somewhere(
    checkout: &Checkout<'_>,
    dir: &Path,
    held: Option<&Dir<'_>>,
    name: &str,
) -> bool {
    let first = Path::new(name).components().next();
    checkout.spend(LOOKUP + name.len())
        && match first {
            Some(Component::Normal(first)) if !name.contains("..") => {
                held.is_some_and(|held| held.find(first.as_encoded_bytes()).is_some())
            }
            _ => true,
        }
        && checkout.spend(ENTRY + dir.as_os_str().len() + name.len())
}

/// The files a module is made of, as they are noted.
struct Listing<'a> {
    items: &'a mut HashSet<TierItem>,
    /// The directories listed at least once.
    listed: HashSet<PathBuf>,
    /// The directories being listed now, outermost first.
    open: Vec<PathBuf>,
}

/// The characters that make a word a pattern.
const PATTERN: [char; 3] = ['*', '?', '['];

/// Whether a word of a script ends at `c`, unless `c` is quoted.
fn splits(c: char) -> bool {
    c.is_whitespace() || "\"'`$(){};|&<>=,:".contains(c)
}

/// `text` in one case, without the characters that quote a name or join two, so
/// a path reads the same however a script spells it.
fn unquoted(text: &str) -> String {
    text.chars()
        .filter(|c| !"\"'`\\/".contains(*c))
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// What in the text of a script may name a file: each word, and what follows its
/// first separator, since a script spells a path as `$CFGD_MODULE_DIR/../x` or
/// `$(dirname "$0")/../x`. A pattern names the directory it is matched in. A
/// bare `..` is left out: it is relative to wherever the script is by then. A
/// name that holds a character a word ends at is found by
/// [`Checkout::split_paths`].
fn paths_in(text: &str) -> impl Iterator<Item = &str> {
    const SEPARATORS: [char; 2] = ['/', '\\'];
    text.split(splits)
        .filter(|word| !matches!(*word, "." | ".."))
        .map(|word| match word.find(PATTERN) {
            Some(at) => &word[..word[..at].rfind(SEPARATORS).unwrap_or(0)],
            None => word,
        })
        .flat_map(|word| {
            let below = word.split_once(SEPARATORS).map_or("", |(_, below)| below);
            [word, below.trim_start_matches(SEPARATORS)]
        })
        .filter(|name| !name.is_empty())
}

/// Put the names of `path` in front of `ahead`, whose last one is next. `Some`
/// is the root an absolute path starts from.
fn queue(path: &Path, ahead: &mut Vec<OsString>) -> Option<PathBuf> {
    let mut root = PathBuf::new();
    for part in path.components().rev() {
        match part {
            Component::CurDir => {}
            Component::ParentDir | Component::Normal(_) => ahead.push(part.as_os_str().into()),
            Component::RootDir | Component::Prefix(_) => {
                root = Path::new(part.as_os_str()).join(root);
            }
        }
    }
    (!root.as_os_str().is_empty()).then_some(root)
}

/// Windows folds `missing/..` away before it looks. True when `ahead` went on
/// that way.
fn skip_missing(ahead: &mut Vec<OsString>) -> bool {
    let folded = ahead.last().is_some_and(|next| next == "..");
    if folded {
        ahead.pop();
    }
    folded
}

fn named(entry: &TreeEntry<'_>, name: &str) -> bool {
    entry
        .name()
        .is_ok_and(|entry| entry.eq_ignore_ascii_case(name))
}

/// What every profile file `commit` carries declares. Names are matched in any
/// case, so a file only some systems open as a profile is compared on all of them.
fn profiles_at(checkout: &Checkout<'_>) -> NamedItems {
    let mut found = NamedItems::new();
    let mut note = |profile: &str, file: std::result::Result<Oid, String>| {
        let items = match file {
            Err(read) => HashSet::from([TierItem::unreadable(read)]),
            Ok(id) => checkout
                .document(id)
                .and_then(|blob| profile_items(blob.content()))
                .unwrap_or_else(|| HashSet::from([TierItem::unreadable(id.to_string())])),
        };
        if !checkout.too_large() {
            found.entry(profile.to_owned()).or_default().extend(items);
        }
    };
    for dir in checkout
        .root
        .tree
        .iter()
        .filter(|entry| named(entry, PROFILES_DIR))
    {
        let Ok(dir_name) = dir.name() else { continue };
        let dir_path = Path::new(dir_name);
        let profiles = match checkout.open(dir_path).map(|opened| opened.dir) {
            Ok(Some(profiles)) => profiles,
            Ok(None) => continue,
            Err(read) => {
                note(dir_name, Err(read));
                continue;
            }
        };
        for entry in profiles.tree.iter() {
            if checkout.too_large() {
                break;
            }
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
            match checkout.open(&path) {
                Ok(Opened {
                    dir: Some(bundle), ..
                }) => {
                    for file in bundle
                        .tree
                        .iter()
                        .filter(|file| named(file, PROFILE_FILENAME))
                    {
                        let Ok(file_name) = file.name() else { continue };
                        let opened = checkout.open(&path.join(file_name));
                        note(entry_name, opened.map(|opened| opened.id));
                    }
                }
                Ok(file) => {
                    if let Some(profile) = flat {
                        note(profile, Ok(file.id));
                    }
                }
                Err(read) => note(flat.unwrap_or(entry_name), Err(read)),
            }
        }
    }
    found
}

fn profile_items(content: &[u8]) -> Option<HashSet<TierItem>> {
    let text = std::str::from_utf8(content).ok()?;
    let doc = crate::config::parse_profile_text(text, Path::new(PROFILE_FILENAME)).ok()?;
    tier_items(&doc.spec).ok()
}

/// What every module `commit` carries declares, every other file it holds, and
/// the files its scripts name elsewhere in the repository. Names are matched
/// in any case, as [`profiles_at`] matches them.
fn modules_at(checkout: &Checkout<'_>) -> NamedItems {
    let mut found = NamedItems::new();
    for dir in checkout
        .root
        .tree
        .iter()
        .filter(|entry| named(entry, MODULES_DIR))
    {
        let Ok(dir_name) = dir.name() else { continue };
        let dir_path = Path::new(dir_name);
        let modules = match checkout.open(dir_path).map(|opened| opened.dir) {
            Ok(Some(modules)) => modules,
            Ok(None) => continue,
            Err(read) => {
                let unknown = HashSet::from([TierItem::unreadable(read)]);
                found.insert(dir_name.to_owned(), unknown);
                continue;
            }
        };
        for entry in modules.tree.iter() {
            if checkout.too_large() {
                break;
            }
            let Ok(module) = entry.name() else { continue };
            let items = found.entry(module.to_owned()).or_default();
            match checkout.open(&dir_path.join(module)) {
                Ok(opened) => note_module(checkout, opened, items),
                Err(_) if checkout.too_large() => {}
                Err(read) => {
                    items.insert(TierItem::unreadable(read));
                }
            }
        }
    }
    // A directory that holds nothing and a stray file are no module.
    found.retain(|_, items| !items.is_empty());
    found
}

/// Note what the module directory `opened` holds: what its document declares,
/// and each other file by its content.
fn note_module(checkout: &Checkout<'_>, opened: Opened<'_>, items: &mut HashSet<TierItem>) {
    let module = opened.path;
    let Some(dir) = opened.dir else {
        return;
    };
    let mut listing = Listing {
        items,
        listed: HashSet::from([module.clone()]),
        open: vec![module.clone()],
    };
    for entry in dir.tree.iter() {
        let name = os_path(entry.name_bytes());
        let path = module.join(&name);
        let document = named(&entry, MODULE_FILENAME)
            .then(|| checkout.document(checkout.open(&path).ok()?.id))
            .flatten();
        let Some(document) = document else {
            checkout.note_files(&path, &name, &mut listing);
            continue;
        };
        let declared = std::str::from_utf8(document.content())
            .ok()
            .and_then(|text| crate::config::parse_module(text).ok())
            .and_then(|doc| Some((tier_items(&doc.spec).ok()?, doc.spec)));
        match declared {
            Some((declared, spec)) => {
                listing.items.extend(declared);
                // A module that declares nothing is a module all the same.
                listing
                    .items
                    .insert(TierItem::file(MODULE_FILENAME.to_owned(), String::new()));
                checkout.note_scripts(&module, &spec, &mut listing);
            }
            None => {
                listing
                    .items
                    .insert(TierItem::unreadable(document.id().to_string()));
            }
        }
    }
}

/// Asked about a source that takes more than [`BUDGET`] to read.
const TOO_LARGE: &str =
    "The source is too large to check, so not every change in it is listed here";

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
    let old_checkout = Checkout::of(repo, name, approved)?;
    let new_checkout = Checkout::of(repo, name, target)?;
    if old_checkout.root.tree.id() == new_checkout.root.tree.id() {
        return Ok(Vec::new());
    }
    let mut changes = detect_permission_changes(
        &[permission_input(name, old)],
        &[permission_input(name, new)],
    );
    let old = (profiles_at(&old_checkout), modules_at(&old_checkout));
    let new = (profiles_at(&new_checkout), modules_at(&new_checkout));
    let mut grown = Vec::new();
    if old_checkout.too_large() || new_checkout.too_large() {
        grown.push(TOO_LARGE.to_string());
    }
    // Beside half of what was approved, everything would read as new.
    if !old_checkout.too_large() {
        // header-row-ok: the kind of item a question names.
        grown.extend(growth("Profile", &old.0, &new.0));
        grown.extend(growth("Module", &old.1, &new.1));
    }
    changes.extend(grown.into_iter().map(|description| PermissionChange {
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
