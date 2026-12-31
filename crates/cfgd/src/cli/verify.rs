use super::*;
use cfgd_core::output::{Doc, Role};

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyOutput {
    pub results: Vec<cfgd_core::reconciler::VerifyResult>,
    pub pass_count: usize,
    pub fail_count: usize,
    /// System configurators whose drift check itself failed — neither a pass
    /// nor a fail, because the machine's state for that key is unknown. The
    /// same `{key, error}` entries `diff` and `status --scan` report, and
    /// what drives `verify --exit-code` to `Error` (1) ahead of
    /// `DriftDetected` (5). Skipped when empty so the payload every prior
    /// consumer parsed is byte-identical.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub system_errors: Vec<cfgd_core::reconciler::SystemCheckError>,
    /// Recorded rows this run's own scope owns but could not re-examine —
    /// the same `standing` key `diff` and `status --scan` carry, and what
    /// `verify --exit-code` prices alongside `fail_count`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub standing: Vec<cfgd_core::state::DriftEvent>,
}

pub fn cmd_verify(
    run: &RunContext<'_>,
    module_filter: Option<&str>,
    exit_code: bool,
) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    let config_dir = run.config_dir();
    // The live env check below folds the `PATH` line against the home, so a
    // run with none is refused here, before the state store opens and leaves
    // a `state.db` behind for a run that read nothing from it.
    cfgd_core::home_dir()?;
    // Held until the configuration has loaded and resolved, so a run refused
    // over it, or asked about a module that does not exist, creates no store.
    let store_hold = run.hold_store();

    // The configuration this report was measured against, named through the
    // one header builder. A `--module` run resolves no profile, so it carries
    // the isolate's shape: the config's DECLARED subscriptions, no `Profile`
    // row, and a `Modules` row stating only what the resolution added.
    let (resolved, resolved_modules, mut registry, composed_sources, header_profile) =
        if let Some(mod_name) = module_filter {
            let resolved = profile_for_module(run, mod_name)?;
            // The header names the sources the config declares, so a missing
            // config file ends the run here.
            let declared =
                cfgd_core::reconciler::ComposedSource::from_declared(&run.config()?.spec.sources);
            let registry = run.module_registry();
            let platform = Platform::current();
            let mgr_map = registry.manager_map();
            let cache_base = module_cache_dir(cli)?;
            let pkg_cx = run.package_context()?;
            let mods = match modules::resolve_modules(
                &[mod_name.to_string()],
                config_dir,
                &cache_base,
                &[],
                platform,
                &mgr_map,
                Some(&pkg_cx),
                printer,
                &modules::refuse_floor_bootstrap,
            ) {
                Ok(mods) => mods,
                // "not found" is reserved for a genuinely unknown module name and
                // degrades to the same empty-results "No managed resources to
                // verify" render the rest of this function already produces for
                // it; any other resolution failure (e.g. a dependency cycle among
                // local modules) must surface as the error it is, not read as a
                // miss. This call passes an empty `source_roots`, so
                // `ScriptsNotAllowed` can never originate here — that constraint
                // is enforced only where a source's own module roots are
                // resolved (`resolve_desired_state`).
                Err(e)
                    if matches!(
                        &e,
                        cfgd_core::errors::CfgdError::Module(
                            cfgd_core::errors::ModuleError::NotFound { .. }
                        )
                    ) =>
                {
                    Vec::new()
                }
                Err(e) => return Err(e.into()),
            };
            (resolved, mods, registry, declared, None)
        } else {
            let (cfg, profile_name, local_resolved) = run.config_and_profile()?;
            // Compose with sources (cache-only — read paths stay offline) and resolve
            // the effective module set through the one shared resolver, so `verify`
            // checks the same source-composed desired state that `apply` writes.
            let mut desired = resolve_desired_state(
                run,
                cfg,
                local_resolved,
                &[],
                false,
                printer,
                false,
                composition::ConstraintMode::Report,
                &cfgd_core::modules::refuse_floor_bootstrap,
            )?;
            // Taken before the other fields, because a partial move out of
            // `desired` would block the `&mut self` this accessor needs.
            let registry = desired.take_registry(cfg);
            let composed_sources = desired.sources;
            let mut resolved = desired.resolved;
            let mods = desired.modules;
            run.resolve_manifest_packages(
                &mut resolved.merged.packages,
                &mut resolved.merged.layer_sources,
            )?;
            let profile = profile_name.to_string();
            (resolved, mods, registry, composed_sources, Some(profile))
        };
    let unknown = module_filter.is_some() && resolved_modules.is_empty();
    let (state, _held) = match store_hold.recorded_state()? {
        Some(state) if unknown => (state, Some(store_hold)),
        _ => (store_hold.release()?, None),
    };
    registry.set_system_config_dir(config_dir);
    let module_cache = module_cache_dir(cli)?;

    // The run's own context, so every half reads one enumeration per manager:
    // the reconciler's package check and the manager-drift plan below both diff
    // against installed state, and a `--module` run resolved its chain against
    // the same listing above.
    let pkg_cx = run.package_context()?;
    // One spinner across all four passes, renamed per pass: they run back to
    // back with no output of their own, and a package enumeration inside the
    // first can take seconds.
    let (mut results, check_errors) =
        printer.narrate("Verifying: resources", |sp| -> anyhow::Result<_> {
            // A `--module` run passes `machine_surfaces: false`: its composition
            // is module-only config, and the system/env halves diff that against
            // machine-wide surfaces — a claim about the machine no single module
            // can vouch for, so a scoped run neither computes, renders, judges
            // nor records it.
            let report = reconciler::verify(
                &resolved,
                &registry,
                state,
                &resolved_modules,
                &pkg_cx,
                module_filter.is_none(),
            )?;
            let mut results = report.results;
            let mut check_errors = report.check_errors;
            // The reconciler cannot reach the file manager (crate boundary), so it no
            // longer checks managed files. Fold in content-aware file results here so a
            // file whose bytes drifted out-of-band fails verification and drives
            // `verify --exit-code` to 5. Module-filter runs (empty merged profile) have
            // no managed files, so the profile-file fold is a no-op for them.
            // ONE file manager for both folds: each construction rebuilds the template
            // context and the full secret-provider set, and both halves check the same
            // profile.
            sp.set_message("Verifying: profile files");
            let mut fm = CfgdFileManager::new(config_dir, &resolved, run.file_strategy())?;
            fm.set_whole_files(reconciler::WholeFiles::of(
                Some(state),
                config_dir,
                run.file_strategy(),
                &resolved,
                &resolved_modules,
            )?);
            results.extend(super::live_drift::file_verify_results(
                &fm,
                config_dir,
                &resolved,
                &resolved_modules,
                run.file_strategy(),
                &module_cache,
                state,
            )?);
            // Module files are content-aware here (not in the reconciler, which is
            // presence-blind across the crate boundary): a byte-tampered module file
            // fails verification for both the full and `--module` paths.
            sp.set_message("Verifying: module files");
            results.extend(super::live_drift::module_file_verify_results(
                &fm,
                config_dir,
                &resolved,
                &resolved_modules,
                run.file_strategy(),
                &module_cache,
                state,
            )?);
            // Managers: the reconciler's own `verify` only walks
            // `available_package_managers`, so a manager the plan would provision or
            // refuse contributes no row there — the same gap `diff` and `status --scan`
            // close via `plan_managers`. Fold that half in here too, so `verify -e`
            // cannot report clean on a host `diff`/`status --scan` both flag as drifted.
            // FULL runs only: manager provisioning is a machine-wide surface, the
            // same scope rule as the system/env halves — and the same shape as
            // `diff --module`/`status <mod> --scan`, which plan no managers.
            if module_filter.is_none() {
                sp.set_message("Verifying: package managers");
                let cfgd_installed = cfgd_installed_packages(state, &resolved)?;
                // The manager half plans packages, so it meets the same
                // unlistable manager the reconciler's package half already
                // reported; the fold keys on the manager so the reader is told
                // once.
                let (manager_results, manager_check_errors) =
                    super::live_drift::manager_verify_results(
                        &resolved,
                        &registry,
                        &resolved_modules,
                        &cfgd_installed,
                        &pkg_cx,
                    )?;
                results.extend(manager_results);
                super::live_drift::extend_check_errors(&mut check_errors, manager_check_errors);
            }
            Ok((results, check_errors))
        })?;
    // `reconciler::verify` is pure compute — this seam is where its results
    // become recorded rows, from the producer literals, BEFORE the display
    // recompute below rewrites env rows to their declared values
    // (`live_drift`'s module doc). The fleet-wide run is a FULL-machine
    // check: every finding lands as a row and every recorded row it
    // re-checked and did not re-find resolves as healed. Which system
    // namespaces it re-checked is read off the results themselves: a
    // configurator whose diff produced any row (clean or drifted) vouches
    // for its `<configurator>.` prefix, and one that errored or never ran
    // contributes no system row at all, so its recorded rows stand. A
    // `--module` run computes nothing but its own module's files and
    // packages, so it records and resolves exactly what it checked.
    //
    // Populated with the rows this run's own scope owns but did not
    // re-check: rendered and priced beside `results`.
    let standing: Vec<cfgd_core::state::DriftEvent> = if module_filter.is_none() {
        // A configurator's diff yields one result per key it read, each id
        // spelled `<configurator>.<key>`, so the leading segment is the
        // configurator itself and a probe that answered ALWAYS contributes at
        // least one — including the clean case, whose matching rows are in
        // `results` beside the drifted ones. That is the invariant this fold
        // is fail-safe under: nothing can drop a configurator out of the list
        // while its rows stayed in, so the worst error is naming one whose
        // keys were only partly read, which over-KEEPS recorded rows rather
        // than healing rows nothing checked.
        let mut evaluated_system: Vec<String> = results
            .iter()
            .filter(|r| r.resource_type == "system")
            .filter_map(|r| r.resource_id.split('.').next())
            .map(str::to_string)
            .collect();
        evaluated_system.sort_unstable();
        evaluated_system.dedup();
        super::live_drift::record_full_scan_findings(
            state,
            results.iter().filter(|r| !r.matches),
            &evaluated_system,
            &check_errors,
        )
    } else {
        // A scoped run computes ONLY its own module's files and packages —
        // the machine-wide halves are gated off above — so everything in
        // `results` is the scope: what it renders, what drives its exit
        // code, and what it records and resolves are one set.
        let checked: Vec<(String, String)> = results
            .iter()
            .map(|r| (r.resource_type.clone(), r.resource_id.clone()))
            .collect();
        super::live_drift::record_scoped_scan_findings(
            state,
            &checked,
            results.iter().filter(|r| !r.matches),
            &check_errors,
            &resolved_modules,
            &registry,
        )
        .rows
    };
    // The recording above persisted the opaque `current`/`missing or
    // changed` markers for every env-var/alias row (the declared value must
    // never reach `drift_events`) — this `results` vec is now the DISPLAY
    // copy, rendered below into `build_verify_doc`'s human/`-o json` output.
    // Recomputing here is exactly `diff`'s "opaque markers carry neither
    // real value" rule applied to `verify`'s own render.
    let layered = reconciler::LayeredEnv::of(&resolved, &resolved_modules);
    let merged_env_items = reconciler::MergedEnvItems::new(
        &layered,
        &reconciler::recorded_manager_path_dirs(state, &resolved.merged, &resolved_modules),
    )?;
    for r in &mut results {
        if let Some((expected, actual)) =
            merged_env_items.display_values(&r.resource_type, &r.resource_id)?
        {
            r.expected = expected;
            r.actual = actual;
        }
    }
    // A FLEET-wide verify just checked the machine itself, whatever it found —
    // the recorded-state `status` header dates its display from here, and a
    // scan that finds nothing is exactly the one a clean host has no other
    // record of. A `--module` run checked one module's files and packages and
    // must not re-date the whole dashboard, the same rule `diff --module` and
    // `status --scan --module` follow.
    if module_filter.is_none() {
        state.record_scan();
    }
    let pass_count = results.iter().filter(|r| r.matches).count();
    let fail_count = results.iter().filter(|r| !r.matches).count();

    let output = VerifyOutput {
        results,
        pass_count,
        fail_count,
        system_errors: check_errors,
        standing,
    };
    let header_modules = match module_filter {
        Some(_) => cfgd_core::output::HeaderModule::of_isolate(&resolved_modules),
        None => cfgd_core::output::HeaderModule::of_resolved(&resolved_modules),
    };
    let profile_reason = run.profile_reason_note();
    printer.emit(build_verify_doc(
        &output,
        module_filter,
        &cfgd_core::output::ConfigHeader {
            config_path: Some(&cli.config),
            sources: &composed_sources,
            profile: header_profile.as_deref(),
            profile_reason: profile_reason.as_deref(),
            profile_inherits: &resolved.inherits_chain(),
            modules: &header_modules,
            arrow: printer.arrow(),
        },
    ));

    if exit_code && let Some(code) = verify_exit_code(&output) {
        return Err(crate::cli::reported_exit(code));
    }
    Ok(())
}

