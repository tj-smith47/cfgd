use std::path::PathBuf;

use super::*;
use crate::config::FileStrategy;
use crate::config::ScriptEntry;
use crate::output::{Printer, PromptAnswer, Verbosity};
use crate::providers::{FileAction, PackageAction};
use crate::reconciler::{
    Action, ActionResult, Owner, Phase, PhaseName, Plan, ScriptAction, ScriptPhase,
};

fn install(manager: &str, packages: &[&str]) -> Action {
    Action::Package(PackageAction::Install {
        manager: manager.to_string(),
        packages: packages.iter().map(|p| p.to_string()).collect(),
        origin: "local".to_string(),
    })
}

fn create(target: &str) -> Action {
    Action::File(FileAction::Create {
        source: PathBuf::from("/src").join(target),
        target: PathBuf::from(target),
        origin: "local".to_string(),
        strategy: FileStrategy::Copy,
        source_hash: None,
        patch: None,
    })
}

fn module_install(module: &str, manager: &str, package: &str) -> Action {
    Action::Module(crate::reconciler::ModuleAction::local(
        module,
        crate::reconciler::ModuleActionKind::InstallPackages {
            resolved: vec![crate::modules::ResolvedPackage {
                canonical_name: package.to_string(),
                resolved_name: package.to_string(),
                manager: manager.to_string(),
                manager_declared: false,
                version: None,
                script: None,
                creates: None,
                only_if: None,
                unless: None,
                min_version: None,
            }],
        },
    ))
}

fn script_run(body: &str, script_phase: ScriptPhase, origin: &str) -> Action {
    Action::Script(ScriptAction::Run {
        entry: ScriptEntry::Simple(body.to_string()),
        phase: script_phase,
        origin: origin.to_string(),
    })
}

fn phase(name: PhaseName, actions: Vec<Action>) -> Phase {
    Phase::from_actions(name, &Owner::profile("work"), actions)
}

fn plan_of(phases: Vec<Phase>) -> Plan {
    Plan {
        phases,
        warnings: Vec::new(),
    }
}

fn ctx(title: RunTitle) -> RunContext<'static> {
    RunContext {
        title,
        config_path: None,
        profile: Some("work"),
        profile_reason: None,
        sources: &[],
        modules: &[],
        profile_inherits: &[],
        trigger: None,
        subject: None,
        unit_source: None,
    }
}

fn action_result(success: bool) -> ActionResult {
    ActionResult {
        installed_packages: Vec::new(),
        origin: None,
        manager: None,
        after_plan: None,
        phase: "files".to_string(),
        description: "file:create:/tmp/x".to_string(),
        success,
        error: None,
        changed: true,
        skipped: false,
        not_attempted: None,
        installed: None,
        versions: Default::default(),
        drift_rows: Vec::new(),
    }
}

fn apply_result(
    succeeded: usize,
    failed: usize,
    status: ApplyStatus,
    planned: usize,
) -> ApplyResult {
    let mut action_results = Vec::new();
    for _ in 0..succeeded {
        action_results.push(action_result(true));
    }
    for _ in 0..failed {
        action_results.push(action_result(false));
    }
    ApplyResult {
        action_results,
        status,
        apply_id: 1,
        aborted: None,
        planned_total: planned,
        caveats: Vec::new(),
    }
}

/// A `RunExecutor` that returns a canned result and records the plan it saw.
struct StubExecutor {
    result: Option<ApplyResult>,
    calls: usize,
}

impl StubExecutor {
    fn new(result: ApplyResult) -> Self {
        Self {
            result: Some(result),
            calls: 0,
        }
    }
}

impl RunExecutor for StubExecutor {
    fn module_checkouts(&self) -> crate::reconciler::ModuleCheckouts<'_> {
        crate::reconciler::ModuleCheckouts::NotOwned
    }

    fn apply(&mut self, _plan: &Plan, _printer: &Printer) -> Result<ApplyResult> {
        self.calls += 1;
        Ok(self
            .result
            .take()
            .unwrap_or_else(|| apply_result(0, 0, ApplyStatus::Success, 0)))
    }
}

// --- rollup ---

/// The table test the restructure exists to make writable: every `ApplyStatus`
/// arm returns lines rather than one of them panicking, and the short arm's
/// extra line is `Role::Info` (`◉`) rather than `Role::Pending` (`○`).
#[test]
fn rollup_lines_covers_every_apply_status() {
    let cases: Vec<(ApplyStatus, usize, Vec<Role>)> = vec![
        // The tally below carries a failure under every status, this one
        // included. A `Success` holding one is a tally no apply path produces,
        // and the clause list states it: the one decomposition is what every
        // arm reads, so a surface cannot lose an outcome by which status word
        // happens to sit above it.
        (ApplyStatus::Success, 2, vec![Role::Ok, Role::Fail]),
        (
            ApplyStatus::Partial,
            3,
            vec![Role::Warn, Role::Ok, Role::Fail],
        ),
        (ApplyStatus::Failed, 1, vec![Role::Fail]),
        (ApplyStatus::InProgress, 1, vec![Role::Warn]),
        (ApplyStatus::Aborted, 1, vec![Role::Warn]),
    ];
    for (status, count, roles) in cases {
        let tally = RunTally {
            after_plan: Vec::new(),
            succeeded: 2,
            skipped: 0,
            not_attempted: Vec::new(),
            failed: 1,
            planned_total: 3,
            status: status.clone(),
            aborted: None,
        };
        let lines = rollup_lines(&tally, RunTitle::Apply);
        assert_eq!(
            lines.len(),
            count,
            "{status:?} produced the wrong line count: {lines:?}"
        );
        assert_eq!(
            lines.iter().map(|(r, _, _)| *r).collect::<Vec<_>>(),
            roles,
            "{status:?} produced the wrong roles"
        );
    }

    // The short tally: the extra line is the rollup's, and its role decides
    // whether the glyph is `◉` or `○`.
    let short = RunTally {
        after_plan: Vec::new(),
        succeeded: 1,
        skipped: 0,
        not_attempted: Vec::new(),
        failed: 0,
        planned_total: 4,
        status: ApplyStatus::Success,
        aborted: None,
    };
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    render_run_rollup(&short, RunTitle::Apply, &printer, None);
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);
    assert!(
        out.contains("3 actions not attempted"),
        "shortfall line missing: {out:?}"
    );
    let glyph_line = out
        .lines()
        .find(|l| l.contains("not attempted"))
        .unwrap_or_default();
    assert!(
        glyph_line.contains('◉'),
        "shortfall line must carry Role::Info's glyph, got: {glyph_line:?}"
    );
}

/// A run that planned work and reached none of it did not complete. `cfgd
/// backup run` refused by another holder of the unit's lock exits 1, and used
/// to close with `✓ Backup complete — 0 actions succeeded` above the
/// shortfall — the tick and the exit code were the only two things on screen
/// saying what happened, and they disagreed.
#[test]
fn a_run_that_attempted_nothing_says_so_instead_of_completing() {
    let nothing = RunTally {
        after_plan: Vec::new(),
        succeeded: 0,
        skipped: 0,
        not_attempted: Vec::new(),
        failed: 0,
        planned_total: 3,
        status: ApplyStatus::Success,
        aborted: None,
    };

    let lines = rollup_lines(&nothing, RunTitle::Backup);
    assert_eq!(
        lines,
        vec![(
            Role::Skipped,
            "Backup did not run".to_string(),
            Some("3 actions not attempted".to_string())
        )]
    );

    // And the shortfall line is not repeated underneath it.
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    render_run_rollup(&nothing, RunTitle::Backup, &printer, None);
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);
    assert_eq!(
        out.matches("not attempted").count(),
        1,
        "the shortfall is named once, not twice: {out:?}"
    );

    // A run that planned nothing is untouched: it completed, having nothing to
    // do, and must keep saying so.
    assert_eq!(
        rollup_lines(&RunTally::empty(), RunTitle::Apply),
        vec![(
            Role::Ok,
            "Apply complete".to_string(),
            Some("0 actions succeeded".to_string())
        )]
    );
}

/// A completed run names itself, so the header and the rollup cannot disagree
/// about what ran. `Partial` names itself too, in a leading `Role::Warn`
/// verdict, and keeps the two count lines below it.
#[test]
fn a_completed_rollup_names_the_run_it_finished() {
    for (title, expected) in [
        (RunTitle::Apply, "Apply complete"),
        (RunTitle::Reconcile, "Reconcile complete"),
        (RunTitle::Backup, "Backup complete"),
        (RunTitle::Collect, "Collect complete"),
    ] {
        let tally = RunTally {
            after_plan: Vec::new(),
            succeeded: 1,
            skipped: 0,
            not_attempted: Vec::new(),
            failed: 0,
            planned_total: 1,
            status: ApplyStatus::Success,
            aborted: None,
        };
        let lines = rollup_lines(&tally, title);
        assert_eq!(lines.len(), 1, "{title:?} success rollup is one line");
        assert!(
            lines[0].1.starts_with(expected),
            "{title:?} rollup reads {:?}",
            lines[0].1
        );
    }

    let partial = RunTally {
        after_plan: Vec::new(),
        succeeded: 1,
        skipped: 0,
        not_attempted: Vec::new(),
        failed: 1,
        planned_total: 2,
        status: ApplyStatus::Partial,
        aborted: None,
    };
    let lines = rollup_lines(&partial, RunTitle::Apply);
    assert_eq!(
        lines,
        vec![
            (
                Role::Warn,
                "Apply partial".to_string(),
                Some("1 of 2 applied".to_string())
            ),
            (Role::Ok, "1 action succeeded".to_string(), None),
            (Role::Fail, "1 action failed".to_string(), None),
        ],
        "a partial rollup leads with its own verdict and keeps both counts"
    );
    // The verdict names the run that was partial: a partially-applied backup
    // must not report itself as an apply.
    let backup_partial = &rollup_lines(&partial, RunTitle::Backup)[0];
    assert_eq!(backup_partial.1, "Backup partial");
    assert_eq!(backup_partial.2.as_deref(), Some("1 of 2 applied"));
}

/// With every planned action failed, work done after the plan is the only
/// change the run made, so the verdict names it beside the count of zero.
#[test]
fn a_partial_verdict_with_nothing_applied_names_the_work_done_after_the_plan() {
    let verdict = |succeeded, states: &[AfterPlanState]| {
        let mut result = apply_result(succeeded, 2, ApplyStatus::Partial, succeeded + 2);
        for state in states {
            result
                .action_results
                .push(after_plan_result(AfterPlan::EnvSurface, *state));
        }
        rollup_lines(&result.tally(), RunTitle::Apply)[0].2.clone()
    };

    assert_eq!(
        verdict(0, &[AfterPlanState::Performed, AfterPlanState::Failed]).as_deref(),
        Some("0 of 2 applied; 1 env surface converged after the plan")
    );
    assert_eq!(
        verdict(0, &[AfterPlanState::Skipped]).as_deref(),
        Some("0 of 2 applied")
    );
    assert_eq!(
        verdict(1, &[AfterPlanState::Performed]).as_deref(),
        Some("1 of 3 applied")
    );
}

/// A run that failed actions must not OPEN on a tick. The two count lines are
/// deliberately split so `9 succeeded, 1 failed` and `1 succeeded, 9 failed`
/// do not read the same colour — but with the success count first, the first
/// line of the closing block was `✓ N actions succeeded` for both, and a
/// reader who takes the first line as the verdict reads a failed run as a
/// clean one. Every rollup that carries a failure now leads with its verdict.
#[test]
fn a_rollup_carrying_failures_does_not_lead_with_a_tick() {
    for (status, succeeded, failed) in [
        (ApplyStatus::Partial, 9, 1),
        (ApplyStatus::Partial, 1, 9),
        (ApplyStatus::Failed, 0, 3),
    ] {
        let tally = RunTally {
            after_plan: Vec::new(),
            succeeded,
            skipped: 0,
            not_attempted: Vec::new(),
            failed,
            planned_total: succeeded + failed,
            status: status.clone(),
            aborted: None,
        };
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        render_run_rollup(&tally, RunTitle::Apply, &printer, None);
        drop(printer);
        let out = crate::test_helpers::captured_text(&buf);
        let first = out.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        assert!(
            !first.contains('✓'),
            "{status:?} ({succeeded}/{failed}) opened its rollup on a tick: {out:?}"
        );
        assert!(
            first.contains('⚠') || first.contains('✗'),
            "{status:?} ({succeeded}/{failed}) must open on its verdict: {out:?}"
        );
    }
}

/// The abort sentence is the CLI's, verbatim and lowercase, and it is the only
/// abort wording in the tree.
#[test]
fn abort_rollup_keeps_the_lowercase_cli_sentence() {
    let tally = RunTally {
        after_plan: Vec::new(),
        succeeded: 2,
        skipped: 0,
        not_attempted: Vec::new(),
        failed: 0,
        planned_total: 5,
        status: ApplyStatus::Aborted,
        aborted: Some(130),
    };
    let lines = rollup_lines(&tally, RunTitle::Apply);
    assert_eq!(lines[0].1, "apply aborted by signal");
    assert_eq!(
        lines[0].2.as_deref(),
        Some("2 of 5 actions applied; no partial writes")
    );
    let reconcile = rollup_lines(&tally, RunTitle::Reconcile);
    assert_eq!(reconcile[0].1, "reconcile aborted by signal");
    assert_eq!(
        reconcile[0].2.as_deref(),
        Some("2 of 5 actions applied; no partial writes")
    );
}

#[test]
fn an_abort_that_killed_an_action_names_the_failure_too() {
    // The signal reaches the child: `brew install` dies with the run. Without
    // the failure clause that action is in neither the applied count nor the
    // not-attempted line, and the closing line reads as a clean stop. The
    // clause is the counted rollup's own, count and noun alike, so one run
    // cannot be read as two.
    for (failed, detail) in [
        (
            1,
            "2 of 4 actions applied; 1 action failed; no partial writes",
        ),
        (
            2,
            "2 of 4 actions applied; 2 actions failed; no partial writes",
        ),
    ] {
        let tally = RunTally {
            after_plan: Vec::new(),
            succeeded: 2,
            skipped: 0,
            not_attempted: Vec::new(),
            failed,
            planned_total: 4,
            status: ApplyStatus::Aborted,
            aborted: Some(130),
        };
        let lines = rollup_lines(&tally, RunTitle::Apply);
        assert_eq!(lines[0].1, "apply aborted by signal");
        assert_eq!(lines[0].2.as_deref(), Some(detail));
    }
}

/// The wall total measures the RUN, so it belongs to the line that names the
/// run. Hanging it off whichever line came last fused it to that line's own
/// count: a partial run closed on `2 actions failed (274.0s wall)`, which
/// reads as the failures having burned four and a half minutes.
#[test]
fn the_rollups_elapsed_hangs_off_the_line_that_names_the_run() {
    for (status, first) in [
        (ApplyStatus::Partial, "Apply partial"),
        (ApplyStatus::Failed, "Apply failed"),
        (ApplyStatus::Success, "Apply complete"),
    ] {
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        render_run_rollup(
            &RunTally {
                after_plan: Vec::new(),
                succeeded: 1,
                skipped: 0,
                not_attempted: Vec::new(),
                failed: if status == ApplyStatus::Success { 0 } else { 1 },
                planned_total: if status == ApplyStatus::Success { 1 } else { 2 },
                status: status.clone(),
                aborted: None,
            },
            RunTitle::Apply,
            &printer,
            Some(Duration::from_millis(400)),
        );
        drop(printer);
        let out = crate::test_helpers::captured_text(&buf);
        let mut lines = out.lines().filter(|l| !l.trim().is_empty());
        let head = lines.next().unwrap_or_default();
        assert!(
            head.contains(first) && head.contains("(0.4s wall)"),
            "{status:?}: the total must ride the line naming the run: {out:?}"
        );
        for line in lines {
            assert!(
                !line.contains("wall"),
                "{status:?}: only the run's own line carries the total: {out:?}"
            );
        }
    }
}

