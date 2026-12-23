use std::collections::HashSet;
use std::sync::Mutex;

use cfgd_core::output::{Printer, Verbosity};
use cfgd_core::providers::{PackageContext, PackageManagerExt};

use super::cargo::{cargo_available, cargo_cmd};
use super::go::{find_go, go_available, go_cmd};
use super::npm::{find_npm, npm_available, npm_cmd};
use super::pipx::{find_pipx, pipx_available, pipx_cmd};
use super::*;

/// Fold `packages`' manifests in with a cache and claims of their own, so each
/// call parses every manifest afresh.
fn resolve_manifests_fresh(
    packages: &mut PackagesSpec,
    config_dir: &std::path::Path,
) -> cfgd_core::errors::Result<()> {
    resolve_manifest_packages_cached(
        packages,
        &mut LayerSources::default(),
        config_dir,
        &ManifestCache::default(),
    )
}

/// Render each action through the real producer (`format_plan_item`) rather
/// than a hand-rolled duplicate, so these tests fail the moment the display
/// grammar drifts instead of asserting against a second copy of it.
fn plan_items(actions: Vec<PackageAction>) -> Vec<String> {
    actions
        .into_iter()
        .map(|a| {
            cfgd_core::reconciler::format_plan_item(&cfgd_core::reconciler::Action::Package(a), "→")
        })
        .collect()
}

struct MockPackageManager {
    mgr_name: &'static str,
    available: bool,
    bootstrappable: bool,
    installed: HashSet<String>,
    installs: Mutex<Vec<Vec<String>>>,
    uninstalls: Mutex<Vec<Vec<String>>>,
    // When true, installed_packages() errors — models a present-but-broken
    // manager (e.g. pacman db unreadable). Used to assert plan_packages never
    // probes a manager that has no work to do.
    list_fails: bool,
    // The brew-tap shape: entries are package SOURCES for the family, so the
    // planner must order this mock's installs first.
    registers_sources: bool,
}

impl MockPackageManager {
    fn new(name: &'static str, available: bool, installed: Vec<&str>) -> Self {
        Self {
            mgr_name: name,
            available,
            bootstrappable: false,
            installed: installed.into_iter().map(String::from).collect(),
            installs: Mutex::new(Vec::new()),
            uninstalls: Mutex::new(Vec::new()),
            list_fails: false,
            registers_sources: false,
        }
    }

    fn with_bootstrap(mut self) -> Self {
        self.bootstrappable = true;
        self
    }

    fn with_list_failure(mut self) -> Self {
        self.list_fails = true;
        self
    }

    fn registering_family_sources(mut self) -> Self {
        self.registers_sources = true;
        self
    }
}

impl PackageManager for MockPackageManager {
    fn name(&self) -> &str {
        self.mgr_name
    }

    fn upgrade_verb(&self) -> Option<&'static str> {
        Some("upgrade")
    }

    fn is_available(&self) -> bool {
        self.available
    }

    fn registers_family_sources(&self) -> bool {
        self.registers_sources
    }

    fn bootstrap_plan_given(
        &self,
        _delivered: &dyn Fn(&str) -> bool,
    ) -> Option<cfgd_core::providers::BootstrapPlan> {
        self.bootstrappable
            .then(|| cfgd_core::providers::BootstrapPlan::new("stub"))
    }

    fn bootstrap(&self, _cx: &PackageContext<'_>) -> Result<()> {
        Ok(())
    }

    fn installed_packages(&self, _cx: &PackageContext<'_>) -> Result<HashSet<String>> {
        if self.list_fails {
            return Err(PackageError::ListFailed {
                manager: self.mgr_name.to_string(),
                message: "mock list failure".to_string(),
            }
            .into());
        }
        Ok(self.installed.clone())
    }

    fn install(&self, packages: &[String], _cx: &PackageContext<'_>) -> Result<()> {
        self.installs.lock().unwrap().push(packages.to_vec());
        Ok(())
    }

    fn uninstall(&self, packages: &[String], _cx: &PackageContext<'_>) -> Result<()> {
        self.uninstalls.lock().unwrap().push(packages.to_vec());
        Ok(())
    }

    fn available_version(&self, _package: &str) -> Result<Option<String>> {
        Ok(None)
    }
}

/// Mock whose `installed_packages` reports BINARY names while `desired` carries
/// MODULE PATHS, mirroring go's name-incoherence. Overrides `package_identity`
/// so install-diffing and prune compare like with like.
struct GoLikeMockManager {
    available: bool,
    installed: HashSet<String>,
    uninstalls: Mutex<Vec<Vec<String>>>,
}

impl GoLikeMockManager {
    fn new(installed: Vec<&str>) -> Self {
        Self {
            available: true,
            installed: installed.into_iter().map(String::from).collect(),
            uninstalls: Mutex::new(Vec::new()),
        }
    }
}

impl PackageManager for GoLikeMockManager {
    fn name(&self) -> &str {
        "go"
    }
    fn upgrade_verb(&self) -> Option<&'static str> {
        Some("install")
    }
    fn is_available(&self) -> bool {
        self.available
    }
    fn bootstrap_plan_given(
        &self,
        _delivered: &dyn Fn(&str) -> bool,
    ) -> Option<cfgd_core::providers::BootstrapPlan> {
        None
    }
    fn bootstrap(&self, _cx: &PackageContext<'_>) -> Result<()> {
        Ok(())
    }
    fn installed_packages(&self, _cx: &PackageContext<'_>) -> Result<HashSet<String>> {
        Ok(self.installed.clone())
    }
    fn install(&self, _: &[String], _: &PackageContext<'_>) -> Result<()> {
        Ok(())
    }
    fn uninstall(&self, packages: &[String], _: &PackageContext<'_>) -> Result<()> {
        self.uninstalls.lock().unwrap().push(packages.to_vec());
        Ok(())
    }
    fn available_version(&self, _: &str) -> Result<Option<String>> {
        Ok(None)
    }
    fn package_identity(&self, entry: &str) -> String {
        super::go::go_binary_name(entry)
    }
}

fn test_profile(packages: PackagesSpec) -> MergedProfile {
    MergedProfile {
        packages,
        ..Default::default()
    }
}

#[test]
fn default_package_identity_is_passthrough() {
    // Managers that install and list under the same name use the trait default.
    let mock = MockPackageManager::new("apt", true, vec![]);
    assert_eq!(mock.package_identity("fd-find"), "fd-find");
}

#[test]
fn plan_installs_missing_packages() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let mock = MockPackageManager::new("cargo", true, vec!["bat"]);
    let profile = test_profile(PackagesSpec {
        cargo: Some(cfgd_core::config::CargoSpec {
            file: None,
            packages: vec!["bat".into(), "ripgrep".into(), "fd-find".into()],
        }),
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();

    assert_eq!(actions.len(), 1);
    match &actions[0] {
        PackageAction::Install {
            manager, packages, ..
        } => {
            assert_eq!(manager, "cargo");
            assert!(packages.contains(&"ripgrep".to_string()));
            assert!(packages.contains(&"fd-find".to_string()));
            assert!(!packages.contains(&"bat".to_string()));
        }
        _ => panic!("expected Install action"),
    }
}

#[test]
fn plan_skips_unavailable_manager() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let mock = MockPackageManager::new("brew", false, vec![]);
    let profile = test_profile(PackagesSpec {
        brew: Some(cfgd_core::config::BrewSpec {
            formulae: vec!["ripgrep".into()],
            ..Default::default()
        }),
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();

    assert_eq!(actions.len(), 1);
    match &actions[0] {
        PackageAction::Skip {
            manager, reason, ..
        } => {
            assert_eq!(manager, "brew");
            assert!(reason.contains("not available"), "reason: {reason}");
        }
        other => panic!("expected Skip, got: {other:?}"),
    }
}

#[test]
fn plan_empty_when_all_installed() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let mock = MockPackageManager::new("cargo", true, vec!["bat", "ripgrep"]);
    let profile = test_profile(PackagesSpec {
        cargo: Some(cfgd_core::config::CargoSpec {
            file: None,
            packages: vec!["bat".into(), "ripgrep".into()],
        }),
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();

    assert!(actions.is_empty());
}

#[test]
fn plan_skips_manager_with_no_desired_packages() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let mock = MockPackageManager::new("cargo", true, vec!["bat"]);
    let profile = test_profile(PackagesSpec::default());

    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();

    assert!(actions.is_empty());
}

#[test]
fn format_actions_produces_readable_strings() {
    let actions = vec![
        PackageAction::Install {
            manager: "brew".into(),
            packages: vec!["ripgrep".into(), "fd".into()],
            origin: "local".into(),
        },
        PackageAction::Skip {
            manager: "apt".into(),
            reason: "not available".into(),
            origin: "local".into(),
        },
    ];

    let formatted = plan_items(actions);
    assert_eq!(formatted.len(), 2);
    assert!(formatted[0].contains("brew"));
    assert!(formatted[0].contains("ripgrep"));
    assert!(formatted[1].contains("skip"));
}

#[test]
fn add_package_to_spec() {
    let mut packages = PackagesSpec::default();

    add_package("cargo", "ripgrep", &mut packages).unwrap();
    assert_eq!(packages.cargo.as_ref().unwrap().packages, vec!["ripgrep"]);

    // Adding again is idempotent
    add_package("cargo", "ripgrep", &mut packages).unwrap();
    assert_eq!(packages.cargo.as_ref().unwrap().packages, vec!["ripgrep"]);

    add_package("brew", "fd", &mut packages).unwrap();
    assert_eq!(packages.brew.as_ref().unwrap().formulae, vec!["fd"]);

    add_package("brew-cask", "firefox", &mut packages).unwrap();
    assert_eq!(packages.brew.as_ref().unwrap().casks, vec!["firefox"]);

    add_package("apt", "curl", &mut packages).unwrap();
    assert_eq!(packages.apt.as_ref().unwrap().packages, vec!["curl"]);

    add_package("npm", "typescript", &mut packages).unwrap();
    assert_eq!(packages.npm.as_ref().unwrap().global, vec!["typescript"]);

    add_package("pipx", "black", &mut packages).unwrap();
    assert_eq!(packages.pipx, vec!["black"]);

    add_package("dnf", "gcc", &mut packages).unwrap();
    assert_eq!(packages.dnf, vec!["gcc"]);

    add_package("brew-tap", "homebrew/core", &mut packages).unwrap();
    assert_eq!(packages.brew.as_ref().unwrap().taps, vec!["homebrew/core"]);

    add_package("winget", "Microsoft.VisualStudioCode", &mut packages).unwrap();
    assert_eq!(packages.winget, vec!["Microsoft.VisualStudioCode"]);

    add_package("chocolatey", "nodejs", &mut packages).unwrap();
    assert_eq!(packages.chocolatey, vec!["nodejs"]);

    add_package("scoop", "7zip", &mut packages).unwrap();
    assert_eq!(packages.scoop, vec!["7zip"]);
}

#[test]
fn add_package_unknown_manager_errors() {
    let mut packages = PackagesSpec::default();
    let result = add_package("unknown", "pkg", &mut packages);
    let err = result.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("'unknown' not available"), "got: {msg}");
}

#[test]
fn remove_package_from_spec() {
    let mut packages = PackagesSpec {
        cargo: Some(cfgd_core::config::CargoSpec {
            file: None,
            packages: vec!["bat".into(), "ripgrep".into()],
        }),
        ..Default::default()
    };

    let removed = remove_package("cargo", "bat", &mut packages).unwrap();
    assert!(removed);
    assert_eq!(packages.cargo.as_ref().unwrap().packages, vec!["ripgrep"]);

    // Not-found returns false
    let removed = remove_package("cargo", "nonexistent", &mut packages).unwrap();
    assert!(!removed);

    // brew formulae
    add_package("brew", "curl", &mut packages).unwrap();
    assert!(remove_package("brew", "curl", &mut packages).unwrap());
    assert!(packages.brew.as_ref().unwrap().formulae.is_empty());

    // brew-tap
    add_package("brew-tap", "homebrew/core", &mut packages).unwrap();
    assert!(remove_package("brew-tap", "homebrew/core", &mut packages).unwrap());

    // brew-cask
    add_package("brew-cask", "firefox", &mut packages).unwrap();
    assert!(remove_package("brew-cask", "firefox", &mut packages).unwrap());

    // apt
    add_package("apt", "git", &mut packages).unwrap();
    assert!(remove_package("apt", "git", &mut packages).unwrap());

    // npm
    add_package("npm", "ts", &mut packages).unwrap();
    assert!(remove_package("npm", "ts", &mut packages).unwrap());

    // pipx
    add_package("pipx", "black", &mut packages).unwrap();
    assert!(remove_package("pipx", "black", &mut packages).unwrap());

    // dnf
    add_package("dnf", "vim", &mut packages).unwrap();
    assert!(remove_package("dnf", "vim", &mut packages).unwrap());

    // winget
    add_package("winget", "Git.Git", &mut packages).unwrap();
    assert!(remove_package("winget", "Git.Git", &mut packages).unwrap());
    assert!(packages.winget.is_empty());

    // chocolatey
    add_package("chocolatey", "python", &mut packages).unwrap();
    assert!(remove_package("chocolatey", "python", &mut packages).unwrap());
    assert!(packages.chocolatey.is_empty());

    // scoop
    add_package("scoop", "ripgrep", &mut packages).unwrap();
    assert!(remove_package("scoop", "ripgrep", &mut packages).unwrap());
    assert!(packages.scoop.is_empty());
}

#[test]
fn remove_package_unknown_manager_errors() {
    let mut packages = PackagesSpec::default();
    let result = remove_package("unknown", "pkg", &mut packages);
    let err = result.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("'unknown' not available"), "got: {msg}");
}

#[test]
fn apply_calls_install_on_correct_manager() {
    let mock = MockPackageManager::new("cargo", true, vec![]);
    let actions = vec![PackageAction::Install {
        manager: "cargo".into(),
        packages: vec!["ripgrep".into()],
        origin: "local".into(),
    }];

    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    apply_packages(&actions, &managers, &cx).unwrap();

    let installs = mock.installs.lock().unwrap();
    assert_eq!(installs.len(), 1);
    assert_eq!(installs[0], vec!["ripgrep"]);
}

#[test]
fn apply_calls_uninstall_on_correct_manager() {
    let mock = MockPackageManager::new("cargo", true, vec!["bat"]);
    let actions = vec![PackageAction::Uninstall {
        manager: "cargo".into(),
        packages: vec!["bat".into()],
        origin: "local".into(),
    }];

    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    apply_packages(&actions, &managers, &cx).unwrap();

    let uninstalls = mock.uninstalls.lock().unwrap();
    assert_eq!(uninstalls.len(), 1);
    assert_eq!(uninstalls[0], vec!["bat"]);
}

/// The registry holds every manager exactly once: the managers outside the
/// system family table by name, and every family of that table by reading it,
/// so a row added to the table without a registry entry fails here, and so does
/// a registry entry that is neither a named manager nor a table row.
#[test]
fn all_package_managers_creates_all() {
    const OUTSIDE_THE_FAMILY_TABLE: [&str; 13] = [
        "brew",
        "brew-tap",
        "brew-cask",
        "cargo",
        "npm",
        "pipx",
        "snap",
        "flatpak",
        "nix",
        "go",
        "winget",
        "chocolatey",
        "scoop",
    ];
    let managers = all_package_managers();
    let names: Vec<&str> = managers.iter().map(|m| m.name()).collect();
    let once = |name: &str| names.iter().filter(|n| **n == name).count() == 1;

    for name in OUTSIDE_THE_FAMILY_TABLE {
        assert!(once(name), "{name} is registered exactly once: {names:?}");
    }
    for (family, _) in simple::SIMPLE_FAMILIES {
        assert!(
            once(family),
            "the {family} family has a table row, so the registry must hold it exactly once: {names:?}"
        );
    }
    assert_eq!(
        managers.len(),
        OUTSIDE_THE_FAMILY_TABLE.len() + simple::SIMPLE_FAMILIES.len(),
        "every registry entry is a named manager or a family table row: {names:?}"
    );
}

#[test]
fn all_package_managers_default_trait_contracts() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    // Exercise the PackageManager trait's default-derived methods on every
    // registered manager and assert their documented contracts hold uniformly.
    // installed_packages_with_versions is intentionally excluded: its default
    // shells out to the real manager, which is neither present nor hermetic on
    // CI.
    for m in all_package_managers() {
        let name = m.name().to_string();

        // package_identity: a non-empty package name always maps to a non-empty
        // identity. go rewrites module paths, but never to the empty string.
        assert!(
            !m.package_identity("ripgrep").is_empty(),
            "{name}: package_identity of a non-empty name must be non-empty",
        );

        // persisted_uninstall: only user-scripted managers persist an uninstall
        // command; every built-in derives it from code and returns None.
        assert!(
            m.persisted_uninstall().is_none(),
            "{name}: built-in managers must not persist an uninstall command",
        );

        // package_aliases: succeeds for every manager and never yields an empty
        // alias string (the default returns an empty list).
        let aliases = m
            .package_aliases("ripgrep")
            .unwrap_or_else(|e| panic!("{name}: package_aliases errored: {e}"));
        assert!(
            aliases.iter().all(|a| !a.is_empty()),
            "{name}: package aliases must be non-empty strings",
        );

        // path_dirs: PATH additions applied after bootstrap; every entry is a
        // non-empty path fragment. npm is intentionally excluded: its
        // override shells out to `npm config get prefix` and write-probes
        // the result, neither of which is hermetic against a real npm on CI
        // (and could create a real `$HOME/.npm-global`).
        if name != "npm" {
            assert!(
                m.path_dirs(&cx).iter().all(|d| !d.is_empty()),
                "{name}: path_dirs entries must be non-empty",
            );
        }

        // version_meets_minimum: the default is a loose-semver >= comparison.
        // pkg overrides it to defer to FreeBSD `pkg version -t`, which
        // fail-closes when the pkg binary is absent (every non-FreeBSD CI host),
        // so its result is not asserted — only that the call returns.
        if name == "pkg" {
            let _ = m.version_meets_minimum("2.0.0", "1.0.0");
        } else {
            assert!(
                m.version_meets_minimum("2.0.0", "1.0.0"),
                "{name}: 2.0.0 must satisfy >=1.0.0",
            );
            assert!(
                !m.version_meets_minimum("1.0.0", "2.0.0"),
                "{name}: 1.0.0 must not satisfy >=2.0.0",
            );
        }
    }
}

#[test]
fn plan_multiple_managers() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let cargo_mock = MockPackageManager::new("cargo", true, vec![]);
    let npm_mock = MockPackageManager::new("npm", true, vec!["typescript"]);

    let profile = test_profile(PackagesSpec {
        cargo: Some(cfgd_core::config::CargoSpec {
            file: None,
            packages: vec!["ripgrep".into()],
        }),
        npm: Some(cfgd_core::config::NpmSpec {
            file: None,
            global: vec!["typescript".into(), "eslint".into()],
        }),
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&cargo_mock, &npm_mock];
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();

    // cargo needs ripgrep, npm needs eslint (typescript already installed)
    assert_eq!(actions.len(), 2);

    let cargo_action = actions.iter().find(|a| match a {
        PackageAction::Install { manager, .. } => manager == "cargo",
        _ => false,
    });
    assert!(cargo_action.is_some());

    let npm_action = actions.iter().find(|a| match a {
        PackageAction::Install { manager, .. } => manager == "npm",
        _ => false,
    });
    assert!(npm_action.is_some());
    if let Some(PackageAction::Install { packages, .. }) = npm_action {
        assert_eq!(packages, &vec!["eslint".to_string()]);
    }
}

