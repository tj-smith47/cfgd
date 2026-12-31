//! `cfgd backup` — run, inspect, or restore declarative backups
//! (`spec.backups[]`).

use super::*;
use cfgd_core::PathDisplayExt;
use cfgd_core::backup::{BackupUnit, SnapshotInfo};
use cfgd_core::format_bytes;
use cfgd_core::output::{Doc, Printer, Role, renderer::Table};
use cfgd_core::state::BackupRunRecord;

/// How a rollback copy comes to exist, read by both the empty listing's note
/// row and the "nothing to roll back to" error's remediation: a `cfgd backup
/// restore` or an adopting `cfgd apply` is what leaves one beside a source.
/// The rollback itself leaves none.
const ROLLBACK_COPY_ORIGIN: &str = "A copy is left beside a source by `cfgd backup restore <name>`, and by any file `cfgd apply` adopts";

fn backup_not_found_error(name: &str, valid: Vec<String>) -> anyhow::Error {
    let hint = if valid.is_empty() {
        "no backups are declared in the active profile".to_string()
    } else {
        format!("valid backups: {}", valid.join(", "))
    };
    // `_with_hints` (not `cli_error_ctx`) so the valid-names hint renders in
    // human mode too, not just the `extras` JSON payload — see
    // `cli/profile/switch.rs::cmd_profile_switch` for the sibling pattern.
    cli_error_ctx_with_hints(
        cfgd_core::errors::CfgdError::Backup(cfgd_core::errors::BackupError::UnknownName {
            name: name.to_string(),
            valid,
        })
        .into(),
        name,
        "not_found",
        format!("Backup '{name}' not found"),
        serde_json::json!({ "hint": hint }),
        vec![hint.into()],
    )
}

/// Resolve one declared backup by name, or fail with the shared name-listing
/// error. Every surface that takes a backup name resolves it through here so an
/// unknown name reads the same from `list`, `run`, and `restore`.
fn find_backup_spec<'a>(
    backups: &'a [config::BackupSpec],
    name: &str,
) -> anyhow::Result<&'a config::BackupSpec> {
    backups.iter().find(|b| b.name == name).ok_or_else(|| {
        backup_not_found_error(name, backups.iter().map(|b| b.name.clone()).collect())
    })
}

/// The cadences the last check-in recorded, read once for a whole command.
///
/// Every `BackupUnit` the CLI builds is bound to a
/// [`cfgd_core::backup::projected_spec`] folded over these, because a cluster
/// `BackupPolicy` owns a unit's `retention` as well as its `schedule`: a verb
/// holding the declared spec prunes to a number neither the daemon's fire nor
/// `cfgd backup list` reports.
///
/// An unreadable store costs the command the cluster's cadence, never the run
/// — every unit then falls back to what its own profile declares, which is the
/// same degradation the listing's history columns take.
pub(in crate::cli) fn recorded_projections(
    // list-status-ok: the cluster-owned cadences a check-in recorded, which is
    // what the listing's Schedule Owner column states and the only store read
    // it makes for a declared unit.
    state: Option<&cfgd_core::state::StateStore>,
) -> cfgd_core::backup::ScheduleProjections {
    state
        .and_then(|state| state.cluster_backup_schedules().ok())
        .unwrap_or_default()
}

/// The three values every unit-constructing surface needs: where config lives,
/// the run-history store, and the state dir a `BackupUnit` anchors to.
///
/// The store is the RUN's, borrowed rather than opened here: every caller has
/// already built a context to resolve its config through, and a second open of
/// the same DB in the same command is exactly what that context exists to stop.
/// `store_hold`, taken before the verb resolves its config, keeps it closed
/// until every unit in `specs`, the units the caller binds, has its paths
/// expanded ([`unit_dirs`]).
fn unit_context<'a, 's>(
    ctx: &'a RunContext<'_>,
    store_hold: super::run_context::StoreHold<'a, '_>,
    specs: impl IntoIterator<Item = &'s config::BackupSpec>,
    // list-status-ok: the store this borrows is the run's own, and for the
    // listing it answers exactly one question — the recorded history each
    // declared unit has.
) -> anyhow::Result<(PathBuf, &'a cfgd_core::state::StateStore, PathBuf)> {
    let (config_dir, state_dir) = unit_dirs(ctx, specs)?;
    let state = store_hold.release()?;
    Ok((config_dir, state, state_dir))
}

/// The config and state directories a unit binds to, once every unit in `specs`
/// has its paths expanded ([`expand_unit_paths`]). Opens no store.
fn unit_dirs<'s>(
    ctx: &RunContext<'_>,
    specs: impl IntoIterator<Item = &'s config::BackupSpec>,
) -> anyhow::Result<(PathBuf, PathBuf)> {
    let cli = ctx.cli();
    let state_dir = cfgd_core::resolve_state_dir(cli.state_dir.as_deref(), cli.scope())?;
    expand_unit_paths(specs)?;
    Ok((config_dir(cli), state_dir))
}

/// Expand the paths every unit in `specs` declares against the home, the way
/// binding the unit does, before a verb opens its state store: a verb the home
/// refuses then leaves the store as it found it.
fn expand_unit_paths<'s>(
    specs: impl IntoIterator<Item = &'s config::BackupSpec>,
) -> anyhow::Result<()> {
    for spec in specs {
        BackupUnit::declared_paths(spec)?;
    }
    Ok(())
}

/// What `cfgd backup restore` / `cfgd backup rollback` report under: the
/// composed sources, the resolved profile's modules for the header row, and the
/// units to choose from.
///
/// A module-resolution failure DEGRADES here rather than refusing. Resolution
/// clones or fetches every module's git file source, and none of a restore's
/// actual work depends on it — it is spent on a header row — so an unreachable
/// module remote would otherwise veto putting data back, plausibly during the
/// very incident that made it unreachable. The row is dropped and the reason is
/// stated instead. `cfgd backup run` stays fatal: it executes the profile's own
/// hooks, so a profile it cannot resolve is a run it cannot make.
///
/// A COMPOSITION failure still refuses, as its own error, and so does a module
/// its source may not deliver: a source constraint violation concerns the config
/// the run would act under, so it refuses the run. Which is why the
/// composition happens HERE and the resolution over it is a separate step:
/// `compose_with_sources` renders the `Source Conflicts`
/// section and records every conflict it found, so answering "which half
/// failed" by composing a second time would print that section twice and write
/// a duplicate conflict row per attempt.
fn restoring_verb_state(
    ctx: &RunContext<'_>,
    cfg: &config::CfgdConfig,
    local_resolved: &cfgd_core::config::ResolvedProfile,
    printer: &Printer,
) -> anyhow::Result<(
    Vec<cfgd_core::reconciler::ComposedSource>,
    Vec<cfgd_core::output::HeaderModule>,
    Vec<config::BackupSpec>,
)> {
    let composition = compose_with_sources(
        ctx,
        cfg,
        local_resolved,
        printer,
        false,
        composition::ConstraintMode::Enforce,
    )?;
    super::helpers::source_judge(ctx).refuse((&composition).into())?;
    let sources = cfgd_core::reconciler::ComposedSource::from_declared(&cfg.spec.sources);
    let backups = composition.resolved.merged.backups.clone();

    match resolve_desired_from_composition(
        ctx,
        cfg,
        composition,
        &[],
        false,
        printer,
        &cfgd_core::modules::refuse_floor_bootstrap,
    ) {
        Ok(desired) => Ok((
            sources,
            cfgd_core::output::HeaderModule::of_resolved(&desired.modules),
            backups,
        )),
        Err(e) => {
            printer.status_simple(
                Role::Warn,
                format!(
                    "Modules not resolved — {}",
                    cfgd_core::output::collapse_to_subject_line(&e)
                ),
            );
            Ok((sources, Vec::new(), backups))
        }
    }
}

