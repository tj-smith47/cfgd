//! Module lockfile — tracking remote modules with integrity hashes,
//! and module-spec diffing for sync output.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use crate::PathDisplayExt;
use crate::config::{ModuleLockEntry, ModuleLockfile};
use crate::errors::{ConfigError, ModuleError, Result};
use crate::output::Role;

use super::git::{GitSource, fetch_git_source, git_checkout_dir, parse_git_source, resolve_subdir};
use super::loader::{declared_module_dirs, load_declared_module, load_module_as, load_modules};
use super::{LoadedModule, SourceModuleRoot};

/// Load the module lockfile from `<config_dir>/modules.lock`.
/// Returns an empty lockfile if the file does not exist.
pub fn load_lockfile(config_dir: &Path) -> Result<ModuleLockfile> {
    let lockfile_path = config_dir.join("modules.lock");
    crate::record_config_input(&lockfile_path);
    if !lockfile_path.exists() {
        return Ok(ModuleLockfile::default());
    }
    let contents = std::fs::read_to_string(&lockfile_path).map_err(|e| ConfigError::Invalid {
        message: format!("cannot read lockfile {}: {e}", lockfile_path.posix()),
    })?;
    let lockfile = serde_yaml::from_str(&contents).map_err(|e| ConfigError::Invalid {
        message: format!("cannot parse lockfile {}: {e}", lockfile_path.posix()),
    })?;
    Ok(lockfile)
}

/// Save the module lockfile to `<config_dir>/modules.lock`.
/// Uses `atomic_write_str` (temp file + rename) to prevent corruption.
pub fn save_lockfile(config_dir: &Path, lockfile: &ModuleLockfile) -> Result<()> {
    let lockfile_path = config_dir.join("modules.lock");
    let contents = serde_yaml::to_string(lockfile).map_err(ConfigError::from)?;
    crate::atomic_write_str(&lockfile_path, &contents).map_err(|e| ConfigError::Invalid {
        message: format!("cannot write lockfile {}: {e}", lockfile_path.posix()),
    })?;
    Ok(())
}

/// Compute SHA-256 integrity hash of a module directory's contents.
/// Hashes file paths (relative to module dir) and their contents, sorted for determinism.
///
/// The digest is taken over `<rel-path>\0<contents>\0` per file in sorted order,
/// streamed into the hasher a chunk at a time. The byte sequence is exactly the
/// one a buffered concatenation produced, because an existing `modules.lock`
/// entry has to keep verifying — what changed is that a module's whole tree is
/// no longer resident (twice) to answer a 32-byte question.
pub fn hash_module_contents(module_dir: &Path) -> Result<String> {
    let mut entries: Vec<(String, std::path::PathBuf)> = Vec::new();
    collect_files_for_hash(module_dir, module_dir, &mut entries)?;
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = crate::Sha256Stream::new();
    for (rel_path, path) in &entries {
        hasher.update(rel_path.as_bytes());
        hasher.update(&[0]);
        hasher.absorb_file(path)?;
        hasher.update(&[0]);
    }

    Ok(hasher.finish_digest())
}

pub(super) fn collect_files_for_hash(
    base: &Path,
    current: &Path,
    entries: &mut Vec<(String, std::path::PathBuf)>,
) -> Result<()> {
    if !current.is_dir() {
        return Ok(());
    }
    let dir_entries = std::fs::read_dir(current)?;

    for entry in dir_entries {
        let entry = entry?;
        let path = entry.path();
        // Skip git metadata. `.git` is the repo internals; `.gitattributes`
        // controls checkout (e.g. line-ending normalization) and is tooling
        // metadata, not deployable module content — hashing it would make the
        // integrity digest depend on the author's checkout config rather than
        // the module's bytes.
        if path
            .file_name()
            .is_some_and(|n| n == ".git" || n == ".gitattributes")
        {
            continue;
        }
        // Skip symlinks — only hash real files to avoid infinite recursion
        // and to avoid hashing files outside the module tree
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_files_for_hash(base, &path, entries)?;
        } else {
            // The relative-path key feeds the integrity digest, so it must be
            // byte-identical across operating systems. Fold `\` → `/` via the
            // central helper; a native `to_string_lossy()` would key a nested
            // file as `templates\foo.conf` on Windows vs `templates/foo.conf`
            // on Linux, diverging the digest for identical module bytes.
            let rel = crate::to_posix_string(path.strip_prefix(base).unwrap_or(&path));
            entries.push((rel, path));
        }
    }
    Ok(())
}