#[test]
fn plan_installs_unavailable_bootstrappable_manager_optimistically() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let mock = MockPackageManager::new("cargo", false, vec![]).with_bootstrap();
    let profile = test_profile(PackagesSpec {
        cargo: Some(cfgd_core::config::CargoSpec {
            file: None,
            packages: vec!["ripgrep".into(), "fd-find".into()],
        }),
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();

    // An unavailable-but-bootstrappable manager gets its Install planned
    // optimistically here; provisioning the manager itself is the
    // Bootstrap phase's job (`ManagerAction::Provision`), planned
    // separately and not visible to this per-manager planner.
    assert_eq!(actions.len(), 1);
    assert!(
        matches!(&actions[0], PackageAction::Install { manager, packages, .. } if manager == "cargo" && packages.len() == 2)
    );
}

#[test]
fn plan_skip_unavailable_non_bootstrappable_manager() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let mock = MockPackageManager::new("apt", false, vec![]);
    let profile = test_profile(PackagesSpec {
        apt: Some(cfgd_core::config::AptSpec {
            file: None,
            packages: vec!["curl".into()],
        }),
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();

    assert_eq!(actions.len(), 1);
    match &actions[0] {
        PackageAction::Skip {
            manager, reason, ..
        } => {
            assert_eq!(manager, "apt");
            assert!(reason.contains("cannot auto-install"));
        }
        _ => panic!("expected Skip action"),
    }
}

#[test]
fn plan_sub_manager_installs_when_parent_bootstrapping() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    // brew is unavailable + bootstrappable, brew-tap should get Install (not Skip)
    let brew_mock = MockPackageManager::new("brew", false, vec![]).with_bootstrap();
    let tap_mock = MockPackageManager::new("brew-tap", false, vec![]).registering_family_sources();

    let profile = test_profile(PackagesSpec {
        brew: Some(cfgd_core::config::BrewSpec {
            formulae: vec!["ripgrep".into()],
            taps: vec!["some/tap".into()],
            ..Default::default()
        }),
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&brew_mock, &tap_mock];
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();

    // Should have: Install(brew-tap: some/tap), Install(brew: ripgrep) — the tap
    // registers the source a formula may come from, so it orders first; brew's
    // own provisioning is a Bootstrap-phase concern this planner never sees.
    assert_eq!(actions.len(), 2);
    assert!(matches!(&actions[0], PackageAction::Install { manager, .. } if manager == "brew-tap"));
    assert!(matches!(&actions[1], PackageAction::Install { manager, .. } if manager == "brew"));
}

// --- Declarative prune (Uninstall generation) tests ---

fn cfgd_set(entries: &[&str]) -> HashSet<String> {
    entries.iter().map(|s| s.to_string()).collect()
}

#[test]
fn plan_uninstalls_tracked_package_dropped_from_desired() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    // bat was cfgd-installed and is still on the system, but no longer desired.
    let mock = MockPackageManager::new("cargo", true, vec!["bat", "ripgrep"]);
    let profile = test_profile(PackagesSpec {
        cargo: Some(cfgd_core::config::CargoSpec {
            file: None,
            packages: vec!["ripgrep".into()],
        }),
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let cfgd_installed = cfgd_set(&["cargo/bat", "cargo/ripgrep"]);
    let actions = plan_packages(&profile, &[], &managers, &cfgd_installed, &cx).unwrap();

    let uninstall = actions.iter().find_map(|a| match a {
        PackageAction::Uninstall {
            manager, packages, ..
        } if manager == "cargo" => Some(packages),
        _ => None,
    });
    assert_eq!(uninstall, Some(&vec!["bat".to_string()]));
    // ripgrep is desired + installed → neither Install nor Uninstall.
    assert!(
        !actions
            .iter()
            .any(|a| matches!(a, PackageAction::Install { .. }))
    );
}

#[test]
fn plan_never_uninstalls_untracked_package() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    // bat is installed and NOT desired, but cfgd never installed it → leave alone.
    let mock = MockPackageManager::new("cargo", true, vec!["bat", "ripgrep"]);
    let profile = test_profile(PackagesSpec {
        cargo: Some(cfgd_core::config::CargoSpec {
            file: None,
            packages: vec!["ripgrep".into()],
        }),
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&mock];
    // Only ripgrep is tracked; bat was installed by the user, not cfgd.
    let cfgd_installed = cfgd_set(&["cargo/ripgrep"]);
    let actions = plan_packages(&profile, &[], &managers, &cfgd_installed, &cx).unwrap();

    assert!(
        !actions
            .iter()
            .any(|a| matches!(a, PackageAction::Uninstall { .. })),
        "untracked package must never be uninstalled: {actions:?}"
    );
}

#[test]
fn plan_steady_state_tracked_desired_installed() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    // ripgrep is tracked, desired, and installed → no Install, no Uninstall.
    let mock = MockPackageManager::new("cargo", true, vec!["ripgrep"]);
    let profile = test_profile(PackagesSpec {
        cargo: Some(cfgd_core::config::CargoSpec {
            file: None,
            packages: vec!["ripgrep".into()],
        }),
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let cfgd_installed = cfgd_set(&["cargo/ripgrep"]);
    let actions = plan_packages(&profile, &[], &managers, &cfgd_installed, &cx).unwrap();

    assert!(actions.is_empty(), "expected no actions, got: {actions:?}");
}

#[test]
fn plan_no_uninstall_for_tracked_package_already_gone_out_of_band() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    // bat is tracked + not desired, but was already removed out-of-band
    // (not in installed_packages) → nothing to uninstall.
    let mock = MockPackageManager::new("cargo", true, vec!["ripgrep"]);
    let profile = test_profile(PackagesSpec {
        cargo: Some(cfgd_core::config::CargoSpec {
            file: None,
            packages: vec!["ripgrep".into()],
        }),
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let cfgd_installed = cfgd_set(&["cargo/bat", "cargo/ripgrep"]);
    let actions = plan_packages(&profile, &[], &managers, &cfgd_installed, &cx).unwrap();

    assert!(
        !actions
            .iter()
            .any(|a| matches!(a, PackageAction::Uninstall { .. })),
        "no uninstall when the tracked package is already gone: {actions:?}"
    );
}

#[test]
fn plan_uninstall_scoped_to_owning_manager() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    // A package tracked under apt must not be uninstalled by cargo even if
    // cargo also has it installed and it is not desired.
    let cargo_mock = MockPackageManager::new("cargo", true, vec!["shared"]);
    let profile = test_profile(PackagesSpec {
        cargo: Some(cfgd_core::config::CargoSpec {
            file: None,
            packages: vec![],
        }),
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&cargo_mock];
    // "shared" is tracked under apt, not cargo.
    let cfgd_installed = cfgd_set(&["apt/shared"]);
    let actions = plan_packages(&profile, &[], &managers, &cfgd_installed, &cx).unwrap();

    assert!(
        !actions
            .iter()
            .any(|a| matches!(a, PackageAction::Uninstall { .. })),
        "manager must only prune packages it owns: {actions:?}"
    );
}

#[test]
fn plan_does_not_probe_idle_available_manager() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    // An available manager with no desired packages and nothing cfgd-tracked
    // must never have installed_packages() called — a present-but-broken manager
    // (here: list always errors) must not abort an unrelated plan.
    let broken = MockPackageManager::new("pacman", true, vec![]).with_list_failure();
    let profile = test_profile(PackagesSpec::default());

    let managers: Vec<&dyn PackageManager> = vec![&broken];
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();
    assert!(actions.is_empty(), "idle manager must yield no actions");
}

#[test]
fn plan_probes_available_manager_only_when_it_has_tracked_packages() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    // The same broken manager, but now it has a cfgd-tracked package: prune must
    // attempt to read installed state (and surface the list error) rather than
    // silently skipping — otherwise a dropped package would never be pruned.
    let broken = MockPackageManager::new("pacman", true, vec![]).with_list_failure();
    let profile = test_profile(PackagesSpec::default());

    let managers: Vec<&dyn PackageManager> = vec![&broken];
    let cfgd_installed = cfgd_set(&["pacman/htop"]);
    let result = plan_packages(&profile, &[], &managers, &cfgd_installed, &cx);
    assert!(
        result.is_err(),
        "a tracked package forces a real installed-state read"
    );
}

#[test]
fn plan_keeps_shared_package_when_one_consumer_removed() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    // `desired` is the FULL merged set across all modules+profile. A package
    // still present in the merge (because another consumer keeps it) is not
    // pruned even though it is cfgd-tracked. Modeled here by including `shared`
    // in desired while a second tracked package `solo` has been dropped.
    let mock = MockPackageManager::new("cargo", true, vec!["shared", "solo"]);
    let profile = test_profile(PackagesSpec {
        cargo: Some(cfgd_core::config::CargoSpec {
            file: None,
            packages: vec!["shared".into()],
        }),
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let cfgd_installed = cfgd_set(&["cargo/shared", "cargo/solo"]);
    let actions = plan_packages(&profile, &[], &managers, &cfgd_installed, &cx).unwrap();

    let uninstall = actions.iter().find_map(|a| match a {
        PackageAction::Uninstall { packages, .. } => Some(packages),
        _ => None,
    });
    // Only `solo` (the dropped one) is pruned; `shared` survives.
    assert_eq!(uninstall, Some(&vec!["solo".to_string()]));
}

#[test]
fn plan_prunes_shared_package_when_last_consumer_removed() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    // Once the final consumer drops `shared`, it leaves the merged desired set
    // and is pruned.
    let mock = MockPackageManager::new("cargo", true, vec!["shared"]);
    let profile = test_profile(PackagesSpec {
        cargo: Some(cfgd_core::config::CargoSpec {
            file: None,
            packages: vec![],
        }),
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let cfgd_installed = cfgd_set(&["cargo/shared"]);
    let actions = plan_packages(&profile, &[], &managers, &cfgd_installed, &cx).unwrap();

    let uninstall = actions.iter().find_map(|a| match a {
        PackageAction::Uninstall { packages, .. } => Some(packages),
        _ => None,
    });
    assert_eq!(uninstall, Some(&vec!["shared".to_string()]));
}

#[test]
fn plan_scoped_apply_empty_tracked_set_never_prunes() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    // A scoped apply (--module / --only / --phase) passes an empty tracked set
    // so the merge it sees — which is NOT the full picture — can never drive a
    // prune. Even a clearly-droppable tracked package is left alone.
    let mock = MockPackageManager::new("cargo", true, vec!["bat", "ripgrep"]);
    let profile = test_profile(PackagesSpec {
        cargo: Some(cfgd_core::config::CargoSpec {
            file: None,
            packages: vec!["ripgrep".into()],
        }),
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&mock];
    // Empty set models the scoped-apply guard.
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();
    assert!(
        !actions
            .iter()
            .any(|a| matches!(a, PackageAction::Uninstall { .. })),
        "scoped apply (empty tracked set) must never prune: {actions:?}"
    );
}

#[test]
fn plan_never_prunes_user_package_absent_from_tracked_set() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    // cfgd only tracks a package whose Install ran, so a package the user
    // installed by hand (never in the tracked set) is never pruned even when
    // installed-and-not-desired.
    let mock = MockPackageManager::new("apt", true, vec!["vim", "git"]);
    let profile = test_profile(PackagesSpec {
        apt: Some(cfgd_core::config::AptSpec {
            file: None,
            packages: vec!["git".into()],
        }),
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&mock];
    // git is tracked; vim is a user package cfgd never installed.
    let cfgd_installed = cfgd_set(&["apt/git"]);
    let actions = plan_packages(&profile, &[], &managers, &cfgd_installed, &cx).unwrap();
    assert!(
        !actions
            .iter()
            .any(|a| matches!(a, PackageAction::Uninstall { .. })),
        "a user-installed package must never be pruned: {actions:?}"
    );
}

// --- go name-incoherence (identity) tests ---

#[test]
fn plan_go_no_reinstall_when_binary_already_present() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    // `installed` reports the BINARY `2fa`; `desired` carries the MODULE PATH
    // `rsc.io/2fa`. Identity-aware diffing must see them as the same package and
    // emit NO Install (the idempotency bug: a raw-string compare always
    // reinstalled).
    let mock = GoLikeMockManager::new(vec!["2fa"]);
    let profile = test_profile(PackagesSpec {
        go: vec!["rsc.io/2fa".into()],
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();
    assert!(
        actions.is_empty(),
        "binary already installed → no Install, no Uninstall: {actions:?}"
    );
}

#[test]
fn plan_go_install_carries_full_module_path() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    // When the binary is absent, the Install action must carry the ORIGINAL
    // module path so `go install` gets the full path.
    let mock = GoLikeMockManager::new(vec![]);
    let profile = test_profile(PackagesSpec {
        go: vec!["rsc.io/2fa".into()],
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();
    let install = actions.iter().find_map(|a| match a {
        PackageAction::Install { packages, .. } => Some(packages),
        _ => None,
    });
    assert_eq!(install, Some(&vec!["rsc.io/2fa".to_string()]));
}

#[test]
fn plan_go_prunes_dropped_tracked_binary() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    // Tracked as `go/2fa` (binary identity), still installed, dropped from
    // desired → Uninstall the binary `2fa`.
    let mock = GoLikeMockManager::new(vec!["2fa"]);
    let profile = test_profile(PackagesSpec {
        go: vec![],
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let cfgd_installed = cfgd_set(&["go/2fa"]);
    let actions = plan_packages(&profile, &[], &managers, &cfgd_installed, &cx).unwrap();
    let uninstall = actions.iter().find_map(|a| match a {
        PackageAction::Uninstall { packages, .. } => Some(packages),
        _ => None,
    });
    assert_eq!(
        uninstall,
        Some(&vec!["2fa".to_string()]),
        "prune must emit the binary identity, which is what go.uninstall removes"
    );
}

// --- stale-row self-heal (GC) tests ---

#[test]
fn stale_tracked_packages_reports_rows_whose_package_is_gone() {
    // bat tracked + still installed → not stale. ghost tracked + NOT installed
    // (out-of-band removal / partial uninstall failure) → stale, GC it.
    let mock = MockPackageManager::new("cargo", true, vec!["bat"]);
    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let cfgd_installed = cfgd_set(&["cargo/bat", "cargo/ghost"]);
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);

    let stale =
        cfgd_core::reconciler::stale_tracked_packages(&managers, &cfgd_installed, &cx).unwrap();
    assert_eq!(stale, vec![("cargo".to_string(), "ghost".to_string())]);
}

#[test]
fn stale_tracked_packages_skips_unavailable_managers() {
    // An unavailable manager cannot confirm absence, so its rows are never GC'd.
    let mock = MockPackageManager::new("cargo", false, vec![]);
    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let cfgd_installed = cfgd_set(&["cargo/anything"]);
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);

    let stale =
        cfgd_core::reconciler::stale_tracked_packages(&managers, &cfgd_installed, &cx).unwrap();
    assert!(
        stale.is_empty(),
        "unavailable manager rows must not be GC'd: {stale:?}"
    );
}

#[test]
fn stale_tracked_packages_uses_identity_for_go() {
    // go tracks by binary identity; a still-present binary is not stale even
    // though the tracked id differs from any module path.
    let mock = GoLikeMockManager::new(vec!["2fa"]);
    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let cfgd_installed = cfgd_set(&["go/2fa", "go/gone"]);
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);

    let stale =
        cfgd_core::reconciler::stale_tracked_packages(&managers, &cfgd_installed, &cx).unwrap();
    assert_eq!(stale, vec![("go".to_string(), "gone".to_string())]);
}

// --- Manifest parsing tests ---

#[test]
fn parse_brewfile_basic() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Brewfile");
    std::fs::write(
        &path,
        r#"# My Brewfile
tap "homebrew/cask"
tap "homebrew/core"

brew "ripgrep"
brew "fd"
brew "bat", restart_service: :changed

cask "firefox"
cask "visual-studio-code"

# macOS app store (ignored)
mas "Xcode", id: 497799835
"#,
    )
    .unwrap();

    let (taps, formulae, casks) = parse_brewfile(&path).unwrap();
    assert_eq!(taps, vec!["homebrew/cask", "homebrew/core"]);
    assert_eq!(formulae, vec!["ripgrep", "fd", "bat"]);
    assert_eq!(casks, vec!["firefox", "visual-studio-code"]);
}

#[test]
fn parse_brewfile_single_quotes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Brewfile");
    std::fs::write(&path, "brew 'ripgrep'\ncask 'firefox'\n").unwrap();

    let (_, formulae, casks) = parse_brewfile(&path).unwrap();
    assert_eq!(formulae, vec!["ripgrep"]);
    assert_eq!(casks, vec!["firefox"]);
}

#[test]
fn parse_apt_manifest_basic() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("packages.txt");
    std::fs::write(
        &path,
        "# System packages\ncurl\nwget\n\ngit\n# Dev tools\nbuild-essential\n",
    )
    .unwrap();

    let pkgs = parse_apt_manifest(&path).unwrap();
    assert_eq!(pkgs, vec!["curl", "wget", "git", "build-essential"]);
}

#[test]
fn parse_npm_package_json_basic() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("package.json");
    std::fs::write(
        &path,
        r#"{
  "name": "my-project",
  "dependencies": {
    "express": "^4.18.0",
    "lodash": "^4.17.0"
  },
  "devDependencies": {
    "typescript": "^5.0.0",
    "eslint": "^8.0.0"
  }
}"#,
    )
    .unwrap();

    let pkgs = parse_npm_package_json(&path).unwrap();
    assert_eq!(pkgs.len(), 4);
    assert!(pkgs.contains(&"express".to_string()));
    assert!(pkgs.contains(&"lodash".to_string()));
    assert!(pkgs.contains(&"typescript".to_string()));
    assert!(pkgs.contains(&"eslint".to_string()));
}

#[test]
fn parse_npm_package_json_no_deps() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("package.json");
    std::fs::write(&path, r#"{"name": "empty"}"#).unwrap();

    let pkgs = parse_npm_package_json(&path).unwrap();
    assert!(pkgs.is_empty());
}

#[test]
fn parse_cargo_toml_basic() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Cargo.toml");
    std::fs::write(
        &path,
        r#"[package]
name = "my-project"
version = "0.1.0"

[dependencies]
serde = "1.0"
tokio = { version = "1", features = ["full"] }
clap = "4"
"#,
    )
    .unwrap();

    let pkgs = parse_cargo_toml(&path).unwrap();
    assert_eq!(pkgs.len(), 3);
    assert!(pkgs.contains(&"serde".to_string()));
    assert!(pkgs.contains(&"tokio".to_string()));
    assert!(pkgs.contains(&"clap".to_string()));
}

#[test]
fn parse_cargo_toml_no_deps() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Cargo.toml");
    std::fs::write(
        &path,
        r#"[package]
name = "no-deps"
version = "0.1.0"
"#,
    )
    .unwrap();

    let pkgs = parse_cargo_toml(&path).unwrap();
    assert!(pkgs.is_empty());
}

#[test]
fn resolve_manifest_packages_merges_with_inline() {
    let dir = tempfile::tempdir().unwrap();

    // Create a Brewfile
    std::fs::write(
        dir.path().join("Brewfile"),
        "tap \"homebrew/cask\"\nbrew \"ripgrep\"\ncask \"firefox\"\n",
    )
    .unwrap();

    // Create an apt manifest
    std::fs::write(dir.path().join("packages.txt"), "curl\nwget\n").unwrap();

    // Create a Cargo.toml
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[dependencies]\nserde = \"1\"\n",
    )
    .unwrap();

    // Create a package.json
    std::fs::write(
        dir.path().join("package.json"),
        r#"{"dependencies": {"express": "^4"}}"#,
    )
    .unwrap();

    let mut packages = PackagesSpec {
        brew: Some(cfgd_core::config::BrewSpec {
            file: Some("Brewfile".into()),
            formulae: vec!["fd".into()],
            ..Default::default()
        }),
        apt: Some(cfgd_core::config::AptSpec {
            file: Some("packages.txt".into()),
            packages: vec!["git".into()],
        }),
        cargo: Some(cfgd_core::config::CargoSpec {
            file: Some("Cargo.toml".into()),
            packages: vec!["bat".into()],
        }),
        npm: Some(cfgd_core::config::NpmSpec {
            file: Some("package.json".into()),
            global: vec!["typescript".into()],
        }),
        ..Default::default()
    };

    resolve_manifests_fresh(&mut packages, dir.path()).unwrap();

    // Brew: inline + Brewfile merged
    let brew = packages.brew.as_ref().unwrap();
    assert!(brew.taps.contains(&"homebrew/cask".to_string()));
    assert!(brew.formulae.contains(&"fd".to_string())); // inline
    assert!(brew.formulae.contains(&"ripgrep".to_string())); // from Brewfile
    assert!(brew.casks.contains(&"firefox".to_string())); // from Brewfile

    // Apt: inline + file merged
    let apt = packages.apt.as_ref().unwrap();
    assert!(apt.packages.contains(&"git".to_string())); // inline
    assert!(apt.packages.contains(&"curl".to_string())); // from file
    assert!(apt.packages.contains(&"wget".to_string())); // from file

    // Cargo: inline + Cargo.toml merged
    let cargo = packages.cargo.as_ref().unwrap();
    assert!(cargo.packages.contains(&"bat".to_string())); // inline
    assert!(cargo.packages.contains(&"serde".to_string())); // from Cargo.toml

    // Npm: inline + package.json merged
    let npm = packages.npm.as_ref().unwrap();
    assert!(npm.global.contains(&"typescript".to_string())); // inline
    assert!(npm.global.contains(&"express".to_string())); // from package.json
}

#[test]
fn resolve_manifest_missing_file_skipped() {
    let dir = tempfile::tempdir().unwrap();

    let mut packages = PackagesSpec {
        brew: Some(cfgd_core::config::BrewSpec {
            file: Some("nonexistent-Brewfile".into()),
            formulae: vec!["fd".into()],
            ..Default::default()
        }),
        ..Default::default()
    };

    // Missing file should be silently skipped
    resolve_manifests_fresh(&mut packages, dir.path()).unwrap();

    let brew = packages.brew.as_ref().unwrap();
    assert_eq!(brew.formulae, vec!["fd"]); // only inline
}

#[test]
fn resolve_manifest_no_file_field_noop() {
    let dir = tempfile::tempdir().unwrap();

    let mut packages = PackagesSpec {
        brew: Some(cfgd_core::config::BrewSpec {
            file: None,
            formulae: vec!["fd".into()],
            ..Default::default()
        }),
        ..Default::default()
    };

    resolve_manifests_fresh(&mut packages, dir.path()).unwrap();

    let brew = packages.brew.as_ref().unwrap();
    assert_eq!(brew.formulae, vec!["fd"]);
}

