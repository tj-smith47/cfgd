use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::io;
use std::ops::Bound;

use anyhow::Context;
use cfgd_core::output::{Doc, Printer, Role};
use cfgd_core::{PathDisplayExt, TrackedKind};

use super::*;

pub fn cmd_workflow_generate(cli: &Cli, printer: &Printer, force: bool) -> anyhow::Result<()> {
    let config_dir = config_dir(cli);
    let workflow_dir = config_dir.join(".github").join("workflows");
    let workflow_path = workflow_dir.join("cfgd-release.yml");

    // Scan for profiles and modules
    let (profile_names, module_names) = scan_release_names(&config_dir, printer)?;

    let default_branch =
        cfgd_core::detect_default_branch(&config_dir).unwrap_or_else(|| "master".to_string());

    if profile_names.is_empty() && module_names.is_empty() {
        // A broken `modules` or `profiles` link is why nothing was found.
        let links = scan_link_targets(&config_dir, &[], &[])?;
        links.warn_untracked(printer);
        printer.emit(
            Doc::new()
                .status(
                    Role::Warn,
                    "No profiles or modules found — nothing to generate",
                )
                .with_data(serde_json::json!({
                    "path": cfgd_core::to_posix_string(&workflow_path),
                    "profiles": Vec::<String>::new(),
                    "modules": Vec::<String>::new(),
                    "skipped": true,
                    "untrackedLinks": links.untracked_rows(),
                })),
        );
        return Ok(());
    }

    // Check for existing file
    let shown = cfgd_core::fold_home_in_text(&workflow_path.posix().to_string());
    if workflow_path.exists()
        && !force
        && !crate::cli::error::confirm_or_refuse(
            printer,
            &format!("Workflow already exists at {shown} — overwrite?"),
            &shown,
            &format!("Overwriting {shown}"),
            "overwrite it",
        )?
    {
        printer.emit(
            Doc::new()
                .status(Role::Info, "Skipped workflow generation")
                .with_data(serde_json::json!({
                    "path": cfgd_core::to_posix_string(&workflow_path),
                    "skipped": true,
                    "profiles": &profile_names,
                    "modules": &module_names,
                    "untrackedLinks": [],
                })),
        );
        return Ok(());
    }

    let links = scan_link_targets(&config_dir, &module_names, &profile_names)?;
    links.warn_untracked(printer);
    let yaml =
        generate_release_workflow_yaml(&module_names, &profile_names, &links, &default_branch)?;

    std::fs::create_dir_all(&workflow_dir).map_err(|e| {
        crate::cli::cli_error(
            cfgd_core::to_posix_string(&workflow_path),
            "write_failed",
            format!("failed to create workflow directory: {}", e),
            serde_json::json!({ "path": cfgd_core::to_posix_string(&workflow_path) }),
        )
    })?;
    cfgd_core::atomic_write_str(&workflow_path, &yaml).map_err(|e| {
        crate::cli::cli_error(
            cfgd_core::to_posix_string(&workflow_path),
            "write_failed",
            format!("failed to write workflow file: {}", e),
            serde_json::json!({ "path": cfgd_core::to_posix_string(&workflow_path) }),
        )
    })?;

    printer.emit(
        Doc::new()
            .status(
                Role::Ok,
                format!(
                    "Generated release workflow at {}",
                    cfgd_core::fold_home_in_text(&workflow_path.display_posix())
                ),
            )
            // modules-row-ok: a COUNT of what the generated workflow covers, naming no module
            .kv("Modules", module_names.len().to_string())
            .kv("Profiles", profile_names.len().to_string())
            .with_data(serde_json::json!({
                "path": cfgd_core::to_posix_string(&workflow_path),
                "profiles": &profile_names,
                "modules": &module_names,
                "untrackedLinks": links.untracked_rows(),
            })),
    );

    Ok(())
}

/// The profiles and modules a release workflow covers, in that order.
///
/// A `profiles` or `modules` that git records as a link and this checkout holds
/// as a plain file has no names to read; [`scan_link_targets`] reports it.
pub(in crate::cli) fn scan_release_names(
    config_dir: &Path,
    printer: &Printer,
) -> anyhow::Result<(Vec<String>, Vec<String>)> {
    let is_plain_file_link = |dir: &str| {
        config_dir
            .join(dir)
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_file())
            && matches!(
                cfgd_core::tracked_paths(config_dir),
                Ok(Some(tracked)) if tracked
                    .iter()
                    .any(|(path, kind)| path == Path::new(dir) && *kind == TrackedKind::Symlink)
            )
    };
    let profiles = if is_plain_file_link("profiles") {
        Vec::new()
    } else {
        scan_profile_names(&config_dir.join("profiles"), printer)?
    };
    let modules = if is_plain_file_link("modules") {
        Vec::new()
    } else {
        scan_module_names(&cfgd_core::declared_modules_dir(config_dir), printer)?
    };
    Ok((profiles, modules))
}

