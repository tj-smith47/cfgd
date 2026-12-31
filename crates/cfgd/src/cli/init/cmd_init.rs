use std::path::Path;

use cfgd_core::PathDisplayExt;
use cfgd_core::output::{Doc, Printer, Role};
use serde::Serialize;

use super::source::{clone_into, is_clonable_source, plan_from, resolve_from};
use super::*;

/// The role a no-home refusal names for `init`'s positional path.
const INIT_PATH_ROLE: &str = "init directory";

// ─────────────────────────────────────────────────────
// cfgd init — pure scaffolding
// ─────────────────────────────────────────────────────

pub struct InitArgs<'a> {
    pub path: Option<&'a str>,
    pub from: Option<&'a str>,
    /// `None` takes the remote's default branch.
    pub branch: Option<&'a str>,
    pub name: Option<&'a str>,
    pub apply: bool,
    pub dry_run: bool,
    pub yes: bool,
    pub install_daemon: bool,
    pub theme: Option<&'a str>,
    pub apply_profile: Option<&'a str>,
    /// The `spec.hostProfiles` entry to bind this machine to (`--host-profile`).
    pub host_profile: Option<&'a str>,
    /// The global `--profile`, baked into an installed daemon's command line
    /// the way `cfgd daemon install` bakes it.
    pub daemon_profile: Option<&'a str>,
    pub apply_modules: &'a [String],
    pub cache_dir: Option<&'a Path>,
    pub state_dir: Option<&'a Path>,
    pub runtime_dir: Option<&'a Path>,
    pub scope: cfgd_core::Scope,
    pub on_conflict: crate::cli::OnConflict,
    /// What this invocation brings to the migration gate, which init runs
    /// against the config it wrote.
    pub migration_gate: crate::cli::config_schema::GateInvocation<'a>,
}

/// Structured-output payload for `cfgd init`. Drives `-o json|yaml|jsonpath|template`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InitOutput {
    pub(crate) target_dir: String,
    /// The `spec.hostProfiles` entry this machine runs once init is done (under
    /// `--dry-run`, the one the preview ran).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) host_profile: Option<String>,
}

