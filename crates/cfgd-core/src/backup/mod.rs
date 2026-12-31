//! Declarative backup engine for `spec.backups[]`.
//!
//! One [`BackupUnit`] is one `spec.backups[]` entry bound to the runtime paths
//! it needs (config dir, profile name, state dir). [`run_backup`] executes it:
//! `preBackup` hooks, then an atomic copy of the source into the destination,
//! then `postBackup` hooks, then a recorded run and a retention prune.
//!
//! Snapshot payloads live on the filesystem, never in the state DB — the DB
//! only holds run records, and those records (not a filename glob) are what
//! retention pruning walks.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::PathDisplayExt;
use crate::config::{BackupSpec, ScriptEntry, render_backup_name_pattern};
use crate::errors::{BackupError, Result};
use crate::output::{OwnerLabel, Printer, Role, collapse_to_subject_line};
use crate::reconciler::{
    ReconcileContext, ScriptEnvContext, ScriptPhase, ScriptReport, ScriptSubject, StillDeployed,
    build_script_env, effective_continue_on_error, execute_script, script_default_workdir,
};
use crate::state::{BackupRunDraft, BackupRunRecord, BackupRunStatus, StateStore};

pub mod gc;
pub mod restore;
pub mod rollback;
pub mod schedule;

#[cfg(test)]
mod tests;

pub use gc::{
    CollectOutcome, CollectedSnapshot, OrphanScan, OrphanedSnapshot, UnreadableUnit,
    collect_orphans, orphaned_snapshots,
};
pub use restore::{
    RESTORE_ACTION_COUNT, RestoreOutcome, RestoreTarget, SnapshotInfo, copy_tree_over,
    list_snapshots, report_restore, restore_backup, restore_target, select_snapshot,
};
pub use rollback::{
    RollbackCopy, RollbackOutcome, report_rollback, rollback_backup, rollback_copy,
};
pub use schedule::{
    BackupScheduleProjection, EffectiveSchedule, ScheduleProjections, declared_schedule_owners,
    effective_schedule, next_run_at, projected_spec, record_cluster_schedules,
};

/// The directory in the state directory that holds the snapshots of a backup
/// naming no destination.
pub(crate) const DEFAULT_DESTINATION_SUBDIR: &str = "backups";

/// One `spec.backups[]` entry bound to the runtime context it needs.
///
/// The spec alone is not runnable: the destination default and the hook
/// execution environment both depend on values the config parser cannot know
/// (state dir, config dir, profile name, whether this is an apply or a
/// reconcile). Binding them once here is what keeps every dispatch site — CLI,
/// apply, daemon — from re-deriving them differently.
pub struct BackupUnit<'a> {
    spec: &'a BackupSpec,
    config_dir: &'a Path,
    profile_name: &'a str,
    state_dir: &'a Path,
    context: ReconcileContext,
    abort: Option<&'a crate::AbortFlag>,
    /// What the config still deploys, on a unit bound to an apply.
    ahead_of_apply: Option<Arc<StillDeployed>>,
    source: PathBuf,
    destination: PathBuf,
}

/// Whether `apply` snapshots `spec` as part of its run: a unit with no
/// `schedule` of its own. A scheduled unit runs from the daemon's timer.
pub fn runs_with_apply(spec: &BackupSpec) -> bool {
    spec.schedule.is_none()
}

/// The units of `specs` an apply snapshots before it writes, each with the
/// cadence the last check-in recorded in `store` folded in. A store that
/// cannot be read leaves every unit on what its profile declares.
pub fn specs_run_with_apply(specs: &[BackupSpec], store: &StateStore) -> Vec<BackupSpec> {
    let projections = store.cluster_backup_schedules().unwrap_or_default();
    specs
        .iter()
        .filter(|spec| runs_with_apply(spec))
        .map(|spec| projected_spec(spec, &projections))
        .collect()
}

/// Bind the [`specs_run_with_apply`] units to the apply that runs them. The
/// apply may be what creates a source, so a unit bound here whose source does
/// not exist yet has nothing to back up and does not fail.
///
/// `still_deployed` is [`crate::reconciler::still_deployed`] over the run, asked
/// only when there is a unit to bind. One that fails leaves every file to be
/// copied, and `printer` says so once for the run.
///
/// # Errors
///
/// As [`BackupUnit::new`], on the first unit whose paths need a home that is
/// not set.
#[allow(clippy::too_many_arguments)]
pub fn bind_apply_units<'a>(
    specs: &'a [BackupSpec],
    config_dir: &'a Path,
    profile_name: &'a str,
    state_dir: &'a Path,
    context: ReconcileContext,
    abort: &'a crate::AbortFlag,
    printer: &Printer,
    still_deployed: impl FnOnce() -> Result<StillDeployed>,
) -> Result<Vec<BackupUnit<'a>>> {
    if specs.is_empty() {
        return Ok(Vec::new());
    }
    let deployed = Arc::new(still_deployed().unwrap_or_else(|e| {
        printer.status_simple(
            Role::Warn,
            crate::fold_home_in_text(&format!(
                "Backups of this apply copy files that have not changed, because cfgd could not \
                 read which files it deployed: {}",
                crate::output::collapse_to_subject_line(&e)
            )),
        );
        StillDeployed::default()
    }));
    specs
        .iter()
        .map(|spec| {
            let mut unit = BackupUnit::new(spec, config_dir, profile_name, state_dir)?
                .with_context(context)
                .with_abort(abort);
            unit.ahead_of_apply = Some(Arc::clone(&deployed));
            Ok(unit)
        })
        .collect()
}

impl<'a> BackupUnit<'a> {
    /// Bind `spec` to the runtime paths, in the [`ReconcileContext::Apply`]
    /// context.
    ///
    /// The source and destination are expanded here, once, so every reader of
    /// the unit sees the same paths.
    ///
    /// # Errors
    ///
    /// [`ConfigError::PathHomeUnresolved`](crate::errors::ConfigError::PathHomeUnresolved)
    /// when `spec.source` or `spec.destination` starts with `~` and no home
    /// directory is set.
    pub fn new(
        spec: &'a BackupSpec,
        config_dir: &'a Path,
        profile_name: &'a str,
        state_dir: &'a Path,
    ) -> crate::errors::Result<Self> {
        let (source, declared) = Self::declared_paths(spec)?;
        // The default is derived here, at bind time, because the state dir
        // depends on runtime scope and `CFGD_STATE_DIR`.
        let destination =
            declared.unwrap_or_else(|| state_dir.join(DEFAULT_DESTINATION_SUBDIR).join(&spec.name));
        Ok(Self {
            spec,
            config_dir,
            profile_name,
            state_dir,
            context: ReconcileContext::Apply,
            abort: None,
            ahead_of_apply: None,
            source,
            destination,
        })
    }

    /// The source `spec` declares and the destination it declares (`None`
    /// when it declares none), each with a leading `~` expanded: the paths
    /// [`Self::new`] binds, for a caller that must know the home can hold them
    /// before it builds the unit.
    ///
    /// # Errors
    ///
    /// [`ConfigError::PathHomeUnresolved`](crate::errors::ConfigError::PathHomeUnresolved)
    /// when either starts with `~` and no home directory is set.
    pub fn declared_paths(spec: &BackupSpec) -> crate::errors::Result<(PathBuf, Option<PathBuf>)> {
        let source = crate::expand_tilde(&spec.source, "backup source")?;
        let destination = spec
            .destination
            .as_ref()
            .map(|dir| crate::expand_tilde(dir, "backup destination"))
            .transpose()?;
        Ok((source, destination))
    }

    /// Run under [`ReconcileContext::Reconcile`] instead — the daemon path.
    /// Only affects `$CFGD_CONTEXT` inside the hooks.
    pub fn with_context(mut self, context: ReconcileContext) -> Self {
        self.context = context;
        self
    }