#[test]
fn extract_brewfile_name_handles_variants() {
    assert_eq!(
        extract_brewfile_name(r#"brew "ripgrep""#),
        Some("ripgrep".to_string())
    );
    assert_eq!(
        extract_brewfile_name(r#"brew "bat", restart_service: :changed"#),
        Some("bat".to_string())
    );
    assert_eq!(
        extract_brewfile_name(r#"tap 'homebrew/cask'"#),
        Some("homebrew/cask".to_string())
    );
    assert_eq!(
        extract_brewfile_name(r#"cask "firefox""#),
        Some("firefox".to_string())
    );
}

#[test]
fn add_and_remove_new_managers() {
    let mut packages = PackagesSpec::default();

    add_package("apk", "curl", &mut packages).unwrap();
    assert_eq!(packages.apk, vec!["curl"]);

    add_package("pacman", "vim", &mut packages).unwrap();
    assert_eq!(packages.pacman, vec!["vim"]);

    add_package("zypper", "gcc", &mut packages).unwrap();
    assert_eq!(packages.zypper, vec!["gcc"]);

    add_package("yum", "wget", &mut packages).unwrap();
    assert_eq!(packages.yum, vec!["wget"]);

    add_package("pkg", "bash", &mut packages).unwrap();
    assert_eq!(packages.pkg, vec!["bash"]);

    add_package("snap", "nvim", &mut packages).unwrap();
    assert_eq!(packages.snap.as_ref().unwrap().packages, vec!["nvim"]);

    add_package("flatpak", "org.gimp.GIMP", &mut packages).unwrap();
    assert_eq!(
        packages.flatpak.as_ref().unwrap().packages,
        vec!["org.gimp.GIMP"]
    );

    add_package("nix", "ripgrep", &mut packages).unwrap();
    assert_eq!(packages.nix, vec!["ripgrep"]);

    add_package("go", "golang.org/x/tools/gopls", &mut packages).unwrap();
    assert_eq!(packages.go, vec!["golang.org/x/tools/gopls"]);

    // Idempotent
    add_package("apk", "curl", &mut packages).unwrap();
    assert_eq!(packages.apk, vec!["curl"]);

    // Remove
    let removed = remove_package("apk", "curl", &mut packages).unwrap();
    assert!(removed);
    assert!(packages.apk.is_empty());

    let removed = remove_package("pacman", "vim", &mut packages).unwrap();
    assert!(removed);
    assert!(packages.pacman.is_empty());

    let removed = remove_package("snap", "nvim", &mut packages).unwrap();
    assert!(removed);

    let removed = remove_package("flatpak", "org.gimp.GIMP", &mut packages).unwrap();
    assert!(removed);

    let removed = remove_package("nix", "ripgrep", &mut packages).unwrap();
    assert!(removed);

    let removed = remove_package("go", "golang.org/x/tools/gopls", &mut packages).unwrap();
    assert!(removed);
}

#[test]
fn plan_with_new_managers() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let apk = MockPackageManager::new("apk", true, vec!["curl"]);
    let pacman = MockPackageManager::new("pacman", true, vec![]);
    let snap = MockPackageManager::new("snap", false, vec![]).with_bootstrap();

    let profile = test_profile(PackagesSpec {
        apk: vec!["curl".into(), "git".into()],
        pacman: vec!["neovim".into()],
        snap: Some(cfgd_core::config::SnapSpec {
            packages: vec!["nvim".into()],
            classic: vec![],
        }),
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&apk, &pacman, &snap];
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();

    // apk: git is missing → Install
    assert!(actions.iter().any(|a| matches!(
        a,
        PackageAction::Install {
            manager,
            packages,
            ..
        } if manager == "apk" && packages.contains(&"git".to_string())
    )));

    // pacman: neovim missing → Install
    assert!(actions.iter().any(|a| matches!(
        a,
        PackageAction::Install {
            manager,
            packages,
            ..
        } if manager == "pacman" && packages.contains(&"neovim".to_string())
    )));

    // snap: unavailable but bootstrappable → Install planned optimistically
    // (provisioning is a separate Bootstrap-phase concern)
    assert!(actions.iter().any(|a| matches!(
        a,
        PackageAction::Install { manager, packages, .. }
            if manager == "snap" && packages.contains(&"nvim".to_string())
    )));
}

#[test]
fn desired_packages_for_new_managers() {
    let profile = test_profile(PackagesSpec {
        apk: vec!["curl".into()],
        pacman: vec!["vim".into()],
        zypper: vec!["gcc".into()],
        yum: vec!["wget".into()],
        pkg: vec!["bash".into()],
        snap: Some(cfgd_core::config::SnapSpec {
            packages: vec!["nvim".into()],
            classic: vec!["code".into()],
        }),
        flatpak: Some(cfgd_core::config::FlatpakSpec {
            packages: vec!["org.gimp.GIMP".into()],
            remote: None,
        }),
        nix: vec!["ripgrep".into()],
        go: vec!["golang.org/x/tools/gopls".into()],
        ..Default::default()
    });

    assert_eq!(
        cfgd_core::config::desired_packages_for("apk", &profile),
        vec!["curl"]
    );
    assert_eq!(
        cfgd_core::config::desired_packages_for("pacman", &profile),
        vec!["vim"]
    );
    assert_eq!(
        cfgd_core::config::desired_packages_for("zypper", &profile),
        vec!["gcc"]
    );
    assert_eq!(
        cfgd_core::config::desired_packages_for("yum", &profile),
        vec!["wget"]
    );
    assert_eq!(
        cfgd_core::config::desired_packages_for("pkg", &profile),
        vec!["bash"]
    );
    // snap merges packages + classic
    let snap_desired = cfgd_core::config::desired_packages_for("snap", &profile);
    assert!(snap_desired.contains(&"nvim".to_string()));
    assert!(snap_desired.contains(&"code".to_string()));

    assert_eq!(
        cfgd_core::config::desired_packages_for("flatpak", &profile),
        vec!["org.gimp.GIMP"]
    );
    assert_eq!(
        cfgd_core::config::desired_packages_for("nix", &profile),
        vec!["ripgrep"]
    );
    assert_eq!(
        cfgd_core::config::desired_packages_for("go", &profile),
        vec!["golang.org/x/tools/gopls"]
    );
}

#[test]
fn yum_skipped_when_dnf_available() {
    // yum_manager().is_available() returns false when dnf is present
    // Cannot directly test this without the actual system, but this verifies
    // the manager's name is correct
    let yum = yum_manager();
    assert_eq!(yum.name(), "yum");
    assert!(yum.bootstrap_plan().is_none());
}

#[test]
fn custom_manager_desired_packages() {
    let profile = test_profile(PackagesSpec {
        custom: vec![cfgd_core::config::CustomManagerSpec {
            name: "mypm".to_string(),
            check: "true".to_string(),
            list_installed: "echo".to_string(),
            install: "echo".to_string(),
            uninstall: "echo".to_string(),
            update: None,
            packages: vec!["toolA".to_string(), "toolB".to_string()],
        }],
        ..Default::default()
    });
    let desired = cfgd_core::config::desired_packages_for("mypm", &profile);
    assert_eq!(desired, vec!["toolA".to_string(), "toolB".to_string()]);
}

// --- strip_version_suffix / strip_arch_suffix ---

// --- parse_simple_lines ---

// --- parse_dnf_lines ---

// --- parse_yum_lines ---

// --- parse_apk_lines ---

// --- parse_zypper_lines ---

// --- parse_pkg_lines ---

// --- apply_packages ---

#[test]
fn apply_packages_install() {
    let mock = MockPackageManager::new("cargo", true, vec![]);
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let actions = vec![PackageAction::Install {
        manager: "cargo".into(),
        packages: vec!["bat".into(), "fd-find".into()],
        origin: "local".into(),
    }];
    let managers: Vec<&dyn PackageManager> = vec![&mock];
    apply_packages(&actions, &managers, &cx).unwrap();
    let installs = mock.installs.lock().unwrap();
    assert_eq!(installs.len(), 1);
    assert_eq!(installs[0], vec!["bat", "fd-find"]);
}

#[test]
fn apply_packages_uninstall() {
    let mock = MockPackageManager::new("cargo", true, vec!["bat"]);
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let actions = vec![PackageAction::Uninstall {
        manager: "cargo".into(),
        packages: vec!["bat".into()],
        origin: "local".into(),
    }];
    let managers: Vec<&dyn PackageManager> = vec![&mock];
    apply_packages(&actions, &managers, &cx).unwrap();
    let uninstalls = mock.uninstalls.lock().unwrap();
    assert_eq!(uninstalls.len(), 1);
}

#[test]
fn apply_packages_skip_no_error() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let actions = vec![PackageAction::Skip {
        manager: "snap".into(),
        reason: "not available".into(),
        origin: "local".into(),
    }];
    apply_packages(&actions, &[], &cx).unwrap();
}

#[test]
fn plan_skip_unavailable_no_bootstrap() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let mock = MockPackageManager::new("snap", false, vec![]);
    let profile = test_profile(PackagesSpec {
        snap: Some(cfgd_core::config::SnapSpec {
            packages: vec!["core".into()],
            classic: vec![],
        }),
        ..Default::default()
    });
    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();

    assert_eq!(actions.len(), 1);
    match &actions[0] {
        PackageAction::Skip {
            manager, reason, ..
        } => {
            assert_eq!(manager, "snap");
            assert!(reason.contains("not available"), "reason: {reason}");
        }
        other => panic!("expected Skip, got: {other:?}"),
    }
}

// --- resolve_manifest_packages_cached ---

#[test]
fn resolve_manifest_packages_brewfile() {
    let dir = tempfile::tempdir().unwrap();
    let brewfile = dir.path().join("Brewfile");
    std::fs::write(
        &brewfile,
        "brew \"ripgrep\"\nbrew \"fd\"\ncask \"firefox\"\ntap \"homebrew/cask\"\n",
    )
    .unwrap();

    let mut spec = PackagesSpec {
        brew: Some(cfgd_core::config::BrewSpec {
            file: Some("Brewfile".into()),
            formulae: vec!["existing".into()],
            ..Default::default()
        }),
        ..Default::default()
    };

    resolve_manifests_fresh(&mut spec, dir.path()).unwrap();
    let brew = spec.brew.unwrap();
    assert!(brew.formulae.contains(&"ripgrep".to_string()));
    assert!(brew.formulae.contains(&"fd".to_string()));
    assert!(brew.formulae.contains(&"existing".to_string()));
    assert!(brew.casks.contains(&"firefox".to_string()));
    assert!(brew.taps.contains(&"homebrew/cask".to_string()));
}

#[test]
fn resolve_manifest_packages_apt_file() {
    let dir = tempfile::tempdir().unwrap();
    let apt_file = dir.path().join("packages.apt.txt");
    std::fs::write(&apt_file, "git\ncurl\n# comment\n\n").unwrap();

    let mut spec = PackagesSpec {
        apt: Some(cfgd_core::config::AptSpec {
            file: Some("packages.apt.txt".into()),
            packages: vec![],
        }),
        ..Default::default()
    };

    resolve_manifests_fresh(&mut spec, dir.path()).unwrap();
    let apt = spec.apt.unwrap();
    assert!(apt.packages.contains(&"git".to_string()));
    assert!(apt.packages.contains(&"curl".to_string()));
    assert!(!apt.packages.contains(&"# comment".to_string()));
}

// --- stderr_lossy ---

// --- installed_packages_with_versions parse tests ---

// --- winget output parsing ---

// --- chocolatey output parsing ---

// --- scoop output parsing ---

// --- package_aliases tests ---

#[test]
fn test_simple_manager_package_aliases_via_trait() {
    // Verify the trait dispatch works correctly for apt
    let apt = apt_manager();
    let aliases = apt.package_aliases("fd").unwrap();
    assert_eq!(aliases, vec!["fd-find"]);

    let aliases = apt.package_aliases("bat").unwrap();
    assert_eq!(aliases, vec!["batcat"]);

    let aliases = apt.package_aliases("git").unwrap();
    assert!(aliases.is_empty());
}

#[test]
fn test_simple_manager_package_aliases_dnf_via_trait() {
    let dnf = dnf_manager();
    let aliases = dnf.package_aliases("nvim").unwrap();
    assert_eq!(aliases, vec!["neovim"]);

    let aliases = dnf.package_aliases("curl").unwrap();
    assert!(aliases.is_empty());
}

#[test]
fn test_simple_manager_no_aliases_for_pacman() {
    let pacman = pacman_manager();
    let aliases = pacman.package_aliases("fd").unwrap();
    assert!(aliases.is_empty());
}

// --- parse_dnf_yum_lines edge cases ---

// --- parse_winget_list edge cases ---

// --- parse_choco_list edge cases ---

// --- parse_scoop_list edge cases ---

// --- bootstrap-method cascade tests ---
//
// The per-manager plans live beside each manager; these pin the two shared
// cascade detectors every one of those plans resolves its method through.

#[cfg(target_os = "linux")]
#[test]
fn detect_system_method_names_only_a_manager_this_host_can_run() {
    // The detector answers `None` rather than a hopeful default: a plan's
    // method is binding at execution, so naming a manager that is not here
    // would be a guaranteed failure. Whichever it picks, the command that
    // would run it must resolve.
    let runnable = |tool: &str| {
        cfgd_core::command_available_with_seam(&crate::packages::shared::tool_seam_var(tool), tool)
    };
    // snap's real arms: every Linux mediator, and no FreeBSD port. A manager
    // that declines an arm must never have it named, or the plan binds
    // execution to a step the cascade skips.
    let snap_arms = shared::MediatedArms {
        brew: None,
        arms: &[
            ("apt", &["snapd"]),
            ("dnf", &["snapd"]),
            ("zypper", &["snapd"]),
            ("pkg", &[]),
        ],
    };
    match shared::detect_system_method(&snap_arms, &|_| false) {
        Some("apt") => assert!(runnable("apt-get")),
        Some("dnf") => assert!(runnable("dnf")),
        Some("zypper") => assert!(runnable("zypper")),
        Some(other) => panic!("expected apt, dnf, or zypper, got: {other}"),
        None => assert!(
            !["apt-get", "dnf", "zypper"].into_iter().any(runnable),
            "a runnable system manager must not be answered with None"
        ),
    }
}

/// A plan's method is binding at execution, so the detector may only name an
/// arm the cascade will actually run: a manager with no FreeBSD port declines
/// `pkg`, and naming it anyway would bind the provision to a step
/// `bootstrap_system_arms` skips.
///
/// Every arm is answered from `delivered` alone here — an emptied `PATH` and
/// no tool seams leave the host with nothing to offer — so the two answers
/// differ only in what the manager declares.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn detect_system_method_names_the_pkg_arm_only_for_a_manager_that_declares_one() {
    let _path_excl = cfgd_core::test_helpers::path_env_mutation_guard();
    let _path = cfgd_core::test_helpers::EnvVarGuard::set("PATH", "");
    let _seams: Vec<_> = [
        crate::seams::APT_GET_BIN_ENV,
        crate::seams::DNF_BIN_ENV,
        crate::seams::ZYPPER_BIN_ENV,
        crate::seams::PKG_BIN_ENV,
    ]
    .into_iter()
    .map(cfgd_core::test_helpers::EnvVarGuard::unset)
    .collect();
    let ported = shared::MediatedArms {
        brew: None,
        arms: &[
            ("apt", &["golang"]),
            ("dnf", &["golang"]),
            ("zypper", &["golang"]),
            ("pkg", &["lang/go"]),
        ],
    };
    let unported = shared::MediatedArms {
        brew: None,
        arms: &[
            ("apt", &["snapd"]),
            ("dnf", &["snapd"]),
            ("zypper", &["snapd"]),
            ("pkg", &[]),
        ],
    };
    assert_eq!(
        shared::detect_system_method(&ported, &|m| m == "pkg"),
        Some("pkg"),
        "a manager with a port is planned through the pkg this run delivers"
    );
    assert_eq!(
        shared::detect_system_method(&unported, &|m| m == "pkg"),
        None,
        "a manager with no port is never planned through pkg"
    );
}

#[test]
fn detect_brew_system_method_returns_valid_manager() {
    // detect_brew_system_method cascades brew → apt → dnf → pkg → fallback
    let arms = shared::MediatedArms {
        brew: Some("pipx"),
        arms: &[
            ("apt", &["pipx"]),
            ("dnf", &["pipx"]),
            ("pkg", &["devel/py-pipx"]),
        ],
    };
    let method = shared::detect_brew_system_method(&arms, "pip", &|_| false);
    assert!(
        ["brew", "apt", "dnf", "pkg", "pip"].contains(&method),
        "expected brew, apt, dnf, pkg, or pip, got: {}",
        method
    );
}

/// One mediated manager, by the name its registry entry carries.
fn mediated_manager(name: &str) -> Box<dyn PackageManager> {
    match name {
        "npm" => Box::new(super::npm::NpmManager),
        "pipx" => Box::new(super::pipx::PipxManager),
        "go" => Box::new(super::go::GoInstallManager),
        "cargo" => Box::new(super::cargo::CargoManager),
        other => panic!("{other} declares no mediated arms"),
    }
}

/// Every arm a mediated manager declares installs through that arm's OWN
/// manager: the verb comes from the family's or the Windows manager's own
/// install declaration, and the package names from that repository. Driven
/// through each manager's real `bootstrap` with the method a plan would have
/// named, so the argv asserted here is the argv an apply runs.
///
/// The Windows arms are driven on any host. A planned method is binding, so the
/// apply looks its arm up in both tables and answers for the arm the plan named
/// rather than re-judging it against the host it woke up on.
#[test]
#[serial_test::serial]
fn every_mediated_arm_installs_through_its_own_managers_argv() {
    let _dirs = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
    // cargo's arms deliver rustup alone, so its bootstrap settles a toolchain
    // behind every one of them; the shim catches that second spawn.
    let rustup = cfgd_core::test_helpers::ToolShim::install(
        &crate::seams::tool_seam_var("rustup"),
        0,
        "",
        "",
    );

    // winget's install argv is one shape whatever the id, so the flags are
    // spelled once here rather than per row.
    let winget = |id: &str| {
        format!("install --id {id} --silent --accept-package-agreements --accept-source-agreements")
    };
    let winget_seam = crate::seams::tool_seam_var("winget");
    let choco_seam = crate::seams::tool_seam_var("choco");
    let scoop_seam = crate::seams::tool_seam_var("scoop");
    // (manager, planned method, the arm's own seam, the argv it must log)
    let cases: Vec<(&str, &str, &str, String)> = vec![
        (
            "npm",
            "pacman",
            crate::seams::PACMAN_BIN_ENV,
            "-S --noconfirm nodejs npm".into(),
        ),
        (
            "npm",
            "apk",
            crate::seams::APK_BIN_ENV,
            "add nodejs npm".into(),
        ),
        (
            "npm",
            "yum",
            crate::seams::YUM_BIN_ENV,
            "install -y nodejs npm".into(),
        ),
        (
            "npm",
            "zypper",
            crate::seams::ZYPPER_BIN_ENV,
            "install -y nodejs24 npm24".into(),
        ),
        (
            "npm",
            "winget",
            winget_seam.as_str(),
            winget("OpenJS.NodeJS.LTS"),
        ),
        (
            "npm",
            "chocolatey",
            choco_seam.as_str(),
            "install -y nodejs-lts".into(),
        ),
        (
            "npm",
            "scoop",
            scoop_seam.as_str(),
            "install nodejs-lts".into(),
        ),
        (
            "pipx",
            "pacman",
            crate::seams::PACMAN_BIN_ENV,
            "-S --noconfirm python-pipx".into(),
        ),
        ("pipx", "apk", crate::seams::APK_BIN_ENV, "add pipx".into()),
        (
            "pipx",
            "zypper",
            crate::seams::ZYPPER_BIN_ENV,
            "install -y python3-pipx".into(),
        ),
        (
            "pipx",
            "chocolatey",
            choco_seam.as_str(),
            "install -y pipx".into(),
        ),
        ("pipx", "scoop", scoop_seam.as_str(), "install pipx".into()),
        (
            "go",
            "pacman",
            crate::seams::PACMAN_BIN_ENV,
            "-S --noconfirm go".into(),
        ),
        ("go", "apk", crate::seams::APK_BIN_ENV, "add go".into()),
        (
            "go",
            "yum",
            crate::seams::YUM_BIN_ENV,
            "install -y golang".into(),
        ),
        (
            "go",
            "zypper",
            crate::seams::ZYPPER_BIN_ENV,
            "install -y go".into(),
        ),
        ("go", "winget", winget_seam.as_str(), winget("GoLang.Go")),
        (
            "go",
            "chocolatey",
            choco_seam.as_str(),
            "install -y golang".into(),
        ),
        ("go", "scoop", scoop_seam.as_str(), "install go".into()),
        (
            "cargo",
            "winget",
            winget_seam.as_str(),
            winget("Rustlang.Rustup"),
        ),
        (
            "cargo",
            "chocolatey",
            choco_seam.as_str(),
            "install -y rustup.install".into(),
        ),
        (
            "cargo",
            "scoop",
            scoop_seam.as_str(),
            "install rustup".into(),
        ),
    ];

    for (manager, method, seam, expected) in cases {
        let shim = cfgd_core::test_helpers::ToolShim::install(seam, 0, "", "");
        let (printer, _buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let cx = cfgd_core::test_helpers::test_bootstrap_context(&printer).for_provision(method);
        mediated_manager(manager)
            .bootstrap(&cx)
            .unwrap_or_else(|e| panic!("{manager} via {method} must install: {e}"));
        let logged = shim.argv_log();
        assert!(
            logged.lines().any(|line| line.trim() == expected),
            "{manager} via {method} must spawn `{expected}`, logged: {logged}"
        );
    }

    let toolchain = rustup.argv_log();
    assert_eq!(
        toolchain
            .lines()
            .filter(|line| line.trim() == "default stable")
            .count(),
        3,
        "each of cargo's three arms settles the toolchain behind it: {toolchain}"
    );

    // pipx's winget arm is the one arm that installs something other than the
    // tool: winget delivers a Python interpreter and the pip step behind it
    // installs pipx with it. Both spawns are asserted rather than the arm
    // alone, each through its own seam, so the row runs on every host.
    {
        let pip = cfgd_core::test_helpers::ToolShim::install(
            &crate::seams::tool_seam_var("pip"),
            0,
            "",
            "",
        );
        let shim = cfgd_core::test_helpers::ToolShim::install(
            &crate::seams::tool_seam_var("winget"),
            0,
            "",
            "",
        );
        let (printer, _buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let cx = cfgd_core::test_helpers::test_bootstrap_context(&printer).for_provision("winget");
        mediated_manager("pipx")
            .bootstrap(&cx)
            .expect("pipx via winget must install");
        let interpreter = winget("Python.Python.3.13");
        let logged = shim.argv_log();
        assert!(
            logged.lines().any(|line| line.trim() == interpreter),
            "pipx via winget must spawn `{interpreter}`, logged: {logged}"
        );
        let pip_log = pip.argv_log();
        assert!(
            pip_log
                .lines()
                .any(|line| line.trim() == "install --user pipx"),
            "the pip step behind the winget arm installs pipx, logged: {pip_log}"
        );
    }
}

/// The winget route registers the directory its pip came from.
///
/// A Windows installer adds the interpreter's directory to the user's `PATH` in
/// the registry, which this process cannot see, so nothing later in the run
/// would resolve that pip or the pipx the step below lands beside it.
/// `command_path` searches what a bootstrap registered as well as `$PATH`, and
/// this is what puts it there.
#[test]
#[serial_test::serial]
fn the_winget_route_registers_the_directory_its_pip_came_from() {
    let _dirs = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
    let _winget = cfgd_core::test_helpers::ToolShim::install(
        &crate::seams::tool_seam_var("winget"),
        0,
        "",
        "",
    );
    let _pip =
        cfgd_core::test_helpers::ToolShim::install(&crate::seams::tool_seam_var("pip"), 0, "", "");
    let planted = std::path::PathBuf::from(
        std::env::var(crate::seams::tool_seam_var("pip")).expect("the seam is set"),
    );
    let interpreter_dir = planted.parent().expect("the shim has a directory");

    let (printer, _buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let cx = cfgd_core::test_helpers::test_bootstrap_context(&printer).for_provision("winget");
    mediated_manager("pipx")
        .bootstrap(&cx)
        .expect("pipx via winget must install");

    let registered = cfgd_core::bootstrapped_path_dirs();
    assert!(
        registered.iter().any(|dir| dir == interpreter_dir),
        "the run must keep resolving what the interpreter carries: {registered:?}"
    );
}

/// A two-step route names the tool that actually failed.
///
/// winget did its half: it installed the interpreter it packages. When the pip
/// behind it cannot be found, or runs and fails, the refusal has to say pip, or
/// the reader goes off checking a winget that worked and re-runs a plan that
/// will fail the same way forever.
#[test]
#[serial_test::serial]
fn a_failed_pip_step_behind_the_winget_arm_names_pip_and_not_winget() {
    let _dirs = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
    let _winget = cfgd_core::test_helpers::ToolShim::install(
        &crate::seams::tool_seam_var("winget"),
        0,
        "",
        "",
    );

    let refusal = |cx_printer: &cfgd_core::output::Printer| {
        let cx =
            cfgd_core::test_helpers::test_bootstrap_context(cx_printer).for_provision("winget");
        mediated_manager("pipx")
            .bootstrap(&cx)
            .expect_err("the pip step behind the arm did not finish")
            .to_string()
    };

    // pip ran and exited non-zero, carrying its own diagnostic.
    let (printer, _buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let _pip = cfgd_core::test_helpers::ToolShim::install(
        &crate::seams::tool_seam_var("pip"),
        1,
        "",
        "no matching dist",
    );
    let failed = refusal(&printer);
    assert!(
        failed.contains("pip could not finish installing pipx")
            && failed.contains("no matching dist"),
        "the refusal names pip and carries what pip said: {failed}"
    );
    assert!(
        !failed.contains("winget could not install"),
        "winget installed what it packages, so it is not the failing party: {failed}"
    );
    drop(_pip);

    // No pip at all after the arm ran: the same attribution, no diagnostic to
    // carry. Every route to a pip this host holds is closed, or the machine
    // answers for the one the interpreter never left behind: `PATH`, both
    // seams, the `%LOCALAPPDATA%` tree a Windows installer writes into, and the
    // `py` launcher Windows keeps beside itself, which a real Python install
    // leaves at `%SystemRoot%\py.exe` and which really did run a
    // `pip install --user pipx` here.
    let _path_excl = cfgd_core::test_helpers::path_env_mutation_guard();
    let _path = cfgd_core::test_helpers::EnvVarGuard::set("PATH", "");
    let _pip_seam =
        cfgd_core::test_helpers::EnvVarGuard::unset(&crate::seams::tool_seam_var("pip"));
    let _pip3_seam =
        cfgd_core::test_helpers::EnvVarGuard::unset(&crate::seams::tool_seam_var("pip3"));
    let empty = tempfile::tempdir().expect("tempdir");
    let empty_dir = empty.path().to_string_lossy().into_owned();
    let _local_appdata = cfgd_core::with_test_dir_env("LOCALAPPDATA", Some(empty_dir.as_str()));
    let _system_root = cfgd_core::test_helpers::EnvVarGuard::set("SystemRoot", empty_dir.as_str());
    let (printer, _buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let absent = refusal(&printer);
    assert!(
        absent.contains("pip could not finish installing pipx"),
        "an absent pip is still pip's half of the route: {absent}"
    );
    assert!(
        !absent.contains("which is not available on this host"),
        "winget is here and ran; it is not the thing that went missing: {absent}"
    );
}

/// A pip the reader nominated through the seam is the route's pip, and its
/// failure ends the route.
///
/// The host's own pip is on `PATH` and works. If the seam were merely one
/// candidate among the names `pip_tool_order` walks, the route would retry
/// against that one, install pipx for real on the machine running the suite,
/// and report a success the reader's pip never had.
#[test]
#[serial_test::serial]
fn a_failing_seam_pip_is_never_retried_against_the_hosts_own_pip() {
    let _dirs = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
    let _memo = cfgd_core::test_helpers::CommandPathMemoTtlGuard::always_expired();
    let _winget = cfgd_core::test_helpers::ToolShim::install(
        &crate::seams::tool_seam_var("winget"),
        0,
        "",
        "",
    );
    let _seam = cfgd_core::test_helpers::ToolShim::install(
        &crate::seams::tool_seam_var("pip"),
        1,
        "",
        "no matching dist",
    );

    // A pip that answers every argv with success, reachable by bare name.
    let host = tempfile::tempdir().expect("tempdir");
    cfgd_core::test_helpers::write_tool_shim(
        host.path(),
        "pip",
        &[cfgd_core::test_helpers::ShimArm::always("", "", 0)],
    );
    let _path_excl = cfgd_core::test_helpers::path_env_mutation_guard();
    let _path = cfgd_core::test_helpers::EnvVarGuard::set(
        "PATH",
        host.path().to_str().expect("utf-8 tempdir"),
    );

    let (printer, _buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let cx = cfgd_core::test_helpers::test_bootstrap_context(&printer).for_provision("winget");
    let err = mediated_manager("pipx")
        .bootstrap(&cx)
        .expect_err("the pip the seam names failed, so the route did")
        .to_string();
    assert!(
        err.contains("pip could not finish installing pipx") && err.contains("no matching dist"),
        "the refusal carries what the seam's own pip said: {err}"
    );
}

/// The same attribution on cargo's two-step route: a Windows mediator installs
/// rustup, and the toolchain rustup then fails to fetch is rustup's failure,
/// not the mediator's.
#[test]
#[serial_test::serial]
fn a_failed_toolchain_step_behind_a_windows_arm_names_rustup_and_not_the_mediator() {
    let _dirs = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
    let _rustup = cfgd_core::test_helpers::ToolShim::install(
        &crate::seams::tool_seam_var("rustup"),
        1,
        "",
        "could not download",
    );
    // All three Windows arms deliver rustup alone and reach the toolchain step
    // through the same call, so each one can point the blame at its own
    // mediator.
    for (method, tool) in [
        ("winget", "winget"),
        ("chocolatey", "choco"),
        ("scoop", "scoop"),
    ] {
        let _mediator = cfgd_core::test_helpers::ToolShim::install(
            &crate::seams::tool_seam_var(tool),
            0,
            "",
            "",
        );
        let (printer, _buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let cx = cfgd_core::test_helpers::test_bootstrap_context(&printer).for_provision(method);
        let err = mediated_manager("cargo")
            .bootstrap(&cx)
            .expect_err("the toolchain step behind the arm did not finish")
            .to_string();
        assert!(
            err.contains("rustup could not finish installing cargo")
                && err.contains("could not download"),
            "the refusal names rustup and carries what rustup said: {err}"
        );
        assert!(
            !err.contains(&format!("{method} could not install")),
            "{method} installed the rustup it packages, so it is not the failing party: {err}"
        );
    }
}

/// An arm a mediator declined is not a route, so a plan that somehow named one
/// is refused rather than answered with the Linux names.
///
/// The refusal says the manager does not package the tool, which is a different
/// fact from the manager being absent: yum really is on a RHEL 7 host, so
/// "re-run to re-plan" would send the reader round a circle that never closes.
#[test]
#[serial_test::serial]
fn a_mediator_that_declined_an_arm_refuses_a_plan_naming_it() {
    let _dirs = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
    for (manager, method, seam) in [
        ("pipx", "yum", crate::seams::YUM_BIN_ENV),
        ("cargo", "apt", crate::seams::APT_GET_BIN_ENV),
        ("cargo", "pkg", crate::seams::PKG_BIN_ENV),
    ] {
        let shim = cfgd_core::test_helpers::ToolShim::install(seam, 0, "", "");
        let (printer, _buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let cx = cfgd_core::test_helpers::test_bootstrap_context(&printer).for_provision(method);
        let err = mediated_manager(manager)
            .bootstrap(&cx)
            .expect_err("a declined arm installs nothing");
        let msg = err.to_string();
        assert!(
            msg.contains(&format!(
                "installs {manager} via {method}, which does not package it"
            )),
            "the refusal names the manager, the method and the reason: {msg}"
        );
        assert_eq!(
            shim.invocation_count(),
            0,
            "a declined arm spawns nothing: {}",
            shim.argv_log()
        );
    }
}

/// A host carrying none of winget, chocolatey and scoop refuses a plan that
/// named one of them, and spawns nothing: the mediator went away between the
/// plan and the apply, which is a re-plan rather than a substitution.
#[test]
#[serial_test::serial]
fn a_plan_naming_a_windows_mediator_this_host_lacks_is_refused_without_a_spawn() {
    let _dirs = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
    let _seams: Vec<_> = ["winget", "choco", "scoop"]
        .into_iter()
        .map(|tool| cfgd_core::test_helpers::EnvVarGuard::unset(&crate::seams::tool_seam_var(tool)))
        .collect();
    let _path_excl = cfgd_core::test_helpers::path_env_mutation_guard();
    let _path = cfgd_core::test_helpers::EnvVarGuard::set("PATH", "");

    for method in ["winget", "chocolatey", "scoop"] {
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let cx = cfgd_core::test_helpers::test_bootstrap_context(&printer).for_provision(method);
        let err = super::npm::NpmManager
            .bootstrap(&cx)
            .expect_err("no mediator is here to run the planned arm");
        let msg = err.to_string();
        assert!(
            msg.contains(&format!("installs npm via {method}"))
                && msg.contains("not available on this host"),
            "the refusal names the planned method and says it is gone: {msg}"
        );
        assert!(
            !cfgd_core::test_helpers::captured_text(&buf).contains("Installing"),
            "nothing was spawned: {}",
            cfgd_core::test_helpers::captured_text(&buf)
        );
    }
}

// --- pip user-scripts directory (the pipx `pip` arm's declared dir) ---

#[test]
fn a_pip_version_banner_yields_the_interpreter_version() {
    assert_eq!(
        shared::parse_pip_python_version(
            r"pip 25.2 from C:\Python314\Lib\site-packages\pip (python 3.14)"
        )
        .as_deref(),
        Some("3.14")
    );
    assert_eq!(
        shared::parse_pip_python_version(
            "pip 24.0 from /usr/lib/python3/dist-packages/pip (python 3.12)"
        )
        .as_deref(),
        Some("3.12")
    );
    // A banner without the tail names no version, and no version means no
    // declared directory — never a guessed one.
    assert_eq!(shared::parse_pip_python_version("pip 24.0"), None);
    assert_eq!(shared::parse_pip_python_version("pip 24.0 (python )"), None);
}

#[test]
fn the_windows_user_scripts_dir_is_appdata_plus_the_dotless_version() {
    // The value that reaches the generated env file is the FOLDED one, so the
    // assertion is made on the plan rather than on the composed `PathBuf`.
    let plan = cfgd_core::providers::BootstrapPlan::new("pip").creating(
        shared::compose_pip_user_scripts_dir(r"C:\Users\t\AppData\Roaming", "3.14"),
    );
    assert_eq!(
        plan.creates_path_dirs,
        vec!["C:/Users/t/AppData/Roaming/Python/Python314/Scripts".to_string()]
    );
}

#[test]
fn an_unreadable_windows_scripts_dir_is_declared_as_nothing() {
    for (appdata, version) in [
        (r"C:\Users\t\AppData\Roaming", "3"),   // no minor
        (r"C:\Users\t\AppData\Roaming", "3.x"), // not a number
        (r"C:\Users\t\AppData\Roaming", ""),    // nothing at all
        ("", "3.14"),                           // no roaming root
    ] {
        assert_eq!(
            shared::compose_pip_user_scripts_dir(appdata, version),
            None,
            "APPDATA {appdata:?} + version {version:?} must name no directory"
        );
    }
}

#[cfg(unix)]
#[test]
fn the_unix_pip_arm_declares_the_home_local_bin() {
    let home = tempfile::tempdir().unwrap();
    cfgd_core::with_test_home(home.path(), || {
        assert_eq!(
            shared::pip_user_scripts_dir("pip3"),
            Some(home.path().join(".local").join("bin")),
            "the unix arm names one dir for every interpreter, and probes nothing"
        );
    });
}

#[cfg(windows)]
#[test]
fn the_windows_pip_arm_declares_a_scripts_dir_under_roaming_appdata() {
    let _guard = cfgd_core::test_helpers::path_env_read_guard();
    let pip_present = ["pip3", "pip"]
        .iter()
        .any(|t| cfgd_core::command_available(t));
    let plan = super::pipx::PipxManager.bootstrap_plan();

    match plan {
        None => assert!(!pip_present, "a resolvable pip owes the pip arm a plan"),
        Some(p) if p.method == "pip" => {
            let appdata =
                cfgd_core::to_posix_string(cfgd_core::dir_env("APPDATA").unwrap_or_default());
            assert!(!appdata.is_empty(), "a Windows host without APPDATA");
            assert_eq!(
                p.creates_path_dirs.len(),
                1,
                "the pip arm declares exactly the user scripts dir: {:?}",
                p.creates_path_dirs
            );
            let dir = &p.creates_path_dirs[0];
            assert!(
                dir.starts_with(&format!("{appdata}/Python/Python")) && dir.ends_with("/Scripts"),
                "declared dir is not the nt_user scripts dir: {dir}"
            );
        }
        // brew or a system manager answered the cascade first; that arm lands
        // pipx on the system PATH and declares nothing of its own.
        Some(_) => {}
    }
}

// --- extract_caveats tests ---

// --- strip_sudo_for_exec tests ---

// --- SimpleManager display_cmd tests ---

// --- SimpleManager constructor verification ---

// --- SimpleManager trait dispatch ---

// --- parse_apk_lines edge cases ---

// --- parse_zypper_lines edge cases ---

// --- parse_pkg_lines edge cases ---

// --- parse_brew_versions edge cases ---

// --- parse_tab_separated_versions edge cases ---

// --- parse_cargo_install_list edge cases ---

// --- parse_npm_list_versions edge cases ---

// --- parse_pipx_list_versions edge cases ---

// --- extract_caveats additional edge cases ---

// --- ScriptedManager template edge cases ---

// --- remove_package for snap (classic + packages) ---

#[test]
fn remove_package_snap_from_classic_list() {
    let mut packages = PackagesSpec {
        snap: Some(cfgd_core::config::SnapSpec {
            packages: vec!["core".into()],
            classic: vec!["code".into(), "slack".into()],
        }),
        ..Default::default()
    };

    // Remove from classic list
    let removed = remove_package("snap", "code", &mut packages).unwrap();
    assert!(removed);
    let snap = packages.snap.as_ref().unwrap();
    assert_eq!(snap.classic, vec!["slack"]);
    assert_eq!(snap.packages, vec!["core"]);
}

#[test]
fn remove_package_snap_not_found_in_either_list() {
    let mut packages = PackagesSpec {
        snap: Some(cfgd_core::config::SnapSpec {
            packages: vec!["core".into()],
            classic: vec!["code".into()],
        }),
        ..Default::default()
    };

    let removed = remove_package("snap", "nonexistent", &mut packages).unwrap();
    assert!(!removed);
}

#[test]
fn remove_package_snap_none_returns_false() {
    let mut packages = PackagesSpec::default();
    let removed = remove_package("snap", "anything", &mut packages).unwrap();
    assert!(!removed);
}

// --- remove_package for managers with no spec initialized ---

#[test]
fn remove_package_brew_none_returns_false() {
    let mut packages = PackagesSpec::default();
    let removed = remove_package("brew", "anything", &mut packages).unwrap();
    assert!(!removed);
}

#[test]
fn remove_package_brew_tap_none_returns_false() {
    let mut packages = PackagesSpec::default();
    let removed = remove_package("brew-tap", "anything", &mut packages).unwrap();
    assert!(!removed);
}

#[test]
fn remove_package_brew_cask_none_returns_false() {
    let mut packages = PackagesSpec::default();
    let removed = remove_package("brew-cask", "anything", &mut packages).unwrap();
    assert!(!removed);
}

#[test]
fn remove_package_apt_none_returns_false() {
    let mut packages = PackagesSpec::default();
    let removed = remove_package("apt", "anything", &mut packages).unwrap();
    assert!(!removed);
}

#[test]
fn remove_package_cargo_none_returns_false() {
    let mut packages = PackagesSpec::default();
    let removed = remove_package("cargo", "anything", &mut packages).unwrap();
    assert!(!removed);
}

#[test]
fn remove_package_npm_none_returns_false() {
    let mut packages = PackagesSpec::default();
    let removed = remove_package("npm", "anything", &mut packages).unwrap();
    assert!(!removed);
}

#[test]
fn remove_package_flatpak_none_returns_false() {
    let mut packages = PackagesSpec::default();
    let removed = remove_package("flatpak", "anything", &mut packages).unwrap();
    assert!(!removed);
}

// --- remove_package from custom manager ---

#[test]
fn remove_package_custom_manager() {
    let mut packages = PackagesSpec {
        custom: vec![cfgd_core::config::CustomManagerSpec {
            name: "mypm".to_string(),
            check: "true".to_string(),
            list_installed: "echo".to_string(),
            install: "echo".to_string(),
            uninstall: "echo".to_string(),
            update: None,
            packages: vec!["foo".to_string(), "bar".to_string()],
        }],
        ..Default::default()
    };

    let removed = remove_package("mypm", "foo", &mut packages).unwrap();
    assert!(removed);
    assert_eq!(packages.custom[0].packages, vec!["bar"]);

    let removed = remove_package("mypm", "nonexistent", &mut packages).unwrap();
    assert!(!removed);
}

// --- add_package to custom manager ---

#[test]
fn add_package_custom_manager() {
    let mut packages = PackagesSpec {
        custom: vec![cfgd_core::config::CustomManagerSpec {
            name: "mypm".to_string(),
            check: "true".to_string(),
            list_installed: "echo".to_string(),
            install: "echo".to_string(),
            uninstall: "echo".to_string(),
            update: None,
            packages: vec!["existing".to_string()],
        }],
        ..Default::default()
    };

    add_package("mypm", "new-pkg", &mut packages).unwrap();
    assert_eq!(packages.custom[0].packages, vec!["existing", "new-pkg"]);

    // Idempotent
    add_package("mypm", "new-pkg", &mut packages).unwrap();
    assert_eq!(packages.custom[0].packages, vec!["existing", "new-pkg"]);
}

// --- format_plan_item (package arms) edge cases ---

#[test]
fn format_package_actions_empty() {
    let formatted = plan_items(vec![]);
    assert!(formatted.is_empty());
}

#[test]
fn format_package_actions_uninstall() {
    let actions = vec![PackageAction::Uninstall {
        manager: "npm".into(),
        packages: vec!["eslint".into(), "prettier".into()],
        origin: "local".into(),
    }];
    let formatted = plan_items(actions);
    assert_eq!(formatted.len(), 1);
    assert!(formatted[0].contains("uninstall"));
    assert!(formatted[0].contains("npm"));
    assert!(formatted[0].contains("eslint"));
    assert!(formatted[0].contains("prettier"));
}

// --- parse_winget_list additional edge cases ---

// --- parse_choco_list edge cases ---

// --- strip_version_suffix edge cases ---

// --- strip_arch_suffix edge cases ---

// --- plan_packages with empty managers list ---

#[test]
fn plan_packages_no_managers() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let profile = test_profile(PackagesSpec::default());
    let managers: Vec<&dyn PackageManager> = vec![];
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();
    assert!(actions.is_empty());
}

// --- MockPackageManager trait methods ---

#[test]
fn mock_manager_refresh_index_is_noop() {
    let mock = MockPackageManager::new("test", true, vec![]);
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    mock.refresh_index(&cx).unwrap();
}

#[test]
fn mock_manager_available_version_is_none() {
    let mock = MockPackageManager::new("test", true, vec![]);
    assert!(mock.available_version("anything").unwrap().is_none());
}

#[test]
fn mock_manager_bootstrap_is_noop() {
    let mock = MockPackageManager::new("test", false, vec![]).with_bootstrap();
    let printer = cfgd_core::test_helpers::test_printer();
    mock.bootstrap(&cfgd_core::test_helpers::test_bootstrap_context(&printer))
        .unwrap();
}

// --- Brewfile parsing edge cases ---

#[test]
fn parse_brewfile_empty_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Brewfile");
    std::fs::write(&path, "").unwrap();

    let (taps, formulae, casks) = parse_brewfile(&path).unwrap();
    assert!(taps.is_empty());
    assert!(formulae.is_empty());
    assert!(casks.is_empty());
}

#[test]
fn parse_brewfile_comments_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Brewfile");
    std::fs::write(&path, "# This is a comment\n# Another comment\n").unwrap();

    let (taps, formulae, casks) = parse_brewfile(&path).unwrap();
    assert!(taps.is_empty());
    assert!(formulae.is_empty());
    assert!(casks.is_empty());
}

#[test]
fn parse_brewfile_unquoted_names() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Brewfile");
    std::fs::write(&path, "brew ripgrep\ncask firefox\n").unwrap();

    let (_, formulae, casks) = parse_brewfile(&path).unwrap();
    assert_eq!(formulae, vec!["ripgrep"]);
    assert_eq!(casks, vec!["firefox"]);
}

#[test]
fn parse_brewfile_nonexistent_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nonexistent");
    let result = parse_brewfile(&path);
    let err = result.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("failed to read Brewfile"), "got: {msg}");
}

#[test]
fn extract_brewfile_name_no_keyword() {
    // A line with only one word (no space) → split_once returns None
    assert_eq!(extract_brewfile_name("standalone"), None);
}

#[test]
fn extract_brewfile_name_unquoted_with_comma() {
    assert_eq!(
        extract_brewfile_name("brew ripgrep, restart_service: true"),
        Some("ripgrep".to_string())
    );
}

// --- parse_npm_package_json edge cases ---

#[test]
fn parse_npm_package_json_deduplicates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("package.json");
    std::fs::write(
        &path,
        r#"{
  "dependencies": {"foo": "^1.0"},
  "devDependencies": {"foo": "^1.0", "bar": "^2.0"}
}"#,
    )
    .unwrap();

    let pkgs = parse_npm_package_json(&path).unwrap();
    // foo appears in both, should only be listed once
    assert_eq!(pkgs.iter().filter(|p| *p == "foo").count(), 1);
    assert!(pkgs.contains(&"bar".to_string()));
}

#[test]
fn parse_npm_package_json_invalid_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("package.json");
    std::fs::write(&path, "not json").unwrap();

    let result = parse_npm_package_json(&path);
    let err = result.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("failed to parse package.json"), "got: {msg}");
}

