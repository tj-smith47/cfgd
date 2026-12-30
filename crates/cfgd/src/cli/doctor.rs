use super::*;
use crate::cli::output_types::DoctorConfigState;
use cfgd_core::PathDisplayExt;
use cfgd_core::output::{Doc, Printer, Role, doc::SectionBuilder};
use cfgd_core::providers::PackageManagerExt;

pub(super) fn cmd_doctor(run: &RunContext<'_>, fix: bool) -> anyhow::Result<()> {
    // A failed verdict must fail the process so `cfgd doctor && cfgd apply`
    // stops instead of sailing into a guaranteed-broken apply. The Doc is
    // already emitted, so the exit renders nothing new (mirroring
    // cmd_profile_migrate).
    if !run_doctor(run, fix)? {
        return Err(crate::cli::reported_exit(cfgd_core::exit::ExitCode::Error));
    }
    Ok(())
}

/// The tools a check reports on, with the `CFGD_*_BIN` seam each is reached
/// through (`""` for a tool with none).
///
/// `--fix` installs exactly what the rows above report, so a tool added to the
/// Tools or Secrets section joins this list with it. The optional secret
/// providers are deliberately absent: their rows say "optional", and a reader
/// asking cfgd to repair its prerequisites did not ask for four vendor CLIs.
const FIXABLE_TOOLS: &[(&str, &str)] = &[("git", ""), ("sops", crate::secrets::SOPS_BIN_ENV)];

/// Install every tool of [`FIXABLE_TOOLS`] this host is missing, before the
/// probes run.
///
/// Ahead of the probes rather than after them, so the report a reader ends up
/// looking at states the machine as `--fix` left it, not as it was found.
fn fix_missing_tools(printer: &Printer) {
    let missing: Vec<&(&str, &str)> = FIXABLE_TOOLS
        .iter()
        // provision-route: cfgd doctor --fix, which is the loop below
        .filter(|(tool, seam)| cfgd_core::require_tool_with_seam(seam, tool, None).is_err())
        .collect();
    if missing.is_empty() {
        return;
    }
    let section = printer.section("Install Missing Tools");
    // The install commits live rows of its own through the printer, which is a
    // top-level emit while this section is open unless the depth is inherited.
    let _inherit = printer.depth_inheritance();
    // file-strategy-ok: doctor checks tools and compares no file
    let registry = crate::cli::build_registry();
    for (tool, seam) in missing {
        match crate::cli::helpers::provision_tool(printer, &registry, tool, seam) {
            // name-row-ok: the row names the executable and reports no outcome
            Ok(()) => {
                section.status(Role::Ok, *tool).qualifier("installed");
            }
            // name-row-ok: the row names the executable and reports no outcome
            Err(reason) => {
                // no-next-step: the reason lists the managers that would have
                // installed it, which is the only move left to the reader
                section.status(Role::Fail, *tool).detail(reason);
            }
        }
    }
}

/// Runs every doctor probe, emits the report Doc, and returns whether the
/// verdict passed. Kept separate from the process-exit wrapper so it stays
/// unit-testable.
pub(crate) fn run_doctor(run: &RunContext<'_>, fix: bool) -> anyhow::Result<bool> {
    let printer = run.printer();
    if fix {
        fix_missing_tools(printer);
    }
    // One spinner across every probe, renamed per group: doctor shells out to
    // git, sops and each package manager before it prints anything at all.
    let (output, extras) =
        printer.narrate("Probing: config", |sp| collect_doctor_output(run, sp))?;
    let passed = all_passed(&output);
    printer.emit(build_doctor_doc(&output, &extras));
    Ok(passed)
}

/// Display-only doctor results that are not part of the stable JSON payload.
///
/// The `DoctorOutput` schema is consumer-facing and changes additively only;
/// this struct carries the human-section sources (profiles dir, config
/// sources) that the `-o json` shape does not.
#[derive(Default)]
pub struct DoctorExtras {
    pub profiles_dir: Option<DoctorProfilesDir>,
    pub config_sources: Vec<DoctorConfigSource>,
    /// The env var currently suppressing the automatic update check
    /// (`CFGD_NO_UPDATE_CHECK` / `NO_UPDATE_NOTIFIER` / `DO_NOT_TRACK`), or
    /// `None` when no opt-out is active.
    pub update_optout: Option<&'static str>,
}

pub struct DoctorProfilesDir {
    pub path: String,
    pub exists: bool,
    pub profile_count: usize,
    /// Set when the directory exists but could not be enumerated
    /// (e.g. permission denied); the count is meaningless then.
    pub error: Option<String>,
}

pub struct DoctorConfigSource {
    pub name: String,
    pub cached_path: Option<String>,
}

/// One member of a module's unresolved list, for a floor a bootstrap route
/// could meet. Every other member of that list opens on the package it is
/// about, so this one does too: a module declaring several packages would
/// otherwise state an offer the reader has to guess the subject of.
///
/// It STATES the route and never asks about it: `doctor` checks prerequisites
/// and installs nothing, so the row says the floor is provisionable and how,
/// and leaves the question to the verbs that can act on the answer.
pub(super) fn unresolved_route_row(route: &modules::FloorBootstrap) -> String {
    format!("{}: {}", route.package, route.provisionable_clause())
}

/// Load each module `names` lists, keyed as the profile spells it, with the
/// failure's own text for one that does not load. A name nothing declares has
/// no entry; a listing or lockfile that cannot be read fails every row.
fn load_listed_modules(
    names: &[String],
    config_dir: &Path,
    cache_root: &anyhow::Result<PathBuf>,
    source_roots: &[modules::SourceModuleRoot],
    printer: &Printer,
) -> std::collections::HashMap<String, Result<modules::LoadedModule, String>> {
    let declared =
        modules::DeclaredModules::open(config_dir, cache_root.as_deref().ok(), source_roots)
            .map_err(|e| e.to_string());
    names
        .iter()
        .filter_map(|name| {
            let module = modules::resolve_profile_module_name(name);
            let loaded = match &declared {
                Ok(declared) => match (declared.load(module, printer), cache_root) {
                    // A locked module loads as absent when the cache has no
                    // location, and that is the failure to report.
                    (Ok(None), Err(e)) if declared.contains(module) => Err(e.to_string()),
                    (loaded, _) => loaded.map_err(|e| e.to_string()).transpose()?,
                },
                Err(e) => Err(e.clone()),
            };
            Some((name.clone(), loaded))
        })
        .collect()
}

