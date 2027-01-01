use super::*;

use cfgd_core::PathDisplayExt;
use cfgd_core::reconciler::WholeFiles;

// --- Provider registry, daemon hooks, state store ---

/// Extract secret backend name and age key path from config, reading an
/// omitted config or `secrets` block as `secrets: {}` declares it.
pub(in crate::cli) fn secret_backend_from_config(
    cfg: Option<&CfgdConfig>,
) -> (String, Option<PathBuf>) {
    let omitted = cfgd_core::config::ConfigSpec::default();
    let secrets = cfg.map_or(&omitted, |c| &c.spec).secrets_effective();
    let key = secrets.sops.as_ref().and_then(|s| s.age_key.clone());
    (secrets.backend.clone(), key)
}

pub(in crate::cli) fn build_registry() -> ProviderRegistry {
    build_registry_with_config(None)
}

/// DaemonHooks implementation for the workstation binary.
/// Provides concrete provider wiring so cfgd-core's daemon can plan packages/files.
pub(in crate::cli) struct WorkstationDaemonHooks;

/// The hooks `cfgd daemon` runs with, for a test that drives one tick.
#[cfg(any(test, feature = "test-helpers"))]
pub fn workstation_daemon_hooks() -> std::sync::Arc<dyn cfgd_core::daemon::DaemonHooks> {
    std::sync::Arc::new(WorkstationDaemonHooks)
}

/// [`CfgdFileManager::barred_secrets`] over a composed configuration.
pub(in crate::cli) fn barred_secrets(
    config_dir: &std::path::Path,
    strategy: cfgd_core::config::FileStrategy,
    delivered: cfgd_core::source_judge::Delivered<'_>,
) -> Vec<cfgd_core::errors::CfgdError> {
    match CfgdFileManager::new(config_dir, delivered.resolved, strategy) {
        Ok(fm) => fm.barred_secrets(&delivered.resolved.merged),
        Err(e) => vec![e],
    }
}

impl cfgd_core::daemon::DaemonHooks for WorkstationDaemonHooks {
    fn build_registry(&self, config: &CfgdConfig) -> ProviderRegistry {
        build_registry_with_config(Some(config))
    }

    fn plan_files(
        &self,
        config_dir: &std::path::Path,
        resolved: &ResolvedProfile,
    ) -> cfgd_core::errors::Result<Vec<FileAction>> {
        let mut fm = build_compliance_file_manager(config_dir, resolved, None)?;
        // For the refusal alone: this call is handed no store.
        let whole = WholeFiles::of(None, config_dir, fm.default_strategy(), resolved, &[])?;
        fm.set_whole_files(whole);
        fm.plan(&resolved.merged)
    }

    fn plan_files_with_manager(
        &self,
        config_dir: &std::path::Path,
        resolved: &ResolvedProfile,
        whole: WholeFiles,
    ) -> cfgd_core::errors::Result<cfgd_core::daemon::PlannedFiles> {
        let mut fm = build_compliance_file_manager(config_dir, resolved, None)?;
        fm.set_whole_files(whole);
        let actions = fm.plan(&resolved.merged)?;
        Ok((actions, Some(Box::new(fm))))
    }

    fn barred_secrets(
        &self,
        config_dir: &std::path::Path,
        strategy: cfgd_core::config::FileStrategy,
        delivered: cfgd_core::source_judge::Delivered<'_>,
    ) -> Vec<cfgd_core::errors::CfgdError> {
        barred_secrets(config_dir, strategy, delivered)
    }

    fn plan_packages(
        &self,
        profile: &cfgd_core::config::MergedProfile,
        managers: &[&dyn cfgd_core::providers::PackageManager],
        cfgd_installed: &std::collections::HashSet<String>,
        cx: &cfgd_core::providers::PackageContext<'_>,
    ) -> cfgd_core::errors::Result<Vec<cfgd_core::providers::PackageAction>> {
        // The daemon reconcile is a full, unscoped run, so forward the real
        // tracked set: it prunes packages cfgd installed that have left the
        // desired set (the safety invariant bounds it to cfgd-owned packages).
        // Profile-scoped (`&[]`): the daemon adds module packages separately via
        // `reconciler.plan` as `Action::Module`, so this planner stays profile-only.
        packages::plan_packages(profile, &[], managers, cfgd_installed, cx)
    }

    fn plan_packages_observed(
        &self,
        profile: &cfgd_core::config::MergedProfile,
        managers: &[&dyn cfgd_core::providers::PackageManager],
        cfgd_installed: &std::collections::HashSet<String>,
        cx: &cfgd_core::providers::PackageContext<'_>,
    ) -> cfgd_core::errors::Result<(
        Vec<cfgd_core::providers::PackageAction>,
        cfgd_core::reconciler::ActualPackages,
    )> {
        // Same planner as `plan_packages` above, capturing its own
        // installed-state enumeration for the source-decision classification.
        packages::plan_packages_observed(profile, &[], managers, cfgd_installed, cx)
    }

    fn extend_registry_custom_managers(
        &self,
        registry: &mut ProviderRegistry,
        packages: &cfgd_core::config::PackagesSpec,
    ) {
        registry.extend_package_managers(crate::packages::custom_managers(&packages.custom));
    }

