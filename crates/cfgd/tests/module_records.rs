//! What cfgd keeps of a module (its lock entry, applied state and deployed
//! files) once a profile drops it or its directory is removed by hand.

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

use std::path::{Path, PathBuf};

use cfgd_core::state::{ApplyStatus, STATE_DB_FILENAME, StateStore};

struct Machine {
    dir: tempfile::TempDir,
}

impl Machine {
    /// A config whose profile `p` lists `modules`, with `lock` entries.
    fn new(modules: &str, lock: &[&str]) -> Self {
        let machine = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        machine.write("cfgd.yaml", "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: p\n");
        machine.profile("profiles", "p", &format!("modules: [{modules}]"));
        let mut entries = String::from("modules:\n");
        for name in lock {
            entries.push_str(&format!("  - name: {name}\n    url: https://example.com/{name}.git\n    pinnedRef: v1\n    commit: 0123456789abcdef0123456789abcdef01234567\n    integrity: sha256:0\n"));
        }
        if !lock.is_empty() {
            machine.write("modules.lock", &entries);
        }
        machine
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.dir.path().join(relative)
    }

    fn write(&self, relative: &str, body: &str) {
        let file = self.path(relative);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, body).unwrap();
    }

    fn profile(&self, dir: &str, name: &str, spec: &str) {
        self.write(
            &format!("{dir}/{name}.yaml"),
            &format!("apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: {name}\nspec:\n  {spec}\n"),
        );
    }

    fn module(&self, dir: &str, name: &str, spec: &str) {
        self.write(
            &format!("{dir}/{name}/module.yaml"),
            &format!("apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {name}\nspec:\n  {spec}\n"),
        );
    }

    /// Record `module` as applied, with `files` deployed from it.
    fn record(&self, module: &str, files: &[&Path]) {
        std::fs::create_dir_all(self.path("state")).unwrap();
        let state = self.state();
        let apply = state
            .record_apply("p", "plan", ApplyStatus::Success, None)
            .unwrap();
        state
            .upsert_module_state(module, Some(apply), "", "", None, "installed")
            .unwrap();
        for file in files {
            state
                .upsert_module_file(
                    module,
                    &cfgd_core::to_posix_fs_key(file),
                    "h",
                    "Copy",
                    apply,
                )
                .unwrap();
        }
    }

    fn state(&self) -> StateStore {
        StateStore::open(&self.path("state").join(STATE_DB_FILENAME)).unwrap()
    }

    fn locked(&self) -> Vec<String> {
        cfgd_core::modules::load_lockfile(self.dir.path())
            .unwrap()
            .modules
            .into_iter()
            .map(|entry| entry.name)
            .collect()
    }

    fn command(&self, args: &[&str]) -> std::process::Command {
        let mut cmd = cfgd_bin().unwrap();
        cmd.arg("--config")
            .arg(self.path("cfgd.yaml"))
            .arg("--state-dir")
            .arg(self.path("state"))
            .arg("--cache-dir")
            .arg(self.path("cache"))
            .args(args);
        cmd
    }

    /// Run `cfgd`, returning its exit code and everything it printed.
    fn run(&self, args: &[&str]) -> (Option<i32>, String) {
        output(self.command(args))
    }
}