// --- parse_cargo_toml edge cases ---

#[test]
fn parse_cargo_toml_invalid_toml() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Cargo.toml");
    std::fs::write(&path, "[invalid").unwrap();

    let result = parse_cargo_toml(&path);
    let err = result.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("failed to parse Cargo.toml"), "got: {msg}");
}

// --- resolve_manifest_packages_cached edge cases ---

/// A manifest's names reach the same argv a declared one does, so the merge
/// judges them against the same grammar the profile parse used, and names the
/// file, and where a file holds several lists the list, that carried the
/// refused one.
#[test]
fn a_manifest_carrying_a_metacharacter_name_is_refused_naming_the_file() {
    let dir = tempfile::tempdir().unwrap();
    // A Brewfile holds three lists whose positions each restart at zero, so it
    // carries a clean tap ahead of the refused formula: a subject naming only
    // the file and the index would read the same for either list.
    std::fs::write(
        dir.path().join("Brewfile"),
        "tap \"homebrew/cask-fonts\"\nbrew \"foo&calc\"\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("packages.apt.txt"), "foo&calc\n").unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        r#"{"dependencies": {"foo&calc": "^1.0.0"}}"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[dependencies]\n\"foo&calc\" = \"4\"\n",
    )
    .unwrap();

    for (subject, spec) in [
        (
            "Brewfile formulae[0]",
            PackagesSpec {
                brew: Some(cfgd_core::config::BrewSpec {
                    file: Some("Brewfile".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
        ),
        (
            "packages.apt.txt[0]",
            PackagesSpec {
                apt: Some(cfgd_core::config::AptSpec {
                    file: Some("packages.apt.txt".into()),
                    packages: vec![],
                }),
                ..Default::default()
            },
        ),
        (
            "package.json[0]",
            PackagesSpec {
                npm: Some(cfgd_core::config::NpmSpec {
                    file: Some("package.json".into()),
                    global: vec![],
                }),
                ..Default::default()
            },
        ),
        (
            "Cargo.toml[0]",
            PackagesSpec {
                cargo: Some(cfgd_core::config::CargoSpec {
                    file: Some("Cargo.toml".into()),
                    packages: vec![],
                }),
                ..Default::default()
            },
        ),
    ] {
        let mut spec = spec;
        let why = resolve_manifests_fresh(&mut spec, dir.path())
            .expect_err("a manifest name a command line reads as syntax is refused")
            .to_string();
        assert!(
            why.contains(subject) && why.contains("foo&calc"),
            "the refusal names the subject `{subject}` and the refused name: {why}"
        );
    }
}

/// Two manifests are declared and only one carries a refused name, so the
/// refusal has to name that one rather than every file the merge read.
#[test]
fn a_manifest_refusal_names_only_the_file_that_carried_the_name() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("packages.apt.txt"),
        "ripgrep
fd-find
",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[dependencies]\nclap = \"4\"\n\"foo&calc\" = \"1\"\n",
    )
    .unwrap();

    let mut spec = PackagesSpec {
        apt: Some(cfgd_core::config::AptSpec {
            file: Some("packages.apt.txt".into()),
            packages: vec![],
        }),
        cargo: Some(cfgd_core::config::CargoSpec {
            file: Some("Cargo.toml".into()),
            packages: vec![],
        }),
        ..Default::default()
    };

    let why = resolve_manifests_fresh(&mut spec, dir.path())
        .expect_err("the offending manifest is refused")
        .to_string();
    assert!(
        why.contains("Cargo.toml[1]") && why.contains("foo&calc"),
        "the refusal names the file that carried the name and its position: {why}"
    );
    assert!(
        !why.contains("packages.apt.txt"),
        "the clean manifest is not named: {why}"
    );
}

/// A declared manifest path is resolved against the config directory, so one
/// that climbs out of it is refused before the join rather than read.
#[test]
fn a_manifest_path_that_climbs_out_of_the_config_dir_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut spec = PackagesSpec {
        apt: Some(cfgd_core::config::AptSpec {
            file: Some("../elsewhere/packages.txt".into()),
            packages: vec![],
        }),
        ..Default::default()
    };

    let why = resolve_manifests_fresh(&mut spec, dir.path())
        .expect_err("a manifest path leaving the config dir is refused")
        .to_string();
    assert!(
        why.contains("../elsewhere/packages.txt") && why.contains(".."),
        "the refusal names the declared path: {why}"
    );
}

/// An absolute path discards the config directory at the join, so the
/// containment the declaration answers to would bound nothing.
#[test]
fn an_absolute_manifest_path_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, "ripgrep\n").unwrap();
    let config_dir = dir.path().join("config");
    std::fs::create_dir_all(&config_dir).unwrap();

    let mut spec = PackagesSpec {
        apt: Some(cfgd_core::config::AptSpec {
            file: Some(outside.to_string_lossy().into_owned()),
            packages: vec![],
        }),
        ..Default::default()
    };

    let why = resolve_manifests_fresh(&mut spec, &config_dir)
        .expect_err("an absolute manifest path is refused")
        .to_string();
    assert!(
        why.contains("relative to the config directory"),
        "the refusal says what a manifest path must be: {why}"
    );
    assert!(
        spec.apt.as_ref().is_some_and(|apt| apt.packages.is_empty()),
        "nothing outside the config directory was read"
    );
}

/// A symlink sitting inside the config directory can still point out of it,
/// and only canonicalization sees that.
#[test]
#[cfg(unix)]
fn a_manifest_symlink_pointing_out_of_the_config_dir_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, "ripgrep\n").unwrap();
    let config_dir = dir.path().join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::os::unix::fs::symlink(&outside, config_dir.join("packages.apt.txt")).unwrap();

    let mut spec = PackagesSpec {
        apt: Some(cfgd_core::config::AptSpec {
            file: Some("packages.apt.txt".into()),
            packages: vec![],
        }),
        ..Default::default()
    };

    let why = resolve_manifests_fresh(&mut spec, &config_dir)
        .expect_err("a manifest symlink escaping the config dir is refused")
        .to_string();
    assert!(
        why.contains("packages.apt.txt") && why.contains("outside the config directory"),
        "the refusal names the declared path and why: {why}"
    );
    assert!(
        spec.apt.as_ref().is_some_and(|apt| apt.packages.is_empty()),
        "nothing the symlink pointed at was read"
    );
}

/// The containment refuses what leaves the config directory and nothing else:
/// an ordinary in-tree manifest still merges.
#[test]
fn a_relative_in_tree_manifest_path_is_read() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("lists")).unwrap();
    std::fs::write(dir.path().join("lists/apt.txt"), "ripgrep\n").unwrap();

    let mut spec = PackagesSpec {
        apt: Some(cfgd_core::config::AptSpec {
            file: Some("lists/apt.txt".into()),
            packages: vec![],
        }),
        ..Default::default()
    };

    resolve_manifests_fresh(&mut spec, dir.path()).unwrap();
    assert_eq!(
        spec.apt.as_ref().map(|apt| apt.packages.clone()),
        Some(vec!["ripgrep".to_string()]),
        "an in-tree manifest still merges"
    );
}

/// A declared `<manager>.file` is part of what the derivation read, so a daemon
/// tick reusing a derivation notices a Brewfile that changed under it.
///
/// Absence is recorded as a state of its own: a manifest that only appears
/// later reads as a change, which is why the record is taken before the
/// caller's `exists()`.
#[test]
fn resolving_a_declared_manifest_records_it_as_a_config_input() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("Brewfile"), "brew \"jq\"\n").unwrap();
    let recorder = cfgd_core::ConfigInputRecorder::start();
    let _ = manifest_path(dir.path(), "Brewfile").unwrap();
    let _ = manifest_path(dir.path(), "Gemfile").unwrap();
    let inputs = recorder.finish();

    assert!(
        inputs.paths().any(|p| p.ends_with("Brewfile")),
        "a declared manifest is part of what the derivation read"
    );
    assert!(
        inputs.paths().any(|p| p.ends_with("Gemfile")),
        "a manifest that is not there yet is recorded too, so its arrival reads as a change"
    );
    assert!(inputs.unchanged(), "nothing has moved since the record");

    std::fs::write(dir.path().join("Gemfile"), "gem \"rake\"\n").unwrap();
    assert_eq!(
        inputs.first_moved(),
        Some(dir.path().join("Gemfile").as_path()),
        "the manifest that appeared is the one named as moved"
    );
}

#[test]
fn resolve_manifest_packages_npm_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        r#"{"dependencies": {"express": "^4.18.0"}}"#,
    )
    .unwrap();

    let mut packages = PackagesSpec {
        npm: Some(cfgd_core::config::NpmSpec {
            file: Some("package.json".into()),
            global: vec!["existing".into()],
        }),
        ..Default::default()
    };

    resolve_manifests_fresh(&mut packages, dir.path()).unwrap();
    let npm = packages.npm.as_ref().unwrap();
    assert!(npm.global.contains(&"existing".to_string()));
    assert!(npm.global.contains(&"express".to_string()));
}

#[test]
fn resolve_manifest_packages_cargo_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[dependencies]\nclap = \"4\"\n",
    )
    .unwrap();

    let mut packages = PackagesSpec {
        cargo: Some(cfgd_core::config::CargoSpec {
            file: Some("Cargo.toml".into()),
            packages: vec!["existing".into()],
        }),
        ..Default::default()
    };

    resolve_manifests_fresh(&mut packages, dir.path()).unwrap();
    let cargo = packages.cargo.as_ref().unwrap();
    assert!(cargo.packages.contains(&"existing".to_string()));
    assert!(cargo.packages.contains(&"clap".to_string()));
}

// --- plan_packages with aliases consideration ---

#[test]
fn plan_packages_available_manager_no_desired_is_noop() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    // Manager is available but no packages desired → no actions
    let mock = MockPackageManager::new("brew", true, vec!["ripgrep"]);
    let profile = test_profile(PackagesSpec::default());
    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();
    assert!(actions.is_empty());
}

// --- apply_packages with multiple actions ---

#[test]
fn apply_packages_multiple_actions() {
    let cargo_mock = MockPackageManager::new("cargo", true, vec![]);
    let npm_mock = MockPackageManager::new("npm", true, vec![]);

    let actions = vec![
        PackageAction::Install {
            manager: "cargo".into(),
            packages: vec!["ripgrep".into()],
            origin: "local".into(),
        },
        PackageAction::Install {
            manager: "npm".into(),
            packages: vec!["typescript".into()],
            origin: "local".into(),
        },
    ];

    let managers: Vec<&dyn PackageManager> = vec![&cargo_mock, &npm_mock];
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    apply_packages(&actions, &managers, &cx).unwrap();

    let cargo_installs = cargo_mock.installs.lock().unwrap();
    assert_eq!(cargo_installs.len(), 1);
    assert_eq!(cargo_installs[0], vec!["ripgrep"]);

    let npm_installs = npm_mock.installs.lock().unwrap();
    assert_eq!(npm_installs.len(), 1);
    assert_eq!(npm_installs[0], vec!["typescript"]);
}

// --- apply_packages with unknown manager is silently skipped ---

#[test]
fn apply_packages_unknown_manager_skipped() {
    let actions = vec![PackageAction::Install {
        manager: "nonexistent".into(),
        packages: vec!["foo".into()],
        origin: "local".into(),
    }];
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    // No matching manager → the find returns None → action is skipped
    apply_packages(&actions, &[], &cx).unwrap();
}

// --- SimpleManager installed_packages_with_versions default ---

#[test]
fn simple_manager_default_versions_unknown() {
    // Managers without list_with_versions return "unknown" for all packages
    let mgr = pacman_manager();
    assert!(mgr.list_with_versions.is_none());
    // Cannot call installed_packages_with_versions without pacman installed,
    // but this verifies the field is None
}

// --- SimpleManager available_version dispatch ---

#[test]
#[serial_test::serial]
fn simple_manager_available_version_dispatches() {
    // apt's query_version pointer is `query_version_apt`, which asks
    // `apt-cache policy` rather than `apt info` — the dispatch this test is
    // named for. Asserting only that the manager is called "apt" pinned its
    // name, not the pointer.
    let shim = cfgd_core::test_helpers::ToolShim::install(
        crate::seams::APT_CACHE_BIN_ENV,
        0,
        "vim:\n  Installed: (none)\n  Candidate: 2:9.0.1378-2\n",
        "",
    );
    let version = apt_manager().available_version("vim").expect("Ok");
    assert_eq!(
        version.as_deref(),
        Some("9.0.1378"),
        "the epoch and revision are stripped from apt's candidate"
    );
    assert_eq!(
        shim.argv_log().trim(),
        "policy vim",
        "apt versions come from `apt-cache policy`"
    );
}

// =========================================================================
// Additional coverage tests
// =========================================================================

// --- Concrete manager name/bootstrap-plan/trait verification ---

// --- BrewManager path_dirs tests ---

// --- parse_brew_versions additional edge cases ---

// --- parse_tab_separated_versions additional cases ---

// --- parse_cargo_install_list additional cases ---

// --- parse_npm_list_versions additional cases ---

// --- parse_pipx_list_versions additional cases ---

// --- parse_dnf_lines additional cases ---

// --- parse_yum_lines additional cases ---

// --- parse_apk_lines additional cases ---

// --- parse_zypper_lines additional cases ---

// --- parse_pkg_lines additional cases ---

// --- parse_winget_list more edge cases ---

// --- parse_choco_list additional cases ---

// --- parse_scoop_list additional cases ---

// --- format_plan_item (package arms) comprehensive ---

#[test]
fn format_package_actions_all_action_types() {
    let actions = vec![
        PackageAction::Install {
            manager: "cargo".into(),
            packages: vec!["ripgrep".into(), "fd-find".into(), "bat".into()],
            origin: "local".into(),
        },
        PackageAction::Uninstall {
            manager: "npm".into(),
            packages: vec!["old-pkg".into()],
            origin: "local".into(),
        },
        PackageAction::Skip {
            manager: "snap".into(),
            reason: "'snap' not available".into(),
            origin: "local".into(),
        },
    ];

    let formatted = plan_items(actions);
    assert_eq!(formatted.len(), 3);

    assert_eq!(formatted[0], "cargo install ripgrep, fd-find, bat");
    assert_eq!(formatted[1], "npm uninstall old-pkg");
    assert_eq!(formatted[2], "skip snap: 'snap' not available");
}

#[test]
fn format_package_actions_single_package_install() {
    let actions = vec![PackageAction::Install {
        manager: "apt".into(),
        packages: vec!["curl".into()],
        origin: "local".into(),
    }];
    let formatted = plan_items(actions);
    assert_eq!(formatted[0], "apt install curl");
}

// --- plan_packages comprehensive scenarios ---

#[test]
fn plan_packages_mixed_available_and_unavailable() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let available = MockPackageManager::new("cargo", true, vec!["bat"]);
    let unavailable = MockPackageManager::new("snap", false, vec![]);
    let bootstrappable = MockPackageManager::new("nix", false, vec![]).with_bootstrap();

    let profile = test_profile(PackagesSpec {
        cargo: Some(cfgd_core::config::CargoSpec {
            file: None,
            packages: vec!["bat".into(), "ripgrep".into()],
        }),
        snap: Some(cfgd_core::config::SnapSpec {
            packages: vec!["nvim".into()],
            classic: vec![],
        }),
        nix: vec!["fd".into()],
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&available, &unavailable, &bootstrappable];
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();

    // cargo: ripgrep needs install (bat already installed)
    let cargo_install = actions.iter().find(|a| {
        matches!(
            a,
            PackageAction::Install { manager, .. } if manager == "cargo"
        )
    });
    assert!(cargo_install.is_some());
    if let Some(PackageAction::Install { packages, .. }) = cargo_install {
        assert_eq!(packages, &vec!["ripgrep".to_string()]);
    }

    // snap: unavailable + no bootstrap → skip
    assert!(actions.iter().any(|a| matches!(
        a,
        PackageAction::Skip { manager, .. } if manager == "snap"
    )));

    // nix: unavailable + bootstrappable → install planned optimistically
    // (provisioning is a separate Bootstrap-phase concern)
    assert!(actions.iter().any(|a| matches!(
        a,
        PackageAction::Install { manager, packages, .. }
        if manager == "nix" && packages.contains(&"fd".to_string())
    )));
}