/// One outcome CLASS per line. `outcome_counts` fused every count into one
/// `Role::Ok` sentence, so `✓ 20 actions succeeded, 1 not attempted: no session
/// manager` painted work that never happened under a green tick — and invited
/// a reader to sum `20 + 1 + 2` against a header promising `Actions 22
/// planned`, of which the withheld count is deliberately no part.
#[test]
fn every_outcome_class_in_a_rollup_carries_its_own_role() {
    // The word each class states itself with, and the role its own action rows
    // wear. A settled skip and a pre-skip both paint `Role::Skipped`, so their
    // lines do too — what neither may do is share a line with another class.
    //
    // The withheld clause is keyed on its colon: it always carries the reason
    // the row above gave, which is what separates it from the SHORTFALL line
    // (`N actions not attempted`) — a different class, for work the run
    // planned and never reached, which already has a line and a role of its
    // own and is checked below.
    //
    // The planned failure word carries its noun: the after-plan class states
    // its own failures with the same verb (a failure is a failure, and the
    // trailing `after the plan` is what says which class it belongs to), so
    // `actions failed` is the tell that names only the planned one.
    //
    // The after-plan pairs are DERIVED from both vocabularies rather than
    // listed: a hand list judged the member it happened to name and let a new
    // member, or a reworded clause, render a line nobody checked.
    let mut classes = vec![
        ("succeeded".to_string(), Role::Ok),
        ("actions failed".to_string(), Role::Fail),
        ("skipped".to_string(), Role::Skipped),
        ("not attempted:".to_string(), Role::Skipped),
    ];
    for subject in AfterPlan::ALL {
        for state in AfterPlanState::ALL {
            let tell = state.clause_tell(subject);
            // `changed nothing` and `failed` word themselves per OUTCOME, so two
            // members claim one tell; the line still proves that state's role.
            // What keeps the shared tell safe is `after_plan_clauses` itself: a
            // branchless double loop over the same two `ALL` arrays, so no
            // member's clause can be dropped or reworded without editing the
            // emitter, and every pair rendered below is role-checked.
            if !classes.iter().any(|(word, _)| *word == tell) {
                classes.push((tell, state.clause_role()));
            }
        }
    }
    let theme = crate::output::Theme::default();
    let mut seen: Vec<String> = Vec::new();
    for status in [
        ApplyStatus::Success,
        ApplyStatus::Partial,
        ApplyStatus::Failed,
        ApplyStatus::InProgress,
        ApplyStatus::Aborted,
    ] {
        // Every class nonzero at once, which is the shape that fused them.
        let tally = RunTally {
            // Every member of the after-plan vocabulary in every state, so the
            // walk sees each of its clauses rather than whichever one the first
            // member happens to produce.
            after_plan: AfterPlan::ALL
                .into_iter()
                .flat_map(|subject| {
                    AfterPlanState::ALL.map(|state| AfterPlanOutcome { subject, state })
                })
                .collect(),
            succeeded: 20,
            skipped: 1,
            not_attempted: vec![crate::NO_SESSION_MANAGER.to_string()],
            failed: 2,
            planned_total: 23,
            status: status.clone(),
            aborted: None,
        };
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        render_run_rollup(&tally, RunTitle::Apply, &printer, None);
        drop(printer);
        let out = crate::test_helpers::captured_text(&buf);
        for (index, line) in out.lines().filter(|l| !l.trim().is_empty()).enumerate() {
            // The abort line is a SENTENCE about an interrupted run, not a
            // count list: it accounts for everything on the one line a reader
            // keeps, and it is `Role::Warn`, so it paints no non-success count
            // as a success.
            if line.contains("aborted by signal") {
                continue;
            }
            // The block's closing next step names the failure it is about; it
            // is an instruction, not one of the outcome classes.
            if line.starts_with(theme.icon_arrow.as_str()) {
                continue;
            }
            let named: Vec<(&str, Role)> = classes
                .iter()
                .filter(|(word, _)| line.contains(word.as_str()))
                .map(|(word, role)| (word.as_str(), *role))
                .collect();
            assert!(
                named.len() <= 1,
                "{status:?}: one line states {named:?} — two outcome classes \
                 under one role: {out:?}"
            );
            let Some((word, role)) = named.first().copied() else {
                // The rollup's FIRST line is the run's own verdict sentence,
                // which reports the run rather than one outcome class; every
                // line under it is a clause, so an unclaimed one is a class
                // whose role nothing checked rather than a line to skip.
                assert_eq!(
                    index, 0,
                    "{status:?}: no outcome class claims this rollup line, so \
                     nothing checked its role: {line:?}"
                );
                continue;
            };
            seen.push(word.to_string());
            let (glyph, _) = crate::output::renderer::role_glyph(&theme, role);
            assert!(
                glyph.is_some_and(|g| line.starts_with(g)),
                "{status:?}: the {word:?} line must wear {role:?}'s glyph \
                 ({glyph:?}): {line:?}"
            );
        }
    }
    for (word, _) in &classes {
        assert!(
            seen.contains(word),
            "the walk never rendered a {word:?} line, so it proved nothing about it"
        );
    }

    // The fifth class, on the tally shape that produces it: work the run
    // planned and never reached. Its own line, its own role, and never fused
    // into a sentence with any of the four above.
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    render_run_rollup(
        &RunTally {
            after_plan: Vec::new(),
            succeeded: 1,
            skipped: 0,
            not_attempted: Vec::new(),
            failed: 0,
            planned_total: 4,
            status: ApplyStatus::Success,
            aborted: None,
        },
        RunTitle::Apply,
        &printer,
        None,
    );
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);
    let shortfall = out
        .lines()
        .find(|l| l.contains("not attempted"))
        .unwrap_or_else(|| panic!("the shortfall must state itself: {out:?}"));
    let (glyph, _) = crate::output::renderer::role_glyph(&theme, Role::Info);
    assert!(
        glyph.is_some_and(|g| shortfall.starts_with(g)),
        "the shortfall wears its own role, not a success glyph: {shortfall:?}"
    );
    assert!(
        !shortfall.contains("succeeded"),
        "the shortfall shares no line with the success count: {out:?}"
    );
}

/// A failed run whose other actions ran and changed nothing accounts for them,
/// so the counts under the verdict add up to the planned total.
#[test]
fn a_failed_rollup_names_the_actions_that_changed_nothing() {
    let tally = RunTally {
        after_plan: Vec::new(),
        succeeded: 0,
        skipped: 1,
        not_attempted: Vec::new(),
        failed: 1,
        planned_total: 2,
        status: ApplyStatus::Failed,
        aborted: None,
    };
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    render_run_rollup(&tally, RunTitle::Apply, &printer, None);
    drop(printer);
    let out = crate::output::strip_ansi(&crate::test_helpers::captured_text(&buf));
    assert!(out.contains("Apply failed — 1 action failed"), "{out}");
    assert!(out.contains("1 action skipped"), "{out}");
}

/// A rollup is a block of STATUS lines, and every status line reserves the
/// glyph column. The partial arm's failure count took `Role::Accent`, which
/// reserves none, so the one line counting the failures hung a column left of
/// the two above it — unmarked, in a report where every failed action row
/// carries a red glyph.
#[test]
fn every_rollup_line_reserves_the_glyph_column() {
    let theme = crate::output::Theme::default();
    let statuses = [
        ApplyStatus::Success,
        ApplyStatus::Partial,
        ApplyStatus::Failed,
        ApplyStatus::InProgress,
        ApplyStatus::Aborted,
    ];
    let titles = RunTitle::ALL;
    // Two shapes per arm: one that reached what it planned, and one that fell
    // short — the shortfall line is pushed by the renderer, outside
    // `rollup_lines`, and the `nothing_attempted` arm only exists in the second.
    let shapes = [(2usize, 1usize, 3usize), (0, 0, 3)];
    let mut checked = 0usize;
    for status in &statuses {
        for title in titles.iter().copied() {
            for (succeeded, failed, planned_total) in shapes {
                let tally = RunTally {
                    after_plan: Vec::new(),
                    succeeded,
                    skipped: 0,
                    not_attempted: Vec::new(),
                    failed,
                    planned_total,
                    status: status.clone(),
                    aborted: None,
                };
                let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
                render_run_rollup(&tally, title, &printer, None);
                drop(printer);
                let out = crate::test_helpers::captured_text(&buf);
                for line in out.lines().filter(|l| !l.trim().is_empty()) {
                    let glyph = line.chars().next().unwrap_or(' ');
                    assert!(
                        [
                            theme.icon_ok.as_str(),
                            theme.icon_warn.as_str(),
                            theme.icon_fail.as_str(),
                            theme.icon_pending.as_str(),
                            theme.icon_running.as_str(),
                            theme.icon_skipped.as_str(),
                            theme.icon_info.as_str(),
                            // The block's closing next step reserves the same
                            // column with the hint marker.
                            theme.icon_arrow.as_str(),
                        ]
                        .iter()
                        .any(|icon| icon.starts_with(glyph)),
                        "{status:?}/{title:?}: rollup line opens on {glyph:?}, \
                         not a glyph: {out:?}"
                    );
                    checked += 1;
                }
            }
        }
    }
    assert!(
        checked >= 50,
        "the walk rendered almost nothing ({checked} lines) — it cannot pass vacuously"
    );

    // The role table the render above reads, stated directly: a role with no
    // glyph is what a rollup line may never take.
    for role in [Role::Accent, Role::Secondary] {
        assert!(
            crate::output::renderer::role_glyph(&theme, role)
                .0
                .is_none(),
            "{role:?} is the class this test exists to keep out of a rollup"
        );
    }
}

#[test]
fn tally_merge_adds_counts_and_takes_the_worse_status() {
    let mut base = RunTally {
        after_plan: Vec::new(),
        succeeded: 3,
        skipped: 0,
        not_attempted: Vec::new(),
        failed: 0,
        planned_total: 3,
        status: ApplyStatus::Success,
        aborted: None,
    };
    base.merge(RunTally {
        after_plan: Vec::new(),
        succeeded: 1,
        skipped: 0,
        not_attempted: Vec::new(),
        failed: 1,
        planned_total: 3,
        status: ApplyStatus::Partial,
        aborted: None,
    });
    assert_eq!(base.succeeded, 4);
    assert_eq!(base.failed, 1);
    assert_eq!(base.planned_total, 6);
    assert_eq!(base.status, ApplyStatus::Partial);

    // A lesser status never masks a higher-severity one.
    let mut failed = RunTally {
        after_plan: Vec::new(),
        succeeded: 0,
        skipped: 0,
        not_attempted: Vec::new(),
        failed: 2,
        planned_total: 2,
        status: ApplyStatus::Failed,
        aborted: None,
    };
    failed.merge(RunTally {
        after_plan: Vec::new(),
        succeeded: 1,
        skipped: 0,
        not_attempted: Vec::new(),
        failed: 0,
        planned_total: 1,
        status: ApplyStatus::Partial,
        aborted: None,
    });
    assert_eq!(failed.status, ApplyStatus::Failed);
}

/// One predicate prices both ends of a run. `Action::pre_skip_reason` keeps a
/// withheld action out of `Actions N planned`, so the tally keeps it out of
/// the counted rollup too: a two-action run closed on `2 actions succeeded, 1
/// skipped` under a header promising two, because the apply dispatched the
/// pre-skipped publish and filed its outcome as a skip that ran. The row keeps
/// its reason; the closing line names the count only in its parenthetical, and
/// `succeeded + skipped + failed` reconciles against the header with no
/// shortfall line for an action the run never promised.
#[test]
fn a_pre_skipped_action_is_priced_outside_the_counted_rollup() {
    let mut result = apply_result(2, 0, ApplyStatus::Success, 3);
    let mut skipped_that_ran = action_result(true);
    skipped_that_ran.changed = false;
    skipped_that_ran.skipped = true;
    result.action_results.push(skipped_that_ran);
    result.action_results.push(ActionResult {
        installed_packages: Vec::new(),
        origin: None,
        manager: None,
        after_plan: None,
        phase: "bootstrap".to_string(),
        description: "env:refresh".to_string(),
        success: true,
        error: None,
        changed: false,
        skipped: false,
        not_attempted: Some(crate::NO_SESSION_MANAGER.to_string()),
        installed: None,
        versions: Default::default(),
        drift_rows: Vec::new(),
    });

    let tally = result.tally();
    assert_eq!(
        (tally.succeeded, tally.skipped, tally.failed),
        (2, 1, 0),
        "a withheld action is neither a success nor a skip that ran"
    );
    assert_eq!(
        tally.succeeded + tally.skipped + tally.failed,
        tally.planned_total,
        "the header's count is the counted rollup's count"
    );
    assert_eq!(
        tally.not_attempted,
        vec![crate::NO_SESSION_MANAGER.to_string()]
    );
    assert_eq!(
        outcome_counts(&tally),
        "2 actions succeeded; 1 skipped; 1 not attempted: no session manager"
    );

    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    render_run_rollup(
        &tally,
        RunTitle::Apply,
        &printer,
        Some(Duration::from_millis(278_200)),
    );
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);
    // One outcome class per line, each in the role its own action rows wore:
    // fused into the tick's detail, "1 not attempted" rendered under a green
    // glyph and invited a reader to sum four numbers against a header that
    // counts two of them.
    assert_eq!(
        out.lines()
            .filter(|l| !l.trim().is_empty())
            .collect::<Vec<_>>(),
        vec![
            "\u{2713} Apply complete — 2 actions succeeded (278.2s wall)",
            "\u{2205} 1 skipped",
            "\u{2205} 1 not attempted: no session manager",
        ],
        "the verdict states each outcome on its own line: {out:?}"
    );
    assert_eq!(
        out.matches("not attempted").count(),
        1,
        "no shortfall line for an action the header never promised: {out:?}"
    );

    // A second reason is a second clause, not a second count; one reason twice
    // is one clause over a count of two.
    tally_with_reasons(&["a", "a", "b"], |counts| {
        assert_eq!(counts, "2 actions succeeded; 3 not attempted: a; b");
    });
}

/// A result for work the plan could not name, at the subject that says which
/// class it belongs to and the RECORD that settles its state.
///
/// Two producers write the three shapes, so both are named here: the performed
/// and skipped records are `merge_env_result`'s (`success: true` with
/// `skipped: !changed`, the literal it always pushes, pinned against it by
/// `reconciler::tests::an_unchanged_env_regeneration_is_recorded_as_an_after_plan_skip`),
/// while the FAILED record is the regeneration's own `Err(e)` arm, which is the
/// only site that ever writes `success: false` for an env surface. An edit to
/// either producer moves a shape this helper stands in for.
fn after_plan_result(subject: AfterPlan, state: AfterPlanState) -> ActionResult {
    let success = state != AfterPlanState::Failed;
    let changed = state == AfterPlanState::Performed;
    ActionResult {
        installed_packages: Vec::new(),
        origin: None,
        manager: None,
        after_plan: Some(subject),
        phase: "bootstrap".to_string(),
        description: "env:write:/home/me/.cfgd.env".to_string(),
        success,
        error: (!success).then(|| "permission denied".to_string()),
        changed,
        skipped: success && !changed,
        not_attempted: None,
        installed: None,
        versions: Default::default(),
        drift_rows: Vec::new(),
    }
}

