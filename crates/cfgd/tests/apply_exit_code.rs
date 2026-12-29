//! Exit-code regression test for `cfgd apply`.
//!
//! A partial or total apply failure must surface as a nonzero exit
//! (`ExitCode::ApplyFailed` == 7) so CI `&&` chains and the daemon don't
//! treat a broken apply as success. A fully-successful apply must exit 0.
//!
//! These run the real binary because `cmd_apply`'s failure exit code is set
//! in `main`, which no in-process call reaches.

use std::path::Path;

use predicates::prelude::*;

use assert_cmd::prelude::*;

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

/// Write a config + profile with two managed file actions: one whose target
/// directory is normal (succeeds), and one whose target's parent is a regular
/// file (so the write hits ENOTDIR at apply time). One action succeeds, one
/// fails — a partial apply.
fn partial_failure_config(dir: &Path) {
    let files_dir = dir.join("files");
    std::fs::create_dir_all(&files_dir).unwrap();
    std::fs::write(files_dir.join("hello.txt"), "hello world").unwrap();
    std::fs::write(files_dir.join("world.txt"), "second").unwrap();

    let target_ok = dir.join("out").join("hello.txt");
    // Parent of target_fail is a regular FILE, so create_dir_all fails.
    let blocker = dir.join("blocker");
    std::fs::write(&blocker, "i am a file, not a dir").unwrap();
    let target_fail = blocker.join("world.txt");

    let profile = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: tiny\nspec:\n  inherits: []\n  modules: []\n  files:\n    managed:\n      - source: files/hello.txt\n        target: {}\n        strategy: Copy\n      - source: files/world.txt\n        target: {}\n        strategy: Copy\n",
        cfgd_core::to_posix_string(&target_ok),
        cfgd_core::to_posix_string(&target_fail),
    );
    let profiles_dir = dir.join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("tiny.yaml"), &profile).unwrap();

    let config = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: tiny\n";
    std::fs::write(dir.join("cfgd.yaml"), config).unwrap();
}

/// Write a config + profile with a single managed file action whose target's
/// parent is a regular file (so the write hits ENOTDIR at apply time). The sole
/// action fails — a total apply failure.
fn total_failure_config(dir: &Path) {
    let files_dir = dir.join("files");
    std::fs::create_dir_all(&files_dir).unwrap();
    std::fs::write(files_dir.join("world.txt"), "second").unwrap();

    let blocker = dir.join("blocker");
    std::fs::write(&blocker, "i am a file, not a dir").unwrap();
    let target_fail = blocker.join("world.txt");

    let profile = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: tiny\nspec:\n  inherits: []\n  modules: []\n  files:\n    managed:\n      - source: files/world.txt\n        target: {}\n        strategy: Copy\n",
        cfgd_core::to_posix_string(&target_fail),
    );
    let profiles_dir = dir.join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("tiny.yaml"), &profile).unwrap();

    let config = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: tiny\n";
    std::fs::write(dir.join("cfgd.yaml"), config).unwrap();
}

/// Write a config + profile with a single managed file action that succeeds.
fn success_config(dir: &Path) {
    let files_dir = dir.join("files");
    std::fs::create_dir_all(&files_dir).unwrap();
    std::fs::write(files_dir.join("hello.txt"), "hello world").unwrap();

    let target = dir.join("out").join("hello.txt");
    let profile = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: tiny\nspec:\n  inherits: []\n  modules: []\n  files:\n    managed:\n      - source: files/hello.txt\n        target: {}\n        strategy: Copy\n",
        cfgd_core::to_posix_string(&target),
    );
    let profiles_dir = dir.join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("tiny.yaml"), &profile).unwrap();

    let config = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: tiny\n";
    std::fs::write(dir.join("cfgd.yaml"), config).unwrap();
}

#[test]
fn apply_partial_failure_exits_with_apply_failed_code() {
    let config_tmp = tempfile::tempdir().unwrap();
    let state_tmp = tempfile::tempdir().unwrap();
    partial_failure_config(config_tmp.path());

    cfgd_bin()
        .unwrap()
        .args(["apply", "--yes"])
        .arg("--config")
        .arg(config_tmp.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_tmp.path())
        .assert()
        .code(7)
        .stderr(predicate::str::contains("action failed"));
}

