use super::*;

// no-header-ok: same as apply — `reconciler::ApplyRun` renders the header
// once the plan is final, so the profile label is carried down to it and
// printed there.
pub fn cmd_plan(run: &RunContext<'_>, args: &PlanArgs) -> anyhow::Result<()> {
    let printer = run.printer();
    let reconcile_context = super::apply::parse_reconcile_context(&args.context)?;

    // --from: clone from a git source, or read a local config directory in
    // place; either way the run reads the document the source put there.
    let from_run;
    let from_ctx;
    let ctx = match &args.from {
        Some(from) => {
            from_run = init::from_run(run.cli(), from, printer)?;
            from_ctx = RunContext::new(&from_run.0, printer, &from_run.1);
            &from_ctx
        }
        None => run,
    };
    let cli = ctx.cli();

    let config_dir = config_dir(cli);
    let module_filter: &[String] = &args.module;
    let with_profile = args.with_profile;

    super::apply::refuse_with_profile_without_module(with_profile, module_filter)?;

    // Opened around the whole derivation, config parse included:
    // the profile chain, the module bodies, the lockfiles and the declared
    // package manifests are all inputs a replay must re-check, and each reports
    // itself from its own read.
    let recorder = cfgd_core::ConfigInputRecorder::start();

    // Load config and profile — same pattern as cmd_apply. The header these
    // rows belong to is rendered once the plan is final, so the profile label
    // is carried down rather than printed here. An isolated run resolved no
    // profile, so it carries none and the header omits the row.
    let (cfg, resolved, profile_label, config_parsed) =
        load_config_and_profile_module_scoped(ctx, module_filter, with_profile)?;

    // Compose with sources (network refresh) and resolve modules through the one
    // shared desired-state resolver — same path apply takes.
    let store_hold = ctx.hold_store();
    let mut desired = match resolve_desired_state(
        ctx,
        &cfg,
        &resolved,
        module_filter,
        with_profile,
        printer,
        true,
        composition::ConstraintMode::Enforce,
        &floor_bootstrap_confirm(cli.yes, printer),
    ) {
        Ok(desired) => desired,
        Err(e) => return Err(store_hold.refused(e)),
    };
    store_hold.may_write(&cfg, &desired.resolved.merged, &desired.modules)?;
    // Taken before the other fields, because a partial move out of `desired`
    // would block the `&mut self` this accessor needs.
    // Built from the same config and composed packages this path would have
    // used, custom managers included.
    let mut registry = desired.take_registry(&cfg);
    let composed_sources = desired.sources;
    let mut resolved_modules = desired.modules;
    let mut effective_resolved = desired.resolved;
    registry.set_system_config_dir(&config_dir);

    let (phase_filter, state): (Option<PhaseFilter>, _) = store_hold.open_once(|| {
        // Resolve manifest files (Brewfile, package.json, etc.) into package lists
        ctx.resolve_manifest_packages(
            &mut effective_resolved.merged.packages,
            &mut effective_resolved.merged.layer_sources,
        )?;
        // `PhaseArg`'s base phase is clap-validated; a selector combined with
        // `--phase modules` is the one combination `resolve_phase_filter` still
        // has to reject at runtime (see its doc comment). Resolved only now that
        // `registry` carries every custom manager too, so a selector naming one
        // validates against the same vocabulary the plan itself will match.
        resolve_phase_filter(args.phase.clone(), &registry, printer)
    })?;

    // Isolated (--module without --with-profile): skip profile-level
    // packages/files — everything else profile-owned is already zeroed by
    // `resolve_desired_state`'s isolation (`effective_resolved`).
    let module_only = !module_filter.is_empty() && !with_profile;

    // ONE installed-state read for the whole command: the profile planner below
    // diffs against it, and `Reconciler::plan` diffs a module's declared
    // packages against the same enumeration, so a converged host asks each
    // manager once rather than once per surface.
    let pkg_cx = ctx.package_context()?;

    // An isolate names its own modules on the command line, so its row renders
    // only what the resolution ADDED to them.
    let header_modules = match module_only {
        true => cfgd_core::output::HeaderModule::of_isolate(&resolved_modules),
        false => cfgd_core::output::HeaderModule::of_resolved(&resolved_modules),
    };
    // The completeness question the apply asks: a plan of part of the config must
    // not list files another part still declares as removed.
    let scope_restricted = phase_filter.is_some()
        || !args.skip.is_empty()
        || !args.only.is_empty()
        || args.skip_scripts;
    // recorded-scope-ok: a plan writes no `applies` row, so it has no scope column to fill
    let reconciler = Reconciler::new(&registry, state)
        .with_config_dir(&config_dir)
        .deploying_from(&cli.config, caches_deployed_from(cli))
        .pruning_managed_resources(!module_only && !scope_restricted)
        .diffing_installed(&pkg_cx);

    // ONE bar for the whole planning wait. Two adjacent `narrate("Planning")`
    // calls read as one label but are not one bar: the first retires and the
    // second redraws, so a phase name can appear twice across the seam.
    // Taken BEFORE the plan consumes the module list: the decision rows below
    // are annotated with who actually wins each merged entry, and a module's
    // claim is part of that answer.
    let entry_owners = reconciler::merged_entry_owners(&effective_resolved, &resolved_modules);

    let (dry_run_fm, actual_packages, mut plan) =
        printer.narrate("Planning", |sp| -> anyhow::Result<_> {
            // Plan-only mode: no secret providers needed
            let (pkg_actions, file_actions, dry_run_fm, actual_packages) = if module_only {
                (
                    Vec::new(),
                    Vec::new(),
                    None,
                    cfgd_core::reconciler::ActualPackages::default(),
                )
            } else {
                sp.set_message("Planning Packages");
                let all_managers: Vec<&dyn cfgd_core::providers::PackageManager> = registry
                    .package_managers()
                    .iter()
                    .map(|m| m.as_ref())
                    .collect();
                // Mirror apply's prune guard so the preview matches what a real run does:
                // a scoped plan (--phase / --only / --skip / --skip-scripts) sees a
                // partial picture, so suppress prune previews with an empty tracked set.
                let cfgd_installed = if scope_restricted {
                    std::collections::HashSet::new()
                } else {
                    cfgd_installed_packages(state, &effective_resolved)?
                };
                // Profile-scoped: module packages are added separately by
                // `reconciler.plan` as `Action::Module`, so this planner must stay
                // profile-only to avoid double-handling them.
                let (pkg, actual) = packages::plan_packages_observed(
                    &effective_resolved.merged,
                    &[],
                    &all_managers,
                    &cfgd_installed,
                    &pkg_cx,
                )?;

                sp.set_message("Planning Files");
                let mut fm =
                    CfgdFileManager::new(&config_dir, &effective_resolved, ctx.file_strategy())?;
                fm.set_whole_files(reconciler::WholeFiles::of(
                    Some(state),
                    &config_dir,
                    ctx.file_strategy(),
                    &effective_resolved,
                    &resolved_modules,
                )?);

                let fa = fm.plan(&effective_resolved.merged)?;
                (pkg, fa, Some(fm), actual)
            };

            // The preview renders `brew install neovim (0.10.2)`, so this is a
            // path that consumes a version — priced survivor-gated (a package
            // the machine already holds is elided and never queried), and
            // under this bar so the wait is narrated, not dead air.
            sp.set_message("Resolving package versions");
            reconciler.fill_planned_versions(&mut resolved_modules, &registry.manager_map());

            let plan = reconciler.plan_observed(
                &effective_resolved,
                file_actions,
                pkg_actions,
                resolved_modules,
                reconcile_context,
                &mut |phase| sp.set_message(format!("Planning {}", phase.display_name())),
            )?;
            Ok((dry_run_fm, actual_packages, plan))
        })?;
    // Closed only once planning is done: the file, secret, system and script
    // planners read their own sources, and each stamps what it read.
    let config_inputs = recorder.finish();

    // A resource awaiting (or declined by) a source decision is not this run's
    // to plan. Pruned before the scope snapshot below, so the preview, the
    // counts and the payload all describe the set an apply would execute —
    // `apply` prunes with the same set, through the same gate. A preview writes
    // nothing, so an item classified but not yet recorded is withheld and
    // listed without a row being minted for it; the row lands when `cfgd
    // decide` answers it, or once an apply/tick proceeds.
    let (withheld, _review) = plan_ops::withheld_for_run(
        ctx,
        state,
        &cfg,
        plan_ops::DesiredOwnership {
            resolved: &effective_resolved,
            entry_owners: &entry_owners,
        },
        config_parsed,
        plan_ops::DecisionWrites::ReadOnly,
        &actual_packages,
    )?;
    // The discard is deliberate: the CLI runs no complement-resolve over
    // recorded drift, so the carrier's ids have no reader here.
    let _ = reconciler::withhold_from_plan(
        &mut plan,
        &reconciler::DecisionExclusions::from_withheld(&withheld)?
            .sparing_skipped_sources(state, &effective_resolved.merged)?,
        &registry,
    );

    // Snapshot scope before --skip/--only prune the plan, so a zero-action
    // preview distinguishes "in sync" from "a filter excluded pending work".
    let filter_active = phase_filter.is_some()
        || !args.skip.is_empty()
        || !args.only.is_empty()
        || args.skip_scripts;
    let mut scope = ScopeReport::capture(&plan, filter_active);

    // Apply --skip / --only filters. `known_module_names` reads the module
    // tree and lockfile ONCE, only when a filter is actually active — a
    // filter-less run (the common case) never pays that I/O.
    let known_modules = if args.skip.is_empty() && args.only.is_empty() {
        std::collections::HashSet::new()
    } else {
        known_module_names(&config_dir)
    };
    scope.filter_miss = filter_plan(
        &mut plan,
        &args.skip,
        &args.only,
        phase_filter.as_ref(),
        printer,
        &registry,
        &known_modules,
    );

    // Strip script phases when --skip-scripts is set
    if args.skip_scripts {
        strip_scripts_from_plan(&mut plan);
    }

    // Surfaced in the preview so `plan` never omits work a real apply would do.
    let pending_backups: Vec<String> = pending_backups(&effective_resolved.merged)
        .iter()
        .map(|b| b.name.clone())
        .collect();

    let saved_plan = plan_ops::saved_plan_for(
        ctx,
        &plan,
        state,
        filter_active,
        module_filter,
        &withheld,
        config_inputs,
    )?;

    let profile_inherits = effective_resolved.inherits_chain();
    let profile_reason = ctx.profile_reason_note();
    let run = reconciler::ApplyRun::new(
        reconciler::RunContext {
            title: reconciler::RunTitle::Plan,
            config_path: Some(&cli.config),
            profile: profile_label.as_deref(),
            profile_reason: profile_reason.as_deref(),
            sources: &composed_sources,
            modules: &header_modules,
            profile_inherits: &profile_inherits,
            trigger: None,
            subject: None,
            unit_source: None,
        },
        &plan,
    )
    .with_filter(phase_filter.as_ref())
    .with_withheld(&withheld)
    .decisions_answerable(reconciler::owns_decision_store(
        &cli.config,
        cli.state_dir.is_some(),
        cli.scope(),
    )?)
    .preview_only();

    display_plan_preview(
        &run,
        &plan,
        printer,
        PlanPreviewArgs {
            context: &args.context,
            preview: crate::cli::PreviewScope {
                module: &args.module,
                with_profile: args.with_profile,
                phase: args.phase.as_ref(),
                only: &args.only,
                skip: &args.skip,
                skip_scripts: args.skip_scripts,
                init: false,
            },
            phase_filter: phase_filter.as_ref(),
            dry_run_fm: dry_run_fm.as_ref(),
            scope: &scope,
            pending_backups: &pending_backups,
            withheld: &withheld,
            saved_plan,
        },
    );

    Ok(())
}
