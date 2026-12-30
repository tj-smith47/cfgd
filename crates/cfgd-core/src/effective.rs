//! Single source of truth for "effective desired state" — the profile config
//! deep-merged with the modules it pulls in.
//!
//! cfgd's write path and its several read-back surfaces (verify, diff, status,
//! compliance) each independently combine a profile with its modules; when those
//! combinations disagree, module resources become invisible to some commands.
//! The derivations here are the one place that computes the combined view, so
//! every path applies the same merge and the same cross-scope dedup *rules*.
//!
//! These functions are **host-agnostic**: they return what `profile ⊕ modules`
//! desires, not what the current host can act on. Callers that act on the result
//! (apply, verify, diff) intersect it with [`crate::providers::ProviderRegistry`]
//! availability — e.g. iterating `available_package_managers()` — exactly as the
//! write path does. Keeping availability out of the derivation is what makes the
//! write and read paths agree on the desired set.

use std::path::Path;

use crate::config::{
    LOCAL_LAYER, LayerSources, ManagedFileSpec, MergedProfile, PackageClaim, SystemSettings,
    desired_packages_for_spec,
};
use crate::modules::ResolvedModule;
use crate::to_posix_string;

/// Where a resource in the effective desired state originated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// Declared directly in the profile (`spec.files` / `spec.packages`).
    ///
    /// Source attribution finer than profile-vs-module (e.g. which config source
    /// a multi-source profile entry came from) is future work.
    Profile,
    /// Contributed by a module; the inner value is the module name.
    Module(String),
}

/// A single desired package after the profile and its modules are combined and
/// cross-scope deduplicated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectivePackage {
    /// Package manager that will install it (e.g. `brew`, `apt`, `cargo`).
    pub manager: String,
    /// Package name as the manager will resolve it.
    pub name: String,
    /// Whether the package came from the profile or a specific module.
    pub origin: Origin,
    /// The `minVersion` floor the declaration pins, where it pins one.
    ///
    /// Carried on the deduplicated entry rather than re-read off the modules,
    /// because the live version check
    /// ([`reconciler::package_version_drift`](crate::reconciler::package_version_drift))
    /// must judge exactly the set the presence check judges: a walk back over
    /// `module.packages` would re-report a `(manager, name)` the profile also
    /// declares, under a second row for one package.
    pub min_version: Option<String>,
}

/// A single managed file after the profile and its modules are combined.
///
/// Identity is keyed on [`target`](Self::target): a file is the same managed
/// file regardless of which scope declared it.
#[derive(Debug, Clone, PartialEq)]
pub struct EffectiveFile {
    /// Resolved absolute source path. Profile sources (written relative in
    /// config) are resolved against `config_dir`; module sources are already
    /// absolute and pass through. Consumers can content-check directly without
    /// re-resolving.
    pub source: String,
    /// Target path on the machine. The identity key for a managed file.
    pub target: std::path::PathBuf,
    /// Per-file deployment strategy override, if any.
    pub strategy: Option<crate::config::FileStrategy>,
    /// Unix permission bits to apply after deployment (e.g. `"600"`), if any.
    pub permissions: Option<String>,
    /// Encryption settings carried with the file, if any.
    pub encryption: Option<crate::config::EncryptionSpec>,
    /// Local-only source: skipped where it doesn't exist rather than reported
    /// missing. Always `false` for module files.
    pub private: bool,
    /// Whether the source was fetched from git. Always `false` for profile files.
    pub is_git_source: bool,
    /// Whether the file came from the profile or a specific module.
    pub origin: Origin,
    /// Tera template origin used to render the source: the profile entry's
    /// `origin` for profile files, `None` for module files (module sources carry
    /// no tera origin). Drives content rendering so a profile template compares
    /// against its correctly-rendered bytes.
    pub tera_origin: Option<String>,
    /// Partial-file merge configuration, present exactly when `strategy` is
    /// `Patch`. A consumer checks convergence by evaluating this against the
    /// target rather than comparing it to `source`, which a `Patch` entry does
    /// not have.
    pub patch: Option<crate::config::PatchSpec>,
}