/// Every constraint violation a listing's rows carry.
fn listed_violations(composed: &composition::CompositionResult) -> Vec<SourceConstraintViolation> {
    composed
        .constraint_violations
        .iter()
        .map(SourceConstraintViolation::from)
        .collect()
}

/// `doc` for a listing of `rows` entries. Each entry carries the violations; with
/// none to carry them the payload is one entry holding them alone, so a reader
/// learns of them wherever it iterates the array.
fn carrying_violations(doc: Doc, rows: usize, violations: &[SourceConstraintViolation]) -> Doc {
    if rows > 0 || violations.is_empty() {
        return doc;
    }
    doc.with_data([serde_json::json!({ "constraintViolations": violations })])
}

/// The listing's Schedule Owner cell for one row.
///
/// The entry carries the owner as the word its `-o json` reader matches on, so
/// the type is read back through the same `FromStr` the config parser uses
/// rather than compared by hand; a word no variant spells renders as it was
/// stored. Whether the cluster's answer replaced the declared cadence is the
/// question the two effective slots already answer, so it is not asked twice.
fn schedule_owner_cell(entry: &BackupListEntry) -> String {
    let overridden = entry.effective_schedule.is_some() || entry.effective_retention.is_some();
    entry
        .schedule_owner
        .parse::<cfgd_core::config::ScheduleOwner>()
        .map_or_else(
            |_| entry.schedule_owner.clone(),
            |owner| owner.listing_label(overridden).to_string(),
        )
}

/// Build the `cfgd backup list` Doc from a populated entries vector. Pure; the
/// caller assembles the entries from config + the state store and passes `now`,
/// so a render pins in a test rather than reading a clock inside the builder.
///
/// `Status` and `Last Run` are two cells, the way `source list` splits them: one
/// cell holding a status word AND a timestamp can be tinted by neither, and the
/// instant it carried answered "when exactly" — the question the `-o json`
/// payload's `lastRunAt` is for — on the one column a reader scans to learn how
/// stale the unit is.
pub fn build_backup_list_doc(entries: &[BackupListEntry], now: &str) -> Doc {
    let mut doc = Doc::new().heading("Backups");

    if entries.is_empty() {
        doc = doc.status(Role::Info, "No backups configured");
        return doc.with_data(entries);
    }

    // `Snapshots` sits beside `Retention` because the two are one fact read
    // twice: how many this unit holds, and how many it is allowed to keep.
    // `Orphaned` follows `Snapshots` for the same reason — both count what the
    // unit holds — and drops out entirely on a machine with none.
    let mut t = Table::new([
        "Name",
        "Source",
        "Schedule",
        "Schedule Owner",
        "Retention",
        "Snapshots",
        "Orphaned",
        "Status",
        "Last Run",
        "Next Run",
    ]);
    for e in entries {
        // TitleCased here and nowhere else: `last_run_status` stays the stored
        // token every `-o json` reader matches on.
        let (status, role) = match &e.last_run_status {
            Some(stored) => {
                let (word, role) = cfgd_core::state::backup_run_status_display(stored);
                // A run that wrote its snapshot and then failed a hook is
                // neither of the stored tokens: the data is there, something
                // still needs attention.
                match e.last_run_clean {
                    Some(false) => (format!("{word} (dirty)"), Some(Role::Warn)),
                    _ => (word.to_string(), Some(role)),
                }
            }
            None => (cfgd_core::ABSENT.to_string(), None),
        };
        t = t.row_styled(vec![
            (e.name.clone(), None),
            (cfgd_core::fold_home_in_text(&e.source), None),
            (
                e.effective_schedule
                    .clone()
                    .or_else(|| e.schedule.clone())
                    .unwrap_or_else(|| cfgd_core::ABSENT.into()),
                None,
            ),
            (schedule_owner_cell(e), None),
            (
                e.effective_retention.unwrap_or(e.retention).to_string(),
                None,
            ),
            (
                e.snapshots
                    .map_or_else(|| cfgd_core::ABSENT.to_string(), |n| n.to_string()),
                None,
            ),
            // A zero reads `-` so the whole column drops on the machines that
            // have never moved a destination: the count earns a column only
            // where there is something to collect.
            (
                match e.orphaned {
                    Some(n) if n > 0 => n.to_string(),
                    _ => cfgd_core::ABSENT.to_string(),
                },
                None,
            ),
            (status, role),
            (
                // list-status-ok: the age of this listing's ONE recorded status
                // column — a backup unit's whole subject is the history of its
                // runs, so the last one's outcome and when it happened are the
                // facts the listing exists to state.
                cfgd_core::humanize_age_cell(e.last_run_at.as_deref(), now),
                None,
            ),
            (
                cfgd_core::humanize_until_cell(e.next_run_at.as_deref(), now),
                None,
            ),
        ]);
    }
    // `Schedule` on a catalog of unscheduled units, `Orphaned` on a machine
    // that never moved a destination, `Status` and `Next Run` before the first
    // run: a column of `-` pushes `Snapshots` and `Last Run`, the two cells a
    // reader compares across listings, off to the right.
    doc = doc.table(t.without_unfillable_columns());
    doc.with_data(entries)
}

/// Build the `cfgd backup list <name> --snapshots` Doc. Pure; the caller
/// assembles the entries from the unit's recorded runs.
///
/// Columns and payload keys are the snapshot analogue of
/// [`build_backup_list_doc`]: `Created` carries the age, and `Size` goes
/// through the CLI's one byte renderer so it reads the same as `cfgd
/// upgrade`'s asset size. The payload keeps the ISO 8601 stamp.
///
/// `Created` earns its column only as an age: a snapshot's NAME is its stamp
/// (`BACKUP_TIMESTAMP_FORMAT`), so the instant restated the row's own first cell
/// one column later.
pub fn build_backup_snapshot_list_doc(
    name: &str,
    entries: &[BackupSnapshotEntry],
    now: &str,
) -> Doc {
    let mut doc = Doc::new().heading_title("Snapshots", name);

    if entries.is_empty() {
        doc = doc.status(Role::Info, format!("Backup '{name}' has no snapshots"));
        return doc.with_data(entries);
    }

    let mut t = Table::new(["Snapshot", "Created", "Size"]);
    for e in entries {
        t = t.row([
            e.name.clone(),
            // list-status-ok: a snapshot's age IS this listing's recorded
            // column — the history is the only thing `backup list` exists
            // to read, and a declared unit records nothing else.
            cfgd_core::humanize_age_cell(Some(&e.created), now),
            format_bytes(e.size_bytes),
        ]);
    }
    doc = doc.table(t.without_unfillable_columns());
    doc.with_data(entries)
}