    /// Let SIGINT/SIGTERM cooperatively kill an in-flight hook.
    ///
    /// A `preBackup` that stops a service can run for minutes; without the flag
    /// the executor has no way to learn the operator asked to stop, and Ctrl-C
    /// is ignored until the hook's own timeout fires.
    pub fn with_abort(mut self, abort: &'a crate::AbortFlag) -> Self {
        self.abort = Some(abort);
        self
    }

    /// The spec this unit runs.
    pub fn spec(&self) -> &BackupSpec {
        self.spec
    }

    /// The source path, with a leading `~` expanded.
    pub fn source(&self) -> PathBuf {
        self.source.clone()
    }

    /// The directory snapshots are written into: `spec.destination` when set,
    /// otherwise `<state_dir>/backups/<name>/`.
    pub fn destination_dir(&self) -> PathBuf {
        self.destination.clone()
    }
}

/// A snapshot that landed on disk.
struct Artifact {
    path: PathBuf,
    size_bytes: u64,
}

/// What looking at the source left to do.
enum Taken {
    Copied(Artifact),
    /// A copy would add nothing to the newest snapshot; see [`adds_nothing`].
    Unchanged,
    /// The source does not exist yet, ahead of an apply that may create it.
    SourceMissing,
}

/// One rendered line of a backup unit's run, in the order it was emitted.
///
/// NOT persisted — `backup_runs` keeps its columns; this is what the
/// pseudo-phase's rollup counts and what the run's `RunTally` is built from.
/// A [`BackupRunRecord`] is one row per *unit* and carries no hook counts, so
/// a rollup built from records alone would report one action for a unit that
/// rendered three lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupItem {
    pub label: String,
    pub ok: bool,
}

/// What one unit produced: the row that was written (absent only on the two
/// record-less arms — a `Busy` skip and a state-store failure) and the items
/// that were rendered under it.
#[derive(Debug, Default)]
pub struct BackupRunReport {
    pub record: Option<BackupRunRecord>,
    pub items: Vec<BackupItem>,
    /// Set on the `Busy` skip, so the caller's `-o json` payload keeps the
    /// `"skipped"` status it emits today.
    pub skipped: Option<String>,
    /// Set on the OTHER record-less arm — the state store refused the row — so
    /// the payload can name the failure. Without it the one arm that has no
    /// record would also be the one arm whose `-o json` entry could not say
    /// what went wrong.
    pub error: Option<String>,
    /// How many rows this run's retention prune re-classified
    /// [`BackupRunStatus::Orphaned`] — snapshots a `destination:` change
    /// stranded. Display-only: it is what the run's own note row counts, and
    /// `cfgd backup gc` reads the rows themselves.
    pub orphaned: usize,
}

impl BackupRunReport {
    /// Whether this unit's work completed with nothing left to copy. A skip is
    /// not clean: the unit the caller asked for did not run here.
    pub fn is_clean(&self) -> bool {
        self.skipped.is_none() && self.record.as_ref().is_some_and(BackupRunRecord::is_clean)
    }
}

/// Which side of the backup a hook list is running for.
///
/// Reaches `preBackup` / `postBackup` hooks as `CFGD_OPERATION`. The two
/// operations share one hook list — the unit declares it once — so a hook that
/// must behave differently when data is coming *back* has nothing else to
/// branch on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupOperation {
    /// A snapshot is being taken (`cfgd backup run`, apply, and the daemon
    /// timer).
    Backup,
    /// A snapshot is being put back (`cfgd backup restore`).
    Restore,
    /// The pre-restore sidecar is being put back over the source
    /// (`cfgd backup rollback`).
    Rollback,
}

impl BackupOperation {
    /// The `CFGD_OPERATION` value hooks see.
    pub fn display_name(self) -> &'static str {
        match self {
            BackupOperation::Backup => "backup",
            BackupOperation::Restore => "restore",
            BackupOperation::Rollback => "rollback",
        }
    }
}

/// Run one backup unit end to end and record the outcome.
///
/// # Failure semantics
///
/// An **operational** failure is reported through the returned record, not
/// through `Err`: the caller needs the run's id and destination either way, and
/// a `Err` would throw both away. `Err` is reserved for failures that prevent
/// the run from being *recorded at all* (a state-DB error) — at that point
/// there is no record to return.
///
/// - A `preBackup` hook failure aborts the **snapshot**: no copy is attempted
///   and the run is recorded `Failed` with no artifact. It does not abort the
///   unit — see the next rule.
/// - `postBackup` hooks are attempted on **every** path: after a good copy,
///   after a failed copy, and after a failed `preBackup`. They are normally the
///   counterpart that restarts whatever `preBackup` stopped, and a hook list
///   that failed halfway (service already down, flush failed) is exactly when
///   leaving them unrun strands the machine.
/// - A `postBackup` failure *after a good copy* leaves the run `Success` with
///   [`BackupRunRecord::error`] set. The snapshot is complete and restorable,
///   so it must stay retention-eligible; marking the run `Failed` would strand
///   a valid artifact that pruning can never reclaim. Callers gate their exit
///   code on [`BackupRunRecord::is_clean`], which is false for such a run.
///
/// Every failure of a run is joined into `error` with `; ` — a pre-hook, copy,
/// and post-hook failure in one run all reach the record.
///
/// # Runs that copy nothing
///
/// - A source holding exactly what the newest snapshot holds is recorded
///   [`BackupRunStatus::Unchanged`]: no snapshot, no prune. `preBackup` hooks
///   run ahead of that comparison because a hook may write the source (a
///   database dump, a journal checkpoint), and `postBackup` then runs to undo
///   them. A unit declaring no `preBackup` runs no hook. A unit bound by
///   [`bind_apply_units`] counts a file that holds what cfgd last wrote there
///   as unchanged too, while the config still deploys it.
/// - A unit bound by [`bind_apply_units`] whose source does not exist is
///   recorded [`BackupRunStatus::SourceMissing`], which is clean: the apply it
///   runs ahead of may be what creates the source. A `preBackup` list still
///   gets the chance to create it, and a hook failing over a source that is
///   not there fails nothing. Every other run on a missing source is `Failed`.
///
/// Retention pruning runs after the record of a new snapshot or a failure is
/// written, so the run just taken counts toward `spec.retention`.
///
/// # Serialization
///
/// The unit's lock (`<state_dir>/locks/backup-<name>.lock`) is held for the
/// whole run, hooks included. One unit therefore has exactly one writer no
/// matter which surface dispatched it — a scheduled fire that lands on top of a
/// `cfgd backup run` gets [`BackupError::Busy`] rather than a second staging
/// tree in the same directory. Different units are unaffected: each takes its
/// own lock and they still run concurrently.
pub fn run_backup(
    unit: &BackupUnit<'_>,
    store: &StateStore,
    printer: &Printer,
    report: &mut BackupRunReport,
) -> Result<BackupRunRecord> {
    let _lock = acquire_unit_lock(unit)?;
    let spec = unit.spec;
    let started_at = crate::utc_now_iso8601();
    let source = unit.source();

    let hooks_first = !spec.pre_backup.is_empty();
    let started_missing = unit.ahead_of_apply.is_some() && is_absent(&source);
    let mut pre_error = run_hooks_for(
        unit,
        &spec.pre_backup,
        ScriptPhase::PreBackup,
        BackupOperation::Backup,
        started_missing,
        printer,
        &mut report.items,
    )
    .err();
    let still_missing = started_missing && is_absent(&source);
    // A failed `preBackup` means the source is not in the state the hook was
    // meant to put it in, so a snapshot of it would be untrustworthy.
    let copy = match pre_error {
        _ if still_missing => Some(Ok(Taken::SourceMissing)),
        Some(_) => None,
        None => {
            // Retired silently on BOTH outcomes: the snapshot's own line is
            // rendered after this function returns, so a settled spinner here
            // would print a second row for the same copy.
            let sp = printer.spinner(format!("Snapshotting {}", spec.name));
            let taken = take_snapshot(unit, &source, store);
            sp.finish_silent();
            Some(taken)
        }
    };
    // No snapshot item here: the snapshot's LINE is rendered after this
    // function returns — by `report_backup_record` on a recorded run, or by
    // `run_backup_group`'s failure arm when the row could not be written at
    // all — and the rollup counts lines, not intentions. Minting the item at
    // the site that emits the line is what keeps the two equal on the arm
    // where this function returns `Err` after the copy already succeeded.
    let copied_nothing = matches!(copy, Some(Ok(Taken::Unchanged | Taken::SourceMissing)));
    let mut post_error = if copied_nothing && !hooks_first {
        None
    } else {
        run_hooks_for(
            unit,
            &spec.post_backup,
            ScriptPhase::PostBackup,
            BackupOperation::Backup,
            still_missing,
            printer,
            &mut report.items,
        )
        .err()
    };
    if still_missing {
        pre_error = None;
        post_error = None;
        report.items.retain(|item| item.ok);
    }

    let (record, orphaned) = record_run(
        store,
        unit,
        printer,
        &source,
        started_at,
        RunOutcome {
            pre_error,
            copy,
            post_error,
        },
    )?;
    report.orphaned = orphaned;
    Ok(record)
}

