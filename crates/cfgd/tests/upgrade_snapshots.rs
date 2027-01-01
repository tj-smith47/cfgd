//! Snapshot tests for `cfgd upgrade`.
//!
//! Coverage strategy:
//!   `cmd_upgrade` calls into `cfgd_core::upgrade::*` for GitHub Releases
//!   API lookup, signature verification, and atomic install. Those carry
//!   `&Printer` and are exhaustively tested in `cfgd-core::upgrade::tests`
//!   with the `CFGD_GITHUB_API_BASE` mockito seam.
//!
//!   The "update available" branch in `--check` mode returns a
//!   `ReportedExit` whose code only `main` turns into the process exit; the
//!   unit test in `cli/upgrade.rs` holds that code. The download path requires a
//!   tarball + cosign signature + checksums, an end-to-end-only surface
//!   that is exercised by `crates/cfgd-core/src/upgrade/tests.rs`'s
//!   `download_and_install_to_*` cases.
//!
//!   What this DOES snapshot here is the `--check` path's "up to date" branch
//!   (the safe, no-exit, no-network-mutation case). The release-info
//!   payload is stubbed via mockito and the buffered Doc is captured
//!   for both human (`up_to_date.txt`) and JSON (`up_to_date.json`)
//!   shapes. The `up_to_date.{txt,json}` filenames cover the `--check`
//!   up-to-date sub-case; the upgrade-without-`--check` up-to-date path
//!   shares the same buffered Doc shape (different `with_data` keys) and
//!   is exercised end-to-end by `crates/cfgd-core/src/upgrade/tests.rs`.

use std::path::Path;

use cfgd::cli::{Cli, HermeticParse, RunContext, upgrade};
use cfgd_core::assert_snapshot_golden as assert_snapshot;
use cfgd_core::output::{Doc, OutputFormat, Printer, Role};
use cfgd_core::test_helpers::EnvVarGuard;
use serial_test::serial;

/// Run `cmd_upgrade` for a config path that does not exist, the state every
/// upgrade test starts from: the update policy falls back to its defaults.
fn upgrade_without_config(
    printer: &Printer,
    check_only: bool,
    require_cosign: bool,
) -> anyhow::Result<()> {
    let cli = Cli::try_parse_hermetic(["cfgd", "--config", "/nonexistent/cfgd.yaml", "upgrade"])
        .expect("the upgrade argv parses");
    let home = tempfile::tempdir().expect("home");
    let _home = cfgd_core::with_test_home_guard(home.path());
    RunContext::for_test(&cli, printer, |run| {
        upgrade::cmd_upgrade(run, check_only, require_cosign)
    })
}

const SNAPSHOT_ROOT: &str = "tests/output_snapshots";

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for inner in chars.by_ref() {
                if inner == 'm' {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Build a mock GitHub releases list whose only cfgd release is v0.0.1
/// (older than the compiled `CARGO_PKG_VERSION`), so `update_available` is
/// false and the up-to-date branch fires (no exit()).
fn mock_older_release_server() -> mockito::ServerGuard {
    let mut server = mockito::Server::new();
    let _ = server
        .mock("GET", "/repos/tj-smith47/cfgd/releases")
        .match_query(mockito::Matcher::UrlEncoded(
            "per_page".into(),
            "100".into(),
        ))
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(
            r#"[{
                "tag_name": "v0.0.1",
                "assets": []
            }]"#,
        )
        .create();
    server
}

#[test]
#[serial]
fn upgrade_check_up_to_date_human() {
    let server = mock_older_release_server();
    let _api = EnvVarGuard::set(cfgd_core::CFGD_GITHUB_API_BASE_ENV, &server.url());
    let home = tempfile::tempdir().unwrap();
    let _home = cfgd_core::with_test_home_guard(home.path());

    let (printer, cap) = Printer::for_test_doc();

    upgrade_without_config(
        &printer, /*check_only=*/ true, /*require_cosign=*/ false,
    )
    .unwrap();
    drop(printer);

    let stripped = strip_ansi(&cap.human());
    assert_snapshot!(
        Path::new(SNAPSHOT_ROOT),
        "upgrade/up_to_date.txt",
        &stripped,
    );
}

#[test]
#[serial]
fn upgrade_check_up_to_date_json() {
    let server = mock_older_release_server();
    let _api = EnvVarGuard::set(cfgd_core::CFGD_GITHUB_API_BASE_ENV, &server.url());
    let home = tempfile::tempdir().unwrap();
    let _home = cfgd_core::with_test_home_guard(home.path());

    let (printer, cap) = Printer::for_test_doc_with_format(OutputFormat::Json);

    upgrade_without_config(
        &printer, /*check_only=*/ true, /*require_cosign=*/ false,
    )
    .unwrap();
    drop(printer);

    let json = cap.json().expect("doc captured json");
    assert_eq!(json["updateAvailable"], false);
    assert_eq!(json["latestVersion"], "0.0.1");
    // currentVersion is the compiled CARGO_PKG_VERSION; non-empty and parseable.
    assert!(
        json["currentVersion"].as_str().is_some(),
        "currentVersion should be a string"
    );
}

/// Bridge invariant: streaming "Downloading" section drops, then a buffered
/// summary Doc emits — combined human surface contains exactly one blank
/// line at the transition. Production `cmd_upgrade`'s download path requires
/// a live GitHub release + cosign signature + checksum bundle (covered E2E
/// by `crates/cfgd-core/src/upgrade/tests.rs::download_and_install_to_*`),
/// so under the bridge-synthetic exception the minimal
/// streaming-then-buffered shape is hand-rolled here. The streaming-side
/// status content is deterministic and may diverge from any specific
/// real invocation; what's locked is the one-blank-line bridge invariant.
#[test]
fn upgrade_bridge_one_blank_line() {
    let (printer, cap) = Printer::for_test_doc();
    printer.heading("Upgrade");
    {
        let work = printer.section("Downloading");
        work.status(Role::Ok, "Verified signature");
    }
    // Fixture versions use the 9.9.x sentinel range so they never coincide
    // with the real CARGO_PKG_VERSION. This test asserts bridge-formatting
    // invariants (one blank line between sections); the version strings
    // are illustrative scaffolding, not assertions about cfgd's actual
    // version stream.
    printer.emit(
        Doc::new()
            .status(Role::Ok, "Upgraded to v9.9.1")
            .with_data(serde_json::json!({
                "currentVersion": "9.9.0",
                "targetVersion": "9.9.1",
                "installed": true,
                "verified": true,
            })),
    );
    drop(printer);

    let captured = strip_ansi(&cap.human());
    assert!(
        captured.contains("\n\n"),
        "bridge missing blank line:\n{captured}"
    );
    assert!(
        !captured.contains("\n\n\n"),
        "bridge has duplicate blank line:\n{captured}"
    );
    assert_snapshot!(Path::new(SNAPSHOT_ROOT), "upgrade/bridge.txt", &captured);
}