/// The header promises what the PLAN knew, and the run may learn it has more to
/// do: a secret that resolved, a PATH directory npm only reports once its
/// install finished, an `onChange` hook whose condition is this very run. Those
/// results were counted as successes, so a run whose plan held one action closed
/// on `Actions 1 planned` above `4 succeeded` — three numbers from one account
/// that no reader can reconcile.
///
/// They are their own class instead: outside `planned_total`, outside the three
/// counts that partition it, on a line of their own that says what they were.
#[test]
fn work_a_run_learned_it_had_to_do_states_itself_under_the_headers_count() {
    let plan = plan_of(vec![phase(
        PhaseName::Files,
        vec![create("/tmp/one"), create("/tmp/two")],
    )]);
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    ApplyRun::new(ctx(RunTitle::Apply), &plan).header(&printer);
    drop(printer);
    let header = crate::test_helpers::captured_text(&buf);
    assert!(
        header.contains("Actions  2 planned"),
        "the header promises the plan's own count: {header:?}"
    );

    let mut result = apply_result(2, 0, ApplyStatus::Success, 2);
    for _ in 0..3 {
        result.action_results.push(after_plan_result(
            AfterPlan::EnvSurface,
            AfterPlanState::Performed,
        ));
    }
    result.action_results.push(after_plan_result(
        AfterPlan::ChangeHook,
        AfterPlanState::Performed,
    ));

    let tally = result.tally();
    assert_eq!(
        tally.succeeded + tally.skipped + tally.failed,
        tally.planned_total,
        "the planned classes sum to what the header promised"
    );
    let class_count = |subject| {
        tally
            .after_plan
            .iter()
            .filter(|outcome| outcome.subject == subject)
            .count()
    };
    let (converged, hooks) = (
        class_count(AfterPlan::EnvSurface),
        class_count(AfterPlan::ChangeHook),
    );
    // `planned` and `succeeded` ARE one number on a clean all-success run, so
    // that pair is outside the premise: a forced pair exempts the pair, not the
    // whole set. The four below are forced by nothing, every one is read off the
    // tally, and every sentence asserted below states those same values, so the
    // set proved distinct is the set asserted.
    crate::test_helpers::assert_slots_discriminate(&[
        ("succeeded", tally.succeeded),
        ("class total", tally.after_plan.len()),
        ("converged", converged),
        ("onChange hooks", hooks),
    ]);
    assert_eq!(tally.after_plan.len(), 4, "priced as its own class");
    assert_eq!(
        outcome_counts(&tally),
        format!(
            "{} actions succeeded; {converged} env surfaces converged after the \
             plan; {hooks} onChange hook ran after the plan",
            tally.succeeded
        ),
        "the daemon's one-line account names the class too"
    );

    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    render_run_rollup(
        &tally,
        RunTitle::Apply,
        &printer,
        Some(Duration::from_millis(278_200)),
    );
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);
    assert_eq!(
        out.lines()
            .filter(|l| !l.trim().is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>(),
        vec![
            format!(
                "\u{2713} Apply complete — {} actions succeeded (278.2s wall)",
                tally.succeeded
            ),
            format!("\u{2713} {converged} env surfaces converged after the plan"),
            format!("\u{2713} {hooks} onChange hook ran after the plan"),
        ],
        "each class states itself on its own line: {out:?}"
    );
}

/// The class states its own trouble, and the planned failure line stays silent
/// about a failure the plan had none of: a run turned `Partial` by an env
/// surface alone rendered `0 actions failed` above it, naming a failure no
/// planned action had.
#[test]
fn a_failure_after_the_plan_is_stated_by_its_own_class_and_by_no_other_line() {
    let mut result = apply_result(2, 0, ApplyStatus::Partial, 2);
    result.action_results.push(after_plan_result(
        AfterPlan::EnvSurface,
        AfterPlanState::Failed,
    ));
    let tally = result.tally();
    assert_eq!((tally.failed, tally.succeeded), (0, 2));
    // The pair the positive assertion below rests on is the class's own failure
    // count against the PLANNED success count, not the `(failed, succeeded)`
    // tuple above: a class clause built from the planned count renders the very
    // number the assertion reads unless the two differ.
    let failed_after = tally
        .after_plan
        .iter()
        .filter(|outcome| outcome.state == AfterPlanState::Failed)
        .count();
    crate::test_helpers::assert_slots_discriminate(&[
        ("succeeded", tally.succeeded),
        ("failed after the plan", failed_after),
    ]);

    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    render_run_rollup(&tally, RunTitle::Apply, &printer, None);
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);
    assert!(
        out.contains(&format!("{failed_after} env surface failed after the plan")),
        "the class names its own failure: {out:?}"
    );
    assert!(
        !out.contains("0 actions failed"),
        "no planned action failed, so no line says one did: {out:?}"
    );

    // A run whose every planned action failed lists no clauses at all, and the
    // class is then the only news there is about what else the run did.
    let mut all_failed = apply_result(0, 2, ApplyStatus::Failed, 2);
    all_failed.action_results.push(after_plan_result(
        AfterPlan::EnvSurface,
        AfterPlanState::Performed,
    ));
    let failed_tally = all_failed.tally();
    // Same pairing the other way round: the planned failure count against the
    // class's converged count, which coincide at one apiece.
    let converged_after = failed_tally
        .after_plan
        .iter()
        .filter(|outcome| outcome.state == AfterPlanState::Performed)
        .count();
    crate::test_helpers::assert_slots_discriminate(&[
        ("failed", failed_tally.failed),
        ("converged after the plan", converged_after),
    ]);
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    render_run_rollup(&failed_tally, RunTitle::Apply, &printer, None);
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);
    assert!(
        out.contains(&format!("{} actions failed", failed_tally.failed))
            && out.contains(&format!(
                "{converged_after} env surface converged after the plan"
            )),
        "a failed run still accounts for what it converged: {out:?}"
    );
}

/// An after-plan surface that changed NOTHING is a skip, never a performance.
///
/// The class was born pricing itself by `success` alone, so the live-session
/// refresh whose `systemctl --user set-environment` publish failed — a result
/// `merge_env_result` records `success: true, skipped: true` because the failure
/// travels as a note — was counted inside
/// `6 env surfaces converged after the plan`, a green verdict standing one line
/// under its own warning. The planned counts have obeyed the opposite rule all
/// along: a successful action that changed nothing is skipped, not done.
///
/// One run, all three outcomes, through the real render path: each states itself
/// on its own line at its own role, and the converged line counts only what
/// converged.
///
/// No two counts in this fixture are equal, and the premise is EXECUTED by
/// `assert_slots_discriminate` rather than recited here: a clause built with a
/// sibling's count, or a planned count reaching a class line, has nowhere to
/// hide. Both grammatical numbers are exercised with them.
#[test]
fn an_after_plan_surface_that_changed_nothing_is_skipped_and_never_converged() {
    let (succeeded, planned_failed, planned) = (4, 6, 10);
    let class = [
        (AfterPlanState::Performed, 2),
        (AfterPlanState::Skipped, 1),
        (AfterPlanState::Failed, 3),
    ];
    crate::test_helpers::assert_slots_discriminate(&[
        ("planned", planned),
        ("succeeded", succeeded),
        ("planned failed", planned_failed),
        ("converged", class[0].1),
        ("changed nothing", class[1].1),
        ("failed after the plan", class[2].1),
    ]);
    let mut result = apply_result(succeeded, planned_failed, ApplyStatus::Partial, planned);
    for (state, count) in class {
        for _ in 0..count {
            result
                .action_results
                .push(after_plan_result(AfterPlan::EnvSurface, state));
        }
    }
    let tally = result.tally();
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    render_run_rollup(&tally, RunTitle::Apply, &printer, None);
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);
    let theme = crate::output::Theme::default();
    // The skip leads: it is the line the defect erased, so a regression must be
    // reported as the missing line rather than as a neighbour's wrong count.
    for (state, clause) in [
        (
            AfterPlanState::Skipped,
            format!("{} env surface changed nothing after the plan", class[1].1),
        ),
        (
            AfterPlanState::Performed,
            format!("{} env surfaces converged after the plan", class[0].1),
        ),
        (
            AfterPlanState::Failed,
            format!("{} env surfaces failed after the plan", class[2].1),
        ),
    ] {
        let line = out
            .lines()
            .find(|l| l.contains(&clause))
            .unwrap_or_else(|| panic!("{state:?} states itself on its own line: {out:?}"));
        let (glyph, _) = crate::output::renderer::role_glyph(&theme, state.clause_role());
        assert!(
            glyph.is_some_and(|g| line.starts_with(g)),
            "{state:?} wears its own role's glyph ({glyph:?}): {line:?}"
        );
    }
    let whole_class: usize = class.iter().map(|(_, count)| count).sum();
    assert!(
        !out.contains(&format!("{} env surfaces converged", class[2].1))
            && !out.contains(&format!("{whole_class} env surfaces converged")),
        "the converged line counts what converged, not what also ran or the \
         whole class: {out:?}"
    );
    let mut states: Vec<(AfterPlanState, usize)> = Vec::new();
    for state in tally.after_plan.iter().map(|o| o.state) {
        match states.last_mut() {
            Some((last, n)) if *last == state => *n += 1,
            _ => states.push((state, 1)),
        }
    }
    assert_eq!(
        states,
        class.to_vec(),
        "each line above came from a state read off its own record, not guessed \
         from its success flag"
    );
    // The daemon keeps the one account the rendered rollup does, so a skip
    // cannot read as converged on the journal line either, and the planned
    // failures are a clause of that same list.
    assert_eq!(
        outcome_counts(&tally),
        format!(
            "{succeeded} actions succeeded; {planned_failed} actions failed; {} \
             env surfaces converged after the plan; {} env surface changed \
             nothing after the plan; {} env surfaces failed after the plan",
            class[0].1, class[1].1, class[2].1
        )
    );
}

/// The invariant the header's promise rests on, over every shape an apply path
/// produces: the three counts partition the PLANNED total and never exceed it,
/// whatever the run learned it had to do on top. `tally()` carries it as a
/// `debug_assert`, so a result the plan did not name that forgets its
/// [`AfterPlan`] subject trips every test build that renders a rollup.
#[test]
fn the_counted_rollup_never_exceeds_what_the_header_promised() {
    let shapes: Vec<(&str, ApplyResult)> = vec![
        ("clean", apply_result(3, 0, ApplyStatus::Success, 3)),
        ("partial", apply_result(2, 1, ApplyStatus::Partial, 3)),
        // An abort and a failed pre-script come UNDER the promise, which is
        // what the shortfall line exists to state.
        ("aborted", apply_result(1, 0, ApplyStatus::Aborted, 4)),
        ("all failed", apply_result(0, 2, ApplyStatus::Failed, 2)),
    ];
    for (label, mut result) in shapes {
        for subject in AfterPlan::ALL {
            for state in AfterPlanState::ALL {
                result
                    .action_results
                    .push(after_plan_result(subject, state));
            }
        }
        let tally = result.tally();
        assert!(
            tally.succeeded + tally.skipped + tally.failed <= tally.planned_total,
            "{label}: the counts outgrew the header's promise: {tally:?}"
        );
        assert_eq!(
            tally.after_plan.len(),
            AfterPlan::ALL.len() * AfterPlanState::ALL.len(),
            "{label}: every result the plan did not name is priced by its class"
        );
    }
}

/// The closing line carries ONE em-dash — the title's join to its detail — and
/// ONE trailing parenthetical, the elapsed. The withheld clause used to bring a
/// second of each: `(1 not attempted — no session manager) (278.2s)` nested an
/// em-dash under the detail's and set a caveat's parenthetical beside a
/// measurement's, on the line a reader stops on.
#[test]
fn the_closing_line_holds_one_em_dash_and_one_trailing_parenthetical() {
    let tally = RunTally {
        after_plan: Vec::new(),
        succeeded: 21,
        skipped: 0,
        not_attempted: vec![crate::NO_SESSION_MANAGER.to_string()],
        failed: 0,
        planned_total: 21,
        status: ApplyStatus::Success,
        aborted: None,
    };
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    render_run_rollup(
        &tally,
        RunTitle::Apply,
        &printer,
        Some(Duration::from_millis(278_200)),
    );
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);
    let line = out
        .lines()
        .find(|l| l.contains("complete"))
        .unwrap_or_default();
    assert_eq!(line.matches(" — ").count(), 1, "one em-dash: {line:?}");
    assert_eq!(line.matches('(').count(), 1, "one parenthetical: {line:?}");
    assert!(
        !line.contains(") ("),
        "never two parentheticals back to back: {line:?}"
    );
    assert!(
        line.ends_with(" wall)"),
        "the one parenthetical is the wall-clock total: {line:?}"
    );
}

fn tally_with_reasons(reasons: &[&str], check: impl FnOnce(String)) {
    let tally = RunTally {
        after_plan: Vec::new(),
        succeeded: 2,
        skipped: 0,
        not_attempted: reasons.iter().map(|r| r.to_string()).collect(),
        failed: 0,
        planned_total: 2,
        status: ApplyStatus::Success,
        aborted: None,
    };
    check(outcome_counts(&tally));
}

#[test]
fn apply_result_tally_reads_the_reconcilers_planned_total() {
    let result = apply_result(2, 1, ApplyStatus::Partial, 5);
    let tally = result.tally();
    assert_eq!(tally.succeeded, 2);
    assert_eq!(tally.failed, 1);
    assert_eq!(tally.planned_total, 5);
    assert_eq!(tally.status, ApplyStatus::Partial);
}

// --- alignment ---

/// The column is per REPORT, across phases and owner groups: one long
/// subject in the FIRST phase moves the column the second phase pads to.
#[test]
fn report_align_width_spans_every_phase() {
    let wide = plan_of(vec![
        phase(
            PhaseName::Bootstrap,
            vec![install("apt", &["a-very-long-package-name-indeed"])],
        ),
        phase(
            PhaseName::Packages,
            vec![module_install("nvim", "brew", "neovim")],
        ),
    ]);
    let narrow = plan_of(vec![
        phase(PhaseName::Bootstrap, vec![install("apt", &["sl"])]),
        phase(
            PhaseName::Packages,
            vec![module_install("nvim", "brew", "neovim")],
        ),
    ]);

    let wide_width = report_align_width(&wide, None, None, crate::output::theme::ICON_ARROW);
    let narrow_width = report_align_width(&narrow, None, None, crate::output::theme::ICON_ARROW);
    assert!(
        wide_width > narrow_width,
        "the long subject in the first phase must widen the report column: \
         {wide_width} vs {narrow_width}"
    );
    // And the widened column is the long subject's own width, so the SECOND
    // phase pads out to a column its own actions would never have produced.
    assert_eq!(
        wide_width,
        crate::output::measure_width("apt install a-very-long-package-name-indeed")
    );
}

/// `render_plan_tree` claims the report column and then renders a produced
/// count as a BULLET's trailing detail, so the bullet has to pad to the same
/// column a status row does — otherwise a report whose two row shapes are
/// interleaved puts its em-dashes in two places, and neither matches the apply
/// that settles the same actions a beat later. A deploy's per-file CHILD row
/// is the third shape sharing this claim, extended below.
#[test]
fn every_detail_bearing_row_of_a_report_lands_in_the_reports_one_column() {
    let write_env = Action::Env(super::super::types::EnvAction::WriteEnvFile {
        path: PathBuf::from("/home/u/.cfgd.env"),
        content: String::new(),
        vars: 3,
        aliases: 3,
    });
    let subject =
        super::action_display_subject_within(&write_env, None, crate::output::theme::ICON_ARROW)
            .body
            .clone();
    let detail = super::super::action_produced_detail(&write_env, None, 0, &[])
        .expect("a write of 3 vars and 3 aliases states what it produced");
    let deploy = Action::Module(crate::reconciler::ModuleAction::local(
        "app",
        crate::reconciler::ModuleActionKind::DeployFiles {
            files: vec![crate::modules::ResolvedFile {
                source: PathBuf::from("/src/a.conf"),
                target: PathBuf::from("/home/u/.config/app/a.conf"),
                is_git_source: false,
                strategy: None,
                encryption: None,
                permissions: None,
                patch: None,
            }],
            declared_total: 1,
        },
    ));
    // A far longer sibling in the SAME report, so the column the short rows
    // pad to is one their own width would never have produced.
    let plan = plan_of(vec![phase(
        PhaseName::Bootstrap,
        vec![
            write_env,
            deploy,
            install(
                "apt",
                &["a-very-long-package-name-indeed", "and-another-one"],
            ),
        ],
    )]);
    let width = report_align_width(&plan, None, None, crate::output::theme::ICON_ARROW);

    let dash_column = |render: &dyn Fn(&Printer)| -> usize {
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        render(&printer);
        drop(printer);
        let out = crate::test_helpers::captured_text(&buf);
        let line = out
            .lines()
            .find(|l| l.contains(&subject) && l.contains(" — "))
            .unwrap_or_else(|| panic!("no detail-bearing row for {subject:?} in:\n{out}"))
            .to_string();
        crate::output::measure_width(
            line.split_once(" — ")
                .unwrap_or_else(|| panic!("row carries the detail separator: {line:?}"))
                .0,
        )
    };

    let previewed = dash_column(&|printer| render_plan_tree(&plan, None, printer));
    // The apply's arm: the same action, settled through the writer every
    // executed line commits, under a report that claimed the same column.
    let settled = dash_column(&|printer| {
        let _column = printer.report_column(width);
        let phase_section = printer.section_phase(&PhaseName::Bootstrap.section_label());
        let owner = phase_section.section_owner(&OwnerLabel::new("cfgd", "env"));
        owner.live_column(width);
        super::super::apply::emit_action_line(
            printer,
            &owner,
            &super::super::apply::ActionOutcome::for_test_settled(
                &subject,
                crate::output::Role::Ok,
                &detail,
            ),
        );
    });

    assert_eq!(
        previewed, settled,
        "a produced count must land at the report's one column on both trees"
    );
    // Anti-vacuity: the row really was padded, rather than both trees gluing
    // the detail straight onto a subject that happened to be equally short.
    assert!(
        previewed > crate::output::measure_width(&subject),
        "the short subject pads out to the report column ({previewed} vs its own \
         width {}), not to its own end",
        crate::output::measure_width(&subject)
    );

    // The third row shape: a deploy's per-file child pads to the SAME claim,
    // one depth below its parent, with no glyph of its own.
    let deploy = plan.phases[0]
        .actions()
        .find(|a| {
            matches!(
                a,
                Action::Module(crate::reconciler::ModuleAction {
                    kind: crate::reconciler::ModuleActionKind::DeployFiles { .. },
                    ..
                })
            )
        })
        .expect("the phase holds the deploy action");
    let deploy_subject =
        super::action_display_subject_within(deploy, None, crate::output::theme::ICON_ARROW)
            .body
            .clone();
    let child_dash_column = |render: &dyn Fn(&Printer)| -> usize {
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        render(&printer);
        drop(printer);
        let out = crate::test_helpers::captured_text(&buf);
        let line = out
            .lines()
            .find(|l| l.contains("a.conf") && l.contains(" — "))
            .unwrap_or_else(|| panic!("no child row for a.conf in:\n{out}"))
            .to_string();
        crate::output::measure_width(
            line.split_once(" — ")
                .unwrap_or_else(|| panic!("row carries the detail separator: {line:?}"))
                .0,
        )
    };
    let previewed_child = child_dash_column(&|printer| render_plan_tree(&plan, None, printer));
    let settled_child = child_dash_column(&|printer| {
        let _column = printer.report_column(width);
        let phase_section = printer.section_phase(&PhaseName::Bootstrap.section_label());
        let owner = phase_section.section_owner(&OwnerLabel::new("module", "app"));
        owner.live_column(width);
        super::super::apply::emit_action_line(
            printer,
            &owner,
            &super::super::apply::ActionOutcome::for_test_with_children(
                &deploy_subject,
                std::time::Duration::from_millis(1),
                super::super::format::deploy_file_children(deploy)
                    .expect("a DeployFiles action always enumerates its children"),
            ),
        );
    });
    assert_eq!(
        previewed_child, settled_child,
        "a deploy's child row must land at the report's one column on both trees"
    );
    assert_eq!(
        previewed_child,
        crate::output::printer::ACTION_ROW_DEPTH * 2
            + crate::output::renderer::status::GLYPH_PREFIX_WIDTH
            + width,
        "a child row lands its method exactly where its parent's own trailer \
         would, at the report's claimed column"
    );
}

