use super::departing::{desired_with, require_checkout, resources_of_source};
use super::deployed::{DeployedFiles, StillDeclared, deployed_paths, detach_from_checkout};
use super::*;
use cfgd_core::config::LOCAL_LAYER;
use cfgd_core::output::{Doc, OwnerLabel, Printer, Role, renderer::Table};
use cfgd_core::state::ManagedResource;

const KEEP: &str = "Keep";
const REMOVE: &str = "Remove";
const CHOOSE: &str = "Choose for each kind of resource";
const CANCEL: &str = "Cancel (abort remove)";

/// The kinds of resource the prompt asks about, in the order it asks. A module
/// row stands for files its module deployed, so the two are answered together.
const KINDS: [&str; 4] = [
    "files and modules",
    "packages",
    "env vars and aliases",
    "other settings",
];

fn kind_of(r: &ManagedResource) -> &'static str {
    match r.resource_type.as_str() {
        "file" | "module" => KINDS[0],
        "package" => KINDS[1],
        _ if is_entry_row(r) => KINDS[2],
        _ => KINDS[3],
    }
}

/// Ask what happens to `resources`: all of them at once, or one kind at a time.
/// Returns the kinds to keep, or `None` when the removal is cancelled.
fn ask_kinds_to_keep(
    printer: &Printer,
    resources: &[ManagedResource],
) -> anyhow::Result<Option<Vec<&'static str>>> {
    let kinds: Vec<&'static str> = KINDS
        .into_iter()
        .filter(|kind| resources.iter().any(|r| kind_of(r) == *kind))
        .collect();
    let keep_all = if kinds.contains(&KINDS[1]) {
        "Keep all (packages stay installed, managed only if declared elsewhere; anything else \
         becomes locally managed)"
    } else {
        "Keep all (resources become locally managed)"
    };
    let mut options = vec![keep_all.to_string(), "Remove all".to_string()];
    if kinds.len() > 1 {
        options.push(CHOOSE.to_string());
    }
    options.push(CANCEL.to_string());
    let choice = printer.prompt_select("What to do with these resources?", &options)?;
    if choice == CANCEL {
        return Ok(None);
    }
    if choice == keep_all {
        return Ok(Some(kinds));
    }
    let mut keep = Vec::new();
    if choice == CHOOSE {
        let options = [KEEP, REMOVE, CANCEL].map(String::from);
        for kind in kinds {
            let question = format!("What to do with the {kind}?");
            match printer.prompt_select(&question, &options)?.as_str() {
                CANCEL => return Ok(None),
                KEEP => keep.push(kind),
                _ => {}
            }
        }
    }
    Ok(Some(keep))
}

/// Whether this recorded row names a single declared env var or alias rather
/// than something on disk.
pub(super) fn is_entry_row(r: &cfgd_core::state::ManagedResource) -> bool {
    cfgd_core::reconciler::records_an_env_item(&r.resource_type)
}

/// The layer list a kept row records under: the departing source gone from it,
/// and `local` in its place.
///
/// The Keep arm copies the departing source's own declarations into the local
/// profile, so the local layer is what carries them from here; every other
/// layer that contributed to the resource is still contributing and stays
/// named. A row one layer built reads `local`, exactly as a re-owned file or
/// package row does.
fn kept_source(recorded: &str, departing: &str) -> String {
    let mut layers: Vec<&str> = cfgd_core::reconciler::recorded_source_layers(recorded)
        .into_iter()
        .filter(|layer| *layer != departing)
        .collect();
    if !layers.contains(&LOCAL_LAYER) {
        layers.insert(0, LOCAL_LAYER);
    }
    layers.join(cfgd_core::reconciler::Owner::TOKEN_SEPARATOR)
}

/// Re-record one row under the layers left once `name` goes, keeping every
/// other recorded fact the row carries.
fn keep_locally(
    state: &cfgd_core::state::StateStore,
    r: &cfgd_core::state::ManagedResource,
    name: &str,
) -> cfgd_core::errors::Result<()> {
    let kind = r.kind.as_deref().unwrap_or_else(|| {
        cfgd_core::reconciler::recorded_resource_kind(&r.resource_type, &r.resource_id)
    });
    state.upsert_managed_resource(
        &r.resource_type,
        &r.resource_id,
        kind,
        r.manager.as_deref(),
        &kept_source(&r.source, name),
        r.last_hash.as_deref(),
        r.last_applied,
    )
}

/// [`keep_locally`] over every row but the packages. Called inside the
/// transaction that replaces the source.
pub(super) fn keep_all_but_packages(
    state: &cfgd_core::state::StateStore,
    resources: &[cfgd_core::state::ManagedResource],
    name: &str,
) -> cfgd_core::errors::Result<()> {
    resources
        .iter()
        .filter(|r| r.resource_type != "package")
        .try_for_each(|r| keep_locally(state, r, name))
}

/// Drop what the state store records about the source `name` as a source.
/// Called inside the transaction that drops or replaces it.
///
/// Decisions go with the source that raised them, resolved ones included: a
/// pending or rejected row withholds its resource path from every plan and
/// apply, and there is no longer a source to `cfgd decide` against.
pub(super) fn forget_source(
    state: &cfgd_core::state::StateStore,
    name: &str,
) -> cfgd_core::errors::Result<()> {
    state.remove_config_source(name)?;
    state.remove_source_config_hash(name)?;
    state.forget_absent_deliveries(name)?;
    state.discard_decisions_for_source(name)?;
    Ok(())
}

/// What the departing source itself declares, folded across its own layers and
/// the modules it delivered, in the merge's order.
///
/// The composed merge holds the value that SURVIVED, which for `PATH` is
/// cfgd's fold of every layer's segments around the ambient reference. Copying
/// that into the local profile would write another subscription's directories
/// into the operator's own file, so the Keep arm copies what this source
/// declared and nothing else.
pub(super) fn declared_by_source(
    resolved: &cfgd_core::config::ResolvedProfile,
    modules: &[cfgd_core::modules::ResolvedModule],
    name: &str,
) -> (Vec<cfgd_core::config::EnvVar>, Vec<config::ShellAlias>) {
    let mut env: Vec<cfgd_core::config::EnvVar> = Vec::new();
    let mut aliases: Vec<config::ShellAlias> = Vec::new();
    for layer in resolved.layers.iter().filter(|l| l.source == name) {
        cfgd_core::merge_env(&mut env, &layer.spec.env);
        cfgd_core::merge_aliases(&mut aliases, &layer.spec.aliases);
    }
    for module in modules.iter().filter(|m| m.origin.as_deref() == Some(name)) {
        cfgd_core::merge_env(&mut env, &module.env);
        cfgd_core::merge_aliases(&mut aliases, &module.aliases);
    }
    (env, aliases)
}

/// Copy every env var and alias the departing source declared into the local
/// profile, so the Keep arm keeps what it says it keeps.
///
/// Every other resource a Keep arm re-owns is already on the machine and stays
/// there whatever the config says next. An env entry is not: the generated env
/// file is rewritten from the declaration on every apply, so a row moved to
/// `local` with no local declaration behind it names an entry the next apply
/// deletes. The source's OWN declaration is what is copied
/// ([`declared_by_source`]), falling back to the composed merge for an entry
/// its layers no longer spell, and it is written through the same `merge_env`
/// / `merge_aliases` and `rewrite_user_yaml` the profile setters write with.
///
/// Composed from the source cache with no fetch and in `Report` mode: the
/// command is reading what the source declared, not gating on it, and a source
/// on its way out must not be able to refuse its own removal.
///
/// Runs ahead of every state write: it can fail (a cached manifest that no
/// longer parses, a module that does not resolve), and a row already recorded
/// as local would take the entry out of the next attempt's copy.
pub(super) fn keep_entry_declarations(
    run: &RunContext<'_>,
    name: &str,
    rows: &[cfgd_core::state::ManagedResource],
) -> anyhow::Result<()> {
    let printer = run.printer();
    if !rows.iter().any(is_entry_row) {
        return Ok(());
    }
    let quiet = printer.at_verbosity(cfgd_core::output::Verbosity::Quiet);
    let ctx = RunContext::new(run.cli(), &quiet, run.startup());
    let (cfg, profile_name, local_resolved) = ctx.config_and_profile()?;
    let (desired, layer) = desired_with(&ctx, cfg, local_resolved, name)?;
    let layered = cfgd_core::reconciler::LayeredEnv::of(&desired.resolved, &desired.modules);
    let items = cfgd_core::reconciler::MergedEnvItems::new(&layered, &[])?;
    let (own_env, own_aliases) = declared_by_source(&desired.resolved, &desired.modules, layer);

    let profiles_dir = ctx.config_dir().join("profiles");
    let profile_path = cfgd_core::config::find_profile_path(&profiles_dir, profile_name)
        .map_err(|e| crate::cli::profile::profile_lookup_error(e, profile_name))?;
    let mut doc = config::load_profile(&profile_path)?;
    let mut copied = 0usize;
    for r in rows {
        let declared = match r.resource_type.as_str() {
            cfgd_core::reconciler::ENV_VAR_RESOURCE_TYPE => own_env
                .iter()
                .find(|ev| ev.name == r.resource_id)
                .or_else(|| items.declared_env(&r.resource_id))
                .map(|ev| cfgd_core::merge_env(&mut doc.spec.env, std::slice::from_ref(ev))),
            cfgd_core::reconciler::ALIAS_RESOURCE_TYPE => own_aliases
                .iter()
                .find(|a| a.name == r.resource_id)
                .or_else(|| items.declared_alias(&r.resource_id))
                .map(|alias| {
                    cfgd_core::merge_aliases(&mut doc.spec.aliases, std::slice::from_ref(alias))
                }),
            _ => None,
        };
        if declared.is_some() {
            copied += 1;
        }
    }
    if copied > 0 {
        crate::cli::helpers::rewrite_user_yaml(&profile_path, &doc)?;
        printer.status(
            Role::Ok,
            format!(
                "Copied {} into the local profile",
                cfgd_core::pluralize(copied, "declared entry")
            ),
        );
    }
    Ok(())
}

