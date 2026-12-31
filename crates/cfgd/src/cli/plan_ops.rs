use std::collections::HashSet;

use super::*;
use cfgd_core::PathDisplayExt;
use cfgd_core::config::LOCAL_LAYER;
use cfgd_core::manager_family;
use cfgd_core::output::{Doc, ICON_ARROW, PhaseLabel, Printer, Role};

// --- Plan output rendering ---

// basename-ok: a plan caveat asks whether the file is sourceable, and classifies no recorded row
/// Basename of the bash/zsh managed env file the reconciler writes.
const UNIX_ENV_FILE: &str = ".cfgd.env";
/// Basename of the PowerShell managed env file the reconciler writes.
const PS_ENV_FILE: &str = ".cfgd-env.ps1";

/// Render the run's closing `Caveats` section: every note providers reported
/// during the run, plus (when this apply touched the shell env surface) the
/// re-source reminder that used to print under its own "Shell environment
/// changed" heading — folded into the `cfgd:env` group on real provenance
/// rather than a heading invented for it alone.
///
/// Groups render informational-first, cfgd's two shell-surface groups always
/// last: they are the ones that are action-required (the reader has to actually
/// run the command), so they are the last thing printed before the prompt
/// returns. Every other group keeps the order `ApplyResult::caveats` collected
/// it in.
///
/// The re-source text is gated purely on the descriptions `apply_env_action`
/// returns — it suffixes `:skipped` when the on-disk bytes already matched —
/// so nothing here re-stats the filesystem and races whatever ran after the
/// Env phase.
pub(in crate::cli) fn print_caveats(
    result: &cfgd_core::reconciler::ApplyResult,
    printer: &Printer,
) {
    let mut caveats = result.caveats.clone();
    let env_owner = cfgd_core::reconciler::Owner::cfgd(cfgd_core::reconciler::ENV_GROUP);

    if let Some(reminder) = shell_env_reminder_note(result) {
        match caveats.iter_mut().find(|(owner, _)| *owner == env_owner) {
            Some((_, notes)) => notes.push(reminder),
            None => caveats.push((env_owner.clone(), vec![reminder])),
        }
    }

    // cfgd's env and shell groups render last, after every informational
    // group, and between themselves in `CFGD_GROUP_ORDER` — the order the run
    // itself printed them in. Not a general owner ordering — `Owner::sort_key`
    // is the only one of those, applied where `Phase::from_actions` builds the
    // phase tree's groups — so this stays a stable sink of the two fixed
    // shell-surface owners rather than a second comparator.
    let action_required = [
        env_owner,
        cfgd_core::reconciler::Owner::cfgd(cfgd_core::reconciler::SHELL_GROUP),
    ];
    caveats.sort_by_key(|(owner, _)| {
        action_required
            .iter()
            .position(|required| required == owner)
            .map_or(0, |at| at + 1)
    });

    cfgd_core::reconciler::render_caveats(printer, &caveats);
}

/// The `cfgd:env` re-source reminder, as a note — `None` when this apply
/// never touched a shell env file worth sourcing.
fn shell_env_reminder_note(
    result: &cfgd_core::reconciler::ApplyResult,
) -> Option<cfgd_core::providers::ActionNote> {
    let mut wrote_env = false;
    let mut candidates: Vec<&str> = Vec::new();
    let write_prefix = format!("env:{}:", cfgd_core::reconciler::ENV_VERB_WRITE);
    let inject_prefix = format!("env:{}:", cfgd_core::reconciler::ENV_VERB_INJECT);
    for action in &result.action_results {
        if !action.success || action.description.ends_with(":skipped") {
            continue;
        }
        let desc = action.description.as_str();
        let Some(path) = desc
            .strip_prefix(&write_prefix)
            .or_else(|| desc.strip_prefix(&inject_prefix))
        else {
            continue;
        };
        wrote_env = true;
        // The env phase writes several managed files (fish conf.d, systemd
        // environment.d, a LaunchAgent); only the shell env file is something a
        // running shell can usefully source, so the rest never name the command.
        if path.ends_with(UNIX_ENV_FILE) || path.ends_with(PS_ENV_FILE) {
            candidates.push(path);
        }
    }
    if !wrote_env {
        return None;
    }

    // Windows can produce BOTH files in one apply, so the command is chosen by
    // the shell the user is standing in, never by which target was emitted
    // first. A run whose only env change was a source-line injection (or the
    // secret-env regeneration, whose id carries no path) still needs a command
    // to name, so the same choice supplies the fallback location.
    let preferred = current_shell_env_file();
    let shown = match candidates
        .iter()
        .find(|p| p.ends_with(preferred))
        .or_else(|| candidates.first())
    {
        Some(path) => cfgd_core::fold_home_in_text(path),
        None => format!("~/{preferred}"),
    };
    let command = if shown.ends_with(PS_ENV_FILE) {
        format!(". {shown}")
    } else {
        format!("source {shown}")
    };

    Some(cfgd_core::providers::ActionNote::instruction(format!(
        "Run `{command}`, or open a new shell"
    )))
}

/// The env file the shell the user is *standing in* can actually source.
///
/// On Windows both files can exist after a single apply: the env engine always
/// writes `.cfgd-env.ps1`, and additionally writes `.cfgd.env` when Git Bash is
/// installed. Naming whichever one was emitted first tells a Git Bash user to
/// run `. ~/.cfgd-env.ps1`, which their shell cannot read. `MSYSTEM` is exported
/// by every MSYS2 / Git Bash shell (`MINGW64`, `MINGW32`, `MSYS`, `CLANG64`, …)
/// and is the marker for that environment; `SHELL` is the secondary signal for
/// a POSIX shell launched some other way.
fn preferred_env_file(windows: bool, msystem: Option<&str>, shell: Option<&str>) -> &'static str {
    if !windows {
        return UNIX_ENV_FILE;
    }
    let in_msys = msystem.is_some_and(|v| !v.trim().is_empty());
    let posix_shell = shell.is_some_and(|s| {
        let normalized = cfgd_core::posixify_text(s);
        let file = normalized
            .rsplit('/')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let stem = file.strip_suffix(".exe").unwrap_or(file.as_str());
        matches!(stem, "bash" | "sh" | "zsh" | "dash" | "fish" | "ksh")
    });
    if in_msys || posix_shell {
        UNIX_ENV_FILE
    } else {
        PS_ENV_FILE
    }
}

fn current_shell_env_file() -> &'static str {
    preferred_env_file(
        cfg!(windows),
        std::env::var("MSYSTEM").ok().as_deref(),
        std::env::var("SHELL").ok().as_deref(),
    )
}

/// Derive a short action type string from a reconciler Action.
pub(in crate::cli) fn action_type_str(action: &reconciler::Action) -> &'static str {
    match action {
        reconciler::Action::File(fa) => match fa {
            FileAction::Create { .. } => "create",
            FileAction::Update { .. } => "update",
            FileAction::Delete { .. } => "delete",
            FileAction::SetPermissions { .. } => "chmod",
            FileAction::Skip { .. } => "skip",
        },
        reconciler::Action::Package(pa) => match pa {
            PackageAction::Install { .. } => "install",
            PackageAction::Uninstall { .. } => "uninstall",
            PackageAction::Skip { .. } => "skip",
        },
        reconciler::Action::Secret(sa) => match sa {
            SecretAction::Decrypt { .. } => "decrypt",
            SecretAction::Resolve { .. } => "resolve",
            SecretAction::ResolveEnv { .. } => "resolve-env",
            SecretAction::Skip { .. } => "skip",
        },
        reconciler::Action::System(sa) => match sa {
            reconciler::SystemAction::SetValue { .. } => "set",
            reconciler::SystemAction::ConfigureAfterInstall { .. } => "configure",
            reconciler::SystemAction::Skip { .. } => "skip",
        },
        reconciler::Action::Script(_) => "run",
        reconciler::Action::Module(ma) => match &ma.kind {
            reconciler::ModuleActionKind::InstallPackages { .. } => "install",
            reconciler::ModuleActionKind::DeployFiles { .. } => "deploy",
            reconciler::ModuleActionKind::RunScript { .. } => "run",
            reconciler::ModuleActionKind::Skip { .. } => "skip",
            reconciler::ModuleActionKind::FilesRefused { .. } => "refuse",
        },
        reconciler::Action::Env(ea) => match ea {
            reconciler::EnvAction::WriteEnvFile { .. } => cfgd_core::reconciler::ENV_VERB_WRITE,
            reconciler::EnvAction::RefuseEnvFile { .. } => "refuse",
            reconciler::EnvAction::InjectSourceLine { .. } => {
                cfgd_core::reconciler::ENV_VERB_INJECT
            }
            // The verb the plan bullet already prints for this act
            // (`publish 3 vars to the live session`); `refresh` below is the
            // package-index verb, and one wire word for two acts made a
            // consumer filtering on `type` unable to tell them apart.
            reconciler::EnvAction::RefreshLiveSession { .. } => "publish",
        },
        reconciler::Action::Manager(ma) => match ma {
            reconciler::ManagerAction::RefreshIndex { .. } => "refresh",
            reconciler::ManagerAction::Provision { .. } => "provision",
            reconciler::ManagerAction::Prerequisite { .. } => "prerequisite",
            reconciler::ManagerAction::Refuse { .. } => "refuse",
            reconciler::ManagerAction::HeldFloor { .. } => "check",
        },
    }
}

/// The `cfgd:managers` group's structured detail for a plan action —
/// `Some` only for `Action::Manager`, `None` (omitted from the wire) for every
/// other action kind.
///
/// `requires` is [`reconciler::ManagerAction::depends_on`] verbatim: full
/// `manager:...` node ids, identical in shape to a sibling row's
/// `description` — a consumer resolves an edge against another action in the
/// same phase without a second id scheme (see `ManagerActionOutput`'s doc).
pub(in crate::cli) fn manager_action_output(
    action: &reconciler::Action,
) -> Option<ManagerActionOutput> {
    let reconciler::Action::Manager(ma) = action else {
        return None;
    };
    let requires = ma.depends_on().to_vec();
    Some(match ma {
        reconciler::ManagerAction::RefreshIndex { manager } => ManagerActionOutput {
            manager: manager.clone(),
            state: "present".to_string(),
            via: None,
            requires,
            batched: Vec::new(),
            reason: None,
            floor: None,
        },
        reconciler::ManagerAction::Provision {
            manager,
            via,
            batched,
            floor,
            ..
        } => ManagerActionOutput {
            manager: manager.clone(),
            state: "provisioned".to_string(),
            via: Some(via.clone()),
            requires,
            batched: batched.clone(),
            reason: None,
            floor: floor.clone(),
        },
        reconciler::ManagerAction::Prerequisite {
            tool, installer, ..
        } => ManagerActionOutput {
            manager: tool.clone(),
            state: "prerequisite".to_string(),
            via: Some(installer.clone()),
            requires,
            batched: Vec::new(),
            reason: None,
            floor: None,
        },
        reconciler::ManagerAction::Refuse { manager, reason } => ManagerActionOutput {
            manager: manager.clone(),
            state: "refused".to_string(),
            via: None,
            requires,
            batched: Vec::new(),
            reason: Some(reason.clone()),
            floor: None,
        },
        reconciler::ManagerAction::HeldFloor {
            manager,
            floor,
            declared,
        } => ManagerActionOutput {
            manager: manager.clone(),
            state: "held".to_string(),
            via: None,
            requires,
            batched: Vec::new(),
            // The modules whose floor this node judges, in the slot that
            // already carries why a node is in the plan: a consumer reading a
            // failed check needs to know whose declaration asked for it.
            reason: Some(format!(
                "declared by {}",
                reconciler::declared_by_clause(declared)
            )),
            floor: Some(floor.clone()),
        },
    })
}

