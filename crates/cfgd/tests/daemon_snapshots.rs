//! Snapshot tests for `cfgd daemon` user-facing commands.
//!
//! Cases:
//!   - `daemon_status/not_running.{txt,json}` — real `cmd_daemon_status` against
//!     a CI host with no daemon running (IPC returns `Ok(None)`).
//!   - `daemon_status/running.{txt,json}` — hand-rolled via
//!     `build_daemon_status_doc(Some(&sample))`. Standing up the daemon IPC
//!     server from a snapshot test is intractable; the Doc seam covers the
//!     running-shape branch deterministically.
//!   - `daemon_status/running_no_timestamps.txt` — hand-rolled; covers the
//!     `last_reconcile=None && last_sync=None && update_available=None &&
//!     reconcile_interval_secs=None && sync_interval_secs=None` branch.
//!   - `daemon_status/running_with_update.txt` — hand-rolled; covers the
//!     update-available banner.
//!   - `daemon_install/installed_{linux,macos,windows}.{txt,json}` — hand-rolled
//!     via `build_daemon_install_doc(&payload, &[], &[], arrow)`. `install_daemon_service` writes to
//!     systemd/launchctl/sc.exe targets the test host can't usefully intercept,
//!     so the Doc payload is constructed with the literal platform field; the
//!     Doc itself carries the heading + platform-specific status messages +
//!     `with_data(&payload)`, identical to what `cmd_daemon_install` emits.
//!   - `daemon_install/installed_linux_placed_in_home.txt`,
//!     `installed_linux_placed_in_home_the_manager_loads.txt`,
//!     `installed_linux_placed_off_the_managers_path.txt` and
//!     `installed_linux_removed_the_earlier_unit.txt` — the same Linux payload
//!     over the notes a real user-scope `install_daemon_service` hands back in a test
//!     home, with a `systemctl` stand-in answering for the user manager: it
//!     could not be asked, it named no configuration directory but loads the
//!     home one, it loads neither, and it loads its own directory while the
//!     home holds an earlier unit. Linux only, the one OS that asks.
//!   - `daemon_install/installed_windows_stop_{refused,timed_out}.txt` and
//!     `installed_windows_stop_refused.json` — the Windows payload over the
//!     warning `windows_stop_report` gives a stop that did not happen and the
//!     lines `windows_start_report` gives a service still on its previous
//!     command line. The integration tests cannot reach the Windows service
//!     code, which compiles only on Windows and in `cfgd-core`'s own tests,
//!     so the values are the ones those tests drive the real install and
//!     start into through an sc.exe stand-in.
//!   - `daemon_install/installed_windows_running_unconfirmed.txt` — the same
//!     over a service running under a process id cfgd could not compare.
//!   - `daemon_install/installed_windows_running_unconfirmed_after_an_unread_registration.txt`
//!     — the same over a service found stopped whose state could not be read
//!     again after `sc.exe config`, which `sc.exe start` then answered 1056 for.
//!   - `daemon_install/installed_windows_{not_running,stopped}_after_busy_start.txt`
//!     — the Windows payload over the lines `windows_start_report` gives a
//!     start `sc.exe start` answered 1061 for, whose wait then timed out or read
//!     STOPPED with an exit code.
//!   - `daemon_install/installed_macos_{running_previous,disabled}.{txt,json}`
//!     — the macOS payload over the line launchd's start gives a job still on
//!     its previous definition and a job marked disabled, built by the same
//!     core functions the start calls.
//!   - `daemon_install/install_failed.{txt,json}` — hand-rolled via
//!     `error_doc("cfgd", "install_failed", ...)`.
//!   - `daemon_uninstall/uninstalled_{linux,macos,windows}.{txt,json}` —
//!     hand-rolled via `build_daemon_uninstall_doc(&payload, &[], scope)`.
//!   - `daemon_uninstall/uninstalled_windows_stop_refused.{txt,json}` — the
//!     Windows payload over the warning `windows_stop_report` gives a refused
//!     stop, which leaves the service marked for deletion.
//!   - `daemon_uninstall/nothing_to_remove_linux.{txt,json}` — an uninstall
//!     that found no service (`removed: false`).
//!   - `daemon_uninstall/nothing_to_remove_linux_manager_unreachable.txt` — the
//!     same over the note a real uninstall hands back when it found nothing
//!     and the user manager could not be asked (Linux only).
//!   - `daemon_uninstall/mask_left_linux.txt` — a real uninstall finding a
//!     mask in the unit's place, which it leaves (Linux only).
//!   - `daemon_uninstall/uninstall_failed.{txt,json}` — hand-rolled via
//!     `error_doc("cfgd", "uninstall_failed", ...)`.
//!
//! `cfgd daemon` (foreground `Run`) and `cfgd daemon service` have no
//! snapshots from this integration test. The reconcile loop is a
//! never-returning happy path from the CLI boundary; the Windows service
//! entry point is a background process with no user-facing emit. The
//! foreground loop has no golden at all: it reports through the journal, and
//! `the_reconcile_loop_reports_through_the_journal_and_never_the_printer`
//! (`crates/cfgd-core/src/daemon/tests.rs`) holds both halves of that — a
//! silent printer and the run's account in the log.
//!
//! Goldens live under `tests/output_snapshots/daemon_{status,install,uninstall}/`.
//! Regenerate with:
//!     INSTA_UPDATE=always cargo test -p cfgd --test daemon_snapshots

use std::path::Path;

use cfgd::cli::daemon::{
    DaemonInstallOutput, DaemonUninstallOutput, build_daemon_install_doc, build_daemon_status_doc,
    build_daemon_uninstall_doc, cmd_daemon_status,
};
use cfgd::cli::{Cli, HermeticParse};
use cfgd_core::daemon::{DaemonStatusResponse, SourceStatus};
use cfgd_core::output::Printer;

const SNAPSHOT_ROOT: &str = "tests/output_snapshots";

fn sample_status_basic() -> DaemonStatusResponse {
    DaemonStatusResponse {
        profile_reason: None,
        running: true,
        pid: 4242,
        uptime_secs: 3600,
        last_reconcile: Some("2026-05-12T10:00:00Z".to_string()),
        last_sync: Some("2026-05-12T09:55:00Z".to_string()),
        drift_count: 7,
        // Stored tokens, from the constants: `syncing` is a spelling nothing
        // writes into this field, so a row seeded with it pinned only what an
        // unrecognised token renders as.
        sources: vec![
            SourceStatus {
                name: "local".to_string(),
                last_sync: None,
                drift_count: None,
                status: cfgd_core::state::SOURCE_STATUS_ACTIVE.to_string(),
                last_commit: None,
            },
            SourceStatus {
                name: "team".to_string(),
                last_sync: Some("2026-05-12T09:00:00Z".to_string()),
                drift_count: None,
                status: cfgd_core::state::SOURCE_STATUS_ERROR.to_string(),
                last_commit: None,
            },
        ],
        update_available: None,
        module_reconcile: vec![],
        reconcile_interval_secs: Some(300),
        sync_interval_secs: Some(900),
        config_path: Some("/home/u/.config/cfgd/cfgd.yaml".to_string()),
        profile: Some("work".to_string()),
        profile_inherits: vec![],
        last_error: None,
        modules: ["base", "dev-tools"]
            .into_iter()
            .map(|name| cfgd_core::output::HeaderModule {
                dep_pulled: false,
                name: name.to_string(),
                platform_skip_reason: None,
            })
            .collect(),
    }
}

fn sample_status_with_update() -> DaemonStatusResponse {
    let mut s = sample_status_basic();
    s.update_available = Some("9.9.9".to_string());
    s
}

fn sample_status_no_timestamps() -> DaemonStatusResponse {
    DaemonStatusResponse {
        profile_reason: None,
        running: true,
        pid: 1,
        uptime_secs: 1,
        last_reconcile: None,
        last_sync: None,
        drift_count: 0,
        sources: vec![],
        update_available: None,
        module_reconcile: vec![],
        reconcile_interval_secs: None,
        sync_interval_secs: None,
        config_path: None,
        profile: None,
        profile_inherits: vec![],
        last_error: None,
        modules: vec![],
    }
}

