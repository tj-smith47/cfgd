use super::*;
use cfgd_core::PathDisplayExt;
use cfgd_core::config::ModuleLockEntry;
use cfgd_core::output::{Doc, KvPair, Printer, Role, renderer::Table};

/// Per-package display row for `cfgd module show --resolved`. Computed from
/// package resolution so the renderer is pure and snapshot-testable without
/// needing a live `ProviderRegistry` or `Platform`.
///
/// Only the `--resolved` view builds one: the default `module show` renders
/// the module's DECLARED entries, which need no host to read.
#[derive(Debug, serde::Serialize)]
#[serde(tag = "state")]
pub enum PackageDisplay {
    #[serde(rename = "resolved", rename_all = "camelCase")]
    Resolved {
        name: String,
        manager: String,
        resolved_name: String,
        version: Option<String>,
    },
    /// The entry names a manager this host already holds. A resolution like the
    /// one above it, judged against the declared floor by the manager's own
    /// binary with no listing consulted, which is why it is a variant of its
    /// own. `met` is whether that judgment cleared the floor; `clause` words
    /// it either way.
    #[serde(rename = "held", rename_all = "camelCase")]
    Held {
        name: String,
        clause: String,
        met: bool,
        /// The version the manager's own binary reported, `null` where the
        /// judgment could read none. A consumer comparing the two operands
        /// reads them as fields; the clause is the sentence for a person.
        version: Option<String>,
        min_version: String,
    },
    #[serde(rename = "skipped", rename_all = "camelCase")]
    Skipped { name: String, platforms: String },
    #[serde(rename = "unresolved", rename_all = "camelCase")]
    Unresolved { summary: String, error: String },
}

/// A declared value with its own `platforms:` gate named after it, for the two
/// surfaces that list a module's DOCUMENT rather than this host's desired
/// state. Ungated values are returned untouched.
pub(in crate::cli) fn gated_value(
    value: String,
    entry: &impl cfgd_core::platform::PlatformGated,
) -> String {
    match entry.platform_annotation() {
        Some(tags) => format!("{value} ({tags})"),
        None => value,
    }
}

/// `secondary` (pink/magenta) attaches to remote-sourced modules so the
/// upgrade-candidate set is scannable without re-reading the column. The
/// literal value ("remote") still carries the meaning when colors are off.
fn source_role(source: &str) -> Option<Role> {
    (source == "remote").then_some(Role::Secondary)
}

/// The Status cell: the display word and its tint, both from the workspace's
/// one module-state vocabulary. No row here can read `Drifted` or `Unknown` —
/// both come from a finding, and `module list` runs no check: it reports
/// recorded state only. `checked` says whether any check covers the module at
/// all, so a module nothing has ever checked reads `Installed` — this table's
/// own fact, that the module is on the machine — through the LISTING half of
/// the vocabulary, instead of a `Synced` no check earned.
fn status_cell(status: &str, checked: bool) -> (String, Option<Role>) {
    // list-status-ok: this IS the listing's one recorded status column, and the
    // word it renders is the vocabulary's own, derived once.
    let (word, role) = cfgd_core::state::module_listing_display(status, recorded_verdict(checked));
    (word.to_string(), Some(role))
}

/// The verdict a surface that runs NO check of its own reports: `Clean` when
/// something else's check covers the module, [`cfgd_core::state::DriftVerdict::Unchecked`]
/// when nothing does. `Drifted` is unreachable here — these surfaces read no
/// finding rows.
fn recorded_verdict(checked: bool) -> cfgd_core::state::DriftVerdict {
    if checked {
        cfgd_core::state::DriftVerdict::Clean
    } else {
        cfgd_core::state::DriftVerdict::Unchecked
    }
}