/// Paths, relative to the repository root, that a module's or profile's
/// symlinks lead to. Git lists a change under a link's target at the target's
/// own path, so the generated workflow has to name that path as well.
#[derive(Default)]
pub(in crate::cli) struct LinkTargets {
    modules: BTreeMap<String, BTreeSet<LinkTarget>>,
    profiles: BTreeMap<String, BTreeSet<LinkTarget>>,
    /// The link, directory or repository whose changes are not seen, and why.
    untracked: BTreeMap<String, Untracked>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Untracked {
    Missing,
    Cycle,
    Denied,
    Unresolved,
    Outside,
    Submodule,
    NotInGit,
    LinkNotAdded,
    LinkIsPlainFile,
    Unspellable,
    UnreadableDir,
    NestedRepository,
    /// Git's own message.
    GitRefused(String),
}

impl Untracked {
    /// The stable token a script compares against. docs/cli-reference.md lists
    /// each one.
    fn token(&self) -> &'static str {
        match self {
            Self::Missing => "target_missing",
            Self::Cycle => "link_cycle",
            Self::Denied => "permission_denied",
            Self::Unresolved => "target_unresolved",
            Self::Outside => "outside_repository",
            Self::Submodule => "inside_submodule",
            Self::NotInGit => "target_not_tracked",
            Self::LinkNotAdded => "link_not_tracked",
            Self::LinkIsPlainFile => "link_is_plain_file",
            Self::Unspellable => "unspellable_target",
            Self::UnreadableDir => "unreadable_directory",
            Self::NestedRepository => "nested_repository",
            Self::GitRefused(_) => "git_refused",
        }
    }

    /// What the row's path is.
    fn kind(&self) -> &'static str {
        match self {
            Self::UnreadableDir | Self::NestedRepository => "directory",
            Self::GitRefused(_) => "repository",
            _ => "link",
        }
    }

    fn message(&self) -> Cow<'static, str> {
        Cow::Borrowed(match self {
            Self::Missing => "the target does not exist",
            Self::Cycle => "the link leads back to itself",
            Self::Denied => "permission to read the target was denied",
            Self::Unresolved => "the target cannot be resolved",
            Self::Outside => "the target is outside this repository",
            Self::Submodule => "the target is inside a git submodule",
            Self::NotInGit => "git does not track the target",
            Self::LinkNotAdded => {
                "git does not track the link yet (run `git add` on it, then \
                 `cfgd workflow generate --force`)"
            }
            Self::LinkIsPlainFile => {
                "git records a link here and this checkout holds a plain file (`core.symlinks` may be off)"
            }
            Self::Unspellable => "a workflow file cannot spell the target's name",
            Self::UnreadableDir => "the directory cannot be read",
            Self::NestedRepository => {
                "the directory is a git repository of its own, which this one does not track"
            }
            Self::GitRefused(said) => {
                return format!(
                    "git refused to read this repository: {}",
                    cfgd_core::output::collapse_to_subject_line(said)
                )
                .into();
            }
        })
    }

    /// Why a link did not resolve.
    fn from_error(e: &io::Error) -> Self {
        // `ErrorKind::FilesystemLoop` is unstable, so the OS code answers.
        #[cfg(unix)]
        const LOOP: i32 = libc::ELOOP;
        // ERROR_CANT_RESOLVE_FILENAME
        #[cfg(windows)]
        const LOOP: i32 = 1921;
        match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => Self::Missing,
            io::ErrorKind::PermissionDenied => Self::Denied,
            _ if e.raw_os_error() == Some(LOOP) => Self::Cycle,
            _ => Self::Unresolved,
        }
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct LinkTarget {
    /// Empty for the repository root.
    path: String,
    is_dir: bool,
}

impl LinkTargets {
    #[cfg(test)]
    pub(in crate::cli) fn for_test(modules: &[(&str, &str, bool)]) -> Self {
        let mut links = Self::default();
        for (module, path, is_dir) in modules {
            links
                .modules
                .entry(module.to_string())
                .or_default()
                .insert(LinkTarget {
                    path: path.to_string(),
                    is_dir: *is_dir,
                });
        }
        links
    }

    /// The target paths recorded for one module or profile.
    #[cfg(test)]
    pub(in crate::cli) fn targets_of(&self, name: &str) -> Vec<&str> {
        let linker = self.modules.get(name).or_else(|| self.profiles.get(name));
        linker
            .into_iter()
            .flatten()
            .map(|target| target.path.as_str())
            .collect()
    }

    #[cfg(test)]
    pub(in crate::cli) fn untracked_reasons(&self) -> Vec<(&str, &str)> {
        self.untracked
            .iter()
            .map(|(path, reason)| (path.as_str(), reason.token()))
            .collect()
    }

    pub(in crate::cli) fn untracked_rows(&self) -> Vec<serde_json::Value> {
        self.untracked
            .iter()
            .map(|(path, reason)| {
                serde_json::json!({
                    "path": path,
                    "kind": reason.kind(),
                    "reason": reason.token(),
                    "message": reason.message(),
                })
            })
            .collect()
    }

    pub(in crate::cli) fn warn_untracked(&self, printer: &Printer) {
        for (path, reason) in &self.untracked {
            let path = cfgd_core::output::collapse_to_subject_line(path);
            let changed = match reason {
                Untracked::GitRefused(_) => "the targets of links".to_string(),
                Untracked::UnreadableDir | Untracked::NestedRepository => {
                    format!("link targets under '{path}'")
                }
                _ => format!("the target of link '{path}'"),
            };
            printer.status_simple(
                Role::Warn,
                cfgd_core::fold_home_in_text(&format!(
                    "Changes to {changed} will not tag a release: {}",
                    reason.message()
                )),
            );
        }
    }
}