#[test]
fn plan_packages_all_already_installed() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let mock = MockPackageManager::new("npm", true, vec!["typescript", "eslint"]);
    let profile = test_profile(PackagesSpec {
        npm: Some(cfgd_core::config::NpmSpec {
            file: None,
            global: vec!["typescript".into(), "eslint".into()],
        }),
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();
    assert!(actions.is_empty());
}

#[test]
fn plan_packages_empty_desired_skips_available_manager() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let mock = MockPackageManager::new("cargo", true, vec!["bat"]);
    // Profile has cargo spec but with empty packages list
    let profile = test_profile(PackagesSpec {
        cargo: Some(cfgd_core::config::CargoSpec {
            file: None,
            packages: vec![],
        }),
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&mock];
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();
    assert!(actions.is_empty());
}

// --- add_package idempotency for all managers ---

#[test]
fn add_package_snap_idempotent() {
    let mut packages = PackagesSpec::default();
    add_package("snap", "core", &mut packages).unwrap();
    add_package("snap", "core", &mut packages).unwrap();
    assert_eq!(packages.snap.as_ref().unwrap().packages, vec!["core"]);
}

#[test]
fn add_package_flatpak_idempotent() {
    let mut packages = PackagesSpec::default();
    add_package("flatpak", "org.gimp.GIMP", &mut packages).unwrap();
    add_package("flatpak", "org.gimp.GIMP", &mut packages).unwrap();
    assert_eq!(
        packages.flatpak.as_ref().unwrap().packages,
        vec!["org.gimp.GIMP"]
    );
}

#[test]
fn add_package_brew_tap_idempotent() {
    let mut packages = PackagesSpec::default();
    add_package("brew-tap", "homebrew/core", &mut packages).unwrap();
    add_package("brew-tap", "homebrew/core", &mut packages).unwrap();
    assert_eq!(packages.brew.as_ref().unwrap().taps, vec!["homebrew/core"]);
}

#[test]
fn add_package_brew_cask_idempotent() {
    let mut packages = PackagesSpec::default();
    add_package("brew-cask", "firefox", &mut packages).unwrap();
    add_package("brew-cask", "firefox", &mut packages).unwrap();
    assert_eq!(packages.brew.as_ref().unwrap().casks, vec!["firefox"]);
}

#[test]
fn add_package_apt_idempotent() {
    let mut packages = PackagesSpec::default();
    add_package("apt", "curl", &mut packages).unwrap();
    add_package("apt", "curl", &mut packages).unwrap();
    assert_eq!(packages.apt.as_ref().unwrap().packages, vec!["curl"]);
}

#[test]
fn add_package_npm_idempotent() {
    let mut packages = PackagesSpec::default();
    add_package("npm", "typescript", &mut packages).unwrap();
    add_package("npm", "typescript", &mut packages).unwrap();
    assert_eq!(packages.npm.as_ref().unwrap().global, vec!["typescript"]);
}

// --- add_package / remove_package round trip for all simple managers ---

#[test]
fn add_remove_round_trip_simple_managers() {
    let simple_managers = [
        "pipx",
        "dnf",
        "apk",
        "pacman",
        "zypper",
        "yum",
        "pkg",
        "nix",
        "go",
        "winget",
        "chocolatey",
        "scoop",
    ];

    for mgr in &simple_managers {
        let mut packages = PackagesSpec::default();
        add_package(mgr, "test-pkg", &mut packages).unwrap();

        let list = packages.simple_list_mut(mgr).unwrap();
        assert_eq!(
            list,
            &vec!["test-pkg".to_string()],
            "add failed for {}",
            mgr
        );

        let removed = remove_package(mgr, "test-pkg", &mut packages).unwrap();
        assert!(removed, "remove failed for {}", mgr);

        let list = packages.simple_list_mut(mgr).unwrap();
        assert!(list.is_empty(), "list not empty after remove for {}", mgr);
    }
}

// --- remove_package for non-existent entries ---

#[test]
fn remove_package_from_empty_simple_managers() {
    let simple_managers = [
        "pipx",
        "dnf",
        "apk",
        "pacman",
        "zypper",
        "yum",
        "pkg",
        "nix",
        "go",
        "winget",
        "chocolatey",
        "scoop",
    ];

    for mgr in &simple_managers {
        let mut packages = PackagesSpec::default();
        let removed = remove_package(mgr, "nonexistent", &mut packages).unwrap();
        assert!(!removed, "should return false for empty {} list", mgr);
    }
}

// --- resolve_manifest_packages_cached all file types at once ---

#[test]
fn resolve_manifest_packages_all_file_types_simultaneously() {
    let dir = tempfile::tempdir().unwrap();

    std::fs::write(
        dir.path().join("Brewfile"),
        "tap \"custom/tap\"\nbrew \"jq\"\ncask \"iterm2\"\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("apt-pkgs.txt"), "htop\ntmux\n").unwrap();
    std::fs::write(
        dir.path().join("pkg.json"),
        r#"{"dependencies": {"lodash": "^4.17.0"}, "devDependencies": {"jest": "^29.0.0"}}"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("deps.toml"),
        "[package]\nname = \"test\"\n\n[dependencies]\nserde = \"1.0\"\ntokio = \"1\"\n",
    )
    .unwrap();

    let mut packages = PackagesSpec {
        brew: Some(cfgd_core::config::BrewSpec {
            file: Some("Brewfile".into()),
            formulae: vec!["existing-brew".into()],
            taps: vec![],
            casks: vec![],
        }),
        apt: Some(cfgd_core::config::AptSpec {
            file: Some("apt-pkgs.txt".into()),
            packages: vec!["existing-apt".into()],
        }),
        npm: Some(cfgd_core::config::NpmSpec {
            file: Some("pkg.json".into()),
            global: vec!["existing-npm".into()],
        }),
        cargo: Some(cfgd_core::config::CargoSpec {
            file: Some("deps.toml".into()),
            packages: vec!["existing-cargo".into()],
        }),
        ..Default::default()
    };

    resolve_manifests_fresh(&mut packages, dir.path()).unwrap();

    let brew = packages.brew.as_ref().unwrap();
    assert!(brew.taps.contains(&"custom/tap".to_string()));
    assert!(brew.formulae.contains(&"existing-brew".to_string()));
    assert!(brew.formulae.contains(&"jq".to_string()));
    assert!(brew.casks.contains(&"iterm2".to_string()));

    let apt = packages.apt.as_ref().unwrap();
    assert!(apt.packages.contains(&"existing-apt".to_string()));
    assert!(apt.packages.contains(&"htop".to_string()));
    assert!(apt.packages.contains(&"tmux".to_string()));

    let npm = packages.npm.as_ref().unwrap();
    assert!(npm.global.contains(&"existing-npm".to_string()));
    assert!(npm.global.contains(&"lodash".to_string()));
    assert!(npm.global.contains(&"jest".to_string()));

    let cargo = packages.cargo.as_ref().unwrap();
    assert!(cargo.packages.contains(&"existing-cargo".to_string()));
    assert!(cargo.packages.contains(&"serde".to_string()));
    assert!(cargo.packages.contains(&"tokio".to_string()));
}

#[test]
fn resolve_manifest_packages_no_specs_is_noop() {
    let dir = tempfile::tempdir().unwrap();
    let mut packages = PackagesSpec::default();
    resolve_manifests_fresh(&mut packages, dir.path()).unwrap();
    // Everything stays default
    assert!(packages.brew.is_none());
    assert!(packages.apt.is_none());
    assert!(packages.npm.is_none());
    assert!(packages.cargo.is_none());
}

#[test]
fn resolve_manifest_packages_duplicate_merging() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Brewfile"),
        "brew \"fd\"\nbrew \"ripgrep\"\n",
    )
    .unwrap();

    let mut packages = PackagesSpec {
        brew: Some(cfgd_core::config::BrewSpec {
            file: Some("Brewfile".into()),
            // fd is already in the inline list
            formulae: vec!["fd".into(), "bat".into()],
            taps: vec![],
            casks: vec![],
        }),
        ..Default::default()
    };

    resolve_manifests_fresh(&mut packages, dir.path()).unwrap();

    let brew = packages.brew.as_ref().unwrap();
    // fd should not be duplicated — union_extend deduplicates
    let fd_count = brew.formulae.iter().filter(|f| *f == "fd").count();
    assert_eq!(fd_count, 1);
    // ripgrep should be added, bat should remain
    assert!(brew.formulae.contains(&"ripgrep".to_string()));
    assert!(brew.formulae.contains(&"bat".to_string()));
}

// --- custom_managers tests ---

// --- apply_packages with skip action ---

#[test]
fn apply_packages_mixed_actions() {
    let cargo_mock = MockPackageManager::new("cargo", true, vec![]);
    let npm_mock = MockPackageManager::new("npm", true, vec!["old-pkg"]);

    let actions = vec![
        PackageAction::Install {
            manager: "cargo".into(),
            packages: vec!["ripgrep".into(), "bat".into()],
            origin: "local".into(),
        },
        PackageAction::Uninstall {
            manager: "npm".into(),
            packages: vec!["old-pkg".into()],
            origin: "local".into(),
        },
        PackageAction::Skip {
            manager: "snap".into(),
            reason: "not available".into(),
            origin: "local".into(),
        },
    ];

    let managers: Vec<&dyn PackageManager> = vec![&cargo_mock, &npm_mock];
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    apply_packages(&actions, &managers, &cx).unwrap();

    let cargo_installs = cargo_mock.installs.lock().unwrap();
    assert_eq!(cargo_installs.len(), 1);
    assert_eq!(cargo_installs[0], vec!["ripgrep", "bat"]);

    let npm_uninstalls = npm_mock.uninstalls.lock().unwrap();
    assert_eq!(npm_uninstalls.len(), 1);
    assert_eq!(npm_uninstalls[0], vec!["old-pkg"]);
}

// --- extract_caveats comprehensive ---

// --- Brewfile parsing edge cases ---

#[test]
fn parse_brewfile_mixed_quote_styles() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Brewfile");
    std::fs::write(
        &path,
        "tap \"custom/tap\"\nbrew 'jq'\ncask \"visual-studio-code\"\nbrew unquoted\n",
    )
    .unwrap();

    let (taps, formulae, casks) = parse_brewfile(&path).unwrap();
    assert_eq!(taps, vec!["custom/tap"]);
    assert_eq!(formulae, vec!["jq", "unquoted"]);
    assert_eq!(casks, vec!["visual-studio-code"]);
}

#[test]
fn parse_brewfile_ignores_mas_and_others() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Brewfile");
    std::fs::write(
        &path,
        "mas \"Xcode\", id: 497799835\nwhalebrew \"whalebrew/wget\"\nvscode \"ms-python.python\"\n",
    )
    .unwrap();

    let (taps, formulae, casks) = parse_brewfile(&path).unwrap();
    // None of these should be parsed as taps, formulae, or casks
    assert!(taps.is_empty());
    assert!(formulae.is_empty());
    assert!(casks.is_empty());
}

// --- extract_brewfile_name edge cases ---

#[test]
fn extract_brewfile_name_empty_quotes() {
    assert_eq!(extract_brewfile_name(r#"brew """#), Some("".to_string()));
}

#[test]
fn extract_brewfile_name_empty_single_quotes() {
    assert_eq!(extract_brewfile_name("brew ''"), Some("".to_string()));
}

// --- parse_apt_manifest edge cases ---

#[test]
fn parse_apt_manifest_empty_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("empty.txt");
    std::fs::write(&path, "").unwrap();

    let pkgs = parse_apt_manifest(&path).unwrap();
    assert!(pkgs.is_empty());
}

#[test]
fn parse_apt_manifest_only_comments() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("comments.txt");
    std::fs::write(&path, "# comment 1\n# comment 2\n").unwrap();

    let pkgs = parse_apt_manifest(&path).unwrap();
    assert!(pkgs.is_empty());
}

#[test]
fn parse_apt_manifest_nonexistent_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nonexistent");
    let result = parse_apt_manifest(&path);
    let err = result.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("failed to read apt manifest"), "got: {msg}");
}

#[test]
fn parse_apt_manifest_with_whitespace() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pkgs.txt");
    std::fs::write(&path, "  curl  \n  wget  \n  \n").unwrap();

    let pkgs = parse_apt_manifest(&path).unwrap();
    assert_eq!(pkgs, vec!["curl", "wget"]);
}

// --- parse_npm_package_json edge cases ---

#[test]
fn parse_npm_package_json_nonexistent_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nonexistent.json");
    let result = parse_npm_package_json(&path);
    let err = result.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("failed to read package.json"), "got: {msg}");
}

#[test]
fn parse_npm_package_json_only_dev_deps() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("package.json");
    std::fs::write(
        &path,
        r#"{"devDependencies": {"jest": "^29.0.0", "prettier": "^3.0.0"}}"#,
    )
    .unwrap();

    let pkgs = parse_npm_package_json(&path).unwrap();
    assert_eq!(pkgs.len(), 2);
    assert!(pkgs.contains(&"jest".to_string()));
    assert!(pkgs.contains(&"prettier".to_string()));
}

// --- parse_cargo_toml edge cases ---

#[test]
fn parse_cargo_toml_nonexistent_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nonexistent.toml");
    let result = parse_cargo_toml(&path);
    let err = result.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("failed to read Cargo.toml"), "got: {msg}");
}

#[test]
fn parse_cargo_toml_with_dev_dependencies() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Cargo.toml");
    std::fs::write(
            &path,
            "[package]\nname = \"test\"\n\n[dependencies]\nserde = \"1\"\n\n[dev-dependencies]\ntempfile = \"3\"\n",
        )
        .unwrap();

    let pkgs = parse_cargo_toml(&path).unwrap();
    // Only reads [dependencies], not [dev-dependencies]
    assert_eq!(pkgs.len(), 1);
    assert!(pkgs.contains(&"serde".to_string()));
    assert!(!pkgs.contains(&"tempfile".to_string()));
}

// --- ScriptedManager additional edge cases ---

// --- all_package_managers trait properties ---

#[test]
fn all_package_managers_unique_names() {
    let managers = all_package_managers();
    let mut names: Vec<&str> = managers.iter().map(|m| m.name()).collect();
    let original_len = names.len();
    names.sort();
    names.dedup();
    assert_eq!(
        names.len(),
        original_len,
        "all_package_managers contains duplicate names"
    );
}

/// Whether a mediator THIS manager declares is on this host, read off the
/// manager's own arms table and this host's own arm list rather than a tool
/// list typed here: a table that gains or loses an arm moves this answer with
/// it, where a retyped list went on asserting the old population.
fn a_declared_mediator_is_present(m: &dyn cfgd_core::providers::PackageManager) -> bool {
    if m.mediated_packages("brew").is_some() && super::shared::brew_available() {
        return true;
    }
    super::shared::host_arms().iter().any(|(method, tool)| {
        m.mediated_packages(method).is_some() && super::shared::system_tool_available(tool)
    })
}

/// Which managers can be provisioned here, and which can never be.
///
/// A manager's own bootstrap arm runs only where its installer can: the POSIX
/// shell arms (brew's and nix's installers, rustup piped into `sh`, npm's nvm)
/// exist off Windows, chocolatey's and scoop's PowerShell installers exist on
/// Windows alone, and snap and flatpak are Linux mediators. A plan's method is
/// binding at execution, so a manager with no runnable arm here plans nothing
/// rather than naming one.
///
/// A manager whose own arm this platform cannot run is still provisionable
/// through a mediator: on Windows npm, cargo, pipx and go all reach their tool
/// through winget, chocolatey or scoop, which is the whole point of the Windows
/// rows in their tables. Their bootstrappability there tracks whether such a
/// mediator is actually on the host, so the expectation is derived from the
/// tables rather than asserted blanket.
#[test]
fn all_package_managers_bootstrap_consistency() {
    let managers = all_package_managers();

    // Provisionable everywhere, by a mediator where their own arm cannot run:
    // npm's nvm and rustup's installer are POSIX-only, and the three Windows
    // managers package node and rustup themselves.
    let mut bootstrappable: HashSet<&str> = ["pipx", "go", "npm", "cargo"].into();
    if cfg!(windows) {
        bootstrappable.extend(["chocolatey", "scoop"]);
    } else {
        bootstrappable.extend(["brew", "nix"]);
    }
    if cfg!(target_os = "linux") {
        bootstrappable.extend(["snap", "flatpak"]);
    }

    // The managers whose ONLY route here is a mediator: they plan a bootstrap
    // exactly when one of their declared mediators is on this host.
    let mediated_only: HashSet<&str> = if cfg!(windows) {
        ["go", "npm", "cargo", "pipx"].into()
    } else {
        ["go"].into()
    };

    // The complement, derived from the registry rather than retyped, so a
    // manager added to cfgd is classified by this test instead of escaping it.
    let not_bootstrappable: HashSet<&str> = managers
        .iter()
        .map(|m| m.name())
        .filter(|name| !bootstrappable.contains(name))
        .collect();
    assert!(
        not_bootstrappable.contains("winget") && not_bootstrappable.contains("apt"),
        "a manager that ships with its own operating system is never bootstrappable: {not_bootstrappable:?}"
    );

    for m in &managers {
        if not_bootstrappable.contains(m.name()) {
            // Safety invariant (every platform): a manager outside the set
            // above reports no plan at all. The key is that complement, not
            // whether the manager is a system one: chocolatey and scoop are
            // system managers that Windows DOES bootstrap, through their own
            // PowerShell installers, while apt and winget ship with the
            // operating system and cfgd cannot install either.
            assert!(
                m.bootstrap_plan().is_none(),
                "{} should NOT be bootstrappable",
                m.name()
            );
        } else if bootstrappable.contains(m.name()) {
            // A mediator-only manager reports bootstrappable exactly where one
            // of its own mediators is present, so a shell without one on PATH
            // (brew not exported into a non-login macOS session) correctly
            // reports it non-bootstrappable instead of failing a blanket claim.
            // CI runners and the FreeBSD host both carry a system manager, so
            // this still asserts the positive there. On Windows pipx keeps a
            // second route: the pip arm answers once an interpreter is present,
            // so its plan may stand with no mediator at all.
            if mediated_only.contains(m.name()) && m.name() != "pipx" {
                assert_eq!(
                    m.bootstrap_plan().is_some(),
                    a_declared_mediator_is_present(m.as_ref()),
                    "{}'s bootstrappability must track the mediators its bootstrap can run",
                    m.name()
                );
            } else {
                assert!(
                    m.bootstrap_plan().is_some(),
                    "{} should be bootstrappable",
                    m.name()
                );
            }
        }
    }
}

/// Every manager whose bootstrap has a brew arm plans `via brew` when the run
/// being planned delivers brew, whatever this host has. The brew arm is
/// declared by `mediated_packages("brew")`, so a manager that grows one is
/// walked here without being named.
///
/// Windows is the complementary claim over the same population: brew has no
/// build there, so a method binding at execution may never name it, and the
/// cascade answers with a Windows mediator or with nothing at all.
#[test]
fn every_manager_with_a_brew_arm_plans_via_the_brew_this_run_delivers() {
    let brew_delivered = |m: &str| m == "brew";
    let mut walked = Vec::new();
    for m in all_package_managers() {
        if m.mediated_packages("brew").is_none() || m.name() == "brew" {
            continue;
        }
        let planned = m.bootstrap_plan_given(&brew_delivered);
        if cfg!(windows) {
            assert!(
                planned.as_ref().is_none_or(|p| p.method != "brew"),
                "{} named an arm Windows cannot run: {planned:?}",
                m.name()
            );
            walked.push(m.name().to_string());
            continue;
        }
        let plan =
            planned.unwrap_or_else(|| panic!("{} plans nothing with brew delivered", m.name()));
        assert_eq!(
            plan.method,
            "brew",
            "{} probed the host instead of the plan it joins",
            m.name()
        );
        walked.push(m.name().to_string());
    }
    assert!(
        walked.iter().any(|n| n == "npm"),
        "the walk must cover npm, the manager the hero take routed through apt: {walked:?}"
    );
}

#[test]
fn every_bootstrap_plan_declares_usable_tools_and_dirs() {
    // host-tool-ok: every plan's feasibility is asserted against the same probe it
    // is derived from, so the comparison holds on a host carrying any of the tools.
    // One gate over the whole registry, so a manager added later cannot declare
    // a prerequisite nothing can install or a PATH entry nothing can resolve.
    // The read guard brackets BOTH probe passes: `feasible == obtainable`
    // holds only while the PATH answers stay put, and a concurrent
    // PATH-emptying test between the two passes turns an obtainable `curl`
    // into a refusal on one side of the comparison.
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    let home = tempfile::tempdir().unwrap();
    let plans: Vec<(String, cfgd_core::providers::BootstrapPlan, bool)> =
        cfgd_core::with_test_home(home.path(), || {
            all_package_managers()
                .iter()
                .filter_map(|m| {
                    m.bootstrap_plan().map(|p| {
                        (
                            m.name().to_string(),
                            p,
                            m.feasible_bootstrap_plan().is_some(),
                        )
                    })
                })
                .collect()
        });
    assert!(!plans.is_empty(), "no manager planned a bootstrap");

    for (name, plan, feasible) in plans {
        assert!(!plan.method.trim().is_empty(), "{name}: empty method");
        // The prerequisite population is closed on purpose: a plan may only
        // name a tool whose absence the planner can give as the cause. `curl`
        // is installable from a system manager; `pip3`, `pip` and `bash` are
        // not obtainable under those names from any of them, so a host without
        // one makes the plan infeasible and the manager is refused with the
        // tool named instead of being dropped.
        for tool in &plan.requires {
            assert!(
                ["curl", "pip3", "pip", "bash"].contains(&tool.as_str()),
                "{name}: unknown prerequisite {tool}"
            );
        }
        // The plan describes the cascade whatever this host carries;
        // feasibility is the separate question asked of the same plan, and the
        // two must agree. A tool that is missing and that no system manager
        // installs under that name (`pip3` — apt calls the package
        // `python3-pip`) makes the plan infeasible, which is what lets the
        // planner refuse the manager with the cause named instead of dropping
        // it silently.
        let obtainable = plan
            .requires
            .iter()
            .all(|tool| cfgd_core::providers::prerequisite_obtainable(tool));
        assert_eq!(
            feasible, obtainable,
            "{name}: feasibility must follow the plan's own tools ({:?})",
            plan.requires
        );
        for dir in &plan.creates_path_dirs {
            assert!(
                !dir.contains('\\'),
                "{name}: unfolded path separator in {dir}"
            );
            // Judged on the folded string, not `Path::is_absolute`: a declared
            // dir is a cross-OS value, and Windows calls the POSIX-rooted
            // `/nix/var/nix/profiles/default/bin` relative because it names no
            // drive. Rooted means a leading `/` or a `C:/`-style drive root.
            let drive_rooted = {
                let b = dir.as_bytes();
                b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/'
            };
            assert!(
                dir.starts_with('/') || drive_rooted,
                "{name}: relative PATH dir {dir}"
            );
        }
        let mut unique = plan.creates_path_dirs.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(
            unique.len(),
            plan.creates_path_dirs.len(),
            "{name}: duplicate PATH dir"
        );
    }
}

// --- strip_sudo_for_exec edge cases ---

// --- SimpleManager installed_packages_with_versions dispatch ---

#[test]
fn simple_manager_with_versions_fn_dispatches() {
    // Verify that apt and dnf managers have list_with_versions set
    let apt = apt_manager();
    assert!(apt.list_with_versions.is_some());
    let dnf = dnf_manager();
    assert!(dnf.list_with_versions.is_some());
    let yum = yum_manager();
    assert!(yum.list_with_versions.is_some());
}

#[test]
fn simple_manager_without_versions_fn() {
    // Verify that apk, pacman, zypper, pkg don't have list_with_versions
    let managers = [
        apk_manager(),
        pacman_manager(),
        zypper_manager(),
        pkg_manager(),
    ];
    for mgr in &managers {
        assert!(
            mgr.list_with_versions.is_none(),
            "{} should not have list_with_versions",
            mgr.name()
        );
    }
}

// --- plan_packages with custom managers ---

#[test]
fn plan_packages_with_custom_manager() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let custom = ScriptedManager {
        mgr_name: "mypm".to_string(),
        check_cmd: "true".to_string(),
        list_cmd: "printf 'existing\\n'".to_string(),
        install_cmd: "echo".to_string(),
        uninstall_cmd: "echo".to_string(),
        update_cmd: None,
    };

    let profile = test_profile(PackagesSpec {
        custom: vec![cfgd_core::config::CustomManagerSpec {
            name: "mypm".to_string(),
            check: "true".to_string(),
            list_installed: "printf 'existing\\n'".to_string(),
            install: "echo".to_string(),
            uninstall: "echo".to_string(),
            update: None,
            packages: vec!["existing".to_string(), "new-pkg".to_string()],
        }],
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&custom];
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();

    // "existing" is installed, "new-pkg" is not → should have Install action for new-pkg
    assert_eq!(actions.len(), 1);
    match &actions[0] {
        PackageAction::Install {
            manager, packages, ..
        } => {
            assert_eq!(manager, "mypm");
            assert!(packages.contains(&"new-pkg".to_string()));
            assert!(!packages.contains(&"existing".to_string()));
        }
        _ => panic!("expected Install action"),
    }
}

// --- parse_simple_lines edge cases ---

// --- plan_packages with brew sub-managers when brew available ---

#[test]
fn plan_packages_brew_submanagers_available() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let brew = MockPackageManager::new("brew", true, vec!["ripgrep"]);
    let brew_tap = MockPackageManager::new("brew-tap", true, vec!["homebrew/core"]);
    let brew_cask = MockPackageManager::new("brew-cask", true, vec![]);

    let profile = test_profile(PackagesSpec {
        brew: Some(cfgd_core::config::BrewSpec {
            formulae: vec!["ripgrep".into(), "fd".into()],
            taps: vec!["homebrew/core".into(), "custom/tap".into()],
            casks: vec!["firefox".into()],
            file: None,
        }),
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&brew, &brew_tap, &brew_cask];
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();

    // brew: fd needs install (ripgrep already installed)
    let brew_install = actions.iter().find(|a| {
        matches!(
            a,
            PackageAction::Install { manager, .. } if manager == "brew"
        )
    });
    assert!(brew_install.is_some());
    if let Some(PackageAction::Install { packages, .. }) = brew_install {
        assert!(packages.contains(&"fd".to_string()));
        assert!(!packages.contains(&"ripgrep".to_string()));
    }

    // brew-tap: custom/tap needs install
    let tap_install = actions.iter().find(|a| {
        matches!(
            a,
            PackageAction::Install { manager, .. } if manager == "brew-tap"
        )
    });
    assert!(tap_install.is_some());
    if let Some(PackageAction::Install { packages, .. }) = tap_install {
        assert!(packages.contains(&"custom/tap".to_string()));
        assert!(!packages.contains(&"homebrew/core".to_string()));
    }

    // brew-cask: firefox needs install
    let cask_install = actions.iter().find(|a| {
        matches!(
            a,
            PackageAction::Install { manager, .. } if manager == "brew-cask"
        )
    });
    assert!(cask_install.is_some());
}

// --- MockPackageManager installed_packages ---

#[test]
fn mock_manager_installed_packages_returns_set() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let mock = MockPackageManager::new("test", true, vec!["a", "b", "c"]);
    let installed = mock.installed_packages(&cx).unwrap();
    assert_eq!(installed.len(), 3);
    assert!(installed.contains("a"));
    assert!(installed.contains("b"));
    assert!(installed.contains("c"));
}

#[test]
fn mock_manager_installed_packages_empty() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let mock = MockPackageManager::new("test", true, vec![]);
    let installed = mock.installed_packages(&cx).unwrap();
    assert!(installed.is_empty());
}

// --- brew path_dirs on different platforms ---

// --- Comprehensive SimpleManager constructor tests ---

// --- SimpleManager package_aliases for managers without aliases ---

// --- Verify parse function outputs match expected types ---

// --- parse_winget_list real-world output ---

// --- parse_choco_list real-world output ---

// --- parse_scoop_list real-world output ---

// =========================================================================
// Additional coverage — output verification, error paths
// =========================================================================

// --- ScriptedManager error variants ---

// --- run_pkg_cmd error kind dispatch ---
// These tests cover all error_kind paths through ScriptedManager since it calls
// run_pkg_cmd_msg (for {package} mode) and run_pkg_cmd (for batch mode)

// --- apply_packages output verification ---

#[test]
fn apply_packages_skip_prints_warning() {
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let actions = vec![PackageAction::Skip {
        manager: "snap".into(),
        reason: "'snap' not available — cannot auto-install on this platform".into(),
        origin: "local".into(),
    }];
    apply_packages(&actions, &[], &cx).unwrap();
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("snap") && output.contains("cannot auto-install"),
        "expected skip warning, got: {}",
        output
    );
}

// --- ScriptedManager with stderr error messages ---

// --- extract_caveats with combined stdout+stderr ---

// --- parse helpers with realistic multi-line edge cases ---

// --- winget parse with Unicode characters ---

// --- parse_tab_separated with edge cases ---

// --- parse_brew_versions with special package names ---

// --- cargo install list with path-based installs ---

// --- pipx venvs with nested metadata ---

// --- npm list with overrides ---

// --- choco list with .extension packages ---

// --- resolve_manifest_packages_cached with dedup across inline+file ---

#[test]
fn resolve_manifest_packages_apt_dedup() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("pkgs.txt"), "curl\nwget\ngit\n").unwrap();

    let mut packages = PackagesSpec {
        apt: Some(cfgd_core::config::AptSpec {
            file: Some("pkgs.txt".into()),
            // "curl" already inline — should not duplicate
            packages: vec!["curl".into(), "vim".into()],
        }),
        ..Default::default()
    };

    resolve_manifests_fresh(&mut packages, dir.path()).unwrap();
    let apt = packages.apt.as_ref().unwrap();
    let curl_count = apt.packages.iter().filter(|p| *p == "curl").count();
    assert_eq!(curl_count, 1, "curl should not be duplicated");
    assert!(apt.packages.contains(&"wget".to_string()));
    assert!(apt.packages.contains(&"git".to_string()));
    assert!(apt.packages.contains(&"vim".to_string()));
}