/// Scaffold a new cfgd configuration repository.
pub fn cmd_init(
    printer: &Printer,
    startup: &crate::cli::startup::StartupDocument,
    args: &InitArgs<'_>,
) -> anyhow::Result<()> {
    // `section` (not `heading`) so every line this phase prints — the
    // prerequisite check, the clone/scaffold narration, the final
    // "Initialized at" — indents under it like every other phase heading.
    // `depth_inheritance` covers the helpers below (`check_prerequisites`,
    // `resolve_from`/`clone_into`, `scaffold`) that keep their `&Printer`
    // signature and call `printer.status_simple`/`hint` directly rather than
    // through a bound `SectionGuard`.
    // heading-first-ok: the clone paints its own live window beneath the
    // committed header, so this frame reports the wait it opened
    // name-row-ok: `cfgd` is the product's own name, lowercase everywhere.
    let init_section = printer.section("Initialize cfgd");
    // The clone below runs inside a live output window, which paints beneath
    // the last committed line — a heading still deferred to its first status
    // would be written after the output it introduces.
    //
    // heading-first-ok: committing the header IS what puts the clone's window
    // under the title
    init_section.commit_header();
    let init_depth = printer.depth_inheritance();

    // 1. Determine target directory and whether --from did a fresh clone.
    // The `--from` value is resolved ONCE here — an existing path stays a path,
    // a GitHub `owner/repo` shorthand becomes a clone URL — so the clone below
    // and the classification further down judge the same string.
    let from = args
        .from
        .map(|f| cfgd_core::resolve_repo_reference(f).map(|r| r.into_owned()))
        .transpose()?;
    let from_used = from.is_some();
    // A clonable `--from` names the directory itself, on the clone row or the
    // `Already initialized` one `resolve_from` prints; the closing row below
    // is for the run that scaffolded, not a restatement of the row above it.
    let destination_named_by_clone = match from.as_deref() {
        Some(from) => is_clonable_source(from)?,
        None => false,
    };
    let explicit_path = args
        .path
        // home-refusal-ok: `init`'s destination argument, refused before the verb writes or plans
        // anything
        .map(|p| cfgd_core::expand_tilde(Path::new(p), INIT_PATH_ROLE))
        .transpose()?;
    // Where this run would materialise, and every refusal that answer earns,
    // settled before the prerequisite check below puts a package manager to
    // work: an install is the one thing this verb cannot take back, and a run
    // that was always going to refuse must refuse first.
    // positional-destination-ok: `init` takes its destination as a positional
    // argument, so there is no `--config` to read it from.
    let planned_dir = match from.as_deref() {
        Some(from) => plan_from(from, explicit_path.as_deref())?,
        None => match explicit_path.clone() {
            Some(p) => p,
            None => std::env::current_dir()?,
        },
    };

    // 2. Check if already initialized
    // When --from is used, resolve_from handles the "already initialized" case
    // and the clone creates the config document — skip this check to reach the apply step
    if let Some(document) = super::source::held_config_document(&planned_dir).filter(|_| !from_used)
    {
        let mut row = printer.status(
            Role::Info,
            format!(
                "Already initialized at {}",
                cfgd_core::fold_home_in_text(&planned_dir.display_posix())
            ),
        );
        if let Some(detail) = super::source::checkout_detail(&planned_dir) {
            row = row.detail(detail);
        }
        drop(row);
        crate::cli::config_schema::gate_document_for_run(
            printer,
            &args.migration_gate,
            &document,
            startup,
        )?;
        // A machine moving onto a config it already holds still gets the entry
        // it named; without `--host-profile` a re-run stays as quiet as before.
        let mut host_profile = None;
        if args.host_profile.is_some()
            && let Some(selection) = init_host_selection(&document, &document, args, printer)?
        {
            host_profile = persist_init_binding(printer, args, &document, &selection, None)?;
        }
        let output = InitOutput {
            target_dir: cfgd_core::to_posix_string(&planned_dir),
            host_profile,
        };
        printer.emit(Doc::new().with_data(&output));
        return Ok(());
    }

    // A preview asks nothing, and a directory that already holds a config is
    // left as it is until the plan is known, which may have nothing to apply,
    // unless this run was given something to write into it.
    let should_apply = should_run_apply(args.apply, args.apply_profile, args.apply_modules);
    let writes_document = args.name.is_some()
        || args.theme.is_some()
        || args.apply_profile.is_some()
        || args.host_profile.is_some()
        || super::source::held_config_document(&planned_dir).is_none();
    if should_apply && !args.dry_run && writes_document {
        crate::cli::error::refuse_unattended_apply(printer, args.yes)?;
    }

    // 3. Get the one tool the scaffold and the clone both need, now that every
    // refusal this run could have earned is behind it.
    if args.dry_run {
        if !cfgd_core::command_available("git") {
            printer.status_simple(Role::Pending, "Would install git");
        }
    } else if !check_prerequisites(printer) {
        // git is a hard prerequisite: without it init scaffolds nothing, so it must exit
        // non-zero rather than let a chained `cfgd init && cfgd apply` proceed on a false
        // success. check_prerequisites has already printed the error and install hint, so
        // the exit renders nothing new.
        let output = InitOutput {
            target_dir: args.path.unwrap_or("").to_string(),
            host_profile: None,
        };
        printer.emit(Doc::new().with_data(&output));
        return Err(crate::cli::reported_exit(cfgd_core::exit::ExitCode::Error));
    }

    let clonable = from.as_deref().filter(|_| destination_named_by_clone);
    let holds_config = super::source::held_config_document(&planned_dir).is_some();
    let fresh_clone = clonable.is_some() && !holds_config;
    // A preview makes everything it needs in here, and it goes when the run ends.
    let scratch = args
        .dry_run
        .then(|| {
            tempfile::Builder::new()
                .prefix("cfgd-init-preview")
                .tempdir()
        })
        .transpose()?;
    // What the clone or scaffold would hold, when this preview needs one.
    let preview_config = scratch
        .as_ref()
        .filter(|_| !holds_config && !(clonable.is_some() && planned_dir.join(".git").exists()))
        .map(|dir| dir.path().join("config"));
    let target_dir = match (&preview_config, clonable) {
        (Some(clone), Some(url)) => {
            super::source::clone_for_preview(clone, &planned_dir, url, args.branch, printer)?;
            clone.clone()
        }
        (Some(_), None) => planned_dir.clone(),
        (None, _) => match from.as_deref() {
            // positional-destination-ok: `init` takes its destination as a positional
            // argument, so there is no `--config` to read it from.
            Some(from) => resolve_from(from, explicit_path.as_deref(), args.branch, printer)?,
            None => planned_dir.clone(),
        },
    };

    // 4. Create the directory if it is not there, then clone or scaffold
    if !args.dry_run && !target_dir.exists() {
        std::fs::create_dir_all(&target_dir)?;
    }
    // When --from is a git source, resolve_from already cloned it above.
    // Only clone here if resolve_from didn't handle it (non-git --from or no --from).
    // An existing config document means the target is already a config repo. The check above
    // returns early on that without `--from`; WITH `--from` control reaches
    // here, and neither branch below may run over it — `git clone` cannot write
    // into a populated directory (and the failed attempt used to take the
    // directory's contents with it), while `scaffold` would overwrite the
    // user's config document with a fresh template.
    let already_initialized = super::source::held_config_document(&target_dir).is_some();
    if let Some(url) = clonable {
        if !already_initialized && !target_dir.join(".git").exists() {
            clone_into(&target_dir, url, args.branch, printer)?;
        }
    } else if let Some(scaffolded) = &preview_config {
        write_scaffold_tree(
            scaffolded,
            scaffold_name(&planned_dir, args.name),
            args.theme,
            printer,
            true,
        )?;
    } else if !already_initialized {
        scaffold(&target_dir, args.name, args.theme, printer)?;
    }
    // Resolved after the clone or scaffold above, because either one decides
    // whether the directory holds a cfgd.yaml or a cfgd.toml.
    let config_path =
        cfgd_core::config::config_document_in(preview_config.as_ref().unwrap_or(&target_dir));
    // The document's path once a run that writes has put it there, which is
    // what a preview shows and what a host binding is recorded under.
    let document = match config_path.file_name() {
        Some(name) => planned_dir.join(name),
        None => config_path.clone(),
    };
    // `--from <plain path>` names the user's own config repo, so --name/--theme
    // land as overrides on it, the same as on a clone. A preview leaves the
    // document as the clone or the user left it.
    if (clonable.is_some() || already_initialized) && !args.dry_run {
        apply_clone_overrides(&config_path, args.name, args.theme)?;
    }

    // 5. Generate release workflow — only for scaffolded repos, not cloned ones.
    // Cloned repos already have their own workflows; writing into them dirties the tree.
    if !from_used && !args.dry_run {
        regenerate_workflow(&target_dir, printer)?;
    }

    // 6. Git init a scaffold that is not a repository yet. A plain directory
    // named by `--from` is the reader's own, and whether it is a repository is
    // theirs to decide.
    if !from_used && !target_dir.join(".git").exists() && args.dry_run {
        printer.status_simple(Role::Pending, "Would initialize git repository");
    } else if !from_used && !target_dir.join(".git").exists() {
        match git2::Repository::init(&target_dir) {
            Ok(_) => printer.status_simple(Role::Ok, "Initialized git repository"),
            Err(e) => printer.status_simple(
                Role::Warn,
                format!(
                    "Failed to init git repo: {}",
                    cfgd_core::output::collapse_to_subject_line(&e),
                ),
            ),
        }
    }

    if !destination_named_by_clone {
        let shown = cfgd_core::fold_home_in_text(&planned_dir.display_posix());
        if preview_config.is_some() {
            printer.status_simple(Role::Pending, format!("Would initialize at {shown}"));
        } else {
            printer.status_simple(Role::Ok, format!("Initialized at {shown}"));
        }
    }

    // Close the section explicitly, here, rather than letting it fall out of
    // scope at function end: the phases that follow (`Apply` / `Plan` /
    // "Next steps") render through the SAME renderer and need this section's
    // close to mark the blank line ahead of them, before any of that output
    // — including a `--theme` re-theme, which mints an entirely separate
    // renderer this guard cannot reach — has a chance to print.
    drop(init_depth);
    drop(init_section);

    // The process printer was built from the config that existed at startup —
    // on a fresh machine, none. Adopt the theme just written so the rest of this
    // run renders in it, instead of `--theme` taking effect only next command.
    let rethemed = args.theme.map(|t| printer.rethemed(t));
    let printer = rethemed.as_ref().unwrap_or(printer);

    // The load-time gate is withheld from init because the document did not
    // exist yet. It runs now, before the apply below reads the file, so the
    // question a behind-schema config earns is settled during setup.
    // A document just cloned is tracked in a repository other machines share,
    // so the fields it lacks are reported and the clone is left as committed.
    crate::cli::config_schema::gate_document_for_run(
        printer,
        &crate::cli::config_schema::GateInvocation {
            preview: args.migration_gate.preview || fresh_clone,
            ..args.migration_gate
        },
        &config_path,
        startup,
    )?;

    // Which hostProfiles entry this machine runs, settled before anything
    // below opens the state store, so a refused name leaves no state.db.
    let host_selection = init_host_selection(&config_path, &document, args, printer)?;
    let chosen_entry = host_selection.as_ref().and_then(|s| match &s.write {
        config::BindingWrite::Set { entry, .. } => Some(entry.clone()),
        _ => None,
    });
    let mut binding_persisted = false;
    let mut host_entry = None;

    // 7. Apply if requested
    // Deferred so the structured-output anchor below still reaches `-o json`
    // consumers before the process exits nonzero on a failed apply.
    let mut outcome = crate::cli::apply::ApplyOutcome::success();
    if should_apply {
        let profiles_dir = target_dir.join("profiles");

        // The refusal names the document where a run that writes would have
        // looked for it.
        if preview_config.is_some() && !config_path.exists() {
            // load-ok: a document known to be absent, read for its refusal
            config::load_config(&document)?;
        }

        // A machine with no module cache keeps none after a preview.
        let mut cache_base = module_cache_dir_for(args.cache_dir, args.scope)?;
        if let Some(scratch) = &scratch
            && !cache_base.exists()
        {
            cache_base = scratch.path().join("modules-cache");
        }

        // Module-only apply: no profile needed
        let module_only = is_module_only_apply(args.apply_profile, args.apply_modules);

        // Asked before the config names another profile or a state store opens.
        refuse_undeclared_modules(&target_dir, &cache_base, args.apply_modules)?;

        if module_only {
            // load-ok: re-read after this verb's write
            let mut cfg = config::load_config(&config_path)?;
            drain_config_deprecations(printer, &mut cfg);
            let mut registry = super::build_registry_with_config(Some(&cfg));
            registry.set_system_config_dir(&target_dir);
            let store_hold = super::run_context::DetachedStoreHold::new(
                args.state_dir,
                args.scope,
                args.dry_run,
            )?;
            let module_apply_sources =
                cfgd_core::reconciler::ComposedSource::from_declared(&cfg.spec.sources);

            // The run applies these modules alone and takes the backups the
            // profile this machine runs declares before it writes, the set
            // `--apply` takes: no source is read here.
            let selected =
                init_profile_selection(&cfg, &document, args, chosen_entry.as_deref(), None);
            let mut resolved = config::ResolvedProfile::of_modules(
                &[],
                selected.name.as_deref().unwrap_or(config::UNKNOWN_PROFILE),
            );
            let profile = match &selected.name {
                Some(name) => config::resolve_profile(name, &profiles_dir)
                    .inspect_err(|e| {
                        printer.alert(crate::cli::helpers::unread_profile_notice(name, e));
                    })
                    .ok(),
                None => Some(resolved.clone()),
            };
            resolved.take_backups_of(match profile {
                Some(mut profile) => {
                    profile.merged.skipped_sources =
                        crate::cli::helpers::declared_source_names(&cfg);
                    cfgd_core::reconciler::left_out_of_run(
                        profile,
                        args.apply_modules,
                        &target_dir,
                        Some(&cache_base),
                        &[],
                        crate::cli::helpers::run_state_db(args.state_dir, args.scope).as_deref(),
                    )
                }
                None => cfgd_core::reconciler::left_out_unread(resolved.profile_name()),
            });

            let platform = cfgd_core::platform::Platform::current();
            let mgr_map = registry.manager_map();
            let held_state = store_hold.package_state();
            // own-context-ok: `cmd_init` takes no `&Cli`, so there is no
            // `RunContext` to ask for the run's context; this arm builds
            // exactly one.
            let pkg_cx = cfgd_core::providers::PackageContext::new(printer, held_state);
            let mut resolved_modules = modules::resolve_modules(
                args.apply_modules,
                &target_dir,
                &cache_base,
                &[],
                platform,
                &mgr_map,
                Some(&pkg_cx),
                printer,
                &modules::refuse_floor_bootstrap,
            )?;
            let store = store_hold.open_for(&cfg, &resolved.merged, &resolved_modules)?;
            if let Some(selection) = &host_selection {
                host_entry =
                    persist_init_binding(printer, args, &config_path, selection, Some(store))?;
                binding_persisted = true;
            }
            let exclusions = cfgd_core::reconciler::DecisionExclusions::default()
                .sparing_skipped_sources(store, &resolved.merged)?;
            let reconciler = cfgd_core::reconciler::Reconciler::new(&registry, store)
                .with_config_dir(&target_dir)
                .withholding_env_surface(exclusions.withholds_env_surface())
                .withholding_rows(&exclusions)
                .diffing_installed(&pkg_cx)
                // The run is scoped to the modules named on the command line
                // and resolved no profile, so it saw the same partial picture
                // `cfgd apply --module` does: an entry another layer still
                // declares is not an entry that left the config.
                .pruning_managed_resources(false)
                // No profile was resolved, so the modules named on the command
                // line are what the recorded apply was scoped to. Left unset,
                // the row stores an empty scope and `cfgd status` shows no
                // `Scope` until some later run happens to name one.
                .recording_scope(
                    args.apply_modules
                        .iter()
                        .map(|m| cfgd_core::reconciler::Owner::module(m).token())
                        .collect::<Vec<_>>()
                        .join(cfgd_core::reconciler::Owner::TOKEN_SEPARATOR),
                );
            // Survivor-gated pricing: only a package this plan will surface is
            // asked for the version its install action renders and persists.
            reconciler.fill_planned_versions(&mut resolved_modules, &mgr_map);
            let mut plan = reconciler.plan(
                &resolved,
                Vec::new(),
                Vec::new(),
                resolved_modules.clone(),
                cfgd_core::reconciler::ReconcileContext::Apply,
            )?;
            let _ = cfgd_core::reconciler::withhold_from_plan(&mut plan, &exclusions, &registry);

            outcome = apply_plan(
                &mut plan,
                reconciler,
                &resolved,
                &resolved_modules,
                &target_dir,
                ApplyPlanOpts {
                    // A module-only apply resolves no profile, so it names no
                    // `Profile` row — but the config it just read still
                    // declares its subscriptions, and where a run's
                    // configuration comes from does not depend on a profile
                    // having resolved.
                    document: &document,
                    sources: &module_apply_sources,
                    dry_run: args.dry_run,
                    yes: args.yes,
                    state_dir: args.state_dir,
                    scope: args.scope,
                    profile: None,
                    profile_reason: None,
                    cache_dir: args.cache_dir,
                    declared_sources: &cfg.spec.sources,
                    state: store,
                    on_conflict: args.on_conflict,
                    // file-strategy-ok: init has no run; the registry and config are its own
                    default_strategy: registry.default_file_strategy,
                    module_cache: &cache_base,
                    registries: &cfg.spec.modules_effective().registries,
                },
                printer,
            )?;
        } else {
            // Profile-based apply
            if let Some(name) = args.apply_profile {
                // Validate profile exists (either layout form)
                // Typed not-found routing (→ exit 6), uniform with every other
                // named-resource miss.
                if let Err(e) = cfgd_core::config::find_profile_path(&profiles_dir, name) {
                    return Err(crate::cli::profile::profile_lookup_error(e, name));
                }
                // Under hostProfiles the profile this machine runs is its
                // entry's, so the entry is what names it; a machine running
                // no entry has nothing to set.
                if let Some(selection) = &host_selection
                    && crate::cli::host::selected_entry(selection).is_none()
                {
                    return Err(crate::cli::host::host_unbound(name, "`--apply-profile`"));
                }
            }
            // A real run reads the document as it will name the profile, and
            // writes it once the store is open. A preview plans against the
            // named profile and leaves the document naming the one it named.
            let host_entry_named = host_selection
                .as_ref()
                .and_then(crate::cli::host::selected_entry)
                .map(|(entry, _)| entry);
            let written = args.apply_profile.filter(|_| !args.dry_run);
            let mut cfg = match written {
                Some(name) => {
                    crate::cli::source::helpers::edited_config(&config_path, |raw| {
                        name_applied_profile(raw, &config_path, host_entry_named, name)
                    })?
                    .1
                    .config
                }
                // load-ok: re-read after this verb's write
                None => config::load_config(&config_path)?,
            };
            let previewed = args
                .apply_profile
                .filter(|_| args.dry_run)
                .map(|name| config::ProfileOverride::Flag(name.to_string()));
            drain_config_deprecations(printer, &mut cfg);
            // Without --apply-profile the profile is the one the document
            // selects for this machine, or picked interactively.
            let selection = init_profile_selection(
                &cfg,
                &document,
                args,
                chosen_entry.as_deref(),
                previewed.as_ref(),
            );
            let profile_name = match selection.name.clone() {
                Some(name) => name,
                None => pick_profile(&profiles_dir, printer)?,
            };
            let mut resolved = config::resolve_profile(&profile_name, &profiles_dir)?;
            // No source is read here, so what one declares is unknown, and what
            // it may still declare is not taken for dropped.
            resolved.merged.skipped_sources =
                cfg.spec.sources.iter().map(|s| s.name.clone()).collect();
            let mut registry = super::build_registry_with_config(Some(&cfg));
            registry.set_system_config_dir(&target_dir);
            let store_hold = super::run_context::DetachedStoreHold::new(
                args.state_dir,
                args.scope,
                args.dry_run,
            )?;

            // Resolve modules (profile modules + any --apply-module additions)
            let mut module_names = resolved.merged.modules.clone();
            for m in args.apply_modules {
                if !module_names.contains(m) {
                    module_names.push(m.clone());
                }
            }

            let held_state = store_hold.package_state();
            // own-context-ok: `cmd_init` takes no `&Cli`, so there is no
            // `RunContext` to ask for the run's context; this arm builds
            // exactly one.
            let pkg_cx = cfgd_core::providers::PackageContext::new(printer, held_state);
            let mut resolved_modules = if !module_names.is_empty() {
                let platform = cfgd_core::platform::Platform::current();
                let mgr_map = registry.manager_map();
                modules::resolve_modules(
                    &module_names,
                    &target_dir,
                    &cache_base,
                    &[],
                    platform,
                    &mgr_map,
                    Some(&pkg_cx),
                    printer,
                    &modules::refuse_floor_bootstrap,
                )?
            } else {
                Vec::new()
            };

            let all_managers: Vec<&dyn cfgd_core::providers::PackageManager> = registry
                .package_managers()
                .iter()
                .map(|m| m.as_ref())
                .collect();
            // First-run init must never prune: pass an empty tracked set so a
            // fresh machine only ever installs, never uninstalls. Profile-scoped:
            // module packages are added separately by `reconciler.plan` as
            // `Action::Module`, so this planner stays profile-only.
            let pkg_actions = super::packages::plan_packages(
                &resolved.merged,
                &[],
                &all_managers,
                &std::collections::HashSet::new(),
                &pkg_cx,
            )?;

            let mut fm =
                // file-strategy-ok: init has no run; the registry and config are its own
                super::CfgdFileManager::new(&target_dir, &resolved, cfg.spec.file_strategy)?;
            fm.set_whole_files(cfgd_core::reconciler::WholeFiles::of(
                store_hold.recorded_state(),
                &target_dir,
                // file-strategy-ok: init has no run; the registry and config are its own
                cfg.spec.file_strategy,
                &resolved,
                &resolved_modules,
            )?);
            if !args.dry_run {
                crate::cli::attach_secret_providers(&mut fm, &cfg, &target_dir);
            }
            let file_actions = fm.plan(&resolved.merged)?;

            registry.file_manager = Some(Box::new(fm));

            if written.is_some() {
                crate::cli::source::helpers::refuse_unwritable_config(&config_path)?;
            }
            let store = store_hold.open_for(&cfg, &resolved.merged, &resolved_modules)?;
            if let Some(name) = written {
                crate::cli::mutate_config_yaml(&config_path, |raw| {
                    name_applied_profile(raw, &config_path, host_entry_named, name)
                })?;
                let named = match host_entry_named {
                    Some(entry) => format!("Set hostProfiles entry {entry}"),
                    None => "Set active profile".to_string(),
                };
                printer.status(Role::Ok, named).qualifier(name);
            }
            host_entry =
                persist_init_binding(printer, args, &config_path, &selection, Some(store))?;
            binding_persisted = true;
            // recorded-scope-ok: this arm resolved a real profile, so the
            // recorded scope is the profile name the reconciler already reads
            let reconciler = cfgd_core::reconciler::Reconciler::new(&registry, store)
                .with_config_dir(&target_dir)
                .deploying_from(
                    &config_path,
                    [cache_base.clone()].into_iter().chain(
                        cfgd_core::resolve_cache_dir(args.cache_dir, args.scope)
                            .map(|cache| cache.join("sources")),
                    ),
                )
                .diffing_installed(&pkg_cx)
                // This arm resolved a real profile and named no module, so the
                // desired set it saw is the whole machine's: a row nothing
                // declares any more is a row that left the config.
                .pruning_managed_resources(true);
            // Survivor-gated pricing: only a package this plan will surface is
            // asked for the version its install action renders and persists.
            reconciler.fill_planned_versions(&mut resolved_modules, &registry.manager_map());
            let mut plan = reconciler.plan(
                &resolved,
                file_actions,
                pkg_actions,
                resolved_modules.clone(),
                cfgd_core::reconciler::ReconcileContext::Apply,
            )?;

            let declared_sources =
                cfgd_core::reconciler::ComposedSource::from_declared(&cfg.spec.sources);
            outcome = apply_plan(
                &mut plan,
                reconciler,
                &resolved,
                &resolved_modules,
                &target_dir,
                ApplyPlanOpts {
                    document: &document,
                    sources: &declared_sources,
                    dry_run: args.dry_run,
                    yes: args.yes,
                    state_dir: args.state_dir,
                    scope: args.scope,
                    profile: Some(&profile_name),
                    // The one override init applies is `--apply-profile`'s
                    // preview, so the header names that flag.
                    profile_reason: match &selection.reason {
                        config::ProfileReason::Flag => Some("--apply-profile".to_string()),
                        reason => reason.header_note(),
                    }
                    .as_deref(),
                    cache_dir: args.cache_dir,
                    declared_sources: &cfg.spec.sources,
                    state: store,
                    on_conflict: args.on_conflict,
                    // file-strategy-ok: init has no run; the registry and config are its own
                    default_strategy: registry.default_file_strategy,
                    module_cache: &cache_base,
                    registries: &cfg.spec.modules_effective().registries,
                },
                printer,
            )?;
        }
    }

    // An init that opened no store above still records the entry it settled.
    if !binding_persisted && let Some(selection) = &host_selection {
        host_entry = persist_init_binding(printer, args, &config_path, selection, None)?;
    }

    // 8. Install daemon if requested
    if args.install_daemon && args.dry_run {
        printer.status_simple(
            Role::Skipped,
            "Skipped the daemon service install under `--dry-run`",
        );
    } else if args.install_daemon && outcome.aborted_code.is_some() {
        printer.status_simple(
            Role::Skipped,
            "Skipped the daemon service install: the apply was stopped",
        );
    } else if args.install_daemon {
        #[cfg(any(unix, windows))]
        {
            // load-ok: re-read after this verb's write
            let mut cfg = config::load_config(&config_path)?;
            drain_config_deprecations(printer, &mut cfg);
            // Only a `--profile` the reader gave is baked in, as `cfgd daemon
            // install` bakes it: otherwise the daemon selects its profile from
            // the config on every tick, which is what lets a hostProfiles
            // binding or a `cfgd profile switch` reach it.
            let profile = args.daemon_profile;
            // The flags this `cfgd init` ran under are baked into the unit, so
            // `cfgd --state-dir X init --install-daemon` installs a daemon that
            // uses X rather than the scope default.
            let dirs = cfgd_core::daemon::DaemonDirOverrides {
                runtime_dir: args.runtime_dir.map(Path::to_path_buf),
                state_dir: args.state_dir.map(Path::to_path_buf),
                cache_dir: args.cache_dir.map(Path::to_path_buf),
            };
            match cfgd_core::daemon::install_daemon_service(
                &config_path,
                profile,
                args.scope,
                &dirs,
            ) {
                Ok(installed) => {
                    printer.status_simple(Role::Ok, "Installed daemon service");
                    for note in &installed.notes {
                        note.print(printer);
                    }
                    // Writing the unit/plist alone leaves the daemon down; enable
                    // and start it so the documented bootstrap actually runs it.
                    match cfgd_core::daemon::start_daemon_service(args.scope, &installed) {
                        Ok(start) => {
                            start.notes.iter().for_each(|note| note.print(printer));
                            // A start Windows refused has a cause that also keeps
                            // the service from starting at boot.
                            #[cfg(windows)]
                            if !start.refused {
                                printer.status_simple(
                                    Role::Info,
                                    "The service will start automatically on boot",
                                );
                            }
                        }
                        Err(e) => {
                            e.notes.iter().for_each(|note| note.print(printer));
                            return Err(cfgd_core::errors::CfgdError::from(e).into());
                        }
                    }
                }
                Err(e) => {
                    e.notes.iter().for_each(|note| note.print(printer));
                    let e = *e.error;
                    printer.status_simple(
                        Role::Warn,
                        format!(
                            "Failed to install daemon: {}",
                            cfgd_core::output::collapse_to_subject_line(&e),
                        ),
                    );
                    printer.hint(
                        cfgd_core::output::HintCommands::new(
                            "Install later with:",
                            ["cfgd daemon install"],
                        )
                        .ungated(),
                    );
                }
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            printer.status_simple(
                Role::Warn,
                "Daemon service installation is not supported on this platform",
            );
            printer.hint(
                cfgd_core::output::HintCommands::new(
                    "Run the daemon directly with:",
                    ["cfgd daemon"],
                )
                .ungated(),
            );
        }
    }

    // 9. Print next steps (and always emit a structured-output anchor so
    // `-o json` consumers receive the target_dir payload regardless of path).
    // The "Next Steps" section is suppressed whenever an apply ran — the
    // apply branch already produced its own report.
    let output = InitOutput {
        target_dir: cfgd_core::to_posix_string(&planned_dir),
        host_profile: host_entry,
    };
    let doc = if preview_config.is_some() && !should_apply {
        Doc::new()
            .hint(crate::cli::perform_preview_hint(
                &crate::cli::PreviewScope::of_init(),
            ))
            .with_data(&output)
    } else if !should_apply && !args.dry_run {
        Doc::new()
            .section("Next Steps", |s| {
                s.command_list([
                    ("cfgd module create <name>", "create a module"),
                    ("cfgd profile create <name>", "create a profile"),
                    ("cfgd apply", "apply configuration"),
                ])
            })
            .with_data(&output)
    } else {
        Doc::new().with_data(&output)
    };
    printer.emit(doc);

    // Same contract as `cfgd apply`, or a one-command bootstrap ends on a shell
    // prompt with exit 0 and half a machine.
    outcome.into_result()
}

/// Apply every `cfgd init` CLI override that rewrites a field of a *cloned*
/// config document, in a single atomic read-modify-write. No-op when the cloned
/// repo has no config document yet, or when no override flag was supplied.
///
/// This is the single funnel for clone-path config overrides: any future CLI
/// flag that overrides a field of the cloned config document MUST be applied here.
/// The scaffold (non-`--from`) path builds the file from scratch via
/// `scaffold`, so the two branches diverge — centralizing the clone overrides
/// here prevents a new flag from silently regressing on the clone path (the
/// way `--name` once did).
///
/// The override set is exactly
/// `{name → metadata.name, theme → spec.output.theme}`.
/// Every other `Init` flag is intentionally absent: `apply` / `apply_profile`
/// / `apply_module` / `dry_run` / `yes` / `install_daemon` are behavioral and
/// run identically on both the clone and scaffold paths; `branch` / `from` /
/// `path` are clone mechanics, not config fields. None of them rewrite the
/// cloned config document.
fn apply_clone_overrides(
    config_path: &Path,
    name: Option<&str>,
    theme: Option<&str>,
) -> anyhow::Result<()> {
    if name.is_none() && theme.is_none() {
        return Ok(());
    }
    if !config_path.exists() {
        return Ok(());
    }

    use crate::cli::config_cmd;
    crate::cli::mutate_config_yaml(config_path, |raw| {
        if let Some(name) = name {
            let (metadata, leaf) = config_cmd::walk_yaml_path_mut(raw, "metadata.name")?;
            metadata.insert(
                serde_yaml::Value::String(leaf),
                serde_yaml::Value::String(name.to_string()),
            );
        }
        if let Some(theme) = theme {
            let spec = config_cmd::spec_mapping_mut(raw, config_path)?;
            // The flag names the whole theme, so any overrides the cloned
            // block held are dropped with the block it replaces.
            let (output, leaf, _) = config_cmd::walk_spec_path_mut(spec, "output.theme")?;
            let mut block = serde_yaml::Mapping::new();
            block.insert(
                serde_yaml::Value::String("name".into()),
                serde_yaml::Value::String(theme.to_string()),
            );
            output.insert(
                serde_yaml::Value::String(leaf),
                serde_yaml::Value::Mapping(block),
            );
        }
        Ok(())
    })?;
    Ok(())
}

/// Decide whether `cfgd init` should run an apply step after scaffolding.
///
/// Returns `true` when any of:
/// - `--apply` was passed explicitly,
/// - `--apply-profile <name>` was passed (apply against that profile), or
/// - `--apply-module <m>...` named at least one module.
///
/// Pure helper — split out so the precedence rules are testable without
/// running the orchestration around it.
pub(super) fn should_run_apply(
    apply: bool,
    apply_profile: Option<&str>,
    apply_modules: &[String],
) -> bool {
    apply || apply_profile.is_some() || !apply_modules.is_empty()
}

/// Decide whether the apply step should run in module-only mode (no profile
/// resolution). True iff `--apply-module` named at least one module *and*
/// no `--apply-profile` was supplied — modules can be applied standalone
/// without a profile, but as soon as a profile is named the regular
/// profile-based apply path takes over.
pub(super) fn is_module_only_apply(apply_profile: Option<&str>, apply_modules: &[String]) -> bool {
    !apply_modules.is_empty() && apply_profile.is_none()
}

/// Apply-behavior inputs for [`apply_plan`], threaded from `InitArgs`.
pub(super) struct ApplyPlanOpts<'a> {
    pub dry_run: bool,
    pub yes: bool,
    /// `--state-dir` override for the apply mutex (see `helpers::run_state_dir`).
    pub state_dir: Option<&'a Path>,
    /// Installation scope for the apply mutex (`--scope system` vs per-user).
    pub scope: cfgd_core::Scope,
    /// The config document this run is for. A preview reads a copy elsewhere.
    pub document: &'a Path,
    /// The sources the scaffolded config subscribes to, for the run header's
    /// `Sources` row.
    pub sources: &'a [cfgd_core::reconciler::ComposedSource],
    /// The profile this apply reconciles, for the run header's `Profile` row.
    /// `None` on the module-only path, which resolves no profile at all.
    pub profile: Option<&'a str>,
    /// Why this machine runs `profile`, as the header's `Profile` row notes it.
    pub profile_reason: Option<&'a str>,
    /// `--cache-dir`, for the cached sources and modules a lock entry's users are
    /// looked for in.
    pub cache_dir: Option<&'a Path>,
    /// `spec.sources` of the scaffolded config.
    pub declared_sources: &'a [config::SourceSpec],
    /// The state store the conflict pass asks whether a target is already
    /// cfgd-managed.
    pub state: &'a cfgd_core::state::StateStore,
    /// What to do with a target that already holds a file cfgd never wrote.
    pub on_conflict: crate::cli::OnConflict,
    /// The config's global `fileStrategy`, which decides what a module file
    /// declaring no strategy of its own will actually write.
    pub default_strategy: cfgd_core::config::FileStrategy,
    /// The run's own resolved module cache root, for the conflict pass's
    /// judgment of whether a target is cfgd's own deployed symlink.
    pub module_cache: &'a Path,
    /// `spec.modules.registries` of the scaffolded config, whose clones the
    /// post-apply sweep keeps.
    pub registries: &'a [cfgd_core::config::ModuleRegistryEntry],
}