    fn build_file_manager(
        &self,
        config_dir: &std::path::Path,
        resolved: &ResolvedProfile,
        whole: WholeFiles,
    ) -> cfgd_core::errors::Result<Option<Box<dyn cfgd_core::providers::FileManager>>> {
        let mut fm = build_compliance_file_manager(config_dir, resolved, None)?;
        fm.set_whole_files(whole);
        Ok(Some(Box::new(fm)))
    }

    fn resolve_manifest_packages(
        &self,
        config_dir: &std::path::Path,
        merged: &mut cfgd_core::config::MergedProfile,
    ) -> cfgd_core::errors::Result<()> {
        crate::packages::resolve_manifest_packages_cached(
            &mut merged.packages,
            &mut merged.layer_sources,
            config_dir,
            &crate::packages::ManifestCache::default(),
        )
    }

    fn prune_orphaned_packages(
        &self,
        orphans: &[cfgd_core::providers::OrphanedPackage],
        cx: &cfgd_core::providers::PackageContext<'_>,
    ) -> Vec<(String, String)> {
        crate::packages::prune_orphaned_packages(orphans, cx)
    }
}

pub(in crate::cli) fn build_registry_with_profile(
    spec: &cfgd_core::config::PackagesSpec,
) -> ProviderRegistry {
    build_registry_with_config_and_packages(None, Some(spec))
}

/// Build a `CfgdFileManager` configured for read-only content comparison.
///
/// Wires the global file strategy and secret backend/providers so templates that
/// reference `${secret:...}` render to the same bytes the apply path would write,
/// making compliance content checks compare against the true desired content.
/// Shared by the compliance/checkin CLI callers and the daemon's compliance hook
/// so every surface content-checks identically.
///
/// Reads the config document `config_dir` holds
/// ([`cfgd_core::config::config_document_in`]), which a `--config` naming
/// another file in that directory leaves where it is. `run` is the CLI
/// caller's [`RunContext`]: when the two paths coincide (the common case —
/// `--config` unset or pointed at the directory's document) the run has
/// already parsed that exact file, so this takes the parse it already holds
/// and reads no bytes a third time, and its deprecations were surfaced once by
/// whoever loaded it. When they differ (a `--config` naming a non-default
/// filename), this reads a genuinely different file whose deprecations nothing
/// else in the invocation would ever surface, so it parses and drains here.
/// The daemon's `WorkstationDaemonHooks::plan_files`/`build_file_manager` call
/// sites pass `None` — they run on every reconcile tick, and draining there would repeat
/// the same notice every interval for the life of the daemon process (the same
/// reasoning documented for the daemon's other per-tick reloads).
pub(in crate::cli) fn build_compliance_file_manager(
    config_dir: &std::path::Path,
    resolved: &ResolvedProfile,
    run: Option<&super::RunContext<'_>>,
) -> cfgd_core::errors::Result<CfgdFileManager> {
    let compliance_config_path = cfgd_core::config::config_document_in(config_dir);
    let mut owned;
    let cfg: &CfgdConfig = match run {
        Some(run) if compliance_config_path == run.cli().config => run.config()?,
        Some(run) => {
            // load-ok: a different document (the compliance config)
            owned = config::load_config(&compliance_config_path)?;
            owned.drain_deprecations(run.printer());
            &owned
        }
        None => {
            // load-ok: a different document (the compliance config)
            owned = config::load_config(&compliance_config_path)?;
            &owned
        }
    };
    let mut fm = CfgdFileManager::new(config_dir, resolved, cfg.spec.file_strategy)?;
    attach_secret_providers(&mut fm, cfg, config_dir);
    Ok(fm)
}

/// Hand a file manager the secret backend and providers `cfg` declares, so a
/// deployed file's `${secret:...}` references resolve.
pub(in crate::cli) fn attach_secret_providers(
    fm: &mut CfgdFileManager,
    cfg: &CfgdConfig,
    config_dir: &std::path::Path,
) {
    let (backend_name, age_key_path) = secret_backend_from_config(Some(cfg));
    fm.set_secret_providers(
        Some(secrets::build_secret_backend(
            &backend_name,
            age_key_path,
            Some(config_dir),
        )),
        secrets::build_secret_providers(),
    );
}

pub(in crate::cli) fn build_registry_with_config(cfg: Option<&CfgdConfig>) -> ProviderRegistry {
    build_registry_with_config_and_packages(cfg, None)
}

/// A configurator whose `apply` reaches state of the host that no test home
/// contains, as the registry holds it: the host's own system paths
/// (`/etc/...`, the running kernel, the system service manager), or a host
/// database (launchd, the Windows Service Control Manager and registry, the
/// macOS defaults, GSettings, Xfconf and KDE stores, the login shell, the
/// loaded AppArmor profiles, the GnuPG keyring, the global git config). Only
/// `sshKeys`, which writes under the home `home_dir` answers, is confined to a
/// test's home and registered as it is.
///
/// A shipped build registers it unchanged. A test build, the unit tests and
/// the integration tests' `cfgd` binary alike (both compile with
/// `test-helpers`), registers it behind [`RefusesHostApply`], so no test that
/// drives a verb through the registry can rewrite the host it runs on: a test
/// that means to apply one builds it through its `under_root` constructor, or
/// directly with a stand-in behind the tool's seam.
fn host_state<C: cfgd_core::providers::SystemConfigurator + 'static>(
    configurator: C,
) -> Box<dyn cfgd_core::providers::SystemConfigurator> {
    #[cfg(any(test, feature = "test-helpers"))]
    return Box::new(RefusesHostApply(Box::new(configurator)));
    #[cfg(not(any(test, feature = "test-helpers")))]
    Box::new(configurator)
}