// no-header-ok: a listing of the snapshots the history recorded. It reads
// config to find the declared units, and reports on those rows alone.
pub fn cmd_backup_list(
    run: &RunContext<'_>,
    name: Option<&str>,
    snapshots: bool,
) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    // Clap's `requires = "name"` already rejects a bare `--snapshots`; this
    // covers the in-process callers (tests, MCP dispatch) that bypass it.
    if snapshots && name.is_none() {
        return Err(cli_error_with_hints(
            "--snapshots",
            "missing_argument",
            "--snapshots needs a backup name",
            serde_json::json!({ "flag": "--snapshots" }),
            vec!["cfgd backup list <name> --snapshots".into()],
        ));
    }

    let config_path = cli.config.clone();
    if !config_path.exists() {
        // A named lookup cannot be answered without a config, so it stays a
        // not-found error rather than degrading to "no backups" — the caller
        // asked about one unit, not for an inventory.
        if let Some(name) = name {
            return Err(backup_not_found_error(name, Vec::new()));
        }
        let empty: Vec<BackupListEntry> = Vec::new();
        if printer.is_structured() {
            printer.emit(Doc::new().with_data(&empty));
            return Ok(());
        }
        printer.emit(
            Doc::new()
                .heading("Backups")
                .status(Role::Info, "No config file found")
                .with_data(&empty),
        );
        return Ok(());
    }

    // active-profile-ok: the units listed are the ones the profile this run
    // uses declares, the same profile `backup run` would snapshot.
    let (cfg, profile_name, local_resolved) = run.config_and_profile()?;
    let store_hold = run.hold_store();
    // Cache-only composition (no network refresh) and Report constraint mode:
    // listing backups is a read surface, the same class as
    // `status`/`diff`/`compliance`. `backup run` is not — it composes in
    // Enforce because it runs hooks and writes snapshots.
    let composition = compose_with_sources(
        run,
        cfg,
        local_resolved,
        printer,
        false,
        composition::ConstraintMode::Report,
    )?;
    let violations = listed_violations(&composition);
    let backups = composition.resolved.merged.backups;

    // A named lookup resolves before the inventory is assembled so an unknown
    // name is the same typed, name-listing error `backup run` returns rather
    // than an empty table the caller has to interpret.
    let selected: Vec<&config::BackupSpec> = match name {
        Some(n) => {
            let spec = find_backup_spec(&backups, n)?;
            if snapshots {
                return list_unit_snapshots(run, store_hold, spec, profile_name, &violations);
            }
            vec![spec]
        }
        None => backups.iter().collect(),
    };

    if selected.is_empty() {
        let doc = build_backup_list_doc(&[], &cfgd_core::utc_now_iso8601());
        printer.emit(carrying_violations(doc, 0, &violations));
        return Ok(());
    }

    // A state-store failure costs the run HISTORY, not the inventory: the
    // declared units come from config, which loaded fine. Degrading to
    // "never" with a warning keeps the config half of the command useful when
    // `state.db` is unreadable, matching how `resolve_backup_tasks` treats the
    // same failure. A unit whose paths the home cannot expand refuses the
    // listing before the store opens, so the refused run leaves it as it was.
    expand_unit_paths(selected.iter().copied())?;
    let state = match store_hold.release() {
        Ok(state) => Some(state),
        Err(e) => {
            printer
                .status(Role::Warn, "Backup history unavailable")
                .detail(cfgd_core::output::collapse_to_subject_line(&e));
            None
        }
    };
    // Counting a unit's snapshots means resolving its destination, which needs
    // the state dir as well as the store, so an unreadable state degrades the
    // count exactly as it degrades the history columns. With the store open its
    // directory resolved already, and a refusal here is the one the store hid.
    let unit_dirs = match state {
        Some(_) => Some((
            config_dir(cli),
            cfgd_core::resolve_state_dir(cli.state_dir.as_deref(), cli.scope())?,
        )),
        None => None,
    };
    // What the last check-in said the cluster owns. An unreadable store already
    // cost this listing its history; it costs the effective cadence too, and
    // every unit falls back to the schedule its own profile declares.
    let projections = recorded_projections(state);
    let entries: Vec<BackupListEntry> = selected
        .iter()
        .map(|spec| -> cfgd_core::errors::Result<BackupListEntry> {
            // One read of this unit's history answers both columns it feeds:
            // `backup_runs` is newest-first, so its first row IS the latest
            // run, and a second query for it would be a second round trip over
            // the rows already in hand.
            let runs = state.and_then(|state| state.backup_runs(&spec.name).ok());
            let last = runs.as_ref().and_then(|runs| runs.first().cloned());
            // Off the recorded rows, and gated on exactly what the snapshot
            // count beside it is gated on, so the two are present or absent
            // together: gc never lists a directory, so what is orphaned is
            // exactly what the store says is orphaned.
            let orphaned = unit_dirs.as_ref().zip(runs.as_ref()).map(|(_, runs)| {
                runs.iter()
                    .filter(|run| run.status == cfgd_core::state::BackupRunStatus::Orphaned)
                    .count()
            });
            let effective = cfgd_core::backup::effective_schedule(spec, &projections);
            let snapshots = match unit_dirs.as_ref().zip(state) {
                Some(((config_dir, state_dir), state)) => {
                    let projected = cfgd_core::backup::projected_spec(spec, &projections);
                    let unit = BackupUnit::new(&projected, config_dir, profile_name, state_dir)?;
                    cfgd_core::backup::list_snapshots(&unit, state)
                        .ok()
                        .map(|s| s.len())
                }
                None => None,
            };
            Ok(BackupListEntry {
                name: spec.name.clone(),
                // absolute-path-ok: the serialized listing field; the table cell folds its own copy
                source: spec.source.posix().to_string(),
                schedule: spec.schedule.clone(),
                schedule_owner: spec.schedule_owner.label().to_string(),
                // Both effective slots answer one question — did the cluster
                // CHANGE this — so both appear only when the value the cluster
                // projected differs from the one the profile declared.
                effective_schedule: (effective.from_cluster
                    && effective.schedule != spec.schedule.as_deref())
                .then(|| effective.schedule.map(str::to_string))
                .flatten(),
                retention: spec.retention,
                effective_retention: (effective.from_cluster
                    && effective.retention != spec.retention)
                    .then_some(effective.retention),
                last_run_status: last.as_ref().map(|r| r.status.as_str().to_string()),
                last_run_at: last.as_ref().map(|r| r.finished_at.clone()),
                last_run_clean: last.as_ref().map(BackupRunRecord::is_clean),
                // Seeded from the same `finished_at` the daemon anchors an
                // interval schedule on, so the listed time is the one the
                // timer will actually use rather than a second opinion.
                next_run_at: effective.schedule.and_then(|schedule| {
                    cfgd_core::backup::next_run_at(
                        schedule,
                        last.as_ref().map(|r| r.finished_at.as_str()),
                    )
                }),
                snapshots,
                orphaned,
                constraint_violations: violations.clone(),
            })
        })
        .collect::<cfgd_core::errors::Result<_>>()?;

    printer.emit(build_backup_list_doc(
        &entries,
        &cfgd_core::utc_now_iso8601(),
    ));
    Ok(())
}

/// Emit the `--snapshots` view for one already-resolved unit.
///
/// Unlike the inventory, this cannot degrade when the state store is
/// unreadable: the run records ARE the snapshot list — there is no config half
/// left to render — so a store failure is the command's failure.
fn list_unit_snapshots<'a>(
    ctx: &'a RunContext<'_>,
    store_hold: super::run_context::StoreHold<'a, '_>,
    spec: &config::BackupSpec,
    profile_name: &str,
    violations: &[SourceConstraintViolation],
) -> anyhow::Result<()> {
    let (config_dir, state, state_dir) = unit_context(ctx, store_hold, [spec])?;
    let projected = cfgd_core::backup::projected_spec(spec, &recorded_projections(Some(state)));
    let unit = BackupUnit::new(&projected, &config_dir, profile_name, &state_dir)?;

    let entries: Vec<BackupSnapshotEntry> = cfgd_core::backup::list_snapshots(&unit, state)?
        .iter()
        .map(|info| BackupSnapshotEntry {
            constraint_violations: violations.to_vec(),
            ..BackupSnapshotEntry::from(info)
        })
        .collect();

    let doc = build_backup_snapshot_list_doc(&spec.name, &entries, &cfgd_core::utc_now_iso8601());
    ctx.printer()
        .emit(carrying_violations(doc, entries.len(), violations));
    Ok(())
}

