use predicates::prelude::*;

use assert_cmd::prelude::*;

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

/// Helper: create a minimal valid config directory with a profile.
fn create_valid_config(dir: &std::path::Path) {
    std::fs::create_dir_all(dir.join("profiles")).unwrap();
    std::fs::write(
        dir.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec:\n  profile: base\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("profiles/base.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec: {}\n",
    )
    .unwrap();
}

#[test]
fn help_flag_shows_usage() {
    cfgd_bin()
        .unwrap()
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("cfgd"));
}

#[test]
fn version_flag_shows_version() {
    cfgd_bin()
        .unwrap()
        .arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::contains("cfgd"));
}

#[test]
fn status_without_config_shows_error() {
    let dir = tempfile::tempdir().unwrap();
    let nonexistent = dir.path().join("nonexistent").join("cfgd.yaml");

    cfgd_bin()
        .unwrap()
        .arg("status")
        .arg("--config")
        .arg(&nonexistent)
        .assert()
        .failure();
}

#[test]
fn plan_without_config_shows_error() {
    let dir = tempfile::tempdir().unwrap();
    let nonexistent = dir.path().join("nonexistent").join("cfgd.yaml");

    cfgd_bin()
        .unwrap()
        .arg("plan")
        .arg("--config")
        .arg(&nonexistent)
        .assert()
        .failure();
}

#[test]
fn unknown_subcommand_shows_error() {
    cfgd_bin()
        .unwrap()
        .arg("nonexistent-command")
        .assert()
        .failure()
        .stderr(predicate::str::contains("unrecognized subcommand"));
}

#[test]
fn apply_dry_run_with_empty_config() {
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path();

    create_valid_config(config_dir);

    cfgd_bin()
        .unwrap()
        .args(["apply", "--dry-run"])
        .arg("--config")
        .arg(config_dir.join("cfgd.yaml"))
        .assert()
        .success();
}

// --- the state store a real-binary test opens is its own ---

/// The state directory `cfgd_bin()` hands this test's invocations, read off
/// the command it builds.
fn own_state_dir() -> std::path::PathBuf {
    cfgd_bin()
        .unwrap()
        .get_envs()
        .find(|(var, _)| *var == cfgd_core::CFGD_STATE_DIR_ENV)
        .and_then(|(_, dir)| dir)
        .map(std::path::PathBuf::from)
        .expect("cfgd_bin() sets CFGD_STATE_DIR")
}

#[test]
fn a_real_binary_run_opens_the_calling_tests_own_state_store() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .args(["apply", "--yes", "--config"])
        .arg(dir.path().join("cfgd.yaml"))
        .assert()
        .success();

    let store = own_state_dir().join("state.db");
    assert!(
        store.is_file(),
        "a run given no --state-dir must open {}, the calling test's own store",
        store.display()
    );
}

#[test]
fn apply_dry_run_waits_for_another_process_creating_the_state_store() {
    use std::io::{BufRead, Read};

    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    // A second process creating the same fresh store holds the write lock on
    // a database still in rollback mode; the run below starts inside that hold.
    let holder = rusqlite::Connection::open(own_state_dir().join("state.db")).unwrap();
    holder
        .execute_batch("CREATE TABLE probe (x); BEGIN IMMEDIATE;")
        .unwrap();

    let mut child = cfgd_bin()
        .unwrap()
        .args(["apply", "--dry-run", "--config"])
        .arg(dir.path().join("cfgd.yaml"))
        .env("RUST_LOG", "cfgd_core::state=debug")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stderr = std::io::BufReader::new(child.stderr.take().unwrap());

    // The lock is released only once the child has said it is waiting on it,
    // so the run below is known to have met the held lock.
    let mut seen = String::new();
    let mut waited = false;
    while !waited {
        let before = seen.len();
        if stderr.read_line(&mut seen).unwrap() == 0 {
            break;
        }
        waited = seen[before..].contains(cfgd_core::state::WAL_LOCK_WAIT);
    }
    holder.execute_batch("COMMIT").unwrap();
    stderr.read_to_string(&mut seen).unwrap();
    let status = child.wait().unwrap();

    assert!(
        waited,
        "the run never reported meeting the held lock; stderr:\n{seen}"
    );
    assert!(
        status.success(),
        "a dry-run must wait out another writer's lock; stderr:\n{seen}"
    );
}

#[test]
fn config_dir_arg_infers_config_file() {
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path();

    create_valid_config(config_dir);

    // Pass the directory, not the file — cfgd should infer cfgd.yaml inside it.
    cfgd_bin()
        .unwrap()
        .args(["apply", "--dry-run"])
        .arg("--config")
        .arg(config_dir)
        .assert()
        .success();
}

#[test]
fn config_env_var_dir_infers_config_file() {
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path();

    create_valid_config(config_dir);

    cfgd_bin()
        .unwrap()
        .args(["apply", "--dry-run"])
        .env(cfgd_core::CFGD_CONFIG_ENV, config_dir)
        .assert()
        .success();
}

#[test]
fn help_subcommand_shows_help() {
    cfgd_bin()
        .unwrap()
        .arg("help")
        .assert()
        .success()
        .stdout(predicate::str::contains("Usage"));
}

#[test]
fn status_subcommand_help() {
    cfgd_bin()
        .unwrap()
        .args(["status", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("status"));
}

#[test]
fn plan_subcommand_help() {
    cfgd_bin()
        .unwrap()
        .args(["plan", "--help"])
        .assert()
        .success();
}

#[test]
fn apply_subcommand_help() {
    cfgd_bin()
        .unwrap()
        .args(["apply", "--help"])
        .assert()
        .success();
}

#[test]
fn config_env_var_is_respected() {
    let dir = tempfile::tempdir().unwrap();
    let nonexistent = dir.path().join("via-env").join("cfgd.yaml");

    cfgd_bin()
        .unwrap()
        .arg("status")
        .env(cfgd_core::CFGD_CONFIG_ENV, &nonexistent)
        .assert()
        .failure();
}

// --- daemon subcommand help tests ---

#[test]
fn daemon_help() {
    cfgd_bin()
        .unwrap()
        .args(["daemon", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("daemon"));
}

#[test]
fn daemon_run_help() {
    cfgd_bin()
        .unwrap()
        .args(["daemon", "run", "--help"])
        .assert()
        .success();
}

#[test]
fn daemon_install_help() {
    cfgd_bin()
        .unwrap()
        .args(["daemon", "install", "--help"])
        .assert()
        .success();
}

#[test]
fn daemon_status_help() {
    cfgd_bin()
        .unwrap()
        .args(["daemon", "status", "--help"])
        .assert()
        .success();
}

// --- module subcommand help tests ---

#[test]
fn module_list_help() {
    cfgd_bin()
        .unwrap()
        .args(["module", "list", "--help"])
        .assert()
        .success();
}

#[test]
fn module_create_help() {
    cfgd_bin()
        .unwrap()
        .args(["module", "create", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("module"));
}

#[test]
fn module_show_help() {
    cfgd_bin()
        .unwrap()
        .args(["module", "show", "--help"])
        .assert()
        .success();
}

#[test]
fn module_update_help() {
    cfgd_bin()
        .unwrap()
        .args(["module", "update", "--help"])
        .assert()
        .success();
}

// --- upgrade help ---

#[test]
fn upgrade_help() {
    cfgd_bin()
        .unwrap()
        .args(["upgrade", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("upgrade"));
}

// --- generate help ---

#[test]
fn generate_help() {
    cfgd_bin()
        .unwrap()
        .args(["generate", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("generate"));
}

// --- profile subcommand help tests ---

#[test]
fn profile_list_help() {
    cfgd_bin()
        .unwrap()
        .args(["profile", "list", "--help"])
        .assert()
        .success();
}

#[test]
fn profile_show_help() {
    cfgd_bin()
        .unwrap()
        .args(["profile", "show", "--help"])
        .assert()
        .success();
}

#[test]
fn profile_create_help() {
    cfgd_bin()
        .unwrap()
        .args(["profile", "create", "--help"])
        .assert()
        .success();
}

// --- source subcommand help tests ---

#[test]
fn source_list_help() {
    cfgd_bin()
        .unwrap()
        .args(["source", "list", "--help"])
        .assert()
        .success();
}

#[test]
fn source_add_help() {
    cfgd_bin()
        .unwrap()
        .args(["source", "add", "--help"])
        .assert()
        .success();
}

#[test]
fn source_show_help() {
    cfgd_bin()
        .unwrap()
        .args(["source", "show", "--help"])
        .assert()
        .success();
}

// --- secret subcommand help tests ---

#[test]
fn secret_encrypt_help() {
    cfgd_bin()
        .unwrap()
        .args(["secret", "encrypt", "--help"])
        .assert()
        .success();
}

#[test]
fn secret_init_help() {
    cfgd_bin()
        .unwrap()
        .args(["secret", "init", "--help"])
        .assert()
        .success();
}

// --- config subcommand help tests ---

#[test]
fn config_show_help() {
    cfgd_bin()
        .unwrap()
        .args(["config", "show", "--help"])
        .assert()
        .success();
}

#[test]
fn config_get_help() {
    cfgd_bin()
        .unwrap()
        .args(["config", "get", "--help"])
        .assert()
        .success();
}

#[test]
fn config_set_help() {
    cfgd_bin()
        .unwrap()
        .args(["config", "set", "--help"])
        .assert()
        .success();
}

// --- explain command ---

#[test]
fn explain_without_args_shows_overview() {
    cfgd_bin().unwrap().arg("explain").assert().success();
}

#[test]
fn explain_help() {
    cfgd_bin()
        .unwrap()
        .args(["explain", "--help"])
        .assert()
        .success();
}

// --- compliance subcommand help ---

#[test]
fn compliance_help() {
    cfgd_bin()
        .unwrap()
        .args(["compliance", "--help"])
        .assert()
        .success();
}

#[test]
fn compliance_export_help() {
    cfgd_bin()
        .unwrap()
        .args(["compliance", "export", "--help"])
        .assert()
        .success();
}

#[test]
fn compliance_history_help() {
    cfgd_bin()
        .unwrap()
        .args(["compliance", "history", "--help"])
        .assert()
        .success();
}

// --- workflow subcommand help ---

#[test]
fn workflow_generate_help() {
    cfgd_bin()
        .unwrap()
        .args(["workflow", "generate", "--help"])
        .assert()
        .success();
}

// --- completion command ---

#[test]
fn man_prints_a_roff_page_in_ascii() {
    let output = cfgd_bin().unwrap().arg("man").output().unwrap();
    assert!(output.status.success());
    assert!(output.stdout.is_ascii());
    let page = String::from_utf8(output.stdout).unwrap();
    assert!(page.contains(".TH cfgd 1"), "{page}");
}

#[test]
fn man_prints_the_page_of_the_command_named() {
    let output = cfgd_bin()
        .unwrap()
        .args(["man", "module", "registry", "rm"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let page = String::from_utf8(output.stdout).unwrap();
    assert!(page.contains(".TH cfgd-module-registry-remove 1"), "{page}");
}

#[test]
fn man_refuses_a_word_that_names_no_command_as_a_usage_error() {
    for args in [
        &["man", "bogus"][..],
        &["man", "module", "bogus"],
        &["man", "apply", "bogus"],
    ] {
        cfgd_bin()
            .unwrap()
            .args(args)
            .assert()
            .code(2)
            .stdout("")
            .stderr(predicate::str::contains("'bogus'"))
            .stderr(predicate::str::contains("Usage: cfgd man"));
    }
}

#[test]
fn completion_bash() {
    cfgd_bin()
        .unwrap()
        .args(["completion", "bash"])
        .assert()
        .success()
        .stdout(predicate::str::contains("cfgd"));
}

#[test]
fn completion_zsh() {
    cfgd_bin()
        .unwrap()
        .args(["completion", "zsh"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "autoload -Uz compinit && compinit -i }",
        ));
}

#[test]
fn completion_powershell_is_ascii() {
    cfgd_bin()
        .unwrap()
        .args(["completion", "powershell"])
        .assert()
        .success()
        .stdout(predicate::function(|script: &str| script.is_ascii()))
        .stdout(predicate::str::contains("Register-ArgumentCompleter"));
}

#[test]
fn completion_fish() {
    cfgd_bin()
        .unwrap()
        .args(["completion", "fish"])
        .assert()
        .success();
}

// The `completions` (plural) alias is retained for back-compat; this guards
// against accidental removal of `alias = "completions"` in cli/mod.rs.
#[test]
fn completions_alias_still_works() {
    cfgd_bin()
        .unwrap()
        .args(["completions", "bash"])
        .assert()
        .success()
        .stdout(predicate::str::contains("cfgd"));
}

// --- status with valid config ---

#[test]
fn status_with_valid_config_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .arg("status")
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
}

// --- plan with valid config ---

#[test]
fn plan_with_valid_config_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .arg("plan")
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
}

// --- verify with valid config ---

#[test]
fn verify_with_valid_config_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .arg("verify")
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
}

/// Full `cfgd verify` on a modules-only profile must resolve the profile's
/// modules — not report "No managed resources to verify". A content-drifted
/// module file drives a failure (exit 5 with --exit-code). Regression guard for
/// the full path that previously passed `Vec::new()` modules.
#[test]
fn verify_full_path_resolves_modules_and_catches_module_file_drift() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();

    // Module with one file (source relative to the module dir); deploy a
    // tampered target so the failure is driven by genuine CONTENT drift, not a
    // missing source.
    let module_dir = dir.path().join("modules").join("accmod");
    std::fs::create_dir_all(&module_dir).unwrap();
    std::fs::write(module_dir.join("conf"), "desired\n").unwrap();
    let module_target = dir.path().join("mod-out").join("conf");
    std::fs::create_dir_all(module_target.parent().unwrap()).unwrap();

    // `Copy`, not the default symlink: the tamper below has to change the
    // deployed file without changing the module's own source through the link.
    let module_yaml = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: accmod\nspec:\n  packages: []\n  files:\n    - source: conf\n      strategy: Copy\n      target: {}\n",
        cfgd_core::to_posix_string(&module_target)
    );
    std::fs::write(module_dir.join("module.yaml"), module_yaml).unwrap();

    std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: base\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("profiles/base.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec:\n  modules:\n    - accmod\n",
    )
    .unwrap();

    // Deploy it, THEN tamper: a target cfgd has never written is an unmanaged
    // file, which is a different finding with a different fix. This test is
    // about content drift in a file cfgd really owns.
    cfgd_bin()
        .unwrap()
        .arg("apply")
        .arg("--module")
        .arg("accmod")
        .arg("--yes")
        .arg("--no-color")
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .success();
    std::fs::write(&module_target, "tampered\n").unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .arg("verify")
        .arg("--exit-code")
        .arg("--no-color")
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(5);
    // The human Doc renders to stderr; stdout is reserved for structured `-o`.
    let out = cfgd_core::output::strip_ansi(&String::from_utf8_lossy(&assert.get_output().stderr));
    assert!(
        !out.contains("No managed resources to verify"),
        "modules-only profile must be verified, got:\n{out}"
    );
    assert!(
        out.contains("conf") && out.contains("differs"),
        "drifted module file must surface as content drift, got:\n{out}"
    );
}

/// `cfgd status --module <name>` is a fast recorded-only dashboard by
/// design (mirrors the profile-wide `status` command), so it must NOT catch
/// this drift without `--exit-code`. `--exit-code` runs the same live scan
/// `diff --module`/`verify` do, so a module's own status surface catches
/// content drift the "Deployed Files" presence check alone would miss (the
/// target still exists, just with the wrong bytes) and exits 5 to match.
#[test]
fn status_module_exit_code_catches_module_file_drift() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();

    let module_dir = dir.path().join("modules").join("accmod");
    std::fs::create_dir_all(&module_dir).unwrap();
    std::fs::write(module_dir.join("conf"), "desired\n").unwrap();
    let module_target = dir.path().join("mod-out").join("conf");
    std::fs::create_dir_all(module_target.parent().unwrap()).unwrap();

    // `Copy`, not the default symlink: the tamper below has to change the
    // deployed file without changing the module's own source through the link.
    let module_yaml = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: accmod\nspec:\n  packages: []\n  files:\n    - source: conf\n      strategy: Copy\n      target: {}\n",
        cfgd_core::to_posix_string(&module_target)
    );
    std::fs::write(module_dir.join("module.yaml"), module_yaml).unwrap();

    std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: base\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("profiles/base.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec:\n  modules:\n    - accmod\n",
    )
    .unwrap();

    // Deploy it, THEN tamper: a target cfgd has never written is an unmanaged
    // file, which is a different finding with a different fix. This test is
    // about content drift in a file cfgd really owns.
    cfgd_bin()
        .unwrap()
        .arg("apply")
        .arg("--module")
        .arg("accmod")
        .arg("--yes")
        .arg("--no-color")
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .success();
    std::fs::write(&module_target, "tampered\n").unwrap();

    // Without --exit-code: fast dashboard, exit 0, no drift claimed even
    // though the target's content is wrong. Read `-o json` rather than
    // grepping human text — `!A || B` against a fixed "No drift" substring
    // passed even when the drifted pair leaked in, since the fixture's
    // human render always carries a "No drift"-shaped line somewhere.
    let quiet = cfgd_bin()
        .unwrap()
        .arg("status")
        .arg("--module")
        .arg("accmod")
        .arg("--no-color")
        .arg("-o")
        .arg("json")
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .success();
    let quiet_stdout = String::from_utf8_lossy(&quiet.get_output().stdout).to_string();
    let quiet_json: serde_json::Value =
        serde_json::from_str(quiet_stdout.trim()).expect("status -o json is one JSON value");
    assert_eq!(
        quiet_json["driftCheckedLive"], false,
        "status without --exit-code must not have run the live scan, got: {quiet_json}"
    );
    assert_eq!(
        quiet_json["drift"],
        serde_json::json!([]),
        "status without --exit-code must not claim live drift, got: {quiet_json}"
    );

    // With --exit-code: the live scan runs, catches the drift, and exits 5 —
    // the same code `verify --exit-code` returns for the identical fixture.
    let assert = cfgd_bin()
        .unwrap()
        .arg("status")
        .arg("--module")
        .arg("accmod")
        .arg("--exit-code")
        .arg("--no-color")
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(5);
    let out = cfgd_core::output::strip_ansi(&String::from_utf8_lossy(&assert.get_output().stderr));
    assert!(
        out.contains("module:accmod:files")
            && out.contains("conf")
            && out.contains("content differs"),
        "drifted module file must surface in the Drift section, got:\n{out}"
    );
}