/// Verify the integrity of a locked remote module against its lockfile entry.
pub fn verify_lockfile_integrity(lock_entry: &ModuleLockEntry, cache_base: &Path) -> Result<()> {
    let local_path = locked_module_dir(lock_entry, cache_base)?;

    if !local_path.exists() {
        return Err(ModuleError::GitFetchFailed {
            module: lock_entry.name.clone(),
            url: lock_entry.url.clone(),
            message: format!(
                "cached module directory does not exist — run `cfgd module upgrade {}`",
                lock_entry.name
            ),
        }
        .into());
    }

    let actual_integrity = hash_module_contents(&local_path)?;
    if actual_integrity != lock_entry.integrity {
        return Err(ModuleError::IntegrityMismatch {
            name: lock_entry.name.clone(),
            expected: lock_entry.integrity.clone(),
            actual: actual_integrity,
        }
        .into());
    }

    Ok(())
}

/// Load remote modules from the lockfile, fetching if needed, and merge
/// them into the given modules map.
///
/// A locked entry is resolved by the COMMIT the lock records, not by the tag it
/// was locked from. Both name the same tree — `commit` is what `pinnedRef`
/// resolved to at lock time, and re-pinning either is what `cfgd module upgrade`
/// is for — but only the commit is an immutable object id, which is what lets
/// [`fetch_git_source`] answer it out of the cache with no network at all. Every
/// run used to pay one full fetch cycle per locked entry to re-learn where a
/// pinned tag pointed, which by the lockfile's own contract cannot have moved.
///
/// A cache that cannot answer the pin is still materialized from the remote: the
/// lockfile is a determinism guarantee, not an offline one (see `docs/modules.md`
/// — a machine that has never fetched a locked module has nothing to resolve
/// from, and cloning a recorded commit is deterministic). What is gone is the
/// per-run fetch of an entry the cache already holds.
pub fn load_locked_modules(
    config_dir: &Path,
    cache_base: &Path,
    modules: &mut HashMap<String, LoadedModule>,
    printer: &crate::output::Printer,
) -> Result<()> {
    let lockfile = load_lockfile(config_dir)?;

    for entry in &lockfile.modules {
        // Skip if a local module with the same name already exists (local wins)
        if modules.contains_key(&entry.name) {
            continue;
        }
        let module = load_locked_module(entry, cache_base, printer)?;
        modules.insert(entry.name.clone(), module);
    }

    Ok(())
}

/// Fetch, verify and load the one module `entry` locks.
fn load_locked_module(
    entry: &ModuleLockEntry,
    cache_base: &Path,
    printer: &crate::output::Printer,
) -> Result<LoadedModule> {
    // The entry name becomes both a cache directory component and the map key
    // rows are attributed by, and the body's own `metadata.name` need not equal
    // it.
    super::validate_module_name(&entry.name)?;

    let git_src = parse_git_source(&entry.url)?;

    let pinned_src = GitSource {
        repo_url: git_src.repo_url,
        tag: Some(locked_ref(entry)),
        git_ref: None,
        subdir: entry.subdir.clone(),
    };

    // Fetch to cache (no-op if already present at correct ref)
    let local_path = fetch_git_source(&pinned_src, cache_base, &entry.name, printer)?;

    verify_lockfile_integrity(entry, cache_base)?;

    load_module_as(&entry.name, &local_path)
}