/// The declared catalog the daemon's live rows are merged over. Without it the
/// shared `Sources` table can only render `-` in the columns the daemon never
/// reports (origin, priority, commit, signing), which is a fact about the
/// fixture rather than about the render.
fn declared_sources() -> Vec<cfgd::cli::output_types::SourceListEntry> {
    vec![
        cfgd::cli::output_types::SourceListEntry {
            name: "local".to_string(),
            url: Some("/etc/cfgd/local".to_string()),
            priority: Some(50),
            version: None,
            status: cfgd_core::state::SOURCE_STATUS_ACTIVE.to_string(),
            last_fetched: None,
            signed: None,
            require_signed_commits: Some(false),
            last_commit: None,
            drift_count: None,
            locked_ref: None,
            locked_commit: None,
        },
        cfgd::cli::output_types::SourceListEntry {
            name: "team".to_string(),
            url: Some("https://github.com/team/config".to_string()),
            priority: Some(100),
            version: Some("3.1.0".to_string()),
            status: cfgd_core::state::SOURCE_STATUS_ACTIVE.to_string(),
            last_fetched: Some("2026-05-12T09:00:00Z".to_string()),
            signed: Some(true),
            require_signed_commits: Some(true),
            last_commit: Some("abc1234567890def".to_string()),
            drift_count: None,
            locked_ref: None,
            locked_commit: None,
        },
    ]
}

// --- cfgd daemon status ----------------------------------------------------

/// The instant every daemon-status render in this suite ages its stamps
/// against, so a captured age is a fact about the fixture rather than about
/// the day the suite ran.
const DAEMON_STATUS_NOW: &str = "2026-05-14T12:00:00Z";

#[test]
fn daemon_status_not_running_human() {
    let home = tempfile::tempdir().unwrap();
    let _home = cfgd_core::with_test_home_guard(home.path());
    let cli = Cli::try_parse_hermetic(["cfgd"]).expect("a bare argv parses");
    let (printer, cap) = Printer::for_test_doc();
    cfgd::cli::RunContext::for_test(&cli, &printer, cmd_daemon_status).unwrap();
    drop(printer);
    cap.assert_human_snapshot_in(Path::new(SNAPSHOT_ROOT), "daemon_status/not_running.txt");
}

#[test]
fn daemon_status_not_running_json() {
    let home = tempfile::tempdir().unwrap();
    let _home = cfgd_core::with_test_home_guard(home.path());
    let cli = Cli::try_parse_hermetic(["cfgd"]).expect("a bare argv parses");
    let (printer, cap) = Printer::for_test_doc();
    cfgd::cli::RunContext::for_test(&cli, &printer, cmd_daemon_status).unwrap();
    drop(printer);
    let json = cap.json().expect("doc captured json");
    assert_eq!(json["running"], false);
    assert_eq!(json["pid"], 0);
    cap.assert_json_snapshot_in(Path::new(SNAPSHOT_ROOT), "daemon_status/not_running.json");
}

#[test]
fn daemon_status_running_human() {
    let (printer, cap) = Printer::for_test_doc();
    let status = sample_status_basic();
    printer.emit(build_daemon_status_doc(
        Some(&status),
        &[],
        &declared_sources(),
        DAEMON_STATUS_NOW,
        printer.arrow(),
    ));
    drop(printer);
    cap.assert_human_snapshot_in(Path::new(SNAPSHOT_ROOT), "daemon_status/running.txt");
}

#[test]
fn daemon_status_running_json() {
    let (printer, cap) = Printer::for_test_doc();
    let status = sample_status_basic();
    printer.emit(build_daemon_status_doc(
        Some(&status),
        &[],
        &declared_sources(),
        DAEMON_STATUS_NOW,
        printer.arrow(),
    ));
    drop(printer);
    let json = cap.json().expect("doc captured json");
    assert_eq!(json["pid"], 4242);
    assert_eq!(json["uptimeSecs"], 3600);
    cap.assert_json_snapshot_in(Path::new(SNAPSHOT_ROOT), "daemon_status/running.json");
}

#[test]
fn daemon_status_running_no_timestamps_human() {
    let (printer, cap) = Printer::for_test_doc();
    let status = sample_status_no_timestamps();
    printer.emit(build_daemon_status_doc(
        Some(&status),
        &[],
        &[],
        DAEMON_STATUS_NOW,
        printer.arrow(),
    ));
    drop(printer);
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_status/running_no_timestamps.txt",
    );
}

#[test]
fn daemon_status_running_with_update_human() {
    let (printer, cap) = Printer::for_test_doc();
    let status = sample_status_with_update();
    printer.emit(build_daemon_status_doc(
        Some(&status),
        &[],
        &declared_sources(),
        DAEMON_STATUS_NOW,
        printer.arrow(),
    ));
    drop(printer);
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_status/running_with_update.txt",
    );
}

// --- cfgd daemon install ---------------------------------------------------

fn install_payload_linux() -> DaemonInstallOutput {
    DaemonInstallOutput {
        platform: "linux".to_string(),
        service: "cfgd.service".to_string(),
        path: "/home/user/.config/systemd/user/cfgd.service".to_string(),
        manager_loads: true,
        started: false,
        running_previous: false,
        windows_event_log: None,
        start_refused: false,
    }
}

fn install_payload_macos() -> DaemonInstallOutput {
    DaemonInstallOutput {
        platform: "macos".to_string(),
        service: "com.cfgd.daemon".to_string(),
        path: "/Users/user/Library/LaunchAgents/com.cfgd.daemon.plist".to_string(),
        manager_loads: true,
        started: false,
        running_previous: false,
        windows_event_log: None,
        start_refused: false,
    }
}

fn install_payload_windows() -> DaemonInstallOutput {
    DaemonInstallOutput {
        platform: "windows".to_string(),
        service: "cfgd".to_string(),
        path: "C:/Windows/System32/config/systemprofile/AppData/Local/cfgd/daemon.log".to_string(),
        manager_loads: true,
        started: true,
        running_previous: false,
        windows_event_log: Some(false),
        start_refused: false,
    }
}

#[test]
fn daemon_install_installed_linux_human() {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_install_doc(
        &install_payload_linux(),
        cfgd_core::Scope::User,
        &[],
        &[],
        printer.arrow(),
    ));
    drop(printer);
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_linux.txt",
    );
}

#[test]
fn daemon_install_installed_linux_json() {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_install_doc(
        &install_payload_linux(),
        cfgd_core::Scope::User,
        &[],
        &[],
        printer.arrow(),
    ));
    drop(printer);
    let json = cap.json().expect("doc captured json");
    assert_eq!(json["platform"], "linux");
    assert_eq!(json["service"], "cfgd.service");
    cap.assert_json_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_linux.json",
    );
}

#[test]
fn daemon_install_installed_macos_human() {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_install_doc(
        &install_payload_macos(),
        cfgd_core::Scope::User,
        &[],
        &[],
        printer.arrow(),
    ));
    drop(printer);
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_macos.txt",
    );
}

#[test]
fn daemon_install_installed_macos_json() {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_install_doc(
        &install_payload_macos(),
        cfgd_core::Scope::User,
        &[],
        &[],
        printer.arrow(),
    ));
    drop(printer);
    let json = cap.json().expect("doc captured json");
    assert_eq!(json["platform"], "macos");
    assert_eq!(json["service"], "com.cfgd.daemon");
    cap.assert_json_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_macos.json",
    );
}

#[test]
fn daemon_install_installed_windows_human() {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_install_doc(
        &install_payload_windows(),
        cfgd_core::Scope::User,
        &[],
        &[],
        printer.arrow(),
    ));
    drop(printer);
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_windows.txt",
    );
}

/// A Windows install whose start did not reach RUNNING: the closing line
/// names `sc.exe query cfgd` and the service log, and no line repeats the start
/// that just failed or the boot start the next line states.
#[test]
fn daemon_install_installed_windows_not_running_human() {
    let payload = DaemonInstallOutput {
        started: false,
        ..install_payload_windows()
    };
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_install_doc(
        &payload,
        cfgd_core::Scope::User,
        &[],
        &[],
        printer.arrow(),
    ));
    drop(printer);
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_windows_not_running.txt",
    );
}

/// A Windows install whose service started and then stopped with a failure
/// exit code: the lines say it started and name the exit code and where to
/// find out why, and no line claims it is not yet running. `-o json` still
/// reads `"started": false`.
#[test]
fn daemon_install_installed_windows_started_and_stopped_human() {
    // The log path is spelled here so the golden reads the same whichever
    // default the payload helper carries.
    let payload = DaemonInstallOutput {
        started: false,
        path: "C:/Windows/System32/config/systemprofile/AppData/Local/cfgd/daemon.log".to_string(),
        ..install_payload_windows()
    };
    let start = cfgd_core::daemon::windows_start_report(cfgd_core::daemon::WindowsStart::Stopped {
        exit_code: Some(1),
        start: None,
    });
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_install_doc(
        &payload,
        cfgd_core::Scope::System,
        &[],
        &start.notes,
        printer.arrow(),
    ));
    drop(printer);
    assert_eq!(cap.json().expect("doc captured json")["started"], false);
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_windows_started_and_stopped.txt",
    );
}