/// A host-state configurator in a test build, one that writes the host's own
/// system paths or a host database ([`host_state`]): every read answers as
/// the configurator does, and `apply` refuses before it writes anything.
#[cfg(any(test, feature = "test-helpers"))]
pub(crate) struct RefusesHostApply(Box<dyn cfgd_core::providers::SystemConfigurator>);

#[cfg(any(test, feature = "test-helpers"))]
impl cfgd_core::providers::SystemConfigurator for RefusesHostApply {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn is_available(&self) -> bool {
        self.0.is_available()
    }

    fn required_tool(&self) -> Option<&'static str> {
        self.0.required_tool()
    }

    fn current_state(&self) -> cfgd_core::errors::Result<serde_yaml::Value> {
        self.0.current_state()
    }

    fn diff(
        &self,
        desired: &serde_yaml::Value,
    ) -> cfgd_core::errors::Result<Vec<cfgd_core::providers::SystemDrift>> {
        self.0.diff(desired)
    }

    fn home_refusal(&self, desired: &serde_yaml::Value) -> Option<cfgd_core::errors::ConfigError> {
        self.0.home_refusal(desired)
    }

    fn deployed_files(
        &self,
        desired: &serde_yaml::Value,
    ) -> cfgd_core::errors::Result<Vec<std::path::PathBuf>> {
        self.0.deployed_files(desired)
    }

    fn environment_files(
        &self,
        desired: &serde_yaml::Value,
    ) -> cfgd_core::errors::Result<Vec<std::path::PathBuf>> {
        self.0.environment_files(desired)
    }

    fn changes_environment_files_alone(&self) -> bool {
        self.0.changes_environment_files_alone()
    }

    fn apply(
        &self,
        _desired: &serde_yaml::Value,
        _cx: &cfgd_core::providers::SystemContext<'_>,
    ) -> cfgd_core::errors::Result<()> {
        Err(cfgd_core::errors::CfgdError::Io(std::io::Error::other(
            format!(
                "a test build refuses to apply `{}` to this host's own system paths or databases",
                self.0.name()
            ),
        )))
    }

    fn set_config_dir(&mut self, config_dir: &std::path::Path) {
        self.0.set_config_dir(config_dir);
    }
}

pub(in crate::cli) fn build_registry_with_config_and_packages(
    cfg: Option<&CfgdConfig>,
    packages: Option<&cfgd_core::config::PackagesSpec>,
) -> ProviderRegistry {
    let mut registry = ProviderRegistry::new();
    registry.set_package_managers(package_managers_for_registry());

    // Every configurator cfgd ships, registered on every host: `is_available()`
    // is the ONE answer to "can this host run it", and every consumer filters
    // through `available_system_configurators`. A platform or tool probe here
    // answers a different question in the same breath, and the reader pays for
    // the difference: an unregistered key gets `plan`'s "no configurator
    // registered for '<key>'" with `unknown: true` — cfgd claiming it has never
    // heard of `windowsRegistry` — instead of the "'<key>' is not available on
    // this host" refusal the configurator itself states. `gpgKeys` also reads
    // `CFGD_GPG_BIN` in its own `is_available`, so a probe here dropped it
    // before its seam was ever consulted.
    use crate::system::*;

    registry.add_system_configurator(host_state(ShellConfigurator));
    registry.add_system_configurator(host_state(MacosDefaultsConfigurator));
    registry.add_system_configurator(host_state(LaunchAgentConfigurator));
    registry.add_system_configurator(host_state(SystemdUnitConfigurator::default()));
    registry.add_system_configurator(host_state(GsettingsConfigurator));
    registry.add_system_configurator(host_state(KdeConfigConfigurator));
    registry.add_system_configurator(host_state(XfconfConfigurator));
    registry.add_system_configurator(host_state(EnvironmentConfigurator::default()));
    registry.add_system_configurator(host_state(WindowsRegistryConfigurator));
    registry.add_system_configurator(host_state(WindowsServiceConfigurator));
    registry.add_system_configurator(Box::new(SshKeysConfigurator));
    registry.add_system_configurator(host_state(GpgKeysConfigurator));
    registry.add_system_configurator(host_state(GitConfigurator));
    registry.add_system_configurator(host_state(SysctlConfigurator::default()));
    registry.add_system_configurator(host_state(KernelModuleConfigurator::default()));
    registry.add_system_configurator(host_state(ContainerdConfigurator::default()));
    registry.add_system_configurator(host_state(KubeletConfigurator::default()));
    registry.add_system_configurator(host_state(AppArmorConfigurator));
    registry.add_system_configurator(host_state(SeccompConfigurator::default()));
    registry.add_system_configurator(host_state(CertificateConfigurator::default()));

    // Register secret backend and providers
    let (backend_name, age_key_path) = secret_backend_from_config(cfg);
    registry.secret_backend = Some(secrets::build_secret_backend(
        &backend_name,
        age_key_path,
        None,
    ));
    registry.secret_providers = secrets::build_secret_providers();

    // Set global file strategy from config
    if let Some(cfg) = cfg {
        registry.default_file_strategy = cfg.spec.file_strategy;
    }

    // Extend with custom package managers from profile packages spec
    if let Some(spec) = packages {
        registry.extend_package_managers(packages::custom_managers(&spec.custom));
    }

    registry
}