/// What the three mutating steps of a run produced, before any of it is
/// collapsed into a record. `copy` is `None` when the snapshot was skipped
/// outright rather than attempted and failed.
struct RunOutcome {
    pre_error: Option<BackupError>,
    copy: Option<std::result::Result<Taken, BackupError>>,
    post_error: Option<BackupError>,
}

/// Whether nothing at all stands at `path`. A symlink leading nowhere stands
/// there and cannot be read, which is a different answer.
fn is_absent(path: &Path) -> bool {
    path.symlink_metadata()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// The snapshot line's subject: `snapshot <destination file name>`, or the bare
/// `snapshot` when nothing was captured.
///
/// The file-name COMPONENT, never the whole path: `namePattern` may nest
/// (`daily/{filename}.{timestamp}`), and the file name is also what `cfgd
/// backup restore --at` asks the operator to type. The ONE derivation, shared
/// by the rendered line, by the item the rollup counts, and — through
/// [`predicted_snapshot_subject`] — by the alignment column the pseudo-phase
/// sizes before the first hook runs.
fn snapshot_subject(destination: Option<&Path>) -> String {
    match destination.and_then(|p| p.file_name()) {
        Some(name) => format!("snapshot {}", name.to_string_lossy()),
        None => "snapshot".to_string(),
    }
}

/// The collect line's subject: `remove <snapshot file name>`.
///
/// The fourth member of the family [`snapshot_subject`], [`restore_subject`]
/// and [`rollback_subject`] belong to, built to the same rule: a lowercase
/// verb head and the file NAME the row records, never its whole path — the
/// path is what the run's own group and the unit's destination already state,
/// and the name is what `cfgd backup list <name> --snapshots` spells.
pub(super) fn collect_subject(snapshot: &Path) -> String {
    match snapshot.file_name() {
        Some(name) => format!("remove {}", name.to_string_lossy()),
        None => "remove snapshot".to_string(),
    }
}

/// The restore line's subject: `restore <target> from <snapshot name>`.
///
/// Sited beside [`snapshot_subject`] because the two rows are the two mutating
/// verbs of one command settling in one slot, and they already share their
/// role ([`outcome_role`]) and their detail ([`outcome_detail`]): the subject
/// was the one slot of the three left per call site, and it shipped as
/// `Restored from …` under a `snapshot …` twenty lines up. An action row's
/// subject is a lowercase verb head — `create`, `skip`, `brew install`,
/// `snapshot` — and the sentence-case, past-tense grammar belongs to the
/// result line a run CLOSES on, never to the rows its body is made of.
///
/// The target is IN the subject, the way `create ~/.zshrc` names what it
/// writes: a `Destination` row hung under the action put the one fact a
/// reader checks first on a muted line below the verdict about it. The unit's
/// declared source is the run header's (`Source`), never a row under the
/// action either.
pub(super) fn restore_subject(target: &str, snapshot: &str) -> String {
    format!(
        "restore {} from {snapshot}",
        crate::fold_home_in_text(target)
    )
}

/// The rollback line's subject: `rollback <target> from <copy file name>`.
///
/// The third member of the family [`snapshot_subject`] and [`restore_subject`]
/// belong to, and built to the same rule: a lowercase verb head, the target it
/// WRITES, and what it wrote from. The copy's file NAME, never its path — it
/// sits beside the target the subject already names, and the run header's
/// `Source` row states the unit's own path.
pub(super) fn rollback_subject(target: &str, copy: &str) -> String {
    format!("rollback {} from {copy}", crate::fold_home_in_text(target))
}

/// The width the snapshot line will occupy, derived before the run.
///
/// `namePattern`, the unit name and the source's file name all come from the
/// spec, and `{timestamp}` is fixed-width (`BACKUP_TIMESTAMP_FORMAT` renders 16
/// characters for every instant), so the subject is exact for every run that
/// takes the name it rendered. The `{filename}` fallback is [`snapshot_name`]'s
/// own — the unit's name when the source has no final component — because the
/// empty string a `file_name()`-only derivation would substitute is narrower
/// than what the run will print, and narrower is the direction that mis-aligns
/// the column.
///
/// **The one exception is a [`uniquify`] collision.** When the rendered name is
/// already taken — two runs of one unit inside the same second, or a
/// `namePattern` carrying no `{timestamp}` — the run publishes `<name>-1`…
/// `<name>-N` instead, and that line's subject is 2 to 5 characters wider than
/// the column it was measured for, so its detail sits one step past the other
/// lines'. Deliberately not budgeted for: reserving the widest suffix would
/// widen every group in every run for a name that is otherwise never printed,
/// and the collision announces itself in the name. Whether the collision fires
/// depends on what is on disk when the copy runs, which is after the column has
/// to exist, so no prediction can be exact here.
fn predicted_snapshot_subject(unit: &BackupUnit<'_>) -> String {
    let spec = unit.spec;
    let source = unit.source();
    let filename = source
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_else(|| spec.name.clone());
    let rendered = crate::config::render_backup_name_pattern(
        &spec.name_pattern,
        &spec.name,
        &filename,
        // Any instant renders the same width, so the value is irrelevant and
        // only its shape matters.
        &crate::utc_now_backup_stamp(),
    );
    snapshot_subject(Some(Path::new(&rendered)))
}

/// The labels the `Backups` pseudo-phase's alignment column is measured over:
/// one per hook entry, plus the unit's predicted snapshot line.
///
/// The same strings the run will emit — the hook subjects come from
/// [`hook_script_subject`](crate::reconciler::hook_script_subject), which is
/// also what `ScriptStatus::new` composes each hook's line from, so the column
/// cannot be sized against a label no line reaches.
pub fn backup_unit_labels(unit: &BackupUnit<'_>) -> Vec<String> {
    let spec = unit.spec;
    let mut labels: Vec<String> = Vec::new();
    for (phase, entries) in [
        (ScriptPhase::PreBackup, &spec.pre_backup),
        (ScriptPhase::PostBackup, &spec.post_backup),
    ] {
        for entry in entries {
            labels.push(hook_item_label(&phase, entry));
        }
    }
    labels.push(predicted_snapshot_subject(unit));
    labels
}

/// One hook's line, as both the alignment column and the rollup's item see it.
fn hook_item_label(phase: &ScriptPhase, entry: &ScriptEntry) -> String {
    crate::reconciler::hook_script_subject(phase.display_name(), entry.run_str()).to_string()
}

/// Render one unit's owner group and return what it produced.
///
/// The ONE backup renderer: `cfgd backup run`, apply's pending backups and the
/// daemon's scheduled fire all call it, so a unit cannot look different
/// depending on which surface dispatched it — the property
/// [`report_backup_record`] already carried, extended to the group and to the
/// items its rollup counts.
///
/// The two record-less arms render inside the group like every other row, with
/// the same `snapshot` subject the no-artifact row uses: naming the unit in the
/// group heading and again in the subject is the duplication the owner model
/// exists to remove. A `Busy` skip is `Role::Skipped` and moves no count — it
/// is the one-writer-per-unit rule working, not a failure — while a
/// state-store failure is `Role::Fail` and does.
pub fn run_backup_group(
    unit: &BackupUnit<'_>,
    store: &StateStore,
    phase: &crate::reconciler::PseudoPhase<'_>,
    width: usize,
    printer: &Printer,
) -> BackupRunReport {
    let group = phase.owner(&crate::reconciler::Owner::backup(&unit.spec.name), width);
    let mut report = BackupRunReport::default();
    match run_backup(unit, store, printer, &mut report) {
        Ok(record) => {
            report.items.extend(report_backup_record(printer, &record));
            report.record = Some(record);
            if report.orphaned > 0 {
                group.status_simple(
                    Role::Warn,
                    orphan_note(report.orphaned, &unit.spec.name, &unit.destination_dir()),
                );
            }
        }
        Err(crate::errors::CfgdError::Backup(BackupError::Busy { holder, .. })) => {
            group
                .status(Role::Skipped, snapshot_subject(None))
                .detail(format!("already running ({holder})"));
            report.skipped = Some(holder);
        }
        Err(e) => {
            let detail = collapse_to_subject_line(&e);
            group
                .status(Role::Fail, snapshot_subject(None))
                .detail(&detail);
            report.items.push(BackupItem {
                label: snapshot_subject(None),
                ok: false,
            });
            report.error = Some(detail);
        }
    }
    report
}

/// The role a completed backup-engine outcome settles as.
///
/// `is_clean()` is the exit-code predicate, and the human line uses the same
/// three-way split: a fully clean outcome is Ok, one whose artifact landed but
/// whose hooks failed is Warn (the data is there, but something needs
/// attention), and one that produced no artifact at all is Fail. `run_backup`
/// and `restore_backup` are the two mutating verbs of one command and both
/// settle here, so a fourth outcome cannot be worded twice.
pub(super) fn outcome_role(clean: bool, produced_artifact: bool) -> Role {
    if clean {
        Role::Ok
    } else if produced_artifact {
        Role::Warn
    } else {
        Role::Fail
    }
}

/// The one detail slot a completed backup-engine outcome carries.
///
/// **Size versus error — the error wins, and the size joins it.** Both can be
/// present at once: `record_run` sets `Success` whenever an artifact exists and
/// still joins any hook failures into `error`, so a `postBackup` failure after a
/// good snapshot carries both. The error leads because it is what the reader
/// must act on; the size stays because it is the evidence that the payload
/// itself landed. `None` is a row with nothing to qualify it, which renders as
/// a bare status line.
pub(super) fn outcome_detail(error: Option<&str>, size: Option<String>) -> Option<String> {
    match (error, size) {
        (Some(e), Some(size)) => Some(format!("{} ({size})", collapse_to_subject_line(e))),
        (Some(e), None) => Some(collapse_to_subject_line(e)),
        (None, size) => size,
    }
}

/// The note row a restore or a rollback leaves when it displaced live data:
/// where the previous contents went, and how to put them back.
///
/// `report_restore` and `report_rollback` are the two mutating verbs that
/// take a safety copy, and both close on this one sentence so a wording edit
/// cannot land in one and not the other. The verb inside `safety.detail()`
/// is the sidecar's own — a copy that was REUSED must not read as one written
/// this time. A row, so no hint setting hides it: it names the path holding the
/// reader's own data, which is the whole value of the run that displaced it.
// note-row-ok: a note beside the run's rows, so it states a sentence; an
// action row takes the lowercase imperative
pub(super) fn safety_copy_note(safety: &crate::reconciler::SidecarOutcome, name: &str) -> String {
    format!(
        "Previous contents {}; put them back with `cfgd backup rollback {name}`",
        safety.detail()
    )
}

/// Join a run's failures, write its record, and prune to `spec.retention`.
///
/// Report a completed run on the status line every surface shares. `cfgd
/// apply`, `cfgd backup run`, and the daemon's scheduled fire all render
/// through here so a run cannot look different depending on which surface
/// produced it; the role and the detail are `outcome_role`'s and
/// `outcome_detail`'s.
///
/// Returns the [`BackupItem`] for the line it just emitted, so the rollup counts
/// from the same value the screen was written from. A recorded run always
/// renders exactly one line here — the run whose `preBackup` hook aborted the
/// snapshot included, which reports `Fail` against a bare `snapshot` subject —
/// and the item is `ok` exactly when that line is not a failure. A clean run
/// that copied nothing settles a skip, which is no item: the run's tally counts
/// it as skipped.
#[must_use = "the item is what the rollup counts; push it onto the report"]
pub fn report_backup_record(printer: &Printer, record: &BackupRunRecord) -> Option<BackupItem> {
    let subject = snapshot_subject(record.destination_path.as_deref().map(Path::new));
    if record.is_clean() && record.status.copied_nothing() {
        let detail = match record.status {
            BackupRunStatus::SourceMissing => format!(
                "nothing to back up: {} does not exist",
                crate::fold_home_in_text(&record.source)
            ),
            _ => "unchanged since the newest snapshot or since cfgd wrote it".to_string(),
        };
        printer
            .status(Role::Skipped, subject.as_str())
            .detail(detail);
        return None;
    }
    // An unchanged source is still held by the newest snapshot, so a hook that
    // failed around it is the same attention-needed outcome as one that failed
    // around a good copy.
    let role = outcome_role(record.is_clean(), record.status != BackupRunStatus::Failed);
    let detail = outcome_detail(
        record.error.as_deref(),
        record.size_bytes.map(crate::format_bytes),
    );
    match detail {
        Some(detail) => {
            printer.status(role, subject.as_str()).detail(detail);
        }
        None => printer.status_simple(role, subject.as_str()),
    }
    Some(BackupItem {
        label: subject,
        ok: role != Role::Fail,
    })
}

/// The tail of [`run_backup`] that produces the `backup_runs` row: status,
/// error joining, and the retention prune that follows every recorded run.
///
/// Returns the row and how many rows that prune re-classified
/// [`BackupRunStatus::Orphaned`], which the caller words as a note row once
/// the unit's own row is on screen.
fn record_run(
    store: &StateStore,
    unit: &BackupUnit<'_>,
    printer: &Printer,
    source: &Path,
    started_at: String,
    outcome: RunOutcome,
) -> Result<(BackupRunRecord, usize)> {
    let mut failures = Vec::new();
    if let Some(e) = outcome.pre_error {
        failures.push(collapse_to_subject_line(&e));
    }
    let (status, artifact) = match outcome.copy {
        Some(Ok(Taken::Copied(artifact))) => (BackupRunStatus::Success, Some(artifact)),
        Some(Ok(Taken::Unchanged)) => (BackupRunStatus::Unchanged, None),
        Some(Ok(Taken::SourceMissing)) => (BackupRunStatus::SourceMissing, None),
        Some(Err(e)) => {
            failures.push(collapse_to_subject_line(&e));
            (BackupRunStatus::Failed, None)
        }
        None => (BackupRunStatus::Failed, None),
    };
    if let Some(e) = outcome.post_error {
        failures.push(collapse_to_subject_line(&e));
    }
    let error = (!failures.is_empty()).then(|| failures.join("; "));

    let draft = BackupRunDraft {
        name: unit.spec.name.clone(),
        source: crate::to_posix_string(source),
        destination_path: artifact
            .as_ref()
            .map(|a| crate::to_posix_string(a.path.as_path())),
        size_bytes: artifact.as_ref().map(|a| a.size_bytes),
        status,
        error,
        started_at,
        finished_at: crate::utc_now_iso8601(),
    };
    let record = store.record_backup_run(&draft)?;
    if status.copied_nothing() {
        // A run every reconcile tick would otherwise grow the table without
        // limit, and the prune that bounds it must not run here.
        if let Err(e) = store.drop_earlier_idle_backup_runs(&record) {
            // tracing-ok: the row reports the backup; nothing reports a history write
            tracing::warn!(
                backup = %record.name,
                error = %e,
                "could not drop the earlier backup runs that copied nothing",
            );
        }
        return Ok((record, 0));
    }
    let orphaned = prune_retention(store, unit, printer);
    Ok((record, orphaned))
}

/// Take the unit's exclusive lock, translating a held lock into the
/// backup-shaped [`BackupError::Busy`].
///
/// `ApplyLockHeld` is the generic primitive's error; surfacing it verbatim
/// would tell an operator their *apply* lock is held, which is a different
/// mutex with different advice.
fn acquire_unit_lock(unit: &BackupUnit<'_>) -> Result<crate::FileLockGuard> {
    crate::acquire_backup_lock(unit.state_dir, &unit.spec.name).map_err(|e| match e {
        crate::errors::CfgdError::State(crate::errors::StateError::ApplyLockHeld { holder }) => {
            BackupError::Busy {
                name: unit.spec.name.clone(),
                holder,
            }
            .into()
        }
        other => other,
    })
}

// ---------------------------------------------------------------------------
// Hooks
// ---------------------------------------------------------------------------

/// Run one hook list through the shared script executor.
///
/// `script_dir` is the config directory: `spec.backups[]` is profile-declared,
/// so a relative `run:` resolves against the config tree — the same anchoring
/// `PatchBinding::profile` uses for a profile-declared file. Entries honour
/// `continueOnError`, so a hook list can be told to press on past a failure;
/// the first failure is still what the caller sees.
fn run_hooks(
    unit: &BackupUnit<'_>,
    entries: &[ScriptEntry],
    phase: ScriptPhase,
    operation: BackupOperation,
    printer: &Printer,
    items: &mut Vec<BackupItem>,
) -> std::result::Result<(), BackupError> {
    run_hooks_for(unit, entries, phase, operation, false, printer, items)
}

/// [`run_hooks`], where `source_missing` makes every failure one the list
/// carries on from: a hook that quiesces a source has nothing to quiesce when
/// there is none, and its row must not read as the run's failure.
fn run_hooks_for(
    unit: &BackupUnit<'_>,
    entries: &[ScriptEntry],
    phase: ScriptPhase,
    operation: BackupOperation,
    source_missing: bool,
    printer: &Printer,
    items: &mut Vec<BackupItem>,
) -> std::result::Result<(), BackupError> {
    if entries.is_empty() {
        return Ok(());
    }
    let path_dirs: Vec<String> = crate::bootstrapped_path_dirs()
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let mut env = build_script_env(&ScriptEnvContext {
        config_dir: unit.config_dir,
        profile_name: unit.profile_name,
        context: unit.context,
        phase: &phase,
        module_name: None,
        module_dir: None,
        path_dirs: &path_dirs,
    });
    // `CFGD_PHASE` names the hook list (`preBackup`/`postBackup`) and is the
    // same for both operations — the list is declared once and reused. A hook
    // that must quiesce for a snapshot but drop-and-recreate for a restore can
    // only branch if something distinguishes them, so the operation rides
    // alongside rather than overloading the phase.
    env.push((
        crate::CFGD_OPERATION_ENV.to_string(),
        operation.display_name().to_string(),
    ));
    let working_dir = script_default_workdir(unit.config_dir);
    let mut first_error: Option<BackupError> = None;

    for entry in entries {
        // Computed once, before the call: the value IS the arm's whole
        // meaning, and `execute_script` needs it to decide whether its single
        // line reads as fatal. Evaluating it again after the failure is what
        // let the role and the control flow disagree.
        let non_fatal = source_missing || effective_continue_on_error(entry, &phase);
        let outcome = execute_script(
            entry,
            unit.config_dir,
            &working_dir,
            &env,
            crate::PROFILE_SCRIPT_TIMEOUT,
            printer,
            None,
            unit.abort,
            ScriptReport {
                subject: ScriptSubject::Hook(phase.display_name()),
                non_fatal,
                ..ScriptReport::default()
            },
        );
        // One item per hook, pushed as it completes — the fatal one included,
        // because its line was rendered before this function returned.
        items.push(BackupItem {
            label: hook_item_label(&phase, entry),
            ok: outcome.is_ok(),
        });
        if let Err(e) = outcome {
            let failure = BackupError::HookFailed {
                name: unit.spec.name.clone(),
                phase: phase.display_name(),
                message: collapse_to_subject_line(&e),
            };
            if !non_fatal {
                return Err(failure);
            }
            // No second line: `execute_script` has already emitted this hook's
            // one status, at `Role::Warn` because `non_fatal` rode in on the
            // report. A softer re-render here would make one hook two lines
            // and repeat what the owner heading now says.
            first_error.get_or_insert(failure);
        }
    }

    first_error.map_or(Ok(()), Err)
}

// ---------------------------------------------------------------------------
// Copy
// ---------------------------------------------------------------------------

/// Copy `source` into the destination directory under its rendered name, unless
/// a copy would add nothing to the newest snapshot ([`adds_nothing`]). A unit
/// with no snapshot yet is always copied.
fn take_snapshot(
    unit: &BackupUnit<'_>,
    source: &Path,
    store: &StateStore,
) -> std::result::Result<Taken, BackupError> {
    let spec = unit.spec;
    let meta = match std::fs::metadata(source) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(BackupError::SourceMissing {
                name: spec.name.clone(),
                path: source.to_path_buf(),
            });
        }
        Err(e) => {
            return Err(BackupError::SourceUnreadable {
                name: spec.name.clone(),
                path: source.to_path_buf(),
                source: e,
            });
        }
    };

    let destination = unit.destination_dir();
    // A destination under the source turns the copy into a tree that grows into
    // itself: the walk finds its own output and descends forever. Both operands
    // are symlink-resolved, because a `destination` that is lexically disjoint
    // from the source (`~/link/backups` where `~/link` -> `~/Pictures`) is still
    // physically inside it. Checked before any filesystem write, so a
    // misconfiguration costs nothing.
    let real_source = crate::resolve_existing_ancestor(source);
    if is_at_or_within(
        &crate::resolve_existing_ancestor(&destination),
        &real_source,
    ) {
        return Err(BackupError::DestinationInsideSource {
            name: spec.name.clone(),
            source_path: source.to_path_buf(),
            destination,
        });
    }

    let rendered = destination.join(snapshot_name(spec, source)?);
    // A snapshot path that is (or contains) the source would have the source
    // deleted by `remove_existing` on the way to publishing the snapshot, and
    // would later be deleted outright by retention pruning. Judged on the
    // rendered name, before uniquifying: a pattern that names the source is a
    // misconfiguration to report, not something to quietly sidestep by writing
    // `<source>-1` beside it on every run.
    if is_at_or_within(&real_source, &crate::resolve_existing_ancestor(&rendered)) {
        return Err(BackupError::SnapshotCollidesWithSource {
            name: spec.name.clone(),
            source_path: source.to_path_buf(),
            snapshot: rendered,
        });
    }
    if let (Some(limits), Some(_), Some(dir)) = (&spec.limits, &spec.destination, rendered.parent())
    {
        store
            .check_delivery(limits, dir, crate::composition::Followed::Whole)
            .map_err(|e| BackupError::DestinationNotAllowed {
                name: spec.name.clone(),
                source: Box::new(e),
            })?;
    }
    // Anything that cannot be compared is copied: a needless snapshot costs
    // space, a missing one costs the data.
    let snapshots = list_snapshots(unit, store).unwrap_or_default();
    let cfgds = unit.ahead_of_apply.as_deref().map(|still| CfgdsWrites {
        store,
        still,
        source,
        snapshots: &snapshots,
    });
    if snapshots
        .first()
        .is_some_and(|newest| adds_nothing(source, &newest.path, cfgds.as_ref()).unwrap_or(false))
    {
        return Ok(Taken::Unchanged);
    }
    // Only ever yields a path nothing occupies, so it can never select the
    // source either — the source exists by the time this runs.
    let target = uniquify(&spec.name, rendered)?;

    let copy_failed = |e: std::io::Error| BackupError::CopyFailed {
        name: spec.name.clone(),
        path: target.clone(),
        source: e,
    };

    crate::ensure_parent_dir(&target).map_err(copy_failed)?;
    // The default destination lives under the state dir and holds copies of
    // whatever the user pointed at — possibly `~/.ssh`. Owner-only keeps a
    // sensitive snapshot from being readable through a 0755 parent even though
    // the snapshot itself carries the source's mode, and on Windows is the
    // access list the snapshot inherits. An explicit `destination:` is the
    // user's own directory and keeps their umask.
    if spec.destination.is_none() {
        restrict_to_owner(&destination);
    }

    let size_bytes = if meta.is_dir() {
        copy_dir_snapshot(source, &target).map_err(copy_failed)?
    } else {
        copy_file_snapshot(source, &meta, &target).map_err(copy_failed)?
    };

    Ok(Taken::Copied(Artifact {
        path: target,
        size_bytes,
    }))
}

