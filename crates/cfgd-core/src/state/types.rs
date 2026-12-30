//! State-store record types.
//!
//! Types that derive `Serialize + #[serde(rename_all = "camelCase")]` are part
//! of the cfgd CLI JSON output surface (`cfgd <cmd> -o json` paths). Types
//! that don't derive `Serialize` are internal-only DAOs — they're returned
//! from `StateStore` methods to crate-internal callers but never marshaled
//! across the CLI boundary. To surface a previously-internal type, add the
//! pair (`#[derive(Serialize)] #[serde(rename_all = "camelCase")]`) and wire
//! it into the relevant `*_output_types.rs` wrapper.

use std::path::{Path, PathBuf};

use crate::output::Role;
use serde::{Deserialize, Serialize};

/// Apply status for a reconciliation run.
///
/// `rename_all = "camelCase"` makes the derived `Serialize` token match
/// [`Self::display_str`] for every variant (e.g. `inProgress`), so the CLI JSON
/// surface, the human display, and the `cfgd log` column never drift. The
/// snake_case state-store persistence form is the separate `as_str` /
/// `from_str` pair and is unaffected by this attribute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ApplyStatus {
    /// No action failed.
    Success,
    /// At least one action was applied and at least one failed.
    Partial,
    /// At least one action failed and none was applied; the rest, if any, had
    /// nothing to change.
    Failed,
    /// Apply is currently in progress (not yet finished).
    InProgress,
    /// Apply was cooperatively stopped by a signal (SIGINT/SIGTERM) after
    /// finishing the in-flight atomic action — no partial writes.
    Aborted,
}

impl ApplyStatus {
    pub(in crate::state) fn as_str(&self) -> &str {
        match self {
            ApplyStatus::Success => "success",
            ApplyStatus::Partial => "partial",
            ApplyStatus::Failed => "failed",
            ApplyStatus::InProgress => "in_progress",
            ApplyStatus::Aborted => "aborted",
        }
    }

    /// camelCase token for the CLI JSON surface (`cfgd apply`/`status -o json`).
    /// Distinct from `as_str`, which is the snake_case state-store
    /// persistence form that round-trips through `from_str`, and from
    /// `human_str`, the private word-alone spelling a person reads.
    pub fn display_str(&self) -> &'static str {
        match self {
            ApplyStatus::Success => "success",
            ApplyStatus::Partial => "partial",
            ApplyStatus::Failed => "failed",
            ApplyStatus::InProgress => "inProgress",
            ApplyStatus::Aborted => "aborted",
        }
    }

    /// TitleCase spelling for every HUMAN surface — `cfgd status`'s
    /// `Last Apply → Result` row and `cfgd log`'s Status column — matching the
    /// display vocabulary the manifest enums already read in (`Symlink`,
    /// `NotApplied`).
    ///
    /// Split from [`Self::display_str`] because that token is a WIRE value: it
    /// is what `-o json` carries and what an external matcher greps for, so a
    /// reword of the words on screen must not be able to reach it.
    ///
    /// Private, and deliberately the only word-alone spelling this vocabulary
    /// has: [`Self::human_display`] is what a render slot takes, so a call
    /// site cannot reach the word without the role that tints it.
    fn human_str(&self) -> &'static str {
        match self {
            ApplyStatus::Success => "Success",
            ApplyStatus::Partial => "Partial",
            ApplyStatus::Failed => "Failed",
            ApplyStatus::InProgress => "InProgress",
            ApplyStatus::Aborted => "Aborted",
        }
    }

    /// The human word paired with the role every rendered slot tints it
    /// by — the run-outcome member of the status-display family beside
    /// [`module_status_display`] and [`source_status_display`], so `cfgd
    /// status`'s Result row and `cfgd log`'s Status column cannot theme one
    /// recorded outcome two ways. The roles follow the run rollup's own
    /// verdict lines: a completed run is `Ok`, a failed one `Fail`, and
    /// everything that stopped short of its plan — partial, aborted, or a row
    /// still reading in-progress — asks for attention with `Warn`.
    pub fn human_display(&self) -> (&'static str, Role) {
        let role = match self {
            ApplyStatus::Success => Role::Ok,
            ApplyStatus::Failed => Role::Fail,
            ApplyStatus::Partial | ApplyStatus::InProgress | ApplyStatus::Aborted => Role::Warn,
        };
        (self.human_str(), role)
    }

    pub(in crate::state) fn from_str(s: &str) -> Self {
        match s {
            "success" => ApplyStatus::Success,
            "partial" => ApplyStatus::Partial,
            "in_progress" => ApplyStatus::InProgress,
            "aborted" => ApplyStatus::Aborted,
            "failed" => ApplyStatus::Failed,
            _ => ApplyStatus::Failed,
        }
    }
}

#[cfg(test)]
mod apply_status_tests {
    use super::ApplyStatus;

    #[test]
    fn from_str_round_trips_known_and_defaults_unknown_to_failed() {
        assert_eq!(ApplyStatus::from_str("success"), ApplyStatus::Success);
        assert_eq!(ApplyStatus::from_str("partial"), ApplyStatus::Partial);
        assert_eq!(
            ApplyStatus::from_str("in_progress"),
            ApplyStatus::InProgress
        );
        assert_eq!(ApplyStatus::from_str("aborted"), ApplyStatus::Aborted);
        assert_eq!(ApplyStatus::from_str("failed"), ApplyStatus::Failed);
        // An unrecognized status conservatively maps to Failed.
        assert_eq!(ApplyStatus::from_str("bogus-status"), ApplyStatus::Failed);
    }

    /// Drift gate: the derived `Serialize` token (every `ApplyStatus` field
    /// embedded in a `-o json` struct) must equal `display_str` (the text/table
    /// surfaces) for EVERY variant. A fourth surface that re-derives a token, or
    /// a serde/display divergence, fails here. The exhaustive `match` is a
    /// tripwire: a newly added variant breaks compilation until it is listed.
    #[test]
    fn serialize_token_equals_display_str_for_every_variant() {
        let all = [
            ApplyStatus::Success,
            ApplyStatus::Partial,
            ApplyStatus::Failed,
            ApplyStatus::InProgress,
            ApplyStatus::Aborted,
        ];
        for v in &all {
            match v {
                ApplyStatus::Success
                | ApplyStatus::Partial
                | ApplyStatus::Failed
                | ApplyStatus::InProgress
                | ApplyStatus::Aborted => {}
            }
            let serde_token = serde_json::to_value(v).expect("serialize ApplyStatus");
            assert_eq!(
                serde_token,
                serde_json::Value::String(v.display_str().to_string()),
                "serde token and display_str drifted for {v:?}"
            );
        }
        // Concrete anchor for the only multi-word variant (where drift hid).
        assert_eq!(ApplyStatus::InProgress.display_str(), "inProgress");
        assert_eq!(
            serde_json::to_value(ApplyStatus::InProgress).expect("serialize"),
            serde_json::Value::String("inProgress".to_string())
        );
    }