/// The package-manager set installed into every freshly-built registry.
///
/// Production always returns the real built-in managers. In test builds a
/// thread-local seam (`PackageManagerFactoryGuard`) can substitute a
/// deterministic set so package-resolution tests stay hermetic regardless of
/// which native manager the host has installed — e.g. `winget` is absent on
/// non-interactive Windows CI hosts, which otherwise makes bare-name module
/// packages unresolvable and fails plan/status/diff rendering tests.
#[cfg(not(test))]
fn package_managers_for_registry() -> Vec<Box<dyn cfgd_core::providers::PackageManager>> {
    packages::all_package_managers()
}

#[cfg(test)]
fn package_managers_for_registry() -> Vec<Box<dyn cfgd_core::providers::PackageManager>> {
    PACKAGE_MANAGER_FACTORY.with(|cell| match *cell.borrow() {
        Some(factory) => factory(),
        None => packages::all_package_managers(),
    })
}

/// Factory producing the package-manager set for a freshly-built registry.
#[cfg(test)]
type PackageManagerFactory = fn() -> Vec<Box<dyn cfgd_core::providers::PackageManager>>;

#[cfg(test)]
thread_local! {
    static PACKAGE_MANAGER_FACTORY: std::cell::RefCell<Option<PackageManagerFactory>> =
        const { std::cell::RefCell::new(None) };
}

/// RAII guard (test-only) that overrides the package-manager set for the
/// current thread. On drop the override is cleared, so tests stay isolated even
/// when they run on the same thread. Hold the guard for the whole test body —
/// the registry is rebuilt multiple times per command, so the factory (not a
/// one-shot value) is what gets stored.
#[cfg(test)]
pub(in crate::cli) struct PackageManagerFactoryGuard;

#[cfg(test)]
impl PackageManagerFactoryGuard {
    /// Install a factory producing a deterministic manager set.
    pub(in crate::cli) fn install(factory: PackageManagerFactory) -> Self {
        PACKAGE_MANAGER_FACTORY.with(|cell| *cell.borrow_mut() = Some(factory));
        Self
    }

    /// Install a set where the host's native manager is replaced by an
    /// always-available fake, so modules declaring bare-name packages resolve
    /// on any host. Every other registered manager stays registered under its
    /// own name as a stand-in this host does not have, so no test spawns the
    /// developer's real `npm`, `pipx`, `flatpak` or `go`, each of which writes
    /// logs and caches under the real home.
    pub(in crate::cli) fn hermetic_native() -> Self {
        Self::install(hermetic_managers)
    }

    /// The same set, except the fake native manager also QUOTES a version for
    /// every package it is asked about ([`FAKE_NATIVE_VERSION`]).
    ///
    /// For a test whose subject is the `(version)` suffix a rendered — and
    /// persisted — install action carries, which is only there when the command
    /// filled its resolved modules before planning.
    pub(in crate::cli) fn hermetic_native_quoting_versions() -> Self {
        Self::install(hermetic_managers_quoting_versions)
    }

    /// The hermetic set, plus a fake `brew` that is available and already
    /// reports [`HELD_BY_BREW`] installed while the native fake reports
    /// nothing: the machine a bare module entry naming that tool must be
    /// satisfied on without an install.
    pub(in crate::cli) fn hermetic_native_beside_a_brew_holding_a_tool() -> Self {
        Self::install(hermetic_managers_beside_a_holder)
    }

    /// The hermetic set where the host's native manager offers a `cargo` below
    /// any modern floor and the registered `cargo` manager is absent but
    /// bootstrappable via rustup: the machine a floor bootstrap route is about,
    /// on every runner.
    pub(in crate::cli) fn hermetic_native_below_a_cargo_floor() -> Self {
        Self::install(hermetic_managers_below_a_cargo_floor)
    }

    /// The same machine one run later: rustup has been taken, so `cargo` is
    /// here and its own binary reports [`CARGO_REPORTS_ABOVE_FLOOR`] — above
    /// the floor every listing is still short of.
    pub(in crate::cli) fn hermetic_native_beside_a_cargo_above_the_floor() -> Self {
        Self::install(hermetic_managers_beside_a_held_cargo)
    }
}

/// The version the fake native manager offers for every package it is asked
/// about under the two floor-route sets below. Under the floor
/// `FLOOR_MODULE_YAML` declares, and under every cargo a real host ships, so
/// the refusal is the same sentence on every runner.
#[cfg(test)]
pub(in crate::cli) const NATIVE_OFFERS_CARGO: &str = "1.75";

/// What the fake `cargo` manager's own binary reports once this host holds it.
/// Above `FLOOR_MODULE_YAML`'s floor, which is what makes the entry resolve as
/// held.
#[cfg(test)]
pub(in crate::cli) const CARGO_REPORTS_ABOVE_FLOOR: &str = "1.90.0";

