//! A `spec.backups[]` unit with no `schedule` is copied before an apply writes
//! anything, driven through the real binary on every command that applies.

use std::path::{Path, PathBuf};
use std::process::Output;

mod cfgd_binary;
use cfgd_binary::cfgd_bin;
use cfgd_core::test_helpers::{let_every_user_read, only_its_owner_reads};

const MANAGED: &str = "managed by cfgd\n";
const YOURS: &str = "written by hand\n";
/// No newline at the end: a provider's answer is delivered trimmed.
const SECRET: &str = "token: hunter2";

/// The backend and the source of each way a secret reaches a file.
const SECRET_ROUTES: &[(&str, &str)] = &[
    ("sops", "files/app.enc"),
    ("age", "files/app.enc"),
    ("sops", "1password://Work/App/token"),
];

/// Every command that reads the state store, in the forms that say the most.
const PRINTING: &[&[&str]] = &[
    &["-o", "json", "status"],
    &["-o", "yaml", "status"],
    &["-o", "wide", "status"],
    &["-o", "json", "status", "--scan"],
    &["-o", "json", "log"],
    &["-o", "json", "log", "--show-output", "1"],
    &["-o", "json", "plan"],
    &["-o", "json", "diff"],
    &["-o", "json", "verify"],
    &["-o", "json", "compliance"],
    &["-o", "json", "backup", "list"],
    &["-vv", "status"],
    &["-vv", "apply", "--yes"],
];

/// A second unit whose source nothing deploys, so only the test changes it.
const NOTES: &str = "    - name: notes\n      source: {target}.notes\n";

/// A profile deploying one file and backing that same file up, plus a module
/// `tool` deploying another.
struct Machine {
    root: tempfile::TempDir,
}

impl Machine {
    /// `backup_fields` is the rest of the unit after its name and source, each
    /// line indented to sit beside them, with `{target}` standing for the
    /// deployed file.
    fn new(backup_fields: &str) -> Self {
        let machine = Self {
            root: tempfile::tempdir().unwrap(),
        };
        let config = machine.config_dir();
        for dir in ["files", "profiles", "modules/tool/files"] {
            std::fs::create_dir_all(config.join(dir)).unwrap();
        }
        std::fs::create_dir_all(machine.root.path().join("live")).unwrap();
        std::fs::write(config.join("files").join("app.conf"), MANAGED).unwrap();
        std::fs::write(
            config.join("modules/tool/files").join("tool.conf"),
            "a tool\n",
        )
        .unwrap();
        let target = cfgd_core::to_posix_string(machine.target());
        let backup_fields = backup_fields.replace("{target}", &target);
        let module_target = cfgd_core::to_posix_string(machine.module_target());
        std::fs::write(
            config.join("cfgd.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: work\n",
        )
        .unwrap();
        std::fs::write(
            config.join("profiles").join("work.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: work\nspec:\n  files:\n    managed:\n      - source: files/app.conf\n        target: {target}\n        strategy: Copy\n  backups:\n    - name: app\n      source: {target}\n{backup_fields}"
            ),
        )
        .unwrap();
        std::fs::write(
            config.join("modules/tool").join("module.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tool\nspec:\n  files:\n    - source: files/tool.conf\n      target: {module_target}\n      strategy: Copy\n"
            ),
        )
        .unwrap();
        machine
    }

    fn config_dir(&self) -> PathBuf {
        self.root.path().join("config")
    }

    fn state_dir(&self) -> PathBuf {
        self.root.path().join("state")
    }

    /// The deployed file, which is also what the backup copies.
    fn target(&self) -> PathBuf {
        self.root.path().join("live").join("app.conf")
    }

    fn module_target(&self) -> PathBuf {
        self.root.path().join("live").join("tool.conf")
    }

    fn cfgd(&self, args: &[&str]) -> Output {
        let mut command = cfgd_bin().unwrap();
        command
            .args(args)
            .arg("--config")
            .arg(self.config_dir().join("cfgd.yaml"))
            .arg("--state-dir")
            .arg(self.state_dir())
            .envs(self.secret_tools());
        // The umask most systems start with, so a file cfgd leaves loose shows
        // whatever umask the test run has.
        // SAFETY: umask(2) is async-signal-safe and touches no memory.
        #[cfg(unix)]
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut command, || {
                libc::umask(0o022);
                Ok(())
            });
        }
        command.output().expect("run cfgd")
    }

    /// [`Self::new`] with the backed-up file written from the secret `source`
    /// by `backend`, and every backup unit keeping one snapshot.
    fn deploying_a_secret(backend: &str, source: &str) -> Self {
        let machine = Self::new("      retention: 1\n");
        let config = machine.config_dir();
        let tools = machine.root.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        std::fs::write(tools.join("age-key.txt"), "stand-in\n").unwrap();
        cfgd_core::test_helpers::write_tool_shim(
            &tools,
            "reveal",
            &[cfgd_core::test_helpers::ShimArm::always(SECRET, "", 0)],
        );
        std::fs::write(
            config.join("files").join("app.enc"),
            "token: sealed\nsops:\n  mac: m\n  lastmodified: now\n",
        )
        .unwrap();
        let main = config.join("cfgd.yaml");
        let key = cfgd_core::to_posix_string(tools.join("age-key.txt"));
        let declared = format!(
            "{}  secrets:\n    backend: {backend}\n    sops:\n      ageKey: {key}\n",
            read(&main)
        );
        std::fs::write(&main, declared).unwrap();
        let profile = config.join("profiles").join("work.yaml");
        let target = cfgd_core::to_posix_string(machine.target());
        let file = format!(
            "  files:\n    managed:\n      - source: files/app.conf\n        target: {target}\n        strategy: Copy\n"
        );
        let secret = format!("  secrets:\n    - source: {source}\n      target: {target}\n");
        let text = read(&profile);
        assert!(text.contains(&file), "{text}");
        std::fs::write(&profile, text.replace(&file, &secret)).unwrap();
        machine
    }

    /// The seams of every tool a secret of [`Self::deploying_a_secret`] is read
    /// through. A machine made without it plants none, and a shim named `op` beside
    /// the shared one answers for 1Password alone.
    fn secret_tools(&self) -> Vec<(&'static str, PathBuf)> {
        let tools = self.root.path().join("tools");
        let shim = |name: &str| {
            tools.join(if cfg!(windows) {
                format!("{name}.cmd")
            } else {
                name.to_string()
            })
        };
        let op = if shim("op").exists() { "op" } else { "reveal" };
        [
            (cfgd::seams::SOPS_BIN_ENV, shim("reveal")),
            (cfgd::seams::AGE_BIN_ENV, shim("reveal")),
            (cfgd::seams::OP_BIN_ENV, shim(op)),
        ]
        .into_iter()
        .filter(|_| tools.is_dir())
        .collect()
    }

    fn apply(&self) -> Output {
        self.cfgd(&["apply", "--yes", "--on-conflict", "overwrite"])
    }

    fn apply_json(&self) -> (Output, serde_json::Value) {
        let out = self.cfgd(&["-o", "json", "apply", "--yes", "--on-conflict", "overwrite"]);
        let payload =
            serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", said(&out)));
        (out, payload)
    }

    /// The file the `notes` unit of [`NOTES`] copies. No profile deploys it.
    fn notes(&self) -> PathBuf {
        self.root.path().join("live").join("app.conf.notes")
    }

    /// What each kept snapshot of the deployed file holds, in alphabetical order.
    fn snapshots(&self) -> Vec<String> {
        self.snapshots_of("app")
    }

    fn snapshots_of(&self, unit: &str) -> Vec<String> {
        let dir = self.state_dir().join("backups").join(unit);
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut kept: Vec<String> = entries.map(|e| read(&e.unwrap().path())).collect();
        kept.sort();
        kept
    }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn said(out: &Output) -> String {
    format!(
        "exit {:?}\n{}\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn the_first_apply_backs_up_the_file_it_is_about_to_replace() {
    let machine = Machine::new("");
    std::fs::write(machine.target(), YOURS).unwrap();

    let out = machine.apply();

    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(read(&machine.target()), MANAGED, "{}", said(&out));
    assert_eq!(machine.snapshots(), [YOURS], "{}", said(&out));
}

#[test]
fn an_edit_the_next_apply_overwrites_is_in_its_snapshot_and_restores() {
    let machine = Machine::new("");
    std::fs::write(machine.target(), "before cfgd\n").unwrap();
    machine.apply();
    std::fs::write(machine.target(), YOURS).unwrap();

    let out = machine.apply();
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(read(&machine.target()), MANAGED, "{}", said(&out));
    let kept = machine.snapshots();
    assert!(
        kept.iter().any(|copy| copy == YOURS),
        "{kept:?}\n{}",
        said(&out)
    );

    let out = machine.cfgd(&["backup", "restore", "app", "--yes"]);
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(read(&machine.target()), YOURS, "{}", said(&out));
}

/// `strategy` deploys the file, the user edits it, and three applies follow at a
/// retention of one: the edit is the snapshot that is kept, and it restores.
fn an_edit_outlives_the_applies_after_it(strategy: &str) {
    let machine = Machine::new("      retention: 1\n");
    let profile = machine.config_dir().join("profiles").join("work.yaml");
    let declared = read(&profile).replace("strategy: Copy", &format!("strategy: {strategy}"));
    std::fs::write(&profile, declared).unwrap();
    std::fs::write(machine.target(), "before cfgd\n").unwrap();
    machine.apply();
    std::fs::remove_file(machine.target()).unwrap();
    std::fs::write(machine.target(), YOURS).unwrap();

    for _ in 0..3 {
        let out = machine.apply();
        assert!(out.status.success(), "{strategy}: {}", said(&out));
        assert_eq!(read(&machine.target()), MANAGED, "{strategy}");
        assert_eq!(machine.snapshots(), [YOURS], "{strategy}: {}", said(&out));
    }

    let out = machine.cfgd(&["backup", "restore", "app", "--yes"]);
    assert!(out.status.success(), "{strategy}: {}", said(&out));
    assert_eq!(read(&machine.target()), YOURS, "{strategy}: {}", said(&out));
}

#[test]
fn an_edit_an_apply_replaced_outlives_the_applies_after_it() {
    an_edit_outlives_the_applies_after_it("Copy");
}

#[cfg(unix)]
#[test]
fn an_edit_an_apply_replaced_with_a_link_outlives_the_applies_after_it() {
    an_edit_outlives_the_applies_after_it("Symlink");
}

/// A unit over the directory both deployed files are in, beside a file no
/// profile deploys.
fn over_the_live_directory(machine: &Machine) {
    let profile = machine.config_dir().join("profiles").join("work.yaml");
    let live = cfgd_core::to_posix_string(machine.root.path().join("live"));
    let declared = format!(
        "{}    - name: live\n      source: {live}\n      retention: 1\n",
        read(&profile)
    );
    std::fs::write(&profile, declared).unwrap();
}

#[test]
fn an_edit_in_a_directory_source_outlives_the_applies_after_it() {
    let strategies: &[&str] = if cfg!(unix) {
        &["Copy", "Symlink"]
    } else {
        &["Copy"]
    };
    for strategy in strategies {
        let machine = Machine::new("");
        over_the_live_directory(&machine);
        let profile = machine.config_dir().join("profiles").join("work.yaml");
        let declared = read(&profile).replace("strategy: Copy", &format!("strategy: {strategy}"));
        std::fs::write(&profile, declared).unwrap();
        std::fs::write(machine.notes(), "first draft\n").unwrap();
        machine.apply();
        std::fs::remove_file(machine.target()).unwrap();
        std::fs::write(machine.target(), YOURS).unwrap();
        let kept = || {
            let dir = machine.state_dir().join("backups").join("live");
            let mut kept: Vec<PathBuf> = std::fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            assert_eq!(kept.len(), 1, "{strategy}: {kept:?}");
            kept.remove(0)
        };

        for _ in 0..3 {
            let out = machine.apply();
            assert!(out.status.success(), "{strategy}: {}", said(&out));
            assert_eq!(read(&machine.target()), MANAGED, "{strategy}");
            assert_eq!(read(&kept().join("app.conf")), YOURS, "{strategy}");
        }

        // A change to the file cfgd does not deploy is a change to the source.
        std::fs::write(machine.notes(), "second draft\n").unwrap();
        let out = machine.apply();
        assert!(out.status.success(), "{strategy}: {}", said(&out));
        assert_eq!(
            read(&kept().join("app.conf.notes")),
            "second draft\n",
            "{strategy}: {}",
            said(&out)
        );
    }
}

/// cfgd rewrites its env file whole, so an edit to it is only in the snapshot.
/// Run in-process, because a test build of the binary writes env files under a
/// home of its own naming. Linux only, where the session publish has a stand-in.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn an_edit_to_the_env_file_cfgd_writes_outlives_the_applies_after_it() {
    let machine = Machine::new("  env:\n    - name: APP_FIXTURE_COLOR\n      value: green\n");
    let home = machine.root.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let _systemctl =
        cfgd_core::test_helpers::ToolShim::install(cfgd_core::SYSTEMCTL_BIN_ENV, 0, "", "");
    let _home = cfgd_core::with_test_home_guard(&home);
    let env_file = cfgd_core::reconciler::primary_env_file(&home);
    let profile = machine.config_dir().join("profiles").join("work.yaml");
    let unit = format!(
        "  backups:\n    - name: shell\n      source: {}\n      retention: 1\n",
        cfgd_core::to_posix_string(&env_file)
    );
    std::fs::write(&profile, read(&profile).replace("  backups:\n", &unit)).unwrap();
    let cli = cfgd_test_fixtures::cli_for(&machine.config_dir(), &machine.state_dir());
    let apply = || {
        let printer = cfgd_core::test_helpers::test_printer();
        cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
            cfgd::cli::apply::run_apply(run, &cfgd_test_fixtures::apply_args())
        })
        .unwrap();
    };
    apply();
    std::fs::write(&env_file, YOURS).unwrap();

    for _ in 0..3 {
        apply();
        assert_ne!(read(&env_file), YOURS);
        assert_eq!(machine.snapshots_of("shell"), [YOURS]);
    }

    // An edit made while the apply that wrote the file is still running.
    let written = read(&env_file);
    let hook = appending_to(&cfgd_core::to_posix_string(&env_file));
    std::fs::write(&profile, read(&profile) + &hook).unwrap();
    std::fs::write(&env_file, "again\n").unwrap();
    for _ in 0..2 {
        apply();
    }
    assert_eq!(machine.snapshots_of("shell"), [format!("{written}{ADDED}")]);
}