/// Build the effective system-configurator map: start from the profile's system
/// settings, then deep-merge each module's system settings in module order.
///
/// Modules override the profile at leaf level, and a later module overrides an
/// earlier one — consistent with how env and aliases merge.
///
/// Key-ordered, like the [`SystemSettings`] maps it merges: a consumer that
/// ITERATES this map puts its order into a user-visible artifact — the `checks`
/// array of a compliance snapshot, which is content-hashed to decide whether the
/// machine changed, plus that snapshot's `-o json` and its `compliance diff`
/// pairing. A hashed map re-seeds per instance, so two collections in one process
/// would shuffle a machine that never changed.
///
/// The returned [`LayerSources`] is the profile's own, with every key a module
/// folds in claimed for that module and for [`ResolvedModule::origin`], the
/// layer that delivered it, which its file and package rows already record
/// under. The plan, `diff` and `status` name the module as the setting's owner
/// from this claim. The claim
/// runs in the same pass as the fold and in the same order, so a module
/// overriding a layer's leaf takes the claim exactly as it takes the value, and
/// nothing walks the modules a second time to answer the same question. A module
/// with no origin is consumer-local and claims [`LOCAL_LAYER`].
pub fn effective_system_map(
    profile: &MergedProfile,
    modules: &[ResolvedModule],
) -> (SystemSettings, LayerSources) {
    let mut system: SystemSettings = profile.system.clone();
    let mut sources = profile.layer_sources.clone();
    for module in modules {
        let origin = module.origin.as_deref().unwrap_or(LOCAL_LAYER);
        for (key, value) in &module.system {
            crate::deep_merge_yaml(
                system.entry(key.clone()).or_insert(serde_yaml::Value::Null),
                value,
            );
            sources.claim_system(origin, Some(&module.name), key, value);
        }
    }
    (system, sources)
}

/// The stricter of two declared floors: `None` loses to `Some`, and between two
/// floors the winner is the one the OTHER does not satisfy.
///
/// With `mgr` in hand the family owns the whole question, both halves of it.
/// Two floors it can read are compared by its own comparator — an apt epoch
/// `1:2.30` loses to `9.0` because `dpkg`'s upstream part of the first is
/// `2.30`. One it cannot read WINS, whichever side declared it, and travels to
/// the seam that reports it: `1:2.30` against `>=1.2` must settle on `>=1.2` in
/// both declaration orders, or the malformed floor vanishes with no check error
/// in one of them.
///
/// Without a manager the dedup judges no readability of its own, and the same
/// carry-the-doubt rule falls to the shared parser
/// ([`declared_floor_parses`](crate::declared_floor_parses)): comparing an
/// unparseable floor here would answer `false` for the parse rather than for
/// the constraint, and the readable floor would quietly outrank a declaration
/// that — claimed alone by one module — is a check error the reader must see.
///
/// Every answer is the same in both argument orders. Neither floor being
/// stricter is an ordinary outcome: `1.85` and `1.85.0` are
/// one floor spelled twice, and two floors nothing can read are two typos.
/// Keeping the CLAIMED one there hands the survivor to whichever module the
/// resolution happened to reach first, and the spelling that survives is the
/// one the plan carries, the provision asks for and every refusal prints.
pub(crate) fn stricter_floor(
    claimed: &Option<String>,
    candidate: &Option<String>,
    mgr: Option<&dyn crate::providers::PackageManager>,
) -> Option<String> {
    match (claimed, candidate) {
        (_, None) => claimed.clone(),
        (None, Some(_)) => candidate.clone(),
        (Some(a), Some(b)) => Some(stricter_of(a, b, mgr).to_string()),
    }
}

/// [`stricter_floor`]'s answer for two floors that are both declared.
fn stricter_of<'a>(
    a: &'a str,
    b: &'a str,
    mgr: Option<&dyn crate::providers::PackageManager>,
) -> &'a str {
    let readable = |floor: &str| match mgr {
        Some(m) => m.floor_comparable(floor),
        None => crate::declared_floor_parses(floor),
    };
    match (readable(a), readable(b)) {
        (false, true) => return a,
        (true, false) => return b,
        (false, false) => return first_by_spelling(a, b),
        (true, true) => {}
    }
    let meets = |x: &str, y: &str| match mgr {
        // A comparator that failed to spawn (FreeBSD `pkg version -t`) answered
        // nothing, so the shared comparator stands in and neither side wins
        // on a transient failure.
        Some(m) => m
            .version_meets_minimum_checked(x, y)
            .unwrap_or_else(|_| crate::version_meets_floor(x, y)),
        None => crate::version_meets_floor(x, y),
    };
    match (meets(a, b), meets(b, a)) {
        (true, false) => a,
        (false, true) => b,
        _ => first_by_spelling(a, b),
    }
}

