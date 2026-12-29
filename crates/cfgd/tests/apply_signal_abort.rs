#![cfg(unix)]
//! Signal-abort regression tests for `cfgd apply` and the two other verbs that
//! apply, `init --apply` and `module create --apply`.
//!
//! SIGINT during an apply is a cooperative cancellation: the in-flight atomic
//! action finishes, the reconciler stops before the next one (no torn file),
//! the apply-lock releases via RAII Drop, an `Aborted` run is journaled, and
//! the process exits 130 (128 + SIGINT). A second apply must then succeed,
//! proving the lock was freed.
//!
//! Runs the real binary as a child process so a real SIGINT can be delivered
//! to a process of its own, and the exit code `main` sets can be read.

use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

/// Fixed name of the readiness sentinel written by the `preApply` script,
/// relative to the config `dir`. Resolve via [`sentinel_path`].
const READY_SENTINEL: &str = "ready.sentinel";

/// Absolute path of the readiness sentinel for a config `dir`.
fn sentinel_path(dir: &Path) -> std::path::PathBuf {
    dir.join(READY_SENTINEL)
}

/// A profile whose `preApply` script writes a readiness sentinel and then
/// sleeps, so the apply is reliably in-flight when the signal is delivered, plus
/// a managed file action whose target must NOT be written once the abort takes
/// effect.
///
/// In `cmd_apply` the SIGINT handler is installed (apply.rs `register_abort_handlers`)
/// *before* the reconciler runs the `preApply` script. The sentinel is therefore
/// written only once the child is inside the abortable region with its handler
/// installed — a true readiness proof, unlike the lock PID which is written a few
/// statements earlier (before the handler) and could be observed in the
/// handler-less window.
fn sleeping_apply_config(dir: &Path) -> std::path::PathBuf {
    let files_dir = dir.join("files");
    std::fs::create_dir_all(&files_dir).unwrap();
    std::fs::write(files_dir.join("hello.txt"), "hello world").unwrap();

    let target = dir.join("out").join("hello.txt");
    let sentinel = sentinel_path(dir);
    let profile = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: tiny\nspec:\n  inherits: []\n  modules: []\n  scripts:\n    preApply:\n      - run: \"touch '{}' && sleep 5\"\n  files:\n    managed:\n      - source: files/hello.txt\n        target: {}\n        strategy: Copy\n",
        cfgd_core::to_posix_string(&sentinel),
        cfgd_core::to_posix_string(&target),
    );
    let profiles_dir = dir.join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("tiny.yaml"), &profile).unwrap();

    let config = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: tiny\n";
    std::fs::write(dir.join("cfgd.yaml"), config).unwrap();
    target
}

fn send_sigint(pid: u32) {
    // SAFETY: `kill(2)` with a valid PID and SIGINT has no memory effects.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGINT);
    }
}

/// Block (bounded) until the `preApply` readiness `sentinel` exists.
///
/// The script that writes it runs only after `cmd_apply` has installed the
/// SIGINT handler (apply.rs registers handlers before invoking the reconciler),
/// so the sentinel's existence proves the child is inside the abortable region
/// *with its handler installed* — exactly the precondition for the cooperative
/// lock-release assertions. This is robust against the slower binary startup
/// under llvm-cov instrumentation that a fixed sleep would race.
fn wait_for_sentinel(sentinel: &Path) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if sentinel.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!(
        "cfgd apply never wrote its readiness sentinel ({}) within deadline",
        sentinel.display()
    );
}

