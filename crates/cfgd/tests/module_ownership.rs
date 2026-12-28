//! What a module declares is reported as that module's, whichever command
//! reports it: `plan`, `diff` and `status` agree with each other and with the
//! record an apply leaves.
//!
//! The commands run as the real binary against a home of their own.
//! `fakemgr` is a custom manager built from `echo`, which holds a package named
//! `other` and never the ones declared here, so its packages stay missing and
//! no real manager is reached.

use std::path::Path;

use cfgd_core::reconciler::{ENV_VERB_WRITE, recorded_env_method};

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

const MANAGER: &str = "    custom:\n      - name: fakemgr\n        check: echo ok\n        listInstalled: echo other\n        install: echo install\n        uninstall: echo uninstall\n";

struct Machine {
    root: tempfile::TempDir,
}

impl Machine {
    /// Profile `base` over module `dev`, each with the `spec` body given.
    fn new(profile_spec: &str, module_spec: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        for dir in ["config/profiles", "config/modules/dev", "home", "state"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        let config = root.path().join("config");
        std::fs::write(
            config.join("cfgd.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: base\n",
        )
        .unwrap();
        std::fs::write(config.join("modules/dev/dev.conf"), "from the module\n").unwrap();
        let machine = Self { root };
        machine.write_specs(profile_spec, module_spec);
        machine
    }

    fn write_specs(&self, profile_spec: &str, module_spec: &str) {
        let config = self.root.path().join("config");
        std::fs::write(
            config.join("profiles/base.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec:\n  modules:\n    - dev\n{profile_spec}"
            ),
        )
        .unwrap();
        std::fs::write(
            config.join("modules/dev/module.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: dev\nspec:\n{module_spec}"
            ),
        )
        .unwrap();
    }

    fn path(&self, relative: &str) -> std::path::PathBuf {
        self.root.path().join(relative)
    }

    fn run(&self, args: &[&str]) -> String {
        let home = self.path("home");
        let output = cfgd_bin()
            .unwrap()
            .args(args)
            .arg("--config")
            .arg(self.path("config/cfgd.yaml"))
            .arg("--state-dir")
            .arg(self.path("state"))
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env(cfgd_core::CFGD_CACHE_DIR_ENV, home.join("cache"))
            .env(cfgd_core::CFGD_COLOR_ENV, "never")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "cfgd {args:?} failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr)
    }
}

/// The owner header each line holding `needle` is printed under.
fn owners_of(report: &str, needle: &str) -> Vec<String> {
    let mut owner = String::new();
    let mut found = Vec::new();
    for line in report.lines() {
        let trimmed = line.trim();
        if let Some(token) = trimmed
            .split_whitespace()
            .find(|word| {
                ["profile:", "module:", "cfgd:"]
                    .iter()
                    .any(|kind| word.starts_with(kind))
            })
            .filter(|_| !trimmed.contains(needle))
        {
            owner = token.to_string();
        }
        if trimmed.contains(needle) {
            found.push(owner.clone());
        }
    }
    found
}

fn module_spec(target: &Path) -> String {
    format!(
        "  packages:\n    - name: widget\n      prefer: [fakemgr]\n  system:\n    git:\n      user.name: Ada\n  env:\n    - name: DEV_FLAG\n      value: on\n  aliases:\n    - name: devls\n      command: ls -la\n  files:\n    - source: dev.conf\n      target: {}\n      strategy: Copy\n",
        cfgd_core::to_posix_string(target)
    )
}

const PROFILE_SPEC: &str = "  system:\n    git:\n      user.email: base@example.com\n  env:\n    - name: BASE_FLAG\n      value: on\n  aliases:\n    - name: basels\n      command: ls\n";

fn machine() -> Machine {
    let machine = Machine::new("", "  packages: []\n");
    let target = machine.path("home/dev.conf");
    machine.write_specs(
        &format!("{PROFILE_SPEC}  packages:\n{MANAGER}        packages: [gadget]\n"),
        &module_spec(&target),
    );
    machine
}

/// Every item the fixture declares that a report names on a line of its own,
/// with the declaration it belongs to.
const ITEMS: &[(&str, &str)] = &[
    ("git.user.name", "module:dev"),
    ("git.user.email", "profile:base"),
    ("widget", "module:dev"),
    ("gadget", "profile:base"),
];

/// The env vars and aliases, which a report names once the generated file
/// exists and holds another value.
const SHELL_ITEMS: &[(&str, &str)] = &[
    ("DEV_FLAG", "module:dev"),
    ("BASE_FLAG", "profile:base"),
    ("devls", "module:dev"),
    ("basels", "profile:base"),
];

fn assert_owners(command: &str, report: &str, items: &[(&str, &str)]) {
    for (item, owner) in items {
        assert_eq!(
            owners_of(report, item),
            [*owner],
            "{command}, {item}:\n{report}"
        );
    }
}

#[test]
fn plan_and_diff_name_the_module_that_declares_an_item() {
    let machine = machine();

    assert_owners("plan", &machine.run(&["plan"]), ITEMS);
    assert_owners(
        "plan",
        &machine.run(&["plan"]),
        &[("dev.conf", "module:dev")],
    );
    assert_owners("diff", &machine.run(&["diff"]), ITEMS);

    // The generated file holds an older apply's values.
    let env_file = cfgd_core::reconciler::primary_env_file(&machine.path("home"));
    std::fs::write(env_file, "# written by an earlier apply\n").unwrap();
    assert_owners("diff", &machine.run(&["diff"]), SHELL_ITEMS);
}

/// The merge keeps the module's value over the profile's, so the setting and the
/// package are the module's while both declare them.
#[test]
fn an_item_both_declare_belongs_to_the_module_whose_value_wins() {
    let machine = Machine::new(
        &format!(
            "  packages:\n{MANAGER}        packages: [widget]\n  system:\n    git:\n      user.name: Base\n"
        ),
        "  packages:\n    - name: widget\n      prefer: [fakemgr]\n  system:\n    git:\n      user.name: Ada\n",
    );
    let both = [("git.user.name", "module:dev"), ("widget", "module:dev")];
    for command in ["plan", "diff"] {
        let report = machine.run(&[command]);
        assert_owners(command, &report, &both);
        assert!(
            report.contains("Ada") && !report.contains("Base"),
            "{report}"
        );
    }
}

/// `git config --global` reads this file, so a machine holding the declared
/// values has converged and one holding another name has drifted.
fn write_git_name(machine: &Machine, name: &str) {
    std::fs::write(
        machine.path("home/.gitconfig"),
        format!("[user]\n\tname = {name}\n\temail = base@example.com\n"),
    )
    .unwrap();
}

/// Each recorded row's owner in `status -o json`, by what the row names.
fn recorded_owners(machine: &Machine) -> std::collections::BTreeMap<String, String> {
    let printed = machine.run(&["status", "-o", "json"]);
    let start = printed.find('{').unwrap();
    let mut documents = serde_json::Deserializer::from_str(&printed[start..]).into_iter();
    let payload: serde_json::Value = documents.next().unwrap().unwrap();
    payload["managedResources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            let field = |name: &str| row[name].as_str().unwrap().to_string();
            (
                format!("{} {}", field("resourceType"), field("resourceId")),
                field("owner"),
            )
        })
        .collect()
}

/// The rows an earlier cfgd recorded carry no module, and read as the
/// profile's until an apply writes the owner the config states.
#[test]
fn an_apply_moves_rows_an_earlier_cfgd_recorded_to_the_module_declaring_them() {
    let machine = machine();
    write_git_name(&machine, "Ada");
    let rows = [
        ("system git.user.name", "module:dev"),
        ("system git.user.email", "profile:base"),
        ("package fakemgr/widget", "module:dev"),
        ("package fakemgr/gadget", "profile:base"),
        ("env-var DEV_FLAG", "module:dev"),
        ("env-var BASE_FLAG", "profile:base"),
        ("alias devls", "module:dev"),
        ("alias basels", "profile:base"),
    ];
    let store = cfgd_core::state::StateStore::open(&machine.path("state/state.db")).unwrap();
    for (row, _) in rows {
        let (kind, id) = row.split_once(' ').unwrap();
        store
            .upsert_managed_resource(kind, id, kind, None, "local", None, None)
            .unwrap();
    }
    drop(store);
    for (row, owner) in recorded_owners(&machine) {
        assert_eq!(owner, "profile:base", "{row}");
    }

    machine.run(&["apply", "--yes"]);

    let owners = recorded_owners(&machine);
    for (row, owner) in rows {
        assert_eq!(owners.get(row).map(String::as_str), Some(owner), "{row}");
    }
    // Every row the apply left is one this test names an owner for, so a kind
    // recorded from now on has to be given one here.
    for (row, owner) in &owners {
        let expected = match row.split_once(' ').unwrap() {
            ("module", _) => "module:dev",
            ("env", "refresh") => "cfgd:session",
            // Which files carry the environment differs per OS, so the engine
            // that wrote the row is asked whether it is one of them.
            ("env", id) if recorded_env_method(id) == ENV_VERB_WRITE => "cfgd:env",
            ("env", _) => "cfgd:shell",
            _ => rows
                .iter()
                .find_map(|(named, owner)| (named == row).then_some(*owner))
                .unwrap_or_else(|| panic!("no owner is stated for the recorded row `{row}`")),
        };
        assert_eq!(owner, expected, "{row}");
    }
}

/// The files that carry the environment on each OS are cfgd's own, and the
/// startup files cfgd adds a line to are the shell's.
#[test]
fn a_file_carrying_the_environment_on_any_os_is_owned_by_the_env_group() {
    let machine = machine();
    let rows = [
        (".cfgd.env", "cfgd:env"),
        (".config/fish/conf.d/cfgd-env.fish", "cfgd:env"),
        (".config/environment.d/cfgd.conf", "cfgd:env"),
        (
            "Library/LaunchAgents/com.cfgd.user-environment.plist",
            "cfgd:env",
        ),
        (".cfgd-env.ps1", "cfgd:env"),
        (".zshenv", "cfgd:shell"),
        (
            "Documents/PowerShell/Microsoft.PowerShell_profile.ps1",
            "cfgd:shell",
        ),
    ];
    let store = cfgd_core::state::StateStore::open(&machine.path("state/state.db")).unwrap();
    for (file, _) in rows {
        let id = cfgd_core::to_posix_string(machine.path("home").join(file));
        store
            .upsert_managed_resource("env", &id, "env", None, "local", None, None)
            .unwrap();
    }
    drop(store);

    let owners = recorded_owners(&machine);
    assert_eq!(owners.len(), rows.len(), "{owners:?}");
    for (file, owner) in rows {
        let recorded = owners
            .iter()
            .find(|(row, _)| Path::new(row.split_once(' ').unwrap().1).ends_with(file));
        assert_eq!(
            recorded.map(|(_, owner)| owner.as_str()),
            Some(owner),
            "{file}"
        );
    }
}

#[test]
fn status_names_the_module_that_declares_an_item() {
    let machine = machine();
    write_git_name(&machine, "Ada");
    let store = cfgd_core::state::StateStore::open(&machine.path("state/state.db")).unwrap();
    for id in ["git.user.name", "git.user.email"] {
        store
            .upsert_managed_resource("system", id, "system", None, "local", None, None)
            .unwrap();
    }
    drop(store);
    machine.run(&["apply", "--yes"]);

    let report = machine.run(&["status"]);
    let (health, table) = report.split_once("Managed Resources").unwrap();
    let rows: Vec<Vec<&str>> = table
        .lines()
        .map(|line| line.split_whitespace().collect())
        .collect();
    for row in [
        "package module:dev fakemgr: widget local",
        "package profile:base fakemgr: gadget local",
        "system module:dev git.user.name local",
        "system profile:base git.user.email local",
        "env var module:dev DEV_FLAG local",
        "alias module:dev devls local",
    ] {
        let cells: Vec<&str> = row.split_whitespace().collect();
        let printed = rows.iter().filter(|printed| **printed == cells).count();
        assert_eq!(printed, 1, "one row `{row}` in:\n{report}");
    }
    for counts in [
        "module:dev — Applied (1 package, 1 file, 1 alias, 1 env var, 1 setting)",
        "profile:base — Applied (1 package, 1 alias, 1 env var, 1 setting)",
    ] {
        let words = health.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(words.contains(counts), "`{counts}` in:\n{report}");
    }

    write_git_name(&machine, "Eve");
    let env_file = cfgd_core::reconciler::primary_env_file(&machine.path("home"));
    std::fs::write(env_file, "# written by an earlier apply\n").unwrap();
    let scanned = machine.run(&["status", "--scan"]);
    let (health, _) = scanned.split_once("Managed Resources").unwrap();
    assert_owners("status --scan", health, SHELL_ITEMS);
    assert_owners(
        "status --scan",
        health,
        &[("git.user.name", "module:dev"), ("widget", "module:dev")],
    );
}