#[test]
fn resolve_manifest_packages_cargo_dedup() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[dependencies]\nserde = \"1\"\ntokio = \"1\"\n",
    )
    .unwrap();

    let mut packages = PackagesSpec {
        cargo: Some(cfgd_core::config::CargoSpec {
            file: Some("Cargo.toml".into()),
            packages: vec!["serde".into(), "clap".into()],
        }),
        ..Default::default()
    };

    resolve_manifests_fresh(&mut packages, dir.path()).unwrap();
    let cargo = packages.cargo.as_ref().unwrap();
    let serde_count = cargo.packages.iter().filter(|p| *p == "serde").count();
    assert_eq!(serde_count, 1, "serde should not be duplicated");
    assert!(cargo.packages.contains(&"tokio".to_string()));
    assert!(cargo.packages.contains(&"clap".to_string()));
}

#[test]
fn resolve_manifest_packages_npm_dedup() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        r#"{"dependencies": {"express": "^4", "lodash": "^4"}}"#,
    )
    .unwrap();

    let mut packages = PackagesSpec {
        npm: Some(cfgd_core::config::NpmSpec {
            file: Some("package.json".into()),
            global: vec!["express".into(), "typescript".into()],
        }),
        ..Default::default()
    };

    resolve_manifests_fresh(&mut packages, dir.path()).unwrap();
    let npm = packages.npm.as_ref().unwrap();
    let express_count = npm.global.iter().filter(|p| *p == "express").count();
    assert_eq!(express_count, 1, "express should not be duplicated");
    assert!(npm.global.contains(&"lodash".to_string()));
    assert!(npm.global.contains(&"typescript".to_string()));
}

// --- ScriptedManager with update command that has stderr ---

// --- plan_packages with sub-manager that has no parent bootstrapping ---

#[test]
fn plan_sub_manager_skips_when_parent_not_bootstrapping() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    // brew-cask is unavailable, brew is NOT being bootstrapped → cask should Skip
    let brew = MockPackageManager::new("brew", true, vec!["ripgrep"]); // available
    let cask = MockPackageManager::new("brew-cask", false, vec![]); // unavailable, can't bootstrap

    let profile = test_profile(PackagesSpec {
        brew: Some(cfgd_core::config::BrewSpec {
            formulae: vec!["ripgrep".into()],
            casks: vec!["firefox".into()],
            ..Default::default()
        }),
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&brew, &cask];
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();

    // brew-cask is unavailable and non-bootstrappable, and parent is not being bootstrapped
    assert!(actions.iter().any(|a| matches!(
        a,
        PackageAction::Skip { manager, .. } if manager == "brew-cask"
    )));
}

// --- plan_packages with brew-cask bootstrapping through brew ---

#[test]
fn plan_brew_cask_installs_when_brew_bootstrapping() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let brew = MockPackageManager::new("brew", false, vec![]).with_bootstrap();
    let cask = MockPackageManager::new("brew-cask", false, vec![]);

    let profile = test_profile(PackagesSpec {
        brew: Some(cfgd_core::config::BrewSpec {
            formulae: vec!["ripgrep".into()],
            casks: vec!["firefox".into()],
            ..Default::default()
        }),
        ..Default::default()
    });

    let managers: Vec<&dyn PackageManager> = vec![&brew, &cask];
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();

    // brew-cask should get Install (not Skip) because brew parent is being bootstrapped
    assert!(actions.iter().any(|a| matches!(
        a,
        PackageAction::Install { manager, .. } if manager == "brew-cask"
    )));
}

// --- parse_snap_info_version ---

// --- parse_version_field (flatpak / winget / scoop) ---

// --- parse_nix_search_version ---

// --- parse_go_module_version ---

// --- parse_choco_info_version ---

// --- parse_winget_list ---

// --- parse_choco_list ---

// --- parse_scoop_list ---

// =========================================================================
// Additional coverage: pure-logic parsing, edge cases, apt version parsing
// =========================================================================

// --- query_version_apt string parsing logic ---
// query_version_apt parses `apt-cache policy` output. The function cannot be called
// directly without apt, so this replicates its parsing logic to verify correctness.

// --- query_version_apk string parsing logic ---

// --- query_version_pkg string parsing logic ---

// --- query_version_info string parsing logic ---

// --- parse_nix_search_version edge cases ---

// --- parse_go_module_version edge cases ---

// --- parse_choco_info_version edge cases ---

// --- parse_version_field edge cases ---

// --- parse_snap_info_version edge cases ---

// --- ScriptedManager from_spec comprehensive field verification ---

// --- run_pkg_cmd_prefixed error kind branches ---
// These tests cover them through ScriptedManager since it uses run_pkg_cmd_msg/run_pkg_cmd
// with different error_kind values.

// --- parse_dnf_yum_lines with whitespace-only lines ---

// --- parse_apk_lines single-hyphen-name packages ---

// --- parse_zypper_lines with real-world separators ---

// --- parse_pkg_lines with trailing whitespace ---

// --- extract_caveats with mixed-case warning detection ---

// --- parse_brew_versions edge case: tab-separated ---

// --- parse_tab_separated_versions with whitespace trimming ---

// --- ScriptedManager {packages} vs {package} template modes ---

// --- ScriptedManager per-package error stops early ---

// --- all_package_managers ordering stability ---

#[test]
fn all_package_managers_starts_with_brew_family() {
    let managers = all_package_managers();
    // brew, brew-tap, brew-cask should be the first three
    assert_eq!(managers[0].name(), "brew");
    assert_eq!(managers[1].name(), "brew-tap");
    assert_eq!(managers[2].name(), "brew-cask");
}

#[test]
fn all_package_managers_ends_with_windows_managers() {
    let managers = all_package_managers();
    let len = managers.len();
    // winget, chocolatey, scoop should be the last three
    assert_eq!(managers[len - 3].name(), "winget");
    assert_eq!(managers[len - 2].name(), "chocolatey");
    assert_eq!(managers[len - 1].name(), "scoop");
}

// --- parse_winget_list column detection ---

// --- parse_choco_list with edge cases ---

// --- parse_scoop_list with multiple dash separators ---

// --- strip_version_suffix with complex real-world names ---

// --- strip_arch_suffix with realistic patterns ---

// --- extract_caveats brew edge case: caveats section with only blank lines ---

// --- format_plan_item (package arms) with single-element lists ---

#[test]
fn format_package_actions_single_package_uninstall() {
    let actions = vec![PackageAction::Uninstall {
        manager: "apt".into(),
        packages: vec!["vim".into()],
        origin: "local".into(),
    }];
    let formatted = plan_items(actions);
    assert_eq!(formatted[0], "apt uninstall vim");
}

// --- parse_simple_lines deduplication behavior ---

// --- parse_dnf_yum_lines with multiple skip prefixes ---

// --- parse_apk_lines with real alpine package output ---

// --- ScriptedManager available_version always None ---

// --- parse_brew_versions handles multiple versions correctly ---

// --- parse_winget_list with minimal spacing ---

// --- plan_packages with many managers but no desired packages ---

#[test]
fn plan_packages_many_managers_all_empty() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let mocks: Vec<MockPackageManager> = vec![
        MockPackageManager::new("brew", true, vec!["ripgrep"]),
        MockPackageManager::new("cargo", true, vec!["bat"]),
        MockPackageManager::new("npm", true, vec!["typescript"]),
        MockPackageManager::new("apt", true, vec!["curl"]),
    ];
    let profile = test_profile(PackagesSpec::default());
    let managers: Vec<&dyn PackageManager> =
        mocks.iter().map(|m| m as &dyn PackageManager).collect();
    let actions = plan_packages(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();
    assert!(actions.is_empty(), "no desired packages → no actions");
}

// --- custom_managers trait conformance ---

// --- parse_choco_info_version with real-world output ---

// --- parse_snap_info_version with real-world output ---

// --- parse_nix_search_version with multiple architectures ---

// --- parse_go_module_version with real-world output ---

// --- apt_aliases comprehensive ---

// --- dnf_aliases comprehensive ---

// --- SimpleManager constructor field validation ---

// --- extract_brewfile_name edge cases ---

#[test]
fn extract_brewfile_name_double_quoted_with_options() {
    assert_eq!(
        extract_brewfile_name(r#"brew "openssl@3", link: true, force: true"#),
        Some("openssl@3".to_string())
    );
}

#[test]
fn extract_brewfile_name_single_quoted_with_options() {
    assert_eq!(
        extract_brewfile_name("cask 'firefox', args: { language: 'en' }"),
        Some("firefox".to_string())
    );
}

// --- add_package to flatpak idempotent ---

#[test]
fn add_package_flatpak_creates_spec() {
    let mut packages = PackagesSpec::default();
    assert!(packages.flatpak.is_none());
    add_package("flatpak", "org.videolan.VLC", &mut packages).unwrap();
    assert!(packages.flatpak.is_some());
    assert_eq!(
        packages.flatpak.as_ref().unwrap().packages,
        vec!["org.videolan.VLC"]
    );
}

// --- remove_package from snap classic list ---

#[test]
fn remove_package_snap_from_packages_list() {
    let mut packages = PackagesSpec {
        snap: Some(cfgd_core::config::SnapSpec {
            packages: vec!["core".into(), "snapd".into()],
            classic: vec!["code".into()],
        }),
        ..Default::default()
    };

    let removed = remove_package("snap", "core", &mut packages).unwrap();
    assert!(removed);
    let snap = packages.snap.as_ref().unwrap();
    assert_eq!(snap.packages, vec!["snapd"]);
    assert_eq!(snap.classic, vec!["code"]); // unchanged
}

// =========================================================================
// Coverage-targeted tests: exercise production functions directly
// =========================================================================

// --- sudo_cmd() production function ---

// --- strip_sudo_for_exec on real root check ---

// --- SimpleManager::is_available() dispatch with custom fn ---

// --- SimpleManager::bootstrap() is no-op ---

// --- Concrete manager bootstrap_plan and is_available ---

// --- run_pkg_cmd error kind dispatch (exercised through real commands) ---
// These use sh -c to create controlled failures that exercise run_pkg_cmd_prefixed
// error paths with specific error_kind values.

// --- run_pkg_cmd_prefixed with IO error ---

// --- brew_available() ---

// --- cargo_available() / go_available() / npm_available() / pipx_available() ---

#[test]
fn find_helpers_return_consistent_results() {
    // Exercise the find_* and *_available() helper functions
    assert_eq!(cargo_available(), find_npm().is_some() || cargo_available());
    // The point is to call these functions to get coverage
    let _ = find_npm();
    let _ = find_pipx();
    let _ = find_go();
    let _ = npm_available();
    let _ = pipx_available();
    let _ = go_available();
}

// --- cargo_cmd() / npm_cmd() / pipx_cmd() / go_cmd() ---

#[test]
fn cmd_builders_return_valid_commands() {
    // Exercise the *_cmd() functions that build Command objects
    let _cargo = cargo_cmd();
    let _npm = npm_cmd();
    let _pipx = pipx_cmd();
    let _go = go_cmd();
    // These should not panic regardless of tool availability
}

// --- brew_cmd() ---

// --- path_with_brew() / brew_path() ---

// --- ScriptedManager::is_available through trait ---

// --- ScriptedManager::bootstrap through trait ---

// --- WingetManager::bootstrap error ---

// --- ChocolateyManager and ScoopManager bootstrap plans ---

// --- BrewManager::path_dirs called through trait ---

#[test]
#[serial_test::serial]
fn brew_path_dirs_through_trait() {
    // `brew_path_dirs` answers from `CFGD_BREW_BIN` when it is set, so the
    // platform arm this pins is only reachable with the seam clear; a sibling
    // test's brew shim is a process-global that would answer in its place.
    let _no_seam = cfgd_core::test_helpers::EnvVarGuard::unset(crate::seams::BREW_BIN_ENV);
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let mgr: Box<dyn PackageManager> = Box::new(BrewManager);
    let dirs = mgr.path_dirs(&cx);
    assert_eq!(
        dirs,
        super::shared::brew_path_dirs(),
        "the trait answers as the free function does"
    );
    if cfg!(target_os = "linux") {
        assert_eq!(dirs.len(), 2);
    }
}

// --- SimpleManager parse_list function pointers ---

// --- SimpleManager query_version function pointers ---

// These call the actual query_version functions which shell out to system
// commands. This verifies they at least return Ok when the command is not found.

// --- SimpleManager::display_cmd with packages ---

// --- BrewManager update path ---

// --- CargoManager::update is no-op ---

// --- GoInstallManager::update is no-op ---

// --- NixManager::update is no-op ---

// --- plan_packages_observed: the versioned enumeration feeds the satisfies-gate ---

/// Mock in the shape of a case-insensitive manager (chocolatey / winget /
/// scoop): the versioned listing keeps the REGISTERED display case while
/// `package_identity` folds to lowercase — the exact pair the planner must
/// reconcile when it derives its diff set from the versioned enumeration.
struct CiVersionedMockManager;

impl PackageManager for CiVersionedMockManager {
    fn name(&self) -> &str {
        "winget"
    }
    fn upgrade_verb(&self) -> Option<&'static str> {
        Some("install")
    }
    fn is_available(&self) -> bool {
        true
    }
    fn bootstrap_plan_given(
        &self,
        _delivered: &dyn Fn(&str) -> bool,
    ) -> Option<cfgd_core::providers::BootstrapPlan> {
        None
    }
    fn bootstrap(&self, _cx: &PackageContext<'_>) -> Result<()> {
        Ok(())
    }
    fn installed_packages(&self, _cx: &PackageContext<'_>) -> Result<HashSet<String>> {
        Ok(HashSet::from(["tool".to_string(), "fzf".to_string()]))
    }
    fn installed_packages_with_versions(
        &self,
        _cx: &PackageContext<'_>,
    ) -> Result<Vec<cfgd_core::providers::PackageInfo>> {
        Ok(vec![
            cfgd_core::providers::PackageInfo {
                name: "Tool".into(),
                version: "14.2.0".into(),
            },
            cfgd_core::providers::PackageInfo {
                name: "Fzf".into(),
                version: "0.46.1".into(),
            },
        ])
    }
    fn package_identity(&self, entry: &str) -> String {
        entry.to_lowercase()
    }
    fn listed_identity(&self, listed_name: &str) -> String {
        listed_name.to_lowercase()
    }
    fn install(&self, _: &[String], _: &PackageContext<'_>) -> Result<()> {
        Ok(())
    }
    fn uninstall(&self, _: &[String], _: &PackageContext<'_>) -> Result<()> {
        Ok(())
    }
    fn available_version(&self, _: &str) -> Result<Option<String>> {
        Ok(None)
    }
}

#[test]
fn observed_enumeration_threads_manager_versions_into_the_satisfies_gate() {
    // End-to-end through the production wiring: the planner's OWN versioned
    // enumeration (no second shell-out) is what the source classification
    // judges a pinned item against, with names folded through
    // `package_identity` on both sides.
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let mock = CiVersionedMockManager;
    let profile = test_profile(PackagesSpec {
        winget: vec!["Tool@^14".into(), "Fzf".into()],
        ..Default::default()
    });
    let managers: Vec<&dyn PackageManager> = vec![&mock];

    let (actions, actual) =
        plan_packages_observed(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();

    // The diff still compares the folded identity space: `Fzf` is installed
    // (as `fzf`), while the pinned entry's identity holds real plan work —
    // accepting a satisfied pin converges it, never silently skips it.
    let items = plan_items(actions);
    assert!(
        items.iter().any(|i| i.contains("Tool@^14")),
        "the pinned entry still plans its converging install: {items:?}"
    );
    assert!(
        !items.iter().any(|i| i.contains("Fzf")),
        "the display-case listing folds onto the installed identity: {items:?}"
    );

    // The classification consumes that same observation: a satisfied pin
    // auto-accepts with the manager-reported version in its provenance, and
    // the verbatim-installed item auto-accepts with its version named.
    let layer = cfgd_core::config::ProfileLayer {
        source: "acme".to_string(),
        profile_name: "offered".to_string(),
        priority: 500,
        policy: cfgd_core::config::LayerPolicy::Recommended,
        spec: cfgd_core::config::ProfileSpec {
            packages: Some(PackagesSpec {
                winget: vec!["Tool@^14".into(), "Fzf".into()],
                ..Default::default()
            }),
            ..Default::default()
        },
    };
    let delivered = cfgd_core::reconciler::DeliveredItems::from_layers(&[layer]);
    let review = cfgd_core::reconciler::review_source_policy(
        &state,
        "acme",
        &delivered,
        &cfgd_core::config::AutoApplyPolicyConfig::default(),
        &actual,
    )
    .unwrap();

    let mut accepted: Vec<(String, String)> = review
        .auto_accepted
        .iter()
        .map(|a| (a.resource.clone(), a.reason.clone()))
        .collect();
    accepted.sort();
    assert_eq!(
        accepted,
        vec![
            (
                "packages.winget.Fzf".to_string(),
                "already installed (0.46.1)".to_string()
            ),
            (
                "packages.winget.Tool@^14".to_string(),
                "installed 14.2.0 satisfies ^14".to_string()
            ),
        ],
        "the production enumeration answers both shapes: {review:?}"
    );
    assert!(
        review.to_mint.is_empty(),
        "nothing left to ask: {:?}",
        review.to_mint
    );
}

/// Mock in FreeBSD `pkg`'s shape: `package_identity` strips a trailing
/// `-VERSION` and is NOT a fixed point (`drm-510-kmod` strips again to
/// `drm`), while the versioned listing is the trait default — names already
/// in identity space, stripped once by the listing parse.
struct PkgLikeMockManager;

impl PackageManager for PkgLikeMockManager {
    fn name(&self) -> &str {
        "pkg"
    }
    fn upgrade_verb(&self) -> Option<&'static str> {
        Some("install")
    }
    fn is_available(&self) -> bool {
        true
    }
    fn bootstrap_plan_given(
        &self,
        _delivered: &dyn Fn(&str) -> bool,
    ) -> Option<cfgd_core::providers::BootstrapPlan> {
        None
    }
    fn bootstrap(&self, _cx: &PackageContext<'_>) -> Result<()> {
        Ok(())
    }
    fn installed_packages(&self, _cx: &PackageContext<'_>) -> Result<HashSet<String>> {
        // What `parse_pkg_lines` yields for a listed `drm-510-kmod-5.10.163_1`.
        Ok(HashSet::from(["drm-510-kmod".to_string()]))
    }
    fn package_identity(&self, entry: &str) -> String {
        super::shared::strip_version_suffix(entry)
    }
    fn install(&self, _: &[String], _: &PackageContext<'_>) -> Result<()> {
        Ok(())
    }
    fn uninstall(&self, _: &[String], _: &PackageContext<'_>) -> Result<()> {
        Ok(())
    }
    fn available_version(&self, _: &str) -> Result<Option<String>> {
        Ok(None)
    }
}

#[test]
fn a_non_fixed_point_identity_never_collapses_a_listed_name() {
    // The listing already reports identities (stripped once); applying the
    // entry-side fold to it again would collapse `drm-510-kmod` onto `drm` —
    // suppressing a real install and, worse, minting auto-accept consent for
    // a package that is NOT installed. Fail-closed means neither may happen.
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let mock = PkgLikeMockManager;
    let profile = test_profile(PackagesSpec {
        pkg: vec!["drm".into()],
        ..Default::default()
    });
    let managers: Vec<&dyn PackageManager> = vec![&mock];

    let (actions, actual) =
        plan_packages_observed(&profile, &[], &managers, &HashSet::new(), &cx).unwrap();

    let items = plan_items(actions);
    assert!(
        items.iter().any(|i| i.contains("drm")),
        "`drm` is not installed — `drm-510-kmod` is a different package — so \
         the install must be planned: {items:?}"
    );

    let layer = cfgd_core::config::ProfileLayer {
        source: "acme".to_string(),
        profile_name: "offered".to_string(),
        priority: 500,
        policy: cfgd_core::config::LayerPolicy::Recommended,
        spec: cfgd_core::config::ProfileSpec {
            packages: Some(PackagesSpec {
                pkg: vec!["drm".into()],
                ..Default::default()
            }),
            ..Default::default()
        },
    };
    let delivered = cfgd_core::reconciler::DeliveredItems::from_layers(&[layer]);
    let review = cfgd_core::reconciler::review_source_policy(
        &state,
        "acme",
        &delivered,
        &cfgd_core::config::AutoApplyPolicyConfig::default(),
        &actual,
    )
    .unwrap();

    assert!(
        review.auto_accepted.is_empty(),
        "a listed `drm-510-kmod` is not consent for `drm`: {:?}",
        review.auto_accepted
    );
    assert_eq!(
        review
            .to_mint
            .iter()
            .map(|m| m.resource.as_str())
            .collect::<Vec<_>>(),
        vec!["packages.pkg.drm"],
        "the not-installed item still owes its question"
    );
}

// --- ManifestCache ---

fn apt_manifest_spec() -> PackagesSpec {
    PackagesSpec {
        apt: Some(cfgd_core::config::AptSpec {
            file: Some("packages.apt.txt".into()),
            packages: vec![],
        }),
        ..Default::default()
    }
}

fn resolved_apt(spec: PackagesSpec) -> Vec<String> {
    spec.apt.expect("apt spec present").packages
}

#[test]
fn a_cached_manifest_is_read_once_per_run() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = dir.path().join("packages.apt.txt");
    std::fs::write(&manifest, "git\ncurl\n").unwrap();
    let meta = std::fs::metadata(&manifest).unwrap();
    let times = std::fs::FileTimes::new()
        .set_accessed(meta.accessed().unwrap())
        .set_modified(meta.modified().unwrap());

    let cache = ManifestCache::default();
    let mut first = apt_manifest_spec();
    resolve_manifest_packages_cached(&mut first, &mut LayerSources::default(), dir.path(), &cache)
        .unwrap();
    assert_eq!(resolved_apt(first), vec!["git", "curl"]);

    // Rewritten to the same length with the same mtime restored: the file is
    // byte-for-byte indistinguishable, to everything the cache stats, from the
    // one this run already read. A second pass answering with the OLD names is
    // the only way to observe that it did not read the file again.
    std::fs::write(&manifest, "ab\ncdefg\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&manifest)
        .unwrap()
        .set_times(times)
        .unwrap();

    let mut second = apt_manifest_spec();
    resolve_manifest_packages_cached(
        &mut second,
        &mut LayerSources::default(),
        dir.path(),
        &cache,
    )
    .unwrap();
    assert_eq!(resolved_apt(second), vec!["git", "curl"]);
}

#[test]
fn a_changed_manifest_is_read_again() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = dir.path().join("packages.apt.txt");
    std::fs::write(&manifest, "git\ncurl\n").unwrap();

    let cache = ManifestCache::default();
    let mut first = apt_manifest_spec();
    resolve_manifest_packages_cached(&mut first, &mut LayerSources::default(), dir.path(), &cache)
        .unwrap();
    assert_eq!(resolved_apt(first), vec!["git", "curl"]);

    // A lifecycle hook rewriting a manifest mid-run changes its length, so the
    // entry describing the old bytes is retired rather than merged.
    std::fs::write(&manifest, "ripgrep\n").unwrap();
    let mut second = apt_manifest_spec();
    resolve_manifest_packages_cached(
        &mut second,
        &mut LayerSources::default(),
        dir.path(),
        &cache,
    )
    .unwrap();
    assert_eq!(resolved_apt(second), vec!["ripgrep"]);
}

#[test]
fn separate_manifest_caches_never_share_a_parse() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = dir.path().join("packages.apt.txt");
    std::fs::write(&manifest, "git\ncurl\n").unwrap();
    let meta = std::fs::metadata(&manifest).unwrap();
    let times = std::fs::FileTimes::new()
        .set_accessed(meta.accessed().unwrap())
        .set_modified(meta.modified().unwrap());

    let mut first = apt_manifest_spec();
    resolve_manifests_fresh(&mut first, dir.path()).unwrap();
    assert_eq!(resolved_apt(first), vec!["git", "curl"]);

    std::fs::write(&manifest, "ab\ncdefg\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&manifest)
        .unwrap()
        .set_times(times)
        .unwrap();

    let mut second = apt_manifest_spec();
    resolve_manifests_fresh(&mut second, dir.path()).unwrap();
    assert_eq!(resolved_apt(second), vec!["ab", "cdefg"]);
}

/// How one registered manager states the versions it lists, which is what
/// decides whether the trait's loose-semver comparator can judge a declared
/// `minVersion` against them.
enum VersionGrammar {
    /// Plain semver: the trait default is correct. `sample` is a real
    /// listing string of this manager, and `incomparable` a shape the default
    /// deliberately refuses — a floor against it is an honest check error
    /// rather than an invented verdict.
    Semver {
        sample: &'static str,
        incomparable: Option<&'static str>,
    },
    /// A packaging grammar carrying fields semver reads as a prerelease or
    /// refuses outright. `sample` is a real listing string of this family and
    /// `floor` a declaration it must clear.
    Packaged {
        sample: &'static str,
        floor: &'static str,
    },
    /// The tool owns the comparison end to end (the manager shells out to its
    /// own comparator), so the floor is driven through a shim: what must hold
    /// is that the DECLARATION reaches the tool in a spelling the tool can
    /// read.
    ToolOwned {
        sample: &'static str,
        floor: &'static str,
    },
}

/// Where a manager's `sample` version really comes from, so the grammar table
/// cannot classify a family against a version string that family never states.
enum SampleRead {
    /// The family's own installed-listing parser, and a fixture in the shape
    /// its tool prints. `parse` is the production function, not a restatement
    /// of it: a listing whose grammar moves takes the sample with it.
    Listed {
        fixture: &'static str,
        parse: fn(&str) -> Vec<cfgd_core::providers::PackageInfo>,
    },
    /// The family's installed listing states no version at all, so its sample
    /// is what the single-package version query reads instead. `seam` is the
    /// `CFGD_*_BIN` variable that query spawns through, and `stdout` what the
    /// tool answers with.
    Queried {
        seam: &'static str,
        stdout: &'static str,
    },
    /// The family states no version anywhere: a brew tap is a repository, and
    /// its entries carry the unknown sentinel rather than a version at all.
    Unlisted,
}

/// The listing parsers whose production signature takes parsed JSON rather
/// than the tool's stdout, adapted to the one shape the table holds.
fn npm_listing_versions(stdout: &str) -> Vec<cfgd_core::providers::PackageInfo> {
    let parsed: serde_json::Value = serde_json::from_str(stdout).expect("npm fixture is JSON");
    super::npm::parse_npm_list_versions(&parsed)
}

fn pipx_listing_versions(stdout: &str) -> Vec<cfgd_core::providers::PackageInfo> {
    let parsed: serde_json::Value = serde_json::from_str(stdout).expect("pipx fixture is JSON");
    super::pipx::parse_pipx_list_versions(&parsed)
}

