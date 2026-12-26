use super::*;
use cfgd_core::output::{Doc, OwnerLabel, Role};

pub fn cmd_source_replace(
    run: &RunContext<'_>,
    old_name: &str,
    new_url: &str,
) -> anyhow::Result<()> {
    let printer = run.printer();
    // Resolved here as well as in `run_source_add` (resolution is idempotent) so
    // the success line and its structured payload report the URL that was
    // actually subscribed to, not the shorthand.
    let new_url = &*cfgd_core::resolve_repo_reference(new_url)?;

    let cfg = run.config()?;
    let Some(old) = cfg.spec.sources.iter().find(|s| s.name == old_name) else {
        // heading-first-ok: a refusal reaching no clone narrates nothing
        printer.heading_owner_prefixed("Replace", &OwnerLabel::new("source", old_name));
        return Err(super::remove::source_not_in_config(old_name));
    };

    // Asked ahead of the fetch, which prints the new source's manifest.
    let state = open_state_store(run.cli().state_dir.as_deref(), run.cli().scope())?;
    let rows = state.managed_resources_by_source(old_name)?;
    // Every row of a source named `local` may be the user's own.
    let reads_checkout = old_name == cfgd_core::config::LOCAL_LAYER && !rows.is_empty()
        || rows.iter().any(super::remove::is_entry_row);
    if reads_checkout {
        super::departing::require_checkout(run, old_name, Some(new_url)).inspect_err(|_| {
            // heading-first-ok: a refusal reaching no clone narrates nothing
            printer.heading_owner_prefixed("Replace", &OwnerLabel::new("source", old_name));
        })?;
    }
    drop(state);

    // The whole fetch, signature check and manifest parse run before anything of
    // the old source is touched, so a URL that cannot serve one leaves the old
    // subscription, its checkout and its recorded state as they were.
    let prepared = add::run_source_add(
        run,
        &SourceAddArgs {
            url: new_url.to_string(),
            name: Some(old_name.to_string()),
            branch: None,
            source_profile: old.subscription.profile.clone(),
            accept_recommended: old.subscription.accept_recommended,
            priority: Some(old.subscription.priority),
            opt_in: old.subscription.opt_in.clone(),
            sync_interval: Some(old.sync.interval.clone()),
            auto_apply: old.sync.auto_apply,
            pin_version: None,
            require_signed_commits: old.subscription.require_signed_commits,
            allow_scripts: old.subscription.allow_scripts,
            yes: true,
        },
        Some(old),
        || Ok(Some(cfg)),
    )?;
    let Some(mut prepared) = prepared else {
        return Ok(());
    };
    // Every knob is a decision the operator never revoked, and `SourceAddArgs`
    // expresses only some of them, so both blocks are carried whole. A pin names
    // a ref of the old repository and goes with it. The profile is the prepared
    // one: the old subscription's where it names one, else the one just chosen.
    prepared.spec.subscription = config::SubscriptionSpec {
        profile: prepared.spec.subscription.profile.take(),
        ..old.subscription.clone()
    };
    prepared.spec.sync = config::SourceSyncSpec {
        pin_version: None,
        ..old.sync.clone()
    };
    add::replace_with_prepared(run, &prepared)?;

    printer.emit(
        Doc::new()
            .status(
                Role::Ok,
                format!(
                    "Replaced with {}",
                    cfgd_core::sources::display_source_origin(new_url)
                ),
            )
            .hint(super::success_next_step(super::Mutation::SourceReplaced))
            .with_data(serde_json::json!({
                "oldName": old_name,
                "newUrl": cfgd_core::display_url(new_url),
            })),
    );
    Ok(())
}