/// Absolute filesystem target path(s) a plan action writes, for structured
/// (`-o json`) consumers and blast-radius tooling. Empty for actions with no
/// direct filesystem target (package installs, system-configurator writes,
/// live-session refresh, secret-provider resolution into the env file).
pub(in crate::cli) fn action_targets(action: &reconciler::Action) -> Vec<String> {
    // `-o json` is read on a host other than the one that wrote it, so the
    // value folds to `/` like every other serialized path.
    fn show(path: &std::path::Path) -> String {
        cfgd_core::to_posix_string(path)
    }
    match action {
        reconciler::Action::File(fa) => match fa {
            FileAction::Create { target, .. }
            | FileAction::Update { target, .. }
            | FileAction::Delete { target, .. }
            | FileAction::SetPermissions { target, .. }
            | FileAction::Skip { target, .. } => vec![show(target)],
        },
        reconciler::Action::Env(ea) => match ea {
            reconciler::EnvAction::WriteEnvFile { path, .. }
            | reconciler::EnvAction::RefuseEnvFile { path, .. } => vec![show(path)],
            reconciler::EnvAction::InjectSourceLine { rc_path, .. } => vec![show(rc_path)],
            reconciler::EnvAction::RefreshLiveSession { .. } => vec![],
        },
        reconciler::Action::Secret(sa) => match sa {
            SecretAction::Decrypt { target, .. } | SecretAction::Resolve { target, .. } => {
                vec![show(target)]
            }
            SecretAction::ResolveEnv { .. } | SecretAction::Skip { .. } => vec![],
        },
        reconciler::Action::Module(ma) => match &ma.kind {
            reconciler::ModuleActionKind::DeployFiles { files, .. } => {
                files.iter().map(|f| show(&f.target)).collect()
            }
            // Spelled out rather than wildcarded: a module kind that starts
            // naming paths must be classified here before this compiles.
            reconciler::ModuleActionKind::InstallPackages { .. }
            | reconciler::ModuleActionKind::RunScript { .. }
            | reconciler::ModuleActionKind::Skip { .. }
            | reconciler::ModuleActionKind::FilesRefused { .. } => vec![],
        },
        reconciler::Action::Package(_)
        | reconciler::Action::System(_)
        | reconciler::Action::Manager(_)
        | reconciler::Action::Script(_) => vec![],
    }
}

/// Source provenance of a plan action for structured (`-o json`) consumers:
/// `Some(source_name)` when a ConfigSource delivered the resource body, `None`
/// for consumer-local resources (and for action kinds with no provenance, e.g.
/// system writes / env / locally-authored scripts). Files/packages/secrets/
/// scripts carry origin as the sentinel `String` [`LOCAL_LAYER`]/`""`; modules carry
/// it as `Option<String>`. Both normalize to `None` for local here so the wire
/// field is omitted exactly when there is no remote provenance to report.
pub(in crate::cli) fn action_origin(action: &reconciler::Action) -> Option<String> {
    fn norm(origin: &str) -> Option<String> {
        if origin.is_empty() || origin == LOCAL_LAYER {
            None
        } else {
            Some(origin.to_string())
        }
    }
    match action {
        reconciler::Action::Module(ma) => ma.origin.clone(),
        reconciler::Action::File(fa) => match fa {
            FileAction::Create { origin, .. }
            | FileAction::Update { origin, .. }
            | FileAction::Delete { origin, .. }
            | FileAction::SetPermissions { origin, .. }
            | FileAction::Skip { origin, .. } => norm(origin),
        },
        reconciler::Action::Package(pa) => match pa {
            PackageAction::Install { origin, .. }
            | PackageAction::Uninstall { origin, .. }
            | PackageAction::Skip { origin, .. } => norm(origin),
        },
        reconciler::Action::Secret(sa) => match sa {
            SecretAction::Decrypt { origin, .. }
            | SecretAction::Resolve { origin, .. }
            | SecretAction::ResolveEnv { origin, .. }
            | SecretAction::Skip { origin, .. } => norm(origin),
        },
        reconciler::Action::System(sa) => match sa {
            reconciler::SystemAction::SetValue { origin, .. } => norm(origin),
            reconciler::SystemAction::ConfigureAfterInstall { origin, .. } => norm(origin),
            reconciler::SystemAction::Skip { origin, .. } => norm(origin),
        },
        reconciler::Action::Script(sa) => match sa {
            reconciler::ScriptAction::Run { origin, .. } => norm(origin),
        },
        // cfgd needed the manager; no source delivered it.
        reconciler::Action::Env(_) | reconciler::Action::Manager(_) => None,
    }
}

/// Everything a run must withhold because of a source decision.
///
/// The ONE decision gate `cfgd plan` and `cfgd apply` share, so a preview and
/// the apply it precedes withhold the same set — and so a manual apply cannot
/// install the item the daemon's policy declines. Three inputs decide it:
///
/// - **The subscribed sources**, which say whose rows still mean anything. A
///   run whose config did not parse has no authoritative list, so it withholds
///   everything rather than treating a fabricated empty list as "no source
///   objects to anything".
/// - **The operator's own declarations**, which a source's decision may never
///   settle. Manifest files are resolved into the local view first: a
///   `brew.file: Brewfile` is a declaration like any other, and a guard reading
///   only the layers would leave that whole declaration style unprotected.
/// - **The auto-apply policy**, whose `Reject` / `Ignore` tiers decline an item
///   outright (silently, per `docs/sources.md` — those paths prune the plan but
///   render nothing, because the instruction is already in the config) and
///   whose `Notify` tier withholds the item until the operator answers for it.
///   A `Notify` item is withheld from the FIRST run that classifies it, before
///   any row exists: the contract is ask-before-install on every path, so the
///   window between a source delivering an item and the daemon's next tick
///   cannot be the window a manual apply installs it in.
///
/// [`DecisionWrites`] says whether this run may record what it classified.
/// The [`reconciler::SourcePolicyReview`] rides back with the withheld set so
/// a caller whose writes are DEFERRED — `cfgd apply` mints only after the
/// operator confirms the run — can hand the same classification to
/// [`reconciler::mint_decisions`] later instead of classifying twice.
pub(in crate::cli) fn withheld_for_run(
    ctx: &RunContext<'_>,
    state: &cfgd_core::state::StateStore,
    cfg: &cfgd_core::config::CfgdConfig,
    desired: DesiredOwnership<'_>,
    config_parsed: bool,
    writes: DecisionWrites<'_>,
    actual: &reconciler::ActualPackages,
) -> anyhow::Result<(
    reconciler::WithheldDecisions,
    reconciler::SourcePolicyReview,
)> {
    let DesiredOwnership {
        resolved,
        entry_owners,
    } = desired;
    let mut local = reconciler::local_profile(resolved);
    ctx.resolve_manifest_packages(&mut local.packages, &mut local.layer_sources)?;
    let left_out = resolved.merged.left_out.as_deref();
    if let Some(left_out) = left_out {
        let declared = reconciler::local_profile(&left_out.profile).env;
        local.env.extend(declared);
    }

    let scope = if config_parsed {
        reconciler::DecisionScope::new(cfg.spec.sources.iter().map(|s| s.name.as_str()), &local)?
    } else {
        reconciler::DecisionScope::unverified(&local)?
    };

    // Fail-CLOSED on both reads: a run that cannot tell a decided resource from
    // an undecided one must not guess, and the half it would guess wrong is the
    // half that installs.
    if !config_parsed {
        return Ok((
            reconciler::WithheldDecisions::read(state, &scope)?,
            reconciler::SourcePolicyReview::default(),
        ));
    }
    let judged = |profile: &cfgd_core::config::ResolvedProfile| {
        let auto_apply = reconciler::configured_auto_apply(cfg);
        reconciler::review_source_policies(state, cfg, profile, auto_apply, actual)
    };
    let mut review = judged(resolved)?;
    if let Some(left_out) = left_out {
        review.take_env_of(judged(&left_out.profile)?);
    }
    // Minting first is what makes the rows readable below, so a minting run
    // names the same rows `cfgd status` and `cfgd decide` will. It is also why
    // the read comes after — `with_unrecorded` then has nothing left to add
    // for the items this run recorded. The mint is NARROWED to the items the
    // answering run actually names: recording the rest of the classification
    // (or any source hash) would consume the daemon's one notification for
    // items the operator never touched.
    if let DecisionWrites::Mint(targets) = writes {
        reconciler::mint_decisions(state, &review.narrowed_to(&targets));
    }
    let withheld = reconciler::WithheldDecisions::read(state, &scope)?
        .with_policy_declined(review.declined.clone())
        .with_unrecorded(&review.to_mint, &scope)?
        .with_undecidable(review.undecidable.clone())
        .with_auto_accepted(&review.auto_accepted);
    // Resolved AFTER the folds above, so an unrecorded row this run classified
    // is priced the same way a stored one is — the header must not show the
    // content of some withheld rows and the summary of others.
    let rows: Vec<_> = withheld
        .pending
        .iter()
        .chain(withheld.rejected.iter())
        .cloned()
        .collect();
    let contents = reconciler::DecisionContents::for_decisions(
        resolved,
        &rows,
        ctx.config_dir(),
        entry_owners,
    );
    Ok((withheld.with_contents(contents), review))
}

/// The resolution a classification reads, paired with the per-entry ownership
/// record derived from it.
///
/// One parameter rather than two because the two halves must come from the
/// SAME resolution: owners built from a different resolve would name a winner
/// for an entry this run never saw, and the annotation beside a withheld row
/// would then describe another machine's merge.
#[derive(Debug, Clone, Copy)]
pub(in crate::cli) struct DesiredOwnership<'a> {
    pub resolved: &'a cfgd_core::config::ResolvedProfile,
    pub entry_owners: &'a cfgd_core::config::EntryOwners,
}

/// Whether a run may record the decisions its policy review classified NOW.
///
/// `cfgd plan` is a preview and writes nothing, so it withholds a newly
/// classified item without minting a row for it. `cfgd decide` is the
/// answering surface and mints immediately — narrowed to the item(s) it is
/// answering, and stamping no source hashes — so an unrecorded-but-classified
/// item is answerable in the same invocation that named it while everything
/// it did not name stays unrecorded and still owed its notification. `cfgd
/// apply` passes `ReadOnly` here and mints AFTER the operator confirms the
/// run, through the review this function returns — declining the prompt must
/// leave the store untouched. All withhold identically — only the record
/// differs.
#[derive(Debug, Clone, Copy)]
pub(in crate::cli) enum DecisionWrites<'a> {
    Mint(reconciler::DecisionTargets<'a>),
    ReadOnly,
}