/// What `sc.exe start` answered for a service still stopping (1061), as
/// `cfgd-core`'s sc.exe stand-in tests drive the real start into it.
const SC_START_BUSY: &str = "sc.exe start answered [SC] StartService FAILED 1061:\nThe service cannot accept control messages at this time.";

/// A Windows install whose `sc.exe start` answered 1061 and whose state then
/// stayed short of RUNNING for the whole wait: the install line says it was
/// installed, one warning says it is not yet running with what `sc.exe start`
/// answered, and one line names where to find out why. `-o json` reads
/// `"started": false`.
#[test]
fn daemon_install_installed_windows_not_running_after_a_busy_start_human() {
    let payload = DaemonInstallOutput {
        started: false,
        path: "C:/Windows/System32/config/systemprofile/AppData/Local/cfgd/daemon.log".to_string(),
        ..install_payload_windows()
    };
    let start =
        cfgd_core::daemon::windows_start_report(cfgd_core::daemon::WindowsStart::TimedOut {
            start: Some(SC_START_BUSY.to_string()),
        });
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_install_doc(
        &payload,
        cfgd_core::Scope::System,
        &[],
        &start.notes,
        printer.arrow(),
    ));
    drop(printer);
    assert_eq!(cap.json().expect("doc captured json")["started"], false);
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_windows_not_running_after_busy_start.txt",
    );
}

/// A Windows install whose `sc.exe start` answered 1061 and whose service then
/// read STOPPED with an exit code: the warning says the service stopped with
/// that exit code and carries what `sc.exe start` answered, and no line says cfgd
/// started it. `-o json` reads `"started": false`.
#[test]
fn daemon_install_installed_windows_stopped_after_busy_start_human() {
    let payload = DaemonInstallOutput {
        started: false,
        path: "C:/Windows/System32/config/systemprofile/AppData/Local/cfgd/daemon.log".to_string(),
        ..install_payload_windows()
    };
    let start = cfgd_core::daemon::windows_start_report(cfgd_core::daemon::WindowsStart::Stopped {
        exit_code: Some(4),
        start: Some(SC_START_BUSY.to_string()),
    });
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_install_doc(
        &payload,
        cfgd_core::Scope::System,
        &[],
        &start.notes,
        printer.arrow(),
    ));
    drop(printer);
    assert_eq!(cap.json().expect("doc captured json")["started"], false);
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_windows_stopped_after_busy_start.txt",
    );
}

/// A Windows install whose start Windows refused (the service is disabled):
/// the refusal row carries the error number and Windows' message, one line
/// names the start to run once that is fixed, and no line claims the service
/// started, repeats a start command or says it starts on boot, which the same
/// cause prevents. `-o json` reads `"started": false` and
/// `"startRefused": true`.
#[test]
fn daemon_install_installed_windows_start_refused_human() {
    let payload = DaemonInstallOutput {
        started: false,
        path: "C:/Windows/System32/config/systemprofile/AppData/Local/cfgd/daemon.log".to_string(),
        ..install_payload_windows()
    };
    let start = cfgd_core::daemon::windows_start_report(cfgd_core::daemon::WindowsStart::Refused {
        reason: "error 1058: The service cannot be started, either because it is disabled or because it has no enabled devices associated with it.".to_string(),
    });
    let payload = DaemonInstallOutput {
        start_refused: start.refused,
        ..payload
    };
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_install_doc(
        &payload,
        cfgd_core::Scope::System,
        &[],
        &start.notes,
        printer.arrow(),
    ));
    drop(printer);
    let json = cap.json().expect("doc captured json");
    assert_eq!(json["started"], false);
    assert_eq!(json["startRefused"], true);
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_windows_start_refused.txt",
    );
}

/// A Windows reinstall over a running service whose stop did not happen
/// (`stop`), after which the start failed (`sc.exe start` answered `start`) and
/// `sc.exe query` found the old process still running or, with `stopping`, still
/// stopping: one warning says why the stop
/// did not happen, one says the service is still on its previous command line
/// with what puts it on the new one, the boot start still stands, and no line
/// claims it started or that Windows refused the start. The values are the
/// ones `cfgd-core`'s sc.exe stand-in tests drive the real install and start
/// into (`a_reinstall_whose_stop_*`). `-o json` reads `"started": false` and
/// `"runningPrevious": true`.
fn assert_windows_install_still_on_previous(
    stop: cfgd_core::daemon::WindowsStop,
    stopping: bool,
    start: Option<&str>,
    name: &str,
) -> String {
    let install_notes: Vec<_> =
        cfgd_core::daemon::windows_stop_report(&stop, std::time::Duration::from_secs(20))
            .into_iter()
            .collect();
    let refusals = stop_refusals(&stop);
    let start =
        cfgd_core::daemon::windows_start_report(cfgd_core::daemon::WindowsStart::StillOnPrevious {
            stopping,
            start: start.map(str::to_string),
        });
    let payload = DaemonInstallOutput {
        started: start.started,
        running_previous: start.running_previous,
        start_refused: start.refused,
        path: "C:/Windows/System32/config/systemprofile/AppData/Local/cfgd/daemon.log".to_string(),
        ..install_payload_windows()
    };
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_install_doc(
        &payload,
        cfgd_core::Scope::System,
        &install_notes,
        &start.notes,
        printer.arrow(),
    ));
    drop(printer);
    let json = cap.json().expect("doc captured json");
    assert_eq!(json["started"], false);
    assert_eq!(json["runningPrevious"], true);
    let human = cap.human();
    assert!(!human.contains("Installed and started"), "{human}");
    assert!(!human.contains("refused to start"), "{human}");
    assert!(human.contains("start automatically on boot"), "{human}");
    assert_eq!(
        human.matches("Windows refused to stop").count(),
        refusals,
        "{human}"
    );
    cap.assert_human_snapshot_in(Path::new(SNAPSHOT_ROOT), name);
    human
}

fn stop_refusals(stop: &cfgd_core::daemon::WindowsStop) -> usize {
    usize::from(matches!(
        stop,
        cfgd_core::daemon::WindowsStop::Refused { .. }
    ))
}

/// After a stop Windows refused, the closing line names no command: the
/// stop it would name was just refused one line above.
#[test]
fn daemon_install_installed_windows_stop_refused_human() {
    let human = assert_windows_install_still_on_previous(
        cfgd_core::daemon::WindowsStop::Refused {
            reason: "error 1052: The requested control is not valid for this service.".to_string(),
        },
        false,
        None,
        "daemon_install/installed_windows_stop_refused.txt",
    );
    assert!(human.contains("previous command line"), "{human}");
    assert!(
        !human.contains(cfgd_core::daemon::WINDOWS_SERVICE_RESTART),
        "{human}"
    );
}

#[test]
fn daemon_install_installed_windows_stop_refused_json() {
    let (printer, cap) = Printer::for_test_doc();
    let start =
        cfgd_core::daemon::windows_start_report(cfgd_core::daemon::WindowsStart::StillOnPrevious {
            stopping: false,
            start: None,
        });
    let payload = DaemonInstallOutput {
        started: start.started,
        running_previous: start.running_previous,
        start_refused: start.refused,
        ..install_payload_windows()
    };
    printer.emit(build_daemon_install_doc(
        &payload,
        cfgd_core::Scope::System,
        &[],
        &start.notes,
        printer.arrow(),
    ));
    drop(printer);
    cap.assert_json_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_windows_stop_refused.json",
    );
}

/// After a stop that was accepted and did not finish, with the service still
/// STOP_PENDING so `sc.exe start` answered 1061, the closing hint points at
/// `sc.exe query cfgd` and then `sc.exe start cfgd`.
#[test]
fn daemon_install_installed_windows_stop_timed_out_human() {
    let human = assert_windows_install_still_on_previous(
        cfgd_core::daemon::WindowsStop::TimedOut,
        true,
        Some(
            "sc.exe start answered error 1061: The service cannot accept control messages at this time.",
        ),
        "daemon_install/installed_windows_stop_timed_out.txt",
    );
    assert!(human.contains("$ sc.exe query cfgd"), "{human}");
}