/// Build the `cfgd module list` Doc. Caller owns `entries` (constructed from
/// disk + state); this fn is pure.
pub fn build_module_list_doc(entries: &[ModuleListEntry], wide: bool, config_dir: &Path) -> Doc {
    let mut doc = Doc::new().heading("Modules");

    if entries.is_empty() {
        // gated-hint-ok: a listing put nothing on the machine, and the
        // directory is the alternative to the command the same sentence
        // names, so the tutorial withholds no fact about this run.
        doc = doc.status(Role::Info, "No modules found").hint(format!(
            "Create one with `cfgd module create <name>`, or add a directory under {}/modules/",
            config_dir.posix()
        ));
        return doc.with_data(entries);
    }

    let table = if wide {
        let mut t = Table::new([
            "Module", "Active", "Source", "Status", "Packages", "Files", "Deps",
        ]);
        for e in entries {
            t = t.row_styled([
                (e.name.clone(), None),
                (cfgd_core::yes_no(Some(e.active)).to_string(), None),
                (e.source.clone(), source_role(&e.source)),
                status_cell(&e.status, e.checked),
                (e.packages.to_string(), None),
                (e.files.to_string(), None),
                (e.depends.to_string(), None),
            ]);
        }
        t
    } else {
        let mut t = Table::new(["Module", "Active", "Source", "Status", "Contents"]);
        for e in entries {
            t = t.row_styled([
                (e.name.clone(), None),
                (cfgd_core::yes_no(Some(e.active)).to_string(), None),
                (e.source.clone(), source_role(&e.source)),
                status_cell(&e.status, e.checked),
                (
                    format!(
                        "{}, {}, {}",
                        cfgd_core::pluralize(e.packages, "package"),
                        cfgd_core::pluralize(e.files, "file"),
                        cfgd_core::pluralize(e.depends, "dep")
                    ),
                    None,
                ),
            ]);
        }
        t
    };

    doc.table(table.without_unfillable_columns())
        .with_data(entries)
}

/// Build the not-found error returned to `main.rs::render_cli_error`, the sole
/// error sink. Carries the structured `not_found` payload (the available-module
/// list) for `-o json` consumers and a human-mode hint listing the available
/// modules; the sink renders the `✗` line and the hint exactly once.
pub fn build_module_not_found_error(name: &str, available: &[String]) -> anyhow::Error {
    let mut hints = Vec::new();
    if !available.is_empty() {
        hints.push(cfgd_core::output::HintCommands::from(format!(
            "Available modules: {}",
            available.join(", ")
        )));
    }
    // Carry the typed `ModuleError::NotFound` in the chain so the exit-code
    // downcast in `main.rs` resolves to ExitCode::NotFound (6); the attached
    // CliErrorMeta still drives the rich `not_found` payload + hints.
    crate::cli::cli_error_ctx_with_hints(
        cfgd_core::errors::CfgdError::Module(cfgd_core::errors::ModuleError::NotFound {
            name: name.to_string(),
        })
        .into(),
        name,
        "not_found",
        format!("Module '{}' not found", name),
        serde_json::json!({ "available": available }),
        hints,
    )
}

/// What a declared package entry says beyond its own name: the managers it
/// names, the floor it demands and the per-manager spellings it carries.
///
/// This is the DECLARATION, so nothing here reads the host: a `prefer` list is
/// rendered in the order the author wrote it, and no manager is chosen. Empty
/// when the entry names a package and nothing else, which is the common case
/// and renders as the bare name.
fn declared_package_clauses(entry: &cfgd_core::config::ModulePackageEntry) -> String {
    let mut clauses = Vec::new();
    // The gate is a declared property of the entry like `prefer` and `min`, so
    // it hangs off the description column with them. In the name column it
    // padded every other package's name out to the width of the annotation.
    if let Some(tags) = cfgd_core::platform::PlatformGated::platform_annotation(entry) {
        clauses.push(tags);
    }
    if !entry.prefer.is_empty() {
        clauses.push(format!("prefer: {}", entry.prefer.join(", ")));
    }
    if let Some(min) = &entry.min_version {
        clauses.push(format!("min: {min}"));
    }
    if !entry.aliases.is_empty() {
        let mut aliases: Vec<String> = entry
            .aliases
            .iter()
            .map(|(mgr, pkg)| format!("{mgr}={pkg}"))
            .collect();
        aliases.sort();
        clauses.push(format!("aliases: {}", aliases.join(", ")));
    }
    cfgd_core::join_clauses(&clauses)
}

/// One `--resolved` package row: what this host RESOLVED the declared entry to,
/// stated as a fact rather than as the command that would install it. The
/// version is what the manager currently offers and is dropped when it states
/// none; the manager's own name for the package follows it in parentheses only
/// where it differs from the declared name, which is the whole reason a reader
/// needs both.
///
/// ```text
/// neovim → 0.12.5 via brew
/// gcc → 12.12 via apt (build-essential)
/// pynvim via pipx
/// ```
///
/// An install VERB belongs to a `plan` / `apply` action row, whose subject
/// comes from `action_display_subject`; a `show` performs nothing.
fn resolved_package_row(
    name: &str,
    manager: &str,
    resolved_name: &str,
    version: Option<&str>,
    arrow: &str,
) -> String {
    let offered = match version {
        Some(v) => format!(" {arrow} {v}"),
        None => String::new(),
    };
    let spelled = if resolved_name == name {
        String::new()
    } else {
        format!(" ({resolved_name})")
    };
    format!("{name}{offered} via {manager}{spelled}")
}

