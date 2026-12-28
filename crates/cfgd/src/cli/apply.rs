use super::*;

use cfgd_core::output::{Doc, Role};

/// Terminal outcome of an apply run: the final status plus, when a signal
/// cooperatively aborted the apply, the conventional exit code (`130` SIGINT /
/// `143` SIGTERM) so `cmd_apply` can exit with it.
#[derive(Debug)]
pub struct ApplyOutcome {
    pub status: cfgd_core::state::ApplyStatus,
    pub aborted_code: Option<u8>,
}

impl ApplyOutcome {
    /// A non-action terminal path (dry-run, nothing-to-do, declined-confirm):
    /// success, no abort.
    fn success() -> Self {
        Self {
            status: cfgd_core::state::ApplyStatus::Success,
            aborted_code: None,
        }
    }
}

/// Downgrade a running apply status to `Partial` for an unclean/failed
/// backup unit — but only from `Success`. A prior file/package/module phase
/// may have already set `status` to `Failed`; a backup unit's own trouble
/// must never silently mask that higher severity by overwriting it with the
/// lesser `Partial`.
fn downgrade_to_partial(status: &mut cfgd_core::state::ApplyStatus) {
    if matches!(status, cfgd_core::state::ApplyStatus::Success) {
        *status = cfgd_core::state::ApplyStatus::Partial;
    }
}

/// The CLI's binding of the run skeleton to `Reconciler::apply`.
///
/// The apply lock is taken here rather than around the run because the run
/// prompts for confirmation before it calls this: holding an exclusive lock
/// across an interactive prompt would block a concurrent apply for as long as
/// the user takes to answer. The guard is stored on the executor so it lives as
/// long as the borrow does — through the `spec.backups[]` units that run after
/// the reconciler returns.
pub(in crate::cli) struct ReconcilerExecutor<'a> {
    reconciler: &'a Reconciler<'a>,
    resolved: &'a ResolvedProfile,
    config_dir: &'a std::path::Path,
    phase_filter: Option<&'a PhaseFilter>,
    modules: &'a [modules::ResolvedModule],
    context: ReconcileContext,
    skip_scripts: bool,
    shell_override: Option<cfgd_core::config::ScriptShell>,
    abort: &'a cfgd_core::AbortFlag,
    lock_dir: PathBuf,
    lock: Option<cfgd_core::FileLockGuard>,
    /// The module cache root the run resolved its modules under, or `None`
    /// when the run's config does not own this machine's state store.
    module_cache: Option<&'a std::path::Path>,
    registries: &'a [cfgd_core::config::ModuleRegistryEntry],
    /// What the run records about its own inputs once it goes ahead. The run
    /// asks its questions before it calls the executor, so a run stopped at one
    /// records none of it.
    on_go_ahead: Option<&'a dyn Fn() -> cfgd_core::errors::Result<()>>,
}

impl<'a> ReconcilerExecutor<'a> {
    /// The executor a caller with no scoping flags builds — `cfgd init --apply`
    /// and `cfgd module create --apply`, which apply exactly what they just
    /// scaffolded: no phase filter, no `--skip-scripts`, no shell override.
    /// `module_cache` is `None` unless the run's config owns this machine's
    /// state store ([`reconciler::owns_decision_store`]), as in `cfgd apply`.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::cli) fn unscoped(
        reconciler: &'a Reconciler<'a>,
        resolved: &'a ResolvedProfile,
        config_dir: &'a std::path::Path,
        modules: &'a [modules::ResolvedModule],
        abort: &'a cfgd_core::AbortFlag,
        lock_dir: PathBuf,
        module_cache: Option<&'a std::path::Path>,
        registries: &'a [cfgd_core::config::ModuleRegistryEntry],
    ) -> Self {
        Self {
            reconciler,
            resolved,
            config_dir,
            phase_filter: None,
            modules,
            context: ReconcileContext::Apply,
            skip_scripts: false,
            shell_override: None,
            abort,
            lock_dir,
            lock: None,
            module_cache,
            registries,
            on_go_ahead: None,
        }
    }
}

impl reconciler::RunExecutor for ReconcilerExecutor<'_> {
    fn module_checkouts(&self) -> reconciler::ModuleCheckouts<'_> {
        match self.module_cache {
            Some(root) => reconciler::ModuleCheckouts::Sweep(reconciler::ModuleCache {
                state: self.reconciler.state_store(),
                config_dir: self.config_dir,
                root,
                modules: self.modules,
                registries: self.registries,
            }),
            None => reconciler::ModuleCheckouts::NotOwned,
        }
    }

    fn apply(
        &mut self,
        plan: &reconciler::Plan,
        printer: &cfgd_core::output::Printer,
    ) -> cfgd_core::errors::Result<cfgd_core::reconciler::ApplyResult> {
        // Prevent concurrent applies (see helpers::run_state_dir).
        self.lock = Some(cfgd_core::acquire_apply_lock(&self.lock_dir)?);
        if let Some(record) = self.on_go_ahead {
            record()?;
        }
        self.reconciler.apply(
            plan,
            self.resolved,
            self.config_dir,
            printer,
            self.phase_filter,
            self.modules,
            self.context,
            self.skip_scripts,
            self.shell_override,
            self.abort,
        )
    }
}

// no-header-ok: the run header is rendered once the plan is final, by
// `reconciler::ApplyRun`, which builds the block through the one builder;
// printing it here would state the same four facts twice.
pub fn cmd_apply(run: &RunContext<'_>, args: &ApplyArgs) -> anyhow::Result<()> {
    let outcome = run_apply(run, args)?;

    // A graceful signal abort is NOT an error, but it must NOT exit 0: exit with
    // the signal-conventional code so wrappers see the interruption. The abort
    // message + structured payload are already flushed by `run_apply`.
    if let Some(code) = outcome.aborted_code {
        return Err(crate::cli::reported_exit(code));
    }

    // A partial or total apply failure must surface as a nonzero exit so CI `&&`
    // chains and the daemon don't treat a broken apply as success. The structured
    // payload is already flushed by `run_apply`, so the exit renders no second
    // failure line (mirrors status/diff/upgrade).
    if matches!(
        outcome.status,
        cfgd_core::state::ApplyStatus::Partial | cfgd_core::state::ApplyStatus::Failed
    ) {
        return Err(crate::cli::reported_exit(
            cfgd_core::exit::ExitCode::ApplyFailed,
        ));
    }

    Ok(())
}