/// Build a PlanOutput from a reconciler Plan, applying an optional phase filter.
///
/// The phase/owner/action walk is the reconciler's own
/// [`reconciler::in_scope_tree`] — the same one the human tree renders — so
/// membership and group order in the payload cannot drift from what the CLI
/// draws. It is taken at [`reconciler::PhaseCoverage::Complete`]: a structured
/// consumer diffing plans across hosts is exactly who needs to see the
/// `Modules` phase of platform-gated skips that the tree folds into its header.
///
/// `total_actions` prices what the apply will actually attempt, through
/// [`reconciler::attempted_count`] — the same counter
/// [`reconciler::Plan::total_actions`] and the apply header's own count are
/// built from, applied to the scoped tree so a `--phase` run prices what it
/// listed. An action [`reconciler::Action::pre_skip_reason`] answers for is
/// still LISTED — the row says why it cannot run — and is not counted. A plain
/// sum over the rendered rows counted it, so the plan's footer promised one more
/// action than the apply performed.
///
/// Every action description renders through the wire-safe [`ICON_ARROW`],
/// never a caller's themed [`Printer::arrow()`] — a `-o json` field is the
/// SAME bytes under every `--theme`/preset, and a parameter here is the seam
/// that regresses that promise.
///
/// `saved` is the approval contract an UNFILTERED run records (see
/// [`SavedPlan`]); it is a parameter, which this builder never derives, so
/// that the one question "may this run be replayed" is answered where the
/// run's own scope is known, and every caller has to answer it.
pub(in crate::cli) fn build_plan_output(
    plan: &reconciler::Plan,
    context_name: &str,
    phase_filter: Option<&PhaseFilter>,
    pending_backups: &[String],
    withheld: &reconciler::WithheldDecisions,
    sources: &[reconciler::ComposedSource],
    saved: Option<SavedPlan>,
) -> PlanOutput {
    let tree = reconciler::in_scope_tree(plan, phase_filter, reconciler::PhaseCoverage::Complete);
    let total_actions = reconciler::attempted_count(
        tree.iter()
            .flat_map(|(_, groups)| groups.iter())
            .flat_map(|(_, actions)| actions.iter().copied()),
    );
    let phases: Vec<PlanPhaseOutput> = tree
        .into_iter()
        .map(|(phase_item, groups)| PlanPhaseOutput {
            phase: phase_item.name.display_name().to_string(),
            groups: groups
                .into_iter()
                .map(|(group, actions)| {
                    PlanGroupOutput::new(
                        group.owner.clone(),
                        actions
                            .into_iter()
                            .map(|action| PlanActionOutput {
                                description: reconciler::format_plan_item(action, ICON_ARROW),
                                action_type: action_type_str(action).to_string(),
                                targets: action_targets(action),
                                origin: action_origin(action),
                                manager: manager_action_output(action),
                                detail: reconciler::action_produced_detail(action, None, 0, &[]),
                            })
                            .collect(),
                    )
                })
                .collect(),
        })
        .collect();
    PlanOutput {
        context: context_name.to_string(),
        phases,
        total_actions,
        sources: sources.to_vec(),
        warnings: plan.warnings.clone(),
        pending_backups: pending_backups.to_vec(),
        pending_decisions: withheld.pending.clone(),
        rejected_decisions: withheld.rejected.clone(),
        saved_plan: saved,
    }
}

/// The approval contract this run records, or `None` where its own scope makes
/// it unreplayable.
///
/// The ONE place that question is answered, for both producers: `cfgd plan` and
/// `cfgd apply --dry-run` describe the same run in two spellings, so a clause
/// discovered on one of them must bind the other. A run is replayable only when
/// the payload it writes describes the whole machine:
///
/// - Every flag that narrows the plan disqualifies it. `--plan` refuses a
///   filter, so a scope baked into the file would be a second answer to the
///   question the flags already answer. `filter_active` already covers
///   `--skip-scripts`, which leaves the module isolate to ask for separately.
/// - A withheld source decision disqualifies it too, and no flag can recover
///   that one because no flag caused it: `withhold_from_plan` prunes actions
///   out of an unfiltered plan for every row this run holds back, and `cfgd
///   decide` writes decision rows only — no config file, no `applies` row — so
///   neither `config_inputs` nor `serial` moves when the operator answers one.
///   A plan recorded under a pending decision would replay after the answer
///   with the accepted resource silently missing.
/// - A human run answers `None` before anything is computed, so it pays neither
///   the whole-plan serialization nor the store read.
pub(in crate::cli) fn saved_plan_for(
    run: &super::RunContext<'_>,
    plan: &reconciler::Plan,
    state: &cfgd_core::state::StateStore,
    filter_active: bool,
    module_filter: &[String],
    withheld: &reconciler::WithheldDecisions,
    config_inputs: cfgd_core::ConfigInputs,
) -> anyhow::Result<Option<SavedPlan>> {
    if !run.printer().is_structured()
        || filter_active
        || !module_filter.is_empty()
        || !withheld.is_empty()
    {
        return Ok(None);
    }
    Ok(Some(SavedPlan {
        plan: serde_json::to_value(plan)?,
        config_inputs,
        serial: state.last_apply()?.map_or(0, |a| a.id),
        store_id: state.store_id()?,
        profile: run.active_profile_name(),
    }))
}

/// The payload of `cfgd plan -o json`, typed for reading it back.
///
/// The consumer half of [`SavedPlan`], and deliberately not that type: the
/// producer serializes the whole rendered document, and deserializing that
/// would put every display type on the file format's contract. Only the two
/// keys a replay needs are read — the saved context, and the approval block.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlanFile {
    context: String,
    saved_plan: Option<SavedPlanIn>,
}

/// Whether a JSON document is a `cfgd plan -o json` payload at all.
///
/// [`PlanOutput`] serializes exactly three keys unconditionally: `context`,
/// `phases` and `totalActions`. Only two are asked for here, because a
/// document missing `context` never reaches this question: [`PlanFile`] reads
/// that key as a required field, so serde's own sentence refuses such a
/// document first. `is_plan_payload_reads_keys_the_plan_output_always_serializes`
/// pins the unsuppressable set against the real serialization.
///
/// Asked only on the path that has to explain why a file carries no
/// `savedPlan`, which is the one place the two answers differ: a plan cfgd
/// wrote earns the explanation of which filters suppress the recording, while
/// a stranger's JSON would be told causes that cannot apply to it.
fn is_plan_payload(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .as_object()
                .map(|doc| doc.contains_key("phases") && doc.contains_key("totalActions"))
        })
        .unwrap_or(false)
}

/// The `savedPlan` block, typed for reading. Mirrors [`SavedPlan`] key for key.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedPlanIn {
    plan: reconciler::Plan,
    config_inputs: cfgd_core::ConfigInputs,
    serial: i64,
    /// `None` for a file written before the key existed, which is refused with
    /// its own sentence; serde's missing-field one never reaches the reader.
    store_id: Option<String>,
    /// `None` for a file written before the key existed, refused like
    /// `store_id`.
    profile: Option<String>,
}

/// A plan file this machine has not moved past.
pub(in crate::cli) struct LoadedPlan {
    pub plan: reconciler::Plan,
    /// The reconcile context the recorded run planned under, which the replay
    /// takes in place of its own `--context`: the actions in the file were
    /// priced for it.
    pub context: String,
}

/// Whether a plan file's phases are ones cfgd's planner could have emitted.
///
/// A plan carries a SUBSEQUENCE of [`PhaseName::EXECUTION_ORDER`] — the planner
/// fills the buckets in that order and drops the empty ones — so a list that is
/// not one has been reordered or had a phase duplicated by hand. Neither is a
/// stale plan: both are files cfgd did not write, and running one would execute
/// a phase against a machine the phase before it was supposed to prepare.
fn phases_in_execution_order(plan: &reconciler::Plan) -> bool {
    let mut expected = PhaseName::EXECUTION_ORDER.iter();
    plan.phases
        .iter()
        .all(|phase| expected.any(|name| *name == phase.name))
}

/// A refusal of the file `--plan` named, typed so a structured consumer reads
/// which question the document failed. A bare `anyhow!` would fall back to
/// the `internal` kind.
///
/// Every payload carries the file, because the path is what names the document
/// a caller handed cfgd; `extras` adds whatever the one refusal knows on top.
fn plan_refusal(
    file: &std::path::Path,
    error_kind: &str,
    message: String,
    extras: serde_json::Value,
) -> anyhow::Error {
    let mut payload = serde_json::json!({ "file": file.display_posix() });
    if let (serde_json::Value::Object(map), serde_json::Value::Object(add)) = (&mut payload, extras)
    {
        map.extend(add);
    }
    super::cli_error("plan", error_kind, message, payload)
}

