use super::*;
use cfgd_core::PathDisplayExt;
use cfgd_core::output::{
    Doc, OwnerLabel, Printer, Role, TitleLabel, collapse_to_subject_line, condense_script_label,
};

/// Parse a `--package` token for a MODULE document.
///
/// A module entry names a package and its preferred managers; it has no
/// per-sub-list slot, so a token whose schema path resolves to a slot that is
/// not itself a registered manager (`snap.classic`) is refused rather than
/// silently confirmed as a path the document cannot hold. `snap` installs both
/// of its lists and retries with `--classic`, so nothing is lost by saying so.
fn module_package_ref(token: &str, native: &str) -> anyhow::Result<PackageRef> {
    let pkg = super::parse_package_flag(token, &[], native)?;
    if let (Some(path), Some(slot), Some(manager)) = (&pkg.schema_path, &pkg.slot, &pkg.manager)
        && slot != manager
    {
        return Err(crate::cli::invalid_argument(
            "--package",
            token,
            format!(
                "'{path}' is a profile-only package list; a module entry names a manager \
                 — use {manager}:{}",
                pkg.name
            ),
        ));
    }
    Ok(pkg)
}

pub fn cmd_module_create(run: &RunContext<'_>, args: &ModuleCreateArgs) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    let name = &args.name;
    let description = args.description.as_deref();
    let depends = &args.depends;
    let pkg_names = &args.packages;
    let files = &args.files;
    let env_list = &args.env;
    let post_apply = &args.post_apply;
    let sets = &args.sets;
    validate_resource_name(name, "Module", "<NAME>")?;
    printer.heading_title(&TitleLabel::new("Create Module", name));

    let config_dir = config_dir(cli);
    let module_dir = cfgd_core::declared_modules_dir(&config_dir).join(name);
    let module_yaml_path = module_dir.join("module.yaml");

    if module_yaml_path.exists() {
        return Err(crate::cli::cli_error(
            name,
            "already_exists",
            format!("Module '{}' already exists at {}", name, module_dir.posix()),
            serde_json::json!({ "path": cfgd_core::to_posix_string(&module_dir) }),
        ));
    }
    if args.apply {
        crate::cli::error::refuse_unattended_apply(printer, args.yes)?;
    }

    // Interactive mode if no content flags provided
    let is_interactive = description.is_none()
        && depends.is_empty()
        && pkg_names.is_empty()
        && files.is_empty()
        && env_list.is_empty()
        && args.aliases.is_empty()
        && post_apply.is_empty()
        && sets.is_empty();

    if is_interactive {
        crate::cli::error::refuse_unattended_value(
            printer,
            name,
            "What the module holds",
            "at least one of --description, --depends, --package, --file, --env, --alias, --post-apply or --set",
        )?;
    }

    let (desc, dep_list, pkg_list, file_list, post_apply_list) = if is_interactive {
        let desc = printer.prompt_text("Description", "")?;
        let desc = if desc.is_empty() { None } else { Some(desc) };

        let deps_str = printer.prompt_text("Dependencies (comma-separated, or empty)", "")?;
        let deps: Vec<String> = if deps_str.is_empty() {
            Vec::new()
        } else {
            deps_str.split(',').map(|s| s.trim().to_string()).collect()
        };

        let mut pkgs = Vec::new();
        loop {
            let pkg = printer.prompt_text("Add package (name, or empty to stop)", "")?;
            if pkg.is_empty() {
                break;
            }
            pkgs.push(pkg);
        }

        let mut imported_files: Vec<String> = Vec::new();
        loop {
            let file =
                printer.prompt_text("Add file (path or source:target, or empty to stop)", "")?;
            if file.is_empty() {
                break;
            }
            imported_files.push(file);
        }

        let mut scripts = Vec::new();
        loop {
            let script =
                printer.prompt_text("Add post-apply script (command, or empty to stop)", "")?;
            if script.is_empty() {
                break;
            }
            scripts.push(script);
        }

        (desc, deps, pkgs, imported_files, scripts)
    } else {
        (
            description.map(String::from),
            depends.to_vec(),
            pkg_names.to_vec(),
            files.to_vec(),
            post_apply.to_vec(),
        )
    };

    let files_dir = module_dir.join("files");
    let adoptions = plan_file_adoption(name, &file_list, &files_dir)?;
    let is_private = args.private;
    let file_entries: Vec<config::ModuleFileEntry> = adoptions
        .iter()
        .map(|file| config::ModuleFileEntry {
            patch: None,
            source: format!("files/{}", file.basename),
            target: cfgd_core::to_posix_string(&file.target),
            strategy: None,
            private: is_private,
            encryption: None,
            permissions: None,
        })
        .collect();
    // Build package entries
    let native = Platform::current().native_manager().to_string();
    let package_entries: Vec<config::ModulePackageEntry> = pkg_list
        .iter()
        .map(|s| {
            let pkg = module_package_ref(s, &native)?;
            Ok(config::ModulePackageEntry {
                name: pkg.name,
                min_version: None,
                // The REGISTERED manager, never the schema path: `prefer` is a
                // persisted manager name and `brew.casks` is not one.
                prefer: pkg.manager.into_iter().collect(),
                deny: Vec::new(),
                aliases: std::collections::HashMap::new(),
                script: None,
                platforms: Vec::new(),
                ..Default::default()
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;

    // Build env
    let mut env_entries = Vec::new();
    for e in env_list {
        env_entries.push(super::env_flag(e)?);
    }

    // Build aliases
    let mut alias_entries = Vec::new();
    for a in &args.aliases {
        alias_entries.push(super::alias_flag(a)?);
    }

    // Build scripts — normalize shell escape artifacts (bash escapes ! to \! in double quotes)
    let scripts = if post_apply_list.is_empty() {
        None
    } else {
        Some(config::ScriptSpec {
            post_apply: post_apply_list
                .iter()
                .map(|s| config::ScriptEntry::Simple(s.replace("\\!", "!")))
                .collect(),
            ..Default::default()
        })
    };

    // Build document
    let mut doc = config::ModuleDocument {
        api_version: cfgd_core::API_VERSION.to_string(),
        kind: "Module".to_string(),
        metadata: config::ModuleMetadata {
            name: name.to_string(),
            description: desc,
            // Scaffolded with a version so the module is taggable by the
            // generated release workflow without a follow-up edit.
            version: Some("0.1.0".to_string()),
        },
        spec: config::ModuleSpec {
            depends: dep_list,
            platforms: Vec::new(),
            packages: package_entries,
            files: file_entries,
            env: env_entries,
            aliases: alias_entries,
            scripts,
            system: std::collections::BTreeMap::new(),
        },
    };

    // Apply --set overrides
    if !sets.is_empty() {
        apply_module_sets(sets, &mut doc)?;
    }

    std::fs::create_dir_all(&module_dir)?;
    if is_private {
        for file in &adoptions {
            add_to_gitignore(
                &config_dir,
                &format!("modules/{}/files/{}", name, file.basename),
            )?;
        }
    }
    adopt_files(&adoptions, printer)?;
    scaffold_module_document(&doc, &module_yaml_path)?;

    // The heading above already names the module; a section respelling it
    // makes the reader check whether two subjects are in play.
    let summary_sec = printer.section(format!(
        "Created at {}",
        cfgd_core::fold_home_in_text(&module_dir.display_posix())
    ));
    if !doc.spec.packages.is_empty() {
        summary_sec.kv(
            "Packages",
            doc.spec
                .packages
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    if !doc.spec.files.is_empty() {
        summary_sec.kv("Files", doc.spec.files.len().to_string());
    }
    if !doc.spec.depends.is_empty() {
        summary_sec.kv("Dependencies", doc.spec.depends.join(", "));
    }
    drop(summary_sec);

    printer.hint(super::success_next_step(super::Mutation::ModuleCreated {
        name,
    }));
    printer.hint(format!("Fine-tune with `cfgd module edit {name}`"));

    update_workflow_best_effort(cli, printer);

    // Apply if requested
    let mut applied = false;
    // Deferred so the structured payload below still reaches `-o json`
    // consumers before the process exits nonzero on a failed apply.
    let mut outcome = crate::cli::apply::ApplyOutcome::success();
    if args.apply {
        let cfg = run.config()?;
        let mut registry = super::build_registry_with_config(Some(cfg));
        registry.set_system_config_dir(&config_dir);
        // Held until the module below has resolved and the run may write under
        // this home.
        let store_hold = run.hold_store();

        let platform = cfgd_core::platform::Platform::current();
        let mgr_map = registry.manager_map();
        let cache_base = module_cache_dir(cli)?;
        let pkg_cx = run.package_context()?;
        let mut resolved_modules = modules::resolve_modules(
            std::slice::from_ref(name),
            &config_dir,
            &cache_base,
            &[],
            platform,
            &mgr_map,
            Some(&pkg_cx),
            printer,
            &modules::refuse_floor_bootstrap,
        )?;
        // The run applies this one module and takes the backups the active
        // profile declares before it writes, as every apply does.
        let backup_profile = run.active_profile_name();
        let mut resolved = config::ResolvedProfile::of_modules(&[], &backup_profile);
        let composed = crate::cli::helpers::active_profile_backups(run);
        if let Some(composed) = &composed {
            crate::cli::helpers::disclose_permitted_scripts(
                run,
                cfg,
                composed,
                std::slice::from_ref(name),
                false,
                &composed.resolved.merged.backups,
                printer,
            );
        }
        let named = std::slice::from_ref(name);
        resolved.take_backups_of(crate::cli::helpers::left_out_of(run, composed, named));
        let store = store_hold.open_for(cfg, &resolved.merged, &resolved_modules)?;
        let pkg_cx = run.package_context()?;

        // A source's item awaiting a decision is left out of this run as it is out
        // of `cfgd apply --module`.
        let (withheld, _review) = crate::cli::plan_ops::withheld_for_run(
            run,
            store,
            cfg,
            crate::cli::plan_ops::DesiredOwnership {
                resolved: &resolved,
                entry_owners: &cfgd_core::reconciler::merged_entry_owners(
                    &resolved,
                    &resolved_modules,
                ),
            },
            true,
            crate::cli::plan_ops::DecisionWrites::ReadOnly,
            &cfgd_core::reconciler::ActualPackages::default(),
        )?;
        let exclusions = cfgd_core::reconciler::DecisionExclusions::from_withheld(&withheld)?
            .sparing_skipped_sources(store, &resolved.merged)?;
        let owns_the_store = cfgd_core::reconciler::owns_decision_store(
            &cli.config,
            cli.state_dir.is_some(),
            cli.scope(),
        )?;

        let reconciler = cfgd_core::reconciler::Reconciler::new(&registry, store)
            .with_config_dir(&config_dir)
            .withholding_env_surface(exclusions.withholds_env_surface())
            .withholding_rows(&exclusions)
            .diffing_installed(&pkg_cx)
            // The run is scoped to the one module named on the command line and
            // resolved no profile, so it saw the same partial picture
            // `cfgd apply --module` does: an entry another layer still declares
            // is not an entry that left the config.
            .pruning_managed_resources(false)
            // No profile was resolved, so the module this run is about is what
            // the recorded apply names. Left unset, the row stores an empty
            // scope and `cfgd status` shows no `Scope` until some later run
            // happens to name one.
            .recording_scope(cfgd_core::reconciler::Owner::module(name).token());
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

        // The module just created is the whole of this run: one owner, no
        // profile, and the same skeleton `cfgd apply` renders. Its `Modules`
        // row is delta-only like every other invocation-named run — the verb
        // already named what it created, so the row appears only if the
        // resolution folded a `depends:` in. The config the registry was built
        // from still declares its subscriptions, and where this run's
        // configuration comes from is a fact about the config, not about
        // whether a profile resolved.
        let header_modules = cfgd_core::output::HeaderModule::of_isolate(&resolved_modules);
        let declared = cfgd_core::reconciler::ComposedSource::from_declared(&cfg.spec.sources);
        let run_ctx = cfgd_core::reconciler::RunContext {
            title: cfgd_core::reconciler::RunTitle::Apply,
            config_path: Some(cli.config.as_path()),
            profile: None,
            profile_reason: None,
            sources: &declared,
            modules: &header_modules,
            profile_inherits: &[],
            trigger: None,
            subject: None,
            unit_source: None,
        };
        // Same requirement as `cfgd init --apply-module`: the apply records
        // module state from this slice, and regenerates the env files from
        // the PATH directories of a manager it bootstrapped mid-run.
        //
        // see helpers::run_state_dir — honor --state-dir so this lock
        // mutually-excludes against `cfgd apply` and the daemon.
        let abort = cfgd_core::AbortFlag::new();
        let state_dir = run_state_dir(cli.state_dir.as_deref(), cli.scope())?;
        let backup_specs = cfgd_core::backup::specs_run_with_apply(&resolved.merged.backups, store);
        let backup_units = cfgd_core::backup::bind_apply_units(
            &backup_specs,
            &config_dir,
            &backup_profile,
            &state_dir,
            cfgd_core::reconciler::ReconcileContext::Apply,
            &abort,
            printer,
            || {
                cfgd_core::reconciler::still_deployed(
                    store,
                    &registry,
                    &config_dir,
                    &resolved,
                    &resolved_modules,
                )
            },
        )?;
        let apply_run = cfgd_core::reconciler::ApplyRun::new(run_ctx, &plan)
            .with_withheld(&withheld)
            .decisions_answerable(owns_the_store);
        let mut exec = crate::cli::apply::ReconcilerExecutor::unscoped(
            &reconciler,
            &resolved,
            &config_dir,
            &resolved_modules,
            &abort,
            state_dir.clone(),
            owns_the_store.then_some(cache_base.as_path()),
            &cfg.spec.modules_effective().registries,
        );
        if plan.total_actions() == 0 {
            apply_run.converged(printer, &exec);
            // `module create` exposes no scoping flag, so the verdict takes the
            // filter-less arm of the one helper that owns both spellings.
            crate::cli::plan_ops::report_plan_verdict(
                printer,
                0,
                None,
                withheld.pending.len(),
                &crate::cli::PreviewScope::unscoped(),
            );
            apply_run.render_withheld_hints(printer);
        } else {
            let confirm = if args.yes {
                cfgd_core::reconciler::Confirm::Skip
            } else {
                cfgd_core::reconciler::Confirm::Ask("Apply these changes?")
            };
            let apply_run = apply_run.with_pending_backups(&backup_units, store);
            let watch = crate::cli::apply::register_abort_handlers(&abort);
            let disposition = apply_run.execute(printer, confirm, &mut exec)?;
            drop(watch);
            match disposition {
                cfgd_core::reconciler::RunDisposition::Applied { result, .. } => {
                    outcome = crate::cli::apply::ApplyOutcome::of(&result);
                    // The rows this apply just recorded carry no hash; settle
                    // them here as every applying verb does, or the daemon's
                    // next tick backfills them and reports the backfill as
                    // deployed files having moved.
                    crate::cli::apply::refresh_link_deployed_hashes(
                        &reconciler,
                        &resolved,
                        &resolved_modules,
                    );
                    // A module whose packages come from a manager this apply
                    // bootstrapped leaves the invoking shell one `source` away
                    // from reaching them.
                    crate::cli::plan_ops::print_caveats(&result, printer);
                    apply_run.render_withheld_hints(printer);
                    applied = outcome.aborted_code.is_none();
                }
                cfgd_core::reconciler::RunDisposition::ApplyFailed { error, backups } => {
                    return Err(crate::cli::error::apply_failed(
                        error,
                        &backup_specs,
                        &backups,
                    ));
                }
                cfgd_core::reconciler::RunDisposition::Declined => {
                    printer
                        .status(Role::Info, "Skipped")
                        .detail("run `cfgd apply` to apply later");
                    printer.emit(Doc::new().with_data(serde_json::json!({
                        "name": name,
                        "path": cfgd_core::to_posix_string(&module_dir),
                        "applied": false,
                    })));
                    return Ok(());
                }
                cfgd_core::reconciler::RunDisposition::NobodyToAsk => {
                    return Err(crate::cli::error::needs_confirmation(
                        "apply",
                        "The apply",
                        "apply",
                    ));
                }
                // Unreachable for a run carrying a plan with work and no
                // `preview_only`, and none of them ran an action.
                cfgd_core::reconciler::RunDisposition::NothingToDo
                | cfgd_core::reconciler::RunDisposition::Previewed
                | cfgd_core::reconciler::RunDisposition::BackupsApplied { .. } => {}
            }
        }
    }

    printer.emit(Doc::new().with_data(serde_json::json!({
        "name": name,
        "path": cfgd_core::to_posix_string(&module_dir),
        "applied": applied,
    })));

    outcome.into_result()
}

// --- Module Update (local) ---

pub fn cmd_module_update_local(
    cli: &Cli,
    printer: &Printer,
    args: &ModuleUpdateArgs,
) -> anyhow::Result<()> {
    let name = &args.name;
    let (add_packages, remove_packages) = cfgd_core::split_add_remove(&args.packages);
    let (add_files, remove_files) = cfgd_core::split_add_remove(&args.files);
    let (add_env, remove_env) = cfgd_core::split_add_remove(&args.env);
    let (add_aliases, remove_aliases) = cfgd_core::split_add_remove(&args.aliases);
    let (add_depends, remove_depends) = cfgd_core::split_add_remove(&args.depends);
    let (add_post_apply, remove_post_apply) = cfgd_core::split_add_remove(&args.post_apply);
    let description = args.description.as_deref();
    let sets = &args.sets;
    validate_resource_name(name, "Module", "<NAME>")?;
    printer.heading_owner_prefixed("Update", &OwnerLabel::new("module", name));

    let config_dir = config_dir(cli);
    let (mut doc, module_yaml_path) = match load_module_document(&config_dir, name) {
        Ok(v) => v,
        Err(e) => {
            let error_kind = e.error_code();
            let message = e.to_string();
            return Err(crate::cli::cli_error_ctx(
                e.into(),
                name,
                error_kind,
                message,
                serde_json::json!({}),
            ));
        }
    };
    let module_dir = cfgd_core::declared_modules_dir(&config_dir).join(name);
    let files_dir = module_dir.join("files");
    let mut changes = 0u32;

    // Update description
    if let Some(desc) = description {
        doc.metadata.description = if desc.is_empty() {
            None
        } else {
            Some(desc.to_string())
        };
        changes += 1;
    }

    // Add dependencies
    for dep in &add_depends {
        if !doc.spec.depends.contains(dep) {
            doc.spec.depends.push(dep.clone());
            printer
                .status(Role::Ok, "Added dependency")
                .qualifier(dep.clone());
            changes += 1;
        }
    }

    // Remove dependencies
    for dep in &remove_depends {
        let before = doc.spec.depends.len();
        doc.spec.depends.retain(|d| d != dep);
        if doc.spec.depends.len() < before {
            printer
                .status(Role::Ok, "Removed dependency")
                .qualifier(dep.clone());
            changes += 1;
        } else {
            printer.status_simple(Role::Warn, format!("Dependency '{}' not found", dep));
        }
    }

    // Add and remove packages, both through the SAME parser: a prefix legal to
    // add is legal to remove, and the removal strips it rather than searching
    // for a name that carries it.
    let native = Platform::current().native_manager().to_string();
    for pkg_str in &add_packages {
        let pkg = module_package_ref(pkg_str, &native)?;
        if doc.spec.packages.iter().any(|p| p.name == pkg.name) {
            printer.status_simple(
                Role::Info,
                format!(
                    "{} '{}' already in module",
                    pkg.noun_capitalized(),
                    pkg.name
                ),
            );
            continue;
        }
        let qualifier = pkg.display(&native);
        let pkg_noun = pkg.noun();
        doc.spec.packages.push(config::ModulePackageEntry {
            name: pkg.name,
            min_version: None,
            // The REGISTERED manager, never the schema path: `prefer` is a
            // persisted manager name and `brew.casks` is not one.
            prefer: pkg.manager.into_iter().collect(),
            deny: Vec::new(),
            aliases: std::collections::HashMap::new(),
            script: None,
            platforms: Vec::new(),
            ..Default::default()
        });
        printer
            .status(Role::Ok, format!("Added {}", pkg_noun))
            .qualifier(qualifier);
        changes += 1;
    }

    for pkg_str in &remove_packages {
        let pkg = module_package_ref(pkg_str, &native)?;
        let before = doc.spec.packages.len();
        doc.spec.packages.retain(|p| p.name != pkg.name);
        if doc.spec.packages.len() < before {
            printer
                .status(Role::Ok, format!("Removed {}", pkg.noun()))
                .qualifier(pkg.display(&native));
            changes += 1;
        } else {
            printer.status_simple(
                Role::Warn,
                format!(
                    "{} '{}' not found in module",
                    pkg.noun_capitalized(),
                    pkg.name
                ),
            );
        }
    }

    // Add files. One already tracked is left as it is, or moved to the target
    // it was given.
    let mut new_files: Vec<String> = Vec::with_capacity(add_files.len());
    for spec in &add_files {
        let basename = file_spec_basename(spec)?;
        let source_key = format!("files/{basename}");
        let entries: Vec<ManagedName> = doc
            .spec
            .files
            .iter()
            .filter(|f| f.source == source_key)
            .map(|f| ManagedName {
                target: PathBuf::from(&f.target),
                opaque: f.encryption.is_some() || f.patch.is_some(),
            })
            .collect();
        if !entries.is_empty() {
            refuse_another_file_of_that_name(name, spec, &files_dir.join(&basename), &entries)?;
            let Some(target) = moved_target(name, spec, &entries)? else {
                printer.status_simple(Role::Info, format!("File '{basename}' already in module"));
                continue;
            };
            refuse_taken_target(
                name,
                &target,
                doc.spec.files.iter().map(|f| PathBuf::from(&f.target)),
            )?;
            for file in doc.spec.files.iter_mut().filter(|f| f.source == source_key) {
                file.target = cfgd_core::to_posix_string(&target);
            }
            printer
                .status(Role::Ok, "Updated file target")
                .qualifier(moved_file_label(&basename, printer.arrow(), &target));
            changes += 1;
        } else {
            new_files.push(spec.clone());
        }
    }
    let adoptions = plan_file_adoption(name, &new_files, &files_dir)?;
    for file in &adoptions {
        refuse_taken_target(
            name,
            &file.target,
            doc.spec.files.iter().map(|f| PathBuf::from(&f.target)),
        )?;
        doc.spec.files.push(config::ModuleFileEntry {
            patch: None,
            source: format!("files/{}", file.basename),
            target: cfgd_core::to_posix_string(&file.target),
            strategy: None,
            private: args.private,
            encryption: None,
            permissions: None,
        });
        printer
            .status(Role::Ok, "Added file")
            .qualifier(cfgd_core::fold_home_in_text(&file.target.display_posix()));
        changes += 1;
    }

    // Remove files
    for target in &remove_files {
        let expanded =
            cfgd_core::expand_tilde(&PathBuf::from(target), cfgd_core::FILE_TARGET_ROLE)?;
        // The two spellings are compared, so both fold.
        let target_str = cfgd_core::to_posix_string(&expanded);
        let before = doc.spec.files.len();
        let mut removed_source = None;
        let mut kept = Vec::with_capacity(before);
        for f in std::mem::take(&mut doc.spec.files) {
            let f_target =
                cfgd_core::expand_tilde(&PathBuf::from(&f.target), cfgd_core::FILE_TARGET_ROLE)?;
            if cfgd_core::to_posix_string(&f_target) == target_str || f.target == *target {
                removed_source = Some(f.source.clone());
            } else {
                kept.push(f);
            }
        }
        doc.spec.files = kept;
        if doc.spec.files.len() < before {
            // Clean up the source file
            if let Some(ref source) = removed_source {
                let source_path = module_dir.join(source);
                if source_path.exists() {
                    if source_path.is_dir() {
                        std::fs::remove_dir_all(&source_path)?;
                    } else {
                        std::fs::remove_file(&source_path)?;
                    }
                }
            }
            printer
                .status(Role::Ok, "Removed file")
                .qualifier(target.clone());
            changes += 1;
        } else {
            printer.status_simple(Role::Warn, format!("File '{}' not found in module", target));
        }
    }

    // Add env vars
    for e in &add_env {
        let ev = super::env_flag(e)?;
        cfgd_core::merge_env(&mut doc.spec.env, std::slice::from_ref(&ev));
        printer
            .status(Role::Ok, "Set env")
            .qualifier(crate::cli::helpers::quoted_assignment(&ev.name, &ev.value));
        changes += 1;
    }

    // Remove env vars
    for key in &remove_env {
        let before = doc.spec.env.len();
        doc.spec.env.retain(|ev| ev.name != *key);
        if doc.spec.env.len() < before {
            printer
                .status(Role::Ok, "Removed env")
                .qualifier(key.clone());
            changes += 1;
        } else {
            printer.status_simple(Role::Warn, format!("Env var '{}' not found", key));
        }
    }

    // Add aliases
    for a in &add_aliases {
        let alias = super::alias_flag(a)?;
        cfgd_core::merge_aliases(&mut doc.spec.aliases, std::slice::from_ref(&alias));
        printer
            .status(Role::Ok, "Set alias")
            .qualifier(crate::cli::helpers::quoted_assignment(
                &alias.name,
                &alias.command,
            ));
        changes += 1;
    }

    // Remove aliases
    for name in &remove_aliases {
        let before = doc.spec.aliases.len();
        doc.spec.aliases.retain(|a| a.name != *name);
        if doc.spec.aliases.len() < before {
            printer
                .status(Role::Ok, "Removed alias")
                .qualifier(name.clone());
            changes += 1;
        } else {
            printer.status_simple(Role::Warn, format!("Alias '{}' not found", name));
        }
    }

    // Add post-apply scripts. `--add-post-apply-script` takes the same
    // free-form body a YAML `run:` field would, so condense before it lands
    // in a status subject below — a multi-line value must never go raw.
    for script in &add_post_apply {
        let scripts = doc
            .spec
            .scripts
            .get_or_insert_with(config::ScriptSpec::default);
        let entry = config::ScriptEntry::Simple(script.clone());
        if !scripts.post_apply.contains(&entry) {
            scripts.post_apply.push(entry);
            printer
                .status(Role::Ok, "Added post-apply script")
                .qualifier(condense_script_label(script));
            changes += 1;
        }
    }

    // Remove post-apply scripts. A module with no scripts block at all still
    // reports the script as not-found, matching the env/alias remove paths
    // rather than silently no-opping.
    for script in &remove_post_apply {
        let removed = doc
            .spec
            .scripts
            .as_mut()
            .map(|scripts| {
                let before = scripts.post_apply.len();
                scripts.post_apply.retain(|e| e.run_str() != script);
                scripts.post_apply.len() < before
            })
            .unwrap_or(false);
        let label_text = condense_script_label(script);
        if removed {
            printer
                .status(Role::Ok, "Removed post-apply script")
                .qualifier(label_text);
            changes += 1;
        } else {
            // Echo back the exact raw argument the user searched for — a
            // condensed/truncated view would hide a copy-paste-whitespace
            // mismatch that's exactly the thing worth debugging here.
            // `collapse_to_subject_line` flattens any embedded newlines
            // safely without truncating content.
            printer.status_simple(
                Role::Warn,
                format!("Script '{}' not found", collapse_to_subject_line(script)),
            );
        }
    }

    // Apply --set overrides
    if !sets.is_empty() {
        apply_module_sets(sets, &mut doc)?;
        changes += sets.len() as u32;
    }

    if changes == 0 {
        printer.emit(
            Doc::new()
                .status(Role::Info, "No changes specified")
                .with_data(serde_json::json!({
                    "name": name,
                    "changes": 0,
                })),
        );
        return Ok(());
    }

    if args.private {
        for file in &adoptions {
            add_to_gitignore(
                &config_dir,
                &format!("modules/{}/files/{}", name, file.basename),
            )?;
        }
    }
    adopt_files(&adoptions, printer)?;
    save_module_document(&doc, &module_yaml_path)?;
    printer.emit(
        Doc::new()
            .status(
                Role::Ok,
                format!(
                    "{} written",
                    cfgd_core::pluralize(changes as usize, "change")
                ),
            )
            .hint(super::success_next_step(super::Mutation::ModuleUpdated))
            .with_data(serde_json::json!({
                "name": name,
                "changes": changes,
            })),
    );

    Ok(())
}

// --- Module Edit ---

pub fn cmd_module_edit(cli: &Cli, printer: &Printer, name: &str) -> anyhow::Result<()> {
    validate_resource_name(name, "Module", "<NAME>")?;
    let config_dir = config_dir(cli);
    let module_yaml = cfgd_core::declared_modules_dir(&config_dir)
        .join(name)
        .join("module.yaml");

    if !module_yaml.exists() {
        // Carry the typed ModuleError::NotFound so the exit-code downcast resolves
        // to ExitCode::NotFound (6), uniform with every other named-resource miss.
        return Err(crate::cli::cli_error_ctx(
            cfgd_core::errors::CfgdError::Module(cfgd_core::errors::ModuleError::NotFound {
                name: name.to_string(),
            })
            .into(),
            name,
            "not_found",
            // absolute-path-ok: a human-facing error names the file as the filesystem does
            format!("Module '{}' not found at {}", name, module_yaml.posix()),
            serde_json::json!({ "path": cfgd_core::to_posix_string(&module_yaml) }),
        ));
    }

    open_in_editor(&module_yaml, printer)?;

    // Validate after editing — loop until valid or user cancels
    let mut valid = false;
    loop {
        let contents = std::fs::read_to_string(&module_yaml)?;
        match config::parse_module(&contents) {
            Ok(_) => {
                valid = true;
                break;
            }
            Err(e) => {
                printer.status_simple(
                    // no-next-step: the prompt below IS the next step
                    Role::Fail,
                    format!(
                        "Module '{}' has errors: {}",
                        name,
                        cfgd_core::output::collapse_to_subject_line(&e),
                    ),
                );
                if !crate::cli::error::reopen_or_refuse(printer, name, &module_yaml)? {
                    break;
                }
                open_in_editor(&module_yaml, printer)?;
            }
        }
    }

    if valid {
        printer.emit(
            Doc::new()
                // verdict-row-ok: a validation verdict on what cfgd found
                .status(Role::Ok, format!("Module '{}' is valid", name))
                .hint(super::success_next_step(super::Mutation::ModuleUpdated))
                .with_data(serde_json::json!({
                    "name": name,
                    "path": cfgd_core::to_posix_string(&module_yaml),
                    "valid": true,
                })),
        );
    } else {
        printer.emit(
            Doc::new()
                .status(Role::Warn, "Saved with validation errors")
                .with_data(serde_json::json!({
                    "name": name,
                    "path": cfgd_core::to_posix_string(&module_yaml),
                    "valid": false,
                })),
        );
    }

    Ok(())
}

// --- Module Delete ---

/// Every path the state store records as deployed from `name`.
///
/// # Errors
///
/// The store cannot be read. The caller deletes a directory when the answer is
/// "none", so a failure is never one.
fn deployed_files(state: &cfgd_core::state::StateStore, name: &str) -> anyhow::Result<Vec<String>> {
    Ok(state
        .module_deployed_files(name)?
        .into_iter()
        .map(|row| row.file_path)
        .collect())
}

/// Whether `path` names anything, a link that leads nowhere included. A path
/// that cannot be examined counts as present.
fn is_present(path: &Path) -> bool {
    !matches!(path.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

/// Remove what cfgd recorded about module `name`, whose directory is already
/// gone: its lock entry, its applied state and its file records. Returns
/// `false` when nothing is recorded.
///
/// The `package` tracking rows stay, because the next apply reads them to
/// uninstall what nothing wants any more. So does the record of a deployed link
/// that still resolves: it keeps the checkout the link points into.
fn delete_module_records(
    run: &RunContext<'_>,
    name: &str,
    yes: bool,
    purge: bool,
) -> anyhow::Result<bool> {
    let cli = run.cli();
    let printer = run.printer();
    let config_dir = config_dir(cli);
    let mut lockfile = modules::load_lockfile(&config_dir)?;
    let had_lock = lockfile.modules.iter().any(|e| e.name == name);
    // Opening the store creates it, which a delete that finds nothing must not.
    let has_store = super::helpers::run_state_db(cli.state_dir.as_deref(), cli.scope())
        .is_some_and(|db| is_present(&db));
    if !had_lock && !has_store {
        return Ok(false);
    }
    let state = has_store
        .then(|| open_state_store(cli.state_dir.as_deref(), cli.scope()))
        .transpose()?;
    let (deployed, applied) = match &state {
        Some(state) => (
            deployed_files(state, name)?,
            state.module_state_by_name(name)?.is_some(),
        ),
        None => (Vec::new(), false),
    };
    if !had_lock && deployed.is_empty() && !applied {
        return Ok(false);
    }
    if let Some(why) = super::modules_still_needed(
        &super::ModuleUsers::of(run)?,
        &std::collections::BTreeSet::from([name]),
        None,
    )?
    .remove(name)
    {
        return Err(crate::cli::cli_error(
            name,
            "in_use",
            format!("Cannot delete the records of module '{name}': {why}"),
            serde_json::json!({ "reason": why }),
        ));
    }
    if !yes
        && !crate::cli::error::confirm_or_refuse(
            printer,
            &format!("Module '{name}' has no directory. Delete what cfgd recorded about it?"),
            name,
            &format!("Deleting the records of module '{name}'"),
            "delete them",
        )?
    {
        emit_delete_cancelled(printer, name);
        return Ok(true);
    }

    let mut files_processed = 0usize;
    let mut left = Vec::new();
    let mut forget = Vec::new();
    let purge_sec = (purge && !deployed.is_empty()).then(|| printer.section("Purging Files"));
    for path in &deployed {
        let target = Path::new(path);
        if let Some(section) = &purge_sec {
            if purge_target(target, section)? {
                files_processed += 1;
            }
            forget.push((name, path.as_str()));
            continue;
        }
        if is_present(target) {
            left.push(cfgd_core::fold_home_in_text(path));
        }
        if !(target.is_symlink() && target.exists()) {
            forget.push((name, path.as_str()));
        }
    }
    drop(purge_sec);
    if let Some(state) = &state {
        state.delete_module_file_rows(&forget)?;
        state.remove_module_state(name)?;
    }
    if had_lock {
        lockfile.modules.retain(|e| e.name != name);
        modules::save_lockfile(&config_dir, &lockfile)?;
        printer.status_simple(Role::Info, "Removed from modules.lock");
    }
    if !left.is_empty() {
        printer
            .status(
                Role::Warn,
                format!(
                    "Left {} in place",
                    cfgd_core::pluralize(left.len(), "deployed file")
                ),
            )
            .detail(left.join(", "));
    }
    // Reported after the payload: the records are gone whatever came of this.
    let env_files = take_out_of_env_files(run, name);
    printer.emit(
        Doc::new()
            .status(
                Role::Ok,
                "Deleted the module's records; its directory was already gone",
            )
            .with_data(serde_json::json!({
                "name": name,
                "cancelled": false,
                "filesProcessed": files_processed,
                "removedFromLockfile": had_lock,
                "purge": purge,
                "directoryMissing": true,
            })),
    );
    env_files?.into_result()?;
    Ok(true)
}

fn emit_delete_cancelled(printer: &Printer, name: &str) {
    printer.emit(
        Doc::new()
            .status(Role::Info, "Cancelled")
            .with_data(serde_json::json!({
                "name": name,
                "cancelled": true,
            })),
    );
}

/// Remove one deployed target; `false` when nothing is there.
fn purge_target(
    target: &Path,
    section: &cfgd_core::output::section_guard::SectionGuard<'_>,
) -> anyhow::Result<bool> {
    if !target.is_symlink() && !target.exists() {
        return Ok(false);
    }
    if target.is_dir() && !target.is_symlink() {
        std::fs::remove_dir_all(target)?;
    } else {
        std::fs::remove_file(target)?;
    }
    section.status_simple(
        Role::Info,
        format!(
            "Purged {}",
            cfgd_core::fold_home_in_text(&target.display_posix())
        ),
    );
    Ok(true)
}

/// The refusal to delete a module whose `files:` cannot be read. Its directory
/// is the only list of the files to purge, and the only copy of the files its
/// links point at, so nothing is removed.
fn undeletable_module(
    name: &str,
    module_dir: &Path,
    purge: bool,
    deployed: &[String],
    cause: cfgd_core::errors::CfgdError,
) -> anyhow::Error {
    let undone = if purge { "purged" } else { "restored" };
    let mut message = format!(
        "Module '{name}' was not deleted and none of its files were {undone}, because the files it declares cannot be read: {cause}"
    );
    if !deployed.is_empty() {
        message.push_str("; still deployed: ");
        message.push_str(&cfgd_core::fold_home_in_text(&deployed.join(", ")));
    }
    // absolute-path-ok: a human-facing error names the directory as the filesystem does
    let hint = format!(
        "Fix {0}/module.yaml and run the delete again, or remove {0} by hand and run it again to remove the records",
        module_dir.posix()
    );
    crate::cli::cli_error_ctx_with_hints(
        cause.into(),
        name,
        "module_unreadable",
        message,
        serde_json::json!({
            "path": cfgd_core::to_posix_string(module_dir),
            "purge": purge,
            "deployedFiles": deployed,
        }),
        vec![hint.into()],
    )
}

/// Take the variables of module `name`, just deleted, out of the env files on a machine
/// with no profile selected. Beside a profile the next run of all of it does so.
///
/// It is an apply of its own, so `cfgd log` lists it and a rollback has what it replaced.
fn take_out_of_env_files(
    run: &RunContext<'_>,
    name: &str,
) -> anyhow::Result<crate::cli::apply::ApplyOutcome> {
    let nothing = crate::cli::apply::ApplyOutcome::success();
    let Some(composed) = crate::cli::helpers::no_profile_selected(run) else {
        return Ok(nothing);
    };
    let (cli, printer) = (run.cli(), run.printer());
    let left_out = crate::cli::helpers::left_out_of(run, Some(composed), &[]);
    let mut resolved = config::ResolvedProfile::of_modules(&[], config::UNKNOWN_PROFILE);
    resolved.take_backups_of(left_out);
    let registry = super::build_registry_with_config(run.config_unannounced().ok());
    let state = open_state_store(cli.state_dir.as_deref(), cli.scope())?;
    let reconciler = cfgd_core::reconciler::Reconciler::new(&registry, &state)
        .with_config_dir(run.config_dir())
        .pruning_managed_resources(false)
        .recording_scope(cfgd_core::reconciler::Owner::module(name).token());
    let context = cfgd_core::reconciler::ReconcileContext::Apply;
    let plan = reconciler.plan(&resolved, vec![], vec![], vec![], context)?;
    for warning in &plan.warnings {
        printer.alert(warning);
    }
    if plan.total_actions() == 0 {
        return Ok(nothing);
    }
    let state_dir = run_state_dir(cli.state_dir.as_deref(), cli.scope())?;
    let _lock = cfgd_core::acquire_apply_lock(&state_dir)?;
    let result = reconciler.apply(
        &plan,
        &resolved,
        run.config_dir(),
        printer,
        None,
        &[],
        context,
        true,
        None,
        &cfgd_core::AbortFlag::new(),
    )?;
    Ok(crate::cli::apply::ApplyOutcome::of(&result))
}

pub fn cmd_module_delete(
    run: &RunContext<'_>,
    name: &str,
    yes: bool,
    purge: bool,
    ignore_not_found: bool,
) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    validate_resource_name(name, "Module", "<NAME>")?;
    printer.heading_title(&TitleLabel::new("Delete Module", name));

    let config_dir = config_dir(cli);
    let module_dir = cfgd_core::declared_modules_dir(&config_dir).join(name);

    if !is_present(&module_dir) {
        if delete_module_records(run, name, yes, purge)? {
            return Ok(());
        }
        if ignore_not_found {
            return crate::cli::emit_not_found_ignored(printer, "module", name);
        }
        // Carry the typed ModuleError::NotFound so the exit-code downcast resolves
        // to ExitCode::NotFound (6), uniform with every other named-resource miss.
        return Err(crate::cli::cli_error_ctx(
            cfgd_core::errors::CfgdError::Module(cfgd_core::errors::ModuleError::NotFound {
                name: name.to_string(),
            })
            .into(),
            name,
            "not_found",
            // absolute-path-ok: a human-facing error names the directory as the filesystem does
            format!("Module '{}' not found at {}", name, module_dir.posix()),
            serde_json::json!({ "path": cfgd_core::to_posix_string(&module_dir) }),
        ));
    }

    // Safety: refuse if any profile references this module
    let ModuleReferences {
        using: referencing,
        unreadable,
    } = profiles_using_module(&profiles_dir(cli), name)?;
    if !referencing.is_empty() {
        return Err(crate::cli::cli_error(
            name,
            "in_use",
            format!(
                "Cannot delete module '{}' — referenced by {}: {}. Remove it from those profiles first.",
                name,
                cfgd_core::plural_noun(referencing.len(), "profile"),
                referencing.join(", ")
            ),
            serde_json::json!({ "profiles": &referencing }),
        ));
    }

    for profile in &unreadable {
        printer.status_simple(
            Role::Warn,
            format!("Profile '{profile}' cannot be read and may still list module '{name}'"),
        );
    }

    let module = match modules::load_module(&module_dir) {
        Ok(module) => Some(module),
        Err(e) => {
            let deployed = match open_existing_state_store(cli.state_dir.as_deref(), cli.scope())? {
                Some(state) => deployed_files(&state, name)?,
                None => Vec::new(),
            };
            // A directory holding no module.yaml, of a module no apply deployed
            // from, declares no file to purge or restore.
            if is_present(&module_dir.join("module.yaml")) || !deployed.is_empty() {
                return Err(undeletable_module(name, &module_dir, purge, &deployed, e));
            }
            None
        }
    };

    if !yes
        && !crate::cli::error::confirm_or_refuse(
            printer,
            &format!("Delete module '{name}'?"),
            name,
            &format!("Deleting module '{name}'"),
            "delete it",
        )?
    {
        emit_delete_cancelled(printer, name);
        return Ok(());
    }

    let mut files_processed = 0usize;
    if let Some(module) = module {
        if purge {
            // Purge mode: remove all files deployed by this module to target locations.
            // This replaces symlink restoration — there's nothing to restore when
            // everything is being removed.
            let purge_sec = printer.section("Purging Files");
            for file_entry in &module.spec.files {
                let target = cfgd_core::expand_tilde(
                    std::path::Path::new(&file_entry.target),
                    cfgd_core::FILE_TARGET_ROLE,
                )?;
                if purge_target(&target, &purge_sec)? {
                    files_processed += 1;
                }
            }
            drop(purge_sec);
        } else {
            // Default: restore symlinked files before deleting the module directory.
            // When module create adopts files, it moves them into the module dir and
            // symlinks the original location back. Delete reverses that.
            let restore_sec = printer.section("Restoring Files");
            for file_entry in &module.spec.files {
                let target = cfgd_core::expand_tilde(
                    std::path::Path::new(&file_entry.target),
                    cfgd_core::FILE_TARGET_ROLE,
                )?;
                let source = module_dir.join(&file_entry.source);

                if let Ok(link_dest) = std::fs::read_link(&target)
                    && link_dest.starts_with(&module_dir)
                    && source.exists()
                {
                    std::fs::remove_file(&target).ok();
                    if source.is_dir() {
                        cfgd_core::copy_dir_recursive(&source, &target)?;
                    } else {
                        // unrecorded-write-ok: the user's own file, given back with the module gone
                        std::fs::copy(&source, &target)?;
                    }
                    restore_sec.status_simple(
                        Role::Info,
                        format!(
                            "Restored {}",
                            cfgd_core::fold_home_in_text(&target.display_posix())
                        ),
                    );
                    files_processed += 1;
                }
            }
            drop(restore_sec);
        }
    }

    // Delete directory
    std::fs::remove_dir_all(&module_dir)?;

    // Clean module state from DB
    if let Ok(state) = open_state_store(cli.state_dir.as_deref(), cli.scope())
        && let Err(e) = state.remove_module_state(name)
    {
        printer
            .status(Role::Warn, "Failed to clean module state")
            .qualifier(cfgd_core::output::collapse_to_subject_line(&e));
    }

    // Clean from lockfile if present
    let mut lockfile = modules::load_lockfile(&config_dir)?;
    let had_lock = lockfile.modules.iter().any(|e| e.name == name);
    if had_lock {
        lockfile.modules.retain(|e| e.name != name);
        modules::save_lockfile(&config_dir, &lockfile)?;
        printer.status_simple(Role::Info, "Removed from modules.lock");
    }
    // Reported after the payload: the module is gone whatever came of this.
    let env_files = take_out_of_env_files(run, name);

    printer.emit(
        Doc::new()
            .status(Role::Ok, "Deleted")
            .with_data(serde_json::json!({
                "name": name,
                "cancelled": false,
                "filesProcessed": files_processed,
                "removedFromLockfile": had_lock,
                "purge": purge,
                "directoryMissing": false,
            })),
    );

    update_workflow_best_effort(cli, printer);

    env_files?.into_result()
}
