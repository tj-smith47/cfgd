//! Snapshot tests for `cfgd source replace`.
//!
//! Cases:
//!   - `source_replace/not_found.txt` — error-path Doc when the old source
//!     doesn't exist.
//!   - `source_replace/happy.{txt,json}` — `cmd_source_replace` swaps the
//!     subscribed URL from one local bare repo to another end-to-end. Drives
//!     `cmd_source_add` first to seed the initial subscription, then runs
//!     `cmd_source_replace` against a second `make_bare_source_repo`.
//!
//! The `file://` fixtures rely on `CFGD_ALLOW_LOCAL_SOURCES=1`.
//!
//! Goldens live under `tests/output_snapshots/source_replace/`. Regenerate with:
//!     INSTA_UPDATE=always cargo test -p cfgd --test source_replace_snapshots

use cfgd_test_fixtures as common;

use std::path::Path;

use cfgd::cli::error::render_cli_error;
use cfgd::cli::source::{cmd_source_add, cmd_source_replace};
use cfgd_core::assert_snapshot_golden as assert_snapshot;
use cfgd_core::output::Printer;
use serial_test::serial;

use common::{cli_for, make_bare_source_repo, source_add_args, source_test_config_setup};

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

fn normalize_bare(raw: &str, bares: &[(&std::path::Path, &str)]) -> String {
    // Posixify text + path keys FIRST, then substitute — otherwise the
    // captured output (already in `/` form from libgit2 URL emission on
    // Windows) won't match a Windows `PathBuf`'s `\`-form `to_string_lossy`.
    let normalized = cfgd_core::normalize_for_snapshot(raw, bares);
    // `to_file_url` emits `file:///<absolute-posix-path>` on every OS; on
    // Windows the substituted path lacks a leading `/`, leaving the URL
    // prefix's third slash visible (`file:///<PLACEHOLDER>`). Fold to the
    // unix shape (`file://<PLACEHOLDER>`) so a single golden survives both.
    let folded = bares.iter().fold(normalized, |acc, (_, label)| {
        let win_form = ["file:///", label].concat();
        let unix_form = ["file://", label].concat();
        acc.replace(&win_form, &unix_form)
    });
    strip_spinner_duration(folded)
}

/// Strip non-deterministic spinner finish durations like ` (0.0s)` so goldens
/// survive runtime variance.
use cfgd_core::output::test_capture::strip_spinner_duration;

#[test]
#[serial]
fn source_replace_happy_human() {
    let _allow =
        cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let (config_dir, state_dir) = source_test_config_setup();
    let bare_root = tempfile::tempdir().unwrap();
    let bare_old = make_bare_source_repo(bare_root.path(), "replace-old", None);
    let bare_new = make_bare_source_repo(bare_root.path(), "replace-new", None);
    let url_old = cfgd_core::test_helpers::file_url(&bare_old);
    let url_new = cfgd_core::test_helpers::file_url(&bare_new);

    let cli = cli_for(config_dir.path(), state_dir.path());

    // Seed the initial subscription via cmd_source_add (matches add fixture).
    let (add_printer, _add_cap) = Printer::for_test_doc();
    let mut args = source_add_args(url_old);
    args.name = Some("replace-old".into());
    cfgd::cli::RunContext::for_test(&cli, &add_printer, |run| cmd_source_add(run, &args))
        .expect("seed source");
    drop(add_printer);

    let (printer, cap) = Printer::for_test_doc();
    let printer = printer.with_hints_enabled(true);
    cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_source_replace(run, "replace-old", &url_new)
    })
    .unwrap();
    drop(printer);

    let stripped = normalize_bare(
        &strip_ansi(&cap.human()),
        &[
            (&bare_old, "<BARE_OLD>"),
            (&bare_new, "<BARE_NEW>"),
            (bare_root.path(), "<BARE_ROOT>"),
            (config_dir.path(), "<CONFIG_DIR>"),
            (state_dir.path(), "<STATE_DIR>"),
        ],
    );
    assert_snapshot!(
        Path::new(SNAPSHOT_ROOT),
        "source_replace/happy.txt",
        &stripped,
    );

    let json = cap.json().expect("doc captured json");
    assert_eq!(json["oldName"], "replace-old");
    assert_eq!(json["newUrl"], url_new);

    // Roll our own JSON snapshot — the captured payload carries the tempdir
    // path, so route it through the same normalize_bare helper used for
    // the human surface.
    let json_pretty = serde_json::to_string_pretty(&json).unwrap();
    let normalized_json = normalize_bare(
        &json_pretty,
        &[
            (&bare_old, "<BARE_OLD>"),
            (&bare_new, "<BARE_NEW>"),
            (bare_root.path(), "<BARE_ROOT>"),
        ],
    );
    assert_snapshot!(
        Path::new(SNAPSHOT_ROOT),
        "source_replace/happy.json",
        &normalized_json,
    );
}