/// A phase the filter empties prints no row, so it cannot widen the column the
/// rows that DO print pad to.
#[test]
fn report_align_width_ignores_a_filtered_out_phase() {
    let plan = plan_of(vec![
        phase(
            PhaseName::Bootstrap,
            vec![install("apt", &["a-very-long-package-name-indeed"])],
        ),
        phase(PhaseName::Files, vec![create("dotfile")]),
    ]);
    let filter = PhaseFilter::Phase(PhaseName::Files);
    assert_eq!(
        report_align_width(&plan, Some(&filter), None, crate::output::theme::ICON_ARROW),
        report_align_width(
            &plan_of(vec![phase(PhaseName::Files, vec![create("dotfile")])]),
            None,
            None,
            crate::output::theme::ICON_ARROW
        ),
        "an excluded phase's widest action must not pad the phase that renders"
    );
}

/// The unfiltered rule: whether an action will carry trailing content is not
/// knowable from the plan, so the widest action sets the column even when it
/// carries nothing itself.
#[test]
fn align_width_counts_actions_without_trailing_content() {
    let subjects = ["short", "the-widest-subject-here", "mid"];
    assert_eq!(
        align_width_of(subjects.into_iter()),
        crate::output::measure_width("the-widest-subject-here")
    );
    // Measured, not byte-counted: a multi-byte glyph is one column.
    assert_eq!(align_width_of(["✓✓✓"].into_iter()), 3);
    assert_eq!(align_width_of(std::iter::empty()), 0);
}

// --- header ---

/// A run with no [`Plan`] and no backup units still states every row it holds:
/// the unit in the title, the config it composed under, the sources it drew
/// from, and the work it set out to do.
///
/// `cfgd backup restore` renders its own body and took only the rollup, so the
/// verb that overwrites live data was the one that never named its config.
#[test]
fn an_unplanned_run_heads_itself_with_every_row_it_can_state() {
    let sources = vec![ComposedSource {
        name: "team".to_string(),
        profile: Some("shared".to_string()),
    }];
    let config = std::path::Path::new("/home/me/.config/cfgd/cfgd.yaml");
    let run = ApplyRun::unplanned(
        RunContext {
            title: RunTitle::Restore,
            config_path: Some(config),
            profile: Some("work"),
            profile_reason: None,
            sources: &sources,
            modules: &[],
            profile_inherits: &[],
            trigger: None,
            subject: Some("notes"),
            unit_source: Some("~/notes.md"),
        },
        crate::backup::RESTORE_ACTION_COUNT,
    );

    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    run.header(&printer);
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);

    assert!(
        out.starts_with("Restore: notes"),
        "the unit belongs in the title, not in a row: {out:?}"
    );
    // `Source` is the unit's declared path — a header fact, the counterpart of
    // the target the action row names — and sits with the other facts about
    // the run, above the count of what it will do.
    for row in [
        "Config   /home/me/.config/cfgd/cfgd.yaml",
        "Profile  work",
        "Sources  team (profile shared)",
        "Source   ~/notes.md",
        "Actions  1 planned",
    ] {
        assert!(out.contains(row), "missing {row:?} in: {out:?}");
    }
    let source_at = out.find("Source   ").expect("Source row");
    let actions_at = out.find("Actions  ").expect("Actions row");
    assert!(
        source_at < actions_at,
        "the unit's source is a fact about the run, stated before its count: {out:?}"
    );
}

/// A run acting on no one unit renders no `Source` row: `backup run` over
/// every declared unit, an apply, a plan.
#[test]
fn a_run_with_no_unit_source_prints_no_source_row() {
    let run = ApplyRun::unplanned(
        RunContext {
            title: RunTitle::Backup,
            config_path: None,
            profile: Some("work"),
            profile_reason: None,
            sources: &[],
            modules: &[],
            profile_inherits: &[],
            trigger: None,
            subject: None,
            unit_source: None,
        },
        1,
    );
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    run.header(&printer);
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);
    assert!(!out.contains("Source "), "{out:?}");
}

/// The header's count is the same in-scope predicate `Reconciler::apply` uses
/// for its own `planned_total`, both unfiltered and under `--phase`.
#[test]
fn header_action_count_matches_planned_total() {
    let plan = plan_of(vec![
        phase(PhaseName::Packages, vec![install("apt", &["sl", "cowsay"])]),
        phase(
            PhaseName::Files,
            vec![create("/tmp/one"), create("/tmp/two")],
        ),
    ]);

    let render = |run: &ApplyRun<'_>| {
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        run.header(&printer);
        drop(printer);
        crate::test_helpers::captured_text(&buf)
    };

    let unfiltered = ApplyRun::new(ctx(RunTitle::Apply), &plan);
    let out = render(&unfiltered);
    assert!(
        out.contains("Actions  3 planned"),
        "unfiltered header count wrong: {out:?}"
    );
    assert_eq!(
        unfiltered.in_scope_action_count(),
        reconciler_planned_total(&plan, None),
        "header and reconciler disagree on the unfiltered total"
    );

    let filter = PhaseFilter::Phase(PhaseName::Files);
    let filtered = ApplyRun::new(ctx(RunTitle::Apply), &plan).with_filter(Some(&filter));
    let out = render(&filtered);
    assert!(
        out.contains("Actions  2 planned"),
        "--phase-filtered header count wrong: {out:?}"
    );
    assert_eq!(
        filtered.in_scope_action_count(),
        reconciler_planned_total(&plan, Some(&filter)),
        "header and reconciler disagree under --phase"
    );
}

/// `Reconciler::apply`'s own `planned_total` computation, re-stated here as the
/// oracle the header is checked against.
fn reconciler_planned_total(plan: &Plan, filter: Option<&PhaseFilter>) -> usize {
    plan.phases
        .iter()
        .map(|p| match filter {
            Some(f) => p
                .owned_actions()
                .filter(|(owner, a)| {
                    crate::reconciler::action_matches_phase_filter(&p.name, owner, a, f)
                })
                .count(),
            None => p.action_count(),
        })
        .sum()
}

/// One carrier per run, judged at the header — the only carrier this crate
/// renders. An executing run states the count in its header, a preview-only run
/// does not (its caller's verdict line owns it), and a run with no in-scope work
/// states it nowhere. That the other carrier appears exactly when this one does
/// not is pinned end-to-end by `plan/happy.txt` (footer, no `Actions` row) and
/// `apply/happy.txt` (`Actions` row, no footer).
#[test]
fn the_header_carries_the_planned_count_only_for_an_executing_run() {
    let plan = plan_of(vec![phase(PhaseName::Files, vec![create("/tmp/one")])]);
    let render = |run: ApplyRun<'_>| {
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        run.header(&printer);
        drop(printer);
        crate::test_helpers::captured_text(&buf)
    };

    let executing = render(ApplyRun::new(ctx(RunTitle::Apply), &plan));
    assert_eq!(
        executing.matches("planned").count(),
        1,
        "executing run must state the count exactly once: {executing:?}"
    );

    let previewing = render(ApplyRun::new(ctx(RunTitle::Plan), &plan).preview_only());
    assert!(
        !previewing.contains("planned"),
        "preview-only run must not carry an Actions row: {previewing:?}"
    );

    let empty = plan_of(Vec::new());
    let nothing = render(ApplyRun::new(ctx(RunTitle::Apply), &empty));
    assert!(
        !nothing.contains("planned") && !nothing.contains("Phases"),
        "a run with no in-scope work carries neither row: {nothing:?}"
    );
    assert!(
        nothing.contains("Apply"),
        "the title row survives an empty run: {nothing:?}"
    );
}

#[test]
fn header_omits_every_empty_row_and_skips_the_modules_phase() {
    let plan = plan_of(vec![
        phase(
            PhaseName::Modules,
            vec![Action::Module(crate::reconciler::ModuleAction::local(
                "nvim",
                crate::reconciler::ModuleActionKind::Skip {
                    reason: "not for this host".to_string(),
                },
            ))],
        ),
        phase(PhaseName::Files, vec![create("/tmp/one")]),
    ]);
    let modules = vec![crate::output::HeaderModule {
        dep_pulled: false,
        name: "nvim".to_string(),
        platform_skip_reason: None,
    }];
    let run = ApplyRun::new(
        RunContext {
            title: RunTitle::Apply,
            config_path: None,
            profile: None,
            profile_reason: None,
            sources: &[],
            modules: &modules,
            profile_inherits: &[],
            trigger: Some("drift (3 resources)"),
            subject: None,
            unit_source: None,
        },
        &plan,
    );
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    run.header(&printer);
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);

    assert!(!out.contains("Config"), "no config path, no row: {out:?}");
    assert!(!out.contains("Profile"), "no profile, no row: {out:?}");
    assert!(
        out.contains("Modules  nvim"),
        "modules row missing: {out:?}"
    );
    assert!(
        out.contains("Trigger  drift (3 resources)"),
        "trigger row missing: {out:?}"
    );
    assert!(
        out.contains("Phases   Files"), // space-run-ok: a rendered kv row's own column padding.
        "phases row must list only phases that render: {out:?}"
    );
    assert!(
        !out.contains("Phases   Modules") && !out.contains("Modules, Files"), // space-run-ok: a rendered kv row's own column padding.
        "the Modules phase must never appear in the Phases row: {out:?}"
    );
}

/// A scoped command never echoes its invocation-named scope back as an
/// annotation: `--phase files` puts `Files` on the command line, so a
/// `Phases   Files` row would state nothing the reader did not just type.
///
/// The row survives wherever it is still news: an unfiltered run named no
/// phase, and `--phase modules` is an owner filter spanning every phase module
/// work can land in, so WHICH of them held work is the answer.
#[test]
fn a_phases_row_states_only_what_the_invocation_did_not() {
    // Module-owned in both phases, so `--phase modules` selects work in each
    // and the row has two names to report.
    let plan = plan_of(vec![
        phase(
            PhaseName::Files,
            vec![module_install("nvim", "brew", "ripgrep")],
        ),
        phase(
            PhaseName::PostScripts,
            vec![module_install("nvim", "brew", "fd")],
        ),
    ]);
    let header = |filter: Option<&PhaseFilter>| {
        let run = ApplyRun::new(
            RunContext {
                title: RunTitle::Apply,
                config_path: None,
                profile: None,
                profile_reason: None,
                sources: &[],
                modules: &[],
                profile_inherits: &[],
                trigger: None,
                subject: None,
                unit_source: None,
            },
            &plan,
        )
        .with_filter(filter);
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        run.header(&printer);
        drop(printer);
        crate::test_helpers::captured_text(&buf)
    };

    let named = header(Some(&PhaseFilter::Phase(PhaseName::Files)));
    assert!(
        !named.contains("Phases"),
        "`--phase files` renders one phase it already named: {named:?}"
    );
    let selector = header(Some(&PhaseFilter::Selector(
        PhaseName::Files,
        "module:nvim".to_string(),
    )));
    assert!(
        !selector.contains("Phases"),
        "a selector narrows within the phase it named: {selector:?}"
    );

    let unfiltered = header(None);
    assert!(
        unfiltered.contains("Phases   Files, Post-Scripts"), // space-run-ok: a rendered kv row's own column padding.
        "an unfiltered run names every phase it will print: {unfiltered:?}"
    );
    let owners = header(Some(&PhaseFilter::ModuleOwners));
    assert!(
        owners.contains("Phases   Files, Post-Scripts"), // space-run-ok: a rendered kv row's own column padding.
        "`--phase modules` named no phase, so which ones held work is news: {owners:?}"
    );
}

/// Warnings live in the header, at row depth, so a `--yes` run that renders no
/// preview still shows them.
#[test]
fn header_renders_plan_warnings_at_row_depth() {
    let plan = Plan {
        phases: vec![phase(PhaseName::Files, vec![create("/tmp/one")])],
        warnings: vec!["EDITOR is set before the cfgd source line".to_string()],
    };
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    ApplyRun::new(ctx(RunTitle::Apply), &plan).header(&printer);
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);
    assert!(
        out.contains("\n  ⚠ EDITOR is set before the cfgd source line\n"),
        "warning must render at the header rows' indent: {out:?}"
    );
}

// --- preview ---

#[test]
fn preview_renders_phase_owner_action_and_sorts_profile_first() {
    let plan = plan_of(vec![phase(
        PhaseName::Packages,
        vec![
            module_install("nvim", "brew", "neovim"),
            install("apt", &["sl", "cowsay"]),
        ],
    )]);
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    ApplyRun::new(ctx(RunTitle::Apply), &plan).preview(&printer);
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);

    assert!(
        out.contains("Phase: Packages\n"),
        "phase heading missing: {out:?}"
    );
    assert!(
        out.contains("\n  profile:work\n    - apt install sl, cowsay\n"),
        "profile group shape wrong: {out:?}"
    );
    assert!(
        out.contains("\n  module:nvim\n    - brew install neovim\n"),
        "module group shape wrong: {out:?}"
    );
    let profile_at = out.find("profile:work").unwrap_or(usize::MAX);
    let module_at = out.find("module:nvim").unwrap_or(0);
    assert!(
        profile_at < module_at,
        "profile group must sort first: {out:?}"
    );
}

#[test]
fn preview_renders_only_in_scope_phases_and_never_the_modules_phase() {
    let plan = plan_of(vec![
        phase(
            PhaseName::Modules,
            vec![Action::Module(crate::reconciler::ModuleAction::local(
                "nvim",
                crate::reconciler::ModuleActionKind::Skip {
                    reason: "not for this host".to_string(),
                },
            ))],
        ),
        phase(PhaseName::Packages, vec![install("apt", &["sl"])]),
        phase(PhaseName::Files, vec![create("/tmp/one")]),
    ]);
    let filter = PhaseFilter::Phase(PhaseName::Files);
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    ApplyRun::new(ctx(RunTitle::Plan), &plan)
        .with_filter(Some(&filter))
        .preview(&printer);
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);

    assert!(
        out.contains("Phase: Files"),
        "in-scope phase missing: {out:?}"
    );
    assert!(
        !out.contains("Phase: Packages"),
        "filtered-out phase must not render: {out:?}"
    );
    assert!(
        !out.contains("Modules"),
        "the Modules phase renders no heading: {out:?}"
    );
}