/// The reconcile context a run words itself as, from the spelling `--context`
/// takes.
///
/// Shared by the flag and by a plan file's recorded `context`, which is the
/// same vocabulary written back out — a replay must not accept a word the flag
/// would refuse.
pub(super) fn parse_reconcile_context(raw: &str) -> anyhow::Result<ReconcileContext> {
    match raw {
        "apply" => Ok(ReconcileContext::Apply),
        "reconcile" => Ok(ReconcileContext::Reconcile),
        other => {
            let valid = ["apply", "reconcile"];
            Err(super::invalid_argument_among(
                "--context",
                other,
                &valid,
                format!(
                    "Unknown context '{other}'. Valid values: {}",
                    valid.join(", ")
                ),
            ))
        }
    }
}

/// Refuse `--with-profile` on a run that names no `--module`.
///
/// The flag opts a `--module` run INTO composing with the full profile; with
/// no module named there is nothing for it to compose with, and running
/// anyway would behave exactly like the plain command while claiming not to.
pub(super) fn refuse_with_profile_without_module(
    with_profile: bool,
    module_filter: &[String],
) -> anyhow::Result<()> {
    if with_profile && module_filter.is_empty() {
        return Err(super::cli_error(
            "--with-profile",
            "missing_argument",
            "--with-profile requires --module (it composes the named module(s) with the full profile; without --module there is nothing to add)",
            serde_json::json!({ "flag": "--with-profile", "requires": "--module" }),
        ));
    }
    Ok(())
}