/// Run the scaffolded configuration through the one run skeleton: header,
/// preview + confirmation, execution tree, rollup.
///
/// Returns the [`crate::cli::apply::ApplyOutcome`] the caller exits with, the
/// same way `cfgd apply` does. The terminal paths that run no actions (nothing
/// to do, dry-run, declined confirmation) report success: nothing failed
/// because nothing ran.
pub(super) fn apply_plan(
    plan: &mut cfgd_core::reconciler::Plan,
    reconciler: cfgd_core::reconciler::Reconciler<'_>,
    resolved: &config::ResolvedProfile,
    modules: &[cfgd_core::modules::ResolvedModule],
    config_dir: &Path,
    opts: ApplyPlanOpts<'_>,
    printer: &Printer,
) -> anyhow::Result<crate::cli::apply::ApplyOutcome> {
    // A first apply is exactly where a machine is fullest of files cfgd never
    // wrote, so the conflict pass runs here on the same terms `cfgd apply`
    // gives it — before the plan is borrowed by the run, and never for a
    // preview, which writes nothing to conflict with.
    let reconciler = if opts.dry_run {
        reconciler
    } else {
        reconciler.backing_up(crate::cli::plan_ops::handle_unmanaged_file_targets(
            plan,
            config_dir,
            opts.module_cache,
            opts.state,
            printer,
            opts.yes,
            opts.on_conflict,
            &cfgd_core::effective::effective_file_strategies(
                &resolved.merged,
                modules,
                config_dir,
                opts.default_strategy,
            )?,
        )?)
    };
    let plan = &*plan;

    // The names the run acts on, not the names the flags asked for: a module
    // that failed to resolve is absent from the plan, so naming it in the
    // header would describe work no phase below can show.
    let header_modules = cfgd_core::output::HeaderModule::of_resolved(modules);
    let title = if opts.dry_run {
        cfgd_core::reconciler::RunTitle::Plan
    } else {
        cfgd_core::reconciler::RunTitle::Apply
    };
    let ctx = cfgd_core::reconciler::RunContext {
        title,
        config_path: Some(opts.document),
        profile: opts.profile,
        profile_reason: opts.profile_reason,
        sources: opts.sources,
        modules: &header_modules,
        profile_inherits: &resolved.inherits_chain(),
        trigger: None,
        subject: None,
        unit_source: None,
    };
    let run = cfgd_core::reconciler::ApplyRun::new(ctx, plan);

    let total = plan.total_actions();
    let abort = cfgd_core::AbortFlag::new();
    // The resolved modules have to survive planning and reach the apply: it is
    // what records module state, and what lets the post-phase env regeneration
    // see the PATH directories of a manager this very run bootstrapped. Handing
    // it an empty slice made `cfgd init --apply-module` leave both undone.
    //
    // see helpers::run_state_dir — honor --state-dir so init --apply
    // mutually-excludes against `cfgd apply` and the daemon.
    let store_writes = !opts.dry_run
        && cfgd_core::reconciler::owns_decision_store(
            opts.document,
            opts.state_dir.is_some(),
            opts.scope,
        )?;
    let mut exec = crate::cli::apply::ReconcilerExecutor::unscoped(
        &reconciler,
        resolved,
        config_dir,
        modules,
        &abort,
        run_state_dir(opts.state_dir, opts.scope)?,
        store_writes.then_some(opts.module_cache),
        opts.registries,
    );
    // The bookkeeping `cfgd apply` ends on, converged or not.
    let settle_records = || {
        crate::cli::apply::refresh_link_deployed_hashes(&reconciler, resolved, modules);
        if store_writes {
            let users = crate::cli::module::ModuleUsers {
                config_dir,
                sources: opts.declared_sources,
                cache_dir: opts.cache_dir,
                scope: opts.scope,
            };
            crate::cli::apply::unlock_withdrawn_modules(
                &users,
                printer,
                opts.state,
                &reconciler,
                resolved,
                modules,
            );
        }
    };
    if total == 0 {
        if store_writes {
            settle_records();
        }
        run.converged(printer, &exec);
        // `init` scaffolds no scoping flag, so the verdict takes the
        // filter-less arm of the one helper that owns both spellings.
        crate::cli::plan_ops::report_plan_verdict(
            printer,
            total,
            None,
            0,
            &crate::cli::PreviewScope::of_init(),
        );
        return Ok(crate::cli::apply::ApplyOutcome::success());
    }

    if opts.dry_run {
        let run = run.preview_only();
        run.header(printer);
        let backups: Vec<String> = crate::cli::helpers::pending_backups(&resolved.merged)
            .into_iter()
            .map(|spec| spec.name.clone())
            .collect();
        crate::cli::plan_ops::preview_backups(&backups, printer);
        run.preview(printer);
        crate::cli::plan_ops::report_plan_verdict(
            printer,
            total,
            None,
            0,
            &crate::cli::PreviewScope::of_init(),
        );
        return Ok(crate::cli::apply::ApplyOutcome::success());
    }

    let confirm = if opts.yes {
        cfgd_core::reconciler::Confirm::Skip
    } else {
        cfgd_core::reconciler::Confirm::Ask("Apply these changes?")
    };
    let backup_specs =
        cfgd_core::backup::specs_run_with_apply(&resolved.merged.backups, opts.state);
    let state_dir = run_state_dir(opts.state_dir, opts.scope)?;
    let backup_units = cfgd_core::backup::bind_apply_units(
        &backup_specs,
        config_dir,
        resolved.profile_name(),
        &state_dir,
        cfgd_core::reconciler::ReconcileContext::Apply,
        &abort,
        printer,
        || {
            cfgd_core::reconciler::still_deployed(
                opts.state,
                reconciler.registry(),
                config_dir,
                resolved,
                modules,
            )
        },
    )?;
    let run = run.with_pending_backups(&backup_units, opts.state);
    let watch = crate::cli::apply::register_abort_handlers(&abort);
    let disposition = run.execute(printer, confirm, &mut exec)?;
    drop(watch);
    match disposition {
        cfgd_core::reconciler::RunDisposition::Applied { result, .. } => {
            // The rows this apply just recorded carry no hash; settle them
            // here, the way `cfgd apply` does, or the daemon's first tick on
            // a freshly bootstrapped machine backfills them and reports the
            // backfill as deployed files having moved.
            settle_records();
            // The one-command bootstrap is exactly where a stale shell bites
            // hardest: this apply may have installed the first package manager
            // on the box, and the invoking shell predates the env file naming
            // its PATH entries.
            crate::cli::plan_ops::print_caveats(&result, printer);
            Ok(crate::cli::apply::ApplyOutcome::of(&result))
        }
        cfgd_core::reconciler::RunDisposition::ApplyFailed { error, backups } => Err(
            crate::cli::error::apply_failed(error, &backup_specs, &backups),
        ),
        cfgd_core::reconciler::RunDisposition::Declined => {
            printer
                .status(Role::Info, "Skipped")
                .detail("run `cfgd apply` to apply later");
            Ok(crate::cli::apply::ApplyOutcome::success())
        }
        cfgd_core::reconciler::RunDisposition::NobodyToAsk => Err(
            crate::cli::error::needs_confirmation("apply", "The apply", "apply"),
        ),
        // Unreachable for a run carrying a plan with work and no
        // `preview_only`, and none of them ran an action.
        cfgd_core::reconciler::RunDisposition::NothingToDo
        | cfgd_core::reconciler::RunDisposition::Previewed
        | cfgd_core::reconciler::RunDisposition::BackupsApplied { .. } => {
            Ok(crate::cli::apply::ApplyOutcome::success())
        }
    }
}