// --- diff with valid config ---

#[test]
fn diff_with_valid_config_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .arg("diff")
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
}

// --- doctor with valid config ---

#[test]
fn doctor_with_valid_config_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .arg("doctor")
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
}

// --- doctor treats git as a required tool ---

/// `git` is a required tool: over one valid config, a PATH holding a `git`
/// passes the run with `"git": true`, and the same PATH without it fails the
/// run with exit 1 and `"git": false` in the `-o json` payload.
#[test]
fn doctor_fails_the_run_and_reports_git_false_when_git_is_not_on_path() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    for with_git in [true, false] {
        // A PATH handed to the child alone, so what it resolves is exactly what
        // this directory holds, whatever the host has installed.
        let tools = tempfile::tempdir().unwrap();
        if with_git {
            cfgd_core::test_helpers::write_probe_tool(tools.path(), "git");
        }
        let out = cfgd_bin()
            .unwrap()
            .args(["doctor", "-o", "json"])
            .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
            .env("PATH", tools.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let payload: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| {
            panic!("with_git={with_git}: stdout is not one JSON value ({e}): {stdout}")
        });
        assert_eq!(
            payload["git"],
            serde_json::json!(with_git),
            "with_git={with_git}: {payload}"
        );
        assert_eq!(
            out.status.code(),
            Some(if with_git { 0 } else { 1 }),
            "with_git={with_git}: stderr {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

// --- doctor with a missing config at an explicitly-given path fails ---

#[test]
fn doctor_with_missing_explicit_config_fails() {
    let dir = tempfile::tempdir().unwrap();
    let nonexistent = dir.path().join("gone").join("cfgd.yaml");

    // CFGD_CONFIG is a user-supplied path: a typo here must stop
    // `cfgd doctor && cfgd apply` (exit 1), not warn-and-pass.
    cfgd_bin()
        .unwrap()
        .arg("doctor")
        .env(cfgd_core::CFGD_CONFIG_ENV, &nonexistent)
        .assert()
        .failure()
        .code(1)
        .stderr(predicate::str::contains("not found"));
}

// --- doctor without config at the DEFAULT path still succeeds (fresh machine) ---

#[test]
fn doctor_without_config_at_default_path_succeeds() {
    let home = tempfile::tempdir().unwrap();

    // No CFGD_CONFIG / --config: the path is the derived default under an
    // empty HOME — the fresh-machine contract is Warn + exit 0.
    cfgd_bin()
        .unwrap()
        .arg("doctor")
        .env_remove(cfgd_core::CFGD_CONFIG_ENV)
        .env_remove(cfgd_core::CFGD_CONFIG_DIR_ENV)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("XDG_CONFIG_HOME", home.path().join(".config"))
        .env("XDG_STATE_HOME", home.path().join(".state"))
        .env("XDG_CACHE_HOME", home.path().join(".cache"))
        .assert()
        .success()
        .stderr(predicate::str::contains("not found"));
}

// --- log with valid config (empty state) ---

#[test]
fn log_with_valid_config_shows_empty() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&state_dir).unwrap();

    cfgd_bin()
        .unwrap()
        .arg("log")
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .env(cfgd_core::CFGD_STATE_DIR_ENV, &state_dir)
        .assert()
        .success();
}

// --- module list with valid config (no modules) ---

#[test]
fn module_list_with_valid_config() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .args(["module", "list"])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
}

// --- profile list with valid config ---

#[test]
fn profile_list_with_valid_config() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .args(["profile", "list"])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
}

// --- profile show with valid config ---

#[test]
fn profile_show_with_valid_config() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .args(["profile", "show"])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
}

// --- source list with valid config (no sources) ---

#[test]
fn source_list_with_valid_config() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .args(["source", "list"])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
}

/// `cfgd config migrate` is the load-time gate's own remediation, so the gate
/// is withheld from it: under `spec.migrationPolicy: Update` the report still
/// writes nothing, and says so. Run before the exemption existed, the gate
/// rewrote the document and the report then announced that the document
/// declared every field this build reads.
#[test]
fn config_migrate_reports_without_writing_under_an_update_policy() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let path = dir.path().join("cfgd.yaml");
    let doc = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  \
               profile: work\n  migrationPolicy: Update\n";
    std::fs::write(&path, doc).unwrap();

    let out = cfgd_bin()
        .unwrap()
        .args(["config", "migrate", "-o", "json"])
        .arg("--config")
        .arg(&path)
        .arg("--state-dir")
        .arg(state.path())
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        doc,
        "the report writes nothing, whatever the load-time policy says"
    );
    let payload: serde_json::Value = serde_json::from_slice(&out).expect("the report is JSON");
    assert_eq!(payload["written"], serde_json::Value::Bool(false));
    let pending = payload["pendingKeys"]
        .as_array()
        .expect("pendingKeys is a list");
    assert!(
        !pending.is_empty(),
        "the fixture is behind the schema, so the report names what it is behind by: {payload}"
    );
}

// --- config show with valid config ---

#[test]
fn config_show_with_valid_config() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .args(["config", "show"])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
}

// --- JSON output format ---

#[test]
fn status_json_output() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .args(["status", "-o", "json"])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
}

#[test]
fn plan_json_output() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .args(["plan", "-o", "json"])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
}

// --- YAML output format ---

#[test]
fn status_yaml_output() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .args(["status", "-o", "yaml"])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
}

// --- verbose and quiet flags ---

#[test]
fn verbose_flag_accepted() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .args(["--verbose", "status"])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
}

#[test]
fn quiet_flag_accepted() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .args(["--quiet", "status"])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
}