/// Read `cfgd plan -o json`'s payload back, refusing one this machine has moved
/// past.
///
/// Four facts decide that, and they are the four [`saved_plan_for`] records:
/// the profile the run selected, the state store the plan was derived against,
/// the `applies` serial it was written against, and whether every config input
/// the derivation read still has the stamp it had. All four are refusals: the
/// file IS the approval, and an approval of a plan the machine has moved past
/// approves actions nobody looked at.
///
/// Ahead of those four comes the question of whether the file is a plan cfgd
/// wrote FOR THIS CONFIG: a payload carrying no `savedPlan` (its run was
/// filtered), one whose phases are not [`PhaseName::EXECUTION_ORDER`]'s
/// subsequence, and one whose derivation never read `config`. The per-phase
/// half of that question (an action filed under an owner that does not own it)
/// is `Phase`'s own `Deserialize`, and lands here as a parse error.
///
/// `selected_profile` is the profile this run selected. The selection weighs
/// the flag, `CFGD_PROFILE` and the host binding, none of them a config input,
/// so a replay under another selection would run actions priced for a
/// different profile.
///
/// `config` is the config file this run resolved. A plan file names no config
/// of its own, so without that question a global `--config` re-aims a replay
/// at a second machine picture: the recorded actions run while the header, the
/// resolved modules and the profile the `applies` row is written under all
/// come from the other config.
///
/// `state` is `None` for a run with no home directory and no `state.db`: no
/// store exists for the plan to be checked against, and none may be created
/// before the run knows it can write, so the replay refuses for the home.
pub(in crate::cli) fn load_saved_plan(
    path: &std::path::Path,
    config: &std::path::Path,
    selected_profile: &str,
    state: Option<&cfgd_core::state::StateStore>,
) -> anyhow::Result<LoadedPlan> {
    let shown = path.display(); // native-ok: a human-facing error; no key is built from it
    let body = std::fs::read_to_string(path).map_err(|e| {
        // The two io outcomes a reader scripts differently: a path that is not
        // there at all, and one cfgd was not allowed to open.
        let kind = if e.kind() == std::io::ErrorKind::NotFound {
            "not_found"
        } else {
            "read_failed"
        };
        plan_refusal(
            path,
            kind,
            format!("cannot read plan file {shown}: {e}"),
            // `read_failed` is one kind for every io failure but a missing
            // file, so a reader telling a permission refusal from a directory
            // has only this to read it off.
            serde_json::json!({ "reason": e.to_string() }),
        )
    })?;
    let file: PlanFile = serde_json::from_str(&body).map_err(|e| {
        plan_refusal(
            path,
            "parse_failed",
            format!("{shown} is not the payload of `cfgd plan -o json`: {e}"),
            serde_json::json!({ "reason": e.to_string() }),
        )
    })?;

    let Some(saved) = file.saved_plan else {
        if !is_plan_payload(&body) {
            return Err(plan_refusal(
                path,
                "parse_failed",
                format!(
                    "{shown} is not the payload of `cfgd plan -o json`: it does not carry both \
                     a `phases` and a `totalActions` key, which every plan output has"
                ),
                // A stranger document and a malformed one share the
                // `parse_failed` kind, so this is what a script reads to tell
                // "well-formed JSON cfgd did not write" from "not JSON".
                serde_json::json!({
                    "reason": "it does not carry both a `phases` and a `totalActions` key"
                }),
            ));
        }
        return Err(plan_refusal(
            path,
            "no_saved_plan",
            format!(
                "{shown} carries no saved plan: `cfgd plan -o json` records one only for a run \
                 describing the whole machine, so a run narrowed by --module, --only, --skip, \
                 --phase or --skip-scripts, or one holding a source decision back, writes none"
            ),
            serde_json::json!({}),
        ));
    };

    if !phases_in_execution_order(&saved.plan) {
        let listed = saved
            .plan
            .phases
            .iter()
            .map(|p| p.name.display_name())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(plan_refusal(
            path,
            "not_a_cfgd_plan",
            format!(
                "{shown} is not a plan cfgd wrote: it lists the phases {listed}, and cfgd plans \
                 each phase at most once, in the order an apply runs them in"
            ),
            serde_json::json!({ "phases": listed }),
        ));
    }

    if !saved
        .config_inputs
        .paths()
        .any(|read| cfgd_core::names_the_same_path(read, config))
    {
        return Err(plan_refusal(
            path,
            "foreign_config",
            format!(
                "{shown} is not a plan cfgd wrote for this config: nothing its derivation read \
                 was {config}, so the actions in it were priced against another machine picture \
                 — run `cfgd plan -o json` under this config",
                // native-ok: a human-facing error; no key is built from it
                config = config.display()
            ),
            serde_json::json!({ "config": config.display_posix() }),
        ));
    }

    match saved.profile.as_deref() {
        Some(recorded) if recorded == selected_profile => {}
        Some(recorded) => {
            return Err(plan_refusal(
                path,
                "stale",
                format!(
                    "{shown} is stale: it was planned for profile `{recorded}`, and this run \
                     selects profile `{selected_profile}` — run `cfgd plan -o json` under the \
                     profile this run selects"
                ),
                serde_json::json!({
                    "profile": selected_profile,
                    "recordedProfile": recorded,
                }),
            ));
        }
        None => {
            return Err(plan_refusal(
                path,
                "stale",
                format!(
                    "{shown} is stale: it was written before cfgd recorded the profile a plan \
                     was derived for (it records none, and this run selects profile \
                     `{selected_profile}`) — run `cfgd plan -o json` again"
                ),
                serde_json::json!({
                    "profile": selected_profile,
                    "recordedProfile": null,
                }),
            ));
        }
    }

    let Some(state) = state else {
        let home = cfgd_core::errors::ConfigError::HomeUnset;
        let message =
            format!("cannot replay {shown}: there is no state store to check it against: {home}");
        return Err(super::cli_error_ctx(
            cfgd_core::errors::CfgdError::from(home).into(),
            "plan",
            "home_unresolved",
            message,
            serde_json::json!({ "file": path.display_posix() }),
        ));
    };
    // A store an older cfgd wrote carries no identity until a writable open
    // migrates it, and that migration mints one no plan recorded.
    if !state.schema_is_current()? {
        return Err(plan_refusal(
            path,
            "stale",
            format!(
                "{shown} is stale: the state store this run reads was written by an older cfgd \
                 and carries no identity, so it is not the store the plan was derived against \
                 — run `cfgd plan -o json` against this store"
            ),
            serde_json::json!({ "storeId": null, "recordedStoreId": saved.store_id }),
        ));
    }
    // Asked before the serial: a serial read off another store is a number from
    // a different sequence, so comparing it would name an apply that never ran
    // on the store the plan came from. A plan derived with no `state.db` came
    // from an empty store, so the serial alone says whether it still holds.
    let store_id = state.store_id()?;
    let no_store = store_id == cfgd_core::state::MEMORY_STORE_ID;
    match saved.store_id.as_deref() {
        Some(recorded) if recorded == store_id || recorded == cfgd_core::state::MEMORY_STORE_ID => {
        }
        Some(recorded) => {
            let next = if no_store {
                "this machine has no state store yet, so run `cfgd plan -o json` here".to_string()
            } else {
                format!(
                    "this run opened store {store_id}, so it does not describe the machine this \
                     store records — run `cfgd plan -o json` against this store"
                )
            };
            return Err(plan_refusal(
                path,
                "stale",
                format!(
                    "{shown} is stale: it was derived against state store {recorded}, and {next}"
                ),
                serde_json::json!({ "storeId": store_id, "recordedStoreId": recorded }),
            ));
        }
        None => {
            let next = if no_store {
                "this machine has no state store yet, so run `cfgd plan -o json` here".to_string()
            } else {
                format!("this run opened store {store_id}, so run `cfgd plan -o json` again")
            };
            return Err(plan_refusal(
                path,
                "stale",
                format!(
                    "{shown} is stale: it was written before cfgd recorded the state store a \
                     plan was derived against, and {next}"
                ),
                serde_json::json!({ "storeId": store_id, "recordedStoreId": null }),
            ));
        }
    }

    let serial = state.last_apply()?.map_or(0, |a| a.id);
    if serial != saved.serial {
        return Err(plan_refusal(
            path,
            "stale",
            format!(
                "{shown} is stale: apply #{serial} has run since it was written (it recorded \
                 #{recorded}), so it no longer describes this machine — run `cfgd plan -o json` \
                 again",
                recorded = saved.serial
            ),
            serde_json::json!({ "serial": serial, "recordedSerial": saved.serial }),
        ));
    }

    if !saved.config_inputs.unchanged() {
        if let Some(unread) = saved.config_inputs.first_unreadable() {
            let unread_shown = unread.display(); // native-ok: a human-facing error; no key is built from it
            return Err(plan_refusal(
                path,
                "stale",
                format!(
                    "{shown} is stale: {unread_shown} could not be read when it was written, so \
                     cfgd cannot tell whether anything beneath it changed — run `cfgd plan -o \
                     json` again"
                ),
                serde_json::json!({ "changed": unread.display_posix(), "unreadable": true }),
            ));
        }
        let moved_path = saved.config_inputs.first_moved();
        let moved = moved_path.as_ref().map_or_else(
            || "the config".to_string(),
            |p| p.display().to_string(), // native-ok: a human-facing error; no key is built from it
        );
        return Err(plan_refusal(
            path,
            "stale",
            format!(
                "{shown} is stale: {moved} changed since it was written, so it no longer \
                 describes this config — run `cfgd plan -o json` again"
            ),
            serde_json::json!({ "changed": moved_path.as_ref().map(|p| p.display_posix()) }),
        ));
    }

    Ok(LoadedPlan {
        plan: saved.plan,
        context: file.context,
    })
}

/// Put back the two planner inputs a plan FILE cannot carry.
///
/// `ResolvedPackage::manager_declared` and `min_version` are `#[serde(skip)]`
/// — serializing either would move every stored `plan_hash` — so a package read
/// off the wire claims no author-named manager and no floor. Both are read
/// AFTER a plan is built: `Reconciler::package_survives_elision` asks the floor
/// whether the copy the machine holds is new enough, and would elide an
/// outdated one as converged. The resolution that fills them has already run on
/// the replay path, so they are taken from it; the file's copy is not trusted.
///
/// A package the file names and the modules no longer resolve the same way is a
/// REFUSAL. The config-input check above does not cover it:
/// [`cfgd_core::modules::resolve_package`] picks a manager by what this host
/// holds, so a package installed between the plan and the replay moves the
/// `(manager, canonical_name)` key while every recorded input still stats
/// identical. Keeping the file's own `min_version: None` there would let
/// `Reconciler::package_survives_elision` elide an outdated copy as converged,
/// which is the one outcome the floor exists to prevent.
pub(in crate::cli) fn restore_module_planner_inputs(
    plan: &mut reconciler::Plan,
    modules: &[cfgd_core::modules::ResolvedModule],
    path: &std::path::Path,
) -> anyhow::Result<()> {
    let shown = path.display(); // native-ok: a human-facing error; no key is built from it
    for phase in &mut plan.phases {
        for (_, actions) in phase.groups_mut() {
            for action in actions {
                let reconciler::Action::Module(m) = action else {
                    continue;
                };
                let reconciler::ModuleActionKind::InstallPackages { resolved } = &mut m.kind else {
                    continue;
                };
                let Some(module) = modules.iter().find(|r| r.name == m.module_name) else {
                    return Err(plan_refusal(
                        path,
                        "host_moved",
                        format!(
                            "{shown} does not describe this host: it plans packages for module \
                             {module}, which this run's modules no longer resolve — run \
                             `cfgd plan -o json` again",
                            module = m.module_name
                        ),
                        serde_json::json!({ "module": m.module_name }),
                    ));
                };
                for pkg in resolved.iter_mut() {
                    let Some(source) = module.packages.iter().find(|p| {
                        p.manager == pkg.manager && p.canonical_name == pkg.canonical_name
                    }) else {
                        return Err(plan_refusal(
                            path,
                            "host_moved",
                            format!(
                                "{shown} does not describe this host: it plans {manager}:{name} \
                                 for module {module}, which that module no longer resolves that \
                                 way — run `cfgd plan -o json` again",
                                manager = pkg.manager,
                                name = pkg.canonical_name,
                                module = m.module_name
                            ),
                            serde_json::json!({
                                "module": m.module_name,
                                "manager": pkg.manager,
                                "package": pkg.canonical_name,
                            }),
                        ));
                    };
                    pkg.manager_declared = source.manager_declared;
                    pkg.min_version.clone_from(&source.min_version);
                }
            }
        }
    }
    Ok(())
}

/// The manager every `PackageAction` names.
///
/// One or-pattern over all three variants rather than two arms and a
/// fallthrough, so a fourth variant fails to compile here instead of silently
/// escaping `--skip-scripts`.
fn package_manager_name(a: &PackageAction) -> &str {
    match a {
        PackageAction::Install { manager, .. }
        | PackageAction::Uninstall { manager, .. }
        | PackageAction::Skip { manager, .. } => manager,
    }
}

/// Anything `--skip-scripts` must remove, whichever phase it landed in.
///
/// Classifying by action shape rather than by phase is what keeps the gate
/// correct: a module's `manager: script` package plans as package work and
/// applies in the `Packages` phase, so a phase test would run a script the user
/// asked to skip.
fn is_script_work(a: &reconciler::Action) -> bool {
    match a {
        reconciler::Action::Module(reconciler::ModuleAction {
            kind: reconciler::ModuleActionKind::RunScript { .. },
            ..
        }) => true,
        // `any`, not `first`: one manager per action is a `plan_modules`
        // invariant rather than a property of this type, and passing over a
        // script entry because it is not first would run a script
        // `--skip-scripts` excluded.
        reconciler::Action::Module(reconciler::ModuleAction {
            kind: reconciler::ModuleActionKind::InstallPackages { resolved },
            ..
        }) => resolved
            .iter()
            .any(|p| p.manager == cfgd_core::SCRIPT_SENTINEL),
        reconciler::Action::Package(pa) => package_manager_name(pa) == cfgd_core::SCRIPT_SENTINEL,
        reconciler::Action::Script(_) => true,
        _ => false,
    }
}

/// Strip all script-related actions from a plan.
/// Removes PreScripts/PostScripts phases, module-level RunScript actions,
/// and script-based package installs (manager: "script").
pub(in crate::cli) fn strip_scripts_from_plan(plan: &mut reconciler::Plan) {
    plan.phases
        .retain(|p| !matches!(p.name, PhaseName::PreScripts | PhaseName::PostScripts));
    for phase in &mut plan.phases {
        phase.retain_actions(|a| !is_script_work(a));
    }
    // A group made entirely of the filtered-out kind survives the retain above
    // with zero actions, and a phase can lose every group. Drop both here, the
    // same way `Reconciler::plan` drops an action-less phase at construction, so
    // neither reaches display or `-o json`.
    plan.phases.retain(|p| !p.is_empty());
}

