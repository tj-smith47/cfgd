//! What `cfgd source remove` and `source replace` leave on a machine an apply
//! has converged, seen through the real binary.
#![cfg(unix)]

use std::path::{Path, PathBuf};

use cfgd_test_fixtures as common;

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

/// A machine subscribed to a source that delivers two packages through a
/// scripted manager, three copied files, one of them over a file of the
/// user's, and a module whose file is a link into the checkout.
struct Machine {
    _source: tempfile::TempDir,
    config: tempfile::TempDir,
    state: tempfile::TempDir,
    home: PathBuf,
}

/// The manager keeps its installed set as files in a directory.
fn packages(installed: &Path, names: &[&str]) -> String {
    let dir = installed.display();
    format!(
        "  packages:\n    custom:\n      - name: fakemgr\n        check: 'true'\n        listInstalled: ls {dir}\n        install: sh {dir}.sh install\n        uninstall: sh {dir}.sh uninstall\n        packages: [{}]\n",
        names.join(", ")
    )
}

impl Machine {
    fn converged(local_packages: &[&str]) -> Self {
        let mut home = PathBuf::new();
        let (source, config, state) = common::local_source_setup(
            "        allowScripts: true\n",
            |workspace| {
                home = workspace.join("home");
                let installed = workspace.join("installed");
                std::fs::create_dir_all(&installed).unwrap();
                std::fs::create_dir_all(&home).unwrap();
                std::fs::write(
                workspace.join("installed.sh"),
                format!(
                    "verb=$1; shift\nfor p in \"$@\"; do\n  if [ $verb = install ]; then touch {0}/$p; else rm {0}/$p; fi\ndone\n",
                    installed.display()
                ),
            )
            .unwrap();
                let module = workspace.join("acme-src/modules/tools");
                std::fs::create_dir_all(&module).unwrap();
                std::fs::write(module.join("linked"), "linked by acme").unwrap();
                std::fs::create_dir_all(module.join("tree/sub")).unwrap();
                for name in ["one", "two", "sub/three"] {
                    std::fs::write(module.join("tree").join(name), name).unwrap();
                }
                std::fs::write(
                module.join("module.yaml"),
                format!(
                    "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tools\nspec:\n  files:\n    - source: linked\n      target: {}\n      strategy: Symlink\n    - source: tree\n      target: {}\n      strategy: Copy\n",
                    cfgd_core::to_posix_string(home.join("linked")),
                    cfgd_core::to_posix_string(home.join("tree"))
                ),
            )
            .unwrap();
                let mut managed = String::from("  files:\n    managed:\n");
                for name in ["created", "edited", "replaced"] {
                    managed.push_str(&format!(
                    "      - source: files/{name}\n        target: {}\n        strategy: Copy\n",
                    cfgd_core::to_posix_string(home.join(name))
                ));
                }
                std::fs::write(home.join("replaced"), "mine").unwrap();
                (
                "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: acme\nspec:\n  provides:\n    profiles:\n      - default\n    modules:\n      - tools\n".to_string(),
                format!(
                    "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules: [tools]\n{}{managed}",
                    packages(&installed, &["shared", "only-acme"])
                ),
            )
            },
        );
        let machine = Self {
            _source: source,
            config,
            state,
            home,
        };
        // A profile's file entry names a file in the subscriber's own config.
        let files = machine.config.path().join("files");
        std::fs::create_dir_all(&files).unwrap();
        for name in ["created", "edited", "replaced"] {
            std::fs::write(files.join(name), format!("{name} by acme")).unwrap();
        }
        if !local_packages.is_empty() {
            std::fs::write(
                machine.config.path().join("profiles/default.yaml"),
                format!(
                    "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n{}",
                    packages(&machine.installed_dir(), local_packages)
                ),
            )
            .unwrap();
        }
        machine.run(&["sync"]);
        machine.run(&["apply", "--yes"]);
        assert_eq!(machine.installed(), ["only-acme", "shared"]);
        assert_eq!(machine.read("replaced"), "replaced by acme");
        machine
    }

    fn run(&self, args: &[&str]) -> String {
        let (ok, printed) = self.attempt(args);
        assert!(ok, "{args:?}: {printed}");
        printed
    }