/// The directory [`load_locked_modules`] loads a locked entry from: the tree of
/// its locked commit, then its subdir.
pub fn locked_module_dir(entry: &ModuleLockEntry, cache_base: &Path) -> Result<PathBuf> {
    let git_src = parse_git_source(&entry.url)?;
    resolve_subdir(
        git_checkout_dir(cache_base, &git_src.repo_url, Some(&locked_ref(entry)))?,
        &entry.subdir,
        &entry.name,
        &entry.url,
    )
}

/// The ref a locked entry is checked out at: its recorded commit when the lock
/// carries a full object id, and otherwise the tag it was locked from.
///
/// Every lockfile cfgd writes carries a full id. The tag fallback is for one a
/// human edited or truncated: a short or empty `commit` there degrades to the
/// tag, so the load does not fail on an unresolvable ref.
fn locked_ref(entry: &ModuleLockEntry) -> String {
    let commit = entry.commit.trim();
    if super::git::is_full_object_id(commit) {
        return commit.to_string();
    }
    entry.pinned_ref.clone()
}

/// Load module bodies delivered by subscribed ConfigSources into `modules`.
///
/// Precedence: a name already present (consumer-local or locked) is never
/// overwritten, and among `source_roots` the higher `priority` wins. Each root's
/// `offered` list is the publisher-declared allow-list (the source manifest's
/// `provides.modules`): a body present on disk but absent from `offered` is NOT
/// loaded. Loaded modules are tagged with `origin = Some(source_name)`.
pub fn load_source_modules(
    source_roots: &[SourceModuleRoot],
    modules: &mut HashMap<String, LoadedModule>,
) -> Result<()> {
    for root in by_precedence(source_roots) {
        for name in &root.offered {
            if modules.contains_key(name) {
                continue;
            }
            if let Some(module) = load_offered_module(root, name)? {
                modules.insert(name.clone(), module);
            }
        }
    }
    Ok(())
}

/// Source roots in the order a shared module name is looked for: higher
/// priority first, equal priorities by source name so the winner does not
/// depend on slice order.
fn by_precedence(source_roots: &[SourceModuleRoot]) -> Vec<&SourceModuleRoot> {
    let mut roots: Vec<&SourceModuleRoot> = source_roots.iter().collect();
    roots.sort_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| a.source_name.cmp(&b.source_name))
    });
    roots
}

/// Load the body `root` delivers for a `name` it offers, or `None` when the
/// source declares the module and ships no body for it.
fn load_offered_module(root: &SourceModuleRoot, name: &str) -> Result<Option<LoadedModule>> {
    // A source names the modules it offers in its own manifest, and the name is
    // joined onto the checkout to find the body as well as becoming the map
    // key.
    super::validate_module_name(name)?;
    let module_dir = root.modules_dir.join(name);
    let module_yaml = module_dir.join("module.yaml");
    // Recorded BEFORE the existence test, and so recorded even when the answer
    // is "nothing there": an offered module whose body arrives on a later sync
    // is a change to the desired state, and the only thing that can report it
    // is an absent-input entry for the file that was missing. The source
    // checkout's own directory stamp cannot: the body is two levels below it.
    crate::record_config_input(&module_yaml);
    if !module_yaml.exists() {
        return Ok(None);
    }
    // Body integrity rides the source's HEAD commit-signature verification
    // (`sources::verify_commit_signature`), which covers the whole source repo
    // including delivered module bodies: there is no separate per-module
    // signature to check here.
    let mut module = load_module_as(name, &module_dir)?;
    module.origin = Some(root.source_name.clone());
    // `resolve_modules` runs the noScripts check over the modules the resolved
    // order references. Checking every offered module would fail a run over a
    // script this machine never executes.
    Ok(Some(module))
}