/// The `Packages` section of `cfgd module show --resolved`: what THIS host
/// reads each declared entry as — the manager that won, the name it installs
/// under and the version it offers.
///
/// A row here is a resolution, not a check: nothing has asked the machine
/// whether the package is present, which is `cfgd status <module>`'s question.
fn build_module_show_resolved_packages(doc: Doc, packages: &[PackageDisplay], arrow: &str) -> Doc {
    doc.section_if_nonempty("Packages", packages, |s, pkgs| {
        pkgs.iter().fold(s, |s, pkg| match pkg {
            PackageDisplay::Resolved {
                name,
                manager,
                resolved_name,
                version,
            } => s.status(
                Role::Ok,
                resolved_package_row(name, manager, resolved_name, version.as_deref(), arrow),
            ),
            PackageDisplay::Held {
                name, clause, met, ..
            } => s.status_with(
                if *met { Role::Ok } else { Role::Warn },
                name.clone(),
                |f| f.detail(clause.clone()),
            ),
            PackageDisplay::Skipped { name, platforms } => {
                s.status_with(Role::Info, format!("{}{}", name, platforms), |f| {
                    f.detail(crate::cli::status::PLATFORM_SKIPPED)
                })
            }
            PackageDisplay::Unresolved { summary, error } => {
                // `summary` already carries two data colons of its own
                // (`prefer:`, `min:`) — `.qualifier("unresolved")` would add
                // a third with a different meaning ("unresolved" is not a
                // field on the summary). It opens the DETAIL instead, where
                // the word governs the reason that follows it; appended to the
                // subject it read as a qualifier on the last field's value
                // (`min: 1.0 unresolved`).
                s.status_with(Role::Warn, summary.clone(), |f| {
                    f.detail(format!("unresolved: {error}"))
                })
            }
        })
    })
}