/// Follow every symlink that `modules` and `profiles` are reached through or
/// contain, and record where each one leads.
pub(in crate::cli) fn scan_link_targets(
    config_dir: &Path,
    modules: &[String],
    profiles: &[String],
) -> anyhow::Result<LinkTargets> {
    let mut links = LinkTargets::default();
    let root = &match canonical(config_dir) {
        Ok(root) => root,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(links),
        Err(e) => {
            return Err(e).with_context(|| format!("cannot resolve {}", config_dir.posix()));
        }
    };
    let tree = &TrackedTree::read(root);
    if let TrackedTree::Refused(said) = tree {
        links
            .untracked
            .insert(".".to_string(), Untracked::GitRefused(said.clone()));
    }
    for m in modules {
        let own = format!("modules/{m}");
        let mut scan = LinkScan::new(root, tree, own.clone(), &mut links.untracked);
        scan.enter(&root.join(own));
        links.modules.insert(m.clone(), scan.into_targets());
    }
    for p in profiles {
        let own = format!("profiles/{p}");
        let mut scan = LinkScan::new(root, tree, own.clone(), &mut links.untracked);
        for form in [own.clone(), format!("{own}.yaml"), format!("{own}.yml")] {
            let path = root.join(form);
            if path.exists() {
                scan.enter(&path);
            }
        }
        links.profiles.insert(p.clone(), scan.into_targets());
    }
    // A link that does not resolve is no module or profile, so no scan above
    // reached it.
    for dir in ["modules", "profiles"] {
        let mut scan = LinkScan::new(root, tree, String::new(), &mut links.untracked);
        let dir = root.join(dir);
        if scan.is_broken_link(&dir) {
            scan.enter(&dir);
            continue;
        }
        let Ok(dir) = canonical(&dir) else {
            continue;
        };
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => {
                scan.untrack(&dir, Untracked::UnreadableDir);
                continue;
            }
        };
        for path in entries.flatten().map(|entry| entry.path()) {
            if scan.is_broken_link(&path) {
                scan.enter(&path);
            }
        }
    }
    Ok(links)
}

/// `path` resolved through its links, without the Windows `\\?\` prefix.
fn canonical(path: &Path) -> io::Result<PathBuf> {
    let real = path.canonicalize()?;
    Ok(cfgd_core::strip_verbatim_path(&real).into_owned())
}

/// What git tracks below the config directory, with paths relative to it. A
/// change to anything else is never part of a push.
enum TrackedTree {
    Git {
        files: BTreeSet<PathBuf>,
        links: BTreeSet<PathBuf>,
        submodules: BTreeSet<PathBuf>,
        /// Neither tracked nor ignored.
        untracked: BTreeSet<PathBuf>,
    },
    /// No repository yet, or no git to ask: the directories themselves are read.
    Disk,
    /// Git would not read the repository and said why. Reading the directories
    /// would follow links in ignored ones.
    Refused(String),
}

impl TrackedTree {
    fn read(root: &Path) -> Self {
        let tracked = match cfgd_core::tracked_paths(root) {
            Ok(Some(tracked)) => tracked,
            Ok(None) => return Self::Disk,
            Err(e) => return Self::Refused(e.to_string()),
        };
        let untracked = match cfgd_core::untracked_paths(root) {
            Ok(untracked) => untracked,
            Err(e) => return Self::Refused(e.to_string()),
        };
        let mut files = BTreeSet::new();
        let mut links = BTreeSet::new();
        let mut submodules = BTreeSet::new();
        for (path, kind) in tracked {
            match kind {
                TrackedKind::Symlink => {
                    links.insert(path.clone());
                }
                TrackedKind::Submodule => {
                    submodules.insert(path.clone());
                }
                TrackedKind::File => {}
            }
            files.insert(path);
        }
        Self::Git {
            files,
            links,
            submodules,
            untracked: untracked.into_iter().collect(),
        }
    }

    /// Whether git tracks `path` or something below it.
    fn tracks(&self, path: &Path) -> bool {
        match self {
            Self::Git { files, .. } => below(files, path).next().is_some(),
            Self::Disk | Self::Refused(_) => true,
        }
    }

    /// Whether git ignores `path`, so that no push can ever carry it.
    fn ignores(&self, path: &Path) -> bool {
        match self {
            Self::Git { untracked, .. } => {
                !self.tracks(path)
                    && !untracked.contains(path)
                    && self.nested_repository_above(path).is_none()
            }
            Self::Disk | Self::Refused(_) => false,
        }
    }

    /// The repository of its own that `path` sits in, which git lists as one
    /// untracked entry. It lists the files of every other untracked directory.
    fn nested_repository_above<'p>(&self, path: &'p Path) -> Option<&'p Path> {
        match self {
            Self::Git { untracked, .. } => path
                .ancestors()
                .skip(1)
                .find(|parent| untracked.contains(*parent)),
            Self::Disk | Self::Refused(_) => None,
        }
    }

    fn records_link(&self, path: &Path) -> bool {
        matches!(self, Self::Git { links, .. } if links.contains(path))
    }

    fn in_submodule(&self, path: &Path) -> bool {
        match self {
            Self::Git { submodules, .. } => path
                .ancestors()
                .skip(1)
                .any(|parent| submodules.contains(parent)),
            Self::Disk | Self::Refused(_) => false,
        }
    }
}

/// The members of `paths` at or below `dir`. Paths order by component, so they
/// are adjacent and `dir` sorts before all of them.
fn below<'a>(paths: &'a BTreeSet<PathBuf>, dir: &'a Path) -> impl Iterator<Item = &'a PathBuf> {
    paths
        .range::<Path, _>((Bound::Included(dir), Bound::Unbounded))
        .take_while(move |path| path.starts_with(dir))
}

