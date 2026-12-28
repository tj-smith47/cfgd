use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use cfgd_schema::DeliveryLimits;

use crate::PathDisplayExt;
use crate::config::{
    EncryptionSpec, FileStrategy, MergedProfile, ModuleSpec, PolicyItems, ProfileLayer,
    ProfileSpec, SourceConstraints, SystemSettings,
};
use crate::errors::{CfgdError, CompositionError, Result};

/// How a script surface names the lifecycle hook `label`.
pub(crate) fn lifecycle_script_surface(label: &str) -> String {
    let article = if label.starts_with('o') { "an" } else { "a" };
    format!("{article} {label} script")
}

/// Describe every element of `spec` that runs source-supplied code, in the
/// wording an error or a plan note uses.
///
/// The single enumeration of what `constraints.noScripts` governs. The
/// fail-closed check and the `allowScripts` disclosure note both read this
/// list, so a new script surface cannot reach one without reaching the other.
pub fn script_surfaces(spec: &ProfileSpec) -> Vec<String> {
    let mut surfaces = Vec::new();

    if let Some(ref scripts) = spec.scripts {
        for (label, entries) in scripts.hooks() {
            if !entries.is_empty() {
                surfaces.push(lifecycle_script_surface(label));
            }
        }
    }

    for backup in &spec.backups {
        for (label, entries) in backup.hooks() {
            if !entries.is_empty() {
                surfaces.push(format!("a {label} hook on backup '{}'", backup.name));
            }
        }
    }

    if let Some(ref files) = spec.files {
        for managed in &files.managed {
            if managed
                .patch
                .as_ref()
                .is_some_and(|patch| patch.script.is_some())
            {
                surfaces.push(format!("a patch script for {}", managed.target.posix()));
            }
        }
    }

    // A custom manager's five command templates are free-form shell, run
    // through `sh -c` / `cmd.exe /C` the moment cfgd asks whether the manager
    // is available. They sit inside `spec.packages`, which is otherwise data.
    if let Some(ref packages) = spec.packages {
        for custom in &packages.custom {
            surfaces.push(format!(
                "a command template on custom package manager '{}'",
                custom.name
            ));
        }
    }

    surfaces
}

/// Poison every `patch.script` in `layers` that `source_name` is not permitted
/// to run, so a read path cannot execute it.
///
/// `Report` mode records a source's violation and keeps composing — the read
/// still has to render — but a `patch.script` is not inert data: `diff`,
/// `verify`, `status` and a compliance snapshot all evaluate a `Patch` file,
/// and evaluating one runs the filter. Marking the spec (rather than dropping
/// the file, which would describe a state `apply` would never produce) leaves
/// the file visible and degrades it with a named failure at every evaluation
/// site.
///
/// Called unconditionally: in `Enforce` mode a barred source carrying a script
/// has already aborted composition, so marking is a no-op there.
pub(super) fn block_barred_scripts(
    source_name: &str,
    constraints: &SourceConstraints,
    allow_scripts: bool,
    layers: &mut [ProfileLayer],
) {
    if !constraints.no_scripts || allow_scripts {
        return;
    }
    for layer in layers {
        let Some(ref mut files) = layer.spec.files else {
            continue;
        };
        for managed in &mut files.managed {
            if let Some(ref mut patch) = managed.patch
                && patch.script.is_some()
            {
                patch.blocked_by = Some(source_name.to_string());
            }
        }
    }
}

/// Remove the custom package managers a source may not deliver, so none of
/// their commands can run.
///
/// A manager is asked whether it is available by every command that builds the
/// package registry, the read-only ones included, and the answer is a command
/// of the source's own. Unlike a barred patch filter there is no file to show
/// without it: the packages under the manager go with it, and the reported
/// violation names it.
pub(super) fn drop_barred_managers(
    constraints: &SourceConstraints,
    allow_scripts: bool,
    layers: &mut [ProfileLayer],
) {
    if !constraints.no_scripts || allow_scripts {
        return;
    }
    for packages in layers.iter_mut().filter_map(|l| l.spec.packages.as_mut()) {
        packages.custom.clear();
    }
}