// The preview bullet, the string `align_width` measures and the subject the
// execution renders are ONE derivation (`action_display_subject`). A sourced
// script carries a ` <- <origin>` suffix on its preview line, so an execution
// subject deriving itself independently would both rename the action and pad
// every trailing field in the phase against a column nothing reaches.
#[test]
fn preview_bullet_matches_the_execution_subject_for_a_sourced_script() {
    let body = "echo hello";
    let plan = plan_of(vec![phase(
        PhaseName::PostScripts,
        vec![script_run(body, ScriptPhase::PostApply, "team-config")],
    )]);
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    ApplyRun::new(ctx(RunTitle::Apply), &plan).preview(&printer);
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);

    // The subject `scripts_apply` hands the status renderer, from the parts it
    // holds at execution time.
    let executed =
        crate::reconciler::script_run_subject(body, &ScriptPhase::PostApply, "team-config")
            .to_string();
    assert!(
        executed.ends_with(" <- team-config"),
        "execution subject must keep the preview's provenance suffix: {executed:?}"
    );
    assert!(
        out.contains(&format!("\n    - {executed}\n")),
        "preview bullet must be the execution subject verbatim: {out:?}"
    );
    assert_eq!(
        report_align_width(&plan, None, None, crate::output::theme::ICON_ARROW),
        measure_width(&executed),
        "the alignment column must measure the subject the execution renders"
    );
}

// The condensing half of the same contract: a multi-line body is condensed for
// display, and the condensed form is what all three sites use — measuring the
// raw body would pad the phase against a width no line reaches, and a preview
// bullet naming the raw body would embed a newline.
#[test]
fn preview_bullet_matches_the_execution_subject_for_a_condensed_script() {
    // Long enough that condensing the WHOLE plan line — subject marker, body
    // and suffix as one string — truncates the suffix away.
    let body = format!("echo {}", "very-long-argument ".repeat(6));
    let plan = plan_of(vec![phase(
        PhaseName::PreScripts,
        vec![script_run(&body, ScriptPhase::PreApply, "team-config")],
    )]);
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    ApplyRun::new(ctx(RunTitle::Apply), &plan).preview(&printer);
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);

    let executed =
        crate::reconciler::script_run_subject(&body, &ScriptPhase::PreApply, "team-config")
            .to_string();
    assert!(
        executed.contains('\u{2026}') && crate::output::measure_width(&executed) < body.len(),
        "execution subject must be condensed: {executed:?}"
    );
    assert!(
        executed.ends_with(" <- team-config"),
        "condensing must not truncate away the provenance suffix: {executed:?}"
    );
    assert!(
        out.contains(&format!("\n    - {executed}\n")),
        "preview bullet must be the condensed execution subject verbatim: {out:?}"
    );
    assert_eq!(
        report_align_width(&plan, None, None, crate::output::theme::ICON_ARROW),
        measure_width(&executed),
        "the alignment column must measure the condensed subject"
    );
}

/// A planned script's marker (`run PostApply script:`) carries the same
/// `Role::Accent` styling in the preview tree that `StatusBuilder::marker`
/// gives it once the script actually runs — the two must read as the same
/// kind of thing before and after execution, not plain text in the preview
/// and styled only once the run starts.
#[test]
#[serial_test::serial]
fn preview_bullet_styles_a_scripts_marker() {
    use crate::output::{Role, Theme};

    let body = "echo hello";
    let plan = plan_of(vec![phase(
        PhaseName::PostScripts,
        vec![script_run(body, ScriptPhase::PostApply, "local")],
    )]);
    let theme = Theme::from_preset("dracula").with_colors(true);
    let (printer, buf) = Printer::for_test_with_theme_colored(theme.clone(), Verbosity::Normal);
    ApplyRun::new(ctx(RunTitle::Apply), &plan).preview(&printer);
    drop(printer);
    // long-line-ok: a hatch is read off its own line, so it cannot wrap
    // raw-capture-ok: asserting the marker's exact styled run reaches the renderer unrestyled — captured_text would strip the ANSI this test exists to check
    let raw = buf.lock().unwrap_or_else(|e| e.into_inner()).clone();

    let (_, accent) = crate::output::renderer::role_glyph(&theme, Role::Accent);
    let styled_marker = accent.apply_to("run postApply script:").to_string();
    assert!(
        // doc-comment-ok: the haystack is a styled span in captured output
        raw.contains(&styled_marker),
        "the marker must carry Role::Accent styling: {raw:?}"
    );
    // The body itself stays unstyled — only the marker is coloured.
    assert!(
        !raw.contains(&accent.apply_to(body).to_string()),
        "the script body must not be styled like the marker: {raw:?}"
    );

    let plain = crate::output::strip_ansi(&raw);
    assert!(
        plain.contains("run postApply script: echo hello"),
        "the stripped text must match the execution subject: {plain:?}"
    );
}

/// One styling for a withheld action row, whichever tree draws it.
///
/// The plan lists an action the host has already refused and the apply settles
/// the same one a beat later; when the plan dimmed the subject and brightened
/// the reason while the apply did the reverse, a viewer flipping between the
/// two frames read a change that never happened. Both settle through
/// `SectionGuard::action_status` now, so the bytes match.
#[test]
#[serial_test::serial]
fn both_trees_paint_a_withheld_row_with_the_same_bytes() {
    use crate::output::{Role, Theme};

    let subject = "publish 3 vars to the live session";
    let reason = crate::NO_SESSION_MANAGER;
    let theme = Theme::from_preset("dracula").with_colors(true);

    let line = |render: &dyn Fn(&Printer)| -> String {
        let (printer, buf) = Printer::for_test_with_theme_colored(theme.clone(), Verbosity::Normal);
        render(&printer);
        drop(printer);
        // long-line-ok: a hatch is read off its own line, so it cannot wrap
        // raw-capture-ok: the claim IS that the two renders carry the same escapes — captured_text would strip exactly what is being compared
        buf.lock().unwrap_or_else(|e| e.into_inner()).clone()
    };

    // The plan tree's arm, reached the way `render_plan_tree` reaches it.
    let planned = line(&|printer| {
        let section = printer.section_phase(&PhaseName::Bootstrap.section_label());
        let owner = section.section_owner(&OwnerLabel::new("cfgd", "env"));
        owner.action_status(Role::Skipped, subject).detail(reason);
    });
    // The apply tree's arm: the outcome `settle_action` records for the same
    // action, through the writer that commits every settled line.
    let settled = line(&|printer| {
        let section = printer.section_phase(&PhaseName::Bootstrap.section_label());
        let owner = section.section_owner(&OwnerLabel::new("cfgd", "env"));
        super::super::apply::emit_action_line(
            printer,
            &owner,
            &super::super::apply::ActionOutcome::for_test_settled(subject, Role::Skipped, reason),
        );
    });

    assert_eq!(
        planned, settled,
        "the plan tree and the apply tree must paint a withheld row identically"
    );
    // Anti-vacuity: the row really is styled, and the emphasis really is
    // subject-dim / reason-bright rather than two unstyled strings matching.
    let muted_subject = theme.muted.apply_to(subject).to_string();
    assert!(
        planned.contains(&muted_subject),
        "a withheld subject keeps its dim role style: {planned:?}"
    );
    assert!(
        !planned.contains(&theme.muted.apply_to(reason).to_string()),
        "a withheld row's reason is the information on it, and renders bright: {planned:?}"
    );
}

/// A deploy row enumerates every file it writes as its own child row, in
/// manifest order, target then resolved method. The plan preview tree and the
/// settled apply tree paint those child rows byte-for-byte identical, at the
/// SAME report column their parent's own trailer would have landed at, one
/// depth below it. `deploy_file_children` is the ONE producer both trees
/// read, so a future action changing what a deploy writes trips this walk
/// before either tree can disagree about it. The one-file `deploy 1 file`
/// ruling — no inline shorthand even for a single file — is a separate
/// fixture, [`a_one_file_deploy_still_enumerates_its_single_child`].
#[test]
fn a_deploy_row_enumerates_every_file_with_its_method_at_the_reports_column() {
    let home = PathBuf::from("/home/u");
    let file = |name: &str, strategy: Option<FileStrategy>| crate::modules::ResolvedFile {
        source: PathBuf::from("/src").join(name),
        target: home.join(".config/app").join(name),
        is_git_source: false,
        strategy,
        encryption: None,
        permissions: None,
        patch: None,
    };
    let deploy = Action::Module(crate::reconciler::ModuleAction::local(
        "app",
        crate::reconciler::ModuleActionKind::DeployFiles {
            files: vec![
                file("a.conf", None),
                file("b.conf", Some(FileStrategy::Copy)),
            ],
            declared_total: 2,
        },
    ));
    // A far longer sibling in the SAME report, so the column the deploy row's
    // children pad to is one the deploy row's own six-character subject
    // would never have produced.
    let plan = plan_of(vec![phase(
        PhaseName::Bootstrap,
        vec![deploy, install("apt", &["a-very-long-package-name-indeed"])],
    )]);
    let width = report_align_width(&plan, None, None, crate::output::theme::ICON_ARROW);
    let deploy = plan.phases[0]
        .actions()
        .find(|a| {
            matches!(
                a,
                Action::Module(crate::reconciler::ModuleAction {
                    kind: crate::reconciler::ModuleActionKind::DeployFiles { .. },
                    ..
                })
            )
        })
        .expect("the phase holds the deploy action");
    let subject =
        super::action_display_subject_within(deploy, None, crate::output::theme::ICON_ARROW)
            .body
            .clone();
    assert_eq!(
        subject, "deploy 2 files",
        "a two-file deploy states a count"
    );

    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    render_plan_tree(&plan, None, &printer);
    drop(printer);
    let previewed = crate::test_helpers::captured_text(&buf);

    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    {
        let _column = printer.report_column(width);
        let phase_section = printer.section_phase(&PhaseName::Bootstrap.section_label());
        let owner = phase_section.section_owner(&OwnerLabel::new("module", "app"));
        owner.live_column(width);
        super::super::apply::emit_action_line(
            &printer,
            &owner,
            &super::super::apply::ActionOutcome::for_test_with_children(
                &subject,
                std::time::Duration::from_millis(50),
                super::super::format::deploy_file_children(deploy)
                    .expect("a DeployFiles action always enumerates its children"),
            ),
        );
    }
    drop(printer);
    let settled = crate::test_helpers::captured_text(&buf);

    for target in ["a.conf", "b.conf"] {
        let previewed_row = previewed
            .lines()
            .find(|l| l.contains(&format!("app/{target}")))
            .unwrap_or_else(|| panic!("the plan tree enumerates {target}:\n{previewed}"));
        let settled_row = settled
            .lines()
            .find(|l| l.contains(&format!("app/{target}")))
            .unwrap_or_else(|| panic!("the apply tree enumerates {target}:\n{settled}"));
        assert_eq!(
            previewed_row, settled_row,
            "the two trees paint {target}'s child row identically"
        );
        assert!(
            !is_row_head(previewed_row),
            "a child row carries no glyph or bullet of its own: {previewed_row:?}"
        );
    }
    let a_row = previewed
        .lines()
        .find(|l| l.contains("app/a.conf"))
        .expect("checked above");
    let b_row = previewed
        .lines()
        .find(|l| l.contains("app/b.conf"))
        .expect("checked above");
    assert!(
        a_row.trim_end().ends_with("— symlink"),
        "a file with no declared strategy defaults to symlink: {a_row:?}"
    );
    assert!(
        b_row.trim_end().ends_with("— copy"),
        "a file's own resolved strategy names its method: {b_row:?}"
    );
    // The trailing method lands at the report's one claimed column, exactly
    // where the parent row's own `— detail`/`(time)` would have — one
    // depth of extra indent traded for the glyph column a child never opens.
    let dash_at = |line: &str| {
        crate::output::measure_width(line.split_once(" — ").map_or("", |(head, _)| head))
    };
    assert_eq!(
        dash_at(a_row),
        crate::output::printer::ACTION_ROW_DEPTH * 2
            + crate::output::renderer::status::GLYPH_PREFIX_WIDTH
            + width,
        "a child row's method lands where its parent's own trailer would, at \
         the report's claimed column:\n{previewed}"
    );
    assert_eq!(
        dash_at(a_row),
        dash_at(b_row),
        "every child row of the same deploy shares one column:\n{previewed}"
    );
}

/// Every deploy enumerates, even a module that writes a single file —
/// `deploy 1 file` plus its one child row, never an inline
/// `deploy ~/.config/app/a.conf` shorthand that skips the child entirely.
#[test]
fn a_one_file_deploy_still_enumerates_its_single_child() {
    let deploy = Action::Module(crate::reconciler::ModuleAction::local(
        "app",
        crate::reconciler::ModuleActionKind::DeployFiles {
            files: vec![crate::modules::ResolvedFile {
                source: PathBuf::from("/src/a.conf"),
                target: PathBuf::from("/home/u/.config/app/a.conf"),
                is_git_source: false,
                strategy: None,
                encryption: None,
                permissions: None,
                patch: None,
            }],
            declared_total: 1,
        },
    ));
    let subject =
        super::action_display_subject_within(&deploy, None, crate::output::theme::ICON_ARROW)
            .body
            .clone();
    assert_eq!(
        subject, "deploy 1 file",
        "a one-file deploy still states a count, never the bare target"
    );

    let plan = plan_of(vec![phase(PhaseName::Bootstrap, vec![deploy])]);
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    render_plan_tree(&plan, None, &printer);
    drop(printer);
    let shown = crate::test_helpers::captured_text(&buf);

    assert!(
        shown.contains("- deploy 1 file"),
        "no inline single-file shorthand replaces the count subject:\n{shown}"
    );
    let child = shown
        .lines()
        .find(|l| l.contains("a.conf"))
        .unwrap_or_else(|| panic!("the single file still enumerates as a child row:\n{shown}"));
    assert!(
        !is_row_head(child),
        "the single child carries no glyph or bullet of its own: {child:?}"
    );
    assert!(
        child.trim_end().ends_with("— symlink"),
        "the single child names its resolved method: {child:?}"
    );
}

/// The narrow-terminal case `report_align_width` has to survive: a files-only
/// plan (no long package-install sibling to accidentally set the claim) with
/// one deploy child whose target is far too long for the line budget. Folding
/// every child's effective width into the claim does not mean dragging the
/// claim out to fit ANY child: an over-budget target is excluded from the
/// claim (it word-wraps like an over-wide subject already does, through the
/// same `push_line` machinery every row shares), and that must not cost the
/// report's other rows their shared column.
#[test]
fn a_deploy_child_too_long_for_the_line_budget_glues_without_costing_the_report_its_column() {
    let home = PathBuf::from("/home/u");
    let file = |module: &str, name: &str| crate::modules::ResolvedFile {
        source: PathBuf::from("/src").join(name),
        target: home.join(".config").join(module).join(name),
        is_git_source: false,
        strategy: None,
        encryption: None,
        permissions: None,
        patch: None,
    };
    let short = Action::Module(crate::reconciler::ModuleAction::local(
        "app",
        crate::reconciler::ModuleActionKind::DeployFiles {
            files: vec![file("app", "a.conf")],
            declared_total: 1,
        },
    ));
    let long_name = "an-extremely-long-configuration-file-name-that-cannot-fit-on-one-narrow-terminal-line.conf";
    let long = Action::Module(crate::reconciler::ModuleAction::local(
        "wide",
        crate::reconciler::ModuleActionKind::DeployFiles {
            files: vec![file("wide", long_name)],
            declared_total: 1,
        },
    ));
    let plan = plan_of(vec![phase(PhaseName::Files, vec![short, long])]);
    let (printer, screen) = Printer::for_test_live_terminal(40, 80);
    let budget = report_subject_budget(&plan, None, &printer);
    let width = report_align_width(&plan, None, budget, crate::output::theme::ICON_ARROW);
    render_plan_tree(&plan, None, &printer);
    drop(printer);
    let shown = screen.contents();

    // The over-long target is excluded from widening the claim: the claim
    // stays far short of what fitting it would require.
    assert!(
        width < crate::output::measure_width(long_name),
        "the claim must not widen to fit an over-budget child (width={width}):\n{shown}"
    );

    // The short child still lands at the SAME claimed column despite the
    // over-long sibling sharing the report.
    let short_row = shown
        .lines()
        .find(|l| l.contains("a.conf") && l.contains(" — "))
        .expect("the short deploy child renders");
    assert!(
        !is_row_head(short_row),
        "a child row carries no glyph: {short_row:?}"
    );
    let short_indent = short_row.len() - short_row.trim_start().len();
    let short_at = crate::output::measure_width(short_row.split_once(" — ").map_or("", |(h, _)| h));
    assert_eq!(
        short_at,
        short_indent + width - crate::output::renderer::status::CHILD_ROW_INDENT_DELTA,
        "the short child keeps the claimed column despite its over-long sibling:\n{shown}"
    );

    // The over-long child still renders in full rather than vanishing: too
    // wide for the claim, it word-wraps like an over-wide subject already
    // does, each continuation hanging under the same indent as its own first
    // physical line — so the full name survives once that indent is folded
    // out of the join.
    let hang = " ".repeat(short_indent);
    let joined = shown.replace(&format!("\n{hang}"), "");
    assert!(
        joined.contains(long_name),
        "the over-long child still renders in full, wrapping rather than vanishing:\n{shown}"
    );
}