    /// Wire contract, pinned byte-for-byte: the snake_case token stored in
    /// `applies.status` and the camelCase token every `-o json` payload
    /// carries. A reword of the words on SCREEN belongs in `human_str`; if it
    /// reaches either column here it breaks `from_str` against every state DB
    /// an older cfgd wrote, and changes what an external matcher sees. Break
    /// this test only on purpose.
    #[test]
    fn apply_status_literals_are_a_pinned_wire_contract() {
        let pins = [
            (ApplyStatus::Success, "success", "success", "Success"),
            (ApplyStatus::Partial, "partial", "partial", "Partial"),
            (ApplyStatus::Failed, "failed", "failed", "Failed"),
            (
                ApplyStatus::InProgress,
                "in_progress",
                "inProgress",
                "InProgress",
            ),
            (ApplyStatus::Aborted, "aborted", "aborted", "Aborted"),
        ];
        for (variant, stored, wire, human) in pins {
            assert_eq!(variant.as_str(), stored, "stored token drifted");
            assert_eq!(variant.display_str(), wire, "json token drifted");
            assert_eq!(variant.human_str(), human, "human spelling drifted");
            assert_eq!(
                ApplyStatus::from_str(stored),
                variant,
                "stored token no longer round-trips"
            );
        }
    }
}

/// A recorded apply operation.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyRecord {
    pub id: i64,
    pub timestamp: String,
    /// What the run was SCOPED to, which is not always a profile: an isolated
    /// `--module` run records its `module:<name>` list, and a run that
    /// resolved no profile records an empty string. Named `profile` because
    /// the column and the `-o json` field are a wire contract that predates
    /// module-scoped runs; human surfaces label it `Scope`. Rows written by an
    /// older cfgd may still hold the literal `unknown`, which no surface
    /// renders.
    pub profile: String,
    pub plan_hash: String,
    pub status: ApplyStatus,
    pub summary: Option<String>,
}

/// What the `applies.summary` column holds, and the ONE prose rendering every
/// human surface reads it back through.
///
/// The column used to be a `serde_json::json!` literal built at each of its
/// three write sites and printed VERBATIM by the two surfaces that show it —
/// `cfgd status`'s `Summary  {"failed":0,"succeeded":22,"total":22}` row and
/// `cfgd log`'s Summary column. A stored wire shape is not a sentence, and
/// `-o json` is where a machine consumer reads the shape; the human column
/// reads [`Self::prose`].
///
/// Untagged, and `Rollback` first: only a rollback row carries `rollback_of`,
/// so the two shapes cannot be confused for one another. Every `Actions` field
/// a run may not write is `#[serde(default)]`, so a row written by an older
/// cfgd — before `skipped` was split out of `succeeded` — still parses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ApplySummary {
    /// `cfgd rollback`'s own row: the files it put back and the files it took
    /// away.
    Rollback {
        rollback_of: i64,
        restored: usize,
        removed: usize,
    },
    /// An apply's action tally.
    #[serde(rename_all = "camelCase")]
    Actions {
        total: usize,
        succeeded: usize,
        #[serde(default)]
        skipped: usize,
        failed: usize,
        /// Actions the plan withheld before the run began (a session publish
        /// with no session manager to reach): outside `total`, which counts
        /// what the run attempted, and outside `skipped`, which ran.
        #[serde(default, skip_serializing_if = "is_zero")]
        not_attempted: usize,
        /// How many items of work the run did that its plan could not name — an
        /// env surface a late input forced it to rewrite, an `onChange` hook.
        /// Outside `total`, which is what the header promised before the run
        /// began, and outside the three counts that partition it. The whole
        /// class, not its successes: a recalled run states one number here
        /// because the per-outcome split (performed / changed nothing / failed)
        /// is the live rollup's own after-plan lines, which a stored row cannot
        /// reproduce.
        #[serde(default, skip_serializing_if = "is_zero")]
        after_plan: usize,
        /// Actions the run planned and never reached, recorded only for a run
        /// a signal or a hook ended.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        not_run: Option<usize>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        aborted: bool,
        /// The hook that ended the run, as the run's own output named it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stopped_by: Option<String>,
    },
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl ApplySummary {
    /// The stored column value.
    pub fn to_column(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// The sentence a human column renders for a stored value.
    ///
    /// A value nothing in this workspace writes is handed back as it stands:
    /// hiding an unreadable row's content leaves a reader with a dash and no
    /// way to find out what is in the database.
    pub fn prose(stored: &str) -> String {
        match serde_json::from_str::<Self>(stored) {
            Ok(summary) => summary.to_string(),
            Err(_) => stored.to_string(),
        }
    }
}

impl std::fmt::Display for ApplySummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rollback {
                rollback_of,
                restored,
                removed,
            } => {
                write!(f, "{restored} restored")?;
                if *removed > 0 {
                    write!(f, ", {removed} removed")?;
                }
                write!(f, " (rollback of apply {rollback_of})")
            }
            Self::Actions {
                succeeded,
                skipped,
                failed,
                not_attempted,
                after_plan,
                not_run,
                aborted,
                stopped_by,
                ..
            } => {
                write!(f, "{succeeded} succeeded")?;
                // Only when there is one to report: a clean run's row would
                // otherwise carry zeroes for outcomes that did not occur. The
                // lead is the one deliberate exception, so an all-failed run
                // still opens on a count rather than on its second clause.
                if *skipped > 0 {
                    write!(f, ", {skipped} skipped")?;
                }
                if *failed > 0 {
                    write!(f, ", {failed} failed")?;
                }
                if *not_attempted > 0 {
                    write!(f, ", {not_attempted} not attempted")?;
                }
                if *after_plan > 0 {
                    write!(f, ", {after_plan} after the plan")?;
                }
                if let Some(not_run) = not_run.filter(|n| *n > 0) {
                    write!(f, ", {not_run} not run")?;
                }
                if *aborted {
                    f.write_str(" (aborted)")?;
                }
                if let Some(hook) = stopped_by {
                    write!(f, " (stopped by {hook})")?;
                }
                Ok(())
            }
        }
    }
}