/// A stop that did not finish, after which the earlier process exited and
/// the second start, issued once `sc.exe queryex` answered STOPPED, failed for
/// its own reason: the stop's warning stays, the start is a refusal with
/// sc's reason, no line says the service starts on boot or is still on its
/// previous command line, and `-o json` reads `"startRefused": true` beside
/// `"runningPrevious": false`.
#[test]
fn daemon_install_installed_windows_stop_timed_out_then_start_refused_human() {
    let stop = cfgd_core::daemon::WindowsStop::TimedOut;
    let install_notes: Vec<_> =
        cfgd_core::daemon::windows_stop_report(&stop, std::time::Duration::from_secs(20))
            .into_iter()
            .collect();
    let start = cfgd_core::daemon::windows_start_report(cfgd_core::daemon::WindowsStart::Refused {
        reason: "[SC] StartService FAILED 1069:\nThe service did not start due to a logon failure."
            .to_string(),
    });
    let payload = DaemonInstallOutput {
        started: start.started,
        running_previous: start.running_previous,
        start_refused: start.refused,
        path: "C:/Windows/System32/config/systemprofile/AppData/Local/cfgd/daemon.log".to_string(),
        ..install_payload_windows()
    };
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_install_doc(
        &payload,
        cfgd_core::Scope::System,
        &install_notes,
        &start.notes,
        printer.arrow(),
    ));
    drop(printer);
    assert!(start.refused);
    let json = cap.json().expect("doc captured json");
    assert_eq!(json["started"], false);
    assert_eq!(json["runningPrevious"], false);
    assert_eq!(json["startRefused"], true);
    let human = cap.human();
    assert!(human.contains("did not stop within 20s"), "{human}");
    assert!(human.contains("Windows refused to start"), "{human}");
    assert!(!human.contains("start automatically on boot"), "{human}");
    assert!(!human.contains("previous command line"), "{human}");
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_windows_stop_timed_out_then_start_refused.txt",
    );
}

/// A stop Windows refused, after which the start failed and `sc.exe queryex`
/// answered RUNNING while no process id was read before the stop: the
/// warning says the service runs and cfgd could not tell whether it runs the
/// new command line, the line after it says the new command line is in effect
/// from the next start at the latest and names no stop (Windows just refused
/// one), the boot start still stands, and `-o json` reads `"started": false`,
/// `"runningPrevious": false` and `"startRefused": false`, claiming neither
/// command line.
#[test]
fn daemon_install_installed_windows_running_unconfirmed_human() {
    let stop = cfgd_core::daemon::WindowsStop::Refused {
        reason: "error 1052: The requested control is not valid for this service.".to_string(),
    };
    let install_notes: Vec<_> =
        cfgd_core::daemon::windows_stop_report(&stop, std::time::Duration::from_secs(20))
            .into_iter()
            .collect();
    let start = cfgd_core::daemon::windows_start_report(
        cfgd_core::daemon::WindowsStart::RunningUnconfirmed {
            start: None,
            stop_refused: true,
        },
    );
    let payload = DaemonInstallOutput {
        started: start.started,
        running_previous: start.running_previous,
        start_refused: start.refused,
        path: "C:/Windows/System32/config/systemprofile/AppData/Local/cfgd/daemon.log".to_string(),
        ..install_payload_windows()
    };
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_install_doc(
        &payload,
        cfgd_core::Scope::System,
        &install_notes,
        &start.notes,
        printer.arrow(),
    ));
    drop(printer);
    let json = cap.json().expect("doc captured json");
    assert_eq!(json["started"], false);
    assert_eq!(json["runningPrevious"], false);
    assert_eq!(json["startRefused"], false);
    let human = cap.human();
    assert!(!human.contains("Installed and started"), "{human}");
    assert!(!human.contains("previous command line"), "{human}");
    assert!(human.contains("start automatically on boot"), "{human}");
    assert!(
        !human.contains(cfgd_core::daemon::WINDOWS_SERVICE_RESTART),
        "{human}"
    );
    assert!(human.contains("next start at the latest"), "{human}");
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_windows_running_unconfirmed.txt",
    );
}

/// A reinstall over a service the first `sc.exe queryex` found stopped, whose
/// read after `sc.exe config` failed while another agent started the service on
/// its previous command line, then `sc.exe start` answered 1056 and the wait read
/// RUNNING: the reread warning, then the warning that cfgd could not tell
/// whether the service runs the new command line with the restart
/// command named, the boot line kept, and `-o json` reading
/// `"started": false`, `"runningPrevious": false` and `"startRefused": false`.
#[test]
fn daemon_install_installed_windows_running_unconfirmed_after_an_unread_registration_human() {
    let install_notes = vec![cfgd_core::daemon::windows_reread_failed_note(
        "sc.exe queryex failed: error 5: Access is denied.",
    )];
    let start = cfgd_core::daemon::windows_start_report(
        cfgd_core::daemon::WindowsStart::RunningUnconfirmed {
            start: None,
            stop_refused: false,
        },
    );
    let payload = DaemonInstallOutput {
        started: start.started,
        running_previous: start.running_previous,
        start_refused: start.refused,
        path: "C:/Windows/System32/config/systemprofile/AppData/Local/cfgd/daemon.log".to_string(),
        ..install_payload_windows()
    };
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_install_doc(
        &payload,
        cfgd_core::Scope::System,
        &install_notes,
        &start.notes,
        printer.arrow(),
    ));
    drop(printer);
    let json = cap.json().expect("doc captured json");
    assert_eq!(json["started"], false);
    assert_eq!(json["runningPrevious"], false);
    assert_eq!(json["startRefused"], false);
    let human = cap.human();
    assert!(!human.contains("Installed and started"), "{human}");
    assert_eq!(
        human
            .matches("could not read the service's state again")
            .count(),
        1,
        "{human}"
    );
    assert!(
        human.contains(cfgd_core::daemon::WINDOWS_SERVICE_RESTART),
        "{human}"
    );
    assert!(human.contains("start automatically on boot"), "{human}");
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_windows_running_unconfirmed_after_an_unread_registration.txt",
    );
}

/// A launchd reinstall whose bootout did not unload the earlier job and whose
/// bootstrap then failed while `launchctl print` still shows the job loaded:
/// the warning says launchd still runs the previous definition and names the
/// unload and the install to run, and `-o json` reads `"started": false` and
/// `"runningPrevious": true`.
#[cfg(unix)]
fn macos_running_previous_doc(printer: &Printer) -> cfgd_core::output::Doc {
    let note = cfgd_core::daemon::launchd_running_previous_note(
        "launchctl bootstrap failed: Bootstrap failed: 5: Input/output error \u{2014} Try re-running the command as root for richer errors.",
        cfgd_core::Scope::User,
    );
    let payload = DaemonInstallOutput {
        running_previous: true,
        ..install_payload_macos()
    };
    build_daemon_install_doc(
        &payload,
        cfgd_core::Scope::User,
        &[],
        &[note],
        printer.arrow(),
    )
}

#[cfg(unix)]
#[test]
fn daemon_install_installed_macos_running_previous_human() {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(macos_running_previous_doc(&printer));
    drop(printer);
    let human = cap.human();
    assert!(human.contains("previous definition"), "{human}");
    assert!(human.contains("cfgd daemon install"), "{human}");
    assert!(!human.contains("Installed and started"), "{human}");
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_macos_running_previous.txt",
    );
}

#[cfg(unix)]
#[test]
fn daemon_install_installed_macos_running_previous_json() {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(macos_running_previous_doc(&printer));
    drop(printer);
    let json = cap.json().expect("doc captured json");
    assert_eq!(json["started"], false);
    assert_eq!(json["runningPrevious"], true);
    cap.assert_json_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_macos_running_previous.json",
    );
}

/// A launchd install whose bootstrap failed while `launchctl print` then
/// showed the job not loaded and `launchctl print-disabled` listed it
/// disabled: the warning says launchd has the job marked disabled and names
/// the enable and the install to run, no load command is printed (that
/// bootstrap is what just failed), and `-o json` reads `"startRefused": true`.
#[cfg(unix)]
fn macos_disabled_doc(printer: &Printer) -> cfgd_core::output::Doc {
    let note = cfgd_core::daemon::launchd_disabled_note(
        "launchctl bootstrap failed: Bootstrap failed: 5: Input/output error \u{2014} Try re-running the command as root for richer errors.",
        cfgd_core::Scope::User,
    );
    let payload = DaemonInstallOutput {
        start_refused: true,
        ..install_payload_macos()
    };
    build_daemon_install_doc(
        &payload,
        cfgd_core::Scope::User,
        &[],
        &[note],
        printer.arrow(),
    )
}