/// The part of a source's `constraints` that travels with what it delivers.
pub fn delivery_limits(source_name: &str, constraints: &SourceConstraints) -> DeliveryLimits {
    DeliveryLimits {
        source_name: source_name.to_string(),
        allowed_target_paths: constraints.allowed_target_paths.clone(),
        no_secrets_read: constraints.no_secrets_read,
    }
}

/// Every security-constraint violation `spec` commits against `constraints`,
/// in declaration order.
///
/// The single constraint check. Collecting rather than short-circuiting is what
/// lets `Report` mode agree with itself: a source with two barred patch filters
/// degrades both files, so the warning has to name both. A fail-closed caller
/// takes the first entry — the one it would have aborted on either way — so
/// both modes read the same enumeration and cannot drift apart.
///
/// `allow_scripts` is the subscriber's `subscription.allowScripts` opt-in: when
/// `true` the source's `constraints.noScripts` no longer rejects scripts (the
/// subscriber has accepted the risk), matching the source-delivered module-body
/// enforcement. Path/system/encryption constraints are unaffected.
pub(super) fn collect_constraint_violations(
    source_name: &str,
    constraints: &SourceConstraints,
    spec: &ProfileSpec,
    allow_scripts: bool,
) -> Vec<CfgdError> {
    let mut violations: Vec<CfgdError> = Vec::new();

    if constraints.no_scripts && !allow_scripts {
        for kind in script_surfaces(spec) {
            violations.push(
                CompositionError::ScriptsNotAllowed {
                    source_name: source_name.to_string(),
                    kind,
                }
                .into(),
            );
        }
    }

    if constraints.no_secrets_read {
        violations.extend(spec.secrets.iter().map(|secret| {
            CompositionError::SecretsNotAllowed {
                source_name: source_name.to_string(),
                kind: format!("the secret '{}'", secret.source),
            }
            .into()
        }));
    }

    check_system(source_name, constraints, &spec.system, &mut violations);

    let files = || {
        spec.files
            .iter()
            .flat_map(|files| &files.managed)
            .map(|managed| {
                (
                    crate::to_posix_string(&managed.target),
                    managed.encryption.as_ref(),
                )
            })
    };
    let written = || {
        spec.files
            .iter()
            .flat_map(|files| &files.managed)
            .map(|managed| {
                (
                    crate::to_posix_string(&managed.target),
                    Followed::by(managed.strategy),
                )
            })
    };
    check_targets(
        source_name,
        constraints,
        written().chain(
            spec.secrets
                .iter()
                .filter_map(|secret| secret.target.as_ref())
                .map(|target| (crate::to_posix_string(target), Followed::Parent)),
        ),
        &mut violations,
    );
    // A backup's `destination` is a path the source makes cfgd WRITE to, so it is
    // bound by the same allow-list as a managed file's target. Its `source` is
    // deliberately unconstrained: snapshotting a path the allow-list does not
    // cover (`~/.ssh` before a risky apply) is the feature's primary use, and a
    // snapshot can only ever land inside a destination this check already covers.
    // An omitted destination is `<state_dir>/backups/<name>/`, cfgd's own state
    // dir, which the source did not choose.
    check_targets(
        source_name,
        constraints,
        spec.backups
            .iter()
            .filter_map(|backup| backup.destination.as_ref())
            .map(|dir| (crate::to_posix_string(dir), Followed::Whole)),
        &mut violations,
    );
    check_encryption(source_name, constraints, files(), &mut violations);

    violations
}

/// Every violation the body of a source-delivered module commits against its
/// source's constraints, scripts aside: module loading judges those itself,
/// because it also covers `prefer: [script]` installs.
pub(crate) fn module_constraint_violations(
    source_name: &str,
    constraints: &SourceConstraints,
    module: &ModuleSpec,
) -> Vec<CfgdError> {
    let mut violations = Vec::new();
    check_system(source_name, constraints, &module.system, &mut violations);
    let files = || {
        module.files.iter().map(|file| {
            (
                crate::to_posix_string(&file.target),
                file.encryption.as_ref(),
            )
        })
    };
    check_targets(
        source_name,
        constraints,
        module.files.iter().map(|file| {
            (
                crate::to_posix_string(&file.target),
                Followed::by(file.strategy),
            )
        }),
        &mut violations,
    );
    check_encryption(source_name, constraints, files(), &mut violations);
    violations
}