/// The package the fake `brew` of
/// [`PackageManagerFactoryGuard::hermetic_native_beside_a_brew_holding_a_tool`]
/// reports installed. A name no other test shares.
#[cfg(test)]
pub(in crate::cli) const HELD_BY_BREW: &str = "qp5-held-tool";

/// The version [`PackageManagerFactoryGuard::hermetic_native_quoting_versions`]
/// makes the fake native manager offer. In the 9.9.x sentinel range, so it can
/// never collide with a real release stream.
#[cfg(test)]
pub(in crate::cli) const FAKE_NATIVE_VERSION: &str = "9.9.1";

#[cfg(test)]
impl Drop for PackageManagerFactoryGuard {
    fn drop(&mut self) {
        PACKAGE_MANAGER_FACTORY.with(|cell| *cell.borrow_mut() = None);
    }
}

#[cfg(test)]
fn hermetic_managers() -> Vec<Box<dyn cfgd_core::providers::PackageManager>> {
    hermetic_managers_with(None)
}

#[cfg(test)]
fn hermetic_managers_quoting_versions() -> Vec<Box<dyn cfgd_core::providers::PackageManager>> {
    hermetic_managers_with(Some(FAKE_NATIVE_VERSION))
}

#[cfg(test)]
fn hermetic_managers_beside_a_holder() -> Vec<Box<dyn cfgd_core::providers::PackageManager>> {
    let mut managers: Vec<Box<dyn cfgd_core::providers::PackageManager>> =
        hermetic_managers_with(None)
            .into_iter()
            .filter(|m| m.name() != "brew")
            .collect();
    managers.push(Box::new(FakeNativeManager {
        name: "brew".to_string(),
        version: None,
        installed: &[HELD_BY_BREW],
        available: true,
        tool_version: None,
        bootstrap_via: None,
    }));
    managers
}

/// The registered `cargo` manager is REPLACED and stays registered: a floor
/// route is looked up BY NAME in the registry's `manager_map`, which holds
/// every registered manager whether or not this host has it.
#[cfg(test)]
fn hermetic_managers_below_a_cargo_floor() -> Vec<Box<dyn cfgd_core::providers::PackageManager>> {
    hermetic_managers_with_cargo(FakeNativeManager {
        name: "cargo".to_string(),
        version: None,
        installed: &[],
        available: false,
        tool_version: None,
        bootstrap_via: Some("rustup"),
    })
}

#[cfg(test)]
fn hermetic_managers_beside_a_held_cargo() -> Vec<Box<dyn cfgd_core::providers::PackageManager>> {
    hermetic_managers_with_cargo(FakeNativeManager {
        name: "cargo".to_string(),
        version: None,
        installed: &[],
        available: true,
        tool_version: Some(CARGO_REPORTS_ABOVE_FLOOR),
        bootstrap_via: None,
    })
}

#[cfg(test)]
fn hermetic_managers_with_cargo(
    cargo: FakeNativeManager,
) -> Vec<Box<dyn cfgd_core::providers::PackageManager>> {
    let mut managers: Vec<Box<dyn cfgd_core::providers::PackageManager>> =
        hermetic_managers_with(Some(NATIVE_OFFERS_CARGO))
            .into_iter()
            .filter(|m| m.name() != "cargo")
            .collect();
    managers.push(Box::new(cargo));
    managers
}

#[cfg(test)]
fn hermetic_managers_with(
    version: Option<&'static str>,
) -> Vec<Box<dyn cfgd_core::providers::PackageManager>> {
    let native = cfgd_core::platform::Platform::detect()
        .native_manager()
        .to_string();
    let mut managers: Vec<Box<dyn cfgd_core::providers::PackageManager>> =
        packages::all_package_managers()
            .into_iter()
            .filter(|m| m.name() != native)
            .map(|m| -> Box<dyn cfgd_core::providers::PackageManager> {
                Box::new(FakeNativeManager {
                    name: m.name().to_string(),
                    version: None,
                    installed: &[],
                    available: false,
                    tool_version: None,
                    bootstrap_via: None,
                })
            })
            .collect();
    managers.push(Box::new(FakeNativeManager {
        name: native,
        version,
        installed: &[],
        available: true,
        tool_version: None,
        bootstrap_via: None,
    }));
    managers
}

/// Always-available stand-in for the host's native package manager. Resolves
/// bare-name packages so plan/status/diff tests never depend on a real manager
/// being installed; every mutating method is a no-op (tests assert on plan
/// output, not on installs).
#[cfg(test)]
struct FakeNativeManager {
    name: String,
    /// What it answers `available_version` with, for the tests whose subject is
    /// the version a rendered action carries.
    version: Option<&'static str>,
    /// What it reports installed, for the tests whose subject is a bare entry
    /// another manager already holds.
    installed: &'static [&'static str],
    /// Whether the host has this manager. `false` is the absent-but-registered
    /// shape a floor's bootstrap route is offered for; every other fake is
    /// present, which is the whole point of a hermetic native manager.
    available: bool,
    /// What its OWN binary reports, which is what a declared floor on a package
    /// that names this manager is judged against. `None` for a fake nothing
    /// asks that question of.
    tool_version: Option<&'static str>,
    /// The method `bootstrap_plan_given` names, or `None` for a manager
    /// nothing on this host can provision.
    bootstrap_via: Option<&'static str>,
}