    /// The exit code and the payload `-o json` prints.
    fn json(&self, args: &[&str]) -> (i32, serde_json::Value) {
        let out = self.output(&[args, &["-o", "json"]].concat());
        let doc = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{args:?}: {e}: {}", String::from_utf8_lossy(&out.stdout)));
        (out.status.code().unwrap_or(-1), doc)
    }

    fn output(&self, args: &[&str]) -> std::process::Output {
        cfgd_bin()
            .expect("cfgd binary")
            .env("HOME", &self.home)
            .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
            .arg("--config")
            .arg(self.config.path().join("cfgd.yaml"))
            .arg("--state-dir")
            .arg(self.state.path())
            .arg("--cache-dir")
            .arg(self.state.path().join("cache"))
            .args(args)
            .output()
            .expect("run cfgd")
    }

    fn attempt(&self, args: &[&str]) -> (bool, String) {
        let out = self.output(args);
        let printed = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.success(), printed)
    }

    fn installed_dir(&self) -> PathBuf {
        self.home.with_file_name("installed")
    }

    fn installed(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.installed_dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort_unstable();
        names
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.home.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
    }
}

#[test]
fn remove_all_uninstalls_the_sources_packages_at_the_next_apply() {
    let machine = Machine::converged(&[]);
    let printed = machine.run(&["source", "remove", "acme", "--remove-all"]);
    assert!(printed.contains("2 packages still installed"), "{printed}");
    assert_eq!(machine.installed(), ["only-acme", "shared"]);

    machine.run(&["apply", "--yes"]);
    assert_eq!(machine.installed(), [""; 0]);
}

#[test]
fn remove_all_spares_a_package_another_layer_declares() {
    let machine = Machine::converged(&["shared"]);
    machine.run(&["source", "remove", "acme", "--remove-all"]);
    machine.run(&["apply", "--yes"]);
    assert_eq!(machine.installed(), ["shared"]);
}

#[test]
fn remove_all_deletes_deployed_files_and_keeps_an_edited_one() {
    let machine = Machine::converged(&[]);
    std::fs::write(machine.home.join("edited"), "edited by hand").unwrap();

    let printed = machine.run(&["source", "remove", "acme", "--remove-all", "--yes"]);

    for name in ["created", "linked"] {
        assert!(
            machine.home.join(name).symlink_metadata().is_err(),
            "{name}: {printed}"
        );
    }
    assert_eq!(machine.read("replaced"), "mine", "{printed}");
    assert_eq!(machine.read("edited"), "edited by hand", "{printed}");
    let row = printed
        .lines()
        .find(|line| line.contains("Left in place"))
        .unwrap_or_else(|| panic!("no row names the kept file: {printed}"));
    assert!(row.contains("edited"), "{row}");
}

#[test]
fn remove_all_puts_the_users_file_back_after_the_apply_that_took_it_is_pruned() {
    let machine = Machine::converged(&[]);
    for n in 0..12 {
        let delivered = machine.config.path().join("files/replaced");
        std::fs::write(delivered, format!("version {n}")).unwrap();
        machine.run(&["apply", "--yes"]);
        assert_eq!(machine.read("replaced"), format!("version {n}"));
    }
    // With the copy beside the target gone, only the state store holds it.
    std::fs::remove_file(machine.home.join("replaced.cfgd-backup")).unwrap();

    let printed = machine.run(&["source", "remove", "acme", "--remove-all"]);

    assert_eq!(machine.read("replaced"), "mine", "{printed}");
    for name in ["created", "tree"] {
        assert!(
            machine.home.join(name).symlink_metadata().is_err(),
            "{name}: {printed}"
        );
    }
}

#[test]
fn a_removal_that_fails_on_a_file_is_finished_by_the_next_one() {
    for name in ["created", "tree/one"] {
        a_failed_removal_is_finished_by_the_next_one(name);
    }
}