/// A replace carries the whole subscription block, `overrides` and `reject`
/// included though `SourceAddArgs` cannot express them, and the whole sync block
/// but its pin, which names a ref of the old repository. Every field is set to a
/// non-default value first, so nothing can survive by accident.
#[test]
#[serial]
fn source_replace_carries_every_subscription_field() {
    let _allow =
        cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let (config_dir, state_dir) = source_test_config_setup();
    let bare_root = tempfile::tempdir().unwrap();
    let bare_old = make_bare_source_repo(bare_root.path(), "carry-old", None);
    let bare_new = make_bare_source_repo(bare_root.path(), "carry-new", None);
    let url_old = cfgd_core::test_helpers::file_url(&bare_old);
    let url_new = cfgd_core::test_helpers::file_url(&bare_new);

    let cli = cli_for(config_dir.path(), state_dir.path());
    let (add_printer, _add_cap) = Printer::for_test_doc();
    let mut args = source_add_args(url_old);
    args.name = Some("carry-old".into());
    cfgd::cli::RunContext::for_test(&cli, &add_printer, |run| cmd_source_add(run, &args))
        .expect("seed source");
    drop(add_printer);

    // Populate every field of the subscription block on disk.
    let config_path = cli.config.clone();
    let mut raw: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&config_path).expect("read config"))
            .expect("parse config");
    let populated: serde_yaml::Value = serde_yaml::from_str(
        "profile: default\npriority: 700\nacceptRecommended: true\noptIn:\n  - tmux\nallowScripts: true\nrequireSignedCommits: true\noverrides:\n  env:\n    EDITOR: vim\nreject:\n  packages:\n    - htop\n",
    )
    .expect("parse subscription");
    raw["spec"]["sources"][0]["subscription"] = populated.clone();
    raw["spec"]["sources"][0]["sync"] =
        serde_yaml::from_str("interval: 6h\nautoApply: true\npinVersion: v1.0.0\nrequired: true\n")
            .expect("parse sync");
    // The knob being carried is `requireSignedCommits: true`, and the fixture
    // repo's commits are unsigned — `allowUnsigned` lets the re-home's fetch
    // succeed without weakening what the block records.
    raw["spec"]["security"] = serde_yaml::from_str("allowUnsigned: true\n").expect("security");
    std::fs::write(
        &config_path,
        serde_yaml::to_string(&raw).expect("serialize config"),
    )
    .expect("write config");

    let (printer, _cap) = Printer::for_test_doc();
    cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_source_replace(run, "carry-old", &url_new)
    })
    .expect("replace");
    drop(printer);

    let after: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&config_path).expect("read config"))
            .expect("parse config");
    let block = after["spec"]["sources"][0]["subscription"]
        .as_mapping()
        .expect("re-homed source carries a subscription block");
    for (key, value) in populated.as_mapping().expect("mapping") {
        assert_eq!(
            block.get(key),
            Some(value),
            "field {key:?} was dropped by the re-home"
        );
    }
    let sync = &after["spec"]["sources"][0]["sync"];
    assert_eq!(sync["interval"], "6h");
    assert_eq!(sync["autoApply"], true);
    assert_eq!(sync["required"], true);
    assert!(sync.get("pinVersion").is_none(), "{sync:?}");
    assert_eq!(after["spec"]["sources"][0]["origin"]["url"], url_new);
    let checkout = git2::Repository::open(
        cli.cache_dir
            .as_deref()
            .expect("cache dir")
            .join("sources/carry-old"),
    )
    .expect("the fetched checkout is cached");
    let origin = checkout.find_remote("origin").expect("origin");
    assert_eq!(origin.url().expect("url"), url_new);
}

#[test]
fn source_replace_not_found_human() {
    let (config_dir, state_dir) = source_test_config_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let (printer, cap) = Printer::for_test_doc();

    let err = cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_source_replace(run, "missing", "https://github.com/team/new.git")
    })
    .expect_err("missing old source must return Err");
    render_cli_error(&printer, &err);
    drop(printer);

    let stripped = strip_ansi(&cap.human());
    assert_snapshot!(
        Path::new(SNAPSHOT_ROOT),
        "source_replace/not_found.txt",
        &stripped,
    );

    let _meta = err
        .downcast_ref::<cfgd::cli::CliErrorMeta>()
        .expect("handler returns CliErrorMeta");
}
