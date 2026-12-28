//! A `spec.backups[]` unit with no `schedule` is copied before an apply writes
//! anything, driven through the real binary on every command that applies.

use std::path::{Path, PathBuf};
use std::process::Output;

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

const MANAGED: &str = "managed by cfgd\n";
const YOURS: &str = "written by hand\n";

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
        cfgd_bin()
            .unwrap()
            .args(args)
            .arg("--config")
            .arg(self.config_dir().join("cfgd.yaml"))
            .arg("--state-dir")
            .arg(self.state_dir())
            .output()
            .expect("run cfgd")
    }

    fn apply(&self) -> Output {
        self.cfgd(&["apply", "--yes", "--on-conflict", "overwrite"])
    }

    /// What each kept snapshot holds, in alphabetical order.
    fn snapshots(&self) -> Vec<String> {
        let dir = self.state_dir().join("backups").join("app");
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

#[test]
fn an_apply_with_nothing_to_change_still_takes_its_snapshot() {
    let machine = Machine::new("");
    std::fs::write(machine.target(), YOURS).unwrap();
    machine.apply();

    let out = machine.apply();

    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(machine.snapshots(), [MANAGED, YOURS], "{}", said(&out));
}

/// `retention` counts snapshots and compares no content: the edit is kept for
/// `retention` further snapshots, whichever command took them.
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

    let out = machine.cfgd(&["apply", "--yes", "--module", "tool"]);
    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(read(&machine.module_target()), "a tool\n");
    assert!(
        machine.snapshots().is_empty(),
        "a module applied alone resolves no profile, so it has no backups"
    );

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

#[test]
fn an_init_that_applies_backs_up_before_it_writes() {
    // A machine each: `init` makes a plain config directory a git repository,
    // which a second `--from` would clone.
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