/// Everything `cfgd backup restore` was asked for, so the flag set travels as
/// one value instead of four positional booleans and options.
pub struct RestoreArgs<'a> {
    pub name: &'a str,
    pub at: Option<&'a str>,
    pub to: Option<&'a Path>,
    pub yes: bool,
}

/// Turn a snapshot-selection failure into the CLI's structured error shape,
/// with the alternatives rendered in human mode as well as in the payload —
/// the same treatment [`backup_not_found_error`] gives an unknown backup name.
fn snapshot_selection_error(name: &str, e: cfgd_core::errors::BackupError) -> anyhow::Error {
    let (kind, hint) = match &e {
        cfgd_core::errors::BackupError::NoSnapshots { .. } => (
            "no_snapshots",
            format!("take one with `cfgd backup run {name}`"),
        ),
        cfgd_core::errors::BackupError::AmbiguousSnapshot { matches, .. } => (
            "ambiguous_snapshot",
            format!("matching snapshots: {}", matches.join(", ")),
        ),
        cfgd_core::errors::BackupError::SnapshotNotFound { available, .. } => (
            "snapshot_not_found",
            if available.is_empty() {
                format!("take one with `cfgd backup run {name}`")
            } else {
                format!("available snapshots: {}", available.join(", "))
            },
        ),
        _ => ("restore_failed", format!("see `cfgd backup list {name}`")),
    };
    let message = cfgd_core::output::collapse_to_subject_line(&e);
    cli_error_ctx_with_hints(
        cfgd_core::errors::CfgdError::Backup(e).into(),
        name,
        kind,
        message,
        serde_json::json!({ "hint": hint }),
        vec![hint.into()],
    )
}

// no-header-ok: the run header comes from `reconciler::ApplyRun`, which
// this verb builds through `ApplyRun::unplanned`.
pub fn cmd_backup_restore(run: &RunContext<'_>, args: &RestoreArgs<'_>) -> anyhow::Result<()> {
    // Same split `cmd_backup_run` uses: the payload Doc has already been
    // emitted by the time the exit code is decided, so the exit renders
    // nothing and a failed restore is not rendered as a SECOND top-level
    // document that no single-document `-o json` reader could parse.
    match run_backup_restore(run, args)? {
        Some(outcome) if !outcome.is_clean() => {
            Err(crate::cli::reported_exit(cfgd_core::exit::ExitCode::Error))
        }
        _ => Ok(()),
    }
}

/// Core of `backup restore`. `Ok(None)` means the operator declined at the
/// confirmation prompt — nothing ran, and that is a success, not a failure.
///
/// Kept out of [`cmd_backup_restore`], which turns an unclean outcome into its
/// nonzero exit, so a test reads the outcome itself.
pub fn run_backup_restore(
    run: &RunContext<'_>,
    args: &RestoreArgs<'_>,
) -> anyhow::Result<Option<cfgd_core::backup::RestoreOutcome>> {
    let cli = run.cli();
    let printer = run.printer();
    let (cfg, profile_name, local_resolved) = run.config_and_profile()?;
    let store_hold = run.hold_store();
    let (sources, header_modules, backups) =
        restoring_verb_state(run, cfg, local_resolved, printer)?;

    let spec = find_backup_spec(&backups, args.name)?;

    if !run.has_store()? {
        refuse_a_restore_with_no_store(spec, args)?;
    }
    let (config_dir, state, state_dir) = unit_context(run, store_hold, [spec])?;
    let projected = cfgd_core::backup::projected_spec(spec, &recorded_projections(Some(state)));
    let unit = BackupUnit::new(&projected, &config_dir, profile_name, &state_dir)?;

    let snapshots = cfgd_core::backup::list_snapshots(&unit, state)?;
    let selected: &SnapshotInfo =
        cfgd_core::backup::select_snapshot(args.name, &snapshots, args.at)
            .map_err(|e| snapshot_selection_error(args.name, e))?;

    let target = cfgd_core::backup::restore_target(&unit, args.to)?;

    // Ahead of the prompt, not after it: the operator agreeing to overwrite
    // live data is agreeing under a config and a profile, and the header is
    // where a run states them. The header's context is `run_ctx` because
    // `run` already names this verb's `cli::RunContext`.
    // The declared path as `backup list`'s Source column spells it: the run
    // header states what the unit READS, the action row what the restore
    // WRITES, so a `--to` or a followed link shows as the two disagreeing.
    // absolute-path-ok: the run header folds its own Source row.
    let unit_source = spec.source.posix().to_string();
    let profile_inherits = local_resolved.inherits_chain();
    let profile_reason = run.profile_reason_note();
    let run_ctx = cfgd_core::reconciler::RunContext {
        title: cfgd_core::reconciler::RunTitle::Restore,
        config_path: Some(cli.config.as_path()),
        profile: Some(profile_name),
        profile_reason: profile_reason.as_deref(),
        sources: &sources,
        modules: &header_modules,
        profile_inherits: &profile_inherits,
        trigger: None,
        subject: Some(args.name),
        unit_source: Some(&unit_source),
    };
    cfgd_core::reconciler::ApplyRun::unplanned(run_ctx, cfgd_core::backup::RESTORE_ACTION_COUNT)
        .header(printer);

    if !args.yes && !confirm_restore(printer, args.name, selected, &target)? {
        printer.emit(Doc::new().status(Role::Info, "Aborted").with_data(
            &BackupRestoreDeclinedOutput {
                name: args.name.to_string(),
                snapshot: selected.name.clone(),
                restored_to: target.resolved_display(),
                restored: false,
                declined: true,
            },
        ));
        return Ok(None);
    }

    let started = std::time::Instant::now();
    let outcome = cfgd_core::backup::restore_backup(&unit, state, printer, selected, args.to)?;

    // The same skeleton `backup run` settles through — owner group, then the
    // run's own verdict — so the command's two mutating verbs read as one
    // command rather than two.
    let tally = cfgd_core::backup::report_restore(printer, &outcome);
    cfgd_core::reconciler::render_run_rollup(
        &tally,
        cfgd_core::reconciler::RunTitle::Restore,
        printer,
        Some(started.elapsed()),
    );

    printer.emit(Doc::new().with_data(BackupRestoreOutput::from(&outcome)));
    Ok(Some(outcome))
}

/// Ask before overwriting live data.
///
/// A refusal to prompt (piped stdin, structured output) is an ERROR, not a
/// silent decline: the caller asked for a restore, and quietly reporting
/// "aborted" for a run that could never have been confirmed would read as the
/// operator's choice. The remedy — `--yes` / `CFGD_YES` — rides along.
fn confirm_restore(
    printer: &Printer,
    name: &str,
    snapshot: &SnapshotInfo,
    target: &cfgd_core::backup::RestoreTarget,
) -> anyhow::Result<bool> {
    // The RESOLVED path is what gets overwritten, so it is what the operator
    // agrees to. A symlinked source is named both ways — agreeing to a path you
    // did not type is its own kind of surprise.
    let into = if target.was_redirected_by_a_link() {
        format!(
            "{} (via {})",
            cfgd_core::fold_home_in_text(&target.resolved_display()),
            cfgd_core::fold_home_in_text(&target.requested_display())
        )
    } else {
        cfgd_core::fold_home_in_text(&target.resolved_display())
    };
    let question = format!(
        "Restore '{}' from snapshot {} into {}?",
        name, snapshot.name, into
    );
    crate::cli::error::confirm_or_refuse_with(
        printer,
        &question,
        name,
        &format!("Restore of '{name}'"),
        "restore",
        serde_json::Map::from_iter([("snapshot".to_string(), snapshot.name.clone().into())]),
    )
}