/// A recorded drift event.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriftEvent {
    pub id: i64,
    pub timestamp: String,
    pub resource_type: String,
    pub resource_id: String,
    pub expected: Option<String>,
    pub actual: Option<String>,
    pub resolved_by: Option<i64>,
    pub source: String,
    /// The DISPLAY operands a surface recomputed from the machine for this row,
    /// when it could — the real declared line and the real line the managed env
    /// file holds, in place of the opaque `current` / `missing or changed`
    /// markers `verify_env_items` persists.
    ///
    /// Additive and skip-if-empty, and deliberately NOT written over
    /// `expected`/`actual`: those describe the row that was STORED under this
    /// `id` at this `timestamp`, and a keyed record whose operands were
    /// silently replaced with a fresher reading describes a row nobody wrote.
    /// A consumer wanting today's truth reads these; one reconciling against
    /// the stored row reads the pair above. Both empty on a row nothing
    /// recomputed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub want: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub have: Option<String>,
}

/// A managed resource tracked in the state store.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedResource {
    pub resource_type: String,
    pub resource_id: String,
    pub source: String,
    pub last_hash: Option<String>,
    pub last_applied: Option<i64>,
    /// What the row is, in the resource-type words drift rows use (`package`,
    /// `file`, `env-rc`, …); `resource_type` names only the engine that wrote
    /// it. `None` only on a row inserted outside the store's writers.
    pub kind: Option<String>,
    /// The package manager that installed the row's packages; `None` for a
    /// row that is not a package install, and for a module package row
    /// recorded before the store kept the manager.
    pub manager: Option<String>,
    /// The module that declares the resource; `None` for the profile's, for
    /// what cfgd composes itself, and for a `module` row, whose id names it.
    /// A payload carries it as the row's `owner`.
    #[serde(skip)]
    pub module: Option<String>,
    /// Whether a secret's value went into the file the row names; `None` when
    /// unknown, and for a row that names no file cfgd wrote.
    #[serde(skip)]
    pub holds_secret: Option<bool>,
}

impl ManagedResource {
    /// Whether a surface may print `last_hash`. A hash lets whoever reads it
    /// check a guess at the content, so it is printed for no file that can hold
    /// a secret: a secret's own, a generated env file, and one a secret
    /// reference was resolved into.
    pub fn hash_is_printable(&self) -> bool {
        match self.resource_type.as_str() {
            "secret" | "env" => false,
            "file" => self.holds_secret == Some(false),
            _ => true,
        }
    }
}

/// A tracked config source.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigSourceRecord {
    pub id: i64,
    pub name: String,
    pub origin_url: String,
    pub origin_branch: String,
    pub last_fetched: Option<String>,
    pub last_commit: Option<String>,
    pub source_version: Option<String>,
    pub pinned_version: Option<String>,
    pub status: String,
    /// Whether the commit at `last_commit` carried a signature cfgd accepts.
    /// `None` is "not known" — never fetched since the column existed, or a
    /// checkout git could not answer for — and is not the same fact as
    /// `Some(false)`.
    pub last_commit_signed: Option<bool>,
}

/// A conflict record from composition. Internal-only DAO.
#[derive(Debug, Clone)]
pub struct SourceConflictRecord {
    pub id: i64,
    pub timestamp: String,
    pub source_name: String,
    pub resource_type: String,
    pub resource_id: String,
    pub resolution: String,
    pub detail: Option<String>,
}

/// A pending decision for a source item needing user review.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingDecision {
    pub id: i64,
    pub source: String,
    pub resource: String,
    pub tier: String,
    pub action: String,
    pub summary: String,
    pub created_at: String,
    pub resolved_at: Option<String>,
    pub resolution: Option<String>,
    /// A digest of what the source declared for this item when the row was
    /// written. The classifier re-asks when what it now declares no longer
    /// matches; `None` is a row written before the item was fingerprinted, and
    /// reads as "no disagreement recorded", never as "it changed".
    pub content_hash: Option<String>,
}

/// A stored config hash for detecting source changes. Internal-only DAO.
#[derive(Debug, Clone)]
pub struct SourceConfigHash {
    pub source: String,
    pub config_hash: String,
    pub merged_at: String,
}

/// The `config_sources.status` token for a source whose last fetch succeeded.
/// Written by the schema's own column default on first record, and restored by
/// every later successful upsert.
pub const SOURCE_STATUS_ACTIVE: &str = "active";
/// The `config_sources.status` token for a source whose last fetch failed.
pub const SOURCE_STATUS_ERROR: &str = "error";

/// The human vocabulary for a config source's state, the source counterpart of
/// [`module_status_display`]: one derivation of the word a person reads, so
/// `cfgd source list` and `cfgd source show` can never call one recorded state
/// by two names.
///
/// The stored tokens ([`SOURCE_STATUS_ACTIVE`] / [`SOURCE_STATUS_ERROR`]) and
/// the spellings the CLI substitutes when there is no row to read (`pending`
/// for a source resolved in `sources.lock` but never fetched, `unknown` for one
/// with no record at all) are untouched WIRE values — a `-o json` consumer sees
/// exactly what it saw before.
///
/// Also what `cfgd daemon status` renders its Sources column from
/// ([`crate::daemon::SourceStatus`], which the running loop fills with
/// [`SOURCE_STATUS_ACTIVE`]), so the two screens naming the same sources cannot
/// call one state by two words. An arm is added here only when something
/// WRITES the token it maps.
pub fn source_status_display(stored: &str) -> (&'static str, Role) {
    match stored {
        SOURCE_STATUS_ACTIVE => ("Active", Role::Ok),
        SOURCE_STATUS_ERROR => ("Failed", Role::Fail),
        "pending" => ("Pending", Role::Pending),
        _ => ("Unknown", Role::Pending),
    }
}

/// The `module_state.status` token for a module whose last apply completed
/// every one of its actions.
pub const MODULE_STATUS_INSTALLED: &str = "installed";
/// The `module_state.status` token for a module at least one of whose actions
/// failed on its last apply.
pub const MODULE_STATUS_ERROR: &str = "error";