/// Build the `cfgd module show` Doc from precomputed inputs.
///
/// The default view is the module's DECLARED document: what its `module.yaml`
/// says, with every `platforms:` gate named rather than applied. `--resolved`
/// fills `output.resolved` with what this host reads that document as, and the
/// `Packages` section renders those rows instead.
pub fn build_module_show_doc(
    output: &ModuleShowOutput,
    // declared-lock-ok: the entry supplies the `Source`, `URL` and `Pinned Ref`
    // rows — where a remote module is declared to come from, written down in
    // the lockfile because no other file states it.
    lock_entry: Option<&ModuleLockEntry>,
    detail: crate::cli::InventoryDetail<'_>,
    arrow: &str,
) -> Doc {
    // One aligned block: `kv_rows` does not coalesce with a preceding `kv`
    // block, so every row of the header is built here.
    let mut rows = Vec::new();
    if let Some(version) = &output.metadata.version {
        rows.push(KvPair::new("Version", version));
    }
    if !output.depends.is_empty() {
        rows.push(KvPair::new("Dependencies", output.depends.join(", ")));
    }
    rows.push(KvPair::new(
        "Directory",
        cfgd_core::fold_home_in_text(&output.directory),
    ));

    if let Some(entry) = lock_entry {
        // No `(locked)` annotation: a remote module is one the lockfile has an
        // entry for, so the note can never vary with the module — and the
        // pinned ref below is the lock itself. The commit the checkout sits at
        // and its integrity hash are what the lockfile REMEMBERS, so they
        // belong to `cfgd status <module>` with the rest of the recorded state.
        rows.push(KvPair::new("Source", "remote"));
        // acronym-ok: URL is an acronym, which Title Case keeps capitalized.
        rows.push(KvPair::new("URL", cfgd_core::display_url(&entry.url)));
        rows.push(KvPair::new("Pinned Ref", &entry.pinned_ref));
    } else if output.source.contains(':') {
        rows.push(KvPair::scope_valued("Source", &output.source));
    } else {
        rows.push(KvPair::new("Source", "local"));
    }

    let mut doc = Doc::new()
        .heading_title("Module", &output.name)
        .kv_rows(rows);
    if let Some(violation) = &output.violation {
        doc = doc.status(Role::Warn, violation);
    }

    doc = match output.resolved.as_deref() {
        Some(rows) => build_module_show_resolved_packages(doc, rows, arrow),
        None => doc.section_if_nonempty("Packages", &output.spec.packages, |s, entries| {
            s.command_list(
                entries
                    .iter()
                    .map(|entry| (entry.name.clone(), declared_package_clauses(entry)))
                    .collect::<Vec<_>>(),
            )
        }),
    };

    doc = doc.section_if_nonempty("Files", &output.spec.files, |s, files| {
        files.iter().fold(s, |s, file| {
            let git_indicator = if modules::is_git_source(&file.source) {
                " (git)"
            } else {
                ""
            };
            s.kv(
                format!("{}{}", cfgd_core::display_url(&file.source), git_indicator),
                &file.target,
            )
        })
    });

    // This surface describes what the module DECLARES, not what this host will
    // take from it, so a gated entry is listed and annotated — the same
    // annotation vocabulary a platform-filtered package row already carries.
    // Aliases lead the pair, the order every surface naming both renders them
    // in.
    doc = doc.section_if_nonempty("Aliases", &output.spec.aliases, |s, aliases| {
        aliases.iter().fold(s, |s, alias| {
            s.kv(&alias.name, gated_value(alias.command.clone(), alias))
        })
    });

    doc = doc.section_if_nonempty("Env", &output.spec.env, |s, env| {
        env.iter().fold(s, |s, ev| {
            let display = if detail.masking.masks(&ev.name) {
                mask_value(&ev.value)
            } else {
                ev.value.clone()
            };
            s.kv(&ev.name, gated_value(display, ev))
        })
    });

    // Every hook the module declares, in execution order — read through the
    // one tally so this section and `cfgd status <module>`'s cannot disagree
    // about what the module declares, and rendered through the one composer so
    // the two cannot disagree about its shape either.
    let declared = cfgd_core::modules::ModuleSurfaces::of(&output.spec);
    doc = cfgd_core::modules::scripts_section(doc, &declared.scripts, detail.scripts);

    doc.with_data(output)
}

// no-header-ok: a `<noun> list` states what is declared, and reads the
// resolved chain only to mark which rows the active profile names.
pub(crate) fn cmd_module_list(run: &RunContext<'_>) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    let config_dir = config_dir(cli);
    let cache_base = module_cache_dir(cli)?;
    let all_modules = modules::load_all_modules(&config_dir, &cache_base, &[], printer)?;
    // declared-lock-ok: which modules are remote, and where from, is declared
    // in the lockfile and nowhere else; the Source column states that, and
    // says nothing about what a past run did on this machine.
    let lockfile = modules::load_lockfile(&config_dir)?;

    if all_modules.is_empty() {
        printer.emit(build_module_list_doc(&[], printer.is_wide(), &config_dir));
        return Ok(());
    }

    let active_modules: Vec<String> = if cli.config.exists() {
        // active-profile-ok: the Active column marks the modules the profile
        // this run uses names, the set `apply` would converge.
        run.config_and_profile()?.2.merged.modules.clone()
    } else {
        Vec::new()
    };

    // list-status-ok: the store answers this listing's ONE recorded status
    // column and whether a check covers each row's verdict. The Module, Active,
    // Source and content counts beside it are all declared.
    let state = open_state_store(cli.state_dir.as_deref(), cli.scope())?;
    let state_map = module_state_map(&state);
    // Two reads for the whole table, never one per row: every Status cell
    // asks whether a check covers its own module.
    let machine_checked = state.last_scan_at()?.is_some();
    let scoped_scans = state.scoped_scan_stamps()?;

    let mut names: Vec<String> = all_modules.keys().cloned().collect();
    names.sort();

    let entries: Vec<ModuleListEntry> = names
        .iter()
        .map(|name| {
            let module = &all_modules[name];
            let in_profile = active_modules
                .iter()
                .any(|r| modules::resolve_profile_module_name(r) == name);
            let status = if let Some(state_rec) = state_map.get(name) {
                state_rec.status.clone()
            } else if in_profile {
                "pending".to_string()
            } else {
                "available".to_string()
            };
            let source_type = if lockfile.modules.iter().any(|e| e.name == *name) {
                "remote"
            } else {
                "local"
            };
            ModuleListEntry {
                name: name.clone(),
                active: in_profile,
                source: source_type.to_string(),
                status,
                checked: machine_checked
                    || scoped_scans
                        .contains_key(&cfgd_core::reconciler::Owner::module(name).token()),
                packages: module.spec.packages.len(),
                files: module.spec.files.len(),
                depends: module.spec.depends.len(),
            }
        })
        .collect();

    printer.emit(build_module_list_doc(
        &entries,
        printer.is_wide(),
        &config_dir,
    ));
    Ok(())
}