struct LinkScan<'a> {
    root: &'a Path,
    tree: &'a TrackedTree,
    /// The module's or profile's own path, whose changes are matched already.
    own: String,
    targets: BTreeSet<LinkTarget>,
    /// Directories whose whole subtree is scanned or being scanned.
    visited: HashSet<PathBuf>,
    untracked: &'a mut BTreeMap<String, Untracked>,
}

impl<'a> LinkScan<'a> {
    fn new(
        root: &'a Path,
        tree: &'a TrackedTree,
        own: String,
        untracked: &'a mut BTreeMap<String, Untracked>,
    ) -> Self {
        Self {
            root,
            tree,
            own,
            targets: BTreeSet::new(),
            visited: HashSet::new(),
            untracked,
        }
    }

    /// The recorded targets, less each one below a recorded directory, whose
    /// pattern already matches it.
    fn into_targets(self) -> BTreeSet<LinkTarget> {
        let dirs: HashSet<PathBuf> = self
            .targets
            .iter()
            .filter(|target| target.is_dir)
            .map(|target| PathBuf::from(&target.path))
            .collect();
        let mut targets = self.targets;
        targets.retain(|target| {
            !Path::new(&target.path)
                .ancestors()
                .skip(1)
                .any(|parent| dirs.contains(parent))
        });
        targets
    }

    /// Whether git records `path` as a link and the checkout holds a regular
    /// file with the target's path in it.
    fn is_plain_file_link(&self, path: &Path) -> bool {
        path.strip_prefix(self.root)
            .is_ok_and(|p| self.tree.records_link(p))
            && path.symlink_metadata().is_ok_and(|meta| meta.is_file())
    }

    /// Whether `path` is a link that leads nowhere and that git does not ignore.
    fn is_broken_link(&self, path: &Path) -> bool {
        self.is_plain_file_link(path)
            || (path.is_symlink()
                && !path.exists()
                && path
                    .strip_prefix(self.root)
                    .is_ok_and(|p| !self.tree.ignores(p)))
    }

    /// Record what `path` leads to when a link is involved, then scan it.
    fn enter(&mut self, path: &Path) {
        if let Ok(relative) = path.strip_prefix(self.root) {
            self.report_nested_repository(relative);
        }
        if self.is_plain_file_link(path) {
            return self.untrack(path, Untracked::LinkIsPlainFile);
        }
        let real = match canonical(path) {
            Ok(real) => real,
            Err(e) => return self.untrack(path, Untracked::from_error(&e)),
        };
        if !real.starts_with(self.root) {
            return self.untrack(path, Untracked::Outside);
        }
        if real != path {
            // A change to a link on the way moves the target too.
            let mut leads_to = links_on_the_way(path);
            leads_to.retain(|link| link != path && link.starts_with(self.root));
            leads_to.push(real.clone());
            for step in &leads_to {
                self.record(path, step);
            }
        }
        if real.is_dir() && !real.ancestors().any(|dir| self.visited.contains(dir)) {
            self.visited.insert(real.clone());
            self.scan_dir(&real);
        }
    }

    /// Report the repository of its own that `relative` sits in, if any.
    fn report_nested_repository(&mut self, relative: &Path) {
        if let Some(repository) = self.tree.nested_repository_above(relative) {
            self.untrack(&self.root.join(repository), Untracked::NestedRepository);
        }
    }

    /// Record `step`, one of the paths `link` leads through or to.
    fn record(&mut self, link: &Path, step: &Path) {
        let Ok(relative) = step.strip_prefix(self.root) else {
            return;
        };
        if self.tree.in_submodule(relative) {
            return self.untrack(link, Untracked::Submodule);
        }
        if !self.tree.tracks(relative) {
            return self.untrack(link, Untracked::NotInGit);
        }
        let Some(name) = workflow_literal(relative) else {
            return self.untrack(link, Untracked::Unspellable);
        };
        if !Path::new(&name).starts_with(&self.own) {
            self.targets.insert(LinkTarget {
                path: name,
                is_dir: !step.is_symlink() && step.is_dir(),
            });
        }
    }

    /// Enter every link below `dir`, and report each one git would add but does
    /// not track.
    fn scan_dir(&mut self, dir: &Path) {
        let (links, untracked) = match self.tree {
            TrackedTree::Git {
                links, untracked, ..
            } => (links, untracked),
            TrackedTree::Disk => return self.scan_disk(dir),
            TrackedTree::Refused(_) => return,
        };
        let Ok(relative) = dir.strip_prefix(self.root) else {
            return;
        };
        for link in below(links, relative) {
            let link = self.root.join(link);
            let on_disk = match link.symlink_metadata() {
                Ok(meta) => meta.is_symlink() || meta.is_file(),
                // An unreadable parent hides a link that a push still carries.
                Err(e) => e.kind() == io::ErrorKind::PermissionDenied,
            };
            if on_disk {
                self.enter(&link);
            }
        }
        self.report_nested_repository(relative);
        for path in below(untracked, relative) {
            let path = self.root.join(path);
            if path.is_symlink() {
                self.untrack(&path, Untracked::LinkNotAdded);
            } else if path.is_dir() {
                // Git lists the files of every other untracked directory.
                self.untrack(&path, Untracked::NestedRepository);
            }
        }
    }