/// Pre-filter snapshot of a plan's scope, captured *before* `--skip`/`--only`
/// destructively prune it, so a later zero-action outcome can be reported
/// honestly. Without this, `apply`/`plan` claim "everything is up to date" even
/// when a scoping flag (`--phase`/`--only`/`--skip`/`--skip-scripts`)
/// excluded real, pending work — telling the user the system is in sync when it
/// is not. `--module` is not one of these: it resolves atomically (an
/// unresolvable name is a propagated error, not a scope reduction), so a
/// `--module`-scoped plan that ends up empty genuinely has nothing pending
/// for that module.
pub(in crate::cli) struct ScopeReport {
    /// Any scoping flag that can narrow the plan to a subset was set.
    pub filter_active: bool,
    /// Total actions the plan held before `--skip`/`--only` pruning.
    pub unfiltered_total: usize,
    /// Display names of the phases that held actions before pruning.
    pub phases_with_work: Vec<String>,
    /// At least one `--skip`/`--only` token matched zero actions
    /// ([`TokenHits::misses`], set by `filter_plan` after it runs). A plan
    /// that ends up empty for THIS reason is not "up to date" — a filter
    /// token that never resolved anything is not evidence the machine
    /// converged, so this must override the `unfiltered_total == 0` shortcut
    /// below even when the profile itself had nothing else pending.
    pub filter_miss: bool,
}

impl ScopeReport {
    pub(in crate::cli) fn capture(plan: &reconciler::Plan, filter_active: bool) -> Self {
        Self {
            filter_active,
            unfiltered_total: plan.total_actions(),
            phases_with_work: plan
                .phases
                .iter()
                .filter(|p| !p.is_empty())
                .map(|p| p.name.display_name().to_string())
                .collect(),
            filter_miss: false,
        }
    }
}

/// Emit the message for a plan that ended up with no in-scope actions.
///
/// Distinguishes a system that is genuinely in sync (`Ok` — "nothing to do")
/// from one where a scoping flag excluded pending work (`Warn` — the system was
/// *not* reconciled). Shared by both `apply` and `plan`/dry-run so the two
/// surfaces never diverge.
///
/// `pending_decisions` counts what a withheld-decision block above this line
/// just listed; the in-sync verdict is [`nothing_to_do_verdict`]'s to word.
pub(in crate::cli) fn report_no_in_scope_actions(
    printer: &Printer,
    scope: &ScopeReport,
    pending_decisions: usize,
) {
    if !scope.filter_active || (scope.unfiltered_total == 0 && !scope.filter_miss) {
        let (role, verdict) = nothing_to_do_verdict(pending_decisions);
        printer.status_simple(role, verdict);
        return;
    }
    printer
        .status(Role::Warn, "No actions in scope")
        .detail(format!(
            "the active filter excluded all {} planned; the system was not reconciled",
            cfgd_core::pluralize(scope.unfiltered_total, "action")
        ));
    if !scope.phases_with_work.is_empty() {
        printer.hint(format!(
            "Actions exist in {}: {} — run `cfgd plan` without the filter to preview them",
            cfgd_core::plural_noun(scope.phases_with_work.len(), "phase"),
            scope.phases_with_work.join(", ")
        ));
    }
}

/// The one line that closes a preview: the planned count, or — when the plan
/// holds no in-scope work — the verdict [`report_no_in_scope_actions`] chooses.
///
/// `scope` is `None` for the surfaces that expose no scoping flag at all
/// (`cfgd init --apply`, `cfgd module create --apply`), where no filter can
/// have excluded anything; taking that arm directly says so, where a
/// `ScopeReport` built solely to land on it would not.
pub(in crate::cli) fn report_plan_verdict(
    printer: &Printer,
    total_actions: usize,
    scope: Option<&ScopeReport>,
    pending_decisions: usize,
    preview: &crate::cli::PreviewScope<'_>,
) {
    if total_actions > 0 {
        printer.status_simple(
            Role::Info,
            format!("{} planned", cfgd_core::pluralize(total_actions, "action")),
        );
        // The reader has just read the changes, so the preview closes on the
        // command that performs them — scoped as this preview was, or a bare
        // `cfgd apply` would perform work it never showed. Every other verdict
        // surface in the CLI already names its verb; this arm was the one that
        // ended on a count.
        printer.hint(crate::cli::perform_preview_hint(preview));
        return;
    }
    match scope {
        Some(scope) => report_no_in_scope_actions(printer, scope, pending_decisions),
        None => {
            let (role, verdict) = nothing_to_do_verdict(pending_decisions);
            printer.status_simple(role, verdict);
        }
    }
}

/// Bundles `display_plan_preview`'s non-core arguments (everything but the
/// plan/printer/state it acts on) so the call stays under clippy's
/// too-many-arguments budget as fields accrue.
///
/// Passed by value because `saved_plan` owns the recorded action graph, which
/// the payload builder takes whole; copying it to hand it over would double a
/// plan-sized JSON value for nothing.
pub(in crate::cli) struct PlanPreviewArgs<'a> {
    pub context: &'a str,
    /// How this preview was scoped, for the verdict's next step. A bare
    /// `cfgd apply` offered after a filtered preview performs work the reader
    /// was never shown.
    pub preview: crate::cli::PreviewScope<'a>,
    pub phase_filter: Option<&'a PhaseFilter>,
    pub dry_run_fm: Option<&'a CfgdFileManager>,
    pub scope: &'a ScopeReport,
    pub pending_backups: &'a [String],
    /// The decisions this preview's plan was pruned with. The same value the
    /// run carries, so the block naming what is missing and the payload keys
    /// reporting it cannot describe different sets.
    pub withheld: &'a reconciler::WithheldDecisions,
    /// The approval contract this run recorded, or `None` where its scope
    /// makes it unreplayable. Decided by the caller, which is the only place
    /// the run's own filters are known.
    pub saved_plan: Option<SavedPlan>,
}

/// Name the backups an apply takes before its first phase, above the preview of
/// those phases. They are not plan actions, so the plan's tree never holds one.
pub(in crate::cli) fn preview_backups(names: &[String], printer: &Printer) {
    if names.is_empty() {
        return;
    }
    let section = printer.section_phase(&PhaseLabel::new("Backups (run on apply)"));
    for name in names {
        section.status_simple(Role::Info, name);
    }
}

pub(in crate::cli) fn display_plan_preview(
    run: &reconciler::ApplyRun<'_>,
    plan: &reconciler::Plan,
    printer: &Printer,
    args: PlanPreviewArgs<'_>,
) {
    let PlanPreviewArgs {
        context,
        phase_filter,
        dry_run_fm,
        scope,
        pending_backups,
        withheld,
        preview,
        saved_plan,
    } = args;

    // The run's own rows and warnings, before anything this command adds: the
    // header is what states the scope every block below is read against, and
    // it is also what names the decisions the plan was pruned with.
    run.header(printer);

    // Build structured output
    let plan_output = build_plan_output(
        plan,
        context,
        phase_filter,
        pending_backups,
        withheld,
        run.sources(),
        saved_plan,
    );

    // Structured-output routing: when -o yaml/json/etc., emit the plan as the
    // doc's data payload and skip the human render.
    if printer.is_structured() {
        printer.emit(Doc::new().with_data(&plan_output));
        return;
    }

    // Table mode display
    preview_backups(pending_backups, printer);
    run.preview(printer);

    // Show diffs for file updates
    if let Some(fm) = dry_run_fm {
        for phase_item in &plan.phases {
            if phase_item.name != PhaseName::Files {
                continue;
            }
            for action in phase_item.actions() {
                if let reconciler::Action::File(FileAction::Update {
                    source,
                    target,
                    patch,
                    ..
                }) = action
                    && let Ok(target_content) = std::fs::read_to_string(target)
                {
                    // A `Patch` action has no source file: its preview is the
                    // target against what re-running the merge would produce.
                    let source_content = if let Some(spec) = patch {
                        match fm.evaluate_spec(spec, target, reconciler::ReconcileContext::Apply) {
                            Ok(outcome) => outcome.patched,
                            Err(e) => {
                                printer
                                    .status(
                                        Role::Warn,
                                        format!(
                                            "Cannot preview {}",
                                            cfgd_core::fold_home_in_text(&target.display_posix())
                                        ),
                                    )
                                    .detail(cfgd_core::output::collapse_to_subject_line(e));
                                continue;
                            }
                        }
                    } else {
                        let whole = if crate::files::is_tera_template(source) {
                            fm.render_template_for_display(source).ok()
                        } else {
                            std::fs::read_to_string(source).ok()
                        };
                        fm.with_line(target, &whole.unwrap_or_default())
                    };
                    printer
                        .section(cfgd_core::fold_home_in_text(&target.display_posix()))
                        .diff(&target_content, &source_content);
                }
            }
        }
    }

    report_plan_verdict(
        printer,
        plan_output.total_actions,
        Some(scope),
        withheld.pending.len(),
        &preview,
    );
    // The sections naming the withheld items are up under the header; the
    // instruction for answering them closes the preview, left-aligned like
    // every other closing hint.
    run.render_withheld_hints(printer);
}

// --- Plan filtering for --skip and --only ---

/// Compute the dot-notation resource path for an action.
/// Returns the phase-level prefix and the action-specific path components.
///
/// Examples:
///   PackageAction::Install { manager: "brew", packages: ["ripgrep"] } → "packages.brew"
///   SystemAction::SetValue { configurator: "sysctl", key: "net.ipv4.ip_forward" }
///     → "system.sysctl.net.ipv4.ip_forward"
///   FileAction::Create { target: "/etc/foo" } → "files./etc/foo"
///   SecretAction::Resolve { provider: "1password" } → "secrets.1password"
///   ScriptAction::Run { path: "scripts/setup.sh" } → "scripts.scripts/setup.sh"
pub(in crate::cli) fn action_path(phase: &PhaseName, action: &reconciler::Action) -> String {
    let prefix = phase.as_str();
    match action {
        reconciler::Action::Package(pa) => {
            let manager = match pa {
                PackageAction::Install { manager, .. } => manager,
                PackageAction::Uninstall { manager, .. } => manager,
                PackageAction::Skip { manager, .. } => manager,
            };
            format!("{}.{}", prefix, manager)
        }
        reconciler::Action::System(sa) => match sa {
            reconciler::SystemAction::SetValue {
                configurator, key, ..
            } => format!("{}.{}.{}", prefix, configurator, key),
            reconciler::SystemAction::Skip { configurator, .. }
            | reconciler::SystemAction::ConfigureAfterInstall { configurator, .. } => {
                format!("{}.{}", prefix, configurator)
            }
        },
        reconciler::Action::File(fa) => {
            let target = match fa {
                FileAction::Create { target, .. } => target,
                FileAction::Update { target, .. } => target,
                FileAction::Delete { target, .. } => target,
                FileAction::SetPermissions { target, .. } => target,
                FileAction::Skip { target, .. } => target,
            };
            format!("{}:{}", prefix, cfgd_core::to_posix_string(target))
        }
        reconciler::Action::Secret(sa) => match sa {
            SecretAction::Decrypt { target, .. } => {
                format!("{}:{}", prefix, cfgd_core::to_posix_string(target))
            }
            SecretAction::Resolve {
                provider,
                reference,
                ..
            } => format!("{}.{}.{}", prefix, provider, reference),
            SecretAction::ResolveEnv {
                provider,
                reference,
                envs,
                ..
            } => format!("{}.{}.{}:[{}]", prefix, provider, reference, envs.join(",")),
            SecretAction::Skip { source, .. } => {
                format!("{}.{}", prefix, source)
            }
        },
        reconciler::Action::Script(sa) => match sa {
            reconciler::ScriptAction::Run { entry, .. } => {
                format!("{}:{}", prefix, entry.run_str())
            }
        },
        reconciler::Action::Module(ma) => {
            // The owner gets its own segment: without it a module named `brew`
            // and the brew manager would share `packages.brew`.
            format!(
                "{}.{}:{}",
                prefix,
                reconciler::OwnerKind::Module.as_str(),
                ma.module_name
            )
        }
        reconciler::Action::Env(ea) => match ea {
            reconciler::EnvAction::WriteEnvFile { path, .. }
            | reconciler::EnvAction::RefuseEnvFile { path, .. } => {
                format!("{}:{}", prefix, cfgd_core::to_posix_string(path))
            }
            reconciler::EnvAction::InjectSourceLine { rc_path, .. } => {
                format!("{}:{}", prefix, cfgd_core::to_posix_string(rc_path))
            }
            reconciler::EnvAction::RefreshLiveSession { .. } => {
                format!("{}:live-session", prefix)
            }
        },
        // `ManagerAction::filter_subject`, so `--skip bootstrap.brew`
        // reaches brew's provision and `--skip bootstrap.curl` its
        // prerequisite — keyed on the TOOL, not the installer, in agreement
        // with `reconciler::action_matches_phase_filter`'s `--phase` matcher.
        // A sub-manager is already folded onto its family's node at plan
        // time, so the family name is what a pattern has to name.
        reconciler::Action::Manager(ma) => format!("{}.{}", prefix, ma.filter_subject()),
    }
}

