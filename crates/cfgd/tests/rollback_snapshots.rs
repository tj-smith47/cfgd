//! Snapshot tests for `cfgd rollback`.
//!
//! Real `cmd_rollback` capture against tempdir state DBs seeded directly
//! through the public `StateStore` API. Snapshots lock the section headers,
//! statuses, kv block, and buffered summary.
//!
//! Regenerate with:
//!     INSTA_UPDATE=always cargo test -p cfgd --test rollback_snapshots

use cfgd_test_fixtures as common;

use std::path::Path;

use cfgd::cli::output_types::RollbackOutput;
use cfgd::cli::rollback::{build_rollback_doc, cmd_rollback};
use cfgd_core::assert_snapshot_golden as assert_snapshot;
use cfgd_core::output::{Doc, Printer, PromptAnswer, Role, TitleLabel, Verbosity};
use cfgd_core::reconciler::PhaseName;
use pretty_assertions::assert_eq;

use common::{
    rollback_state_no_changes_setup, rollback_state_with_backups_setup,
    rollback_state_with_created_files_setup, rollback_state_with_multiline_script_action_setup,
    rollback_state_with_non_file_actions_setup,
};

const SNAPSHOT_ROOT: &str = "tests/output_snapshots";

/// Real `cmd_rollback` against a seeded state DB with file backups — restores
/// v1 content of one file from apply 2's backup row. Locks the kv prelude,
/// the `Phase: Files` section status, the buffered "Rollback complete" line.
#[test]
fn rollback_happy_human() {
    let (_workspace, state_dir, target, apply_id) = rollback_state_with_backups_setup();

    let (printer, cap) = Printer::for_test_doc();
    let printer = printer.with_hints_enabled(true);

    cmd_rollback(
        &printer,
        apply_id,
        true,
        &Default::default(),
        Some(state_dir.path()),
        cfgd_core::Scope::User,
    )
    .unwrap();
    drop(printer);

    let stripped = cfgd_core::normalize_for_snapshot(
        &strip_ansi(&cap.human()),
        &[(target.as_path(), "<TARGET>")],
    );
    assert_snapshot!(Path::new(SNAPSHOT_ROOT), "rollback/happy.txt", &stripped);
}

/// A rollback that UNDOES a create rather than restoring content — the
/// `N newly created files removed` line, which no other golden covers and
/// which is a count and a noun in the middle of a sentence rather than at the
/// head of one.
#[test]
fn rollback_removed_files_human() {
    let (_workspace, state_dir, created, apply_id) = rollback_state_with_created_files_setup();

    let (printer, cap) = Printer::for_test_doc();
    let printer = printer.with_hints_enabled(true);

    cmd_rollback(
        &printer,
        apply_id,
        true,
        &Default::default(),
        Some(state_dir.path()),
        cfgd_core::Scope::User,
    )
    .unwrap();
    drop(printer);

    for path in &created {
        assert!(!path.exists(), "{} must be removed", path.display());
    }
    let labels: Vec<String> = (0..created.len())
        .map(|index| format!("<TARGET{index}>"))
        .collect();
    let subs: Vec<(&Path, &str)> = created
        .iter()
        .map(|path| path.as_path())
        .zip(labels.iter().map(String::as_str))
        .collect();
    let stripped = cfgd_core::normalize_for_snapshot(&strip_ansi(&cap.human()), &subs);
    assert_snapshot!(
        Path::new(SNAPSHOT_ROOT),
        "rollback/removed_files.txt",
        &stripped
    );
}

/// JSON payload roundtrip — RollbackOutput shape via build_rollback_doc + cap.json().
#[test]
fn rollback_happy_json() {
    let output = RollbackOutput {
        apply_id: 1,
        files_restored: 1,
        files_removed: 0,
        files_failed: 0,
        non_file_actions: Vec::new(),
    };
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_rollback_doc(&output));
    drop(printer);

    let expected = serde_json::to_value(&output).unwrap();
    let actual = cap.json().expect("rollback doc carries a payload");
    assert_eq!(
        actual, expected,
        "emit -o json must match serde_json::to_value(RollbackOutput)"
    );
    cap.assert_json_snapshot_in(Path::new(SNAPSHOT_ROOT), "rollback/happy.json");
}

/// Target apply has no subsequent changes — `cmd_rollback` short-circuits
/// with the "already at this apply" status.
#[test]
fn rollback_no_changes_human() {
    let (state_dir, apply_id) = rollback_state_no_changes_setup();

    let (printer, cap) = Printer::for_test_doc();

    cmd_rollback(
        &printer,
        apply_id,
        true,
        &Default::default(),
        Some(state_dir.path()),
        cfgd_core::Scope::User,
    )
    .unwrap();
    drop(printer);

    let stripped = strip_ansi(&cap.human());
    assert_snapshot!(
        Path::new(SNAPSHOT_ROOT),
        "rollback/no_changes.txt",
        &stripped,
    );
}