    fn scan_disk(&mut self, dir: &Path) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return self.untrack(dir, Untracked::UnreadableDir);
        };
        for entry in entries {
            let entry = entry.and_then(|e| Ok((e.path(), e.file_type()?)));
            let Ok((path, file_type)) = entry else {
                self.untrack(dir, Untracked::UnreadableDir);
                continue;
            };
            if file_type.is_symlink() {
                self.enter(&path);
            } else if file_type.is_dir() && !path.ends_with(".git") {
                self.scan_disk(&path);
            }
        }
    }

    fn untrack(&mut self, link: &Path, reason: Untracked) {
        let link = link.strip_prefix(self.root).unwrap_or(link);
        self.untracked
            .insert(cfgd_core::to_posix_string(link), reason);
    }
}

/// Every symlink crossed while resolving `path`, which must resolve.
fn links_on_the_way(path: &Path) -> Vec<PathBuf> {
    let split =
        |p: &Path| -> Vec<OsString> { p.components().map(|c| c.as_os_str().to_owned()).collect() };
    let mut links = Vec::new();
    let mut pending = VecDeque::from(split(path));
    let mut at = PathBuf::new();
    while let Some(component) = pending.pop_front() {
        if component == ".." {
            at.pop();
            continue;
        }
        at.push(component);
        if let Ok(target) = std::fs::read_link(&at) {
            // An absolute Windows target can spell a directory in another
            // letter case or by its 8.3 name.
            links.push(match (at.parent(), at.file_name()) {
                (Some(parent), Some(name)) if cfg!(windows) => {
                    canonical(parent).map_or_else(|_| at.clone(), |real| real.join(name))
                }
                _ => at.clone(),
            });
            at.pop();
            for component in split(&cfgd_core::strip_verbatim_path(&target))
                .into_iter()
                .rev()
            {
                pending.push_front(component);
            }
        }
    }
    links
}

/// `path` with `/` separators, or `None` when its name would break the
/// generated file: a line break, a byte that is not UTF-8, or the `${{` GitHub
/// expands inside a script.
fn workflow_literal(path: &Path) -> Option<String> {
    let parts: Option<Vec<&str>> = path.iter().map(|part| part.to_str()).collect();
    let joined = parts?.join("/");
    (!joined.contains(char::is_control) && !joined.contains("${{")).then_some(joined)
}

/// `path` as a literal inside a single-quoted entry of `on.push.paths`, where
/// GitHub reads `*?+[]!` as glob syntax.
fn escape_path_filter(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        match c {
            '*' | '?' | '+' | '[' | ']' | '!' | '\\' => out.extend(['\\', c]),
            '\'' => out.push_str("''"),
            _ => out.push(c),
        }
    }
    out
}

/// The further alternatives a leg's grep needs to match its links' targets.
fn target_alternatives(targets: Option<&BTreeSet<LinkTarget>>) -> String {
    targets
        .into_iter()
        .flatten()
        .map(|target| {
            if target.path.is_empty() {
                return "\\|^".to_string();
            }
            let literal = escape_bre_literal(&target.path).replace('\'', "'\\''");
            format!("\\|^{literal}\\(/\\|$\\)")
        })
        .collect()
}

/// Fold a resource name into a shell/expression-safe job-output key:
/// `-` and `.` become `_` so the key stays referenceable inside
/// `${{ steps.changes.outputs.<key> }}` (a literal `.` would parse as a
/// property accessor in the expression).
fn output_key(name: &str) -> String {
    name.replace(['-', '.'], "_")
}