/// The owner token a phase-qualified group alias (`bootstrap.managers`,
/// `bootstrap.env`, `bootstrap.shell`, `bootstrap.session`) resolves to, if `pattern`
/// spells one — the alternate grammar for the `kind:name` owner-token check
/// `pattern_matches_action` already understands directly.
///
/// Boundary-checked against `action_path`'s own phase segment (everything
/// before its first `.`/`:`), so `foo.env` cannot alias `cfgd:env` for an
/// action that did not actually land in phase `foo` — the phase name is part
/// of what the user selected, not just the group.
fn phase_qualified_group_owner_token(pattern: &str, action_path: &str) -> Option<String> {
    let (phase, group) = pattern.split_once('.')?;
    if !reconciler::CFGD_GROUP_ORDER.contains(&group) {
        return None;
    }
    let phase_end = action_path.find(['.', ':'])?;
    if &action_path[..phase_end] != phase {
        return None;
    }
    Some(reconciler::Owner::cfgd(group).token())
}

/// Check if a pattern matches an action path.
/// A pattern is a prefix match: "packages.brew" matches "packages.brew.ripgrep".
/// For file/script paths using `:`, "files:" matches all files.
pub(in crate::cli) fn pattern_matches(pattern: &str, action_path: &str) -> bool {
    if action_path == pattern {
        return true;
    }
    // "packages" matches "packages.brew.ripgrep"
    // "packages.brew" matches "packages.brew.ripgrep"
    if action_path.starts_with(pattern) && action_path[pattern.len()..].starts_with(['.', ':']) {
        return true;
    }
    // "packages" should also match "packages:..." (colon-separated paths)
    false
}

/// Does `pattern` select this action? `owner` is the enclosing group's.
///
/// The four rules are ordered; none but the last is total, and the last
/// (`pattern_matches`) is the fallback every earlier rule that declines to
/// match falls through to. Rule 1 cannot shadow rule 3 because every
/// `action_path` begins with a `PhaseName::as_str()` and none of those is an
/// `OwnerKind` token; rule 2 cannot shadow it either, because after the
/// kind-phase routing the only paths starting with `modules.` are the
/// platform-gated skips rule 2 selects anyway. Rule 4 (the phase-qualified
/// group alias, `bootstrap.managers`/`.env`/`.shell`/`.session`) falls through
/// rather than returning `false` on a miss, so a pattern that only
/// COINCIDENTALLY looks like a group alias (a system configurator that
/// happens to be named `env`) still gets the literal match it would have
/// gotten without this rule existing.
pub(in crate::cli) fn pattern_matches_action(
    pattern: &str,
    owner: &reconciler::Owner,
    action_path: &str,
) -> bool {
    if let Some((kind, _name)) = cfgd_core::output::split_owner_token(pattern)
        && reconciler::OwnerKind::from_token(kind).is_some()
    {
        return owner.token() == pattern;
    }
    if pattern == LEGACY_MODULE_PATTERN {
        return owner.kind == reconciler::OwnerKind::Module;
    }
    if let Some(name) = pattern.strip_prefix(LEGACY_MODULE_PREFIX) {
        return owner.kind == reconciler::OwnerKind::Module && owner.name == name;
    }
    if let Some(token) = phase_qualified_group_owner_token(pattern, action_path)
        && owner.token() == token
    {
        return true;
    }
    pattern_matches(pattern, action_path)
}

/// The pre-routing spelling of "every module", kept working for one grammar
/// generation and announced as deprecated when it is used.
const LEGACY_MODULE_PATTERN: &str = "modules";
const LEGACY_MODULE_PREFIX: &str = "modules.";

/// The retired spellings of the [`PhaseName::Bootstrap`] phase, each with the
/// reason a run that names it is given — the ONE wording of each, read by both
/// deprecation sites (`--phase` in `cli::resolve_phase_filter`, `--skip`/`--only`
/// in [`normalize_legacy_phase_patterns`]), so a token cannot be explained two
/// ways depending on which flag carried it.
///
/// A reason completes "`<flag> <token>` is deprecated: " and is followed by the
/// sentence naming the replacement, so it carries no leading capital and no
/// trailing period.
pub(crate) const LEGACY_PHASE_TOKENS: &[(&str, &str)] = &[
    (
        "env",
        "that phase now provisions package managers as well as writing the env file",
    ),
    ("prerequisites", "the phase is named `bootstrap`"),
];

/// The reason [`LEGACY_PHASE_TOKENS`] gives for `token`, or `None` when the
/// token is a current spelling.
pub(crate) fn legacy_phase_reason(token: &str) -> Option<&'static str> {
    LEGACY_PHASE_TOKENS
        .iter()
        .find(|(legacy, _)| *legacy == token)
        .map(|(_, reason)| *reason)
}

/// `pattern` with a leading legacy phase segment rewritten to the phase's
/// current name, plus the reason that spelling earns, or `None` when it opens
/// with anything else.
///
/// A path's phase segment ends at the first `.` (`env.something`) or `:`
/// (`env:/home/you/.bashrc`), so the whole grammar is covered by finding
/// either. An owner token (`cfgd:env`) opens with its kind and is untouched.
fn legacy_phase_pattern_rewritten(pattern: &str) -> Option<(String, &'static str)> {
    let end = pattern.find(['.', ':']).unwrap_or(pattern.len());
    legacy_phase_reason(&pattern[..end]).map(|reason| {
        (
            format!("{}{}", PhaseName::Bootstrap.as_str(), &pattern[end..]),
            reason,
        )
    })
}

/// The CURRENT spelling of `pattern`: a retired phase segment rewritten to the
/// phase's current name, a retired `modules.<name>` rewritten to `module:<name>`,
/// anything else unchanged.
///
/// What a hint re-stating the flags a run was given composes with, so the
/// command it hands back re-parses without earning the deprecation the run it
/// describes already printed.
///
/// Bare [`LEGACY_MODULE_PATTERN`] is the one retired pattern with no current
/// spelling to rewrite to: it names every module in every phase, a selection no
/// single pattern of the routed grammar makes, so it passes through and keeps
/// its deprecation.
pub(in crate::cli) fn current_pattern_spelling(pattern: &str) -> String {
    if let Some((rewritten, _)) = legacy_phase_pattern_rewritten(pattern) {
        return rewritten;
    }
    if let Some(name) = pattern.strip_prefix(LEGACY_MODULE_PREFIX) {
        return format!("module:{name}");
    }
    pattern.to_string()
}

/// Rewrite every legacy phase segment to the phase's current name, announcing
/// each distinct pattern once.
///
/// Left alone, such a pattern would stop matching the moment the phase was
/// renamed — silently, since a pattern that selects nothing is indistinguishable
/// from one whose work is absent, and a run meaning to SKIP the env writes would
/// perform them.
fn normalize_legacy_phase_patterns(
    printer: &Printer,
    flag: &str,
    patterns: &[String],
) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::with_capacity(patterns.len());
    for pattern in patterns {
        let Some((rewritten, reason)) = legacy_phase_pattern_rewritten(pattern) else {
            out.push(pattern.clone());
            continue;
        };
        if !seen.contains(pattern) {
            seen.push(pattern.clone());
            printer.deprecation(format!(
                "`{flag} {pattern}` is deprecated: {reason}. Use `{flag} {rewritten}`."
            ));
        }
        out.push(rewritten);
    }
    out
}

fn is_legacy_module_pattern(pattern: &str) -> bool {
    pattern == LEGACY_MODULE_PATTERN || pattern.starts_with(LEGACY_MODULE_PREFIX)
}

/// One-line deprecation for each distinct legacy `modules[.name]` pattern the
/// run was given.
///
/// Per distinct pattern rather than once per run: a run passing two of them
/// would otherwise be told about one and keep the other until it breaks.
fn warn_legacy_module_patterns(printer: &Printer, skip: &[String], only: &[String]) {
    let mut seen: Vec<&str> = Vec::new();
    for (flag, pattern) in skip
        .iter()
        .map(|p| ("--skip", p))
        .chain(only.iter().map(|p| ("--only", p)))
    {
        if !is_legacy_module_pattern(pattern) || seen.contains(&pattern.as_str()) {
            continue;
        }
        seen.push(pattern);
        let replacement = if pattern.starts_with(LEGACY_MODULE_PREFIX) {
            // The routed spelling comes from the one composer, so the pattern
            // this line tells the reader to use is the pattern a hint restating
            // their own flags would hand them.
            let routed = current_pattern_spelling(pattern);
            format!("Use `{flag} {routed}` (all phases) or `{flag} files.{routed}`.")
        } else {
            format!("Use `{flag} module:<name>` to select one module.")
        };
        printer.deprecation(format!(
            "`{flag} {pattern}` is deprecated: module work now applies in the phase whose kind it is. {replacement}"
        ));
    }
}

/// The classification, the plan sweep and the settled-policy vocabulary all
/// live in the reconciler: the daemon reconciles the same plans against the
/// same machine and must reach them too. What stays here is the half core
/// cannot have — the flag, and the prompt that answers it.
use cfgd_core::reconciler::ResolvedConflict;

/// Resolve the run's `--on-conflict` request into the policy every target gets,
/// or `None` when each target must be asked about individually.
///
/// `--yes` means "do not stop to ask", never "discard my file", so the skipped
/// question lands on the safe policy rather than on the destructive one. Every
/// other policy is explicit and passes through. A run that WOULD ask but has
/// nobody to ask is settled one target at a time by
/// [`prompt_conflict_policy`], which lands on the same policy.
pub(in crate::cli) fn resolve_conflict_policy(
    requested: OnConflict,
    auto_yes: bool,
) -> Option<ResolvedConflict> {
    match requested {
        OnConflict::Ask if auto_yes => Some(ResolvedConflict::Backup),
        OnConflict::Ask => None,
        OnConflict::Backup => Some(ResolvedConflict::Backup),
        OnConflict::Overwrite => Some(ResolvedConflict::Overwrite),
        OnConflict::Skip => Some(ResolvedConflict::Skip),
        OnConflict::Fail => Some(ResolvedConflict::Fail),
    }
}