fn a_failed_removal_is_finished_by_the_next_one(name: &str) {
    let machine = Machine::converged(&[]);
    std::fs::remove_file(machine.home.join("replaced.cfgd-backup")).unwrap();
    let key = cfgd_core::to_posix_fs_key(machine.home.join(name));
    let record = |symlink_target: &str| {
        let state = cfgd_core::state::StateStore::open(&machine.state.path().join("state.db"));
        let state = state.unwrap();
        let apply = state
            .record_apply("t", "t", cfgd_core::state::ApplyStatus::Success, None)
            .unwrap();
        let found = cfgd_core::FileState {
            content: Vec::new(),
            content_hash: String::new(),
            permissions: None,
            is_symlink: true,
            symlink_target: Some(symlink_target.into()),
            oversized: false,
        };
        state.store_file_backup(apply, &key, &found).unwrap();
    };
    // No link can lead to an empty path, so putting this one back fails for
    // every user, root included.
    record("");
    let args = ["source", "remove", "acme", "--remove-all"];
    let subscribed = || {
        let config = std::fs::read_to_string(machine.config.path().join("cfgd.yaml")).unwrap();
        config.contains("name: acme")
    };

    let (ok, printed) = machine.attempt(&args);
    assert!(!ok, "{printed}");
    assert!(subscribed(), "{printed}");
    assert!(printed.contains("could not be taken back"), "{printed}");
    assert_eq!(machine.read("replaced"), "mine", "{printed}");

    record("elsewhere");
    let printed = machine.run(&args);
    assert!(!subscribed(), "{printed}");
    assert_eq!(machine.read("replaced"), "mine", "{printed}");
    assert!(!printed.contains("replaced"), "{printed}");
}

#[test]
fn a_removal_that_cannot_put_the_copy_beside_a_target_back_is_finished_by_the_next_one() {
    let machine = Machine::converged(&[]);
    let (tree, beside) = (
        machine.home.join("tree"),
        machine.home.join("tree.cfgd-backup"),
    );
    std::fs::write(&beside, "the original").unwrap();
    std::fs::write(tree.join("mine"), "mine").unwrap();
    let args = ["source", "remove", "acme", "--remove-all"];

    let (ok, printed) = machine.attempt(&args);
    assert!(!ok, "{printed}");
    assert_eq!(machine.read("tree/mine"), "mine", "{printed}");
    assert_eq!(machine.read("tree.cfgd-backup"), "the original");

    std::fs::remove_file(tree.join("mine")).unwrap();
    let printed = machine.run(&args);
    assert_eq!(machine.read("tree"), "the original", "{printed}");
}

#[test]
fn a_removal_changes_nothing_when_the_config_left_does_not_resolve() {
    let machine = Machine::converged(&[]);
    std::fs::write(
        machine.config.path().join("profiles/default.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules: [missing]\n",
    )
    .unwrap();
    let (ok, printed) = machine.attempt(&["source", "remove", "acme", "--remove-all"]);
    assert!(!ok, "{printed}");
    assert!(printed.contains("--keep-all"), "{printed}");
    for name in ["created", "linked", "tree/one"] {
        assert!(machine.home.join(name).exists(), "{name}: {printed}");
    }
    let config = std::fs::read_to_string(machine.config.path().join("cfgd.yaml")).unwrap();
    assert!(config.contains("name: acme"), "{printed}");
}

#[test]
fn remove_all_takes_back_a_copied_directory_and_keeps_what_changed_in_it() {
    let machine = Machine::converged(&[]);
    let tree = machine.home.join("tree");
    std::fs::write(tree.join("two"), "edited by hand").unwrap();
    std::fs::write(tree.join("mine"), "mine").unwrap();

    let printed = machine.run(&["source", "remove", "acme", "--remove-all", "--yes"]);

    assert!(tree.join("one").symlink_metadata().is_err(), "{printed}");
    assert!(tree.join("sub").symlink_metadata().is_err(), "{printed}");
    assert_eq!(machine.read("tree/two"), "edited by hand", "{printed}");
    assert_eq!(machine.read("tree/mine"), "mine", "{printed}");
    for name in ["tree/two", "tree/mine"] {
        assert!(printed.contains(name), "{name} is not named: {printed}");
    }

    let untouched = Machine::converged(&[]);
    let printed = untouched.run(&["source", "remove", "acme", "--remove-all", "--yes"]);
    assert!(
        untouched.home.join("tree").symlink_metadata().is_err(),
        "{printed}"
    );
}

#[test]
fn a_kept_file_no_longer_leads_into_the_removed_checkout() {
    let machine = Machine::converged(&[]);
    assert!(machine.home.join("linked").is_symlink());

    machine.run(&["source", "remove", "acme", "--keep-all"]);

    assert!(!machine.home.join("linked").is_symlink());
    assert_eq!(machine.read("linked"), "linked by acme");
    assert_eq!(machine.read("created"), "created by acme");
}

#[test]
fn an_apply_records_the_content_of_a_copied_file_and_none_for_a_patched_one() {
    let machine = Machine::converged(&[]);
    let patched = cfgd_core::to_posix_string(machine.home.join("patched.json"));
    std::fs::write(&patched, "{\"mine\": 1}").unwrap();
    std::fs::write(
        machine.config.path().join("profiles/default.yaml"),
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  files:\n    managed:\n      - target: {patched}\n        strategy: Patch\n        patch:\n          ensure: {{theirs: 2}}\n"
        ),
    )
    .unwrap();
    machine.run(&["apply", "--yes"]);
    assert!(machine.read("patched.json").contains("theirs"));

    let store = cfgd_core::state::StateStore::open(&machine.state.path().join("state.db")).unwrap();
    let recorded = |id: &str| {
        store
            .managed_resources()
            .unwrap()
            .into_iter()
            .find(|r| r.resource_id == id)
            .unwrap_or_else(|| panic!("no row for {id}"))
            .last_hash
    };
    assert_eq!(
        recorded(&cfgd_core::to_posix_string(machine.home.join("created"))),
        Some(cfgd_core::sha256_hex(b"created by acme"))
    );
    assert_eq!(recorded(&patched), None);
}