fn output(mut cmd: std::process::Command) -> (Option<i32>, String) {
    let out = cmd.output().unwrap();
    (
        out.status.code(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

/// Each reason a dropped module is still needed keeps its lock entry, recorded
/// state and deployed files, and is the reason the row gives.
#[test]
fn a_dropped_module_something_still_needs_keeps_its_records() {
    type Setup = fn(&Machine);
    let cases: [(&str, Setup, &str); 8] = [
        (
            "a parent profile lists it",
            |m| {
                m.profile("profiles", "base", "modules: [tmux]");
                m.profile("profiles", "p", "inherits: [base]\n  modules: [tmux]");
            },
            "still listed by base",
        ),
        (
            "the same profile lists it through a registry",
            |m| m.profile("profiles", "p", "modules: [tmux, community/tmux]"),
            "still listed by p",
        ),
        (
            "another module depends on it",
            |m| m.module("modules", "dev", "depends: [tmux]"),
            "module 'dev' depends on it",
        ),
        (
            "a module that cannot be read may depend on it",
            |m| m.write("modules/dev/module.yaml", "spec: ["),
            "module 'dev' cannot be read and may depend on it",
        ),
        (
            "a profile cannot be read",
            |m| m.write("profiles/other.yaml", "spec: ["),
            "other cannot be read and may list it",
        ),
        (
            "a subscribed source's profile lists it",
            |m| {
                subscribe(m);
                m.profile("cache/sources/acme/profiles", "team", "modules: [tmux]");
            },
            "still listed by team of source 'acme'",
        ),
        (
            "a module a source delivers depends on it",
            |m| {
                subscribe(m);
                m.module("cache/sources/acme/modules", "kit", "depends: [tmux]");
            },
            "module 'kit' depends on it",
        ),
        (
            "a subscribed source is not downloaded",
            subscribe,
            "source 'acme' is not downloaded yet and may list it",
        ),
    ];
    for (case, setup, why) in cases {
        let machine = Machine::new("tmux", &["tmux"]);
        let deployed = machine.path("tmux.conf");
        std::fs::write(&deployed, "x").unwrap();
        machine.record("tmux", &[&deployed]);
        setup(&machine);
        let (code, out) = machine.run(&["profile", "update", "p", "--module=-tmux", "--yes"]);
        assert_eq!(code, Some(0), "{case}: {out}");
        assert!(out.contains("Removed module: tmux"), "{case}: {out}");
        assert!(
            out.contains(&format!(
                "Kept the lock entry, recorded state and deployed files of 'tmux': {why}"
            )),
            "{case}: {out}"
        );
        assert_eq!(machine.locked(), ["tmux"], "{case}");
        assert!(deployed.exists(), "{case}");
        let state = machine.state();
        assert!(
            state.module_state_by_name("tmux").unwrap().is_some(),
            "{case}"
        );
        assert_eq!(
            state.module_deployed_files("tmux").unwrap().len(),
            1,
            "{case}"
        );
    }
}

fn subscribe(machine: &Machine) {
    machine.write(
        "cfgd.yaml",
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: p\n  sources:\n    - name: acme\n      origin:\n        type: Git\n        url: https://example.com/acme.git\n",
    );
}

/// A module dropped in the same command, whose own lock entry goes with it, no
/// longer needs what it depended on.
#[test]
fn modules_dropped_together_do_not_keep_each_other() {
    let machine = Machine::new("dev, tmux", &["dev", "tmux"]);
    let lockfile = cfgd_core::modules::load_lockfile(machine.dir.path()).unwrap();
    for entry in &lockfile.modules {
        let dir =
            cfgd_core::modules::locked_module_dir(entry, &machine.path("cache/modules")).unwrap();
        let depends = if entry.name == "dev" { "tmux" } else { "" };
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("module.yaml"),
            format!("apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {}\nspec:\n  depends: [{depends}]\n", entry.name),
        )
        .unwrap();
    }
    let lock = std::fs::read(machine.path("modules.lock")).unwrap();

    // `dev` stays, so `tmux` stays with it.
    let (code, out) = machine.run(&["profile", "update", "p", "--module=-tmux", "--yes"]);
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("module 'dev' depends on it"), "{out}");
    assert_eq!(std::fs::read(machine.path("modules.lock")).unwrap(), lock);

    machine.profile("profiles", "p", "modules: [dev, tmux]");
    let (code, out) = machine.run(&[
        "profile",
        "update",
        "p",
        "--module=-tmux",
        "--module=-dev",
        "--yes",
    ]);
    assert_eq!(code, Some(0), "{out}");
    assert!(machine.locked().is_empty(), "{out}");
}

/// One removal that cannot be carried out, or a later flag that is refused,
/// leaves every module of the command as it was.
#[test]
fn an_update_that_fails_changes_no_module() {
    let homeless = |cmd: &mut std::process::Command| {
        cmd.env_remove("HOME").env_remove("USERPROFILE");
    };
    let nothing = |_: &mut std::process::Command| {};
    type Env<'a> = &'a dyn Fn(&mut std::process::Command);
    type Setup = fn(&Machine);
    let cases: [(&str, Setup, Env, &[&str]); 5] = [
        (
            "the second module has a target under no home",
            |m| m.module("modules", "zsh", "files: [{source: f, target: ~/f}]"),
            &homeless,
            &["--module=-aaa", "--module=-zsh"],
        ),
        (
            "a later flag is refused",
            |_| {},
            &nothing,
            &["--module=-aaa", "--system", "novalue"],
        ),
        (
            "the state store cannot be read",
            |m| m.write("state/state.db", "this is not a database, only text"),
            &nothing,
            &["--module=-aaa"],
        ),
        (
            "modules is a plain file",
            |m| m.write("modules", "x"),
            &nothing,
            &["--module=-aaa"],
        ),
        (
            "what a source declares cannot be listed",
            |m| {
                subscribe(m);
                m.write("cache/sources/acme/modules", "x");
            },
            &nothing,
            &["--module=-aaa"],
        ),
    ];
    for (case, setup, env, flags) in cases {
        let machine = Machine::new("aaa, zsh", &["aaa"]);
        machine.record("aaa", &[]);
        setup(&machine);
        let files = ["modules.lock", "profiles/p.yaml", "state/state.db"];
        let read = || files.map(|f| std::fs::read(machine.path(f)).unwrap());
        let before = read();
        let mut cmd = machine.command(&["profile", "update", "p", "--yes"]);
        cmd.args(flags);
        env(&mut cmd);
        let (code, out) = output(cmd);
        assert_ne!(code, Some(0), "{case}: {out}");
        let after = read();
        assert_eq!(after[..2], before[..2], "{case}: {out}");
        if case != "the state store cannot be read" {
            assert!(
                machine
                    .state()
                    .module_state_by_name("aaa")
                    .unwrap()
                    .is_some(),
                "{case}: {out}"
            );
        }
    }
}