/// The prompt options, in policy order; index-matched to [`PROMPT_POLICIES`].
fn conflict_prompt_options() -> Vec<String> {
    vec![
        format!("Backup (copy to <target>{CFGD_BACKUP_SUFFIX}, then overwrite)"),
        "Overwrite (replace it, keeping no copy)".to_string(),
        "Skip (leave the file untouched)".to_string(),
        "Abort (stop the apply without touching the file)".to_string(),
    ]
}

/// The policy each [`conflict_prompt_options`] entry selects, same order.
///
/// Every `--on-conflict` value with an outcome appears here: the interactive
/// user chooses from the same vocabulary the flag offers, so nothing is
/// reachable only by re-running with a flag.
const PROMPT_POLICIES: [ResolvedConflict; 4] = [
    ResolvedConflict::Backup,
    ResolvedConflict::Overwrite,
    ResolvedConflict::Skip,
    ResolvedConflict::Fail,
];

/// Settle every unmanaged file target in the plan under `--on-conflict`, and
/// report the ones whose settled policy is `Backup`.
#[allow(clippy::too_many_arguments)]
pub(in crate::cli) fn handle_unmanaged_file_targets(
    plan: &mut reconciler::Plan,
    config_dir: &Path,
    module_cache: &Path,
    state: &StateStore,
    printer: &Printer,
    auto_yes: bool,
    requested: OnConflict,
    strategies: &cfgd_core::effective::FileStrategies,
) -> anyhow::Result<HashSet<PathBuf>> {
    let policy = resolve_conflict_policy(requested, auto_yes);
    // A copy loses nothing, so a run that asks about files cfgd never wrote takes
    // one of its own file without asking.
    let copy_unrecorded = matches!(policy, None | Some(ResolvedConflict::Backup));
    let options = conflict_prompt_options();
    let mut resolve = |target: &Path, module: Option<&str>| match policy {
        Some(settled) => Ok(settled),
        None => prompt_conflict_policy(target, module, printer, &options),
    };
    // A settled policy answers every conflict without asking, so the sweep is a
    // silent read of every declared target and source — narrated, because it is
    // seconds of hashing between the plan and the header. An UNSETTLED one
    // prompts per file, which is its own live indicator and cannot share the
    // terminal with an animated bar.
    let backups = match policy {
        Some(_) => printer.narrate("Planning", |sp| {
            reconciler::sweep_unmanaged_file_targets(
                plan,
                config_dir,
                module_cache,
                state,
                printer,
                strategies,
                Some(sp),
                copy_unrecorded,
                &mut resolve,
            )
        }),
        None => reconciler::sweep_unmanaged_file_targets(
            plan,
            config_dir,
            module_cache,
            state,
            printer,
            strategies,
            None,
            copy_unrecorded,
            &mut resolve,
        ),
    }?;
    Ok(backups)
}

/// Ask the user how to handle one unmanaged file target.
///
/// Two failures to read an answer are not the same event and must not resolve
/// the same way. A prompt that cannot be REACHED — no tty, structured output —
/// answers `Backup`, matching what [`resolve_conflict_policy`] would have
/// chosen had the run known in advance there was nobody to ask. A prompt the
/// user INTERRUPTED (Ctrl-C) or cancelled (Esc) is an answer: stop. Landing
/// that on a policy would carry out, file by file, the work they interrupted to
/// prevent, and interrupting again would only be read the same way.
fn prompt_conflict_policy(
    target: &Path,
    module_name: Option<&str>,
    printer: &Printer,
    options: &[String],
) -> Result<ResolvedConflict, cfgd_core::errors::FileError> {
    let subject = match module_name {
        Some(m) => format!(
            "Module '{}': target exists as unmanaged file: {}",
            m,
            cfgd_core::fold_home_in_text(&target.display_posix())
        ),
        None => format!(
            "Target exists as unmanaged file: {}",
            cfgd_core::fold_home_in_text(&target.display_posix())
        ),
    };
    printer.status_simple(Role::Warn, subject);
    match printer.prompt_select("How should cfgd handle this file?", options) {
        Ok(choice) => Ok(options
            .iter()
            .position(|o| o == choice)
            .and_then(|idx| PROMPT_POLICIES.get(idx).copied())
            .unwrap_or(ResolvedConflict::Backup)),
        Err(e) => settle_prompt_failure(e, target),
    }
}

/// Turn a failure to READ an answer into either an abort or the safe policy.
///
/// Split out from [`prompt_conflict_policy`] so every way a prompt can fail is
/// classified by one test: a Ctrl-C read as "nobody to ask" carries on doing the
/// work it was pressed to stop.
fn settle_prompt_failure(
    err: inquire::InquireError,
    target: &Path,
) -> Result<ResolvedConflict, cfgd_core::errors::FileError> {
    match err {
        inquire::InquireError::OperationInterrupted | inquire::InquireError::OperationCanceled => {
            Err(cfgd_core::errors::FileError::AdoptionPromptInterrupted {
                path: target.to_path_buf(),
            })
        }
        _ => Ok(ResolvedConflict::Backup),
    }
}

/// Apply --skip and --only filters to a plan, modifying it in place.
///
/// Also emits the diagnostics that only filtering can produce: the
/// deprecation for a legacy `modules[.name]` pattern, the stranded-install
/// warning for a filter that removed a package manager's bootstrap without
/// removing the installs that need it, and the SSOT zero-match accounting —
/// a warning for every `--skip`/`--only` token that matched zero actions. All
/// three live here so no call site can forget one, and no command hand-rolls
/// a second "matched nothing" message of its own (see `warn_zero_match_tokens`).
///
/// Returns whether any token matched zero actions, so the caller's
/// [`ScopeReport`] can refuse `MSG_NOTHING_TO_DO` on the strength of a filter
/// that never matched anything rather than a machine that is actually in
/// sync.
pub(in crate::cli) fn filter_plan(
    plan: &mut reconciler::Plan,
    skip: &[String],
    only: &[String],
    phase_filter: Option<&reconciler::PhaseFilter>,
    printer: &Printer,
    registry: &ProviderRegistry,
    known_modules: &HashSet<String>,
) -> bool {
    // Every selector the user supplied is materialised into the plan HERE, so
    // one pass owns the whole question of what this run will do. `--phase` is
    // resolved as a predicate downstream, which cannot split a node — and a
    // batched provision is exactly the node a manager-name selector must
    // split, or `--phase bootstrap.pipx` provisions npm as well.
    if let Some(reconciler::PhaseFilter::Selector(phase, selector)) = phase_filter {
        reconciler::restrict_provision_batches(plan, phase, selector);
    }
    if skip.is_empty() && only.is_empty() {
        reconciler::withhold_orphaned_prerequisites(plan, phase_filter);
        return false;
    }
    warn_legacy_module_patterns(printer, skip, only);
    let skip = &normalize_legacy_phase_patterns(printer, "--skip", skip);
    let only = &normalize_legacy_phase_patterns(printer, "--only", only);

    // Owner tokens present before any pruning — the "did you mean one of
    // these" hint a zero-match token gets must describe what this run's plan
    // actually held, not what survives the very filter it failed to match.
    let owners_present: Vec<String> = {
        let mut tokens: Vec<String> = plan
            .phases
            .iter()
            .flat_map(|p| p.owned_actions())
            .map(|(owner, _)| owner.token())
            .collect();
        tokens.sort();
        tokens.dedup();
        tokens
    };

    let mut skip_hits = TokenHits::new(skip);
    let mut only_hits = TokenHits::new(only);

    let mut removals = BootstrapRemovals::default();
    for phase in &mut plan.phases {
        let phase_name = phase.name.clone();
        for (owner, actions) in phase.groups_mut() {
            let mut filtered_actions = Vec::new();

            for action in std::mem::take(actions) {
                // Package install/uninstall actions need per-package granularity
                if let reconciler::Action::Package(ref pa) = action {
                    match pa {
                        PackageAction::Install {
                            manager,
                            packages,
                            origin,
                        } => {
                            let kept = filter_package_list(
                                phase_name.as_str(),
                                owner,
                                manager,
                                packages,
                                skip,
                                only,
                                &mut skip_hits,
                                &mut only_hits,
                            );
                            if !kept.is_empty() {
                                filtered_actions.push(reconciler::Action::Package(
                                    PackageAction::Install {
                                        manager: manager.clone(),
                                        packages: kept,
                                        origin: origin.clone(),
                                    },
                                ));
                            }
                            continue;
                        }
                        PackageAction::Uninstall {
                            manager,
                            packages,
                            origin,
                        } => {
                            let kept = filter_package_list(
                                phase_name.as_str(),
                                owner,
                                manager,
                                packages,
                                skip,
                                only,
                                &mut skip_hits,
                                &mut only_hits,
                            );
                            if !kept.is_empty() {
                                filtered_actions.push(reconciler::Action::Package(
                                    PackageAction::Uninstall {
                                        manager: manager.clone(),
                                        packages: kept,
                                        origin: origin.clone(),
                                    },
                                ));
                            }
                            continue;
                        }
                        _ => {}
                    }
                }

                // A provision node needs per-MANAGER granularity for the same
                // reason an install needs per-package: one node can carry a
                // batch of managers, and a pattern naming one of them must
                // take that one out rather than the whole `apt-get install`.
                // A solo provision runs the same path, so there is one rule
                // for both and no shape where they can disagree.
                if let reconciler::Action::Manager(
                    ma @ reconciler::ManagerAction::Provision { .. },
                ) = &action
                {
                    let mut kept: Vec<String> = Vec::new();
                    for member in ma.provisioned_managers() {
                        let path = format!("{}.{}", phase_name.as_str(), member);
                        let matching_skips: Vec<&String> = skip
                            .iter()
                            .filter(|s| pattern_matches_action(s, owner, &path))
                            .collect();
                        for s in &matching_skips {
                            skip_hits.record(s);
                        }
                        let matching_onlys: Vec<&String> = only
                            .iter()
                            .filter(|o| {
                                pattern_matches_action(o, owner, &path) || pattern_matches(&path, o)
                            })
                            .collect();
                        for o in &matching_onlys {
                            only_hits.record(o);
                        }
                        let passes_only = only.is_empty() || !matching_onlys.is_empty();
                        if matching_skips.is_empty() && passes_only {
                            kept.push(member.to_string());
                        } else {
                            // Filtered away, a provision strands the installs
                            // that needed the manager.
                            removals.record(member, matching_skips.first().map(|s| s.as_str()));
                        }
                    }
                    if let Some((first, rest)) = kept.split_first()
                        && let Some(node) = ma.provision_led_by(first, rest.to_vec())
                    {
                        filtered_actions.push(reconciler::Action::Manager(node));
                    }
                    continue;
                }

                // Non-package actions: action-level filtering
                let path = action_path(&phase_name, &action);
                let matching_skips: Vec<&String> = skip
                    .iter()
                    .filter(|s| pattern_matches_action(s, owner, &path))
                    .collect();
                for s in &matching_skips {
                    skip_hits.record(s);
                }
                let matching_onlys: Vec<&String> = only
                    .iter()
                    .filter(|o| {
                        pattern_matches_action(o, owner, &path) || pattern_matches(&path, o)
                    })
                    .collect();
                for o in &matching_onlys {
                    only_hits.record(o);
                }
                let passes_only = only.is_empty() || !matching_onlys.is_empty();

                if matching_skips.is_empty() && passes_only {
                    filtered_actions.push(action);
                }
            }

            *actions = filtered_actions;
        }
        phase.prune_empty_groups();
    }

    // A `--skip`/`--only` pattern can empty a group without touching its
    // siblings, and can empty a phase outright, so both must be re-checked here
    // rather than assumed empty-safe from `Reconciler::plan` alone.
    plan.phases.retain(|p| !p.is_empty());

    // Skipping a PACKAGE that was a manager's last surviving consumer leaves
    // that manager's Provision/RefreshIndex nodes with nothing left to serve —
    // silently prune them (the machine's own bookkeeping), distinct from
    // skipping the manager ITSELF, which strands its consumers and earns the
    // alert below.
    //
    // Skip-direction only: `--only` is explicit selection, and a node the
    // user named directly is its own justification. `--only
    // bootstrap.managers` (the docs' own recovery command) keeps every
    // manager node and nothing else — running the consumer-prune against
    // that plan would see zero surviving package installs (`--only` dropped
    // them all) and delete every manager node it just kept, which is not a
    // prune, it is undoing the selection.
    if only.is_empty() {
        reconciler::prune_to_surviving_consumers(plan, registry);
        plan.phases.retain(|p| !p.is_empty());
    }

    warn_stranded_installs(plan, printer, registry, &removals);

    let skip_missed =
        warn_zero_match_tokens(plan, "skip", &skip_hits, &owners_present, known_modules);
    let only_missed =
        warn_zero_match_tokens(plan, "only", &only_hits, &owners_present, known_modules);
    // Last, on both exits: the mark answers "will this run deliver the tool",
    // which only a plan every selector has already been resolved against can
    // say.
    reconciler::withhold_orphaned_prerequisites(plan, phase_filter);
    skip_missed || only_missed
}