/// Drive a full apply (or dry-run) and return the resulting [`ApplyOutcome`]
/// so the caller can map a partial/total failure to a nonzero process exit and
/// a signal abort to its conventional exit code.
///
/// Non-apply terminal paths (dry-run, aborted-confirmation, nothing-to-do)
/// report [`cfgd_core::state::ApplyStatus::Success`] with no abort code — they did not run
/// actions, so they never warrant a failure exit. The exit decision stays in
/// `cmd_apply`, so a test reads the outcome itself.
pub fn run_apply(run: &RunContext<'_>, args: &ApplyArgs) -> anyhow::Result<ApplyOutcome> {
    let printer = run.printer();
    // Parsed before anything is read, so a misspelled `--context` is refused
    // ahead of config discovery; a replay overrides it below with the context
    // its plan was priced for.
    let flag_context = parse_reconcile_context(&args.context)?;

    // --from: clone from a git source, or read a local config directory in
    // place; either way the run reads the document the source put there.
    let from_run;
    let from_ctx;
    let ctx = match &args.from {
        Some(from) => {
            from_run = init::from_run(run.cli(), from, printer)?;
            from_ctx = match args.host_profile.as_deref() {
                Some(entry) => {
                    RunContext::with_host_entry(&from_run.0, printer, &from_run.1, entry)?
                }
                None => RunContext::new(&from_run.0, printer, &from_run.1),
            };
            &from_ctx
        }
        None => run,
    };
    let cli = ctx.cli();

    let dry_run = args.dry_run;
    let yes = args.yes;
    let skip = &args.skip;
    let only = &args.only;
    let module_filter: &[String] = &args.module;
    let with_profile = args.with_profile;

    refuse_with_profile_without_module(with_profile, module_filter)?;

    let config_dir = config_dir(cli);

    // `--module` without `--with-profile` isolates unconditionally — a
    // profile is never even resolved, so a profile that DOES resolve can no
    // longer leak into an isolated run. The header these rows belong to is
    // rendered once the plan is final — it states the phase and action
    // counts — so the profile label is carried down rather than printed
    // here. An isolated run resolved no profile, so it carries none and the
    // header omits the row.
    //
    // Opened for a dry run alone, around the whole derivation from the config
    // parse to the end of planning: the documents, lockfiles and package
    // manifests, and every file, secret, unit and script source the planners
    // read, are inputs a replay of the saved plan must re-check, and each
    // reports itself from its own read. A run that applies records no saved
    // plan, so it opens no frame and walks no directory source.
    let recorder = dry_run.then(cfgd_core::ConfigInputRecorder::start);

    let (cfg, resolved, profile_label, config_parsed) =
        load_config_and_profile_module_scoped(ctx, module_filter, with_profile)?;

    // Held from here so that with no home the store is only read until the
    // resolution below says the run may write under it.
    let store_hold = ctx.hold_store_while_homeless();

    // The file IS the approval, so it is read before any of the work it
    // approves: a plan the machine has moved past is refused here, ahead of
    // the module resolution below.
    let plan_file = args
        .plan
        .as_ref()
        .map(|path| path.resolve("plan file"))
        .transpose()?;
    let (saved_plan, saved_context) = match plan_file.as_deref() {
        Some(path) => {
            let state = store_hold.recorded_state()?;
            let loaded =
                plan_ops::load_saved_plan(path, &cli.config, &ctx.active_profile_name(), state)?;
            (Some((loaded.plan, path)), Some(loaded.context))
        }
        None => (None, None),
    };
    let replaying = saved_plan.is_some();
    // A replay takes the context its actions were priced for: `--context` is
    // refused alongside `--plan`, so nothing but the file can answer this.
    let context_label: &str = saved_context.as_deref().unwrap_or(&args.context);
    let reconcile_context = match &saved_context {
        Some(saved) => parse_reconcile_context(saved)?,
        None => flag_context,
    };

    // A replay carries out the file and asks nothing: the saved plan IS the
    // approval, given once and whole by whoever produced it, and the actions
    // that run are the file's own. So the resolution below is answered yes
    // throughout — it exists on this path to rebuild the module set the
    // recorded actions are restored against, and mints nothing. A config that
    // moved under the file is refused earlier, by the fingerprint and
    // state-serial staleness checks.
    let floor_confirm: Box<modules::FloorConfirm<'_>> = if replaying {
        Box::new(|_: &modules::FloorBootstrap| Ok(modules::FloorAnswer::Yes))
    } else {
        Box::new(floor_bootstrap_confirm(cli.yes, printer))
    };

    // Compose with sources (network refresh) and resolve modules through the one
    // desired-state resolver every command shares, so apply and the read paths
    // compute an identical effective module set for the same config.
    let (mut desired, state) = store_hold.open(
        &cfg,
        resolve_desired_state(
            ctx,
            &cfg,
            &resolved,
            module_filter,
            with_profile,
            printer,
            !replaying,
            composition::ConstraintMode::Enforce,
            &*floor_confirm,
        ),
    )?;
    // Taken before the other fields, because a partial move out of `desired`
    // would block the `&mut self` this accessor needs.
    // Built from the same config and composed packages this path would have
    // used, custom managers included.
    let mut registry = desired.take_registry(&cfg);
    let source_env = desired.source_env;
    let composed_sources = desired.sources;
    let source_commits = desired.source_commits;
    let mut resolved_modules = desired.modules;
    let mut effective_resolved = desired.resolved;
    registry.set_system_config_dir(&config_dir);
    let module_cache = module_cache_dir(cli)?;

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
    let phase_filter: Option<PhaseFilter> =
        resolve_phase_filter(args.phase.clone(), &registry, printer)?;

    // Isolated (--module without --with-profile): skip profile-level
    // packages/files — everything else profile-owned is already zeroed by
    // `resolve_desired_state`'s isolation (`effective_resolved`).
    let module_only = !module_filter.is_empty() && !with_profile;

    // Declarative prune (and the post-apply tracking-table GC below) reconcile
    // removals, which is only safe on a FULL, unscoped run: it needs the
    // complete desired set to know a package has truly left the config. A scoped
    // apply (--phase / --only / --skip / --skip-scripts) or a module-only run
    // sees a partial picture, so prune/GC are suppressed there — a
    // not-applied-this-run consumer might still need the package.
    let scope_restricted =
        phase_filter.is_some() || !skip.is_empty() || !only.is_empty() || args.skip_scripts;
    let prune_eligible = !module_only && !scope_restricted;

    // Declared here rather than inside the planning block below because the
    // tracking-table GC further down diffs against the same installed state:
    // both run before a single action executes, so one enumeration per manager
    // answers both. Anything the apply itself installs or removes retires the
    // memo, so nothing downstream of an action can read a stale set.
    let pkg_cx = ctx.package_context()?;

    // Dry-run mode needs no secret providers wired up — just plan files for display.
    // Apply mode wires up the full file manager with secret providers.
    let (pkg_actions, file_actions, dry_run_fm, actual_packages) = if module_only {
        (
            Vec::new(),
            Vec::new(),
            None,
            cfgd_core::reconciler::ActualPackages::default(),
        )
    } else {
        printer.narrate("Planning", |sp| -> anyhow::Result<_> {
            sp.set_message("Planning Packages");
            let all_managers: Vec<&dyn cfgd_core::providers::PackageManager> = registry
                .package_managers()
                .iter()
                .map(|m| m.as_ref())
                .collect();
            // A replay's package actions came off the wire, already priced by
            // the run that recorded them, so nothing is planned again here.
            // The enumeration still runs where the source-policy classification
            // below can answer differently without it: `manual_install_verdict`
            // misses every candidate against an empty observation, so a
            // `Notify` item the recording run auto-accepted because the machine
            // already held the package would be withheld here and pruned out of
            // an approved plan. With no subscription declared, or auto-apply
            // off, no item can be auto-accepted and the replay pays nothing.
            let (pkg, actual) = if replaying {
                let classification_reads_installed = !cfg.spec.sources.is_empty()
                    && cfgd_core::reconciler::configured_auto_apply(&cfg);
                let actual = if classification_reads_installed {
                    packages::plan_packages_observed(
                        &effective_resolved.merged,
                        &[],
                        &all_managers,
                        &std::collections::HashSet::new(),
                        &pkg_cx,
                    )?
                    .1
                } else {
                    cfgd_core::reconciler::ActualPackages::default()
                };
                (Vec::new(), actual)
            } else {
                let cfgd_installed = if prune_eligible {
                    cfgd_installed_packages(state, &effective_resolved)?
                } else {
                    std::collections::HashSet::new()
                };
                // Profile-scoped: module packages are added separately by
                // `reconciler.plan` as `Action::Module`, so this planner must
                // stay profile-only to avoid double-handling them.
                packages::plan_packages_observed(
                    &effective_resolved.merged,
                    &[],
                    &all_managers,
                    &cfgd_installed,
                    &pkg_cx,
                )?
            };

            sp.set_message("Planning Files");
            let mut fm =
                CfgdFileManager::new(&config_dir, &effective_resolved, cfg.spec.file_strategy)?;
            if !source_env.is_empty() {
                fm.set_source_env(&source_env);
            }

            if !dry_run {
                super::attach_secret_providers(&mut fm, &cfg, &config_dir);
            }

            // The manager itself is still built: the reconciler deploys
            // through the trait and the dry-run preview reads its diffs off the
            // loaded plan's own rows. Only the diff PASS is skipped.
            let fa = if replaying {
                Vec::new()
            } else {
                fm.plan(&effective_resolved.merged)?
            };

            Ok(if dry_run {
                // Keep fm around for diff display but don't register it
                (pkg, fa, Some(fm), actual)
            } else {
                // Register the file manager so the reconciler delegates through the trait
                registry.file_manager = Some(Box::new(fm));
                (pkg, fa, None, actual)
            })
        })?
    };

    // An isolate names its own modules on the command line, so its row renders
    // only what the resolution ADDED to them.
    let header_modules = match module_only {
        true => cfgd_core::output::HeaderModule::of_isolate(&resolved_modules),
        false => cfgd_core::output::HeaderModule::of_resolved(&resolved_modules),
    };

    // A resource awaiting (or declined by) a source decision is not this run's
    // to touch, in any mode: the confirm prompt, `--yes` and `--dry-run` all
    // act on the plan below. The env arm withholds its surface as a unit and
    // apply rebuilds that surface from the DECLARED set after the phases run,
    // so the reconciler carries the flag as well — pruning alone would leave
    // an undecided variable reaching the machine through the regeneration.
    //
    // A dry run writes nothing to the store, and a module-only fallback knows
    // no subscription list to judge its rows against. A FOREIGN config while the
    // state dir stays the default is not authoritative over that store either:
    // its subscription list belongs to a different machine picture, and the rows
    // it would delete are another config's, unrecoverably. Ownership follows the
    // resolved path, so `--config` naming the default config file is still the
    // machine's own config. Withholding is unaffected — the gate below still
    // refuses rows this run has no source for.
    let owns_the_store =
        reconciler::owns_decision_store(&cli.config, cli.state_dir.is_some(), cli.scope())?;
    let store_writes = !dry_run && config_parsed && owns_the_store;

    // A run that owns the store also RECORDS what the policy classified, so an
    // item this apply refuses to install is one `cfgd decide` can answer now
    // rather than after the daemon's next tick — but only AFTER the operator
    // lets the run proceed: the mint is a store write like the others, so it
    // waits behind the confirm gate below (the preview withholds and names the
    // item either way, through `with_unrecorded`). The same three conditions
    // gate it as gate the sweep: a dry run changes nothing, a module-only
    // fallback knows no subscription list, and a foreign config naming someone
    // else's store does not write rows into it.
    let (withheld, review) = plan_ops::withheld_for_run(
        ctx,
        state,
        &cfg,
        plan_ops::DesiredOwnership {
            resolved: &effective_resolved,
            entry_owners: &reconciler::merged_entry_owners(&effective_resolved, &resolved_modules),
        },
        config_parsed,
        plan_ops::DecisionWrites::ReadOnly,
        &actual_packages,
    )?;
    let skipped_sources = &effective_resolved.merged.skipped_sources;
    let exclusions = reconciler::DecisionExclusions::from_withheld(&withheld)?
        .sparing_skipped_sources(state, skipped_sources)?;
    let reconciler = Reconciler::new(&registry, state)
        .with_config_dir(&config_dir)
        .deploying_from(&cli.config, caches_deployed_from(cli))
        .withholding_env_surface(exclusions.withholds_env_surface())
        .withholding_rows(&exclusions)
        .diffing_installed(&pkg_cx)
        // The same completeness question the declarative package prune asks:
        // a scoped run resolved a partial desired set, so an env var or alias
        // another layer still declares must not read as retired.
        .pruning_managed_resources(prune_eligible)
        // What the recorded apply says this run was scoped to. An isolated
        // module run resolved no profile, so it names the modules instead of
        // inheriting the placeholder `active_profile_name` falls back to; a run
        // whose profile is genuinely underivable records nothing at all, and
        // every reader omits the row rather than printing a stand-in.
        .recording_scope(if module_only {
            module_filter
                .iter()
                .map(|m| reconciler::Owner::module(m).token())
                .collect::<Vec<_>>()
                .join(reconciler::Owner::TOKEN_SEPARATOR)
        } else {
            profile_label.clone().unwrap_or_default()
        });
    let mut plan = match saved_plan {
        // `manager_declared` and `min_version` are planner inputs the format
        // does not carry, so they come from the modules this run resolved.
        Some((mut recorded, path)) => {
            plan_ops::restore_module_planner_inputs(&mut recorded, &resolved_modules, path)?;
            recorded
        }
        None => printer.narrate("Planning", |sp| {
            // Apply's plan preview reads `brew install neovim (0.10.2)`, and the
            // same string is the persisted action description and the module's
            // recorded packages hash — priced survivor-gated (a package the
            // machine already holds is elided and never queried), and under this
            // bar so the wait is narrated.
            sp.set_message("Resolving package versions");
            reconciler.fill_planned_versions(&mut resolved_modules, &registry.manager_map());
            reconciler.plan_observed(
                &effective_resolved,
                file_actions,
                pkg_actions,
                resolved_modules.clone(),
                reconcile_context,
                &mut |phase| sp.set_message(format!("Planning {}", phase.display_name())),
            )
        })?,
    };
    // Closed only once planning is done: the file, secret, system and script
    // planners read their own sources, and each stamps what it read.
    let config_inputs = recorder
        .map(cfgd_core::ConfigInputRecorder::finish)
        .unwrap_or_default();
    // Snapshot BEFORE `withhold_from_plan` and every filter below prunes the
    // plan: a module is converged only when the RECONCILER found nothing to
    // do, never when a filter emptied a plan that still held real work.
    let plan_was_converged = plan.is_empty();
    // The discard is deliberate: the CLI runs no complement-resolve over
    // recorded drift, so the carrier's ids have no reader here.
    let _ = reconciler::withhold_from_plan(&mut plan, &exclusions, &registry);

    // Snapshot scope before --skip/--only prune the plan, so a zero-action
    // outcome distinguishes "in sync" from "a filter excluded pending work".
    let filter_active =
        phase_filter.is_some() || !skip.is_empty() || !only.is_empty() || args.skip_scripts;
    let mut scope = ScopeReport::capture(&plan, filter_active);

    // Apply --skip / --only filters. `known_module_names` reads the module
    // tree and lockfile ONCE, only when a filter is actually active — a
    // filter-less run (the common case) never pays that I/O.
    let known_modules = if skip.is_empty() && only.is_empty() {
        std::collections::HashSet::new()
    } else {
        known_module_names(&config_dir)
    };
    scope.filter_miss = filter_plan(
        &mut plan,
        skip,
        only,
        phase_filter.as_ref(),
        printer,
        &registry,
        &known_modules,
    );

    // Strip script phases when --skip-scripts is set
    if args.skip_scripts {
        strip_scripts_from_plan(&mut plan);
    }

    // Computed once so the dry-run preview and the real run below use the exact
    // same list.
    let pending_backup_specs = pending_backups(&effective_resolved.merged);
    let pending_backups: Vec<String> = pending_backup_specs
        .iter()
        .map(|b| b.name.clone())
        .collect();

    // The rows every path below prints above its own body. Built once so a dry
    // run, an executing run and a no-work run cannot describe the same
    // invocation differently.
    let profile_inherits = effective_resolved.inherits_chain();
    let profile_reason = ctx.profile_reason_note();
    let run_ctx = |title| reconciler::RunContext {
        title,
        config_path: Some(cli.config.as_path()),
        profile: profile_label.as_deref(),
        profile_reason: profile_reason.as_deref(),
        sources: &composed_sources,
        modules: &header_modules,
        profile_inherits: &profile_inherits,
        trigger: None,
        subject: None,
        unit_source: None,
    };

    if dry_run {
        let run = reconciler::ApplyRun::new(run_ctx(reconciler::RunTitle::Plan), &plan)
            .with_filter(phase_filter.as_ref())
            .with_withheld(&withheld)
            .decisions_answerable(owns_the_store)
            .preview_only();
        // Preview orphaned custom-manager packages a real apply would prune
        // (read-only — execute nothing here). Same gating + query as the apply
        // path so the preview matches the action. Above the preview, because
        // the preview's last word is its closing hint.
        if prune_eligible {
            preview_orphaned_custom_packages(state, &registry, skipped_sources, printer);
        }
        // The same contract `cfgd plan` records, through the same gate: a dry
        // run previews exactly what `apply` would do, so the two cannot answer
        // "is this replayable" differently.
        let saved_plan = plan_ops::saved_plan_for(
            ctx,
            &plan,
            state,
            filter_active,
            module_filter,
            &withheld,
            config_inputs,
        )?;
        display_plan_preview(
            &run,
            &plan,
            printer,
            PlanPreviewArgs {
                context: context_label,
                preview: crate::cli::PreviewScope {
                    module: &args.module,
                    with_profile: args.with_profile,
                    phase: args.phase.as_ref(),
                    only: &args.only,
                    skip: &args.skip,
                    skip_scripts: args.skip_scripts,
                },
                phase_filter: phase_filter.as_ref(),
                dry_run_fm: dry_run_fm.as_ref(),
                scope: &scope,
                pending_backups: &pending_backups,
                withheld: &withheld,
                saved_plan,
            },
        );
        return Ok(ApplyOutcome::success());
    }

    // --- Apply mode ---

    // Handle unmanaged file targets: a target that already holds a file cfgd
    // never wrote is settled by `--on-conflict` before anything is applied.
    // The copies themselves are deferred to the actions that displace their
    // targets, so `backed up to …` rides as a DETAIL on the row of the write it
    // protects rather than standing as a line of its own above the run's header.
    let reconciler = reconciler.backing_up(handle_unmanaged_file_targets(
        &mut plan,
        &config_dir,
        &module_cache,
        state,
        printer,
        yes,
        args.on_conflict,
        &cfgd_core::effective::effective_file_strategies(
            &effective_resolved.merged,
            &resolved_modules,
            &config_dir,
            registry.default_file_strategy,
        )?,
    )?);

    // Every write this run makes besides carrying out its plan. A run stopped at
    // a prompt, or at Ctrl-C there, must leave the machine and the config
    // directory as they were, so nothing here runs before the last question.
    let on_go_ahead = || -> cfgd_core::errors::Result<()> {
        // An isolated run takes modules alone, so it approves the sources that
        // delivered them and no other.
        ctx.approve_loaded_commits(|source| {
            !module_only
                || resolved_modules
                    .iter()
                    .any(|module| module.origin.as_deref() == Some(source))
        });
        // A module-only run settles no profile of its own, but an entry the
        // reader named is still the one this machine runs from now on.
        if !module_only || args.host_profile.is_some() {
            ctx.record_profile_binding(state)?;
        }
        // Source gone, items gone: a decision the operator can no longer answer
        // would otherwise sit in `cfgd status` forever.
        if store_writes {
            let subscribed: Vec<String> = cfg.spec.sources.iter().map(|s| s.name.clone()).collect();
            if let Err(e) = state.discard_decisions_not_in(&subscribed) {
                tracing::warn!(error = %e, "failed to discard decisions of removed sources");
            }
        }
        // A row whose package vanished (a partial uninstall, or a removal cfgd
        // did not make) produces no plan action, so only this drops it.
        if prune_eligible {
            let all_managers: Vec<&dyn cfgd_core::providers::PackageManager> = registry
                .package_managers()
                .iter()
                .map(|m| m.as_ref())
                .collect();
            gc_stale_package_tracking(state, &all_managers, &pkg_cx);
            gc_orphaned_custom_packages(state, &registry, skipped_sources, &pkg_cx);
        }
        Ok(())
    };

    // Whether this run's tree will DRAW anything, asked through the one
    // in-scope walk both trees render from — scoped exactly as the run is. A
    // module skipped whole is not work: the header's `Modules` row states it
    // and no phase block holds it, so a plan carrying nothing else takes the
    // no-work path instead of closing on `0 actions succeeded`. A pre-skipped
    // action still counts here: its row is drawn, and says why it cannot run.
    let has_actions = !reconciler::in_scope_tree(
        &plan,
        phase_filter.as_ref(),
        reconciler::PhaseCoverage::Rendered,
    )
    .is_empty();

    // A schedule-less backup runs on every apply regardless of reconciler
    // diff, so a converged machine (the common case once a fleet is settled)
    // must not short-circuit here — that would silently starve backups of
    // the cadence "every apply" promises.
    // Register cooperative-cancellation handlers for the duration of the apply.
    // SIGINT/SIGTERM flip the shared flag (the reconciler checks it between
    // atomic actions); the in-flight action still finishes, so no file is torn.
    // The flag itself is built here rather than after the no-work gate because
    // the backup units below borrow it, and they are part of the run this
    // gate decides about.
    let abort = cfgd_core::AbortFlag::new();
    let state_dir = cfgd_core::resolve_state_dir(cli.state_dir.as_deref(), cli.scope())?;
    let backup_profile = ctx.active_profile_name();
    // The units the run's `Backups` pseudo-phase will render. Built before the
    // run so the header's `Actions N planned` can count their hooks and
    // snapshots, which is the same enumeration the rollup reconciles against.
    let backup_projections = super::backup::recorded_projections(Some(state));
    let projected_backup_specs: Vec<cfgd_core::config::BackupSpec> = pending_backup_specs
        .iter()
        .map(|spec| cfgd_core::backup::projected_spec(spec, &backup_projections))
        .collect();
    let backup_units: Vec<cfgd_core::backup::BackupUnit<'_>> = projected_backup_specs
        .iter()
        .map(|spec| {
            Ok(
                cfgd_core::backup::BackupUnit::new(spec, &config_dir, &backup_profile, &state_dir)?
                    .with_abort(&abort),
            )
        })
        .collect::<cfgd_core::errors::Result<_>>()?;

    let run = reconciler::ApplyRun::new(run_ctx(reconciler::RunTitle::Apply), &plan)
        .with_filter(phase_filter.as_ref())
        .with_withheld(&withheld)
        .decisions_answerable(owns_the_store)
        .with_pending_backups(&backup_units, state);

    let mut exec = ReconcilerExecutor {
        reconciler: &reconciler,
        resolved: &effective_resolved,
        config_dir: &config_dir,
        phase_filter: phase_filter.as_ref(),
        modules: &resolved_modules,
        context: reconcile_context,
        skip_scripts: args.skip_scripts,
        shell_override: args.shell.map(super::apply_shell_to_script_shell),
        abort: &abort,
        lock_dir: run_state_dir(cli.state_dir.as_deref(), cli.scope())?,
        lock: None,
        module_cache: store_writes.then_some(module_cache.as_path()),
        registries: &cfg.spec.modules_effective().registries,
        on_go_ahead: Some(&on_go_ahead),
    };

    let module_users = super::module::ModuleUsers {
        config_dir: &config_dir,
        sources: &cfg.spec.sources,
        cache_dir: cli.cache_dir.as_deref(),
        scope: cli.scope(),
    };
    if !has_actions && pending_backups.is_empty() {
        // Nothing to confirm, and this path calls no executor.
        on_go_ahead()?;
        // The header NAMES any withheld items, and this run proceeded — there
        // was just nothing else for it to do. It still records what the
        // policy classified, or a converged machine (the common case once a
        // fleet settles) could never mint the rows its own plan keeps naming.
        // No confirm gate exists on this path: nothing destructive follows.
        if store_writes {
            reconciler::mint_decisions(state, &review);
            // A module whose packages the machine already holds contributes no
            // action, so `Reconciler::apply` — the only writer of
            // `module_state` — never runs for it. Recorded here or the module
            // reads "not applied" forever on a machine where it is converged,
            // and its `packages_hash` keeps describing a set that has moved.
            // Gated on `plan_was_converged`, the pre-filter snapshot, not on
            // `plan.is_empty()` here: by this point `--skip`/`--only`/
            // `--skip-scripts`/a withheld decision may have pruned a plan
            // that held real work, and "installed" is a claim about all of a
            // module's packages, not about what a filter happened to spare.
            if plan_was_converged
                && let Err(e) = reconciler.record_converged_modules(&resolved_modules)
            {
                tracing::warn!(error = %e, "failed to record converged module state");
            }
            refresh_link_deployed_hashes(&reconciler, &effective_resolved, &resolved_modules);
            unlock_withdrawn_modules(
                &module_users,
                printer,
                state,
                &reconciler,
                &effective_resolved,
                &resolved_modules,
            );
        }
        // After the writes above: the sweep keeps the files of every module
        // the store records as applied, the converged ones just recorded included.
        run.converged(printer, &exec);
        report_plan_verdict(
            printer,
            0,
            Some(&scope),
            withheld.pending.len(),
            // The zero-action arms word themselves; nothing here is scoped
            // into a next step.
            &crate::cli::PreviewScope::unscoped(),
        );
        run.render_withheld_hints(printer);
        printer.emit(Doc::new().with_data(ApplyOutput::nothing_to_do()));
        return Ok(ApplyOutcome::success());
    }

    register_abort_handlers(&abort);

    // The confirmation gate is about the reconciler's file/package/module diff.
    // A backup-only apply (has_actions == false, pending_backups non-empty) has
    // no diff to confirm, and `ApplyRun::execute` skips the prompt for exactly
    // that case — prompting "Apply these changes?" over nothing would confuse
    // the one case this exists to serve.
    // A plan file is itself an approval of exactly these actions, and a run
    // that refused it never gets here — so a replay asks nothing.
    let confirm = if yes || replaying {
        reconciler::Confirm::Skip
    } else {
        reconciler::Confirm::Ask("Apply these changes?")
    };
    let disposition = run.execute(printer, confirm, &mut exec)?;
    // The operator let the run proceed (or `--yes` did), so apply's deferred
    // store write lands now: the rows the policy classified are recorded and
    // `cfgd decide` can answer them without waiting for a daemon tick. A
    // declined run skips this — refusing the apply refuses its writes.
    if store_writes
        && !matches!(
            disposition,
            reconciler::RunDisposition::Declined | reconciler::RunDisposition::NobodyToAsk
        )
    {
        reconciler::mint_decisions(state, &review);
        refresh_link_deployed_hashes(&reconciler, &effective_resolved, &resolved_modules);
        unlock_withdrawn_modules(
            &module_users,
            printer,
            state,
            &reconciler,
            &effective_resolved,
            &resolved_modules,
        );
    }
    let (result, backup_reports) = match disposition {
        reconciler::RunDisposition::Applied { result, backups } => (result, backups),
        reconciler::RunDisposition::Declined => {
            printer.status_simple(Role::Info, "Aborted");
            run.render_withheld_hints(printer);
            printer.emit(Doc::new().with_data(ApplyOutput::aborted()));
            return Ok(ApplyOutcome::success());
        }
        reconciler::RunDisposition::NobodyToAsk => {
            return Err(crate::cli::error::needs_confirmation(
                "apply",
                "The apply",
                "apply",
            ));
        }
        // None of these are reachable for a run carrying a plan and no
        // `preview_only`, and none of them ran a plan action, which is what
        // the nothing-to-do exit already reports.
        reconciler::RunDisposition::NothingToDo
        | reconciler::RunDisposition::Previewed
        | reconciler::RunDisposition::BackupsApplied { .. } => {
            return Ok(ApplyOutcome::success());
        }
    };

    if let Some(code) = result.aborted {
        let signal = if code == 143 { "SIGTERM" } else { "SIGINT" };
        // Filter-aware planned count (computed by the reconciler with the same
        // predicate the apply loop uses), so "{applied} of {total}" reflects
        // only the in-scope actions under --phase/--skip/--only, not the whole
        // plan. The sentence itself is the rollup's `Aborted` arm; this `Doc`
        // carries data only, so structured consumers see the payload and the
        // human surface sees exactly one abort line.
        printer.emit(Doc::new().with_data(AbortOutput {
            aborted: true,
            signal: signal.to_string(),
            applied: result.succeeded(),
            failed: result.failed(),
            total: result.planned_total,
        }));
        // An aborted run can still have completed the Env phase, so the user's
        // shell is just as stale as after a full apply.
        print_caveats(&result, printer);
        run.render_withheld_hints(printer);
        return Ok(ApplyOutcome {
            status: result.status,
            aborted_code: Some(code),
        });
    }

    let mut status = result.status.clone();
    print_caveats(&result, printer);
    // The run's own last word, after the `Caveats` section the caller prints:
    // a closing hint closes the SURFACE, and only the caller knows where the
    // surface ends.
    run.render_withheld_hints(printer);

    // Link source commits to this apply for provenance tracking
    if !source_commits.is_empty() {
        for (source_name, commit_hash) in &source_commits {
            if let Err(e) = state.record_source_apply(source_name, result.apply_id, commit_hash) {
                tracing::warn!(
                    source = %source_name,
                    commit = %commit_hash,
                    error = %e,
                    "failed to record source apply"
                );
            }
        }
    }

    // Prune old rollback backups (per-apply pre-image snapshots, distinct from
    // `spec.backups[]` below) — keep last 10 applies' worth. Best-effort:
    // failures here (SQLite locked, disk full, permission denied) are
    // surfaced as a warn-level log so unbounded growth on a stuck filesystem
    // is observable instead of silent.
    if let Err(e) = state.prune_old_backups(10) {
        tracing::warn!(error = %e, "failed to prune old backups");
    }

    // Every schedule-less `spec.backups[]` entry ran inside the run above, as
    // the `Backups` pseudo-phase before the rollup. What is left here is the
    // half the run cannot decide: user-declared work that did not complete
    // cleanly downgrades a `Success` apply to `Partial` and drives the process
    // exit code the same way a failed reconciler action would. A unit another
    // writer held is NOT that — it is the engine's one-writer rule working, so
    // it leaves the exit code alone.
    // One report per pending unit, in unit order — `render_backups` pushes them
    // as it walks the same slice. A silent `zip` truncation here would drop
    // both the payload entry AND the status downgrade for units that did run.
    debug_assert_eq!(
        pending_backup_specs.len(),
        backup_reports.len(),
        "one report per pending backup unit"
    );
    let backup_outputs: Vec<BackupRunOutput> = pending_backup_specs
        .iter()
        .zip(&backup_reports)
        .map(|(spec, report)| {
            if report.skipped.is_none() && !report.is_clean() {
                downgrade_to_partial(&mut status);
            }
            BackupRunOutput::from_report(&spec.name, report)
        })
        .collect();
    // The run recorded its own status before the units were judged here.
    if status != result.status
        && let Err(e) = state.update_apply_status(result.apply_id, status.clone(), None)
    {
        tracing::warn!(
            apply_id = result.apply_id,
            error = %e,
            "failed to record the failed backup in the apply history"
        );
    }

    let output = ApplyOutput {
        status: status.display_str().to_string(),
        apply_id: Some(result.apply_id),
        // The PLANNED total, the same number the header printed: the three
        // counts below partition it and `after_plan` sits outside it, so a
        // consumer can reconcile the payload against the run it watched.
        total: result.planned_total,
        succeeded: result.succeeded(),
        skipped: result.skipped(),
        failed: result.failed(),
        not_attempted: result.not_attempted().len(),
        after_plan: AfterPlanCounts::of(&result),
        // `ApplyOutput.source_commits` is a `BTreeMap` so `-o json`/`-o yaml`
        // serialize its keys in a fixed order; `DesiredState.source_commits`
        // stays a `HashMap` internally since nothing else reads its
        // iteration order.
        source_commits: source_commits.into_iter().collect(),
        backups: backup_outputs,
    };
    printer.emit(Doc::new().with_data(&output));

    Ok(ApplyOutcome {
        status,
        aborted_code: None,
    })
}

