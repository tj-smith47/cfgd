//! `cfgd apply --plan <file>`: the replay, and the refusals.
//!
//! Every plan file here is produced by the real `cmd_plan` under `-o json`, so
//! the producer and the consumer are pinned against each other.

use cfgd_test_fixtures as common;

use std::path::Path;

use cfgd::cli::apply::run_apply;
use cfgd::cli::plan::cmd_plan;
use cfgd::cli::{ApplyArgs, Cli, HermeticParse, PlanArgs};
use cfgd_core::output::{OutputFormat, Printer};
use cfgd_core::state::{ApplyStatus, StateStore};
use cfgd_core::test_helpers::test_printer;

use common::{apply_args, cli_for, plan_args, tiny_profile_setup};

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

/// Write what `cfgd plan -o json` produced to `dest`, exactly as a shell
/// redirect would. `dest` is in the STATE directory: a file written inside the
/// config directory is itself a change to what the derivation read, which is
/// the very thing the refusal tests move.
fn record_plan_file(cli: &Cli, args: &PlanArgs, dest: &Path) {
    let (printer, cap) = Printer::for_test_doc_with_format(OutputFormat::Json);
    cfgd::cli::RunContext::for_test(cli, &printer, |run| cmd_plan(run, args)).unwrap();
    drop(printer);
    let payload = cap.json().expect("plan doc carries a payload");
    std::fs::write(dest, serde_json::to_string(&payload).unwrap()).unwrap();
}

/// `ApplyArgs` for a replay of `path` — `apply_args()`'s defaults, plus the file.
fn replay_args(path: &Path) -> ApplyArgs {
    ApplyArgs {
        plan: Some(cfgd::cli::PathArg::from(path.as_os_str().to_owned())),
        ..apply_args()
    }
}

/// What a refusal puts on the wire, rendered through the CLI's own error sink,
/// so a pin sees the bytes a script reads.
fn payload_of(err: &anyhow::Error) -> serde_json::Value {
    let (printer, cap) = Printer::for_test_doc_with_format(OutputFormat::Json);
    let _ = cfgd::cli::error::render_cli_error(&printer, err);
    drop(printer);
    cap.json().expect("an error doc carries a payload")
}

#[test]
fn a_saved_plan_applies_the_actions_it_recorded() {
    let (config_dir, state_dir, target) = tiny_profile_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let plan_file = state_dir.path().join("plan.json");
    record_plan_file(&cli, &plan_args(), &plan_file);
    assert!(!target.exists(), "the plan itself changes nothing");

    let printer = test_printer();
    let outcome = cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
        run_apply(run, &replay_args(&plan_file))
    })
    .unwrap();

    assert_eq!(outcome.status, ApplyStatus::Success);
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "hello world",
        "the recorded file action ran: {}",
        target.display()
    );
}

#[test]
fn a_replay_runs_the_files_own_actions_rather_than_planning_again() {
    let (config_dir, state_dir, target) = tiny_profile_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let plan_file = state_dir.path().join("plan.json");
    record_plan_file(&cli, &plan_args(), &plan_file);

    // Aim the recorded deploy somewhere the config never names. A run that
    // planned again would write `target`; a replay writes this.
    let renamed = config_dir.path().join("out").join("renamed.txt");
    let body = std::fs::read_to_string(&plan_file)
        .unwrap()
        .replace("out/hello.txt", "out/renamed.txt");
    std::fs::write(&plan_file, body).unwrap();

    let printer = test_printer();
    cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
        run_apply(run, &replay_args(&plan_file))
    })
    .unwrap();

    assert_eq!(
        std::fs::read_to_string(&renamed).unwrap(),
        "hello world",
        "the file's own action ran: {}",
        renamed.display()
    );
    assert!(
        !target.exists(),
        "nothing re-planned the profile: {}",
        target.display()
    );
}

#[test]
fn a_saved_plan_is_refused_once_the_config_moves() {
    let (config_dir, state_dir, target) = tiny_profile_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let plan_file = state_dir.path().join("plan.json");
    record_plan_file(&cli, &plan_args(), &plan_file);

    // The recorded stamp is (mtime, len), so APPENDING moves it whatever the
    // filesystem's timestamp granularity is — a same-length rewrite inside one
    // mtime tick would not, and this test is about the refusal.
    let profile = config_dir.path().join("profiles").join("tiny.yaml");
    let body = std::fs::read_to_string(&profile).unwrap();
    std::fs::write(&profile, format!("{body}# the operator edited this\n")).unwrap();

    let printer = test_printer();
    let err = cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
        run_apply(run, &replay_args(&plan_file))
    })
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("plan.json is stale"),
        "the refusal names the file: {err}"
    );
    assert!(
        err.contains("tiny.yaml"),
        "the refusal names what moved: {err}"
    );
    assert!(err.contains("`cfgd plan -o json`"), "{err}");
    assert!(!target.exists(), "a refused plan runs nothing: {err}");
}

#[test]
fn a_saved_plan_naming_an_input_it_could_not_read_is_refused_as_stale() {
    let (config_dir, state_dir, target) = tiny_profile_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let plan_file = state_dir.path().join("plan.json");
    record_plan_file(&cli, &plan_args(), &plan_file);

    // The shape a derivation writes when a directory beneath a source could not
    // be listed: every stamp still matches, and the input is marked unreadable.
    let mut doc: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&plan_file).unwrap()).unwrap();
    let inputs = doc["savedPlan"]["configInputs"].as_array_mut().unwrap();
    let unread = inputs.last().unwrap()["path"].as_str().unwrap().to_string();
    inputs.last_mut().unwrap()["unreadable"] = serde_json::Value::Bool(true);
    std::fs::write(&plan_file, serde_json::to_string(&doc).unwrap()).unwrap();

    let printer = test_printer();
    let err = cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
        run_apply(run, &replay_args(&plan_file))
    })
    .unwrap_err();
    let text = err.to_string();
    assert!(
        text.contains("could not be read when it was written"),
        "the refusal says why nothing it can compare moved: {text}"
    );
    let payload = payload_of(&err);
    assert_eq!(payload["error"], "stale", "{payload}");
    assert_eq!(payload["changed"], unread.as_str(), "{payload}");
    assert_eq!(payload["unreadable"], true, "{payload}");
    assert!(!target.exists(), "a refused plan runs nothing: {text}");
}

