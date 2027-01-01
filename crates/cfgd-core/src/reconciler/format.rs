use crate::PathDisplayExt;
use crate::config::LOCAL_LAYER;
use crate::providers::{FileAction, PackageAction, SecretAction};
use crate::to_posix_string;

use super::env_engine::{ENV_VERB_INJECT, ENV_VERB_WRITE};
use super::types::{
    Action, ENV_RC_RESOURCE_TYPE, ENV_RESOURCE_TYPE, ENV_SESSION_RESOURCE_TYPE, EnvAction,
    ManagerAction, ModuleAction, ModuleActionKind, OwnerGroup, ScriptAction, ScriptPhase,
    SystemAction,
};

/// Resource id of the live-session env refresh. The planner and
/// `apply_env_action` must both emit it verbatim: it is the only env surface
/// with no path to key on, so a divergence between the two makes the applied
/// result unmatchable against the action that planned it.
pub(super) const LIVE_SESSION_RESOURCE_ID: &str = "env:session:refresh";

/// The ONE composition of a system setting's `<configurator>.<key>` identity.
///
/// Three surfaces write this string and match it against each other:
/// [`format_action_description`] mints the `managed_resources` id and the
/// journal `resource_id`, `cli::live_drift` mints the `drift_events` id that
/// `resolve_drift` must find, and `compliance::collect_system_checks` mints the
/// check key `compliance diff` pairs two snapshots on. A byte of divergence
/// between any two of them means drift that is recorded but never resolved, so
/// they derive it here rather than each holding its own `format!`.
///
/// A key may be a URL holding credentials (git's `url.<base>.insteadOf`). The
/// id is stored and printed, so it carries the key without them.
///
/// The debug assertion is the structural half of the same guarantee: a
/// [`crate::providers::SystemDrift::key`] that opens with its own
/// configurator's name doubles the name into all three, and because two of them
/// are persisted, undoing that later costs a state migration. Debug-only
/// because the string still composes correctly for an id that carries it — the
/// result is ugly and expensive, not wrong — and a release build must not
/// panic mid-apply over a naming defect.
pub fn system_resource_key(configurator: &str, key: &str) -> String {
    debug_assert_system_key_undoubled(configurator, key);
    // composed-id-ok: this IS the composer every other site routes through
    format!("{configurator}.{}", crate::display_url_value(key))
}

/// The diagnostic for a drift key that repeats its own configurator's name, or
/// `None` when the key is well-formed.
///
/// The ONE statement of the rule, so the two enforcement sites cannot drift
/// apart in what they detect or in what they say: this crate asserts it in
/// debug builds through `debug_assert_system_key_undoubled`, and each
/// configurator's diff test asserts it unconditionally against its own fixture
/// (`cfgd::system::assert_keys_undoubled`).
pub fn system_key_doubling_error(configurator: &str, key: &str) -> Option<String> {
    key.starts_with(&format!("{configurator}.")).then(|| {
        format!(
            "{configurator}: drift key `{key}` repeats the configurator name; \
             `system:{configurator}.<key>` is composed around it"
        )
    })
}

/// The diagnostic for a pre-skip reason that repeats a noun its own action's
/// subject already carries, or `None` when the two halves say different things.
///
/// The ONE statement of the rule for the withheld row's two slots, and the
/// third member of the family `system_key_doubling_error` and
/// `note_tag_doubling_error` already hold: a row composes as
/// `<subject> — <reason>`, so a subject naming the very thing the reason says
/// is missing prints one noun twice on one line —
/// `publish 3 vars to the session manager — no session manager`. The subject
/// names what the work is FOR, the reason names what the host does not have.
///
/// Judged on the reason's own noun, which is the reason minus the `no ` a
/// wording of absence opens on: [`crate::NO_SESSION_MANAGER`] stays the one
/// wording of that absence, read by the plan, the apply's skip detail and
/// `status`'s session row alike, so the doubling is fixed on the subject side.
pub fn pre_skip_doubling_error(subject: &str, reason: &str) -> Option<String> {
    let noun = reason.strip_prefix("no ").unwrap_or(reason);
    subject.contains(noun).then(|| {
        format!(
            "pre-skip row `{subject} — {reason}` repeats `{noun}`;              the subject names the work and the reason names what is missing"
        )
    })
}

/// The verb [`action_display_subject`] opens a [`FileAction::Skip`] row with,
/// read by the composer and by [`file_skip_reason_doubling_error`] so the rule
/// and the row cannot disagree about which word the row has already said.
pub const FILE_SKIP_VERB: &str = "skip";

