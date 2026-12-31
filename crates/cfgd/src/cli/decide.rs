use super::*;
use anyhow::Context;
use cfgd_core::PathDisplayExt;
use cfgd_core::output::{Doc, Role};
use cfgd_core::state::PendingDecision;

/// Bulk-resolution payload (`accept --all` or `accept --source <name>`).
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DecideBulkOutput {
    pub resolution: String,
    pub count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Single-resource resolution payload (`accept <resource>` / `reject <resource>`).
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DecideSingleOutput {
    pub resolution: String,
    pub resource: String,
    pub resolved: bool,
}

/// Listing payload (bare `cfgd decide` with no args).
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DecideListOutput {
    pub decisions: Vec<PendingDecision>,
    /// Source batches no decision row can name (a dotted custom manager) —
    /// withheld from every plan fail-closed, so the listing names them here
    /// instead of showing clean-empty. Same lines the `plan` payload's
    /// `warnings` carries; absent when there are none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// True when the source-decision classification failed and `decisions`
    /// holds only the recorded rows — a degraded listing is otherwise
    /// indistinguishable from a clean empty one to a `-o json` consumer.
    pub classification_degraded: bool,
    /// The machine-stable cause class, present only when degraded — the
    /// reason string beside it is the human detail and carries no stability
    /// promise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub classification_degraded_code: Option<super::output_types::ClassificationDegradedCode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub classification_degraded_reason: Option<String>,
}

// no-header-ok: a report on the source decisions still pending, a question
// about the sources themselves.
pub(super) fn cmd_decide(
    run: &RunContext<'_>,
    action: Option<DecideAction>,
    resource: Option<&str>,
    source: Option<&str>,
    all: bool,
) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    // A target without a verb is unanswerable: nothing says which way the
    // named decision(s) should go, and guessing either way resolves rows the
    // operator never asked to resolve. The bare form (no verb, no target) is
    // the read-only listing below.
    let resolution = match action {
        Some(action) => Some(action.resolution()),
        None if all || source.is_some() || resource.is_some() => {
            return Err(crate::cli::cli_error(
                "action",
                "missing_argument",
                "specify an action (accept or reject) to resolve pending decisions",
                serde_json::json!({ "accepted": ["accept", "reject"] }),
            ));
        }
        None => None,
    };

    // A resolution is inherently a write, so an item `cfgd plan` classified
    // that nothing has recorded yet becomes a real row HERE, through the same
    // `mint_decisions` machinery apply mints with — the instruction the plan
    // prints (``run `cfgd decide accept/reject` ``) is honoured by the command
    // it names, instead of decide denying the item exists. The mint is
    // narrowed to the target(s) being ANSWERED, and stamps no source hashes:
    // recording the rest of the classification would consume the daemon's one
    // notification for items the operator never touched. Gated exactly as
    // apply's writes are: a foreign config does not write rows into the
    // default store. The bare listing stays a read, like `cfgd plan`.
    let targets = if all {
        Some(reconciler::DecisionTargets::All)
    } else if let Some(name) = source {
        Some(reconciler::DecisionTargets::Source(name))
    } else {
        resource.map(reconciler::DecisionTargets::Resource)
    };
    let writes = match targets {
        Some(t)
            if reconciler::owns_decision_store(
                &cli.config,
                cli.state_dir.is_some(),
                cli.scope(),
            )? =>
        {
            plan_ops::DecisionWrites::Mint(t)
        }
        _ => plan_ops::DecisionWrites::ReadOnly,
    };
    // With nothing recorded, an answer to items that cannot be classified is
    // refused below, so that refusal is settled before a store is created.
    let store_hold = run.hold_store();
    let composition = compose_subscribed(run);
    let unanswerable = |e: anyhow::Error| match (source, resource) {
        _ if all => e.context(
            "no recorded decisions, and the unrecorded items could not be classified \
             to answer them",
        ),
        (Some(source_name), _) => e.context(format!(
            "no recorded decisions for source '{source_name}', and its unrecorded items \
             could not be classified to answer them"
        )),
        (None, Some(resource_path)) => e.context(format!(
            "no recorded decision matches '{resource_path}', and the unrecorded items \
             could not be classified to answer it"
        )),
        (None, None) => e,
    };

    // A verb with no target falls through to the same listing the bare form
    // renders: there is nothing to resolve, and showing what could be is more
    // useful than refusing.
    if let (Some(resolution), Some(targets)) = (resolution, targets) {
        // With no store, an empty one in memory says whether the answer would
        // settle anything, and one that settles nothing creates none.
        if !run.has_store()? {
            let empty = cfgd_core::state::StateStore::open_in_memory()?;
            let settled = match &composition {
                Ok(composed) => source_classification(run, &empty, writes, composed)
                    .and_then(|_| settle(&empty, resolution, targets)),
                Err(_) => Ok(0),
            };
            if settled.map_err(unanswerable)? == 0 {
                composition.map_err(unanswerable)?;
                printer.emit(build_answer_doc(resolution, targets, 0));
                return Ok(());
            }
        }
        let state = store_hold.release()?;
        let classification =
            composition.and_then(|composed| source_classification(run, state, writes, &composed));
        let settled = settle(state, resolution, targets)?;
        if settled == 0 {
            classification.map_err(unanswerable)?;
        }
        printer.emit(build_answer_doc(resolution, targets, settled));
        return Ok(());
    }
    let state = store_hold.release()?;
    let (composed, classification) = match composition {
        Ok(composed) => {
            let classification = source_classification(run, state, writes, &composed);
            (composed, classification)
        }
        Err(e) => (None, Err(e)),
    };

    // Only rows this machine can still act on. A config that will not parse
    // says nothing about which sources are subscribed, so the listing shows
    // everything rather than hiding a row on a guess — listing one is harmless,
    // hiding the one the operator came to answer is not.
    let subscriptions = match run.config() {
        Ok(cfg) => reconciler::Subscriptions::known(cfg.spec.sources.iter().map(|s| &s.name)),
        Err(e) => {
            tracing::debug!("config load failed, listing every decision: {}", e);
            reconciler::Subscriptions::Unverified
        }
    };
    let mut decisions = subscriptions.answerable(state.pending_decisions()?);
    // Classified-but-unrecorded items (`id` 0) are offered for an answer
    // without a row being minted for the offer itself. A listing is a
    // dashboard, not an answer, so a broken classification degrades it — the
    // recorded rows still list, with a warning that the unrecorded ones could
    // not be read — where a resolving invocation above refuses outright.
    let mut classification_degraded: Option<(
        super::output_types::ClassificationDegradedCode,
        String,
    )> = None;
    let mut warnings: Vec<String> = Vec::new();
    let mut contents = Default::default();
    match classification {
        Ok((withheld, entry_owners)) => {
            warnings = withheld.undecidable.iter().map(|b| b.warning()).collect();
            decisions.extend(withheld.pending.into_iter().filter(|d| d.id == 0));
            if let Some((_, desired)) = &composed {
                contents = super::DecisionContents::for_decisions(
                    &desired.resolved,
                    &decisions,
                    &super::config_dir(cli),
                    &entry_owners,
                );
            }
        }
        Err(e) => {
            let code = super::output_types::ClassificationDegradedCode::from_error(&e);
            let reason = cfgd_core::output::collapse_to_subject_line(format!("{e:#}"));
            printer.status_simple(
                Role::Warn,
                format!("Unrecorded source items not listed: {reason}"),
            );
            classification_degraded = Some((code, reason));
        }
    }
    printer.emit(build_decide_list_doc(
        &decisions,
        &warnings,
        classification_degraded,
        &contents,
    ));
    Ok(())
}