#[cfg(test)]
impl cfgd_core::providers::PackageManager for FakeNativeManager {
    fn name(&self) -> &str {
        &self.name
    }
    fn upgrade_verb(&self) -> Option<&'static str> {
        Some("upgrade")
    }
    fn is_available(&self) -> bool {
        self.available
    }
    fn tool_version(&self) -> Option<String> {
        self.tool_version.map(str::to_string)
    }
    fn bootstrap_plan_given(
        &self,
        _delivered: &dyn Fn(&str) -> bool,
    ) -> Option<cfgd_core::providers::BootstrapPlan> {
        self.bootstrap_via
            .map(cfgd_core::providers::BootstrapPlan::new)
    }
    fn bootstrap(
        &self,
        _cx: &cfgd_core::providers::PackageContext<'_>,
    ) -> cfgd_core::errors::Result<()> {
        Ok(())
    }
    fn installed_packages(
        &self,
        _cx: &cfgd_core::providers::PackageContext<'_>,
    ) -> cfgd_core::errors::Result<std::collections::HashSet<String>> {
        Ok(self.installed.iter().map(|p| p.to_string()).collect())
    }
    fn install(
        &self,
        _packages: &[String],
        _cx: &cfgd_core::providers::PackageContext<'_>,
    ) -> cfgd_core::errors::Result<()> {
        Ok(())
    }
    fn uninstall(
        &self,
        _packages: &[String],
        _cx: &cfgd_core::providers::PackageContext<'_>,
    ) -> cfgd_core::errors::Result<()> {
        Ok(())
    }
    fn has_index(&self) -> bool {
        true
    }

    fn refresh_index(
        &self,
        _cx: &cfgd_core::providers::PackageContext<'_>,
    ) -> cfgd_core::errors::Result<()> {
        Ok(())
    }
    fn available_version(&self, _package: &str) -> cfgd_core::errors::Result<Option<String>> {
        Ok(self.version.map(str::to_string))
    }
}

/// Build the cfgd-installed package set (`"<manager>/<package>"` entries) from
/// tracked state, for [`packages::plan_packages`] to bound declarative prune.
/// A package a source `resolved` is missing had a part in is not in it.
pub(in crate::cli) fn cfgd_installed_packages(
    state: &StateStore,
    resolved: &cfgd_core::config::ResolvedProfile,
) -> anyhow::Result<std::collections::HashSet<String>> {
    Ok(state.prunable_package_ids(&resolved.merged.skipped_sources)?)
}

/// Open the run's state store: `--state-dir` verbatim, else the default for
/// the run's `--scope`, through the same [`super::helpers::run_state_dir`]
/// resolution the apply lock takes — so the store a command judges ownership
/// against, the lock that serializes it, and the scope the command claims are
/// always one picture. Opening the USER store from a `--scope system` run was
/// exactly how a system-picture sweep landed in the per-user rows.
pub(in crate::cli) fn open_state_store(
    state_dir: Option<&Path>,
    scope: cfgd_core::Scope,
) -> anyhow::Result<StateStore> {
    let dir = super::helpers::run_state_dir(state_dir, scope)?;
    Ok(StateStore::open_in_dir(&dir)?)
}

/// Whether the run's `state.db` exists, under the directory
/// [`open_state_store`] opens it in. Creates nothing.
pub(in crate::cli) fn state_store_exists(
    state_dir: Option<&Path>,
    scope: cfgd_core::Scope,
) -> anyhow::Result<bool> {
    let dir = super::helpers::run_state_dir(state_dir, scope)?;
    Ok(cfgd_core::state::store_exists(
        &dir.join(cfgd_core::state::STATE_DB_FILENAME),
    )?)
}

/// The run's state store when there is one, for a command that looks up a
/// recorded subject: with none, nothing was recorded, and the refusal of a
/// subject that does not exist leaves no `state.db` behind.
pub(in crate::cli) fn open_existing_state_store(
    state_dir: Option<&Path>,
    scope: cfgd_core::Scope,
) -> anyhow::Result<Option<StateStore>> {
    match state_store_exists(state_dir, scope)? {
        true => open_state_store(state_dir, scope).map(Some),
        false => Ok(None),
    }
}

// --- Secret backend resolution ---

/// Resolve the secret backend from config, check availability, and validate the file exists.
/// Returns a registry whose `secret_backend` is guaranteed `Some`.
pub(in crate::cli) fn resolve_secret_backend(
    run: &RunContext<'_>,
    file: &Path,
) -> anyhow::Result<ProviderRegistry> {
    let cli = run.cli();
    let cfg = if cli.config.exists() {
        Some(run.config()?)
    } else {
        None
    };

    let mut registry = build_registry_with_config(cfg);

    // Rebuild secret backend with config dir so sops can find .sops.yaml
    let cd = config_dir(cli);
    let (backend_name, age_key_path) = secret_backend_from_config(cfg);
    registry.secret_backend = Some(secrets::build_secret_backend(
        &backend_name,
        age_key_path,
        Some(&cd),
    ));

    if !file.exists() {
        return Err(crate::cli::cli_error(
            cfgd_core::to_posix_string(file),
            "not_found",
            format!("File not found: {}", file.posix()),
            serde_json::json!({ "path": cfgd_core::to_posix_string(file) }),
        ));
    }

    match registry.secret_backend {
        Some(ref backend) if !backend.is_available() => {
            return Err(backend_unavailable(
                file,
                format!("{}: not installed", backend.name()),
            ));
        }
        None => return Err(no_secret_backend(file)),
        _ => {}
    }

    Ok(registry)
}