#[test]
fn apply_total_failure_exits_with_apply_failed_code() {
    let config_tmp = tempfile::tempdir().unwrap();
    let state_tmp = tempfile::tempdir().unwrap();
    total_failure_config(config_tmp.path());

    cfgd_bin()
        .unwrap()
        .args(["apply", "--yes"])
        .arg("--config")
        .arg(config_tmp.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_tmp.path())
        .assert()
        .code(7)
        .stderr(predicate::str::contains("action failed"));
}

#[test]
fn apply_full_success_exits_zero() {
    let config_tmp = tempfile::tempdir().unwrap();
    let state_tmp = tempfile::tempdir().unwrap();
    success_config(config_tmp.path());

    cfgd_bin()
        .unwrap()
        .args(["apply", "--yes"])
        .arg("--config")
        .arg(config_tmp.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_tmp.path())
        .assert()
        .success();
}

/// A config whose one managed file changes and whose `hook` runs `entry`, a
/// YAML flow mapping. Returns the file's target.
fn hook_config(dir: &Path, hook: &str, entry: &str) -> std::path::PathBuf {
    success_config(dir);
    let profile = dir.join("profiles").join("tiny.yaml");
    let body = std::fs::read_to_string(&profile).unwrap();
    std::fs::write(
        &profile,
        format!("{body}  scripts:\n    {hook}:\n      - {entry}\n"),
    )
    .unwrap();
    dir.join("out").join("hello.txt")
}

fn apply_as_json(config_dir: &Path) -> (Option<i32>, serde_json::Value, String) {
    let state_tmp = tempfile::tempdir().unwrap();
    let out = cfgd_bin()
        .unwrap()
        .args(["apply", "--yes", "-o", "json"])
        .arg("--config")
        .arg(config_dir.join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_tmp.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let doc = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not one JSON document ({e}):\n{}\n{stderr}",
            String::from_utf8_lossy(&out.stdout)
        )
    });
    (out.status.code(), doc, stderr)
}

/// A hook that ends the run is an apply that ran and failed. The config that
/// declares it is valid, so the config code (4) and kind would send a reader
/// to the wrong file.
#[test]
fn a_hook_that_ends_the_apply_exits_with_apply_failed_code() {
    let failing = "{run: exit 3, continueOnError: false}";
    let missing_workdir = "{run: exit 0, continueOnError: false, workdir: /cfgd-no-such-directory}";
    let slow = if cfg!(windows) {
        "{run: ping -n 30 127.0.0.1, timeout: 1s, continueOnError: false}"
    } else {
        "{run: sleep 30, timeout: 1s, continueOnError: false}"
    };
    for (hook, entry) in [
        ("preApply", failing),
        ("preApply", slow),
        ("onChange", failing),
        ("onChange", slow),
        ("onChange", missing_workdir),
    ] {
        let config_tmp = tempfile::tempdir().unwrap();
        let target = hook_config(config_tmp.path(), hook, entry);
        let (code, doc, stderr) = apply_as_json(config_tmp.path());
        assert_eq!(code, Some(7), "{hook} {entry}: {doc}\n{stderr}");
        assert_eq!(doc["error"], "script", "{hook} {entry}: {doc}");
        let message = doc["message"].as_str().unwrap();
        assert!(
            !message.contains("config error"),
            "{hook} {entry}: {message}"
        );
        assert_eq!(
            target.exists(),
            hook == "onChange",
            "{hook}: the file is written before onChange and never after a failed preApply"
        );
    }
}