/// Record `resolution` for the decisions `targets` names in `state`, and answer
/// how many there were.
fn settle(
    state: &cfgd_core::state::StateStore,
    resolution: &str,
    targets: reconciler::DecisionTargets<'_>,
) -> anyhow::Result<usize> {
    use reconciler::DecisionTargets::{All, Resource, Source};
    Ok(match targets {
        All => state.resolve_all_decisions(resolution)?,
        Source(name) => state.resolve_decisions_for_source(name, resolution)?,
        Resource(path) => usize::from(state.resolve_decision(path, resolution)?),
    })
}

/// The report of an answer that settled `settled` decisions.
fn build_answer_doc(
    resolution: &str,
    targets: reconciler::DecisionTargets<'_>,
    settled: usize,
) -> Doc {
    use reconciler::DecisionTargets::{All, Resource, Source};
    match targets {
        All => build_decide_bulk_doc(resolution, settled, None),
        Source(name) => build_decide_bulk_doc(resolution, settled, Some(name)),
        Resource(path) => build_decide_single_doc(resolution, path, settled > 0),
    }
}

/// What [`compose_subscribed`] composed, or `None` where there is nothing to
/// classify.
type Composed<'r> = Option<(&'r config::CfgdConfig, super::helpers::DesiredState)>;