/// No profile lists the module, so the run of the profile never reads it. Its
/// own file and the rc file its variable is loaded from are both as cfgd left
/// them.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn the_files_of_a_module_applied_by_name_are_not_snapshotted_by_a_later_apply() {
    let machine = Machine::new("");
    let home = machine.root.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let _systemctl =
        cfgd_core::test_helpers::ToolShim::install(cfgd_core::SYSTEMCTL_BIN_ENV, 0, "", "");
    let _home = cfgd_core::with_test_home_guard(&home);
    let rc_file = cfgd_core::reconciler::interactive_rc_path(&home);
    let module = machine.config_dir().join("modules/tool/module.yaml");
    let env = "  env:\n    - name: APP_FIXTURE_COLOR\n      value: green\n";
    std::fs::write(&module, read(&module) + env).unwrap();
    let profile = machine.config_dir().join("profiles").join("work.yaml");
    let unit = |name: &str, source: &Path| {
        let source = cfgd_core::to_posix_string(source);
        format!("    - name: {name}\n      source: {source}\n")
    };
    let units = format!(
        "  backups:\n{}{}",
        unit("rc", &rc_file),
        unit("tool", &machine.module_target())
    );
    std::fs::write(&profile, read(&profile).replace("  backups:\n", &units)).unwrap();
    std::fs::write(&rc_file, YOURS).unwrap();
    std::fs::write(machine.module_target(), YOURS).unwrap();
    let cli = cfgd_test_fixtures::cli_for(&machine.config_dir(), &machine.state_dir());
    let apply = |module: &[&str]| {
        let mut args = cfgd_test_fixtures::apply_args();
        args.on_conflict = cfgd::cli::OnConflict::Overwrite;
        args.module = module.iter().map(ToString::to_string).collect();
        let printer = cfgd_core::test_helpers::test_printer();
        cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
            cfgd::cli::apply::run_apply(run, &args)
        })
        .unwrap();
    };
    apply(&["tool"]);
    let injected = read(&rc_file);
    assert_ne!(injected, YOURS);

    for _ in 0..2 {
        apply(&[]);
        assert_eq!(read(&rc_file), injected);
        for unit in ["tool", "rc"] {
            assert_eq!(machine.snapshots_of(unit), [YOURS], "{unit}");
        }
    }

    std::fs::write(&rc_file, "edited\n").unwrap();
    apply(&[]);
    assert_eq!(machine.snapshots_of("rc"), ["edited\n", YOURS]);
}

/// cfgd leaves its line in the shell's rc file when the last variable leaves the
/// config, and never writes that file again. The env file it still writes.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn an_rc_file_is_snapshotted_once_the_config_declares_nothing_for_the_shell() {
    const ENV: &str = "  env:\n    - name: APP_FIXTURE_COLOR\n      value: green\n";
    let machine = Machine::new(ENV);
    let home = machine.root.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let _systemctl =
        cfgd_core::test_helpers::ToolShim::install(cfgd_core::SYSTEMCTL_BIN_ENV, 0, "", "");
    let _home = cfgd_core::with_test_home_guard(&home);
    let rc_file = cfgd_core::reconciler::interactive_rc_path(&home);
    let env_file = cfgd_core::reconciler::primary_env_file(&home);
    let profile = machine.config_dir().join("profiles").join("work.yaml");
    let unit = |name: &str, source: &Path| {
        let source = cfgd_core::to_posix_string(source);
        format!("    - name: {name}\n      source: {source}\n      retention: 1\n")
    };
    let units = format!(
        "  backups:\n{}{}",
        unit("rc", &rc_file),
        unit("shell", &env_file)
    );
    std::fs::write(&profile, read(&profile).replace("  backups:\n", &units)).unwrap();
    std::fs::write(&rc_file, YOURS).unwrap();
    let cli = cfgd_test_fixtures::cli_for(&machine.config_dir(), &machine.state_dir());
    let apply = || {
        let printer = cfgd_core::test_helpers::test_printer();
        cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
            cfgd::cli::apply::run_apply(run, &cfgd_test_fixtures::apply_args())
        })
        .unwrap();
    };
    for _ in 0..2 {
        apply();
        assert_eq!(machine.snapshots_of("rc"), [YOURS]);
    }
    std::fs::write(&env_file, "edited\n").unwrap();
    apply();
    let injected = read(&rc_file);
    assert_ne!(injected, YOURS);

    std::fs::write(&profile, read(&profile).replace(ENV, "")).unwrap();
    for _ in 0..2 {
        apply();
        assert_eq!(read(&rc_file), injected);
        assert_eq!(machine.snapshots_of("rc"), [injected.as_str()]);
        assert_eq!(machine.snapshots_of("shell"), ["edited\n"]);
    }
}

#[test]
fn an_edit_to_a_secrets_file_outlives_the_applies_after_it() {
    for (backend, source) in SECRET_ROUTES {
        let route = format!("{source} through {backend}");
        let machine = Machine::deploying_a_secret(backend, source);
        over_the_live_directory(&machine);
        std::fs::write(machine.target(), "before cfgd\n").unwrap();
        let out = machine.apply();
        assert!(out.status.success(), "{route}: {}", said(&out));
        assert_eq!(read(&machine.target()), SECRET, "{route}");
        std::fs::write(machine.target(), YOURS).unwrap();

        for _ in 0..3 {
            let out = machine.apply();
            assert!(out.status.success(), "{route}: {}", said(&out));
            assert_eq!(read(&machine.target()), SECRET, "{route}");
            assert_eq!(machine.snapshots(), [YOURS], "{route}: {}", said(&out));
            let live = machine.state_dir().join("backups").join("live");
            let kept: Vec<String> = std::fs::read_dir(live)
                .unwrap()
                .map(|copy| read(&copy.unwrap().path().join("app.conf")))
                .collect();
            assert_eq!(kept, [YOURS], "{route}: {}", said(&out));
        }

        let out = machine.cfgd(&["backup", "restore", "app", "--yes"]);
        assert!(out.status.success(), "{route}: {}", said(&out));
        assert_eq!(read(&machine.target()), YOURS, "{route}: {}", said(&out));
    }
}

#[test]
fn an_apply_over_an_untouched_secrets_file_takes_no_snapshot() {
    for (backend, source) in SECRET_ROUTES {
        let machine = Machine::deploying_a_secret(backend, source);
        std::fs::write(machine.target(), YOURS).unwrap();
        machine.apply();

        let (out, payload) = machine.apply_json();

        assert!(out.status.success(), "{}", said(&out));
        assert_eq!(payload["backups"][0]["status"], "unchanged", "{payload}");
        assert_eq!(machine.snapshots(), [YOURS], "{}", said(&out));
    }
}

/// Every command that applies one module and takes the profile's backups.
fn applying_one_module(machine: &Machine) -> Vec<(&'static str, Output)> {
    let extra = machine.root.path().join("extra.conf");
    std::fs::write(&extra, "extra\n").unwrap();
    let file = format!(
        "{}:{}",
        cfgd_core::to_posix_string(&extra),
        cfgd_core::to_posix_string(machine.root.path().join("live").join("extra.conf"))
    );
    let init = cfgd_bin()
        .unwrap()
        .args(["init", "--from"])
        .arg(machine.config_dir())
        .args(["--apply-module", "tool", "--on-conflict", "overwrite"])
        .args(["--yes", "--state-dir"])
        .arg(machine.state_dir())
        .output()
        .expect("run cfgd init");
    let apply = ["apply", "--yes", "--on-conflict", "overwrite"];
    let create = [
        "module", "create", "extra", "--file", &file, "--apply", "--yes",
    ];
    vec![
        ("init --apply-module", init),
        (
            "apply --module",
            machine.cfgd(&[&apply[..], &["--module", "tool"]].concat()),
        ),
        ("module create --apply", machine.cfgd(&create)),
    ]
}

/// The run of one module leaves the profile's files alone, so whether one is
/// still cfgd's is answered by the profile it left out.
#[test]
fn a_module_applied_alone_takes_no_snapshot_of_what_the_profile_still_deploys() {
    let (backend, source) = SECRET_ROUTES[0];
    for machine in [
        Machine::new("      retention: 1\n"),
        Machine::deploying_a_secret(backend, source),
    ] {
        std::fs::write(machine.target(), YOURS).unwrap();
        assert!(machine.apply().status.success());

        for (command, out) in applying_one_module(&machine) {
            assert!(out.status.success(), "{command}: {}", said(&out));
            assert_eq!(machine.snapshots(), [YOURS], "{command}: {}", said(&out));
        }
    }
}