/// The modules a config declares, loadable one at a time.
///
/// Opening reads the `modules/` listing and the lockfile and no module file, so
/// an invalid module fails only the caller that loads it. Names resolve in the
/// order [`load_all_modules`] merges them: local, then locked, then
/// source-delivered. An invalid module still holds its name: loading it is an
/// error, never the next origin's body of the same name.
pub struct DeclaredModules<'a> {
    local: BTreeMap<String, PathBuf>,
    locked: Vec<ModuleLockEntry>,
    offered: Vec<&'a SourceModuleRoot>,
    cache_base: Option<&'a Path>,
}

impl<'a> DeclaredModules<'a> {
    /// `cache_base` is `None` where the module cache has no location; a locked
    /// module then loads as absent.
    pub fn open(
        config_dir: &Path,
        cache_base: Option<&'a Path>,
        source_roots: &'a [SourceModuleRoot],
    ) -> Result<Self> {
        Ok(Self {
            local: declared_module_dirs(config_dir)?,
            locked: load_lockfile(config_dir)?.modules,
            offered: by_precedence(source_roots),
            cache_base,
        })
    }

    /// Every local and locked module name, sorted, valid or not.
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .local
            .keys()
            .chain(self.locked.iter().map(|entry| &entry.name))
            .cloned()
            .collect();
        names.sort();
        names.dedup();
        names
    }

    /// Whether `name` is a local or locked module, valid or not.
    pub fn contains(&self, name: &str) -> bool {
        self.local.contains_key(name) || self.locked.iter().any(|entry| entry.name == name)
    }

    /// Whether `name` has a directory of its own under `modules/`.
    pub fn is_local(&self, name: &str) -> bool {
        self.local.contains_key(name)
    }

    /// Load the one module `name`, fetching its git source when it is locked
    /// and the cache does not hold it. `None` when nothing declares it.
    pub fn load(
        &self,
        name: &str,
        printer: &crate::output::Printer,
    ) -> Result<Option<LoadedModule>> {
        self.load_by(name, |entry, cache_base| {
            load_locked_module(entry, cache_base, printer).map(Some)
        })
    }

    /// [`Self::load`] that never fetches: a locked module the cache does not
    /// hold is `None`.
    pub fn load_cached(&self, name: &str) -> Result<Option<LoadedModule>> {
        self.load_by(name, |entry, cache_base| {
            let Ok(dir) = locked_module_dir(entry, cache_base) else {
                return Ok(None);
            };
            if !dir.is_dir() {
                return Ok(None);
            }
            load_module_as(&entry.name, &dir).map(Some)
        })
    }

    /// What `depends:` of the local or locked module `name` holds, through
    /// [`super::module_depends`]; `None` as well for a locked module the cache
    /// does not hold.
    pub fn cached_depends(&self, name: &str) -> Option<Vec<String>> {
        if let Some(dir) = self.local.get(name) {
            return super::module_depends(dir);
        }
        let entry = self.locked.iter().find(|entry| entry.name == name)?;
        super::module_depends(&locked_module_dir(entry, self.cache_base?).ok()?)
    }

    fn load_by(
        &self,
        name: &str,
        locked: impl Fn(&ModuleLockEntry, &Path) -> Result<Option<LoadedModule>>,
    ) -> Result<Option<LoadedModule>> {
        if let Some(dir) = self.local.get(name) {
            return load_declared_module(name, dir).map(Some);
        }
        if let Some(entry) = self.locked.iter().find(|entry| entry.name == name) {
            return match self.cache_base {
                Some(cache_base) => locked(entry, cache_base),
                None => Ok(None),
            };
        }
        for root in &self.offered {
            if root.offered.iter().any(|offered| offered == name)
                && let Some(module) = load_offered_module(root, name)?
            {
                return Ok(Some(module));
            }
        }
        Ok(None)
    }

    /// Load `requested` and everything they reach through `depends:`. A name
    /// nothing declares is absent from the map, which is what
    /// [`super::resolve_dependency_order`] reports.
    pub fn load_with_dependencies(
        &self,
        requested: &[String],
        printer: &crate::output::Printer,
    ) -> Result<HashMap<String, LoadedModule>> {
        let mut loaded: HashMap<String, LoadedModule> = HashMap::new();
        let mut asked: HashSet<String> = HashSet::new();
        let mut pending: VecDeque<String> = requested.iter().cloned().collect();
        while let Some(name) = pending.pop_front() {
            if !asked.insert(name.clone()) {
                continue;
            }
            if let Some(module) = self.load(&name, printer)? {
                pending.extend(module.spec.depends.iter().cloned());
                loaded.insert(name, module);
            }
        }
        Ok(loaded)
    }

    /// The modules `requested` names and everything they reach through
    /// `depends:`, read from the cache alone: a locked module it does not hold is
    /// fetched by the run, which is a write this question never makes. A module
    /// that fails to load is the run's to report, so it is left out here.
    pub fn reached<'n>(&self, requested: impl Iterator<Item = &'n String>) -> Vec<LoadedModule> {
        let mut reached = Vec::new();
        let mut asked = HashSet::new();
        let mut pending: Vec<String> = requested
            .map(|name| super::resolve_profile_module_name(name).to_string())
            .collect();
        while let Some(name) = pending.pop() {
            if !asked.insert(name.clone()) {
                continue;
            }
            if let Some(module) = self.load_cached(&name).ok().flatten() {
                pending.extend(module.spec.depends.iter().cloned());
                reached.push(module);
            }
        }
        reached
    }
}