/// What the report rendering a module's verdict knows about the checks behind
/// it — the ONE input [`module_status_display`] derives the drift half of its
/// word from.
///
/// A check that could not run is a first-class row everywhere else in cfgd
/// (`--exit-code` ranks `Error` ahead of `DriftDetected`: unknown outranks
/// known), and the verdict slot obeys the same ranking. `Clean` is therefore a
/// claim only an answered check earns — a report that renders an erroring
/// check for an owner and calls the same owner `Synced` two lines later states
/// a verdict nothing established.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriftVerdict {
    /// Every check behind this owner answered, and none found anything.
    Clean,
    /// A check answered with an unresolved finding.
    Drifted,
    /// A check that would have answered could not run.
    Unknown,
    /// No check covers this owner at all: nothing ran live, no machine-wide
    /// scan stands, and no scoped scan stamped it. Distinct from [`Self::Clean`],
    /// which reports an answered check that found nothing — the record's own
    /// fact is all such an owner has, and it is stated with the record's
    /// confidence rather than dressed up as a verdict.
    Unchecked,
}

impl DriftVerdict {
    /// The verdict two facts a caller already holds settle on: whether any
    /// unresolved finding names this owner, and whether any check of its
    /// could not run. The ranking lives HERE, so no surface can order the two
    /// facts its own way.
    ///
    /// This is the ANSWERED-check fold and never returns [`Self::Unchecked`]:
    /// whether a check covers the owner at all is a question about the run and
    /// the store, which the caller asks (`cli::status::check_covers`) and
    /// substitutes for the `Clean` this fold cannot earn.
    pub fn from_checks(drifted: bool, check_errored: bool) -> Self {
        match (check_errored, drifted) {
            (true, _) => Self::Unknown,
            (false, true) => Self::Drifted,
            (false, false) => Self::Clean,
        }
    }
}

/// The human vocabulary for a module's state on a surface REPORTING ON THE
/// MACHINE — the ONE derivation of the word `cfgd status` and
/// `cfgd status --module` read from the token the state store holds, so those
/// surfaces can never call one machine state by two names.
///
/// The fact this vocabulary states is "cfgd put this here, and here is what a
/// check since says about it". [`module_listing_display`] is its sibling for
/// the surfaces stating a different fact — `cfgd module list` / `module show`
/// answer whether a module is ON the machine at all — and the two differ in
/// exactly the arm no check has answered.
///
/// The stored tokens are untouched WIRE values ([`MODULE_STATUS_INSTALLED`] /
/// [`MODULE_STATUS_ERROR`], pinned by
/// `module_status_literals_are_a_pinned_wire_contract`), and so are the
/// no-record spellings a `-o json` payload carries in their place
/// (`not applied`, `pending`, `available`) — a consumer matching on any of
/// them sees exactly what it saw before.
///
/// `drift` is the caller's [`DriftVerdict`] — read from the very rows that
/// fill the report's own drift slots (a live scan's findings, the unresolved
/// RECORDED rows, and the checks that could not run), so the word can never
/// contradict what the report prints beneath it. It is deliberately never
/// stored as a token: the store holds the finding rows themselves, and the
/// word is re-derived from them at every render, so resolving the last row is
/// what clears the word.
///
/// Everything the store does not recognise reads `NotApplied` — the honest
/// answer about a module no apply has recorded. `cfgd module list`'s
/// `pending` / `available` split lands there too; the row's `Active` column
/// already says which of the two it is.
pub fn module_status_display(stored: &str, drift: DriftVerdict) -> (&'static str, Role) {
    match (stored, drift) {
        // A failed apply outranks either drift answer: the module is broken,
        // not merely out of date or unchecked.
        (MODULE_STATUS_ERROR, _) => ("Failed", Role::Fail),
        (MODULE_STATUS_INSTALLED, DriftVerdict::Unknown) => ("Unknown", Role::Warn),
        (MODULE_STATUS_INSTALLED, DriftVerdict::Drifted) => ("Drifted", Role::Warn),
        (MODULE_STATUS_INSTALLED, DriftVerdict::Clean) => ("Synced", Role::Ok),
        // The record's own fact, with the record's confidence: this module's
        // last apply completed, and nothing has since checked whether the
        // machine still agrees. `Synced` here is the claim the record cannot
        // make, and `Installed` is the claim `module list` makes about a
        // DIFFERENT fact — so this surface says what it actually knows.
        (MODULE_STATUS_INSTALLED, DriftVerdict::Unchecked) => ("Applied", Role::Ok),
        _ => ("NotApplied", Role::Pending),
    }
}

/// The same vocabulary for `cfgd module list` and `cfgd module show`, which
/// state a DIFFERENT fact: whether the module is on this machine.
///
/// Identical to [`module_status_display`] in every arm but the unchecked one.
/// Both surfaces run no check of their own, so that arm is the one they
/// almost always land in, and the word they want there is `Installed` — the
/// listing's question is presence, not agreement. `module_status_display`'s
/// `Applied` answers the other question, and one word doing both let a reader
/// take a dashboard row's silence about drift for a claim about presence.
pub fn module_listing_display(stored: &str, drift: DriftVerdict) -> (&'static str, Role) {
    match (stored, drift) {
        (MODULE_STATUS_INSTALLED, DriftVerdict::Unchecked) => ("Installed", Role::Ok),
        other => module_status_display(other.0, other.1),
    }
}

#[cfg(test)]
mod apply_summary_tests {
    use super::*;
    use crate::test_helpers::assert_slots_discriminate;