// --- execute ---

#[test]
fn execute_skips_the_preview_when_confirmation_is_skipped() {
    let plan = plan_of(vec![phase(PhaseName::Files, vec![create("/tmp/one")])]);
    let run = ApplyRun::new(ctx(RunTitle::Apply), &plan);
    let mut exec = StubExecutor::new(apply_result(1, 0, ApplyStatus::Success, 1));
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    let disposition = run.execute(&printer, Confirm::Skip, &mut exec).unwrap();
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);

    assert!(matches!(disposition, RunDisposition::Applied { .. }));
    assert_eq!(exec.calls, 1);
    assert!(
        !out.contains("Phase: Files"),
        "a run that confirms nothing renders no preview: {out:?}"
    );
    assert!(
        out.contains("Actions  1 planned"),
        "the header still states the count: {out:?}"
    );
    assert!(
        out.contains("Apply complete — 1 action succeeded"),
        "rollup missing: {out:?}"
    );
}

#[test]
fn execute_previews_then_prompts_and_a_declined_prompt_runs_nothing() {
    let plan = plan_of(vec![phase(PhaseName::Files, vec![create("/tmp/one")])]);
    let run = ApplyRun::new(ctx(RunTitle::Apply), &plan);
    let mut exec = StubExecutor::new(apply_result(1, 0, ApplyStatus::Success, 1));
    let (printer, buf) = Printer::for_test_with_prompt_responses_at(
        vec![PromptAnswer::Confirm(false)],
        Verbosity::Normal,
    );
    let disposition = run
        .execute(&printer, Confirm::Ask("Apply these changes?"), &mut exec)
        .unwrap();
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);

    assert!(matches!(disposition, RunDisposition::Declined));
    assert_eq!(exec.calls, 0, "a declined run must execute nothing");
    assert!(
        out.contains("Phase: Files"),
        "the confirmation gate renders the preview: {out:?}"
    );
    assert!(
        !out.contains("Apply complete"),
        "a declined run has no rollup: {out:?}"
    );
}

/// No terminal is not an answer: the run executes nothing, and says nobody
/// declined it.
#[test]
fn execute_with_nobody_to_ask_runs_nothing() {
    let plan = plan_of(vec![phase(PhaseName::Files, vec![create("/tmp/one")])]);
    let run = ApplyRun::new(ctx(RunTitle::Apply), &plan);
    let mut exec = StubExecutor::new(apply_result(1, 0, ApplyStatus::Success, 1));
    let (printer, _buf) = Printer::for_test_at(Verbosity::Normal);
    let disposition = run
        .execute(&printer, Confirm::Ask("Apply these changes?"), &mut exec)
        .unwrap();
    assert_eq!(exec.calls, 0);
    assert!(matches!(disposition, RunDisposition::NobodyToAsk));
}

#[test]
fn execute_on_a_preview_only_run_renders_the_tree_and_executes_nothing() {
    let plan = plan_of(vec![phase(PhaseName::Files, vec![create("/tmp/one")])]);
    let run = ApplyRun::new(ctx(RunTitle::Plan), &plan).preview_only();
    let mut exec = StubExecutor::new(apply_result(1, 0, ApplyStatus::Success, 1));
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    let disposition = run.execute(&printer, Confirm::Skip, &mut exec).unwrap();
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);

    assert!(matches!(disposition, RunDisposition::Previewed));
    assert_eq!(exec.calls, 0);
    assert!(out.contains("Phase: Files"), "preview missing: {out:?}");
    assert!(
        !out.contains("Apply complete") && !out.contains("Plan complete"),
        "a preview-only run has no rollup: {out:?}"
    );
}

/// Refuses in `begin`, or records in `apply` how many snapshots were already
/// taken and then ends on an error when `fail` is set.
struct OrderExecutor<'a> {
    refuse: bool,
    fail: bool,
    store: &'a crate::state::StateStore,
    snapshots_at_apply: Option<usize>,
}

impl RunExecutor for OrderExecutor<'_> {
    fn begin(&mut self) -> Result<()> {
        if self.refuse {
            return Err(crate::errors::CfgdError::Io(std::io::Error::other("held")));
        }
        Ok(())
    }

    fn module_checkouts(&self) -> crate::reconciler::ModuleCheckouts<'_> {
        crate::reconciler::ModuleCheckouts::NotOwned
    }

    fn apply(&mut self, _plan: &Plan, _printer: &Printer) -> Result<ApplyResult> {
        self.snapshots_at_apply = Some(self.store.backup_runs("notes").unwrap().len());
        if self.fail {
            return Err(crate::errors::CfgdError::Io(std::io::Error::other("broke")));
        }
        let mut result = apply_result(1, 0, ApplyStatus::Success, 1);
        result.apply_id = self
            .store
            .record_apply("work", "hash", ApplyStatus::Success, None)?;
        Ok(result)
    }
}

#[test]
fn execute_takes_its_backups_between_begin_and_the_apply() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("notes.md");
    std::fs::write(&source, "yours").unwrap();
    let spec = |source: &std::path::Path| -> crate::config::BackupSpec {
        serde_yaml::from_str(&format!(
            "name: notes\nsource: {}\n",
            crate::to_posix_string(source)
        ))
        .unwrap()
    };
    let present = spec(&source);
    let missing = spec(&tmp.path().join("gone.md"));
    let plan = plan_of(vec![phase(PhaseName::Files, vec![create("/tmp/one")])]);

    for (case, spec, refuse, runs, status) in [
        ("held", &present, true, None, None),
        (
            "clean",
            &present,
            false,
            Some(1),
            Some(ApplyStatus::Success),
        ),
        (
            "failed",
            &missing,
            false,
            Some(1),
            Some(ApplyStatus::Partial),
        ),
    ] {
        let store = crate::state::StateStore::open_in_memory().unwrap();
        let state_dir = tmp.path().join(case);
        let units =
            vec![crate::backup::BackupUnit::new(spec, tmp.path(), "work", &state_dir).unwrap()];
        let mut exec = OrderExecutor {
            refuse,
            fail: false,
            store: &store,
            snapshots_at_apply: None,
        };
        let (printer, _buf) = Printer::for_test_at(Verbosity::Normal);
        let ran = ApplyRun::new(ctx(RunTitle::Apply), &plan)
            .with_pending_backups(&units, &store)
            .execute(&printer, Confirm::Skip, &mut exec);

        assert_eq!(exec.snapshots_at_apply, runs, "{case}");
        let returned = ran.ok().map(|disposition| match disposition {
            RunDisposition::Applied { result, tally, .. } => {
                assert_eq!(tally.status, result.status, "{case}");
                result.status
            }
            _ => panic!("{case}: the run neither applied nor failed"),
        });
        assert_eq!(returned, status, "{case}");
        assert_eq!(
            store.last_apply().unwrap().map(|row| row.status),
            status,
            "{case}: the history row"
        );
        assert_eq!(
            store.backup_runs("notes").unwrap().len(),
            runs.unwrap_or(0),
            "{case}: a run refused at `begin` takes no snapshot"
        );
    }
}

#[test]
fn an_apply_that_errs_hands_back_the_backups_it_took() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("notes.md");
    std::fs::write(&source, "yours").unwrap();
    let spec: crate::config::BackupSpec = serde_yaml::from_str(&format!(
        "name: notes\nsource: {}\n",
        crate::to_posix_string(&source)
    ))
    .unwrap();
    let state_dir = tmp.path().join("state");
    let units =
        vec![crate::backup::BackupUnit::new(&spec, tmp.path(), "work", &state_dir).unwrap()];
    let plan = plan_of(vec![phase(PhaseName::Files, vec![create("/tmp/one")])]);
    let store = crate::state::StateStore::open_in_memory().unwrap();
    let mut exec = OrderExecutor {
        refuse: false,
        fail: true,
        store: &store,
        snapshots_at_apply: None,
    };
    let (printer, _buf) = Printer::for_test_at(Verbosity::Normal);

    let ran = ApplyRun::new(ctx(RunTitle::Apply), &plan)
        .with_pending_backups(&units, &store)
        .execute(&printer, Confirm::Skip, &mut exec)
        .unwrap();

    let RunDisposition::ApplyFailed { error, backups } = ran else {
        panic!("the executor's error was not handed back");
    };
    assert!(error.to_string().contains("broke"), "{error}");
    assert_eq!(backups.len(), 1);
    assert!(backups[0].record.is_some());
}

/// A `StubExecutor` whose run owns a module cache holding one clone nothing
/// reads, last touched before [`crate::modules::IN_USE_WINDOW`].
struct SweepingExecutor {
    stub: StubExecutor,
    state: crate::state::StateStore,
    config: tempfile::TempDir,
    cache: tempfile::TempDir,
    clone: PathBuf,
}

impl SweepingExecutor {
    fn new(result: ApplyResult) -> Self {
        let cache = tempfile::tempdir().unwrap();
        let clone = crate::modules::git_cache_dir(cache.path(), "https://example.invalid/old.git");
        std::fs::create_dir_all(&clone).unwrap();
        std::fs::write(clone.join("module.yaml"), "x").unwrap();
        crate::test_helpers::set_dir_modified(
            &clone,
            std::time::SystemTime::now() - crate::modules::IN_USE_WINDOW * 2,
        );
        Self {
            stub: StubExecutor::new(result),
            state: crate::state::StateStore::open_in_memory().unwrap(),
            config: tempfile::tempdir().unwrap(),
            cache,
            clone,
        }
    }
}

impl RunExecutor for SweepingExecutor {
    fn module_checkouts(&self) -> crate::reconciler::ModuleCheckouts<'_> {
        crate::reconciler::ModuleCheckouts::Sweep(crate::reconciler::ModuleCache {
            state: &self.state,
            config_dir: self.config.path(),
            root: self.cache.path(),
            modules: &[],
            registries: &[],
        })
    }

    fn apply(&mut self, plan: &Plan, printer: &Printer) -> Result<ApplyResult> {
        self.stub.apply(plan, printer)
    }
}

/// The sweep is part of `execute` and of `ApplyRun::converged`, so no caller
/// can apply a plan and skip it: a run in which every action succeeded removes
/// the clone nothing reads, and so does a run that found nothing to do, whose
/// header renders through the same call.
#[test]
fn an_executed_apply_with_no_failure_sweeps_the_module_cache() {
    let plan = plan_of(vec![phase(PhaseName::Files, vec![create("/tmp/one")])]);
    let mut exec = SweepingExecutor::new(apply_result(1, 0, ApplyStatus::Success, 1));
    let (printer, _buf) = Printer::for_test_at(Verbosity::Normal);
    let disposition = ApplyRun::new(ctx(RunTitle::Apply), &plan)
        .execute(&printer, Confirm::Skip, &mut exec)
        .unwrap();
    assert!(matches!(disposition, RunDisposition::Applied { .. }));
    assert!(
        !exec.clone.exists(),
        "an applied run sweeps the clone nothing reads"
    );

    let empty = plan_of(vec![]);
    let converged = SweepingExecutor::new(apply_result(0, 0, ApplyStatus::Success, 0));
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    ApplyRun::new(ctx(RunTitle::Apply), &empty).converged(&printer, &converged);
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);
    assert!(
        out.contains("Profile") && out.contains("work"),
        "the converged run renders its header: {out:?}"
    );
    assert!(
        !converged.clone.exists(),
        "a run with nothing to do sweeps it too"
    );
}

/// A run that failed an action, was aborted, only previewed or was declined
/// removes nothing, so a retry finds every checkout it was reading.
#[test]
fn a_failed_aborted_previewed_or_declined_run_sweeps_nothing() {
    let plan = plan_of(vec![phase(PhaseName::Files, vec![create("/tmp/one")])]);
    let mut aborted = apply_result(0, 0, ApplyStatus::Aborted, 1);
    aborted.aborted = Some(130);
    for (case, result) in [
        ("failed", apply_result(0, 1, ApplyStatus::Failed, 1)),
        ("aborted", aborted),
    ] {
        let mut exec = SweepingExecutor::new(result);
        let (printer, _buf) = Printer::for_test_at(Verbosity::Normal);
        ApplyRun::new(ctx(RunTitle::Apply), &plan)
            .execute(&printer, Confirm::Skip, &mut exec)
            .unwrap();
        assert_eq!(exec.stub.calls, 1, "{case}");
        assert!(exec.clone.is_dir(), "a {case} run keeps the clone");
    }

    let mut exec = SweepingExecutor::new(apply_result(1, 0, ApplyStatus::Success, 1));
    let (printer, _buf) = Printer::for_test_at(Verbosity::Normal);
    let previewed = ApplyRun::new(ctx(RunTitle::Plan), &plan)
        .preview_only()
        .execute(&printer, Confirm::Skip, &mut exec)
        .unwrap();
    assert!(matches!(previewed, RunDisposition::Previewed));
    assert!(exec.clone.is_dir(), "a preview keeps the clone");

    let mut exec = SweepingExecutor::new(apply_result(1, 0, ApplyStatus::Success, 1));
    let (printer, _buf) = Printer::for_test_with_prompt_responses_at(
        vec![PromptAnswer::Confirm(false)],
        Verbosity::Normal,
    );
    let declined = ApplyRun::new(ctx(RunTitle::Apply), &plan)
        .execute(&printer, Confirm::Ask("Apply these changes?"), &mut exec)
        .unwrap();
    assert!(matches!(declined, RunDisposition::Declined));
    assert!(exec.clone.is_dir(), "a declined run keeps the clone");
}

/// The `plan: None` arm: a backups run with no units has nothing to do, and no
/// plan is synthesized to give it a verdict.
#[test]
fn a_backups_run_with_no_units_does_nothing() {
    let store = crate::state::StateStore::open_in_memory().unwrap();
    let units: Vec<crate::backup::BackupUnit<'_>> = Vec::new();
    let run = ApplyRun::backups(ctx(RunTitle::Backup), &units, &store);
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    let (status, _reports) = run.execute_backups(&printer).unwrap();
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);

    assert_eq!(status, ApplyStatus::Success);
    assert!(
        !out.contains(BACKUPS_PHASE_LABEL),
        "no units, no pseudo-phase: {out:?}"
    );
    assert!(
        !out.contains("planned"),
        "no units, no Actions row: {out:?}"
    );
}

/// `execute` on a `backups()` run has no plan action to run, but it is not a
/// run that did nothing — its disposition has to say which.
#[test]
fn execute_on_a_backups_run_reports_the_work_it_did() {
    let store = crate::state::StateStore::open_in_memory().unwrap();
    let units: Vec<crate::backup::BackupUnit<'_>> = Vec::new();
    let run = ApplyRun::backups(ctx(RunTitle::Backup), &units, &store);
    let (printer, _buf) = Printer::for_test_at(Verbosity::Normal);
    let mut exec = StubExecutor::new(apply_result(9, 0, ApplyStatus::Success, 9));
    let disposition = run.execute(&printer, Confirm::Skip, &mut exec).unwrap();
    drop(printer);

    assert!(
        matches!(
            disposition,
            RunDisposition::BackupsApplied {
                status: ApplyStatus::Success,
                ..
            }
        ),
        "a backups run that executed must not report NothingToDo"
    );
    assert_eq!(exec.calls, 0, "a backups run runs no plan action");
}

