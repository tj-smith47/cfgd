//! A source held to `allowedTargetPaths` writes nothing outside them through a
//! symlinked directory, through the real binary.
#![cfg(unix)]

use std::path::{Path, PathBuf};

use cfgd_test_fixtures as common;

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

/// A machine subscribed to a source allowed to write below `allowed/` only.
/// `outside/` holds one file of the user's.
struct Machine {
    workspace: tempfile::TempDir,
    config: tempfile::TempDir,
    state: tempfile::TempDir,
}

const HEAD: &str = "apiVersion: cfgd.io/v1alpha1\nkind:";

impl Machine {
    /// `profile` is the source's profile `spec`, `module` the `files` of its
    /// module `m`. `@` in either stands for the workspace.
    fn new(profile: &str, module: &str, prepare: impl FnOnce(&Path)) -> Self {
        let (workspace, config, state) = common::local_source_setup("", |workspace| {
            let at = cfgd_core::to_posix_string(workspace);
            for dir in ["allowed", "outside", "acme-src/modules/m/tree"] {
                std::fs::create_dir_all(workspace.join(dir)).unwrap();
            }
            std::fs::write(workspace.join("outside/mine"), "mine").unwrap();
            let body = workspace.join("acme-src/modules/m");
            std::fs::write(body.join("conf"), "from acme").unwrap();
            std::fs::write(body.join("tree/kept"), "kept").unwrap();
            std::os::unix::fs::symlink(workspace.join("outside"), body.join("tree/out")).unwrap();
            std::fs::write(
                body.join("module.yaml"),
                format!("{HEAD} Module\nmetadata:\n  name: m\nspec:\n  files:\n{module}")
                    .replace('@', &at),
            )
            .unwrap();
            prepare(workspace);
            (
                format!(
                    "{HEAD} ConfigSource\nmetadata:\n  name: acme\nspec:\n  provides:\n    profiles: [default]\n    modules: [m]\n  policy:\n    constraints:\n      allowedTargetPaths: ['{at}/allowed/']\n"
                ),
                format!("{HEAD} Profile\nmetadata:\n  name: default\nspec:\n{profile}")
                    .replace('@', &at),
            )
        });
        std::fs::create_dir_all(config.path().join("files")).unwrap();
        std::fs::write(config.path().join("files/conf"), "from acme").unwrap();
        let machine = Self {
            workspace,
            config,
            state,
        };
        machine.run(&["sync"]);
        machine
    }