/// What tells a file cfgd wrote from one somebody changed, ahead of an apply.
struct CfgdsWrites<'a> {
    store: &'a StateStore,
    still: &'a StillDeployed,
    /// The unit's source, and every snapshot of it there is.
    source: &'a Path,
    snapshots: &'a [SnapshotInfo],
}

/// Whether a copy of `source` would keep nothing `snapshot` does not hold: the
/// same entries, bytes and (on Unix) modes, the symlinks a snapshot leaves out
/// ignored.
///
/// With `cfgds`, a file the config still deploys and nobody has changed since
/// adds nothing either, because cfgd can deploy it again. Copying one would let
/// `retention` prune the edit the last apply replaced. One that cfgd changed part
/// of, or wrote outside a deploy, adds nothing while any snapshot of the unit
/// holds its content, or the content it was made from. A symlink standing where
/// `snapshot` holds an entry is judged the same way, since a copy would leave it
/// out.
///
/// `source` is followed when it is itself a symlink, as the copy follows it.
/// The bytes are compared directly, which stops at the first difference where
/// a digest reads both sides to the end; sizes are compared first, so a file
/// whose size changed is read only for `cfgds`.
fn adds_nothing(
    source: &Path,
    snapshot: &Path,
    cfgds: Option<&CfgdsWrites<'_>>,
) -> std::io::Result<bool> {
    let now = std::fs::metadata(source)?;
    let kept = match snapshot.symlink_metadata() {
        Ok(kept) => Some(kept),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    #[cfg(unix)]
    let same_mode = {
        use std::os::unix::fs::PermissionsExt;
        kept.as_ref()
            .is_some_and(|kept| now.permissions().mode() == kept.permissions().mode())
    };
    #[cfg(not(unix))]
    let same_mode = true;
    if now.is_file() {
        if let Some(kept) = &kept
            && kept.is_file()
            && same_mode
            && now.len() == kept.len()
            && same_bytes(source, snapshot)?
        {
            return Ok(true);
        }
        return match cfgds {
            Some(cfgds) if cfgds.still.covers(source) => is_as_cfgd_left_it(source, cfgds),
            _ => Ok(false),
        };
    }
    if !now.is_dir() {
        return Ok(false);
    }
    let names = entries_a_snapshot_holds(source)?;
    match kept {
        Some(kept) if kept.is_dir() && same_mode => {
            for gone in entries_a_snapshot_holds(snapshot)?.difference(&names) {
                if cfgds.is_none() || !source.join(gone).is_symlink() {
                    return Ok(false);
                }
            }
        }
        // cfgd makes the directories its files go in, so a new one is judged
        // by the files in it, and one holding none is somebody else's.
        None if !names.is_empty() => {}
        _ => return Ok(false),
    }
    for name in names {
        if !adds_nothing(&source.join(&name), &snapshot.join(&name), cfgds)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether the file `path` holds what the state store records cfgd leaving
/// there, and that content can be had again. A file it has no record of is not
/// cfgd's.
fn is_as_cfgd_left_it(path: &Path, cfgds: &CfgdsWrites<'_>) -> std::io::Result<bool> {
    let store = cfgds.store;
    // The other hashes were taken when a run ended, over whatever was there by
    // then, so they answer only for a path no write recorded one for.
    let written = store.written_file(path).map_err(std::io::Error::other)?;
    let (hash, needs) = written.map_or((None, None), |file| (file.hash, file.needs_one_of));
    let recorded = match hash {
        Some(hash) => vec![hash],
        None if needs.is_some() => return Ok(false),
        None => store
            .deployed_hashes_for_path(&crate::to_posix_fs_key(path))
            .map_err(std::io::Error::other)?,
    };
    // A file cfgd found as declared, or wrote before it kept this, has no list.
    let needs = needs.or_else(|| cfgds.still.only_edits(path).then(|| recorded.clone()));
    if recorded.is_empty() {
        return Ok(false);
    }
    Ok(crate::capture_file_resolved_state(path)?
        .is_some_and(|now| recorded.contains(&now.content_hash))
        && needs.is_none_or(|needs| cfgds.a_snapshot_holds(path, &needs)))
}

impl CfgdsWrites<'_> {
    /// Whether some snapshot has, at `path` in the source, content hashing to one
    /// of `hashes`.
    fn a_snapshot_holds(&self, path: &Path, hashes: &[String]) -> bool {
        self.snapshots.iter().any(|snapshot| {
            let copy = match path.strip_prefix(self.source) {
                Ok(below) if !below.as_os_str().is_empty() => snapshot.path.join(below),
                _ => snapshot.path.clone(),
            };
            crate::hash_of_file(&copy).is_ok_and(|held| hashes.contains(&held))
        })
    }
}

/// The names under `dir` that [`crate::copy_dir_recursive`] copies.
fn entries_a_snapshot_holds(
    dir: &Path,
) -> std::io::Result<std::collections::BTreeSet<std::ffi::OsString>> {
    let mut names = std::collections::BTreeSet::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_symlink() {
            names.insert(entry.file_name());
        }
    }
    Ok(names)
}

fn same_bytes(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::io::BufRead;
    const CHUNK: usize = 64 * 1024;
    let mut a = std::io::BufReader::with_capacity(CHUNK, std::fs::File::open(a)?);
    let mut b = std::io::BufReader::with_capacity(CHUNK, std::fs::File::open(b)?);
    loop {
        let (left, right) = (a.fill_buf()?, b.fill_buf()?);
        let shared = left.len().min(right.len());
        if shared == 0 {
            return Ok(left.is_empty() && right.is_empty());
        }
        if left[..shared] != right[..shared] {
            return Ok(false);
        }
        a.consume(shared);
        b.consume(shared);
    }
}

/// How many `-N` suffixes [`uniquify`] will try before giving up.
const SNAPSHOT_NAME_ATTEMPTS: u32 = 1000;

/// The first free path in the `<name>`, `<name>-1`, `<name>-2`, … series.
///
/// `{timestamp}` renders at one-second resolution, so two runs of one unit
/// inside the same second render the same name. Publishing both there would
/// leave two `backup_runs` rows pointing at a single payload: the snapshot lists
/// twice, and when the older row falls out of retention the prune deletes the
/// payload the *newer* row still claims — the surviving row then names a
/// snapshot that is gone. One payload per row is what makes retention and
/// restore agree, so a collision takes a new name instead of overwriting.
fn uniquify(name: &str, target: PathBuf) -> std::result::Result<PathBuf, BackupError> {
    if target.symlink_metadata().is_err() {
        return Ok(target);
    }
    // A path with no final component cannot be suffixed; `snapshot_name` already
    // rejects the patterns that produce one, so this is unreachable in practice.
    let Some(stem) = target.file_name().map(|n| n.to_owned()) else {
        return Ok(target);
    };
    for attempt in 1..=SNAPSHOT_NAME_ATTEMPTS {
        let mut candidate = stem.clone();
        candidate.push(format!("-{attempt}"));
        let path = target.with_file_name(&candidate);
        if path.symlink_metadata().is_err() {
            return Ok(path);
        }
    }
    Err(BackupError::CopyFailed {
        name: name.to_string(),
        path: target,
        source: std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("no free snapshot name after {SNAPSHOT_NAME_ATTEMPTS} attempts"),
        ),
    })
}