#[test]
fn a_saved_plan_is_refused_once_an_apply_has_run() {
    let (config_dir, state_dir, target) = tiny_profile_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let plan_file = state_dir.path().join("plan.json");
    record_plan_file(&cli, &plan_args(), &plan_file);

    // Someone applied in the window between the review and the replay. The
    // handle is dropped before the apply opens the same database.
    {
        let state = StateStore::open(&state_dir.path().join("state.db")).unwrap();
        let id = state
            .record_apply("tiny", "deadbeef", ApplyStatus::Success, None)
            .unwrap();
        assert_eq!(id, 1, "the first recorded apply is #1");
    }

    let printer = test_printer();
    let err = cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
        run_apply(run, &replay_args(&plan_file))
    })
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("plan.json is stale"),
        "the refusal names the file: {err}"
    );
    assert!(err.contains("apply #1 has run"), "{err}");
    assert!(
        err.contains("it recorded #0"),
        "the refusal names both serials: {err}"
    );
    assert!(!target.exists(), "a refused plan runs nothing: {err}");
}

#[test]
fn a_filtered_payload_is_refused_as_a_plan_file() {
    let (config_dir, state_dir, target) = tiny_profile_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let plan_file = state_dir.path().join("filtered.json");
    let mut args = plan_args();
    args.only = vec!["files".to_string()];
    record_plan_file(&cli, &args, &plan_file);

    let printer = test_printer();
    let err = cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
        run_apply(run, &replay_args(&plan_file))
    })
    .unwrap_err()
    .to_string();
    assert!(err.contains("carries no saved plan"), "{err}");
    assert!(
        err.contains("--only"),
        "the refusal names the filters that suppress the recording: {err}"
    );
    assert!(!target.exists(), "a refused plan runs nothing: {err}");
}

/// What a refused replay puts on the wire, rendered through the CLI's own
/// error sink.
///
/// Each refusal names the question the file failed, so a script can tell
/// "re-plan" (`stale`) from "you named the wrong file" (`not_found`) from
/// "that run was filtered" (`no_saved_plan`). Written as bare `anyhow!`s,
/// all three reported the `internal` kind the sink falls back to for an
/// untyped failure.
#[test]
fn every_saved_plan_refusal_names_its_own_kind_on_the_wire() {
    let (config_dir, state_dir, _target) = tiny_profile_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let printer = test_printer();

    let absent = state_dir.path().join("nope.json");
    let missing = payload_of(
        &cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
            run_apply(run, &replay_args(&absent))
        })
        .unwrap_err(),
    );
    assert_eq!(missing["error"], "not_found", "{missing}");
    assert!(
        missing["file"]
            .as_str()
            .is_some_and(|f| f.ends_with("nope.json")),
        "the payload names the file the caller passed: {missing}"
    );
    assert!(
        missing["reason"]
            .as_str()
            .is_some_and(|r| r.contains("os error")),
        "both io refusals carry what the OS said: {missing}"
    );

    let filtered_file = state_dir.path().join("filtered.json");
    let mut filtered_args = plan_args();
    filtered_args.only = vec!["files".to_string()];
    record_plan_file(&cli, &filtered_args, &filtered_file);
    let filtered = payload_of(
        &cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
            run_apply(run, &replay_args(&filtered_file))
        })
        .unwrap_err(),
    );
    assert_eq!(filtered["error"], "no_saved_plan", "{filtered}");

    let plan_file = state_dir.path().join("plan.json");
    record_plan_file(&cli, &plan_args(), &plan_file);
    {
        let state = StateStore::open(&state_dir.path().join("state.db")).unwrap();
        state
            .record_apply("tiny", "deadbeef", ApplyStatus::Success, None)
            .unwrap();
    }
    let stale = payload_of(
        &cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
            run_apply(run, &replay_args(&plan_file))
        })
        .unwrap_err(),
    );
    assert_eq!(stale["error"], "stale", "{stale}");
    assert_eq!(stale["serial"], 1, "{stale}");
    assert_eq!(
        stale["recordedSerial"], 0,
        "both serials reach the payload: {stale}"
    );
}

#[test]
fn a_plan_file_whose_phases_were_reordered_is_refused() {
    let (config_dir, state_dir, target) = tiny_profile_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let plan_file = state_dir.path().join("plan.json");
    record_plan_file(&cli, &plan_args(), &plan_file);

    // A hand-edited file, which is what `--plan` has to survive: the phases
    // are duplicated, so the recorded file deploy would run twice.
    let mut payload: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&plan_file).unwrap()).unwrap();
    let phases = payload["savedPlan"]["plan"]["phases"]
        .as_array()
        .expect("the recorded plan carries phases")
        .clone();
    assert_eq!(phases.len(), 1, "the fixture plans one phase: {phases:?}");
    payload["savedPlan"]["plan"]["phases"] =
        serde_json::json!([phases[0].clone(), phases[0].clone()]);
    std::fs::write(&plan_file, serde_json::to_string(&payload).unwrap()).unwrap();

    let printer = test_printer();
    let refusal = cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
        run_apply(run, &replay_args(&plan_file))
    })
    .unwrap_err();
    let payload = payload_of(&refusal);
    assert_eq!(payload["error"], "not_a_cfgd_plan", "{payload}");
    assert_eq!(payload["phases"], "Files, Files", "{payload}");
    let err = refusal.to_string();
    assert!(
        err.contains("is not a plan cfgd wrote"),
        "a duplicated phase is a shape refusal: {err}"
    );
    assert!(err.contains("Files"), "the refusal names the phases: {err}");
    assert!(!target.exists(), "a refused plan runs nothing: {err}");
}

#[test]
fn a_filter_is_refused_with_a_plan_file() {
    // clap owns the refusal, and `--context`'s DEFAULT must not trip it.
    assert!(Cli::try_parse_hermetic(["cfgd", "apply", "--plan", "p.json"]).is_ok());
    for filter in [
        ["--only", "files"],
        ["--skip", "files"],
        ["--module", "nvim"],
        ["--phase", "files"],
        ["--from", "acme/config"],
        ["--context", "reconcile"],
    ] {
        let bad =
            Cli::try_parse_hermetic(["cfgd", "apply", "--plan", "p.json", filter[0], filter[1]]);
        assert!(bad.is_err(), "`{}` must be refused with --plan", filter[0]);
    }
    for flag in ["--skip-scripts", "--with-profile"] {
        let bad = Cli::try_parse_hermetic(["cfgd", "apply", "--plan", "p.json", flag]);
        assert!(bad.is_err(), "`{flag}` must be refused with --plan");
    }
    // The execution knobs stay legal: they say HOW this run behaves. What it
    // does is the file's to say.
    assert!(Cli::try_parse_hermetic(["cfgd", "apply", "--plan", "p.json", "--dry-run"]).is_ok());
    assert!(Cli::try_parse_hermetic(["cfgd", "apply", "--plan", "p.json", "--yes"]).is_ok());
    assert!(
        Cli::try_parse_hermetic(["cfgd", "apply", "--plan", "p.json", "--on-conflict", "skip"])
            .is_ok()
    );
}

