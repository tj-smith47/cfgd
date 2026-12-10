//! Snapshot tests for `cfgd profile switch`.
//!
//! Each case drives real `cmd_profile_switch` against a tempdir-backed fixture
//! and captures the rendered output through `Printer::for_test_doc()`. The
//! error paths (`not_found`) emit a `Role::Fail` Doc carrying `{error, name}`
//! before the `anyhow::bail!` fires, so structured consumers see a stable
//! shape on every code path.
//!
//! Goldens live under `tests/output_snapshots/profile_switch/`. Regenerate with:
//!     INSTA_UPDATE=always cargo test -p cfgd --test profile_switch_snapshots

use cfgd_test_fixtures as common;

use std::path::Path;

use cfgd::cli::error::render_cli_error;
use cfgd::cli::profile::cmd_profile_switch;
use cfgd_core::assert_snapshot_golden as assert_snapshot;
use cfgd_core::output::Printer;

use common::{cli_for, normalize_profile_paths, profile_test_config_setup};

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

#[test]
fn profile_switch_happy_human() {
    let (config_dir, state_dir) = profile_test_config_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let (printer, cap) = Printer::for_test_doc();
    let printer = printer.with_hints_enabled(true);

    cfgd::cli::RunContext::for_test(&cli, &printer, |run| cmd_profile_switch(run, "work")).unwrap();
    drop(printer);

    let stripped = normalize_profile_paths(&strip_ansi(&cap.human()), config_dir.path());
    assert_snapshot!(
        Path::new(SNAPSHOT_ROOT),
        "profile_switch/happy.txt",
        &stripped,
    );
}

#[test]
fn profile_switch_happy_json() {
    let (config_dir, state_dir) = profile_test_config_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let (printer, cap) = Printer::for_test_doc();

    cfgd::cli::RunContext::for_test(&cli, &printer, |run| cmd_profile_switch(run, "work")).unwrap();
    drop(printer);

    let json = cap.json().expect("doc captured json");
    assert_eq!(json["from"], "default");
    assert_eq!(json["to"], "work");
    cap.assert_json_snapshot_in(Path::new(SNAPSHOT_ROOT), "profile_switch/happy.json");
}

#[test]
fn profile_switch_not_found_json_payload_is_dir_oriented() {
    let (config_dir, state_dir) = profile_test_config_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let (printer, cap) = Printer::for_test_doc();

    let err =
        cfgd::cli::RunContext::for_test(&cli, &printer, |run| cmd_profile_switch(run, "missing"))
            .expect_err("switching to nonexistent profile must error");
    render_cli_error(&printer, &err);
    drop(printer);

    let json = cap.json().expect("error doc captured json");
    assert_eq!(json["error"], "not_found");
    assert_eq!(json["name"], "missing");
    let profiles_dir = json["profilesDir"]
        .as_str()
        .expect("payload names the probed profiles dir");
    assert!(
        profiles_dir.ends_with("/profiles") && !profiles_dir.contains('\\'),
        "profilesDir must be the posix profiles directory, got: {profiles_dir}"
    );
    assert!(
        json.get("profilePath").is_none(),
        "single-file profilePath key is replaced by profilesDir"
    );
    let available: Vec<&str> = json["available"]
        .as_array()
        .expect("available list present")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(available, vec!["default", "work"]);
}

/// A machine bound to an entry the config no longer lists: the note about the
/// skipped binding sits under the heading, and the refusal after it is the
/// next block, one blank line down.
#[test]
fn profile_switch_with_a_skipped_binding_notes_it_above_the_refusal() {
    let (config_dir, state_dir) = profile_test_config_setup();
    let config = config_dir.path().join("cfgd.yaml");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(
        &config,
        format!("{text}  hostProfiles:\n    laptop: work\n"),
    )
    .unwrap();
    cfgd_core::state::StateStore::open_in_dir(state_dir.path())
        .unwrap()
        .set_host_binding(&config, Some("gone"), None)
        .unwrap();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let (printer, cap) = Printer::for_test_doc();

    let err =
        cfgd::cli::RunContext::for_test(&cli, &printer, |run| cmd_profile_switch(run, "work"))
            .expect_err("no entry is selected, so the switch is refused");
    render_cli_error(&printer, &err);
    drop(printer);

    let stripped = normalize_profile_paths(&strip_ansi(&cap.human()), config_dir.path());
    assert_eq!(
        stripped.matches("which the config no longer lists").count(),
        1,
        "{stripped}"
    );
    assert_snapshot!(
        Path::new(SNAPSHOT_ROOT),
        "profile_switch/skipped_binding_note.txt",
        &stripped,
    );
}

#[test]
fn profile_switch_not_found_human() {
    let (config_dir, state_dir) = profile_test_config_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let (printer, cap) = Printer::for_test_doc();

    let err =
        cfgd::cli::RunContext::for_test(&cli, &printer, |run| cmd_profile_switch(run, "missing"))
            .expect_err("switching to nonexistent profile must error");
    assert!(err.to_string().contains("not found"));
    render_cli_error(&printer, &err);
    drop(printer);

    let stripped = normalize_profile_paths(&strip_ansi(&cap.human()), config_dir.path());
    assert_snapshot!(
        Path::new(SNAPSHOT_ROOT),
        "profile_switch/not_found.txt",
        &stripped,
    );
}