/// What `verify --exit-code` exits with, the twin of `diff_exit_code`: a check
/// that could not run means the answer is unknown, which outranks a known
/// drift verdict — the same split `diff --exit-code` and `status --exit-code`
/// report. `None` is a clean run.
pub(super) fn verify_exit_code(output: &VerifyOutput) -> Option<cfgd_core::exit::ExitCode> {
    if output.check_failed() {
        return Some(cfgd_core::exit::ExitCode::Error);
    }
    output
        .any_drift()
        .then_some(cfgd_core::exit::ExitCode::DriftDetected)
}

impl VerifyOutput {
    /// Whether this verify found anything a reader must act on: a failed
    /// check, or a standing row this run's scope owns but could not
    /// re-examine. The ONE composition — the verdict, its closing hint and
    /// the `--exit-code` gate all read it. An erroring check is the other
    /// question, asked of `system_errors` beside it.
    pub fn any_drift(&self) -> bool {
        self.fail_count > 0 || !self.standing.is_empty()
    }

    /// Whether a check this run meant to make could not run: the answer is
    /// unknown rather than clean, which outranks any drift `any_drift` found.
    /// `DiffSummary`'s twin, so the two verbs' gates read the same.
    pub fn check_failed(&self) -> bool {
        !self.system_errors.is_empty()
    }
}