#[test]
fn a_plan_recorded_under_another_config_is_refused() {
    // A plan file names no config of its own, so a global `--config` beside
    // `--plan` would run one config's recorded actions while the header, the
    // resolved modules and the `applies` row all came from another.
    let (config_dir, state_dir, target) = tiny_profile_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let plan_file = state_dir.path().join("plan.json");
    record_plan_file(&cli, &plan_args(), &plan_file);

    // Both staleness facts are made true first, so the assertion below reads
    // the ORDER as well as the refusal: the config the derivation read is
    // moved, and an apply is recorded against the serial the plan carries.
    // With the identity question asked after either of them, a different
    // sentence prints.
    let profile = config_dir.path().join("profiles").join("tiny.yaml");
    let body = std::fs::read_to_string(&profile).unwrap();
    std::fs::write(&profile, format!("{body}# the operator edited this\n")).unwrap();
    {
        let state = StateStore::open(&state_dir.path().join("state.db")).unwrap();
        let id = state
            .record_apply("tiny", "deadbeef", ApplyStatus::Success, None)
            .unwrap();
        assert_eq!(id, 1, "the first recorded apply is #1");
    }

    let (other_dir, _other_state, other_target) = tiny_profile_setup();
    let foreign = cli_for(other_dir.path(), state_dir.path());

    let printer = test_printer();
    let refusal = cfgd::cli::RunContext::for_test(&foreign, &printer, |run| {
        run_apply(run, &replay_args(&plan_file))
    })
    .unwrap_err();
    let payload = payload_of(&refusal);
    assert_eq!(payload["error"], "foreign_config", "{payload}");
    assert!(
        payload["config"]
            .as_str()
            .is_some_and(|c| c.ends_with("cfgd.yaml")),
        "the payload names the config this run resolved: {payload}"
    );
    let err = refusal.to_string();
    assert!(
        err.contains("is not a plan cfgd wrote for this config"),
        "a foreign config is a shape refusal: {err}"
    );
    assert!(
        !err.contains("is stale"),
        "the shape refusal precedes both staleness facts, which are also true here: {err}"
    );
    assert!(
        err.contains(&other_dir.path().join("cfgd.yaml").display().to_string()),
        "the refusal names the config this run resolved, which both fixtures call \
         `cfgd.yaml`: {err}"
    );
    assert!(!target.exists(), "a refused plan runs nothing: {err}");
    assert!(
        !other_target.exists(),
        "nor against the other config: {err}"
    );
}

#[test]
fn a_relative_spelling_of_the_same_config_replays_the_plan() {
    // The identity question above is asked about the FILE: a `..` walking back
    // through a component names the same config the derivation read, and must
    // not refuse.
    let (config_dir, state_dir, target) = tiny_profile_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let plan_file = state_dir.path().join("plan.json");
    record_plan_file(&cli, &plan_args(), &plan_file);

    // `files/` is created by the fixture, so the walk-back opens.
    let respelled = Cli {
        config: config_dir.path().join("files").join("..").join("cfgd.yaml"),
        ..cli_for(config_dir.path(), state_dir.path())
    };
    let printer = test_printer();
    let outcome = cfgd::cli::RunContext::for_test(&respelled, &printer, |run| {
        run_apply(run, &replay_args(&plan_file))
    })
    .unwrap();

    assert_eq!(outcome.status, ApplyStatus::Success);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "hello world");
}

#[test]
fn a_replay_records_its_applies_row_under_the_profile_the_plan_was_written_for() {
    // The config-identity refusal above is what makes this true: the replay
    // resolves the same config the plan was derived from, so the scope it
    // records cannot be another machine picture's profile.
    let (config_dir, state_dir, _target) = tiny_profile_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let plan_file = state_dir.path().join("plan.json");
    record_plan_file(&cli, &plan_args(), &plan_file);

    let printer = test_printer();
    cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
        run_apply(run, &replay_args(&plan_file))
    })
    .unwrap();

    let state = StateStore::open(&state_dir.path().join("state.db")).unwrap();
    let recorded = state
        .last_apply()
        .unwrap()
        .expect("the replay recorded an apply");
    assert_eq!(recorded.profile, "tiny");
}

#[test]
fn a_replay_runs_under_the_context_the_plan_recorded() {
    // `--context` is clap-refused beside `--plan`, so the file is the only
    // thing that can answer it, and the answer decides which hooks run at
    // execute time.
    let (config_dir, state_dir, _target) = tiny_profile_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let plan_file = state_dir.path().join("plan.json");
    let mut args = plan_args();
    args.context = "reconcile".to_string();
    record_plan_file(&cli, &args, &plan_file);

    let (printer, cap) = Printer::for_test_doc_with_format(OutputFormat::Json);
    let mut replay = replay_args(&plan_file);
    replay.dry_run = true;
    cfgd::cli::RunContext::for_test(&cli, &printer, |run| run_apply(run, &replay)).unwrap();
    drop(printer);

    let payload = cap.json().expect("the replay emits a payload");
    assert_eq!(
        payload["context"],
        serde_json::json!("reconcile"),
        "the saved context wins over the flag's default: {payload}"
    );
}

#[test]
fn a_missing_plan_file_is_refused() {
    let (config_dir, state_dir, target) = tiny_profile_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let absent = state_dir.path().join("nope.json");

    let printer = test_printer();
    let err = cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
        run_apply(run, &replay_args(&absent))
    })
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("cannot read plan file") && err.contains("nope.json"),
        "the likeliest operator error names the path: {err}"
    );
    assert!(!target.exists(), "a refused plan runs nothing: {err}");
}