/// The diagnostic for a [`FileAction::Skip`] reason that opens on a restatement
/// of the verb its own composer already spelled, or `None` when the reason adds
/// what the row does not already say.
///
/// The fourth member of the doubling family, and the only ONE-slot member:
/// [`action_display_subject`] composes this action as
/// `skip <target>: <reason>`, a single string with the reason embedded in it, so
/// [`pre_skip_doubling_error`] cannot judge it — that predicate asks whether the
/// SUBJECT contains the reason's noun, which a composed subject does by
/// construction, for every reason, correct ones included. What the row has
/// already said by the time a reader reaches the reason is therefore just
/// [`FILE_SKIP_VERB`], and that is the one word the reason may not repeat:
/// `skip ~/.gitconfig: skipped: target exists as unmanaged file` spends it
/// twice on one line. Judged on the reason's opening word alone, stemmed, so
/// `skipped`, `skipping` and a trailing `:` are all the same offence, while a
/// reason that merely mentions the verb later states something the row does not.
/// A reason whose own first word merely BEGINS with the verb (`skiplist`) is
/// refused too: the stem cannot tell a longer word from the verb it contains,
/// and refusing the rare honest one is the cheap direction when the expensive
/// one is a row that says `skip` twice — `// file-skip-reason-ok: <why>` is how
/// such a reason states that it is not a restatement. That marker waives the
/// DOUBLING judgement and nothing else: a mint whose reason the static half
/// cannot read at all is a different exemption under its own marker, because one
/// spelling for both let a hatch placed for unreadability silence this rule over
/// a reason whose bytes were there to be judged.
///
/// Enforced at both ends, as the family's other members are, and neither end
/// covers what the other misses: the composition asserts it in debug builds, so
/// a reason's actual bytes are judged however they were produced, but only on a
/// path a debug build executes — in a release build, by nothing. The static
/// half is `no_file_skip_reason_repeats_the_verb_its_row_already_spelled`,
/// which judges every production mint whose reason it can read as a string
/// literal or as a one-line `const`, and REFUSES a mint whose reason it cannot
/// read — by the RULE, whatever the shape, so a local binding and a `reason`
/// field-init shorthand are refused exactly as a `format!` is.
pub fn file_skip_reason_doubling_error(reason: &str) -> Option<String> {
    let opener = reason
        .split(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    opener.starts_with(FILE_SKIP_VERB).then(|| {
        format!(
            "skip reason `{reason}` opens on `{opener}`; the row is already \
             `{FILE_SKIP_VERB} <target>: <reason>`, so the reason says why, not that"
        )
    })
}

/// Debug-only guard that a pre-skip reason does not double its own subject,
/// returning the reason so every arm of [`Action::pre_skip_reason`] is checked
/// by the shape of how it answers rather than by a test remembering to.
///
/// Debug-only for the same reason its drift-key sibling is: the row still
/// composes, it just says one noun twice, and a release build must not panic
/// mid-plan over a wording defect.
pub(crate) fn debug_checked_pre_skip_reason(action: &Action, reason: &'static str) -> &'static str {
    if cfg!(debug_assertions)
        && let Some(message) = pre_skip_doubling_error(
            &action_display_subject(action, crate::output::theme::ICON_ARROW).to_string(),
            reason,
        )
    {
        debug_assert!(false, "{message}");
    }
    reason
}

/// Debug-only guard that a skip reason does not restate the row's own verb.
///
/// Called from the composition itself, which is the only place that knows the
/// verb was already spelled, so a reason reaching the row from anywhere is
/// checked rather than only the ones a walk can read out of the sources.
/// Debug-only like its two siblings: the row still composes, it merely says one
/// word twice, and a release build must not panic mid-plan over a wording
/// defect.
fn debug_assert_file_skip_reason_undoubled(reason: &str) {
    if cfg!(debug_assertions)
        && let Some(message) = file_skip_reason_doubling_error(reason)
    {
        debug_assert!(false, "{message}");
    }
}

/// Debug-only guard that a configurator's drift key does not repeat its name.
///
/// Called by [`system_resource_key`] and from the planner, which is where a
/// configurator's `diff` output first meets its name and so catches every
/// configurator on every planning run rather than only the ones whose keys a
/// test pins.
pub(crate) fn debug_assert_system_key_undoubled(configurator: &str, key: &str) {
    if cfg!(debug_assertions)
        && let Some(message) = system_key_doubling_error(configurator, key)
    {
        debug_assert!(false, "{message}");
    }
}

/// Append source provenance suffix for non-local origins.
pub(super) fn provenance_suffix(origin: &str) -> String {
    if origin.is_empty() || origin == LOCAL_LAYER {
        String::new()
    } else {
        format!(" <- {origin}")
    }
}

/// Format a canonical description of an action.
///
/// Used as the SQLite `managed_resource` resource_id, the
/// `ActionResult.description` JSON field, AND the user-facing apply-error
/// printer line. Embedded paths are always folded to POSIX form via
/// `to_posix_string` so the same logical resource carries the same key on
/// every OS — drift correlation, JSON wire form, and human display all
/// agree.
pub fn format_action_description(action: &Action) -> String {
    let path_str = to_posix_string;
    match action {
        Action::File(fa) => match fa {
            FileAction::Create { target, .. } => format!("file:create:{}", path_str(target)),
            FileAction::Update { target, .. } => format!("file:update:{}", path_str(target)),
            FileAction::Delete { target, .. } => format!("file:delete:{}", path_str(target)),
            FileAction::SetPermissions { target, mode, .. } => {
                format!("file:chmod:{:#o}:{}", mode, path_str(target))
            }
            FileAction::Skip { target, .. } => format!("file:skip:{}", path_str(target)),
        },
        Action::Package(pa) => match pa {
            PackageAction::Install {
                manager, packages, ..
            } => format!("package:{}:install:{}", manager, packages.join(",")),
            PackageAction::Uninstall {
                manager, packages, ..
            } => format!("package:{}:uninstall:{}", manager, packages.join(",")),
            PackageAction::Skip { manager, .. } => format!("package:{}:skip", manager),
        },
        Action::Secret(sa) => match sa {
            SecretAction::Decrypt {
                target, backend, ..
            } => format!("secret:decrypt:{}:{}", backend, path_str(target)),
            SecretAction::Resolve {
                provider,
                reference,
                target,
                ..
            } => format!(
                "secret:resolve:{}:{}:{}",
                provider,
                reference,
                path_str(target)
            ),
            SecretAction::ResolveEnv {
                provider,
                reference,
                envs,
                ..
            } => format!(
                "secret:resolve-env:{}:{}:[{}]",
                provider,
                reference,
                envs.join(",")
            ),
            SecretAction::Skip { source, .. } => format!("secret:skip:{}", source),
        },
        Action::System(sa) => match sa {
            SystemAction::SetValue {
                configurator, key, ..
            } => format!("system:{}", system_resource_key(configurator, key)),
            SystemAction::Skip { configurator, .. } => {
                format!("system:{}:skip", configurator)
            }
            SystemAction::ConfigureAfterInstall { configurator, .. } => {
                format!("system:{}:after-install", configurator)
            }
        },
        Action::Script(sa) => match sa {
            // Resource-id / state-matching key, NOT a display string: this
            // return value is the SQLite `managed_resource` id and the
            // `ActionResult.description` JSON field. Condensing `run_str()`
            // here would reshape the id and break drift matching against
            // every already-recorded state row for a module with a
            // multi-line inline script — leave it byte-identical.
            ScriptAction::Run { entry, phase, .. } => {
                format!("script:{}:{}", phase.display_name(), entry.run_str())
            }
        },
        Action::Module(ma) => match &ma.kind {
            ModuleActionKind::InstallPackages { resolved } => {
                module_packages_description(&ma.module_name, resolved)
            }
            ModuleActionKind::DeployFiles { declared_total, .. } => {
                module_files_description(&ma.module_name, *declared_total)
            }
            ModuleActionKind::RunScript { .. } => {
                format!("module:{}:script", ma.module_name)
            }
            ModuleActionKind::Skip { .. } => {
                format!("module:{}:skip", ma.module_name)
            }
            ModuleActionKind::FilesRefused { .. } => {
                format!(
                    "module:{}:{}",
                    ma.module_name,
                    super::MODULE_FACET_FILES_REFUSED
                )
            }
        },
        Action::Env(ea) => match ea {
            EnvAction::WriteEnvFile { path, .. } | EnvAction::RefuseEnvFile { path, .. } => {
                format!("env:{}:{}", ENV_VERB_WRITE, path_str(path))
            }
            EnvAction::InjectSourceLine { rc_path, .. } => {
                format!("env:{}:{}", ENV_VERB_INJECT, path_str(rc_path))
            }
            EnvAction::RefreshLiveSession { .. } => LIVE_SESSION_RESOURCE_ID.to_string(),
        },
        // The DAG's own node id: an edge names the string the journal row was
        // written under, so a dependent can be resolved against a completed
        // node without a second naming scheme.
        Action::Manager(ma) => ma.node_id(),
    }
}

/// Condense `desc` for a status-subject/error-message/bullet display only
/// when `action` carries something the wire keeps whole and a row cannot:
/// a raw, potentially multi-line script body (`format_action_description`'s
/// `Action::Script` arm and `format_module_action_body`'s
/// `ModuleActionKind::RunScript` arm both embed `run_str()` verbatim), or an
/// operand LIST, whose display subject folds the home directory
/// ([`action_display_subject`]) while the wire string keeps the absolute
/// path a script can `cat`. `-o json` payloads and
/// `ActionResult.description` stay byte-identical to the
/// source body. Callers must keep the raw `desc` for
/// `ActionResult.description` / journal persistence / the `-o json` plan
/// payload — this helper is display-only.
pub fn condense_action_desc_for_display(action: &Action, desc: &str) -> String {
    let embeds_raw_script = matches!(action, Action::Script(_))
        || matches!(
            action,
            Action::Module(ModuleAction {
                kind: ModuleActionKind::RunScript { .. },
                ..
            })
        );
    if embeds_raw_script {
        crate::output::condense_script_label(desc)
    } else if carries_operand_list(action) {
        action_display_subject(action, crate::output::theme::ICON_ARROW).body
    } else {
        desc.to_string()
    }
}

/// Whether `action`'s DISPLAY subject, not the raw wire description, is the
/// row's authority. Package/module installs qualify because their subject is
/// an operand LIST the wire string does not fold home into; `DeployFiles`
/// qualifies for a different reason — its subject is a bare count
/// (`deploy 3 files`) the wire description never states — but the two land in
/// one predicate because both need the same swap in
/// [`condense_action_desc_for_display`].
fn carries_operand_list(action: &Action) -> bool {
    matches!(
        action,
        Action::Package(PackageAction::Install { .. } | PackageAction::Uninstall { .. })
            | Action::Module(ModuleAction {
                kind: ModuleActionKind::InstallPackages { .. }
                    | ModuleActionKind::DeployFiles { .. },
                ..
            })
    )
}

/// What a row is CALLED on a line that names it as a blocker: its head, with
/// the operand list left off.
///
/// A wait reason fills the BLOCKED row's detail slot, and the row it names is
/// already on screen with every one of its operands spelled out. Restating
/// them makes a neighbour's reason a second copy of that list — an eleven-name
/// `queued behind apt install …` beside the eleven-name row it points at — so
/// a blocker is named by the head a reader matches against the row they can
/// see. `None` for a subject carrying no operand list, which is its own head
/// already.
pub(super) fn action_display_head(action: &Action) -> Option<String> {
    match action {
        Action::Package(PackageAction::Install { manager, .. }) => {
            Some(format!("{manager} install"))
        }
        Action::Package(PackageAction::Uninstall { manager, .. }) => {
            Some(format!("{manager} uninstall"))
        }
        Action::Module(ModuleAction {
            kind: ModuleActionKind::InstallPackages { resolved },
            ..
        }) => resolved
            .first()
            .map(|pkg| format!("{} install", pkg.manager)),
        // A deploy's subject is a bare count (`deploy 3 files`), never an
        // operand list any more — it is already its own head, like every
        // other non-operand-list shape below.
        _ => None,
    }
}

/// An action's display subject, split at the marker the tree paints in its own
/// style.
///
/// Rendered, it is ONE string: `<marker>: <body>`, or just `<body>` when no
/// marker applies (every action kind but a script). The split exists because
/// the status renderer styles the marker and leaves the body in the terminal
/// foreground — not because the two halves may be composed differently at
/// different sites.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplaySubject {
    /// Rendered first, followed by `: `. `None` for everything but a script.
    pub marker: Option<String>,
    pub body: String,
}

impl std::fmt::Display for DisplaySubject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.marker {
            Some(marker) => write!(f, "{marker}: {}", self.body),
            None => f.write_str(&self.body),
        }
    }
}

/// The ONE display subject of an action.
///
/// The preview bullet, the phase's alignment column and the execution tree's
/// status line all derive from this, so the three cannot disagree about what an
/// action is called — a shorter executed subject silently mis-pads every
/// trailing field in the phase, and a preview that names a different string
/// than the execution is a lie about what ran.
///
/// Display-only. The persisted strings — the `managed_resources` id, the
/// journal `resource_id`, `ActionResult.description` and the `-o json` plan
/// payload — stay byte-identical to the source body and come from
/// [`format_action_description`] / [`format_plan_item`] instead.
pub fn action_display_subject(action: &Action, arrow: &str) -> DisplaySubject {
    action_display_subject_within(action, None, arrow)
}

/// [`action_display_subject`] for a row that knows how wide it may be.
///
/// `budget` is the columns the subject may occupy — [`Printer::subject_budget`]
/// on the sink the row is drawn to — and it binds the one subject part that
/// has no operands to lose: a script LABEL, which is a body no reader can
/// reconstruct from a fragment anyway. An operand list never reads it. A
/// subject names every package, every file and every manager it acts on, and
/// a list too long for the line WRAPS under the row's own hang indent rather
/// than being cut, because a row that generalizes what is about to be
/// installed is a row a reader cannot check. `None` is the answer a capture
/// or a redirected stream gets, and every surface that renders ONE report
/// reads the same budget: the preview bullet, the alignment column, the
/// apply ledger, the live tree and the lane dispatcher's wait lines, so one
/// action is still one string wherever it is painted.
///
/// [`Printer::subject_budget`]: crate::output::Printer::subject_budget
pub fn action_display_subject_within(
    action: &Action,
    budget: Option<usize>,
    arrow: &str,
) -> DisplaySubject {
    match action {
        Action::Script(ScriptAction::Run {
            entry,
            phase,
            origin,
        }) => script_run_subject_within(entry.run_str(), phase, origin, budget),
        Action::Module(
            ma @ ModuleAction {
                kind: ModuleActionKind::RunScript { script, phase },
                ..
            },
        ) => module_script_subject_within(script.run_str(), phase, ma.origin.as_deref(), budget),
        // A count, not an operand list: every target this deploy writes is its
        // own child row (`deploy_file_children`), so the subject states how
        // many rather than naming them a second time. Unlike a package
        // install or a script body, no width ever cuts this — the count is
        // never wider than the budget a wait reason already reserves.
        Action::Module(ModuleAction {
            kind: ModuleActionKind::DeployFiles { files, .. },
            ..
        }) => DisplaySubject {
            marker: None,
            body: format!("deploy {}", crate::pluralize(files.len(), "file")),
        },
        // The fold is the DISPLAY seam's alone: `format_plan_item` feeds the
        // `-o json` plan payload and keeps the absolute path.
        _ => DisplaySubject {
            marker: None,
            body: crate::fold_home_in_text(&plan_item(action, arrow)),
        },
    }
}

/// Every file a `DeployFiles` action writes, target then resolved method, in
/// manifest order — the ONE producer both trees render as the action's child
/// rows (`render_plan_tree`'s bullet arm and `apply::emit_action_line`'s
/// executed row), so a preview and its settled row cannot enumerate two
/// different lists. `None` for every other action kind. The method is the
/// per-file [`crate::config::FileStrategy`] resolved with its own default
/// (never `effective_file_strategies`, which resolves from a bare target
/// path — this caller already holds the `ResolvedFile` its own strategy came
/// from).
pub(super) fn deploy_file_children(action: &Action) -> Option<Vec<(String, String)>> {
    let Action::Module(ModuleAction {
        kind: ModuleActionKind::DeployFiles { files, .. },
        ..
    }) = action
    else {
        return None;
    };
    Some(
        files
            .iter()
            .map(|file| {
                // Absolute here; `render_child_row` folds home the way
                // `render_hint` folds its own text — one fold, at the
                // renderer boundary, never at the producer.
                let target = file.target.display_posix();
                // The plan settles the configured default into the action, so
                // this display path never resolves one itself — the type's own
                // default is NOT `registry.default_file_strategy`, and re-
                // deriving here is how the tree and the manifest disagreed.
                let method = file.strategy.unwrap_or_default().method_label();
                (target, method.to_string())
            })
            .collect(),
    )
}