#[test]
fn verbose_and_quiet_conflict() {
    cfgd_bin()
        .unwrap()
        .args(["--verbose", "--quiet", "status"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot be used with"));
}

// --- no-color flag ---

#[test]
fn no_color_flag_accepted() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .args(["--no-color", "status"])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
}

// --- plan with phase filter ---

#[test]
fn plan_with_phase_filter() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .args(["plan", "--phase", "packages"])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
}

// --- apply dry-run with skip and only flags ---

#[test]
fn apply_dry_run_with_skip_flag() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .args(["apply", "--dry-run", "--skip", "packages.brew.ripgrep"])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
}

#[test]
fn apply_dry_run_with_only_flag() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .args(["apply", "--dry-run", "--only", "packages"])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
}

// --- checkin without server_url argument fails (missing required arg) ---

#[test]
fn checkin_missing_server_url_fails() {
    cfgd_bin()
        .unwrap()
        .arg("checkin")
        .assert()
        .failure()
        .stderr(predicate::str::contains("--server-url"));
}

// --- enroll without server_url argument fails ---

#[test]
fn enroll_missing_server_url_fails() {
    cfgd_bin()
        .unwrap()
        .arg("enroll")
        .assert()
        .failure()
        .stderr(predicate::str::contains("--server-url"));
}

// --- explain with known resource type ---

#[test]
fn explain_module_resource() {
    cfgd_bin()
        .unwrap()
        .args(["explain", "module"])
        .assert()
        .success();
}

#[test]
fn explain_profile_resource() {
    cfgd_bin()
        .unwrap()
        .args(["explain", "profile"])
        .assert()
        .success();
}

// --- sync and pull without valid origin ---

#[test]
fn sync_without_config_shows_error() {
    let dir = tempfile::tempdir().unwrap();
    let nonexistent = dir.path().join("gone").join("cfgd.yaml");

    cfgd_bin()
        .unwrap()
        .arg("sync")
        .env(cfgd_core::CFGD_CONFIG_ENV, &nonexistent)
        .assert()
        .failure();
}

#[test]
fn pull_without_config_shows_error() {
    let dir = tempfile::tempdir().unwrap();
    let nonexistent = dir.path().join("gone").join("cfgd.yaml");

    cfgd_bin()
        .unwrap()
        .arg("pull")
        .env(cfgd_core::CFGD_CONFIG_ENV, &nonexistent)
        .assert()
        .failure();
}

// --- decide subcommand ---

#[test]
fn decide_help() {
    cfgd_bin()
        .unwrap()
        .args(["decide", "--help"])
        .assert()
        .success();
}

// --- rollback subcommand ---

#[test]
fn rollback_help() {
    cfgd_bin()
        .unwrap()
        .args(["rollback", "--help"])
        .assert()
        .success();
}

// --- mcp-server help ---

#[test]
fn mcp_server_help() {
    cfgd_bin()
        .unwrap()
        .args(["mcp-server", "--help"])
        .assert()
        .success();
}

// --- checkin help ---

#[test]
fn checkin_help() {
    cfgd_bin()
        .unwrap()
        .args(["checkin", "--help"])
        .assert()
        .success();
}

// --- enroll help ---

#[test]
fn enroll_help() {
    cfgd_bin()
        .unwrap()
        .args(["enroll", "--help"])
        .assert()
        .success();
}

// --- log with --limit flag ---

#[test]
fn log_with_limit_flag() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&state_dir).unwrap();

    cfgd_bin()
        .unwrap()
        .args(["log", "-n", "5"])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .env(cfgd_core::CFGD_STATE_DIR_ENV, &state_dir)
        .assert()
        .success();
}

// --- diff without config shows error ---

#[test]
fn diff_without_config_shows_error() {
    let dir = tempfile::tempdir().unwrap();
    let nonexistent = dir.path().join("gone").join("cfgd.yaml");

    cfgd_bin()
        .unwrap()
        .arg("diff")
        .env(cfgd_core::CFGD_CONFIG_ENV, &nonexistent)
        .assert()
        .failure();
}

// --- verify without config shows error ---

#[test]
fn verify_without_config_shows_error() {
    let dir = tempfile::tempdir().unwrap();
    let nonexistent = dir.path().join("gone").join("cfgd.yaml");

    cfgd_bin()
        .unwrap()
        .arg("verify")
        .env(cfgd_core::CFGD_CONFIG_ENV, &nonexistent)
        .assert()
        .failure();
}

// --- module list without config still succeeds (shows warning) ---

#[test]
fn module_list_without_config_shows_warning() {
    let dir = tempfile::tempdir().unwrap();
    let nonexistent = dir.path().join("gone").join("cfgd.yaml");

    cfgd_bin()
        .unwrap()
        .args(["module", "list"])
        .env(cfgd_core::CFGD_CONFIG_ENV, &nonexistent)
        .assert()
        .success();
}

// --- profile list without config still succeeds (shows warning) ---

#[test]
fn profile_list_without_config_shows_warning() {
    let dir = tempfile::tempdir().unwrap();
    let nonexistent = dir.path().join("gone").join("cfgd.yaml");

    cfgd_bin()
        .unwrap()
        .args(["profile", "list"])
        .env(cfgd_core::CFGD_CONFIG_ENV, &nonexistent)
        .assert()
        .success();
}

// --- apply dry-run with --skip-scripts flag ---

#[test]
fn apply_dry_run_with_skip_scripts() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .args(["apply", "--dry-run", "--skip-scripts"])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
}

// --- plan with --context flag ---

#[test]
fn plan_with_context_reconcile() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .args(["plan", "--context", "reconcile"])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
}

// --- profile override via --profile flag ---

#[test]
fn profile_override_flag() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .args(["--profile", "base", "status"])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
}

// --- invalid output format ---

#[test]
fn invalid_output_format_shows_error() {
    cfgd_bin()
        .unwrap()
        .args(["-o", "invalid-format", "status"])
        .assert()
        .failure();
}

// --- malformed -o jsonpath/template must not panic or report false success ---

/// `-o 'jsonpath={.items['` must be rejected by clap's value parser (exit 2),
/// never reach the walker and panic (exit 101). stdout stays empty; the error
/// is on stderr.
#[test]
fn jsonpath_malformed_expr_is_clap_usage_error_no_panic() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    let assert = cfgd_bin()
        .unwrap()
        .args(["profile", "list", "-o", "jsonpath={.items["])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .code(2)
        .stdout(predicate::str::is_empty());
    let out = assert.get_output();
    assert!(!out.stderr.is_empty(), "stderr must carry the usage error");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("panicked"),
        "must not panic, stderr: {stderr}"
    );
}

/// `-o 'template={{range}'` is a malformed Tera template → clap usage error
/// (exit 2), stdout empty, message on stderr.
#[test]
fn template_malformed_is_clap_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    let assert = cfgd_bin()
        .unwrap()
        .args(["profile", "list", "-o", "template={{range}"])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .code(2)
        .stdout(predicate::str::is_empty());
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr);
    assert!(!stderr.is_empty(), "stderr must carry the usage error");
}

/// `-o template-file=<missing>` is a runtime (emit-time) failure: file read
/// fails → non-zero exit (1), error on stderr, NOT on the stdout data channel.
#[test]
fn template_file_missing_is_runtime_error_on_stderr() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let missing = dir.path().join("does-not-exist.tera");

    let assert = cfgd_bin()
        .unwrap()
        .args([
            "profile",
            "list",
            "-o",
            &format!("template-file={}", missing.display()),
        ])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .failure()
        .stdout(predicate::str::is_empty());
    let out = assert.get_output();
    assert_eq!(
        out.status.code(),
        Some(1),
        "runtime render failure → exit 1"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("template file") || stderr.contains("template-file"),
        "stderr must explain the missing template file, got: {stderr}"
    );
    assert!(
        stderr.contains("no such file"),
        "stderr should carry the cleaned NotFound reason, got: {stderr}"
    );
    assert!(
        !stderr.contains("os error"),
        "stderr must not leak '(os error N)', got: {stderr}"
    );
}

/// Regression guard: a valid `-o json` list still emits a bare top-level array
/// (the shape CI + acceptance oracles consume) and exits 0.
#[test]
fn json_list_emits_bare_array_and_exits_zero() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    let assert = cfgd_bin()
        .unwrap()
        .args(["profile", "list", "-o", "json"])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assert.get_output().stdout);
    let v: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("stdout is one JSON value");
    assert!(v.is_array(), "list -o json must be a bare array, got: {v}");
    assert_eq!(v[0]["name"], "base", "fixture profile name");
}

/// A valid bare-array jsonpath against the known fixture prints the expected
/// scalar and exits 0.
#[test]
fn jsonpath_bare_array_index_prints_scalar() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    cfgd_bin()
        .unwrap()
        .args(["profile", "list", "-o", "jsonpath={[0].name}"])
        .env(cfgd_core::CFGD_CONFIG_ENV, dir.path().join("cfgd.yaml"))
        .assert()
        .success()
        .stdout(predicate::str::contains("base"));
}

// ─── Exit-code taxonomy (cfgd_core::exit::ExitCode) ─────────────────────
//
// These tests lock the wire-level exit codes scripted consumers depend on.
// Any change to a code number below is a breaking change and must bump
// the CLI major version + land in release notes.

/// ExitCode::NoConfig = 3 — `cfgd status` with a config path that does
/// not exist.
#[test]
fn exit_code_no_config_is_3() {
    let dir = tempfile::tempdir().unwrap();
    let nonexistent = dir.path().join("nonexistent").join("cfgd.yaml");

    cfgd_bin()
        .unwrap()
        .arg("status")
        .arg("--config")
        .arg(&nonexistent)
        .assert()
        .code(3);
}

/// ExitCode::ConfigInvalid = 4 — `cfgd status` with malformed YAML.
#[test]
fn exit_code_config_invalid_is_4() {
    let dir = tempfile::tempdir().unwrap();
    let bad_config = dir.path().join("cfgd.yaml");
    // Valid YAML that fails schema validation (missing required apiVersion/kind).
    std::fs::write(&bad_config, "spec: { this is not valid cfgd: true\n").unwrap();

    cfgd_bin()
        .unwrap()
        .arg("status")
        .arg("--config")
        .arg(&bad_config)
        .assert()
        .code(4);
}

/// ExitCode::Success = 0 — valid config, no drift, default flags.
#[test]
fn exit_code_success_is_0() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let state_dir = tempfile::tempdir().unwrap();

    cfgd_bin()
        .unwrap()
        .arg("status")
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(0);
}

/// `cfgd status --exit-code` with no drift is still 0 — the flag only
/// escalates when drift is actually present.
#[test]
fn exit_code_flag_with_no_drift_is_0() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let state_dir = tempfile::tempdir().unwrap();

    cfgd_bin()
        .unwrap()
        .arg("status")
        .arg("--exit-code")
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(0);
}

/// `cfgd status --exit-code` with an out-of-band content-drifted managed file
/// must exit 5 AND render the file in the Drift section — the human verdict can
/// never contradict the exit code. Regression guard for the live-scan display.
#[test]
fn status_exit_code_renders_live_file_drift_not_no_drift() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec:\n  profile: base\n",
    )
    .unwrap();

    // Managed source + a deployed target whose bytes were tampered out-of-band.
    std::fs::write(dir.path().join("dotfile"), "desired\n").unwrap();
    let target = dir.path().join("deployed.conf");
    std::fs::write(&target, "tampered\n").unwrap();

    let profile = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec:\n  files:\n    managed:\n      - source: dotfile\n        target: {}\n",
        cfgd_core::to_posix_string(&target)
    );
    std::fs::write(dir.path().join("profiles/base.yaml"), profile).unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .arg("status")
        .arg("--exit-code")
        .arg("--no-color")
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(5);
    // The human Doc renders to stderr; stdout is reserved for structured `-o`.
    let out = cfgd_core::output::strip_ansi(&String::from_utf8_lossy(&assert.get_output().stderr));
    assert!(
        out.contains("deployed.conf"),
        "drift section must name the drifted file, got:\n{out}"
    );
    assert!(
        !out.contains("No drift detected"),
        "verdict must not contradict exit 5, got:\n{out}"
    );
}