/// Structured `-o json` payload emitted when an apply is cooperatively aborted
/// by a signal.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct AbortOutput {
    aborted: bool,
    signal: String,
    applied: usize,
    /// Actions the abort caught mid-flight: the signal reaches the child
    /// process too, so an interrupted install dies with the run. Without it a
    /// consumer differencing `total - applied` reads a killed action as one
    /// that never started.
    failed: usize,
    total: usize,
}

/// Register SIGINT (→130) / SIGTERM (→143) handlers for the running apply.
///
/// The FIRST delivery of a signal flips `abort` (the reconciler stops
/// cooperatively between atomic actions). A SECOND delivery of the same signal
/// force-quits via the OS default disposition, so a user hammering Ctrl-C is
/// never stuck waiting on cleanup.
///
/// Both the flag store and the default-disposition emulation are async-signal-
/// safe (`AtomicUsize::store` / `signal_hook::low_level::emulate_default_handler`).
/// Best-effort — a registration failure is logged and the apply proceeds
/// without cooperative cancellation (the OS default still terminates on signal).
#[cfg(unix)]
fn register_abort_handlers(abort: &cfgd_core::AbortFlag) {
    use std::sync::atomic::Ordering;

    use signal_hook::consts::{SIGINT, SIGTERM};
    use signal_hook::low_level;

    // The live region's cursor-restore hook chains beside these handlers and
    // would otherwise emulate the default disposition on the first delivery,
    // killing the apply the cooperative flag exists to let finish cleanly.
    cfgd_core::output::claim_termination_signals();
    // 128 + signum, the POSIX shell convention for signal-terminated processes.
    for (sig, code) in [(SIGINT, 130usize), (SIGTERM, 143usize)] {
        let flag = abort.raw();
        // SAFETY: the action only performs async-signal-safe operations — an
        // atomic load/store and `emulate_default_handler` (documented
        // async-signal-safe). No allocation, locking, or reentrant I/O.
        let res = unsafe {
            low_level::register(sig, move || {
                if flag.load(Ordering::SeqCst) == 0 {
                    // First delivery: request cooperative cancellation.
                    flag.store(code, Ordering::SeqCst);
                } else {
                    // Second delivery: force-quit with the default disposition.
                    let _ = low_level::emulate_default_handler(sig);
                }
            })
        };
        if let Err(e) = res {
            tracing::warn!(signal = sig, error = %e, "failed to register apply abort handler");
        }
    }
}