#[cfg(unix)]
#[test]
fn daemon_install_installed_macos_disabled_human() {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(macos_disabled_doc(&printer));
    drop(printer);
    let human = cap.human();
    assert!(human.contains("marked disabled"), "{human}");
    assert!(
        human.contains("launchctl enable gui/$(id -u)/com.cfgd.daemon"),
        "{human}"
    );
    assert!(!human.contains("launchctl bootstrap gui"), "{human}");
    assert!(!human.contains("Load it with"), "{human}");
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_macos_disabled.txt",
    );
}

#[cfg(unix)]
#[test]
fn daemon_install_installed_macos_disabled_json() {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(macos_disabled_doc(&printer));
    drop(printer);
    let json = cap.json().expect("doc captured json");
    assert_eq!(json["started"], false);
    assert_eq!(json["runningPrevious"], false);
    assert_eq!(json["startRefused"], true);
    cap.assert_json_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_macos_disabled.json",
    );
}

#[test]
fn daemon_install_installed_windows_json() {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_install_doc(
        &install_payload_windows(),
        cfgd_core::Scope::User,
        &[],
        &[],
        printer.arrow(),
    ));
    drop(printer);
    let json = cap.json().expect("doc captured json");
    assert_eq!(json["platform"], "windows");
    assert_eq!(json["service"], "cfgd");
    assert_eq!(json["windowsEventLog"], false);
    cap.assert_json_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_windows.json",
    );
}

/// How the systemd user manager answers a real install or uninstall below.
#[cfg(target_os = "linux")]
enum Manager {
    /// `systemctl` names no file, so the manager cannot be asked.
    Unreachable,
    /// The manager answers this unit path, given the test's home.
    Answering(fn(&Path) -> String),
    /// The manager answers this unit path, and every `systemctl` invocation
    /// naming the verb fails with the error.
    Failing(fn(&Path) -> String, &'static str, &'static str),
    /// `systemctl` is there but this user has no session bus: no
    /// `XDG_RUNTIME_DIR` and no runtime directory under the user runtime root.
    NoSessionBus,
    /// The manager answers this unit path and holds a `cfgd.service` in the
    /// given active state, loaded from the file the last function names in
    /// the test's home, whatever is on disk now.
    Holding(
        fn(&Path) -> String,
        &'static str,
        fn(&Path) -> std::path::PathBuf,
    ),
}

/// What a real user-scope verb hands back in a fresh test home, with the user
/// manager answering as `manager` says and the home holding an earlier cfgd
/// unit when `earlier_unit` is set. `plant` runs in the home before the verb.
#[cfg(target_os = "linux")]
fn in_test_home<T>(
    manager: Manager,
    earlier_unit: bool,
    plant: fn(&Path),
    verb: fn(&Path) -> T,
) -> T {
    let home = tempfile::tempdir().unwrap();
    let _home = cfgd_core::with_test_home_guard(home.path());
    let _xdg = cfgd_core::with_test_dir_env("XDG_CONFIG_HOME", None);
    let mut _shim = None;
    let mut _missing = None;
    let mut _no_bus = None;
    match manager {
        Manager::Unreachable => {
            // Taken first and dropped last, so the seam is restored while every
            // other thread's spawn is still held out.
            let spawn_excl = cfgd_core::test_helpers::path_env_mutation_guard();
            let seam = cfgd_core::test_helpers::EnvVarGuard::set(
                cfgd_core::SYSTEMCTL_BIN_ENV,
                "/no/such/systemctl",
            );
            _missing = Some((seam, spawn_excl));
        }
        Manager::Answering(unit_path) => {
            _shim = Some(cfgd_core::test_helpers::SystemdUserManagerShim::answering(
                &unit_path(home.path()),
            ));
        }
        Manager::Failing(unit_path, verb, stderr) => {
            _shim = Some(
                cfgd_core::test_helpers::SystemdUserManagerShim::answering_and_failing(
                    &unit_path(home.path()),
                    verb,
                    stderr,
                ),
            );
        }
        Manager::Holding(unit_path, active_state, fragment) => {
            _shim = Some(
                cfgd_core::test_helpers::SystemdUserManagerShim::holding_the_unit(
                    &unit_path(home.path()),
                    active_state,
                    &fragment(home.path()),
                    None,
                ),
            );
        }
        Manager::NoSessionBus => {
            let shim =
                cfgd_core::test_helpers::ToolShim::install(cfgd_core::SYSTEMCTL_BIN_ENV, 0, "", "");
            let runtime = cfgd_core::with_test_dir_env("XDG_RUNTIME_DIR", None);
            let root = cfgd_core::test_helpers::with_user_runtime_root(home.path());
            _no_bus = Some((root, runtime, shim));
        }
    }
    if earlier_unit {
        let dir = home.path().join(".config/systemd/user");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("cfgd.service"),
            "[Unit]\nDescription=cfgd configuration daemon\nAfter=network.target\n\n[Service]\nType=simple\nExecStart=/usr/local/bin/cfgd --config /home/u/.config/cfgd/cfgd.yaml daemon\nRestart=on-failure\nRestartSec=10\n\n[Install]\nWantedBy=default.target\n",
        )
        .unwrap();
    }
    plant(home.path());
    verb(home.path())
}

/// Nothing to plant.
#[cfg(target_os = "linux")]
fn nothing(_home: &Path) {}

/// A directory where the user unit goes, which no removal of a file can take
/// away, as root or not.
#[cfg(target_os = "linux")]
fn a_directory_in_the_units_place(home: &Path) {
    std::fs::create_dir_all(home.join(".config/systemd/user/cfgd.service")).unwrap();
}

/// The enablement link an install left, with the unit it names deleted by
/// hand.
#[cfg(target_os = "linux")]
fn a_unit_deleted_by_hand(home: &Path) {
    let wants = home.join(".config/systemd/user/default.target.wants");
    std::fs::create_dir_all(&wants).unwrap();
    std::os::unix::fs::symlink(
        home.join(".config/systemd/user/cfgd.service"),
        wants.join("cfgd.service"),
    )
    .unwrap();
}

/// A mask (`systemctl --user mask cfgd.service`) where the user unit goes.
#[cfg(target_os = "linux")]
fn a_mask_in_the_units_place(home: &Path) {
    let dir = home.join(".config/systemd/user");
    std::fs::create_dir_all(&dir).unwrap();
    std::os::unix::fs::symlink("/dev/null", dir.join("cfgd.service")).unwrap();
}

/// The unit file cfgd writes in the home's own configuration directory.
#[cfg(target_os = "linux")]
fn the_home_unit(home: &Path) -> std::path::PathBuf {
    home.join(".config/systemd/user/cfgd.service")
}

/// The unit file the deb and rpm packages install and enable.
#[cfg(target_os = "linux")]
fn the_packaged_unit(_home: &Path) -> std::path::PathBuf {
    std::path::PathBuf::from("/usr/lib/systemd/system/cfgd.service")
}

/// A unit path naming the home's own configuration directory first.
#[cfg(target_os = "linux")]
fn loading_from_the_home(home: &Path) -> String {
    format!(
        "{} /etc/systemd/user",
        home.join(".config/systemd/user").display()
    )
}

/// A real user-scope install, then the start `cfgd daemon install` runs after it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn install_and_start(
    home: &Path,
) -> (
    cfgd_core::daemon::InstalledService,
    cfgd_core::daemon::StartedService,
) {
    let config = home.join("cfgd.yaml");
    std::fs::write(&config, "apiVersion: cfgd.io/v1alpha1\n").unwrap();
    let installed = cfgd_core::daemon::install_daemon_service(
        &config,
        None,
        cfgd_core::Scope::User,
        &cfgd_core::daemon::DaemonDirOverrides::default(),
    )
    .expect("install");
    let started =
        cfgd_core::daemon::start_daemon_service(cfgd_core::Scope::User, &installed).expect("start");
    (installed, started)
}

/// A real user-scope uninstall.
#[cfg(target_os = "linux")]
fn uninstall(
    _home: &Path,
) -> cfgd_core::daemon::ServiceResult<cfgd_core::daemon::UninstalledService> {
    cfgd_core::daemon::uninstall_daemon_service(cfgd_core::Scope::User)
}