/// `cfgd source update` exits 1 (ExitCode::Error) when every configured source
/// fails to update. A scripted consumer must detect the failure from `$?`
/// alone, and the per-source failure line must still render — the exit code can
/// never silently contradict the output. Regression guard for the wiring that
/// turns `run_source_update`'s error count into a nonzero exit.
#[test]
fn source_update_all_failed_exits_1() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n  sources:\n    - name: my-source\n      origin:\n        url: file:///nonexistent/repo.git\n        branch: main\n        type: Git\n      subscription:\n        priority: 300\n",
    )
    .unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .arg("source")
        .arg("update")
        .arg("--no-color")
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(1);
    let out = cfgd_core::output::strip_ansi(&String::from_utf8_lossy(&assert.get_output().stderr));
    // The source is named ONCE, by the owner heading the failure rows hang
    // under; the row itself carries the cause the git layer reported.
    assert!(
        out.contains("source:my-source") && out.contains("Update failed —"),
        "stderr must name the failed source and its cause, got:\n{out}"
    );
}

/// A config directory whose repository has no `origin` cannot be pulled, and
/// both verbs that pull it must say so with the same process exit — a CI chain
/// gating on `cfgd sync` and one gating on `cfgd pull` see one answer.
#[test]
fn a_local_pull_failure_exits_1_from_both_verbs_that_pull() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let repo = git2::Repository::init(dir.path()).unwrap();
    let sig = git2::Signature::now("t", "t@example.com").unwrap();
    let tree = {
        let mut index = repo.index().unwrap();
        let oid = index.write_tree().unwrap();
        repo.find_tree(oid).unwrap()
    };
    repo.commit(Some("HEAD"), &sig, &sig, "seed", &tree, &[])
        .unwrap();

    for verb in [vec!["sync"], vec!["pull"]] {
        let state_dir = tempfile::tempdir().unwrap();
        let assert = cfgd_bin()
            .unwrap()
            .args(&verb)
            .arg("--no-color")
            .arg("--config")
            .arg(dir.path().join("cfgd.yaml"))
            .arg("--state-dir")
            .arg(state_dir.path())
            .assert()
            .code(1);
        let out =
            cfgd_core::output::strip_ansi(&String::from_utf8_lossy(&assert.get_output().stderr));
        assert!(
            out.contains("Pull failed") && out.contains("find remote"),
            "`cfgd {}` must name the cause it exited on, got:\n{out}",
            verb[0]
        );
        assert!(
            !out.contains("class="),
            "`cfgd {}` must not leak libgit2 internals, got:\n{out}",
            verb[0]
        );
    }
}

/// ExitCode::NotFound = 6 — `cfgd module show <missing>` against a valid config.
/// The dedicated not-found code must reach the process, and the structured
/// payload must keep the stable `not_found` kind for acceptance oracles.
#[test]
fn exit_code_module_show_missing_is_6() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let state_dir = tempfile::tempdir().unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .args(["-o", "json", "module", "show", "nosuchmod"])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(6);
    let out = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(v["error"], "not_found");
    assert_eq!(v["name"], "nosuchmod");
}

/// ExitCode::NotFound = 6 — `cfgd profile show <missing>`.
#[test]
fn exit_code_profile_show_missing_is_6() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let state_dir = tempfile::tempdir().unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .args(["-o", "json", "profile", "show", "nosuchprof"])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(6);
    let out = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(v["error"], "not_found");
}

/// ExitCode::NotFound = 6 — `cfgd profile switch <missing>`.
#[test]
fn exit_code_profile_switch_missing_is_6() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let state_dir = tempfile::tempdir().unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .args(["-o", "json", "profile", "switch", "nosuchprof"])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(6);
    let out = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(v["error"], "not_found");
}

/// ExitCode::NotFound = 6 — `cfgd source show <missing>`.
#[test]
fn exit_code_source_show_missing_is_6() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let state_dir = tempfile::tempdir().unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .args(["-o", "json", "source", "show", "nosuchsrc"])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(6);
    let out = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(v["error"], "not_found");
}

/// `cfgd source update <missing>` against a ZERO-source config must NOT report a
/// false success (exit 0, `{"sources":[]}`) — a named-but-absent source is a
/// NotFound: exit 6 + `not_found` payload.
#[test]
fn source_update_missing_name_zero_sources_is_6_not_found() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let state_dir = tempfile::tempdir().unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .args(["-o", "json", "source", "update", "nosuchsrc"])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(6);
    let out = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(v["error"], "not_found");
    assert_eq!(v["name"], "nosuchsrc");
}

/// `cfgd source update <missing>` against a config that HAS other sources is also
/// a NotFound (exit 6) for the named-but-absent source.
#[test]
fn source_update_missing_name_with_other_sources_is_6_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: base\n  sources:\n    - name: other\n      origin:\n        url: https://example.com/foo.git\n        branch: main\n        type: Git\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("profiles/base.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec: {}\n",
    )
    .unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .args(["-o", "json", "source", "update", "nosuchsrc"])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(6);
    let out = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(v["error"], "not_found");
    assert_eq!(v["name"], "nosuchsrc");
}

/// ExitCode::NotFound = 6 — `cfgd source remove <missing>`. Mutating commands
/// must share the not-found exit code with the read-only `show` commands.
#[test]
fn exit_code_source_remove_missing_is_6() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let state_dir = tempfile::tempdir().unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .args(["-o", "json", "source", "remove", "nosuchsrc"])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(6);
    let out = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(v["error"], "not_found");
}

/// ExitCode::NotFound = 6 — `cfgd profile delete <missing>`.
#[test]
fn exit_code_profile_delete_missing_is_6() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let state_dir = tempfile::tempdir().unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .args(["-o", "json", "profile", "delete", "--yes", "nosuchprof"])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(6);
    let out = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(v["error"], "not_found");
}

/// GUARD must NOT move: `cfgd profile delete <ACTIVE>` is a precondition failure
/// (`active_profile`), not a not-found — it stays ExitCode::Error (1). `base` is
/// the active profile in `create_valid_config`.
#[test]
fn exit_code_profile_delete_active_stays_1() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let state_dir = tempfile::tempdir().unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .args(["-o", "json", "profile", "delete", "--yes", "base"])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(1);
    let out = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(
        v["error"], "active_profile",
        "guard kind must not become not_found"
    );
}

/// ExitCode::NotFound = 6 — `cfgd module delete <missing>`.
#[test]
fn exit_code_module_delete_missing_is_6() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let state_dir = tempfile::tempdir().unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .args(["-o", "json", "module", "delete", "--yes", "nosuchmod"])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(6);
    let out = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(v["error"], "not_found");
}

/// ExitCode::NotFound = 6 — `cfgd module registry remove <missing>`. Removing an
/// absent registry is a strict not-found (json kind `registry_not_found`), NOT an
/// idempotent exit-0 no-op — uniform with every other named-resource miss.
#[test]
fn exit_code_module_registry_remove_missing_is_6() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: base\n  modules:\n    registries:\n      - name: community\n        url: https://github.com/cfgd-community/modules.git\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("profiles/base.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec: {}\n",
    )
    .unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .args(["-o", "json", "module", "registry", "remove", "nosuchreg"])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .assert()
        .code(6);
    let out = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(v["error"], "registry_not_found");
}

/// ExitCode::NotFound = 6 — `cfgd module registry rename <missing> <new>`.
#[test]
fn exit_code_module_registry_rename_missing_is_6() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: base\n  modules:\n    registries:\n      - name: community\n        url: https://github.com/cfgd-community/modules.git\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("profiles/base.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec: {}\n",
    )
    .unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .args([
            "-o",
            "json",
            "module",
            "registry",
            "rename",
            "nosuchreg",
            "fresh",
        ])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .assert()
        .code(6);
    let out = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(v["error"], "registry_not_found");
}

// --- `--ignore-not-found` (kubectl-style idempotent delete opt-in) ---
//
// For each of the four destructive verbs, an absent named resource + the flag
// is an exit-0 no-op carrying `{"removed":false,"reason":"not_found"}`; without
// the flag the strict exit-6 not-found behavior is unchanged.

/// Config WITH a registry so `module registry remove` exercises the
/// NotFound (not NoRegistries) branch.
fn config_with_registry(dir: &std::path::Path) {
    std::fs::create_dir_all(dir.join("profiles")).unwrap();
    std::fs::write(
        dir.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: base\n  modules:\n    registries:\n      - name: community\n        url: https://github.com/cfgd-community/modules.git\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("profiles/base.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec: {}\n",
    )
    .unwrap();
}

#[test]
fn module_delete_missing_ignore_not_found_is_0() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let state_dir = tempfile::tempdir().unwrap();

    // Human: exit 0, success line on stderr.
    let human = cfgd_bin()
        .unwrap()
        .args([
            "module",
            "delete",
            "--yes",
            "--ignore-not-found",
            "nosuchmod",
        ])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(0);
    let err = String::from_utf8_lossy(&human.get_output().stderr).to_string();
    assert!(
        err.contains("module 'nosuchmod' not found; nothing to remove (--ignore-not-found)"),
        "human no-op line, got:\n{err}"
    );

    // JSON: exit 0, structured no-op payload on stdout.
    let json = cfgd_bin()
        .unwrap()
        .args([
            "-o",
            "json",
            "module",
            "delete",
            "--yes",
            "--ignore-not-found",
            "nosuchmod",
        ])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(0);
    let out = String::from_utf8_lossy(&json.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(v["removed"], false);
    assert_eq!(v["reason"], "not_found");
    assert_eq!(v["kind"], "module");
    assert_eq!(v["name"], "nosuchmod");
}

#[test]
fn module_delete_missing_without_flag_still_6() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let state_dir = tempfile::tempdir().unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .args(["-o", "json", "module", "delete", "--yes", "nosuchmod"])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(6);
    let out = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(v["error"], "not_found");
}

#[test]
fn module_registry_remove_missing_ignore_not_found_is_0() {
    let dir = tempfile::tempdir().unwrap();
    config_with_registry(dir.path());

    let human = cfgd_bin()
        .unwrap()
        .args([
            "module",
            "registry",
            "remove",
            "--ignore-not-found",
            "nosuchreg",
        ])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .assert()
        .code(0);
    let err = String::from_utf8_lossy(&human.get_output().stderr).to_string();
    assert!(
        err.contains("registry 'nosuchreg' not found; nothing to remove (--ignore-not-found)"),
        "human no-op line, got:\n{err}"
    );

    let json = cfgd_bin()
        .unwrap()
        .args([
            "-o",
            "json",
            "module",
            "registry",
            "remove",
            "--ignore-not-found",
            "nosuchreg",
        ])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .assert()
        .code(0);
    let out = String::from_utf8_lossy(&json.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(v["removed"], false);
    assert_eq!(v["reason"], "not_found");
    assert_eq!(v["kind"], "registry");
    assert_eq!(v["name"], "nosuchreg");
}

#[test]
fn module_registry_remove_missing_without_flag_still_6() {
    let dir = tempfile::tempdir().unwrap();
    config_with_registry(dir.path());

    let assert = cfgd_bin()
        .unwrap()
        .args(["-o", "json", "module", "registry", "remove", "nosuchreg"])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .assert()
        .code(6);
    let out = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(v["error"], "registry_not_found");
}

#[test]
fn source_remove_missing_ignore_not_found_is_0() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let state_dir = tempfile::tempdir().unwrap();

    let human = cfgd_bin()
        .unwrap()
        .args(["source", "remove", "--ignore-not-found", "nosuchsrc"])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(0);
    let err = String::from_utf8_lossy(&human.get_output().stderr).to_string();
    assert!(
        err.contains("source 'nosuchsrc' not found; nothing to remove (--ignore-not-found)"),
        "human no-op line, got:\n{err}"
    );

    let json = cfgd_bin()
        .unwrap()
        .args([
            "-o",
            "json",
            "source",
            "remove",
            "--ignore-not-found",
            "nosuchsrc",
        ])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(0);
    let out = String::from_utf8_lossy(&json.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(v["removed"], false);
    assert_eq!(v["reason"], "not_found");
    assert_eq!(v["kind"], "source");
    assert_eq!(v["name"], "nosuchsrc");
}

#[test]
fn source_remove_missing_without_flag_still_6() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let state_dir = tempfile::tempdir().unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .args(["-o", "json", "source", "remove", "nosuchsrc"])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(6);
    let out = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(v["error"], "not_found");
}