/// The io failure a reader scripts differently from a missing file: `--plan`
/// named something cfgd cannot read as a document. `read_failed` is one kind
/// for every io refusal but a missing file, so without the detail on the wire
/// a permission refusal and a directory are the same answer.
#[test]
fn a_plan_file_cfgd_cannot_read_carries_the_io_failure_on_the_wire() {
    let (config_dir, state_dir, target) = tiny_profile_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let unreadable = state_dir.path().join("plan-dir.json");
    std::fs::create_dir(&unreadable).unwrap();

    let printer = test_printer();
    let refusal = cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
        run_apply(run, &replay_args(&unreadable))
    })
    .unwrap_err();
    let payload = payload_of(&refusal);
    assert_eq!(payload["error"], "read_failed", "{payload}");
    assert!(
        payload["reason"]
            .as_str()
            .is_some_and(|r| r.contains("os error")),
        "the payload carries what the OS refused the read with: {payload}"
    );
    let err = refusal.to_string();
    assert!(
        err.contains("cannot read plan file") && err.contains("plan-dir.json"),
        "the sentence names the path the caller passed: {err}"
    );
    assert!(!target.exists(), "a refused plan runs nothing: {err}");
}

#[test]
fn an_unparsable_plan_file_is_refused() {
    let (config_dir, state_dir, target) = tiny_profile_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let garbage = state_dir.path().join("garbage.json");
    std::fs::write(&garbage, "{\n").unwrap();

    let printer = test_printer();
    let refusal = cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
        run_apply(run, &replay_args(&garbage))
    })
    .unwrap_err();
    let payload = payload_of(&refusal);
    assert_eq!(payload["error"], "parse_failed", "{payload}");
    assert!(
        payload["reason"]
            .as_str()
            .is_some_and(|r| r.contains("EOF")),
        "the payload carries what serde refused the document for: {payload}"
    );
    let err = refusal.to_string();
    assert!(
        err.contains("is not the payload of `cfgd plan -o json`"),
        "{err}"
    );
    assert!(!target.exists(), "a refused plan runs nothing: {err}");
}

#[test]
fn a_json_document_that_is_no_plan_output_is_refused_as_one() {
    // Valid JSON cfgd never wrote. It earns its own sentence: the
    // filtered-run explanation names causes that cannot apply to it.
    let (config_dir, state_dir, target) = tiny_profile_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());

    // The question reads BOTH keys, so a document carrying exactly one of them
    // is what holds the refusal's wording honest: "neither" is false of it.
    for (name, body) in [
        ("stranger.json", r#"{"context":"apply"}"#),
        ("one-key.json", r#"{"phases":[],"context":"apply"}"#),
    ] {
        let stranger = state_dir.path().join(name);
        std::fs::write(&stranger, body).unwrap();

        let printer = test_printer();
        let refusal = cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
            run_apply(run, &replay_args(&stranger))
        })
        .unwrap_err();
        let payload = payload_of(&refusal);
        assert_eq!(payload["error"], "parse_failed", "{payload}");
        // A malformed document refuses under the same kind with serde's own
        // sentence, so the reason is the only thing separating the two on the
        // wire.
        assert_eq!(
            payload["reason"], "it does not carry both a `phases` and a `totalActions` key",
            "{payload}"
        );
        let err = refusal.to_string();
        assert!(
            err.contains("is not the payload of `cfgd plan -o json`"),
            "{err}"
        );
        assert!(
            err.contains(
                "it does not carry both a `phases` and a `totalActions` key, which every plan \
                 output has"
            ),
            "the refusal states the pair it needs, of a document holding one of them too: {err}"
        );
        assert!(
            !err.contains("carries no saved plan"),
            "only a plan cfgd wrote earns the filtered-run explanation: {err}"
        );
        assert!(!target.exists(), "a refused plan runs nothing: {err}");
    }
}

/// Every argument `cfgd apply` takes is either refused beside `--plan` or one
/// of the named execution knobs. `conflicts_with_all` and the enumeration in
/// `a_filter_is_refused_with_a_plan_file` are both hand lists, so a selector
/// ADDED to `ApplyArgs` would join neither and pass forever; this walks clap's
/// own argument list instead.
#[test]
fn every_apply_arg_is_refused_with_a_plan_file_or_is_an_execution_knob() {
    use clap::CommandFactory;

    // These say HOW the run behaves. WHAT it does is the file's to say. `plan`
    // itself is not an argument of the run. The list holds only ids clap really
    // declares here: `--yes` is global (`from_global`) and `--help`/`--version`
    // belong to the root command, so none of the three reaches this walk, and
    // naming them would exempt a future argument that took one of those ids.
    const EXECUTION_KNOBS: [&str; 4] = ["plan", "dry_run", "shell", "on_conflict"];

    let command = ApplyArgs::command();
    let args: Vec<_> = command.get_arguments().collect();
    assert!(
        args.len() >= 12,
        "the walk read clap's real argument list: {}",
        args.len()
    );
    let mut refused = 0;
    let mut knobs_seen = Vec::new();
    for arg in args {
        let id = arg.get_id().as_str();
        if EXECUTION_KNOBS.contains(&id) {
            knobs_seen.push(id.to_string());
            continue;
        }
        let long = arg
            .get_long()
            .unwrap_or_else(|| panic!("`{id}` takes no long flag, so it cannot be refused"));
        let flag = format!("--{long}");
        let mut argv = vec!["cfgd", "apply", "--plan", "p.json", flag.as_str()];
        if matches!(
            arg.get_action(),
            clap::ArgAction::Set | clap::ArgAction::Append
        ) {
            argv.push("files");
        }
        let err = Cli::try_parse_hermetic(&argv)
            .err()
            .unwrap_or_else(|| panic!("`{flag}` must be refused with --plan"));
        assert_eq!(
            err.kind(),
            clap::error::ErrorKind::ArgumentConflict,
            "`{flag}` is refused as a conflict: {err}"
        );
        refused += 1;
    }
    assert!(
        refused >= 8,
        "every selector the command declares was walked: {refused}"
    );
    for knob in EXECUTION_KNOBS {
        assert!(
            knobs_seen.iter().any(|seen| seen == knob),
            "`{knob}` names no argument this walk saw, so it exempts nothing and \
             hides the next argument that takes its id: {knobs_seen:?}"
        );
    }
}

/// The identity of the store at `state_dir`, read the way the replay reads it.
fn store_id_of(state_dir: &Path) -> String {
    StateStore::open(&state_dir.join("state.db"))
        .unwrap()
        .store_id()
        .unwrap()
}