// --- pseudo-phase ---

#[test]
fn pseudo_phase_renders_the_same_phase_heading_treatment_as_a_real_phase() {
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    {
        let phase = pseudo_phase(&printer, BACKUPS_PHASE_LABEL);
        let group = phase.owner(&Owner::backup("docs"), 20);
        group.status_simple(Role::Ok, "snapshot notes.txt");
    }
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);

    assert!(
        out.starts_with("Phase: Backups\n"),
        "a pseudo-phase heading renders through PhaseLabel, exactly like a \
         planned reconciler phase: {out:?}"
    );
    assert!(
        out.contains("\n  backup:docs\n    ✓ snapshot notes.txt\n"),
        "owner group shape wrong: {out:?}"
    );
}

/// The run's only phase renders no phase row: the owner group opens at the
/// run's own depth, exactly where `backup restore` already puts it, so the two
/// verbs of one command no longer show one owner group at two depths.
#[test]
fn sole_phase_renders_its_owner_groups_at_the_run_depth() {
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    {
        let phase = sole_phase(&printer);
        let group = phase.owner(&Owner::backup("docs"), 20);
        group.status_simple(Role::Ok, "snapshot notes.txt");
    }
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);

    assert!(
        !out.contains("Phase:"),
        "no phase row on a sole phase: {out:?}"
    );
    assert!(
        out.starts_with("backup:docs\n  ✓ snapshot notes.txt\n"),
        "owner group opens at the run depth: {out:?}"
    );
}

/// The raw constants stay bare names, not pre-formatted headings — `PhaseLabel`
/// is what adds the `Phase: ` prefix at render time (see the test above), so a
/// constant that baked the prefix in would double it.
#[test]
fn hooks_and_backups_labels_are_distinct_bare_names() {
    assert_eq!(HOOKS_PHASE_LABEL, "Drift Hooks");
    assert_eq!(BACKUPS_PHASE_LABEL, "Backups");
    assert_eq!(CHANGE_HOOKS_PHASE_LABEL, "Change Hooks");
    for label in [
        HOOKS_PHASE_LABEL,
        BACKUPS_PHASE_LABEL,
        CHANGE_HOOKS_PHASE_LABEL,
    ] {
        assert!(
            !label.starts_with("Phase: "),
            "{label} must be the bare name PhaseLabel::new(...) takes, not a \
             pre-formatted heading"
        );
    }
}

#[test]
fn phase_coverage_decides_only_whether_the_modules_phase_is_walked() {
    // The one axis on which the payload's walk and the tree's differ. Every
    // other phase, group and action is yielded identically, which is what lets
    // both surfaces share this function instead of filtering twice.
    let skip = Action::Module(crate::reconciler::ModuleAction::local(
        "wsl-tools",
        crate::reconciler::ModuleActionKind::Skip {
            reason: "platform not matched (requires: windows)".to_string(),
        },
    ));
    let plan = plan_of(vec![
        phase(PhaseName::Modules, vec![skip]),
        phase(PhaseName::Packages, vec![install("brew", &["rg"])]),
    ]);

    let walked = |coverage| {
        in_scope_tree(&plan, None, coverage)
            .into_iter()
            .map(|(p, _)| p.name.display_name())
            .collect::<Vec<_>>()
    };
    assert_eq!(walked(PhaseCoverage::Complete), vec!["Modules", "Packages"]);
    assert_eq!(walked(PhaseCoverage::Rendered), vec!["Packages"]);
}

// --- composed sources ---

fn declared_source(name: &str, profile: Option<&str>) -> crate::config::SourceSpec {
    crate::config::SourceSpec {
        name: name.to_string(),
        origin: crate::config::OriginSpec {
            origin_type: crate::config::OriginType::Git,
            url: format!("https://example.test/{name}.git"),
            branch: "main".to_string(),
            auth: None,
            ssh_strict_host_key_checking: Default::default(),
        },
        subscription: crate::config::SubscriptionSpec {
            profile: profile.map(str::to_string),
            ..Default::default()
        },
        sync: Default::default(),
    }
}

/// A source nobody has fetched contributes no layer, and read paths compose
/// from the cache alone — so a row derived from the composition would drop it
/// and the header would answer a question nobody asked it.
#[test]
fn composed_sources_name_every_declared_subscription() {
    let sources = ComposedSource::from_declared(&[
        declared_source("team", Some("team")),
        declared_source("infra", None),
    ]);
    assert_eq!(
        sources,
        vec![
            ComposedSource {
                name: "team".to_string(),
                profile: Some("team".to_string()),
            },
            ComposedSource {
                name: "infra".to_string(),
                profile: None,
            },
        ],
        "the declared subscriptions, whether or not either has ever been fetched"
    );
}

#[test]
fn header_names_the_sources_a_run_composed() {
    let plan = plan_of(vec![phase(PhaseName::Files, vec![create("/tmp/one")])]);
    let sources = ComposedSource::from_declared(&[
        declared_source("team", Some("team")),
        declared_source("infra", None),
    ]);
    let run = ApplyRun::new(
        RunContext {
            title: RunTitle::Apply,
            config_path: None,
            profile: Some("work"),
            profile_reason: None,
            sources: &sources,
            modules: &[],
            profile_inherits: &[],
            trigger: None,
            subject: None,
            unit_source: None,
        },
        &plan,
    );
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    run.header(&printer);
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);
    assert!(
        out.contains("Sources  team (profile team), infra"),
        "sources row missing: {out:?}"
    );
    let sources_at = out.find("Sources").expect("sources row");
    let profile_at = out.find("Profile").expect("profile row");
    assert!(
        sources_at < profile_at,
        "the header reads outward-in: where the config came from, then what it resolved to: {out:?}"
    );
}

#[test]
fn header_omits_the_sources_row_when_nothing_composed() {
    let plan = plan_of(vec![phase(PhaseName::Files, vec![create("/tmp/one")])]);
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    ApplyRun::new(ctx(RunTitle::Apply), &plan).header(&printer);
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);
    assert!(
        !out.contains("Sources"),
        "a purely local run must not claim a source: {out:?}"
    );
}

/// A count an action produces is the row's DETAIL on the plan tree too, so
/// the preview bullet and the apply's status row state one fact in one slot.
/// `deploy a, b (6 files)` baked the count into its subject while the env
/// write beside it said `— 3 vars, 3 aliases`; both now read the ONE producer.
/// The deploy here writes two of five declared files, the one deploy shape
/// that produces a count: a full deploy's subject already gives its total,
/// its own subject the count of files it writes, never their names — those
/// enumerate as child rows beneath it instead.
#[test]
fn the_plan_tree_hangs_a_produced_count_off_the_bullet_not_the_subject() {
    let files: Vec<crate::modules::ResolvedFile> = (0..2)
        .map(|i| crate::modules::ResolvedFile {
            source: PathBuf::from(format!("/cache/mod/f{i}")),
            target: PathBuf::from(format!("/home/u/.f{i}")),
            is_git_source: false,
            strategy: None,
            encryption: None,
            permissions: None,
            patch: None,
        })
        .collect();
    let deploy = Action::Module(crate::reconciler::ModuleAction::local(
        "big",
        crate::reconciler::ModuleActionKind::DeployFiles {
            declared_total: 5,
            files,
        },
    ));
    let env = Action::Env(super::super::types::EnvAction::WriteEnvFile {
        path: PathBuf::from("/home/u/.cfgd.env"),
        content: String::new(),
        vars: 3,
        aliases: 1,
    });
    let plan = plan_of(vec![
        phase(PhaseName::Bootstrap, vec![env]),
        phase(PhaseName::Files, vec![deploy]),
    ]);

    let (printer, cap) = Printer::for_test_doc();
    render_plan_tree(&plan, None, &printer);
    drop(printer);
    // Padding collapsed: a bullet's detail pads out to the report's one column
    // (`every_detail_bearing_row_of_a_report_lands_in_the_reports_one_column`),
    // and the claim here is about which SLOT the count sits in.
    let out = crate::output::strip_ansi(&cap.human())
        .split('\n')
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        out.contains("- deploy 2 files — 3 already deployed"),
        "the count sits after the em-dash, beside the subject: {out}"
    );
    assert!(
        !out.contains("files)"),
        "no subject carries a parenthesised count: {out}"
    );
    assert!(
        out.contains("/home/u/.f0 — symlink") && out.contains("/home/u/.f1 — symlink"),
        "the two files this deploy writes enumerate as child rows beneath it: {out}"
    );
    assert!(
        out.contains("- write /home/u/.cfgd.env — 3 vars, 1 alias"),
        "the env write states its produced counts in the same slot: {out}"
    );
}

/// Every verdict a run can close on, and whether it leaves the reader with
/// something to do. A run that did not converge is the only closing line in
/// the CLI family that ever shipped without one — a drift verdict has
/// `heal_drift_hint`, a refused source `source_failure_next_step`, a mutating
/// verb `success_next_step`, a withheld decision `answer_decisions_hint`, a
/// no-op run `nothing_to_do_verdict` — and the env-file reminder that happened
/// to be on screen is about a different subject.
#[test]
fn every_unfinished_verdict_closes_on_the_one_next_step() {
    const TITLES: &[RunTitle] = RunTitle::ALL;
    let converged = |status: ApplyStatus| RunTally {
        after_plan: Vec::new(),
        succeeded: 2,
        skipped: 0,
        not_attempted: Vec::new(),
        failed: 1,
        planned_total: 3,
        status,
        aborted: None,
    };
    let withheld = RunTally {
        after_plan: Vec::new(),
        succeeded: 0,
        skipped: 0,
        not_attempted: vec!["no session manager".to_string()],
        failed: 0,
        planned_total: 1,
        status: ApplyStatus::Success,
        aborted: None,
    };
    for title in TITLES {
        for tally in [
            converged(ApplyStatus::Partial),
            converged(ApplyStatus::Failed),
            converged(ApplyStatus::Aborted),
            converged(ApplyStatus::InProgress),
            withheld.clone(),
        ] {
            let next = super::run_next_step(&tally, *title).unwrap_or_else(|| {
                panic!(
                    "{:?} on a {title:?} run leaves the reader nothing to do",
                    tally.status
                )
            });
            assert!(
                !next.is_gated(),
                "a non-converged run's instruction is not a tutorial usageHints decides: {next:?}"
            );
            let next = next.text;
            assert!(
                next.contains('`') && next.contains("cfgd "),
                "a closing hint names the command that comes next, in backticks: {next:?}"
            );
            assert!(
                !next.contains("<name>")
                    || matches!(
                        title,
                        RunTitle::Backup
                            | RunTitle::Restore
                            | RunTitle::Rollback
                            | RunTitle::Collect
                    ),
                "only a run over one declared unit has a unit to name: {next:?}"
            );
            // The verdict lines state facts; the instruction is the hint's.
            for (_, subject, detail) in super::rollup_lines(&tally, *title) {
                let line = format!("{subject} {}", detail.unwrap_or_default());
                assert!(
                    !line.contains("rerun") && !line.contains("run `"),
                    "an instruction baked into a verdict line cannot be found by a \
                     sweep over the hint composers: {line:?}"
                );
            }
        }
        // A run that converged has nothing left to say; the surfaces that do
        // (a withheld decision, a written env file) say it themselves.
        assert_eq!(
            super::run_next_step(&converged(ApplyStatus::Success), *title),
            None,
            "a converged {title:?} run must not close on a rerun instruction"
        );
    }
}

#[test]
fn a_failed_run_renders_its_next_step_under_the_verdict() {
    let tally = RunTally {
        after_plan: Vec::new(),
        succeeded: 21,
        skipped: 0,
        not_attempted: Vec::new(),
        failed: 1,
        planned_total: 22,
        status: ApplyStatus::Partial,
        aborted: None,
    };
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    render_run_rollup(&tally, RunTitle::Apply, &printer, None);
    drop(printer);
    let out = crate::test_helpers::captured_text(&buf);
    let hint = out
        .lines()
        .position(|l| l.contains("Fix what failed, then run `cfgd apply` again"))
        .unwrap_or_else(|| panic!("the partial verdict must close on its next step: {out:?}"));
    let failed = out
        .lines()
        .position(|l| l.contains("1 action failed"))
        .expect("the failure count is on screen");
    assert!(
        failed < hint,
        "the instruction follows the counts it is about: {out:?}"
    );
}

/// The columns a rendered action row spends before its subject: the indent
/// and the two-column bullet or glyph.
fn row_prefix_width(line: &str) -> usize {
    line.len() - line.trim_start().len() + 2
}

/// Whether a rendered line OPENS a row: only a head carries the bullet or the
/// role glyph. A wrapped subject's continuation rows hang under the first
/// word of the row they belong to and carry their detail inline, exactly as
/// an unwrapped row too wide for the column does. A deploy's per-file child
/// row also lands its trailing content at the report's column without being
/// a head — it carries neither bullet nor glyph, by design — so this
/// predicate is never a proxy for "lands at the column"; see
/// `row_prefix_width`, which assumes a head's glyph and is wrong for a
/// child's own indent.
fn is_row_head(line: &str) -> bool {
    let trimmed = line.trim_start();
    if trimmed.starts_with("- ") {
        return true;
    }
    // The real openers, off the theme these renders are drawn with: judged on
    // "non-ASCII then a space", a continuation row breaking straight before
    // its ` — <detail>` passed as a head and was asked to pad a column it can
    // never reach.
    let theme = crate::output::Theme::default();
    [
        &theme.icon_ok,
        &theme.icon_warn,
        &theme.icon_fail,
        &theme.icon_pending,
        &theme.icon_running,
        &theme.icon_skipped,
        &theme.icon_info,
    ]
    .into_iter()
    .any(|icon| {
        trimmed
            .strip_prefix(icon.as_str())
            .is_some_and(|rest| rest.starts_with(' '))
    })
}

/// Whether `text` names `token` as a whole word rather than inside a longer
/// one: `fd` is a substring of `fd-find` and `git` of `lazygit`, so a
/// substring test would pass over a row that dropped the shorter name.
fn names_operand(text: &str, token: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric() && c != '-' && c != '.')
        .any(|word| word == token)
}

/// The width of a rendered row's subject alone — the head before ` — `, net
/// of its prefix and of the padding a claim added.
fn row_subject_width(line: &str) -> usize {
    let head = line.split_once(" — ").map_or(line, |(head, _)| head);
    crate::output::measure_width(head.trim_end()).saturating_sub(row_prefix_width(line))
}