/// Render a real install and start as `cfgd daemon install` does and compare
/// it with the golden at `name`. The payload keeps its fixed path, since the
/// real one lies in the test's temp home.
#[cfg(target_os = "linux")]
fn assert_install_golden(
    (installed, started): (
        cfgd_core::daemon::InstalledService,
        cfgd_core::daemon::StartedService,
    ),
    name: &str,
) {
    let payload = DaemonInstallOutput {
        manager_loads: installed.manager_loads,
        started: started.started,
        ..install_payload_linux()
    };
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_install_doc(
        &payload,
        cfgd_core::Scope::User,
        &installed.notes,
        &started.notes,
        printer.arrow(),
    ));
    drop(printer);
    cap.assert_human_snapshot_in(Path::new(SNAPSHOT_ROOT), name);
}

/// `systemctl` is missing: the manager could not be asked, so the unit goes
/// to the home directory under one Info line naming the reason, and the start
/// says the daemon is not running with the command that starts it. No other
/// line repeats that command.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn daemon_install_installed_linux_placed_in_home_human() {
    let result = in_test_home(Manager::Unreachable, false, nothing, install_and_start);
    assert_install_golden(result, "daemon_install/installed_linux_placed_in_home.txt");
}

/// The user has no session bus: the manager could not be asked, and the start
/// names the lingering remedy. No other line names a different command.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn daemon_install_installed_linux_no_session_bus_human() {
    let result = in_test_home(Manager::NoSessionBus, false, nothing, install_and_start);
    assert_install_golden(result, "daemon_install/installed_linux_no_session_bus.txt");
}

/// The manager answered a unit path naming no per-user configuration
/// directory first, and does load the home directory: an Info line, and the
/// service starts.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn daemon_install_installed_linux_placed_in_home_the_manager_loads_human() {
    let result = in_test_home(
        Manager::Answering(|home| {
            format!("/opt/units {}", home.join(".config/systemd/user").display())
        }),
        false,
        nothing,
        install_and_start,
    );
    assert_install_golden(
        result,
        "daemon_install/installed_linux_placed_in_home_the_manager_loads.txt",
    );
}

/// The manager answered a unit path naming no per-user configuration
/// directory first and loads the home's data directory: the unit goes there
/// under an Info line, and the service starts.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn daemon_install_installed_linux_placed_in_the_data_directory_human() {
    let result = in_test_home(
        Manager::Answering(|home| {
            format!(
                "/opt/units {}",
                home.join(".local/share/systemd/user").display()
            )
        }),
        false,
        nothing,
        install_and_start,
    );
    assert_install_golden(
        result,
        "daemon_install/installed_linux_placed_in_the_data_directory.txt",
    );
}

/// The manager answered a unit path naming no per-user configuration
/// directory first and no directory under the home: a Warn saying it will not
/// load the unit, the one command that lists its path, and no start.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn daemon_install_installed_linux_placed_off_the_managers_path_human() {
    let result = in_test_home(
        Manager::Answering(|_| "/opt/units /srv/cfg/systemd/user".to_string()),
        false,
        nothing,
        install_and_start,
    );
    assert!(!result.0.manager_loads && !result.1.started);
    assert_install_golden(
        result,
        "daemon_install/installed_linux_placed_off_the_managers_path.txt",
    );
}

/// The same install under `-o json`: `managerLoads` is false and `started`
/// is false, so a script can tell a unit nothing will load from one that is
/// merely not running yet.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn daemon_install_installed_linux_placed_off_the_managers_path_json() {
    let (installed, started) = in_test_home(
        Manager::Answering(|_| "/opt/units /srv/cfg/systemd/user".to_string()),
        false,
        nothing,
        install_and_start,
    );
    let payload = DaemonInstallOutput {
        manager_loads: installed.manager_loads,
        started: started.started,
        ..install_payload_linux()
    };
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_install_doc(
        &payload,
        cfgd_core::Scope::User,
        &installed.notes,
        &started.notes,
        printer.arrow(),
    ));
    drop(printer);
    assert_eq!(cap.json().expect("payload")["managerLoads"], false);
    cap.assert_json_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_linux_placed_off_the_managers_path.json",
    );
}

/// macOS: the bootstrap loaded the job and the enable after it failed. The
/// daemon is running, and the failure carries the one command that marks the
/// job enabled; no closing line follows.
#[cfg(target_os = "macos")]
#[test]
#[serial_test::serial]
fn daemon_install_installed_macos_enable_failed_human() {
    let home = tempfile::tempdir().unwrap();
    let _home = cfgd_core::with_test_home_guard(home.path());
    // `print` answers 113 (no such job): a first install, so no bootout and
    // no unload wait come ahead of the bootstrap.
    let _launchctl = cfgd_core::test_helpers::ToolShim::with_arms(
        cfgd_core::LAUNCHCTL_BIN_ENV,
        &[
            cfgd_core::test_helpers::ShimArm {
                matches: "print",
                stdout: "",
                stderr: "",
                exit_code: 113,
            },
            cfgd_core::test_helpers::ShimArm {
                matches: "enable",
                stdout: "",
                stderr: "Could not enable service: 1: Operation not permitted",
                exit_code: 1,
            },
            cfgd_core::test_helpers::ShimArm::always("", "", 0),
        ],
    );
    let (installed, started) = install_and_start(home.path());
    let payload = DaemonInstallOutput {
        manager_loads: installed.manager_loads,
        started: started.started,
        ..install_payload_macos()
    };
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_install_doc(
        &payload,
        cfgd_core::Scope::User,
        &installed.notes,
        &started.notes,
        printer.arrow(),
    ));
    drop(printer);
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_macos_enable_failed.txt",
    );
}

/// The manager loads units from its own `XDG_CONFIG_HOME` (inside the test's
/// home, so the install writes nothing outside it), so the unit an
/// earlier release wrote in the home directory is removed, and the line
/// saying so renders after the install line.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn daemon_install_installed_linux_removed_the_earlier_unit_human() {
    let result = in_test_home(
        Manager::Answering(|home| {
            format!(
                "{} /etc/systemd/user",
                home.join("manager-config/systemd/user").display()
            )
        }),
        true,
        nothing,
        install_and_start,
    );
    assert_install_golden(
        result,
        "daemon_install/installed_linux_removed_the_earlier_unit.txt",
    );
}

/// A system-scope start whose enable fails: the failure names the command
/// without `--user`, the install line says system service, and the failure
/// carries where systemd says why. No closing line repeats the command that
/// just failed. The install itself is not run, since it writes
/// `/etc/systemd/system`; the start runs against a stand-in.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn daemon_install_installed_linux_system_scope_start_failed_human() {
    let run = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(run.path().join("systemd/system")).unwrap();
    let _booted = cfgd_core::test_helpers::with_systemd_run_root(run.path());
    let _systemctl = cfgd_core::test_helpers::ToolShim::install_failing_on(
        cfgd_core::SYSTEMCTL_BIN_ENV,
        "enable",
        "Failed to enable unit: Unit file cfgd.service does not exist.",
    );
    let installed = cfgd_core::daemon::InstalledService {
        path: "/etc/systemd/system/cfgd.service".into(),
        manager_loads: true,
        was_running: false,
        failed_stop: None,
        registration_unconfirmed: false,
        notes: Vec::new(),
    };
    let started = cfgd_core::daemon::start_daemon_service(cfgd_core::Scope::System, &installed)
        .expect("start");
    let payload = DaemonInstallOutput {
        path: "/etc/systemd/system/cfgd.service".to_string(),
        started: started.started,
        ..install_payload_linux()
    };
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_install_doc(
        &payload,
        cfgd_core::Scope::System,
        &installed.notes,
        &started.notes,
        printer.arrow(),
    ));
    drop(printer);
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_linux_system_scope_start_failed.txt",
    );
}

/// A system-scope start on a host not booted with systemd (a container, a
/// chroot): one Warn line names the `systemctl enable` a later boot under
/// systemd starts the unit from, and no closing line names a `systemctl`
/// call that cannot work here. The install itself is not run, since it writes
/// `/etc/systemd/system`.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn daemon_install_installed_linux_system_scope_not_booted_with_systemd_human() {
    let run = tempfile::tempdir().unwrap();
    let _not_booted = cfgd_core::test_helpers::with_systemd_run_root(run.path());
    let systemctl =
        cfgd_core::test_helpers::ToolShim::install(cfgd_core::SYSTEMCTL_BIN_ENV, 0, "", "");
    let installed = cfgd_core::daemon::InstalledService {
        path: "/etc/systemd/system/cfgd.service".into(),
        manager_loads: true,
        was_running: false,
        failed_stop: None,
        registration_unconfirmed: false,
        notes: Vec::new(),
    };
    let started = cfgd_core::daemon::start_daemon_service(cfgd_core::Scope::System, &installed)
        .expect("start");
    assert!(!started.started);
    assert_eq!(
        systemctl.argv_log(),
        "",
        "no systemctl reaches a host not booted with it"
    );
    let payload = DaemonInstallOutput {
        path: "/etc/systemd/system/cfgd.service".to_string(),
        started: started.started,
        ..install_payload_linux()
    };
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_install_doc(
        &payload,
        cfgd_core::Scope::System,
        &installed.notes,
        &started.notes,
        printer.arrow(),
    ));
    drop(printer);
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/installed_linux_system_scope_not_booted_with_systemd.txt",
    );
}