/// The rows `cfgd module show --resolved` renders: every declared entry read
/// against THIS host — which manager holds it, what it installs under, and the
/// version that manager currently offers.
///
/// The resolution lives here rather than in `cmd_module_show` because it is
/// the only part of this command that reads the machine: the default view
/// renders the module's document and opens no package context, no manager
/// registry and no platform probe.
fn build_module_show_resolved_package_rows(
    ctx: &crate::cli::RunContext<'_>,
    spec: &cfgd_core::config::ModuleSpec,
    name: &str,
) -> anyhow::Result<Vec<PackageDisplay>> {
    if spec.packages.is_empty() {
        return Ok(Vec::new());
    }
    // Which manager already holds a bare entry is part of what "resolved"
    // means, so the display reads the same installed state the plan does.
    let pkg_cx = ctx.package_context()?;
    let registry = build_registry();
    Ok(module_show_resolved_rows(
        spec,
        name,
        Platform::current(),
        &registry.manager_map(),
        Some(&pkg_cx),
    ))
}

/// The resolution itself, over a caller-supplied registry, platform and
/// installed state — so what each of the three shapes becomes is provable
/// without a host that happens to hold the right managers.
pub(super) fn module_show_resolved_rows(
    spec: &cfgd_core::config::ModuleSpec,
    name: &str,
    platform: &Platform,
    mgr_map: &std::collections::HashMap<String, &dyn cfgd_core::providers::PackageManager>,
    installed: Option<&cfgd_core::providers::PackageContext<'_>>,
) -> Vec<PackageDisplay> {
    spec.packages
        .iter()
        .map(|entry| {
            let clauses = declared_package_clauses(entry);
            let declared = if clauses.is_empty() {
                entry.name.clone()
            } else {
                format!("{} ({})", entry.name, clauses)
            };
            // The gated-off row names no clauses of its own, so it is the one
            // arm that has to spell the gate itself; the two unresolved arms
            // read it off `declared`, where `declared_package_clauses` already
            // put it.
            let platform_str = if entry.platforms.is_empty() {
                String::new()
            } else {
                format!(", platforms: {}", entry.platforms.join("/"))
            };

            match modules::resolve_package(entry, name, platform, mgr_map, installed) {
                Ok(Some(modules::PackageResolution::Package(resolved))) => {
                    let mut resolved = *resolved;
                    // `module show --resolved` prints the version beside each
                    // package, so it is one of the surfaces that asks for one.
                    modules::fill_available_versions(std::slice::from_mut(&mut resolved), mgr_map);
                    PackageDisplay::Resolved {
                        name: entry.name.clone(),
                        manager: resolved.manager.clone(),
                        resolved_name: resolved.resolved_name.clone(),
                        version: resolved.version.clone(),
                    }
                }
                // A floor no available manager meets: the row states what the
                // host offers, how far short it falls, and the bootstrap that
                // would meet it. A `show` performs nothing, so it never asks.
                Ok(Some(modules::PackageResolution::Bootstrap(route))) => {
                    PackageDisplay::Unresolved {
                        summary: declared,
                        error: route.provisionable_clause(),
                    }
                }
                // The manager the entry names is on this host: the row states
                // what this host holds against the declared floor, satisfied
                // like the resolution above it where the floor is met and
                // carrying the shortfall or the unreadable cause where it is
                // not.
                Ok(Some(modules::PackageResolution::HeldByManager(held))) => {
                    let mgr = mgr_map.get(&held.package).copied();
                    PackageDisplay::Held {
                        name: held.package.clone(),
                        clause: held.clause(mgr),
                        met: held.judgment.met(),
                        version: held.judgment.version().map(str::to_string),
                        min_version: held.floor.clone(),
                    }
                }
                Ok(None) => PackageDisplay::Skipped {
                    name: entry.name.clone(),
                    platforms: platform_str,
                },
                Err(e) => PackageDisplay::Unresolved {
                    summary: declared,
                    error: e.to_string(),
                },
            }
        })
        .collect()
}