/// A `--package` name the config parser will not hold is refused at the flag,
/// not written and then refused on the next load: a written one leaves a
/// profile no command can read until it is hand-edited.
#[test]
fn profile_update_refuses_a_package_name_the_parser_would_reject() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let state_dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profiles/base.yaml");
    let before = std::fs::read_to_string(&profile).unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .args(["profile", "update", "base", "--package", "brew:foo&calc"])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .failure();
    let err = String::from_utf8_lossy(&assert.get_output().stderr).to_string();
    assert!(
        err.contains("--package") && err.contains("foo&calc"),
        "the refusal names the flag and the name, got:\n{err}"
    );
    assert_eq!(
        std::fs::read_to_string(&profile).unwrap(),
        before,
        "a refused --package writes nothing"
    );
}

#[test]
fn profile_delete_missing_ignore_not_found_is_0() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let state_dir = tempfile::tempdir().unwrap();

    let human = cfgd_bin()
        .unwrap()
        .args([
            "profile",
            "delete",
            "--yes",
            "--ignore-not-found",
            "nosuchprof",
        ])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(0);
    let err = String::from_utf8_lossy(&human.get_output().stderr).to_string();
    assert!(
        err.contains("profile 'nosuchprof' not found; nothing to remove (--ignore-not-found)"),
        "human no-op line, got:\n{err}"
    );

    let json = cfgd_bin()
        .unwrap()
        .args([
            "-o",
            "json",
            "profile",
            "delete",
            "--yes",
            "--ignore-not-found",
            "nosuchprof",
        ])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(0);
    let out = String::from_utf8_lossy(&json.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(v["removed"], false);
    assert_eq!(v["reason"], "not_found");
    assert_eq!(v["kind"], "profile");
    assert_eq!(v["name"], "nosuchprof");
}

#[test]
fn profile_delete_missing_without_flag_still_6() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let state_dir = tempfile::tempdir().unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .args(["-o", "json", "profile", "delete", "--yes", "nosuchprof"])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(6);
    let out = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(v["error"], "not_found");
}

/// CRITICAL invariant: `--ignore-not-found` must ONLY silence the not-found
/// branch. Deleting the ACTIVE profile is a precondition failure that MUST still
/// exit 1 even with the flag set — `base` is active in `create_valid_config`.
#[test]
fn profile_delete_active_with_ignore_not_found_still_1() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let state_dir = tempfile::tempdir().unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .args([
            "-o",
            "json",
            "profile",
            "delete",
            "--yes",
            "--ignore-not-found",
            "base",
        ])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(1);
    let out = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(
        v["error"], "active_profile",
        "active-profile guard must not be silenced by --ignore-not-found"
    );
}

/// CRITICAL invariant (symmetric with the active-profile case): the module
/// in-use guard MUST still fire with `--ignore-not-found` set — the flag only
/// silences the pure not-found branch, never a precondition failure. A profile
/// references the module, so deletion is refused (exit 1, `in_use`), NOT the
/// idempotent no-op.
#[test]
fn module_delete_in_use_with_ignore_not_found_still_errors() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("modules/used")).unwrap();
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: base\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("modules/used/module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: used\nspec:\n  packages: []\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
    // The active profile references the module, tripping the in-use guard.
    std::fs::write(
        dir.path().join("profiles/base.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec:\n  modules:\n    - used\n",
    )
    .unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .args([
            "-o",
            "json",
            "module",
            "delete",
            "--yes",
            "--ignore-not-found",
            "used",
        ])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(1);
    let out = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(
        v["error"], "in_use",
        "in-use guard must not be silenced by --ignore-not-found"
    );
    assert_ne!(
        v["reason"], "not_found",
        "must NOT emit the not-found no-op payload"
    );
}

/// CRITICAL invariant (symmetric with the active-profile case): the profile
/// inherited-by-others guard MUST still fire with `--ignore-not-found` set. A
/// child profile inherits the target, so deletion is refused (exit 1,
/// `inherited`), NOT the idempotent no-op. `shared` is deletable-by-existence
/// (not the active profile) so only the inherited guard is exercised.
#[test]
fn profile_delete_inherited_with_ignore_not_found_still_errors() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
    // `base` is active so the active-profile guard doesn't shadow this case.
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: base\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("profiles/base.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec: {}\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("profiles/shared.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: shared\nspec: {}\n",
    )
    .unwrap();
    // `child` inherits `shared`, tripping the inherited guard on `shared` delete.
    std::fs::write(
        dir.path().join("profiles/child.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: child\nspec:\n  inherits:\n    - shared\n",
    )
    .unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .args([
            "-o",
            "json",
            "profile",
            "delete",
            "--yes",
            "--ignore-not-found",
            "shared",
        ])
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(1);
    let out = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("one json payload");
    assert_eq!(
        v["error"], "inherited",
        "inherited guard must not be silenced by --ignore-not-found"
    );
    assert_ne!(
        v["reason"], "not_found",
        "must NOT emit the not-found no-op payload"
    );
}

/// Plain `cfgd status` (no --exit-code) keeps the fast RECORDED-drift dashboard
/// and exits 0 even when a managed file is live-drifted — the live scan is
/// `-e`-only by design. What it must NOT do is call that a detection: this run
/// asked the machine nothing, and the file on disk is drifted.
///
/// `--hints` because the pointer at the live check is a tutorial hint, and the
/// subject here is its WORDING.
#[test]
fn status_plain_keeps_recorded_dashboard_despite_live_drift() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec:\n  profile: base\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("dotfile"), "desired\n").unwrap();
    let target = dir.path().join("deployed.conf");
    std::fs::write(&target, "tampered\n").unwrap();
    let profile = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec:\n  files:\n    managed:\n      - source: dotfile\n        target: {}\n",
        cfgd_core::to_posix_string(&target)
    );
    std::fs::write(dir.path().join("profiles/base.yaml"), profile).unwrap();

    let assert = cfgd_bin()
        .unwrap()
        .arg("status")
        .arg("--no-color")
        .arg("--hints")
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(0);
    // The human Doc renders to stderr; stdout is reserved for structured `-o`.
    let out = cfgd_core::output::strip_ansi(&String::from_utf8_lossy(&assert.get_output().stderr));
    assert!(
        out.contains("`cfgd diff` checks the live machine"),
        "plain status shows the recorded dashboard and points at the live \
         check it did not run, got:\n{out}"
    );
    assert!(
        !out.contains("No drift detected") && !out.contains("Drifted"),
        "nothing detected anything: the file at `deployed.conf` is drifted right \
         now and this run never looked, got:\n{out}"
    );

    // The same run at the shipped default, which is hints off: the flag above
    // is what puts the tutorial on screen, so without it the report ends on
    // its last content line.
    let bare = cfgd_bin()
        .unwrap()
        .arg("status")
        .arg("--no-color")
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(0);
    let bare = cfgd_core::output::strip_ansi(&String::from_utf8_lossy(&bare.get_output().stderr));
    assert!(
        !bare.contains('→'),
        "a default run renders no closing usage hint, got:\n{bare}"
    );
}

/// `cfgd upgrade --help` surfaces the exit-code taxonomy in the long_about
/// block — catches regressions where someone removes the documentation.
#[test]
fn upgrade_help_documents_exit_codes() {
    cfgd_bin()
        .unwrap()
        .args(["upgrade", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("update available"))
        .stdout(predicate::str::contains("exit code"));
}

/// `cfgd status --help` advertises the --exit-code flag.
#[test]
fn status_help_documents_exit_code_flag() {
    cfgd_bin()
        .unwrap()
        .args(["status", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--exit-code"))
        .stdout(predicate::str::contains("drift"));
}

/// `--yes` is ONE global flag: `cfgd --yes profile delete x`, `cfgd profile
/// delete x --yes` and `CFGD_YES=1 cfgd profile delete x` all reach the same
/// confirmation gate, and the env spelling still passes through `main.rs`'s
/// boolish normalization. Engagement is proven by contrast: a null stdin is
/// not a terminal and ends at once, so it cannot answer the prompt and the
/// same delete WITHOUT any of them is refused.
#[test]
fn yes_flag_is_global_in_every_spelling() {
    let write_scratch = |dir: &std::path::Path| {
        std::fs::write(
            dir.join("profiles/scratch.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: scratch\nspec: {}\n",
        )
        .unwrap();
    };
    let run = |dir: &std::path::Path, before: &[&str], after: &[&str], env: Option<&str>| {
        let mut cmd = cfgd_bin().unwrap();
        cmd.env_remove(cfgd_core::CFGD_YES_ENV);
        cmd.args(before)
            .args(["profile", "delete", "scratch"])
            .args(after)
            .arg("--config")
            .arg(dir.join("cfgd.yaml"))
            .stdin(std::process::Stdio::null());
        if let Some(v) = env {
            cmd.env(cfgd_core::CFGD_YES_ENV, v);
        }
        cmd.assert()
    };

    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    write_scratch(dir.path());
    run(dir.path(), &[], &[], None).failure();
    assert!(dir.path().join("profiles/scratch.yaml").exists());

    for (before, after, env) in [
        (&["--yes"][..], &[][..], None),
        (&[], &["--yes"], None),
        (&[], &["-y"], None),
        (&[], &[], Some("1")),
    ] {
        write_scratch(dir.path());
        run(dir.path(), before, after, env).success();
        assert!(
            !dir.path().join("profiles/scratch.yaml").exists(),
            "{before:?} {after:?} CFGD_YES={env:?} did not skip the prompt"
        );
    }
}

/// `CFGD_QUIET` accepts shell-truthy spellings (like `CFGD_YES`/`CFGD_VERBOSE`),
/// not just the bare `true`/`false` clap's bool parser would otherwise demand.
/// Before the normalization fix this exited 2 with "[possible values: true,
/// false]".
///
/// `plan` renders a multi-line "Plan" status block to stderr at Normal
/// verbosity; `-q` suppresses it entirely. The test proves engagement (not just
/// a clean exit) by asserting `CFGD_QUIET=1` stderr matches `-q` stderr AND
/// differs from a loud (no-flag) run — i.e. the status block was actually
/// suppressed, not merely that the process exited 0.
#[test]
fn cfgd_quiet_boolish_engages_quiet() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    let stderr_of = |env_quiet: Option<&str>, flag: bool| -> Vec<u8> {
        let mut cmd = cfgd_bin().unwrap();
        cmd.arg("plan").arg("--config").arg(dir.path());
        if flag {
            cmd.arg("-q");
        }
        if let Some(v) = env_quiet {
            cmd.env(cfgd_core::CFGD_QUIET_ENV, v);
        }
        cmd.assert().success().get_output().stderr.clone()
    };

    let loud = stderr_of(None, false);
    let quiet_env = stderr_of(Some("1"), false);
    let quiet_flag = stderr_of(None, true);

    // Loud run must actually emit the status block (otherwise the contrast
    // below would be vacuous).
    assert!(
        String::from_utf8_lossy(&loud).contains("Plan"),
        "loud `plan` must emit the Plan status block on stderr; got: {:?}",
        String::from_utf8_lossy(&loud)
    );
    assert_eq!(
        quiet_env, quiet_flag,
        "CFGD_QUIET=1 stderr must match -q stderr"
    );
    assert_ne!(
        quiet_env, loud,
        "CFGD_QUIET=1 must suppress the status block a loud run emits"
    );
}

/// `CFGD_VERBOSE` accepts boolish on/off spellings (documented as "an on/off
/// flag") in addition to bare integers. Before the fix `CFGD_VERBOSE=on` exited
/// 2 with "invalid digit found in string".
///
/// `plan --module nope` logs a `DEBUG resolving modules` line (naming "nope")
/// on stderr before failing with a typed "module not found" error — visible
/// only when the verbosity-driven tracing filter is at `debug`. The test
/// proves engagement: the line appears under `CFGD_VERBOSE=on` (and under the
/// `-v` flag) but is absent in a plain run. The command fails in every case
/// (an unresolved `--module` name is a hard error, not a warning) — only
/// stderr's debug-line presence is under test.
#[test]
fn cfgd_verbose_boolish_on_engages_verbose() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    let stderr_of = |env_verbose: Option<&str>, flag: bool| -> Vec<u8> {
        let mut cmd = cfgd_bin().unwrap();
        cmd.args(["plan", "--module", "nope"])
            .arg("--config")
            .arg(dir.path());
        if flag {
            cmd.arg("-v");
        }
        if let Some(v) = env_verbose {
            cmd.env(cfgd_core::CFGD_VERBOSE_ENV, v);
        }
        cmd.assert().failure().get_output().stderr.clone()
    };

    let plain = stderr_of(None, false);
    let verbose_env = stderr_of(Some("on"), false);
    let verbose_flag = stderr_of(None, true);

    // Asserts on the DEBUG *level* plus the requested module name, not the
    // event's message body: the subscriber runs `.with_target(false)`, so a
    // message string is the only thing distinguishing one DEBUG line from
    // another, and the exact prose cfgd-core's module resolver logs has no
    // contract with this test's real claim — that `-v`/`CFGD_VERBOSE`
    // engages debug-level tracing at all. `resolve_modules` always logs the
    // names it was asked to resolve before doing anything else with them, so
    // the requested name surviving into a DEBUG line is a stable proxy for
    // "debug tracing fired during resolution" that a message-wording change
    // in cfgd-core cannot break.
    let has_debug = |bytes: &[u8]| {
        let text = String::from_utf8_lossy(bytes);
        text.contains("DEBUG") && text.contains("nope")
    };
    assert!(
        !has_debug(&plain),
        "plain run must not emit the debug line; got: {:?}",
        String::from_utf8_lossy(&plain)
    );
    assert!(
        has_debug(&verbose_flag),
        "-v must emit the debug line; got: {:?}",
        String::from_utf8_lossy(&verbose_flag)
    );
    assert!(
        has_debug(&verbose_env),
        "CFGD_VERBOSE=on must engage verbose (debug tracing); got: {:?}",
        String::from_utf8_lossy(&verbose_env)
    );
}

/// Deprecated `--jsonpath` emits its deprecation notice on stderr even though it
/// forces a structured (Jsonpath) format that auto-quiets non-Fail statuses.
/// The stdout data channel stays pure (the jsonpath result only).
#[test]
fn jsonpath_flag_warns_on_stderr_pure_stdout() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    let out = cfgd_bin()
        .unwrap()
        .args(["profile", "list", "--jsonpath", "{[0].name}"])
        .arg("--config")
        .arg(dir.path())
        .assert()
        .success()
        .get_output()
        .clone();

    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "base",
        "stdout must be the pure jsonpath result"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("deprecated"),
        "stderr must carry the deprecation notice; got: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The canonical `-o jsonpath=EXPR` form is NOT deprecated, so it must not emit
/// the deprecation notice — guards against a false-positive warning leaking onto
/// every structured invocation.
#[test]
fn canonical_jsonpath_output_no_deprecation_warning() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());

    let out = cfgd_bin()
        .unwrap()
        .args(["profile", "list", "-o", "jsonpath={[0].name}"])
        .arg("--config")
        .arg(dir.path())
        .assert()
        .success()
        .get_output()
        .clone();

    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "base");
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("deprecated"),
        "canonical -o jsonpath must not warn; got: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
}

