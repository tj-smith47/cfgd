//! Which code a source barred from scripts gets to run through the read-only
//! commands, through the real binary: none.
#![cfg(unix)]

use cfgd_test_fixtures as common;

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

/// A subscribed source that puts a command in every field a script can hide in
/// outside a module body. Each command leaves a file in `ran/` naming itself.
struct Subscribed {
    workspace: tempfile::TempDir,
    config_dir: tempfile::TempDir,
    state_dir: tempfile::TempDir,
}

impl Subscribed {
    fn new(subscription: &str) -> Self {
        let (workspace, config_dir, state_dir) = common::local_source_setup(
            subscription,
            |workspace| {
                let ran = workspace.join("ran");
                std::fs::create_dir_all(&ran).unwrap();
                std::fs::create_dir_all(workspace.join("data")).unwrap();
                let at = |name: &str| cfgd_core::to_posix_string(workspace.join(name));
                std::fs::write(workspace.join("app.ini"), "kept = 1\n").unwrap();
                let touch = |name: &str| format!("touch {}", at(&format!("ran/{name}")));
                let manager = |owner: &str| {
                    let command = |verb: &str| touch(&format!("{owner}-{verb}"));
                    format!(
                        "{{ name: {owner}pkg, check: \"{}\", listInstalled: \"{}\", install: \"{}\", uninstall: \"{}\", update: \"{}\", packages: [thing] }}",
                        command("check"),
                        command("list"),
                        command("install"),
                        command("uninstall"),
                        command("update"),
                    )
                };
                (
                    format!(
                        "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: acme\n  version: \"1.0.0\"\nspec:\n  provides:\n    profiles: [default]\n  policy:\n    required:\n      packages:\n        custom: [{}]\n",
                        manager("tier")
                    ),
                    format!(
                        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  packages:\n    custom: [{}]\n  scripts:\n    preApply: [\"{}\"]\n    postApply: [\"{}\"]\n    preReconcile: [\"{}\"]\n    postReconcile: [\"{}\"]\n    onChange: [\"{}\"]\n    onDrift: [\"{}\"]\n  backups:\n    - name: data\n      source: {}\n      preBackup: [\"{}\"]\n      postBackup: [\"{}\"]\n  files:\n    managed:\n      - target: {}\n        strategy: Patch\n        patch:\n          script: \"{} && cat\"\n",
                        manager("profile"),
                        touch("preApply"),
                        touch("postApply"),
                        touch("preReconcile"),
                        touch("postReconcile"),
                        touch("onChange"),
                        touch("onDrift"),
                        at("data"),
                        touch("preBackup"),
                        touch("postBackup"),
                        at("app.ini"),
                        touch("patch"),
                    ),
                )
            },
        );
        let machine = Self {
            workspace,
            config_dir,
            state_dir,
        };
        machine.run(&["sync"]);
        machine
    }

    fn run(&self, args: &[&str]) -> String {
        let out = cfgd_bin()
            .expect("cfgd binary")
            .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
            .arg("--config")
            .arg(self.config_dir.path().join("cfgd.yaml"))
            .arg("--state-dir")
            .arg(self.state_dir.path())
            .arg("--cache-dir")
            .arg(self.state_dir.path().join("cache"))
            .args(args)
            .output()
            .expect("run cfgd");
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    }

    fn ran(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.workspace.path().join("ran"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

const READ_ONLY: [&[&str]; 7] = [
    &["diff"],
    &["status"],
    &["status", "--scan"],
    &["verify"],
    &["compliance"],
    &["backup", "list"],
    &["decide"],
];

#[test]
fn no_read_only_command_runs_code_a_barred_source_delivers() {
    let machine = Subscribed::new("");
    assert_eq!(machine.ran(), [""; 0], "sync ran something");
    for args in READ_ONLY {
        let printed = machine.run(args);
        assert_eq!(machine.ran(), [""; 0], "{args:?}: {printed}");
        for manager in ["tierpkg", "profilepkg"] {
            assert!(
                printed.contains(&format!("custom package manager '{manager}'")),
                "{args:?} reports the violation of {manager}: {printed}"
            );
        }
    }
}

#[test]
fn a_permitted_source_keeps_its_custom_managers() {
    let machine = Subscribed::new("        allowScripts: true\n");
    machine.run(&["diff"]);
    let ran = machine.ran();
    for name in ["profile-check", "tier-check", "patch"] {
        assert!(ran.iter().any(|r| r == name), "{name} did not run: {ran:?}");
    }
}