#[test]
fn a_plan_saved_under_another_state_dir_is_refused() {
    // Both serials are 0 and the config is the same one, so nothing but the
    // store the replay opened tells the two runs apart.
    let (config_dir, state_dir, target) = tiny_profile_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let plan_file = state_dir.path().join("plan.json");
    record_plan_file(&cli, &plan_args(), &plan_file);

    let other_state = tempfile::tempdir().unwrap();
    let elsewhere = cli_for(config_dir.path(), other_state.path());
    let printer = test_printer();
    let refusal = cfgd::cli::RunContext::for_test(&elsewhere, &printer, |run| {
        run_apply(run, &replay_args(&plan_file))
    })
    .unwrap_err();

    let recorded = store_id_of(state_dir.path());
    // The refused run creates no store, so it answers with the identity a
    // machine with no `state.db` has.
    let opened = cfgd_core::state::MEMORY_STORE_ID;
    assert!(
        !other_state.path().join("state.db").exists(),
        "a refused plan creates no store"
    );
    assert_ne!(recorded, opened, "two stores, two identities");
    let payload = payload_of(&refusal);
    assert_eq!(payload["error"], "stale", "{payload}");
    assert_eq!(payload["storeId"], opened, "{payload}");
    assert_eq!(payload["recordedStoreId"], recorded.as_str(), "{payload}");
    let err = refusal.to_string();
    assert!(
        err.contains(&format!(
            "plan.json is stale: it was derived against state store {recorded}, and this machine \
             has no state store yet, so run `cfgd plan -o json` here"
        )),
        "the refusal names the file, its store and that this machine has none: {err}"
    );
    assert!(!target.exists(), "a refused plan runs nothing: {err}");
}

#[test]
fn a_store_mismatch_is_refused_by_store_even_when_the_serial_also_differs() {
    // Store B has run an apply of its own, so BOTH facts the refusal could
    // name disagree; the store check runs first and must be the one that
    // speaks, or a plan from another store could be refused for "an apply
    // has run" naming an apply that store never recorded.
    let (config_dir, state_dir, target) = tiny_profile_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let plan_file = state_dir.path().join("plan.json");
    record_plan_file(&cli, &plan_args(), &plan_file);

    let other_state = tempfile::tempdir().unwrap();
    let elsewhere = cli_for(config_dir.path(), other_state.path());
    {
        let state = StateStore::open(&other_state.path().join("state.db")).unwrap();
        state
            .record_apply("tiny", "deadbeef", ApplyStatus::Success, None)
            .unwrap();
    }

    let printer = test_printer();
    let refusal = cfgd::cli::RunContext::for_test(&elsewhere, &printer, |run| {
        run_apply(run, &replay_args(&plan_file))
    })
    .unwrap_err();

    let recorded = store_id_of(state_dir.path());
    let opened = store_id_of(other_state.path());
    let payload = payload_of(&refusal);
    assert_eq!(payload["error"], "stale", "{payload}");
    assert_eq!(payload["storeId"], opened.as_str(), "{payload}");
    assert_eq!(payload["recordedStoreId"], recorded.as_str(), "{payload}");
    let err = refusal.to_string();
    assert!(
        err.contains(&format!(
            "it was derived against state store {recorded}, and this run opened store {opened}"
        )),
        "the store wording speaks: {err}"
    );
    assert!(
        !err.contains("has run since it was written"),
        "the serial check never gets a turn: {err}"
    );
    assert!(!target.exists(), "a refused plan runs nothing: {err}");
}

#[test]
fn a_plan_file_naming_no_store_is_refused_as_written_before_the_key() {
    let (config_dir, state_dir, target) = tiny_profile_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let plan_file = state_dir.path().join("plan.json");
    record_plan_file(&cli, &plan_args(), &plan_file);

    let mut payload: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&plan_file).unwrap()).unwrap();
    assert!(
        payload["savedPlan"]
            .as_object_mut()
            .expect("the recorded contract is an object")
            .remove("storeId")
            .is_some(),
        "the producer records the store: {payload}"
    );
    std::fs::write(&plan_file, serde_json::to_string(&payload).unwrap()).unwrap();

    let printer = test_printer();
    let refusal = cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
        run_apply(run, &replay_args(&plan_file))
    })
    .unwrap_err();
    let opened = store_id_of(state_dir.path());
    let wire = payload_of(&refusal);
    assert_eq!(wire["error"], "stale", "{wire}");
    assert_eq!(wire["storeId"], opened.as_str(), "{wire}");
    assert!(
        wire["recordedStoreId"].is_null() && wire.get("recordedStoreId").is_some(),
        "the missing identity is an explicit null: {wire}"
    );
    let err = refusal.to_string();
    assert!(
        err.contains(&format!(
            "plan.json is stale: it was written before cfgd recorded the state store a plan \
             was derived against, and this run opened store {opened}, so run \
             `cfgd plan -o json` again"
        )),
        "the refusal names the file, the missing identity and this store's: {err}"
    );
    assert!(!target.exists(), "a refused plan runs nothing: {err}");

    // On a machine with no store the same file is answered with its absence.
    let other_state = tempfile::tempdir().unwrap();
    let elsewhere = cli_for(config_dir.path(), other_state.path());
    let refusal = cfgd::cli::RunContext::for_test(&elsewhere, &printer, |run| {
        run_apply(run, &replay_args(&plan_file))
    })
    .unwrap_err();
    let wire = payload_of(&refusal);
    assert_eq!(wire["storeId"], cfgd_core::state::MEMORY_STORE_ID, "{wire}");
    let err = refusal.to_string();
    assert!(
        err.contains(
            "was derived against, and this machine has no state store yet, so run \
             `cfgd plan -o json` here"
        ),
        "{err}"
    );
    assert!(!other_state.path().join("state.db").exists());
}

#[test]
fn a_plan_replays_against_its_store_copied_to_another_directory() {
    // The identity lives in the database, so the same store under another
    // `--state-dir` is still the store the plan names.
    let (config_dir, state_dir, target) = tiny_profile_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let plan_file = state_dir.path().join("plan.json");
    record_plan_file(&cli, &plan_args(), &plan_file);

    let moved = tempfile::tempdir().unwrap();
    let mut copied = 0;
    for name in ["state.db", "state.db-wal", "state.db-shm"] {
        let from = state_dir.path().join(name);
        if from.exists() {
            std::fs::copy(&from, moved.path().join(name)).unwrap();
            copied += 1;
        }
    }
    assert!(copied >= 1, "the plan run left a database to copy");
    assert_eq!(store_id_of(moved.path()), store_id_of(state_dir.path()));

    let printer = test_printer();
    let outcome = cfgd::cli::RunContext::for_test(
        &cli_for(config_dir.path(), moved.path()),
        &printer,
        |run| run_apply(run, &replay_args(&plan_file)),
    )
    .unwrap();
    assert_eq!(outcome.status, ApplyStatus::Success);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "hello world");
}