/// Pure builder: verify Doc from a collected `VerifyOutput`. Used by the live
/// command and by snapshot tests under `tests/output_snapshots/verify/`.
///
/// `module` is the `--module` filter the run carried, so a report that failed
/// closes on a next step scoped the way the report was.
///
/// `header` names the configuration the run reported against, through the ONE
/// header builder every such surface opens on: a verdict about a machine is
/// unreadable without the config, sources, profile and modules it was measured
/// against, which `diff` and `status` had been the only drift surfaces to say.
pub fn build_verify_doc(
    output: &VerifyOutput,
    module: Option<&str>,
    header: &cfgd_core::output::ConfigHeader<'_>,
) -> Doc {
    let mut doc = Doc::new()
        .heading("Verify")
        .kv_rows(cfgd_core::output::config_header_rows(header));

    // drift-chain-ok: whether the report has anything at all to RENDER;
    // `any_drift` answers whether the run stands on drift.
    if output.results.is_empty() && output.system_errors.is_empty() && output.standing.is_empty() {
        doc = doc.status(Role::Info, "No managed resources to verify");
        return doc.with_data(output.clone());
    }

    // No env-file-freshness suppression here, unlike the two drift REPORTS:
    // `verify` is a ledger whose closing line counts its own rows, so a row
    // hidden from the list is a row the tally still charges for.
    //
    // A run whose only rows are STANDING checked no resource, so the section
    // naming what it checked leaves no trace.
    if !output.results.is_empty() || !output.system_errors.is_empty() {
        doc = doc.section("Resources", |s| {
            let s = output.results.iter().fold(s, |s, r| {
                let subject =
                    cfgd_core::output::drift_item_subject(&r.resource_type, &r.resource_id);
                let (expected, actual) =
                    cfgd_core::output::drift_operands(&r.resource_type, &r.expected, &r.actual);
                if r.matches {
                    s.status_with(Role::Ok, subject, |sf| sf.detail(expected))
                } else {
                    s.status_with(Role::Fail, subject, |sf| sf.drift(&expected, &actual))
                }
            });
            // A check that could not run is a row of its own, after the answered
            // ones — the same composition `diff` and `status --scan` render, so
            // one failure reads identically on all three surfaces.
            output.system_errors.iter().fold(s, |s, err| {
                s.status_with(Role::Warn, err.subject(), |sf| {
                    sf.qualifier("error checking drift").detail(&err.error)
                })
            })
        });
    }
    // Rows this run's own scope owns but did not re-check are the STORE's
    // answer, not this run's: they render after the live rows, under their own
    // heading and at the role `diff` and both `status` surfaces give them.
    doc = super::live_drift::standing_section(doc, &output.standing);

    let has_drift = output.any_drift() || output.check_failed();
    doc = if !has_drift {
        doc.status(
            // verdict-row-ok: a match verdict on what cfgd found
            Role::Ok,
            format!(
                "All {} {} desired state",
                cfgd_core::pluralize(output.pass_count, "resource"),
                cfgd_core::agreeing_verb(output.pass_count, "match")
            ),
        )
    } else {
        // The tally counts only answered checks; an erroring one is its own
        // clause, because "passed" may not absorb a verdict that never ran.
        let mut clauses = format!("{} passed, {} failed", output.pass_count, output.fail_count);
        if !output.system_errors.is_empty() {
            clauses.push_str(&format!(
                ", {} could not run",
                cfgd_core::pluralize(output.system_errors.len(), "check")
            ));
        }
        if !output.standing.is_empty() {
            clauses.push_str(&format!(
                ", {} standing",
                cfgd_core::pluralize(output.standing.len(), "row")
            ));
        }
        let doc = doc.status(Role::Warn, clauses);
        if output.any_drift() {
            doc.hint(super::heal_drift_hint(module))
        } else {
            doc
        }
    };

    doc.with_data(output.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cfgd_core::output::Printer;

    use super::test_support::verify_doc_for_test;
    use serial_test::serial;

    /// `cfgd verify --module <name>` against a local module set carrying a
    /// dependency cycle must surface the typed `ModuleError::DependencyCycle`
    /// — the real reason resolution failed — rather than degrading to the
    /// empty-results "No managed resources to verify" render `cmd_verify`'s
    /// `Err(e) if matches!(.., NotFound { .. }) => Vec::new()` arm reserves
    /// for a genuinely unknown module name. A prior revision matched on any
    /// `Err(_)` here and silently reported zero resources for every
    /// resolution failure alike, which is exactly what this pins against
    /// regressing. `resolve_modules` is called with an empty `source_roots`
    /// at this call site (see the comment above the match), so a dependency
    /// cycle — not `ScriptsNotAllowed`, which needs a source's own module
    /// roots — is the reachable non-`NotFound` error here.
    #[test]
    #[serial]
    fn cmd_verify_module_dependency_cycle_surfaces_the_real_error() {
        use crate::cli::helpers::tests::{make_cli, quiet_printer};

        let tmp = tempfile::tempdir().unwrap();
        let config_path = tmp.path().join("cfgd.yaml");
        std::fs::write(
            &config_path,
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n",
        )
        .unwrap();
        let profiles_dir = tmp.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(
            profiles_dir.join("default.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec: {}\n",
        )
        .unwrap();

        let modules_dir = tmp.path().join("modules");
        for (name, dependency) in [("cycle-a", "cycle-b"), ("cycle-b", "cycle-a")] {
            let dir = modules_dir.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("module.yaml"),
                format!(
                    "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {name}\nspec:\n  depends: [{dependency}]\n"
                ),
            )
            .unwrap();
        }

        let mut cli = make_cli(config_path);
        cli.state_dir = Some(tmp.path().join("state"));
        cli.cache_dir = Some(tmp.path().join("cache"));
        let printer = quiet_printer();

        let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_verify(run, Some("cycle-a"), false)
        })
        .unwrap_err();
        let cfgd_err = err
            .downcast_ref::<cfgd_core::errors::CfgdError>()
            .unwrap_or_else(|| panic!("expected a typed CfgdError, got: {err}"));
        assert!(
            matches!(
                cfgd_err,
                cfgd_core::errors::CfgdError::Module(
                    cfgd_core::errors::ModuleError::DependencyCycle { .. }
                )
            ),
            "expected DependencyCycle, got: {cfgd_err}"
        );
    }

    /// The machine-wide "last scan" stamp is written by a fleet-wide verify
    /// and by nothing narrower — and a `--module` run dates the scope it DID
    /// check under its own owner token.
    ///
    /// That stamp is the sole input to the recorded `status` header's age line
    /// and to its `--scan` hint, so a run that checked ONE module's files and
    /// packages must leave it alone — the rule `diff --module` and
    /// `status --scan --module` already follow. Both arms run against the same
    /// fixture and the same state store, so the only thing separating them is
    /// the filter.
    #[test]
    #[serial]
    fn cmd_verify_stamps_the_machine_scan_only_when_it_checked_the_machine() {
        use crate::cli::helpers::tests::{make_cli, quiet_printer};

        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let config_path = tmp.path().join("cfgd.yaml");
        std::fs::write(
            &config_path,
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n",
        )
        .unwrap();
        let profiles_dir = tmp.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(
            profiles_dir.join("default.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec: {}\n",
        )
        .unwrap();
        let mod_dir = tmp.path().join("modules").join("test-mod");
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(
            mod_dir.join("module.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: test-mod\nspec: {}\n",
        )
        .unwrap();

        let state_dir = tmp.path().join("state");
        let mut cli = make_cli(config_path);
        cli.state_dir = Some(state_dir.clone());
        cli.cache_dir = Some(tmp.path().join("cache"));
        let printer = quiet_printer();

        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_verify(run, Some("test-mod"), false)
        })
        .unwrap();
        let after_module = open_state_store(Some(&state_dir), cfgd_core::Scope::User).unwrap();
        let stamp_after_module = after_module.last_scan_at().unwrap();
        assert_eq!(
            stamp_after_module, None,
            "one module's verify re-dated the whole dashboard"
        );
        assert!(
            after_module
                .scoped_scan_stamps()
                .unwrap()
                .contains_key("module:test-mod"),
            concat!(
                "the module it DID check must be dated, or every verdict read off that scan ",
                "cites a check no stamp can point at"
            )
        );

        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_verify(run, None, false))
            .unwrap();
        let stamp_after_fleet = open_state_store(Some(&state_dir), cfgd_core::Scope::User)
            .unwrap()
            .last_scan_at()
            .unwrap();
        assert!(
            stamp_after_fleet.is_some(),
            "a fleet-wide verify checked the machine and must date the dashboard"
        );
    }

    /// The CLI recording seam persists the opaque `current`/`missing or
    /// changed` markers for a drifted env-var/alias row — correctly, since
    /// the declared value must stay out of `drift_events` — but
    /// `cmd_verify`'s own DISPLAY of that same `results` vec has to recompute
    /// the real declared line, or `cfgd verify`'s human and `-o json` renders
    /// show the storage marker instead of the value. `status --scan` is the
    /// sibling display consumer of the identical per-item `VerifyResult`s,
    /// and needs the same `env_item_display_values` recompute.
    #[test]
    #[serial]
    fn cmd_verify_shows_the_declared_env_value_not_the_opaque_marker() {
        use crate::cli::helpers::tests::make_cli;

        let tmp = tempfile::tempdir().unwrap();
        let config_path = tmp.path().join("cfgd.yaml");
        std::fs::write(
            &config_path,
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n",
        )
        .unwrap();
        let profiles_dir = tmp.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(
            profiles_dir.join("default.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  envScope: Interactive\n  env:\n    - name: EDITOR\n      value: vim\n",
        )
        .unwrap();

        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        // Header only, no `EDITOR` line — the per-item check reports the
        // declared var as drifted.
        std::fs::write(
            cfgd_core::reconciler::primary_env_file(tmp_home.path()),
            "# managed by cfgd \u{2014} do not edit\n",
        )
        .unwrap();
        // The declared line's dialect is platform-dependent, so the expected
        // needle is derived from `MergedEnvItems::declared_line` (production's own
        // per-item renderer for the running platform) rather than a
        // hardcoded POSIX literal.
        let declared_env = vec![cfgd_core::config::EnvVar {
            name: "EDITOR".to_string(),
            value: "vim".to_string(),
            platforms: vec![],
        }];
        let declared_line = cfgd_core::reconciler::MergedEnvItems::new(
            &cfgd_core::reconciler::LayeredEnv::from_parts(
                "profile:default",
                &declared_env,
                &[],
                &[],
            ),
            &[],
        )
        .unwrap()
        .declared_line("env-var", "EDITOR")
        .unwrap()
        .expect("EDITOR renders a declared line");

        let state_dir = tmp.path().join("state");
        let mut cli = make_cli(config_path);
        cli.state_dir = Some(state_dir);
        cli.cache_dir = Some(tmp.path().join("cache"));

        let (printer, cap) = Printer::for_test_doc();
        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_verify(run, None, false))
            .unwrap();
        drop(printer);

        let human = cap.human();
        let editor_line = human
            .lines()
            .find(|l| l.contains("env: EDITOR"))
            .unwrap_or_else(|| panic!("expected an env EDITOR line, got: {human}"));
        assert!(
            editor_line.contains(&declared_line),
            "the declared line must be visible, got: {editor_line}"
        );
        assert!(
            !editor_line.contains("current"),
            "must not regress to the opaque marker, got: {editor_line}"
        );

        let json = cap.json().expect("verify emits a data payload");
        let results = json["results"].as_array().expect("results array");
        let editor_row = results
            .iter()
            .find(|r| r["resourceType"] == "env-var" && r["resourceId"] == "EDITOR")
            .unwrap_or_else(|| panic!("expected an EDITOR result row: {json}"));
        assert_eq!(
            editor_row["expected"],
            serde_json::json!(declared_line),
            "the -o json payload must carry the declared line: {editor_row}"
        );
    }

    /// A converged machine's `-o json` agrees with itself when its managed env
    /// file holds SEVERAL blocks claiming one name.
    ///
    /// The file the generator writes is the inheritance debugger: a profile's
    /// own `EDITOR` line stands in its block and the module's overriding one in
    /// the block below it, and the value a shell folding the blocks in order
    /// resolves to is the LAST of them. `cmd_verify` recomputes both operands
    /// of every row through `display_values`, matching rows included, so a
    /// reader taking the FIRST line that claims the name reported a converged
    /// machine as drifted against itself — through a green workspace run, since
    /// every other CLI fixture plants a ONE-block file. Which way a fixture
    /// plants it follows from its subject: one reproducing convergence calls
    /// `plant_managed_env_files` and gets whatever the generator composes,
    /// which is one block for a fixture declaring one layer, while one whose
    /// subject is a missing or hand-edited entry writes its own bytes, that
    /// state having no converged form to plant.
    #[test]
    #[serial]
    fn cmd_verify_reports_equal_operands_for_a_converged_multi_block_env_file() {
        use crate::cli::helpers::tests::make_cli;

        let tmp = tempfile::tempdir().unwrap();
        let config_path = tmp.path().join("cfgd.yaml");
        std::fs::write(
            &config_path,
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n",
        )
        .unwrap();
        let profiles_dir = tmp.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(
            profiles_dir.join("default.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  envScope: Interactive\n  modules: [test-mod]\n  env:\n    - name: EDITOR\n      value: vim\n",
        )
        .unwrap();
        let mod_dir = tmp.path().join("modules").join("test-mod");
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(
            mod_dir.join("module.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: test-mod\nspec:\n  env:\n    - name: EDITOR\n      value: nvim\n",
        )
        .unwrap();

        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());

        // The files the planner would write for the same two layers, taken from
        // the generator: the module's line has to stand in its own block below
        // the profile's for the premise to hold.
        let profile_env = vec![cfgd_core::config::EnvVar {
            name: "EDITOR".to_string(),
            value: "vim".to_string(),
            platforms: vec![],
        }];
        let module = cfgd_core::modules::ResolvedModule {
            held_managers: Vec::new(),
            floor_bootstraps: Vec::new(),
            name: "test-mod".to_string(),
            packages: Vec::new(),
            files: Vec::new(),
            env: vec![cfgd_core::config::EnvVar {
                name: "EDITOR".to_string(),
                value: "nvim".to_string(),
                platforms: vec![],
            }],
            aliases: Vec::new(),
            system: std::collections::BTreeMap::new(),
            pre_apply_scripts: Vec::new(),
            post_apply_scripts: Vec::new(),
            pre_reconcile_scripts: Vec::new(),
            post_reconcile_scripts: Vec::new(),
            on_change_scripts: Vec::new(),
            on_drift_scripts: Vec::new(),
            depends: Vec::new(),
            dep_pulled: false,
            dir: mod_dir.clone(),
            platform_skip_reason: None,
            origin: None,
            limits: None,
        };
        let layered = cfgd_core::reconciler::LayeredEnv::from_parts(
            "profile:default",
            &profile_env,
            &[],
            std::slice::from_ref(&module),
        );
        let files = cfgd_core::test_helpers::plant_managed_env_files(
            &cfgd_core::reconciler::MergedEnvItems::new(&layered, &[]).unwrap(),
            tmp_home.path(),
            cfgd_core::config::EnvScope::Interactive,
        );
        let mut claiming = 0usize;
        for (_, content) in &files {
            let lines: Vec<&str> = content
                .lines()
                .filter(|line| !line.starts_with('#') && line.contains("EDITOR"))
                .collect();
            claiming = claiming.max(lines.len());
            if lines.len() > 1 {
                assert_ne!(
                    lines.first(),
                    lines.last(),
                    "the premise is two DIFFERENT lines claiming one name:\n{content}"
                );
            }
        }
        assert!(
            claiming > 1,
            "a profile and a module declaring one name must write two blocks claiming it"
        );

        let state_dir = tmp.path().join("state");
        let mut cli = make_cli(config_path);
        cli.state_dir = Some(state_dir);
        cli.cache_dir = Some(tmp.path().join("cache"));

        let (printer, cap) = Printer::for_test_doc();
        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_verify(run, None, false))
            .unwrap();
        drop(printer);

        let json = cap.json().expect("verify emits a data payload");
        let results = json["results"].as_array().expect("results array");
        let editor_row = results
            .iter()
            .find(|r| r["resourceType"] == "env-var" && r["resourceId"] == "EDITOR")
            .unwrap_or_else(|| panic!("expected an EDITOR result row: {json}"));
        assert_eq!(
            editor_row["expected"], editor_row["actual"],
            "a converged machine's operands must agree: {editor_row}"
        );
        assert_eq!(
            editor_row["matches"],
            serde_json::json!(true),
            "the row itself must read as converged: {editor_row}"
        );
    }

    /// Two tiers of ONE subscription are read the same way two owners are.
    ///
    /// A subscriber override rides one step above the source's own items, so
    /// both blocks carry `source:<name>` and only their rank tells them apart.
    /// `deployed_env_item_line` takes the LAST line claiming a name, so the
    /// outranked tier's value standing verbatim above the winner's is never
    /// read as what the machine holds: a converged file reports equal operands,
    /// and a hand-edited override reports the OVERRIDE tier's line as `have`.
    /// Nothing else exercises this shape — the sibling pin above plants a
    /// profile and a module, which are two owners.
    #[test]
    #[serial]
    fn cmd_verify_reads_the_override_tier_of_one_owners_two_blocks() {
        use crate::cli::helpers::tests::make_cli;

        let tmp = tempfile::tempdir().unwrap();
        let config_path = tmp.path().join("cfgd.yaml");
        std::fs::write(
            &config_path,
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n",
        )
        .unwrap();
        let profiles_dir = tmp.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        // The winner the subscription's override settled on, which is what the
        // run resolves for itself and compares the file against.
        std::fs::write(
            profiles_dir.join("default.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  envScope: Interactive\n  env:\n    - name: EDITOR\n      value: nvim\n",
        )
        .unwrap();
        std::fs::create_dir_all(tmp.path().join("modules")).unwrap();

        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());

        // The file a converged machine holds for those two tiers, composed by
        // the generator.
        let tier = |priority: u32, value: &str| cfgd_core::config::ProfileLayer {
            source: "team".to_string(),
            profile_name: format!("team-{priority}"),
            priority,
            policy: cfgd_core::config::LayerPolicy::Required,
            spec: cfgd_core::config::ProfileSpec {
                env: vec![cfgd_core::config::EnvVar {
                    name: "EDITOR".to_string(),
                    value: value.to_string(),
                    platforms: Vec::new(),
                }],
                ..Default::default()
            },
        };
        let resolve = |layers: Vec<cfgd_core::config::ProfileLayer>| {
            let merged = cfgd_core::config::merge_layers(&layers);
            cfgd_core::config::ResolvedProfile { layers, merged }
        };
        // Each value's line as this host's generator composes it, so the
        // premise reads the dialect the planted file is written in.
        let line_of = |value: &str| {
            let resolved = resolve(vec![tier(500, value)]);
            let layered = cfgd_core::reconciler::LayeredEnv::of(&resolved, &[]);
            cfgd_core::reconciler::MergedEnvItems::new(&layered, &[])
                .unwrap()
                .declared_line("env-var", "EDITOR")
                .unwrap()
                .expect("EDITOR renders a line")
        };
        let (vim, nvim, emacs) = (line_of("vim"), line_of("nvim"), line_of("emacs"));
        let resolved = resolve(vec![tier(500, "vim"), tier(501, "nvim")]);
        let layered = cfgd_core::reconciler::LayeredEnv::of(&resolved, &[]);
        let files = cfgd_core::test_helpers::plant_managed_env_files(
            &cfgd_core::reconciler::MergedEnvItems::new(&layered, &[]).unwrap(),
            tmp_home.path(),
            cfgd_core::config::EnvScope::Interactive,
        );
        let primary = cfgd_core::reconciler::primary_env_file(tmp_home.path());
        let body = files
            .iter()
            .find(|(path, _)| path == &primary)
            .map(|(_, body)| body.clone())
            .unwrap_or_else(|| panic!("the generator wrote no {}", primary.display()));
        assert!(
            body.find(&vim)
                .is_some_and(|at| Some(at) < body.find(&nvim)),
            "the premise is the outranked tier's line standing ABOVE the winner's:\n{body}"
        );

        let state_dir = tmp.path().join("state");
        let mut cli = make_cli(config_path);
        cli.state_dir = Some(state_dir);
        cli.cache_dir = Some(tmp.path().join("cache"));

        let editor_row = |cap: &cfgd_core::output::DocCapture| {
            let json = cap.json().expect("verify emits a data payload");
            json["results"]
                .as_array()
                .expect("results array")
                .iter()
                .find(|r| r["resourceType"] == "env-var" && r["resourceId"] == "EDITOR")
                .cloned()
                .unwrap_or_else(|| panic!("expected an EDITOR result row: {json}"))
        };

        let (printer, cap) = Printer::for_test_doc();
        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_verify(run, None, false))
            .unwrap();
        drop(printer);
        let converged = editor_row(&cap);
        assert_eq!(
            converged["expected"], converged["actual"],
            "a converged two-tier file must report equal operands: {converged}"
        );

        // Edit the OVERRIDE tier's line alone: the outranked `vim` line is a
        // different line, so it stays exactly where the generator put it.
        for (path, content) in &files {
            std::fs::write(path, content.replace(&nvim, &emacs)).unwrap();
        }
        let (printer, cap) = Printer::for_test_doc();
        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_verify(run, None, false))
            .unwrap();
        drop(printer);
        let drifted = editor_row(&cap);
        assert_eq!(
            drifted["actual"],
            serde_json::json!(emacs),
            "the reader must report the override tier's line: {drifted}"
        );
        assert_eq!(
            drifted["expected"],
            serde_json::json!(nvim),
            "the expectation is the profile's own winner: {drifted}"
        );
    }

    /// A fleet-wide `cfgd verify` is a FULL-machine live check: every finding
    /// lands as a `drift_events` row (in the producer's own literals — a
    /// declared env value never reaches the store), every recorded row it
    /// re-checked and did not re-find resolves as healed, and every recorded
    /// row it CANNOT re-find stands: a class it never evaluates (`secret`,
    /// `script`), a daemon-spelled id (`system` with `:`, a comma-batched
    /// `package`, a `ModuleAction`'s bare module name, a
    /// `PackageAction::Skip`'s bare manager name), and a `system` row of a
    /// configurator this run never probed. The kept rows are their own
    /// writer's to resolve; a verify that cleared them would erase findings
    /// nothing re-checked.
    #[test]
    #[serial_test::serial]
    fn a_full_verify_records_its_findings_and_keeps_rows_it_cannot_refind() {
        use crate::cli::helpers::tests::{make_cli, quiet_printer};

        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let config_path = tmp.path().join("cfgd.yaml");
        std::fs::write(
            &config_path,
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n",
        )
        .unwrap();
        let files_dir = tmp.path().join("files");
        std::fs::create_dir_all(&files_dir).unwrap();
        std::fs::write(files_dir.join("managed.txt"), "declared content\n").unwrap();
        let absent_target = tmp.path().join("absent.txt");
        let profiles_dir = tmp.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(
            profiles_dir.join("default.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  files:\n    managed:\n      - source: files/managed.txt\n        target: {}\n        strategy: Copy\n  env:\n    - name: FIXTURE_TOKEN\n      value: sk-fixture-secret\n",
                cfgd_core::to_posix_string(&absent_target)
            ),
        )
        .unwrap();
        std::fs::create_dir_all(tmp.path().join("modules")).unwrap();

        let state_dir = tmp.path().join("state");
        let mut cli = make_cli(config_path);
        cli.state_dir = Some(state_dir.clone());
        cli.cache_dir = Some(tmp.path().join("cache"));

        // Rows a full verify cannot re-find (they must stand), plus one stale
        // row of a class it DOES re-check (it must resolve). The last two are
        // the daemon's bare action spellings: a `ModuleAction`'s module name
        // (no `/`) and a `PackageAction::Skip`'s manager name (no `:`).
        let kept: [(&str, &str); 7] = [
            ("secret", "op://vault/item"),
            ("script", "echo hi"),
            ("system", "sysctl:vm.swappiness"),
            ("package", "brew:jq,ripgrep"),
            ("system", "ghostcfg.some.key"),
            ("module", "nvim"),
            ("package", "brew"),
        ];
        {
            let store = open_state_store(Some(&state_dir), cfgd_core::Scope::User).unwrap();
            for (rtype, rid) in kept {
                store
                    .record_drift(rtype, rid, Some("x"), Some("y"), "daemon")
                    .unwrap();
            }
            store
                .record_drift(
                    "file",
                    &cfgd_core::to_posix_string(tmp.path().join("stale.txt")),
                    Some("current"),
                    Some("missing"),
                    "local",
                )
                .unwrap();
        }

        let printer = quiet_printer();
        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_verify(run, None, false))
            .unwrap();

        let store = open_state_store(Some(&state_dir), cfgd_core::Scope::User).unwrap();
        let rows = store.unresolved_drift().unwrap();
        assert!(
            rows.iter().any(|e| e.resource_type == "file"
                && e.resource_id == cfgd_core::to_posix_string(&absent_target)),
            "the missing managed file must be recorded, got: {rows:?}"
        );
        for (rtype, rid) in kept {
            assert!(
                rows.iter()
                    .any(|e| e.resource_type == rtype && e.resource_id == rid),
                "a row this check cannot re-find must stand: {rtype}/{rid}, got: {rows:?}"
            );
        }
        assert!(
            !rows.iter().any(|e| e.resource_id.contains("stale.txt")),
            "a file row the check re-checked and did not re-find must resolve, got: {rows:?}"
        );
        for e in &rows {
            for op in [&e.expected, &e.actual] {
                assert!(
                    !op.as_deref().unwrap_or("").contains("sk-fixture-secret"),
                    "a declared env value must never reach the store, got: {e:?}"
                );
            }
        }
        assert!(
            store.last_scan_at().unwrap().is_some(),
            "a fleet-wide verify checked the machine and must date the dashboard"
        );
    }

    /// The `system` arm of the keep-set is derived, not assumed: a full
    /// verify vouches only for the configurators its own results carry, so a
    /// stale row under a namespace it evaluated resolves while one under a
    /// configurator nothing probed stands. Linux-only because the fixture's
    /// configurator is `gsettings`, which the registry registers only on
    /// Linux; the seam makes it available and answers its bulk read with the
    /// declared value, so the clean probe still counts as evaluated.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_full_verify_resolves_stale_rows_only_under_configurators_it_evaluated() {
        use crate::cli::helpers::tests::{make_cli, quiet_printer};

        let _shim = cfgd_core::test_helpers::ToolShim::install(
            crate::seams::GSETTINGS_BIN_ENV,
            0,
            "org.gnome.cfgd key 'declared'\n",
            "",
        );
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let config_path = tmp.path().join("cfgd.yaml");
        std::fs::write(
            &config_path,
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n",
        )
        .unwrap();
        let profiles_dir = tmp.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(
            profiles_dir.join("default.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  system:\n    gsettings:\n      org.gnome.cfgd:\n        key: declared\n",
        )
        .unwrap();
        std::fs::create_dir_all(tmp.path().join("modules")).unwrap();

        let state_dir = tmp.path().join("state");
        let mut cli = make_cli(config_path);
        cli.state_dir = Some(state_dir.clone());
        cli.cache_dir = Some(tmp.path().join("cache"));

        {
            let store = open_state_store(Some(&state_dir), cfgd_core::Scope::User).unwrap();
            store
                .record_drift(
                    "system",
                    "gsettings.stale.key",
                    Some("x"),
                    Some("y"),
                    "daemon",
                )
                .unwrap();
            store
                .record_drift(
                    "system",
                    "ghostcfg.other.key",
                    Some("x"),
                    Some("y"),
                    "daemon",
                )
                .unwrap();
        }

        let printer = quiet_printer();
        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_verify(run, None, false))
            .unwrap();

        let store = open_state_store(Some(&state_dir), cfgd_core::Scope::User).unwrap();
        let rows = store.unresolved_drift().unwrap();
        assert!(
            !rows.iter().any(|e| e.resource_id == "gsettings.stale.key"),
            "a stale row under an evaluated configurator must resolve, got: {rows:?}"
        );
        assert!(
            rows.iter().any(|e| e.resource_id == "ghostcfg.other.key"),
            "a row under a configurator nothing probed must stand, got: {rows:?}"
        );
    }

    /// A `--module` verify is evidence about ONE module: it computes,
    /// renders, judges and records only its own module's files and packages.
    /// The machine-wide env/system/manager comparison its empty-profile
    /// composition would make (module-only config against machine-wide
    /// surfaces — factually wrong as a machine claim) reaches neither the
    /// store NOR the rendered report and exit verdict, and foreign rows and
    /// the machine-wide stamp stay untouched.
    #[test]
    #[serial_test::serial]
    fn a_module_scoped_verify_records_only_its_own_modules_rows_and_no_stamp() {
        use crate::cli::helpers::tests::make_cli;

        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let config_path = tmp.path().join("cfgd.yaml");
        std::fs::write(
            &config_path,
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n",
        )
        .unwrap();
        let profiles_dir = tmp.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(
            profiles_dir.join("default.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec: {}\n",
        )
        .unwrap();
        let mod_dir = tmp.path().join("modules").join("test-mod");
        std::fs::create_dir_all(mod_dir.join("files")).unwrap();
        std::fs::write(mod_dir.join("files").join("app.conf"), "app config\n").unwrap();
        std::fs::write(mod_dir.join("files").join("ok.conf"), "converged\n").unwrap();
        let missing_target = tmp.path().join("mod-target.txt");
        let healed_target = tmp.path().join("mod-healed.txt");
        std::fs::write(&healed_target, "converged\n").unwrap();
        std::fs::write(
            mod_dir.join("module.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: test-mod\nspec:\n  env:\n    - name: FOO\n      value: sk-module-secret\n  files:\n    - source: files/app.conf\n      target: {}\n    - source: files/ok.conf\n      target: {}\n",
                cfgd_core::to_posix_string(&missing_target),
                cfgd_core::to_posix_string(&healed_target)
            ),
        )
        .unwrap();

        let state_dir = tmp.path().join("state");
        let mut cli = make_cli(config_path);
        cli.state_dir = Some(state_dir.clone());
        cli.cache_dir = Some(tmp.path().join("cache"));

        let healed_id = super::super::live_drift::module_file_resource_id(
            "test-mod",
            &cfgd_core::to_posix_string(&healed_target),
        );
        {
            let store = open_state_store(Some(&state_dir), cfgd_core::Scope::User).unwrap();
            // Foreign rows a scoped run may not touch, and one own-scope row
            // the run re-checks and no longer finds drifted.
            for (rtype, rid) in [
                ("module", "other-mod/etc/other.conf"),
                ("file", "/etc/hosts"),
                ("module", healed_id.as_str()),
            ] {
                store
                    .record_drift(rtype, rid, Some("x"), Some("y"), "daemon")
                    .unwrap();
            }
        }

        let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_verify(run, Some("test-mod"), false)
        })
        .unwrap();
        drop(printer);
        // The DISPLAY half of the scope rule: the rendered report carries the
        // module's own finding and none of the machine-wide env/rc rows the
        // full run would show — `fail_count` and the exit verdict read the
        // same vec, so a leak here is also a wrongful exit 5.
        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            out.contains("mod-target.txt"),
            "the scoped report must render its own module's finding, got: {out}"
        );
        // Both primary env file names, so the needle is not blind on the
        // platform whose generated file carries the other one.
        for machine_row in [
            ".cfgd.env",
            ".cfgd-env.ps1",
            ".bashrc",
            ".zshenv",
            ".profile",
            "environment.d",
        ] {
            assert!(
                !out.contains(machine_row),
                "a scoped verify may not render the machine-wide env comparison \
                 ({machine_row}), got: {out}"
            );
        }

        let store = open_state_store(Some(&state_dir), cfgd_core::Scope::User).unwrap();
        let rows = store.unresolved_drift().unwrap();
        let missing_id = super::super::live_drift::module_file_resource_id(
            "test-mod",
            &cfgd_core::to_posix_string(&missing_target),
        );
        assert!(
            rows.iter()
                .any(|e| e.resource_type == "module" && e.resource_id == missing_id),
            "the scoped run must record its own module's finding, got: {rows:?}"
        );
        assert!(
            !rows.iter().any(|e| e.resource_id == healed_id),
            "an own-scope row the run re-checked clean must resolve, got: {rows:?}"
        );
        for (rtype, rid) in [
            ("module", "other-mod/etc/other.conf"),
            ("file", "/etc/hosts"),
        ] {
            assert!(
                rows.iter()
                    .any(|e| e.resource_type == rtype && e.resource_id == rid),
                "a foreign row must stand: {rtype}/{rid}, got: {rows:?}"
            );
        }
        // Exact population, not a filter: the store holds the two foreign rows
        // plus the scoped run's own finding and NOTHING else (the machine-wide
        // env/system halves included) — a filter shaped around today's row
        // types goes vacuous the moment a new producer mints a new shape.
        let mut standing: Vec<(&str, &str)> = rows
            .iter()
            .map(|e| (e.resource_type.as_str(), e.resource_id.as_str()))
            .collect();
        standing.sort_unstable();
        let mut expected_rows = vec![
            ("file", "/etc/hosts"),
            ("module", "other-mod/etc/other.conf"),
            ("module", missing_id.as_str()),
        ];
        expected_rows.sort_unstable();
        assert_eq!(
            standing, expected_rows,
            "a scoped verify writes no row outside its module's scope"
        );
        for e in &rows {
            for op in [&e.expected, &e.actual] {
                assert!(
                    !op.as_deref().unwrap_or("").contains("sk-module-secret"),
                    "a declared env value must never reach the store, got: {e:?}"
                );
            }
        }
        assert_eq!(
            store.last_scan_at().unwrap(),
            None,
            "one module's verify re-dated the whole dashboard"
        );
    }

    fn passing_result() -> reconciler::VerifyResult {
        reconciler::VerifyResult {
            resource_type: "package".into(),
            resource_id: "curl".into(),
            expected: "installed".into(),
            actual: "installed".into(),
            matches: true,
            unmanaged: false,
        }
    }

    fn failing_result() -> reconciler::VerifyResult {
        reconciler::VerifyResult {
            resource_type: "sysctl".into(),
            resource_id: "net.ipv4.ip_forward".into(),
            expected: "1".into(),
            actual: "0".into(),
            matches: false,
            unmanaged: false,
        }
    }

    #[test]
    fn build_verify_doc_renders_passing_resources() {
        let (printer, cap) = Printer::for_test_doc();
        let output = VerifyOutput {
            results: vec![passing_result()],
            pass_count: 1,
            fail_count: 0,
            system_errors: Vec::new(),
            standing: Vec::new(),
        };
        printer.emit(verify_doc_for_test(&output, None, printer.arrow()));
        drop(printer);
        let human = cap.human();
        assert!(
            human.contains("package"),
            "expected resource_type, got: {human}"
        );
        assert!(human.contains("curl"), "expected resource_id, got: {human}");
        assert!(
            human.contains("installed"),
            "expected expected-value, got: {human}"
        );
        assert!(
            human.contains("All 1 resource matches desired state"),
            "expected summary line, got: {human}"
        );
    }

    #[test]
    fn build_verify_doc_renders_failures_with_actual() {
        let (printer, cap) = Printer::for_test_doc();
        let output = VerifyOutput {
            results: vec![failing_result()],
            pass_count: 0,
            fail_count: 1,
            system_errors: Vec::new(),
            standing: Vec::new(),
        };
        printer.emit(verify_doc_for_test(&output, None, printer.arrow()));
        drop(printer);
        let human = cap.human();
        assert!(
            human.contains("sysctl"),
            "expected resource_type, got: {human}"
        );
        assert!(
            human.contains("net.ipv4.ip_forward"),
            "expected resource_id, got: {human}"
        );
        assert!(
            human.contains("want: 1"),
            "expected want-line, got: {human}"
        );
        assert!(
            human.contains("have: 0"),
            "expected have-line, got: {human}"
        );
        assert!(
            human.contains("0 passed, 1 failed"),
            "expected summary line, got: {human}"
        );
    }

    /// A check that could not run renders as its own row — the same
    /// `<key>: error checking drift — <detail>` composition `diff` and
    /// `status --scan` render — and withholds the all-match verdict: zero
    /// failures beside one error is "unknown", never "clean". The closing
    /// tally counts the unanswered check as its own clause, because
    /// "passed" may not absorb a verdict that never ran.
    #[test]
    fn build_verify_doc_reports_an_erroring_check_and_withholds_all_match() {
        let (printer, cap) = Printer::for_test_doc();
        let output = VerifyOutput {
            results: vec![passing_result()],
            pass_count: 1,
            fail_count: 0,
            system_errors: vec![cfgd_core::reconciler::SystemCheckError {
                key: "gpgKeys".into(),
                error: "keyring unavailable".into(),
            }],
            standing: Vec::new(),
        };
        printer.emit(verify_doc_for_test(&output, None, printer.arrow()));
        drop(printer);
        let human = cap.human();
        assert!(
            human.contains("gpgKeys")
                && human.contains("error checking drift")
                && human.contains("keyring unavailable"),
            "the failed check renders as its own row, got: {human}"
        );
        assert!(
            !human.contains("desired state"),
            "an unanswered check may not read as all-match, got: {human}"
        );
        assert!(
            human.contains("1 passed, 0 failed, 1 check could not run"),
            "the tally names the unanswered check as its own clause, got: {human}"
        );
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    /// A `verify` Doc with a bare header block, for a fixture whose subject is
    /// the report's rows rather than the configuration behind them.
    pub(crate) fn verify_doc_for_test(
        output: &VerifyOutput,
        module: Option<&str>,
        arrow: &str,
    ) -> Doc {
        build_verify_doc(
            output,
            module,
            &cfgd_core::output::ConfigHeader {
                config_path: None,
                sources: &[],
                profile: None,
                profile_reason: None,
                profile_inherits: &[],
                modules: &[],
                arrow,
            },
        )
    }
}