/// [`action_display_subject`] for a profile script, reachable from the apply
/// path that holds the `ScriptAction`'s parts rather than the `Action`.
pub fn script_run_subject(run: &str, phase: &ScriptPhase, origin: &str) -> DisplaySubject {
    script_run_subject_within(run, phase, origin, None)
}

/// [`script_run_subject`] cut to `budget`, the report's own subject budget;
/// the apply path reads it off the printer, which answers the claimed report
/// budget while the run holds one. A script LABEL is the one subject part a
/// budget cuts — a body is not a list of operands, and no reader can check a
/// row against a shell one-liner the way they check one against the packages
/// it names.
pub fn script_run_subject_within(
    run: &str,
    phase: &ScriptPhase,
    origin: &str,
    budget: Option<usize>,
) -> DisplaySubject {
    let marker = format!("run {} script", phase.display_name());
    let body = script_body_display(run, origin, budget, &marker);
    DisplaySubject {
        marker: Some(marker),
        body,
    }
}

/// [`action_display_subject`] for a module script — the module's own hook name
/// is the marker, matching `format_module_action_body`'s `RunScript` arm.
pub fn module_script_subject(
    run: &str,
    phase: &ScriptPhase,
    origin: Option<&str>,
) -> DisplaySubject {
    module_script_subject_within(run, phase, origin, None)
}

/// [`module_script_subject`] cut to `budget`; see [`script_run_subject_within`].
pub fn module_script_subject_within(
    run: &str,
    phase: &ScriptPhase,
    origin: Option<&str>,
    budget: Option<usize>,
) -> DisplaySubject {
    let marker = phase.display_name().to_string();
    let body = script_body_display(run, origin.unwrap_or(""), budget, &marker);
    DisplaySubject {
        marker: Some(marker),
        body,
    }
}

/// The display subject of a hook script that has no planned `Action` behind it
/// — the daemon's `onDrift` hooks and the backup engine's `preBackup` /
/// `postBackup` hooks, which run outside a plan.
///
/// One derivation for two readers that must agree byte-for-byte: the caller
/// that opens the pseudo-phase derives its alignment column from this string
/// BEFORE any script runs, and `ScriptStatus` composes the very same string
/// onto the status line as each script finishes. Two copies of the format mis-
/// pad every line in the group the moment either one moves.
pub fn hook_script_subject(marker: &str, run: &str) -> DisplaySubject {
    DisplaySubject {
        marker: Some(marker.to_string()),
        body: crate::output::condense_script_label(run),
    }
}

/// The subject of a script with neither a planned action nor a hook marker:
/// the condensed body alone.
pub fn bare_script_subject(run: &str) -> DisplaySubject {
    DisplaySubject {
        marker: None,
        body: crate::output::condense_script_label(run),
    }
}

/// Condense the body, then append provenance: a long or multi-line script body
/// must not be able to truncate away the source that delivered it.
///
/// With a `budget` the body is cut so the WHOLE subject — `marker: body
/// <- origin` — fits it, floored at `SCRIPT_LABEL_MIN_CHARS`; the fixed
/// `SCRIPT_LABEL_MAX_CHARS` cap still binds on a wide screen.
fn script_body_display(run: &str, origin: &str, budget: Option<usize>, marker: &str) -> String {
    let suffix = provenance_suffix(origin);
    // The marker and its `: `, the provenance, and the `…` a cut appends.
    let framing =
        crate::output::measure_width(marker) + 2 + crate::output::measure_width(&suffix) + 1;
    let cap = budget.map_or(crate::output::SCRIPT_LABEL_MAX_CHARS, |b| {
        crate::output::SCRIPT_LABEL_MAX_CHARS.min(b.saturating_sub(framing))
    });
    format!(
        "{}{}",
        crate::output::condense_script_label_within(run, cap),
        suffix
    )
}

/// Format one plan item for display.
pub fn format_plan_item(action: &Action, arrow: &str) -> String {
    plan_item(action, arrow)
}

// absolute-path-ok: this string is the persisted plan description and the
// `-o json` payload as well as a row's subject; `action_display_subject`
// folds the display copy alone.
fn plan_item(action: &Action, arrow: &str) -> String {
    match action {
        Action::File(fa) => match fa {
            FileAction::Create { target, origin, .. } => {
                format!("create {}{}", target.posix(), provenance_suffix(origin))
            }
            FileAction::Update { target, origin, .. } => {
                format!("update {}{}", target.posix(), provenance_suffix(origin))
            }
            FileAction::Delete { target, origin, .. } => {
                format!("delete {}{}", target.posix(), provenance_suffix(origin))
            }
            FileAction::SetPermissions {
                target,
                mode,
                origin,
                ..
            } => format!(
                "chmod {:#o} {}{}",
                mode,
                target.posix(),
                provenance_suffix(origin)
            ),
            FileAction::Skip {
                target,
                reason,
                origin,
                ..
            } => {
                debug_assert_file_skip_reason_undoubled(reason);
                format!(
                    "{FILE_SKIP_VERB} {}: {}{}",
                    target.posix(),
                    reason,
                    provenance_suffix(origin)
                )
            }
        },
        Action::Package(pa) => match pa {
            PackageAction::Install {
                manager,
                packages,
                origin,
                ..
            } => format!(
                "{manager} install {}{}",
                packages.join(", "),
                provenance_suffix(origin)
            ),
            PackageAction::Uninstall {
                manager,
                packages,
                origin,
                ..
            } => format!(
                "{manager} uninstall {}{}",
                packages.join(", "),
                provenance_suffix(origin)
            ),
            PackageAction::Skip {
                manager,
                reason,
                origin,
                ..
            } => format!("skip {}: {}{}", manager, reason, provenance_suffix(origin)),
        },
        Action::Secret(sa) => match sa {
            SecretAction::Decrypt {
                source,
                target,
                backend,
                origin,
                ..
            } => format!(
                "decrypt {} {arrow} {} (via {}){}",
                source.posix(),
                target.posix(),
                backend,
                provenance_suffix(origin)
            ),
            SecretAction::Resolve {
                provider,
                reference,
                target,
                origin,
                ..
            } => format!(
                "resolve {}://{} {arrow} {}{}",
                provider,
                reference,
                target.posix(),
                provenance_suffix(origin)
            ),
            SecretAction::ResolveEnv {
                provider,
                reference,
                envs,
                origin,
                ..
            } => format!(
                "resolve {}://{} {arrow} env [{}]{}",
                provider,
                reference,
                envs.join(", "),
                provenance_suffix(origin)
            ),
            SecretAction::Skip {
                source,
                reason,
                origin,
                ..
            } => format!("skip {}: {}{}", source, reason, provenance_suffix(origin)),
        },
        Action::System(sa) => match sa {
            SystemAction::SetValue {
                configurator,
                key,
                desired,
                current,
                origin,
                ..
            } => format!(
                "set {}: {} {arrow} {}{}",
                system_resource_key(configurator, key),
                current,
                desired,
                provenance_suffix(origin)
            ),
            SystemAction::Skip {
                configurator,
                reason,
                unknown,
                ..
            } => {
                if *unknown {
                    format!(
                        "unknown system key '{}' — no such configurator (ignored)",
                        configurator
                    )
                } else {
                    format!("skip {}: {}", configurator, reason)
                }
            }
            SystemAction::ConfigureAfterInstall {
                configurator,
                tool,
                origin,
                ..
            } => format!(
                "configure {} once {} is installed{}",
                configurator,
                tool,
                provenance_suffix(origin)
            ),
        },
        Action::Script(sa) => match sa {
            ScriptAction::Run {
                entry,
                phase,
                origin,
                ..
            } => {
                // Raw body: this same `Vec<String>` feeds both
                // `ApplyRun::preview` (human bullets) AND `build_plan_output`'s
                // `PlanActionOutput.description` (the `-o json` plan
                // payload). Condensing here would truncate the JSON
                // payload too — display sites condense for themselves via
                // `condense_action_desc_for_display`.
                format!(
                    "run {} script: {}{}",
                    phase.display_name(),
                    entry.run_str(),
                    provenance_suffix(origin)
                )
            }
        },
        Action::Module(ma) => module_action_item(ma),
        Action::Env(ea) => match ea {
            EnvAction::WriteEnvFile { path, .. } => {
                format!("{ENV_VERB_WRITE} {}", path.posix())
            }
            EnvAction::RefuseEnvFile { path, reason } => {
                format!("cannot {ENV_VERB_WRITE} {} — {reason}", path.posix())
            }
            EnvAction::InjectSourceLine { rc_path, .. } => {
                format!("{ENV_VERB_INJECT} source line into {}", rc_path.posix())
            }
            EnvAction::RefreshLiveSession { vars } => {
                format!(
                    "publish {} to the live session",
                    crate::pluralize(vars.len(), "var")
                )
            }
        },
        Action::Manager(ma) => format_manager_action_item(ma),
    }
}

/// Format a manager action for plan display.
///
/// Imperative like every other plan item, so the preview and the executed line
/// read as the same statement about the same work. A prerequisite names who
/// needed it: the tool is not in the user's package set and the line is the
/// only place that explains why cfgd is installing it.
fn format_manager_action_item(action: &ManagerAction) -> String {
    match action {
        ManagerAction::RefreshIndex { manager } => format!("refresh {manager} index"),
        // A batch names every manager the one command delivers, in the order
        // `provisioned_managers` holds them — the line has to account for what
        // it installs, and `provision npm via apt` would silently also install
        // pipx. A declared route names its package for the same reason: the
        // command a module's `aliases: {apt: rustc}` produces is `apt-get
        // install rustc`, and a line saying only `cargo` sends a reader whose
        // alias cannot provide the tool looking for a cfgd bug instead of at
        // the entry they wrote. Suppressed when the route's package IS the
        // manager's name — there the operand is already in the sentence, and
        // `provision cargo via brew (cargo)` says one word twice.
        // A confirmed floor route joins the same parenthetical: a reader who
        // answered "provision cargo via rustup instead?" for a 1.85 floor is
        // approving a row, and a row that does not say 1.85 is not the thing
        // they were asked about.
        ManagerAction::Provision {
            via,
            declared,
            floor,
            ..
        } => {
            let managers = action.provisioned_managers().join(", ");
            let mut annotations: Vec<String> = Vec::new();
            if let Some(package) = declared
                .as_ref()
                .map(|route| route.package.as_str())
                .filter(|package| *package != managers)
            {
                annotations.push(package.to_string());
            }
            if let Some(floor) = floor {
                annotations.push(format!("minVersion {floor}"));
            }
            match annotations.is_empty() {
                true => format!("provision {managers} via {via}"),
                false => format!(
                    "provision {managers} via {via} ({})",
                    annotations.join(", ")
                ),
            }
        }
        // The PACKAGE is what the command runs, and the tool is what the
        // reader recognises, so a package that spells the tool differently
        // (`apt install python3-pip` for `pip3`) names both. Suppressed where
        // they are one word, which would say it twice.
        ManagerAction::Prerequisite {
            tool,
            package,
            installer,
            required_by,
            ..
        } => {
            let subject = if package == tool {
                format!("{installer} install {tool}")
            } else {
                format!("{installer} install {package} ({tool})")
            };
            format!("{subject} — required by {}", required_by.join(", "))
        }
        ManagerAction::Refuse { manager, reason } => {
            format!("cannot provision {manager} — {reason}")
        }
        // The floor's own vocabulary, as a confirmed route's row states it
        // (`provision cargo via rustup (minVersion 1.85)`), and the modules
        // that asked for it, as a prerequisite names who needed it: the node
        // installs nothing, so what it is FOR is the whole line. Each module
        // carries its own number, because the checked floor is the fold and a
        // bare name beside it claims that module wrote the folded one.
        ManagerAction::HeldFloor {
            manager,
            floor,
            declared,
        } => format!(
            "check {manager} against minVersion {floor} — declared by {}",
            super::declared_by_clause(declared)
        ),
    }
}