    fn run(&self, args: &[&str]) -> (Option<i32>, String) {
        let out = cfgd_bin()
            .expect("cfgd binary")
            .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
            .arg("--config")
            .arg(self.config.path().join("cfgd.yaml"))
            .arg("--state-dir")
            .arg(self.state.path())
            .arg("--cache-dir")
            .arg(self.state.path().join("cache"))
            .args(args)
            .output()
            .expect("run cfgd");
        let printed = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.code(), printed)
    }

    fn at(&self, path: &str) -> PathBuf {
        self.workspace.path().join(path)
    }

    fn outside(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.at("outside"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

const PROFILE_FILE: &str = "  files:\n    managed:\n      - source: files/conf\n        target: '@/allowed/sub/conf'\n        strategy: Copy\n";
const MODULE_FILE: &str =
    "    - source: conf\n      target: '@/allowed/sub/conf'\n      strategy: Copy\n";
const BACKUP: &str = "  backups:\n    - name: b\n      source: '@/outside/mine'\n      destination: '@/allowed/sub'\n";
const TREE_LINK: &str =
    "    - source: tree\n      target: '@/allowed/tree'\n      strategy: Symlink\n";
const LED_OUTSIDE: &str = "a symlinked directory leads to";

fn link_sub_outside(workspace: &Path) {
    std::os::unix::fs::symlink(workspace.join("outside"), workspace.join("allowed/sub")).unwrap();
}

#[test]
fn a_symlinked_directory_does_not_lead_a_delivered_file_outside() {
    for (what, profile, module) in [
        ("a profile file", PROFILE_FILE, "    []\n"),
        ("a module file", "  modules: [m]\n", MODULE_FILE),
        ("a backup", BACKUP, "    []\n"),
    ] {
        let machine = Machine::new(profile, module, link_sub_outside);
        let (code, printed) = machine.run(&["apply", "--yes"]);
        assert_eq!(machine.outside(), ["mine"], "{what}: {printed}");
        assert_eq!(code, Some(4), "{what}: {printed}");
        assert!(printed.contains(LED_OUTSIDE), "{what}: {printed}");
    }
}

#[test]
fn a_link_delivered_in_the_same_run_does_not_lead_a_later_write_outside() {
    let through = format!(
        "{TREE_LINK}{}",
        MODULE_FILE.replace("allowed/sub", "allowed/tree/out")
    );
    let with_module = |rest: &str| {
        format!(
            "  modules: [m]\n{}",
            rest.replace("allowed/sub", "allowed/tree/out")
        )
    };
    for (what, profile, module) in [
        ("a module file", with_module(""), through.as_str()),
        ("a profile file", with_module(PROFILE_FILE), TREE_LINK),
        ("a backup", with_module(BACKUP), TREE_LINK),
    ] {
        let machine = Machine::new(&profile, module, |_| {});
        for run in ["first", "second"] {
            let (code, printed) = machine.run(&["apply", "--yes"]);
            assert_eq!(machine.outside(), ["mine"], "{what}, {run} run: {printed}");
            // A profile's files are written ahead of the module's link.
            if (what, run) != ("a profile file", "first") {
                assert_ne!(code, Some(0), "{what}, {run} run: {printed}");
                assert!(
                    printed.contains(LED_OUTSIDE),
                    "{what}, {run} run: {printed}"
                );
            }
        }
    }
}

#[test]
fn an_allowed_directory_the_user_reaches_through_a_link_still_works() {
    let machine = Machine::new(
        &format!(
            "  modules: [m]\n{}{BACKUP}",
            PROFILE_FILE.replace("sub/conf", "sub/two")
        ),
        MODULE_FILE,
        |workspace| {
            std::fs::rename(workspace.join("allowed"), workspace.join("real")).unwrap();
            std::os::unix::fs::symlink(workspace.join("real"), workspace.join("allowed")).unwrap();
        },
    );
    let (code, printed) = machine.run(&["apply", "--yes"]);
    assert_eq!(code, Some(0), "{printed}");
    let written = std::fs::read_dir(machine.at("real/sub")).unwrap().count();
    assert_eq!(written, 3, "two files and a snapshot: {printed}");
}

#[test]
fn nothing_is_restored_or_removed_through_a_link_that_replaced_a_directory() {
    for (what, profile, module) in [
        ("a profile file", PROFILE_FILE, "    []\n"),
        ("a module file", "  modules: [m]\n", MODULE_FILE),
    ] {
        let machine = Machine::new(profile, module, |_| {});
        let (code, printed) = machine.run(&["apply", "--yes"]);
        assert_eq!(code, Some(0), "{what}: {printed}");
        std::fs::remove_dir_all(machine.at("allowed/sub")).unwrap();
        link_sub_outside(machine.workspace.path());

        // The bytes the source delivered, so nothing but the link tells this
        // file of the user's from the deployed one.
        std::fs::write(machine.at("outside/conf"), "from acme").unwrap();

        let (code, printed) = machine.run(&["rollback", "1", "--yes"]);
        assert_eq!(machine.outside(), ["conf", "mine"], "{what}: {printed}");
        assert_ne!(code, Some(0), "{what}: {printed}");
        assert!(printed.contains(LED_OUTSIDE), "{what}: {printed}");

        let (_, printed) = machine.run(&["source", "remove", "acme", "--remove-all", "--yes"]);
        assert_eq!(machine.outside(), ["conf", "mine"], "{what}: {printed}");
        assert!(printed.contains(LED_OUTSIDE), "{what}: {printed}");
    }
}

#[test]
fn a_rollback_removes_nothing_through_a_link_that_replaced_a_directory() {
    let machine = Machine::new(
        &format!(
            "  modules: [m]\n{}",
            PROFILE_FILE.replace("sub/conf", "first")
        ),
        MODULE_FILE,
        |_| {},
    );
    for args in [
        &["apply", "--yes", "--skip", "module:m"][..],
        &["apply", "--yes"],
    ] {
        let (code, printed) = machine.run(args);
        assert_eq!(code, Some(0), "{args:?}: {printed}");
        let whole = args.len() == 2;
        assert_eq!(machine.at("allowed/sub/conf").exists(), whole, "{printed}");
    }
    std::fs::remove_dir_all(machine.at("allowed/sub")).unwrap();
    link_sub_outside(machine.workspace.path());
    std::fs::write(machine.at("outside/conf"), "from acme").unwrap();

    let (code, printed) = machine.run(&["rollback", "1", "--yes"]);
    assert_eq!(machine.outside(), ["conf", "mine"], "{printed}");
    assert_ne!(code, Some(0), "{printed}");
    assert!(printed.contains(LED_OUTSIDE), "{printed}");
}