/// The one shape both abort paths report, so a cancel reads the same to a
/// `-o json` consumer whichever prompt produced it.
fn cancelled_doc(name: &str, managed_count: usize) -> Doc {
    Doc::new()
        .status(Role::Info, "Cancelled — source not removed")
        .with_data(serde_json::json!({
            "name": name,
            "managedResources": managed_count,
            "cancelled": true,
        }))
}

/// The refusal for a name the config does not subscribe.
///
/// Carries the typed `SourceError::NotFound` so the exit-code downcast resolves
/// to `ExitCode::NotFound` (6), uniform with every other named-resource miss.
pub(super) fn source_not_in_config(name: &str) -> anyhow::Error {
    crate::cli::cli_error_ctx(
        cfgd_core::errors::CfgdError::Source(cfgd_core::errors::SourceError::NotFound {
            name: name.to_string(),
        })
        .into(),
        name,
        "not_found",
        format!("Source '{}' not found in config", name),
        serde_json::json!({}),
    )
}

/// Whether the state store holds anything recorded under the source `name`,
/// which the config does not subscribe: what a removal that stopped after its
/// config write leaves, or an entry deleted from the file by hand.
///
/// `local` never does. Every row of the user's own config bears that name.
fn is_recorded(cli: &Cli, name: &str) -> anyhow::Result<bool> {
    let dir = crate::cli::helpers::run_state_dir(cli.state_dir.as_deref(), cli.scope())?;
    if name == LOCAL_LAYER || !dir.join(cfgd_core::state::STATE_DB_FILENAME).exists() {
        return Ok(false);
    }
    let state = open_state_store(cli.state_dir.as_deref(), cli.scope())?;
    Ok(state.config_source_by_name(name)?.is_some()
        || !state.managed_resources_by_source(name)?.is_empty())
}