/// The survivor where neither floor is stricter: the earlier spelling, so the
/// dedup answers one way whatever order the two declarations arrived in.
fn first_by_spelling<'a>(a: &'a str, b: &'a str) -> &'a str {
    if a <= b { a } else { b }
}

/// Build the effective desired package set: the profile's packages combined with
/// every module's packages, cross-scope deduplicated by the shared
/// [`PackageClaim`] rules (a `(manager, name)` declared in both a module and the
/// profile, or in two modules, appears once).
///
/// Module installs win over profile duplicates, and among modules the earlier
/// one wins. Custom inline `script` "packages" are never deduplicated — two
/// same-named scripts may differ and both are kept. Each surviving entry carries
/// its origin so a consumer can attribute it to the profile or a module.
///
/// The result lists every *configured* manager's packages and is host-agnostic;
/// callers intersect it with registry availability (see the module docs).
///
/// `managers` is [`crate::providers::ProviderRegistry::manager_map`], supplied by
/// every caller that holds a registry: it is read only to settle a `minVersion`
/// dedup in the owning family's grammar. A caller with
/// no registry in hand passes `None` and gets the manager-agnostic rule.
pub fn effective_desired_packages(
    profile: &MergedProfile,
    modules: &[ResolvedModule],
    managers: Option<&std::collections::HashMap<String, &dyn crate::providers::PackageManager>>,
) -> Vec<EffectivePackage> {
    // Drive the shared claiming primitive directly so the rules (module wins,
    // earlier-module wins, `script` exempt) stay in one implementation without
    // reconstructing the reconciler's Action shapes.
    let mut claim = PackageClaim::new();
    let mut packages = Vec::new();

    for module in modules {
        for pkg in &module.packages {
            if claim.claim_module(&pkg.manager, &pkg.resolved_name) {
                packages.push(EffectivePackage {
                    manager: pkg.manager.clone(),
                    name: pkg.resolved_name.clone(),
                    origin: Origin::Module(module.name.clone()),
                    min_version: pkg.min_version.clone(),
                });
            } else if let Some(claimed) = packages
                .iter_mut()
                .find(|e| e.manager == pkg.manager && e.name == pkg.resolved_name)
            {
                // "Earlier module wins" settles WHO installs the package; a
                // floor is a CONSTRAINT, and the planner enforces every
                // module's own (`plan_modules` walks each module's packages
                // through `package_survives_elision`). The strictest one
                // therefore survives the dedup, or the live check would be
                // blind to a floor the apply still acts on.
                claimed.min_version = stricter_floor(
                    &claimed.min_version,
                    &pkg.min_version,
                    managers.and_then(|m| m.get(&pkg.manager)).copied(),
                );
            }
        }
    }

    for manager in profile.packages.manager_names() {
        for name in desired_packages_for_spec(&manager, &profile.packages) {
            if !claim.is_claimed(&manager, &name) {
                packages.push(EffectivePackage {
                    manager: manager.clone(),
                    name,
                    // `spec.packages` entries are bare names: only a module
                    // entry carries a `minVersion`.
                    min_version: None,
                    origin: Origin::Profile,
                });
            }
        }
    }

    packages
}

/// Build the effective managed-file list: every file declared by the profile
/// (`spec.files.managed`) followed by every file each module deploys, each
/// tagged with its origin so a consumer can build a stable resource id.
///
/// Profile sources are resolved against `config_dir` so [`EffectiveFile::source`]
/// is always an absolute path a consumer can content-check without re-resolving;
/// module sources are already absolute and pass through. A profile source that
/// fails traversal validation is kept as its raw relative string rather than
/// dropped, so the file still appears (a downstream content check then reports it
/// as a missing/unresolvable source rather than silently hiding the entry).
pub fn effective_files(
    profile: &MergedProfile,
    modules: &[ResolvedModule],
    config_dir: &Path,
) -> Vec<EffectiveFile> {
    let mut files = Vec::new();

    for spec in &profile.files.managed {
        files.push(profile_file(spec, config_dir));
    }

    for module in modules {
        for file in &module.files {
            files.push(EffectiveFile {
                source: to_posix_string(&file.source),
                target: file.target.clone(),
                strategy: file.strategy,
                permissions: file.permissions.clone(),
                encryption: file.encryption.clone(),
                private: false,
                is_git_source: file.is_git_source,
                origin: Origin::Module(module.name.clone()),
                tera_origin: None,
                patch: file.patch.clone(),
            });
        }
    }

    files
}