/// A module's own `onChange` hook ends the run the same way the profile's does.
#[test]
fn a_module_hook_that_ends_the_apply_exits_with_apply_failed_code() {
    let config_tmp = tempfile::tempdir().unwrap();
    let dir = config_tmp.path();
    success_config(dir);
    let profile = dir.join("profiles").join("tiny.yaml");
    std::fs::write(
        &profile,
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: tiny\nspec:\n  modules: [tool]\n",
    )
    .unwrap();
    let module = dir.join("modules").join("tool");
    std::fs::create_dir_all(&module).unwrap();
    std::fs::write(module.join("tool.conf"), "x = 1\n").unwrap();
    let target = dir.join("out").join("tool.conf");
    std::fs::write(
        module.join("module.yaml"),
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tool\nspec:\n  files:\n    - source: tool.conf\n      target: {}\n      strategy: Copy\n  scripts:\n    onChange:\n      - {{run: exit 3, continueOnError: false}}\n",
            cfgd_core::to_posix_string(&target)
        ),
    )
    .unwrap();
    let (code, doc, stderr) = apply_as_json(dir);
    assert_eq!(code, Some(7), "{doc}\n{stderr}");
    assert_eq!(doc["error"], "script", "{doc}");
    assert!(target.exists(), "the module's file was deployed first");
}

/// A script file with no executable bit never starts, and the apply it stops
/// was under way all the same.
#[cfg(unix)]
#[test]
fn a_hook_that_cannot_start_exits_with_apply_failed_code() {
    let config_tmp = tempfile::tempdir().unwrap();
    let dir = config_tmp.path();
    hook_config(dir, "onChange", "{run: hook.sh, continueOnError: false}");
    std::fs::write(dir.join("hook.sh"), "#!/bin/sh\nexit 0\n").unwrap();
    let (code, doc, stderr) = apply_as_json(dir);
    assert_eq!(code, Some(7), "{doc}\n{stderr}");
    assert_eq!(doc["error"], "script", "{doc}");
    let message = doc["message"].as_str().unwrap();
    assert!(message.contains("is not executable"), "{message}");
}

/// A failed `postApply` hook is one failed action of a run that finishes, so
/// its answer is the apply's own document.
#[test]
fn a_failed_post_apply_hook_exits_with_apply_failed_code() {
    let config_tmp = tempfile::tempdir().unwrap();
    let target = hook_config(
        config_tmp.path(),
        "postApply",
        "{run: exit 3, continueOnError: false}",
    );
    let (code, doc, stderr) = apply_as_json(config_tmp.path());
    assert_eq!(code, Some(7), "{doc}\n{stderr}");
    assert_eq!(doc["status"], "partial", "{doc}");
    assert_eq!(doc["failed"], 1, "{doc}");
    assert!(target.exists());
}

/// One machine a test applies to more than once.
struct Machine {
    config: tempfile::TempDir,
    state: tempfile::TempDir,
}

impl Machine {
    fn new() -> Self {
        Machine {
            config: tempfile::tempdir().unwrap(),
            state: tempfile::tempdir().unwrap(),
        }
    }