/// Run the real `cfgd` against the fixture's config and state directories.
fn cfgd_at(config_dir: &Path, state_dir: &Path, args: &[&str]) -> std::process::Output {
    cfgd_bin()
        .unwrap()
        .arg("--config")
        .arg(config_dir.join("cfgd.yaml"))
        .arg("--state-dir")
        .arg(state_dir)
        // A module git source in these fixtures is a local `file://` repository,
        // and its checkout lands in a cache the test can find and edit.
        .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
        .env(cfgd_core::CFGD_CACHE_DIR_ENV, state_dir.join("cache"))
        .args(args)
        .output()
        .unwrap()
}

/// A preview on a machine with no `state.db` creates none, the plan it saves
/// replays there, and that plan is refused once an apply has been recorded.
#[test]
fn a_preview_creates_no_state_store_and_its_plan_replays() {
    for producer in [
        &["-o", "json", "plan"][..],
        &["-o", "json", "apply", "--dry-run"],
        &["plan"],
        &["apply", "--dry-run"],
    ] {
        let (config_dir, state_dir, target) = tiny_profile_setup();
        let out = cfgd_at(config_dir.path(), state_dir.path(), producer);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{producer:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let left: Vec<_> = std::fs::read_dir(state_dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert!(left.is_empty(), "{producer:?} left {left:?}");
        if producer[0] != "-o" {
            continue;
        }

        let plan_file = config_dir.path().join("plan.json");
        std::fs::write(&plan_file, &out.stdout).unwrap();
        let replay = ["--yes", "apply", "--plan", plan_file.to_str().unwrap()];
        let first = cfgd_at(config_dir.path(), state_dir.path(), &replay);
        assert_eq!(
            first.status.code(),
            Some(0),
            "{producer:?}: {}",
            String::from_utf8_lossy(&first.stderr)
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "hello world");

        let second = cfgd_at(config_dir.path(), state_dir.path(), &replay);
        let stderr = String::from_utf8_lossy(&second.stderr);
        assert_eq!(second.status.code(), Some(1), "{producer:?}: {stderr}");
        assert!(
            stderr.contains("has run since it was written"),
            "{producer:?}: {stderr}"
        );
    }
}

/// The tiny profile's config, which declares none of the fields this build
/// defaults, under `policy`, replayed with `--yes` from a plan recorded before
/// any alignment: the replay runs, and the document keeps the bytes the plan
/// was derived from.
fn assert_replay_leaves_a_behind_config_alone(policy: &str) {
    let (config_dir, state_dir, target) = tiny_profile_setup();
    let config = config_dir.path().join("cfgd.yaml");
    std::fs::write(
        &config,
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: tiny\n  migrationPolicy: {policy}\n"
        ),
    )
    .unwrap();
    let before = std::fs::read(&config).unwrap();
    let plan_file = binary_plan_file(config_dir.path(), state_dir.path(), &["-o", "json", "plan"]);
    assert_eq!(
        std::fs::read(&config).unwrap(),
        before,
        "{policy}: `cfgd plan` leaves the config alone"
    );

    let out = cfgd_at(
        config_dir.path(),
        state_dir.path(),
        &["--yes", "apply", "--plan", plan_file.to_str().unwrap()],
    );
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{policy}: the replay runs its own plan: stdout {stdout} stderr {stderr}"
    );
    assert!(
        !stdout.contains("stale") && !stderr.contains("stale"),
        "{policy}: the replay is not refused as stale: stdout {stdout} stderr {stderr}"
    );
    assert!(
        !stdout.contains("Added") && !stderr.contains("Added"),
        "{policy}: the replay adds no field: stdout {stdout} stderr {stderr}"
    );
    assert_eq!(
        std::fs::read(&config).unwrap(),
        before,
        "{policy}: the replay leaves the config document byte-identical"
    );
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "hello world",
        "{policy}: the recorded file action ran"
    );
}

#[test]
fn apply_plan_after_upgrade_does_not_migrate_and_does_not_refuse_its_own_plan() {
    assert_replay_leaves_a_behind_config_alone("Update");
}

#[test]
fn apply_plan_under_prompt_with_yes_does_not_migrate_and_does_not_refuse_its_own_plan() {
    assert_replay_leaves_a_behind_config_alone("Prompt");
}

/// Record `producer`'s `-o json` stdout as a plan file in the state directory,
/// exactly as a shell redirect would.
fn binary_plan_file(config_dir: &Path, state_dir: &Path, producer: &[&str]) -> std::path::PathBuf {
    let out = cfgd_at(config_dir, state_dir, producer);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{producer:?} succeeds: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let plan_file = state_dir.join("plan.json");
    std::fs::write(&plan_file, &out.stdout).unwrap();
    plan_file
}

/// Replay `plan_file` and hold the run to the stale refusal naming `changed`.
fn assert_replay_refused_as_stale(
    config_dir: &Path,
    state_dir: &Path,
    plan_file: &Path,
    changed: &Path,
) {
    let plan = plan_file.to_str().unwrap();
    let out = cfgd_at(
        config_dir,
        state_dir,
        &["--yes", "-o", "json", "apply", "--plan", plan],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(1),
        "the replay is refused: stdout {stdout} stderr {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let payload: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(payload["error"], "stale", "{payload}");
    assert_eq!(
        payload["changed"],
        cfgd_core::to_posix_string(changed),
        "the refusal names the source that moved: {payload}"
    );
}

/// The tiny profile with its one managed file under `strategy`, the default
/// when `None`.
fn tiny_profile_with_strategy(config_dir: &Path, target: &Path, strategy: Option<&str>) {
    let strategy = strategy.map_or_else(String::new, |s| format!("        strategy: {s}\n"));
    let profile = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: tiny\nspec:\n  files:\n    managed:\n      - source: files/hello.txt\n        target: {}\n{strategy}",
        cfgd_core::to_posix_string(target)
    );
    std::fs::write(config_dir.join("profiles").join("tiny.yaml"), profile).unwrap();
}

/// Plan the tiny profile under `strategy`, edit its source, and hold the
/// replay to the stale refusal with the target left unwritten.
fn assert_source_edit_refuses_the_replay(strategy: Option<&str>) {
    let (config_dir, state_dir, target) = tiny_profile_setup();
    tiny_profile_with_strategy(config_dir.path(), &target, strategy);
    let plan_file = binary_plan_file(config_dir.path(), state_dir.path(), &["-o", "json", "plan"]);

    let source = config_dir.path().join("files").join("hello.txt");
    std::fs::write(&source, "hello, changed world").unwrap();

    assert_replay_refused_as_stale(config_dir.path(), state_dir.path(), &plan_file, &source);
    assert!(
        target.symlink_metadata().is_err(),
        "{strategy:?}: a refused replay writes nothing: {}",
        target.display()
    );
}