/// Format one owner group's plan items for display, one per action in order.
pub fn format_plan_items(group: &OwnerGroup, arrow: &str) -> Vec<String> {
    group
        .actions
        .iter()
        .map(|a| format_plan_item(a, arrow))
        .collect()
}

/// Format a module action for plan display.
///
/// Source-delivered modules (`origin = Some`) get the same ` <- <source>`
/// provenance suffix as source-delivered files/packages; consumer-local modules
/// (`origin = None`) render with no suffix.
#[cfg(test)]
pub(super) fn format_module_action_item(action: &ModuleAction) -> String {
    module_action_item(action)
}

fn module_action_item(action: &ModuleAction) -> String {
    let suffix = provenance_suffix(action.origin.as_deref().unwrap_or(""));
    let body = format_module_action_body(action);
    format!("{body}{suffix}")
}

// absolute-path-ok: reached from `plan_item`, which the persisted plan
// description reads; `action_display_subject` folds the display copy.
fn format_module_action_body(action: &ModuleAction) -> String {
    match &action.kind {
        ModuleActionKind::InstallPackages { resolved } => {
            // Group by manager in first-appearance order: this string is also
            // the persisted plan/description payload, so its manager segments
            // must be deterministic across runs (a HashMap here reshuffled
            // multi-manager modules on every plan).
            let mut by_manager: Vec<(&str, Vec<String>)> = Vec::new();
            for pkg in resolved {
                let display = if let Some(ref ver) = pkg.version {
                    if pkg.canonical_name != pkg.resolved_name {
                        format!(
                            "{} ({}, alias: {})",
                            pkg.resolved_name, ver, pkg.canonical_name
                        )
                    } else {
                        format!("{} ({})", pkg.resolved_name, ver)
                    }
                } else if pkg.canonical_name != pkg.resolved_name {
                    format!("{} (alias: {})", pkg.resolved_name, pkg.canonical_name)
                } else {
                    pkg.resolved_name.clone()
                };
                match by_manager.iter_mut().find(|(mgr, _)| *mgr == pkg.manager) {
                    Some((_, pkgs)) => pkgs.push(display),
                    None => by_manager.push((&pkg.manager, vec![display])),
                }
            }
            let parts: Vec<String> = by_manager
                .iter()
                .map(|(mgr, pkgs)| format!("{mgr} install {}", pkgs.join(", ")))
                .collect();
            parts.join("; ")
        }
        ModuleActionKind::DeployFiles { files, .. } => {
            // The subject names the targets only. How many the deploy writes,
            // and against how many the module declares, is a fact the step
            // PRODUCES and so is the row's detail (`deploy_files_summary`),
            // the slot the sibling env-write row already puts its counts in.
            let targets: Vec<String> = files.iter().map(|f| f.target.display_posix()).collect();
            format!("deploy {}", targets.join(", "))
        }
        ModuleActionKind::RunScript { script, phase } => {
            // Raw body: this same string feeds both `ApplyRun::preview`
            // (human bullets) AND `build_plan_output`'s `PlanActionOutput.description`
            // (the `-o json` plan payload), each through `format_plan_item` ->
            // `format_module_action_item`. Condensing here would truncate the
            // JSON payload too — display sites condense for themselves via
            // `condense_action_desc_for_display`.
            format!("{}: {}", phase.display_name(), script.run_str())
        }
        ModuleActionKind::Skip { reason } => {
            format!("skip: {reason}")
        }
        // The refusal's own sentence, in the shape every other refusal takes
        // (`ManagerAction::Refuse`): what cfgd will not do, then why.
        ModuleActionKind::FilesRefused { reason } => {
            format!("cannot deploy files — {reason}")
        }
    }
}

/// Prefixes whose `format_action_description`/`execute_script` output has a
/// structural-colon count fixed at TWO (`type:subtype:body`) for every variant
/// of that action kind. Only for those is the second segment safely droppable:
/// it names the verb/phase that produced the row (`create`/`update`/`delete`
/// for `file`, `pre`/`post` for `script`), never an identity, and drift/state
/// matching keys on `(type, body)` so two verbs touching the same target share
/// one id.
///
/// Excluded prefixes either vary their structural-colon count or carry an
/// identity in the second segment, so no fixed split is correct for them:
/// - `module` names the MODULE in its second segment (`module:{name}:{verb}`),
///   not a verb — dropping it would collapse every module onto one
///   `UNIQUE(resource_type, resource_id)` row.
/// - `package` names the MANAGER (`package:{manager}:{verb}`) — same collapse:
///   `package:brew:skip` and `package:apt:skip` would share one row. Only
///   `bootstrap` and `skip` reach here; `install`/`uninstall` are handled
///   ahead of this parser, per-package, by `parse_package_description`.
/// - `system` stamps `system:{configurator}.{key}` (one colon) but
///   `system:{configurator}:skip` (two).
/// - `execute_script`'s `"Running script: {body}"` has one.
///
/// A blind `splitn(3, ':')` cannot tell "2 structural colons" apart from
/// "1 structural colon + a colon embedded in the body" — both consume 2 colons
/// and yield 3 pieces. Dispatching on the known prefix (rather than counting
/// colons) keeps the body intact either way: a `run:` script or `-o json` value
/// containing its own `:` no longer gets silently truncated mid-body.
const TWO_COLON_PREFIXES: &[&str] = &["file", "secret", "script", "env"];

/// The action description a module's file deployment is recorded under — one
/// aggregate for the whole module, keyed on the DECLARED file count so a
/// partial deploy lands on the same `managed_resources` row a full deploy
/// wrote. Three sites mint this string and match it against each other (the
/// resource id here, the apply arm's returned description, and the recorded-hash
/// refresh), so a byte of divergence between any two of them records state
/// nothing ever reads back.
pub(super) fn module_files_description(module_name: &str, declared_total: usize) -> String {
    format!("module:{module_name}:files:{declared_total}")
}

/// The description of one module's package install,
/// `module:<module>:packages:<a,b>`: the resolved names in declared order,
/// joined by `,`.
///
/// The plan's action description and the executed run's description are both
/// this string, and [`parse_resource_from_description`] splits it into the
/// `module` tracking row `<module>:packages:<a,b>`, whose name list `cfgd
/// status` reads back by splitting on `,`. The plan and the apply must agree
/// byte for byte, or the apply records a row the plan never matches.
pub(super) fn module_packages_description(
    module: &str,
    packages: &[crate::modules::ResolvedPackage],
) -> String {
    let mut id = format!("module:{module}:packages:");
    for (i, pkg) in packages.iter().enumerate() {
        if i > 0 {
            id.push(',');
        }
        id.push_str(&pkg.resolved_name);
    }
    id
}

/// The module named by a [`module_files_description`], for a reader holding the
/// recorded description alone.
///
/// The inverse is deliberately partial: `parse_resource_from_description` folds
/// this string to `("module", "<name>:files:<n>")`, which is the tracking row's
/// id and says nothing about which grammar minted it. A caller that must act on
/// the DEPLOYMENT specifically — the apply's drift resolve — asks here, and gets
/// `None` for every other `module:` description (`:packages:`, `:script`,
/// `:skip`).
pub(super) fn module_files_description_module(desc: &str) -> Option<&str> {
    let rest = desc.strip_prefix("module:")?;
    let (module, tail) = rest.rsplit_once(":files:")?;
    tail.parse::<usize>().ok()?;
    (!module.is_empty()).then_some(module)
}

/// The ONE composition of a module file's verify/drift identity.
///
/// `target` is posix-folded and, for a real deployed file, absolute — joining
/// it under the module name with a bare `/` doubles up into `nvim//home/tj/…`,
/// so the redundant leading separator is trimmed and the id reads as one path
/// rather than two glued halves. `cfgd status <module>` composes the same
/// string from a file the state store recorded to ask whether the scan found
/// that file drifted; the producer and that lookup must never disagree about
/// the spelling, or a drifted file reads clean under Deployed Files.
pub fn module_file_resource_id(module: &str, target: &str) -> String {
    // The keep-set split between the two producers' grammars rests on every
    // live-minted module id carrying its `/` with a real half on each side —
    // a bare id here would read as the daemon's whole-module spelling and be
    // healed by a check that never looked at it.
    debug_assert!(
        !module.is_empty() && !target.trim_start_matches('/').is_empty(),
        "a module-file id needs both halves: {module:?} / {target:?}"
    );
    format!("{}/{}", module, target.trim_start_matches('/'))
}

/// The id the live module-file check mints for one DECLARED module file,
/// answered from the spec alone — kept beside the producer because a
/// presenting caller probes a drifted-id set with it before the check's own
/// record exists, and two derivations of the target half would let the probe
/// and the finding spell one file two ways. The target is the resolved one,
/// already `~`-expanded.
pub fn module_file_spec_resource_id(module: &str, file: &crate::modules::ResolvedFile) -> String {
    module_file_resource_id(module, &file.target.display_posix())
}

/// The inverse of [`module_file_resource_id`]: the module a finding belongs to
/// and the deployed path it names.
///
/// A drift row names its owner and its item separately, and the id is the only
/// place a live file finding carries either. The leading separator the id
/// trimmed is restored unless what remains is already rooted, so a Windows
/// `C:/Users/…` target keeps its drive instead of gaining a separator that
/// names nothing. Judged on the string rather than through `Path::is_absolute`
/// so one host's answer is every host's — an id is written and read on the
/// same machine, but the round-trip is proven on whichever one runs the tests.
pub fn split_module_file_resource_id(id: &str) -> Option<(&str, String)> {
    let (module, rest) = id.split_once('/')?;
    if module.is_empty() || rest.is_empty() {
        return None;
    }
    let drive_rooted = matches!(rest.as_bytes(), [d, b':', ..] if d.is_ascii_alphabetic());
    let target = if drive_rooted {
        rest.to_string()
    } else {
        format!("/{rest}")
    };
    Some((module, target))
}