/// The shared source-decision classification of what [`compose_subscribed`]
/// composed, built the way `cfgd plan` builds it, and the owner of each entry
/// it read.
///
/// The error carries WHICH input was unreadable. A resolving decide refuses on
/// it rather than answering "no pending decision found" — indistinguishable
/// from an empty store — while the bare listing degrades to recorded rows
/// with a warning. Nothing is minted from a broken picture either way, and a
/// row that exists withholds (and resolves) regardless of what this returns.
type Classification = (
    reconciler::WithheldDecisions,
    cfgd_core::config::EntryOwners,
);

/// The desired state of a config that subscribes to sources, composed from the
/// cache (decide stays offline) and in `Report` mode, with the other
/// classification reads: decide's own write is a row in the decision store,
/// and `Enforce` would disable answering exactly when a source violates a
/// constraint. It reads no recorded decision, so it runs before the store opens.
///
/// `None` where there is nothing to classify: a config file that does not
/// exist cannot have subscribed this machine to anything, and a readable config
/// with no sources offers no source items. Neither runs composition, so a local
/// manifest typo on a sourceless machine cannot disable answering the store's
/// rows.
fn compose_subscribed<'r>(ctx: &'r RunContext<'_>) -> anyhow::Result<Composed<'r>> {
    let cli = ctx.cli();
    if !cli.config.exists() {
        return Ok(None);
    }
    let (cfg, _profile_name, local_resolved) = ctx
        .config_and_profile()
        .with_context(|| format!("config {} is unreadable", cli.config.posix()))?;
    if cfg.spec.sources.is_empty() {
        return Ok(None);
    }
    let desired = resolve_desired_state(
        ctx,
        cfg,
        local_resolved,
        &[],
        false,
        ctx.printer(),
        false,
        composition::ConstraintMode::Report,
        &cfgd_core::modules::refuse_floor_bootstrap,
    )
    .context("source composition failed")?;
    Ok(Some((cfg, desired)))
}

fn source_classification(
    ctx: &RunContext<'_>,
    state: &cfgd_core::state::StateStore,
    writes: plan_ops::DecisionWrites<'_>,
    composed: &Composed<'_>,
) -> anyhow::Result<Classification> {
    let Some((cfg, desired)) = composed else {
        return Ok(Default::default());
    };
    // Built before the classification so both halves — the withheld rows and
    // the contents rendered beside them — read one ownership record.
    let entry_owners = reconciler::merged_entry_owners(&desired.resolved, &desired.modules);
    // Decide enumerates no package state (it stays offline), so the
    // classification auto-accepts nothing here — installed-but-undecided items
    // keep listing until a run that enumerates (plan/apply/tick) releases them.
    let (withheld, _) = plan_ops::withheld_for_run(
        ctx,
        state,
        cfg,
        plan_ops::DesiredOwnership {
            resolved: &desired.resolved,
            entry_owners: &entry_owners,
        },
        true,
        writes,
        &reconciler::ActualPackages::default(),
    )
    .context("source classification failed")?;
    Ok((withheld, entry_owners))
}