fn check_system(
    source_name: &str,
    constraints: &SourceConstraints,
    system: &SystemSettings,
    violations: &mut Vec<CfgdError>,
) {
    if constraints.allow_system_changes {
        return;
    }
    violations.extend(system.keys().map(|setting| {
        CompositionError::SystemChangeNotAllowed {
            source_name: source_name.to_string(),
            setting: setting.clone(),
        }
        .into()
    }));
}

/// Targets arrive folded to `/`: the allow-list globs are authored once in the
/// source manifest and must match identically on every subscriber's OS.
fn check_targets(
    source_name: &str,
    constraints: &SourceConstraints,
    targets: impl Iterator<Item = (String, Followed)>,
    violations: &mut Vec<CfgdError>,
) {
    let allowed = &constraints.allowed_target_paths;
    if allowed.is_empty() {
        return;
    }
    let limits = delivery_limits(source_name, constraints);
    let dirs = ListedDirs::default();
    violations.extend(targets.filter_map(|(path, followed)| {
        if find_matching_pattern(&path, allowed, &dirs).is_some() {
            let new = NewLinks::default();
            return check_place(&limits, Path::new(&path), followed, &dirs, &|_| false, &new)
                .err()
                .map(CfgdError::from);
        }
        Some(
            CompositionError::PathNotAllowed {
                source_name: source_name.to_string(),
                path,
            }
            .into(),
        )
    }));
}

/// How much of a target a write reaches through symlinks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Followed {
    /// The directories above it: a link at the target itself is replaced.
    Parent,
    /// The file a link at the target points to, as a merge into it does.
    Link,
    /// All of it: the target is a directory written into.
    Whole,
}

impl Followed {
    /// What deploying a file under `strategy` reaches.
    pub(crate) fn by(strategy: Option<FileStrategy>) -> Self {
        match strategy {
            Some(FileStrategy::Patch) => Self::Link,
            _ => Self::Parent,
        }
    }
}

/// Each glob of a list, compiled once for as long as this is kept.
#[derive(Default)]
struct Globs(RefCell<HashMap<String, Option<glob::Pattern>>>);

impl Globs {
    /// Whether `pattern` is a glob that matches `text`.
    fn matches(&self, pattern: &str, text: &str) -> bool {
        let mut globs = self.0.borrow_mut();
        if !globs.contains_key(pattern) {
            globs.insert(pattern.to_string(), glob::Pattern::new(pattern).ok());
        }
        let glob = globs.get(pattern).and_then(Option::as_ref);
        glob.is_some_and(|glob| glob.matches(text))
    }
}

/// What the disk says of each listed directory, the home directory and the
/// compiled globs, read once for as long as this is kept: a list names a few
/// directories, and a plan checks every file against it.
#[derive(Default)]
pub(crate) struct ListedDirs {
    dirs: RefCell<HashMap<PathBuf, Rc<ListedDir>>>,
    home: OnceCell<Option<PathBuf>>,
    globs: Globs,
}

struct ListedDir {
    links: Vec<PathBuf>,
    place: String,
    /// Whether a link a source is about to make leads to `place`.
    led_by_source: bool,
}

impl ListedDirs {
    /// `new` has to be the same on every call: a directory is read once.
    fn read(&self, dir: PathBuf, new: &NewLinks) -> Rc<ListedDir> {
        let mut dirs = self.dirs.borrow_mut();
        let read = dirs.entry(dir).or_insert_with_key(|dir| {
            let (place, led_by_source) = new.follow(dir, Followed::Whole);
            Rc::new(ListedDir {
                links: links_on(dir),
                place: crate::to_posix_string(place),
                led_by_source,
            })
        });
        Rc::clone(read)
    }

    fn home(&self) -> Option<&Path> {
        // home-optional-ok: a `~` target is refused where it is expanded for the write, and with no
        // home it is still compared as it is spelled
        let home = self.home.get_or_init(|| crate::home_dir().ok());
        home.as_deref()
    }
}