pub(crate) fn cmd_module_show(
    cli: &Cli,
    printer: &Printer,
    startup: &crate::cli::startup::StartupDocument,
    name: &str,
    detail: crate::cli::InventoryDetail<'_>,
    resolved: bool,
) -> anyhow::Result<()> {
    let config_dir = config_dir(cli);

    // Showing one module reads that module alone: an invalid sibling, or a
    // locked one behind a credential this host lacks, is not its failure.
    let cache_base = module_cache_dir(cli);
    let cache_base = cache_base.as_deref().ok();
    let declared = modules::DeclaredModules::open(&config_dir, cache_base, &[])?;
    let mut loaded = declared.load(name, printer)?;
    // One context for the whole invocation: the sources, the `--resolved` rows
    // and the `Secrets` masking policy below each need one, and a second would
    // repeat the config load and the profile resolution the first paid for.
    let ctx = crate::cli::RunContext::new(cli, printer, startup);
    let mut source_roots = Vec::new();
    if loaded.is_none() && !declared.contains(name) {
        source_roots = subscribed_module_roots(&ctx)?;
        loaded = modules::DeclaredModules::open(&config_dir, cache_base, &source_roots)?
            .load(name, printer)?;
    }
    let module = match &loaded {
        Some(m) => m,
        None => {
            // A locked module loads as absent when the cache has no location,
            // and that is the failure to report.
            if declared.contains(name) {
                module_cache_dir(cli)?;
            }
            let mut available = declared.names();
            available.extend(source_roots.iter().flat_map(|root| root.offered.clone()));
            available.sort();
            available.dedup();
            return Err(build_module_not_found_error(name, &available));
        }
    };
    let judge = cfgd_core::source_judge::SourceJudge {
        // This command opens no state store.
        links: cfgd_core::state::DeliveryChecks::recorded_at(None),
        ..crate::cli::helpers::source_judge(&ctx)
    };
    let violation = judge.refuse_module(module, &source_roots).err();

    // declared-lock-ok: the `Source`, `URL` and `Pinned Ref` rows below say
    // where this module is declared to come from; a remote module declares its
    // origin in the lockfile and in no other file.
    let lockfile = modules::load_lockfile(&config_dir)?;
    let lock_entry = lockfile.modules.iter().find(|e| e.name == name);
    let source_type = match (&module.origin, lock_entry) {
        (Some(source), _) => format!("source:{source}"),
        (None, Some(_)) => "remote".to_string(),
        (None, None) => "local".to_string(),
    };

    let resolved_packages = if resolved {
        Some(build_module_show_resolved_package_rows(
            &ctx,
            &module.spec,
            name,
        )?)
    } else {
        None
    };

    let output = ModuleShowOutput {
        name: name.to_string(),
        metadata: ModuleShowMetadata {
            version: module.version.clone(),
        },
        directory: cfgd_core::to_posix_string(&module.dir),
        source: source_type,
        violation: violation.map(|e| cfgd_core::output::collapse_to_subject_line(&e)),
        depends: module.spec.depends.clone(),
        spec: {
            let mut spec = module.spec.clone();
            for file in &mut spec.files {
                file.source = cfgd_core::display_url(&file.source);
            }
            spec
        },
        resolved: resolved_packages,
    };

    // `MaskEnvValues::Secrets` names a SET of env vars, and that set lives in
    // the profile chain rather than in the module — a module declares no
    // secrets of its own. Resolved only where the policy needs it, so an
    // ordinary `module show` still reads the module's own files and nothing
    // else.
    let secret_envs = detail
        .masking
        .wants_secret_envs()
        // active-profile-ok: the secret names a `Secrets` policy masks by are
        // declared by the profile this run uses; none of them is rendered.
        .then(|| ctx.secret_env_names())
        .flatten();
    let detail = match secret_envs.as_ref() {
        Some(names) => detail.with_secret_envs(names),
        None => detail,
    };

    printer.emit(build_module_show_doc(
        &output,
        lock_entry,
        detail,
        printer.arrow(),
    ));
    Ok(())
}

#[cfg(test)]
mod role_mapping_tests {
    use super::*;