/// A profile lists the module by name, and the run of another one never reads it.
#[test]
fn a_module_applied_alone_takes_no_snapshot_of_another_listed_modules_file() {
    let machine = backing_up_the_module_target();
    let profile = machine.config_dir().join("profiles").join("work.yaml");
    std::fs::write(&profile, read(&profile) + "  modules: [tool]\n").unwrap();
    assert!(machine.apply().status.success());

    let (command, out) = applying_one_module(&machine).pop().unwrap();

    assert!(out.status.success(), "{command}: {}", said(&out));
    assert_eq!(machine.snapshots(), [YOURS], "{command}: {}", said(&out));
}

/// Nothing can write the secret's file again once its entry has left the config,
/// so what it holds is copied like any file of the user's.
#[test]
fn a_file_whose_secret_left_the_config_is_snapshotted_as_it_is_and_as_edited() {
    for (backend, source) in SECRET_ROUTES {
        let route = format!("{source} through {backend}");
        let undeclared = || {
            let machine = Machine::deploying_a_secret(backend, source);
            std::fs::write(machine.target(), YOURS).unwrap();
            assert!(machine.apply().status.success(), "{route}");
            let profile = machine.config_dir().join("profiles").join("work.yaml");
            let secret = format!(
                "  secrets:\n    - source: {source}\n      target: {}\n",
                cfgd_core::to_posix_string(machine.target())
            );
            let text = read(&profile);
            assert!(text.contains(&secret), "{text}");
            std::fs::write(&profile, text.replace(&secret, "")).unwrap();
            machine
        };

        let machine = undeclared();
        for held in [SECRET, "edited since\n", SECRET] {
            std::fs::write(machine.target(), held).unwrap();
            let out = machine.apply();
            assert!(out.status.success(), "{route}: {}", said(&out));
            assert_eq!(read(&machine.target()), held, "{route}");
            assert_eq!(machine.snapshots(), [held], "{route}: {}", said(&out));
        }

        for at in 0..3 {
            let machine = undeclared();
            let (command, out) = applying_one_module(&machine).swap_remove(at);
            assert!(out.status.success(), "{route}, {command}: {}", said(&out));
            assert_eq!(machine.snapshots(), [SECRET], "{route}, {command}");
        }
    }
}

/// The apply that takes back a file nothing declares any more copies it first.
#[test]
fn a_file_that_left_the_config_is_snapshotted_before_it_is_taken_back() {
    let machine = Machine::new("      retention: 1\n");
    let profile = machine.config_dir().join("profiles").join("work.yaml");
    assert!(machine.apply().status.success());
    std::fs::write(machine.target(), YOURS).unwrap();
    assert!(machine.apply().status.success());
    assert_eq!(machine.snapshots(), [YOURS]);
    let declared = format!(
        "  files:\n    managed:\n      - source: files/app.conf\n        target: {}\n        strategy: Copy\n",
        cfgd_core::to_posix_string(machine.target())
    );
    let text = read(&profile);
    assert!(text.contains(&declared), "{text}");
    std::fs::write(&profile, text.replace(&declared, "")).unwrap();

    let out = machine.apply();

    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(machine.snapshots(), [MANAGED], "{}", said(&out));
}

#[test]
fn the_file_of_a_module_that_left_the_config_is_snapshotted_before_it_is_taken_back() {
    let machine = backing_up_the_module_target();
    let profile = machine.config_dir().join("profiles").join("work.yaml");
    let text = read(&profile);
    std::fs::write(&profile, format!("{text}  modules: [tool]\n")).unwrap();
    assert!(machine.apply().status.success());
    assert_eq!(machine.snapshots(), [YOURS]);
    std::fs::write(&profile, text).unwrap();

    let out = machine.apply();

    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(
        machine.snapshots(),
        ["a tool\n".to_string(), YOURS.to_string()],
        "{}",
        said(&out)
    );
}

/// The kept snapshots of `unit` once `at`, the oldest of them, is restored.
fn restoring_the_oldest(machine: &Machine, unit: &str) -> Vec<String> {
    let dir = machine.state_dir().join("backups").join(unit);
    let entries = std::fs::read_dir(dir).unwrap();
    let mut names: Vec<String> = entries
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    let out = machine.cfgd(&["backup", "restore", unit, "--at", &names[0], "--yes"]);
    assert!(out.status.success(), "{}", said(&out));
    machine.snapshots_of(unit)
}

/// The older of two snapshots differs from the newest one, which is what a
/// backup compares with.
#[test]
fn a_file_a_backup_restore_put_back_is_copied_again_only_once_it_changes() {
    let machine = Machine::new(NOTES);
    for draft in ["one\n", "two\n"] {
        std::fs::write(machine.target(), format!("app {draft}")).unwrap();
        std::fs::write(machine.notes(), draft).unwrap();
        assert!(machine.apply().status.success());
    }
    for (unit, path) in [("app", machine.target()), ("notes", machine.notes())] {
        let kept = restoring_the_oldest(&machine, unit);
        assert_eq!(kept.len(), 2, "{kept:?}");
        assert!(read(&path).ends_with("one\n"));

        let out = machine.apply();

        assert!(out.status.success(), "{}", said(&out));
        assert_eq!(machine.snapshots_of(unit), kept, "{}", said(&out));

        std::fs::write(&path, "three\n").unwrap();
        assert!(machine.apply().status.success());
        assert_eq!(machine.snapshots_of(unit).len(), 3);
    }
}