/// Refuse a `target` that symlinks on this machine lead out of `allowed`.
///
/// Composition asks this before anything is written, and each write asks it
/// again: a file delivered earlier in the same run can be the link.
///
/// The listed directories are resolved too, so a machine whose `~/.config` is
/// itself a link keeps working. A path the list names outright is not, for a
/// file: the source may have delivered the link that stands there. Nor is a
/// directory reached through a link that `delivered` answers true for: a source
/// put that link there, so where it leads was never allowed. `delivered` is
/// asked with the link's directory resolved. The links in `new` are judged as if
/// they were on disk already.
pub(crate) fn check_place(
    limits: &DeliveryLimits,
    target: &Path,
    followed: Followed,
    dirs: &ListedDirs,
    delivered: &dyn Fn(&Path) -> bool,
    new: &NewLinks,
) -> std::result::Result<(), CompositionError> {
    let allowed = &limits.allowed_target_paths;
    if allowed.is_empty() {
        return Ok(());
    }
    let expanded = |path: &Path| match (path.strip_prefix("~"), dirs.home()) {
        (Ok(rest), Some(home)) => home.join(rest),
        _ => path.to_path_buf(),
    };
    let declared = expanded(target);
    if !declared.is_absolute() {
        if target.starts_with("~") {
            return Ok(());
        }
        // Where it lands depends on the directory cfgd runs in, or, for a
        // Windows `C:name`, on the one that drive is at.
        return Err(CompositionError::PathNotAllowed {
            source_name: limits.source_name.clone(),
            path: crate::to_posix_string(target),
        });
    }
    let place = crate::to_posix_string(new.follow(&declared, followed).0);
    let inside = allowed.iter().any(|pattern| {
        let (dir, rest) = split_pattern(pattern, followed);
        let dir = expanded(Path::new(dir));
        if !dir.is_absolute() {
            return dirs.globs.matches(pattern, &place);
        }
        let listed = dirs.read(dir, new);
        if listed.led_by_source || listed.links.iter().any(|link| delivered(link)) {
            return false;
        }
        let dir = listed.place.trim_end_matches('/');
        let Some(below) = place.strip_prefix(dir) else {
            return false;
        };
        if rest.is_empty() {
            return below.is_empty() || below.starts_with('/');
        }
        below
            .strip_prefix('/')
            .is_some_and(|below| below == rest || dirs.globs.matches(rest, below))
    });
    if inside {
        return Ok(());
    }
    Err(CompositionError::PathLeadsOutside {
        source_name: limits.source_name.clone(),
        path: crate::fold_home_in_text(&crate::to_posix_string(target)),
        place: crate::fold_home_in_text(&place),
    })
}

/// As many links as Linux follows before it gives up on a path.
const MOST: usize = 40;

/// The symlinks a run is about to make, by the [`link_key`] of each, with where
/// it leads and whether a source delivers it.
#[derive(Default)]
pub(crate) struct NewLinks(HashMap<String, (PathBuf, bool)>);

impl NewLinks {
    /// `links` holds where each link goes, where it leads and whether a source
    /// delivers it.
    pub(crate) fn new(links: impl Iterator<Item = (PathBuf, PathBuf, bool)>) -> Self {
        Self(
            links
                .map(|(at, to, by_source)| (key_of_link_at(&at), (to, by_source)))
                .collect(),
        )
    }

    /// Where `path` is once these links are made and the ones `followed` names
    /// are resolved, and whether a link of a source is among them.
    fn follow(&self, path: &Path, followed: Followed) -> (PathBuf, bool) {
        let mut path = path.to_path_buf();
        let mut led_by_source = false;
        for _ in 0..MOST {
            let Some((next, by_source)) = self.next(&path, followed) else {
                break;
            };
            led_by_source |= by_source;
            path = next;
        }
        (real_place(&path, followed), led_by_source)
    }

    /// `path` once the nearest of these links on the way to it is followed.
    fn next(&self, path: &Path, followed: Followed) -> Option<(PathBuf, bool)> {
        if self.0.is_empty() {
            return None;
        }
        let own_link_stays = usize::from(followed == Followed::Parent);
        // Resolved as well: a link on disk can lead to one of these.
        [path.to_path_buf(), real_place(path, followed)]
            .iter()
            .find_map(|path| {
                path.ancestors().skip(own_link_stays).find_map(|at| {
                    let (to, by_source) = self.0.get(&key_of_link_at(at))?;
                    let below = path.strip_prefix(at).ok()?;
                    Some((
                        to.components().chain(below.components()).collect(),
                        *by_source,
                    ))
                })
            })
    }
}