/// The module a `"module"` row belongs to: everything before its first `/` or
/// `:`.
///
/// One type carries two grammars: the per-file `<module>/<target>` drift rows,
/// and the `<module>:script` / `<module>:skip` / `<module>:files:<n>` /
/// `<module>:packages:<a,b>` tracking ids an apply records. The bare `<module>`
/// a tick recorded before either producer agreed on a spelling is a third
/// shape, carrying no tail at all. A module name carries neither separator —
/// [`crate::modules::validate_module_name`] is the one refusal, and every name that becomes a key
/// of the module map answers to it, whichever of the four sources it arrived from — so the first
/// separator is always where the owner ends.
///
/// Kept beside the composers that mint those ids: the daemon reads it to
/// attribute a row, the CLI to classify one, and a second reading in either
/// crate is how one grammar came to be judged two ways.
#[must_use]
pub fn module_row_owner(resource_id: &str) -> &str {
    match resource_id.find(['/', ':']) {
        Some(at) => &resource_id[..at],
        None => resource_id,
    }
}

/// The facet of a `"module"` row that names no file: the `script` / `skip` /
/// `files-refused` tail an apply's tracking id carries, or `None` for the bare
/// whole-module id and for every per-file row.
///
/// The one reader of that tail, kept beside [`module_row_owner`] because it is
/// the same split read from the other side; a report rendering the row spells
/// the facet after the owner exactly as the action that recorded it did.
///
/// No DRIFT row carries a facet: a module's only drift rows are the per-file
/// ones ([`crate::reconciler::action_drift_rows`]), so a facet on a drift row
/// is a legacy id an older cfgd recorded.
#[must_use]
pub fn module_row_facet(resource_id: &str) -> Option<&str> {
    match resource_id.find(['/', ':']) {
        Some(at) if resource_id.as_bytes()[at] == b':' => Some(&resource_id[at + 1..]),
        _ => None,
    }
}

/// The `managed_resources.kind` token a tracking row is recorded under: the
/// resource type the drift rows name the same resource by (`package`, `file`,
/// `script`, `env`, `env-rc`, `env-session`), where the row's own
/// `resource_type` names only the engine that wrote it (`module`, `env`).
///
/// Migration 29 backfills the column with the same rules in SQL, and a pin
/// holds the two equal over real rows, so a row recorded before the column
/// existed reads the kind a fresh apply would write.
#[must_use]
pub fn recorded_resource_kind<'a>(resource_type: &'a str, resource_id: &str) -> &'a str {
    match resource_type {
        "module" => match module_row_facet(resource_id)
            .map(|facet| facet.split_once(':').map_or(facet, |(surface, _)| surface))
        {
            Some("packages") => "package",
            Some("files") => "file",
            Some("script") => "script",
            _ => resource_type,
        },
        ENV_RESOURCE_TYPE if resource_id == crate::state::ENV_SESSION_RESOURCE_ID => {
            ENV_SESSION_RESOURCE_TYPE
        }
        ENV_RESOURCE_TYPE if super::recorded_env_method(resource_id) == ENV_VERB_INJECT => {
            ENV_RC_RESOURCE_TYPE
        }
        _ => resource_type,
    }
}

/// Whether a `"module"` row NAMES A FILE — the `<module>/<target>` grammar
/// [`module_file_resource_id`] mints. A script, a skip and the bare legacy
/// whole-module id answer false.
///
/// The question a live check asks before resolving a row: only a per-file id
/// is something a file pass can re-find, and a scan that resolves anything
/// else has cleared a finding it never looked at. Judged on the FIRST
/// separator rather than on the presence of a `/`, because every other
/// grammar's tail may carry one of its own.
#[must_use]
pub fn module_row_names_a_file(resource_id: &str) -> bool {
    matches!(resource_id.find(['/', ':']), Some(at) if resource_id.as_bytes()[at] == b'/')
}

/// The full scope a module-scoped run may vouch for: its own resolved
/// package ids (minus what an earlier module in the resolved list already
/// claims — the same module-order dedup [`module_scope`] performs) plus the
/// env-var and alias names it declares. Built once per scoped run
/// (`module_scope`) and asked per row through [`row_attributable_to_module`],
/// so a daemon tick's per-module scope and a CLI isolate's cannot compute two
/// different answers for the same module.
#[derive(Default)]
pub struct ModuleScope {
    pub packages: std::collections::HashSet<String>,
    pub env_vars: std::collections::HashSet<String>,
    pub aliases: std::collections::HashSet<String>,
}

/// Builds `name`'s [`ModuleScope`] out of `modules` — the run's own resolved
/// module list (a daemon tick's whole machine-wide resolution, or a CLI
/// isolate's named module plus its dependency chain).
///
/// Packages: `name`'s own resolved packages, less every package an EARLIER
/// module in `modules` already claims — a package declared by two modules is
/// dedup'd onto the first (`dedup_module_packages`'s own order), so a later
/// module's tick or scan may not heal a row it never planned. Minted through
/// the same [`super::package_entry_drift_id`] every drift-row producer uses,
/// so a scope entry and a recorded row agree byte-for-byte. Env vars and
/// aliases: the bare declared names — [`crate::modules::ResolvedModule`]'s
/// `env`/`aliases` are already platform-gated by resolution, so no second
/// gate is asked here.
#[must_use]
pub fn module_scope(
    modules: &[crate::modules::ResolvedModule],
    name: &str,
    managers: &std::collections::HashMap<&str, &dyn crate::providers::PackageManager>,
) -> ModuleScope {
    let Some(module) = modules.iter().find(|m| m.name == name) else {
        return ModuleScope::default();
    };
    let claimed_earlier: std::collections::HashSet<(&str, &str)> = modules
        .iter()
        .take_while(|m| m.name != name)
        .flat_map(|m| {
            m.packages
                .iter()
                .map(|p| (p.manager.as_str(), p.resolved_name.as_str()))
        })
        .collect();
    let packages = module
        .packages
        .iter()
        .filter(|p| !claimed_earlier.contains(&(p.manager.as_str(), p.resolved_name.as_str())))
        .map(|p| {
            super::package_entry_drift_id(
                &p.manager,
                &p.resolved_name,
                managers.get(p.manager.as_str()).copied(),
            )
        })
        // A held manager's floor row is one this module's own scan answers
        // (`held_manager_version_drift`), so the scope claims it too or a
        // scoped run that found the machine converged leaves the row standing.
        .chain(module.held_managers.iter().map(|h| {
            // held-id-reader-ok: a scope claims the id alone; the floor behind it stays unread
            super::package_entry_drift_id(
                &h.package,
                &h.package,
                managers.get(h.package.as_str()).copied(),
            )
        }))
        .collect();
    ModuleScope {
        packages,
        env_vars: module.env.iter().map(|e| e.name.clone()).collect(),
        aliases: module.aliases.iter().map(|a| a.name.clone()).collect(),
    }
}

/// Whether a recorded drift row is one a module-scoped run can vouch for —
/// the daemon's per-module tick and a CLI scoped scan (`diff`/`verify`/
/// `status --scan`, each `--module`) ask this same question over `scope`, so
/// a row neither call agrees on cannot flip between "standing" and "healed"
/// depending only on which caller last looked.
///
/// A `module` row belongs to the run whose name is its [`module_row_owner`].
/// A `package`/`env-var`/`alias` row belongs to the run iff its id is a
/// member of `scope`'s matching set — `scope` is the caller's own resolved
/// [`module_scope`], since which packages and shell surfaces a module's chain
/// carries is a resolution the caller already did and this function has no
/// context to redo. Every other type is a machine-wide surface no
/// module-scoped run evaluates, so it answers `false`.
#[must_use]
pub fn row_attributable_to_module(
    resource_type: &str,
    resource_id: &str,
    module: &str,
    scope: &ModuleScope,
) -> bool {
    match resource_type {
        "module" => module_row_owner(resource_id) == module,
        "package" => scope.packages.contains(resource_id),
        super::ENV_VAR_RESOURCE_TYPE => scope.env_vars.contains(resource_id),
        super::ALIAS_RESOURCE_TYPE => scope.aliases.contains(resource_id),
        _ => false,
    }
}

#[cfg(test)]
mod row_attributable_to_module_tests {
    use super::*;