/// `yes=false` + `PromptAnswer::Confirm(true)` drives the accept path:
/// prompt fires silently, reconciler restores, "Rollback complete" lands.
/// The accept-confirm-then-success pattern needs a dedicated snapshot
/// because the rejection snapshot stops before the success surface emits.
#[test]
fn rollback_accept_human() {
    let (_workspace, state_dir, target, apply_id) = rollback_state_with_backups_setup();

    let (printer, buf) = Printer::for_test_with_prompt_responses_at(
        vec![PromptAnswer::Confirm(true)],
        Verbosity::Normal,
    );
    let printer = printer.with_hints_enabled(true);

    cmd_rollback(
        &printer,
        apply_id,
        false,
        &Default::default(),
        Some(state_dir.path()),
        cfgd_core::Scope::User,
    )
    .unwrap();
    printer.flush();
    drop(printer);

    let raw = buf.lock().unwrap().clone();
    let stripped =
        cfgd_core::normalize_for_snapshot(&strip_ansi(&raw), &[(target.as_path(), "<TARGET>")]);
    assert_snapshot!(Path::new(SNAPSHOT_ROOT), "rollback/accept.txt", &stripped);
}

/// `yes=false` + `PromptAnswer::Confirm(false)` drives the rejection path:
/// "Aborted" status, no reconciler invocation.
#[test]
fn rollback_aborted_human() {
    let (_workspace, state_dir, target, apply_id) = rollback_state_with_backups_setup();

    let (printer, buf) = Printer::for_test_with_prompt_responses_at(
        vec![PromptAnswer::Confirm(false)],
        Verbosity::Normal,
    );

    cmd_rollback(
        &printer,
        apply_id,
        false,
        &Default::default(),
        Some(state_dir.path()),
        cfgd_core::Scope::User,
    )
    .unwrap();
    printer.flush();
    drop(printer);

    let raw = buf.lock().unwrap().clone();
    let stripped =
        cfgd_core::normalize_for_snapshot(&strip_ansi(&raw), &[(target.as_path(), "<TARGET>")]);
    assert_snapshot!(Path::new(SNAPSHOT_ROOT), "rollback/aborted.txt", &stripped);
}

/// Seeded state has a non-file (package) action after the target apply.
/// `cmd_rollback` lists the action under the "non-file actions require
/// manual review" section with bullets — proves the indent-hack closure
/// at rollback.rs:108 under real data (bullets render at section depth,
/// not at column 0).
#[test]
fn rollback_non_file_actions_human() {
    let (state_dir, apply_id) = rollback_state_with_non_file_actions_setup();

    let (printer, cap) = Printer::for_test_doc();

    cmd_rollback(
        &printer,
        apply_id,
        true,
        &Default::default(),
        Some(state_dir.path()),
        cfgd_core::Scope::User,
    )
    .unwrap();
    drop(printer);

    let stripped = strip_ansi(&cap.human());
    assert_snapshot!(
        Path::new(SNAPSHOT_ROOT),
        "rollback/non_file_actions.txt",
        &stripped,
    );
}

/// A "script" journal action's `resource_id` is the raw
/// run_str body — the "Actions" bullet must condense a multi-line body
/// rather than interpolating it raw (which trips `Renderer::write_line`'s
/// no-embedded-newline assert), while the JSON `non_file_actions` payload
/// keeps the raw resource_id untouched.
#[test]
fn rollback_non_file_script_action_condenses_multiline_bullet() {
    let (state_dir, apply_id) = rollback_state_with_multiline_script_action_setup();

    let (printer, cap) = Printer::for_test_doc();

    cmd_rollback(
        &printer,
        apply_id,
        true,
        &Default::default(),
        Some(state_dir.path()),
        cfgd_core::Scope::User,
    )
    .unwrap();
    drop(printer);

    let human = strip_ansi(&cap.human());
    assert!(
        !human.contains("echo line-two"),
        "Actions row must condense away subsequent lines, got: {human}"
    );
    assert!(
        human.contains("echo line-one"),
        "condensed row should reference the first line, got: {human}"
    );

    let json = cap.json().expect("rollback doc carries a payload");
    let actions = json["nonFileActions"].as_array().unwrap();
    assert_eq!(
        actions[0], "echo line-one\necho line-two",
        "JSON payload must preserve the raw multi-line resource_id byte-identical"
    );
}

/// Bridge invariant: streaming section drops, buffered Doc emits — combined
/// human surface contains exactly one blank line at the transition.
#[test]
fn rollback_bridge_one_blank_line() {
    let (printer, cap) = Printer::for_test_doc();

    printer.heading_title(&TitleLabel::new("Rollback", "#1"));
    printer.kv_block([("File backups to restore".to_string(), "1".to_string())]);
    {
        let rb_sec = printer.section_phase(&PhaseName::Files.section_label());
        rb_sec.status_simple(Role::Ok, "1 file processed");
    }

    let doc = Doc::new()
        .status(Role::Ok, "Rollback complete")
        .with_data(&RollbackOutput {
            apply_id: 1,
            files_restored: 1,
            files_removed: 0,
            files_failed: 0,
            non_file_actions: Vec::new(),
        });
    printer.emit(doc);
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

    assert_snapshot!(Path::new(SNAPSHOT_ROOT), "rollback/bridge.txt", &captured);
}

// ─────────────────────────────────────────────────────
// snapshot helpers
// ─────────────────────────────────────────────────────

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