/// The modules `requested` reaches ([`DeclaredModules::reached`]) whose
/// `platforms:` gate admits this host, which are the ones a run judges and
/// executes. Empty when `modules/` or the lockfile cannot be read, which the run
/// reports itself.
pub fn applicable_modules<'n>(
    config_dir: &Path,
    cache_base: Option<&Path>,
    source_roots: &[SourceModuleRoot],
    requested: impl Iterator<Item = &'n String>,
) -> Vec<LoadedModule> {
    let Ok(declared) = DeclaredModules::open(config_dir, cache_base, source_roots) else {
        return Vec::new();
    };
    let mut reached = declared.reached(requested);
    let platform = crate::platform::Platform::current();
    reached.retain(|module| crate::platform::PlatformGated::applies_to(&module.spec, platform));
    reached
}

/// Describe every script-bearing element of a module body: a lifecycle script, a
/// `prefer: [script]` package install, a `strategy: Patch` filter script. Empty
/// when the body runs no code. [`refuse_barred_module`](super::refuse_barred_module)
/// and the `allowScripts` notice both read this list, the way
/// [`crate::composition::script_surfaces`] serves a profile.
pub fn module_script_surfaces(module: &LoadedModule) -> Vec<String> {
    let mut surfaces = Vec::new();
    if let Some(ref scripts) = module.spec.scripts {
        for (label, entries) in scripts.hooks() {
            if !entries.is_empty() {
                surfaces.push(crate::composition::lifecycle_script_surface(label));
            }
        }
    }
    for pkg in &module.spec.packages {
        if pkg.prefer.iter().any(|p| p == crate::SCRIPT_SENTINEL) {
            surfaces.push(format!(
                "a 'prefer: [script]' install for package '{}'",
                pkg.name
            ));
        }
    }
    // A `strategy: Patch` filter runs on EVERY command, read-only ones
    // included — the merge is computed by executing it — so it is the widest
    // reaching of the three surfaces, not the narrowest.
    for file in &module.spec.files {
        if file
            .patch
            .as_ref()
            .is_some_and(|patch| patch.script.is_some())
        {
            surfaces.push(format!("a patch script for {}", file.target));
        }
    }
    surfaces
}