/// Escape basic-regex metacharacters so `name` interpolates into the generated
/// `grep` patterns as a literal. It receives module and profile names, where
/// `.` is the only special character validation permits, and the paths of link
/// targets, which can hold any of them.
/// `(`/`)` stay bare: in BRE a BACKSLASHED paren is a group.
///
/// The composed patterns target GNU BRE specifically (`\|` alternation and
/// an anchoring `$` inside a group are GNU extensions, not POSIX): the
/// generated workflow pins `runs-on: ubuntu-latest`, so GNU grep is
/// guaranteed. The lines are not portable to BSD/macOS grep as-is.
fn escape_bre_literal(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if matches!(c, '.' | '[' | ']' | '*' | '^' | '$' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

pub(super) fn generate_release_workflow_yaml(
    modules: &[String],
    profiles: &[String],
    links: &LinkTargets,
    default_branch: &str,
) -> anyhow::Result<String> {
    // Distinct names can fold to the same output key (`web.app` / `web-app` /
    // `web_app` → `web_app`), which would emit duplicate YAML mapping keys
    // GitHub rejects at load. Fail here naming the sources — silently
    // suffixing would change which paths wire to which tag job. GitHub reads
    // output names case-insensitively, so `Web` and `web` collide too.
    let mut folded: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for m in modules {
        folded
            .entry(format!("module_{}", output_key(m).to_ascii_lowercase()))
            .or_default()
            .push(format!("module '{m}'"));
    }
    for p in profiles {
        folded
            .entry(format!("profile_{}", output_key(p).to_ascii_lowercase()))
            .or_default()
            .push(format!("profile '{p}'"));
    }
    let collisions: Vec<String> = folded
        .into_iter()
        .filter(|(_, sources)| sources.len() > 1)
        .map(|(key, sources)| format!("{} from {}", key, sources.join(", ")))
        .collect();
    if !collisions.is_empty() {
        return Err(crate::cli::cli_error(
            "workflow",
            "validation_failed",
            format!(
                "cannot generate workflow: resource names fold to the same job-output key ({}); rename one name in each colliding set so they stay distinct after '-'/'.' fold to '_' and letter case is ignored",
                collisions.join("; ")
            ),
            serde_json::json!({ "collisions": collisions }),
        ));
    }

    let mut yaml = String::new();
    let has_targets = !modules.is_empty() || !profiles.is_empty();

    // Header
    yaml.push_str(&format!(
        "# Auto-generated by cfgd — manages release tagging for modules and profiles.\n\
         # Regenerate with: cfgd workflow generate --force\n\
         name: cfgd Release\n\
         \n\
         on:\n\
         \x20 push:\n\
         \x20   branches: [{}]\n",
        default_branch,
    ));

    if has_targets {
        yaml.push_str("    paths:\n");
        // A link target can be another module's or profile's own path.
        let mut listed = HashSet::new();
        let mut list = |entry: String| {
            if listed.insert(entry.clone()) {
                let _ = writeln!(yaml, "      - '{entry}'");
            }
        };
        // The bare directory path is what git lists when that directory is a
        // symlink, and `<name>/**` does not match it.
        for m in modules {
            list(format!("modules/{m}"));
            list(format!("modules/{m}/**"));
        }
        for p in profiles {
            // Flat form (legacy) plus the canonical bundle form emitted by
            // `cfgd profile migrate` — `profiles/<name>/**` covers the bundle
            // manifest AND its files/ payload. Both are kept for the dual-read
            // support window so edits to either layout still trigger a release.
            list(format!("profiles/{p}.yaml"));
            list(format!("profiles/{p}.yml"));
            list(format!("profiles/{p}"));
            list(format!("profiles/{p}/**"));
        }
        let targets: BTreeSet<&LinkTarget> = links
            .modules
            .values()
            .chain(links.profiles.values())
            .flatten()
            .collect();
        for target in targets {
            let path = escape_path_filter(&target.path);
            if path.is_empty() {
                list("**".to_string());
                continue;
            }
            if target.is_dir {
                list(path.clone());
                list(format!("{path}/**"));
            } else {
                list(path);
            }
        }
    } else {
        yaml.push_str(
            "    # paths: (auto-populated when modules/profiles are created)\n\
             \x20   #   - 'modules/<name>'\n\
             \x20   #   - 'modules/<name>/**'\n\
             \x20   #   - 'profiles/<name>.yaml'\n\
             \x20   #   - 'profiles/<name>'\n\
             \x20   #   - 'profiles/<name>/**'\n",
        );
    }

    yaml.push_str(
        "\n\
         permissions:\n\
         \x20 contents: write\n\
         \n\
         jobs:\n",
    );

    if !has_targets {
        yaml.push_str(
            "  # Jobs are auto-generated when modules or profiles are created.\n\
             \x20 # Run `cfgd workflow generate --force` to regenerate manually.\n\
             \x20 placeholder:\n\
             \x20   runs-on: ubuntu-latest\n\
             \x20   steps:\n\
             \x20     - run: echo \"No modules or profiles to tag yet.\"\n",
        );
        return Ok(yaml);
    }

    // Detect changes job
    yaml.push_str(
        "\x20 detect-changes:\n\
         \x20   runs-on: ubuntu-latest\n\
         \x20   outputs:\n",
    );
    for m in modules {
        let safe = output_key(m);
        yaml.push_str(&format!(
            "      module_{}: ${{{{ steps.changes.outputs.module_{} }}}}\n",
            safe, safe
        ));
    }
    for p in profiles {
        let safe = output_key(p);
        yaml.push_str(&format!(
            "      profile_{}: ${{{{ steps.changes.outputs.profile_{} }}}}\n",
            safe, safe
        ));
    }

    // A push delivers every commit after `github.event.before`. That commit is
    // unknown when the push created the branch (GitHub sends all zeros) or a
    // force push removed it, and `git cat-file -e` fails for both; nothing is
    // then known to be unchanged, so every path at HEAD counts. The list is
    // NUL-separated because git quotes an unusual path (non-ASCII, `"`, `\`, a
    // newline) in its line-based output, and a quoted path misses the
    // `^`-anchored patterns below. It goes through a file because a shell
    // variable cannot hold a NUL. `--no-renames` lists both paths of a moved
    // file, so the module that lost it counts as changed;
    // `--ignore-submodules=none` lists a submodule whose `.gitmodules` entry
    // says `ignore = all`.
    yaml.push_str(
        "\x20   steps:\n\
         \x20     - uses: actions/checkout@v4\n\
         \x20       with:\n\
         \x20         fetch-depth: 0\n\
         \x20     - id: changes\n\
         \x20       env:\n\
         \x20         BEFORE: ${{ github.event.before }}\n\
         \x20       run: |\n\
         \x20         CHANGED=\"$RUNNER_TEMP/cfgd-changed-paths\"\n\
         \x20         if git cat-file -e \"$BEFORE^{commit}\" 2>/dev/null; then\n\
         \x20           git diff --no-renames --ignore-submodules=none --name-only -z \"$BEFORE\" HEAD > \"$CHANGED\"\n\
         \x20         else\n\
         \x20           git ls-tree -r --name-only -z HEAD > \"$CHANGED\"\n\
         \x20         fi\n",
    );

    for m in modules {
        let safe = output_key(m);
        yaml.push_str(&format!(
            "          if grep -qz '^modules/{}\\(/\\|$\\){}' \"$CHANGED\"; then\n\
             \x20           echo \"module_{}=true\" >> \"$GITHUB_OUTPUT\"\n\
             \x20         else\n\
             \x20           echo \"module_{}=false\" >> \"$GITHUB_OUTPUT\"\n\
             \x20         fi\n",
            escape_bre_literal(m),
            target_alternatives(links.modules.get(m)),
            safe,
            safe
        ));
    }
    for p in profiles {
        let safe = output_key(p);
        // BRE alternation covering BOTH manifest forms while rejecting
        // sibling prefixes: the flat file must be exactly
        // `profiles/<name>.yaml|yml` (anchored, so `profiles/<name>.app.yaml`
        // does not match) and the bundle form requires the `/` separator, or
        // the end of the path for a symlinked bundle (so
        // `profiles/<name>-other/...` does not match).
        yaml.push_str(&format!(
            "          if grep -qz '^profiles/{}\\(\\.\\(yaml\\|yml\\)$\\|/\\|$\\){}' \"$CHANGED\"; then\n\
             \x20           echo \"profile_{}=true\" >> \"$GITHUB_OUTPUT\"\n\
             \x20         else\n\
             \x20           echo \"profile_{}=false\" >> \"$GITHUB_OUTPUT\"\n\
             \x20         fi\n",
            escape_bre_literal(p),
            target_alternatives(links.profiles.get(p)),
            safe,
            safe
        ));
    }

    // Tag modules job
    //
    // `fail-fast: false` in both tag jobs: a leg fails whenever its tag already
    // exists, and by default GitHub then cancels the legs still running. The
    // next push would not flag those modules again.
    if !modules.is_empty() {
        // Pin the cfgd the job installs to the version that generated the file.
        // An older cfgd has no `metadata.version` in its `module show` payload
        // and returns an empty jsonpath match, which would surface as "declares
        // no metadata.version" against an author who did declare one.
        yaml.push_str(&format!(
            "\n\
             \x20 tag-modules:\n\
             \x20   runs-on: ubuntu-latest\n\
             \x20   needs: detect-changes\n\
             \x20   env:\n\
             \x20     CFGD_VERSION: v{}\n\
             \x20   strategy:\n\
             \x20     fail-fast: false\n\
             \x20     matrix:\n\
             \x20       include:\n",
            env!("CARGO_PKG_VERSION")
        ));
        for m in modules {
            let safe = output_key(m);
            yaml.push_str(&format!(
                "          - name: {}\n\
                 \x20           changed: ${{{{ needs.detect-changes.outputs.module_{} }}}}\n",
                m, safe
            ));
        }
        yaml.push_str(
            "\x20   steps:\n\
             \x20     - uses: actions/checkout@v4\n\
             \x20       if: matrix.changed == 'true'\n\
             \x20       with:\n\
             \x20         fetch-depth: 0\n\
             \x20     - name: Install cfgd\n\
             \x20       if: matrix.changed == 'true'\n\
             \x20       run: |\n\
             \x20         set -o pipefail\n\
             \x20         mkdir -p \"$RUNNER_TEMP/bin\"\n\
             \x20         curl -fsSL \"https://github.com/tj-smith47/cfgd/releases/download/$CFGD_VERSION/install.sh\" \\\n\
             \x20           | CFGD_INSTALL_DIR=\"$RUNNER_TEMP/bin\" sh\n\
             \x20         echo \"$RUNNER_TEMP/bin\" >> \"$GITHUB_PATH\"\n\
             \x20     - name: Read module version\n\
             \x20       if: matrix.changed == 'true'\n\
             \x20       id: version\n\
             \x20       env:\n\
             \x20         MODULE: ${{ matrix.name }}\n\
             \x20       run: |\n\
             \x20         VERSION=$(cfgd module show \"$MODULE\" \\\n\
             \x20           --config-dir \"$GITHUB_WORKSPACE\" \\\n\
             \x20           -o jsonpath='{.metadata.version}')\n\
             \x20         if [ -z \"$VERSION\" ]; then\n\
             \x20           echo \"::error::module '$MODULE' declares no metadata.version — add 'version: <semver>' under metadata in modules/$MODULE/module.yaml\"\n\
             \x20           exit 1\n\
             \x20         fi\n\
             \x20         echo \"version=$VERSION\" >> \"$GITHUB_OUTPUT\"\n\
             \x20     - name: Tag module release\n\
             \x20       if: matrix.changed == 'true'\n\
             \x20       env:\n\
             \x20         MODULE: ${{ matrix.name }}\n\
             \x20         VERSION: ${{ steps.version.outputs.version }}\n\
             \x20       run: |\n\
             \x20         TAG=\"$MODULE/v$VERSION\"\n\
             \x20         if git ls-remote --exit-code --tags origin \"refs/tags/$TAG\" >/dev/null 2>&1; then\n\
             \x20           echo \"::error::tag '$TAG' already exists — bump metadata.version in modules/$MODULE/module.yaml; published tags are never rewritten\"\n\
             \x20           exit 1\n\
             \x20         fi\n\
             \x20         git tag \"$TAG\"\n\
             \x20         git push origin \"$TAG\"\n",
        );
    }

    // Tag profiles job
    if !profiles.is_empty() {
        yaml.push_str(
            "\n\
             \x20 tag-profiles:\n\
             \x20   runs-on: ubuntu-latest\n\
             \x20   needs: detect-changes\n\
             \x20   strategy:\n\
             \x20     fail-fast: false\n\
             \x20     matrix:\n\
             \x20       include:\n",
        );
        for p in profiles {
            let safe = output_key(p);
            yaml.push_str(&format!(
                "          - name: {}\n\
                 \x20           changed: ${{{{ needs.detect-changes.outputs.profile_{} }}}}\n",
                p, safe
            ));
        }
        // Second granularity (cfgd's own `BACKUP_TIMESTAMP_FORMAT` shape), not
        // date: a day-stamped tag makes the second legitimate profile change of
        // the day unshippable, since a profile has no version field to bump.
        yaml.push_str(
            "\x20   steps:\n\
             \x20     - uses: actions/checkout@v4\n\
             \x20       if: matrix.changed == 'true'\n\
             \x20       with:\n\
             \x20         fetch-depth: 0\n\
             \x20     - name: Tag profile release\n\
             \x20       if: matrix.changed == 'true'\n\
             \x20       env:\n\
             \x20         PROFILE: ${{ matrix.name }}\n\
             \x20       run: |\n\
             \x20         STAMP=$(date -u +%Y%m%dT%H%M%SZ)\n\
             \x20         TAG=\"profile/$PROFILE/$STAMP\"\n\
             \x20         if git ls-remote --exit-code --tags origin \"refs/tags/$TAG\" >/dev/null 2>&1; then\n\
             \x20           echo \"::error::tag '$TAG' already exists — published tags are never rewritten; re-run the job to stamp a new release\"\n\
             \x20           exit 1\n\
             \x20         fi\n\
             \x20         git tag \"$TAG\"\n\
             \x20         git push origin \"$TAG\"\n",
        );
    }

    Ok(yaml)
}

pub(super) fn maybe_update_workflow(
    cli: &Cli,
    printer: &cfgd_core::output::Printer,
) -> anyhow::Result<()> {
    let config_dir = config_dir(cli);
    init::regenerate_workflow(&config_dir, printer)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_that_does_not_resolve_says_why() {
        for (kind, reason) in [
            (io::ErrorKind::NotFound, "target_missing"),
            (io::ErrorKind::NotADirectory, "target_missing"),
            (io::ErrorKind::PermissionDenied, "permission_denied"),
            (io::ErrorKind::InvalidFilename, "target_unresolved"),
        ] {
            let e = io::Error::from(kind);
            assert_eq!(Untracked::from_error(&e).token(), reason, "{kind:?}");
        }
    }

    #[test]
    fn the_docs_list_every_reason_token() {
        use Untracked::*;
        let all = [
            Missing,
            Cycle,
            Denied,
            Unresolved,
            Outside,
            Submodule,
            NotInGit,
            LinkNotAdded,
            LinkIsPlainFile,
            Unspellable,
            UnreadableDir,
            NestedRepository,
            GitRefused(String::new()),
        ];
        // A member added to the enum stops this compiling until `all` holds it.
        for reason in &all {
            match reason {
                Missing | Cycle | Denied | Unresolved | Outside | Submodule | NotInGit
                | LinkNotAdded | LinkIsPlainFile | Unspellable | UnreadableDir
                | NestedRepository | GitRefused(_) => {}
            }
        }
        let docs = include_str!("../../../../docs/cli-reference.md");
        let listed: BTreeSet<&str> = docs
            .split("| `untrackedLinks[].reason` |")
            .nth(1)
            .unwrap()
            .split("\n\n")
            .next()
            .unwrap()
            .lines()
            .filter_map(|row| row.strip_prefix("| `")?.split('`').next())
            .collect();
        let tokens: BTreeSet<&str> = all.iter().map(Untracked::token).collect();
        assert_eq!(tokens.len(), all.len());
        assert_eq!(listed, tokens);
    }

    // A directory that is gone stands in for one without read permission,
    // which root can read anyway.
    #[test]
    fn a_directory_that_cannot_be_read_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let root = canonical(dir.path()).unwrap();
        let mut untracked = BTreeMap::new();
        LinkScan::new(&root, &TrackedTree::Disk, String::new(), &mut untracked)
            .scan_dir(&root.join("modules/a/locked"));
        let links = LinkTargets {
            untracked,
            ..Default::default()
        };
        assert_eq!(
            links.untracked_reasons(),
            [("modules/a/locked", "unreadable_directory")]
        );
        assert_eq!(
            links.untracked_rows(),
            [serde_json::json!({
                "path": "modules/a/locked",
                "kind": "directory",
                "reason": "unreadable_directory",
                "message": "the directory cannot be read",
            })]
        );
        let (printer, cap) = Printer::for_test_doc();
        links.warn_untracked(&printer);
        drop(printer);
        assert!(
            cap.human().contains(
                "Changes to link targets under 'modules/a/locked' will not tag a release: \
                 the directory cannot be read"
            ),
            "{}",
            cap.human()
        );
    }

    // Windows spells the resolved root and an absolute link's target
    // differently, so a comparison of the two forms drops the middle link.
    #[test]
    fn each_absolute_link_on_the_way_to_a_target_is_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("shared/one")).unwrap();
        std::fs::create_dir_all(root.join("modules")).unwrap();
        for (target, link) in [
            ("shared/one", "shared/current"),
            ("shared/current", "shared/latest"),
            ("shared/latest", "modules/a"),
        ] {
            cfgd_core::create_symlink(&root.join(target), &root.join(link)).unwrap();
        }
        let links = scan_link_targets(root, &["a".into()], &[]).unwrap();
        assert_eq!(
            links.targets_of("a"),
            ["shared/current", "shared/latest", "shared/one"]
        );
        assert!(links.untracked_reasons().is_empty());
    }
}