/// go reads its versions per BINARY rather than as one listing, so the batch
/// parser is fed the one path the fixture's transcript names.
fn go_listing_versions(stdout: &str) -> Vec<cfgd_core::providers::PackageInfo> {
    let paths = vec!["/go/bin/gopls".to_string()];
    super::go::parse_go_version_m_batch(stdout, &paths)
        .into_iter()
        .map(|(name, version)| cfgd_core::providers::PackageInfo { name, version })
        .collect()
}

/// Every registered manager against its real version grammar. A manager whose
/// listings carry packaging fields needs its own comparator, or every package
/// it holds with a declared floor reports a check that could not run AND is
/// re-planned as an install on a converged machine — the defect brew shipped
/// with while its distro siblings were being swept.
///
/// A newly registered manager fails this walk until it is classified here,
/// which is the mechanism that keeps the next family honest.
const MANAGER_VERSION_GRAMMARS: &[(&str, VersionGrammar, SampleRead)] = &[
    // Homebrew: `<upstream>_<revision>` for a formula, `<version>,<build>`
    // for a cask. A tap has no versions, so the default never judges one.
    (
        "brew",
        VersionGrammar::Packaged {
            sample: "0.12.5_1",
            floor: "0.11",
        },
        SampleRead::Listed {
            fixture: "ripgrep 0.12.5_1\n",
            parse: super::brew::parse_brew_versions,
        },
    ),
    (
        "brew-cask",
        VersionGrammar::Packaged {
            sample: "1.2.3,4567",
            floor: "1.2",
        },
        SampleRead::Listed {
            fixture: "rectangle 1.2.3,4567\n",
            parse: super::brew::parse_brew_versions,
        },
    ),
    (
        "brew-tap",
        VersionGrammar::Semver {
            sample: "1.0.0",
            incomparable: None,
        },
        SampleRead::Unlisted,
    ),
    // The distro families: `[<epoch>:]<upstream>[-<revision>]`.
    (
        "apt",
        VersionGrammar::Packaged {
            sample: "1:2.34-0ubuntu3.4",
            floor: "2",
        },
        SampleRead::Listed {
            fixture: "vim\t1:2.34-0ubuntu3.4\n",
            parse: super::versions::parse_apt_versions,
        },
    ),
    // rpm's `%{VERSION}` is the upstream field alone — the release lives in
    // `%{RELEASE}` and the epoch in `%{EPOCH}`, so this family's listing
    // never carries a packaging suffix even though a DECLARED floor may.
    (
        "dnf",
        VersionGrammar::Packaged {
            sample: "1.2.3",
            floor: "1.2",
        },
        SampleRead::Listed {
            fixture: "vim\t1.2.3\n",
            parse: super::versions::parse_rpm_versions,
        },
    ),
    (
        "yum",
        VersionGrammar::Packaged {
            sample: "1.2.3",
            floor: "1.2",
        },
        SampleRead::Listed {
            fixture: "vim\t1.2.3\n",
            parse: super::versions::parse_rpm_versions,
        },
    ),
    // The four families whose installed listing states no version at all:
    // their samples are what the single-package version QUERY reads, so the
    // weld drives each one's own `CFGD_*_BIN` seam instead of a parser.
    (
        "apk",
        VersionGrammar::Packaged {
            sample: "3.0.0-r0",
            floor: "2",
        },
        SampleRead::Queried {
            seam: super::versions::APK_BIN_ENV,
            stdout: "curl policy:\n  3.0.0-r0:\n    https://dl-cdn.alpinelinux.org/alpine\n",
        },
    ),
    (
        "pacman",
        VersionGrammar::Packaged {
            sample: "1.2.3-2",
            floor: "1.2",
        },
        SampleRead::Queried {
            seam: super::versions::PACMAN_BIN_ENV,
            stdout: "Repository      : extra\nName            : curl\nVersion         : 1.2.3-2\n",
        },
    ),
    (
        "zypper",
        VersionGrammar::Packaged {
            sample: "1.2.3-2",
            floor: "1.2",
        },
        SampleRead::Queried {
            seam: super::versions::ZYPPER_BIN_ENV,
            stdout: "Name           : curl\nVersion        : 1.2.3-2\nArch           : x86_64\n",
        },
    ),
    // FreeBSD carries PORTEPOCH and PORTREVISION and defers to `pkg version -t`.
    (
        "pkg",
        VersionGrammar::ToolOwned {
            sample: "1.2.0_1,1",
            floor: "v1.2.0",
        },
        SampleRead::Queried {
            seam: super::versions::PKG_BIN_ENV,
            stdout: "curl\t1.2.0_1,1\n",
        },
    ),
    // Language and app-store managers publish plain semver (`cargo search`,
    // `npm view`, PyPI, `go list -m`, nix, snap, flatpak) or vendor versions
    // the shared parser reads as-is (winget, chocolatey, scoop).
    (
        "cargo",
        VersionGrammar::Semver {
            sample: "0.4.19",
            incomparable: None,
        },
        SampleRead::Listed {
            fixture: "ripgrep v0.4.19:\n    rg\n",
            parse: super::cargo::parse_cargo_install_list,
        },
    ),
    (
        "npm",
        VersionGrammar::Semver {
            sample: "10.9.2",
            incomparable: None,
        },
        SampleRead::Listed {
            fixture: r#"{"dependencies":{"npm":{"version":"10.9.2"}}}"#,
            parse: npm_listing_versions,
        },
    ),
    (
        "pipx",
        VersionGrammar::Semver {
            sample: "24.0.1",
            incomparable: None,
        },
        SampleRead::Listed {
            fixture: r#"{"venvs":{"black":{"metadata":{"main_package":{"package_version":"24.0.1"}}}}}"#,
            parse: pipx_listing_versions,
        },
    ),
    // `go version -m` states the module version with go's own `v` prefix,
    // which the parser strips: the sample is the version cfgd compares, not
    // the string the tool printed.
    (
        "go",
        VersionGrammar::Semver {
            sample: "0.16.2",
            incomparable: None,
        },
        SampleRead::Listed {
            fixture: "/go/bin/gopls: go1.21.5\n\tpath\texample.com/gopls\n\tmod\texample.com/gopls\tv0.16.2\th1:aaa=\n",
            parse: go_listing_versions,
        },
    ),
    (
        "nix",
        VersionGrammar::Semver {
            sample: "0.10.0",
            incomparable: None,
        },
        SampleRead::Listed {
            fixture: r#"{"elements":{"ripgrep":{"storePaths":["/nix/store/aaaaaaaa-ripgrep-0.10.0"]}}}"#,
            parse: super::nix::parse_nix_profile_list_versions,
        },
    ),
    (
        "snap",
        VersionGrammar::Semver {
            sample: "2.61.3",
            incomparable: None,
        },
        SampleRead::Listed {
            fixture: "Name  Version  Rev  Tracking  Publisher  Notes\ncore  2.61.3  16574  latest/stable  canonical  core\n",
            parse: super::snap::parse_snap_list_versions,
        },
    ),
    (
        "flatpak",
        VersionGrammar::Semver {
            sample: "2.10.36",
            incomparable: None,
        },
        SampleRead::Listed {
            fixture: "org.gnome.Calculator\t2.10.36\n",
            parse: super::flatpak::parse_flatpak_app_list_versions,
        },
    ),
    (
        "winget",
        VersionGrammar::Packaged {
            sample: "133.0.6943.98",
            floor: "133",
        },
        SampleRead::Listed {
            fixture: "Name  Id       Version\n-----------------------\nFoo   Chrome   133.0.6943.98\n", // space-run-ok: a fixture reproducing the manager's own column-aligned listing.
            parse: super::winget::parse_winget_list_versions,
        },
    ),
    (
        "chocolatey",
        VersionGrammar::Packaged {
            sample: "4.7.1.2019",
            floor: "4.7",
        },
        SampleRead::Listed {
            fixture: "Chocolatey v2.2.2\nnodejs 4.7.1.2019\n1 packages installed.\n",
            parse: super::choco::parse_choco_list_versions,
        },
    ),
    (
        "scoop",
        VersionGrammar::Semver {
            sample: "22.0.0",
            incomparable: None,
        },
        SampleRead::Listed {
            fixture: r#"{"apps":[{"Name":"nodejs","Version":"22.0.0"}]}"#,
            parse: super::scoop::parse_scoop_export_versions,
        },
    ),
];

#[test]
fn every_registered_manager_judges_a_floor_in_its_own_version_grammar() {
    for mgr in all_package_managers() {
        let (_, grammar, read) = MANAGER_VERSION_GRAMMARS
            .iter()
            .find(|(name, _, _)| *name == mgr.name())
            .unwrap_or_else(|| {
                panic!(
                    "{}: classify this manager's version grammar — a packaging \
                     suffix the default comparator cannot read makes every \
                     declared minVersion an erroring check",
                    mgr.name()
                )
            });
        match grammar {
            VersionGrammar::Semver {
                sample,
                incomparable,
            } => {
                assert!(
                    mgr.version_comparable(sample),
                    "{}: {sample} is this manager's own listing shape",
                    mgr.name()
                );
                assert!(
                    mgr.version_meets_minimum(sample, sample),
                    "{}: {sample} clears a floor of itself",
                    mgr.name()
                );
                assert!(
                    !mgr.floor_comparable(">=1.2"),
                    "{}: a range written where a version belongs is a floor this \
                     comparator cannot judge, so the check errors rather than \
                     reporting drift forever",
                    mgr.name()
                );
                if let Some(refused) = incomparable {
                    assert!(
                        !mgr.version_comparable(refused),
                        "{}: {refused} is a shape this comparator cannot judge, so \
                         a floor against it is an erroring check rather than an \
                         invented verdict",
                        mgr.name()
                    );
                }
            }
            VersionGrammar::Packaged { sample, floor } => {
                // The floor guard is the MANAGER's: this family reads
                // packaging fields, so a declaration carrying them is a
                // comparable floor and never a check error.
                assert!(
                    mgr.floor_comparable(sample),
                    "{}: {sample} is a floor this family can compare against",
                    mgr.name()
                );
                assert!(
                    mgr.version_comparable(sample),
                    "{}: {sample} is this family's own listing shape, not an \
                     unreadable version",
                    mgr.name()
                );
                assert!(
                    mgr.version_meets_minimum(sample, floor),
                    "{}: {sample} clears a declared floor of {floor}",
                    mgr.name()
                );
            }
            VersionGrammar::ToolOwned { sample, floor } => {
                assert!(
                    mgr.version_comparable(sample),
                    "{}: the tool's own comparator reads everything it lists",
                    mgr.name()
                );
                assert!(
                    mgr.floor_comparable(floor),
                    "{}: {floor} is a declaration this family carries to its tool \
                     rather than refusing, or the floor the tool half drives \
                     through the shim would never reach it",
                    mgr.name()
                );
                // The tool owns this family's grammar, so the shapes it reads
                // stay comparable — a letter suffix FreeBSD orders by
                // collation among them — while a range expression is refused
                // here as everywhere: `pkg version -t` settles one by
                // collation, which is an answer rather than a comparison.
                // Both questions are answered without spawning the tool; what
                // the tool itself must say is
                // `a_tool_owned_manager_reaches_its_tool_with_a_floor_it_can_read`.
                assert!(
                    mgr.floor_comparable("1.2.x"),
                    "{}: the tool orders its own letter suffixes",
                    mgr.name()
                );
                assert!(
                    !mgr.floor_comparable(">=1.2"),
                    "{}: a range expression is no version in any grammar",
                    mgr.name()
                );
            }
        }

        // The sample has to be a version this family really states, or the
        // classification above is a claim about a string nothing produces.
        let sample = match grammar {
            VersionGrammar::Semver { sample, .. }
            | VersionGrammar::Packaged { sample, .. }
            | VersionGrammar::ToolOwned { sample, .. } => *sample,
        };
        match read {
            SampleRead::Listed { fixture, parse } => {
                let listed: Vec<String> = parse(fixture).into_iter().map(|p| p.version).collect();
                assert!(
                    listed.iter().any(|v| v == sample),
                    "{}: {sample} is no version this family's own listing parser \
                     produces from its tool's output — it read {listed:?}",
                    mgr.name()
                );
            }
            SampleRead::Unlisted => {
                assert_eq!(
                    mgr.upgrade_verb(),
                    None,
                    "{}: a family stating no version anywhere raises nothing in \
                     place either",
                    mgr.name()
                );
            }
            // Driven through the tool seam by
            // `every_queried_sample_is_what_its_familys_own_version_query_reads`,
            // which serializes against every other test using the same seam.
            SampleRead::Queried { .. } => {}
        }
    }
}

/// The half of the sample-provenance weld that needs a tool: four families
/// list no versions at all, so their samples come from the single-package
/// version query, which spawns. Split out for the same reason
/// `a_tool_owned_manager_reaches_its_tool_with_a_floor_it_can_read` is: it
/// drives a `CFGD_*_BIN` seam and so has to serialize.
#[test]
#[serial_test::serial]
fn every_queried_sample_is_what_its_familys_own_version_query_reads() {
    let mut driven = 0;
    for mgr in all_package_managers() {
        let Some((_, grammar, SampleRead::Queried { seam, stdout })) = MANAGER_VERSION_GRAMMARS
            .iter()
            .find(|(name, _, _)| *name == mgr.name())
        else {
            continue;
        };
        let sample = match grammar {
            VersionGrammar::Semver { sample, .. }
            | VersionGrammar::Packaged { sample, .. }
            | VersionGrammar::ToolOwned { sample, .. } => *sample,
        };
        let _shim = cfgd_core::test_helpers::ToolShim::install(seam, 0, stdout, "");
        let read = mgr
            .available_version("curl")
            .unwrap_or_else(|e| panic!("{}: shimmed version query failed: {e}", mgr.name()));
        assert_eq!(
            read.as_deref(),
            Some(sample),
            "{}: {sample} is no version this family's own query reads back",
            mgr.name()
        );
        driven += 1;
    }
    assert_eq!(
        driven, 4,
        "the four version-less-listing families each drove their own seam"
    );
}

/// The half of the grammar walk that needs the tool itself, split out because
/// it spawns a [`cfgd_core::test_helpers::ToolShim`] and so has to serialize
/// against every other test driving the same env seam, while the walk above
/// answers from the manager alone and runs in parallel.
///
/// A `ToolOwned` manager's `version_comparable` is unconditionally true, so a
/// floor it misreads invents drift rather than erroring: the declaration has to
/// reach the tool in a spelling the tool can read.
#[test]
#[serial_test::serial]
fn a_tool_owned_manager_reaches_its_tool_with_a_floor_it_can_read() {
    for mgr in all_package_managers() {
        let Some((_, VersionGrammar::ToolOwned { sample, floor }, _)) = MANAGER_VERSION_GRAMMARS
            .iter()
            .find(|(name, _, _)| *name == mgr.name())
        else {
            continue;
        };
        // The tool answers `=`, so the floor clears only if the declaration
        // reached it in a spelling it can read.
        let shim =
            cfgd_core::test_helpers::ToolShim::install(super::versions::PKG_BIN_ENV, 0, "=\n", "");
        assert!(
            mgr.version_meets_minimum(sample, floor),
            "{}: a floor declared {floor} clears when the tool says `=`",
            mgr.name()
        );
        let argv = shim.argv_log();
        assert!(
            argv.contains("version -t"),
            "{}: the comparison really reached the tool: {argv}",
            mgr.name()
        );
        assert!(
            !argv.contains(" v"),
            "{}: the declared floor reaches the tool with no `v` for it \
             to compare against a digit: {argv}",
            mgr.name()
        );
    }
}