/// Posix-folded view of a path, so containment comparisons behave identically
/// on Windows (`\`) and Unix (`/`) and against the posix-folded strings the
/// state store holds.
fn posix_path(path: &Path) -> PathBuf {
    PathBuf::from(crate::to_posix_string(path))
}

/// Whether `path` is `root` or a descendant of it, judged lexically.
///
/// Lexical rather than `canonicalize`: the paths compared here routinely do not
/// exist yet (a snapshot target) or no longer exist (a pruning candidate), and
/// `canonicalize` fails on both. Callers that must also catch containment
/// established through a symlink resolve their operands with
/// [`crate::resolve_existing_ancestor`] first.
fn is_at_or_within(path: &Path, root: &Path) -> bool {
    posix_path(path).starts_with(posix_path(root))
}

/// Whether `path` is a snapshot **inside** `destination`: strictly below it, and
/// reached only through plain name components.
///
/// The gate before any pruning delete. A row naming the destination itself, a
/// path outside it, or a path that walks through `.`/`..` fails — so a stale
/// row (the user changed `destination:`), a same-named backup from another
/// profile, or a hand-edited `state.db` can never make pruning delete something
/// this unit did not write.
fn is_snapshot_within(path: &Path, destination: &Path) -> bool {
    let folded = posix_path(path);
    let Ok(rest) = folded.strip_prefix(posix_path(destination)) else {
        return false;
    };
    let mut components = rest.components().peekable();
    if components.peek().is_none() {
        return false;
    }
    components.all(|c| matches!(c, std::path::Component::Normal(_)))
}