/// Pure builder: bulk-resolution Doc (`accept --all` / `accept --source`).
pub fn build_decide_bulk_doc(resolution: &str, count: usize, source: Option<&str>) -> Doc {
    let mut doc = Doc::new();
    if count == 0 {
        let msg = match source {
            None => "No pending decisions".to_string(),
            Some(name) => format!("No pending decisions for source '{name}'"),
        };
        doc = doc.status(Role::Info, msg);
    } else {
        let verb = cfgd_core::sentence_case(resolution);
        let items = cfgd_core::pluralize(count, "item");
        let msg = match source {
            None => format!("{verb} {items}"),
            Some(name) => format!("{verb} {items} from {name}"),
        };
        // The item moved out of Pending and into (or out of) the plan; the
        // reader has not seen that plan yet. Nothing here runs a reconcile,
        // and on a machine without a daemon "the next reconcile" is the one
        // they start themselves.
        doc = doc.status(Role::Ok, msg).hint(super::MSG_RUN_APPLY);
    }
    doc.with_data(DecideBulkOutput {
        resolution: resolution.to_string(),
        count,
        source: source.map(str::to_string),
    })
}

/// Pure builder: single-resource resolution Doc.
pub fn build_decide_single_doc(resolution: &str, resource_path: &str, resolved: bool) -> Doc {
    let mut doc = Doc::new();
    if resolved {
        // One fact, one shape: the detail names the same `cfgd apply` the
        // hint points at, never a "next reconcile" a daemon-less machine
        // never runs on its own.
        let detail = if resolution == "accepted" {
            "included in the next `cfgd apply`"
        } else {
            "withheld from the next `cfgd apply`"
        };
        doc = doc
            .status_with(
                Role::Ok,
                format!("{} {resource_path}", cfgd_core::sentence_case(resolution)),
                |f| f.detail(detail),
            )
            .hint(super::MSG_RUN_APPLY);
    } else {
        doc = doc.status(
            Role::Warn,
            format!("No pending decision found for '{resource_path}'"),
        );
    }
    doc.with_data(DecideSingleOutput {
        resolution: resolution.to_string(),
        resource: resource_path.to_string(),
        resolved,
    })
}

/// Pure builder: pending-decisions listing Doc (bare `cfgd decide`). A
/// `Some` (code, reason) pair marks the payload as degraded — the human
/// warning for it is the caller's, printed where the failure happened.
/// `warnings` names the undecidable source batches no row can carry, so an
/// otherwise-empty listing never reads as "nothing withheld" while a dotted
/// custom manager's packages are.
pub fn build_decide_list_doc(
    decisions: &[PendingDecision],
    warnings: &[String],
    classification_degraded: Option<(super::output_types::ClassificationDegradedCode, String)>,
    contents: &super::DecisionContents,
) -> Doc {
    let payload = DecideListOutput {
        decisions: decisions.to_vec(),
        warnings: warnings.to_vec(),
        classification_degraded: classification_degraded.is_some(),
        classification_degraded_code: classification_degraded.as_ref().map(|(c, _)| *c),
        classification_degraded_reason: classification_degraded.map(|(_, r)| r),
    };
    let warn_lines =
        |doc: Doc| -> Doc { warnings.iter().fold(doc, |d, w| d.status(Role::Warn, w)) };
    if decisions.is_empty() {
        return warn_lines(Doc::new().status(Role::Info, "No pending decisions"))
            .with_data(payload);
    }

    warn_lines(Doc::new().section(
        reconciler::pending_decisions_title(
            decisions.len(),
            reconciler::DecisionsTitleScope::Listing,
        ),
        |s| build_pending_decisions_table_section(s, decisions, contents),
    ))
    // The listing has no verdict of its own, so the instruction for answering
    // it is what closes the surface.
    .hint(reconciler::answer_decisions_hint(decisions.len()))
    .with_data(payload)
}