    /// The stored column is a wire shape and the human column is a sentence.
    /// `Summary  {"failed":0,"succeeded":22,"total":22}` was the stored value
    /// printed verbatim.
    ///
    /// Every arm whose sentence states more than one count holds counts that
    /// differ pairwise, executed through `assert_slots_discriminate`: a clause
    /// built from a sibling's field renders the very number the arm expects
    /// otherwise. The clean arm is the one exception and says why.
    #[test]
    fn a_stored_summary_reads_back_as_prose_on_a_human_surface() {
        let clean = ApplySummary::Actions {
            after_plan: 0,
            total: 22,
            succeeded: 22,
            skipped: 0,
            failed: 0,
            not_attempted: 0,
            not_run: None,
            aborted: false,
            stopped_by: None,
        };
        // A clean run's `total` and `succeeded` ARE one number, and its
        // sentence states a single count, so there is nothing to tell apart.
        assert_eq!(ApplySummary::prose(&clean.to_column()), "22 succeeded");

        // Each count is bound ONCE and read by all three: the stored row, the
        // distinctness premise and the expected sentence. A number typed a
        // second time is a number the premise does not cover.
        let (total, succeeded, skipped) = (13, 12, 1);
        let split = ApplySummary::Actions {
            after_plan: 0,
            total,
            succeeded,
            skipped,
            failed: 0,
            not_attempted: 0,
            not_run: None,
            aborted: false,
            stopped_by: None,
        };
        assert_slots_discriminate(&[
            ("total", total),
            ("succeeded", succeeded),
            ("skipped", skipped),
        ]);
        assert_eq!(
            ApplySummary::prose(&split.to_column()),
            format!("{succeeded} succeeded, {skipped} skipped")
        );

        let (total, succeeded, failed, not_run) = (10, 4, 1, 5);
        let aborted = ApplySummary::Actions {
            after_plan: 0,
            total,
            succeeded,
            skipped: 0,
            failed,
            not_attempted: 0,
            not_run: Some(not_run),
            aborted: true,
            stopped_by: None,
        };
        assert_slots_discriminate(&[
            ("total", total),
            ("succeeded", succeeded),
            ("failed", failed),
            ("not run", not_run),
        ]);
        assert_eq!(
            ApplySummary::prose(&aborted.to_column()),
            format!("{succeeded} succeeded, {failed} failed, {not_run} not run (aborted)")
        );

        // Work the run learned it had to do is outside `total` too, and the
        // recalled sentence says so in its own clause: a row whose prose folded
        // it into `succeeded` read `4 succeeded` for a run the header promised
        // one action of.
        let (total, succeeded, skipped, after_plan_count) = (6, 1, 5, 3);
        let after_plan = ApplySummary::Actions {
            after_plan: after_plan_count,
            total,
            succeeded,
            skipped,
            failed: 0,
            not_attempted: 0,
            not_run: None,
            aborted: false,
            stopped_by: None,
        };
        assert_slots_discriminate(&[
            ("total", total),
            ("succeeded", succeeded),
            ("skipped", skipped),
            ("after the plan", after_plan_count),
        ]);
        assert_eq!(
            ApplySummary::prose(&after_plan.to_column()),
            format!("{succeeded} succeeded, {skipped} skipped, {after_plan_count} after the plan")
        );
        assert!(
            !clean.to_column().contains("afterPlan"),
            "a run that learned nothing extra carries no field for it"
        );

        // A withheld action is outside `total` and named after the counts
        // that reconcile against it; a row with none carries no field for it.
        let (total, succeeded, skipped, not_attempted) = (5, 2, 3, 1);
        let withheld = ApplySummary::Actions {
            after_plan: 0,
            total,
            succeeded,
            skipped,
            failed: 0,
            not_attempted,
            not_run: None,
            aborted: false,
            stopped_by: None,
        };
        assert_slots_discriminate(&[
            ("total", total),
            ("succeeded", succeeded),
            ("skipped", skipped),
            ("not attempted", not_attempted),
        ]);
        assert_eq!(
            ApplySummary::prose(&withheld.to_column()),
            format!("{succeeded} succeeded, {skipped} skipped, {not_attempted} not attempted")
        );
        assert!(
            !clean.to_column().contains("notAttempted"),
            "a clean row does not carry a zero for an outcome that did not occur"
        );

        let rollback = ApplySummary::Rollback {
            rollback_of: 7,
            restored: 3,
            removed: 1,
        };
        assert_eq!(
            ApplySummary::prose(&rollback.to_column()),
            "3 restored, 1 removed (rollback of apply 7)"
        );

        for stored in [
            clean.to_column(),
            split.to_column(),
            aborted.to_column(),
            rollback.to_column(),
        ] {
            let prose = ApplySummary::prose(&stored);
            assert!(
                !prose.contains('{') && !prose.contains('"'),
                "a human surface must not read a wire shape: {prose}"
            );
        }
    }

    /// One rule for every zero clause, not one clause at a time. `skipped`,
    /// `not_attempted`, `not_run` and `aborted` each named their outcome only
    /// when it occurred; `failed` wrote unconditionally, so a recalled run read
    /// `20 succeeded, 0 failed, 1 not attempted` next to a `Result Success`
    /// row that already made the zero a constant — while the LIVE rollup for
    /// the same numbers (`outcome_clauses`) said nothing about it at all.
    ///
    /// The lead count is the one deliberate exception, hatched by name: an
    /// all-failed run opens on `0 succeeded` rather than on its second clause.
    #[test]
    fn no_summary_slot_names_an_outcome_that_did_not_occur() {
        /// Each non-lead slot of the `Actions` variant, the word it puts on
        /// screen, and a value that makes it occur.
        const SLOTS: &[(&str, &str)] = &[
            ("skipped", "skipped"),
            ("failed", "failed"),
            ("not_attempted", "not attempted"),
            ("not_run", "not run"),
            ("aborted", "(aborted)"),
            ("after_plan", "after the plan"),
            ("stopped_by", "(stopped by onChange: make)"),
        ];

        let build = |slot: &str| ApplySummary::Actions {
            after_plan: (slot == "after_plan") as usize,
            total: 4,
            succeeded: 4,
            skipped: (slot == "skipped") as usize,
            failed: (slot == "failed") as usize,
            not_attempted: (slot == "not_attempted") as usize,
            not_run: (slot == "not_run").then_some(1),
            aborted: slot == "aborted",
            stopped_by: (slot == "stopped_by").then(|| "onChange: make".to_string()),
        };

        for (slot, word) in SLOTS {
            let named = build(slot).to_string();
            assert!(
                named.contains(word),
                "{slot} occurred, so the sentence names it: {named:?}"
            );
            let silent = build("none").to_string();
            assert!(
                !silent.contains(word),
                "{slot} did not occur, so the sentence must not name it: {silent:?}"
            );
        }

        // The lead: unconditional by design, and the whole sentence when
        // nothing else happened.
        assert_eq!(build("none").to_string(), "4 succeeded");
        assert_eq!(
            ApplySummary::Actions {
                after_plan: 0,
                total: 2,
                succeeded: 0,
                skipped: 0,
                failed: 2,
                not_attempted: 0,
                not_run: None,
                aborted: false,
                stopped_by: None,
            }
            .to_string(),
            "0 succeeded, 2 failed"
        );

        // The sibling variant answers the same question about its own second
        // half: a rollback that removed nothing does not say so.
        assert_eq!(
            ApplySummary::Rollback {
                rollback_of: 7,
                restored: 3,
                removed: 0,
            }
            .to_string(),
            "3 restored (rollback of apply 7)"
        );
    }