fn key_of_link_at(path: &Path) -> String {
    link_key(
        &real_place(path, Followed::Parent),
        crate::PATHS_IGNORE_CASE,
    )
}

/// What two spellings of the link at `path`, its own directory resolved, share.
pub(crate) fn link_key(path: &Path, ignore_case: bool) -> String {
    let key = crate::to_posix_string(path);
    if ignore_case { key.to_lowercase() } else { key }
}

/// Every symlink that resolving `path` goes through, the ones another link
/// leads to included, each with its own directory resolved.
fn links_on(path: &Path) -> Vec<PathBuf> {
    let mut links = Vec::new();
    // Rebuilt from its components: asked about `dir/`, the system answers for
    // what a link at `dir` leads to.
    let mut path: PathBuf = path.components().collect();
    while links.len() < MOST {
        let mut above: Vec<&Path> = path.ancestors().collect();
        above.reverse();
        let Some(link) = above.into_iter().find(|dir| dir.is_symlink()) else {
            break;
        };
        links.push(real_place(link, Followed::Parent));
        let Ok(to) = std::fs::read_link(link) else {
            break;
        };
        let below = path.strip_prefix(link).unwrap_or(Path::new(""));
        let leads_to = link.parent().unwrap_or(link).join(to);
        path = leads_to.components().chain(below.components()).collect();
    }
    links
}

/// Where `path` is once the links `followed` names are resolved.
pub(crate) fn real_place(path: &Path, followed: Followed) -> PathBuf {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if followed == Followed::Parent => {
            crate::resolve_existing_ancestor(parent).join(name)
        }
        _ => crate::resolve_existing_ancestor(path),
    }
}

/// `pattern` as the directory it names outright and what it matches below it.
/// The second part is empty for a pattern that names a whole directory.
fn split_pattern(pattern: &str, followed: Followed) -> (&str, &str) {
    let special = pattern.find(['*', '?', '[']);
    if special.is_none() && (pattern.ends_with('/') || followed == Followed::Whole) {
        return (pattern, "");
    }
    let literal = &pattern[..special.unwrap_or(pattern.len())];
    match literal.rfind('/') {
        Some(0) => ("/", &pattern[1..]),
        Some(at) => (&pattern[..at], &pattern[at + 1..]),
        None => ("", pattern),
    }
}

/// Check `encryption.requiredTargets`: every file whose target matches a
/// required-encryption glob must have an encryption block, and if the constraint
/// specifies a backend or a mode, the block must match it.
fn check_encryption<'a>(
    source_name: &str,
    constraints: &SourceConstraints,
    files: impl Iterator<Item = (String, Option<&'a EncryptionSpec>)>,
    violations: &mut Vec<CfgdError>,
) {
    let Some(required) = constraints
        .encryption
        .as_ref()
        .filter(|required| !required.required_targets.is_empty())
    else {
        return;
    };
    // home-optional-ok: with no home, a `~` path is still compared as it is spelled
    let home = crate::home_dir().ok();
    let globs = Globs::default();
    for (path, encryption) in files {
        let required_targets = &required.required_targets;
        let Some(pattern) = required_by(
            &path,
            required_targets,
            home.as_deref(),
            crate::PATHS_IGNORE_CASE,
            &globs,
        ) else {
            continue;
        };
        let source_name = source_name.to_string();
        let Some(encryption) = encryption else {
            violations.push(
                CompositionError::EncryptionRequired {
                    source_name,
                    path,
                    pattern,
                }
                .into(),
            );
            continue;
        };
        if let Some(ref required_backend) = required.backend
            && encryption.backend != *required_backend
        {
            violations.push(
                CompositionError::EncryptionBackendMismatch {
                    source_name: source_name.clone(),
                    path: path.clone(),
                    pattern: pattern.clone(),
                    actual_backend: encryption.backend.clone(),
                    required_backend: required_backend.clone(),
                }
                .into(),
            );
        }
        if let Some(ref required_mode) = required.mode
            && encryption.mode != *required_mode
        {
            violations.push(
                CompositionError::EncryptionModeMismatch {
                    source_name,
                    path,
                    pattern,
                    actual_mode: format!("{:?}", encryption.mode),
                    required_mode: format!("{required_mode:?}"),
                }
                .into(),
            );
        }
    }
}

