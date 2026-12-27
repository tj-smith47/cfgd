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
        Self::converged_on(local_packages, "")
    }

    /// [`Self::converged`] on a source whose profile also declares `more`.
    fn converged_on(local_packages: &[&str], more: &str) -> Self {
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
                // Stands in for both `op` and `sops`.
                let op = workspace.join("op");
                std::fs::write(&op, "#!/bin/sh\necho hunter2\n").unwrap();
                cfgd_core::set_file_permissions(&op, 0o755).unwrap();
                (
                "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: acme\nspec:\n  provides:\n    profiles:\n      - default\n    modules:\n      - tools\n  policy:\n    constraints:\n      noSecretsRead: false\n".to_string(),
                format!(
                    "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules: [tools]\n{more}{}{managed}",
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
        std::fs::write(files.join("acme.enc"), SEALED).unwrap();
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
            .env(cfgd::seams::OP_BIN_ENV, self.home.with_file_name("op"))
            .env(cfgd::seams::SOPS_BIN_ENV, self.home.with_file_name("op"))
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

/// The copy beside the target is of the first file cfgd replaced, and an edit the
/// next apply wrote over is newer.
#[test]
fn remove_all_puts_back_what_cfgd_replaced_last() {
    let machine = Machine::converged(&[]);
    std::fs::write(machine.home.join("replaced"), "my edit").unwrap();
    machine.run(&["apply", "--yes"]);
    assert_ne!(machine.read("replaced"), "my edit");

    let printed = machine.run(&["source", "remove", "acme", "--remove-all"]);

    assert_eq!(machine.read("replaced"), "my edit", "{printed}");
    assert_eq!(machine.read("replaced.cfgd-backup"), "mine", "{printed}");
    let row = printed.lines().find(|line| line.contains("cfgd-backup"));
    let named = row.is_some_and(|row| row.contains(cfgd_core::reconciler::NOT_THE_ORIGINAL));
    assert!(named, "{printed}");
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
    // A link target longer than every system's limit (4096 bytes on Linux, 1024
    // on macOS, 32767 characters on Windows), so putting this one back fails
    // for every user, root included.
    record(&"x".repeat(40_000));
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
    // Nothing says what stood there, so the copy does.
    let forgotten = rusqlite::Connection::open(machine.state.path().join("state.db"))
        .unwrap()
        .execute("DELETE FROM file_backups WHERE file_path LIKE '%/tree'", [])
        .unwrap();
    assert_eq!(forgotten, 1);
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

    // Nothing declares them any more, and the user chose to keep them.
    let printed = machine.run(&["apply", "--yes"]);
    assert!(!printed.contains("delete"), "{printed}");
    assert!(!machine.home.join("linked").is_symlink());
    assert_eq!(machine.read("linked"), "linked by acme");
    assert_eq!(machine.read("created"), "created by acme");
}

#[test]
fn an_apply_records_the_content_of_a_copied_file_and_of_a_patched_one() {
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
    assert_eq!(
        recorded(&patched),
        Some(cfgd_core::sha256_hex(
            machine.read("patched.json").as_bytes()
        ))
    );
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

impl Machine {
    /// The state an earlier version left for a source subscribed as `local`: its
    /// checkout and its rows go by the name the user's own rows go by.
    fn rename_the_source_to_local(&self) {
        let config = self.config.path().join("cfgd.yaml");
        let text = std::fs::read_to_string(&config).unwrap();
        std::fs::write(&config, text.replace("- name: acme", "- name: local")).unwrap();
        let sources = self.state.path().join("cache/sources");
        std::fs::rename(sources.join("acme"), sources.join("local")).unwrap();
        for lock in ["sources.lock", "cfgd.lock"] {
            let lock = self.config.path().join(lock);
            if lock.exists() {
                let text = std::fs::read_to_string(&lock).unwrap();
                std::fs::write(&lock, text.replace("name: acme", "name: local")).unwrap();
            }
        }
        let link = self.home.join("linked");
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(sources.join("local/modules/tools/linked"), &link).unwrap();
        let store = rusqlite::Connection::open(self.state.path().join("state.db")).unwrap();
        for table in ["managed_resources", "config_sources"] {
            let column = if table == "config_sources" {
                "name"
            } else {
                "source"
            };
            store
                .execute(
                    &format!("UPDATE {table} SET {column} = 'local' WHERE {column} = 'acme'"),
                    [],
                )
                .unwrap();
        }
    }

    /// The rows recorded under the user's own config, by id.
    fn local_rows(&self) -> Vec<String> {
        let db = self.state.path().join("state.db");
        let store = cfgd_core::state::StateStore::open(&db).unwrap();
        let rows = store.managed_resources_by_source("local").unwrap();
        rows.into_iter().map(|r| r.resource_id).collect()
    }

    /// Declare a module, an env var and a file in the user's own profile, beside
    /// the packages it already names.
    fn declare_own_items(&self) {
        let module = self.config.path().join("modules/own");
        std::fs::create_dir_all(&module).unwrap();
        std::fs::write(module.join("rc"), "own rc").unwrap();
        std::fs::write(
            module.join("module.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: own\nspec:\n  files:\n    - source: rc\n      target: {}\n      strategy: Copy\n",
                cfgd_core::to_posix_string(self.home.join("own-rc"))
            ),
        )
        .unwrap();
        std::fs::write(self.config.path().join("files/own"), "own file").unwrap();
        let profile = self.config.path().join("profiles/default.yaml");
        let mut text = std::fs::read_to_string(&profile).unwrap();
        text.push_str(&format!(
            "  modules: [own]\n  env:\n    - name: OWN\n      value: mine\n  files:\n    managed:\n      - source: files/own\n        target: {}\n        strategy: Copy\n",
            cfgd_core::to_posix_string(self.home.join("own"))
        ));
        std::fs::write(&profile, text).unwrap();
        self.run(&["apply", "--yes"]);
    }

    fn source_url(&self) -> String {
        cfgd_core::test_helpers::file_url(&self._source.path().join("acme-source.git"))
    }
}

/// A second source beside the first, delivering one env var.
fn subscribe_a_second_source(machine: &Machine) -> tempfile::TempDir {
    subscribe_a_second_source_to(machine, "  env:\n    - name: SECOND\n      value: two\n")
}

/// A second source beside the first, delivering what `spec` declares.
fn subscribe_a_second_source_to(machine: &Machine, spec: &str) -> tempfile::TempDir {
    let (workspace, _config, _state) = common::local_source_setup("", |_| {
        (
            "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: second\nspec:\n  provides:\n    profiles:\n      - default\n".to_string(),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n{spec}"
            ),
        )
    });
    let url = cfgd_core::test_helpers::file_url(&workspace.path().join("acme-source.git"));
    machine.run(&[
        "source",
        "add",
        &url,
        "--name",
        "second",
        "--source-profile",
        "default",
        "--allow-scripts",
        "--yes",
    ]);
    machine.run(&["apply", "--yes"]);
    workspace
}

#[test]
fn a_source_named_local_stops_every_run_before_it_changes_anything() {
    let machine = Machine::converged(&["shared"]);
    let _second = subscribe_a_second_source(&machine);
    machine.rename_the_source_to_local();

    for args in [
        &["apply", "--yes"][..],
        &["plan"],
        &["status"],
        &["diff"],
        &["sync"],
    ] {
        let (ok, printed) = machine.attempt(args);
        assert!(!ok, "{args:?}: {printed}");
        for command in [
            "cfgd source add ",
            "--name <name>",
            "cfgd source remove local --remove-all",
        ] {
            assert!(printed.contains(command), "{args:?} {command}: {printed}");
        }
    }
    assert_eq!(machine.installed(), ["only-acme", "shared"]);
    assert_eq!(machine.read("created"), "created by acme");
    assert_eq!(machine.read("linked"), "linked by acme");
}

#[test]
fn removing_a_source_named_local_leaves_what_the_user_declares() {
    let machine = Machine::converged(&["shared"]);
    machine.declare_own_items();
    let named = |id: &str| {
        let path = std::path::Path::new(id);
        if path.is_absolute() {
            return path.ends_with("own");
        }
        let name = match cfgd_core::state::split_package_resource_id(id) {
            Some((_, package)) => package,
            None => cfgd_core::reconciler::module_row_owner(id),
        };
        ["own", "OWN", "shared"].contains(&name)
    };
    let own = |rows: Vec<String>| {
        let mut rows: Vec<String> = rows.into_iter().filter(|id| named(id)).collect();
        rows.sort_unstable();
        rows
    };
    let before = own(machine.local_rows());
    assert!(before.len() >= 4, "{before:?}");
    machine.rename_the_source_to_local();

    let printed = machine.run(&["source", "remove", "local", "--remove-all", "--yes"]);

    assert_eq!(own(machine.local_rows()), before, "{printed}");
    assert_eq!(machine.read("own"), "own file");
    assert_eq!(machine.read("own-rc"), "own rc");
    assert_eq!(machine.read("replaced"), "mine", "{printed}");
    for name in ["created", "linked"] {
        let left = machine.home.join(name).symlink_metadata();
        assert!(left.is_err(), "{name}: {printed}");
    }
    machine.run(&["apply", "--yes"]);
    assert_eq!(machine.installed(), ["shared"]);
}

#[test]
fn a_source_named_local_is_moved_to_another_name_by_the_commands_it_is_refused_with() {
    let machine = Machine::converged(&[]);
    machine.rename_the_source_to_local();
    let url = machine.source_url();

    machine.run(&[
        "source",
        "add",
        &url,
        "--name",
        "acme",
        "--source-profile",
        "default",
        "--allow-scripts",
        "--yes",
    ]);
    let printed = machine.run(&["source", "remove", "local", "--remove-all"]);

    for (name, content) in [("created", "created by acme"), ("linked", "linked by acme")] {
        assert_eq!(machine.read(name), content, "{printed}");
    }
    machine.run(&["apply", "--yes"]);
    assert_eq!(machine.installed(), ["only-acme", "shared"]);
    assert_eq!(machine.read("linked"), "linked by acme");
    let link = std::fs::read_link(machine.home.join("linked")).unwrap();
    assert!(link.ends_with("acme/modules/tools/linked"), "{link:?}");
    assert_eq!(machine.read("replaced"), "replaced by acme");
}

/// Everything a refused removal must leave as it was.
fn untouched(machine: &Machine) -> (Vec<String>, Vec<String>, [String; 2]) {
    let config = |name: &str| {
        let path = machine.config.path().join(name);
        std::fs::read_to_string(path).unwrap()
    };
    (
        machine.local_rows(),
        machine.installed(),
        [config("cfgd.yaml"), config("profiles/default.yaml")],
    )
}

#[test]
fn removing_a_source_named_local_that_has_no_checkout_changes_nothing() {
    for how in ["--keep-all", "--remove-all"] {
        let machine = Machine::converged(&["shared"]);
        machine.declare_own_items();
        machine.rename_the_source_to_local();
        std::fs::remove_dir_all(machine.state.path().join("cache/sources/local")).unwrap();
        let before = untouched(&machine);

        let (code, doc) = machine.json(&["source", "remove", "local", how, "--yes"]);
        assert_eq!(code, 1, "{how}: {doc}");
        assert_eq!(doc["error"], "source_not_cached", "{how}: {doc}");
        assert_eq!(untouched(&machine), before, "{how}");
        assert_eq!(machine.read("created"), "created by acme");
        let (_, printed) = machine.attempt(&["source", "remove", "local", how, "--yes"]);
        let add = format!("`cfgd source add {} --name <name>`", machine.source_url());
        assert!(printed.contains(&add), "{how}: {printed}");

        // What the refusal names.
        machine.add_the_source_as_acme_with(&[]);
        machine.run(&["source", "remove", "local", how, "--yes"]);
        machine.run(&["apply", "--yes"]);
        assert_eq!(machine.installed(), ["only-acme", "shared"], "{how}");
        assert_eq!(machine.read("linked"), "linked by acme");
        assert_eq!(machine.read("created"), "created by acme");
        assert_eq!(machine.read("own"), "own file");
    }
}

impl Machine {
    /// Subscribe to the repository `local` names as `acme`, with `flags`.
    fn add_the_source_as_acme_with(&self, flags: &[&str]) {
        let url = self.source_url();
        let mut args = vec!["source", "add", &url, "--name", "acme"];
        args.extend(["--source-profile", "default", "--allow-scripts", "--yes"]);
        args.extend(flags);
        self.run(&args);
    }

    fn edit_config(&self, from: &str, to: &str) {
        let config = self.config.path().join("cfgd.yaml");
        let text = std::fs::read_to_string(&config).unwrap();
        assert!(text.contains(from), "{text}");
        std::fs::write(&config, text.replacen(from, to, 1)).unwrap();
    }

    fn remove_the_checkout_of(&self, name: &str) {
        let sources = self.state.path().join("cache/sources");
        std::fs::remove_dir_all(sources.join(name)).unwrap();
    }
}

#[test]
fn a_source_named_local_is_read_from_a_clone_of_the_branch_or_pin_it_follows() {
    for (from, follows, flags) in [
        ("branch: master", "branch: work", ["--branch", "work"]),
        (
            "    origin:",
            "    sync: {pinVersion: v9.9.0}\n    origin:",
            ["--pin-version", "v9.9.0"],
        ),
    ] {
        let machine = Machine::converged(&["shared"]);
        let repo = git2::Repository::open(machine._source.path().join("acme-source.git")).unwrap();
        let head = repo.find_reference("refs/heads/master").unwrap();
        let head = head.peel_to_commit().unwrap();
        repo.branch("work", &head, false).unwrap();
        repo.tag_lightweight("v9.9.0", head.as_object(), false)
            .unwrap();
        machine.rename_the_source_to_local();
        machine.edit_config(from, follows);
        machine.remove_the_checkout_of("local");
        let remove = ["source", "remove", "local", "--keep-all"];

        let (_, printed) = machine.attempt(&remove);
        let flags_shown = flags.join(" ");
        let add = format!(
            "`cfgd source add {} --name <name> {flags_shown}`",
            machine.source_url()
        );
        assert!(printed.contains(&add), "{add}: {printed}");

        machine.add_the_source_as_acme_with(&[]);
        let before = untouched(&machine);
        let (code, doc) = machine.json(&remove);
        assert_eq!(code, 1, "{follows}: {doc}");
        assert_eq!(doc["error"], "source_not_cached", "{follows}: {doc}");
        assert_eq!(untouched(&machine), before, "{follows}");

        machine.run(&["source", "remove", "acme", "--remove-all", "--yes"]);
        machine.add_the_source_as_acme_with(&flags);
        machine.run(&remove);
    }
}

#[test]
fn a_source_named_local_is_read_from_a_clone_whose_url_holds_no_credentials() {
    let machine = Machine::converged(&["shared"]);
    machine.rename_the_source_to_local();
    machine.edit_config("url: file://", "url: file://user:sekret@");
    machine.remove_the_checkout_of("local");
    let remove = ["source", "remove", "local", "--remove-all", "--yes"];

    let (ok, printed) = machine.attempt(&remove);
    assert!(!ok, "{printed}");
    assert!(!printed.contains("sekret"), "{printed}");

    machine.add_the_source_as_acme_with(&[]);
    let printed = machine.run(&remove);
    assert_eq!(machine.read("created"), "created by acme", "{printed}");
    machine.run(&["apply", "--yes"]);
    assert_eq!(machine.installed(), ["only-acme", "shared"]);
}

#[test]
fn replacing_a_source_named_local_that_has_no_checkout_names_what_works() {
    let machine = Machine::converged(&["shared"]);
    let second = subscribe_a_second_source(&machine);
    let url = cfgd_core::test_helpers::file_url(&second.path().join("acme-source.git"));
    machine.run(&["source", "remove", "second", "--remove-all", "--yes"]);
    machine.rename_the_source_to_local();
    machine.remove_the_checkout_of("local");
    let replace = ["source", "replace", "local", &url];
    let before = untouched(&machine);

    let (code, doc) = machine.json(&replace);
    assert_eq!(code, 1, "{doc}");
    assert_eq!(doc["error"], "source_not_cached", "{doc}");
    assert_eq!(untouched(&machine), before);
    let (_, printed) = machine.attempt(&replace);
    for command in [
        format!("`cfgd source add {} --name <name>`", machine.source_url()),
        "`cfgd source remove local --remove-all`".to_string(),
        format!("`cfgd source replace <name> {url}`"),
    ] {
        assert!(printed.contains(&command), "{command}: {printed}");
    }

    machine.add_the_source_as_acme_with(&[]);
    machine.run(&["source", "remove", "local", "--remove-all", "--yes"]);
    machine.run(&["source", "replace", "acme", &url]);
    let config = std::fs::read_to_string(machine.config.path().join("cfgd.yaml")).unwrap();
    assert!(config.contains(&url), "{config}");
}

#[test]
fn keeping_the_entries_of_a_source_with_no_checkout_changes_nothing_until_a_sync() {
    let machine = Machine::converged(&["shared"]);
    let _second = subscribe_a_second_source(&machine);
    std::fs::remove_dir_all(machine.state.path().join("cache/sources/second")).unwrap();
    let before = untouched(&machine);

    let (_, printed) = machine.attempt(&["source", "remove", "second", "--keep-all"]);
    assert!(printed.contains("`cfgd sync`"), "{printed}");
    let (code, doc) = machine.json(&["source", "remove", "second", "--keep-all"]);
    assert_eq!(code, 1, "{doc}");
    assert_eq!(doc["error"], "source_not_cached", "{doc}");
    assert_eq!(untouched(&machine), before);

    machine.run(&["sync"]);
    machine.run(&["source", "remove", "second", "--keep-all"]);
    let profile = machine.config.path().join("profiles/default.yaml");
    let profile = std::fs::read_to_string(profile).unwrap();
    assert!(profile.contains("SECOND"), "{profile}");
}

#[test]
fn replacing_a_source_with_no_checkout_changes_nothing_until_a_sync() {
    let machine = Machine::converged(&["shared"]);
    let second = subscribe_a_second_source(&machine);
    let url = cfgd_core::test_helpers::file_url(&second.path().join("acme-source.git"));
    let checkout = machine.state.path().join("cache/sources/second");
    let lock = machine.config.path().join("sources.lock");
    let rows = || {
        let store =
            cfgd_core::state::StateStore::open(&machine.state.path().join("state.db")).unwrap();
        let rows = store.managed_resources_by_source("second").unwrap();
        rows.into_iter().map(|r| r.resource_id).collect::<Vec<_>>()
    };
    let replace = ["source", "replace", "second", &url];
    std::fs::remove_dir_all(&checkout).unwrap();
    let before = (untouched(&machine), rows(), std::fs::read(&lock).ok());

    let (ok, printed) = machine.attempt(&replace);
    assert!(!ok, "{printed}");
    assert!(printed.contains("`cfgd sync`"), "{printed}");
    let discard = "`cfgd source remove second --remove-all`";
    assert!(printed.contains(discard), "{printed}");
    let (code, doc) = machine.json(&replace);
    assert_eq!(code, 1, "{doc}");
    assert_eq!(doc["error"], "source_not_cached", "{doc}");
    let after = (untouched(&machine), rows(), std::fs::read(&lock).ok());
    assert_eq!(after, before);

    machine.run(&["sync"]);
    machine.run(&replace);
    let profile = machine.config.path().join("profiles/default.yaml");
    let kept = std::fs::read_to_string(&profile).unwrap();
    assert!(kept.contains("SECOND"), "{kept}");
}

#[test]
fn a_source_with_no_checkout_is_discarded_by_the_commands_the_refusal_names() {
    let machine = Machine::converged(&["shared"]);
    let second = subscribe_a_second_source(&machine);
    let url = cfgd_core::test_helpers::file_url(&second.path().join("acme-source.git"));
    std::fs::remove_dir_all(machine.state.path().join("cache/sources/second")).unwrap();

    let (_, printed) = machine.attempt(&["source", "replace", "second", &url]);
    let add = format!("`cfgd source add {url} --name second`");
    assert!(printed.contains(&add), "{printed}");
    machine.run(&["source", "remove", "second", "--remove-all", "--yes"]);
    machine.run(&["source", "add", &url, "--name", "second", "--yes"]);
    let profile = machine.config.path().join("profiles/default.yaml");
    let profile = std::fs::read_to_string(profile).unwrap();
    assert!(!profile.contains("SECOND"), "{profile}");
}

#[test]
fn a_removal_forgets_which_source_delivered_a_file_already_gone() {
    for how in ["--remove-all", "--keep-all"] {
        let machine = Machine::converged(&[]);
        let recorded = || {
            let store = rusqlite::Connection::open(machine.state.path().join("state.db")).unwrap();
            let mut rows = store
                .prepare("SELECT file_path FROM delivery_limits WHERE source = 'acme'")
                .unwrap();
            let paths = rows.query_map([], |row| row.get::<_, String>(0)).unwrap();
            paths.map(Result::unwrap).collect::<Vec<_>>()
        };
        let gone = ["created", "linked"].map(|name| {
            let path = machine.home.join(name);
            let id = cfgd_core::to_posix_fs_key(&path);
            assert!(recorded().contains(&id), "{id}: {:?}", recorded());
            std::fs::remove_file(path).unwrap();
            id
        });

        machine.run(&["source", "remove", "acme", how]);

        let left = recorded();
        assert!(!gone.iter().any(|id| left.contains(id)), "{how}: {left:?}");
    }
}

#[test]
fn keeping_what_a_source_named_local_delivered_keeps_its_files() {
    let machine = Machine::converged(&["shared"]);
    machine.declare_own_items();
    machine.rename_the_source_to_local();

    let printed = machine.run(&["source", "remove", "local", "--keep-all"]);

    assert_eq!(machine.read("created"), "created by acme", "{printed}");
    assert_eq!(machine.read("linked"), "linked by acme", "{printed}");
    machine.run(&["apply", "--yes"]);
    assert_eq!(machine.installed(), ["only-acme", "shared"]);
}

#[test]
fn keeping_a_source_keeps_the_packages_another_source_installed_first() {
    let machine = Machine::converged(&[]);
    machine.rename_the_source_to_local();
    machine.add_the_source_as_acme_with(&[]);
    machine.run(&["source", "remove", "local", "--remove-all", "--yes"]);
    machine.run(&["apply", "--yes"]);

    machine.run(&["source", "remove", "acme", "--keep-all"]);
    let printed = machine.run(&["apply", "--yes"]);
    assert_eq!(machine.installed(), ["only-acme", "shared"], "{printed}");
}

#[test]
fn keeping_the_last_of_two_sources_keeps_the_package_both_declared() {
    let machine = Machine::converged(&[]);
    let spec = packages(&machine.installed_dir(), &["shared"]);
    let _second = subscribe_a_second_source_to(&machine, &spec);
    machine.run(&["source", "remove", "acme", "--remove-all", "--yes"]);
    machine.run(&["apply", "--yes"]);
    assert_eq!(machine.installed(), ["shared"]);

    machine.run(&["source", "remove", "second", "--keep-all"]);
    let printed = machine.run(&["apply", "--yes"]);
    assert_eq!(machine.installed(), ["shared"], "{printed}");
}

#[test]
fn removing_both_sources_with_no_apply_between_keeps_the_package_that_was_kept() {
    let machine = Machine::converged(&[]);
    let spec = packages(&machine.installed_dir(), &["shared"]);
    let _second = subscribe_a_second_source_to(&machine, &spec);
    machine.run(&["source", "remove", "acme", "--remove-all", "--yes"]);
    machine.run(&["source", "remove", "second", "--keep-all"]);

    let printed = machine.run(&["apply", "--yes"]);
    assert_eq!(machine.installed(), ["shared"], "{printed}");
}

/// The secrets `who` declares: a file and a variable from one reference, and a
/// decrypted file.
fn secrets(home: &str, who: &str) -> String {
    format!(
        "  secrets:\n    - source: op://vault/{who}/field\n      target: '{home}/{who}-token'\n      envs: [{who}_TOKEN]\n    - source: files/{who}.enc\n      target: '{home}/{who}-plain'\n"
    )
}

impl Machine {
    /// Declare the secrets of `own` in the user's own profile.
    fn declare_own_secrets(&self) {
        let profile = self.config.path().join("profiles/default.yaml");
        let mut text = std::fs::read_to_string(&profile).unwrap();
        text.push_str(&secrets("~", "own"));
        std::fs::write(&profile, text).unwrap();
        std::fs::write(self.config.path().join("files/own.enc"), SEALED).unwrap();
        self.run(&["apply", "--yes"]);
    }

    /// The ids of the secret rows recorded for `who`.
    fn secret_rows(&self, who: &str) -> Vec<String> {
        let rows = owners(self).into_iter();
        rows.filter(|row| row.starts_with("secret ") && row.contains(who))
            .collect()
    }
}

/// A file `sops` would have written.
const SEALED: &str = "token: sealed\nsops:\n  mac: m\n  lastmodified: now\n";

#[test]
fn a_full_apply_moves_secret_and_env_file_rows_to_the_users_config() {
    let machine = Machine::converged(&["shared"]);
    machine.declare_own_items();
    machine.declare_own_secrets();
    let before = owners(&machine);
    assert_eq!(machine.secret_rows("own").len(), 3, "{before:?}");
    assert!(
        before.iter().any(|row| row.starts_with("env ")),
        "{before:?}"
    );

    let store = rusqlite::Connection::open(machine.state.path().join("state.db")).unwrap();
    let changed = store.execute(
        "UPDATE managed_resources SET source = 'gone' WHERE resource_type IN ('secret', 'env')",
        [],
    );
    assert!(changed.unwrap() >= 4);
    drop(store);
    // Both tools fail, so no secret is recorded again. The stand-in stays: with
    // neither tool there, cfgd would install the real ones on this host.
    std::fs::write(machine.home.with_file_name("op"), "#!/bin/sh\nexit 1\n").unwrap();
    let (ok, printed) = machine.attempt(&["apply", "--yes"]);
    assert!(!ok, "{printed}");

    // Each run of a test binary writes env files under a home of its own, so the
    // rows of the last run come on top.
    let mut after = owners(&machine);
    after.retain(|row| before.contains(row) || row.ends_with(" gone"));
    assert_eq!(after, before, "{printed}");
}

#[test]
fn removing_a_source_named_local_forgets_its_secrets_and_keeps_the_users() {
    let machine = Machine::converged_on(&["shared"], &secrets("~", "acme"));
    machine.declare_own_secrets();
    let own = machine.secret_rows("own");
    assert_eq!(own.len(), 3, "{:?}", owners(&machine));
    assert_eq!(
        machine.secret_rows("acme").len(),
        3,
        "{:?}",
        owners(&machine)
    );
    machine.rename_the_source_to_local();

    let printed = machine.run(&["source", "remove", "local", "--remove-all", "--yes"]);

    assert_eq!(machine.secret_rows("own"), own, "{printed}");
    assert_eq!(
        machine.secret_rows("acme"),
        Vec::<String>::new(),
        "{printed}"
    );
}

/// The recorded rows, as `type id source`, less the apply that wrote each.
fn owners(machine: &Machine) -> Vec<String> {
    let db = machine.state.path().join("state.db");
    let store = cfgd_core::state::StateStore::open(&db).unwrap();
    let rows = store.managed_resources().unwrap();
    let mut rows: Vec<String> = rows
        .into_iter()
        .map(|r| format!("{} {} {}", r.resource_type, r.resource_id, r.source))
        .collect();
    rows.sort_unstable();
    rows
}

#[test]
fn a_run_missing_a_source_removes_nothing_it_delivered() {
    let machine = Machine::converged(&[]);
    std::fs::write(machine.config.path().join("files/extra"), "extra").unwrap();
    let spec = format!(
        "{}  env:\n    - name: SECOND\n      value: two\n  files:\n    managed:\n      - source: files/extra\n        target: {}\n        strategy: Copy\n",
        packages(&machine.installed_dir(), &["from-second"]),
        cfgd_core::to_posix_string(machine.home.join("extra"))
    );
    let second = subscribe_a_second_source_to(&machine, &spec);
    assert_eq!(machine.installed(), ["from-second", "only-acme", "shared"]);
    let before = owners(&machine);
    // Each process of a test build has an env home of its own, so a plan that
    // may touch the env files always has them to write.
    let planned = machine.run(&["plan"]);
    assert!(planned.contains(".cfgd.env"), "{planned}");

    // Neither its repository nor its checkout is there to read.
    let repository = second.path().join("acme-source.git");
    let aside = second.path().join("aside.git");
    std::fs::rename(&repository, &aside).unwrap();
    std::fs::remove_dir_all(machine.state.path().join("cache/sources/second")).unwrap();

    for args in [&["plan"][..], &["apply", "--dry-run"], &["apply", "--yes"]] {
        let printed = machine.run(args);
        assert!(
            printed.contains("Source 'second' did not load; nothing it delivered is removed"),
            "{args:?}: {printed}"
        );
        assert!(!printed.contains("uninstall"), "{args:?}: {printed}");
        assert!(!printed.contains("delete"), "{args:?}: {printed}");
        assert_eq!(machine.read("extra"), "extra");
        assert_eq!(
            machine.installed(),
            ["from-second", "only-acme", "shared"],
            "{args:?}: {printed}"
        );
        assert_eq!(owners(&machine), before, "{args:?}: {printed}");
        assert!(
            printed.contains(", and the env files stay as they are"),
            "{args:?}: {printed}"
        );
        assert!(!printed.contains(".cfgd.env"), "{args:?}: {printed}");
    }

    // With the source back, a package nothing declares any more goes.
    std::fs::rename(&aside, &repository).unwrap();
    machine.run(&["apply", "--yes"]);
    assert_eq!(machine.installed(), ["from-second", "only-acme", "shared"]);
    machine.run(&["source", "remove", "second", "--remove-all", "--yes"]);
    machine.run(&["apply", "--yes"]);
    assert_eq!(machine.installed(), ["only-acme", "shared"]);
}

#[test]
fn keeping_a_source_leaves_a_package_another_layer_declares_under_that_layer() {
    let machine = Machine::converged(&[]);
    let spec = packages(&machine.installed_dir(), &["shared"]);
    let _second = subscribe_a_second_source_to(&machine, &spec);
    machine.run(&["source", "priority", "second", "1"]);
    machine.run(&["apply", "--yes"]);
    let package_rows = || -> Vec<String> {
        let rows = owners(&machine).into_iter();
        rows.filter(|row| row.starts_with("package ")).collect()
    };
    assert_eq!(
        package_rows(),
        [
            "package fakemgr/only-acme acme",
            "package fakemgr/shared acme"
        ]
    );

    machine.run(&["source", "remove", "acme", "--keep-all"]);
    assert_eq!(package_rows(), ["package fakemgr/shared second"]);

    machine.run(&["source", "remove", "second", "--remove-all", "--yes"]);
    let printed = machine.run(&["apply", "--yes"]);
    assert_eq!(machine.installed(), ["only-acme"], "{printed}");
}

/// A removal writes the config last inside its state transaction, so a process
/// that dies between the two leaves the rows of a source no config names.
#[test]
fn a_removal_cut_off_after_its_config_write_is_finished_by_the_next_one() {
    for (flag, left) in [
        ("--keep-all", &["only-acme", "shared"][..]),
        ("--remove-all", &[]),
    ] {
        let machine = Machine::converged_on(&[], "  env:\n    - name: ACME\n      value: one\n");
        let before = tempfile::tempdir().unwrap();
        cfgd_core::copy_dir_recursive_preserving_symlinks(machine.state.path(), before.path())
            .unwrap();
        // The user's own file, put back by the first run, reads as an edit to
        // the second: the restored rows still name what cfgd deployed there.
        let args = ["source", "remove", "acme", flag, "--yes"];
        machine.run(&args);
        let replaced = machine.read("replaced");
        for entry in std::fs::read_dir(machine.state.path()).unwrap() {
            let path = entry.unwrap().path();
            match cfgd_core::reconciler::is_real_dir(&path) {
                true => std::fs::remove_dir_all(&path).unwrap(),
                false => std::fs::remove_file(&path).unwrap(),
            }
        }
        cfgd_core::copy_dir_recursive_preserving_symlinks(before.path(), machine.state.path())
            .unwrap();
        assert!(owners(&machine).iter().any(|row| row.ends_with(" acme")));

        let printed = machine.run(&args);

        assert!(
            printed.contains("The config no longer names this source"),
            "{flag}: {printed}"
        );
        assert!(!printed.contains("not kept"), "{flag}: {printed}");
        let rows = owners(&machine);
        assert!(!rows.iter().any(|r| r.ends_with(" acme")), "{rows:?}");
        assert_eq!(machine.read("replaced"), replaced, "{flag}: {printed}");
        let checkout = machine.state.path().join("cache/sources/acme");
        assert!(!checkout.exists(), "{flag}: {printed}");
        let printed = machine.run(&["apply", "--yes"]);
        assert_eq!(machine.installed(), left, "{flag}: {printed}");

        let (code, doc) = machine.json(&args);
        assert_eq!((code, &doc["error"]), (6, &"not_found".into()), "{doc}");
    }
}

#[test]
fn keeping_a_source_dropped_from_the_config_by_hand_names_the_entries_it_cannot_keep() {
    let machine = Machine::converged_on(&[], "  env:\n    - name: ACME\n      value: one\n");
    let config = machine.config.path().join("cfgd.yaml");
    let mut doc: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    doc["spec"].as_mapping_mut().unwrap().remove("sources");
    std::fs::write(&config, serde_yaml::to_string(&doc).unwrap()).unwrap();

    let printed = machine.run(&["source", "remove", "acme", "--keep-all"]);

    let row = printed.lines().find(|line| line.contains("not kept"));
    let row = row.unwrap_or_else(|| panic!("no row names the entry: {printed}"));
    assert!(row.contains("ACME"), "{row}");
    assert_eq!(machine.read("created"), "created by acme");
    assert!(!owners(&machine).iter().any(|r| r.contains("ACME")));
    machine.run(&["apply", "--yes"]);
    assert_eq!(machine.installed(), ["only-acme", "shared"]);
}

/// A patched file goes back to what it held when nobody changed it since the
/// apply, and stays as it is when somebody did.
#[test]
fn removing_a_module_puts_back_the_file_it_patched_unless_it_was_edited() {
    for edited in [false, true] {
        let machine = Machine::converged(&[]);
        let target = machine.home.join("patched.json");
        std::fs::write(&target, "{\"mine\": 1}").unwrap();
        let module = machine.config.path().join("modules/mine");
        std::fs::create_dir_all(&module).unwrap();
        std::fs::write(
            module.join("module.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mine\nspec:\n  files:\n    - target: {}\n      strategy: Patch\n      patch:\n        ensure: {{theirs: 2}}\n",
                cfgd_core::to_posix_string(&target)
            ),
        )
        .unwrap();
        machine.run(&["profile", "update", "default", "--module", "mine"]);
        machine.run(&["apply", "--yes"]);
        let patched = machine.read("patched.json");
        assert!(patched.contains("theirs") && patched.contains("mine"));
        if edited {
            std::fs::write(&target, format!("{patched}\n")).unwrap();
        }
        let printed = machine.run(&["profile", "update", "default", "--module=-mine", "--yes"]);
        match edited {
            true => assert_eq!(machine.read("patched.json"), format!("{patched}\n")),
            false => assert_eq!(machine.read("patched.json"), "{\"mine\": 1}", "{printed}"),
        }
    }
}