/// Gather every doctor check into the stable JSON payload + display-only extras.
/// The lib call to `DeclaredModules::load` takes a `Printer`.
/// The per-module prerequisite rows, and the manager-to-modules routing the
/// Package Managers section reads.
///
/// Both come out of ONE walk over the declared packages. The Package Managers
/// section states how many modules route to each manager, which is the same
/// question this walk already answered per module, so resolving it there a
/// second time would ask every manager for its listing again — once per module
/// package rather than once for the run. `doctor_resolves_a_two_module_walk_in_one_pass`
/// pins the count.
fn build_module_routes(
    module_list: &[String],
    loaded: &std::collections::HashMap<String, Result<modules::LoadedModule, String>>,
    mgr_map: &std::collections::HashMap<String, &dyn cfgd_core::providers::PackageManager>,
    platform: &Platform,
    cx: Option<&cfgd_core::providers::PackageContext<'_>>,
) -> (
    Vec<DoctorModuleCheck>,
    std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
) {
    let mut module_routes: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> =
        std::collections::BTreeMap::new();

    let module_checks: Vec<DoctorModuleCheck> = module_list
        .iter()
        .map(|mod_name| {
            let failed = |error: String| DoctorModuleCheck {
                name: mod_name.clone(),
                valid: false,
                error: Some(error),
                managers: Vec::new(),
                unresolved: Vec::new(),
                held: Vec::new(),
            };
            let module = match loaded.get(mod_name) {
                Some(Ok(module)) => module,
                Some(Err(e)) => return failed(e.clone()),
                None => return failed(format!("module {}", cfgd_core::Absence::NotFound)),
            };
            // First-seen order, which is the module's own package order: the
            // row reads as the author listed them.
            let mut order: Vec<String> = Vec::new();
            let mut counts: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();
            let mut unresolved: Vec<String> = Vec::new();
            let mut held: Vec<String> = Vec::new();
            for entry in &module.spec.packages {
                match modules::resolve_package(entry, mod_name, platform, mgr_map, cx) {
                    Ok(Some(modules::PackageResolution::Package(resolved))) => {
                        let count = counts.entry(resolved.manager.clone()).or_insert(0);
                        if *count == 0 {
                            order.push(resolved.manager.clone());
                        }
                        *count += 1;
                        module_routes
                            .entry(resolved.manager)
                            .or_default()
                            .insert(mod_name.clone());
                    }
                    // A floor no available manager meets: this report states
                    // what the host offers and how far short it falls, under
                    // the package name every other member of this list opens
                    // on, so a module declaring several says which one fell
                    // short.
                    Ok(Some(modules::PackageResolution::Bootstrap(route))) => {
                        unresolved.push(unresolved_route_row(&route));
                    }
                    // The package names a manager this host already holds. At
                    // the declared floor nothing is missing and the row states
                    // what is here beside the managers the rest of the module
                    // routes to; below it, or with a version nothing could
                    // read, the same clause is a shortfall and joins the list
                    // that fails the verdict.
                    Ok(Some(modules::PackageResolution::HeldByManager(entry))) => {
                        let clause = entry.clause(mgr_map.get(&entry.package).copied());
                        if entry.judgment.met() {
                            held.push(clause);
                        } else {
                            unresolved.push(clause);
                        }
                    }
                    // Gated off this platform: the package is not declared
                    // here, so it routes nowhere and states nothing.
                    Ok(None) => {}
                    Err(e) => unresolved.push(e.to_string()),
                }
            }
            let managers = order
                .into_iter()
                .map(|name| DoctorModuleManagerRoute {
                    // An install script runs without a manager.
                    available: name == cfgd_core::SCRIPT_SENTINEL
                        || mgr_map.get(&name).is_some_and(|m| m.is_available()),
                    package_count: counts.get(&name).copied().unwrap_or(0),
                    name,
                })
                .collect();
            DoctorModuleCheck {
                name: mod_name.clone(),
                valid: true,
                error: None,
                managers,
                unresolved,
                held,
            }
        })
        .collect();

    (module_checks, module_routes)
}

/// The profile the run selects and the `spec.hostProfiles` entries naming a
/// profile with no profile file, which the file loading does not refuse.
fn doctor_profile_selection(
    run: &RunContext<'_>,
    cfg: &CfgdConfig,
) -> super::output_types::DoctorProfileSelection {
    let selection = run.selection().ok();
    let profiles_dir = profiles_dir(run.cli());
    let missing_host_profiles = cfg
        .spec
        .host_profiles
        .iter()
        .filter(|(_, profile)| {
            matches!(
                config::find_profile_path(&profiles_dir, profile),
                Err(cfgd_core::errors::ConfigError::ProfileNotFound { .. })
            )
        })
        .map(
            |(entry, profile)| super::output_types::DoctorMissingHostProfile {
                entry: entry.clone(),
                profile: profile.clone(),
            },
        )
        .collect();
    let (host_binding, machine_id) = if cfg.spec.host_profiles.is_empty() {
        (None, None)
    } else {
        let row = super::host::binding_row(run);
        let entry = match &row {
            cfgd_core::state::HostBindingLookup::Bound(b) => b.name.clone(),
            _ => None,
        };
        (entry, Some(super::host::fingerprint_match(&row)))
    };
    super::output_types::DoctorProfileSelection {
        selected_profile: selection.and_then(|s| s.name.clone()),
        host_binding,
        machine_id,
        profile_reason: selection
            .filter(|s| s.name.is_some())
            .map(|s| s.reason.to_string()),
        missing_host_profiles,
        row: selection.and_then(super::selected_profile_row),
    }
}