/// An install whose start failed after the install collected its lines: the
/// lines render under the heading, then the failure row. The start failure is
/// injected, since a systemd start reports its failures as lines.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn daemon_install_start_failed_after_its_notes_human() {
    let (installed, _) = in_test_home(Manager::Unreachable, false, nothing, install_and_start);
    let (printer, cap) = Printer::for_test_doc();
    let err = cfgd::cli::daemon::daemon_install_failed(
        &printer,
        &installed.notes,
        cfgd_core::errors::DaemonError::ServiceError {
            message: "the service did not reach RUNNING".to_string(),
        }
        .into(),
        "Installed the daemon service but could not start it",
        "linux",
        "cfgd.service",
    );
    cfgd::cli::error::render_cli_error(&printer, &err);
    drop(printer);
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/start_failed_after_its_notes.txt",
    );
}

#[test]
fn daemon_install_install_failed_human() {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(cfgd_core::output::error_doc(
        "cfgd",
        "install_failed",
        "Failed to install daemon service: permission denied",
        serde_json::json!({ "platform": "linux", "service": "cfgd.service" }),
    ));
    drop(printer);
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/install_failed.txt",
    );
}

#[test]
fn daemon_install_install_failed_json() {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(cfgd_core::output::error_doc(
        "cfgd",
        "install_failed",
        "Failed to install daemon service: permission denied",
        serde_json::json!({ "platform": "linux", "service": "cfgd.service" }),
    ));
    drop(printer);
    let json = cap.json().expect("doc captured json");
    assert_eq!(json["error"], "install_failed");
    assert_eq!(json["name"], "cfgd");
    assert_eq!(json["platform"], "linux");
    assert_eq!(json["service"], "cfgd.service");
    cap.assert_json_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_install/install_failed.json",
    );
}

// --- cfgd daemon uninstall -------------------------------------------------

fn uninstall_payload(platform: &str, service: &str) -> DaemonUninstallOutput {
    DaemonUninstallOutput {
        platform: platform.to_string(),
        service: service.to_string(),
        removed: true,
        stopped: true,
    }
}

#[test]
fn daemon_uninstall_linux_human() {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_uninstall_doc(
        &uninstall_payload("linux", "cfgd.service"),
        &[],
        cfgd_core::Scope::User,
        true,
    ));
    drop(printer);
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_uninstall/uninstalled_linux.txt",
    );
}

#[test]
fn daemon_uninstall_linux_json() {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_uninstall_doc(
        &uninstall_payload("linux", "cfgd.service"),
        &[],
        cfgd_core::Scope::User,
        true,
    ));
    drop(printer);
    let json = cap.json().expect("doc captured json");
    assert_eq!(json["platform"], "linux");
    assert_eq!(json["removed"], true);
    cap.assert_json_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_uninstall/uninstalled_linux.json",
    );
}

#[test]
fn daemon_uninstall_macos_human() {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_uninstall_doc(
        &uninstall_payload("macos", "com.cfgd.daemon"),
        &[],
        cfgd_core::Scope::User,
        true,
    ));
    drop(printer);
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_uninstall/uninstalled_macos.txt",
    );
}

#[test]
fn daemon_uninstall_macos_json() {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_uninstall_doc(
        &uninstall_payload("macos", "com.cfgd.daemon"),
        &[],
        cfgd_core::Scope::User,
        true,
    ));
    drop(printer);
    let json = cap.json().expect("doc captured json");
    assert_eq!(json["platform"], "macos");
    assert_eq!(json["service"], "com.cfgd.daemon");
    cap.assert_json_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_uninstall/uninstalled_macos.json",
    );
}

#[test]
fn daemon_uninstall_windows_human() {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_uninstall_doc(
        &uninstall_payload("windows", "cfgd"),
        &[],
        cfgd_core::Scope::User,
        true,
    ));
    drop(printer);
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_uninstall/uninstalled_windows.txt",
    );
}

#[test]
fn daemon_uninstall_windows_json() {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_uninstall_doc(
        &uninstall_payload("windows", "cfgd"),
        &[],
        cfgd_core::Scope::User,
        true,
    ));
    drop(printer);
    let json = cap.json().expect("doc captured json");
    assert_eq!(json["platform"], "windows");
    assert_eq!(json["service"], "cfgd");
    cap.assert_json_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_uninstall/uninstalled_windows.json",
    );
}

/// A Windows uninstall whose stop Windows refused: the service is only
/// marked for deletion, so the warning says why the stop did not happen, no
/// line names a stop, and the last line says the service keeps running until
/// it stops instead of claiming a removal. `-o json` reads `"removed": true`
/// and `"stopped": false`.
/// The lines a Windows uninstall whose stop Windows refused returns: the
/// stop's warning and then the one marked-for-deletion line, `already`
/// saying `sc.exe delete` answered 1072. The values are the ones `cfgd-core`'s
/// sc.exe stand-in tests drive the real uninstall into
/// (`an_uninstall_whose_stop_windows_refuses_still_deletes_the_service`,
/// `an_uninstall_marked_for_deletion_after_a_refused_stop_is_removed_and_not_stopped`).
fn windows_uninstall_after_a_refused_stop_with(printer: &Printer, already: bool) {
    let notes: Vec<_> = cfgd_core::daemon::windows_stop_report(
        &cfgd_core::daemon::WindowsStop::Refused {
            reason: "error 1052: The requested control is not valid for this service.".to_string(),
        },
        std::time::Duration::from_secs(20),
    )
    .into_iter()
    .chain([cfgd_core::daemon::windows_marked_for_deletion_note(already)])
    .collect();
    let payload = DaemonUninstallOutput {
        stopped: false,
        ..uninstall_payload("windows", "cfgd")
    };
    printer.emit(build_daemon_uninstall_doc(
        &payload,
        &notes,
        cfgd_core::Scope::User,
        false,
    ));
}

fn windows_uninstall_after_a_refused_stop(printer: &Printer) {
    windows_uninstall_after_a_refused_stop_with(printer, false);
}

/// A refused stop followed by `sc.exe delete` answering 1072: one line says
/// Windows had already marked the service and that it keeps running until it
/// stops; nothing says either fact twice and no removal line follows.
#[test]
fn daemon_uninstall_windows_stop_refused_already_marked_human() {
    let (printer, cap) = Printer::for_test_doc();
    windows_uninstall_after_a_refused_stop_with(&printer, true);
    drop(printer);
    let human = cap.human();
    assert_eq!(human.matches("marked").count(), 1, "{human}");
    assert_eq!(human.matches("keeps running").count(), 1, "{human}");
    assert!(!human.contains("Removed"), "{human}");
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_uninstall/uninstalled_windows_stop_refused_already_marked.txt",
    );
}

#[test]
fn daemon_uninstall_windows_stop_refused_human() {
    let (printer, cap) = Printer::for_test_doc();
    windows_uninstall_after_a_refused_stop(&printer);
    drop(printer);
    let human = cap.human();
    assert!(!human.contains("Removed"), "{human}");
    assert_eq!(human.matches("marked for deletion").count(), 1, "{human}");
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_uninstall/uninstalled_windows_stop_refused.txt",
    );
}

#[test]
fn daemon_uninstall_windows_stop_refused_json() {
    let (printer, cap) = Printer::for_test_doc();
    windows_uninstall_after_a_refused_stop(&printer);
    drop(printer);
    let json = cap.json().expect("doc captured json");
    assert_eq!(json["removed"], true);
    assert_eq!(json["stopped"], false);
    cap.assert_json_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_uninstall/uninstalled_windows_stop_refused.json",
    );
}

#[test]
fn daemon_uninstall_nothing_to_remove_linux_human() {
    let payload = DaemonUninstallOutput {
        removed: false,
        stopped: false,
        ..uninstall_payload("linux", "cfgd.service")
    };
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_uninstall_doc(
        &payload,
        &[],
        cfgd_core::Scope::User,
        true,
    ));
    drop(printer);
    let human = cap.human();
    assert!(!human.contains("Removed"), "{human}");
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_uninstall/nothing_to_remove_linux.txt",
    );
}