/// Best effort: a failure is logged and the snapshot goes ahead.
fn restrict_to_owner(dir: &Path) {
    if let Err(e) = crate::restrict_to_owner(dir) {
        tracing::warn!(
            dir = %dir.posix(),
            error = %e,
            "backup: could not restrict the default destination to owner-only",
        );
    }
}

/// Render `namePattern` into the snapshot's path component(s).
///
/// A pattern may legitimately contain a literal `/` (nesting snapshots under
/// the destination), so the rendered value is validated as a relative path
/// rather than a single filename — but it must stay inside the destination and
/// must not be empty.
fn snapshot_name(spec: &BackupSpec, source: &Path) -> std::result::Result<PathBuf, BackupError> {
    let filename = source
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        // A source with no final component (`/`, or a bare drive root) has no
        // filename to borrow; the backup's own name is the only stable label.
        .unwrap_or_else(|| spec.name.clone());
    let rendered = render_backup_name_pattern(
        &spec.name_pattern,
        &spec.name,
        &filename,
        &crate::utc_now_backup_stamp(),
    );

    // The filename rides along on every rejection because the default pattern
    // interpolates it: a source named `notes:2026.md` is a legal unix filename
    // that renders a name the plain-name rule refuses, and without this the
    // error reads as a complaint about drive letters in a pattern the user
    // never wrote.
    let invalid = |message: String| BackupError::InvalidSnapshotName {
        name: spec.name.clone(),
        rendered: rendered.clone(),
        source_filename: filename.clone(),
        message,
    };
    if rendered.trim().is_empty() {
        return Err(invalid("it is empty".to_string()));
    }
    // Rootedness is left to `validate_plain_name`, which judges it from the
    // path's components on every host. `Path::is_absolute` does not: on Windows
    // `/etc/passwd` is drive-relative rather than absolute, so a pre-check here
    // would reject the same pattern with a different message depending on which
    // OS parsed it.
    crate::validate_plain_name(&rendered).map_err(invalid)?;
    Ok(PathBuf::from(&rendered))
}