fn collect_doctor_output(
    run: &RunContext<'_>,
    sp: &mut cfgd_core::output::Spinner<'_>,
) -> anyhow::Result<(DoctorOutput, DoctorExtras)> {
    let cli = run.cli();
    let printer = run.printer();
    // A path still leading with `~` found no home directory; the read reports
    // that as the loader's own error, where an existence check would call the
    // file missing.
    let (config_check, loaded_cfg) = if cli.config.exists() || cli.config.starts_with("~") {
        match run.config() {
            Ok(cfg) => (
                DoctorConfigCheck {
                    valid: true,
                    path: cfgd_core::to_posix_string(&cli.config),
                    name: Some(cfg.metadata.name.clone()),
                    profile: cfg.spec.profile.clone(),
                    error: None,
                    legacy_output_keys: cfg.legacy_output_keys.clone(),
                    state: DoctorConfigState::Valid,
                    selection: doctor_profile_selection(run, cfg),
                },
                Some(cfg),
            ),
            Err(e) => (
                DoctorConfigCheck {
                    valid: false,
                    path: cfgd_core::to_posix_string(&cli.config),
                    name: None,
                    profile: None,
                    error: Some(format!("{}", e)),
                    legacy_output_keys: Vec::new(),
                    state: DoctorConfigState::Invalid,
                    selection: Default::default(),
                },
                None,
            ),
        }
    } else {
        // Missing at the derived default path = fresh machine (Warn, verdict
        // passes); missing at a user-supplied path = the user's typo (Fail,
        // verdict fails). The JSON `error` string stays "not found" for both
        // so the serialized shape is unchanged; the typed state carries the
        // distinction.
        let state = if cli.config_explicit {
            DoctorConfigState::MissingAtExplicit
        } else {
            DoctorConfigState::MissingAtDefault
        };
        (
            DoctorConfigCheck {
                valid: false,
                path: cfgd_core::to_posix_string(&cli.config),
                name: None,
                profile: None,
                error: Some(cfgd_core::Absence::NotFound.to_string()),
                legacy_output_keys: Vec::new(),
                state,
                selection: Default::default(),
            },
            None,
        )
    };

    sp.set_message("Probing: tools");
    let git_available = cfgd_core::command_available("git");

    let config_dir = config_dir(cli);
    let age_key_override = loaded_cfg
        .and_then(|c| c.spec.secrets.as_ref())
        .and_then(|s| s.sops.as_ref())
        .and_then(|s| s.age_key.as_ref());

    let health = secrets::check_secrets_health(&config_dir, age_key_override.map(|p| p.as_path()));

    // Resolved ONCE and read by both the package report below and the module
    // list further down: `doctor` asked the same question twice, and a profile
    // resolution walks the inheritance chain off disk each time.
    let local_profile = loaded_cfg.and_then(|_| {
        let profiles_dir = profiles_dir(cli);
        run.config_unannounced().ok()?;
        let profile_name = run.selection().ok()?.name.as_deref()?;
        config::resolve_profile(profile_name, &profiles_dir).ok()
    });
    // `apply` reconciles the profile its sources compose into, so the packages
    // and modules judged below are that profile's.
    let composition = loaded_cfg
        .zip(local_profile.as_ref())
        .filter(|(cfg, _)| !cfg.spec.sources.is_empty())
        .map(|(cfg, local)| {
            let mode = composition::ConstraintMode::Report;
            super::helpers::compose_from_cache(run, cfg, local, mode)
                .map(|composed| super::helpers::judged(run, composed))
        });
    let source_composition = composition.as_ref().map(|composed| match composed {
        Ok(c) => DoctorSourceComposition {
            error: None,
            constraint_violations: c
                .constraint_violations
                .iter()
                .map(SourceConstraintViolation::from)
                .collect(),
        },
        Err(e) => DoctorSourceComposition {
            error: Some(cfgd_core::output::collapse_to_subject_line(e)),
            constraint_violations: Vec::new(),
        },
    });
    let composed = composition.and_then(Result::ok);
    let doctor_profile = composed
        .as_ref()
        .map(|c| &c.resolved)
        .or(local_profile.as_ref());
    let source_module_roots = composed
        .as_ref()
        .map_or(&[][..], |c| c.source_module_roots.as_slice());

    let resolved_packages = doctor_profile.map(|resolved| {
        let mut packages = resolved.merged.packages.clone();
        // A throwaway claim set: `doctor` reports what is declared and records
        // no row, so nothing reads the layer a manifest package arrived on.
        let mut manifest_sources = cfgd_core::config::LayerSources::default();
        if let Err(e) = run.resolve_manifest_packages(&mut packages, &mut manifest_sources) {
            // Manifest resolution failed (missing referenced file, unreadable
            // dir, parse error). Surface so the user knows the package report
            // below is computed from a partial set.
            printer
                .status(Role::Warn, "Manifest resolution failed")
                .qualifier(cfgd_core::output::collapse_to_subject_line(&e))
                .detail("package report may be incomplete");
        }
        packages
    });

    let registry = if let Some(ref pkgs) = resolved_packages {
        build_registry_with_profile(pkgs)
    } else {
        // file-strategy-ok: doctor checks tools and compares no file
        build_registry()
    };
    sp.set_message("Probing: package managers");
    let all_managers = registry.package_managers();

    let declared_managers: Vec<String> = if let Some(ref pkgs) = resolved_packages {
        let mut declared = Vec::new();
        if let Some(ref brew) = pkgs.brew
            && (!brew.formulae.is_empty() || !brew.taps.is_empty() || !brew.casks.is_empty())
        {
            declared.push("brew".to_string());
        }
        if let Some(ref apt) = pkgs.apt
            && !apt.packages.is_empty()
        {
            declared.push("apt".to_string());
        }
        if let Some(ref cargo) = pkgs.cargo
            && !cargo.packages.is_empty()
        {
            declared.push("cargo".to_string());
        }
        if let Some(ref npm) = pkgs.npm
            && !npm.global.is_empty()
        {
            declared.push("npm".to_string());
        }
        for (name, _) in pkgs.non_empty_simple_lists() {
            declared.push(name.to_string());
        }
        if let Some(ref snap) = pkgs.snap
            && !snap.packages.is_empty()
        {
            declared.push("snap".to_string());
        }
        if let Some(ref flatpak) = pkgs.flatpak
            && !flatpak.packages.is_empty()
        {
            declared.push("flatpak".to_string());
        }
        for custom in &pkgs.custom {
            if !custom.packages.is_empty() {
                declared.push(custom.name.clone());
            }
            if custom.name.contains('.') {
                printer
                    .status(
                        Role::Warn,
                        format!(
                            "Custom manager '{}' contains '.' in its name: source-delivered packages under it cannot carry decisions (the decision path grammar splits on '.') and are withheld from every run",
                            custom.name
                        ),
                    )
                    .detail("rename it to be asked about them");
            }
        }
        declared
    } else {
        Vec::new()
    };

    let module_list: Vec<String> = doctor_profile
        .map(|r| r.merged.modules.clone())
        .unwrap_or_default();

    // The cache root `apply` resolves before it opens anything, through the
    // same resolver; a refusal here is the one `apply` would stop on.
    let cache_root = module_cache_dir(cli);
    let cache_dir = match &cache_root {
        Ok(_) => DoctorRootCheck::accessible(),
        Err(e) => DoctorRootCheck::unavailable(e.to_string()),
    };
    sp.set_message("Probing: modules");
    // Each module is loaded by itself, so one that is invalid fails its own row
    // and no other.
    let loaded_modules = load_listed_modules(
        &module_list,
        &config_dir,
        &cache_root,
        source_module_roots,
        printer,
    );

    // Per-module prerequisite detail: resolve each declared package to the
    // manager that would deliver it, so the row below can state whether that
    // manager is on this host. `doctor` checks prerequisites, so it never asks
    // whether the package itself is installed.
    //
    // Deliberately the config-FREE registry, and the one place in the run that
    // wants a second one: the package report above builds a config-aware
    // registry from the resolved profile, which registers the profile's
    // `packages.custom` managers. A MODULE cannot reach those — it resolves
    // against the managers it declares — so resolving the module report through
    // the profile's registry would report a module package as resolvable by a
    // manager the module cannot use.
    let modules_registry = run.base_registry();
    let mgr_map = modules_registry.manager_map();
    let platform = Platform::current();
    sp.set_message("Probing: state store");
    let (state_store, state) = probe_state_store(cli.state_dir.as_deref(), cli.scope());
    let recorded = super::run_context::RecordNothing(state.as_ref());
    let doctor_cx = state_store
        .accessible
        .then(|| run.package_context_over(&recorded));

    let (module_checks, module_routes) = build_module_routes(
        &module_list,
        &loaded_modules,
        &mgr_map,
        platform,
        doctor_cx.as_ref(),
    );

    // Deduplicate brew-tap / brew-cask under the parent brew manager so the
    // human + structured output shows brew once.
    let mut manager_checks: Vec<DoctorManagerCheck> = Vec::new();
    {
        let mut seen = std::collections::HashSet::new();
        for mgr in all_managers.iter() {
            let name = mgr.name();
            if name == "brew-tap" || name == "brew-cask" {
                continue;
            }
            if !seen.insert(name.to_string()) {
                continue;
            }
            // The one site that needs the plan itself rather than the question
            // `PackageManagerExt::can_bootstrap` answers — it reports the method
            // beside the flag, so asking the manager twice would re-derive a plan
            // already in hand.
            let plan = mgr.bootstrap_plan();
            let can_bootstrap = plan.is_some();
            let bootstrap_method = plan.map(|p| p.method);
            manager_checks.push(DoctorManagerCheck {
                name: name.to_string(),
                available: mgr.is_available(),
                declared: declared_managers.iter().any(|d| d == name),
                can_bootstrap,
                bootstrap_method,
                used_by_modules: module_routes.get(name).map_or(0, |m| m.len()),
            });
        }
    }

    let configurator_checks: Vec<DoctorConfiguratorCheck> = registry
        .available_system_configurators()
        .iter()
        .map(|c| DoctorConfiguratorCheck {
            name: c.name().to_string(),
            available: true,
        })
        .collect();

    // Probe the store this run's `--state-dir`/`--scope` would open: a
    // `--scope system` doctor reporting the user store accessible would be
    // diagnosing a store the run never uses. Opened directly, without the
    // run's context, because `RunContext::state` refuses first on a cache that
    // does not resolve, and that failure belongs to the Cache row alone.

    // The question `apply` asks before it opens anything, over the same
    // source-composed profile and module closure, so the verdict fails exactly
    // when `apply` would refuse for want of a home.
    // home-optional-ok: the row's own question is whether a home resolves
    let home_resolved = cfgd_core::home_dir().is_ok();
    let refusal = loaded_cfg
        .zip(local_profile.as_ref())
        .and_then(|(cfg, resolved)| {
            super::helpers::unresolved_home_before_run(
                run,
                cfg,
                resolved,
                &[],
                false,
                state.as_ref(),
            )
        });
    let age_key_blocks_run = matches!(
        &refusal,
        Some(cfgd_core::errors::ConfigError::PathHomeUnresolved { role, .. })
            if *role == secrets::AGE_KEY_ROLE
    );
    let home = DoctorHomeCheck {
        resolved: home_resolved,
        refusal: refusal.map(|e| e.to_string()),
    };

    sp.set_message("Probing: profiles");
    let profiles_dir_path = profiles_dir(cli);
    // One ambiguity-tolerant walk feeds both the System count and the
    // per-profile layout checks, so the two can never disagree on what counts
    // as a profile (canonical bundles included, payload dirs excluded).
    let profiles_scan = cfgd_core::config::scan_profiles_tolerant(&profiles_dir_path);
    let profiles_dir_extra = DoctorProfilesDir {
        // absolute-path-ok: the payload field; the rows rendering it fold their own copy
        path: profiles_dir_path.display_posix(),
        exists: profiles_dir_path.exists(),
        profile_count: profiles_scan.as_ref().map(Vec::len).unwrap_or(0),
        error: profiles_scan.as_ref().err().map(|e| e.to_string()),
    };

    let config_sources: Vec<DoctorConfigSource> = if let Some(cfg) = loaded_cfg
        && !cfg.spec.sources.is_empty()
    {
        // home-optional-ok: a display cell; the Cache row reports why the root does not resolve
        let cache_dir = source_cache_dir(cli).ok();
        cfg.spec
            .sources
            .iter()
            .map(|source| {
                let cached_path = cache_dir.as_ref().and_then(|cd| {
                    let p = cd.join(&source.name);
                    if p.exists() {
                        // long-line-ok: a hatch is read off its own line, so it cannot wrap
                        // absolute-path-ok: the payload field; the row rendering it folds its own copy
                        Some(p.display_posix())
                    } else {
                        None
                    }
                });
                DoctorConfigSource {
                    name: source.name.clone(),
                    cached_path,
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    let profile_layouts: Vec<DoctorProfileLayoutCheck> = match &profiles_scan {
        Ok(entries) => entries
            .iter()
            .map(|entry| match entry {
                cfgd_core::config::ProfileScanEntry::Found(found) => DoctorProfileLayoutCheck {
                    name: found.name.clone(),
                    legacy: found.form == cfgd_core::config::ProfileForm::LegacyFlat,
                    path: Some(cfgd_core::to_posix_string(&found.path)),
                    error: None,
                },
                cfgd_core::config::ProfileScanEntry::Ambiguous { name, error, .. } => {
                    DoctorProfileLayoutCheck {
                        name: name.clone(),
                        legacy: true,
                        path: None,
                        error: Some(error.to_string()),
                    }
                }
            })
            .collect(),
        // An unreadable profiles dir is a hard failure, not "no profiles" —
        // surface it as a failing check so it flips the doctor verdict.
        Err(e) => vec![DoctorProfileLayoutCheck {
            name: cfgd_core::to_posix_string(&profiles_dir_path),
            legacy: false,
            path: None,
            error: Some(e.to_string()),
        }],
    };

    let output = DoctorOutput {
        config: config_check,
        git: git_available,
        secrets: DoctorSecretsCheck {
            sops_available: health.sops_available,
            sops_version: health.sops_version.clone(),
            age_key_exists: health.age_key_exists,
            age_key_path: health.age_key_path.as_ref().map(cfgd_core::to_posix_string),
            age_key_error: health.age_key_error.clone(),
            age_key_blocks_run,
            sops_config_exists: health.sops_config_exists,
            sops_config_path: health
                .sops_config_path
                .as_ref()
                .map(cfgd_core::to_posix_string),
            providers: health
                .providers
                .iter()
                .map(|(n, a)| DoctorProviderCheck {
                    name: n.clone(),
                    available: *a,
                })
                .collect(),
        },
        package_managers: manager_checks,
        modules: module_checks,
        system_configurators: configurator_checks,
        profiles: profile_layouts,
        state_store,
        cache_dir,
        home,
        source_composition,
    };

    let extras = DoctorExtras {
        profiles_dir: Some(profiles_dir_extra),
        config_sources,
        update_optout: cfgd_core::upgrade::update_optout_var(),
    };

    Ok((output, extras))
}

/// Build the doctor `Doc` from a collected payload + display-only extras. Used
/// by the live command and by snapshot tests under
/// `tests/output_snapshots/doctor/`.
// no-next-step: `doctor` is the diagnosis; every failing row below carries its own fix in its
// detail
pub fn build_doctor_doc(output: &DoctorOutput, extras: &DoctorExtras) -> Doc {
    let mut doc = Doc::new().heading("Doctor");

    doc = doc.section("Config", |s| build_config_section(s, &output.config));
    doc = doc.section("Tools", |s| build_tools_section(s, output.git));
    doc = doc.section("Secrets", |s| build_secrets_section(s, &output.secrets));
    doc = doc.section_if_nonempty(
        "Package Managers",
        &output.package_managers,
        build_managers_section,
    );
    doc = doc.section_if_nonempty("Modules", &output.modules, build_modules_section);
    doc = doc.section_if_nonempty("Profiles", &output.profiles, build_profiles_section);
    // `Installation`, never `System`: `diff` and `status` reserve a `System`
    // section for system-configurator drift, and these rows check none of it —
    // they are cfgd's own state store, profiles directory and update behaviour
    // on this machine. `Environment` is spoken for too; it reads as the `spec.env`
    // surface, which doctor equally does not check.
    doc = doc.section("Installation", |s| {
        build_installation_section(s, output, extras)
    });
    if !extras.config_sources.is_empty() || output.source_composition.is_some() {
        doc = doc.section(super::source::list::SOURCES_SECTION, |s| {
            build_sources_section(
                s,
                &extras.config_sources,
                output.source_composition.as_ref(),
            )
        });
    }

    if all_passed(output) {
        doc = doc.status(Role::Ok, "Passed every check");
    } else {
        doc = doc.status_with(Role::Fail, "Some checks failed", |f| f.detail("see above"));
    }

    doc.with_data(output)
}

// no-next-step: the row's detail names the file to fix
fn build_config_section(s: SectionBuilder, cfg: &DoctorConfigCheck) -> SectionBuilder {
    match cfg.state {
        DoctorConfigState::Valid => {
            // name-row-ok: an inventory row naming what was checked
            let mut s = s.status_with(Role::Ok, "Config file", |f| {
                f.qualifier(format!(
                    "{} (valid)",
                    cfgd_core::fold_home_in_text(&cfg.path)
                ))
            });
            let mut pairs: Vec<(String, String)> = Vec::new();
            if let Some(name) = cfg.name.as_deref() {
                pairs.push(("Name".into(), name.into()));
            }
            pairs.push((
                "Profile".into(),
                cfg.profile
                    .as_deref()
                    .unwrap_or(super::NO_PROFILE_LABEL)
                    .into(),
            ));
            // facts-block-ok: the block closes this arm's section; the rows
            // below belong to the match's other arms
            s = s.kv_rows(
                pairs
                    .into_iter()
                    .map(|(k, v)| cfgd_core::output::KvPair::new(k, v))
                    .chain(cfg.selection.row.clone())
                    .chain(cfg.selection.machine_id.map(|_| {
                        cfgd_core::output::KvPair::new(
                            "Host Binding",
                            cfg.selection
                                .host_binding
                                .as_deref()
                                .unwrap_or(super::NO_PROFILE_LABEL),
                        )
                    }))
                    .chain(
                        cfg.selection
                            .machine_id
                            .map(|id| cfgd_core::output::KvPair::new("Machine ID", id)),
                    ),
            );
            if cfg.selection.machine_id == Some("differs")
                && let Some(entry) = cfg.selection.host_binding.as_deref()
            {
                s = s.status_with(
                    Role::Warn,
                    // name-row-ok: the row names the binding and reports no outcome
                    format!("hostProfiles.{entry}"),
                    |sf| {
                        sf.qualifier("bound under another machine ID")
                            .detail(format!(
                                "run `cfgd host bind {entry}` if this machine is meant to run it"
                            ))
                    },
                );
            }
            for missing in &cfg.selection.missing_host_profiles {
                s = s.status_with(
                    Role::Warn,
                    // name-row-ok: the row names the entry and reports no outcome
                    format!("hostProfiles.{}", missing.entry),
                    |sf| {
                        sf.qualifier(format!("profile `{}` does not exist", missing.profile))
                            .detail(format!("run `cfgd profile create {}`", missing.profile))
                    },
                );
            }
            for old in &cfg.legacy_output_keys {
                let new = cfgd_core::config::LEGACY_OUTPUT_KEYS
                    .iter()
                    .find(|(legacy, _)| legacy == old)
                    .map(|(_, new)| *new)
                    .unwrap_or(old.as_str());
                // name-row-ok: the row names the key and reports no outcome
                s = s.status_with(Role::Warn, old.clone(), |sf| {
                    sf.qualifier(format!("moved to {new}")).detail(format!(
                        "run `cfgd config set {} <value>`",
                        new.trim_start_matches("spec.")
                    ))
                });
            }
            s
        }
        DoctorConfigState::MissingAtDefault => s.status_with(Role::Warn, "Config file", |sf| {
            sf.qualifier(cfgd_core::fold_home_in_text(&cfg.path))
                .detail(format!(
                    "{}; run `cfgd init` to create one",
                    cfgd_core::Absence::NotFound
                ))
        }),
        DoctorConfigState::MissingAtExplicit => s.status_with(Role::Fail, "Config file", |sf| {
            sf.qualifier(cfgd_core::fold_home_in_text(&cfg.path))
                .detail(format!(
                    "{}; the given --config/--config-dir/CFGD_CONFIG path does not exist",
                    cfgd_core::Absence::NotFound
                ))
        }),
        DoctorConfigState::Invalid => s.status_with(Role::Fail, "Config file", |f| {
            f.qualifier(cfgd_core::fold_home_in_text(&cfg.path))
                .detail(cfg.error.as_deref().unwrap_or("invalid").to_string())
        }),
    }
}

// no-next-step: the row's detail names the command that installs the tool
fn build_tools_section(s: SectionBuilder, git_available: bool) -> SectionBuilder {
    if git_available {
        // name-row-ok: the row names the executable and reports no outcome
        s.status_with(Role::Ok, "git", |f| f.qualifier("found"))
    } else {
        // name-row-ok: the row names the executable and reports no outcome
        s.status_with(Role::Fail, "git", |f| {
            f.qualifier(cfgd_core::Absence::NotFound.as_str())
                .detail(MSG_RUN_DOCTOR_FIX)
        })
    }
}

/// What a row naming a missing tool says to do about it.
///
/// One sentence for every such row, because the answer is the same whichever
/// tool is missing: cfgd installs it through the manager this host already has.
const MSG_RUN_DOCTOR_FIX: &str = "run `cfgd doctor --fix` to install it";

fn build_secrets_section(mut s: SectionBuilder, secrets: &DoctorSecretsCheck) -> SectionBuilder {
    s = if secrets.sops_available {
        let version_str = secrets.sops_version.as_deref().unwrap_or("unknown version");
        // name-row-ok: the row names the executable and reports no outcome
        s.status_with(Role::Ok, "sops", |f| {
            f.qualifier(format!("found ({})", version_str))
        })
    } else {
        // name-row-ok: the row names the executable and reports no outcome
        s.status_with(Role::Warn, "sops", |f| {
            f.qualifier(cfgd_core::Absence::NotFound.as_str())
                .detail(format!("required for secrets; {MSG_RUN_DOCTOR_FIX}"))
        })
    };

    s = match (secrets.age_key_exists, secrets.age_key_path.as_deref()) {
        // name-row-ok: the row names the key file and reports no outcome
        (true, Some(path)) => s.status_with(Role::Ok, "age key", |f| {
            f.qualifier(cfgd_core::fold_home_in_text(path))
        }),
        // name-row-ok: the row names the key file and reports no outcome
        (false, Some(path)) => s.status_with(Role::Warn, "age key", |f| {
            f.qualifier(cfgd_core::fold_home_in_text(path))
                .detail(format!(
                    "{}; run `cfgd init` to generate",
                    cfgd_core::Absence::NotFound
                ))
        }),
        // A run that decrypts with the key refuses without it; one that does
        // not still reads the key the moment a secret is declared.
        (_, None) => match secrets.age_key_error.as_deref() {
            Some(error) => {
                let role = if secrets.age_key_blocks_run {
                    Role::Fail
                } else {
                    Role::Warn
                };
                // name-row-ok: the row names the key file and reports no outcome
                s.status_with(role, "age key", |f| {
                    f.qualifier("no location").detail(error)
                })
            }
            None => s,
        },
    };

    s = match (
        secrets.sops_config_exists,
        secrets.sops_config_path.as_deref(),
    ) {
        (true, Some(path)) => {
            // name-row-ok: an inventory row naming what was checked
            s.status_with(Role::Ok, ".sops.yaml", |f| {
                f.qualifier(cfgd_core::fold_home_in_text(path))
            })
        }
        // name-row-ok: an inventory row naming what was checked
        (true, None) => s.status_with(Role::Ok, ".sops.yaml", |f| f.qualifier("present")),
        (false, _) => s.status_with(Role::Warn, ".sops.yaml", |f| {
            f.qualifier(cfgd_core::Absence::NotFound.as_str())
                .detail("will be generated on `cfgd init`")
        }),
    };

    for provider in &secrets.providers {
        s = if provider.available {
            // name-row-ok: an inventory row naming the provider
            s.status_with(Role::Ok, format!("Provider {}", provider.name), |f| {
                f.qualifier("available")
            })
        } else {
            s.status_with(Role::Info, format!("Provider {}", provider.name), |f| {
                // presence-row-ok: a secret backend is a TOOL this host either
                // has or does not, the same question as `git` above — not
                // whether a declared package the config manages reached the
                // machine.
                f.qualifier(format!("{} (optional)", cfgd_core::Absence::NotInstalled))
            })
        };
    }
    s
}

// no-next-step: the row's detail names what the manager reported
fn build_managers_section(s: SectionBuilder, managers: &[DoctorManagerCheck]) -> SectionBuilder {
    managers.iter().fold(s, |s, m| {
        if m.declared {
            if m.available {
                s.status_with(Role::Ok, m.name.clone(), |sf| {
                    sf.qualifier("available (declared in config)")
                })
            } else if m.can_bootstrap {
                let detail = match m.bootstrap_method.as_deref() {
                    Some(method) => format!("can auto-bootstrap via {}", method),
                    None => "can auto-bootstrap".into(),
                };
                s.status_with(Role::Warn, m.name.clone(), |sf| {
                    sf.qualifier(cfgd_core::Absence::NotFound.as_str())
                        .detail(detail)
                })
            } else {
                s.status_with(Role::Fail, m.name.clone(), |sf| {
                    sf.qualifier(cfgd_core::Absence::NotFound.as_str())
                        .detail("declared in config but not available")
                })
            }
        } else if m.available {
            let note = if m.used_by_modules == 0 {
                "available (not used)".to_string()
            } else {
                format!(
                    "available (used by {})",
                    cfgd_core::pluralize(m.used_by_modules, "module")
                )
            };
            s.status_with(Role::Info, m.name.clone(), |sf| sf.qualifier(note))
        } else {
            s
        }
    })
}

// no-next-step: the row's detail names the manager the module's packages need
fn build_modules_section(s: SectionBuilder, modules: &[DoctorModuleCheck]) -> SectionBuilder {
    modules.iter().fold(s, |s, m| {
        if !m.valid {
            let detail = cfgd_core::output::collapse_to_subject_line(
                m.error.as_deref().unwrap_or("invalid"),
            );
            return s.status_with(Role::Fail, m.name.clone(), |sf| sf.detail(detail));
        }
        if m.managers.is_empty() && m.unresolved.is_empty() && m.held.is_empty() {
            return s.status(Role::Ok, m.name.clone());
        }
        let mut shortfalls: Vec<String> = m
            .managers
            .iter()
            .filter(|r| !r.available)
            .map(|r| {
                format!(
                    "{} missing ({} {} to it)",
                    r.name,
                    cfgd_core::pluralize(r.package_count, "package"),
                    cfgd_core::agreeing_verb(r.package_count, "route")
                )
            })
            .collect();
        shortfalls.extend(m.unresolved.iter().cloned());
        // Every clause of the module in one detail, satisfied facts first: a
        // manager its packages route to, a manager that IS one of them, then
        // whatever falls short. A shortfall used to take the satisfied halves
        // away with it, so a module with one missing manager stopped saying
        // what the rest of it had. Joined at the producer, because a held
        // clause carries a comma of its own and the separator between members
        // must not read as punctuation inside one.
        let names: Vec<&str> = m
            .managers
            .iter()
            .filter(|r| r.available)
            .map(|r| r.name.as_str())
            .collect();
        let mut clauses = Vec::with_capacity(1 + m.held.len() + shortfalls.len());
        if !names.is_empty() {
            clauses.push(format!("{} available", names.join(", ")));
        }
        clauses.extend(m.held.iter().cloned());
        let role = if shortfalls.is_empty() {
            Role::Ok
        } else {
            Role::Fail
        };
        clauses.append(&mut shortfalls);
        let detail = cfgd_core::join_clauses(&clauses);
        s.status_with(role, m.name.clone(), |sf| sf.detail(detail))
    })
}

// no-next-step: the row's detail names the migrate command for a legacy profile
fn build_profiles_section(
    s: SectionBuilder,
    profiles: &[DoctorProfileLayoutCheck],
) -> SectionBuilder {
    if profiles.iter().all(|p| !p.legacy && p.error.is_none()) {
        // verdict-row-ok: a layout verdict on what cfgd found
        return s.status(Role::Ok, "All profiles use the canonical bundle layout");
    }
    profiles.iter().fold(s, |s, p| {
        if let Some(err) = p.error.as_deref() {
            // Ambiguous / unscannable profiles are hard-broken (every load of
            // them errors), unlike the supported legacy form — Fail, not Warn.
            s.status(Role::Fail, cfgd_core::output::collapse_to_subject_line(err))
        } else if p.legacy {
            // name-row-ok: the row names the profile and reports no outcome
            s.status_with(Role::Warn, format!("profile '{}'", p.name), |sf| {
                sf.qualifier("uses the legacy flat layout")
                    .detail(format!("run `cfgd profile migrate {}`", p.name))
            })
        } else {
            s.status(Role::Ok, p.name.clone())
        }
    })
}

/// The state store `apply` would open, checked without creating or migrating
/// it: doctor is a diagnostic, and a fresh machine has no store until the first
/// apply writes one.
fn probe_state_store(
    state_over: Option<&Path>,
    scope: cfgd_core::Scope,
) -> (DoctorRootCheck, Option<cfgd_core::state::StateStore>) {
    let dir = match super::helpers::run_state_dir(state_over, scope) {
        Ok(dir) => dir,
        Err(e) => return (DoctorRootCheck::unavailable(e.to_string()), None),
    };
    // `apply` refuses a directory it cannot write before it opens the store.
    if dir.is_dir()
        && let cfgd_core::DirWritable::NotWritable = cfgd_core::probe_dir_writable(&dir)
    {
        let refusal = cfgd_core::errors::CfgdError::from(
            cfgd_core::errors::StateError::DirectoryNotWritable { path: dir },
        );
        return (DoctorRootCheck::unavailable(refusal.to_string()), None);
    }
    let db = dir.join(cfgd_core::state::STATE_DB_FILENAME);
    let store = cfgd_core::state::store_exists(&db).and_then(|found| {
        found
            .then(|| cfgd_core::state::StateStore::open_read_only(&db))
            .transpose()
    });
    match store {
        Ok(None) => (DoctorRootCheck::not_created(), None),
        Ok(Some(store)) => (DoctorRootCheck::accessible(), Some(store)),
        Err(e) => (DoctorRootCheck::unavailable(e.to_string()), None),
    }
}

// no-next-step: the row's detail names the directory cfgd could not use
fn build_installation_section(
    s: SectionBuilder,
    output: &DoctorOutput,
    extras: &DoctorExtras,
) -> SectionBuilder {
    let root_row = |s: SectionBuilder, label: &str, check: &DoctorRootCheck| {
        if check.created == Some(false) {
            // name-row-ok: an inventory row naming what was checked
            s.status_with(Role::Ok, format!("{label}: not created yet"), |sf| {
                sf.detail("`cfgd apply` creates it")
            })
        } else if check.accessible {
            // name-row-ok: an inventory row naming what was checked
            s.status(Role::Ok, format!("{label}: accessible"))
        } else {
            let detail = check
                .message
                .clone()
                .unwrap_or_else(|| "unavailable".into());
            s.status_with(Role::Fail, format!("{label}: unavailable"), |sf| {
                sf.detail(detail)
            })
        }
    };
    let s = root_row(s, "State store", &output.state_store);
    let s = root_row(s, "Cache directory", &output.cache_dir);
    let mut s = match (output.home.resolved, output.home.refusal.as_deref()) {
        // name-row-ok: an inventory row naming what was checked
        (true, _) => s.status(Role::Ok, "Home directory: found"),
        (false, Some(refusal)) => s.status_with(Role::Fail, "Home directory: unset", |sf| {
            sf.detail(refusal.to_string())
        }),
        (false, None) => s.status_with(Role::Info, "Home directory: unset", |sf| {
            sf.detail("nothing declared writes under it")
        }),
    };
    if let Some(pd) = extras.profiles_dir.as_ref() {
        s = if let Some(err) = pd.error.as_deref() {
            s.status_with(Role::Fail, "Profiles directory", |sf| {
                sf.qualifier(cfgd_core::fold_home_in_text(&pd.path))
                    .detail(cfgd_core::output::collapse_to_subject_line(err))
            })
        } else if pd.exists {
            // name-row-ok: an inventory row naming what was checked
            s.status_with(Role::Ok, "Profiles directory", |sf| {
                sf.qualifier(format!(
                    "{} ({})",
                    cfgd_core::fold_home_in_text(&pd.path),
                    cfgd_core::pluralize(pd.profile_count, "profile")
                ))
            })
        } else {
            s.status_with(
                Role::Warn,
                format!("Profiles directory {}", cfgd_core::Absence::NotFound),
                |sf| sf.qualifier(cfgd_core::fold_home_in_text(&pd.path)),
            )
        };
    }
    if let Some(var) = extras.update_optout {
        s = s.status_with(Role::Info, "Automatic update check", |sf| {
            sf.qualifier(format!("suppressed by {var}"))
        });
    }
    s
}

fn build_sources_section(
    s: SectionBuilder,
    sources: &[DoctorConfigSource],
    composition: Option<&DoctorSourceComposition>,
) -> SectionBuilder {
    let mut s = sources
        .iter()
        .fold(s, |s, source| match source.cached_path.as_deref() {
            Some(path) => s.status_with(Role::Ok, source.name.clone(), |f| {
                f.qualifier(format!("cached at {}", cfgd_core::fold_home_in_text(path)))
            }),
            None => s.status_with(Role::Warn, source.name.clone(), |f| {
                f.qualifier("not cached (run `cfgd source update`)")
            }),
        });
    let Some(composition) = composition else {
        return s;
    };
    if let Some(error) = &composition.error {
        // no-next-step: the row carries the composer's own refusal, which names what to change
        s = s.status_with(Role::Fail, "Source composition failed", |f| {
            f.qualifier(cfgd_core::fold_home_in_text(error))
                .detail("the report covers the local profile alone")
        });
    }
    composition.constraint_violations.iter().fold(s, |s, v| {
        s.status_with(
            // no-next-step: the detail names the settings that lift the violation
            Role::Fail,
            super::helpers::constraint_violation_title(&v.source),
            |f| f.detail(cfgd_core::fold_home_in_text(&v.detail)),
        )
    })
}

fn all_passed(output: &DoctorOutput) -> bool {
    config_ok(&output.config)
        && output.git
        && output
            .package_managers
            .iter()
            .all(|m| !m.declared || m.available || m.can_bootstrap)
        && output.modules.iter().all(|m| {
            m.valid
                && m.unresolved.is_empty()
                && m.managers.iter().all(|r| r.available)
        })
        // Legacy layout is a Warn (supported); only errored profile checks
        // (ambiguous forms, unscannable dir) fail the verdict.
        && output.profiles.iter().all(|p| p.error.is_none())
        // `apply` resolves these same roots before it writes anything, so a
        // root that does not resolve is a run that cannot start, and a missing
        // home is one only when the desired state writes under it.
        && output.state_store.accessible
        && output.cache_dir.accessible
        && output.home.refusal.is_none()
        // `apply` composes under the same constraints and stops on the first.
        && output
            .source_composition
            .as_ref()
            .is_none_or(|c| c.error.is_none() && c.constraint_violations.is_empty())
}

/// A config missing at the DEFAULT path is a fresh-machine state (rendered as
/// a Warn), not a failure. A config missing at an explicitly-given path, or a
/// present-but-unparseable one, fails the verdict. Mirrors the classification
/// in `build_config_section`.
fn config_ok(cfg: &DoctorConfigCheck) -> bool {
    matches!(
        cfg.state,
        DoctorConfigState::Valid | DoctorConfigState::MissingAtDefault
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Under `spec.hostProfiles` doctor names the entry this machine is bound
    /// to and whether the binding was recorded on this machine's ID; a config
    /// declaring none reports neither.
    #[test]
    #[serial_test::serial]
    fn doctor_reports_the_host_binding_and_whether_its_machine_id_matches() {
        use crate::cli::HermeticParse;
        let _id = cfgd_core::test_helpers::EnvVarGuard::set(
            cfgd_core::CFGD_MACHINE_ID_ENV,
            "0123456789abcdef0123456789abcdef",
        );
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("cfgd.yaml");
        let state = dir.path().join("state");
        std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
        std::fs::write(
            dir.path().join("profiles/work.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: work\nspec: {}\n",
        )
        .unwrap();
        let selection_for = |doc: &str| {
            std::fs::write(&config, doc).unwrap();
            let cli = crate::cli::Cli::try_parse_hermetic([
                "cfgd",
                "--config",
                config.to_str().unwrap(),
                "--state-dir",
                state.to_str().unwrap(),
                "doctor",
            ])
            .unwrap();
            let printer = cfgd_core::test_helpers::test_printer();
            crate::cli::RunContext::for_test(&cli, &printer, |run| {
                let cfg = run.config()?.clone();
                anyhow::Ok(doctor_profile_selection(run, &cfg))
            })
            .unwrap()
        };
        let declaring = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: work\n  hostProfiles:\n    laptop: work\n";

        let unbound = selection_for(declaring);
        assert_eq!(unbound.host_binding, None);
        assert_eq!(unbound.machine_id, Some("unbound"));

        std::fs::create_dir_all(&state).unwrap();
        cfgd_core::state::StateStore::open_in_dir(&state)
            .unwrap()
            .set_host_binding(&config, Some("laptop"), Some("recorded-elsewhere"))
            .unwrap();
        let elsewhere = selection_for(declaring);
        assert_eq!(elsewhere.host_binding.as_deref(), Some("laptop"));
        assert_eq!(elsewhere.machine_id, Some("differs"));

        cfgd_core::state::StateStore::open_in_dir(&state)
            .unwrap()
            .set_host_binding(
                &config,
                Some("laptop"),
                cfgd_core::machine_fingerprint().as_deref(),
            )
            .unwrap();
        assert_eq!(selection_for(declaring).machine_id, Some("match"));

        let plain = selection_for(
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: work\n",
        );
        assert_eq!(plain.host_binding, None);
        assert_eq!(plain.machine_id, None);
    }

    fn loaded(name: &str, packages: &[&str]) -> cfgd_core::modules::LoadedModule {
        let yaml = format!(
            "packages:\n{}",
            packages
                .iter()
                .map(|p| format!("  - name: {p}\n"))
                .collect::<String>()
        );
        cfgd_core::modules::LoadedModule {
            name: name.to_string(),
            spec: serde_yaml::from_str(&yaml).expect("a module spec of declared packages"),
            dir: std::path::PathBuf::from("/nonexistent"),
            version: None,
            origin: None,
        }
    }

    /// A module whose declared package IS a manager this host holds, with the
    /// floor that manager's own binary answers.
    fn holding_a_manager(
        name: &str,
        package: &str,
        floor: &str,
    ) -> cfgd_core::modules::LoadedModule {
        let yaml = format!(
            "packages:\n  - name: {package}\n    minVersion: \"{floor}\"\n    prefer: [{package}]\n"
        );
        cfgd_core::modules::LoadedModule {
            name: name.to_string(),
            spec: serde_yaml::from_str(&yaml).expect("a module spec of declared packages"),
            dir: std::path::PathBuf::from("/nonexistent"),
            version: None,
            origin: None,
        }
    }

    /// The row reads the ONE composer whatever the floor answer is, and a
    /// manager below its floor is something to fix: the clause goes where every
    /// other shortfall goes, so the module's verdict fails on it and the row
    /// claims no satisfied fact nobody measured.
    #[test]
    fn a_held_manager_below_its_floor_is_a_shortfall_on_the_doctor_row() {
        let cargo = cfgd_core::test_helpers::MockPackageManager::new("cargo")
            .offering("cargo", "1.75")
            .reporting_version("1.80");
        let mgr_map: std::collections::HashMap<String, &dyn cfgd_core::providers::PackageManager> =
            std::collections::HashMap::from([(
                "cargo".to_string(),
                &cargo as &dyn cfgd_core::providers::PackageManager,
            )]);
        let all_modules = std::collections::HashMap::from([(
            "rust".to_string(),
            Ok(holding_a_manager("rust", "cargo", "1.85")),
        )]);

        let (checks, _routes) = build_module_routes(
            &["rust".to_string()],
            &all_modules,
            &mgr_map,
            Platform::current(),
            None,
        );
        let expected = cfgd_core::modules::HeldManager {
            aliases: Vec::new(),
            package: "cargo".into(),
            module: "rust".into(),
            floor: "1.85".into(),
            judgment: cfgd_core::modules::FloorJudgment::Short {
                version: "1.80".into(),
            },
        }
        .clause(Some(&cargo));
        assert_eq!(checks[0].unresolved, vec![expected]);
        assert!(
            checks[0].held.is_empty(),
            "a floor nothing meets is no satisfied fact: {:?}",
            checks[0].held
        );
    }

    /// The same row at the floor is the satisfied half: the clause is the same
    /// composer's, and it joins the facts the module states; the list its
    /// verdict fails on stays without it.
    #[test]
    fn a_held_manager_at_its_floor_states_what_is_here_on_the_doctor_row() {
        let cargo = cfgd_core::test_helpers::MockPackageManager::new("cargo")
            .offering("cargo", "1.75")
            .reporting_version("1.90");
        let mgr_map: std::collections::HashMap<String, &dyn cfgd_core::providers::PackageManager> =
            std::collections::HashMap::from([(
                "cargo".to_string(),
                &cargo as &dyn cfgd_core::providers::PackageManager,
            )]);
        let all_modules = std::collections::HashMap::from([(
            "rust".to_string(),
            Ok(holding_a_manager("rust", "cargo", "1.85")),
        )]);

        let (checks, _routes) = build_module_routes(
            &["rust".to_string()],
            &all_modules,
            &mgr_map,
            Platform::current(),
            None,
        );
        let expected = cfgd_core::modules::HeldManager {
            aliases: Vec::new(),
            package: "cargo".into(),
            module: "rust".into(),
            floor: "1.85".into(),
            judgment: cfgd_core::modules::FloorJudgment::Met {
                version: "1.90".into(),
            },
        }
        .clause(Some(&cargo));
        assert_eq!(checks[0].held, vec![expected]);
        assert!(
            checks[0].unresolved.is_empty(),
            "a met floor is nothing to fix: {:?}",
            checks[0].unresolved
        );
    }

    /// Git reports a refused fetch over several lines.
    #[test]
    fn a_module_error_of_several_lines_is_one_row() {
        let failed = DoctorModuleCheck {
            name: "locked".into(),
            valid: false,
            error: Some("clone failed\nfatal: no such remote\nhint: check the URL".into()),
            managers: Vec::new(),
            unresolved: Vec::new(),
            held: Vec::new(),
        };
        let (printer, cap) = Printer::for_test_doc();
        printer.emit(
            cfgd_core::output::Doc::new()
                .section("Modules", |s| build_modules_section(s, &[failed])),
        );
        drop(printer);
        let human = cap.human();
        assert!(
            human.lines().any(|line| line.contains("✗ locked")
                && line.contains("clone failed — fatal: no such remote — hint: check the URL")),
            "{human}"
        );
    }

    /// One question per manager for the whole module walk, however many
    /// packages the modules declare under it.
    ///
    /// The routing map and the per-module rows come out of one pass, so the
    /// Package Managers section can state how many modules route to a manager
    /// without resolving every module package a second time. Resolved twice,
    /// a two-module report asks each manager for its installed listing once
    /// per package instead of once per run.
    #[test]
    #[serial_test::serial(enumeration_memo)]
    fn doctor_resolves_a_two_module_walk_in_one_pass() {
        // The count is a memo-hit claim, so the memo's age ceiling is pinned
        // out of reach — unpinned it rests on the 30s wall clock. The group is
        // the one every other pin of this ceiling joins: two pins alive at
        // once restore each other's saved value, leaving the seam pinned for
        // the rest of the binary with nothing going red where the second pin
        // was written.
        let _ttl = cfgd_core::test_helpers::EnumerationMemoTtlGuard::never_expires();
        let (enumerations, routes, checks) =
            cfgd_core::test_helpers::measured_in_a_stable_generation(|| {
                let apt = cfgd_core::test_helpers::MockPackageManager::new("apt")
                    .with_installed(&["curl", "jq", "fd", "ripgrep"]);
                let counter = apt.enumeration_counter();
                let mgr_map: std::collections::HashMap<
                    String,
                    &dyn cfgd_core::providers::PackageManager,
                > = std::collections::HashMap::from([(
                    "apt".to_string(),
                    &apt as &dyn cfgd_core::providers::PackageManager,
                )]);

                let all_modules = std::collections::HashMap::from([
                    ("tools".to_string(), Ok(loaded("tools", &["curl", "jq"]))),
                    (
                        "search".to_string(),
                        Ok(loaded("search", &["fd", "ripgrep"])),
                    ),
                ]);
                let module_list = vec!["tools".to_string(), "search".to_string()];

                let printer = cfgd_core::test_helpers::test_printer();
                let state = cfgd_core::state::StateStore::open_in_memory()
                    .expect("an in-memory state store");
                let cx = cfgd_core::providers::PackageContext::new(&printer, &state);

                let (checks, routes) = build_module_routes(
                    &module_list,
                    &all_modules,
                    &mgr_map,
                    Platform::current(),
                    Some(&cx),
                );
                (
                    counter.load(std::sync::atomic::Ordering::SeqCst),
                    routes,
                    checks,
                )
            });

        assert_eq!(
            enumerations, 1,
            "four declared packages over two modules must cost one listing"
        );
        assert_eq!(
            routes.get("apt").map(|m| m.len()),
            Some(2),
            "the Package Managers section reads its module count off this map: {routes:?}"
        );
        let counts: Vec<usize> = checks
            .iter()
            .flat_map(|c| c.managers.iter().map(|m| m.package_count))
            .collect();
        assert_eq!(
            counts,
            vec![2, 2],
            "each module row states the packages routing to the manager"
        );
    }
}