/// Turn "nothing displaced this source" into the CLI's structured error shape.
///
/// The hint never instructs the destructive write that would create a copy —
/// an operator with nothing to undo is not told to overwrite live data on
/// the strength of a rollback error. It states how a copy comes to exist and
/// points at the read-only surface that shows its snapshots.
fn no_rollback_copy_error(name: &str, source: &Path) -> anyhow::Error {
    let hint = format!("{ROLLBACK_COPY_ORIGIN}; see `cfgd backup list {name}` for its snapshots");
    cli_error_ctx_with_hints(
        cfgd_core::errors::CfgdError::Backup(cfgd_core::errors::BackupError::NoRollbackCopy {
            name: name.to_string(),
            source_path: source.to_path_buf(),
        })
        .into(),
        name,
        "no_rollback_copy",
        format!("Backup '{name}' has no copy to roll back to"),
        serde_json::json!({ "hint": hint }),
        vec![hint.into()],
    )
}

/// The copy a rollback of `spec` would put back, looked up before any store
/// opens.
fn declared_rollback_copy(
    spec: &config::BackupSpec,
    config_dir: &Path,
    profile_name: &str,
    state_dir: &Path,
) -> anyhow::Result<cfgd_core::backup::RollbackCopy> {
    // declared-spec-ok: only its source is read, which no projection moves
    let unit = BackupUnit::new(spec, config_dir, profile_name, state_dir)?;
    cfgd_core::backup::rollback_copy(&unit)
        .ok_or_else(|| no_rollback_copy_error(&spec.name, &unit.source()))
}

/// Refuse a restore on a machine with no state store, which has recorded no
/// snapshot to restore.
fn refuse_a_restore_with_no_store(
    spec: &config::BackupSpec,
    args: &RestoreArgs<'_>,
) -> anyhow::Result<()> {
    expand_unit_paths([spec])?;
    cfgd_core::backup::select_snapshot(args.name, &[], args.at)
        .map_err(|e| snapshot_selection_error(args.name, e))?;
    Ok(())
}

/// Build the `cfgd backup rollback` listing Doc from a populated entries
/// vector. Pure; the caller assembles the entries and passes `now`, so a render
/// pins in a test rather than reading a clock inside the builder.
///
/// `Created` is an age for the same reason `build_backup_snapshot_list_doc`'s
/// is: the reader is choosing whether the copy is the one they want back, and
/// how long ago it was written is that question. The payload keeps the ISO 8601
/// stamp.
pub fn build_backup_rollback_list_doc(entries: &[BackupRollbackEntry], now: &str) -> Doc {
    let mut doc = Doc::new().heading("Rollback Copies");

    if entries.is_empty() {
        doc = doc.status(Role::Info, "Nothing to roll back");
        doc = doc.status(Role::Info, ROLLBACK_COPY_ORIGIN);
        return doc.with_data(entries);
    }

    let mut t = Table::new(["Name", "Copy", "Created", "Size"]);
    for e in entries {
        t = t.row([
            e.name.clone(),
            cfgd_core::fold_home_in_text(&e.copy),
            cfgd_core::humanize_age_cell(Some(&e.created), now),
            format_bytes(e.size_bytes),
        ]);
    }
    doc = doc.table(t.without_unfillable_columns());
    doc.with_data(entries)
}

// no-header-ok: the run header comes from `reconciler::ApplyRun`, as it
// does for every verb that closes on the shared rollup.
pub fn cmd_backup_rollback(
    run: &RunContext<'_>,
    name: Option<&str>,
    yes: bool,
) -> anyhow::Result<()> {
    let Some(name) = name else {
        return list_rollback_copies(run);
    };
    // The same split `cmd_backup_restore` uses: the payload Doc is already out
    // by the time the exit code is decided, so a failed rollback is not
    // rendered as a SECOND top-level document.
    match run_backup_rollback(run, name, yes)? {
        Some(outcome) if !outcome.is_clean() => {
            Err(crate::cli::reported_exit(cfgd_core::exit::ExitCode::Error))
        }
        _ => Ok(()),
    }
}

/// The no-name arm: what a rollback COULD put back, over every declared unit.
///
/// A read surface, so it composes in `Report` alongside `backup list` rather
/// than in the `Enforce` the two mutating verbs take.
fn list_rollback_copies(run: &RunContext<'_>) -> anyhow::Result<()> {
    let printer = run.printer();
    let (cfg, profile_name, local_resolved) = run.config_and_profile()?;
    let store_hold = run.hold_store();
    let composition = compose_with_sources(
        run,
        cfg,
        local_resolved,
        printer,
        false,
        composition::ConstraintMode::Report,
    )?;
    let violations = listed_violations(&composition);
    let backups = composition.resolved.merged.backups;

    let (config_dir, state, state_dir) = unit_context(run, store_hold, &backups)?;
    let projections = recorded_projections(Some(state));
    let mut entries: Vec<BackupRollbackEntry> = Vec::new();
    for spec in &backups {
        let projected = cfgd_core::backup::projected_spec(spec, &projections);
        let unit = BackupUnit::new(&projected, &config_dir, profile_name, &state_dir)?;
        entries.extend(
            cfgd_core::backup::rollback_copy(&unit).map(|copy| BackupRollbackEntry {
                name: spec.name.clone(),
                copy: copy.path.posix().to_string(),
                created: copy.created,
                size_bytes: copy.size_bytes,
                constraint_violations: violations.clone(),
            }),
        );
    }

    let doc = build_backup_rollback_list_doc(&entries, &cfgd_core::utc_now_iso8601());
    printer.emit(carrying_violations(doc, entries.len(), &violations));
    Ok(())
}

/// Core of `backup rollback <name>`. `Ok(None)` means the operator declined at
/// the confirmation prompt — nothing ran, and that is a success.
///
/// Kept out of [`cmd_backup_rollback`], which turns an unclean outcome into its
/// nonzero exit, so a test reads the outcome itself.
pub fn run_backup_rollback(
    run: &RunContext<'_>,
    name: &str,
    yes: bool,
) -> anyhow::Result<Option<cfgd_core::backup::RollbackOutcome>> {
    let cli = run.cli();
    let printer = run.printer();
    let (cfg, profile_name, local_resolved) = run.config_and_profile()?;
    let store_hold = run.hold_store();
    let (sources, header_modules, backups) =
        restoring_verb_state(run, cfg, local_resolved, printer)?;

    let spec = find_backup_spec(&backups, name)?;

    let (config_dir, state_dir) = unit_dirs(run, [spec])?;
    // Resolved before the prompt so the operator is told which copy they are
    // agreeing to, and so a unit with nothing to put back is refused without
    // asking, and without creating a store. `rollback_backup` looks it up again
    // under the lock.
    let copy = declared_rollback_copy(spec, &config_dir, profile_name, &state_dir)?;
    let state = store_hold.release()?;
    let projected = cfgd_core::backup::projected_spec(spec, &recorded_projections(Some(state)));
    let unit = BackupUnit::new(&projected, &config_dir, profile_name, &state_dir)?;

    // absolute-path-ok: the run header folds its own Source row.
    let unit_source = spec.source.posix().to_string();
    let profile_inherits = local_resolved.inherits_chain();
    let profile_reason = run.profile_reason_note();
    let run_ctx = cfgd_core::reconciler::RunContext {
        title: cfgd_core::reconciler::RunTitle::Rollback,
        config_path: Some(cli.config.as_path()),
        profile: Some(profile_name),
        profile_reason: profile_reason.as_deref(),
        sources: &sources,
        modules: &header_modules,
        profile_inherits: &profile_inherits,
        trigger: None,
        subject: Some(name),
        unit_source: Some(&unit_source),
    };
    cfgd_core::reconciler::ApplyRun::unplanned(run_ctx, cfgd_core::backup::RESTORE_ACTION_COUNT)
        .header(printer);

    // absolute-path-ok: the `-o json` copy field; the prompt below folds its own
    let copy_display = copy.path.posix().to_string();
    let target = cfgd_core::backup::restore_target(&unit, None)?;
    if !yes && !confirm_rollback(printer, name, &copy_display, &target)? {
        printer.emit(Doc::new().status(Role::Info, "Aborted").with_data(
            &BackupRollbackDeclinedOutput {
                name: name.to_string(),
                copy: copy_display,
                restored_to: target.resolved_display(),
                restored: false,
                declined: true,
            },
        ));
        return Ok(None);
    }

    let started = std::time::Instant::now();
    let outcome = cfgd_core::backup::rollback_backup(&unit, state, printer)?;

    let tally = cfgd_core::backup::report_rollback(printer, &outcome);
    cfgd_core::reconciler::render_run_rollup(
        &tally,
        cfgd_core::reconciler::RunTitle::Rollback,
        printer,
        Some(started.elapsed()),
    );
    if outcome.is_clean() {
        printer.hint(success_next_step(Mutation::BackupRolledBack { unit: name }));
    }

    printer.emit(Doc::new().with_data(BackupRollbackOutput::from(&outcome)));
    Ok(Some(outcome))
}