/// Copy a file to `target` atomically: stream into a sibling temp file, fsync,
/// then rename over the destination and fsync the directory.
///
/// `meta` is the source metadata the caller already stat'd; re-reading it here
/// would both cost a syscall and widen the window in which the source's mode
/// could change between the check and the copy.
fn copy_file_snapshot(
    source: &Path,
    meta: &std::fs::Metadata,
    target: &Path,
) -> std::io::Result<u64> {
    copy_file_through(source, meta, target, |input, output| {
        std::io::copy(input, output)
    })
}

/// [`copy_file_snapshot`] giving back the hash of the bytes it wrote. A snapshot
/// needs none, and copying without one lets the kernel move a large file's bytes.
pub(crate) fn copy_file_hashed(
    source: &Path,
    meta: &std::fs::Metadata,
    target: &Path,
) -> std::io::Result<String> {
    copy_file_through(source, meta, target, |input, output| {
        let mut hashed = crate::Sha256Stream::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let read = input.read(&mut buf)?;
            if read == 0 {
                return Ok(hashed.finish_hex());
            }
            hashed.update(&buf[..read]);
            output.write_all(&buf[..read])?;
        }
    })
}

fn copy_file_through<T>(
    source: &Path,
    meta: &std::fs::Metadata,
    target: &Path,
    copy: impl FnOnce(&mut std::fs::File, &mut std::fs::File) -> std::io::Result<T>,
) -> std::io::Result<T> {
    let parent = target.parent().unwrap_or(Path::new("."));
    let mut input = std::fs::File::open(source)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    let copied = copy(&mut input, tmp.as_file_mut())?;
    tmp.as_file().sync_all()?;
    if let Err(e) = tmp.as_file().set_permissions(meta.permissions()) {
        tracing::warn!(
            target = %target.posix(),
            error = %e,
            "backup: failed to copy source permissions onto the snapshot",
        );
    }
    remove_existing(target)?;
    // unrecorded-write-ok: a snapshot, which its own row records
    tmp.persist(target).map_err(|e| e.error)?;
    sync_dir(parent);
    Ok(copied)
}

/// fsync a directory so a just-completed rename survives a power loss.
///
/// Best-effort: the snapshot's bytes are already durable, and a filesystem that
/// refuses to open a directory (Windows, some network mounts) simply keeps the
/// weaker ordering guarantee its rename already provides.
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Err(e) = std::fs::File::open(dir).and_then(|d| d.sync_all()) {
        tracing::debug!(
            dir = %dir.posix(),
            error = %e,
            "backup: could not fsync the destination directory after rename",
        );
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Copy a directory tree to `target`, publishing it with a single rename.
///
/// The tree is built under a sibling `.<name>.partial` staging directory so an
/// interrupted copy never leaves a half-populated snapshot under the name a
/// restore would trust. Symlinks are skipped by
/// [`crate::copy_dir_recursive`] — a snapshot must not follow a link out of the
/// source tree.
fn copy_dir_snapshot(source: &Path, target: &Path) -> std::io::Result<u64> {
    let staging = staging_path(target);
    if staging.exists() {
        std::fs::remove_dir_all(&staging)?;
    }
    if let Err(e) = crate::copy_dir_recursive(source, &staging) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    if let Err(e) = remove_existing(target) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    // unrecorded-write-ok: a snapshot, which its own row records
    if let Err(e) = std::fs::rename(&staging, target) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    if let Some(parent) = target.parent() {
        sync_dir(parent);
    }
    crate::dir_size(target)
}

/// Sibling staging path for a directory snapshot. Dot-prefixed so it sorts and
/// globs away from real snapshots if a crash strands it.
fn staging_path(target: &Path) -> PathBuf {
    let parent = target.parent().unwrap_or(Path::new("."));
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "snapshot".to_string());
    parent.join(format!(".{name}.partial"))
}