#[test]
fn each_file_of_a_directory_a_backup_restore_put_back_is_judged_on_its_own() {
    let machine = Machine::new("    - name: tree\n      source: {target}.d\n");
    let tree = machine.root.path().join("live").join("app.conf.d");
    std::fs::create_dir_all(tree.join("inner")).unwrap();
    let inner = tree.join("inner").join("b");
    for draft in ["one\n", "two\n"] {
        std::fs::write(tree.join("a"), draft).unwrap();
        std::fs::write(&inner, draft).unwrap();
        assert!(machine.apply().status.success());
    }
    let runs = |machine: &Machine| {
        let dir = machine.state_dir().join("backups").join("tree");
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    let kept = runs(&machine);
    let out = machine.cfgd(&["backup", "restore", "tree", "--at", &kept[0], "--yes"]);
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(read(&inner), "one\n");

    let out = machine.apply();
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(runs(&machine), kept, "{}", said(&out));

    std::fs::write(&inner, "three\n").unwrap();
    assert!(machine.apply().status.success());
    assert_eq!(runs(&machine).len(), 3);
}

/// A hand edit that a restore displaced and a rollback brought back has no other
/// copy among the snapshots.
#[test]
fn an_edit_a_backup_rollback_put_back_is_copied_once() {
    let machine = Machine::new(NOTES);
    std::fs::write(machine.notes(), "one\n").unwrap();
    assert!(machine.apply().status.success());
    std::fs::write(machine.notes(), YOURS).unwrap();
    for verb in ["restore", "rollback"] {
        let out = machine.cfgd(&["backup", verb, "notes", "--yes"]);
        assert!(out.status.success(), "{}", said(&out));
    }
    assert_eq!(read(&machine.notes()), YOURS);

    for _ in 0..2 {
        let out = machine.apply();
        assert!(out.status.success(), "{}", said(&out));
        assert_eq!(
            machine.snapshots_of("notes"),
            ["one\n", YOURS],
            "{}",
            said(&out)
        );
    }
}

/// The config has moved on, so the version put back is on no other record of the
/// unit.
#[test]
fn a_file_a_rollback_put_back_is_copied_unless_a_snapshot_holds_it() {
    let machine = Machine::new("");
    std::fs::write(machine.target(), YOURS).unwrap();
    assert!(machine.apply().status.success());
    let source = machine.config_dir().join("files").join("app.conf");
    std::fs::write(&source, "managed, later\n").unwrap();
    assert!(machine.apply().status.success());
    let out = machine.cfgd(&["rollback", "1", "--yes"]);
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(read(&machine.target()), MANAGED);

    for _ in 0..2 {
        let out = machine.apply();

        assert!(out.status.success(), "{}", said(&out));
        assert_eq!(read(&machine.target()), "managed, later\n");
        assert_eq!(machine.snapshots(), [MANAGED, YOURS], "{}", said(&out));
        let out = machine.cfgd(&["rollback", "1", "--yes"]);
        assert!(out.status.success(), "{}", said(&out));
        assert_eq!(read(&machine.target()), MANAGED);
    }
}

/// The copy beside the file is used up when it is put back, and a unit added
/// after the first deploy never saw the original.
#[test]
fn an_original_a_withdrawal_put_back_is_copied_for_a_unit_added_after_the_deploy() {
    for policy in ["backup", "overwrite"] {
        let machine = backing_up_the_module_target();
        let profile = machine.config_dir().join("profiles").join("work.yaml");
        let text = read(&profile);
        let (before, unit) = text.split_once("  backups:\n").unwrap();
        let apply = || {
            let out = machine.cfgd(&["apply", "--yes", "--on-conflict", policy]);
            assert!(out.status.success(), "{policy}: {}", said(&out));
        };
        std::fs::write(&profile, format!("{before}  modules: [tool]\n")).unwrap();
        apply();
        std::fs::write(
            &profile,
            format!("{before}  modules: [tool]\n  backups:\n{unit}"),
        )
        .unwrap();
        apply();
        assert_eq!(machine.snapshots(), ["a tool\n"], "{policy}");
        std::fs::write(&profile, &text).unwrap();
        apply();
        assert_eq!(read(&machine.module_target()), YOURS, "{policy}");

        for _ in 0..2 {
            apply();
            assert_eq!(machine.snapshots(), ["a tool\n", YOURS], "{policy}");
        }
    }
}

/// Both ways a file that leaves the config gives its place back: from the copy
/// beside it, and from the state store.
#[test]
fn the_file_a_withdrawal_put_back_is_not_copied_again() {
    for policy in ["backup", "overwrite"] {
        let machine = backing_up_the_module_target();
        let profile = machine.config_dir().join("profiles").join("work.yaml");
        let text = read(&profile);
        std::fs::write(&profile, format!("{text}  modules: [tool]\n")).unwrap();
        let apply = || machine.cfgd(&["apply", "--yes", "--on-conflict", policy]);
        assert!(apply().status.success());
        std::fs::write(&profile, text).unwrap();
        assert!(apply().status.success());
        assert_eq!(read(&machine.module_target()), YOURS, "{policy}");
        let kept = machine.snapshots();

        let out = apply();

        assert!(out.status.success(), "{}", said(&out));
        assert_eq!(machine.snapshots(), kept, "{policy}: {}", said(&out));
    }
}

/// `profile update` has the state store open when it takes a module out.
#[test]
fn a_document_a_command_rewrote_is_copied_only_once_it_is_edited_by_hand() {
    let machine = Machine::new("    - name: document\n      source: {target}.unset\n");
    let profile = machine.config_dir().join("profiles").join("work.yaml");
    let source = format!("{}.unset", cfgd_core::to_posix_string(machine.target()));
    let text = read(&profile).replace(&source, &cfgd_core::to_posix_string(&profile));
    std::fs::write(&profile, format!("{text}  modules: [tool]\n")).unwrap();
    assert!(machine.apply().status.success());
    let first = machine.snapshots_of("document");
    assert_eq!(first.len(), 1);
    let out = machine.cfgd(&["profile", "update", "work", "--module=-tool", "--yes"]);
    assert!(out.status.success(), "{}", said(&out));
    assert!(!read(&profile).contains("tool"), "{}", read(&profile));

    let out = machine.apply();

    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(machine.snapshots_of("document"), first, "{}", said(&out));

    std::fs::write(&profile, format!("{}# mine\n", read(&profile))).unwrap();
    assert!(machine.apply().status.success());
    assert_eq!(machine.snapshots_of("document").len(), 2);
}

/// The document a command writes over a hand edit is the edit's only copy, and
/// stays so through the commands after it.
#[test]
fn an_edit_a_command_rewrote_is_in_the_next_snapshot() {
    let machine = Machine::new("    - name: document\n      source: {target}.unset\n");
    let config = machine.config_dir();
    let profile = config.join("profiles").join("work.yaml");
    let tool = config.join("modules/tool");
    let other = config.join("modules/other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(
        other.join("module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: other\nspec: {}\n",
    )
    .unwrap();
    assert!(tool.is_dir());
    let source = format!("{}.unset", cfgd_core::to_posix_string(machine.target()));
    let document = format!("      source: {}\n", cfgd_core::to_posix_string(&profile));
    let text = read(&profile).replace(&format!("      source: {source}\n"), &document);
    let text = format!("{text}  modules: [tool, other]\n");
    std::fs::write(&profile, &text).unwrap();
    assert!(machine.apply().status.success());
    assert_eq!(
        machine.snapshots_of("document"),
        std::slice::from_ref(&text)
    );

    let edited = text.replace(&document, &format!("{document}      retention: 9\n"));
    assert_ne!(edited, text);
    std::fs::write(&profile, edited).unwrap();
    for module in ["--module=-tool", "--module=-other"] {
        let out = machine.cfgd(&["profile", "update", "work", module, "--yes"]);
        assert!(out.status.success(), "{}", said(&out));
    }
    let rewritten = read(&profile);
    assert!(rewritten.contains("retention: 9"), "{rewritten}");

    for _ in 0..2 {
        let out = machine.apply();
        assert!(out.status.success(), "{}", said(&out));
        let kept = machine.snapshots_of("document");
        assert_eq!(kept.len(), 2, "{}", said(&out));
        assert!(kept.contains(&rewritten), "{kept:?}");
    }
}

/// A patch leaves the user's own keys alone, so what a later apply finds in the
/// file is partly theirs. A store an earlier version wrote is the one that settles
/// what it recorded.
#[test]
fn an_edit_to_a_patched_file_outlives_an_upgrade_and_the_entry_being_removed() {
    let patched = "{\n  \"yours\": 1\n}\n";
    let patch = "strategy: Patch\n        patch:\n          format: json\n          ensure:\n            cfgd: 2\n";
    for (by_module, policy) in [
        (false, "backup"),
        (false, "overwrite"),
        (true, "backup"),
        (true, "overwrite"),
    ] {
        let machine = Machine::new("");
        let config = machine.config_dir();
        let profile = config.join("profiles").join("work.yaml");
        let text = read(&profile);
        let entry = "strategy: Copy\n";
        let live = if by_module {
            let module = config.join("modules/tool").join("module.yaml");
            let declared = read(&module)
                .replace("source: files/tool.conf\n      ", "")
                .replace(entry, &patch.replace("\n  ", "\n"));
            std::fs::write(&module, declared).unwrap();
            std::fs::write(&profile, format!("{text}  modules: [tool]\n")).unwrap();
            machine.module_target()
        } else {
            let declared = text
                .replace("source: files/app.conf\n        ", "")
                .replace(entry, patch);
            std::fs::write(&profile, declared).unwrap();
            machine.target()
        };
        std::fs::write(&live, patched).unwrap();
        let apply = || {
            let out = machine.cfgd(&["apply", "--yes", "--on-conflict", policy]);
            assert!(out.status.success(), "{by_module}: {}", said(&out));
            said(&out)
        };
        apply();
        let held = read(&live);
        assert!(held.contains("cfgd") && held.contains("yours"), "{held}");
        let edited = held.replace("\"yours\": 1", "\"yours\": 7");
        assert_ne!(edited, held);
        std::fs::write(&live, &edited).unwrap();
        let store = rusqlite::Connection::open(machine.state_dir().join("state.db")).unwrap();
        assert_ne!(store.execute("DELETE FROM written_files", []).unwrap(), 0);
        drop(store);
        apply();
        assert_eq!(read(&live), edited, "{by_module} {policy}");

        let without = match by_module {
            true => text,
            false => {
                let (before, rest) = text.split_once("  files:\n").unwrap();
                format!(
                    "{before}  backups:\n{}",
                    rest.split_once("  backups:\n").unwrap().1
                )
            }
        };
        std::fs::write(&profile, without).unwrap();
        let out = apply();

        assert!(
            out.contains("modified since cfgd deployed it"),
            "{by_module} {policy}: {out}"
        );
        assert_eq!(read(&live), edited, "{by_module} {policy}");
    }
}

/// Each way a config has cfgd change part of a file somebody else owns.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Edits {
    Profile,
    Module,
    #[cfg(target_os = "linux")]
    RcFile,
}

const EVERY_EDIT: &[Edits] = &[
    Edits::Profile,
    Edits::Module,
    #[cfg(target_os = "linux")]
    Edits::RcFile,
];

/// Two versions of the user's own content, valid as YAML and as shell.
const KEPT: &str = "yours: 1\n";
const CHANGED: &str = "yours: 2\n";
/// The source the unit has before it names the edited file.
const ELSEWHERE: &str = "somewhere else\n";

/// A machine where cfgd edits the file at `live`, which holds [`KEPT`] so far.
struct Edited {
    kind: Edits,
    machine: Machine,
    live: PathBuf,
}

impl Edited {
    fn profile(&self) -> PathBuf {
        self.machine.config_dir().join("profiles").join("work.yaml")
    }

    fn elsewhere(&self) -> PathBuf {
        self.machine.root.path().join("live").join("elsewhere")
    }

    /// Where the unit keeps its snapshots.
    fn drive(&self) -> PathBuf {
        self.machine.root.path().join("drive")
    }

    /// Have the unit copy `source`.
    fn back_up(&self, source: &Path) {
        let text = read(&self.profile());
        let (before, unit) = text.split_once("    - name: app\n      source: ").unwrap();
        let (_, after) = unit.split_once('\n').unwrap();
        let source = cfgd_core::to_posix_string(source);
        let text = format!("{before}    - name: app\n      source: {source}\n{after}");
        std::fs::write(self.profile(), text).unwrap();
    }

    /// Apply, whatever becomes of the backup. The file is as cfgd declares it after.
    fn apply(&self) -> String {
        let out = match self.kind {
            #[cfg(target_os = "linux")]
            Edits::RcFile => {
                let printer = cfgd_core::test_helpers::test_printer();
                let cli = cfgd_test_fixtures::cli_for(
                    &self.machine.config_dir(),
                    &self.machine.state_dir(),
                );
                let ran = cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
                    cfgd::cli::apply::run_apply(run, &cfgd_test_fixtures::apply_args())
                });
                format!("{ran:?}")
            }
            _ => said(&self.machine.apply()),
        };
        let held = read(&self.live);
        assert!(held.contains("cfgd"), "{:?}: {held}\n{out}", self.kind);
        out
    }

    /// Whether some snapshot has exactly what the edited file holds now.
    fn is_kept(&self) -> bool {
        self.snapshots().contains(&read(&self.live))
    }

    fn snapshots(&self) -> Vec<String> {
        let mut kept: Vec<String> = std::fs::read_dir(self.drive())
            .unwrap()
            .map(|copy| read(&copy.unwrap().path()))
            .collect();
        kept.sort();
        kept
    }

    fn forget_what_was_written(&self) {
        let store = rusqlite::Connection::open(self.machine.state_dir().join("state.db")).unwrap();
        assert_ne!(store.execute("DELETE FROM written_files", []).unwrap(), 0);
    }
}

/// Run `check` over a file of each kind in [`Edits`], the unit keeping
/// `retention` snapshots of [`Edited::elsewhere`].
fn over_each_edited_file(retention: usize, check: impl Fn(&Edited)) {
    let mut failed = Vec::new();
    for &kind in EVERY_EDIT {
        let machine = Machine::new(&format!("      retention: {retention}\n"));
        let home = machine.root.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let _systemctl =
            cfgd_core::test_helpers::ToolShim::install(cfgd_core::SYSTEMCTL_BIN_ENV, 0, "", "");
        let _home = cfgd_core::with_test_home_guard(&home);
        let live = match kind {
            Edits::Profile => machine.target(),
            Edits::Module => machine.module_target(),
            #[cfg(target_os = "linux")]
            Edits::RcFile => cfgd_core::reconciler::interactive_rc_path(&home),
        };
        let edited = Edited {
            kind,
            machine,
            live,
        };
        let profile = edited.profile();
        let text = read(&profile);
        let copy = "strategy: Copy\n";
        let patch = "strategy: Patch\n        patch:\n          format: yaml\n          ensure:\n            cfgd: 2\n";
        let declared = match kind {
            Edits::Profile => text
                .replace("source: files/app.conf\n        ", "")
                .replace(copy, patch),
            Edits::Module => {
                let module = edited.machine.config_dir().join("modules/tool/module.yaml");
                let declared = read(&module)
                    .replace("source: files/tool.conf\n      ", "")
                    .replace(copy, &patch.replace("\n  ", "\n"));
                std::fs::write(&module, declared).unwrap();
                format!("{text}  modules: [tool]\n")
            }
            #[cfg(target_os = "linux")]
            Edits::RcFile => {
                format!("{text}  env:\n    - name: APP_FIXTURE_COLOR\n      value: green\n")
            }
        };
        let drive = cfgd_core::to_posix_string(edited.drive());
        let named = format!("      destination: {drive}\n      retention:");
        std::fs::write(&profile, declared.replace("      retention:", &named)).unwrap();
        std::fs::write(&edited.live, KEPT).unwrap();
        std::fs::write(edited.elsewhere(), ELSEWHERE).unwrap();
        edited.back_up(&edited.elsewhere());
        let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(&edited)));
        if checked.is_err() {
            failed.push(kind);
        }
    }
    assert_eq!(failed, [], "the panics above say why");
}

/// The unit's newest snapshot is of another file, so nothing but the live file has
/// the user's part of it.
#[test]
#[serial_test::serial]
fn a_file_cfgd_edits_is_copied_once_a_unit_starts_to_back_it_up() {
    for upgraded in [false, true] {
        over_each_edited_file(5, |edited| {
            edited.apply();
            assert_eq!(edited.snapshots(), [ELSEWHERE], "{:?}", edited.kind);
            if upgraded {
                edited.forget_what_was_written();
            }

            edited.back_up(&edited.live);
            let mut copies = vec![ELSEWHERE.to_string(), read(&edited.live)];
            copies.sort();
            for _ in 0..2 {
                let out = edited.apply();
                assert_eq!(
                    edited.snapshots(),
                    copies,
                    "{:?} {upgraded}: {out}",
                    edited.kind
                );
            }
        });
    }
}