// ---------------------------------------------------------------------------
// `cfgd backup run` exit-code coverage.
//
// `cmd_backup_run`'s nonzero exit is set in `main` from the `ReportedExit` it
// returns, so the code is seen out-of-process — see `crates/cfgd/tests/backup_snapshots.rs`
// for the in-process capture tests that cover the clean/output-shape side.
// ---------------------------------------------------------------------------

/// Helper: create a config + profile declaring `spec.backups[]` from the given
/// YAML block, plus a real source file at `<dir>/data/notes.txt` for
/// scenarios that reference `backup_source_path(dir)`.
fn create_backup_config(dir: &std::path::Path, backups_yaml: &str) {
    std::fs::create_dir_all(dir.join("profiles")).unwrap();
    let source_file = backup_source_path(dir);
    std::fs::create_dir_all(source_file.parent().unwrap()).unwrap();
    std::fs::write(&source_file, "hello backup").unwrap();
    std::fs::write(
        dir.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec:\n  profile: base\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("profiles/base.yaml"),
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec:\n  backups:\n{backups_yaml}"
        ),
    )
    .unwrap();
}

fn backup_source_path(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join("data").join("notes.txt")
}

/// All declared backups run clean (no hooks) — `cfgd backup run` exits `0`.
#[test]
fn backup_run_all_clean_exits_0() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let source = backup_source_path(dir.path());
    let backups_yaml = format!(
        "    - name: clean\n      source: {}\n      retention: 3\n",
        cfgd_core::to_posix_string(&source)
    );
    create_backup_config(dir.path(), &backups_yaml);

    cfgd_bin()
        .unwrap()
        .arg("backup")
        .arg("run")
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(0);
}

/// A `postBackup` hook fails after a good copy — the run is recorded
/// `Success` but not *clean* (`BackupRunRecord::is_clean() == false`), which
/// `cmd_backup_run` must still surface as a nonzero exit.
#[test]
fn backup_run_dirty_success_exits_nonzero() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let source = backup_source_path(dir.path());
    let backups_yaml = format!(
        "    - name: dirty\n      source: {}\n      retention: 3\n      postBackup:\n        - \"exit 1\"\n",
        cfgd_core::to_posix_string(&source)
    );
    create_backup_config(dir.path(), &backups_yaml);

    let assert = cfgd_bin()
        .unwrap()
        .arg("backup")
        .arg("run")
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(1);
    let err = cfgd_core::output::strip_ansi(&String::from_utf8_lossy(&assert.get_output().stderr));
    assert!(
        err.contains("dirty"),
        "stderr must name the dirty backup, got:\n{err}"
    );
}

/// The source path doesn't exist — the run is recorded `Failed` with no
/// artifact, which `cmd_backup_run` must surface as a nonzero exit.
#[test]
fn backup_run_failed_unit_exits_nonzero() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let missing_source = dir.path().join("does-not-exist.txt");
    let backups_yaml = format!(
        "    - name: broken\n      source: {}\n      retention: 3\n",
        cfgd_core::to_posix_string(&missing_source)
    );
    create_backup_config(dir.path(), &backups_yaml);

    let assert = cfgd_bin()
        .unwrap()
        .arg("backup")
        .arg("run")
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(1);
    let err = cfgd_core::output::strip_ansi(&String::from_utf8_lossy(&assert.get_output().stderr));
    assert!(
        err.contains("broken"),
        "stderr must name the failed backup, got:\n{err}"
    );
}

/// `cfgd backup run <missing-name>` — `ExitCode::NotFound` (6), and the
/// valid-names hint must render in human mode (stderr), not just JSON.
#[test]
fn backup_run_unknown_name_exits_6_with_hint_in_stderr() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let source = backup_source_path(dir.path());
    let backups_yaml = format!(
        "    - name: clean\n      source: {}\n      retention: 3\n",
        cfgd_core::to_posix_string(&source)
    );
    create_backup_config(dir.path(), &backups_yaml);

    let assert = cfgd_bin()
        .unwrap()
        .arg("backup")
        .arg("run")
        .arg("nosuchbackup")
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .code(6);
    let err = cfgd_core::output::strip_ansi(&String::from_utf8_lossy(&assert.get_output().stderr));
    assert!(
        err.contains("nosuchbackup"),
        "stderr must name the unknown backup, got:\n{err}"
    );
    assert!(
        err.contains("clean"),
        "stderr must list the valid backup name via the hint, got:\n{err}"
    );
}

/// A config + profile + module whose `plan` always finds exactly one pending
/// file deploy, so it renders `perform_preview_hint`'s closing `→` line.
/// `usage_hints` writes (or omits) `spec.output.usageHints` in the config.
fn create_hint_producing_config(dir: &std::path::Path, usage_hints: Option<bool>) {
    std::fs::create_dir_all(dir.join("profiles")).unwrap();
    std::fs::create_dir_all(dir.join("modules/example/files")).unwrap();
    let hints_line = match usage_hints {
        Some(v) => format!("  output:\n    usageHints: {v}\n"),
        None => String::new(),
    };
    std::fs::write(
        dir.join("cfgd.yaml"),
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec:\n{hints_line}  profile: base\n"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("profiles/base.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec:\n  modules:\n    - example\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("modules/example/module.yaml"),
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: example\nspec:\n  files:\n    - source: files/example.txt\n      target: {}/deployed/example.txt\n",
            cfgd_core::to_posix_string(dir)
        ),
    )
    .unwrap();
    std::fs::write(dir.join("modules/example/files/example.txt"), "hello\n").unwrap();
}

/// The one end-to-end pin for `main.rs`'s two-line wiring
/// (`cli::resolve_hints_enabled` -> `Printer::with_hints_enabled`): every
/// other hints test exercises the resolver or the renderer in isolation.
/// This drives the real compiled binary so a dropped `.with_hints_enabled()`
/// call, a swapped argument order, or a wrong config path would go red here
/// even though it would pass every unit-level pin.
#[test]
fn hints_are_off_by_default_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    create_hint_producing_config(dir.path(), None);

    let assert = cfgd_bin()
        .unwrap()
        .arg("plan")
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .success();
    let out = cfgd_core::output::strip_ansi(&String::from_utf8_lossy(&assert.get_output().stderr));
    assert!(!out.contains('→'), "hint must be gone, got:\n{out}");
    // `trim_end()` would strip any number of trailing newlines, making this
    // check pass even with a stranded blank line, so the exact tail is
    // compared: one closing newline and no second one, so a surviving blank
    // (which would leave the string ending "planned\n\n") is falsifiable.
    assert!(
        out.ends_with("1 action planned\n") && !out.ends_with("\n\n"),
        "the verdict line must be the last line, with no leftover blank, got:\n{out:?}"
    );
}

/// `--hints` reaching a real command's rendered output.
#[test]
fn hints_flag_renders_the_hint_and_its_leading_blank_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    create_hint_producing_config(dir.path(), None);

    let assert = cfgd_bin()
        .unwrap()
        .arg("--hints")
        .arg("plan")
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .success();
    let out = cfgd_core::output::strip_ansi(&String::from_utf8_lossy(&assert.get_output().stderr));
    assert!(
        out.contains("\n\n→ Run `cfgd apply`"),
        "--hints must render the hint behind its leading blank, got:\n{out}"
    );
}

/// `CFGD_USAGE_HINTS=true` reaching a real command's rendered output.
#[test]
fn cfgd_usage_hints_env_true_renders_the_hint_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    create_hint_producing_config(dir.path(), None);

    let assert = cfgd_bin()
        .unwrap()
        .env(cfgd_core::CFGD_USAGE_HINTS_ENV, "true")
        .arg("plan")
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .success();
    let out = cfgd_core::output::strip_ansi(&String::from_utf8_lossy(&assert.get_output().stderr));
    assert!(
        out.contains("\n\n→ Run `cfgd apply`"),
        "CFGD_USAGE_HINTS=true must render the hint behind its leading blank, got:\n{out}"
    );
}

/// `spec.output.usageHints: true` reaching a real command's rendered output.
#[test]
fn spec_usage_hints_true_renders_the_hint_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    create_hint_producing_config(dir.path(), Some(true));

    let assert = cfgd_bin()
        .unwrap()
        .arg("plan")
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .success();
    let out = cfgd_core::output::strip_ansi(&String::from_utf8_lossy(&assert.get_output().stderr));
    assert!(
        out.contains("\n\n→ Run `cfgd apply`"),
        "spec.output.usageHints: true must render the hint behind its leading blank, got:\n{out}"
    );
}