/// Shorthand: resolve secret backend and extract it in one call.
pub(in crate::cli) fn get_secret_backend(
    run: &RunContext<'_>,
    file: &Path,
) -> anyhow::Result<Box<dyn SecretBackend>> {
    let registry = resolve_secret_backend(run, file)?;
    registry
        .secret_backend
        .ok_or_else(|| no_secret_backend(file))
}

/// No secret backend is configured, so nothing can read or write `file`.
fn no_secret_backend(file: &Path) -> anyhow::Error {
    backend_unavailable(file, "No secret backend configured")
}

/// The secret backend that would handle `file` cannot run on this machine.
///
/// The subject is the file the command was asked about, and `detail` repeats
/// the reason, which is the payload every `cfgd secret` verb has carried.
fn backend_unavailable(file: &Path, detail: impl Into<String>) -> anyhow::Error {
    let detail = detail.into();
    let path = cfgd_core::to_posix_string(file);
    let extras = serde_json::json!({ "path": &path, "detail": &detail });
    crate::cli::cli_error(path, "backend_unavailable", detail, extras)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cfgd_core::output::OutputFormat;

    fn parse_config(yaml: &str) -> CfgdConfig {
        config::parse_config(yaml, Path::new("cfgd.yaml")).expect("fixture config must parse")
    }

    fn cli_for(config: PathBuf) -> Cli {
        let state_dir = Some(config.with_file_name("test-state"));
        Cli {
            config,
            config_explicit: false,
            profile_from_env: false,
            theme_from_env: false,
            profile: None,
            verbose: 0,
            quiet: true,
            no_color: true,
            color: crate::cli::ColorWhen::Auto,
            output: crate::cli::OutputFormatArg(OutputFormat::Table),
            list_envelope: false,
            hints: false,
            no_hints: false,
            theme: None,
            mask_env_values: None,
            migration_policy: None,
            update_policy: None,
            jsonpath: None,
            yes: false,
            state_dir,
            config_dir: None,
            cache_dir: None,
            runtime_dir: None,
            scope_arg: crate::cli::ScopeArg::User,
            command: None,
        }
    }

    // --- package-manager hermetic seam ---

    #[test]
    fn hermetic_guard_makes_native_manager_available_then_clears_on_drop() {
        let native = cfgd_core::platform::Platform::detect()
            .native_manager()
            .to_string();

        {
            let _guard = PackageManagerFactoryGuard::hermetic_native();
            let registry = build_registry_with_config(None);
            let native_mgr = registry
                .package_managers()
                .iter()
                .find(|m| m.name() == native)
                .expect("hermetic set must carry a manager named as the native manager");
            assert!(
                native_mgr.is_available(),
                "hermetic native manager must report available on any host"
            );
            // Exactly one manager owns the native name — the fake replaced the real one.
            assert_eq!(
                registry
                    .package_managers()
                    .iter()
                    .filter(|m| m.name() == native)
                    .count(),
                1,
                "the fake must replace, not duplicate, the native manager"
            );
        }

        // Dropping the guard restores the real manager set for this thread.
        let restored = build_registry_with_config(None);
        assert!(
            restored
                .package_managers()
                .iter()
                .any(|m| m.name() == native),
            "real set still exposes the native manager by name after guard drop"
        );
    }

    // --- secret_backend_from_config ---

    #[test]
    fn secret_backend_defaults_to_sops_with_no_key_when_config_absent() {
        let (name, key) = secret_backend_from_config(None);
        assert_eq!(name, "sops", "absent config must default to sops backend");
        assert_eq!(key, None, "absent config must yield no age key path");
    }

    #[test]
    fn secret_backend_defaults_to_sops_when_secrets_section_omitted() {
        let cfg = parse_config(
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n",
        );
        let (name, key) = secret_backend_from_config(Some(&cfg));
        assert_eq!(name, "sops");
        assert_eq!(key, None);
    }

    #[test]
    fn secret_backend_extracts_named_backend_and_age_key() {
        let cfg = parse_config(
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n  secrets:\n    backend: age\n    sops:\n      ageKey: /keys/age.txt\n",
        );
        let (name, key) = secret_backend_from_config(Some(&cfg));
        assert_eq!(name, "age", "must surface the configured backend verbatim");
        assert_eq!(
            key,
            Some(PathBuf::from("/keys/age.txt")),
            "must surface the configured sops.ageKey"
        );
    }

    #[test]
    fn secret_backend_named_backend_without_sops_block_has_no_key() {
        let cfg = parse_config(
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n  secrets:\n    backend: vault\n",
        );
        let (name, key) = secret_backend_from_config(Some(&cfg));
        assert_eq!(name, "vault");
        assert_eq!(key, None, "no sops block means no age key path");
    }

    // --- build_registry_with_config ---

    #[test]
    fn build_registry_registers_package_managers_and_secret_backend() {
        let registry = build_registry_with_config(None);
        assert!(
            !registry.package_managers().is_empty(),
            "registry must register at least one package manager"
        );
        let backend = registry
            .secret_backend
            .as_ref()
            .expect("registry must always carry a secret backend");
        assert_eq!(
            backend.name(),
            "sops",
            "default registry backend must be sops"
        );
        assert!(
            !registry.secret_providers.is_empty(),
            "registry must register secret providers"
        );
    }

    #[test]
    fn build_registry_uses_age_backend_when_config_selects_age() {
        let cfg = parse_config(
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n  secrets:\n    backend: age\n",
        );
        let registry = build_registry_with_config(Some(&cfg));
        let backend = registry
            .secret_backend
            .as_ref()
            .expect("registry must carry a secret backend");
        assert_eq!(
            backend.name(),
            "age",
            "config-selected age backend must win"
        );
    }

    #[test]
    fn build_registry_no_args_delegates_to_config_none() {
        // build_registry() is the zero-arg convenience over build_registry_with_config(None).
        let a = build_registry();
        let b = build_registry_with_config(None);
        assert_eq!(
            a.package_managers().len(),
            b.package_managers().len(),
            "zero-arg build_registry must match build_registry_with_config(None)"
        );
        assert_eq!(
            a.secret_providers.len(),
            b.secret_providers.len(),
            "secret provider count must match"
        );
    }

    // --- cfgd_installed_packages ---

    #[test]
    fn cfgd_installed_packages_formats_manager_slash_package() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = StateStore::open_in_dir(dir.path()).expect("open state");
        state
            .upsert_package_resource("brew", "ripgrep", "local", None, None)
            .expect("track package");

        let set = state.prunable_package_ids(&[]).expect("collect installed");
        assert!(
            set.contains("brew/ripgrep"),
            "installed set must contain the manager/package id, got: {set:?}"
        );
    }

    #[test]
    fn cfgd_installed_packages_empty_when_no_tracked_packages() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = StateStore::open_in_dir(dir.path()).expect("open state");
        let set = state.prunable_package_ids(&[]).expect("collect installed");
        assert!(
            set.is_empty(),
            "no tracked packages must yield an empty set, got: {set:?}"
        );
    }

    // --- resolve_secret_backend / get_secret_backend ---

    #[test]
    fn resolve_secret_backend_errors_when_file_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cli = cli_for(dir.path().join("cfgd.yaml"));
        let missing = dir.path().join("absent.enc");

        // ProviderRegistry is not Debug, so match rather than expect_err.
        let err = match crate::cli::RunContext::for_test(
            &cli,
            &cfgd_core::test_helpers::test_printer(),
            |run| resolve_secret_backend(run, &missing),
        ) {
            Ok(_) => panic!("missing target file must error"),
            Err(e) => e,
        };
        assert!(
            err.to_string().contains("File not found"),
            "error must name the missing file, got: {err}"
        );
    }

    #[test]
    fn get_secret_backend_errors_when_file_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cli = cli_for(dir.path().join("cfgd.yaml"));
        let missing = dir.path().join("absent.enc");

        // Box<dyn SecretBackend> is not Debug, so match rather than expect_err.
        let err = match crate::cli::RunContext::for_test(
            &cli,
            &cfgd_core::test_helpers::test_printer(),
            |run| get_secret_backend(run, &missing),
        ) {
            Ok(_) => panic!("missing target file must error"),
            Err(e) => e,
        };
        assert!(
            err.to_string().contains("File not found"),
            "error must name the missing file, got: {err}"
        );
    }

    #[test]
    fn open_state_store_honors_explicit_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = open_state_store(Some(dir.path()), cfgd_core::Scope::User)
            .expect("open in explicit dir");
        // Round-trip a write to prove the store at this dir is live and usable.
        state
            .upsert_package_resource("apt", "curl", "local", None, None)
            .expect("write to explicit-dir store");
        let set = state.prunable_package_ids(&[]).expect("read back");
        assert!(set.contains("apt/curl"));
    }

    /// The system-scope cell: a `--scope system` run with no `--state-dir`
    /// resolves the MACHINE-wide state root, not the per-user default —
    /// pinned at the resolution seam `open_state_store` opens verbatim
    /// (`open_state_store_honors_explicit_dir` above proves the open half),
    /// because opening the real machine root from a test would write into
    /// `/var/lib`.
    #[test]
    fn a_scope_system_run_resolves_the_machine_state_root_not_the_user_one() {
        let home = tempfile::tempdir().expect("tempdir");
        let _home = cfgd_core::with_test_home_guard(home.path());
        let _cfgd = cfgd_core::with_test_dir_env(cfgd_core::CFGD_STATE_DIR_ENV, None);
        let _sd = cfgd_core::with_test_dir_env("STATE_DIRECTORY", None);

        let user = super::helpers::run_state_dir(None, cfgd_core::Scope::User)
            .expect("user-scope state dir resolves");
        assert_eq!(
            user,
            home.path().join(".local").join("state").join("cfgd"),
            "the user cell stays per-user"
        );

        let system = super::helpers::run_state_dir(None, cfgd_core::Scope::System)
            .expect("system-scope state dir resolves");
        assert_ne!(
            system, user,
            "a system-scope run must not open the per-user store"
        );
        #[cfg(target_os = "linux")]
        assert_eq!(system, std::path::PathBuf::from("/var/lib/cfgd"));
    }
}