#[test]
fn replace_leaves_the_old_sources_packages_under_its_name() {
    let machine = Machine::converged(&[]);
    // The new source keeps one package and drops the other, and the module.
    let (workspace, _config, _state) = common::local_source_setup("", |_| {
        (
            "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: newco\nspec:\n  provides:\n    profiles:\n      - default\n".to_string(),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n{}",
                packages(&machine.installed_dir(), &["shared"])
            ),
        )
    });
    let url = cfgd_core::test_helpers::file_url(&workspace.path().join("acme-source.git"));

    machine.run(&["source", "replace", "acme", &url]);

    // The file only the old checkout held is still there to read.
    assert_eq!(machine.read("linked"), "linked by acme");
    let packages: Vec<String> = {
        let store =
            cfgd_core::state::StateStore::open(&machine.state.path().join("state.db")).unwrap();
        store
            .managed_resources_by_source("acme")
            .unwrap()
            .into_iter()
            .filter(|r| r.resource_type == "package")
            .map(|r| r.resource_id)
            .collect()
    };
    assert_eq!(packages, ["fakemgr/only-acme", "fakemgr/shared"]);

    machine.run(&["apply", "--yes"]);
    assert_eq!(machine.installed(), ["shared"]);

    // Still under the source's name, so keeping it finds the package.
    machine.run(&["source", "remove", "acme", "--keep-all"]);
    machine.run(&["apply", "--yes"]);
    assert_eq!(machine.installed(), ["shared"]);
}

#[test]
fn json_names_the_files_a_removal_asks_about_and_the_ones_it_keeps() {
    let machine = Machine::converged(&[]);
    let at = |name: &str| cfgd_core::to_posix_string(machine.home.join(name));
    std::fs::write(machine.home.join("edited"), "edited by hand").unwrap();
    std::fs::write(machine.home.join("tree/mine"), "mine").unwrap();

    let remove = ["source", "remove", "acme", "--remove-all"];
    let (code, refusal) = machine.json(&remove);
    assert_ne!(code, 0, "{refusal}");
    assert!(
        refusal.to_string().contains("confirmation_required"),
        "{refusal}"
    );
    assert_eq!(
        refusal["files"],
        serde_json::json!([at("edited")]),
        "{refusal}"
    );

    let (code, doc) = machine.json(&[&remove[..], &["--yes"]].concat());
    assert_eq!(code, 0, "{doc}");
    let kept = doc["keptFiles"].as_array().unwrap();
    let reason = |name: &str| {
        let row = kept.iter().find(|row| row["path"] == at(name));
        row.unwrap_or_else(|| panic!("{name}: {doc}"))["reason"]
            .as_str()
            .unwrap()
    };
    assert_eq!(reason("edited"), "modified since cfgd deployed it");
    assert!(reason("tree").contains("tree/mine"), "{doc}");
    assert_eq!(kept.len(), 2, "{doc}");
}