#[test]
fn daemon_uninstall_nothing_to_remove_linux_json() {
    let payload = DaemonUninstallOutput {
        removed: false,
        stopped: false,
        ..uninstall_payload("linux", "cfgd.service")
    };
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_uninstall_doc(
        &payload,
        &[],
        cfgd_core::Scope::User,
        true,
    ));
    drop(printer);
    assert_eq!(cap.json().expect("doc captured json")["removed"], false);
    cap.assert_json_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_uninstall/nothing_to_remove_linux.json",
    );
}

/// An uninstall that found nothing while the user manager could not be
/// asked names the one directory it looked in, under the line saying it found
/// nothing.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn daemon_uninstall_nothing_to_remove_linux_manager_unreachable_human() {
    let uninstalled =
        in_test_home(Manager::Unreachable, false, nothing, uninstall).expect("uninstall");
    assert_uninstall_golden(
        &uninstalled,
        "daemon_uninstall/nothing_to_remove_linux_manager_unreachable.txt",
    );
}

/// With nothing installed, a host whose `systemctl` would fail a `disable`
/// prints only that it found nothing: the stop by name finds no unit loaded,
/// and no `disable` is run.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn daemon_uninstall_nothing_to_remove_linux_stop_would_fail_human() {
    let uninstalled = in_test_home(
        Manager::Failing(
            loading_from_the_home,
            "disable",
            "Failed to disable unit: Unit file cfgd.service does not exist.",
        ),
        false,
        nothing,
        uninstall,
    )
    .expect("uninstall");
    assert!(!uninstalled.stopped);
    assert_uninstall_golden(
        &uninstalled,
        "daemon_uninstall/nothing_to_remove_linux_stop_would_fail.txt",
    );
}

/// A mask in the user unit's place is an administrator's: the uninstall
/// leaves it, stops and removes nothing, and says so under the line reporting
/// that it found no service to remove.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn daemon_uninstall_leaves_a_mask_linux_human() {
    let uninstalled = in_test_home(
        Manager::Answering(loading_from_the_home),
        false,
        a_mask_in_the_units_place,
        uninstall,
    )
    .expect("uninstall");
    assert!(!uninstalled.removed && !uninstalled.stopped);
    assert_uninstall_golden(&uninstalled, "daemon_uninstall/mask_left_linux.txt");
}

/// The unit file was deleted by hand while the manager still ran the
/// service: the uninstall stops it by name and removes the link the deleted
/// file left dangling, each on its own line, and reports a removal.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn daemon_uninstall_unit_deleted_by_hand_linux_human() {
    let uninstalled = in_test_home(
        Manager::Holding(loading_from_the_home, "active", the_home_unit),
        false,
        a_unit_deleted_by_hand,
        uninstall,
    )
    .expect("uninstall");
    assert!(uninstalled.removed && !uninstalled.stopped);
    assert_uninstall_golden(
        &uninstalled,
        "daemon_uninstall/unit_deleted_by_hand_linux.txt",
    );
}

/// The same teardown under `-o json`: `removed` is true, since a service was
/// there and is gone.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn daemon_uninstall_unit_deleted_by_hand_linux_json() {
    let uninstalled = in_test_home(
        Manager::Holding(loading_from_the_home, "active", the_home_unit),
        false,
        a_unit_deleted_by_hand,
        uninstall,
    )
    .expect("uninstall");
    let payload = DaemonUninstallOutput {
        removed: uninstalled.removed,
        stopped: uninstalled.stopped || uninstalled.stopped_by_name,
        ..uninstall_payload("linux", "cfgd.service")
    };
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_uninstall_doc(
        &payload,
        &uninstalled.notes,
        cfgd_core::Scope::User,
        uninstalled.stopped,
    ));
    drop(printer);
    cap.assert_json_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_uninstall/unit_deleted_by_hand_linux.json",
    );
}

/// A deb or rpm install runs the packaged unit, and nothing cfgd installed is
/// there: the uninstall stops nothing and says it found nothing to remove.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn daemon_uninstall_nothing_to_remove_linux_packaged_unit_running_human() {
    let uninstalled = in_test_home(
        Manager::Holding(loading_from_the_home, "active", the_packaged_unit),
        false,
        nothing,
        uninstall,
    )
    .expect("uninstall");
    assert!(!uninstalled.removed && uninstalled.notes.is_empty());
    assert_uninstall_golden(
        &uninstalled,
        "daemon_uninstall/nothing_to_remove_linux_packaged_unit_running.txt",
    );
}

/// The unit file was deleted by hand and the manager holds the unit but no
/// longer runs it: no line says a service was stopped, and the dangling link
/// is the removal.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn daemon_uninstall_unit_deleted_by_hand_not_running_linux_human() {
    let uninstalled = in_test_home(
        Manager::Holding(loading_from_the_home, "inactive", the_home_unit),
        false,
        a_unit_deleted_by_hand,
        uninstall,
    )
    .expect("uninstall");
    assert!(uninstalled.removed && !uninstalled.stopped);
    assert_uninstall_golden(
        &uninstalled,
        "daemon_uninstall/unit_deleted_by_hand_not_running_linux.txt",
    );
}

/// The unit file was deleted by hand and the manager cannot say what it holds
/// for the service: nothing is stopped, no line says so, and the dangling link
/// is the removal.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn daemon_uninstall_unit_deleted_by_hand_state_unknown_linux_human() {
    let uninstalled = in_test_home(
        Manager::Failing(
            loading_from_the_home,
            "LoadState",
            "Failed to connect to bus: No medium found",
        ),
        false,
        a_unit_deleted_by_hand,
        uninstall,
    )
    .expect("uninstall");
    assert!(uninstalled.removed && !uninstalled.stopped);
    assert_uninstall_golden(
        &uninstalled,
        "daemon_uninstall/unit_deleted_by_hand_state_unknown_linux.txt",
    );
}

/// The removal fails after the stop failed: the stop's warning renders under
/// the heading, then the failure row.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn daemon_uninstall_failed_after_a_failed_stop_linux_human() {
    let failed = in_test_home(
        Manager::Failing(
            loading_from_the_home,
            "disable",
            "Failed to disable unit: Access denied",
        ),
        false,
        a_directory_in_the_units_place,
        uninstall,
    )
    .expect_err("the removal fails");
    let (printer, cap) = Printer::for_test_doc();
    let err = cfgd::cli::daemon::daemon_uninstall_failed(&printer, failed, "linux", "cfgd.service");
    cfgd::cli::error::render_cli_error(&printer, &err);
    drop(printer);
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_uninstall/uninstall_failed_after_a_failed_stop_linux.txt",
    );
}

/// Render a real uninstall as `cfgd daemon uninstall` does and compare it
/// with the golden at `name`.
#[cfg(target_os = "linux")]
fn assert_uninstall_golden(uninstalled: &cfgd_core::daemon::UninstalledService, name: &str) {
    let payload = DaemonUninstallOutput {
        removed: uninstalled.removed,
        stopped: uninstalled.stopped || uninstalled.stopped_by_name,
        ..uninstall_payload("linux", "cfgd.service")
    };
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_daemon_uninstall_doc(
        &payload,
        &uninstalled.notes,
        cfgd_core::Scope::User,
        uninstalled.stopped,
    ));
    drop(printer);
    cap.assert_human_snapshot_in(Path::new(SNAPSHOT_ROOT), name);
}

#[test]
fn daemon_uninstall_uninstall_failed_human() {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(cfgd_core::output::error_doc(
        "cfgd",
        "uninstall_failed",
        "Failed to uninstall daemon service: unit file not found",
        serde_json::json!({ "platform": "linux", "service": "cfgd.service" }),
    ));
    drop(printer);
    cap.assert_human_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_uninstall/uninstall_failed.txt",
    );
}

#[test]
fn daemon_uninstall_uninstall_failed_json() {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(cfgd_core::output::error_doc(
        "cfgd",
        "uninstall_failed",
        "Failed to uninstall daemon service: unit file not found",
        serde_json::json!({ "platform": "linux", "service": "cfgd.service" }),
    ));
    drop(printer);
    let json = cap.json().expect("doc captured json");
    assert_eq!(json["error"], "uninstall_failed");
    assert_eq!(json["platform"], "linux");
    cap.assert_json_snapshot_in(
        Path::new(SNAPSHOT_ROOT),
        "daemon_uninstall/uninstall_failed.json",
    );
}