/// Per-token match accounting for one `filter_plan` run's `--skip`/`--only`
/// tokens — the SSOT every selector/filter surface in the CLI that can
/// select zero of something routes through (directly, for `--skip`/`--only`;
/// by the same shape, for a command's own miss check) rather than hand-rolling
/// a second "matched nothing" message. Every supplied token starts at zero, so
/// a token shadowed entirely by an earlier one is still reported as a miss —
/// silence is never mistaken for coverage.
pub(in crate::cli) struct TokenHits {
    counts: std::collections::HashMap<String, usize>,
    order: Vec<String>,
}

impl TokenHits {
    pub(in crate::cli) fn new(tokens: &[String]) -> Self {
        let mut counts = std::collections::HashMap::new();
        let mut order = Vec::new();
        for t in tokens {
            if !counts.contains_key(t) {
                order.push(t.clone());
            }
            counts.entry(t.clone()).or_insert(0);
        }
        Self { counts, order }
    }

    pub(in crate::cli) fn record(&mut self, token: &str) {
        if let Some(c) = self.counts.get_mut(token) {
            *c += 1;
        }
    }

    /// Distinct supplied tokens that matched zero actions, in the order they
    /// were first supplied.
    pub(in crate::cli) fn misses(&self) -> Vec<&str> {
        self.order
            .iter()
            .filter(|t| self.counts.get(t.as_str()).copied().unwrap_or(0) == 0)
            .map(String::as_str)
            .collect()
    }
}

/// Every module name cfgd already knows about — declared locally in
/// `modules/`, or recorded in the source lockfile — read from disk ONCE by
/// the caller before filtering starts. `filter_plan` previously took
/// `config_dir` itself and re-read both the module tree and the lockfile
/// inside `module_known_but_unresolved`, once per zero-match token, putting
/// filesystem I/O behind a `&Path` threaded through every filter call site
/// (~30 of them in tests alone) purely so this one hint could ask a question
/// only it needed answered. A load failure (no `modules/`
/// directory, no lockfile) contributes nothing rather than erroring — the
/// hint degrades to "unknown", the same as it always did.
pub(in crate::cli) fn known_module_names(config_dir: &Path) -> HashSet<String> {
    let mut known = HashSet::new();
    if let Ok(local) = modules::declared_module_dirs(config_dir) {
        known.extend(local.into_keys());
    }
    if let Ok(lockfile) = modules::load_lockfile(config_dir) {
        known.extend(lockfile.modules.into_iter().map(|entry| entry.name));
    }
    known
}

/// Is `name` a module cfgd already knows about (declared locally, or a remote
/// module recorded in the lockfile), per the set [`known_module_names`]
/// already read once for this run. Distinguishes a genuinely unknown module
/// name (a typo) from a real module that simply is not part of THIS run's
/// graph, which gets a more actionable hint (`--module <name>`) than the
/// generic owner-token list. Pure lookup — no I/O — so it can be called once
/// per zero-match token with no cost.
fn module_known_but_unresolved(known_modules: &HashSet<String>, name: &str) -> bool {
    known_modules.contains(name)
}

/// Warn on every token in `hits` that matched zero actions — the zero-match
/// accounting every `--skip`/`--only` pass renders through. Pushed into
/// [`reconciler::Plan::warnings`] rather than printed directly, the same
/// route the undecidable-package-batch warning already takes: one producer
/// (here), one render ([`reconciler::ApplyRun::header`], via `alert` so it
/// stays visible at any depth and any verbosity — the same always-visible
/// guarantee [`warn_stranded_installs`] gives itself directly), and one
/// serialization (`build_plan_output`'s `warnings` field), so a `-o json`
/// consumer sees the same miss a human reading the header does instead of an
/// empty `phases` array with no explanation. Returns whether any token
/// missed.
fn warn_zero_match_tokens(
    plan: &mut reconciler::Plan,
    flag: &str,
    hits: &TokenHits,
    owners_present: &[String],
    known_modules: &HashSet<String>,
) -> bool {
    let misses = hits.misses();
    for token in &misses {
        let hint = token
            .strip_prefix("module:")
            .filter(|name| module_known_but_unresolved(known_modules, name))
            .map(|name| format!("to resolve a module outside the profile: --module {name}"))
            .or_else(|| {
                (!owners_present.is_empty())
                    .then(|| format!("owners present: {}", owners_present.join(", ")))
            });
        // `escape_control_chars`: the token is echoed verbatim below and, on
        // an interactive terminal, is untrusted input the user typed —
        // without this a `\r`/`\x1b[2K` token could repaint or erase the
        // very line describing it.
        let message = format!(
            "`--{flag} {}` matched no actions in this plan",
            cfgd_core::escape_control_chars(token)
        );
        plan.warnings.push(match hint {
            Some(hint) => format!("{message}; {hint}"),
            None => message,
        });
    }
    !misses.is_empty()
}

/// The bootstraps a filter removed, and the `--skip` pattern that removed each.
#[derive(Default)]
struct BootstrapRemovals {
    /// Manager families (`manager.split('-').next()`) whose bootstrap is gone.
    families: Vec<String>,
    /// Distinct `--skip` patterns responsible. Empty when `--only` did it, since
    /// no single pattern is then to blame.
    patterns: Vec<String>,
    /// Bootstrap actions removed, counted rather than derived from `families`
    /// because two managers can share a family.
    count: usize,
}

impl BootstrapRemovals {
    fn record(&mut self, manager: &str, pattern: Option<&str>) {
        self.count += 1;
        let family = manager_family(manager).to_string();
        if !self.families.contains(&family) {
            self.families.push(family);
        }
        if let Some(p) = pattern
            && !self.patterns.iter().any(|seen| seen == p)
        {
            self.patterns.push(p.to_string());
        }
    }
}

/// Warn when filtering removed a bootstrap but left installs that need the
/// manager it would have provided.
///
/// The removed-bootstrap set is pre-filter minus post-filter, so the warning is
/// pattern-agnostic: `--skip packages.brew` strands `packages.brew-tap` by
/// exactly the mechanism `--skip cfgd:managers` strands `packages.brew`, and
/// `pattern_matches`' segment boundary guarantees the user's own flag did not
/// cover it.
fn warn_stranded_installs(
    plan: &reconciler::Plan,
    printer: &Printer,
    registry: &ProviderRegistry,
    removals: &BootstrapRemovals,
) {
    if removals.count == 0 {
        return;
    }
    // Two counts, deliberately: the number the user is warned about is how many
    // ACTIONS will not apply, while the `--skip` flags they are handed are per
    // MANAGER. Reporting `stranded.len()` for both undercounts every time one
    // manager strands more than one install.
    let mut stranded: Vec<String> = Vec::new();
    let mut stranded_actions = 0usize;
    for action in plan.phases.iter().flat_map(|p| p.actions()) {
        let reconciler::Action::Package(PackageAction::Install { manager, .. }) = action else {
            continue;
        };
        if !removals
            .families
            .iter()
            .any(|f| f == manager_family(manager))
        {
            continue;
        }
        let available = registry
            .package_managers()
            .iter()
            .any(|pm| pm.name() == manager && pm.is_available());
        if !available {
            stranded_actions += 1;
            if !stranded.iter().any(|m| m == manager) {
                stranded.push(manager.clone());
            }
        }
    }
    if stranded.is_empty() {
        return;
    }
    let culprit = match removals.patterns.as_slice() {
        [one] => format!("`--skip {one}`"),
        _ => "the active filter".to_string(),
    };
    let flags = stranded
        .iter()
        .map(|m| format!("--skip packages.{m}"))
        .collect::<Vec<_>>()
        .join(" ");
    printer.alert(format!(
        "{culprit} removes {}; {} still {} a manager that is not installed and will not apply. Use `{flags}` to drop that work too.",
        cfgd_core::pluralize(removals.count, "bootstrap"),
        cfgd_core::pluralize(stranded_actions, "package action"),
        cfgd_core::agreeing_verb(stranded_actions, "name"),
    ));
}

/// Filter individual packages from an install/uninstall list based on skip/only
/// patterns, recording each token's hits into `skip_hits`/`only_hits` as it goes.
#[allow(clippy::too_many_arguments)]
fn filter_package_list(
    phase: &str,
    owner: &reconciler::Owner,
    manager: &str,
    packages: &[String],
    skip: &[String],
    only: &[String],
    skip_hits: &mut TokenHits,
    only_hits: &mut TokenHits,
) -> Vec<String> {
    packages
        .iter()
        .filter(|pkg| {
            let pkg_path = format!("{}.{}.{}", phase, manager, pkg);

            // Check skip: pattern can target the specific package, manager, phase or owner
            let matching_skips: Vec<&String> = skip
                .iter()
                .filter(|s| pattern_matches_action(s, owner, &pkg_path))
                .collect();
            for s in &matching_skips {
                skip_hits.record(s);
            }

            // Check only: the pattern must cover this package.
            // "packages" covers "packages.brew.ripgrep" (broad → specific)
            // "packages.brew.ripgrep" covers "packages.brew.ripgrep" (exact)
            // But "packages.brew.ripgrep" does NOT cover "packages.brew.fd"
            let matching_onlys: Vec<&String> = only
                .iter()
                .filter(|o| {
                    pattern_matches_action(o, owner, &pkg_path) || pattern_matches(&pkg_path, o)
                })
                .collect();
            for o in &matching_onlys {
                only_hits.record(o);
            }
            let pkg_only = only.is_empty() || !matching_onlys.is_empty();

            matching_skips.is_empty() && pkg_only
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests;