/// Windows lacks `signal_hook`'s POSIX flag API; cooperative abort is a no-op
/// here and Ctrl-C falls back to the OS default disposition. Logged so the
/// degraded behavior is observable.
#[cfg(windows)]
fn register_abort_handlers(_abort: &cfgd_core::AbortFlag) {
    tracing::debug!("cooperative apply abort handler not available on this platform");
}

/// Re-record the content hash of every link-deployed file whose recorded value
/// has gone stale — an edit made THROUGH a symlink is the source changing,
/// which is never drift, so no action ever revisits the row. Best-effort and
/// silent: a failure is logged, never propagated, because a bookkeeping
/// correction must not fail an apply that otherwise succeeded.
///
/// The ONE post-apply seam every verb that records managed resources settles
/// through: `apply` (both its converged and its applied arms), `init --apply`
/// and `module create --apply`; the daemon's applying tick reaches the core
/// seam directly, holding its file manager apart from the registry. An apply
/// writes every row with no hash, so a verb that skipped
/// this left NULLs for the daemon's first tick to backfill — and report as
/// deployed files having changed upstream on a machine nobody had touched.
/// `every_plan_running_verb_settles_its_link_deployed_hashes` walks the
/// population.
///
/// The layer each row names is settled here too, for the same callers
/// ([`cfgd_core::reconciler::Reconciler::reown_rows`]).
///
/// The file manager is read off the reconciler's own registry, and is absent
/// for a `--module` run, which still refreshes its modules' aggregate rows.
pub(in crate::cli) fn refresh_link_deployed_hashes(
    reconciler: &cfgd_core::reconciler::Reconciler<'_>,
    resolved: &cfgd_core::config::ResolvedProfile,
    modules: &[cfgd_core::modules::ResolvedModule],
) {
    if let Err(e) =
        reconciler.refresh_link_deployed_hashes(reconciler.file_manager(), resolved, modules)
    {
        tracing::warn!(error = %e, "failed to refresh recorded file hashes");
    }
    if let Err(e) = reconciler.reown_rows(resolved, modules) {
        tracing::warn!(error = %e, "failed to move recorded rows to the layer that declares them");
    }
}