/// The snapshot ahead of an apply can fail, and the apply writes all the same.
#[test]
#[serial_test::serial]
fn an_edit_a_failed_snapshot_missed_is_in_the_next_one() {
    over_each_edited_file(5, |edited| {
        edited.back_up(&edited.live);
        edited.apply();
        assert_eq!(edited.snapshots(), [KEPT], "{:?}", edited.kind);

        std::fs::write(&edited.live, CHANGED).unwrap();
        let away = edited.drive().with_extension("away");
        std::fs::rename(edited.drive(), &away).unwrap();
        std::fs::write(edited.drive(), "not a directory\n").unwrap();
        edited.apply();
        std::fs::remove_file(edited.drive()).unwrap();
        std::fs::rename(&away, edited.drive()).unwrap();
        assert_eq!(edited.snapshots(), [KEPT], "{:?}", edited.kind);

        for _ in 0..2 {
            let out = edited.apply();
            assert!(edited.is_kept(), "{:?}: {out}", edited.kind);
            assert_eq!(edited.snapshots().len(), 2, "{:?}: {out}", edited.kind);
        }
    });
}

/// A `preApply` hook runs after the snapshot and before cfgd writes.
#[test]
#[serial_test::serial]
fn what_a_hook_adds_before_cfgd_edits_the_file_is_in_the_next_snapshot() {
    over_each_edited_file(5, |edited| {
        edited.back_up(&edited.live);
        let text = read(&edited.profile());
        let hook = appending_to(&cfgd_core::to_posix_string(&edited.live))
            .replace("postApply", "preApply")
            .replace("- run: ", "- run: |-\n          ")
            .replace(ADDED.trim(), "hooked: 1");
        std::fs::write(edited.profile(), format!("{text}{hook}")).unwrap();
        edited.apply();
        assert_eq!(edited.snapshots(), [KEPT], "{:?}", edited.kind);
        assert!(read(&edited.live).contains("hooked"), "{:?}", edited.kind);

        std::fs::write(edited.profile(), &text).unwrap();
        for _ in 0..2 {
            let out = edited.apply();
            assert!(edited.is_kept(), "{:?}: {out}", edited.kind);
            assert_eq!(edited.snapshots().len(), 2, "{:?}: {out}", edited.kind);
        }
    });
}

/// The snapshot has the user's part, so the file cfgd made of it needs no copy
/// that would push an older one out of `retention`.
#[test]
#[serial_test::serial]
fn applies_over_a_file_cfgd_edited_keep_the_snapshot_of_the_users_version() {
    over_each_edited_file(1, |edited| {
        edited.back_up(&edited.live);
        for yours in [KEPT, CHANGED] {
            std::fs::write(&edited.live, yours).unwrap();
            for _ in 0..3 {
                let out = edited.apply();
                assert_eq!(edited.snapshots(), [yours], "{:?}: {out}", edited.kind);
            }
        }
    });
}

/// The config deploys the whole rc file and adds its line to it, so it can write
/// all of that again and the edit it replaced stays the kept snapshot.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn an_edit_to_an_rc_file_the_profile_deploys_outlives_the_applies_after_it() {
    over_each_edited_file(1, |edited| {
        if edited.kind != Edits::RcFile {
            return;
        }
        let files = "  files:\n    managed:\n";
        let target = cfgd_core::to_posix_string(&edited.live);
        let entry = format!(
            "{files}      - source: files/app.conf\n        target: {target}\n        strategy: Copy\n"
        );
        let text = read(&edited.profile()).replace(files, &entry);
        std::fs::write(edited.profile(), text).unwrap();
        edited.back_up(&edited.live);
        std::fs::remove_file(&edited.live).unwrap();
        edited.apply();

        std::fs::write(&edited.live, YOURS).unwrap();
        for _ in 0..4 {
            let out = edited.apply();
            assert_eq!(edited.snapshots(), [YOURS], "{out}");
        }
        let held = read(&edited.live);
        assert!(held.starts_with(MANAGED) && held != MANAGED, "{held}");
    });
}

/// The same with the file in a directory the config deploys, which it declares by
/// the directory's path.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn an_edit_to_an_rc_file_in_a_deployed_directory_outlives_the_applies_after_it() {
    over_each_edited_file(1, |edited| {
        if edited.kind != Edits::RcFile {
            return;
        }
        let tree = edited.machine.config_dir().join("files").join("tree");
        std::fs::create_dir(&tree).unwrap();
        std::fs::write(tree.join(edited.live.file_name().unwrap()), "whole: cfgd\n").unwrap();
        let files = "  files:\n    managed:\n";
        let target = cfgd_core::to_posix_string(edited.live.parent().unwrap());
        let entry = format!(
            "{files}      - source: files/tree\n        target: {target}\n        strategy: Copy\n"
        );
        let text = read(&edited.profile());
        assert!(text.contains(files), "{text}");
        std::fs::write(edited.profile(), text.replace(files, &entry)).unwrap();
        edited.back_up(&edited.live);
        std::fs::remove_file(&edited.live).unwrap();
        edited.apply();
        assert!(read(&edited.live).contains("whole"));

        std::fs::write(&edited.live, CHANGED).unwrap();
        for _ in 0..4 {
            let out = edited.apply();
            assert_eq!(edited.snapshots(), [CHANGED], "{out}");
        }
        assert!(read(&edited.live).contains("whole"));
    });
}

/// The directory's source does not hold the file, so what is in it besides the
/// patch is its user's alone, whether or not a list of versions was recorded.
#[test]
#[serial_test::serial]
fn a_users_own_file_in_a_deployed_directory_is_in_a_snapshot_when_it_is_patched() {
    let forgotten = [
        "DELETE FROM written_files",
        "UPDATE written_files SET needs_one_of = NULL",
    ];
    for forget in forgotten {
        over_each_edited_file(1, |edited| {
            let tree = edited.machine.config_dir().join("files").join("tree");
            std::fs::create_dir(&tree).unwrap();
            std::fs::write(tree.join("other.conf"), MANAGED).unwrap();
            let files = "  files:\n    managed:\n";
            let target = cfgd_core::to_posix_string(edited.live.parent().unwrap());
            let entry = format!(
                "{files}      - source: files/tree\n        target: {target}\n        strategy: Copy\n"
            );
            let text = read(&edited.profile());
            assert!(text.contains(files), "{text}");
            std::fs::write(edited.profile(), text.replace(files, &entry)).unwrap();
            edited.apply();
            let state = edited.machine.state_dir().join("state.db");
            let store = rusqlite::Connection::open(state).unwrap();
            assert_ne!(store.execute(forget, []).unwrap(), 0);
            drop(store);
            edited.back_up(&edited.live);

            for _ in 0..3 {
                let out = edited.apply();
                assert!(edited.is_kept(), "{:?}: {out}", edited.kind);
                assert_eq!(edited.snapshots().len(), 1, "{:?}: {out}", edited.kind);
            }
        });
    }
}

/// A file cfgd copied and then only patches keeps content the config no longer has.
#[test]
#[serial_test::serial]
fn a_copied_file_whose_entry_became_a_patch_is_in_the_next_snapshot() {
    over_each_edited_file(5, |edited| {
        if edited.kind != Edits::Profile {
            return;
        }
        let patched = read(&edited.profile());
        let (before, rest) = patched.split_once("        strategy: Patch").unwrap();
        let (_, after) = rest.split_once("  backups:\n").unwrap();
        let copied = format!(
            "{before}        source: files/app.conf\n        strategy: Copy\n  backups:\n{after}"
        );
        let source = edited.machine.config_dir().join("files").join("app.conf");
        std::fs::write(source, "cfgd: 2\nonce: 1\n").unwrap();
        std::fs::write(edited.profile(), copied).unwrap();
        edited.apply();
        std::fs::write(edited.profile(), patched).unwrap();
        edited.back_up(&edited.live);

        for _ in 0..2 {
            let out = edited.apply();
            assert!(edited.is_kept(), "{out}");
            assert_eq!(edited.snapshots().len(), 2, "{out}");
        }
    });
}

/// A hash lets whoever reads it check a guess at the secret, so the recorded one
/// stays in a store its owner alone can read and out of everything cfgd prints.
#[test]
fn the_hash_of_a_secret_is_printed_nowhere_and_stored_for_the_owner_alone() {
    for (backend, source) in SECRET_ROUTES {
        let machine = Machine::deploying_a_secret(backend, source);
        let hash = cfgd_core::sha256_hex(SECRET.as_bytes());
        let applied = machine.apply_json().0;
        assert!(applied.status.success(), "{}", said(&applied));

        // Read ahead of any open by this test, which would hide a store left open.
        assert!(only_its_owner_reads(&machine.state_dir().join("state.db")));

        for args in PRINTING {
            let out = machine.cfgd(args);
            assert!(!said(&out).contains(&hash), "{args:?}: {}", said(&out));
        }
        assert!(!said(&applied).contains(&hash), "{}", said(&applied));

        let status = machine.cfgd(&["-o", "json", "status"]);
        let payload: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
        let rows = payload["managedResources"].as_array().unwrap();
        let row = rows
            .iter()
            .find(|row| row["resourceType"] == "secret")
            .unwrap_or_else(|| panic!("{payload}"));
        assert!(row["lastHash"].is_null(), "{row}");

        let recorded = cfgd_core::state::StateStore::open_in_dir(&machine.state_dir())
            .unwrap()
            .managed_resources()
            .unwrap()
            .into_iter()
            .find(|row| row.resource_type == "secret")
            .unwrap();
        assert_eq!(recorded.last_hash, Some(hash), "{}", recorded.resource_id);
    }
}

/// The directory lets every user read what is made in it.
#[test]
fn a_new_secret_file_is_readable_by_its_owner_alone() {
    for (backend, source) in SECRET_ROUTES {
        let machine = Machine::deploying_a_secret(backend, source);
        let_every_user_read(machine.target().parent().unwrap());

        let out = machine.apply();

        assert!(out.status.success(), "{}", said(&out));
        assert!(only_its_owner_reads(&machine.target()), "{}", said(&out));
    }
}

/// Another name for the store is what keeps cfgd from restricting it.
#[test]
fn a_store_others_can_read_is_given_no_hash_of_a_secret() {
    let recorded = |machine: &Machine| {
        cfgd_core::state::StateStore::open_read_only(&machine.state_dir().join("state.db"))
            .unwrap()
            .managed_resources()
            .unwrap()
            .into_iter()
            .find(|row| row.resource_type == "secret")
            .unwrap()
            .last_hash
    };
    for (backend, source) in SECRET_ROUTES {
        let machine = Machine::deploying_a_secret(backend, source);
        assert!(machine.apply().status.success());
        assert!(recorded(&machine).is_some());
        let db = machine.state_dir().join("state.db");
        let_every_user_read(&db);
        std::fs::hard_link(&db, machine.root.path().join("second")).unwrap();

        let out = machine.apply();

        assert!(out.status.success(), "{}", said(&out));
        assert_eq!(recorded(&machine), None, "{}", said(&out));
        assert!(
            said(&out).contains("Other users may be able to read"),
            "{}",
            said(&out)
        );
    }
}