    fn scope(packages: &[&str], env_vars: &[&str], aliases: &[&str]) -> ModuleScope {
        ModuleScope {
            packages: packages.iter().map(|s| s.to_string()).collect(),
            env_vars: env_vars.iter().map(|s| s.to_string()).collect(),
            aliases: aliases.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// The facet is the tail of a `:`-separated id alone: a per-file row and
    /// the bare whole-module id have none, and a file whose path carries a
    /// `:` is still a file.
    #[test]
    fn the_facet_is_read_only_off_a_colon_separated_module_id() {
        assert_eq!(module_row_facet("nvim:script"), Some("script"));
        assert_eq!(module_row_facet("nvim:skip"), Some("skip"));
        assert_eq!(module_row_facet("nvim"), None);
        assert_eq!(module_row_facet("nvim/home/u/.config/a:b"), None);
    }

    /// A `:script`/`:skip` module id attributes to its owner exactly like the
    /// bare and per-file grammars — `module_row_owner` is the ONE reading, so
    /// this predicate cannot special-case the action-row spelling.
    #[test]
    fn script_and_skip_module_rows_attribute_to_their_owner() {
        let empty = ModuleScope::default();
        assert!(row_attributable_to_module(
            "module",
            "nvim:script",
            "nvim",
            &empty
        ));
        assert!(row_attributable_to_module(
            "module",
            "nvim:skip",
            "nvim",
            &empty
        ));
        assert!(!row_attributable_to_module(
            "module",
            "nvim:script",
            "other",
            &empty
        ));
    }

    #[test]
    fn a_resource_type_no_module_can_own_answers_false() {
        let s = scope(&["brew:jq"], &["EDITOR"], &["ll"]);
        assert!(!row_attributable_to_module(
            "system",
            "shell.default",
            "m",
            &s
        ));
        assert!(!row_attributable_to_module(
            "env-session",
            "refresh",
            "m",
            &s
        ));
    }

    #[test]
    fn an_empty_scope_owns_no_package_env_or_alias_row() {
        let empty = ModuleScope::default();
        assert!(!row_attributable_to_module(
            "package", "brew:jq", "m", &empty
        ));
        assert!(!row_attributable_to_module(
            "env-var", "EDITOR", "m", &empty
        ));
        assert!(!row_attributable_to_module("alias", "ll", "m", &empty));
    }

    #[test]
    fn package_ownership_is_scope_membership() {
        let s = scope(&["brew:jq"], &[], &[]);
        assert!(row_attributable_to_module("package", "brew:jq", "m", &s));
        assert!(!row_attributable_to_module("package", "brew:rg", "m", &s));
    }

    #[test]
    fn env_var_and_alias_ownership_is_scope_membership() {
        let s = scope(&[], &["EDITOR"], &["ll"]);
        assert!(row_attributable_to_module("env-var", "EDITOR", "m", &s));
        assert!(!row_attributable_to_module("env-var", "SHELL", "m", &s));
        assert!(row_attributable_to_module("alias", "ll", "m", &s));
        assert!(!row_attributable_to_module("alias", "la", "m", &s));
    }
}

pub(super) fn parse_resource_from_description(desc: &str) -> (String, String) {
    let Some((prefix, rest)) = desc.split_once(':') else {
        return ("unknown".to_string(), desc.to_string());
    };
    if TWO_COLON_PREFIXES.contains(&prefix) {
        let id = rest.split_once(':').map_or(rest, |(verb, id)| {
            // `file:chmod:<mode>:<target>` is the one description carrying a
            // segment between its verb and its subject, and the subject is
            // what a drift row and a tracking row are keyed on: dropping the
            // verb alone left the mode glued to the path, so a permissions fix
            // recorded `0o600:/p` and resolved a drift row nothing had.
            if verb == "chmod" {
                id.split_once(':').map_or(id, |(_, target)| target)
            } else {
                id
            }
        });
        (prefix.to_string(), id.to_string())
    } else {
        (prefix.to_string(), rest.to_string())
    }
}

/// Parse a package action description (`"package:<mgr>:<verb>:<csv-packages>"`)
/// into `(manager, verb, packages)`. Returns `None` for any description that is
/// not a package action or lacks a package list (e.g. `package:<mgr>:bootstrap`,
/// `package:<mgr>:skip`), so per-package tracking only fires for install/uninstall.
pub(super) fn parse_package_description(desc: &str) -> Option<(String, String, Vec<String>)> {
    let parts: Vec<&str> = desc.splitn(4, ':').collect();
    if parts.len() != 4 || parts[0] != "package" {
        return None;
    }
    let manager = parts[1].to_string();
    let verb = parts[2].to_string();
    let packages: Vec<String> = parts[3].split(',').map(str::to_string).collect();
    Some((manager, verb, packages))
}

#[cfg(test)]
mod tests {
    use super::super::types::PREREQUISITE_NOT_IN_RUN;
    use super::super::types::{
        Action, DeclaredFloor, DeclaredProvision, EnvAction, ManagerAction, ModuleAction,
        ModuleActionKind, SystemAction,
    };
    use crate::providers::PackageAction;

    use super::{
        action_display_subject, action_display_subject_within, format_manager_action_item,
        format_plan_item, parse_package_description, pre_skip_doubling_error,
    };

    /// `icon_arrow` is themeable, so `format_plan_item`'s `set` arm renders the
    /// theme's own glyph: nothing proves `printer.arrow()` under a non-default
    /// preset actually reaches a plan item's description without this.
    /// Siblings: the header's chain is pinned by
    /// `a_preset_overriding_the_arrow_renders_the_inherits_chain_in_its_own_glyph`,
    /// the settled system row by
    /// `a_preset_overriding_the_arrow_reaches_the_settled_system_rows_parenthetical`.
    #[test]
    fn a_preset_overriding_the_arrow_reaches_format_plan_items_set_arm() {
        let theme = crate::output::Theme::preset("minimal").expect("minimal is a preset");
        let (printer, _buf) =
            crate::output::Printer::for_test_with_theme(theme, crate::output::Verbosity::Quiet);
        let action = Action::System(SystemAction::SetValue {
            configurator: "sysctl".to_string(),
            key: "net.ipv4.ip_forward".to_string(),
            desired: "1".to_string(),
            current: "0".to_string(),
            origin: "test".to_string(),
            module: None,
        });
        let desc = format_plan_item(&action, printer.arrow());
        assert!(desc.contains(" > "), "{desc}");
        assert!(!desc.contains('→'), "{desc}");
    }

    /// No withheld row states one noun twice.
    ///
    /// A pre-skipped action renders as `<subject> — <reason>`, two slots the
    /// withholding role deliberately paints in opposite emphasis, and
    /// `publish 3 vars to the session manager — no session manager` spent both
    /// of them on the same noun. The same defect
    /// `system_key_doubling_error` and `note_tag_doubling_error` already
    /// forbid on the other two name-prefixed compositions.
    ///
    /// The table is every action `Action::pre_skip_reason` answers `Some` for.
    /// Its completeness is asserted against that function's own source, so a
    /// second gate of that shape is classified here before it can ship a
    /// doubled row.
    #[test]
    fn no_pre_skip_reason_repeats_a_noun_its_subject_already_names() {
        let withheld: Vec<(Action, &str)> = vec![
            (
                Action::Env(EnvAction::RefreshLiveSession {
                    vars: vec![("EDITOR".into(), "nvim".into())],
                }),
                crate::NO_SESSION_MANAGER,
            ),
            (
                Action::System(SystemAction::ConfigureAfterInstall {
                    configurator: "gsettings".into(),
                    tool: "gsettings".into(),
                    origin: String::new(),
                    module: None,
                    prerequisite_withheld: true,
                }),
                PREREQUISITE_NOT_IN_RUN,
            ),
        ];

        for (action, reason) in &withheld {
            let subject =
                action_display_subject(action, crate::output::theme::ICON_ARROW).to_string();
            assert!(
                pre_skip_doubling_error(&subject, reason).is_none(),
                "{}",
                pre_skip_doubling_error(&subject, reason).unwrap_or_default()
            );
        }

        let types = crate::test_helpers::walked_file_body(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/reconciler/types.rs"),
        );
        let body = types
            .split_once("pub fn pre_skip_reason(")
            .expect("pre_skip_reason is declared")
            .1
            .split_once("\n    }\n")
            .expect("pre_skip_reason has a body")
            .0;
        assert_eq!(
            body.matches("Some(").count(),
            withheld.len(),
            "a pre-skip arm was added without a row in this walk: {body}"
        );
    }

    /// Whether the `reason` binding at `lines[idx][from..]` belongs to a match
    /// PATTERN rather than to a construction.
    ///
    /// A pattern binds the field with the same shorthand spelling a construction
    /// uses, and the arm's `=>` sits straight after the brace that closes the
    /// pattern, so that is what the two are told apart by. A pattern READS the
    /// field; it mints no reason for the walk to judge.
    fn binds_in_a_pattern(lines: &[&str], idx: usize, from: usize) -> bool {
        let mut depth = 1i32;
        for (n, line) in lines[idx..].iter().enumerate() {
            let text = if n == 0 { &line[from..] } else { line };
            for (pos, ch) in text.char_indices() {
                match ch {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            return text[pos + 1..].trim_start().starts_with("=>");
                        }
                    }
                    _ => {}
                }
            }
        }
        false
    }