    fn run(&self, args: &[&str]) -> (Option<i32>, String) {
        let out = cfgd_bin()
            .unwrap()
            .args(args)
            .arg("--config")
            .arg(self.config.path().join("cfgd.yaml"))
            .arg("--state-dir")
            .arg(self.state.path())
            .output()
            .unwrap();
        (
            out.status.code(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        )
    }

    fn store(&self) -> cfgd_core::state::StateStore {
        cfgd_core::state::StateStore::open(&self.state.path().join("state.db")).unwrap()
    }
}

/// A hook that ends an apply leaves the run closed as `Failed` with the hook
/// named, and everything deployed before it recorded: `log` shows the run,
/// `status` counts the file as managed, and a rollback undoes the write.
#[test]
fn an_apply_a_hook_ends_is_recorded_with_what_it_deployed() {
    let machine = Machine::new();
    let dir = machine.config.path();
    success_config(dir);
    let (code, out) = machine.run(&["apply", "--yes"]);
    assert_eq!(code, Some(0), "{out}");

    let target = hook_config(dir, "onChange", "{run: exit 3, continueOnError: false}");
    std::fs::write(dir.join("files").join("hello.txt"), "second").unwrap();
    let (code, out) = machine.run(&["apply", "--yes"]);
    assert_eq!(code, Some(7), "{out}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "second");

    let store = machine.store();
    let run = store.last_apply().unwrap().unwrap();
    assert_eq!(run.status, cfgd_core::state::ApplyStatus::Failed);
    let row = store
        .managed_resources()
        .unwrap()
        .into_iter()
        .find(|row| row.resource_type == "file")
        .expect("the deployed file is recorded");
    assert_eq!(row.last_applied, Some(run.id));
    let deployed = cfgd_core::capture_file_resolved_state(&target)
        .unwrap()
        .unwrap();
    assert_eq!(row.last_hash, Some(deployed.content_hash));
    drop(store);

    let (code, out) = machine.run(&["log"]);
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("Failed"), "{out}");
    assert!(out.contains("stopped by onChange: exit 3"), "{out}");

    let (code, out) = machine.run(&["rollback", "1", "--yes"]);
    assert_eq!(code, Some(0), "{out}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "hello world");
}

/// The first apply on a machine, ended by a hook after it deployed a file: the
/// file is managed from then on.
#[test]
fn status_shows_what_an_apply_ended_by_a_hook_deployed_as_managed() {
    let machine = Machine::new();
    let target = hook_config(
        machine.config.path(),
        "onChange",
        "{run: exit 3, continueOnError: false}",
    );
    let (code, out) = machine.run(&["apply", "--yes"]);
    assert_eq!(code, Some(7), "{out}");
    let (code, out) = machine.run(&["status", "-o", "json"]);
    assert_eq!(code, Some(0), "{out}");
    let doc: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(doc["lastApply"]["status"], "failed", "{doc}");
    let managed = doc["managedResources"].as_array().unwrap();
    assert!(
        managed
            .iter()
            .any(|row| row["resourceId"] == cfgd_core::to_posix_string(&target)),
        "{doc}"
    );
}

/// A `preApply` hook ends the run before anything is written, so no module is
/// recorded as installed and no env entry as managed.
#[test]
fn an_apply_a_pre_apply_hook_ends_records_nothing_it_did_not_reach() {
    let machine = Machine::new();
    let dir = machine.config.path();
    success_config(dir);
    std::fs::write(
        dir.join("profiles").join("tiny.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: tiny\nspec:\n  modules: [tool, shell]\n  env:\n    - name: PROFILE_VALUE\n      value: a\n  scripts:\n    preApply:\n      - {run: exit 3, continueOnError: false}\n",
    )
    .unwrap();
    let tool = dir.join("modules").join("tool");
    std::fs::create_dir_all(&tool).unwrap();
    std::fs::write(tool.join("tool.conf"), "x = 1\n").unwrap();
    std::fs::write(
        tool.join("module.yaml"),
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tool\nspec:\n  files:\n    - source: tool.conf\n      target: {}\n      strategy: Copy\n",
            cfgd_core::to_posix_string(dir.join("out").join("tool.conf"))
        ),
    )
    .unwrap();
    let shell = dir.join("modules").join("shell");
    std::fs::create_dir_all(&shell).unwrap();
    std::fs::write(
        shell.join("module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: shell\nspec:\n  env:\n    - name: MODULE_VALUE\n      value: b\n",
    )
    .unwrap();

    let (code, out) = machine.run(&["apply", "--yes"]);
    assert_eq!(code, Some(7), "{out}");
    let store = machine.store();
    let run = store.last_apply().unwrap().unwrap();
    assert_eq!(run.status, cfgd_core::state::ApplyStatus::Failed);
    let summary = cfgd_core::state::ApplySummary::prose(run.summary.as_deref().unwrap());
    assert!(summary.contains("not run"), "{summary}");
    assert!(summary.contains("stopped by"), "{summary}");
    assert!(summary.contains("exit 3"), "{summary}");
    let rows = store.managed_resources().unwrap();
    assert!(rows.is_empty(), "nothing was written: {rows:?}");
    let modules = store.module_states().unwrap();
    assert!(modules.is_empty(), "no module was reached: {modules:?}");
}