/// Delete whatever currently occupies `path`, if anything.
///
/// A rename over an existing entry is not portable (Windows refuses, and no
/// platform renames a directory onto a non-empty one), so the destination is
/// cleared first. [`uniquify`] has already picked a free name, so this normally
/// finds nothing; it still runs because the name was checked before the copy and
/// something outside cfgd could have taken it in between.
///
/// The metadata is read **unfollowed**, so a symlink occupying the path is
/// deleted itself rather than having its target truncated — the property the
/// restore overlay depends on to never write outside its target.
pub(super) fn remove_existing(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        // Windows reports a directory symlink or junction as a symlink, not a
        // directory, and `remove_file` refuses to unlink one.
        #[cfg(windows)]
        Ok(meta) if meta.is_symlink() && path.is_dir() => std::fs::remove_dir(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

// ---------------------------------------------------------------------------
// Retention
// ---------------------------------------------------------------------------

/// Enforce `spec.retention` from the recorded runs, deleting pruned artifacts
/// from disk before their rows.
///
/// Retention is counted **per outcome class**: the newest N runs that produced
/// a snapshot are kept, and independently the newest N that did not. Counting
/// both classes together would let a burst of failures evict — and delete —
/// every good snapshot, which is the one thing a backup feature must never do.
/// Bounding the failure rows too keeps a persistently broken backup from
/// growing the table without limit.
///
/// Never fails the run: the snapshot is already safely on disk, and a pruning
/// problem (a busy file, a permission change) must not turn a good backup into
/// a reported failure. A row whose artifact could not be deleted is left in
/// place so the next run retries it.
///
/// Nothing is deleted from disk unless [`is_snapshot_within`] confirms the
/// recorded path is inside *this unit's* destination. Every row is re-judged
/// against the destination in force on THIS run, and the verdict is written
/// both ways without a single filesystem call: a row that fails the gate is
/// re-classified [`BackupRunStatus::Orphaned`] rather than deleted, so the
/// payload a `destination:` change stranded stays collectable by
/// [`collect_orphans`], and a row that passes it again — a destination moved
/// back to a path it once held — is set to [`BackupRunStatus::Success`], so
/// its snapshot is restorable and prunable rather than waiting to be
/// collected. Dropping the row instead threw away the only proof the recorded
/// path was ever cfgd's, which is why nothing could reclaim it afterwards. An
/// orphaned row is neither an artifact nor a failure in the kept counts, so it
/// occupies no retention slot.
fn prune_retention(store: &StateStore, unit: &BackupUnit<'_>, printer: &Printer) -> usize {
    let spec = unit.spec;
    let owner = OwnerLabel::new("backup", &spec.name).plain();
    let destination = unit.destination_dir();
    let runs = match store.backup_runs(&spec.name) {
        Ok(runs) => runs,
        Err(e) => {
            printer
                .status(Role::Warn, format!("{owner}: retention prune skipped"))
                .detail(format!(
                    "could not read run history: {}",
                    collapse_to_subject_line(&e)
                ));
            return 0;
        }
    };

    let warn = |message: String| printer.status_simple(Role::Warn, message);
    let drop_row = |id: i64| {
        if let Err(e) = store.delete_backup_run(id) {
            warn(format!(
                "{owner}: could not delete run record {id}: {}",
                collapse_to_subject_line(&e)
            ));
        }
    };

    let keep = spec.retention as usize;
    let mut kept_artifacts = 0;
    let mut kept_failures = 0;
    let mut newly_orphaned = 0usize;
    let set_status = |run: &BackupRunRecord, status: BackupRunStatus| {
        if let Err(e) = store.set_backup_run_status(run.id, status) {
            warn(format!(
                "{owner}: could not re-classify run {} as {}: {}",
                run.id,
                status.as_str(),
                collapse_to_subject_line(&e)
            ));
            return false;
        }
        true
    };

    // `backup_runs` is newest-first, so the first `keep` of each class survive.
    // A run that copied nothing is in neither class, and takes no slot in one.
    for run in runs.iter().filter(|run| !run.status.copied_nothing()) {
        // Containment against the destination IN FORCE, ahead of the retention
        // accounting and ahead of what the row's stored status says: a foreign
        // row must neither reach a delete nor occupy a slot that a real
        // snapshot needs, and a destination moved back to a path it once held
        // must give its rows their snapshots back rather than leave them
        // stranded for `cfgd backup gc` to delete.
        let outside = run
            .destination_path
            .as_ref()
            .is_some_and(|path| !is_snapshot_within(Path::new(path), &destination));
        let was_orphaned = run.status == BackupRunStatus::Orphaned;
        if outside {
            // An already-orphaned row is left exactly as it is: re-marking
            // would rewrite the same value, and it is gc's to clear.
            if !was_orphaned && set_status(run, BackupRunStatus::Orphaned) {
                newly_orphaned += 1;
            }
            continue;
        }
        // Inside the destination again. Only a run that WROTE a snapshot ever
        // carries a `destination_path`, so the status it is restored to is the
        // one it held before the prune re-classified it.
        if was_orphaned && !set_status(run, BackupRunStatus::Success) {
            continue;
        }

        let counter = if was_orphaned || run.has_artifact() {
            &mut kept_artifacts
        } else {
            &mut kept_failures
        };
        if *counter < keep {
            *counter += 1;
            continue;
        }

        if let Some(path) = &run.destination_path {
            let path = Path::new(path);
            if let Err(e) = remove_existing(path) {
                warn(format!(
                    "{owner}: could not prune snapshot {}: {}",
                    crate::fold_home_in_text(&path.display_posix()),
                    collapse_to_subject_line(&e)
                ));
                continue;
            }
            prune_empty_parents(path, &destination);
        }
        drop_row(run.id);
    }

    newly_orphaned
}

/// The note row a prune that stranded rows leaves under the unit's own group:
/// what the destination change left behind, and the command that reclaims the
/// bytes.
///
/// Rendered by [`run_backup_group`] rather than by the prune itself, because
/// the prune runs under the unit's lock and the snapshot's own row is not on
/// screen until that lock is released. It fires once, on the run that discovers
/// them, because an orphaned row is never re-marked. A row, so no hint setting
/// hides it: it names a directory still holding data nothing will prune.
///
/// The destination folds here. The hint slot this sentence used to take folds
/// its own text at render, while the status row it takes now folds nothing, so
/// a declared `~/backups/notes` would otherwise read back absolute.
// note-row-ok: a note beside the run's rows, so it states a sentence; an
// action row takes the lowercase imperative
fn orphan_note(count: usize, name: &str, destination: &Path) -> String {
    format!(
        "Run `cfgd backup gc {name}` to remove the {} left outside the destination {} by a \
         destination change",
        crate::plural_noun(count, "snapshot"),
        crate::fold_home_in_text(&destination.posix().to_string()),
    )
}

/// Remove now-empty directories a nested `namePattern` left behind, walking up
/// to but never including `destination`.
///
/// `remove_dir` only succeeds on an empty directory, so a parent still holding
/// another snapshot stops the walk on its own — no emptiness check is needed,
/// and no non-empty directory can be removed by this path.
fn prune_empty_parents(snapshot: &Path, destination: &Path) {
    let mut current = snapshot.parent();
    while let Some(dir) = current {
        if !is_snapshot_within(dir, destination) || std::fs::remove_dir(dir).is_err() {
            return;
        }
        current = dir.parent();
    }
}