/// The hero's own plan shape: three provision rows with the brew edges, two
/// env writes, two package rows past the budget, a six-file deploy
/// under `~/.config/nvim`, a three-file deploy and a `postApply` script at 77
/// columns — every subject shape that can exceed the budget it wraps within,
/// plus a second short env write so the alignment claim is measured over more
/// than one row.
fn hero_plan(home: &std::path::Path) -> Plan {
    let home = home.to_path_buf();
    let provision = |manager: &str, via: &str| {
        Action::Manager(crate::reconciler::ManagerAction::Provision {
            manager: manager.to_string(),
            via: via.to_string(),
            declared: None,
            floor: None,
            batched: Vec::new(),
            // The hero's own edges: both brew-mediated provisions wait on brew.
            depends_on: if via == "brew" {
                vec![crate::reconciler::ManagerAction::provision_node("brew")]
            } else {
                Vec::new()
            },
        })
    };
    let file = |name: &str| crate::modules::ResolvedFile {
        source: PathBuf::from("/src").join(name),
        target: home.join(".config/nvim").join(name),
        is_git_source: false,
        strategy: None,
        encryption: None,
        permissions: None,
        patch: None,
    };
    let deploy = Action::Module(crate::reconciler::ModuleAction::local(
        "nvim",
        crate::reconciler::ModuleActionKind::DeployFiles {
            files: [
                "init.lua",
                "lazy-lock.json",
                "lua/plugins.lua",
                "lua/keys.lua",
                "lua/opts.lua",
                "ftplugin/rust.lua",
            ]
            .into_iter()
            .map(file)
            .collect(),
            declared_total: 8,
        },
    ));
    // The `len <= keep + 1` arm: three targets are joined in full, untested
    // against any room.
    let three = Action::Module(crate::reconciler::ModuleAction::local(
        "nvim",
        crate::reconciler::ModuleActionKind::DeployFiles {
            files: [
                "after/ftplugin/markdown.lua",
                "after/ftplugin/python.lua",
                "snippets/all.json",
            ]
            .into_iter()
            .map(file)
            .collect(),
            declared_total: 3,
        },
    ));
    let write_env = Action::Env(super::super::types::EnvAction::WriteEnvFile {
        path: home.join(".cfgd.env"),
        content: String::new(),
        vars: 3,
        aliases: 3,
    });
    // A second short detail-bearing row: every operand-bearing subject wraps
    // at these widths, so one row alone would make "every head within the
    // claim lands at one x" true by construction.
    let write_fish = Action::Env(super::super::types::EnvAction::WriteEnvFile {
        path: home.join(".cfgd.env.fish"),
        content: String::new(),
        vars: 3,
        aliases: 3,
    });
    plan_of(vec![
        phase(
            PhaseName::Bootstrap,
            vec![
                Action::Manager(crate::reconciler::ManagerAction::RefreshIndex {
                    manager: "apt".to_string(),
                }),
                provision("brew", "homebrew installer"),
                provision("npm", "brew"),
                provision("pipx", "brew"),
                write_env,
                write_fish,
            ],
        ),
        phase(
            PhaseName::Packages,
            vec![
                install(
                    "apt",
                    &[
                        "unzip",
                        "ripgrep",
                        "xclip",
                        "wl-clipboard",
                        "fd-find",
                        "jq",
                        "tmux",
                        "curl",
                        "git",
                        "make",
                        "gcc",
                    ],
                ),
                install(
                    "brew",
                    &[
                        "neovim", "fd", "zoxide", "node", "pipx", "go", "gum", "lazygit", "stylua",
                    ],
                ),
            ],
        ),
        phase(PhaseName::Files, vec![deploy, three]),
        phase(
            PhaseName::PostScripts,
            vec![Action::Module(crate::reconciler::ModuleAction {
                module_name: "nvim".to_string(),
                kind: crate::reconciler::ModuleActionKind::RunScript {
                    script: ScriptEntry::Simple(
                        r#"nvim --headless "+Lazy! load nvim-treesitter" "+TSUpdateSync" +qa!"#
                            .to_string(),
                    ),
                    phase: ScriptPhase::PostApply,
                },
                origin: None,
            })],
        ),
    ])
}

/// A report wide enough for its wait reasons KEEPS its one column — and every
/// path a row names is home-folded while the `-o json` payload keeps it whole.
///
/// The hero's own shape on an emulated 128-column screen: a `Files` deploy
/// row stating a count (its six targets enumerate as child rows beneath it,
/// each naming a long absolute home path), three provision rows, an env
/// write and two package rows filled to the budget. Priced over every action,
/// the allowance reserved for `queued behind provision brew via homebrew
/// installer` — a sentence no code path emits — and the retreat refused the
/// whole report a column, which every capture answering
/// `wrap_columns() == None` was blind to. The counterpart of
/// `a_wait_row_on_a_narrow_terminal_retreats_its_column_and_wraps_its_reason`,
/// which pins only the retreat.
#[test]
fn a_report_wide_enough_for_its_wait_reasons_keeps_its_one_column() {
    let home = PathBuf::from("/home/tj");
    let _home = crate::with_test_home_guard(&home);
    let plan = hero_plan(&home);
    let deploy = plan.phases[2]
        .actions()
        .next()
        .expect("the files phase holds the deploy");

    let cols: u16 = 128;
    let (printer, screen) = Printer::for_test_live_terminal(60, cols);
    let budget = report_subject_budget(&plan, None, &printer);
    let width = report_align_width(&plan, None, budget, crate::output::theme::ICON_ARROW);
    let trailing = report_trailing_allowance(&plan, None, budget, crate::output::theme::ICON_ARROW);
    // The WHOLE report: the header the run opens on, then the tree. A tree
    // rendered alone passed the home-fold claim while the `Config` row six
    // lines above it still spelled `/home/tj/.config/cfgd/cfgd.yaml`.
    let config_path = home.join(".config/cfgd/cfgd.yaml");
    let ctx = RunContext {
        title: RunTitle::Plan,
        config_path: Some(&config_path),
        profile: Some("base"),
        profile_reason: None,
        sources: &[],
        modules: &[],
        profile_inherits: &[],
        trigger: None,
        subject: None,
        unit_source: None,
    };
    ApplyRun::new(ctx, &plan).preview_only().header(&printer);
    render_plan_tree(&plan, None, &printer);
    drop(printer);
    let shown = screen.contents();
    assert!(
        shown.contains("Config   ~/.config/cfgd/cfgd.yaml"),
        "the header's `Config` row folds home the way the rows under it do:\n{shown}"
    );

    // The claim survives: the column plus the glyph plus what any row may
    // print beside it fits the line.
    let line_budget = crate::output::renderer::wrap::line_budget(
        usize::from(cols),
        crate::output::printer::ACTION_ROW_DEPTH,
    );
    assert!(
        width + crate::output::renderer::status::GLYPH_PREFIX_WIDTH + trailing <= line_budget,
        "the report claims its column: width {width} + glyph + trailing {trailing} \
         must fit the {line_budget}-column line"
    );
    // Priced over the reasons a dispatcher can WORD: the widest is the edge on
    // the brew provision; the deploy row and the two lone package rows are
    // named by no reason.
    assert_eq!(
        trailing,
        crate::output::measure_width(" — waiting on provision brew via homebrew installer"),
        "the allowance is the widest wait reason this plan can put on a row"
    );

    // Every detail-bearing row lands its em-dash at ONE x, past the widest
    // subject, so the column is really claimed rather than each row gluing its
    // detail to its own end.
    let dashes: Vec<(usize, String)> = shown
        .lines()
        .filter(|l| l.contains(" — ") && is_row_head(l))
        .map(|l| {
            let at = crate::output::measure_width(l.split_once(" — ").map_or("", |(head, _)| head));
            (at, l.to_string())
        })
        .collect();
    assert!(
        dashes.len() >= 2,
        "at least two detail-bearing rows rendered:\n{shown}"
    );
    // The claim is the width the fitting subjects settled; a row whose subject
    // is past it wraps, and carries its detail on its own last physical row.
    let column = width;
    for (at, line) in &dashes {
        if row_subject_width(line) > column {
            continue;
        }
        assert_eq!(
            *at,
            row_prefix_width(line) + column,
            "every em-dash of a row within the claim lands at one column:\n{shown}\n{line}"
        );
    }
    assert!(
        dashes
            .iter()
            .filter(|(_, l)| row_subject_width(l) <= column)
            .count()
            >= 2,
        "at least two rows share the claimed column:\n{shown}"
    );
    // The widest row IS the column; every narrower row is padded out to it.
    let padded = dashes
        .iter()
        .filter(|(_, line)| column > row_subject_width(line))
        .count();
    assert!(
        padded >= 1,
        "a narrower row is padded to the column, not glued to its own end:\n{shown}"
    );
    // The six-file deploy states a count, not an operand list, so the row
    // carrying what it left alone never wraps; each of the six files it
    // wrote gets its own child row beneath it instead.
    let lines: Vec<&str> = shown.lines().collect();
    let deploy_detail = lines
        .iter()
        .position(|l| l.contains("2 already deployed"))
        .unwrap_or_else(|| panic!("the deploy row states what it left alone:\n{shown}"));
    assert!(
        is_row_head(lines[deploy_detail]),
        "the deploy subject is a count and never wraps:\n{shown}"
    );
    for name in [
        "init.lua",
        "lazy-lock.json",
        "lua/plugins.lua",
        "lua/keys.lua",
        "lua/opts.lua",
        "ftplugin/rust.lua",
    ] {
        let child = lines
            .iter()
            .find(|l| l.contains(&format!("nvim/{name}")))
            .unwrap_or_else(|| {
                panic!("the deploy row enumerates {name} as its own child row:\n{shown}")
            });
        assert!(
            !is_row_head(child),
            "a child row carries no glyph or bullet of its own:\n{child}"
        );
        assert!(
            child.trim_end().ends_with("— symlink"),
            "a child row states its resolved method:\n{child}"
        );
    }

    // The subject NAMES every package, at this width and at no width at all:
    // the eleven apt names are on screen across however many physical rows
    // the wrap took, and the budget reaches none of them.
    let apt = plan.phases[1]
        .actions()
        .next()
        .expect("the packages phase holds the apt install");
    for named in ["unzip", "ripgrep", "xclip", "wl-clipboard", "gcc"] {
        assert!(
            names_operand(&shown, named),
            "the apt row names every package it installs, missing {named}:\n{shown}"
        );
        for read in [budget, None] {
            assert!(
                names_operand(
                    &super::action_display_subject_within(
                        apt,
                        read,
                        crate::output::theme::ICON_ARROW
                    )
                    .to_string(),
                    named
                ),
                "no budget cuts an operand list: {named} missing at {read:?}"
            );
        }
    }
    assert!(
        !shown.contains(" more"),
        "no row generalizes what it is about to install:\n{shown}"
    );

    // Home-folded on screen, absolute on the wire.
    assert!(
        !shown.contains("/home/tj/"),
        "every path a row names spells the home directory as `~`:\n{shown}"
    );
    assert!(
        shown.contains("~/.cfgd.env") && shown.contains("~/.config/nvim/init.lua"),
        "the folded spelling is what the rows print:\n{shown}"
    );
    assert!(
        super::super::format_plan_item(deploy, crate::output::theme::ICON_ARROW)
            .contains("/home/tj/.config/nvim/init.lua"),
        "the `-o json` description keeps the absolute path"
    );
}

/// The report's column is claimed at EVERY width, including the demo's own
/// 125, and every operand of every row reaches the screen.
///
/// The 128-column pin above passed with one column of slack while the hero
/// recorded at 125 columns had no column at all: a subject past the budget
/// used to widen the claim, and the claim's `column + trailing <= line` test
/// then failed by two. Priced over the rows whose subject occupies ONE
/// physical row, the claim is never 0 and every row within it shares one x,
/// while the rows that wrap — the eleven-package apt install, the nine-
/// package brew install — name every operand they hold and land their
/// trailing content on their own last physical row. The two file deploys
/// never wrap at all: their subjects are counts, and every target they
/// write is its own child row instead.
#[test]
fn the_reports_column_is_claimed_and_its_subjects_bounded_at_every_width() {
    let home = PathBuf::from("/home/tj");
    let _home = crate::with_test_home_guard(&home);
    let plan = hero_plan(&home);
    let operands = [
        "unzip",
        "ripgrep",
        "xclip",
        "wl-clipboard",
        "fd-find",
        "jq",
        "tmux",
        "curl",
        "git",
        "make",
        "gcc",
        "neovim",
        "fd",
        "zoxide",
        "node",
        "pipx",
        "go",
        "gum",
        "lazygit",
        "stylua",
    ];
    for cols in [80u16, 100, 120, 125, 128, 160, 200] {
        let (printer, screen) = Printer::for_test_live_terminal(80, cols);
        let floor = printer
            .subject_budget_floor()
            .expect("an emulated screen has a width");
        let budget = report_subject_budget(&plan, None, &printer);
        let b = budget.expect("an emulated screen has a width");
        assert!(
            b >= floor,
            "{cols} cols: the budget never narrows below the floor"
        );
        let width = report_align_width(&plan, None, budget, crate::output::theme::ICON_ARROW);
        assert!(
            width <= b,
            "{cols} cols: the claim is priced over subjects within the budget ({width} > {b})"
        );
        let trailing =
            report_trailing_allowance(&plan, None, budget, crate::output::theme::ICON_ARROW);
        let line = printer
            .action_row_line_budget()
            .expect("an emulated screen has a width");
        // The claim: the clamped width where the widest trailing fits beside
        // it, narrowed to what does fit where it does not — never 0.
        let reserved = crate::output::renderer::status::GLYPH_PREFIX_WIDTH + trailing;
        let column = width.min(line.saturating_sub(reserved));
        assert!(column > 0, "{cols} cols: the column is never withdrawn");
        if width + reserved <= line {
            assert_eq!(column, width, "{cols} cols: a fitting claim is the width");
        }
        if cols >= 125 {
            assert_eq!(
                column, width,
                "{cols} cols: the hero's wait reasons fit beside its clamped width \
                 ({width} + {reserved} > {line})"
            );
        }
        // A subject past the budget is one that wraps, and the claim is
        // priced over the rows that do not — so no operand list can widen it.
        let over: Vec<String> = plan
            .phases
            .iter()
            .flat_map(|p| p.actions())
            .map(|a| {
                super::action_display_subject_within(a, budget, crate::output::theme::ICON_ARROW)
                    .to_string()
            })
            .filter(|s| crate::output::measure_width(s) > b)
            .collect();
        assert!(
            over.iter().all(|s| crate::output::measure_width(s) > width),
            "{cols} cols: a wrapping subject never sets the column {width}: {over:?}"
        );

        render_plan_tree(&plan, None, &printer);
        drop(printer);
        let shown = screen.contents();
        let within: Vec<(usize, String)> = shown
            .lines()
            .filter(|l| l.contains(" — ") && is_row_head(l))
            .filter(|l| row_subject_width(l) <= column)
            .map(|l| {
                let at = crate::output::measure_width(l.split_once(" — ").map_or("", |(h, _)| h));
                (at, l.to_string())
            })
            .collect();
        // The two env writes are always within the claim; every row naming an
        // operand list wraps at these widths and closes on its own last
        // physical row instead.
        assert!(
            within.len() >= 2,
            "{cols} cols: at least two rows render within the claim:\n{shown}"
        );
        for (at, line) in &within {
            assert_eq!(
                *at,
                row_prefix_width(line) + column,
                "{cols} cols: every row within the claim lands its em-dash at {column}:\n{shown}\n{line}"
            );
        }
        // The third row shape: every deploy child names its target and, when
        // its own width leaves room under the claim, lands its method at the
        // SAME x every row-head above shares — from a deeper indent with no
        // glyph to give back, per `Emitting::child_row_column`.
        let deploy_children = [
            "init.lua",
            "lazy-lock.json",
            "lua/plugins.lua",
            "lua/keys.lua",
            "lua/opts.lua",
            "ftplugin/rust.lua",
            "after/ftplugin/markdown.lua",
            "after/ftplugin/python.lua",
            "snippets/all.json",
        ];
        let child_delta = crate::output::renderer::status::CHILD_ROW_INDENT_DELTA;
        let mut children_within = 0usize;
        for name in deploy_children {
            let line = shown
                .lines()
                .find(|l| l.contains(name) && l.contains(" — "))
                .unwrap_or_else(|| {
                    panic!("{cols} cols: deploy child {name} renders on screen:\n{shown}")
                });
            assert!(
                !is_row_head(line),
                "{cols} cols: a child row carries no glyph: {line:?}"
            );
            let indent = line.len() - line.trim_start().len();
            let content = line
                .split_once(" — ")
                .map_or("", |(head, _)| head.trim_start());
            if crate::output::measure_width(content) + child_delta > column {
                // Too wide for this width's claim: glues, like an over-budget
                // subject does, and is excluded from the shared-column check
                // for the same reason `within` excludes a wrapped row.
                continue;
            }
            children_within += 1;
            let at = crate::output::measure_width(line.split_once(" — ").map_or("", |(h, _)| h));
            assert_eq!(
                at,
                indent + column - child_delta,
                "{cols} cols: child row {name} lands its method at the claimed \
                 column {column}:\n{shown}\n{line}"
            );
        }
        assert!(
            children_within > 0,
            "{cols} cols: at least one deploy child renders within the claim:\n{shown}"
        );
        assert!(
            !shown.contains("/home/tj/"),
            "{cols} cols: every path folds home:\n{shown}"
        );
        // Every operand of every row is on screen, however many physical rows
        // the wrap took, and no row says `+N more` instead of naming one.
        for named in operands {
            assert!(
                names_operand(&shown, named),
                "{cols} cols: every operand is named, missing {named}:\n{shown}"
            );
        }
        assert!(
            !shown.contains(" more"),
            "{cols} cols: no row generalizes its operand list:\n{shown}"
        );
    }
}