/// The raise verb a family answers `upgrade_verb()` with, or the seam that
/// proves the alternative when it cannot raise in place at all: a manager
/// answering `None` must then LIST only [`cfgd_core::providers::UNKNOWN_PACKAGE_VERSION`],
/// or a floor check against it is a bug nothing can clear (see
/// `packages::shared::upgrade_each`'s rustdoc). `listing_seam` is the
/// `CFGD_*_BIN` variable that manager's listing spawns through, so the walk
/// can shim it and prove the sentinel without the real tool.
enum RaiseVerb {
    Verb(&'static str),
    None { listing_seam: &'static str },
}

/// What raises a manager's OWN copy, where its package verb does not.
///
/// `cargo install cargo` is not how a rust toolchain moves and `brew upgrade
/// brew` is not how brew moves, so a shortfall sentence about the manager
/// itself cannot be worded from [`RaiseVerb`] alone. [`OwnRaise::PackageVerb`]
/// is the statement that this family really does raise itself the way it
/// raises a package, or that nothing cfgd can run raises it at all.
enum OwnRaise {
    Command(&'static str),
    PackageVerb,
}

/// Every registered manager against the verb it raises an already-held
/// package with, and the command that raises its own copy, both read off the
/// manager's own answers at HEAD. A newly registered manager fails this walk
/// until it is classified here, which is the mechanism that keeps the next
/// family honest.
const MANAGER_RAISE_VERBS: &[(&str, RaiseVerb, OwnRaise)] = &[
    (
        "brew",
        RaiseVerb::Verb("upgrade"),
        OwnRaise::Command("brew update"),
    ),
    (
        "brew-cask",
        RaiseVerb::Verb("upgrade"),
        OwnRaise::Command("brew update"),
    ),
    (
        "brew-tap",
        RaiseVerb::None {
            listing_seam: crate::seams::BREW_BIN_ENV,
        },
        OwnRaise::PackageVerb,
    ),
    ("apt", RaiseVerb::Verb("install"), OwnRaise::PackageVerb),
    (
        "cargo",
        RaiseVerb::Verb("install"),
        OwnRaise::Command("rustup update"),
    ),
    ("npm", RaiseVerb::Verb("install"), OwnRaise::PackageVerb),
    ("pipx", RaiseVerb::Verb("upgrade"), OwnRaise::PackageVerb),
    ("dnf", RaiseVerb::Verb("install"), OwnRaise::PackageVerb),
    ("apk", RaiseVerb::Verb("upgrade"), OwnRaise::PackageVerb),
    ("pacman", RaiseVerb::Verb("-S"), OwnRaise::PackageVerb),
    ("zypper", RaiseVerb::Verb("install"), OwnRaise::PackageVerb),
    ("yum", RaiseVerb::Verb("install"), OwnRaise::PackageVerb),
    ("pkg", RaiseVerb::Verb("install"), OwnRaise::PackageVerb),
    ("snap", RaiseVerb::Verb("refresh"), OwnRaise::PackageVerb),
    ("flatpak", RaiseVerb::Verb("update"), OwnRaise::PackageVerb),
    ("nix", RaiseVerb::Verb("upgrade"), OwnRaise::PackageVerb),
    ("go", RaiseVerb::Verb("install"), OwnRaise::PackageVerb),
    ("winget", RaiseVerb::Verb("install"), OwnRaise::PackageVerb),
    (
        "chocolatey",
        RaiseVerb::Verb("upgrade"),
        OwnRaise::PackageVerb,
    ),
    ("scoop", RaiseVerb::Verb("update"), OwnRaise::PackageVerb),
];

#[test]
#[serial_test::serial]
fn every_registered_manager_declares_how_its_family_raises_a_held_package() {
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = PackageContext::new(&printer, &state);
    for mgr in all_package_managers() {
        let (_, verb, own) = MANAGER_RAISE_VERBS
            .iter()
            .find(|(name, _, _)| *name == mgr.name())
            .unwrap_or_else(|| {
                panic!(
                    "{}: classify this manager's raise verb — an uninventoried \
                     manager could silently disagree with what its own \
                     upgrade_verb() answers",
                    mgr.name()
                )
            });
        let expected = match verb {
            RaiseVerb::Verb(v) => Some(*v),
            RaiseVerb::None { .. } => None,
        };
        assert_eq!(
            mgr.upgrade_verb(),
            expected,
            "{}: MANAGER_RAISE_VERBS disagrees with the manager's own \
             upgrade_verb()",
            mgr.name()
        );
        // A manager naming home env vars has a SHIM on PATH, and a shim's own
        // copy is not what its package verb installs: `cargo install cargo`
        // fetches a second crate and leaves the toolchain the shim resolves
        // exactly where it was. So the family that needs those variables also
        // needs a raise command of its own, and classifying it `PackageVerb`
        // would word a held floor with advice that cannot clear it.
        assert!(
            mgr.home_env_vars().is_empty() || !matches!(own, OwnRaise::PackageVerb),
            "{}: a manager whose binary is a shim (it names {:?}) cannot raise \
             its own copy through its package verb",
            mgr.name(),
            mgr.home_env_vars()
        );
        let expected_own = match own {
            OwnRaise::Command(c) => Some(*c),
            OwnRaise::PackageVerb => None,
        };
        assert_eq!(
            mgr.own_raise().as_deref(),
            expected_own,
            "{}: MANAGER_RAISE_VERBS disagrees with the manager's own \
             own_raise()",
            mgr.name()
        );
        if let RaiseVerb::None { listing_seam } = verb {
            let _shim = cfgd_core::test_helpers::ToolShim::install(
                listing_seam,
                0,
                "one/tap\ntwo/tap\n",
                "",
            );
            let listed = mgr
                .installed_packages_with_versions(&cx)
                .unwrap_or_else(|e| panic!("{}: shimmed listing failed: {e}", mgr.name()));
            assert!(
                !listed.is_empty(),
                "{}: the shim listed two entries",
                mgr.name()
            );
            assert!(
                listed
                    .iter()
                    .all(|p| p.version == cfgd_core::providers::UNKNOWN_PACKAGE_VERSION),
                "{}: a manager that cannot raise must list only the unknown sentinel",
                mgr.name()
            );
        }
    }
}

/// The sentence a reader gets when the toolchain on this host has slipped
/// below a declared floor names the command that moves it. `cargo install
/// cargo` fetches a second copy from crates.io and leaves the toolchain where
/// it was, so the clause is worded from the manager's own raise and held here
/// against the REGISTERED cargo; a mock could answer anything.
#[test]
fn a_held_cargo_below_its_floor_names_rustup_as_the_raise() {
    let managers = all_package_managers();
    let cargo = managers
        .iter()
        .find(|m| m.name() == "cargo")
        .expect("cargo is a registered manager");
    let held = cfgd_core::modules::HeldManager {
        aliases: Vec::new(),
        package: "cargo".to_string(),
        module: "rust".to_string(),
        floor: "1.85".to_string(),
        judgment: cfgd_core::modules::judge_declared_floor(
            cargo.as_ref(),
            "cargo",
            "1.85",
            Some("1.80"),
        ),
    };
    let clause = held.clause(Some(cargo.as_ref()));
    assert!(
        clause.contains("cargo 1.80 is on this host, below the declared minVersion 1.85"),
        "the shortfall states both operands: {clause}"
    );
    assert!(
        clause.contains("raise it with `rustup update`"),
        "a slipped toolchain is raised by rustup; cargo's package verb cannot: {clause}"
    );
}

/// The half of the floor-dedup rule a "simplification" would break. Both
/// `2:1.0` and `1:9.0` are apt-epoch floors no `parse_loose_version` reads,
/// so the dedup can only settle their order in the FAMILY's own grammar —
/// which puts epoch ahead of upstream, so `2:1.0` wins even though its
/// upstream digits (`1.0`) read smaller than `9.0`'s. A pair differing only
/// in whether one carried an epoch AT ALL would pass under a simpler, wrong
/// rule too: "explicit epoch always wins", never comparing epoch VALUES.
// `installed_for(apt)` shells `dpkg-query -f=${Package}\t${Version}\n`, and a
// newline in an argument is what `Command` refuses to hand a `.cmd` shim.
#[cfg(unix)]
#[test]
#[serial_test::serial]
fn a_family_grammar_floor_propagates_through_the_dedup_and_compares_clean() {
    let resolved = cfgd_core::test_helpers::make_empty_resolved();
    let pinned = |name: &str, floor: &str| {
        let mut m = cfgd_core::test_helpers::make_resolved_module(name);
        m.packages = vec![cfgd_core::modules::ResolvedPackage {
            canonical_name: "vim".to_string(),
            resolved_name: "vim".to_string(),
            manager: "apt".to_string(),
            manager_declared: false,
            version: None,
            script: None,
            creates: None,
            only_if: None,
            unless: None,
            min_version: Some(floor.to_string()),
        }];
        m
    };
    let modules = vec![pinned("base", "2:1.0"), pinned("dev", "1:9.0")];

    let apt = all_package_managers()
        .into_iter()
        .find(|m| m.name() == "apt")
        .expect("apt is a registered manager");
    let managers: HashMap<String, &dyn PackageManager> =
        std::iter::once(("apt".to_string(), apt.as_ref())).collect();

    let effective = cfgd_core::effective::effective_desired_packages(
        &resolved.merged,
        &modules,
        Some(&managers),
    );
    assert_eq!(
        effective[0].min_version.as_deref(),
        Some("2:1.0"),
        "epoch dominance beats a larger upstream number in apt's own grammar: {effective:?}"
    );

    // And the whole check, not two detached trait halves: a shimmed dpkg-query
    // listing driven through the engine `cfgd verify` and the live scan both
    // read. A guard added here that asked the SHARED parser would turn the
    // epoch-carrying floors `docs/packages.md` promises work into check errors.
    let _shim = cfgd_core::test_helpers::ToolShim::install(
        super::versions::DPKG_QUERY_BIN_ENV,
        0,
        "vim\t2:8.2.3995-1ubuntu2\n",
        "",
    );
    let printer = cfgd_core::test_helpers::test_printer();
    let state = cfgd_core::test_helpers::test_state();
    let cx = PackageContext::new(&printer, &state);
    let installed = cx.installed_for(apt.as_ref()).expect("the shim lists");
    assert!(
        matches!(
            cfgd_core::reconciler::package_version_floor(
                apt.as_ref(),
                &installed,
                "vim",
                Some("2:1.0"),
            ),
            cfgd_core::reconciler::VersionFloor::Met
        ),
        "an epoch floor is a comparison the family makes, never a check error"
    );
    // The contrast that makes the `Met` above non-vacuous: a package absent
    // from the listing is `Met` too, so only a floor the listed version misses
    // proves the shimmed row was read at all. Same epoch as the listing (2) so
    // the miss comes from the upstream comparison, not from epoch dominance.
    assert!(
        matches!(
            cfgd_core::reconciler::package_version_floor(
                apt.as_ref(),
                &installed,
                "vim",
                Some("2:9.0"),
            ),
            cfgd_core::reconciler::VersionFloor::Below { .. }
        ),
        "and upstream 8.2.3995 misses a same-epoch 2:9.0 floor, so the listing really was read"
    );
}

/// The one-unreadable case belongs to the manager arm too, and order-independently.
/// `>=1.2` is a floor apt cannot read and `1:2.30` is one it can, so the
/// malformed declaration must survive the dedup and reach the check that
/// reports it — whichever module declared it. Falling to the parse ladder here
/// let the family floor win in one order and lose in the other.
#[test]
fn a_floor_the_manager_cannot_read_survives_the_dedup_in_either_order() {
    let resolved = cfgd_core::test_helpers::make_empty_resolved();
    let pinned = |name: &str, floor: &str| {
        let mut m = cfgd_core::test_helpers::make_resolved_module(name);
        m.packages = vec![cfgd_core::modules::ResolvedPackage {
            canonical_name: "vim".to_string(),
            resolved_name: "vim".to_string(),
            manager: "apt".to_string(),
            manager_declared: false,
            version: None,
            script: None,
            creates: None,
            only_if: None,
            unless: None,
            min_version: Some(floor.to_string()),
        }];
        m
    };
    let apt = all_package_managers()
        .into_iter()
        .find(|m| m.name() == "apt")
        .expect("apt is a registered manager");
    let managers: HashMap<String, &dyn PackageManager> =
        std::iter::once(("apt".to_string(), apt.as_ref())).collect();

    for order in [["1:2.30", ">=1.2"], [">=1.2", "1:2.30"]] {
        let modules = vec![pinned("base", order[0]), pinned("dev", order[1])];
        let effective = cfgd_core::effective::effective_desired_packages(
            &resolved.merged,
            &modules,
            Some(&managers),
        );
        assert_eq!(
            effective[0].min_version.as_deref(),
            Some(">=1.2"),
            "the floor the manager cannot read reaches its check: {effective:?}"
        );
    }
}

/// The other direction of the same rule, and the one the round-5 propagate rule
/// got wrong on its own: `1:2.30` is unreadable to the SHARED parser but
/// perfectly comparable to apt. Its explicit epoch of 1 outranks `9.0`'s
/// implicit epoch of 0 — dpkg's own comparator lets epoch dominate upstream
/// entirely, so `1:2.30` is the STRICTER floor here even though its upstream
/// number reads smaller. Letting the unparseable floor lose to a same-epoch
/// upstream comparison here would drop a real constraint with no check error
/// anywhere to show for it.
#[test]
fn a_stricter_readable_floor_beats_a_family_grammar_one_the_manager_can_read() {
    let resolved = cfgd_core::test_helpers::make_empty_resolved();
    let pinned = |name: &str, floor: &str| {
        let mut m = cfgd_core::test_helpers::make_resolved_module(name);
        m.packages = vec![cfgd_core::modules::ResolvedPackage {
            canonical_name: "vim".to_string(),
            resolved_name: "vim".to_string(),
            manager: "apt".to_string(),
            manager_declared: false,
            version: None,
            script: None,
            creates: None,
            only_if: None,
            unless: None,
            min_version: Some(floor.to_string()),
        }];
        m
    };
    let apt = all_package_managers()
        .into_iter()
        .find(|m| m.name() == "apt")
        .expect("apt is a registered manager");
    let managers: HashMap<String, &dyn PackageManager> =
        std::iter::once(("apt".to_string(), apt.as_ref())).collect();

    for order in [["1:2.30", "9.0"], ["9.0", "1:2.30"]] {
        let modules = vec![pinned("base", order[0]), pinned("dev", order[1])];
        let effective = cfgd_core::effective::effective_desired_packages(
            &resolved.merged,
            &modules,
            Some(&managers),
        );
        assert_eq!(
            effective[0].min_version.as_deref(),
            Some("1:2.30"),
            "the strictest floor in the family's own grammar survives: {effective:?}"
        );
    }
}

/// A `pkg` arm names PORT ORIGINS. FreeBSD's Python packages carry the flavour
/// in the name (`py311-pipx`), so a bare `pipx` resolves to nothing and a
/// flavoured name goes stale the moment the default Python moves; the origin
/// (`devel/py-pipx`) is what stays correct. Walked over the whole registry so a
/// manager that grows a `pkg` arm answers this without being named.
#[test]
fn every_mediated_manager_names_its_pkg_origin() {
    let mut walked = Vec::new();
    for m in all_package_managers() {
        let Some(pkgs) = m.mediated_packages("pkg") else {
            continue;
        };
        for pkg in &pkgs {
            let (category, name) = pkg
                .split_once('/')
                .unwrap_or_else(|| panic!("{}'s pkg entry {pkg} is not a port origin", m.name()));
            assert!(
                !category.is_empty() && !name.is_empty() && !name.contains('/'),
                "{}'s pkg entry {pkg} is not a <category>/<name> port origin",
                m.name()
            );
        }
        walked.push(m.name().to_string());
    }
    for expected in ["pipx", "go", "npm"] {
        assert!(
            walked.iter().any(|n| n == expected),
            "the walk must cover {expected}, whose FreeBSD bootstrap this arm exists for: {walked:?}"
        );
    }
}

/// The window [`silence_every_mediator_but_pkg`] holds open, and the ORDER its
/// guards release in.
///
/// A struct's fields drop in DECLARATION order, the reverse of how locals drop,
/// so the exclusive `PATH` guard is declared LAST here and released last: every
/// `EnvVarGuard` above it restores its variable while the lock is still held,
/// which is the whole window the lock exists to close. Reordering these fields
/// would put the `PATH` restore outside the lock, where a parallel reader in the
/// same binary can observe the emptied value.
struct SilencedMediators {
    _memo: cfgd_core::test_helpers::CommandPathMemoTtlGuard,
    _seams: Vec<cfgd_core::test_helpers::EnvVarGuard>,
    _brew: cfgd_core::test_helpers::EnvVarGuard,
    _path: cfgd_core::test_helpers::EnvVarGuard,
    _path_excl: cfgd_core::test_helpers::ExclusiveEnvGuard,
}

/// Every mediator the pipx and npm cascades outrank `pkg` with, silenced so a
/// bare FreeBSD host can be simulated on any developer box: an emptied `PATH`,
/// no tool seams, and a `CFGD_BREW_BIN` naming a file that does not exist,
/// which `brew_available` answers on alone.
///
/// The guards are returned rather than dropped, so a caller holds the window
/// open for as long as it reads a cascade; [`SilencedMediators`] owns the order
/// they release in.
fn silence_every_mediator_but_pkg() -> SilencedMediators {
    // A mediator this process resolved moments ago would otherwise answer from
    // the memo, which the emptied `PATH` below cannot reach.
    let memo = cfgd_core::test_helpers::CommandPathMemoTtlGuard::always_expired();
    let path_excl = cfgd_core::test_helpers::path_env_mutation_guard();
    let path = cfgd_core::test_helpers::EnvVarGuard::set("PATH", "");
    let brew = cfgd_core::test_helpers::EnvVarGuard::set(
        crate::seams::BREW_BIN_ENV,
        "/nonexistent/cfgd-no-brew-on-this-host",
    );
    let seams = [
        crate::seams::APT_GET_BIN_ENV,
        crate::seams::DNF_BIN_ENV,
        crate::seams::PKG_BIN_ENV,
    ]
    .into_iter()
    .map(cfgd_core::test_helpers::EnvVarGuard::unset)
    .collect();
    SilencedMediators {
        _memo: memo,
        _seams: seams,
        _brew: brew,
        _path: path,
        _path_excl: path_excl,
    }
}

/// A bare FreeBSD host has `pkg` and nothing else the pipx cascade knows, so
/// the plan names it rather than falling to the `pip` arm that host has no
/// python for.
///
/// Every mediator that outranks `pkg` is silenced, so only the run's own
/// delivery answers and the method is asserted on any host.
///
/// `pkg` is a POSIX arm whose port tree Windows has no shell for, so the arm is
/// withheld there and the complementary fact is what runs: the plan, if the
/// cascade names one at all, is not `pkg`. The origin below reads the arm table
/// rather than the host, so it is asserted everywhere.
#[test]
#[serial_test::serial]
fn a_freebsd_host_plans_pipx_via_pkg() {
    let _guards = silence_every_mediator_but_pkg();
    let pipx = super::pipx::PipxManager;
    let planned = pipx.bootstrap_plan_given(&|m| m == "pkg");
    if cfg!(windows) {
        assert!(
            planned.as_ref().is_none_or(|p| p.method != "pkg"),
            "a FreeBSD port is no route on Windows: {planned:?}"
        );
    } else {
        let plan = planned.expect("pkg delivers pipx");
        assert_eq!(
            plan.method, "pkg",
            "a run delivering pkg alone provisions pipx through it"
        );
    }
    assert_eq!(
        pipx.mediated_packages("pkg").as_deref(),
        Some(["devel/py-pipx".to_string()].as_slice()),
        "the pkg arm installs the port origin"
    );
}

/// The same for npm, whose `pkg` arm is otherwise asserted by its origin
/// alone: a run delivering `pkg` reaches npm's port rather than the `nvm`
/// installer, which needs a network and a shell FreeBSD's base system lacks.
///
/// The same host split as its pipx sibling: the `pkg` arm is POSIX, so Windows
/// is offered it by no delivery, and npm has no arm of its own to decline
/// toward there. The origin is read off the arm table on every host.
#[test]
#[serial_test::serial]
fn a_freebsd_host_plans_npm_via_pkg() {
    let _guards = silence_every_mediator_but_pkg();
    let npm = super::npm::NpmManager;
    let planned = npm.bootstrap_plan_given(&|m| m == "pkg");
    if cfg!(windows) {
        assert!(
            planned.is_none(),
            "no Windows mediator is here and a FreeBSD port is no route: {planned:?}"
        );
    } else {
        let plan = planned.expect("pkg delivers npm");
        assert_eq!(
            plan.method, "pkg",
            "a run delivering pkg alone provisions npm through it"
        );
    }
    assert_eq!(
        npm.mediated_packages("pkg").as_deref(),
        Some(["www/npm".to_string()].as_slice()),
        "the pkg arm installs the port origin"
    );
}

/// The wiring half of [`npm_nvm_fallback_requires_bash`]: with no mediator on
/// the host and none delivered by the run, the cascade declines all the way to
/// npm's own arm and the plan carries what that arm needs.
///
/// On Windows that arm does not exist, so the same cascade ends in no plan:
/// nvm's installer is a shell script, and a plan's method is binding at
/// execution, so naming it would schedule a provision the apply could only
/// fail.
#[test]
#[serial_test::serial]
fn a_host_with_no_mediator_at_all_plans_npm_only_where_its_own_arm_runs() {
    let _guards = silence_every_mediator_but_pkg();
    let planned = super::npm::NpmManager.bootstrap_plan_given(&|_| false);
    if cfg!(windows) {
        assert!(
            planned.is_none(),
            "nvm cannot run on Windows, so npm names no arm there: {planned:?}"
        );
        return;
    }
    let plan = planned.expect("every host with a shell has npm's own arm");
    assert_eq!(
        plan.method, "nvm",
        "a host no mediator reaches falls to npm's own installer"
    );
    for tool in ["curl", "bash"] {
        assert!(
            plan.requires.iter().any(|t| t == tool),
            "the arm the cascade planned carries what the installer needs, {tool} included: {:?}",
            plan.requires
        );
    }
}

/// The nvm installer is fetched with curl and RUN by bash. FreeBSD's base
/// system carries neither, so a plan naming only curl would be approved and
/// then die inside the install.
///
/// Read off the arm's own producer rather than off `bootstrap_plan_given`: the
/// cascade prefers brew and every system mediator over this arm, so a host
/// carrying any of them never returns it.
///
/// The arm is compiled off Windows only, where nvm's installer cannot run, so
/// there is nothing for this to assert there; the absence of the plan itself is
/// pinned by `all_package_managers_bootstrap_consistency`.
#[cfg(not(windows))]
#[test]
fn npm_nvm_fallback_requires_bash() {
    let plan = super::npm::nvm_bootstrap_plan();
    assert_eq!(plan.method, "nvm", "the fallback arm is nvm");
    for tool in ["curl", "bash"] {
        assert!(
            plan.requires.iter().any(|t| t == tool),
            "the nvm arm fetches with curl and runs under bash, so it declares {tool}: {:?}",
            plan.requires
        );
    }
}

/// One list answers "where is pip" for both halves of the two-step route.
///
/// The half that RUNS pip and the half that asks which interpreter it belongs
/// to resolve it separately. A fallback only one of them reads makes the plan
/// promise a scripts directory the run then never records, which is what a
/// Windows interpreter off `$PATH` produced.
#[test]
fn both_pip_resolutions_read_the_one_fallback_list() {
    // This crate's own manifest dir: the sources under test are compiled from
    // it, so the walk cannot read one tree while the binary was built from
    // another.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/packages");
    for (file, head) in [
        ("pipx.rs", "fn find_pip("),
        ("shared/mod.rs", "fn pip_python_version("),
    ] {
        let src = cfgd_core::test_helpers::production_slice_of(&root.join(file));
        let at = src
            .find(head)
            .unwrap_or_else(|| panic!("{file} no longer declares `{head}`"));
        let body = &src[at..];
        let end = body
            .find("\n}\n")
            .unwrap_or_else(|| panic!("{file}: `{head}` has no closing brace"));
        assert!(
            body[..end].contains("pip_fallbacks()"),
            "{file}: `{head}` resolves pip through a fallback list of its own:\n{}",
            &body[..end]
        );
    }
}

/// A package a source-declared Brewfile names is recorded under that source.
///
/// The manifest fold runs after both merges, so the merge's own claim never saw
/// the packages a `<manager>.file` contributes and every one of them recorded
/// `local`: `cfgd source remove acme` then found none of them, and the formulae
/// a subscription put on the machine stayed there with nothing able to name
/// them. The claim now travels with the fold, keyed by the manager the file
/// feeds, and `reconciler::apply::PackageLayers` reads it like any other.
#[test]
fn an_apply_records_a_brewfile_package_under_the_layer_that_declared_the_brewfile() {
    use cfgd_core::config::{ProfileLayer, ProfileSpec, merge_layers};
    use cfgd_core::providers::{PackageAction, ProviderRegistry};
    use cfgd_core::reconciler::{ReconcileContext, Reconciler};

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("Brewfile"), "brew \"jq\"\n").unwrap();

    let mut resolved = cfgd_core::test_helpers::make_empty_resolved();
    resolved.layers.push(ProfileLayer {
        source: "acme".to_string(),
        profile_name: "acme/required".to_string(),
        priority: 2000,
        policy: cfgd_core::config::LayerPolicy::Required,
        spec: ProfileSpec {
            packages: Some(PackagesSpec {
                brew: Some(cfgd_core::config::BrewSpec {
                    file: Some("Brewfile".to_string()),
                    formulae: vec!["ripgrep".to_string()],
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        },
    });
    resolved.merged = merge_layers(&resolved.layers);

    resolve_manifest_packages_cached(
        &mut resolved.merged.packages,
        &mut resolved.merged.layer_sources,
        dir.path(),
        &ManifestCache::default(),
    )
    .unwrap();
    let formulae = resolved
        .merged
        .packages
        .brew
        .as_ref()
        .expect("the brew spec survives the merge")
        .formulae
        .clone();
    assert!(
        formulae.contains(&"jq".to_string()),
        "the Brewfile's formula is folded in: {formulae:?}"
    );

    let mut registry = ProviderRegistry::new();
    registry.add_package_manager(Box::new(cfgd_core::test_helpers::MockPackageManager::new(
        "brew",
    )));
    let state = cfgd_core::test_helpers::test_state();
    let reconciler = Reconciler::new(&registry, &state);
    let plan = reconciler
        .plan(
            &resolved,
            Vec::new(),
            vec![PackageAction::Install {
                manager: "brew".to_string(),
                packages: formulae,
                // The action batches both formulae, so its own origin can name
                // neither: the per-package answer is the claim's job.
                origin: LOCAL_LAYER.to_string(),
            }],
            Vec::new(),
            ReconcileContext::Apply,
        )
        .unwrap();
    reconciler
        .apply(
            &plan,
            &resolved,
            dir.path(),
            &cfgd_core::test_helpers::test_printer(),
            None,
            &[],
            ReconcileContext::Apply,
            false,
            None,
            &cfgd_core::AbortFlag::new(),
        )
        .unwrap();

    let delivered: Vec<(String, String)> = state
        .managed_resources_by_source("acme")
        .unwrap()
        .into_iter()
        .map(|r| (r.resource_type, r.resource_id))
        .collect();
    for package in ["brew/jq", "brew/ripgrep"] {
        assert!(
            delivered.contains(&("package".to_string(), package.to_string())),
            "{package} is recorded under the source that declared it: {delivered:?}"
        );
    }
    let local: Vec<(String, String)> = state
        .managed_resources_by_source(LOCAL_LAYER)
        .unwrap()
        .into_iter()
        .map(|r| (r.resource_type, r.resource_id))
        .collect();
    assert!(
        !local.iter().any(|(rtype, _)| rtype == "package"),
        "no package the source declared is also claimed by the operator: {local:?}"
    );
}

/// A manager whose holdings move with what is asked of it, shared so a test can
/// read the machine after the registry took the manager.
#[derive(Clone)]
struct LiveManager {
    held: std::sync::Arc<Mutex<std::collections::BTreeMap<String, String>>>,
    unlistable: std::sync::Arc<Mutex<bool>>,
}

impl LiveManager {
    fn holding(packages: &[(&str, &str)]) -> Self {
        Self {
            held: std::sync::Arc::new(Mutex::new(
                packages
                    .iter()
                    .map(|(name, version)| (name.to_string(), version.to_string()))
                    .collect(),
            )),
            unlistable: std::sync::Arc::new(Mutex::new(false)),
        }
    }

    fn names(&self) -> Vec<String> {
        self.held.lock().unwrap().keys().cloned().collect()
    }
}

impl PackageManager for LiveManager {
    fn name(&self) -> &str {
        "cargo"
    }
    fn upgrade_verb(&self) -> Option<&'static str> {
        Some("install")
    }
    fn is_available(&self) -> bool {
        true
    }
    fn bootstrap_plan_given(
        &self,
        _delivered: &dyn Fn(&str) -> bool,
    ) -> Option<cfgd_core::providers::BootstrapPlan> {
        None
    }
    fn bootstrap(&self, _cx: &PackageContext<'_>) -> Result<()> {
        Ok(())
    }
    fn installed_packages(&self, _cx: &PackageContext<'_>) -> Result<HashSet<String>> {
        if *self.unlistable.lock().unwrap() {
            return Err(PackageError::ListFailed {
                manager: "cargo".to_string(),
                message: "database is locked".to_string(),
            }
            .into());
        }
        Ok(self.held.lock().unwrap().keys().cloned().collect())
    }
    fn installed_packages_with_versions(
        &self,
        cx: &PackageContext<'_>,
    ) -> Result<Vec<cfgd_core::providers::PackageInfo>> {
        self.installed_packages(cx)?;
        Ok(self
            .held
            .lock()
            .unwrap()
            .iter()
            .map(|(name, version)| cfgd_core::providers::PackageInfo {
                name: name.clone(),
                version: version.clone(),
            })
            .collect())
    }
    fn install(&self, packages: &[String], _cx: &PackageContext<'_>) -> Result<()> {
        let mut held = self.held.lock().unwrap();
        for package in packages {
            held.insert(self.package_identity(package), "2.0.0".to_string());
        }
        Ok(())
    }
    fn uninstall(&self, packages: &[String], _cx: &PackageContext<'_>) -> Result<()> {
        let mut held = self.held.lock().unwrap();
        for package in packages {
            assert!(held.remove(package).is_some(), "{package} was not held");
        }
        Ok(())
    }
    fn available_version(&self, _package: &str) -> Result<Option<String>> {
        Ok(None)
    }
    fn package_identity(&self, entry: &str) -> String {
        super::go::go_binary_name(entry)
    }
}

fn module_wanting(name: &str, packages: &[&str]) -> ResolvedModule {
    let mut module = cfgd_core::test_helpers::make_resolved_module(name);
    module.packages = packages
        .iter()
        .map(|package| cfgd_core::modules::ResolvedPackage {
            canonical_name: package.to_string(),
            resolved_name: package.to_string(),
            manager: "cargo".to_string(),
            manager_declared: false,
            version: None,
            script: None,
            creates: None,
            only_if: None,
            unless: None,
            min_version: None,
        })
        .collect();
    module
}

/// One full `cfgd apply` of `modules` over a profile declaring `profile`: the
/// planner reads the tracked rows, the reconciler applies the plan. Returns the
/// uninstalls the PLAN named, before anything ran.
fn converge(
    state: &cfgd_core::state::StateStore,
    manager: &LiveManager,
    profile: &[&str],
    modules: &[ResolvedModule],
) -> Vec<String> {
    use cfgd_core::reconciler::{Action, ReconcileContext, Reconciler};
    let printer = cfgd_core::test_helpers::test_printer();
    let mut resolved = cfgd_core::test_helpers::make_empty_resolved();
    resolved.merged.packages.cargo = Some(cfgd_core::config::CargoSpec {
        file: None,
        packages: profile.iter().map(|p| p.to_string()).collect(),
    });
    let tracked: HashSet<String> = state
        .managed_package_ids()
        .unwrap()
        .iter()
        .map(|(mgr, pkg)| cfgd_core::state::package_resource_id(mgr, pkg))
        .collect();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, state);
    let actions = plan_packages(&resolved.merged, &[], &[manager], &tracked, &cx).unwrap();
    let mut registry = cfgd_core::providers::ProviderRegistry::new();
    registry.add_package_manager(Box::new(manager.clone()));
    let reconciler = Reconciler::new(&registry, state);
    let plan = reconciler
        .plan(
            &resolved,
            Vec::new(),
            actions,
            modules.to_vec(),
            ReconcileContext::Apply,
        )
        .unwrap();
    let removals = plan
        .phases
        .iter()
        .flat_map(|phase| phase.actions())
        .filter_map(|action| match action {
            Action::Package(PackageAction::Uninstall { packages, .. }) => Some(packages.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    let result = reconciler
        .apply(
            &plan,
            &resolved,
            std::path::Path::new("."),
            &printer,
            None,
            modules,
            ReconcileContext::Apply,
            false,
            None,
            &cfgd_core::AbortFlag::new(),
        )
        .unwrap();
    assert_eq!(result.status, cfgd_core::state::ApplyStatus::Success);
    removals
}

/// The plan names the removal, and the apply of that plan performs it. The
/// package is declared by module path and listed by binary name, so the row has
/// to hold the listed one.
#[test]
fn dropping_the_last_module_that_wants_a_package_uninstalls_it() {
    let state = cfgd_core::test_helpers::test_state();
    let manager = LiveManager::holding(&[("mine", "1.0.0")]);
    let tools = module_wanting("tools", &["example.com/cmd/jq"]);
    assert!(converge(&state, &manager, &[], std::slice::from_ref(&tools)).is_empty());
    assert_eq!(manager.names(), ["jq", "mine"]);
    assert!(converge(&state, &manager, &[], &[tools]).is_empty());

    assert_eq!(converge(&state, &manager, &[], &[]), ["jq"]);
    assert_eq!(manager.names(), ["mine"]);
    assert!(state.managed_package_ids().unwrap().is_empty());
}

#[test]
fn a_package_two_modules_want_stays_until_the_second_is_dropped() {
    let state = cfgd_core::test_helpers::test_state();
    let manager = LiveManager::holding(&[]);
    let (a, b) = (module_wanting("a", &["jq"]), module_wanting("b", &["jq"]));
    converge(&state, &manager, &[], &[a, b.clone()]);

    assert!(converge(&state, &manager, &[], &[b]).is_empty());
    assert_eq!(manager.names(), ["jq"]);
    assert_eq!(converge(&state, &manager, &[], &[]), ["jq"]);
    assert!(manager.names().is_empty());
}

/// Present before cfgd met them: one a module merely declares, and one whose
/// floor made the module's install raise it. Neither is cfgd's to remove.
#[test]
fn a_module_never_takes_over_a_package_that_was_already_installed() {
    let state = cfgd_core::test_helpers::test_state();
    let manager = LiveManager::holding(&[("jq", "1.0.0"), ("bat", "1.0.0")]);
    let mut tools = module_wanting("tools", &["jq", "bat", "fd"]);
    tools.packages[1].min_version = Some("2.0.0".to_string());
    converge(&state, &manager, &[], &[tools]);
    assert_eq!(manager.held.lock().unwrap()["bat"], "2.0.0", "raised");

    assert_eq!(converge(&state, &manager, &[], &[]), ["fd"]);
    assert_eq!(manager.names(), ["bat", "jq"]);
}

/// With no listing to read, cfgd cannot tell a package it added from one the
/// user had, so the install goes ahead and claims nothing.
#[test]
fn an_install_under_a_manager_that_cannot_be_listed_claims_nothing() {
    let state = cfgd_core::test_helpers::test_state();
    let manager = LiveManager::holding(&[("jq", "1.0.0")]);
    *manager.unlistable.lock().unwrap() = true;
    converge(&state, &manager, &[], &[module_wanting("a", &["jq", "fd"])]);
    *manager.unlistable.lock().unwrap() = false;
    assert_eq!(manager.names(), ["fd", "jq"]);

    assert!(converge(&state, &manager, &[], &[]).is_empty());
    assert_eq!(manager.names(), ["fd", "jq"]);
}

#[test]
fn a_package_that_moves_between_a_module_and_its_next_owner_is_kept() {
    for (profile, modules) in [
        (&["jq"][..], Vec::new()),
        (&[][..], vec![module_wanting("b", &["jq"])]),
    ] {
        let state = cfgd_core::test_helpers::test_state();
        let manager = LiveManager::holding(&[]);
        converge(&state, &manager, &[], &[module_wanting("a", &["jq"])]);

        assert!(converge(&state, &manager, profile, &modules).is_empty());
        assert_eq!(manager.names(), ["jq"]);
        assert_eq!(converge(&state, &manager, &[], &[]), ["jq"]);
        assert!(manager.names().is_empty());
    }
}

/// A module's entry can come to resolve to no manager at all: its floor is one
/// only the tool itself answers for. The module still wants the package, under
/// whichever name the manager that installed it lists it by.
#[test]
fn a_package_whose_floor_its_own_manager_answers_is_still_wanted() {
    let state = cfgd_core::test_helpers::test_state();
    let manager = LiveManager::holding(&[]);
    converge(
        &state,
        &manager,
        &[],
        &[module_wanting("web", &["npm", "nodejs"])],
    );
    let mut web = module_wanting("web", &[]);
    web.held_managers = vec![cfgd_core::modules::HeldManager {
        package: "npm".to_string(),
        aliases: vec!["nodejs".to_string()],
        module: "web".to_string(),
        floor: "10".to_string(),
        judgment: cfgd_core::modules::FloorJudgment::Met {
            version: "11".to_string(),
        },
    }];

    let printer = cfgd_core::test_helpers::test_printer();
    let cx = cfgd_core::test_helpers::test_package_context(&printer, &state);
    let tracked = cfgd_set(&["cargo/npm", "cargo/nodejs"]);
    let checked = plan_packages(
        &MergedProfile::default(),
        std::slice::from_ref(&web),
        &[&manager],
        &tracked,
        &cx,
    )
    .unwrap();
    assert!(checked.is_empty(), "the drift check agrees: {checked:?}");
    assert!(converge(&state, &manager, &[], &[web]).is_empty());
    assert_eq!(manager.names(), ["nodejs", "npm"]);
}