/// Every effective file's RESOLVED deployment strategy, keyed by its expanded
/// target, with the profile-wide default carried alongside for a target the map
/// does not name.
///
/// The lookup a drift READER and the unmanaged-file SWEEP both need: a finding
/// (or a plan action) carries the path it was taken at and nothing else, while
/// whether an unmanaged target is a conflict at all turns on the strategy the
/// entry declares — a `Patch` entry merges into the target's own bytes, so its
/// target is nobody's stranger. The default is applied HERE rather than at each
/// consumer, because three consumers resolving it separately is how one of them
/// read a strategy-less entry as `Symlink` under a global `fileStrategy: Patch`
/// and prompted about a file the other two adopted in place.
#[derive(Default)]
pub struct FileStrategies {
    by_target: std::collections::HashMap<std::path::PathBuf, crate::config::FileStrategy>,
    default: crate::config::FileStrategy,
}

impl FileStrategies {
    /// The resolved strategy for `target`; the profile-wide default when the
    /// map does not name it.
    #[must_use]
    pub fn for_target(&self, target: &Path) -> crate::config::FileStrategy {
        self.by_target.get(target).copied().unwrap_or(self.default)
    }

    /// [`Self::for_target`] for a caller that must also know whether the
    /// effective state still DECLARES the target at all: `None` for a target
    /// no entry names, where the blanket lookup would answer the profile-wide
    /// default about a file the resolution cannot speak for — a recorded row
    /// outliving its declaration renders an absent cell, never a guess.
    #[must_use]
    pub fn for_declared_target(&self, target: &Path) -> Option<crate::config::FileStrategy> {
        self.by_target.get(target).copied()
    }

    /// The strategy of one entry that declares `declared`. A caller holding the
    /// entry asks this, since a file deployed whole can be patched as well and
    /// [`Self::for_target`] answers for the first of the two.
    #[must_use]
    pub fn for_entry(
        &self,
        declared: Option<crate::config::FileStrategy>,
    ) -> crate::config::FileStrategy {
        declared.unwrap_or(self.default)
    }

    /// [`Self::for_entry`] of a file a module declares.
    #[must_use]
    pub fn for_module_file(
        &self,
        file: &crate::modules::ResolvedFile,
    ) -> crate::config::FileStrategy {
        self.for_entry(file.strategy)
    }

    /// [`Self::for_entry`] of a file from [`effective_files`].
    #[must_use]
    pub fn for_effective_file(&self, file: &EffectiveFile) -> crate::config::FileStrategy {
        self.for_entry(file.strategy)
    }

    /// An empty map over `default`, for a caller with no composed profile to
    /// derive one from.
    #[must_use]
    pub fn with_default(default: crate::config::FileStrategy) -> Self {
        Self {
            by_target: std::collections::HashMap::new(),
            default,
        }
    }
}

/// Build the [`FileStrategies`] lookup from effective state, so a
/// module-contributed file is as visible in it as a profile one. The FIRST
/// declaration of a target wins, matching [`effective_files`]'s order: profile
/// entries precede module ones.
///
/// # Errors
///
/// [`ConfigError::PathHomeUnresolved`](crate::errors::ConfigError::PathHomeUnresolved)
/// for a `~` target no home directory resolves.
pub fn effective_file_strategies(
    profile: &MergedProfile,
    modules: &[ResolvedModule],
    config_dir: &Path,
    default: crate::config::FileStrategy,
) -> crate::errors::Result<FileStrategies> {
    let mut by_target = std::collections::HashMap::new();
    for file in effective_files(profile, modules, config_dir) {
        by_target
            .entry(crate::expand_tilde(&file.target, crate::FILE_TARGET_ROLE)?)
            .or_insert(file.strategy.unwrap_or(default));
    }
    Ok(FileStrategies { by_target, default })
}