/// Drop the lock entry, then the record, of each module this apply withdrew. One
/// whose entry stays is asked about again by the next full apply; the apply
/// itself is done and does not fail.
pub(in crate::cli) fn unlock_withdrawn_modules(
    users: &super::module::ModuleUsers<'_>,
    printer: &cfgd_core::output::Printer,
    state: &cfgd_core::state::StateStore,
    reconciler: &cfgd_core::reconciler::Reconciler<'_>,
    resolved: &cfgd_core::config::ResolvedProfile,
    modules: &[cfgd_core::modules::ResolvedModule],
) {
    let unlock = || -> anyhow::Result<()> {
        let names = reconciler.withdrawn_locked_modules(resolved, modules)?;
        if !names.is_empty() {
            let unlocked = super::profile::unlock_withdrawn_modules(users, printer, state, &names)?;
            reconciler.settle_withdrawn_modules(&names, &unlocked)?;
        }
        Ok(())
    };
    if let Err(e) = unlock() {
        printer
            .status(
                Role::Warn,
                "Left modules.lock as it is; the next apply tries again",
            )
            .qualifier(cfgd_core::output::collapse_to_subject_line(format!(
                "{e:#}"
            )));
    }
}

/// Remove package-tracking rows whose package is no longer installed (stale
/// after a partial-uninstall failure or an out-of-band removal). Best-effort:
/// any failure is logged, never propagated, so it can't fail an apply.
fn gc_stale_package_tracking(
    state: &cfgd_core::state::StateStore,
    managers: &[&dyn cfgd_core::providers::PackageManager],
    cx: &cfgd_core::providers::PackageContext<'_>,
) {
    let tracked = match state.prunable_package_ids(&[]) {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(error = %e, "failed to read tracked packages for GC");
            return;
        }
    };
    match cfgd_core::reconciler::stale_tracked_packages(managers, &tracked, cx) {
        Ok(stale) => {
            for (mgr, id) in stale {
                let rid = cfgd_core::state::package_resource_id(&mgr, &id);
                if let Err(e) = state.remove_managed_resource("package", &rid) {
                    tracing::warn!(resource = %rid, error = %e, "failed to GC stale package tracking row");
                }
            }
        }
        Err(e) => tracing::warn!(error = %e, "failed to compute stale package tracking rows"),
    }
}