    /// A `--resolved` package row states what this host resolved the entry
    /// TO. All three shapes render here: the manager's package name appears
    /// only where it differs from the declared one, the offered version is
    /// dropped where the manager states none, and no shape carries an install
    /// verb, which belongs to a row that performs the install.
    #[test]
    fn a_resolved_package_row_states_a_fact_and_never_an_install_verb() {
        assert_eq!(
            resolved_package_row("neovim", "brew", "neovim", Some("0.12.5"), "→"),
            "neovim → 0.12.5 via brew"
        );
        assert_eq!(
            resolved_package_row("gcc", "apt", "build-essential", Some("12.12"), "→"),
            "gcc → 12.12 via apt (build-essential)"
        );
        assert_eq!(
            resolved_package_row("pynvim", "pipx", "pynvim", None, "→"),
            "pynvim via pipx"
        );
        for row in [
            resolved_package_row("neovim", "brew", "neovim", Some("0.12.5"), "→"),
            resolved_package_row("gcc", "apt", "build-essential", Some("12.12"), "→"),
            resolved_package_row("pynvim", "pipx", "pynvim", None, "→"),
        ] {
            assert!(
                !row.contains("install"),
                "a `show` performs nothing, so no row spells an install verb: {row}"
            );
        }
    }

    /// Every declared property of a package entry hangs off the description
    /// column, the `platforms:` gate included.
    ///
    /// The gate was the one that sat in the NAME cell, so one gated entry
    /// padded every other package's name out to the width of its annotation.
    /// The name column names the package and nothing else.
    #[test]
    fn a_declared_package_entrys_platform_gate_is_one_of_its_clauses() {
        let mut entry = cfgd_core::config::ModulePackageEntry {
            name: "winget-only-tool".to_string(),
            ..Default::default()
        };
        entry.platforms = vec!["windows".to_string()];
        assert_eq!(declared_package_clauses(&entry), "platforms: windows");

        entry.prefer = vec!["nix".to_string()];
        entry.min_version = Some("1.0".to_string());
        assert_eq!(
            declared_package_clauses(&entry),
            "platforms: windows; prefer: nix; min: 1.0"
        );

        let ungated = cfgd_core::config::ModulePackageEntry {
            name: "ripgrep".to_string(),
            ..Default::default()
        };
        assert_eq!(declared_package_clauses(&ungated), "");
    }

    #[test]
    fn source_role_pinks_remote_only() {
        assert_eq!(source_role("remote"), Some(Role::Secondary));
        assert_eq!(source_role("local"), None);
        assert_eq!(source_role(""), None);
        assert_eq!(source_role("registry:foo"), None);
    }

    /// The Status cell speaks the workspace's one module-state vocabulary, and
    /// the two states `module list` derives for a module with no recorded
    /// apply (`pending` / `available`) both read `NotApplied` — the row's
    /// `Active` column is what distinguishes them.
    #[test]
    fn status_cell_speaks_the_display_vocabulary() {
        assert_eq!(
            status_cell("installed", true),
            ("Synced".to_string(), Some(Role::Ok))
        );
        assert_eq!(
            status_cell("error", true),
            ("Failed".to_string(), Some(Role::Fail))
        );
        for no_record in ["pending", "available", ""] {
            assert_eq!(
                status_cell(no_record, true),
                ("NotApplied".to_string(), Some(Role::Pending)),
                "{no_record:?} should read NotApplied"
            );
        }
    }

    /// `module list` runs no check of its own, so `Synced` on its rows is a
    /// claim borrowed from somebody else's: the machine-wide scan stamp, or a
    /// scoped scan of that module. With neither, the row states this table's
    /// own fact — the module is on the machine — which is `Installed`. The
    /// `Applied` a dashboard row says answers a different question. The word
    /// a person reads changes; the `status` token `-o json` carries does not.
    #[test]
    fn module_list_reads_synced_only_for_a_module_a_check_covers() {
        assert_eq!(
            status_cell("installed", false),
            ("Installed".to_string(), Some(Role::Ok)),
            "a module nothing has checked may not read Synced"
        );
        assert_eq!(
            status_cell("installed", true),
            ("Synced".to_string(), Some(Role::Ok)),
            "a covered module keeps the verdict its check earned"
        );
        // A failed apply is the record's own fact either way: no check is
        // involved in reading it back.
        assert_eq!(
            status_cell("error", false),
            ("Failed".to_string(), Some(Role::Fail))
        );
        assert_eq!(
            status_cell("available", false),
            ("NotApplied".to_string(), Some(Role::Pending))
        );
    }
}

// --- Module CRUD helpers ---