/// The profile this init runs, with `over` the one the command line names. The
/// entry the reader chose is read off the document as it now stands, so an
/// `--apply-profile` written into it is the profile this run uses. Any note the
/// selection carries was already said when the entry was settled.
fn init_profile_selection(
    cfg: &config::CfgdConfig,
    config_path: &Path,
    args: &InitArgs<'_>,
    chosen_entry: Option<&str>,
    over: Option<&config::ProfileOverride>,
) -> config::ProfileSelection {
    chosen_entry
        .and_then(|entry| {
            config::chosen_selection(
                &cfg.spec,
                entry,
                over,
                &config::MachineIdentity::for_spec(&cfg.spec),
            )
        })
        .unwrap_or_else(|| {
            config::read_selection(
                &cfg.spec,
                over,
                crate::cli::helpers::run_state_db(args.state_dir, args.scope).as_deref(),
                config_path,
            )
        })
}

/// Name `profile` in `raw`, the document at `config_path`, as the one this
/// machine runs: under the `spec.hostProfiles` entry `entry`, or as
/// `spec.profile` with none.
fn name_applied_profile(
    raw: &mut serde_yaml::Value,
    config_path: &Path,
    entry: Option<&str>,
    profile: &str,
) -> anyhow::Result<()> {
    if let Some(entry) = entry {
        return crate::cli::host::set_host_entry(raw, config_path, entry, profile).map(drop);
    }
    crate::cli::config_cmd::spec_mapping_mut(raw, config_path)?.insert(
        serde_yaml::Value::String("profile".into()),
        serde_yaml::Value::String(profile.to_string()),
    );
    Ok(())
}

