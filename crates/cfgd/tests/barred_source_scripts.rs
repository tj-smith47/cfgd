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
        let out = self.output(args);
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    }

    fn output(&self, args: &[&str]) -> std::process::Output {
        cfgd_bin()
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
            .expect("run cfgd")
    }

    fn json(&self, args: &[&str]) -> serde_json::Value {
        let out = self.output(&[&["-o", "json"], args].concat());
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("one JSON document")
    }

    fn withdraw_permission(&self) {
        let config = self.config_dir.path().join("cfgd.yaml");
        let text = std::fs::read_to_string(&config).unwrap();
        std::fs::write(
            &config,
            text.replace("allowScripts: true", "allowScripts: false"),
        )
        .unwrap();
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

/// `-o json` prints no warning line, so each row of a backup listing carries what
/// keeps `backup run`, `backup restore` and `backup rollback` from acting on it.
#[test]
fn a_backup_listing_carries_the_violations_its_warnings_state() {
    let machine = Subscribed::new("        allowScripts: true\n");
    std::fs::write(machine.workspace.path().join("data/a.txt"), "v1").unwrap();
    for args in [
        &["backup", "run", "data"][..],
        &["backup", "restore", "data", "--yes"],
    ] {
        let out = machine.output(args);
        assert!(out.status.success(), "{args:?}: {out:?}");
    }
    let listings: [&[&str]; 3] = [
        &["backup", "list"],
        &["backup", "list", "data", "--snapshots"],
        &["backup", "rollback"],
    ];
    for args in listings {
        let rows = machine.json(args);
        assert!(rows[0].is_object(), "{args:?}: {rows}");
        assert!(
            rows[0].get("constraintViolations").is_none(),
            "{args:?}: {rows}"
        );
    }
    machine.withdraw_permission();
    for args in listings {
        let rows = machine.json(args);
        let violations = rows[0]["constraintViolations"].as_array();
        let hook = violations.into_iter().flatten().find(|v| {
            v["detail"]
                .as_str()
                .is_some_and(|d| d.contains("a preBackup hook on backup 'data'"))
        });
        let hook = hook.unwrap_or_else(|| panic!("{args:?} names the hook: {rows}"));
        assert_eq!(hook["source"], "acme");
        assert_eq!(hook["kind"], "scripts-not-allowed");
        assert!(
            machine
                .run(args)
                .contains("a preBackup hook on backup 'data'"),
            "{args:?}"
        );
    }
}

/// With no row to carry them, the violations stand in one entry of their own.
#[test]
fn an_empty_backup_listing_carries_the_violations_too() {
    let machine = Subscribed::new(PERMITTED);
    let listings: [&[&str]; 2] = [
        &["backup", "list", "data", "--snapshots"],
        &["backup", "rollback"],
    ];
    for args in listings {
        assert_eq!(machine.json(args), serde_json::json!([]), "{args:?}");
    }
    machine.withdraw_permission();
    let assert_carried = |machine: &Subscribed, args: &[&str]| {
        let rows = machine.json(args);
        let rows = rows.as_array().expect("a listing is an array");
        assert_eq!(rows.len(), 1, "{args:?}: {rows:?}");
        let entry = rows[0].as_object().unwrap();
        let keys: Vec<&String> = entry.keys().collect();
        assert_eq!(keys, ["constraintViolations"], "{args:?}");
        let violations = entry["constraintViolations"].as_array().unwrap();
        assert!(!violations.is_empty(), "{args:?}");
        for violation in violations {
            assert_eq!(violation["source"], "acme", "{args:?}");
            assert_eq!(violation["kind"], "scripts-not-allowed", "{args:?}");
        }
    };
    for args in listings {
        assert_carried(&machine, args);
    }

    let (workspace, config_dir, state_dir) = common::local_source_setup(PERMITTED, |_| {
        (
            "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: acme\n  version: \"1.0.0\"\nspec:\n  provides:\n    profiles: [default]\n".to_string(),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  scripts:\n    preApply: [\"true\"]\n".to_string(),
        )
    });
    let machine = Subscribed {
        workspace,
        config_dir,
        state_dir,
    };
    machine.run(&["sync"]);
    assert_eq!(machine.json(&["backup", "list"]), serde_json::json!([]));
    machine.withdraw_permission();
    assert_carried(&machine, &["backup", "list"]);
}

const PERMITTED: &str = "        allowScripts: true\n";

/// A source whose profile only declares a backup and reaches the module `tool`,
/// which reaches `base` through `depends:`; both carry scripts. `extra` carries
/// one too and nothing in the profile names it.
fn with_modules(subscription: &str) -> Subscribed {
    let (workspace, config_dir, state_dir) = common::local_source_setup(
        subscription,
        |workspace| {
            std::fs::create_dir_all(workspace.join("ran")).unwrap();
            std::fs::create_dir_all(workspace.join("data")).unwrap();
            std::fs::write(workspace.join("data/a.txt"), "v1").unwrap();
            let at = |name: &str| cfgd_core::to_posix_string(workspace.join(name));
            for (name, spec) in [
                (
                    "tool",
                    format!(
                        "  depends: [base]\n  scripts:\n    preApply: [\"true\"]\n    postApply: [\"true\"]\n  files:\n    - target: {}\n      strategy: Patch\n      patch:\n        script: cat\n",
                        at("app.ini")
                    ),
                ),
                ("base", "  scripts:\n    onChange: [\"true\"]\n".to_string()),
                (
                    "extra",
                    "  scripts:\n    postApply: [\"true\"]\n".to_string(),
                ),
            ] {
                let dir = workspace.join("acme-src/modules").join(name);
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(
                    dir.join("module.yaml"),
                    format!(
                        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {name}\nspec:\n{spec}"
                    ),
                )
                .unwrap();
            }
            std::fs::write(workspace.join("app.ini"), "kept = 1\n").unwrap();
            (
                "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: acme\n  version: \"1.0.0\"\nspec:\n  provides:\n    profiles: [default]\n    modules: [tool, base, extra]\n".to_string(),
                format!(
                    "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules: [tool]\n  backups:\n    - name: data\n      source: {}\n",
                    at("data")
                ),
            )
        },
    );
    let machine = Subscribed {
        workspace,
        config_dir,
        state_dir,
    };
    machine.run(&["sync"]);
    machine
}

/// A module its source may not deliver stops the verbs that change the machine,
/// and the listings, which run nothing, report it on every row.
#[test]
fn a_barred_module_stops_a_restore_and_is_reported_by_the_listings() {
    let machine = with_modules(PERMITTED);
    let file = machine.workspace.path().join("data/a.txt");
    for args in [
        &["backup", "run", "data"][..],
        &["backup", "restore", "data", "--yes"],
    ] {
        let out = machine.output(args);
        assert!(out.status.success(), "{args:?}: {out:?}");
    }
    std::fs::write(&file, "v2").unwrap();
    machine.withdraw_permission();

    for args in [
        &["backup", "restore", "data", "--yes"][..],
        &["backup", "rollback", "data", "--yes"],
        &["backup", "gc"],
        &["backup", "gc", "data"],
    ] {
        let out = machine.output(args);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(4), "{args:?}: {stderr}");
        assert!(
            stderr.contains("not allowed to run scripts"),
            "{args:?}: {stderr}"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "v2", "{args:?}");
    }

    for args in [
        &["backup", "list"][..],
        &["backup", "list", "data", "--snapshots"],
        &["backup", "rollback"],
    ] {
        let rows = machine.json(args);
        let printed = machine.run(args);
        for module in ["tool", "base"] {
            let named = format!("module '{module}' delivered by source 'acme'");
            let found = rows[0]["constraintViolations"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|v| v["detail"].as_str().is_some_and(|d| d.contains(&named)))
                .unwrap_or_else(|| panic!("{args:?} names {module}: {rows}"));
            assert_eq!(found["source"], "acme");
            assert_eq!(found["kind"], "scripts-not-allowed");
            assert!(printed.contains(&named), "{args:?}: {printed}");
        }
        assert!(!printed.contains("module 'extra'"), "{args:?}: {printed}");
    }
}

const NOTICE: &str = "Source 'acme' scripts will run because `allowScripts` is set";

fn notice_lines(printed: &str) -> Vec<&str> {
    printed.lines().filter(|l| l.contains(NOTICE)).collect()
}

/// The notice names what the modules a source delivers will run, on the
/// commands that name no module and on a run of one module alone.
#[test]
fn the_script_notice_names_the_scripts_modules_carry() {
    let machine = with_modules(PERMITTED);
    for args in [
        &["diff"][..],
        &["status"],
        &["verify"],
        &["compliance"],
        &["backup", "list"],
        &["plan"],
    ] {
        let printed = machine.run(args);
        let notices = notice_lines(&printed);
        assert_eq!(notices.len(), 1, "{args:?}: {printed}");
        for surface in [
            "a preApply script in module 'tool'",
            "a postApply script in module 'tool'",
            "a patch script for",
            "an onChange script in module 'base'",
        ] {
            assert!(
                notices[0].contains(surface),
                "{args:?} names {surface}: {printed}"
            );
        }
        assert!(!printed.contains("module 'extra'"), "{args:?}: {printed}");
    }

    let printed = machine.run(&["plan", "--module", "extra"]);
    let notices = notice_lines(&printed);
    assert_eq!(notices.len(), 1, "{printed}");
    assert!(notices[0].contains("a postApply script in module 'extra'"));
    assert!(
        !notices[0].contains("module 'tool'"),
        "an isolated run does not run the profile's modules: {printed}"
    );
}

/// A module applied alone runs the backups the profile composes to, a source's
/// included. The hooks a source may run are named before they do, and a source
/// that may not run them loses its backups without stopping the module.
#[test]
fn a_module_applied_alone_runs_a_sources_backup_hooks_only_with_permission() {
    for permitted in [true, false] {
        let machine = Subscribed::new(PERMITTED);
        if !permitted {
            machine.withdraw_permission();
        }
        let dir = machine.config_dir.path().join("modules").join("mine");
        std::fs::create_dir_all(&dir).unwrap();
        let target = machine.workspace.path().join("mine.conf");
        std::fs::write(dir.join("mine.conf"), "mine\n").unwrap();
        std::fs::write(
            dir.join("module.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mine\nspec:\n  files:\n    - source: mine.conf\n      target: {}\n      strategy: Copy\n",
                cfgd_core::to_posix_string(&target)
            ),
        )
        .unwrap();
        let before = machine.ran();

        let out = machine.output(&["apply", "--module", "mine", "--yes"]);
        let printed = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );

        assert!(out.status.success(), "permitted {permitted}: {printed}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "mine\n");
        let ran: Vec<String> = machine
            .ran()
            .into_iter()
            .filter(|name| !before.contains(name))
            .collect();
        let notices = notice_lines(&printed);
        if permitted {
            assert_eq!(ran, ["postBackup", "preBackup"], "{printed}");
            assert_eq!(notices.len(), 1, "{printed}");
            assert!(
                notices[0].contains("a preBackup hook on backup 'data'"),
                "{printed}"
            );
            assert!(!notices[0].contains("preApply"), "{printed}");
        } else {
            assert_eq!(ran, [""; 0], "{printed}");
            assert_eq!(notices.len(), 0, "{printed}");
            assert!(
                printed.contains("Only the backups the profile itself declares run"),
                "{printed}"
            );
        }
    }
}

#[test]
fn compliance_names_the_scripts_a_permitted_profile_carries() {
    let machine = Subscribed::new(PERMITTED);
    let printed = machine.run(&["compliance"]);
    let notices = notice_lines(&printed);
    assert_eq!(notices.len(), 1, "{printed}");
    assert!(notices[0].contains("a preApply script"), "{printed}");
}