/// Load all modules: local modules from disk + remote locked modules +
/// source-delivered bodies (lowest precedence; see [`load_source_modules`]).
pub fn load_all_modules(
    config_dir: &Path,
    cache_base: &Path,
    source_roots: &[SourceModuleRoot],
    printer: &crate::output::Printer,
) -> Result<HashMap<String, LoadedModule>> {
    let mut modules = load_modules(config_dir)?;
    load_locked_modules(config_dir, cache_base, &mut modules, printer)?;
    load_source_modules(source_roots, &mut modules)?;
    Ok(modules)
}

/// A declared value with its own `platforms:` gate named after it, so a spec
/// diff shows a gate that moved rather than reporting an unchanged value.
fn gated(value: &str, entry: &impl crate::platform::PlatformGated) -> String {
    match entry.platform_annotation() {
        Some(tags) => format!("{value} ({tags})"),
        None => value.to_string(),
    }
}

/// One change an upgrade would make to a module's spec, as the approval screen
/// renders it.
///
/// `script` carries the post-apply script a script change is ABOUT, kept out of
/// `subject` so the screen renders its body through the Scripts composer: the
/// operator approves those bytes, and a body embedded in the subject line can
/// only be painted as one more plain string. Every other kind of change states
/// itself wholly in `subject`.
#[derive(Debug, Clone, PartialEq)]
pub struct SpecChange {
    /// The role the row's glyph takes: `Ok` for an addition, `Fail` for a
    /// removal, `Warn` for a changed value, `Info` for the no-changes sentinel.
    pub role: Role,
    /// The line naming what changed.
    pub subject: String,
    /// The script this change names, for the two script arms only.
    pub script: Option<ChangedScript>,
}

/// The post-apply script a [`SpecChange`] names, with the place it holds among
/// the steps of the spec it was read from, so the marker above its body states
/// the same position the module's own Scripts render states.
#[derive(Debug, Clone, PartialEq)]
pub struct ChangedScript {
    /// The entry as declared, knobs included.
    pub entry: crate::config::ScriptEntry,
    /// Its 1-based position among that spec's `postApply` steps.
    pub position: usize,
    /// How many steps that spec declares.
    pub total: usize,
}

impl SpecChange {
    /// A change that states itself in full on one line.
    pub fn of(role: Role, subject: impl Into<String>) -> Self {
        Self {
            role,
            subject: subject.into(),
            script: None,
        }
    }
}