    /// A row an older cfgd wrote — before `skipped` was split out of
    /// `succeeded` — still parses, and a value nothing can parse falls back to
    /// itself rather than vanishing.
    #[test]
    fn an_unparseable_or_older_summary_still_renders() {
        assert_eq!(
            ApplySummary::prose(r#"{"total":3,"succeeded":3,"failed":0}"#),
            "3 succeeded"
        );
        assert_eq!(ApplySummary::prose("running"), "running");
    }
}

#[cfg(test)]
mod module_status_tests {
    use super::*;

    /// Wire contract, pinned byte-for-byte: the two tokens
    /// `reconciler::apply` writes into `module_state.status` and every
    /// `-o json` `status` field reports. The words on screen live in
    /// [`module_status_display`]; a reword there must never reach these.
    #[test]
    fn module_status_literals_are_a_pinned_wire_contract() {
        assert_eq!(MODULE_STATUS_INSTALLED, "installed");
        assert_eq!(MODULE_STATUS_ERROR, "error");
    }

    /// Wire contract, pinned byte-for-byte: the five words this function
    /// returns are ALSO the `state` field of the `cfgd status <module>`
    /// `-o json` payload, so a machine consumer matches on them. A reword is a
    /// wire break and has to be made on purpose here rather than land as an
    /// incidental find-and-replace.
    ///
    /// [`module_listing_display`] is pinned in the same test because the two
    /// are one vocabulary with two facts: the walk below drives every arm of
    /// both and states where they deliberately part, so a reword of either
    /// cannot quietly re-collide them.
    #[test]
    fn module_status_display_words_are_a_pinned_wire_contract() {
        assert_eq!(
            module_status_display(MODULE_STATUS_INSTALLED, DriftVerdict::Clean).0,
            "Synced"
        );
        assert_eq!(
            module_status_display(MODULE_STATUS_INSTALLED, DriftVerdict::Drifted).0,
            "Drifted"
        );
        assert_eq!(
            module_status_display(MODULE_STATUS_INSTALLED, DriftVerdict::Unknown).0,
            "Unknown"
        );
        assert_eq!(
            module_status_display(MODULE_STATUS_ERROR, DriftVerdict::Clean).0,
            "Failed"
        );
        assert_eq!(
            module_status_display("", DriftVerdict::Clean).0,
            "NotApplied"
        );
        assert_eq!(
            module_status_display(MODULE_STATUS_INSTALLED, DriftVerdict::Unchecked).0,
            "Applied"
        );

        // The listing vocabulary answers "is it on the machine", so the one
        // arm no check covers is where the two words part.
        assert_eq!(
            module_listing_display(MODULE_STATUS_INSTALLED, DriftVerdict::Unchecked),
            ("Installed", Role::Ok)
        );
        for (stored, drift) in [
            (MODULE_STATUS_INSTALLED, DriftVerdict::Clean),
            (MODULE_STATUS_INSTALLED, DriftVerdict::Drifted),
            (MODULE_STATUS_INSTALLED, DriftVerdict::Unknown),
            (MODULE_STATUS_ERROR, DriftVerdict::Clean),
            (MODULE_STATUS_ERROR, DriftVerdict::Unchecked),
            ("", DriftVerdict::Clean),
        ] {
            assert_eq!(
                module_listing_display(stored, drift),
                module_status_display(stored, drift),
                "{stored:?}/{drift:?} is one fact, worded once"
            );
        }
    }

    #[test]
    fn a_stored_token_maps_to_one_display_word_and_one_role() {
        assert_eq!(
            module_status_display(MODULE_STATUS_INSTALLED, DriftVerdict::Clean),
            ("Synced", Role::Ok)
        );
        assert_eq!(
            module_status_display(MODULE_STATUS_INSTALLED, DriftVerdict::Drifted),
            ("Drifted", Role::Warn)
        );
        assert_eq!(
            module_status_display(MODULE_STATUS_ERROR, DriftVerdict::Clean),
            ("Failed", Role::Fail)
        );
        // A failed apply outranks a drift finding: the module is broken, not
        // merely out of date.
        assert_eq!(
            module_status_display(MODULE_STATUS_ERROR, DriftVerdict::Drifted),
            ("Failed", Role::Fail)
        );
        // No check covers the module, so the word is the record's own fact.
        // The role is `Ok`, since `Pending` would say the apply has not
        // finished: the apply really did complete, and only the claim about
        // the machine agreeing with it is missing.
        assert_eq!(
            module_status_display(MODULE_STATUS_INSTALLED, DriftVerdict::Unchecked),
            ("Applied", Role::Ok)
        );
        // A failed apply still outranks the absence of a check.
        assert_eq!(
            module_status_display(MODULE_STATUS_ERROR, DriftVerdict::Unchecked),
            ("Failed", Role::Fail)
        );
    }

    /// A check that could not run outranks the drift answer it withheld, and
    /// is the one input that can take a `Synced` off a module that recorded a
    /// clean apply — the same ranking `--exit-code` encodes when it exits
    /// `Error` (1) ahead of `DriftDetected` (5).
    #[test]
    fn an_unanswered_check_outranks_the_drift_verdict_it_withheld() {
        assert_eq!(DriftVerdict::from_checks(false, false), DriftVerdict::Clean);
        assert_eq!(
            DriftVerdict::from_checks(true, false),
            DriftVerdict::Drifted
        );
        assert_eq!(
            DriftVerdict::from_checks(false, true),
            DriftVerdict::Unknown
        );
        assert_eq!(DriftVerdict::from_checks(true, true), DriftVerdict::Unknown);
        // The ANSWERED-check fold never mints `Unchecked`: whether a check
        // covers the owner at all is the caller's question, not this one's.
        for (drifted, errored) in [(false, false), (true, false), (false, true), (true, true)] {
            assert_ne!(
                DriftVerdict::from_checks(drifted, errored),
                DriftVerdict::Unchecked
            );
        }
        assert_eq!(
            module_status_display(MODULE_STATUS_INSTALLED, DriftVerdict::Unknown),
            ("Unknown", Role::Warn)
        );
    }

    /// Wire contract, pinned byte-for-byte: the two tokens the
    /// `config_sources.status` column ever holds. The words on screen live in
    /// [`source_status_display`]; a reword there must never reach these.
    #[test]
    fn source_status_literals_are_a_pinned_wire_contract() {
        assert_eq!(SOURCE_STATUS_ACTIVE, "active");
        assert_eq!(SOURCE_STATUS_ERROR, "error");
    }