/// The first of `required` that covers `path`. A path cfgd cannot place could be
/// any file, so it is held to the first one.
fn required_by(
    path: &str,
    required: &[String],
    home: Option<&Path>,
    ignore_case: bool,
    globs: &Globs,
) -> Option<String> {
    let found = spellings(path, home);
    if found.is_empty() {
        return required.first().cloned();
    }
    if !ignore_case {
        return first_match(&found, required, globs);
    }
    // The home directory folds with the path: both are spelled as declared.
    let home = home.map(|home| PathBuf::from(crate::to_posix_string(home).to_lowercase()));
    let found = spellings(&path.to_lowercase(), home.as_deref());
    required
        .iter()
        .find(|pattern| first_match(&found, &[pattern.to_lowercase()], globs).is_some())
        .cloned()
}

/// Return the first pattern from `patterns` that matches `path`, or `None`.
///
/// The path is compared as the place it leads to: `..` and `.` are resolved
/// first, and a path in the home directory matches a pattern written with `~`
/// or with the full path.
pub(super) fn find_matching_pattern(
    path: &str,
    patterns: &[String],
    dirs: &ListedDirs,
) -> Option<String> {
    first_match(&spellings(path, dirs.home()), patterns, &dirs.globs)
}

/// The first of `patterns` that matches one of `spellings`.
fn first_match(spellings: &[String], patterns: &[String], globs: &Globs) -> Option<String> {
    patterns
        .iter()
        .find(|pattern| {
            spellings.iter().any(|path| {
                globs.matches(pattern, path)
                    || (pattern.ends_with('/') && path.starts_with(pattern.as_str()))
                    || path == *pattern
            })
        })
        .cloned()
}

/// The spellings a pattern may name `path` by, with no `..` left in any. A path
/// that climbs above a start cfgd cannot place has none, so nothing matches it.
fn spellings(path: &str, home: Option<&Path>) -> Vec<String> {
    let declared = Path::new(path);
    let under_home = declared.strip_prefix("~").ok();
    let expanded = match (under_home, home) {
        (Some(rest), Some(home)) => home.join(rest),
        (Some(rest), None) => rest.to_path_buf(),
        (None, _) => declared.to_path_buf(),
    };
    let mut place = PathBuf::new();
    for component in crate::lexically_normalized(&expanded).components() {
        match component {
            // `..` at a root stays at the root.
            Component::ParentDir if place.has_root() => {}
            Component::ParentDir => return Vec::new(),
            other => place.push(other),
        }
    }

    let from_home = match (home, under_home) {
        (Some(home), _) => place
            .strip_prefix(crate::lexically_normalized(home))
            .ok()
            .map(Path::to_path_buf),
        (None, Some(_)) => Some(std::mem::take(&mut place)),
        (None, None) => None,
    };
    let trailing = if path.ends_with('/') { "/" } else { "" };
    let mut found = Vec::with_capacity(2);
    if !place.as_os_str().is_empty() {
        found.push(format!("{}{trailing}", crate::to_posix_string(&place)));
    }
    if let Some(rest) = from_home {
        let rest = Path::new("~").join(rest);
        found.push(format!("{}{trailing}", crate::to_posix_string(&rest)));
    }
    found
}