fn profile_file(spec: &ManagedFileSpec, config_dir: &Path) -> EffectiveFile {
    let resolved_source = crate::resolve_relative_path(Path::new(&spec.source), config_dir)
        .map_or_else(|_| spec.source.clone(), |p| to_posix_string(&p));
    EffectiveFile {
        source: resolved_source,
        target: spec.target.clone(),
        strategy: spec.strategy,
        permissions: spec.permissions.clone(),
        encryption: spec.encryption.clone(),
        private: spec.private,
        is_git_source: false,
        origin: Origin::Profile,
        tera_origin: spec.origin.clone(),
        patch: spec.patch.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        EncryptionMode, EncryptionSpec, FileStrategy, FilesSpec, ManagedFileSpec, PackagesSpec,
    };
    use crate::modules::{ResolvedFile, ResolvedModule, ResolvedPackage};
    use std::path::PathBuf;

    fn empty_profile() -> MergedProfile {
        MergedProfile {
            target_limits: Default::default(),
            left_out: None,
            skipped_sources: Vec::new(),
            loaded_sources: Vec::new(),
            source_env: Default::default(),
            modules: Vec::new(),
            env: Vec::new(),
            env_scope: crate::config::EnvScope::All,
            aliases: Vec::new(),
            packages: PackagesSpec::default(),
            files: FilesSpec::default(),
            system: crate::config::SystemSettings::new(),
            secrets: Vec::new(),
            scripts: crate::config::ScriptSpec::default(),
            backups: Vec::new(),
            entry_owners: crate::config::EntryOwners::default(),
            layer_sources: crate::config::LayerSources::default(),
        }
    }

    fn module(name: &str) -> ResolvedModule {
        ResolvedModule {
            held_managers: Vec::new(),
            floor_bootstraps: Vec::new(),
            dep_pulled: false,
            name: name.to_string(),
            packages: Vec::new(),
            files: Vec::new(),
            env: Vec::new(),
            aliases: Vec::new(),
            system: crate::config::SystemSettings::new(),
            pre_apply_scripts: Vec::new(),
            post_apply_scripts: Vec::new(),
            pre_reconcile_scripts: Vec::new(),
            post_reconcile_scripts: Vec::new(),
            on_change_scripts: Vec::new(),
            on_drift_scripts: Vec::new(),
            depends: Vec::new(),
            dir: PathBuf::from("/tmp/module"),
            platform_skip_reason: None,
            origin: None,
            limits: None,
        }
    }

    fn pkg(manager: &str, name: &str) -> ResolvedPackage {
        ResolvedPackage {
            canonical_name: name.to_string(),
            resolved_name: name.to_string(),
            manager: manager.to_string(),
            manager_declared: false,
            version: None,
            script: None,
            creates: None,
            only_if: None,
            unless: None,
            min_version: None,
        }
    }

    fn yaml(value: &str) -> serde_yaml::Value {
        serde_yaml::from_str(value).expect("valid yaml fixture")
    }

    // --- stricter_floor --------------------------------------------------

    #[test]
    fn a_failed_floor_comparator_falls_to_the_order_independent_shared_comparator() {
        let mgr = crate::test_helpers::MockPackageManager::new("pkg").failing_version_comparisons();
        let a = Some("1.2".to_string());
        let b = Some("1.9".to_string());

        let forward = stricter_floor(&a, &b, Some(&mgr));
        let backward = stricter_floor(&b, &a, Some(&mgr));

        assert_eq!(forward, Some("1.9".to_string()));
        assert_eq!(backward, Some("1.9".to_string()));
    }

    #[test]
    fn a_working_floor_comparator_is_still_asked_before_any_fallback() {
        let mgr = crate::test_helpers::MockPackageManager::new("pkg");
        let a = Some("1.2".to_string());
        let b = Some("1.9".to_string());

        assert_eq!(stricter_floor(&a, &b, Some(&mgr)), Some("1.9".to_string()));
        assert_eq!(stricter_floor(&b, &a, Some(&mgr)), Some("1.9".to_string()));
    }

    /// Two modules flooring one package at the same version have written one
    /// floor twice, and the survivor is what every live check compares against
    /// and prints. Keeping whichever arrived first hands that spelling to the
    /// order the resolution happened to read the modules in, so the same two
    /// declarations answer two ways; the earlier spelling answers one way.
    #[test]
    fn two_spellings_of_one_floor_dedup_to_the_same_survivor_in_both_orders() {
        let mgr = crate::test_helpers::MockPackageManager::new("brew");
        let map: std::collections::HashMap<String, &dyn crate::providers::PackageManager> = [(
            "brew".to_string(),
            &mgr as &dyn crate::providers::PackageManager,
        )]
        .into_iter()
        .collect();

        for (first, second, kept) in [
            ("1.85", "v1.85", "1.85"),
            ("1.85", "1.85.0", "1.85"),
            ("v1.85", "1.85.0", "1.85.0"),
        ] {
            // Both readings of the dedup: the one a caller holding a registry
            // makes, and the manager-agnostic one every other caller makes.
            for managers in [None, Some(&map)] {
                let forward = deduped_floor(first, second, managers);
                let backward = deduped_floor(second, first, managers);

                assert_eq!(
                    forward.as_deref(),
                    Some(kept),
                    "({first}, {second}) keeps {kept}"
                );
                assert_eq!(
                    backward, forward,
                    "({second}, {first}) answers as ({first}, {second})"
                );
            }
        }
    }

    /// The floor surviving the dedup of two modules declaring one package.
    fn deduped_floor(
        first: &str,
        second: &str,
        managers: Option<&std::collections::HashMap<String, &dyn crate::providers::PackageManager>>,
    ) -> Option<String> {
        let floored = |name: &str, floor: &str| {
            let mut module = module(name);
            let mut entry = pkg("brew", "ripgrep");
            entry.min_version = Some(floor.to_string());
            module.packages = vec![entry];
            module
        };
        let modules = [floored("a", first), floored("b", second)];

        let packages = effective_desired_packages(&empty_profile(), &modules, managers);

        assert_eq!(packages.len(), 1, "one package survives the dedup");
        packages[0].min_version.clone()
    }

    // --- effective_system_map ------------------------------------------------

    #[test]
    fn system_map_profile_only() {
        let mut profile = empty_profile();
        profile.system.insert("shell".into(), yaml("default: zsh"));

        let (map, _) = effective_system_map(&profile, &[]);

        assert_eq!(map.get("shell"), Some(&yaml("default: zsh")));
    }

    #[test]
    fn system_map_module_only() {
        let profile = empty_profile();
        let mut m = module("dev");
        m.system.insert("sysctl".into(), yaml("vm.swappiness: 10"));

        let (map, _) = effective_system_map(&profile, &[m]);

        assert_eq!(map.get("sysctl"), Some(&yaml("vm.swappiness: 10")));
    }

    #[test]
    fn system_map_module_overrides_profile_leaf() {
        let mut profile = empty_profile();
        profile
            .system
            .insert("shell".into(), yaml("default: bash\npath: /usr/bin"));
        let mut m = module("dev");
        m.system.insert("shell".into(), yaml("default: zsh"));

        let (map, _) = effective_system_map(&profile, &[m]);

        // Module wins at the overlapping leaf; non-overlapping profile leaf survives.
        assert_eq!(
            map.get("shell"),
            Some(&yaml("default: zsh\npath: /usr/bin"))
        );
    }

    #[test]
    fn system_map_later_module_overrides_earlier_module_leaf() {
        let mut profile = empty_profile();
        profile.system.insert("shell".into(), yaml("default: bash"));
        let mut a = module("a");
        a.system.insert("shell".into(), yaml("default: zsh\nx: 1"));
        let mut b = module("b");
        b.system.insert("shell".into(), yaml("default: fish"));

        let (map, _) = effective_system_map(&profile, &[a, b]);

        // Three-way ordering: profile < module a < module b. The later module
        // wins at the overlapping leaf; the earlier module's non-overlapping
        // leaf survives.
        assert_eq!(map.get("shell"), Some(&yaml("default: fish\nx: 1")));
    }

    // --- effective_desired_packages ------------------------------------------

    #[test]
    fn packages_profile_only() {
        let mut profile = empty_profile();
        profile.packages.dnf = vec!["ripgrep".into(), "fd".into()];

        let pkgs = effective_desired_packages(&profile, &[], None);

        assert_eq!(pkgs.len(), 2);
        assert!(pkgs.iter().all(|p| p.manager == "dnf"));
        assert!(pkgs.iter().all(|p| p.origin == Origin::Profile));
        assert!(pkgs.iter().any(|p| p.name == "ripgrep"));
        assert!(pkgs.iter().any(|p| p.name == "fd"));
    }

    #[test]
    fn packages_module_only() {
        let profile = empty_profile();
        let mut m = module("dev");
        m.packages = vec![pkg("cargo", "ripgrep")];

        let pkgs = effective_desired_packages(&profile, &[m], None);

        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].manager, "cargo");
        assert_eq!(pkgs[0].name, "ripgrep");
        assert_eq!(pkgs[0].origin, Origin::Module("dev".into()));
    }

    #[test]
    fn packages_duplicate_deduped_module_wins() {
        let mut profile = empty_profile();
        profile.packages.dnf = vec!["ripgrep".into()];
        let mut m = module("dev");
        m.packages = vec![pkg("dnf", "ripgrep")];

        let pkgs = effective_desired_packages(&profile, &[m], None);

        // Same (manager, name) in both: one entry, attributed to the module.
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].manager, "dnf");
        assert_eq!(pkgs[0].name, "ripgrep");
        assert_eq!(pkgs[0].origin, Origin::Module("dev".into()));
    }

    #[test]
    fn packages_different_managers_kept_separate() {
        let mut profile = empty_profile();
        profile.packages.dnf = vec!["ripgrep".into()];
        let mut m = module("dev");
        m.packages = vec![pkg("cargo", "ripgrep")];

        let pkgs = effective_desired_packages(&profile, &[m], None);

        // Same name, different manager: both kept.
        assert_eq!(pkgs.len(), 2);
        assert!(
            pkgs.iter()
                .any(|p| p.manager == "cargo" && p.origin == Origin::Module("dev".into()))
        );
        assert!(
            pkgs.iter()
                .any(|p| p.manager == "dnf" && p.origin == Origin::Profile)
        );
    }

    #[test]
    fn packages_script_manager_duplicates_both_survive() {
        let profile = empty_profile();
        let mut a = module("a");
        a.packages = vec![pkg("script", "setup")];
        let mut b = module("b");
        b.packages = vec![pkg("script", "setup")];

        let pkgs = effective_desired_packages(&profile, &[a, b], None);

        // script is exempt from dedup: both same-named scripts survive, each
        // attributed to its own module.
        assert_eq!(pkgs.len(), 2);
        assert!(
            pkgs.iter()
                .all(|p| p.manager == "script" && p.name == "setup")
        );
        assert!(pkgs.iter().any(|p| p.origin == Origin::Module("a".into())));
        assert!(pkgs.iter().any(|p| p.origin == Origin::Module("b".into())));
    }

    #[test]
    fn packages_module_vs_module_earlier_wins() {
        let profile = empty_profile();
        let mut a = module("a");
        a.packages = vec![pkg("brew", "fd")];
        let mut b = module("b");
        b.packages = vec![pkg("brew", "fd")];

        let pkgs = effective_desired_packages(&profile, &[a, b], None);

        // Same (manager, name) in two modules: one entry, attributed to the
        // earlier module in slice order.
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].manager, "brew");
        assert_eq!(pkgs[0].name, "fd");
        assert_eq!(pkgs[0].origin, Origin::Module("a".into()));
    }

    // --- effective_files -----------------------------------------------------

    fn managed(source: &str, target: &str) -> ManagedFileSpec {
        ManagedFileSpec {
            patch: None,
            source: source.to_string(),
            target: PathBuf::from(target),
            strategy: Some(FileStrategy::Copy),
            private: false,
            origin: None,
            encryption: Some(EncryptionSpec {
                backend: "sops".into(),
                mode: EncryptionMode::InRepo,
            }),
            permissions: Some("600".into()),
        }
    }

    fn resolved_file(source: &str, target: &str) -> ResolvedFile {
        ResolvedFile {
            source: PathBuf::from(source),
            target: PathBuf::from(target),
            is_git_source: true,
            strategy: Some(FileStrategy::Symlink),
            encryption: None,
            permissions: Some("644".into()),
            patch: None,
        }
    }

    #[test]
    fn files_profile_only() {
        let mut profile = empty_profile();
        let mut spec = managed("dot/gitconfig", "~/.gitconfig");
        spec.private = true;
        spec.origin = Some("local".into());
        profile.files.managed = vec![spec];

        let config_dir = PathBuf::from("/cfg");
        let files = effective_files(&profile, &[], &config_dir);

        assert_eq!(files.len(), 1);
        // Profile source resolved against config_dir to an absolute path.
        assert_eq!(files[0].source, "/cfg/dot/gitconfig");
        assert_eq!(files[0].target, PathBuf::from("~/.gitconfig"));
        assert_eq!(files[0].strategy, Some(FileStrategy::Copy));
        assert_eq!(files[0].permissions.as_deref(), Some("600"));
        assert!(files[0].encryption.is_some());
        // Profile carries `private`; git-source is never set for profile files.
        assert!(files[0].private);
        assert!(!files[0].is_git_source);
        assert_eq!(files[0].origin, Origin::Profile);
        // Profile files carry the tera origin from the spec.
        assert_eq!(files[0].tera_origin.as_deref(), Some("local"));
    }

    #[test]
    fn files_module_only() {
        let profile = empty_profile();
        let mut m = module("dev");
        m.files = vec![resolved_file("/cache/vimrc", "~/.vimrc")];

        let files = effective_files(&profile, &[m], Path::new("/cfg"));

        assert_eq!(files.len(), 1);
        assert_eq!(files[0].source, "/cache/vimrc");
        assert_eq!(files[0].target, PathBuf::from("~/.vimrc"));
        assert_eq!(files[0].strategy, Some(FileStrategy::Symlink));
        assert_eq!(files[0].permissions.as_deref(), Some("644"));
        // Module carries `is_git_source`; `private` is never set for module files.
        assert!(files[0].is_git_source);
        assert!(!files[0].private);
        assert_eq!(files[0].origin, Origin::Module("dev".into()));
        // Module files carry no tera origin.
        assert_eq!(files[0].tera_origin, None);
    }

    #[test]
    fn files_profile_and_module_combined() {
        let mut profile = empty_profile();
        profile.files.managed = vec![managed("dot/gitconfig", "~/.gitconfig")];
        let mut m = module("dev");
        m.files = vec![resolved_file("/cache/vimrc", "~/.vimrc")];

        let files = effective_files(&profile, &[m], Path::new("/cfg"));

        assert_eq!(files.len(), 2);
        assert_eq!(files[0].origin, Origin::Profile);
        assert_eq!(files[1].origin, Origin::Module("dev".into()));
    }

    /// The default is applied ONCE, inside the lookup. Three consumers each
    /// running `strategy.unwrap_or(default)` themselves is how `cfgd diff` and
    /// the apply-time conflict sweep came to disagree about whether a
    /// strategy-less entry under a global `fileStrategy: patch` was a conflict
    /// at all — a `Patch` target is adopted in place and is never one.
    #[test]
    fn a_strategy_less_entry_resolves_to_the_profile_wide_default() {
        let mut profile = empty_profile();
        let mut bare = managed("dot/gitconfig", "/home/u/.gitconfig");
        bare.strategy = None;
        profile.files.managed = vec![bare, managed("dot/npmrc", "/home/u/.npmrc")];
        let mut m = module("dev");
        let mut bare_module = resolved_file("/cache/vimrc", "/home/u/.vimrc");
        bare_module.strategy = None;
        m.files = vec![bare_module];

        let strategies =
            effective_file_strategies(&profile, &[m], Path::new("/cfg"), FileStrategy::Patch)
                .unwrap();

        assert_eq!(
            strategies.for_target(Path::new("/home/u/.gitconfig")),
            FileStrategy::Patch,
            "a profile entry declaring no strategy takes the global default"
        );
        assert_eq!(
            strategies.for_target(Path::new("/home/u/.vimrc")),
            FileStrategy::Patch,
            "a module entry declaring no strategy takes the same default"
        );
        assert_eq!(
            strategies.for_target(Path::new("/home/u/.npmrc")),
            FileStrategy::Copy,
            "a declared strategy still wins over the default"
        );
        assert_eq!(
            strategies.for_target(Path::new("/home/u/.never-declared")),
            FileStrategy::Patch,
            "a target nothing declares reads the default rather than a wrong answer"
        );
        assert_eq!(
            strategies.for_declared_target(Path::new("/home/u/.gitconfig")),
            Some(FileStrategy::Patch),
            "a declared, strategy-less target still answers through the declared lookup"
        );
        assert_eq!(
            strategies.for_declared_target(Path::new("/home/u/.never-declared")),
            None,
            "the declared lookup refuses a target no entry names"
        );
    }
}