/// An elevated run opens another user's private store and writes a file that is
/// neither's, so whoever owns the store could check a guess at the secret.
#[cfg(unix)]
#[test]
fn a_store_whose_owner_does_not_own_the_secret_file_says_why_it_holds_no_hash_as_root() {
    if !cfgd_core::is_root() {
        return;
    }
    // No account has this number, so a message shows it as it is.
    let someone_else = 424_242;
    let machine = Machine::deploying_a_secret("sops", "files/app.enc");
    let profile = machine.config_dir().join("profiles").join("work.yaml");
    let target = cfgd_core::to_posix_string(machine.target());
    let files = machine.config_dir().join("files");
    std::fs::copy(files.join("app.enc"), files.join("second.enc")).unwrap();
    let second = format!("  secrets:\n    - source: files/second.enc\n      target: {target}.2\n");
    std::fs::write(&profile, read(&profile).replace("  secrets:\n", &second)).unwrap();
    assert!(machine.apply().status.success());
    let db = machine.state_dir().join("state.db");
    std::os::unix::fs::chown(&db, Some(someone_else), None).unwrap();

    let out = machine.apply();

    assert!(out.status.success(), "{}", said(&out));
    let secrets: Vec<_> = cfgd_core::state::StateStore::open_read_only(&db)
        .unwrap()
        .managed_resources()
        .unwrap()
        .into_iter()
        .filter(|row| row.resource_type == "secret")
        .collect();
    assert_eq!(secrets.len(), 2, "{secrets:?}");
    assert!(
        secrets.iter().all(|row| row.last_hash.is_none()),
        "{secrets:?}"
    );
    let one_line = said(&out).split_whitespace().collect::<Vec<_>>().join(" ");
    let db = cfgd_core::to_posix_string(&db);
    let warning = format!(
        "No hash of a secret is recorded in {db}: it belongs to user {someone_else}, and {target}.2 belongs to root"
    );
    assert_eq!(one_line.matches(&warning).count(), 1, "{one_line}");
    assert_eq!(
        one_line.matches("hash of a secret").count(),
        1,
        "{one_line}"
    );
}

/// What [`appending_to`] adds, with the line ending of the shell's own `echo`.
const ADDED: &str = if cfg!(windows) {
    "added by a hook\r\n"
} else {
    "added by a hook\n"
};

/// A `postApply` hook that adds a line to `path`, in the block a profile and a
/// module both declare it in, written for the shell an inline hook gets here.
fn appending_to(path: &str) -> String {
    let line = ADDED.trim();
    let run = if cfg!(windows) {
        // `cmd` echoes quotes and a space ahead of the redirection as they stand.
        format!("echo {line}>> \"{path}\"")
    } else {
        format!("echo '{line}' >> '{path}'")
    };
    format!("  scripts:\n    postApply:\n      - run: {run}\n")
}

/// The unit holds a snapshot before the hook runs, because cfgd compares a file
/// with what it wrote only once there is one.
fn the_hooks_line_is_in_the_second_applys_snapshot(machine: &Machine, deployed: &str) {
    std::fs::write(machine.target(), YOURS).unwrap();
    for snapshot in [YOURS.to_string(), format!("{deployed}{ADDED}")] {
        let out = machine.apply();
        assert!(out.status.success(), "{}", said(&out));
        assert_eq!(read(&machine.target()), format!("{deployed}{ADDED}"));
        assert_eq!(machine.snapshots(), [snapshot], "{}", said(&out));
    }
}

/// The apply that wrote the file is still running when the hook edits it, so the
/// next one has to tell the edit from what cfgd wrote.
#[test]
fn what_a_hook_adds_to_a_file_the_apply_wrote_is_in_the_next_snapshot() {
    let hook = format!("      retention: 1\n{}", appending_to("{target}"));
    the_hooks_line_is_in_the_second_applys_snapshot(&Machine::new(&hook), MANAGED);
}

#[test]
fn what_a_hook_adds_to_a_secrets_file_the_apply_wrote_is_in_the_next_snapshot() {
    for (backend, source) in SECRET_ROUTES {
        let machine = Machine::deploying_a_secret(backend, source);
        let profile = machine.config_dir().join("profiles").join("work.yaml");
        let hook = appending_to(&cfgd_core::to_posix_string(machine.target()));
        std::fs::write(&profile, read(&profile) + &hook).unwrap();
        the_hooks_line_is_in_the_second_applys_snapshot(&machine, SECRET);
    }
}

#[test]
fn what_a_hook_adds_to_a_modules_file_the_apply_wrote_is_in_the_next_snapshot() {
    let machine = backing_up_the_module_target();
    let module = machine.config_dir().join("modules/tool/module.yaml");
    let hook = appending_to(&cfgd_core::to_posix_string(machine.module_target()));
    std::fs::write(&module, read(&module) + &hook).unwrap();
    for _ in 0..2 {
        let args = ["apply", "--yes", "--on-conflict", "overwrite", "--module"];
        let out = machine.cfgd(&[&args[..], &["tool"]].concat());
        assert!(out.status.success(), "{}", said(&out));
    }
    assert_eq!(
        machine.snapshots(),
        [format!("a tool\n{ADDED}"), YOURS.to_string()]
    );
}

/// The profile deploys a directory as a copy, and the unit backs that copy up.
#[test]
fn a_copied_directory_is_snapshotted_for_an_edit_in_it_and_not_as_cfgd_left_it() {
    let machine = Machine::new("");
    let config = machine.config_dir();
    std::fs::create_dir_all(config.join("files/tree/inner")).unwrap();
    std::fs::write(config.join("files/tree/inner").join("a.conf"), MANAGED).unwrap();
    let live = machine.root.path().join("live").join("tree");
    let profile = config.join("profiles").join("work.yaml");
    let text = read(&profile)
        .replace("files/app.conf", "files/tree")
        .replace(
            &cfgd_core::to_posix_string(machine.target()),
            &cfgd_core::to_posix_string(&live),
        );
    std::fs::write(&profile, &text).unwrap();
    let kept = || {
        let dir = machine.state_dir().join("backups").join("app");
        std::fs::read_dir(dir).map_or(Vec::new(), |entries| {
            entries
                .map(|e| read(&e.unwrap().path().join("inner").join("a.conf")))
                .collect()
        })
    };
    let deployed = live.join("inner").join("a.conf");
    std::fs::create_dir_all(live.join("inner")).unwrap();
    std::fs::write(&deployed, YOURS).unwrap();
    for _ in 0..3 {
        let out = machine.apply();
        assert!(out.status.success(), "{}", said(&out));
        assert_eq!(read(&deployed), MANAGED);
        assert_eq!(kept(), [YOURS], "{}", said(&out));
    }

    let hook = appending_to(&cfgd_core::to_posix_string(&deployed));
    std::fs::write(&profile, text + &hook).unwrap();
    std::fs::write(&deployed, "again\n").unwrap();
    for _ in 0..2 {
        let out = machine.apply();
        assert!(out.status.success(), "{}", said(&out));
    }
    assert!(
        kept().contains(&format!("{MANAGED}{ADDED}")),
        "{:?}",
        kept()
    );
}

/// Two declarations of one file: the later write is what cfgd left there.
#[test]
fn a_file_two_secrets_are_written_to_is_as_cfgd_left_it_after_the_later_one() {
    let machine = Machine::deploying_a_secret("sops", "files/app.enc");
    cfgd_core::test_helpers::write_tool_shim(
        &machine.root.path().join("tools"),
        "op",
        &[cfgd_core::test_helpers::ShimArm::always("another", "", 0)],
    );
    let profile = machine.config_dir().join("profiles").join("work.yaml");
    let target = cfgd_core::to_posix_string(machine.target());
    let second =
        format!("  secrets:\n    - source: 1password://Work/App/token\n      target: {target}\n");
    let text = read(&profile).replacen("  secrets:\n", &second, 1);
    std::fs::write(&profile, text).unwrap();
    std::fs::write(machine.target(), YOURS).unwrap();

    for _ in 0..3 {
        let out = machine.apply();
        assert!(out.status.success(), "{}", said(&out));
        assert_eq!(read(&machine.target()), SECRET, "{}", said(&out));
        assert_eq!(machine.snapshots(), [YOURS], "{}", said(&out));
    }
}

/// A profile file is a template for a secret reference, so its hash is as good as
/// a secret's own; the hash of a file that names no secret stays in the payload.
#[test]
fn the_hash_of_a_file_a_secret_was_resolved_into_is_printed_nowhere() {
    let machine = Machine::deploying_a_secret("sops", "files/app.enc");
    let config = machine.config_dir();
    let plain = machine.root.path().join("live").join("plain.conf");
    std::fs::write(config.join("files").join("plain.conf"), MANAGED).unwrap();
    let referring = |reference: &str| {
        std::fs::write(
            config.join("files").join("app.conf"),
            format!("before\n${{secret:{reference}}}\n"),
        )
        .unwrap();
    };
    let profile = config.join("profiles").join("work.yaml");
    let target = cfgd_core::to_posix_string(machine.target());
    let secret = format!("  secrets:\n    - source: files/app.enc\n      target: {target}\n");
    let files = format!(
        "  files:\n    managed:\n      - source: files/app.conf\n        target: {target}\n        strategy: Copy\n      - source: files/plain.conf\n        target: {}\n        strategy: Copy\n",
        cfgd_core::to_posix_string(&plain)
    );
    let text = read(&profile);
    assert!(text.contains(&secret), "{text}");
    std::fs::write(&profile, text.replace(&secret, &files)).unwrap();
    let hash = cfgd_core::sha256_hex(format!("before\n{SECRET}\n").as_bytes());

    for reference in ["files/app.enc", "1password://Work/App/token"] {
        referring(reference);
        std::fs::remove_file(machine.target()).ok();
        let applied = machine.apply_json().0;
        assert!(applied.status.success(), "{}", said(&applied));
        assert_eq!(read(&machine.target()), format!("before\n{SECRET}\n"));
        for args in PRINTING {
            let out = machine.cfgd(args);
            assert!(!said(&out).contains(&hash), "{args:?}: {}", said(&out));
        }
        assert!(!said(&applied).contains(&hash), "{}", said(&applied));

        let status = machine.cfgd(&["-o", "json", "status"]);
        let payload: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
        let printed = |path: &Path| {
            let id = cfgd_core::to_posix_string(path);
            let rows = payload["managedResources"].as_array().unwrap();
            let row = rows.iter().find(|row| row["resourceId"] == id.as_str());
            row.unwrap_or_else(|| panic!("{payload}"))["lastHash"].clone()
        };
        assert!(printed(&machine.target()).is_null(), "{payload}");
        assert_eq!(printed(&plain), cfgd_core::sha256_hex(MANAGED.as_bytes()));
    }

    // Once it names no secret, its hash is any other file's.
    std::fs::write(config.join("files").join("app.conf"), YOURS).unwrap();
    assert!(machine.apply().status.success());
    let status = machine.cfgd(&["-o", "json", "status"]);
    assert!(
        said(&status).contains(&cfgd_core::sha256_hex(YOURS.as_bytes())),
        "{}",
        said(&status)
    );
}