/// Check if a subscriber is trying to override a locked resource.
pub fn check_locked_violations(
    source_name: &str,
    locked: &PolicyItems,
    local_merged: &MergedProfile,
) -> Result<()> {
    // Check locked files — local cannot override these targets
    for locked_file in &locked.files {
        for local_file in &local_merged.files.managed {
            if local_file.target == locked_file.target && local_file.source != locked_file.source {
                return Err(CompositionError::LockedResource {
                    source_name: source_name.to_string(),
                    resource: crate::to_posix_string(&locked_file.target),
                }
                .into());
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod find_matching_pattern_tests {
    use std::path::Path;

    use super::find_matching_pattern;

    #[test]
    fn a_path_is_matched_as_the_place_it_leads_to() {
        let home = tempfile::tempdir().unwrap();
        crate::with_test_home(home.path(), || {
            let full = |rest: &str| format!("{}/{rest}", crate::to_posix_string(home.path()));
            let up = format!(
                "~/../{}/.config/ok/a",
                home.path().file_name().unwrap().to_string_lossy()
            );
            let judged = |path: &str, pattern: &str| {
                find_matching_pattern(path, &[pattern.to_string()], &Default::default()).is_some()
            };
            for pattern in ["~/.config/ok/", "~/.config/ok/*", &full(".config/ok/")] {
                for inside in [
                    "~/.config/ok/a",
                    "~/.config/ok/x/../a",
                    "~/.config/./ok/a",
                    "~/.config/bad/../ok/a",
                    &full(".config/ok/a"),
                    &up,
                ] {
                    assert!(judged(inside, pattern), "{inside} is in {pattern}");
                }
                for outside in [
                    "~/.config/ok/../victim",
                    "~/.config/ok/../../.ssh/config",
                    "~/../../../../../../etc/passwd",
                    "~/.config/ok/a/../..",
                    &full(".config/ok/../victim"),
                    "../.config/ok/a",
                    "/etc/passwd",
                ] {
                    assert!(!judged(outside, pattern), "{outside} is not in {pattern}");
                }
            }
            assert!(judged("~/.config/ok/", "~/.config/ok/"));
            assert!(judged("/etc/x/../ok/a", "/etc/ok/"));
            assert!(judged("/../etc/ok/a", "/etc/ok/"));
            assert!(
                !judged("../x", "*"),
                "a path cfgd cannot place matches nothing"
            );
        });
    }

    #[test]
    fn a_file_whose_place_is_unknown_is_held_to_the_encryption_demand() {
        let required = ["/srv/keys/*".to_string(), "~/.ssh/*".to_string()];
        let by = |path: &str, ignore_case| {
            super::required_by(
                path,
                &required,
                Some(Path::new("/home/u")),
                ignore_case,
                &Default::default(),
            )
        };
        assert_eq!(by("../../x", false).as_deref(), Some("/srv/keys/*"));
        assert_eq!(by("/srv/other", false), None);
        assert_eq!(by("/srv/KEYS/a", false), None);
        assert_eq!(by("/srv/KEYS/a", true).as_deref(), Some("/srv/keys/*"));
        assert_eq!(by("~/.SSH/id", true).as_deref(), Some("~/.ssh/*"));
    }

    #[test]
    fn an_encryption_demand_and_a_file_may_spell_the_home_directory_differently() {
        let by = |path: &str, pattern: &str, ignore_case| {
            let home = Some(Path::new("/Users/TJ"));
            super::required_by(
                path,
                &[pattern.to_string()],
                home,
                ignore_case,
                &Default::default(),
            )
        };
        for (path, pattern) in [
            ("/Users/TJ/.ssh/id", "~/.ssh/*"),
            ("~/.ssh/id", "/Users/TJ/.ssh/*"),
            ("~/.ssh/id", "~/.ssh/*"),
        ] {
            for ignore_case in [false, true] {
                let found = by(path, pattern, ignore_case);
                assert_eq!(found.as_deref(), Some(pattern), "{path} {ignore_case}");
            }
        }
        for (path, pattern) in [
            ("/users/tj/.SSH/id", "~/.ssh/*"),
            ("~/.SSH/id", "/users/tj/.ssh/*"),
            ("/users/tj/.ssh/id", "/Users/TJ/.ssh/*"),
        ] {
            assert_eq!(by(path, pattern, false), None, "{path}");
            assert_eq!(by(path, pattern, true).as_deref(), Some(pattern), "{path}");
        }
        assert_eq!(by("/Users/other/.ssh/id", "~/.ssh/*", true), None);
    }

    #[test]
    fn a_target_with_no_fixed_place_is_refused_under_a_list() {
        use super::{
            Followed, ListedDirs, NewLinks, SourceConstraints, check_place, delivery_limits,
        };
        let judged = |target: &str, allowed: &[&str]| {
            let constraints = SourceConstraints {
                allowed_target_paths: allowed.iter().map(ToString::to_string).collect(),
                ..Default::default()
            };
            let limits = delivery_limits("acme", &constraints);
            check_place(
                &limits,
                target.as_ref(),
                Followed::Parent,
                &ListedDirs::default(),
                &|_| false,
                &NewLinks::default(),
            )
        };
        let refused = judged("etc/passwd", &["*"]).unwrap_err().to_string();
        assert!(refused.contains("etc/passwd"), "{refused}");
        assert!(judged("etc/passwd", &[]).is_ok());
        // No target expands a variable, so one is a relative path like any other.
        for target in ["$HOME/x", "${HOME}/x", "%USERPROFILE%/x"] {
            assert!(judged(target, &["*", "~/*"]).is_err(), "{target}");
        }
        #[cfg(windows)]
        assert!(judged("C:passwd", &["*"]).is_err());
    }

    #[test]
    fn a_variable_in_a_target_or_a_pattern_stands_for_nothing() {
        let judged = |path: &str, pattern: &str| {
            super::first_match(
                &super::spellings(path, Some(Path::new("/home/u"))),
                &[pattern.to_string()],
                &Default::default(),
            )
            .is_some()
        };
        for path in ["$HOME/ok/a", "${HOME}/ok/a", "%USERPROFILE%/ok/a"] {
            assert!(!judged(path, "~/ok/*"), "{path}");
            assert!(!judged(path, "/home/u/ok/*"), "{path}");
        }
        assert!(!judged("~/ok/a", "$HOME/ok/*"));
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_path_matches_however_its_separators_are_written() {
        let judged = |path: &str, pattern: &str| {
            super::first_match(
                &super::spellings(path, Some(Path::new(r"C:\Users\TJ"))),
                &[pattern.to_string()],
                &Default::default(),
            )
            .is_some()
        };
        for (path, pattern) in [
            (r"C:\Users\TJ\ok\a", "~/ok/*"),
            ("C:/Users/TJ/ok/a", "~/ok/"),
            (r"~\ok\a", "~/ok/*"),
            (r"~\ok\a", "C:/Users/TJ/ok/*"),
            (r"D:\ok\x\..\a", "D:/ok/*"),
            (r"\\srv\share\ok\a", "//srv/share/ok/*"),
        ] {
            assert!(judged(path, pattern), "{path} is in {pattern}");
        }
        for (path, pattern) in [
            (r"~\ok\..\.ssh\id", "~/ok/*"),
            (r"C:\Users\TJ\ok\..\..\Other\a", "~/*"),
            (r"D:\ok\a", "C:/ok/*"),
            (r"\\srv\other\ok\a", "//srv/share/ok/*"),
            (r"\\srv\share\ok\..\a", "//srv/share/ok/*"),
        ] {
            assert!(!judged(path, pattern), "{path} is not in {pattern}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_listed_file_that_is_a_link_does_not_widen_the_list() {
        use super::{Followed, SourceConstraints, check_place, delivery_limits};

        let dir = tempfile::tempdir().unwrap();
        let (conf, outside) = (dir.path().join("conf"), dir.path().join("outside"));
        std::fs::write(&outside, "").unwrap();
        std::os::unix::fs::symlink(&outside, &conf).unwrap();
        let constraints = SourceConstraints {
            allowed_target_paths: vec![crate::to_posix_string(&conf)],
            ..Default::default()
        };
        let limits = delivery_limits("acme", &constraints);
        let allows = |followed| {
            let (dirs, new) = Default::default();
            check_place(&limits, &conf, followed, &dirs, &|_| false, &new).is_ok()
        };
        assert!(!allows(Followed::Link));
        assert!(allows(Followed::Parent));

        std::fs::remove_file(&conf).unwrap();
        std::fs::write(&conf, "").unwrap();
        assert!(allows(Followed::Link));
    }

    #[test]
    fn falls_back_to_literal_equality_for_invalid_glob() {
        // `a[b` is not a valid glob (unclosed class), so the glob branch is
        // skipped and the literal-equality arm matches the identical path.
        let patterns = vec!["a[b".to_string()];
        assert_eq!(
            find_matching_pattern("a[b", &patterns, &Default::default()),
            Some("a[b".to_string())
        );
        assert_eq!(
            find_matching_pattern("other", &patterns, &Default::default()),
            None
        );
    }
}