#[test]
fn apply_sigint_aborts_cleanly_releases_lock_and_exits_130() {
    let config_tmp = tempfile::tempdir().unwrap();
    let state_tmp = tempfile::tempdir().unwrap();
    let target = sleeping_apply_config(config_tmp.path());

    let mut child = cfgd_bin()
        .unwrap()
        .args(["apply", "--yes"])
        .arg("--config")
        .arg(config_tmp.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_tmp.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn cfgd apply");

    // Wait for the readiness sentinel before delivering SIGINT. The preApply
    // script writes it only after the handler is installed, so its presence
    // proves the child is in the abortable region with its handler live — a
    // fixed sleep would race the slower binary startup under llvm-cov.
    wait_for_sentinel(&sentinel_path(config_tmp.path()));
    send_sigint(child.id());

    // Wait (bounded) for the child to exit cooperatively.
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        match child.try_wait().unwrap() {
            Some(s) => break s,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                panic!("cfgd apply did not exit after SIGINT within deadline");
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    };

    let mut stderr = String::new();
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_string(&mut stderr);
    }

    // Exit code 130 = 128 + SIGINT.
    assert_eq!(
        status.code(),
        Some(130),
        "SIGINT must yield exit 130; stderr:\n{stderr}"
    );

    // Honest abort message surfaced to the user.
    assert!(
        stderr.contains("apply aborted by signal"),
        "abort message missing; stderr:\n{stderr}"
    );

    // The file action ran AFTER the sleeping preApply, so the abort stops before
    // it: target must not exist, and no torn temp file is left behind.
    assert!(
        !target.exists(),
        "target must not be written after a cooperative abort"
    );

    // The lock must have been released via Drop: a second apply succeeds rather
    // than failing with ApplyLockHeld. Use a non-sleeping config so it finishes.
    let config_tmp2 = tempfile::tempdir().unwrap();
    let target2 = {
        let files_dir = config_tmp2.path().join("files");
        std::fs::create_dir_all(&files_dir).unwrap();
        std::fs::write(files_dir.join("hello.txt"), "hi").unwrap();
        let tgt = config_tmp2.path().join("out").join("hello.txt");
        let profile = format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: tiny\nspec:\n  inherits: []\n  modules: []\n  files:\n    managed:\n      - source: files/hello.txt\n        target: {}\n        strategy: Copy\n",
            cfgd_core::to_posix_string(&tgt),
        );
        let profiles_dir = config_tmp2.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(profiles_dir.join("tiny.yaml"), &profile).unwrap();
        std::fs::write(
            config_tmp2.path().join("cfgd.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: tiny\n",
        )
        .unwrap();
        tgt
    };

    let second = cfgd_bin()
        .unwrap()
        .args(["apply", "--yes"])
        .arg("--config")
        .arg(config_tmp2.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_tmp.path())
        .output()
        .expect("second apply");
    assert!(
        second.status.success(),
        "second apply must succeed (lock freed); stderr:\n{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert!(target2.exists(), "second apply must write its target");
}

#[test]
fn apply_second_sigint_force_quits_via_default_disposition() {
    use std::os::unix::process::ExitStatusExt;

    let config_tmp = tempfile::tempdir().unwrap();
    let state_tmp = tempfile::tempdir().unwrap();
    let _target = sleeping_apply_config(config_tmp.path());

    let mut child = cfgd_bin()
        .unwrap()
        .args(["apply", "--yes"])
        .arg("--config")
        .arg(config_tmp.path().join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_tmp.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn cfgd apply");

    // Deliver TWO SIGINTs in quick succession after cfgd enters the preApply sleep.
    //
    // With the abort-responder fix, the first SIGINT kills the blocking child
    // immediately (SIGKILL to its process group) and cfgd exits 130 cooperatively
    // within ~200 ms — often before the second signal is even sent.  The second
    // SIGINT may therefore arrive after cfgd has already exited, or it may land
    // while cfgd is still on the cooperative abort path, in which case the default
    // signal disposition terminates it.
    //
    // Both outcomes are correct; the invariant is that cfgd exits well within the
    // 5 s window that the sleep would have consumed without the fix.
    wait_for_sentinel(&sentinel_path(config_tmp.path()));
    send_sigint(child.id());
    std::thread::sleep(Duration::from_millis(300));
    send_sigint(child.id());

    // Must exit long before the 5 s preApply sleep would have finished.
    let deadline = Instant::now() + Duration::from_secs(3);
    let status = loop {
        match child.try_wait().unwrap() {
            Some(s) => break s,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                panic!("cfgd did not exit within deadline after two SIGINTs");
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };

    // Accept either exit path:
    //   - cooperative abort: exit code 130 (128 + SIGINT), no terminating signal
    //   - default disposition: killed by SIGINT, no exit code
    let graceful = status.code() == Some(130);
    let by_signal = status.signal() == Some(libc::SIGINT);
    assert!(
        graceful || by_signal,
        "cfgd must exit 130 (cooperative) or be killed by SIGINT; got code={:?} signal={:?}",
        status.code(),
        status.signal(),
    );
}

/// Start `cfgd <args>`, send it `signal` once the sentinel of `dir` exists, and
/// return its output.
fn signalled(dir: &Path, state: &Path, args: &[&str], signal: i32) -> std::process::Output {
    let mut child = cfgd_bin()
        .unwrap()
        .args(args)
        .arg("--state-dir")
        .arg(state)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn cfgd");
    let sentinel = sentinel_path(dir);
    let deadline = Instant::now() + Duration::from_secs(30);
    while !sentinel.exists() {
        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
            let _ = child.kill();
            let out = child.wait_with_output().unwrap();
            panic!(
                "cfgd never reached its hook: {}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    // SAFETY: `kill(2)` with a valid PID and signal has no memory effects.
    unsafe {
        libc::kill(child.id() as libc::pid_t, signal);
    }
    child.wait_with_output().unwrap()
}

fn assert_last_apply_aborted(state: &Path) {
    let store = cfgd_core::state::StateStore::open(&state.join("state.db")).unwrap();
    assert_eq!(
        store.last_apply().unwrap().unwrap().status,
        cfgd_core::state::ApplyStatus::Aborted
    );
}

/// `init --apply` stops as `apply` does, and installs no daemon for a machine
/// it left half configured.
#[test]
fn init_apply_stopped_by_a_signal_records_the_abort_and_installs_no_daemon() {
    for (signal, code) in [(libc::SIGINT, 130), (libc::SIGTERM, 143)] {
        let config_tmp = tempfile::tempdir().unwrap();
        let state_tmp = tempfile::tempdir().unwrap();
        let dir = config_tmp.path();
        let target = sleeping_apply_config(dir);
        let out = signalled(
            dir,
            state_tmp.path(),
            &[
                "init",
                "--from",
                &dir.display().to_string(),
                "--apply",
                "--yes",
                "--install-daemon",
            ],
            signal,
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(code), "{stderr}");
        assert!(stderr.contains("apply aborted by signal"), "{stderr}");
        assert!(!stderr.contains("Installed daemon service"), "{stderr}");
        assert!(
            stderr.contains("Skipped the daemon service install"),
            "{stderr}"
        );
        assert!(!target.exists(), "the file action ran after the abort");
        assert_last_apply_aborted(state_tmp.path());
    }
}

/// `module create --apply` stops as `apply` does.
#[test]
fn module_create_apply_stopped_by_a_signal_records_the_abort() {
    for (signal, code) in [(libc::SIGINT, 130), (libc::SIGTERM, 143)] {
        let config_tmp = tempfile::tempdir().unwrap();
        let state_tmp = tempfile::tempdir().unwrap();
        let dir = config_tmp.path();
        sleeping_apply_config(dir);
        let later = dir.join("later");
        let out = signalled(
            dir,
            state_tmp.path(),
            &[
                "module",
                "create",
                "extra",
                "--post-apply",
                &format!(
                    "touch '{}' && sleep 5",
                    cfgd_core::to_posix_string(sentinel_path(dir))
                ),
                "--post-apply",
                &format!("touch '{}'", cfgd_core::to_posix_string(&later)),
                "--apply",
                "--yes",
                "-o",
                "json",
                "--config",
                &dir.join("cfgd.yaml").display().to_string(),
            ],
            signal,
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(code), "{stdout}\n{stderr}");
        let doc: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(doc["applied"], false, "{doc}");
        assert!(!later.exists(), "a script started after the abort");
        assert_last_apply_aborted(state_tmp.path());
    }
}

/// Ctrl-C during an `onChange` hook aborts the run as it does during any other
/// script, whatever the hook's `continueOnError` says, and no later hook runs.
#[test]
fn apply_sigint_during_an_on_change_hook_exits_130_and_records_the_abort() {
    for continue_on_error in [false, true] {
        let config_tmp = tempfile::tempdir().unwrap();
        let state_tmp = tempfile::tempdir().unwrap();
        let dir = config_tmp.path();
        let target = sleeping_apply_config(dir);
        let profile = dir.join("profiles").join("tiny.yaml");
        let later = dir.join("later");
        let body = std::fs::read_to_string(&profile)
            .unwrap()
            .replace("preApply:", "onChange:")
            .replace(
                "sleep 5\"\n",
                &format!(
                    "sleep 20\"\n        continueOnError: {continue_on_error}\n      - run: \"touch '{}'\"\n",
                    cfgd_core::to_posix_string(&later)
                ),
            );
        std::fs::write(&profile, body).unwrap();

        let child = cfgd_bin()
            .unwrap()
            .args(["apply", "--yes", "-o", "json"])
            .arg("--config")
            .arg(dir.join("cfgd.yaml"))
            .arg("--state-dir")
            .arg(state_tmp.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn cfgd apply");
        wait_for_sentinel(&sentinel_path(dir));
        send_sigint(child.id());
        let out = child.wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(130),
            "continueOnError {continue_on_error}: {stdout}\n{stderr}"
        );
        let doc: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(doc["aborted"], true, "{doc}");
        assert_eq!(doc["applied"], 1, "{doc}");
        assert!(target.exists(), "the file was deployed before the hook ran");
        assert!(!later.exists(), "a hook started after the abort");

        let store = cfgd_core::state::StateStore::open(&state_tmp.path().join("state.db")).unwrap();
        assert_eq!(
            store.last_apply().unwrap().unwrap().status,
            cfgd_core::state::ApplyStatus::Aborted
        );
    }
}