/// The `spec.hostProfiles` entry this init settles for the machine, as a
/// selection with no profile override: the entry `--host-profile` named, the
/// recorded binding or the hostname match, or the one the reader picks when
/// nothing matches and there is someone to ask. `None` for a config declaring
/// no `hostProfiles`. Reads the state store without creating it, by the path
/// `document` a binding is recorded under.
fn init_host_selection(
    config_path: &Path,
    document: &Path,
    args: &InitArgs<'_>,
    printer: &Printer,
) -> anyhow::Result<Option<config::ProfileSelection>> {
    // load-ok: the document this init just wrote or found
    let cfg = match config::load_config(config_path) {
        Ok(cfg) => cfg,
        // The apply below reports a document that does not parse; an init
        // that applies nothing never needed it parsed.
        Err(_) if args.host_profile.is_none() => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let spec = &cfg.spec;
    let machine = config::MachineIdentity::for_spec(spec);
    if let Some(name) = args.host_profile {
        if spec.host_profiles.is_empty() {
            return Err(crate::cli::host::no_host_profiles("bind"));
        }
        return config::chosen_selection(spec, name, None, &machine)
            .map(Some)
            .ok_or_else(|| crate::cli::host::unknown_entry(spec, name));
    }
    if spec.host_profiles.is_empty() {
        return Ok(None);
    }
    let selection = config::read_selection(
        spec,
        None,
        crate::cli::helpers::run_state_db(args.state_dir, args.scope).as_deref(),
        document,
    );
    for note in &selection.notes {
        printer.alert(note);
    }
    if crate::cli::host::selected_entry(&selection).is_some() {
        return Ok(Some(selection));
    }
    if printer.can_prompt() && !args.yes {
        let entries: Vec<String> = spec.host_profiles.keys().cloned().collect();
        let picked =
            printer.prompt_select("Which hostProfiles entry is this machine?", &entries)?;
        return Ok(config::chosen_selection(spec, picked, None, &machine).or(Some(selection)));
    }
    printer.alert(format!(
        "no spec.hostProfiles entry matches this machine's hostname{}, so it runs \
         spec.profile; bind it with `cfgd host bind <entry>`",
        machine
            .hostname
            .as_deref()
            .map(|h| format!(" ({h})"))
            .unwrap_or_default()
    ));
    Ok(Some(selection))
}

/// Refuse an `--apply-module` that names no module the config at `target_dir`
/// declares.
fn refuse_undeclared_modules(
    target_dir: &Path,
    cache_base: &Path,
    requested: &[String],
) -> anyhow::Result<()> {
    if requested.is_empty() {
        return Ok(());
    }
    let declared = modules::DeclaredModules::open(target_dir, Some(cache_base), &[])?;
    match requested
        .iter()
        .find(|name| !declared.contains(modules::resolve_profile_module_name(name)))
    {
        Some(missing) => Err(crate::cli::module::list_show::build_module_not_found_error(
            missing,
            &declared.names(),
        )),
        None => Ok(()),
    }
}

/// Record the binding `selection` asks for, on a run that writes, in `store`
/// or (when the run opened none) the store under the run's state directory,
/// and say what it bound.
fn persist_init_binding(
    printer: &Printer,
    args: &InitArgs<'_>,
    config_path: &Path,
    selection: &config::ProfileSelection,
    store: Option<&cfgd_core::state::StateStore>,
) -> anyhow::Result<Option<String>> {
    let runs = match &selection.reason {
        config::ProfileReason::HostProfile { entry, .. } => Some(entry.clone()),
        _ => None,
    };
    let entry = match &selection.write {
        _ if args.dry_run => return Ok(runs),
        config::BindingWrite::Keep => return Ok(runs),
        config::BindingWrite::Bind { entry, .. } | config::BindingWrite::Set { entry, .. } => {
            Some(entry.as_str())
        }
        config::BindingWrite::Remove => None,
    };
    let opened;
    let store = match store {
        Some(store) => store,
        None => {
            opened = crate::cli::open_state_store(args.state_dir, args.scope)?;
            &opened
        }
    };
    if !config::persist_selection(store, config_path, selection)? {
        return Ok(runs);
    }
    if let Some(entry) = entry {
        // load-ok: the entry's profile as the document now names it
        let profile = config::load_config(config_path)
            .ok()
            .and_then(|cfg| {
                config::host_profile_entry(&cfg.spec, entry).map(|(_, p)| p.to_string())
            })
            .unwrap_or_default();
        printer.status_simple(
            Role::Ok,
            format!("Bound this machine to hostProfiles entry {entry} (profile {profile})"),
        );
    }
    Ok(runs)
}

/// Interactively pick a profile from the profiles directory.
pub(super) fn pick_profile(profiles_dir: &Path, printer: &Printer) -> anyhow::Result<String> {
    if !profiles_dir.is_dir() {
        return Err(no_profile_to_pick(
            profiles_dir,
            "No profiles directory found — create a profile first with: `cfgd profile create <name>`",
        ));
    }

    // Tolerant listing: an ambiguous profile warns and is skipped instead of
    // blocking the whole picker (only direct operations on it fail closed).
    let names: Vec<String> = scan_profile_names(profiles_dir, printer)?;

    if names.is_empty() {
        return Err(no_profile_to_pick(
            profiles_dir,
            "No profiles found — create a profile first with: `cfgd profile create <name>`",
        ));
    }

    if names.len() == 1 {
        printer.status_simple(
            Role::Info,
            format!("Using only available profile: {}", names[0]),
        );
        return Ok(names[0].clone());
    }

    let section = printer.section("Available Profiles");
    for (i, name) in names.iter().enumerate() {
        section.bullet(format!("{}. {}", i + 1, name));
    }
    drop(section);

    crate::cli::error::refuse_unattended_choice(
        printer,
        "profile",
        "The profile to use",
        "--apply-profile <name>",
        &names,
    )?;
    let input = printer.prompt_text(&format!("Select profile (1-{}) or name", names.len()), "1")?;

    // Try as number first
    if let Ok(n) = input.parse::<usize>()
        && n >= 1
        && n <= names.len()
    {
        return Ok(names[n - 1].clone());
    }

    // Try as name
    if names.contains(&input) {
        return Ok(input);
    }

    Err(crate::cli::cli_error(
        &input,
        "invalid_value",
        format!(
            "Invalid selection '{}' — expected a number or profile name",
            input
        ),
        serde_json::json!({ "available": names }),
    ))
}

/// The picker has no profile to offer: the directory is absent or holds none.
fn no_profile_to_pick(profiles_dir: &Path, message: &'static str) -> anyhow::Error {
    crate::cli::cli_error(
        "profile",
        "not_found",
        message,
        serde_json::json!({ "path": cfgd_core::to_posix_string(profiles_dir) }),
    )
}

/// Create the cfgd directory structure from scratch.
/// Ensure `dir` is writable for real (not by mode-bit inference), returning a
/// typed [`cfgd_core::errors::FileError::TargetNotWritable`] carrier with a
/// chmod remediation hint when it is not. Used as a pre-flight before scaffolding
/// so a read-only config dir fails with a path-naming error, not a bare
/// `Permission denied (os error 13)`.
pub(super) fn ensure_dir_writable(dir: &Path) -> anyhow::Result<()> {
    // Probe only if the directory already exists; a not-yet-created target dir
    // is handled by the earlier create_dir_all (its parent governs writability).
    if !dir.exists() {
        return Ok(());
    }
    match cfgd_core::probe_dir_writable(dir) {
        cfgd_core::DirWritable::Writable => Ok(()),
        cfgd_core::DirWritable::NotWritable => Err(crate::cli::cli_error_ctx_with_hints(
            cfgd_core::errors::CfgdError::File(cfgd_core::errors::FileError::TargetNotWritable {
                path: dir.to_path_buf(),
            })
            .into(),
            cfgd_core::to_posix_string(dir),
            "target_not_writable",
            format!("target path not writable: {}", dir.posix()),
            serde_json::json!({ "path": cfgd_core::to_posix_string(dir) }),
            vec![format!("check directory permissions: chmod u+w {}", dir.posix()).into()],
        )),
        cfgd_core::DirWritable::Io(e) => Err(cfgd_core::errors::CfgdError::File(
            cfgd_core::errors::FileError::Io {
                path: dir.to_path_buf(),
                source: e,
            },
        )
        .into()),
    }
}

pub(in crate::cli) fn scaffold(
    dir: &Path,
    name: Option<&str>,
    theme: Option<&str>,
    printer: &Printer,
) -> anyhow::Result<()> {
    // Pre-flight the target dir for real write access before scaffolding. A
    // read-only config dir otherwise surfaces a bare `Permission denied (os
    // error 13)` from create_dir_all that names no path and offers no
    // remediation; convert it to the typed TargetNotWritable + a chmod hint.
    ensure_dir_writable(dir)?;
    write_scaffold_tree(dir, scaffold_name(dir, name), theme, printer, false)
}

/// The config's name: the one given, else the directory's.
fn scaffold_name<'a>(dir: &'a Path, name: Option<&'a str>) -> &'a str {
    name.or_else(|| dir.file_name().and_then(|n| n.to_str()))
        .unwrap_or("my-config")
}

/// Write the scaffold into `dir`. For a `preview` that is a temporary directory,
/// and each row says what the run would create.
fn write_scaffold_tree(
    dir: &Path,
    config_name: &str,
    theme: Option<&str>,
    printer: &Printer,
    preview: bool,
) -> anyhow::Result<()> {
    let created = |what: &str| {
        if preview {
            printer.status_simple(Role::Pending, format!("Would create {what}"));
        } else {
            printer.status_simple(Role::Ok, format!("Created {what}"));
        }
    };

    // Create directories
    std::fs::create_dir_all(dir.join("profiles"))?;
    std::fs::create_dir_all(cfgd_core::declared_modules_dir(dir))?;
    created("profiles/ modules/");

    // cfgd.yaml
    let theme_value = theme.unwrap_or("default");
    let content = format!(
        r#"apiVersion: cfgd.io/v1alpha1
kind: Config
metadata:
  name: {config_name}
spec:
  output:
    theme: {theme_value}
  fileStrategy: Symlink
  migrationPolicy: Prompt
  aliases:
    add: "profile update --file"
    remove: "profile update --file"
  # profile: base
  # modules:
  #   registries: []
  # sources: []
"#
    );
    crate::cli::helpers::write_scaffold(
        cfgd_core::config::SchemaDocKind::Config,
        // document-name-ok: the scaffold creates the document under its YAML name
        &dir.join(cfgd_core::config::CONFIG_FILENAME),
        &content,
    )?;
    created("cfgd.yaml");

    // .gitignore — ignore everything except cfgd-managed content
    let gitignore = "\
# Ignore everything by default
**

# cfgd config
!cfgd.yaml
!.gitignore
!README.md

# Profiles and modules
!profiles/
!profiles/**
!modules/
!modules/**

# CI
!.github/
!.github/**
";
    cfgd_core::write_recorded(&dir.join(".gitignore"), gitignore)?;
    created(".gitignore");

    // README.md
    let readme = format!(
        r#"# {config_name}

Machine configuration managed by [cfgd](https://github.com/tj-smith47/cfgd).

## Quick start

```bash
cfgd init --from <this-repo-url>
cfgd apply
```

## Structure

- `profiles/` — machine profiles (which modules, packages, env, system settings to apply)
- `modules/` — self-contained configuration units (packages, files, env, scripts)
- `cfgd.yaml` — config root (active profile, sources, theme)
"#
    );
    cfgd_core::write_recorded(&dir.join("README.md"), &readme)?;
    created("README.md");

    // Workflow — generate a base workflow even with no modules/profiles yet.
    // It gets regenerated when modules/profiles are added.
    let workflow_dir = dir.join(".github").join("workflows");
    std::fs::create_dir_all(&workflow_dir)?;
    let default_branch =
        cfgd_core::detect_default_branch(dir).unwrap_or_else(|| "master".to_string());
    let workflow =
        generate_release_workflow_yaml(&[], &[], &LinkTargets::default(), &default_branch)?;
    cfgd_core::write_recorded(&workflow_dir.join("cfgd-release.yml"), &workflow)?;
    created(".github/workflows/cfgd-release.yml");

    Ok(())
}

/// Generate or regenerate the release workflow based on current modules/profiles.
/// Called by init and also by module create / profile create.
pub(crate) fn regenerate_workflow(config_dir: &Path, printer: &Printer) -> anyhow::Result<()> {
    let (profiles, modules) = scan_release_names(config_dir, printer)?;

    let links = scan_link_targets(config_dir, &modules, &profiles)?;
    links.warn_untracked(printer);
    if profiles.is_empty() && modules.is_empty() {
        return Ok(());
    }

    let workflow_dir = config_dir.join(".github").join("workflows");
    std::fs::create_dir_all(&workflow_dir)?;

    let default_branch =
        cfgd_core::detect_default_branch(config_dir).unwrap_or_else(|| "master".to_string());
    let yaml = generate_release_workflow_yaml(&modules, &profiles, &links, &default_branch)?;
    cfgd_core::write_recorded(&workflow_dir.join("cfgd-release.yml"), &yaml)?;
    printer.status_simple(Role::Ok, "Generated .github/workflows/cfgd-release.yml");

    Ok(())
}

pub(super) fn check_prerequisites(printer: &Printer) -> bool {
    if cfgd_core::command_available("git") {
        return true;
    }
    // file-strategy-ok: only the managers are read
    let registry = crate::cli::build_registry();
    match crate::cli::helpers::provision_tool(printer, &registry, "git", "") {
        Ok(()) => {
            printer.status_simple(Role::Ok, "Installed git");
            true
        }
        Err(reason) => {
            printer
                .status(Role::Fail, "Git is not installed")
                .detail(reason);
            // The one route left when no manager cfgd drives is here: the
            // Command Line Tools installer is macOS's own, and cfgd cannot
            // drive its GUI prompt.
            if cfg!(target_os = "macos") {
                printer.hint(cfgd_core::output::HintCommands::unconditional(
                    "Install with `xcode-select --install`",
                ));
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Helper: write a minimal valid cfgd.yaml into `dir` and return the config path.
    fn write_minimal_config(dir: &std::path::Path) -> std::path::PathBuf {
        let config_path = dir.join("cfgd.yaml");
        let content =
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: original\nspec: {}\n";
        cfgd_core::atomic_write_str(&config_path, content).unwrap();
        config_path
    }

    // ─── apply_clone_overrides — both-None no-op ──────────────────

    #[test]
    fn apply_clone_overrides_both_none_is_noop() {
        // When both name and theme are None the function returns immediately
        // without touching the filesystem; calling it on an absent path is safe.
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("cfgd.yaml");
        // File intentionally absent — the both-None early return must fire first.
        let result = apply_clone_overrides(&config_path, None, None);
        assert!(result.is_ok(), "both-None must return Ok: {result:?}");
        assert!(
            !config_path.exists(),
            "both-None must not create the config file"
        );
    }

    // ─── apply_clone_overrides — file-absent no-op ────────────────

    #[test]
    fn apply_clone_overrides_absent_file_is_noop() {
        // When at least one override is supplied but cfgd.yaml does not exist
        // (clone produced no config) the function silently returns Ok.
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("cfgd.yaml");
        // File intentionally absent.
        let result = apply_clone_overrides(&config_path, Some("new-name"), Some("minimal"));
        assert!(
            result.is_ok(),
            "absent config file must return Ok: {result:?}"
        );
        assert!(
            !config_path.exists(),
            "absent-file no-op must not create the config file"
        );
    }

    // ─── apply_clone_overrides — name override ────────────────────

    #[test]
    fn apply_clone_overrides_name_override_mutates_metadata_name() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = write_minimal_config(dir.path());

        apply_clone_overrides(&config_path, Some("overridden-name"), None).unwrap();

        let cfg = config::load_config(&config_path).unwrap();
        assert_eq!(
            cfg.metadata.name, "overridden-name",
            "metadata.name must equal the supplied --name override"
        );
    }

    // ─── apply_clone_overrides — theme override ───────────────────

    #[test]
    fn apply_clone_overrides_theme_override_mutates_the_nested_output_theme() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = write_minimal_config(dir.path());

        apply_clone_overrides(&config_path, None, Some("catppuccin")).unwrap();

        let cfg = config::load_config(&config_path).unwrap();
        let theme = cfg
            .spec
            .theme()
            .expect("spec.output.theme must be set after override");
        assert_eq!(
            theme.name, "catppuccin",
            "spec.output.theme.name must equal the supplied --theme override"
        );
    }

    // ─── apply_clone_overrides — both overrides ───────────────────

    #[test]
    fn apply_clone_overrides_both_overrides_applied_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = write_minimal_config(dir.path());

        apply_clone_overrides(&config_path, Some("my-machine"), Some("minimal")).unwrap();

        let cfg = config::load_config(&config_path).unwrap();
        assert_eq!(cfg.metadata.name, "my-machine");
        let theme = cfg.spec.theme().expect("spec.output.theme must be set");
        assert_eq!(theme.name, "minimal");
    }
}