/// The two states a lone `--no-hints` could never reach: overruling a stored
/// `usageHints: false` for one invocation, and overruling a stored
/// `usageHints: true` for one invocation.
#[test]
fn each_half_of_the_hints_pair_outranks_the_stored_value_end_to_end() {
    let on_over_stored_off = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    create_hint_producing_config(on_over_stored_off.path(), Some(false));

    let assert = cfgd_bin()
        .unwrap()
        .arg("--hints")
        .arg("plan")
        .arg("--config")
        .arg(on_over_stored_off.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .success();
    let out = cfgd_core::output::strip_ansi(&String::from_utf8_lossy(&assert.get_output().stderr));
    assert!(
        out.contains("\n\n→ Run `cfgd apply`"),
        "--hints must outrank a stored usageHints: false, got:\n{out}"
    );

    let off_over_stored_on = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    create_hint_producing_config(off_over_stored_on.path(), Some(true));

    let assert = cfgd_bin()
        .unwrap()
        .arg("--no-hints")
        .arg("plan")
        .arg("--config")
        .arg(off_over_stored_on.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .assert()
        .success();
    let out = cfgd_core::output::strip_ansi(&String::from_utf8_lossy(&assert.get_output().stderr));
    assert!(!out.contains('→'), "hint must be gone, got:\n{out}");
    assert!(
        out.ends_with("1 action planned\n") && !out.ends_with("\n\n"),
        "the verdict line must be the last line, with no leftover blank, got:\n{out:?}"
    );
}

/// A config carrying the same single-file profile
/// `cfgd_test_fixtures::tiny_profile_setup` builds, for a suite that spawns
/// the real binary.
fn config_with_tiny_profile(dir: &std::path::Path) {
    std::fs::create_dir_all(dir.join("files")).unwrap();
    std::fs::write(dir.join("files/hello.txt"), "hello world").unwrap();
    std::fs::create_dir_all(dir.join("profiles")).unwrap();
    std::fs::write(
        dir.join("profiles/tiny.yaml"),
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: tiny\nspec:\n  inherits: []\n  modules: []\n  files:\n    managed:\n      - source: files/hello.txt\n        target: {}\n        strategy: Copy\n",
            cfgd_core::to_posix_string(dir.join("out").join("hello.txt"))
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: tiny\n",
    )
    .unwrap();
}

/// Record `cfgd plan -o json` under `state_dir` to `dest`, exactly the bytes
/// a shell redirect would capture.
fn record_plan_via_binary(
    config_dir: &std::path::Path,
    state_dir: &std::path::Path,
    dest: &std::path::Path,
) {
    let out = cfgd_bin()
        .unwrap()
        .args(["-o", "json", "plan"])
        .arg("--config")
        .arg(config_dir.join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir)
        .assert()
        .success();
    std::fs::write(dest, &out.get_output().stdout).unwrap();
}

/// Run `apply --plan <file>` under `state_dir` and assert it is refused as
/// `stale` through the real exit code and the real JSON error payload — the
/// half no in-process pin (`apply_plan_file.rs`) checks, because those go
/// through `render_cli_error` and never through the process the field
/// actually exits from.
fn assert_stale_apply_exits_1(
    config_dir: &std::path::Path,
    state_dir: &std::path::Path,
    plan_file: &std::path::Path,
) -> serde_json::Value {
    let assert = cfgd_bin()
        .unwrap()
        .arg("--config")
        .arg(config_dir.join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir)
        .args(["-o", "json", "apply"])
        .arg("--plan")
        .arg(plan_file)
        .assert()
        .code(1);
    let payload: serde_json::Value =
        serde_json::from_slice(&assert.get_output().stdout).expect("stdout carries the error doc");
    assert_eq!(payload["error"], "stale", "{payload}");
    payload
}

#[test]
fn apply_plan_stale_by_store_exits_1_through_the_real_binary() {
    let config_dir = tempfile::tempdir().unwrap();
    config_with_tiny_profile(config_dir.path());
    let state_a = tempfile::tempdir().unwrap();
    let state_b = tempfile::tempdir().unwrap();

    // Both stores exist before the plan is taken: a plan taken with no store
    // creates none and is held to no store's identity.
    let id_a = store_id_of(state_a.path());
    let id_b = store_id_of(state_b.path());
    assert_ne!(id_a, id_b, "two state dirs, two store identities");

    let plan_file = state_a.path().join("plan.json");
    record_plan_via_binary(config_dir.path(), state_a.path(), &plan_file);

    let payload = assert_stale_apply_exits_1(config_dir.path(), state_b.path(), &plan_file);
    assert_eq!(
        payload["recordedStoreId"], id_a,
        "the plan was derived against store A: {payload}"
    );
    assert_eq!(
        payload["storeId"], id_b,
        "this run opened store B: {payload}"
    );
}

/// The identity `store_id()` reads for the store under `state_dir`.
fn store_id_of(state_dir: &std::path::Path) -> String {
    cfgd_core::state::StateStore::open(&state_dir.join("state.db"))
        .unwrap()
        .store_id()
        .unwrap()
}

#[test]
fn apply_plan_stale_by_serial_exits_1_through_the_real_binary() {
    let config_dir = tempfile::tempdir().unwrap();
    config_with_tiny_profile(config_dir.path());
    let state_dir = tempfile::tempdir().unwrap();

    let plan_file = state_dir.path().join("plan.json");
    record_plan_via_binary(config_dir.path(), state_dir.path(), &plan_file);

    // Someone applied for real in the window between the plan and the replay.
    cfgd_bin()
        .unwrap()
        .arg("--config")
        .arg(config_dir.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir.path())
        .args(["apply", "--yes"])
        .assert()
        .success();

    let payload = assert_stale_apply_exits_1(config_dir.path(), state_dir.path(), &plan_file);
    assert_eq!(payload["recordedSerial"], 0, "{payload}");
    assert!(payload["serial"].as_i64().unwrap_or(0) >= 1, "{payload}");
}

/// A config carrying the two legacy theme spellings, each of which the load
/// reports as a deprecation notice.
const LEGACY_THEME_CONFIG: &str = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: legacy\nspec:\n  profile: default\n  theme:\n    name: dracula\n    overrides:\n      subheader: \"#ff79c6\"\n";

/// The two notices `LEGACY_THEME_CONFIG` earns, as stderr spells them.
const LEGACY_THEME_NOTICES: [&str; 2] = [
    "spec.theme moved to spec.output.theme",
    "theme.overrides.subheader is no longer supported",
];

/// How many stderr lines carry each of `LEGACY_THEME_NOTICES`.
fn legacy_notice_counts(stderr: &[u8]) -> Vec<(&'static str, usize)> {
    let stderr = String::from_utf8_lossy(stderr);
    LEGACY_THEME_NOTICES
        .iter()
        .map(|notice| {
            (
                *notice,
                stderr.lines().filter(|l| l.contains(notice)).count(),
            )
        })
        .collect()
}

/// `--config <file>` names the config document; `module create --apply` reads
/// that file, and a `cfgd.yaml` beside it is a different document.
#[test]
fn module_create_apply_reads_the_file_the_config_flag_names() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let other = dir.path().join("other.yaml");
    std::fs::write(
        &other,
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: other\nspec:\n  profile: base\n  theme:\n    name: dracula\n",
    )
    .unwrap();

    let out = cfgd_bin()
        .unwrap()
        .arg("--config")
        .arg(&other)
        .args([
            "module",
            "create",
            "mymod",
            "--apply",
            "--yes",
            "--description",
            "x",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    // Without a terminal on stdout the human report goes to stderr.
    let report = String::from_utf8_lossy(&out.stderr);
    let config_row = report
        .lines()
        .find(|l| l.trim_start().starts_with("Config "))
        .unwrap_or_else(|| panic!("no Config row in the apply header:\n{report}"));
    assert!(
        config_row.contains("other.yaml"),
        "the apply header names the file --config named: {config_row}"
    );
    assert!(
        report.contains(LEGACY_THEME_NOTICES[0]),
        "the notice for other.yaml's own flat theme key reaches stderr:\n{report}"
    );
}

/// An `--apply` nobody can confirm is refused before the verb writes, so the
/// run the hint asks for finds nothing in its way.
#[test]
fn an_unattended_apply_is_refused_before_anything_is_created() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let scaffold = dir.path().join("scaffold");
    let cloned = dir.path().join("cloned");
    let from = cfgd_core::test_helpers::file_url(&cfgd_test_fixtures::make_bare_source_repo(
        dir.path(),
        "upstream",
        None,
    ));
    let module = dir.path().join("modules/mymod");
    let path = |p: &std::path::Path| p.to_str().unwrap().to_owned();
    for (args, creates) in [
        (
            vec!["init".to_owned(), path(&scaffold), "--apply".into()],
            &scaffold,
        ),
        (
            vec![
                "init".to_owned(),
                path(&cloned),
                "--from".into(),
                from,
                "--apply-module".into(),
                "nvim".into(),
            ],
            &cloned,
        ),
        (
            ["module", "create", "mymod", "--description", "x", "--apply"]
                .map(str::to_owned)
                .to_vec(),
            &module,
        ),
    ] {
        let out = cfgd_bin()
            .unwrap()
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .arg("--config")
            .arg(dir.path().join("cfgd.yaml"))
            .args(["-o", "json"])
            .args(&args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        let refusal: serde_json::Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{args:?}: {e}: {out:?}"));
        assert_eq!(
            refusal["error"], "confirmation_required",
            "{args:?}: {refusal}"
        );
        assert!(!creates.exists(), "{args:?} created {}", creates.display());
    }
}

/// `source replace` removes and re-adds a subscription inside one run, and
/// reports each deprecation the config earns once.
#[test]
fn source_replace_prints_each_config_deprecation_notice_once() {
    let (config_dir, _state_dir) = cfgd_test_fixtures::source_test_config_setup();
    let config = config_dir.path().join("cfgd.yaml");
    std::fs::write(&config, LEGACY_THEME_CONFIG).unwrap();
    let bare_root = tempfile::tempdir().unwrap();
    let old = cfgd_test_fixtures::make_bare_source_repo(bare_root.path(), "replace-old", None);
    let new = cfgd_test_fixtures::make_bare_source_repo(bare_root.path(), "replace-new", None);
    let run = |args: &[&str]| {
        cfgd_bin()
            .unwrap()
            .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
            .arg("--config")
            .arg(&config)
            .arg("--yes")
            .args(args)
            .output()
            .unwrap()
    };
    let old_url = cfgd_core::test_helpers::file_url(&old);
    let new_url = cfgd_core::test_helpers::file_url(&new);
    let added = run(&["source", "add", &old_url, "--name", "acme"]);
    assert!(added.status.success(), "{added:?}");
    // The add moved the flat key; the replace is to meet it again.
    let mut document: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    let spec = document["spec"].as_mapping_mut().unwrap();
    let theme = spec
        .remove("output")
        .and_then(|output| output.get("theme").cloned())
        .expect("the add wrote the nested theme");
    spec.insert("theme".into(), theme);
    std::fs::write(&config, serde_yaml::to_string(&document).unwrap()).unwrap();

    let replaced = run(&["source", "replace", "acme", &new_url]);
    assert!(replaced.status.success(), "{replaced:?}");
    assert_eq!(
        legacy_notice_counts(&replaced.stderr),
        LEGACY_THEME_NOTICES.map(|n| (n, 1)).to_vec(),
        "{}",
        String::from_utf8_lossy(&replaced.stderr)
    );
}

/// `profile update --module <remote>` adds the module inside the update's run,
/// and reports each deprecation the config earns once.
#[test]
fn profile_update_with_a_remote_module_prints_each_config_deprecation_notice_once() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
    let config = dir.path().join("cfgd.yaml");
    std::fs::write(&config, LEGACY_THEME_CONFIG).unwrap();
    std::fs::write(
        dir.path().join("profiles/default.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec: {}\n",
    )
    .unwrap();
    let bare_root = tempfile::tempdir().unwrap();
    let bare = cfgd_test_fixtures::make_bare_module_repo(bare_root.path(), "mymod", "v1.0.0");
    let module_url = format!("{}@v1.0.0", cfgd_core::to_file_url(&bare));

    let out = cfgd_bin()
        .unwrap()
        .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
        .arg("--config")
        .arg(&config)
        .arg("--yes")
        .args(["profile", "update", "default", "--module", &module_url])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        legacy_notice_counts(&out.stderr),
        LEGACY_THEME_NOTICES.map(|n| (n, 1)).to_vec(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A `~` arriving in `CFGD_STATE_DIR`, `CFGD_RUNTIME_DIR` or `CFGD_CACHE_DIR`
/// from the environment reaches the installed systemd unit as the home it named
/// at install time: the unit file a user reads (and systemd runs) carries the
/// expanded paths, so the daemon does not resolve `~` under whatever home its
/// service manager gives it. Every unix host but macOS installs the daemon as
/// a systemd unit, and the unit goes to `~/.config/systemd/user` under the
/// child's own home whatever `XDG_CONFIG_HOME` the child exports. On Linux the
/// `systemctl` seam gives no answer the install can read, so the user manager
/// cannot say where it loads units and the install says so on one line;
/// elsewhere there is no user manager to ask and no such line.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn an_installed_unit_carries_the_expanded_directory_variables() {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("cfgd-config");
    create_valid_config(&config);

    let mut cmd = cfgd_bin().unwrap();
    let config_home = std::path::PathBuf::from(
        cmd.get_envs()
            .find(|(k, _)| *k == "XDG_CONFIG_HOME")
            .and_then(|(_, v)| v)
            .expect("the isolating constructor sets XDG_CONFIG_HOME"),
    );
    let out = cmd
        .env("HOME", home.path())
        .env(cfgd_core::CFGD_STATE_DIR_ENV, "~/s")
        .env(cfgd_core::CFGD_RUNTIME_DIR_ENV, "~/r")
        .env(cfgd_core::CFGD_CACHE_DIR_ENV, "~/c")
        .env(cfgd_core::SYSTEMCTL_BIN_ENV, "true")
        .args(["--config"])
        .arg(config.join("cfgd.yaml"))
        .args(["daemon", "install"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "daemon install failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let stderr = String::from_utf8_lossy(&out.stderr);
    #[cfg(target_os = "linux")]
    assert!(
        stderr.contains("Placed the user unit in ~/.config/systemd/user"),
        "the install names where the unit went: {stderr}"
    );
    #[cfg(not(target_os = "linux"))]
    assert!(
        !stderr.contains("Placed the user unit"),
        "no user manager was asked, so no placement line: {stderr}"
    );
    assert!(
        !config_home.join("systemd").exists(),
        "nothing is written under the exported XDG_CONFIG_HOME"
    );
    let unit_path = home
        .path()
        .join(".config")
        .join("systemd")
        .join("user")
        .join("cfgd.service");
    let unit = std::fs::read_to_string(&unit_path)
        .unwrap_or_else(|e| panic!("{}: {e}", unit_path.display()));
    let exec_start = unit
        .lines()
        .find(|line| line.starts_with("ExecStart="))
        .unwrap_or_else(|| panic!("no ExecStart line in:\n{unit}"));
    for (flag, dir) in [
        ("--state-dir", "s"),
        ("--runtime-dir", "r"),
        ("--cache-dir", "c"),
    ] {
        let expected = home.path().join(dir);
        assert!(
            exec_start.contains(&format!("{flag} {}", expected.display())),
            "{flag} must carry {} in: {exec_start}",
            expected.display()
        );
    }
    assert!(
        !exec_start.contains('~'),
        "no `~` may reach the unit: {exec_start}"
    );
}

/// `--file <managed file>:<target>` moves where the file is deployed, for a
/// profile and a module alike, and the next apply deploys it there. A target
/// another entry holds, or a file deployed at several targets, is refused with
/// the document left as it was.
#[test]
fn a_managed_file_given_a_new_target_is_deployed_there() {
    for owner in ["profile", "module"] {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("cfg");
        std::fs::create_dir_all(config.join("profiles")).unwrap();
        std::fs::write(
            config.join("cfgd.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: base\n",
        )
        .unwrap();
        std::fs::write(
            config.join("profiles/base.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec:\n  modules: [tools]\n",
        )
        .unwrap();
        std::fs::create_dir_all(config.join("modules/tools")).unwrap();
        std::fs::write(
            config.join("modules/tools/module.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tools\nspec: {}\n",
        )
        .unwrap();
        let (name, document, kept) = match owner {
            "profile" => (
                "base",
                config.join("profiles/base.yaml"),
                config.join("profiles/base/files/app.conf"),
            ),
            _ => (
                "tools",
                config.join("modules/tools/module.yaml"),
                config.join("modules/tools/files/app.conf"),
            ),
        };
        let run = |args: &[&str]| {
            let out = cfgd_bin()
                .unwrap()
                .env("HOME", home.path())
                .env("USERPROFILE", home.path())
                .args(["--yes", "--migration-policy", "ignore", "--config"])
                .arg(config.join("cfgd.yaml"))
                .args(args)
                .output()
                .unwrap();
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            (out.status.code(), text)
        };
        let update = |spec: &str| run(&[owner, "update", name, "--file", spec]);
        let targets = || {
            let doc: serde_yaml::Value =
                serde_yaml::from_str(&std::fs::read_to_string(&document).unwrap()).unwrap();
            let files = &doc["spec"]["files"];
            let list = if owner == "profile" {
                &files["managed"]
            } else {
                files
            };
            list.as_sequence()
                .unwrap()
                .iter()
                .map(|f| f["target"].as_str().unwrap().replace('\\', "/"))
                .collect::<Vec<_>>()
        };
        let at = |rel: &str| cfgd_core::to_posix_string(home.path().join(rel));

        for file in ["app.conf", "other.conf"] {
            std::fs::write(home.path().join(file), file).unwrap();
            let (code, text) = update(&format!("~/{file}"));
            assert_eq!(code, Some(0), "{owner}: {text}");
        }
        let (code, text) = run(&["apply"]);
        assert_eq!(code, Some(0), "{owner}: {text}");

        let (code, text) = update("~/app.conf:~/moved.conf");
        assert_eq!(code, Some(0), "{owner}: {text}");
        assert!(text.contains("Updated file target: app.conf"), "{text}");
        assert!(!text.contains("already in"), "{owner}: {text}");
        assert_eq!(targets(), [at("moved.conf"), at("other.conf")], "{owner}");
        let (code, text) = run(&["apply"]);
        assert_eq!(code, Some(0), "{owner}: {text}");
        assert_eq!(
            std::fs::read_to_string(home.path().join("moved.conf")).unwrap(),
            "app.conf"
        );

        // The copy in the repository names the managed file as well, and with
        // no target of its own it asks for no move.
        let kept_spec = cfgd_core::to_posix_string(&kept);
        let (code, text) = update(&kept_spec);
        assert_eq!(code, Some(0), "{owner}: {text}");
        assert!(text.contains("already in"), "{owner}: {text}");
        let (code, text) = update(&format!("{kept_spec}:~/again.conf"));
        assert_eq!(code, Some(0), "{owner}: {text}");
        assert_eq!(targets(), [at("again.conf"), at("other.conf")], "{owner}");

        let before = std::fs::read(&document).unwrap();
        let (code, text) = update(&format!("{kept_spec}:~/other.conf"));
        assert_eq!(code, Some(1), "{owner}: {text}");
        assert!(text.contains("already deploys"), "{owner}: {text}");
        assert_eq!(std::fs::read(&document).unwrap(), before, "{owner}");

        // The same file declared at a second target.
        let twice = std::fs::read_to_string(&document)
            .unwrap()
            .replace("other.conf", "app.conf");
        std::fs::write(&document, &twice).unwrap();
        let (code, text) = update(&format!("{kept_spec}:~/third.conf"));
        assert_ne!(code, Some(0), "{owner}: {text}");
        assert!(text.contains("--file=-"), "{owner}: {text}");
        assert_eq!(std::fs::read_to_string(&document).unwrap(), twice);
    }
}

/// A `--file` cfgd refuses stops the command before it writes, creates or
/// fetches anything. Names differing only in case are one name on a
/// case-insensitive disk, so the refusal is the same on every system.
#[test]
fn a_refused_flag_leaves_no_trace_of_the_command() {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("cfg");
    std::fs::create_dir_all(config.join("profiles")).unwrap();
    std::fs::write(
        config.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: base\n",
    )
    .unwrap();
    let profile = config.join("profiles/base.yaml");
    std::fs::write(
        &profile,
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec: {}\n",
    )
    .unwrap();
    for (dir, name) in [("a", "App.conf"), ("b", "app.conf")] {
        std::fs::create_dir_all(home.path().join(dir)).unwrap();
        std::fs::write(home.path().join(dir).join(name), dir).unwrap();
    }
    let run = |args: &[&str]| {
        let out = cfgd_bin()
            .unwrap()
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
            .args(["--yes", "--migration-policy", "ignore", "--config"])
            .arg(config.join("cfgd.yaml"))
            .args(args)
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.code(), text)
    };
    let before = std::fs::read(&profile).unwrap();
    let both = ["--file", "~/a/App.conf", "--file", "~/b/app.conf"];
    let gone = cfgd_core::test_helpers::file_url(&home.path().join("no-such-repo"));

    for (args, says) in [
        (
            [&["module", "create", "tools"][..], &both].concat(),
            "Duplicate",
        ),
        (
            [&["profile", "update", "base"][..], &both].concat(),
            "Duplicate",
        ),
        (
            vec!["module", "create", "tools", "--file", "~/missing"],
            "File not found",
        ),
        (vec!["module", "create", "tools", "--env", "1BAD=x"], "1BAD"),
        (
            vec![
                "profile",
                "update",
                "base",
                "--module",
                &gone,
                "--file",
                "~/missing",
            ],
            "File not found",
        ),
        (
            vec![
                "profile", "update", "base", "--module", &gone, "--env", "1BAD=x",
            ],
            "1BAD",
        ),
    ] {
        let (code, text) = run(&args);
        assert_ne!(code, Some(0), "{args:?}: {text}");
        assert!(text.contains(says), "{args:?}: {text}");
        assert_eq!(std::fs::read(&profile).unwrap(), before, "{args:?}");
        assert!(!config.join("modules/tools").exists(), "{args:?}");
        for (dir, name) in [("a", "App.conf"), ("b", "app.conf")] {
            assert!(
                !home.path().join(dir).join(name).is_symlink(),
                "{args:?} moved {name}"
            );
        }
    }

    let (code, text) = run(&["profile", "update", "base", "--file", "~/a/App.conf"]);
    assert_eq!(code, Some(0), "{text}");
    let (code, text) = run(&["profile", "update", "base", "--file", "~/b/app.conf"]);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("already exists"), "{text}");
    assert!(!home.path().join("b/app.conf").is_symlink());
}

/// With nobody to ask, `init --apply` over a config that is already there
/// writes none of the overrides it was given; `CFGD_YES=1` answers it.
#[test]
fn an_unattended_init_apply_over_a_config_writes_nothing_until_answered() {
    for flags in [
        ["--theme", "nord"],
        ["--name", "renamed"],
        ["--apply-profile", "other"],
    ] {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("cfg");
        std::fs::create_dir_all(config.join("profiles")).unwrap();
        let document = config.join("cfgd.yaml");
        std::fs::write(
            &document,
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: base\n",
        )
        .unwrap();
        for name in ["base", "other"] {
            std::fs::write(
                config.join(format!("profiles/{name}.yaml")),
                format!("apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: {name}\nspec:\n  env:\n    - name: GREETING\n      value: hi\n"),
            )
            .unwrap();
        }
        let before = std::fs::read(&document).unwrap();
        let run = |yes: bool| {
            let mut cmd = cfgd_bin().unwrap();
            cmd.env("HOME", home.path())
                .env("USERPROFILE", home.path())
                .args(["--migration-policy", "ignore", "init", "--from"])
                .arg(&config)
                .arg("--apply")
                .args(flags);
            if yes {
                cmd.env(cfgd_core::CFGD_YES_ENV, "1");
            }
            cmd.output().unwrap()
        };
        let out = run(false);
        assert_eq!(out.status.code(), Some(1), "{flags:?}: {out:?}");
        assert_eq!(std::fs::read(&document).unwrap(), before, "{flags:?}");
        let out = run(true);
        assert_eq!(out.status.code(), Some(0), "{flags:?}: {out:?}");
        let written = std::fs::read_to_string(&document).unwrap();
        assert!(written.contains(flags[1]), "{flags:?}: {written}");
    }
}