    #[test]
    fn a_source_token_maps_to_one_display_word_and_one_role() {
        assert_eq!(
            source_status_display(SOURCE_STATUS_ACTIVE),
            ("Active", Role::Ok)
        );
        assert_eq!(
            source_status_display(SOURCE_STATUS_ERROR),
            ("Failed", Role::Fail)
        );
        assert_eq!(source_status_display("pending"), ("Pending", Role::Pending));
        for stored in ["unknown", "syncing", ""] {
            assert_eq!(
                source_status_display(stored),
                ("Unknown", Role::Pending),
                "{stored:?} should read Unknown"
            );
        }
    }

    #[test]
    fn every_no_record_spelling_reads_not_applied() {
        for stored in ["not applied", "not yet applied", "pending", "available", ""] {
            assert_eq!(
                module_status_display(stored, DriftVerdict::Clean),
                ("NotApplied", Role::Pending),
                "{stored:?} should read NotApplied"
            );
        }
    }
}

/// A module's state in the state store.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleStateRecord {
    pub module_name: String,
    pub installed_at: String,
    pub last_applied: Option<i64>,
    pub packages_hash: String,
    pub files_hash: String,
    pub git_sources: Option<String>,
    pub status: String,
}

/// A file backup record from the safety store. Internal-only DAO; the
/// `content` blob would balloon JSON output, so deliberately non-`Serialize` —
/// surface via a derived view-struct if you need to expose this through
/// the CLI.
#[derive(Debug, Clone)]
pub struct FileBackupRecord {
    pub id: i64,
    pub apply_id: i64,
    pub file_path: String,
    pub content_hash: String,
    pub content: Vec<u8>,
    pub permissions: Option<u32>,
    pub was_symlink: bool,
    pub symlink_target: Option<String>,
    pub oversized: bool,
    pub backed_up_at: String,
    /// Whether the file existed at backup time. `false` marks a pre-action
    /// backup of a CREATE action; rollback removes such files rather than
    /// restoring their (empty) content.
    pub existed: bool,
    /// Whether an earlier version recorded a link here with the content behind
    /// it, which it did for a link cfgd deployed as well as for one of the user's.
    pub from_older: bool,
}

impl FileBackupRecord {
    /// Whether this recorded a link and the content of the file it leads to,
    /// which a restore writes there. A link recorded on its own has no hash.
    pub(crate) fn holds_content_behind_link(&self) -> bool {
        self.was_symlink && !self.oversized && !self.content_hash.is_empty()
    }

    /// Where the recorded link leads: one hop, from its own directory.
    pub(crate) fn link_destination(&self) -> Option<PathBuf> {
        let dir = Path::new(&self.file_path).parent()?;
        Some(dir.join(self.symlink_target.as_ref()?))
    }
}

/// Outcome of one declarative backup run (`spec.backups[]`).
///
/// All but `Orphaned` are what the run itself produced: a snapshot was written
/// (`Success`), one was due and none was written (`Failed`), or none was due
/// (`Unchanged`, `SourceMissing`). A `postBackup` hook that fails
/// *after* a good copy leaves the run `Success` with
/// [`BackupRunRecord::error`] populated — see [`crate::backup::run_backup`]
/// for why. `Orphaned` is the one a LATER run assigns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum BackupRunStatus {
    /// A snapshot was written to the destination.
    Success,
    /// No snapshot was written: a `preBackup` hook failed, or the copy did.
    Failed,
    /// The snapshot this row records sits outside the unit's current
    /// destination, so the unit's `destination:` moved after it was written.
    ///
    /// Assigned by the retention prune, which used to DROP such a row — and
    /// with the row went the only proof the path was ever cfgd's, leaving the
    /// payload uncollectable by anything but the operator's own `rm`. The row
    /// is the proof, so it is kept and re-classified instead:
    /// [`crate::backup::collect_orphans`] is what removes the recorded path
    /// and then the row. It is no longer a restorable snapshot
    /// ([`BackupRunRecord::has_artifact`]) and occupies no retention slot.
    Orphaned,
    /// The source holds exactly what the newest snapshot holds or, ahead of an
    /// apply, what cfgd last wrote there, so no snapshot was written and
    /// nothing was pruned.
    Unchanged,
    /// The source does not exist yet, ahead of an apply that may create it, so
    /// there was nothing to back up.
    SourceMissing,
}

impl BackupRunStatus {
    /// The persisted token, and the one every `-o json` payload reports — the
    /// DB spelling and the wire spelling are the same string by construction.
    pub fn as_str(&self) -> &'static str {
        match self {
            BackupRunStatus::Success => "success",
            BackupRunStatus::Failed => "failed",
            BackupRunStatus::Orphaned => "orphaned",
            BackupRunStatus::Unchanged => "unchanged",
            BackupRunStatus::SourceMissing => "sourceMissing",
        }
    }

    /// Whether the run ended with no snapshot to take: it wrote none and none
    /// was missing.
    pub fn copied_nothing(&self) -> bool {
        matches!(
            self,
            BackupRunStatus::Unchanged | BackupRunStatus::SourceMissing
        )
    }

    /// Parse the persisted form. An unrecognized token reads as `Failed`: a row
    /// cfgd cannot interpret must never be treated as a restorable snapshot.
    pub(in crate::state) fn from_str(s: &str) -> Self {
        match s {
            "success" => BackupRunStatus::Success,
            "orphaned" => BackupRunStatus::Orphaned,
            "unchanged" => BackupRunStatus::Unchanged,
            "sourceMissing" => BackupRunStatus::SourceMissing,
            _ => BackupRunStatus::Failed,
        }
    }
}

/// The word a person reads for a recorded backup run's outcome, with the role
/// that tints it — the display counterpart of [`BackupRunStatus::as_str`],
/// which stays the untouched wire token, and the backup analogue of
/// [`source_status_display`]. Its arms are matched against `as_str()` rather
/// than against literals of their own, so the stored spelling and the shown one
/// cannot drift apart.
///
/// A token neither arm recognises is shown VERBATIM rather than renamed:
/// `BackupRunStatus::from_str` reads one as `Failed` for safety, and a screen
/// asserting "Failed" about a row cfgd could not interpret would be a claim it
/// has no basis for. It carries `Role::Pending` for the same reason
/// `source_status_display`'s unknown arm does: cfgd cannot say.
pub fn backup_run_status_display(stored: &str) -> (&str, Role) {
    if stored == BackupRunStatus::Success.as_str() {
        ("Success", Role::Ok)
    } else if stored == BackupRunStatus::Failed.as_str() {
        ("Failed", Role::Fail)
    } else if stored == BackupRunStatus::Orphaned.as_str() {
        // Warn, not Fail: the run itself succeeded, and what needs attention is
        // a payload sitting where nothing prunes it.
        ("Orphaned", Role::Warn)
    } else if stored == BackupRunStatus::Unchanged.as_str() {
        ("Unchanged", Role::Ok)
    } else if stored == BackupRunStatus::SourceMissing.as_str() {
        ("Source Missing", Role::Skipped)
    } else {
        (stored, Role::Pending)
    }
}