#[test]
fn a_saved_plan_is_refused_once_a_managed_source_changes() {
    // The default strategy links, so its action carries no hash of the source.
    assert_source_edit_refuses_the_replay(None);
}

#[test]
fn a_saved_plan_is_refused_once_a_copied_managed_source_changes() {
    assert_source_edit_refuses_the_replay(Some("Copy"));
}

#[test]
fn a_saved_plan_is_refused_once_a_file_inside_a_directory_source_changes() {
    let (config_dir, state_dir, _) = tiny_profile_setup();
    let nested = config_dir
        .path()
        .join("files")
        .join("conf")
        .join("sub")
        .join("app.toml");
    std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
    std::fs::write(&nested, "a = 1").unwrap();
    let target = config_dir.path().join("out").join("conf");
    let profile = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: tiny\nspec:\n  files:\n    managed:\n      - source: files/conf\n        target: {}\n",
        cfgd_core::to_posix_string(&target)
    );
    std::fs::write(
        config_dir.path().join("profiles").join("tiny.yaml"),
        profile,
    )
    .unwrap();
    let plan_file = binary_plan_file(config_dir.path(), state_dir.path(), &["-o", "json", "plan"]);

    std::fs::write(&nested, "a = 22").unwrap();

    assert_replay_refused_as_stale(config_dir.path(), state_dir.path(), &plan_file, &nested);
    assert!(
        target.symlink_metadata().is_err(),
        "a refused replay writes nothing"
    );
}

#[test]
fn a_saved_plan_is_refused_once_a_module_file_source_changes() {
    let (config_dir, state_dir, _) = tiny_profile_setup();
    let module_dir = config_dir.path().join("modules").join("tools");
    let source = module_dir.join("files").join("init.lua");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, "-- v1").unwrap();
    let target = config_dir.path().join("out").join("init.lua");
    let module = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tools\nspec:\n  files:\n    - source: files/init.lua\n      target: {}\n",
        cfgd_core::to_posix_string(&target)
    );
    std::fs::write(module_dir.join("module.yaml"), module).unwrap();
    let profile = "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: tiny\nspec:\n  modules:\n    - tools\n";
    std::fs::write(
        config_dir.path().join("profiles").join("tiny.yaml"),
        profile,
    )
    .unwrap();
    let plan_file = binary_plan_file(config_dir.path(), state_dir.path(), &["-o", "json", "plan"]);

    std::fs::write(&source, "-- v22").unwrap();

    assert_replay_refused_as_stale(config_dir.path(), state_dir.path(), &plan_file, &source);
    assert!(
        target.symlink_metadata().is_err(),
        "a refused replay writes nothing"
    );
}

#[test]
fn a_dry_run_plan_is_refused_once_a_managed_source_changes() {
    let (config_dir, state_dir, target) = tiny_profile_setup();
    let plan_file = binary_plan_file(
        config_dir.path(),
        state_dir.path(),
        &["-o", "json", "apply", "--dry-run"],
    );

    let source = config_dir.path().join("files").join("hello.txt");
    std::fs::write(&source, "hello, changed world").unwrap();

    assert_replay_refused_as_stale(config_dir.path(), state_dir.path(), &plan_file, &source);
    assert!(!target.exists(), "a refused replay writes nothing");
}

/// A local repository whose first commit holds `README.md`, followed by one
/// commit per `(tag, page)` that writes `page` to `docs/index.md` and tags it.
/// Returns the repository's temp dir and its `file://` URL.
fn tagged_docs_repo(pages: &[(&str, &str)]) -> (tempfile::TempDir, String) {
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = git2::Repository::init(repo_dir.path()).unwrap();
    let sig = git2::Signature::now("t", "t@example.com").unwrap();
    std::fs::create_dir_all(repo_dir.path().join("docs")).unwrap();
    std::fs::write(repo_dir.path().join("README.md"), "hi").unwrap();
    let mut parent: Option<git2::Oid> = None;
    for (i, (tag, page)) in std::iter::once(("", ""))
        .chain(pages.iter().copied())
        .enumerate()
    {
        let mut index = repo.index().unwrap();
        if i == 0 {
            index.add_path(Path::new("README.md")).unwrap();
        } else {
            std::fs::write(repo_dir.path().join("docs").join("index.md"), page).unwrap();
            index.add_path(Path::new("docs/index.md")).unwrap();
        }
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let parents: Vec<git2::Commit> = parent
            .iter()
            .map(|id| repo.find_commit(*id).unwrap())
            .collect();
        let parent_refs: Vec<&git2::Commit> = parents.iter().collect();
        let id = repo
            .commit(Some("HEAD"), &sig, &sig, "commit", &tree, &parent_refs)
            .unwrap();
        if !tag.is_empty() {
            repo.tag_lightweight(tag, repo.find_commit(id).unwrap().as_object(), false)
                .unwrap();
        }
        parent = Some(id);
    }
    let url = cfgd_core::to_file_url(repo_dir.path());
    (repo_dir, url)
}

/// Writes a `tools` module whose `files:` entries are `(source, target)`, and
/// a `tiny` profile that enables it.
fn write_tools_module(config_dir: &Path, entries: &[(String, &Path)]) {
    let module_dir = config_dir.join("modules").join("tools");
    std::fs::create_dir_all(&module_dir).unwrap();
    let mut module = String::from(
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tools\nspec:\n  files:\n",
    );
    for (source, target) in entries {
        module.push_str(&format!(
            "    - source: {source}\n      target: {}\n",
            cfgd_core::to_posix_string(target)
        ));
    }
    std::fs::write(module_dir.join("module.yaml"), module).unwrap();
    let profile = "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: tiny\nspec:\n  modules:\n    - tools\n";
    std::fs::write(config_dir.join("profiles").join("tiny.yaml"), profile).unwrap();
}

/// A `tools` module whose two `files:` entries come from one local repository
/// pinned by tag: the whole checkout, and its `docs` subdirectory. Returns the
/// repository's temp dir, its URL and both targets.
fn pinned_git_module_setup(
    config_dir: &Path,
) -> (
    tempfile::TempDir,
    String,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    let (repo_dir, url) = tagged_docs_repo(&[("v1.0", "# docs")]);
    let whole = config_dir.join("out").join("dots");
    let docs = config_dir.join("out").join("docs");
    write_tools_module(
        config_dir,
        &[
            (format!("{url}@v1.0"), &whole),
            (format!("{url}//docs@v1.0"), &docs),
        ],
    );
    (repo_dir, url, whole, docs)
}