    /// The part of `line` the compiler reads as code: everything before the `//`
    /// that opens a comment, which is the first `//` lying outside a string
    /// literal.
    ///
    /// `carried` is the `(in a literal, escaped)` state the line above left open,
    /// so a `//` inside a multi-line literal is content rather than a comment.
    /// The character walk below cannot tell a brace or a quote in a comment from
    /// one in code, and a WHOLLY commented line is not the only shape that
    /// carries one: a trailing `// FileAction::Skip {` opened a region nothing in
    /// it mints, and a trailing `// "` flipped the literal guard for every line
    /// after it.
    fn code_before_a_comment(line: &str, carried: (bool, bool)) -> &str {
        let (mut in_str, mut escaped) = carried;
        let bytes = line.as_bytes();
        for (at, ch) in line.char_indices() {
            if in_str {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_str = false;
                }
            } else if ch == '"' {
                in_str = true;
            } else if ch == '/' && bytes.get(at + 1) == Some(&b'/') {
                return &line[..at];
            }
        }
        line
    }

    /// The cut the walk masks its lines through reads a `//` as a comment only
    /// where the compiler does.
    ///
    /// The character scan below cannot tell a brace or a quote in a comment from
    /// one in code, so what the cut keeps is what decides whether a construction
    /// is masked at the right depth: a trailing comment goes, a `//` inside a
    /// string literal stays, an escaped quote does not end that literal early, and
    /// a literal still open from the line above carries its answer onto this one.
    #[test]
    fn the_comment_cut_reads_a_slash_pair_the_way_the_compiler_does() {
        assert_eq!(
            code_before_a_comment("    reason: \"x\", // FileAction::Skip {", (false, false)),
            "    reason: \"x\", ",
            "a trailing comment is not code"
        );
        assert_eq!(
            code_before_a_comment("    let at = \"https://example/\";", (false, false)),
            "    let at = \"https://example/\";",
            "a `//` inside a literal is content"
        );
        assert_eq!(
            code_before_a_comment("    \"a\\\" // b\"; // cut", (false, false)),
            "    \"a\\\" // b\"; ",
            "an escaped quote does not close the literal the `//` sits in"
        );
        assert_eq!(
            code_before_a_comment("    open // still literal\", then code", (true, false)),
            "    open // still literal\", then code",
            "a literal the line above left open carries onto this one"
        );
    }

    /// No `FileAction::Skip` reason spends the verb its own row already spelled.
    ///
    /// The one-slot member of the same family: this action composes as `skip
    /// <target>: <reason>`, ONE string, so `pre_skip_doubling_error`'s two-slot
    /// question cannot be asked of it (see
    /// [`super::file_skip_reason_doubling_error`], which states why) and the
    /// golden that first rendered `∅ skip <target>: skipped: target exists as
    /// unmanaged file` had no walk to trip.
    ///
    /// The population is DERIVED rather than listed: every production mint of
    /// the `reason` field in either crate's sources, read through
    /// `production_slice_of` so a reason written inside a test fixture is
    /// outside it, with the crate roots read off `crates/` so a crate added to
    /// the workspace joins the walk with it. A reason spelled as a `const` is
    /// resolved through the same sources, because both of today's mints state
    /// the string somewhere other than the construction.
    ///
    /// Anything else a mint's `reason` field holds — a `format!`, a call, a
    /// `match`, a local binding, or the `reason` field-init shorthand clippy's
    /// `redundant_field_names` asks for — is REFUSED rather than dropped, and
    /// refused by the RULE rather than by the expression's shape: a bare
    /// identifier is exempted nowhere, so a structural rebuild of a reason
    /// judged at the mint that stated it says so with
    /// `// file-skip-reason-unreadable-ok: <why>` on the field's line or the one
    /// above. That marker is NARROW: it waives the refusal, never the rule, so a
    /// hatched field whose reason the resolver can read after all is minted and
    /// doubling-judged like any other. The doubling exemption is the separate
    /// `// file-skip-reason-ok: <why>` that
    /// [`super::file_skip_reason_doubling_error`] states the use of, and the two
    /// are separate markers so a hatch placed against unreadability cannot also
    /// silence the rule over bytes the walk can read.
    /// A count floor cannot stand in for the refusal: a third mint the resolver
    /// could not read would lower no count, so the walk would pass having judged
    /// it never, and the composer's debug assertion only reaches what a debug
    /// build executes.
    #[test]
    fn no_file_skip_reason_repeats_the_verb_its_row_already_spelled() {
        let crates_dir = crate::test_helpers::workspace_root().join("crates");
        let mut roots: Vec<std::path::PathBuf> = std::fs::read_dir(&crates_dir)
            .unwrap_or_else(|e| panic!("{}: {e}", crates_dir.display()))
            .map(|entry| {
                entry
                    .unwrap_or_else(|e| panic!("the walk must read every crate: {e}"))
                    .path()
                    .join("src")
            })
            .filter(|src| src.is_dir())
            .collect();
        roots.sort();

        let workspace = crate::test_helpers::workspace_root();
        let mut sources: Vec<(String, String)> = Vec::new();
        for path in roots
            .iter()
            .flat_map(|root| crate::test_helpers::rust_sources_under(root))
        {
            let relative = crate::to_posix_string(path.strip_prefix(&workspace).unwrap_or(&path));
            // Test scaffolding carries no `#[cfg(test)]` for the slice to cut at, so it is
            // named out. A file built only for tests
            // (`is_test_only_file`) is named out as well: no shipped binary compiles it, and
            // cfgd-core's `test_helpers.rs` holds an inline test module the slice would cut at,
            // leaving a fraction of the file behind.
            if crate::test_helpers::is_test_source(&path)
                || crate::test_helpers::is_test_only_file(&path)
            {
                continue;
            }
            sources.push((
                relative.clone(),
                crate::test_helpers::production_slice_of(&path),
            ));
        }
        assert!(
            sources.len() > 100,
            "the walk read only {} production sources, so it has gone blind",
            sources.len()
        );

        // Every ONE-LINE `const NAME: &str = "…";` the production sources
        // declare, so a reason stated away from its construction is still judged
        // by its bytes. A declaration the one-line match cannot read — one that
        // wraps, or one built with `concat!` — enters neither map, so it is
        // invisible to the ambiguity check below and its mint lands in the
        // unresolvable arm, which is the honest answer: the walk did not see it.
        // Keyed by NAME alone, which nothing stops two modules from both
        // declaring, so a name whose one-line declarations disagree is recorded
        // here and refused at the mint that asks for it rather than anywhere it
        // appears: the resolution reads whichever source sorted last, and two
        // same-named consts that no skip reason names are not this walk's
        // business.
        let mut literals: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        let mut ambiguous: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for (_, body) in &sources {
            for line in body.lines() {
                let Some((head, tail)) = line.split_once(": &str = \"") else {
                    continue;
                };
                let Some(name) = head.rsplit(' ').next() else {
                    continue;
                };
                if let Some((value, _)) = tail.split_once('"')
                    && let Some(prior) = literals.insert(name.to_string(), value.to_string())
                    && prior != value
                {
                    ambiguous.insert(name.to_string());
                }
            }
        }

        let opener = "FileAction::Skip {";
        let mut mints: Vec<(String, String)> = Vec::new();
        let mut unjudged: Vec<(String, String)> = Vec::new();
        for (relative, body) in &sources {
            let lines: Vec<&str> = body.lines().collect();
            let mut depth: Option<i32> = None;
            let mut carried_literal: Option<(bool, bool)> = None;
            for (idx, line) in lines.iter().enumerate() {
                let line = code_before_a_comment(line, carried_literal.unwrap_or((false, false)));
                let from = match depth {
                    Some(_) => 0,
                    None => match line.find(opener) {
                        Some(at) => {
                            depth = Some(1);
                            carried_literal = None;
                            at + opener.len()
                        }
                        None => continue,
                    },
                };
                // Only the text lying DIRECTLY inside the braces the
                // construction or pattern opened names its fields: the arm body
                // under a pattern reads `reason` as an ordinary expression
                // (`format!("{FILE_SKIP_VERB} …", reason)`), and a nested
                // struct's braces hold another type's fields. Everything else on
                // the line is masked to spaces, so a surviving token's byte
                // offset is still the line's own and the brace depth carries
                // across lines.
                //
                // The `"`-literal guard travels with that depth, so a brace in
                // the body of a multi-line literal opens nothing either. A
                // comment's own delimiters are already gone, cut by
                // `code_before_a_comment` above. The two shapes the guard still
                // cannot tell from a literal's delimiters are a raw string's
                // inner `"` and a char literal (`'{'`), and the cost of one is a
                // region masked at the wrong depth, which passes SILENTLY rather
                // than refusing; neither shape appears in today's population, and
                // a reason a mis-masked region leaves unreadable says so with the
                // unreadability hatch.
                let mut open = depth.unwrap_or(1);
                let (mut in_str, mut escaped) = carried_literal.unwrap_or((false, false));
                let mut region = " ".repeat(from);
                let mut cursor = from;
                while cursor < line.len() {
                    let mut closed: Option<usize> = None;
                    for (off, ch) in line[cursor..].char_indices() {
                        let mut keep = open == 1;
                        if in_str {
                            if escaped {
                                escaped = false;
                            } else if ch == '\\' {
                                escaped = true;
                            } else if ch == '"' {
                                in_str = false;
                            }
                        } else {
                            match ch {
                                '"' => in_str = true,
                                '{' => {
                                    open += 1;
                                    keep = false;
                                }
                                '}' => {
                                    open -= 1;
                                    keep = false;
                                }
                                _ => {}
                            }
                        }
                        if keep {
                            region.push(ch);
                        } else {
                            for _ in 0..ch.len_utf8() {
                                region.push(' ');
                            }
                        }
                        if open == 0 {
                            closed = Some(cursor + off + ch.len_utf8());
                            break;
                        }
                    }
                    // A construction can open on the very line a pattern's brace
                    // closed (`} => FileAction::Skip {`), and its fields are what
                    // the region exists to reach: a scan that stopped at the
                    // close would leave every one of them judged by nothing and
                    // the hatch that covers one silencing nothing.
                    let Some(after) = closed else { break };
                    let Some(reopen) = line[after..].find(opener) else {
                        break;
                    };
                    cursor = after + reopen + opener.len();
                    for _ in after..cursor {
                        region.push(' ');
                    }
                    open = 1;
                    in_str = false;
                    escaped = false;
                }
                depth = (open > 0).then_some(open);
                carried_literal = depth.map(|_| (in_str, escaped));
                let line = region.as_str();
                // Read off the RAW lines, which still carry the comments the
                // code portion cut, and split by what each marker waives.
                let hatched = |tell: &str| {
                    lines[idx.saturating_sub(1)..=idx]
                        .iter()
                        .any(|l| l.contains(tell))
                };
                let doubling_hatched = hatched("file-skip-reason-ok:");
                let unreadable_hatched = hatched("file-skip-reason-unreadable-ok:");
                // The `reason` field-init SHORTHAND, which the `reason: ` scan
                // cannot see at all and which clippy's `redundant_field_names`
                // is what pushes an author toward. A match PATTERN binds the
                // field by the same spelling, and the arm's `=>` after the
                // pattern's own closing brace is what tells the two apart: a
                // pattern READS the field and mints nothing.
                if let Some((at, _)) = line.match_indices("reason").find(|(at, _)| {
                    let before = line[..*at].chars().next_back();
                    let after = line[at + "reason".len()..].trim_start();
                    before.is_none_or(|c| !c.is_alphanumeric() && c != '_' && c != '.')
                        && (after.is_empty() || after.starts_with(','))
                }) && !unreadable_hatched
                    && !binds_in_a_pattern(&lines, idx, at + "reason".len())
                {
                    unjudged.push((
                        format!("{relative}:{}", idx + 1),
                        "the `reason` field-init shorthand".to_string(),
                    ));
                }
                if let Some((_, expr)) = line.split_once("reason: ") {
                    let expr = expr.trim_end_matches(',').trim();
                    let name = expr
                        .trim_end_matches("()")
                        .trim_end_matches(".to_string")
                        .trim_end_matches(".into")
                        .rsplit("::")
                        .next()
                        .unwrap_or(expr);
                    let reason = match expr.strip_prefix('"') {
                        Some(rest) => rest.split('"').next().map(str::to_string),
                        None => literals.get(name).cloned(),
                    };
                    let site = format!("{relative}:{}", idx + 1);
                    if !expr.starts_with('"') && ambiguous.contains(name) {
                        if !unreadable_hatched {
                            unjudged.push((
                                site,
                                format!("`{name}` is declared with two different values"),
                            ));
                        }
                    } else if let Some(reason) = reason {
                        if !doubling_hatched {
                            mints.push((site, reason));
                        }
                    } else if !unreadable_hatched {
                        unjudged.push((site, expr.to_string()));
                    }
                }
            }
        }
        assert!(
            unjudged.is_empty(),
            "a skip reason the walk cannot read is judged by no walk: {unjudged:?}; state it \
             as a string literal or as a `const` whose name no other production const \
             takes, or hatch it with `// file-skip-reason-unreadable-ok: <why>`"
        );
        assert!(
            mints.len() >= 2,
            "the sources mint two skip reasons and the walk found {}: {mints:?}",
            mints.len()
        );

        for (site, reason) in &mints {
            let action = Action::File(crate::providers::FileAction::Skip {
                target: std::path::PathBuf::from("/home/u/.gitconfig"),
                reason: reason.clone(),
                origin: crate::config::LOCAL_LAYER.to_string(),
            });
            let subject =
                action_display_subject(&action, crate::output::theme::ICON_ARROW).to_string();
            // The premise the predicate rests on, read off the real composer
            // rather than assumed: the row has said the verb, and only the
            // verb, before the reason is reached.
            assert!(
                subject.starts_with(&format!("{} ", super::FILE_SKIP_VERB)),
                "{site}: the row opens on its verb: {subject}"
            );
            assert!(
                super::file_skip_reason_doubling_error(reason).is_none(),
                "{site}: {}",
                super::file_skip_reason_doubling_error(reason).unwrap_or_default()
            );
        }
    }

    /// A subject names EVERY operand it acts on, at every width.
    ///
    /// The one string is the plan preview bullet, the alignment column, the
    /// executed row AND `PlanActionOutput.description`, so a subject that
    /// generalized its list generalized it in all four: cfgd never tells a
    /// person that `a, b, +4 more` is about to be installed, and a list too
    /// long for the line wraps under the row's own hang indent instead. Every
    /// `ModuleActionKind` is walked, bound with no `..` so a new kind is
    /// classified before this file compiles, plus a profile's own install and
    /// uninstall and a module naming two managers — and every width a report
    /// can be rendered at, since the budget must reach no operand list.
    ///
    /// `DeployFiles` is deliberately absent from this walk: its subject
    /// states a COUNT (`deploy 12 files`), never the operands themselves —
    /// each target is its own child row instead
    /// (`a_deploy_row_enumerates_every_file_with_its_method_at_the_reports_column`
    /// in `reconciler::run::tests` is that population's own walk).
    #[test]
    fn every_operand_list_a_subject_renders_names_every_operand() {
        let pkg = |name: &str, manager: &str| crate::modules::ResolvedPackage {
            canonical_name: name.to_string(),
            resolved_name: name.to_string(),
            manager: manager.to_string(),
            manager_declared: false,
            version: None,
            script: None,
            creates: None,
            only_if: None,
            unless: None,
            min_version: None,
        };
        let names: Vec<String> = (0..12).map(|i| format!("operand-{i:02}")).collect();
        let kinds = [
            ModuleActionKind::InstallPackages {
                resolved: names
                    .iter()
                    .map(|n| pkg(n, "brew"))
                    .chain(names.iter().map(|n| pkg(n, "apt")))
                    .collect(),
            },
            ModuleActionKind::RunScript {
                script: crate::config::ScriptEntry::Simple(names.join(" && ")),
                phase: crate::reconciler::ScriptPhase::PostApply,
            },
            ModuleActionKind::Skip {
                reason: names.join(", "),
            },
        ];
        let mut actions: Vec<Action> = kinds
            .into_iter()
            .map(|kind| Action::Module(ModuleAction::local("m", kind)))
            .collect();
        actions.push(Action::Package(PackageAction::Install {
            manager: "brew".to_string(),
            packages: names.clone(),
            origin: "local".to_string(),
        }));
        actions.push(Action::Package(PackageAction::Uninstall {
            manager: "brew".to_string(),
            packages: names.clone(),
            origin: "local".to_string(),
        }));

        // A script body is the one subject part a budget still bounds, so it
        // is walked for the kinds above and excluded from the operand claim.
        let bounded = |action: &Action| {
            matches!(
                action,
                Action::Module(ModuleAction {
                    kind: ModuleActionKind::RunScript { .. },
                    ..
                })
            )
        };
        for action in &actions {
            if bounded(action) {
                continue;
            }
            for budget in (80..=200).map(Some).chain(std::iter::once(None)) {
                let subject =
                    action_display_subject_within(action, budget, crate::output::theme::ICON_ARROW)
                        .to_string();
                for name in &names {
                    assert!(
                        subject.contains(name.as_str()),
                        "a subject names every operand at budget {budget:?}: {subject}"
                    );
                }
                assert!(
                    !subject.contains(" more"),
                    "no subject generalizes its list: {subject}"
                );
            }
        }
    }

    /// The operands a manager action holds — every name the subject has to
    /// account for. Bound field by field with no `..`, so a new field on any
    /// variant has to be classified here before this file compiles.
    fn operands(action: &ManagerAction) -> Vec<&str> {
        match action {
            ManagerAction::RefreshIndex { manager } => vec![manager.as_str()],
            ManagerAction::Provision {
                manager,
                via,
                declared,
                // A version in the name's place, and still an operand: the
                // reader approved a floor, and a row that does not state it is
                // not the row they answered about.
                floor,
                batched,
                depends_on: _,
            } => std::iter::once(manager.as_str())
                .chain(std::iter::once(via.as_str()))
                .chain(batched.iter().map(String::as_str))
                .chain(declared.iter().map(|route| route.package.as_str()))
                .chain(floor.iter().map(String::as_str))
                .collect(),
            ManagerAction::Prerequisite {
                tool,
                package,
                installer,
                required_by,
                depends_on: _,
            } => std::iter::once(tool.as_str())
                .chain(std::iter::once(package.as_str()))
                .chain(std::iter::once(installer.as_str()))
                .chain(required_by.iter().map(String::as_str))
                .collect(),
            ManagerAction::Refuse { manager, reason } => vec![manager.as_str(), reason.as_str()],
            ManagerAction::HeldFloor {
                manager,
                floor,
                declared,
            } => std::iter::once(manager.as_str())
                .chain(std::iter::once(floor.as_str()))
                .chain(
                    declared
                        .iter()
                        .flat_map(|d| [d.module.as_str(), d.floor.as_str()]),
                )
                .collect(),
        }
    }

    /// A subject names every operand its action carries.
    ///
    /// The one string reaches the plan preview bullet, the alignment column,
    /// the executed row and `PlanActionOutput.description`, so an operand it
    /// drops is dropped from all four at once: `provision cargo via apt` for a
    /// route whose command is `apt-get install rustc` promised work no part of
    /// the run performed, and told the reader cfgd's apt provisioning was
    /// broken rather than that their own `aliases:` entry was.
    #[test]
    fn every_manager_action_subject_names_every_operand_it_holds() {
        let cases = [
            ManagerAction::RefreshIndex {
                manager: "sentinel-manager".into(),
            },
            // A declared route is never batched: the batch is one mediator
            // command over the manager's own names, so the two shapes are two
            // cases rather than one impossible action.
            ManagerAction::Provision {
                manager: "sentinel-manager".into(),
                via: "sentinel-via".into(),
                declared: Some(DeclaredProvision {
                    installer: "sentinel-via".into(),
                    package: "sentinel-package".into(),
                }),
                floor: None,
                batched: Vec::new(),
                depends_on: Vec::new(),
            },
            ManagerAction::Provision {
                manager: "sentinel-manager".into(),
                via: "sentinel-via".into(),
                declared: None,
                floor: None,
                batched: vec!["sentinel-batched".into()],
                depends_on: Vec::new(),
            },
            // A confirmed floor, with and without the declared route it can
            // ride beside: both annotations share one parenthetical, so a
            // subject that can hold two must still name each.
            ManagerAction::Provision {
                manager: "sentinel-manager".into(),
                via: "sentinel-via".into(),
                declared: None,
                floor: Some("sentinel-floor".into()),
                batched: Vec::new(),
                depends_on: Vec::new(),
            },
            ManagerAction::Provision {
                manager: "sentinel-manager".into(),
                via: "sentinel-via".into(),
                declared: Some(DeclaredProvision {
                    installer: "sentinel-via".into(),
                    package: "sentinel-package".into(),
                }),
                floor: Some("sentinel-floor".into()),
                batched: Vec::new(),
                depends_on: Vec::new(),
            },
            ManagerAction::Prerequisite {
                tool: "sentinel-tool".into(),
                package: "sentinel-package".to_string(),
                installer: "sentinel-installer".into(),
                required_by: vec!["sentinel-requirer".into()],
                depends_on: Vec::new(),
            },
            ManagerAction::Refuse {
                manager: "sentinel-manager".into(),
                reason: "sentinel-reason".into(),
            },
            // Two modules flooring one manager are one node, so the subject
            // accounts for both: a line naming one of them tells the other's
            // reader the floor they declared is nobody's business.
            ManagerAction::HeldFloor {
                manager: "sentinel-manager".into(),
                floor: "sentinel-floor".into(),
                declared: vec![
                    DeclaredFloor {
                        module: "sentinel-module".into(),
                        floor: "sentinel-declared-floor".into(),
                    },
                    DeclaredFloor {
                        module: "sentinel-other-module".into(),
                        floor: "sentinel-other-declared-floor".into(),
                    },
                ],
            },
        ];
        for action in &cases {
            let subject = format_manager_action_item(action);
            for operand in operands(action) {
                assert!(
                    subject.contains(operand),
                    "{action:?} holds {operand:?}, and its subject {subject:?} never names it"
                );
            }
        }
    }

    /// The one exception, and the reason it is not a dropped operand: a route
    /// whose package IS the manager's name has its operand in the sentence
    /// already.
    #[test]
    fn a_route_whose_package_is_the_manager_name_is_not_named_twice() {
        let subject = format_manager_action_item(&ManagerAction::Provision {
            manager: "cargo".into(),
            via: "brew".into(),
            declared: Some(DeclaredProvision {
                installer: "brew".into(),
                package: "cargo".into(),
            }),
            floor: None,
            batched: Vec::new(),
            depends_on: Vec::new(),
        });
        assert_eq!(subject, "provision cargo via brew");
    }

    /// A reader who answered "provision cargo via rustup instead?" for a 1.85
    /// floor is approving this row, so the row states 1.85 — beside the
    /// declared package where an entry named one, in the same parenthetical.
    #[test]
    fn a_confirmed_floor_rides_the_same_parenthetical_as_the_declared_package() {
        let floored = |package: &str| ManagerAction::Provision {
            manager: "cargo".into(),
            via: "rustup".into(),
            declared: Some(DeclaredProvision {
                installer: "rustup".into(),
                package: package.into(),
            }),
            floor: Some("1.85".into()),
            batched: Vec::new(),
            depends_on: Vec::new(),
        };
        assert_eq!(
            format_manager_action_item(&floored("cargo")),
            "provision cargo via rustup (minVersion 1.85)"
        );
        assert_eq!(
            format_manager_action_item(&floored("rustc")),
            "provision cargo via rustup (rustc, minVersion 1.85)"
        );
        assert_eq!(
            format_manager_action_item(&ManagerAction::Provision {
                manager: "cargo".into(),
                via: "rustup".into(),
                declared: None,
                floor: Some("1.85".into()),
                batched: Vec::new(),
                depends_on: Vec::new(),
            }),
            "provision cargo via rustup (minVersion 1.85)"
        );
    }

    #[test]
    fn parse_package_install_single() {
        let parsed = parse_package_description("package:apt:install:hello").unwrap();
        assert_eq!(parsed.0, "apt");
        assert_eq!(parsed.1, "install");
        assert_eq!(parsed.2, vec!["hello".to_string()]);
    }

    #[test]
    fn parse_package_install_csv_multi() {
        let parsed =
            parse_package_description("package:cargo:install:bat,ripgrep,fd-find").unwrap();
        assert_eq!(parsed.0, "cargo");
        assert_eq!(parsed.1, "install");
        assert_eq!(
            parsed.2,
            vec![
                "bat".to_string(),
                "ripgrep".to_string(),
                "fd-find".to_string()
            ]
        );
    }

    #[test]
    fn parse_package_uninstall() {
        let parsed = parse_package_description("package:apt:uninstall:fd-find").unwrap();
        assert_eq!(parsed.1, "uninstall");
        assert_eq!(parsed.2, vec!["fd-find".to_string()]);
    }

    #[test]
    fn parse_package_bootstrap_and_skip_have_no_packages() {
        // bootstrap/skip descriptions carry no csv package list, so parsing
        // declines them — they never drive per-package tracking.
        assert!(parse_package_description("package:brew:bootstrap").is_none());
        assert!(parse_package_description("package:apt:skip").is_none());
    }

    #[test]
    fn parse_non_package_description_declines() {
        assert!(parse_package_description("file:create:/home/.zshrc").is_none());
    }
}