/// A store an earlier version wrote says nothing about which files a secret went
/// into. A file the next apply finds as declared settles it with no write.
#[test]
fn a_file_recorded_before_an_upgrade_prints_its_hash_once_an_apply_finds_it_as_declared() {
    let machine = Machine::deploying_a_secret("sops", "files/app.enc");
    let config = machine.config_dir();
    let live = machine.root.path().join("live");
    let [plain, rendered, patched] =
        ["plain.conf", "rendered.conf", "patched.json"].map(|name| live.join(name));
    let files = config.join("files");
    std::fs::write(files.join("plain.conf"), MANAGED).unwrap();
    std::fs::write(files.join("rendered.conf.tera"), "workers {{ 1 + 1 }}\n").unwrap();
    std::fs::write(files.join("app.conf"), "${secret:files/app.enc}\n").unwrap();
    std::fs::write(&patched, "{\n  \"yours\": 1\n}\n").unwrap();
    let [target, plain_at, rendered_at, patched_at] =
        [&machine.target(), &plain, &rendered, &patched].map(cfgd_core::to_posix_string);
    let secret = format!("  secrets:\n    - source: files/app.enc\n      target: {target}\n");
    let managed = format!(
        "  files:\n    managed:\n      - source: files/app.conf\n        target: {target}\n        strategy: Copy\n      - source: files/plain.conf\n        target: {plain_at}\n        strategy: Copy\n      - source: files/rendered.conf.tera\n        target: {rendered_at}\n        strategy: Template\n      - target: {patched_at}\n        strategy: Patch\n        patch:\n          ensure:\n            cfgd: 2\n"
    );
    let profile = config.join("profiles").join("work.yaml");
    let text = read(&profile);
    assert!(text.contains(&secret), "{text}");
    std::fs::write(&profile, text.replace(&secret, &managed)).unwrap();
    let out = machine.apply();
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(read(&rendered), "workers 2\n");

    let printed = |path: &Path| {
        let status = machine.cfgd(&["-o", "json", "status"]);
        let payload: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
        let id = cfgd_core::to_posix_string(path);
        let rows = payload["managedResources"].as_array().unwrap();
        let row = rows.iter().find(|row| row["resourceId"] == id.as_str());
        row.unwrap_or_else(|| panic!("{payload}"))["lastHash"].clone()
    };
    let changed = |path: &Path| std::fs::metadata(path).unwrap().modified().unwrap();
    let free = [&plain, &rendered, &patched];
    for earlier in [
        "UPDATE written_files SET holds_secret = NULL",
        "DELETE FROM written_files",
    ] {
        let store = rusqlite::Connection::open(machine.state_dir().join("state.db")).unwrap();
        assert_ne!(store.execute(earlier, []).unwrap(), 0);
        drop(store);
        for path in free {
            assert!(printed(path).is_null(), "{earlier}: {}", path.display());
        }
        let before = free.map(|path| changed(path));
        let out = machine.apply();
        assert!(out.status.success(), "{}", said(&out));
        assert_eq!(free.map(|path| changed(path)), before, "{}", said(&out));
        for path in free {
            let held = cfgd_core::sha256_hex(read(path).as_bytes());
            assert_eq!(printed(path), held, "{earlier}: {}", path.display());
        }
        assert!(printed(&machine.target()).is_null(), "{earlier}");
    }
}

/// The rest of a patched file can still hold a secret a template put there, and
/// the template can be the one a parent profile declares for the same file.
#[test]
fn a_patched_file_whose_template_names_a_secret_keeps_its_hash_unprinted_after_an_upgrade() {
    let machine = Machine::deploying_a_secret("sops", "files/app.enc");
    let config = machine.config_dir();
    let target = cfgd_core::to_posix_string(machine.target());
    std::fs::write(
        config.join("files").join("app.conf"),
        "{\"token\": \"${secret:files/app.enc}\"}\n",
    )
    .unwrap();
    let profiles = config.join("profiles");
    let work = profiles.join("work.yaml");
    let secret = format!("  secrets:\n    - source: files/app.enc\n      target: {target}\n");
    let template = format!(
        "  files:\n    managed:\n      - source: files/app.conf\n        target: {target}\n        strategy: Copy\n"
    );
    let patch = format!(
        "  inherits: [base]\n  files:\n    managed:\n      - target: {target}\n        strategy: Patch\n        patch:\n          format: json\n          ensure:\n            cfgd: 2\n"
    );
    let text = read(&work);
    assert!(text.contains(&secret), "{text}");
    std::fs::write(&work, text.replace(&secret, &template)).unwrap();
    assert!(machine.apply().status.success());
    assert!(read(&machine.target()).contains("hunter2"));
    std::fs::write(
        profiles.join("base.yaml"),
        format!("apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec:\n{template}"),
    )
    .unwrap();
    std::fs::write(&work, text.replace(&secret, &patch)).unwrap();
    let out = machine.apply();
    assert!(out.status.success(), "{}", said(&out));
    let patched = read(&machine.target());
    assert!(
        patched.contains("hunter2") && patched.contains("cfgd"),
        "{patched}"
    );
    let store = rusqlite::Connection::open(machine.state_dir().join("state.db")).unwrap();
    assert_ne!(store.execute("DELETE FROM written_files", []).unwrap(), 0);
    drop(store);

    for _ in 0..2 {
        let out = machine.apply();
        assert!(out.status.success(), "{}", said(&out));
        let status = machine.cfgd(&["-o", "json", "status"]);
        let payload: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
        let rows = payload["managedResources"].as_array().unwrap();
        let row = rows.iter().find(|row| row["resourceId"] == target.as_str());
        assert!(row.unwrap()["lastHash"].is_null(), "{payload}");
    }
}

#[test]
fn an_apply_that_finds_what_cfgd_wrote_takes_no_snapshot_and_a_hand_run_does() {
    let machine = Machine::new("");
    std::fs::write(machine.target(), YOURS).unwrap();
    machine.apply();

    let (out, payload) = machine.apply_json();

    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(payload["backups"][0]["status"], "unchanged", "{payload}");
    assert_eq!(machine.snapshots(), [YOURS], "{}", said(&out));

    let by_hand = machine.cfgd(&["backup", "run", "app"]);
    assert!(by_hand.status.success(), "{}", said(&by_hand));
    assert_eq!(machine.snapshots(), [MANAGED, YOURS], "{}", said(&by_hand));
}

#[test]
fn applies_that_find_the_same_bytes_take_no_snapshot_and_prune_nothing() {
    let machine = Machine::new(&format!("{NOTES}      retention: 2\n"));
    std::fs::write(machine.notes(), "first draft\n").unwrap();
    machine.apply();
    std::fs::write(machine.notes(), YOURS).unwrap();
    let by_hand = machine.cfgd(&["backup", "run", "notes"]);
    assert!(by_hand.status.success(), "{}", said(&by_hand));

    for _ in 0..3 {
        let (out, payload) = machine.apply_json();
        assert!(out.status.success(), "{}", said(&out));
        let run = &payload["backups"][1];
        assert_eq!(run["name"], "notes", "{payload}");
        assert_eq!(run["status"], "unchanged", "{payload}");
        assert_eq!(run["clean"], true, "{payload}");
        assert!(run.get("destinationPath").is_none(), "{payload}");
    }

    assert_eq!(machine.snapshots_of("notes"), ["first draft\n", YOURS]);
    let recorded = cfgd_core::state::StateStore::open_in_dir(&machine.state_dir())
        .unwrap()
        .backup_runs("notes")
        .unwrap();
    assert_eq!(recorded.len(), 3, "one row for all the unchanged runs");

    let again = machine.cfgd(&["backup", "run", "notes"]);
    assert!(again.status.success(), "{}", said(&again));
    assert!(
        said(&again).contains("unchanged since the newest snapshot"),
        "{}",
        said(&again)
    );
    assert_eq!(machine.snapshots_of("notes"), ["first draft\n", YOURS]);
}

#[test]
fn an_edit_backed_up_by_hand_restores_after_three_applies_at_a_retention_of_one() {
    let machine = Machine::new(&format!("{NOTES}      retention: 1\n"));
    std::fs::write(machine.notes(), YOURS).unwrap();
    machine.cfgd(&["backup", "run", "notes"]);
    let taken = machine.cfgd(&["-o", "json", "backup", "list", "notes", "--snapshots"]);

    for _ in 0..3 {
        let out = machine.apply();
        assert!(out.status.success(), "{}", said(&out));
    }

    let kept = machine.cfgd(&["-o", "json", "backup", "list", "notes", "--snapshots"]);
    assert_eq!(kept.stdout, taken.stdout, "the same one snapshot is kept");
    std::fs::write(machine.notes(), "spoiled\n").unwrap();
    let out = machine.cfgd(&["backup", "restore", "notes", "--yes"]);
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(read(&machine.notes()), YOURS, "{}", said(&out));
}

#[test]
fn a_change_between_applies_is_snapshotted() {
    let machine = Machine::new(NOTES);
    for draft in ["one\n", "two\n"] {
        std::fs::write(machine.notes(), draft).unwrap();
        let out = machine.apply();
        assert!(out.status.success(), "{}", said(&out));
    }
    assert_eq!(machine.snapshots_of("notes"), ["one\n", "two\n"]);
}

#[test]
fn an_apply_that_creates_the_source_has_nothing_to_back_up_and_succeeds() {
    let machine = Machine::new("");

    let (out, payload) = machine.apply_json();

    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(read(&machine.target()), MANAGED, "{}", said(&out));
    assert_eq!(payload["status"], "success", "{payload}");
    assert_eq!(
        payload["backups"][0]["status"], "sourceMissing",
        "{payload}"
    );
    assert_eq!(payload["backups"][0]["clean"], true, "{payload}");
    assert!(machine.snapshots().is_empty(), "{}", said(&out));

    let out = machine.apply();
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(machine.snapshots(), [MANAGED], "{}", said(&out));
}

#[test]
fn a_missing_source_is_named_on_the_apply_and_fails_a_run_asked_for_by_name() {
    let machine = Machine::new(NOTES);

    let out = machine.apply();
    assert!(out.status.success(), "{}", said(&out));
    assert!(
        said(&out).contains("nothing to back up") && said(&out).contains("app.conf.notes"),
        "{}",
        said(&out)
    );

    let by_hand = machine.cfgd(&["backup", "run", "notes"]);
    assert!(!by_hand.status.success(), "{}", said(&by_hand));
    assert!(
        said(&by_hand).contains("source does not exist"),
        "{}",
        said(&by_hand)
    );
}

#[cfg(unix)]
#[test]
fn a_source_that_exists_and_cannot_be_read_leaves_the_apply_partial() {
    let machine = Machine::new(NOTES);
    std::os::unix::fs::symlink(machine.root.path().join("gone"), machine.notes()).unwrap();

    let out = machine.apply();

    assert_eq!(out.status.code(), Some(7), "{}", said(&out));
}

#[cfg(unix)]
#[test]
fn a_pre_backup_hook_may_create_a_missing_source_and_may_fail_when_there_is_none() {
    let machine = Machine::new(&format!(
        "{NOTES}      preBackup:\n        - echo dumped > '{{target}}.notes'\n"
    ));
    let out = machine.apply();
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(machine.snapshots_of("notes"), ["dumped\n"]);

    let machine = Machine::new(&format!(
        "{NOTES}      preBackup:\n        - exit 1\n      postBackup:\n        - exit 1\n"
    ));
    let (out, payload) = machine.apply_json();
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(
        payload["backups"][1]["status"], "sourceMissing",
        "{payload}"
    );
}

/// The edit is kept while no more than `retention` snapshots of other content
/// follow it, whichever command took them.
#[test]
fn an_edit_survives_a_hand_run_and_the_apply_after_it_at_a_retention_of_one() {
    let machine = Machine::new("      retention: 1\n");
    std::fs::write(machine.target(), "before cfgd\n").unwrap();
    machine.apply();
    std::fs::write(machine.target(), YOURS).unwrap();
    machine.cfgd(&["backup", "run", "app"]);

    let out = machine.apply();

    assert_eq!(read(&machine.target()), MANAGED, "{}", said(&out));
    assert_eq!(machine.snapshots(), [YOURS], "{}", said(&out));
}

/// The hook copies the file it sees, so the copy shows what the file held when
/// the hook ran.
#[cfg(unix)]
#[test]
fn a_failing_pre_backup_hook_runs_before_the_write_and_the_apply_goes_on() {
    let root = tempfile::tempdir().unwrap();
    let seen = root.path().join("seen");
    let machine = Machine::new(&format!(
        "      preBackup:\n        - cp '{{target}}' '{}'; exit 1\n",
        seen.display()
    ));
    std::fs::write(machine.target(), YOURS).unwrap();

    let out = machine.cfgd(&["-o", "json", "apply", "--yes", "--on-conflict", "overwrite"]);

    assert_eq!(out.status.code(), Some(7), "{}", said(&out));
    assert_eq!(read(&seen), YOURS, "{}", said(&out));
    assert!(machine.snapshots().is_empty(), "{}", said(&out));
    assert_eq!(read(&machine.target()), MANAGED, "{}", said(&out));
    let payload: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(payload["status"], "partial", "{payload}");
    assert_eq!(payload["backups"][0]["clean"], false, "{payload}");
    let recorded = cfgd_core::state::StateStore::open_in_dir(&machine.state_dir())
        .unwrap()
        .last_apply()
        .unwrap()
        .expect("the apply is recorded");
    assert_eq!(recorded.status, cfgd_core::state::ApplyStatus::Partial);
}