/// Diff two module specs, returning a human-readable summary of changes.
///
/// Each entry carries the [`Role`] the caller renders it with — `Ok` for an
/// addition, `Fail` for a removal, `Warn` for a value change on an existing
/// entry, `Info` for the no-changes sentinel — instead of baking a `+`/`-`/`~`
/// marker into the text: the role's own icon at render time IS the marker, so
/// this stays a single source of add/remove/change signal rather than two
/// (a hand-typed glyph in the string AND a role driving the icon beside it).
///
/// This runs inside `cfgd module upgrade`'s pre-approval security review —
/// the user is deciding whether to let the upgrade run on their machine — so
/// every added/removed entry also spells the word into the text
/// ("dependency added: …" / "dependency removed: …"), matching the
/// postApply-script arm below. `Role::Ok`/`Role::Fail` alone would leave a
/// removed package (the new version simply stopped declaring it, not a
/// failure) reading as "this upgrade failed" at the exact moment the user is
/// approving it; the words remove that ambiguity without inventing a
/// dedicated add/remove role the rest of the theme has no other use for.
///
/// A change naming a post-apply script carries the script itself rather than
/// its body in the text, because the approval screen renders that body through
/// the Scripts composer (see [`SpecChange::script`]).
// name-row-ok: every row NAMES the declared kind that changed (`dependency
// added: nvim`, `env 'EDITOR': vi -> nvim`), so its subject is a schema noun
// with no past-tense report of something the command did.
pub fn diff_module_specs(old: &LoadedModule, new: &LoadedModule, arrow: &str) -> Vec<SpecChange> {
    let mut changes = Vec::new();

    // Dependencies
    let old_deps: HashSet<&str> = old.spec.depends.iter().map(|s| s.as_str()).collect();
    let new_deps: HashSet<&str> = new.spec.depends.iter().map(|s| s.as_str()).collect();
    for dep in new_deps.difference(&old_deps) {
        changes.push(SpecChange::of(Role::Ok, format!("dependency added: {dep}")));
    }
    for dep in old_deps.difference(&new_deps) {
        changes.push(SpecChange::of(
            Role::Fail,
            format!("dependency removed: {dep}"),
        ));
    }

    // Packages
    let old_pkgs: HashSet<&str> = old.spec.packages.iter().map(|p| p.name.as_str()).collect();
    let new_pkgs: HashSet<&str> = new.spec.packages.iter().map(|p| p.name.as_str()).collect();
    for pkg in new_pkgs.difference(&old_pkgs) {
        changes.push(SpecChange::of(Role::Ok, format!("package added: {pkg}")));
    }
    for pkg in old_pkgs.difference(&new_pkgs) {
        changes.push(SpecChange::of(
            Role::Fail,
            format!("package removed: {pkg}"),
        ));
    }

    // Check for version constraint changes on existing packages
    for new_pkg in &new.spec.packages {
        if let Some(old_pkg) = old.spec.packages.iter().find(|p| p.name == new_pkg.name)
            && old_pkg.min_version != new_pkg.min_version
        {
            changes.push(SpecChange::of(
                Role::Warn,
                format!(
                    "package '{}': minVersion {} {} {}",
                    new_pkg.name,
                    old_pkg.min_version.as_deref().unwrap_or("(none)"),
                    arrow,
                    new_pkg.min_version.as_deref().unwrap_or("(none)")
                ),
            ));
        }
    }

    // Files
    let old_files: HashSet<&str> = old.spec.files.iter().map(|f| f.target.as_str()).collect();
    let new_files: HashSet<&str> = new.spec.files.iter().map(|f| f.target.as_str()).collect();
    for file in new_files.difference(&old_files) {
        changes.push(SpecChange::of(
            Role::Ok,
            format!("file target added: {file}"),
        ));
    }
    for file in old_files.difference(&new_files) {
        changes.push(SpecChange::of(
            Role::Fail,
            format!("file target removed: {file}"),
        ));
    }

    // Env vars — an upgrade that introduces one reaches the login shell of
    // every new terminal, so it belongs on the approval surface next to a
    // post-apply script. Iterated in declaration order rather than through a
    // set difference so the approval output is stable between runs.
    // Compared on the DECLARED value, gate included: a `platforms:` list that
    // moved changes which machines take the entry, which is a change to the
    // module the approver is being asked to accept.
    let old_env: HashMap<&str, String> = old
        .spec
        .env
        .iter()
        .map(|e| (e.name.as_str(), gated(&e.value, e)))
        .collect();
    let new_env: HashMap<&str, String> = new
        .spec
        .env
        .iter()
        .map(|e| (e.name.as_str(), gated(&e.value, e)))
        .collect();
    for ev in &new.spec.env {
        let value = gated(&ev.value, ev);
        match old_env.get(ev.name.as_str()) {
            None => changes.push(SpecChange::of(
                Role::Ok,
                format!("env added: {}={}", ev.name, value),
            )),
            Some(prev) if *prev != value => changes.push(SpecChange::of(
                Role::Warn,
                format!("env '{}': {} {} {}", ev.name, prev, arrow, value),
            )),
            Some(_) => {}
        }
    }
    for ev in &old.spec.env {
        if !new_env.contains_key(ev.name.as_str()) {
            changes.push(SpecChange::of(
                Role::Fail,
                format!("env removed: {}={}", ev.name, gated(&ev.value, ev)),
            ));
        }
    }

    // Aliases
    let old_aliases: HashMap<&str, String> = old
        .spec
        .aliases
        .iter()
        .map(|a| (a.name.as_str(), gated(&a.command, a)))
        .collect();
    let new_aliases: HashMap<&str, String> = new
        .spec
        .aliases
        .iter()
        .map(|a| (a.name.as_str(), gated(&a.command, a)))
        .collect();
    for alias in &new.spec.aliases {
        let command = gated(&alias.command, alias);
        match old_aliases.get(alias.name.as_str()) {
            None => changes.push(SpecChange::of(
                Role::Ok,
                format!("alias added: {}={}", alias.name, command),
            )),
            Some(prev) if *prev != command => changes.push(SpecChange::of(
                Role::Warn,
                format!("alias '{}': {} {} {}", alias.name, prev, arrow, command),
            )),
            Some(_) => {}
        }
    }
    for alias in &old.spec.aliases {
        if !new_aliases.contains_key(alias.name.as_str()) {
            changes.push(SpecChange::of(
                Role::Fail,
                format!(
                    "alias removed: {}={}",
                    alias.name,
                    gated(&alias.command, alias)
                ),
            ));
        }
    }

    // Scripts — the BODY travels separately (see `SpecChange::script`), so the
    // approval screen can render it through the one Scripts composer. Removals
    // come first, so a step whose body changed reads as the old one going and
    // the new one arriving rather than the other way round.
    //
    // Judged by POSITION, not as a set: the hook runs its steps in the order
    // they are declared, so two steps swapped or one declared a second time
    // changes what the machine does while both specs still name the same
    // bodies. A step the other spec holds at its own position is unchanged; one
    // it holds elsewhere has moved, and only a body whose count actually fell
    // or rose went or arrived.
    let old_steps = post_apply_steps(old);
    let new_steps = post_apply_steps(new);
    let copies = |steps: &[ChangedScript], entry: &crate::config::ScriptEntry| {
        steps.iter().filter(|s| &s.entry == entry).count()
    };
    for script in &old_steps {
        // Whole entries, because the marker line above the body states every
        // knob the step declares: a step whose body stands while a knob moved
        // is a change the screen shows, so comparing bodies alone would call it
        // no change at all.
        if holds_step_at(&new_steps, script) {
            continue;
        }
        if copies(&new_steps, &script.entry) < copies(&old_steps, &script.entry) {
            changes.push(script.clone().change(Role::Fail, "removed"));
        }
    }
    for script in &new_steps {
        if holds_step_at(&old_steps, script) {
            continue;
        }
        if copies(&old_steps, &script.entry) < copies(&new_steps, &script.entry) {
            changes.push(script.clone().change(Role::Ok, "added"));
        } else {
            changes.push(script.clone().change(Role::Warn, "moved"));
        }
    }

    if changes.is_empty() {
        changes.push(SpecChange::of(Role::Info, "(no spec changes)".to_string()));
    }

    changes
}

/// Whether `steps` declares the same entry `script` holds, at the same place in
/// the hook.
fn holds_step_at(steps: &[ChangedScript], script: &ChangedScript) -> bool {
    steps
        .get(script.position - 1)
        .is_some_and(|s| s.entry == script.entry)
}

/// Every `postApply` step a module declares, each carrying its own position, so
/// a step reported on its own states the place it holds in the hook.
fn post_apply_steps(module: &LoadedModule) -> Vec<ChangedScript> {
    let steps = module
        .spec
        .scripts
        .as_ref()
        .map(|s| s.post_apply.as_slice())
        .unwrap_or_default();
    steps
        .iter()
        .enumerate()
        .map(|(index, entry)| ChangedScript {
            entry: entry.clone(),
            position: index + 1,
            total: steps.len(),
        })
        .collect()
}

impl ChangedScript {
    /// This step as the change that added or removed it: the row names the hook
    /// and the direction, and the body rides along untouched.
    fn change(self, role: Role, direction: &str) -> SpecChange {
        SpecChange {
            role,
            subject: format!("{} script {direction}", cfgd_schema::POST_APPLY_HOOK),
            script: Some(self),
        }
    }
}