/// Ask before overwriting live data, on the terms [`confirm_restore`] asks on:
/// a session that cannot prompt is an error carrying the `--yes` remedy, never
/// a silent decline, and the RESOLVED destination is named because that is what
/// gets overwritten. A symlinked source is named both ways, for the reason
/// [`confirm_restore`] states.
fn confirm_rollback(
    printer: &Printer,
    name: &str,
    copy: &str,
    target: &cfgd_core::backup::RestoreTarget,
) -> anyhow::Result<bool> {
    let into = if target.was_redirected_by_a_link() {
        format!(
            "{} (via {})",
            cfgd_core::fold_home_in_text(&target.resolved_display()),
            cfgd_core::fold_home_in_text(&target.requested_display())
        )
    } else {
        cfgd_core::fold_home_in_text(&target.resolved_display())
    };
    let question = format!(
        "Roll '{name}' back to {into} from {}?",
        cfgd_core::fold_home_in_text(copy)
    );
    crate::cli::error::confirm_or_refuse_with(
        printer,
        &question,
        name,
        &format!("Rollback of '{name}'"),
        "roll back",
        serde_json::Map::from_iter([("copy".to_string(), copy.into())]),
    )
}

// no-header-ok: the run header comes from `reconciler::ApplyRun`, as it
// does for every verb that closes on the shared rollup.
pub fn cmd_backup_run(run: &RunContext<'_>, name: Option<&str>) -> anyhow::Result<()> {
    let outcome = run_backup_run(run, name)?;

    // A scripted consumer must be able to detect a failed, dirty, or refused
    // backup from the exit code alone — `run_backup_run` already emitted the
    // per-unit status lines and the summary Doc, so the nonzero exit renders
    // nothing (mirroring `cmd_source_update`): a SECOND top-level document
    // after the payload would leave `-o json` stdout unparseable by any
    // single-document reader.
    if !outcome.fully_clean() {
        return Err(crate::cli::reported_exit(cfgd_core::exit::ExitCode::Error));
    }

    Ok(())
}

/// What a `backup run` invocation did, as the exit-code decision needs it.
///
/// One report per requested unit, in request order. A `Vec<BackupRunRecord>`
/// cannot answer the question: a unit refused for a held lock produces no
/// record at all, so "every record is clean" would be vacuously true for it,
/// and both shapes must exit nonzero.
#[derive(Debug, Default)]
pub struct BackupRunOutcome {
    pub reports: Vec<cfgd_core::backup::BackupRunReport>,
}

impl BackupRunOutcome {
    /// True when every requested unit ran and produced an intact snapshot.
    pub fn fully_clean(&self) -> bool {
        self.reports
            .iter()
            .all(cfgd_core::backup::BackupRunReport::is_clean)
    }
}

/// Core of `backup run`: resolves the target unit(s) and runs them as one run —
/// a `Backup` header, the `Backups` pseudo-phase with a `backup:<name>` group
/// per unit, and a rollup. `name = None` runs every declared backup (scheduled
/// or not — the schedule only gates the automatic run inside `cfgd apply`; an
/// explicit `backup run` always runs).
///
/// A unit another process is already backing up is reported in the returned
/// outcome, NOT as an `Err`: the summary `Doc` has been emitted by then, and an
/// error returned past it would be rendered by the central sink as a second
/// top-level document on the same stdout.
pub fn run_backup_run(
    run: &RunContext<'_>,
    name: Option<&str>,
) -> anyhow::Result<BackupRunOutcome> {
    let cli = run.cli();
    let printer = run.printer();
    let (cfg, profile_name, local_resolved) = run.config_and_profile()?;
    let store_hold = run.hold_store();
    // Cache-only composition (no network refresh), but Enforce constraint mode:
    // `backup run` executes user-declared hooks and writes snapshots, so it is a
    // mutating surface like apply/plan/daemon and must abort on a source
    // violation rather than record it and continue. Only `backup list`, which
    // reads, composes in Report.
    // The whole desired state rather than the composition alone: `spec.backups[]`
    // is profile-declared, so this run reports under a resolved profile and its
    // header names that profile's modules like every other run does.
    let composition = compose_with_sources(
        run,
        cfg,
        local_resolved,
        printer,
        false,
        composition::ConstraintMode::Enforce,
    )?;
    super::helpers::source_judge(run).refuse((&composition).into())?;
    let desired = resolve_desired_from_composition(
        run,
        cfg,
        composition,
        &[],
        false,
        printer,
        &cfgd_core::modules::refuse_floor_bootstrap,
    )?;
    let sources = desired.sources;
    let header_modules = cfgd_core::output::HeaderModule::of_resolved(&desired.modules);
    // Read off `.resolved` before the `.merged.backups` move below partially
    // moves it.
    let profile_inherits = desired.resolved.inherits_chain();
    let backups = desired.resolved.merged.backups;

    let targets: Vec<&config::BackupSpec> = match name {
        Some(n) => vec![find_backup_spec(&backups, n)?],
        None => backups.iter().collect(),
    };

    if targets.is_empty() {
        printer.emit(
            Doc::new()
                .status(Role::Info, "No backups configured")
                .with_data(Vec::<BackupRunOutput>::new()),
        );
        return Ok(BackupRunOutcome::default());
    }

    let (config_dir, state, state_dir) = unit_context(run, store_hold, targets.iter().copied())?;
    let projections = recorded_projections(Some(state));
    let projected: Vec<config::BackupSpec> = targets
        .iter()
        .map(|spec| cfgd_core::backup::projected_spec(spec, &projections))
        .collect();
    let units: Vec<BackupUnit<'_>> = projected
        .iter()
        .map(|spec| BackupUnit::new(spec, &config_dir, profile_name, &state_dir))
        .collect::<cfgd_core::errors::Result<_>>()?;

    // A run of ONE named unit is titled and sourced like its restore
    // (`Backup: docs` / `Source …`); a run over every declared unit names them
    // in its owner groups and has no one source to state.
    let named = name.and_then(|n| targets.iter().find(|spec| spec.name == n));
    // absolute-path-ok: the run header folds its own Source row.
    let unit_source = named.map(|spec| spec.source.posix().to_string());
    // `run` names this verb's `cli::RunContext` and `reconciler::RunContext`
    // is in scope too, so the header's context gets its own name: one name
    // for both makes the reader check which is which at every use.
    let profile_reason = run.profile_reason_note();
    let run_ctx = cfgd_core::reconciler::RunContext {
        title: cfgd_core::reconciler::RunTitle::Backup,
        config_path: Some(cli.config.as_path()),
        profile: Some(profile_name),
        profile_reason: profile_reason.as_deref(),
        sources: &sources,
        modules: &header_modules,
        profile_inherits: &profile_inherits,
        trigger: None,
        subject: named.map(|spec| spec.name.as_str()),
        unit_source: unit_source.as_deref(),
    };
    let (_status, reports) = cfgd_core::reconciler::ApplyRun::backups(run_ctx, &units, state)
        .execute_backups(printer)?;

    // One report per unit, in unit order — `render_backups` pushes them as it
    // walks the same slice. A silent `zip` truncation here would drop payload
    // entries for units that did run.
    debug_assert_eq!(targets.len(), reports.len(), "one report per target unit");
    let outputs: Vec<BackupRunOutput> = targets
        .iter()
        .zip(&reports)
        .map(|(spec, report)| BackupRunOutput::from_report(&spec.name, report))
        .collect();
    printer.emit(Doc::new().with_data(&outputs));
    Ok(BackupRunOutcome { reports })
}