#[test]
fn an_apply_of_a_saved_plan_backs_up_before_it_writes() {
    let machine = Machine::new("");
    std::fs::write(machine.target(), YOURS).unwrap();
    let planned = machine.cfgd(&["-o", "json", "plan"]);
    assert!(planned.status.success(), "{}", said(&planned));
    let plan = machine.root.path().join("plan.json");
    std::fs::write(&plan, &planned.stdout).unwrap();
    assert!(machine.snapshots().is_empty(), "a plan backs up nothing");

    let out = machine.cfgd(&[
        "apply",
        "--yes",
        "--on-conflict",
        "overwrite",
        "--plan",
        plan.to_str().unwrap(),
    ]);

    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(read(&machine.target()), MANAGED, "{}", said(&out));
    assert_eq!(machine.snapshots(), [YOURS], "{}", said(&out));
}

#[test]
fn a_module_apply_with_the_profile_backs_up_before_it_writes() {
    let machine = Machine::new("");
    std::fs::write(machine.target(), YOURS).unwrap();

    let out = machine.cfgd(&[
        "apply",
        "--yes",
        "--on-conflict",
        "overwrite",
        "--module",
        "tool",
        "--with-profile",
    ]);
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(read(&machine.target()), MANAGED, "{}", said(&out));
    assert_eq!(machine.snapshots(), [YOURS], "{}", said(&out));
}

/// The backup here copies the file the module deploys, so the snapshot holds
/// what the module replaced only when it was taken first.
fn backing_up_the_module_target() -> Machine {
    let machine = Machine::new("");
    let profile = machine.config_dir().join("profiles").join("work.yaml");
    let text = read(&profile).replace(
        &format!(
            "- name: app\n      source: {}",
            cfgd_core::to_posix_string(machine.target())
        ),
        &format!(
            "- name: app\n      source: {}",
            cfgd_core::to_posix_string(machine.module_target())
        ),
    );
    std::fs::write(&profile, text).unwrap();
    std::fs::write(machine.module_target(), YOURS).unwrap();
    machine
}

#[test]
fn a_module_applied_alone_takes_the_profiles_backups_first() {
    let machine = backing_up_the_module_target();
    let alone = ["--module", "tool"];

    let preview = machine.cfgd(&[&["plan"][..], &alone].concat());
    assert!(preview.status.success(), "{}", said(&preview));
    assert!(
        said(&preview).contains("Backups (run on apply)"),
        "{}",
        said(&preview)
    );
    assert!(machine.snapshots().is_empty(), "a plan backs up nothing");

    let out = machine.cfgd(
        &[
            &["apply", "--yes", "--on-conflict", "overwrite"][..],
            &alone,
        ]
        .concat(),
    );
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(read(&machine.module_target()), "a tool\n", "{}", said(&out));
    assert_eq!(machine.snapshots(), [YOURS], "{}", said(&out));
    assert!(
        !machine.target().exists(),
        "the profile's own files stay out of the run"
    );
}

#[test]
fn a_module_created_and_applied_takes_the_profiles_backups_first() {
    let machine = Machine::new("");
    std::fs::write(machine.target(), YOURS).unwrap();
    let source = machine.root.path().join("extra.conf");
    std::fs::write(&source, "extra\n").unwrap();
    let deployed = machine.root.path().join("live").join("extra.conf");

    let out = machine.cfgd(&[
        "module",
        "create",
        "extra",
        "--file",
        &format!(
            "{}:{}",
            cfgd_core::to_posix_string(&source),
            cfgd_core::to_posix_string(&deployed)
        ),
        "--apply",
        "--yes",
    ]);

    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(read(&deployed), "extra\n", "{}", said(&out));
    assert_eq!(machine.snapshots(), [YOURS], "{}", said(&out));
}

#[test]
fn an_init_that_applies_one_module_takes_the_profiles_backups_first() {
    let machine = backing_up_the_module_target();
    let init = |answer: &str| {
        cfgd_bin()
            .unwrap()
            .args(["init", "--from"])
            .arg(machine.config_dir())
            .args(["--apply-module", "tool", "--on-conflict", "overwrite"])
            .arg(answer)
            .arg("--state-dir")
            .arg(machine.state_dir())
            .output()
            .expect("run cfgd init")
    };

    let preview = init("--dry-run");
    assert!(preview.status.success(), "{}", said(&preview));
    assert!(
        said(&preview).contains("Backups (run on apply)"),
        "{}",
        said(&preview)
    );
    assert!(machine.snapshots().is_empty(), "a preview backs up nothing");

    let out = init("--yes");
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(read(&machine.module_target()), "a tool\n");
    assert_eq!(machine.snapshots(), [YOURS], "{}", said(&out));
}

/// A module applied alone needs no profile. One that is selected and does not
/// load is named, since its backups are the ones the run goes without.
#[test]
fn a_module_applied_alone_goes_ahead_without_a_profile_that_loads() {
    const WARNING: &str = "No backup runs before this run";
    let config = |machine: &Machine| machine.config_dir().join("cfgd.yaml");

    let machine = backing_up_the_module_target();
    let text = read(&config(&machine)).replace("  profile: work\n", "  modules: {}\n");
    std::fs::write(config(&machine), text).unwrap();
    let args = [
        "apply",
        "--yes",
        "--on-conflict",
        "overwrite",
        "--module",
        "tool",
    ];
    let out = machine.cfgd(&args);
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(read(&machine.module_target()), "a tool\n");
    assert!(machine.snapshots().is_empty(), "{}", said(&out));
    assert!(!said(&out).contains(WARNING), "{}", said(&out));

    let machine = backing_up_the_module_target();
    let text = read(&config(&machine)).replace("profile: work", "profile: gone");
    std::fs::write(config(&machine), text).unwrap();
    let out = machine.cfgd(&args);
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(read(&machine.module_target()), "a tool\n");
    assert!(said(&out).contains(WARNING), "{}", said(&out));
    assert!(said(&out).contains("gone"), "{}", said(&out));
}

/// `backup run` fails on a source that is not there; the other units it was
/// asked for still run.
#[test]
fn a_backup_run_reports_a_missing_source_and_backs_up_the_rest() {
    let machine = Machine::new(NOTES);
    std::fs::write(machine.target(), YOURS).unwrap();

    let out = machine.cfgd(&["backup", "run", "notes"]);
    assert!(!out.status.success(), "{}", said(&out));
    assert!(
        said(&out).contains("app.conf.notes"),
        "the missing source is named: {}",
        said(&out)
    );
    assert!(machine.snapshots_of("notes").is_empty(), "{}", said(&out));
    assert!(machine.snapshots().is_empty(), "only `notes` was asked for");

    let out = machine.cfgd(&["-o", "json", "backup", "run"]);
    assert!(!out.status.success(), "{}", said(&out));
    assert_eq!(machine.snapshots(), [YOURS], "{}", said(&out));
    let payload: serde_json::Value =
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", said(&out)));
    let clean = |name: &str| {
        payload
            .as_array()
            .and_then(|units| units.iter().find(|unit| unit["name"] == name))
            .unwrap_or_else(|| panic!("{name}: {payload}"))["clean"]
            .clone()
    };
    assert_eq!(clean("app"), true, "{payload}");
    assert_eq!(clean("notes"), false, "{payload}");
}

#[test]
fn an_init_that_applies_backs_up_before_it_writes() {
    let init = |answer: &str| {
        let machine = Machine::new("");
        std::fs::write(machine.target(), YOURS).unwrap();
        let out = cfgd_bin()
            .unwrap()
            .args(["init", "--from"])
            .arg(machine.config_dir())
            .args(["--apply-profile", "work", "--on-conflict", "overwrite"])
            .arg(answer)
            .arg("--state-dir")
            .arg(machine.state_dir())
            .output()
            .expect("run cfgd init");
        (machine, out)
    };

    let (machine, preview) = init("--dry-run");
    assert!(preview.status.success(), "{}", said(&preview));
    assert!(
        said(&preview).contains("Backups (run on apply)"),
        "{}",
        said(&preview)
    );
    assert!(machine.snapshots().is_empty(), "a preview backs up nothing");

    let (machine, out) = init("--yes");
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(read(&machine.target()), MANAGED, "{}", said(&out));
    assert_eq!(machine.snapshots(), [YOURS], "{}", said(&out));
}

/// The profile's `onChange` hook runs after the plan and ends the apply on its
/// own error, by which time the snapshot is on disk.
#[test]
fn an_apply_that_ends_on_an_error_still_reports_its_backups() {
    const FAILING_HOOK: &str =
        "  scripts:\n    onChange:\n      - run: exit 3\n        continueOnError: false\n";
    for verb in ["apply", "init"] {
        let machine = Machine::new(FAILING_HOOK);
        std::fs::write(machine.target(), YOURS).unwrap();

        let out = if verb == "apply" {
            machine.cfgd(&["-o", "json", "apply", "--yes", "--on-conflict", "overwrite"])
        } else {
            cfgd_bin()
                .unwrap()
                .args(["-o", "json", "init", "--from"])
                .arg(machine.config_dir())
                .args(["--apply-profile", "work", "--on-conflict", "overwrite"])
                .arg("--yes")
                .arg("--state-dir")
                .arg(machine.state_dir())
                .output()
                .expect("run cfgd init")
        };

        assert!(!out.status.success(), "{verb}: {}", said(&out));
        assert_eq!(read(&machine.target()), MANAGED, "{verb}: {}", said(&out));
        assert_eq!(machine.snapshots(), [YOURS], "{verb}: {}", said(&out));
        let payload: serde_json::Value =
            serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", said(&out)));
        assert!(payload["error"].is_string(), "{verb}: {payload}");
        assert!(payload["message"].is_string(), "{verb}: {payload}");
        assert_eq!(payload["backups"][0]["name"], "app", "{verb}: {payload}");
        assert_eq!(payload["backups"][0]["clean"], true, "{verb}: {payload}");
    }
}

#[test]
fn a_run_that_does_not_go_ahead_takes_no_snapshot() {
    let machine = Machine::new("");
    std::fs::write(machine.target(), YOURS).unwrap();

    let preview = machine.cfgd(&["apply", "--dry-run"]);
    assert!(preview.status.success(), "{}", said(&preview));
    assert!(machine.snapshots().is_empty(), "{}", said(&preview));

    let unanswered = machine.cfgd(&["apply", "--on-conflict", "overwrite"]);
    assert!(!unanswered.status.success(), "{}", said(&unanswered));
    assert!(machine.snapshots().is_empty(), "{}", said(&unanswered));

    let held = cfgd_core::acquire_apply_lock(&machine.state_dir()).unwrap();
    let locked = machine.apply();
    drop(held);
    assert!(!locked.status.success(), "{}", said(&locked));
    assert!(machine.snapshots().is_empty(), "{}", said(&locked));
    assert_eq!(read(&machine.target()), YOURS, "nothing was written");
}