#[allow(clippy::too_many_arguments)]
// no-header-ok: this verb removes a subscription and reports what happened to
// the rows it owned; the composition its Keep arm reads is a lookup of one
// declaration, and this report measures nothing against it.
pub fn cmd_source_remove(
    run: &RunContext<'_>,
    name: &str,
    keep_all: bool,
    remove_all: bool,
    yes: bool,
    ignore_not_found: bool,
) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    if keep_all && remove_all {
        return Err(crate::cli::cli_error(
            name,
            "conflicting_flags",
            "cannot use --keep-all and --remove-all together",
            serde_json::json!({}),
        ));
    }

    // The heading names the subject with the canonical owner token, so every
    // line below it says only what happened.
    printer.heading_owner_prefixed("Remove", &OwnerLabel::new("source", name));

    let config_path = cli.config.clone();
    let cfg = run.config()?;

    let subscribed = cfg.spec.sources.iter().any(|s| s.name == name);
    if !subscribed {
        if !is_recorded(cli, name)? {
            if ignore_not_found {
                return crate::cli::emit_not_found_ignored(printer, "source", name);
            }
            return Err(source_not_in_config(name));
        }
        printer.status_simple(
            Role::Info,
            "The config no longer names this source; cleaning up what it left",
        );
    }

    let state = open_state_store(cli.state_dir.as_deref(), cli.scope())?;
    let resources = resources_of_source(run, &state, name)?;

    let managed_count = resources.len();

    let keep_kinds = if !resources.is_empty() && !keep_all && !remove_all {
        crate::cli::error::refuse_unattended_value(
            printer,
            name,
            "What to do with the source's resources",
            "--keep-all or --remove-all",
        )?;
        {
            let res_sec = printer.section(format!(
                "This source manages {}",
                cfgd_core::pluralize(resources.len(), "resource")
            ));
            let mut t = Table::new(["Type", "Resource"]);
            for r in &resources {
                t = t.row([
                    r.resource_type.clone(),
                    cfgd_core::fold_home_in_text(&r.resource_id),
                ]);
            }
            res_sec.table(t.without_unfillable_columns());
        }
        match ask_kinds_to_keep(printer, &resources)? {
            Some(kinds) => kinds,
            None => {
                printer.emit(cancelled_doc(name, managed_count));
                return Ok(());
            }
        }
    } else if remove_all {
        Vec::new()
    } else {
        KINDS.to_vec()
    };
    let (kept, purged): (Vec<_>, Vec<_>) = resources
        .into_iter()
        .partition(|r| keep_kinds.contains(&kind_of(r)));
    let disposition = match (kept.is_empty(), purged.is_empty()) {
        (false, false) => "mixed",
        (false, true) => "kept",
        (true, false) => "purged",
        (true, true) if keep_all => "kept",
        (true, true) if remove_all => "purged",
        (true, true) => "removed",
    };

    if subscribed && kept.iter().any(is_entry_row) {
        require_checkout(run, name, None)?;
    }

    let checkout = source_cache_dir(cli)?.join(name);
    let mut deployed = DeployedFiles::default();
    let mut kept_files = Vec::new();
    if !purged.is_empty() {
        crate::cli::helpers::record_unknown_origins(run, &state)?;
        deployed = DeployedFiles::judge(run, &state, name, &purged, &checkout)?;
        // The recorded hash is the only record that these edits ever diverged
        // from what cfgd deployed, and dropping the row takes it. The operator
        // is shown each file and asked first.
        let modified: Vec<&str> = deployed.modified().collect();
        if !modified.is_empty() {
            for path in &modified {
                // The confirm below approves exactly these rows, so the path
                // escapes rather than leaving it to the renderer's fold, which
                // STRIPS: an operator ruling on a path carrying `\x1b[2K` has
                // to see those bytes. Same policy as `cli/sync.rs`'s
                // permission-change bullets.
                printer.status_simple(
                    Role::Warn,
                    format!(
                        "Modified since cfgd deployed it: {}",
                        cfgd_core::fold_home_in_text(&cfgd_core::escape_control_chars(path))
                    ),
                );
            }
            let question = format!(
                "Forget {} anyway?",
                cfgd_core::pluralize(modified.len(), "hand-modified file")
            );
            if !yes
                && !crate::cli::error::confirm_or_refuse_with(
                    printer,
                    &question,
                    name,
                    "Forgetting hand-modified files",
                    "forget them",
                    serde_json::Map::from_iter([("files".to_string(), modified.into())]),
                )?
            {
                printer.emit(cancelled_doc(name, managed_count));
                return Ok(());
            }
        }
    }

    if subscribed {
        keep_entry_declarations(run, name, &kept)?;
    }
    let mut elsewhere = StillDeclared::default();
    let mut lost_entries = Vec::new();
    if !kept.is_empty() {
        let entries = !subscribed && kept.iter().any(is_entry_row);
        if entries || kept.iter().any(|r| r.resource_type == "package") {
            elsewhere = match StillDeclared::without(run, name, &kept) {
                Ok(declared) => declared,
                // A package row dropped here leaves the package installed,
                // whatever declares it.
                Err(_) if !entries => StillDeclared::default(),
                Err(e) => {
                    return Err(crate::cli::cli_error(
                        name,
                        "config_not_resolved",
                        format!(
                            "Source '{name}' was not cleaned up: the config does not resolve, so \
                             whether it declares the source's env vars and aliases is unknown ({})",
                            cfgd_core::output::collapse_to_subject_line(format!("{e:#}"))
                        ),
                        serde_json::json!({}),
                    ));
                }
            };
        }
        if entries {
            lost_entries.extend(
                kept.iter()
                    .filter(|r| is_entry_row(r) && elsewhere.owner(r).is_none()),
            );
        }
    }

    if !purged.is_empty() {
        let failed = deployed.clear_away(
            &state,
            &checkout,
            &deploy_sources(run),
            printer,
            &mut kept_files,
        )?;
        if !failed.is_empty() {
            let flag = if kept.is_empty() { " --remove-all" } else { "" };
            return Err(crate::cli::cli_error(
                name,
                "files_not_removed",
                format!(
                    "Source '{name}' was not removed: {} could not be taken back. Fix what is \
                     named above, then run `cfgd source remove {name}{flag}` again",
                    cfgd_core::pluralize(failed.len(), "file")
                ),
                serde_json::json!({ "files": failed }),
            ));
        }
    }

    // One transaction with the config write last, so a failure of any step
    // leaves the subscription and its rows as they were.
    state.in_transaction(|| {
        // A package another layer declares goes on under that layer. One that
        // none does loses its row and stays installed: a tracked package
        // nothing declares is one the next full apply uninstalls.
        for r in &kept {
            let lost = lost_entries.iter().any(|lost| std::ptr::eq(*lost, r));
            if r.resource_type != "package" && !lost {
                keep_locally(&state, r, name)?;
            } else if let Some(owner) = elsewhere.owner(r) {
                state.set_resource_source(&r.resource_type, &r.resource_id, owner)?;
            } else {
                state.remove_managed_resource(&r.resource_type, &r.resource_id)?;
            }
        }
        // A row another layer still declares moves to that layer. A package
        // none does stays tracked, which is what the next full apply
        // uninstalls, and every other such row goes.
        for r in &purged {
            if let Some(owner) = deployed.still_declared_by(r) {
                state.set_resource_source(&r.resource_type, &r.resource_id, owner)?;
            } else if r.resource_type == "package" {
                keep_locally(&state, r, name)?;
            } else {
                state.remove_managed_resource(&r.resource_type, &r.resource_id)?;
            }
        }
        deployed.forget_modules(&state)?;
        forget_source(&state, name)?;
        match subscribed {
            true => remove_source_from_config(&config_path, name),
            false => Ok(()),
        }
    })?;

    if !lost_entries.is_empty() {
        let names: Vec<&str> = lost_entries
            .iter()
            .map(|r| r.resource_id.as_str())
            .collect();
        printer
            .status(
                Role::Warn,
                format!(
                    "{} not kept: {}",
                    cfgd_core::pluralize(names.len(), "declared entry"),
                    names.join(", ")
                ),
            )
            .detail(
                "no profile or module declares it, so the next apply drops it from the env files",
            );
    }

    if !keep_all {
        if kept.iter().any(|r| r.resource_type != "package") {
            printer.status_simple(Role::Info, "Resources transferred to local management");
        }
        let unmanaged = kept
            .iter()
            .filter(|r| r.resource_type == "package" && elsewhere.owner(r).is_none())
            .count();
        if unmanaged > 0 {
            printer
                .status(
                    Role::Info,
                    format!(
                        "{} still installed",
                        cfgd_core::pluralize(unmanaged, "package")
                    ),
                )
                .detail("no longer managed");
        }
    }
    if !kept.is_empty() {
        let paths = deployed_paths(&state, &kept)?;
        detach_from_checkout(paths.iter().map(String::as_str), &checkout, printer);
    }
    if !purged.is_empty() {
        let packages = purged
            .iter()
            .filter(|r| r.resource_type == "package")
            .count();
        if packages > 0 {
            printer
                .status(
                    Role::Info,
                    format!(
                        "{} still installed",
                        cfgd_core::pluralize(packages, "package")
                    ),
                )
                .detail(
                    "the next full apply uninstalls each one nothing else declares; \
                     `cfgd plan` lists them",
                );
        }
        let entries = purged
            .iter()
            .filter(|r| is_entry_row(r) && deployed.still_declared_by(r).is_none())
            .count();
        if entries > 0 {
            // Nothing to undeploy: an env var or alias exists only as a line
            // the generator writes, so dropping the declaration is the whole
            // removal and the next apply rewrites the surfaces without it.
            printer
                .status(
                    Role::Ok,
                    format!(
                        "Dropped {}",
                        cfgd_core::pluralize(entries, "declared entry")
                    ),
                )
                .detail("the next apply rewrites the env files without them");
        }
    }

    // Remove the entry from sources.lock (best-effort — a missing entry is fine).
    let cfg_dir = config_dir(cli);
    if let Err(e) = cfgd_core::remove_source_lock_entry(&cfg_dir, name) {
        printer.status_simple(Role::Warn, super::sources_lock_update_warning(&e));
    }

    // Remove the cached clone. It lives at `<cache_dir>/<name>` (see
    // SourceManager::load_source). Routed through `discard_cached_checkout`
    // rather than `SourceManager::remove_source`, which keys off an in-memory
    // `sources` map this command never populates and so returned NotFound while
    // the cache dir leaked on every removal. The helper is what holds the
    // source-cache lock across the delete, so this cannot take out the tree a
    // concurrent `cfgd sync` is cloning into.
    if let Err(e) =
        cfgd_core::sources::discard_cached_checkout(&source_cache_dir(cli)?, name, printer)
    {
        // Config + state mutations already landed, so a cache-removal failure
        // is non-fatal — but surface it as a visible warning rather than a
        // swallowed debug log, so a stuck cache dir doesn't go unnoticed.
        printer.status_simple(
            Role::Warn,
            format!(
                "Could not remove cached data: {}",
                cfgd_core::output::collapse_to_subject_line(&e)
            ),
        );
    }

    printer.emit(
        Doc::new()
            .status(Role::Ok, "Removed")
            .hint(super::success_next_step(super::Mutation::SourceRemoved))
            .with_data(serde_json::json!({
                "name": name,
                "managedResources": managed_count,
                "disposition": disposition,
                "cancelled": false,
                "keptFiles": kept_files,
            })),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cfgd_core::output::{OutputFormat, PromptAnswer};

    const SEED_CONFIG: &str = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n  sources:\n    - name: acme\n      origin:\n        type: Git\n        url: https://example.com/acme/dev.git\n        branch: main\n";

    /// Build a Cli whose config + state dirs both live under `dir`, with a
    /// seeded config containing one source named "acme".
    fn cli_with_seeded_config(dir: &std::path::Path) -> Cli {
        let config_path = dir.join("cfgd.yaml");
        std::fs::write(&config_path, SEED_CONFIG).expect("write seed config");
        std::fs::create_dir_all(dir.join("profiles")).expect("mk profiles");
        std::fs::write(
            dir.join("profiles/default.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec: {}\n",
        )
        .expect("write seed profile");
        let state_dir = dir.join("state");
        std::fs::create_dir_all(&state_dir).expect("mk state dir");
        Cli {
            config: config_path,
            config_explicit: false,
            profile_from_env: false,
            theme_from_env: false,
            profile: None,
            verbose: 0,
            quiet: true,
            no_color: true,
            color: crate::cli::ColorWhen::Auto,
            output: crate::cli::OutputFormatArg(OutputFormat::Table),
            list_envelope: false,
            hints: false,
            no_hints: false,
            theme: None,
            mask_env_values: None,
            migration_policy: None,
            update_policy: None,
            jsonpath: None,
            yes: false,
            state_dir: Some(state_dir),
            config_dir: None,
            cache_dir: None,
            runtime_dir: None,
            scope_arg: crate::cli::ScopeArg::User,
            command: None,
        }
    }

    fn config_has_source(cli: &Cli, name: &str) -> bool {
        let cfg = config::load_config(&cli.config).expect("reload config");
        cfg.spec.sources.iter().any(|s| s.name == name)
    }

    #[test]
    fn remove_rejects_keep_all_and_remove_all_together() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cli = cli_with_seeded_config(dir.path());
        let (printer, _cap) = Printer::for_test_doc();

        let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_source_remove(run, "acme", true, true, false, false)
        })
        .expect_err("keep_all + remove_all must conflict");
        drop(printer);

        let meta = err
            .downcast_ref::<crate::cli::CliErrorMeta>()
            .expect("must return CliErrorMeta");
        assert_eq!(meta.error_kind, "conflicting_flags", "got: {meta:?}");
    }

    #[test]
    fn remove_errors_when_source_absent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cli = cli_with_seeded_config(dir.path());
        let (printer, _cap) = Printer::for_test_doc();

        let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_source_remove(run, "nope", false, false, false, false)
        })
        .expect_err("absent source must error");
        drop(printer);

        let meta = err
            .downcast_ref::<crate::cli::CliErrorMeta>()
            .expect("must return CliErrorMeta");
        assert_eq!(meta.error_kind, "not_found", "got: {meta:?}");
        assert_eq!(meta.name, "nope");
    }

    #[test]
    fn remove_absent_source_with_ignore_not_found_emits_noop_doc() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cli = cli_with_seeded_config(dir.path());
        let (printer, cap) = Printer::for_test_doc();

        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_source_remove(run, "nope", false, false, false, true)
        })
        .expect("--ignore-not-found must succeed for an absent source");
        drop(printer);

        let doc = cap.json().expect("no-op removal must emit a Doc");
        assert_eq!(doc["name"], "nope");
        assert_eq!(doc["kind"], "source");
        assert_eq!(doc["removed"], false);
        assert_eq!(doc["reason"], "not_found");
    }

    #[test]
    fn remove_clean_source_reports_neutral_disposition_and_mutates_config() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cli = cli_with_seeded_config(dir.path());
        assert!(
            config_has_source(&cli, "acme"),
            "precondition: source present"
        );
        let (printer, cap) = Printer::for_test_doc();

        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_source_remove(run, "acme", false, false, false, false)
        })
        .expect("removing a source with no managed resources must succeed");
        drop(printer);

        let doc = cap.json().expect("removal must emit a Doc");
        assert_eq!(doc["name"], "acme");
        assert_eq!(doc["managedResources"], 0, "no managed resources → count 0");
        assert_eq!(
            doc["disposition"], "removed",
            "no-resource removal is the neutral 'removed' disposition"
        );
        assert_eq!(doc["cancelled"], false);

        assert!(
            !config_has_source(&cli, "acme"),
            "source must be gone from on-disk config after removal"
        );
    }

    #[test]
    fn removing_a_source_leaves_none_of_its_decisions_withholding_a_resource() {
        // A decision withholds its resource from every plan and apply, so a row
        // outliving its source is an invisible block on that path — the operator
        // has no source left to `cfgd decide` against, and a resource they keep
        // (or later declare themselves) would silently never be applied.
        let dir = tempfile::tempdir().expect("tempdir");
        let cli = cli_with_seeded_config(dir.path());
        let state = open_state_store(cli.state_dir.as_deref(), cli.scope()).expect("open state");
        state
            .upsert_pending_decision(
                "acme",
                "packages.brew.k9s",
                "recommended",
                "install",
                "v1",
                None,
            )
            .expect("seed pending decision");
        state
            .upsert_pending_decision(
                "acme",
                "files.~/.gitconfig",
                "recommended",
                "install",
                "v1",
                None,
            )
            .expect("seed second decision");
        state
            .resolve_decision("files.~/.gitconfig", "rejected")
            .expect("reject the second decision");
        drop(state);

        let (printer, _cap) = Printer::for_test_doc();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_source_remove(run, "acme", true, false, false, false)
        })
        .expect("removing a source must succeed");
        drop(printer);

        let state = open_state_store(cli.state_dir.as_deref(), cli.scope()).expect("reopen state");
        assert!(
            state
                .withheld_decisions()
                .expect("read withholding decisions")
                .is_empty(),
            "no decision of a removed source may keep withholding its resource"
        );
    }

    #[test]
    fn remove_with_keep_all_transfers_resources_to_local() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cli = cli_with_seeded_config(dir.path());

        // Seed state: one managed resource owned by source "acme".
        let state = open_state_store(cli.state_dir.as_deref(), cli.scope()).expect("open state");
        state
            .upsert_config_source(&cfgd_core::state::ConfigSourceUpsert {
                name: "acme",
                origin_url: "https://example.com/acme/dev.git",
                origin_branch: "main",
                last_commit: None,
                source_version: None,
                pinned_version: None,
                last_commit_signed: None,
            })
            .expect("seed config_source");
        state
            .upsert_managed_resource("file", "/etc/foo", "file", None, "acme", None, None)
            .expect("seed managed resource");
        drop(state);

        let (printer, cap) = Printer::for_test_doc();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_source_remove(run, "acme", true, false, false, false)
        })
        .expect("keep_all removal must succeed");
        drop(printer);

        let doc = cap.json().expect("removal must emit a Doc");
        assert_eq!(
            doc["disposition"], "kept",
            "--keep-all must report 'kept' disposition"
        );
        assert_eq!(
            doc["managedResources"], 1,
            "managed resource count must reflect the one seeded resource"
        );

        // The resource must now be re-owned by "local", not "acme".
        let state = open_state_store(cli.state_dir.as_deref(), cli.scope()).expect("reopen state");
        let res = state.managed_resources().expect("list resources");
        let foo = res
            .iter()
            .find(|r| r.resource_id == "/etc/foo")
            .expect("resource must still exist after keep-all");
        assert_eq!(
            foo.source, "local",
            "keep-all must transfer the resource to local ownership"
        );
        assert!(
            state
                .managed_resources_by_source("acme")
                .expect("query by source")
                .is_empty(),
            "no resource may remain owned by the removed source"
        );
    }

    /// Seed a source-owned `file` row pointing at a real file under `dir`,
    /// recorded with `recorded_hash`. Returns the file's resource id.
    fn seed_deployed_file(
        cli: &Cli,
        dir: &std::path::Path,
        contents: &str,
        recorded_hash: Option<&str>,
    ) -> String {
        let path = dir.join("deployed.conf");
        std::fs::write(&path, contents).expect("write deployed file");
        let id = cfgd_core::to_posix_string(&path);
        let state = open_state_store(cli.state_dir.as_deref(), cli.scope()).expect("open state");
        state
            .upsert_config_source(&cfgd_core::state::ConfigSourceUpsert {
                name: "acme",
                origin_url: "https://example.com/acme/dev.git",
                origin_branch: "main",
                last_commit: None,
                source_version: None,
                pinned_version: None,
                last_commit_signed: None,
            })
            .expect("seed config_source");
        state
            .upsert_managed_resource("file", &id, "file", None, "acme", recorded_hash, None)
            .expect("seed managed resource");
        id
    }

    #[test]
    fn a_hand_modified_file_warns_and_a_declined_confirm_leaves_everything_standing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cli = cli_with_seeded_config(dir.path());
        // Recorded as the bytes cfgd deployed; what is on disk now is not them.
        let id = seed_deployed_file(
            &cli,
            dir.path(),
            "edited by hand",
            Some(&cfgd_core::sha256_hex(b"as cfgd deployed it")),
        );

        let (printer, cap) =
            Printer::for_test_doc_with_prompt_responses(vec![PromptAnswer::Confirm(false)]);
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_source_remove(run, "acme", false, true, false, false)
        })
        .expect("a declined confirm is an abort");
        drop(printer);

        let human = cap.human();
        // The warning folds the home directory, and a Windows temp directory
        // sits under the user profile, so the row names the file in the
        // report's own spelling rather than the recorded id's.
        let named = cfgd_core::fold_home_in_text(&id);
        assert!(
            human.contains(&named),
            "the warning must name the modified file: {human}"
        );

        let doc = cap.json().expect("decline must emit a Doc");
        assert_eq!(doc["cancelled"], true, "a declined confirm must not remove");

        assert!(
            config_has_source(&cli, "acme"),
            "a declined confirm must leave the source in config"
        );
        let state = open_state_store(cli.state_dir.as_deref(), cli.scope()).expect("reopen state");
        assert!(
            !state
                .managed_resources_by_source("acme")
                .expect("query by source")
                .is_empty(),
            "a declined confirm must leave the recorded hash — the only record the file ever diverged"
        );
    }

    #[test]
    fn a_hand_modified_file_is_purged_without_a_prompt_under_yes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cli = cli_with_seeded_config(dir.path());
        seed_deployed_file(
            &cli,
            dir.path(),
            "edited by hand",
            Some(&cfgd_core::sha256_hex(b"as cfgd deployed it")),
        );

        // No seeded prompt answer: a test printer cannot prompt, so reaching a
        // confirm here would fail the command rather than pass silently.
        let (printer, cap) = Printer::for_test_doc();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_source_remove(run, "acme", false, true, true, false)
        })
        .expect("--yes must purge without asking");
        drop(printer);

        assert_eq!(cap.json().expect("Doc")["disposition"], "purged");
        let state = open_state_store(cli.state_dir.as_deref(), cli.scope()).expect("reopen state");
        assert!(
            state
                .managed_resources_by_source("acme")
                .expect("query by source")
                .is_empty(),
            "--yes must still purge the rows"
        );
    }

    #[test]
    fn an_unmodified_file_is_deleted_without_a_question() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cli = cli_with_seeded_config(dir.path());
        let id = seed_deployed_file(
            &cli,
            dir.path(),
            "as cfgd deployed it",
            Some(&cfgd_core::sha256_hex(b"as cfgd deployed it")),
        );

        let (printer, cap) = Printer::for_test_doc();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_source_remove(run, "acme", false, true, false, false)
        })
        .expect("an unmodified file must not stop to ask");
        drop(printer);

        let human = cap.human();
        assert!(!std::path::Path::new(&id).exists(), "{human}");
        assert!(!human.contains("Modified since"), "{human}");
        assert_eq!(cap.json().expect("Doc")["disposition"], "purged");
    }

    #[test]
    fn a_file_with_no_recorded_hash_is_left_in_place_without_a_question() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cli = cli_with_seeded_config(dir.path());
        // Whether the bytes are cfgd's or the user's is unknown, so they stay.
        let id = seed_deployed_file(&cli, dir.path(), "whatever is here now", None);

        let (printer, cap) = Printer::for_test_doc();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_source_remove(run, "acme", false, true, false, false)
        })
        .expect("a NULL last_hash must not stop to ask");
        drop(printer);

        let human = cap.human();
        assert!(std::path::Path::new(&id).exists(), "{human}");
        assert!(!human.contains("Modified since"), "{human}");
        assert!(human.contains("no record of the content"), "{human}");
        assert_eq!(cap.json().expect("Doc")["disposition"], "purged");
    }

    #[test]
    fn remove_with_remove_all_reports_purged_disposition() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cli = cli_with_seeded_config(dir.path());

        let state = open_state_store(cli.state_dir.as_deref(), cli.scope()).expect("open state");
        state
            .upsert_config_source(&cfgd_core::state::ConfigSourceUpsert {
                name: "acme",
                origin_url: "https://example.com/acme/dev.git",
                origin_branch: "main",
                last_commit: None,
                source_version: None,
                pinned_version: None,
                last_commit_signed: None,
            })
            .expect("seed config_source");
        state
            .upsert_managed_resource("file", "/etc/bar", "file", None, "acme", None, None)
            .expect("seed managed resource");
        drop(state);

        let (printer, cap) = Printer::for_test_doc();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_source_remove(run, "acme", false, true, false, false)
        })
        .expect("remove_all removal must succeed");
        drop(printer);

        let doc = cap.json().expect("removal must emit a Doc");
        assert_eq!(
            doc["disposition"], "purged",
            "--remove-all must report 'purged' disposition"
        );
        assert_eq!(doc["managedResources"], 1);

        // The config_source row is removed.
        let state = open_state_store(cli.state_dir.as_deref(), cli.scope()).expect("reopen state");
        assert!(
            state
                .config_sources()
                .expect("list config sources")
                .iter()
                .all(|s| s.name != "acme"),
            "remove must delete the config_source row for the source"
        );
        // --remove-all ("purged") must delete the managed_resource rows owned by
        // the source, not leave them orphaned under a config_source that no
        // longer exists.
        let still_owned = state
            .managed_resources_by_source("acme")
            .expect("query by source");
        assert!(
            still_owned.is_empty(),
            "--remove-all must purge the managed_resource rows, leaving none owned by the removed source"
        );
        // And nothing should have been silently re-homed to local either.
        assert!(
            state
                .managed_resources_by_source("local")
                .expect("query local")
                .iter()
                .all(|r| r.resource_id != "/etc/bar"),
            "purged resources must not reappear under local management"
        );
    }

    /// A git repository at `dir/<at>` holding a source `name` that offers
    /// `profiles`, each a name and the body of its `spec`.
    fn source_repo(
        dir: &std::path::Path,
        at: &str,
        name: &str,
        profiles: &[(&str, &str)],
    ) -> std::path::PathBuf {
        let repo_dir = dir.join(at);
        let profiles_dir = repo_dir.join("profiles");
        std::fs::create_dir_all(&profiles_dir).expect("mk source repo");
        let mut offered = String::new();
        for (profile, spec) in profiles {
            offered.push_str(&format!("      - {profile}\n"));
            std::fs::write(
                profiles_dir.join(format!("{profile}.yaml")),
                format!("apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: {profile}\nspec:\n{spec}"),
            )
            .expect("write source profile");
        }
        std::fs::write(
            repo_dir.join("cfgd-source.yaml"),
            format!("apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: {name}\nspec:\n  provides:\n    profiles:\n{offered}"),
        )
        .expect("write source manifest");
        for args in [
            ["init", "-b", "master"].as_slice(),
            ["config", "user.email", "test@example.com"].as_slice(),
            ["config", "user.name", "Test"].as_slice(),
            // The host's own git config may sign every commit.
            ["config", "commit.gpgsign", "false"].as_slice(),
            ["add", "."].as_slice(),
            ["commit", "-m", "init"].as_slice(),
        ] {
            let out = cfgd_core::git_cmd_local()
                .args(args)
                .current_dir(&repo_dir)
                .output()
                .expect("git");
            assert!(out.status.success(), "git {args:?}: {out:?}");
        }
        repo_dir
    }

    /// A local git source named `acme` whose profile declares one env var and
    /// one alias of its own, subscribed to by a config whose local `default`
    /// profile declares a pair of its own. Returns the `Cli` and the path of
    /// that local profile.
    fn seed_source_declaring_entries(dir: &std::path::Path) -> (Cli, std::path::PathBuf) {
        let repo_dir = source_repo(
            dir,
            "source-repo",
            "acme",
            &[(
                "team",
                "  env:\n    - name: ACME_HOME\n      value: /opt/acme\n  aliases:\n    - name: acmed\n      command: acme deploy\n",
            )],
        );

        let mut cli = cli_with_seeded_config(dir);
        cli.cache_dir = Some(dir.join("cache"));
        std::fs::write(
            &cli.config,
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n  sources:\n    - name: acme\n      origin:\n        type: Git\n        url: {}\n        branch: master\n      subscription:\n        profile: team\n",
                cfgd_core::to_posix_string(&repo_dir)
            ),
        )
        .expect("write config");

        let profiles_dir = dir.join("profiles");
        std::fs::create_dir_all(&profiles_dir).expect("mk profiles");
        let local_profile = profiles_dir.join("default.yaml");
        std::fs::write(
            &local_profile,
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  env:\n    - name: MY_EDITOR\n      value: vim\n  aliases:\n    - name: ll\n      command: ls -la\n",
        )
        .expect("write local profile");

        let state = open_state_store(cli.state_dir.as_deref(), cli.scope()).expect("open state");
        state
            .upsert_config_source(&cfgd_core::state::ConfigSourceUpsert {
                name: "acme",
                origin_url: &cfgd_core::to_posix_string(&repo_dir),
                origin_branch: "master",
                last_commit: None,
                source_version: None,
                pinned_version: None,
                last_commit_signed: None,
            })
            .expect("seed config_source");
        for (rtype, id, owner) in [
            (
                cfgd_core::reconciler::ENV_VAR_RESOURCE_TYPE,
                "ACME_HOME",
                "acme",
            ),
            (cfgd_core::reconciler::ALIAS_RESOURCE_TYPE, "acmed", "acme"),
            (
                cfgd_core::reconciler::ENV_VAR_RESOURCE_TYPE,
                "MY_EDITOR",
                "local",
            ),
            (cfgd_core::reconciler::ALIAS_RESOURCE_TYPE, "ll", "local"),
        ] {
            state
                .upsert_managed_resource(
                    rtype,
                    id,
                    cfgd_core::reconciler::recorded_resource_kind(rtype, id),
                    None,
                    owner,
                    None,
                    None,
                )
                .expect("seed entry row");
        }
        drop(state);

        (cli, local_profile)
    }

    /// Fetch the source into this run's own cache, so the Keep arm's cache-only
    /// composition has the source's declarations to read.
    fn prime_source_cache(cli: &Cli) {
        let (printer, _cap) = Printer::for_test_doc();
        let startup = crate::cli::startup::StartupDocument::load(&cli.config);
        let ctx = RunContext::new(cli, &printer, &startup);
        let (cfg, _profile_name, local) = ctx.config_and_profile().expect("resolve local profile");
        crate::cli::helpers::compose_with_sources(
            &ctx,
            cfg,
            local,
            &printer,
            true,
            composition::ConstraintMode::Enforce,
        )
        .expect("prime the source cache");
    }

    fn entry_names(doc: &cfgd_core::config::ProfileDocument) -> (Vec<String>, Vec<String>) {
        (
            doc.spec.env.iter().map(|e| e.name.clone()).collect(),
            doc.spec.aliases.iter().map(|a| a.name.clone()).collect(),
        )
    }

    fn recorded_ids(cli: &Cli, source: &str) -> Vec<String> {
        let state = open_state_store(cli.state_dir.as_deref(), cli.scope()).expect("reopen state");
        state
            .managed_resources_by_source(source)
            .expect("query by source")
            .into_iter()
            .map(|r| r.resource_id)
            .collect()
    }

    /// Keep: the departing source's own env var and alias are written into the
    /// local profile, so the next apply still has a declaration behind the rows
    /// it re-owned, and the operator's own pair is untouched.
    #[test]
    #[serial_test::serial]
    fn keep_all_copies_the_sources_entries_into_the_local_profile() {
        let dir = tempfile::tempdir().expect("tempdir");
        let _allow =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
        let (cli, local_profile) = seed_source_declaring_entries(dir.path());
        prime_source_cache(&cli);

        let (printer, cap) = Printer::for_test_doc();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_source_remove(run, "acme", true, false, false, false)
        })
        .expect("keep-all removal must succeed");
        drop(printer);
        assert_eq!(cap.json().expect("Doc")["disposition"], "kept");

        let doc = config::load_profile(&local_profile).expect("reload local profile");
        let (env, aliases) = entry_names(&doc);
        assert!(
            env.contains(&"ACME_HOME".to_string()),
            "the source's env var must be copied into the local profile: {env:?}"
        );
        assert!(
            aliases.contains(&"acmed".to_string()),
            "the source's alias must be copied into the local profile: {aliases:?}"
        );
        assert!(
            env.contains(&"MY_EDITOR".to_string()) && aliases.contains(&"ll".to_string()),
            "the operator's own entries must survive the copy: {env:?} {aliases:?}"
        );

        assert!(
            recorded_ids(&cli, "acme").is_empty(),
            "no row may still be attributed to the removed source"
        );
        let local = recorded_ids(&cli, "local");
        for id in ["ACME_HOME", "acmed", "MY_EDITOR", "ll"] {
            assert!(
                local.contains(&id.to_string()),
                "{id} must read back under local management: {local:?}"
            );
        }
    }

    /// A source holding a file, a package, an env var and an alias, with the
    /// file's id.
    fn seed_each_kind(dir: &std::path::Path) -> (Cli, std::path::PathBuf, String) {
        let (cli, local_profile) = seed_source_declaring_entries(dir);
        prime_source_cache(&cli);
        let deployed = "as cfgd deployed it";
        let hash = cfgd_core::sha256_hex(deployed.as_bytes());
        let id = seed_deployed_file(&cli, dir, deployed, Some(&hash));
        let state = open_state_store(cli.state_dir.as_deref(), cli.scope()).expect("open state");
        state
            .upsert_managed_resource(
                "package",
                "brew/jq",
                "package",
                Some("brew"),
                "acme",
                None,
                None,
            )
            .expect("seed package row");
        (cli, local_profile, id)
    }

    /// The source [`seed_each_kind`] makes, removed with `answers` given at the
    /// prompts, over the file's id and whatever the removal reported.
    fn remove_answering(
        dir: &std::path::Path,
        answers: &[&str],
    ) -> (Cli, std::path::PathBuf, String, serde_json::Value, String) {
        let (cli, local_profile, id) = seed_each_kind(dir);
        let answers = answers
            .iter()
            .map(|answer| PromptAnswer::Select(answer.to_string()))
            .collect();
        let (printer, cap) = Printer::for_test_doc_with_prompt_responses(answers);
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_source_remove(run, "acme", false, false, false, false)
        })
        .expect("an answered removal must succeed");
        drop(printer);
        (
            cli,
            local_profile,
            id,
            cap.json().expect("Doc"),
            cap.human(),
        )
    }

    #[test]
    #[serial_test::serial]
    fn each_kind_of_resource_is_kept_or_removed_as_answered() {
        let _allow =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
        // Files, packages, env vars and aliases, in the order they are asked.
        for (files, packages, entries) in [
            ("Remove", "Keep", "Keep"),
            ("Keep", "Remove", "Remove"),
            ("Remove", "Remove", "Keep"),
        ] {
            let dir = tempfile::tempdir().expect("tempdir");
            let (cli, profile, id, doc, human) = remove_answering(
                dir.path(),
                &["Choose for each kind of resource", files, packages, entries],
            );
            let case = format!("{files}/{packages}/{entries}: {human}");
            assert_eq!(doc["disposition"], "mixed", "{case}");
            assert_eq!(doc["managedResources"], 4, "{case}");
            assert!(!config_has_source(&cli, "acme"), "{case}");
            assert!(recorded_ids(&cli, "acme").is_empty(), "{case}");

            let local = recorded_ids(&cli, "local");
            let kept = files == "Keep";
            assert_eq!(std::path::Path::new(&id).exists(), kept, "{case}");
            assert_eq!(local.contains(&id), kept, "{case}");
            // A tracked package nothing declares is what the next apply
            // uninstalls, so a kept one has no row.
            let uninstalls = packages == "Remove";
            assert_eq!(local.contains(&"brew/jq".to_string()), uninstalls, "{case}");
            assert_eq!(human.contains("no longer managed"), !uninstalls, "{case}");

            let (env, aliases) =
                entry_names(&config::load_profile(&profile).expect("reload local profile"));
            let kept = entries == "Keep";
            for (declared, name) in [(&env, "ACME_HOME"), (&aliases, "acmed")] {
                assert_eq!(declared.iter().any(|n| n == name), kept, "{case}");
                assert_eq!(local.iter().any(|n| n == name), kept, "{case}");
            }
        }
    }

    /// The command to run again carries no `--remove-all`: that flag would
    /// remove the packages the operator just chose to keep.
    #[test]
    #[serial_test::serial]
    fn a_file_left_after_a_mixed_answer_names_the_plain_command_to_run_again() {
        let _allow =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
        let dir = tempfile::tempdir().expect("tempdir");
        let (cli, _profile, id) = seed_each_kind(dir.path());
        // The displaced original cannot go back over a directory holding a
        // file of the user's.
        let target = std::path::Path::new(&id);
        std::fs::write(crate::cli::cfgd_backup_path(target, ""), "original").expect("sidecar");
        std::fs::remove_file(target).expect("drop the deployed file");
        std::fs::create_dir(target).expect("directory in its place");
        std::fs::write(target.join("mine"), "mine").expect("user file");

        let answers = ["Choose for each kind of resource", "Remove", "Keep", "Keep"]
            .map(|answer| PromptAnswer::Select(answer.to_string()));
        let (printer, _cap) = Printer::for_test_doc_with_prompt_responses(answers.to_vec());
        let error = crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_source_remove(run, "acme", false, false, false, false)
        })
        .expect_err("a file that stays must fail the removal");

        assert_eq!(
            error.to_string(),
            "Source 'acme' was not removed: 1 file could not be taken back. Fix what is named \
             above, then run `cfgd source remove acme` again"
        );
        assert!(config_has_source(&cli, "acme"));
        assert!(target.join("mine").exists());
    }

    #[test]
    #[serial_test::serial]
    fn cancelling_at_a_later_kind_changes_nothing() {
        let _allow =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
        let dir = tempfile::tempdir().expect("tempdir");
        let (cli, profile, id, doc, human) = remove_answering(
            dir.path(),
            &[
                "Choose for each kind of resource",
                "Remove",
                "Keep",
                "Cancel (abort remove)",
            ],
        );
        assert_eq!(doc["cancelled"], true, "{human}");
        assert!(config_has_source(&cli, "acme"), "{human}");
        assert!(std::path::Path::new(&id).exists(), "{human}");
        assert_eq!(recorded_ids(&cli, "acme").len(), 4, "{human}");
        let (env, _) = entry_names(&config::load_profile(&profile).expect("reload profile"));
        assert!(!env.contains(&"ACME_HOME".to_string()), "{human}");
    }

    /// Remove: the source's rows leave the store and its declarations never
    /// reach the local profile, while the entries the operator declared
    /// themselves keep both their declaration and their row.
    #[test]
    fn remove_all_drops_the_sources_entry_rows_and_leaves_the_local_ones_standing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (cli, local_profile) = seed_source_declaring_entries(dir.path());

        // No seeded prompt answer and no --yes: an entry row names nothing on
        // disk, so this arm has nothing to stop and ask about.
        let (printer, cap) = Printer::for_test_doc();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_source_remove(run, "acme", false, true, false, false)
        })
        .expect("remove-all removal must succeed");
        drop(printer);
        assert_eq!(cap.json().expect("Doc")["disposition"], "purged");

        let doc = config::load_profile(&local_profile).expect("reload local profile");
        let (env, aliases) = entry_names(&doc);
        assert!(
            !env.contains(&"ACME_HOME".to_string()) && !aliases.contains(&"acmed".to_string()),
            "a removed source's declarations must not be written into the local profile: {env:?} {aliases:?}"
        );
        assert!(
            env.contains(&"MY_EDITOR".to_string()) && aliases.contains(&"ll".to_string()),
            "the operator's own entries must be left alone: {env:?} {aliases:?}"
        );

        assert!(
            recorded_ids(&cli, "acme").is_empty(),
            "every row the removed source owned must leave the store"
        );
        let mut local = recorded_ids(&cli, "local");
        local.sort();
        assert_eq!(
            local,
            vec!["MY_EDITOR".to_string(), "ll".to_string()],
            "the locally owned rows must still stand, and nothing else"
        );
    }

    #[test]
    fn remove_interactive_cancel_leaves_source_intact() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cli = cli_with_seeded_config(dir.path());

        let state = open_state_store(cli.state_dir.as_deref(), cli.scope()).expect("open state");
        state
            .upsert_config_source(&cfgd_core::state::ConfigSourceUpsert {
                name: "acme",
                origin_url: "https://example.com/acme/dev.git",
                origin_branch: "main",
                last_commit: None,
                source_version: None,
                pinned_version: None,
                last_commit_signed: None,
            })
            .expect("seed config_source");
        state
            .upsert_managed_resource("file", "/etc/baz", "file", None, "acme", None, None)
            .expect("seed managed resource");
        drop(state);

        // Seed the interactive select to choose the "Cancel" option.
        let (printer, cap) =
            Printer::for_test_doc_with_prompt_responses(vec![PromptAnswer::Select(
                "Cancel (abort remove)".into(),
            )]);
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_source_remove(run, "acme", false, false, false, false)
        })
        .expect("cancel path must return Ok");
        drop(printer);

        let doc = cap.json().expect("cancel must emit a Doc");
        assert_eq!(doc["cancelled"], true, "cancel must set cancelled=true");
        assert_eq!(doc["managedResources"], 1);

        assert!(
            config_has_source(&cli, "acme"),
            "cancel must leave the source in config untouched"
        );
    }

    #[test]
    fn remove_interactive_keep_choice_transfers_to_local() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cli = cli_with_seeded_config(dir.path());

        let state = open_state_store(cli.state_dir.as_deref(), cli.scope()).expect("open state");
        state
            .upsert_config_source(&cfgd_core::state::ConfigSourceUpsert {
                name: "acme",
                origin_url: "https://example.com/acme/dev.git",
                origin_branch: "main",
                last_commit: None,
                source_version: None,
                pinned_version: None,
                last_commit_signed: None,
            })
            .expect("seed config_source");
        state
            .upsert_managed_resource("file", "/etc/keepme", "file", None, "acme", None, None)
            .expect("seed managed resource");
        drop(state);

        let (printer, cap) =
            Printer::for_test_doc_with_prompt_responses(vec![PromptAnswer::Select(
                "Keep all (resources become locally managed)".into(),
            )]);
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_source_remove(run, "acme", false, false, false, false)
        })
        .expect("keep choice must return Ok");
        drop(printer);

        let doc = cap.json().expect("keep must emit a Doc");
        assert_eq!(doc["disposition"], "kept");
        assert_eq!(doc["cancelled"], false);
        assert!(
            !config_has_source(&cli, "acme"),
            "keep still removes the source from config (resources transferred, not the subscription)"
        );

        let state = open_state_store(cli.state_dir.as_deref(), cli.scope()).expect("reopen state");
        let res = state.managed_resources().expect("list");
        let r = res
            .iter()
            .find(|r| r.resource_id == "/etc/keepme")
            .expect("resource retained");
        assert_eq!(r.source, "local", "keep choice transfers resource to local");
    }

    /// The two verbs that end a subscription and keep what it managed.
    const KEEPING_VERBS: [&str; 3] = ["remove --keep-all", "remove, Keep at the prompt", "replace"];

    fn end_keeping(cli: &Cli, verb: &str, new_url: &str) -> anyhow::Result<()> {
        let (printer, _cap) = if verb == "remove, Keep at the prompt" {
            Printer::for_test_doc_with_prompt_responses(vec![PromptAnswer::Select(
                "Keep all (resources become locally managed)".into(),
            )])
        } else {
            Printer::for_test_doc()
        };
        crate::cli::RunContext::for_test(cli, &printer, |run| match verb {
            "replace" => super::super::cmd_source_replace(run, "acme", new_url),
            _ => cmd_source_remove(
                run,
                "acme",
                verb == "remove --keep-all",
                false,
                false,
                false,
            ),
        })
    }

    /// Everything on this machine that names the subscription `acme`.
    fn subscription_records(cli: &Cli) -> (Vec<u8>, String, String) {
        let state = open_state_store(cli.state_dir.as_deref(), cli.scope()).expect("reopen state");
        let rows = format!(
            "{:?}\n{:?}\n{:?}\n{:?}",
            state.managed_resources().expect("rows"),
            state.config_source_by_name("acme").expect("source row"),
            state.source_config_hash("acme").expect("hash"),
            state.pending_decisions().expect("decisions"),
        );
        let checkout = std::fs::read_to_string(
            cli.cache_dir
                .as_deref()
                .expect("cache dir")
                .join("sources/acme/.git/config"),
        )
        .expect("the cached checkout");
        let lock = std::fs::read_to_string(config_dir(cli).join("sources.lock")).expect("lock");
        (
            std::fs::read(&cli.config).expect("config"),
            rows,
            format!("{checkout}{lock}"),
        )
    }

    /// `acme` subscribed, cached, locked and with a decision waiting, beside a
    /// second repository to replace it with. Returns the new repository's URL.
    fn seed_replaceable_source(dir: &std::path::Path) -> (Cli, std::path::PathBuf, String) {
        let (cli, local_profile) = seed_source_declaring_entries(dir);
        prime_source_cache(&cli);
        let state = open_state_store(cli.state_dir.as_deref(), cli.scope()).expect("open state");
        state
            .upsert_pending_decision(
                "acme",
                "packages.brew.jq",
                "recommended",
                "install",
                "jq",
                None,
            )
            .expect("seed decision");
        state
            .set_source_config_hash("acme", "abc")
            .expect("seed hash");
        cfgd_core::update_source_lock_entry(
            &config_dir(&cli),
            cfgd_core::config::SourceLockEntry {
                name: "acme".into(),
                url: "https://example.com/acme/dev.git".into(),
                pin_version: None,
                resolved_ref: None,
                resolved_commit: "a".repeat(40),
                locked_at: "2026-01-01T00:00:00Z".into(),
            },
        )
        .expect("seed lock");
        let new = source_repo(dir, "new-repo", "newco", &[("team", "  env: []\n")]);
        (cli, local_profile, cfgd_core::to_posix_string(&new))
    }

    /// Ending a subscription is one step: a state write that fails after the
    /// new source was fetched and validated leaves the config, the rows, the
    /// decisions, the lock entry and the checkout as they were.
    #[test]
    #[serial_test::serial]
    fn a_state_write_that_fails_leaves_the_subscription_whole() {
        let _allow =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
        for verb in KEEPING_VERBS {
            let dir = tempfile::tempdir().expect("tempdir");
            let (cli, _, new_url) = seed_replaceable_source(dir.path());
            let before = subscription_records(&cli);
            // The decision rows are the last thing dropped, so every earlier
            // write of the swap has already run when this one is refused.
            rusqlite::Connection::open(
                dir.path()
                    .join("state")
                    .join(cfgd_core::state::STATE_DB_FILENAME),
            )
            .and_then(|db| {
                db.execute_batch(
                    "CREATE TRIGGER refuse BEFORE DELETE ON pending_decisions
                     BEGIN SELECT RAISE(ABORT, 'disk says no'); END;",
                )
            })
            .expect("install the failing trigger");

            let err = end_keeping(&cli, verb, &new_url).expect_err(verb);
            assert!(
                format!("{err:#}").contains("disk says no"),
                "{verb}: {err:#}"
            );
            assert!(subscription_records(&cli) == before, "{verb}");
        }
    }

    /// The config write is the last step of every verb that starts or ends a
    /// subscription, so its refusal takes the state writes back with it.
    #[test]
    #[serial_test::serial]
    fn a_config_write_that_fails_rolls_the_state_writes_back() {
        let _allow =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
        for verb in ["add", "replace", "remove --keep-all", "remove --remove-all"] {
            let dir = tempfile::tempdir().expect("tempdir");
            let (cli, _, new_url) = seed_replaceable_source(dir.path());

            let (printer, _cap) = Printer::for_test_doc();
            let startup = crate::cli::startup::StartupDocument::load(&cli.config);
            let run = RunContext::new(&cli, &printer, &startup);
            run.config().expect("the run has read its config");
            // Another process leaves the file half-written meanwhile.
            std::fs::write(&cli.config, "spec: {").expect("concurrent edit");
            let before = subscription_records(&cli);

            let err = match verb {
                "add" => super::super::cmd_source_add(
                    &run,
                    &SourceAddArgs {
                        url: new_url,
                        name: Some("newco".into()),
                        branch: None,
                        source_profile: Some("team".into()),
                        accept_recommended: false,
                        priority: None,
                        opt_in: Vec::new(),
                        sync_interval: None,
                        auto_apply: false,
                        pin_version: None,
                        require_signed_commits: false,
                        allow_scripts: false,
                        yes: true,
                    },
                ),
                "replace" => super::super::cmd_source_replace(&run, "acme", &new_url),
                _ => {
                    let keep = verb == "remove --keep-all";
                    cmd_source_remove(&run, "acme", keep, !keep, true, false)
                }
            }
            .expect_err(verb);
            assert!(
                format!("{err:#}").contains("while parsing a flow node"),
                "{verb}: {err:#}"
            );
            assert!(subscription_records(&cli) == before, "{verb}");
            let state = open_state_store(cli.state_dir.as_deref(), cli.scope()).expect("state");
            let added = state.config_source_by_name("newco").expect("row");
            assert!(added.is_none(), "{verb}");
        }
    }

    /// A replace overwrites the entry where it stands and drops what the old
    /// source raised.
    #[test]
    #[serial_test::serial]
    fn a_replace_keeps_the_entrys_place_in_the_list() {
        let dir = tempfile::tempdir().expect("tempdir");
        let _allow =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
        let (cli, _, new_url) = seed_replaceable_source(dir.path());
        let mut after = SourceManager::build_source_spec("zeta", "https://example.com/z.git", None);
        after.subscription.priority = 3;
        add_source_to_config(&cli.config, &after).expect("second source");

        end_keeping(&cli, "replace", &new_url).expect("replace");

        let cfg = config::load_config(&cli.config).expect("reload");
        let listed: Vec<_> = cfg
            .spec
            .sources
            .iter()
            .map(|s| (s.name.as_str(), s.origin.url.as_str()))
            .collect();
        assert_eq!(
            listed,
            [
                ("acme", new_url.as_str()),
                ("zeta", "https://example.com/z.git")
            ]
        );
        let state = open_state_store(cli.state_dir.as_deref(), cli.scope()).expect("state");
        assert!(state.pending_decisions().expect("decisions").is_empty());
        assert!(state.source_config_hash("acme").expect("hash").is_none());
        let row = state.config_source_by_name("acme").expect("row");
        assert_eq!(row.expect("the new source's row").origin_url, new_url);
        let lock = cfgd_core::sources::load_sources_lockfile(&config_dir(&cli)).expect("lock");
        assert_eq!(lock.sources[0].url, new_url);
    }

    /// The copy of a source's own entries runs ahead of every state write, so a
    /// cached manifest that does not parse fails the command with the rows
    /// still the source's, and a second run copies them.
    #[test]
    #[serial_test::serial]
    fn a_failed_entry_copy_leaves_the_rows_for_the_next_attempt() {
        let _allow =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
        for verb in KEEPING_VERBS {
            let dir = tempfile::tempdir().expect("tempdir");
            let (cli, local_profile, new_url) = seed_replaceable_source(dir.path());
            let manifest = dir.path().join("cache/sources/acme/cfgd-source.yaml");
            let good = std::fs::read(&manifest).expect("cached manifest");
            std::fs::write(&manifest, "kind: [").expect("break the manifest");
            let before = subscription_records(&cli);

            end_keeping(&cli, verb, &new_url).expect_err(verb);
            assert!(subscription_records(&cli) == before, "{verb}");

            std::fs::write(&manifest, good).expect("mend the manifest");
            end_keeping(&cli, verb, &new_url).expect(verb);
            let (env, aliases) =
                entry_names(&config::load_profile(&local_profile).expect("local profile"));
            assert!(env.contains(&"ACME_HOME".into()), "{verb}: {env:?}");
            assert!(aliases.contains(&"acmed".into()), "{verb}: {aliases:?}");
        }
    }

    /// The old subscription's profile is refused ahead of every write when the
    /// new source does not offer it.
    #[test]
    #[serial_test::serial]
    fn a_replace_refuses_a_profile_the_new_source_does_not_offer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let _allow =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
        let (cli, _, _) = seed_replaceable_source(dir.path());
        let other = source_repo(
            dir.path(),
            "other-repo",
            "other",
            &[("web", "  env: []\n"), ("ops", "  env: []\n")],
        );
        let url = cfgd_core::to_posix_string(&other);
        let before = subscription_records(&cli);

        let err = end_keeping(&cli, "replace", &url).expect_err("no profile 'team'");
        assert_eq!(
            err.to_string(),
            format!("The source at {url} has no profile 'team'; it provides web, ops")
        );
        assert_eq!(
            crate::cli::exit_code_for_anyhow(&err),
            cfgd_core::exit::ExitCode::NotFound
        );
        assert!(subscription_records(&cli) == before);
    }

    /// An old subscription naming no profile takes the one chosen for the new
    /// source, and the old origin's host-key policy comes along.
    #[test]
    #[serial_test::serial]
    fn a_replace_keeps_the_profile_it_selected_and_the_host_key_policy() {
        let dir = tempfile::tempdir().expect("tempdir");
        let _allow =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
        let (cli, _, new_url) = seed_replaceable_source(dir.path());
        let text = std::fs::read_to_string(&cli.config).expect("config");
        std::fs::write(
            &cli.config,
            text.replace("      subscription:\n        profile: team\n", "")
                .replace(
                    "        branch: master\n",
                    "        branch: master\n        sshStrictHostKeyChecking: Yes\n",
                ),
        )
        .expect("rewrite config");

        end_keeping(&cli, "replace", &new_url).expect("replace");

        let cfg = config::load_config(&cli.config).expect("reload");
        let source = &cfg.spec.sources[0];
        assert_eq!(source.subscription.profile.as_deref(), Some("team"));
        assert_eq!(
            source.origin.ssh_strict_host_key_checking,
            config::SshHostKeyPolicy::Yes
        );
    }

    /// A new source whose commits fail the carried signature demand is refused
    /// with the old subscription untouched.
    #[test]
    #[serial_test::serial]
    fn a_replace_refused_for_its_signature_changes_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let _allow =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
        let (cli, _, new_url) = seed_replaceable_source(dir.path());
        let text = std::fs::read_to_string(&cli.config).expect("config");
        std::fs::write(
            &cli.config,
            text.replace(
                "        profile: team\n",
                "        profile: team\n        requireSignedCommits: true\n",
            ),
        )
        .expect("rewrite config");
        let before = subscription_records(&cli);

        let err = end_keeping(&cli, "replace", &new_url).expect_err("the commit is unsigned");
        let err = err.to_string();
        // The URL marks the refusal as the new source's: the cached old one is
        // unsigned as well.
        assert!(err.contains(&new_url), "{err}");
        assert!(err.contains("HEAD commit is not signed"), "{err}");
        assert!(subscription_records(&cli) == before);
    }
}