/// `cfgd backup gc` — collect the snapshots a `destination:` change orphaned.
///
/// The exit code is the run's, on the same terms as `backup run`: a payload
/// that could not be removed keeps its record and exits nonzero, so a script
/// can tell "nothing left to collect" from "cfgd could not collect it". A unit
/// whose history could not be read is the same answer for the same reason, and
/// it reaches the exit through the run's own tally rather than a second
/// condition beside it.
// no-header-ok: a report on the snapshot rows a destination change
// stranded; the configuration those rows were declared in is out of its view.
pub fn cmd_backup_gc(run: &RunContext<'_>, name: Option<&str>) -> anyhow::Result<()> {
    // The payload Doc is already on stdout by the time the exit code is
    // decided, so the exit renders nothing and a failed collection is not
    // rendered as a SECOND top-level document — the same split
    // `cmd_backup_run` takes.
    if run_backup_gc(run, name)?.tally().failed > 0 {
        return Err(crate::cli::reported_exit(cfgd_core::exit::ExitCode::Error));
    }
    Ok(())
}

/// Core of `backup gc`: the same run skeleton every backup verb reports
/// through — a `Collect` header, one `backup:<name>` group per unit that has an
/// orphan, and the rollup.
///
/// The orphaned rows are read ONCE, before the header, because the header
/// states how many actions the run set out to do and the rollup reconciles
/// against that same number.
pub fn run_backup_gc(
    run: &RunContext<'_>,
    name: Option<&str>,
) -> anyhow::Result<cfgd_core::backup::CollectOutcome> {
    let cli = run.cli();
    let printer = run.printer();
    let (cfg, profile_name, local_resolved) = run.config_and_profile()?;
    let store_hold = run.hold_store();
    // Enforce, like `backup run`: gc deletes files, so it is a mutating
    // surface and a source constraint violation must abort it rather than be
    // recorded and stepped over.
    let (sources, header_modules, backups) =
        restoring_verb_state(run, cfg, local_resolved, printer)?;

    let targets: Vec<&config::BackupSpec> = match name {
        Some(n) => vec![find_backup_spec(&backups, n)?],
        None => backups.iter().collect(),
    };

    let (config_dir, state, state_dir) = unit_context(run, store_hold, targets.iter().copied())?;
    let projections = recorded_projections(Some(state));
    let projected: Vec<config::BackupSpec> = targets
        .iter()
        .map(|spec| cfgd_core::backup::projected_spec(spec, &projections))
        .collect();
    let units: Vec<BackupUnit<'_>> = projected
        .iter()
        .map(|spec| BackupUnit::new(spec, &config_dir, profile_name, &state_dir))
        .collect::<cfgd_core::errors::Result<_>>()?;
    let scan = cfgd_core::backup::orphaned_snapshots(state, &units);
    let actions = scan.action_count();

    let named = name.and_then(|n| targets.iter().find(|spec| spec.name == n));
    // absolute-path-ok: the run header folds its own Source row.
    let unit_source = named.map(|spec| spec.source.posix().to_string());
    let profile_inherits = local_resolved.inherits_chain();
    let profile_reason = run.profile_reason_note();
    let run_ctx = cfgd_core::reconciler::RunContext {
        title: cfgd_core::reconciler::RunTitle::Collect,
        config_path: Some(cli.config.as_path()),
        profile: Some(profile_name),
        profile_reason: profile_reason.as_deref(),
        sources: &sources,
        modules: &header_modules,
        profile_inherits: &profile_inherits,
        trigger: None,
        subject: named.map(|spec| spec.name.as_str()),
        unit_source: unit_source.as_deref(),
    };
    cfgd_core::reconciler::ApplyRun::unplanned(run_ctx, actions).header(printer);
    scan.report_unreadable(printer);

    // The up-to-date verdict is a claim about every declared unit, so a unit
    // nothing could be asked about withholds it: that run settles through the
    // rollup, which prices the unreadable unit as the failure it is.
    if actions == 0 {
        let (role, verdict) = cfgd_core::reconciler::nothing_to_do_verdict(0);
        printer.emit(
            Doc::new()
                .status(role, verdict)
                .with_data(BackupGcOutput::from(
                    &cfgd_core::backup::CollectOutcome::default(),
                )),
        );
        return Ok(cfgd_core::backup::CollectOutcome::default());
    }

    let started = std::time::Instant::now();
    let outcome = cfgd_core::backup::collect_orphans(state, scan, printer);
    cfgd_core::reconciler::render_run_rollup(
        &outcome.tally(),
        cfgd_core::reconciler::RunTitle::Collect,
        printer,
        Some(started.elapsed()),
    );

    printer.emit(Doc::new().with_data(BackupGcOutput::from(&outcome)));
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cfgd_core::backup::{RestoreOutcome, RollbackOutcome};

    fn outcome(error: Option<&str>, restored: bool) -> RestoreOutcome {
        RestoreOutcome {
            name: "docs".to_string(),
            snapshot: "notes.txt.20260101T000000Z".to_string(),
            restored_to: "/home/u/notes.txt".to_string(),
            restored,
            size_bytes: 12,
            safety_copy: None,
            error: error.map(str::to_string),
        }
    }

    /// Drive the real renderer: only a successful restore is easy to stage from
    /// a fixture, so the two trouble arms are reached here rather than through a
    /// golden that could never go red for them.
    fn rendered(outcome: &RestoreOutcome) -> (String, cfgd_core::reconciler::RunTally) {
        let (printer, cap) = Printer::for_test_doc();
        let tally = cfgd_core::backup::report_restore(&printer, outcome);
        drop(printer);
        (cfgd_core::output::strip_ansi(&cap.human()), tally)
    }

    /// The one line naming the restore itself, out of the group's rows.
    fn restore_row(human: &str) -> String {
        human
            .lines()
            .find(|l| l.contains("restore /home"))
            .unwrap_or_else(|| panic!("no restore row in:\n{human}"))
            .to_string()
    }

    #[test]
    fn a_restore_settles_under_its_owner_naming_its_target_in_the_action_row() {
        let (human, tally) = rendered(&outcome(None, true));
        assert!(human.contains("backup:docs"), "{human}");
        let row = restore_row(&human);
        assert!(
            row.contains("restore /home/u/notes.txt from notes.txt.20260101T000000Z")
                && row.contains("12 B"),
            "{row}"
        );
        // The target is IN the subject, the way every file action names what it
        // writes; a `Destination` row under the action is the shape this pins
        // against.
        assert!(
            !human.contains("Destination"),
            "the target belongs in the action row, not on a row under it: {human}"
        );
        assert_eq!(tally.status, cfgd_core::state::ApplyStatus::Success);
        assert_eq!(
            (tally.succeeded, tally.failed, tally.planned_total),
            (1, 0, 1)
        );
    }

    #[test]
    fn a_restore_whose_hooks_failed_leads_with_the_failure_and_keeps_the_size() {
        let (human, tally) = rendered(&outcome(Some("hook exited 1"), true));
        let row = restore_row(&human);
        assert!(
            row.contains("hook exited 1") && row.contains("(12 B)"),
            "{row}"
        );
        // The renderer supplies the one " — " between subject and detail; a
        // second one inside the detail would read as the same separator twice.
        assert_eq!(row.matches(" — ").count(), 1, "{row}");
        // Warn, not Fail: the data is back, and something still needs attention
        // — the same split a dirty `backup run` settles through.
        assert_eq!(tally.status, cfgd_core::state::ApplyStatus::Partial);
        assert_eq!(tally.succeeded, 1);
    }

    #[test]
    fn a_restore_that_did_not_happen_fails_the_run() {
        let (_human, tally) = rendered(&outcome(Some("target busy"), false));
        assert_eq!(tally.status, cfgd_core::state::ApplyStatus::Failed);
        assert_eq!((tally.succeeded, tally.failed), (0, 1));
    }

    fn rollback_outcome(error: Option<&str>, restored: bool) -> RollbackOutcome {
        RollbackOutcome {
            name: "docs".to_string(),
            copy: "/home/u/notes.txt.cfgd-backup".to_string(),
            restored_to: "/home/u/notes.txt".to_string(),
            restored,
            size_bytes: 12,
            safety_copy: None,
            error: error.map(str::to_string),
        }
    }

    /// The rollback twin of [`rendered`], and for the same reason: the two
    /// trouble arms cannot be staged from a fixture.
    fn rendered_rollback(outcome: &RollbackOutcome) -> (String, cfgd_core::reconciler::RunTally) {
        let (printer, cap) = Printer::for_test_doc();
        let tally = cfgd_core::backup::report_rollback(&printer, outcome);
        drop(printer);
        (cfgd_core::output::strip_ansi(&cap.human()), tally)
    }

    fn rollback_row(human: &str) -> String {
        human
            .lines()
            .find(|l| l.contains("rollback /home"))
            .unwrap_or_else(|| panic!("no rollback row in:\n{human}"))
            .to_string()
    }

    #[test]
    fn a_rollback_whose_hooks_failed_leads_with_the_failure_and_keeps_the_size() {
        let (human, tally) = rendered_rollback(&rollback_outcome(Some("hook exited 1"), true));
        let row = rollback_row(&human);
        assert!(
            row.contains("hook exited 1") && row.contains("(12 B)"),
            "{row}"
        );
        assert_eq!(row.matches(" — ").count(), 1, "{row}");
        assert_eq!(tally.status, cfgd_core::state::ApplyStatus::Partial);
        assert_eq!(tally.succeeded, 1);
    }

    #[test]
    fn a_rollback_that_did_not_happen_fails_the_run() {
        let (_human, tally) = rendered_rollback(&rollback_outcome(Some("target busy"), false));
        assert_eq!(tally.status, cfgd_core::state::ApplyStatus::Failed);
        assert_eq!((tally.succeeded, tally.failed), (0, 1));
    }

    /// The arm where the hint matters most: the copy landed and the overlay
    /// then failed, which for a directory unit leaves a mixed tree — so the
    /// line naming the complete copy IS the recovery instruction, and it must
    /// be on screen beside the failure rather than only beside a success.
    #[test]
    fn a_failed_rollback_still_says_where_the_copy_it_took_went() {
        let mut outcome = rollback_outcome(Some("target busy"), false);
        outcome.safety_copy = Some(cfgd_core::reconciler::SidecarOutcome {
            path: std::path::PathBuf::from("/home/u/notes.txt.cfgd-backup.20260101T000000Z"),
            reused: false,
        });
        let (human, tally) = rendered_rollback(&outcome);
        assert_eq!(tally.status, cfgd_core::state::ApplyStatus::Failed);
        assert!(rollback_row(&human).contains("target busy"), "{human}");
        assert!(
            human.contains(
                "Previous contents backed up to /home/u/notes.txt.cfgd-backup.20260101T000000Z"
            ),
            "{human}"
        );
    }

    /// The closing hint is a DISPLAY slot like the rows above it, so a path
    /// under home folds to `~/` there too — a restore that printed
    /// `restore ~/notes.md …` and then `backed up to /home/tj/notes.md.cfgd-backup`
    /// one line below spelled `$HOME` two ways in one report. `-o json` keeps
    /// the absolute path on both verbs.
    #[test]
    fn no_closing_hint_spells_the_home_directory_absolutely() {
        let home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(home.path());
        let home_posix = cfgd_core::to_posix_string(home.path());
        let target = format!("{home_posix}/notes.txt");
        let copy = format!("{target}.cfgd-backup");
        let sidecar = || {
            Some(cfgd_core::reconciler::SidecarOutcome {
                path: std::path::PathBuf::from(&copy),
                reused: false,
            })
        };

        let mut restore = outcome(None, true);
        restore.restored_to = target.clone();
        restore.safety_copy = sidecar();
        let (restore_human, _) = rendered(&restore);
        let restore_payload = serde_json::to_string(&BackupRestoreOutput::from(&restore)).unwrap();

        let mut rollback = rollback_outcome(None, true);
        rollback.copy = copy.clone();
        rollback.restored_to = target.clone();
        rollback.safety_copy = sidecar();
        let (rollback_human, _) = rendered_rollback(&rollback);
        let rollback_payload =
            serde_json::to_string(&BackupRollbackOutput::from(&rollback)).unwrap();

        for (verb, human, payload) in [
            ("restore", restore_human, restore_payload),
            ("rollback", rollback_human, rollback_payload),
        ] {
            assert!(
                human.contains("Previous contents backed up to ~/notes.txt.cfgd-backup"),
                "{verb}'s closing hint folds the home directory:\n{human}"
            );
            assert!(
                !human.contains(&home_posix),
                "{verb} spells a path under home absolutely somewhere its rows fold it:\n{human}"
            );
            assert!(
                payload.contains(&home_posix),
                "{verb}'s `-o json` payload keeps the absolute path:\n{payload}"
            );
        }
    }

    /// Where the displaced contents went is the one thing an operator who
    /// regrets a rollback needs, and the sidecar's own outcome words it.
    #[test]
    fn a_rollback_says_where_the_contents_it_displaced_went() {
        let mut outcome = rollback_outcome(None, true);
        outcome.safety_copy = Some(cfgd_core::reconciler::SidecarOutcome {
            path: std::path::PathBuf::from("/home/u/notes.txt.cfgd-backup.20260101T000000Z"),
            reused: false,
        });
        let (human, _tally) = rendered_rollback(&outcome);
        assert!(
            human.contains(
                "Previous contents backed up to /home/u/notes.txt.cfgd-backup.20260101T000000Z"
            ) && human.contains("cfgd backup rollback docs"),
            "{human}"
        );
    }
}