/// The values a backup run supplies when it is recorded — every column of
/// `backup_runs` except the autoincrement `id`.
///
/// Separate from [`BackupRunRecord`] so the insert cannot be called with a
/// fabricated id, and so the returned record's id is always the real rowid.
#[derive(Debug, Clone)]
pub struct BackupRunDraft {
    pub name: String,
    /// Source path, posix-folded so a run recorded on Windows compares equal to
    /// the same source recorded on Unix.
    pub source: String,
    /// Posix-folded path of the snapshot on disk; `None` when the run produced
    /// no artifact. Retention pruning treats `Some` as "there is something to
    /// delete".
    pub destination_path: Option<String>,
    /// Bytes the snapshot occupies (file length, or the sum of the copied tree).
    pub size_bytes: Option<u64>,
    pub status: BackupRunStatus,
    /// Failure detail. Set on every `Failed` run, and on a `Success` or
    /// `Unchanged` run whose `postBackup` hook failed.
    pub error: Option<String>,
    pub started_at: String,
    pub finished_at: String,
}

/// A recorded backup run, as read back from `backup_runs`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupRunRecord {
    pub id: i64,
    pub name: String,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    pub status: BackupRunStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub started_at: String,
    pub finished_at: String,
}

impl BackupRunRecord {
    /// Whether the run wrote a snapshot, or had none to write, AND every hook
    /// it ran succeeded — the predicate a caller uses to decide its exit code.
    /// A `Success` run carrying a `postBackup` failure is deliberately not
    /// clean.
    pub fn is_clean(&self) -> bool {
        (self.status == BackupRunStatus::Success || self.status.copied_nothing())
            && self.error.is_none()
    }

    /// Whether this run left a snapshot on disk that still belongs to its
    /// unit — the predicate every restorable-snapshot reader and the retention
    /// accounting ask.
    ///
    /// An [`BackupRunStatus::Orphaned`] row still NAMES a path, and that path
    /// is what `cfgd backup gc` removes; it is not one of the unit's snapshots
    /// any more, so it is neither restorable nor allowed to evict one that is.
    pub fn has_artifact(&self) -> bool {
        self.destination_path.is_some() && self.status != BackupRunStatus::Orphaned
    }
}

/// A journal entry for a single action within an apply. Internal-only DAO;
/// used by rollback and apply-recovery paths.
#[derive(Debug, Clone)]
pub struct JournalEntry {
    pub id: i64,
    pub apply_id: i64,
    /// Where the action sits in the run's plan — the position in the flattened
    /// group order, over the actions that survive `--phase`. Not a dispatch
    /// counter: package work dispatches in Rule P's tiers, not in plan order.
    pub action_index: i64,
    /// When the action actually finished: a monotonic counter assigned on the
    /// coordinator thread at collection. `None` for a row whose run was killed
    /// between its begin and its collection.
    pub completion_index: Option<i64>,
    pub phase: String,
    pub action_type: String,
    pub resource_id: String,
    pub pre_state: Option<String>,
    /// For a system setting that changed files alone, their paths as a JSON list.
    pub post_state: Option<String>,
    pub status: String,
    pub error: Option<String>,
    pub started_at: String,
    pub completed_at: Option<String>,
    pub script_output: Option<String>,
}

/// The recorded id of the live-session refresh, once
/// `env:session:refresh` has been split into its `(type, id)` halves.
/// Two readers match on it — the rollback classifier and the status
/// dashboard's Managed Resources table — and a second spelling would let one
/// of them treat the session surface as an ordinary env file.
pub const ENV_SESSION_RESOURCE_ID: &str = "refresh";

impl JournalEntry {
    /// Whether this entry's writes are covered by the file-backup restore
    /// path, so rollback must not report it as an unrecoverable action.
    /// Module file deploys journal as `action_type = "module"` with a
    /// `<name>:files:<n>` resource id — their writes go through
    /// `store_file_backup` like plain file actions, only the id shape differs.
    /// Env rows are file work too: `env:write:*` / `env:inject:*` journal with
    /// the target path as the id and are captured via `action_target_path` —
    /// except the live-session refresh (`env:session:refresh`, id `"refresh"`),
    /// whose session-manager state has no backup to restore.
    ///
    /// Classification is by resource identity alone, never by the phase the row
    /// was written under: a module's encryption/strategy skip journals in the
    /// `files` phase without writing anything, so a phase term would report it
    /// as restorable file work.
    pub fn is_file_work(&self) -> bool {
        self.action_type == "file"
            || self.resource_id.starts_with("file:")
            || (self.action_type == "module" && self.resource_id.split(':').nth(1) == Some("files"))
            || (self.action_type == "env" && self.resource_id != ENV_SESSION_RESOURCE_ID)
    }

    /// Whether putting the files at `restored` back undoes this entry. A system
    /// setting counts when its run recorded that it changed files alone and each
    /// of them is among those; the paths are spelled as `file_backups` keys.
    pub fn is_undone_by(&self, restored: &std::collections::HashSet<String>) -> bool {
        self.is_file_work()
            || (self.action_type == "system"
                && self
                    .files_changed()
                    .is_some_and(|files| files.iter().all(|file| restored.contains(file))))
    }

    /// The files this entry's action changed, for a system setting that changed
    /// nothing else. `None` for every other entry, and for one an earlier version
    /// recorded.
    fn files_changed(&self) -> Option<Vec<String>> {
        serde_json::from_str(self.post_state.as_deref()?).ok()
    }
}

/// A compliance snapshot summary row from the state store.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComplianceHistoryRow {
    pub id: i64,
    pub timestamp: String,
    pub compliant: i64,
    pub warning: i64,
    pub violation: i64,
}

/// A module file manifest entry — tracks which files a module deployed.
/// Internal-only DAO.
#[derive(Debug, Clone)]
pub struct ModuleFileRecord {
    pub module_name: String,
    pub file_path: String,
    pub content_hash: String,
    pub strategy: String,
    pub last_applied: Option<i64>,
}