/// Run persisted uninstall scripts for orphaned custom-manager packages, then
/// drop the rows that were removed successfully. Best-effort: store errors are
/// logged, never propagated, so the GC can't fail an apply. Mirrors
/// [`gc_stale_package_tracking`].
fn gc_orphaned_custom_packages(
    state: &cfgd_core::state::StateStore,
    registry: &cfgd_core::providers::ProviderRegistry,
    skipped_sources: &[String],
    cx: &cfgd_core::providers::PackageContext<'_>,
) {
    let known = registry.manager_names();
    let orphans = match state.orphaned_package_resources(&known, skipped_sources) {
        Ok(o) => o,
        Err(e) => {
            tracing::warn!(error = %e, "failed to read orphaned package rows for GC");
            return;
        }
    };
    if orphans.is_empty() {
        return;
    }
    for (mgr, pkg) in packages::prune_orphaned_packages(&orphans, cx) {
        let rid = cfgd_core::state::package_resource_id(&mgr, &pkg);
        if let Err(e) = state.remove_managed_resource("package", &rid) {
            tracing::warn!(resource = %rid, error = %e, "failed to GC orphaned package tracking row");
        }
    }
}

/// Preview, without executing, which orphaned custom-manager packages a real
/// apply would prune via their persisted uninstall script — and which lack one
/// and need manual removal. Read-only; runs only on the dry-run path.
pub(in crate::cli) fn preview_orphaned_custom_packages(
    state: &cfgd_core::state::StateStore,
    registry: &cfgd_core::providers::ProviderRegistry,
    skipped_sources: &[String],
    printer: &cfgd_core::output::Printer,
) {
    let known = registry.manager_names();
    let orphans = match state.orphaned_package_resources(&known, skipped_sources) {
        Ok(o) => o,
        Err(e) => {
            tracing::warn!(error = %e, "failed to read orphaned package rows for preview");
            return;
        }
    };
    for orphan in orphans {
        match orphan.uninstall_cmd {
            Some(_) => printer.status_simple(
                Role::Accent,
                format!(
                    "would uninstall orphaned {}/{} via persisted script",
                    orphan.manager, orphan.package
                ),
            ),
            None => {
                printer
                    .status(
                        Role::Warn,
                        format!("Orphaned {}/{}", orphan.manager, orphan.package),
                    )
                    .detail("no persisted uninstall; manual removal needed");
            }
        }
    }
}
/// Build the buffered `Doc` that carries the final `ApplyOutput` payload.
/// Pure function so snapshot tests can drive the JSON path without standing
/// up a reconciler.
pub fn build_apply_doc(output: &ApplyOutput) -> Doc {
    Doc::new().with_data(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cfgd_core::output::{Printer, Verbosity};

    #[test]
    fn preview_orphaned_custom_packages_pins_both_contract_strings_and_executes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("preview-should-not-run");

        let state = cfgd_core::state::StateStore::open_in_memory().unwrap();
        // Orphan WITH a persisted script: would create the marker file if the
        // preview ever executed it (it must not).
        state
            .upsert_package_resource(
                "widgetmgr",
                "widget",
                "local",
                None,
                Some(&format!("touch {}", marker.display())),
            )
            .unwrap();
        // Orphan with NO persisted script (legacy row).
        state
            .upsert_package_resource("legacymgr", "legacypkg", "local", None, None)
            .unwrap();
        // A package under a registered (built-in) manager — NOT orphaned.
        state
            .upsert_package_resource("cargo", "bat", "local", None, None)
            .unwrap();

        // Registry contains only built-in managers, so cargo is "known" but
        // widgetmgr / legacymgr are not — exactly the orphan condition.
        let mut registry = cfgd_core::providers::ProviderRegistry::new();
        registry.set_package_managers(crate::packages::all_package_managers());

        // Normal verbosity: Accent/Warn status lines are suppressed under Quiet
        // (the default for `for_test`).
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        preview_orphaned_custom_packages(&state, &registry, &[], &printer);
        drop(printer);
        let out = cfgd_core::test_helpers::captured_text(&buf);

        assert!(
            out.contains("would uninstall orphaned widgetmgr/widget via persisted script"),
            "persisted-script preview line missing, got: {out}"
        );
        assert!(
            out.contains(
                "Orphaned legacymgr/legacypkg — no persisted uninstall; manual removal needed"
            ),
            "no-persisted-script preview line missing, got: {out}"
        );
        assert!(
            !out.contains("cargo/bat"),
            "a package under a registered manager must not be previewed as orphaned, got: {out}"
        );

        // Preview is read-only: the script was never executed and no row was
        // removed.
        assert!(
            !marker.exists(),
            "preview must not execute any uninstall script"
        );
        let known = registry.manager_names();
        let still_orphaned = state.orphaned_package_resources(&known, &[]).unwrap();
        assert_eq!(
            still_orphaned.len(),
            2,
            "preview must not remove any tracking rows"
        );
    }
}
