//! What a module declares is reported as that module's, whichever command
//! reports it: `plan`, `diff` and `status` agree with each other and with the
//! record an apply leaves.
//!
//! The commands run as the real binary against a home of their own.
//! `fakemgr` is a custom manager built from `echo`, which holds a package named
//! `other` and never the ones declared here, so its packages stay missing and
//! no real manager is reached.

use std::path::Path;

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