/// Where the run that `cfgd_at` starts checks out `requested_ref` of `url`.
fn pinned_checkout(state_dir: &Path, url: &str, requested_ref: &str) -> std::path::PathBuf {
    let cache_base =
        cfgd_core::module_cache_root(Some(&state_dir.join("cache")), cfgd_core::Scope::User)
            .unwrap();
    cfgd_core::modules::git_checkout_dir(&cache_base, url, Some(requested_ref)).unwrap()
}

#[test]
fn a_saved_plan_over_two_file_entries_from_one_pinned_repository_replays() {
    let (config_dir, state_dir, _) = tiny_profile_setup();
    let (_repo, _, whole, docs) = pinned_git_module_setup(config_dir.path());
    let plan_file = binary_plan_file(config_dir.path(), state_dir.path(), &["-o", "json", "plan"]);

    assert_replay_succeeds(config_dir.path(), state_dir.path(), &plan_file);
    assert!(
        whole.join("README.md").exists(),
        "the checkout entry deployed"
    );
    assert!(
        docs.join("index.md").exists(),
        "the subdirectory entry deployed"
    );
}

#[test]
fn a_saved_plan_over_two_pinned_refs_of_one_repository_replays_each_refs_bytes() {
    let (config_dir, state_dir, _) = tiny_profile_setup();
    let (_repo, url) = tagged_docs_repo(&[("v1.0", "# docs"), ("v2.0", "# docs, version two")]);
    let v1 = config_dir.path().join("out").join("v1");
    let v2 = config_dir.path().join("out").join("v2");
    write_tools_module(
        config_dir.path(),
        &[
            (format!("{url}//docs@v1.0"), &v1),
            (format!("{url}//docs@v2.0"), &v2),
        ],
    );
    let plan_file = binary_plan_file(config_dir.path(), state_dir.path(), &["-o", "json", "plan"]);

    assert_replay_succeeds(config_dir.path(), state_dir.path(), &plan_file);
    let page = |dir: &Path| {
        let text = std::fs::read_to_string(dir.join("index.md")).unwrap();
        cfgd_core::normalize_line_endings(&text).into_owned()
    };
    assert_eq!(page(&v1), "# docs", "the v1.0 target holds v1.0's page");
    assert_eq!(page(&v2), "# docs, version two");
}

/// Replays `plan_file` through the real binary and fails unless it exits 0.
fn assert_replay_succeeds(config_dir: &Path, state_dir: &Path, plan_file: &Path) {
    let out = cfgd_at(
        config_dir,
        state_dir,
        &[
            "--yes",
            "-o",
            "json",
            "apply",
            "--plan",
            plan_file.to_str().unwrap(),
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "the replay runs: stdout {} stderr {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_saved_plan_is_refused_once_a_git_sourced_module_file_changes_in_the_cache() {
    let (config_dir, state_dir, _) = tiny_profile_setup();
    let (_repo, url, whole, docs) = pinned_git_module_setup(config_dir.path());
    let plan_file = binary_plan_file(config_dir.path(), state_dir.path(), &["-o", "json", "plan"]);

    let cached = pinned_checkout(state_dir.path(), &url, "v1.0")
        .join("docs")
        .join("index.md");
    std::fs::write(&cached, "# docs, edited in the cache").unwrap();

    assert_replay_refused_as_stale(config_dir.path(), state_dir.path(), &plan_file, &cached);
    assert!(
        whole.symlink_metadata().is_err() && docs.symlink_metadata().is_err(),
        "a refused replay writes nothing"
    );
}

#[test]
fn a_plan_replayed_under_another_selected_profile_is_refused() {
    let (config_dir, state_dir, target) = tiny_profile_setup();
    let profiles = config_dir.path().join("profiles");
    let other = std::fs::read_to_string(profiles.join("tiny.yaml"))
        .unwrap()
        .replace("name: tiny", "name: other");
    std::fs::write(profiles.join("other.yaml"), other).unwrap();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let plan_file = state_dir.path().join("plan.json");
    record_plan_file(&cli, &plan_args(), &plan_file);

    let mut elsewhere = cli_for(config_dir.path(), state_dir.path());
    elsewhere.profile = Some("other".to_string());
    let printer = test_printer();
    let refusal = cfgd::cli::RunContext::for_test(&elsewhere, &printer, |run| {
        run_apply(run, &replay_args(&plan_file))
    })
    .unwrap_err();

    let wire = payload_of(&refusal);
    assert_eq!(wire["error"], "stale", "{wire}");
    assert_eq!(wire["profile"], "other", "{wire}");
    assert_eq!(wire["recordedProfile"], "tiny", "{wire}");
    let err = refusal.to_string();
    assert!(
        err.contains(
            "plan.json is stale: it was planned for profile `tiny`, and this run selects \
             profile `other`"
        ),
        "the refusal names the file and both profiles: {err}"
    );
    assert!(!target.exists(), "a refused plan runs nothing: {err}");
}

#[test]
fn a_plan_file_naming_no_profile_is_refused_as_written_before_the_key() {
    let (config_dir, state_dir, target) = tiny_profile_setup();
    let cli = cli_for(config_dir.path(), state_dir.path());
    let plan_file = state_dir.path().join("plan.json");
    record_plan_file(&cli, &plan_args(), &plan_file);

    let mut payload: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&plan_file).unwrap()).unwrap();
    assert_eq!(
        payload["savedPlan"]
            .as_object_mut()
            .expect("the recorded contract is an object")
            .remove("profile"),
        Some(serde_json::json!("tiny")),
        "the producer records the selected profile: {payload}"
    );
    std::fs::write(&plan_file, serde_json::to_string(&payload).unwrap()).unwrap();

    let printer = test_printer();
    let refusal = cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
        run_apply(run, &replay_args(&plan_file))
    })
    .unwrap_err();
    let wire = payload_of(&refusal);
    assert_eq!(wire["error"], "stale", "{wire}");
    assert_eq!(wire["profile"], "tiny", "{wire}");
    assert!(
        wire["recordedProfile"].is_null() && wire.get("recordedProfile").is_some(),
        "the missing profile is an explicit null: {wire}"
    );
    let err = refusal.to_string();
    assert!(
        err.contains(
            "plan.json is stale: it was written before cfgd recorded the profile a plan was \
             derived for (it records none, and this run selects profile `tiny`)"
        ),
        "the refusal names the file and the selection: {err}"
    );
    assert!(!target.exists(), "a refused plan runs nothing: {err}");
}
