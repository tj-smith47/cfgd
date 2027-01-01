use super::source::list::last_sync_display;
use super::*;
use cfgd_core::output::{Doc, KvPair, Printer, Role};
use serde::Serialize;

/// JSON payload for `cfgd daemon install`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonInstallOutput {
    pub platform: String,
    pub service: String,
    pub path: String,
    /// Whether the service manager loads what was installed: false only for
    /// a systemd user unit placed where the user manager's unit search path
    /// does not reach, which nothing starts.
    pub manager_loads: bool,
    /// Whether the service is running the definition this install wrote.
    /// False on Windows also when the service runs under a process id cfgd
    /// could not compare with the one before its stop, which leaves
    /// `running_previous` false as well.
    pub started: bool,
    /// Whether the service is still running the definition it had before the
    /// install, because the install could not take it down and the new one
    /// did not start: a Windows service whose stop did not finish and that
    /// still runs under its earlier process id or is still stopping, a
    /// launchd job still loaded after its
    /// bootout and a failed bootstrap, or a systemd service whose restart
    /// never stopped it.
    pub running_previous: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub windows_event_log: Option<bool>,
    /// Whether the service manager refused the start outright, so the same
    /// cause keeps the service from starting at the next boot or login: a
    /// Windows start refused with an error such as 1058 (disabled) or 1069
    /// (logon failure), or a launchd job whose bootstrap failed while
    /// `launchctl print` shows it not loaded and `launchctl print-disabled`
    /// lists it disabled. Always false on systemd, which refuses a masked
    /// unit at install time.
    pub start_refused: bool,
}

/// JSON payload for `cfgd daemon uninstall`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonUninstallOutput {
    pub platform: String,
    pub service: String,
    pub removed: bool,
    /// Whether the teardown stopped the service, through what it removed or
    /// by name; false when a stop failed or Windows refused it, and when
    /// there was no service to stop.
    pub stopped: bool,
}

pub(super) fn cmd_daemon(
    run: &RunContext<'_>,
    command: Option<&DaemonCommand>,
) -> anyhow::Result<()> {
    let (cli, printer) = (run.cli(), run.printer());
    match command {
        Some(DaemonCommand::Status) => return cmd_daemon_status(run),
        Some(DaemonCommand::Install) => return cmd_daemon_install(run),
        Some(DaemonCommand::Uninstall) => return cmd_daemon_uninstall(cli, printer),
        Some(DaemonCommand::Service { .. }) => return cmd_daemon_service(),
        Some(DaemonCommand::Run) | None => {}
    }

    let config_path = std::fs::canonicalize(&cli.config).unwrap_or_else(|_| cli.config.clone());
    let profile_override = cli.profile_override();
    // Derived from the process printer, never rebuilt: a fresh `Printer::new`
    // re-resolves colour from the terminal, so `--no-color` reached the process
    // printer and nothing else and the daemon drew a fully coloured reconcile
    // tree into journald. It also re-resolves the theme from nothing, dropping
    // the configured `spec.output.theme` on the way.
    let daemon_printer = std::sync::Arc::new(printer.at_verbosity(if cli.quiet {
        cfgd_core::output::Verbosity::Quiet
    } else if cli.verbose > 0 {
        cfgd_core::output::Verbosity::Verbose
    } else {
        cfgd_core::output::Verbosity::Normal
    }));

    let hooks: std::sync::Arc<dyn cfgd_core::daemon::DaemonHooks> =
        std::sync::Arc::new(WorkstationDaemonHooks);
    let rt = tokio::runtime::Runtime::new()?;
    let dirs = cli.daemon_dir_overrides();
    let result = rt.block_on(async {
        cfgd_core::daemon::run_daemon(
            config_path,
            profile_override,
            dirs,
            daemon_printer,
            hooks,
            cli.scope(),
            cli.update_policy_override(),
            env!("CARGO_PKG_VERSION"),
        )
        .await
    });
    rt.shutdown_timeout(std::time::Duration::from_secs(2));
    if let Err(e) = result {
        let msg = format!("Daemon reconcile loop failed: {}", e);
        return Err(crate::cli::cli_error_ctx(
            e.into(),
            "cfgd",
            "runtime_failed",
            msg,
            serde_json::Value::Null,
        ));
    }

    Ok(())
}

pub fn cmd_daemon_status(run: &RunContext<'_>) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    let status =
        match cfgd_core::daemon::query_daemon_status(cli.runtime_dir.as_deref(), cli.scope()) {
            Ok(s) => s,
            Err(e) => {
                let msg = format!(
                    "Failed to query daemon status: {}",
                    cfgd_core::output::collapse_to_subject_line(&e),
                );
                return Err(crate::cli::cli_error_ctx(
                    e.into(),
                    "cfgd",
                    "status_unavailable",
                    msg,
                    serde_json::Value::Null,
                ));
            }
        };
    // The daemon reports which sources it is tracking and how each is doing;
    // the config and the state store hold everything else the shared `Sources`
    // table shows. A machine with no readable config still renders the table —
    // the daemon's own rows, with the config-side columns reading `-`.
    let (catalog, declared_sources) = configured_source_catalog(run);
    printer.emit(build_daemon_status_doc(
        status.as_ref(),
        &declared_sources,
        &catalog,
        &cfgd_core::utc_now_iso8601(),
        printer.arrow(),
    ));
    Ok(())
}

/// The `spec.sources[]` this machine declares, twice over: the table rows
/// carrying the columns the daemon does not report, and the subscriptions the
/// header names. Both empty when the config or the state store cannot be read:
/// the daemon's status is still worth printing without them.
fn configured_source_catalog(
    run: &RunContext<'_>,
) -> (
    Vec<SourceListEntry>,
    Vec<cfgd_core::reconciler::ComposedSource>,
) {
    let cli = run.cli();
    let Ok(cfg) = run.config_unannounced() else {
        return (Vec::new(), Vec::new());
    };
    let declared = cfgd_core::reconciler::ComposedSource::from_declared(&cfg.spec.sources);
    let Ok(state) = open_state_store(cli.state_dir.as_deref(), cli.scope()) else {
        return (Vec::new(), declared);
    };
    // declared-lock-ok: carried to the `-o json` payload's rows alone; the
    // shared `Sources` table renders no lockfile cell.
    let lock = cfgd_core::load_sources_lockfile(&config_dir(cli)).unwrap_or_default();
    (
        super::source::list::configured_source_entries(cfg, &state, &lock),
        declared,
    )
}

pub(super) fn placeholder_status() -> cfgd_core::daemon::DaemonStatusResponse {
    cfgd_core::daemon::DaemonStatusResponse {
        running: false,
        pid: 0,
        uptime_secs: 0,
        last_reconcile: None,
        last_sync: None,
        drift_count: 0,
        sources: vec![],
        update_available: None,
        module_reconcile: vec![],
        reconcile_interval_secs: None,
        sync_interval_secs: None,
        config_path: None,
        profile: None,
        profile_reason: None,
        modules: vec![],
        profile_inherits: vec![],
        last_error: None,
    }
}

/// Build the Doc emitted for `cfgd daemon status`. Pulled out so integration
/// tests can construct the Doc deterministically without standing up IPC.
///
/// `now` is a parameter rather than a clock read, so every stamp this render
/// ages against is the caller's one instant and a captured render pins.
///
/// `catalog` supplies the `Sources` columns the daemon does not report (the
/// origin, the priority, the checked-out commit, the signature demand), matched
/// to the daemon's own rows by name. A running daemon tracks exactly the
/// `spec.sources[]` it started with, so a row with no match is one the config
/// lost since then: it keeps the daemon's live facts and reads `-` for the rest
/// rather than disappearing from a dashboard that is reporting on it.
pub fn build_daemon_status_doc(
    status: Option<&cfgd_core::daemon::DaemonStatusResponse>,
    declared_sources: &[cfgd_core::reconciler::ComposedSource],
    catalog: &[SourceListEntry],
    now: &str,
    arrow: &str,
) -> Doc {
    let mut doc = Doc::new().heading("Daemon Status");

    match status {
        Some(s) => {
            // The config, the sources, the profile and what that profile
            // resolves to — through the one builder `cfgd status` and every run
            // header read, ahead of the facts about the process. The modules
            // are the loop's own resolution, carried on the wire; the sources
            // are what this machine's config subscribes to, this reader holding
            // no composition of its own.
            let profile_reason = s
                .profile_reason
                .as_deref()
                .and_then(cfgd_core::config::ProfileReason::from_token)
                .and_then(|reason| reason.header_note());
            let mut rows =
                cfgd_core::output::config_header_rows(&cfgd_core::output::ConfigHeader {
                    config_path: s.config_path.as_deref().map(std::path::Path::new),
                    sources: declared_sources,
                    profile: s.profile.as_deref(),
                    profile_reason: profile_reason.as_deref(),
                    profile_inherits: &s.profile_inherits,
                    modules: &s.modules,
                    arrow,
                });
            // acronym-ok: PID is an acronym, which Title Case keeps capitalized.
            rows.push(KvPair::new("PID", s.pid.to_string()));
            // A measured duration, not a declared one: the intervals below
            // are the operator's own literals and stay verbatim.
            rows.push(KvPair::new(
                "Uptime",
                cfgd_core::humanize_duration_secs(s.uptime_secs),
            ));
            // Omitted rather than guessed when the daemon did not report them:
            // the loop's cadence is whatever it reloaded last, and this command
            // holds no config of its own to answer from.
            if let Some(secs) = s.reconcile_interval_secs {
                rows.push(KvPair::new("Reconcile Interval", format!("{secs}s")));
            }
            if let Some(secs) = s.sync_interval_secs {
                rows.push(KvPair::new("Sync Interval", format!("{secs}s")));
            }
            rows.push(KvPair::new("Drift Count", s.drift_count.to_string()));
            // The stored instant stays in the `-o json` payload below; a
            // person reading the dashboard is asking how stale the loop is.
            //
            // No `Last Sync` counterpart: the daemon syncs per source and the
            // Sources table below carries a `Last Sync` column, so a single
            // top-level row is the most recent of them wearing a name that
            // reads as all of them.
            if let Some(ref last) = s.last_reconcile {
                rows.push(KvPair::new(
                    "Last Reconcile",
                    last_sync_display(Some(last), now),
                ));
            }
            doc = doc.kv_rows(rows);

            // After the facts, the way every other surface reporting on a
            // resolved configuration orders them: the header block binds to
            // the heading above it, and a verdict about the run reads at the
            // report's own depth below. The update notice stays beside the
            // running verdict — two verdicts about the daemon read as one
            // report when nothing sits between them.
            // verdict-row-ok: reports the state the service was already in
            doc = doc.status(Role::Ok, "Daemon running");
            if let Some(ref error) = s.last_error {
                doc = tick_error_row(doc, error, now);
            }
            if let Some(ref version) = s.update_available {
                doc = doc.status(
                    Role::Warn,
                    format!(
                        "Update available: {} — run `cfgd upgrade` to install",
                        version
                    ),
                );
            }

            let rows: Vec<SourceListEntry> = s
                .sources
                .iter()
                .map(|src| daemon_source_row(src, catalog))
                .collect();
            doc = doc.section_if_nonempty(
                super::source::list::SOURCES_SECTION,
                &rows,
                |sec, rows| sec.table(super::source::list::sources_table(rows, false, now)),
            );
            doc.with_data(s)
        }
        None => {
            let placeholder = placeholder_status();
            doc.status(Role::Warn, "Daemon not running")
                .status(Role::Info, "Start with: `cfgd daemon`")
                .status(Role::Info, "Install as service: `cfgd daemon install`")
                .with_data(&placeholder)
        }
    }
}

/// The row saying the daemon is skipping its reconcile, and why.
pub(super) fn tick_error_row(doc: Doc, error: &cfgd_core::daemon::TickError, now: &str) -> Doc {
    let subject = match &error.module {
        Some(module) => format!("Daemon is skipping its reconcile of module '{module}'"),
        None => "Daemon is skipping its reconcile".to_string(),
    };
    doc.status_with(Role::Warn, subject, |row| {
        row.qualifier(format!(
            "first skipped {}",
            cfgd_core::humanize_age_cell(Some(&error.since), now)
        ))
        .detail(cfgd_core::fold_home_in_text(
            &cfgd_core::output::collapse_to_subject_line(&error.message),
        ))
    })
}

/// Why the daemon running this machine's own config is skipping its reconcile;
/// `None` when it is not, when no daemon answers, and when the one that does
/// was started on another config.
pub(super) fn running_daemon_error(cli: &Cli) -> Option<cfgd_core::daemon::TickError> {
    let status = cfgd_core::daemon::query_daemon_status(cli.runtime_dir.as_deref(), cli.scope())
        .ok()
        .flatten()?;
    let theirs = PathBuf::from(status.config_path?);
    let same = theirs == cli.config
        || matches!(
            (theirs.canonicalize(), cli.config.canonicalize()),
            (Ok(theirs), Ok(ours)) if theirs == ours
        );
    status.last_error.filter(|_| same)
}

/// One daemon-reported source as a `Sources` row: the daemon's live facts
/// (status, drift, last sync) over the declared entry of the same name.
fn daemon_source_row(
    src: &cfgd_core::daemon::SourceStatus,
    catalog: &[SourceListEntry],
) -> SourceListEntry {
    let declared = catalog.iter().find(|e| e.name == src.name);
    // Every catalog-sourced slot stays absent for a row the catalog does not
    // hold (the implicit `local` layer, a source the config dropped): a
    // substituted default reads as a declared fact.
    SourceListEntry {
        name: src.name.clone(),
        url: declared.and_then(|e| e.url.clone()),
        priority: declared.and_then(|e| e.priority),
        version: declared.and_then(|e| e.version.clone()),
        status: src.status.clone(),
        last_fetched: src.last_sync.clone(),
        signed: declared.and_then(|e| e.signed),
        require_signed_commits: declared.and_then(|e| e.require_signed_commits),
        // The daemon holds the commit its own pull landed on; the catalog's
        // is what the last `cfgd sync` recorded, and may be older.
        last_commit: src
            .last_commit
            .clone()
            .or_else(|| declared.and_then(|e| e.last_commit.clone())),
        // Straight through: the daemon cannot attribute drift to one source
        // (see `SourceStatus::drift_count`), so the `Drift` column is dropped
        // rather than filled with the machine-wide total.
        drift_count: src.drift_count,
        // The daemon reports no lockfile of its own; the catalog row carries
        // what `sources.lock` pins.
        locked_ref: declared.and_then(|e| e.locked_ref.clone()),
        locked_commit: declared.and_then(|e| e.locked_commit.clone()),
    }
}

/// A system-scope service change refused before it starts, because only root
/// can write the system service directories.
///
/// One refusal carrying its own remediation, so the reader sees one failure
/// line and the command that gets past it.
fn system_scope_needs_root(
    error_kind: &'static str,
    verb: &str,
    platform: &str,
    service: &str,
) -> anyhow::Error {
    crate::cli::cli_error_with_hints(
        "cfgd",
        error_kind,
        format!("System-scope {verb} requires root privileges"),
        serde_json::json!({
            "platform": platform,
            "service": service,
            "reason": "insufficient_privileges",
        }),
        vec![system_scope_root_hint(verb)],
    )
}

/// The way past [`system_scope_needs_root`]. Unconditional: nothing else on
/// the surface names the command that gets the reader through.
pub(in crate::cli) fn system_scope_root_hint(verb: &str) -> cfgd_core::output::HintCommands {
    cfgd_core::output::HintCommands::unconditional(format!(
        "Re-run with `sudo cfgd --scope system daemon {verb}`"
    ))
}

pub(super) fn cmd_daemon_install(run: &RunContext<'_>) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    // Runtime cfg! so the install_failed error_doc has the platform+service
    // strings available before the lib call. The success payload uses
    // compile-time #[cfg] further down because the Windows branch loads
    // platform-specific config that cannot link on other targets.
    let (platform, service) = if cfg!(windows) {
        ("windows", "cfgd")
    } else if cfg!(target_os = "macos") {
        ("macos", "com.cfgd.daemon")
    } else {
        ("linux", "cfgd.service")
    };

    let scope = cli.scope();

    if scope == cfgd_core::Scope::System && !cfgd_core::is_root() {
        return Err(system_scope_needs_root(
            "install_failed",
            "install",
            platform,
            service,
        ));
    }

    let dirs = cli.daemon_dir_overrides();
    let installed = match cfgd_core::daemon::install_daemon_service(
        &cli.config,
        cli.profile.as_deref(),
        scope,
        &dirs,
    ) {
        Ok(installed) => installed,
        Err(e) => {
            return Err(daemon_install_failed(
                printer,
                &e.notes,
                *e.error,
                "Failed to install daemon service",
                platform,
                service,
            ));
        }
    };

    // Writing the unit/plist alone leaves the daemon down; enable and start it
    // so `cfgd daemon install` actually runs the service. Degrades to a warning
    // plus hint (lingering / GUI login) when the session cannot host it, in which
    // case `started` reports false so `-o json` consumers see the real state.
    let start = match cfgd_core::daemon::start_daemon_service(scope, &installed) {
        Ok(start) => start,
        Err(e) => {
            let notes: Vec<_> = installed.notes.iter().chain(&e.notes).cloned().collect();
            return Err(daemon_install_failed(
                printer,
                &notes,
                *e.error,
                "Installed the daemon service but could not start it",
                platform,
                service,
            ));
        }
    };

    #[cfg(windows)]
    let windows_event_log = Some(
        run.config()
            .is_ok_and(|cfg| cfg.spec.daemon_effective().windows_event_log),
    );
    #[cfg(not(windows))]
    let windows_event_log = None;
    let payload = DaemonInstallOutput {
        platform: platform.to_string(),
        service: service.to_string(),
        path: cfgd_core::to_posix_string(&installed.path),
        manager_loads: installed.manager_loads,
        started: start.started,
        running_previous: start.running_previous,
        windows_event_log,
        start_refused: start.refused,
    };

    printer.emit(build_daemon_install_doc(
        &payload,
        scope,
        &installed.notes,
        &start.notes,
        printer.arrow(),
    ));
    Ok(())
}

/// The heading `cfgd daemon install` reports under.
const INSTALL_HEADING: &str = "Install Daemon Service";
/// The heading `cfgd daemon uninstall` reports under.
const UNINSTALL_HEADING: &str = "Uninstall Daemon Service";

/// The error `cfgd daemon install` returns for an install or start that
/// failed, after printing the lines collected before it (`notes`) under the
/// command's heading. `message` opens the failure row.
pub fn daemon_install_failed(
    printer: &Printer,
    notes: &[cfgd_core::daemon::ServiceNote],
    e: cfgd_core::errors::CfgdError,
    message: &str,
    platform: &str,
    service: &str,
) -> anyhow::Error {
    print_notes_before_failure(printer, INSTALL_HEADING, notes);
    let msg = format!(
        "{message}: {}",
        cfgd_core::output::collapse_to_subject_line(&e),
    );
    crate::cli::cli_error_ctx(
        e.into(),
        "cfgd",
        "install_failed",
        msg,
        serde_json::json!({ "platform": platform, "service": service }),
    )
}

/// Print, under `heading`, the lines a service verb had collected before it
/// failed, so they stand above the failure row the returned error renders. A
/// stop that failed, or what became of an earlier unit, is still true after
/// the failure and is what the reader acts on. Nothing is printed when there
/// are no lines, or under a structured format, whose one payload is the
/// error's own.
fn print_notes_before_failure(
    printer: &Printer,
    heading: &str,
    notes: &[cfgd_core::daemon::ServiceNote],
) {
    if notes.is_empty() || printer.is_structured() {
        return;
    }
    printer.emit(
        notes
            .iter()
            .fold(Doc::new().heading(heading), |doc, note| note.render(doc)),
    );
}

/// Build the Doc emitted for `cfgd daemon install`, carrying `with_data(payload)`
/// so structured consumers see a stable shape.
///
/// Under the heading comes the line reporting the install (on Windows it also
/// says whether the service is running, unless a start note says it started
/// and stopped or that Windows refused the start), then `install_notes` (where a systemd
/// user unit went, what became of an earlier unit), then `start_notes`
/// (whether the service started, and what to run when it did not). When the
/// service is not running and no note already names what to run, a last line
/// names the command that starts it, worded for `scope`. The Windows report
/// then states the boot start (unless Windows refused the start, whose cause
/// stops the boot start too), the log file and the Event Log mirror.
pub fn build_daemon_install_doc(
    payload: &DaemonInstallOutput,
    scope: cfgd_core::Scope,
    install_notes: &[cfgd_core::daemon::ServiceNote],
    start_notes: &[cfgd_core::daemon::ServiceNote],
    arrow: &str,
) -> Doc {
    let notes = || install_notes.iter().chain(start_notes);
    let render_notes = |doc: Doc| notes().fold(doc, |doc, note| note.render(doc));
    let start_command = !payload.started && !notes().any(|note| note.remedy);
    let mut doc = Doc::new().heading(INSTALL_HEADING);
    match payload.platform.as_str() {
        "windows" => {
            // A start note carrying a remedy says how the start ended (the
            // service started and stopped, or Windows refused the start), so
            // "not yet running" would restate it with less.
            let start_explained = !payload.started && start_notes.iter().any(|n| n.remedy);
            doc = if payload.started {
                doc.status(Role::Ok, "Installed and started the cfgd service")
            } else if start_explained {
                doc.status(Role::Ok, "Installed the cfgd service")
            } else {
                doc.status(
                    Role::Warn,
                    "Installed the cfgd service but it is not yet running",
                )
            };
            doc = render_notes(doc);
            if start_command {
                // The start that just ran is what did not reach RUNNING, so
                // the line names where the service says why; the `Logs` row
                // below names the log file.
                doc = doc.status(
                    Role::Info,
                    "Find out why it is not running with `sc.exe query cfgd` and the service log",
                );
            }
            if !payload.start_refused {
                doc = doc.status(Role::Info, "The service will start automatically on boot");
            }
            doc = doc.status_with(Role::Info, "Logs", |f| f.qualifier(payload.path.clone()));
            if payload.windows_event_log.unwrap_or(false) {
                doc = doc.status(
                    Role::Info,
                    format!(
                        "Event Log mirror: Application {arrow} Source 'cfgd' (also at the file path above)"
                    ),
                );
            } else {
                doc = doc.status(
                    Role::Info,
                    "Set spec.daemon.windowsEventLog: true in cfgd.yaml + reinstall to mirror logs into the Windows Event Log",
                );
            }
        }
        "macos" => {
            doc = doc.status_with(Role::Ok, "Installed launchd service", |f| {
                f.qualifier(payload.service.clone())
            });
            doc = render_notes(doc);
            if start_command {
                let domain = if scope == cfgd_core::Scope::System {
                    "system"
                } else {
                    "gui/$(id -u)"
                };
                doc = doc.status(
                    Role::Info,
                    format!(
                        "Load it with `launchctl bootstrap {domain} {}`",
                        cfgd_core::fold_home_in_text(&payload.path)
                    ),
                );
            }
        }
        _ => {
            let (kind, user_flag) = if scope == cfgd_core::Scope::System {
                ("system", "")
            } else {
                ("user", "--user ")
            };
            doc = doc.status_with(Role::Ok, format!("Installed systemd {kind} service"), |f| {
                f.qualifier(payload.service.clone())
            });
            doc = render_notes(doc);
            if start_command {
                doc = doc.status(
                    Role::Info,
                    format!(
                        "Enable with `systemctl {user_flag}enable --now {}`",
                        payload.service
                    ),
                );
            }
        }
    }
    doc.with_data(payload)
}

pub(super) fn cmd_daemon_uninstall(cli: &Cli, printer: &Printer) -> anyhow::Result<()> {
    let (platform, service) = if cfg!(windows) {
        ("windows", "cfgd")
    } else if cfg!(target_os = "macos") {
        ("macos", "com.cfgd.daemon")
    } else {
        ("linux", "cfgd.service")
    };

    let scope = cli.scope();

    if scope == cfgd_core::Scope::System && !cfgd_core::is_root() {
        return Err(system_scope_needs_root(
            "uninstall_failed",
            "uninstall",
            platform,
            service,
        ));
    }

    let uninstalled = match cfgd_core::daemon::uninstall_daemon_service(scope) {
        Ok(uninstalled) => uninstalled,
        Err(e) => return Err(daemon_uninstall_failed(printer, e, platform, service)),
    };

    let payload = DaemonUninstallOutput {
        platform: platform.to_string(),
        service: service.to_string(),
        removed: uninstalled.removed,
        stopped: uninstalled.stopped || uninstalled.stopped_by_name,
    };
    printer.emit(build_daemon_uninstall_doc(
        &payload,
        &uninstalled.notes,
        scope,
        uninstalled.stopped,
    ));
    Ok(())
}

/// The error `cfgd daemon uninstall` returns for a teardown that failed, after
/// printing the lines it collected first (a stop that failed) under the
/// command's heading.
pub fn daemon_uninstall_failed(
    printer: &Printer,
    e: cfgd_core::errors::ServiceVerbError,
    platform: &str,
    service: &str,
) -> anyhow::Error {
    print_notes_before_failure(printer, UNINSTALL_HEADING, &e.notes);
    let e = *e.error;
    let msg = format!(
        "Failed to uninstall daemon service: {}",
        cfgd_core::output::collapse_to_subject_line(&e),
    );
    crate::cli::cli_error_ctx(
        e.into(),
        "cfgd",
        "uninstall_failed",
        msg,
        serde_json::json!({ "platform": platform, "service": service }),
    )
}

/// Build the Doc emitted for `cfgd daemon uninstall`. A teardown that found no
/// service says so, and claims no removal; `notes` (a stop that failed, what
/// became of an earlier unit, where an uninstall that found nothing looked)
/// render under that first line. The line naming the stop renders only when
/// the teardown stopped the service through what it removed
/// (`stopped_through_service`), which it skips for a unit the manager never
/// loaded and for a stop that failed. A Windows service whose stop did not
/// happen is only marked for deletion: no removal line follows, and the last
/// of `notes` ([`cfgd_core::daemon::windows_marked_for_deletion_note`]) says
/// it keeps running until it stops.
pub fn build_daemon_uninstall_doc(
    payload: &DaemonUninstallOutput,
    notes: &[cfgd_core::daemon::ServiceNote],
    scope: cfgd_core::Scope,
    stopped_through_service: bool,
) -> Doc {
    let doc = Doc::new().heading(UNINSTALL_HEADING);
    if !payload.removed {
        let doc = doc.status(Role::Info, "Found no daemon service to remove");
        return notes
            .iter()
            .fold(doc, |doc, note| note.render(doc))
            .with_data(payload);
    }
    let detail = match payload.platform.as_str() {
        "windows" => format!("Stopping and removing Windows Service: {}", payload.service),
        "macos" => {
            if scope == cfgd_core::Scope::System {
                format!(
                    "Unloading: launchctl bootout system /Library/LaunchDaemons/{}.plist",
                    payload.service
                )
            } else {
                format!(
                    "Unloading: launchctl bootout gui/$(id -u) ~/Library/LaunchAgents/{}.plist",
                    payload.service
                )
            }
        }
        _ => {
            if scope == cfgd_core::Scope::System {
                format!("Stopping: systemctl disable --now {}", payload.service)
            } else {
                format!(
                    "Stopping: systemctl --user disable --now {}",
                    payload.service
                )
            }
        }
    };
    let doc = if stopped_through_service {
        doc.status(Role::Info, detail)
    } else {
        doc
    };
    let doc = notes.iter().fold(doc, |doc, note| note.render(doc));
    // A Windows service whose stop did not happen is only marked for
    // deletion; the teardown's last note says so, and a removal line would
    // contradict it.
    let doc = if payload.platform == "windows" && !payload.stopped {
        doc
    } else {
        doc.status(Role::Ok, "Removed daemon service")
    };
    doc.with_data(payload)
}

pub(super) fn cmd_daemon_service() -> anyhow::Result<()> {
    let hooks: std::sync::Arc<dyn cfgd_core::daemon::DaemonHooks> =
        std::sync::Arc::new(WorkstationDaemonHooks);
    cfgd_core::daemon::run_as_windows_service(hooks, env!("CARGO_PKG_VERSION"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::cli::HermeticParse;

    /// The instant every daemon-status render in this suite ages its stamps
    /// against, so a captured age is a fact about the fixture rather than about
    /// the day the suite ran.
    const DAEMON_STATUS_NOW: &str = "2026-05-14T12:00:00Z";
    use super::*;
    use cfgd_core::test_helpers::test_printer as make_printer;

    /// A system-scope refusal renders as one failure line plus the command that
    /// gets past it, and reaches `-o json` under the verb's own kind with the
    /// reason a script branches on. Built directly: the suite runs as root,
    /// where the command never reaches the refusal.
    #[test]
    fn a_system_scope_refusal_renders_one_line_its_hint_and_its_reason() {
        let err = || system_scope_needs_root("install_failed", "install", "linux", "cfgd.service");

        let (printer, buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        crate::cli::error::render_cli_error(&printer, &err());
        printer.flush();
        let human = cfgd_core::test_helpers::captured_text(&buf);
        assert_eq!(human.matches('✗').count(), 1, "one failure line: {human}");
        assert!(
            human.contains("sudo cfgd --scope system daemon install"),
            "the refusal names the command past it: {human}"
        );

        let (printer, buf) =
            cfgd_core::output::Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json);
        crate::cli::error::render_cli_error(&printer, &err());
        printer.flush();
        let json: serde_json::Value =
            serde_json::from_str(&cfgd_core::test_helpers::captured_text(&buf))
                .expect("json payload must parse");
        assert_eq!(json["error"], "install_failed", "{json}");
        assert_eq!(json["reason"], "insufficient_privileges", "{json}");
    }

    fn make_status(running: bool) -> cfgd_core::daemon::DaemonStatusResponse {
        cfgd_core::daemon::DaemonStatusResponse {
            running,
            pid: if running { 12345 } else { 0 },
            uptime_secs: if running { 300 } else { 0 },
            last_reconcile: if running {
                Some("2026-05-14T10:00:00Z".to_string())
            } else {
                None
            },
            last_sync: if running {
                Some("2026-05-14T10:01:00Z".to_string())
            } else {
                None
            },
            drift_count: if running { 2 } else { 0 },
            sources: vec![],
            update_available: None,
            module_reconcile: vec![],
            reconcile_interval_secs: None,
            sync_interval_secs: None,
            config_path: None,
            profile: None,
            profile_reason: None,
            modules: vec![],
            profile_inherits: vec![],
            last_error: None,
        }
    }

    fn make_cli() -> Cli {
        let dir = tempfile::tempdir().unwrap();
        Cli {
            config: dir.path().join("cfgd.yaml"),
            config_explicit: false,
            profile_from_env: false,
            theme_from_env: false,
            profile: None,
            no_color: true,
            color: crate::cli::ColorWhen::Auto,
            verbose: 0,
            quiet: true,
            output: crate::cli::OutputFormatArg(cfgd_core::output::OutputFormat::Table),
            list_envelope: false,
            hints: false,
            no_hints: false,
            theme: None,
            mask_env_values: None,
            migration_policy: None,
            update_policy: None,
            jsonpath: None,
            yes: false,
            state_dir: Some(dir.path().join("test-state")),
            config_dir: None,
            cache_dir: None,
            runtime_dir: None,
            scope_arg: crate::cli::ScopeArg::User,
            command: None,
        }
    }

    // Producer/consumer contract: the argv `install_windows_service` bakes into
    // the Windows service binPath MUST parse through the real clap `Cli`. The SCM
    // re-launches `cfgd.exe daemon service …` with those exact tokens; if clap
    // rejects any of them the process exits (code 2) before the service
    // dispatcher runs, so the service never starts (Windows error 1053). Runs on
    // the Linux CI host — `service_binpath_argv` is deliberately platform-neutral.
    // Serial: this parses through the real clap `Cli`, whose globals are
    // env-bound (`CFGD_STATE_DIR` and friends). A concurrent test that sets one
    // would be read as this test's own input.
    /// A `~` in a directory flag or its `CFGD_*` variable reaches an installed
    /// unit as the home directory it named at install time: the argv every
    /// unit generator bakes carries the expanded path.
    #[test]
    #[serial_test::serial]
    fn an_installed_unit_carries_the_expanded_directory_flags() {
        let home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(home.path());
        let expected = |dir: &str| cfgd_core::to_posix_string(home.path().join(dir));
        let by_flag = [
            "cfgd",
            "--state-dir",
            "~/s",
            "--runtime-dir",
            "~/r",
            "--cache-dir",
            "~/c",
            "daemon",
            "status",
        ];
        // The variables fill the same fields the flags do, so the flag spelling
        // below stands for both once each flag is bound to its variable.
        let command = <Cli as clap::CommandFactory>::command();
        for (id, var) in [
            ("state_dir", cfgd_core::CFGD_STATE_DIR_ENV),
            ("runtime_dir", cfgd_core::CFGD_RUNTIME_DIR_ENV),
            ("cache_dir", cfgd_core::CFGD_CACHE_DIR_ENV),
        ] {
            let arg = command
                .get_arguments()
                .find(|arg| arg.get_id() == id)
                .unwrap_or_else(|| panic!("no `{id}` argument"));
            assert_eq!(
                arg.get_env().and_then(|env| env.to_str()),
                Some(var),
                "`{id}` is not bound to {var}"
            );
        }
        let parsed = [("flags", Cli::try_parse_hermetic(by_flag).unwrap())];
        for (spelling, mut cli) in parsed {
            cli.expand_path_flags();
            let argv = cfgd_core::daemon::service_binpath_argv(
                std::path::Path::new("/etc/cfgd/cfgd.yaml"),
                None,
                false,
                cfgd_core::Scope::User,
                &cli.daemon_dir_overrides(),
            );
            for (flag, dir) in [
                ("--state-dir", "s"),
                ("--runtime-dir", "r"),
                ("--cache-dir", "c"),
            ] {
                assert!(
                    // The binPath token keeps this host's separators, so it is
                    // folded before the compare.
                    argv.windows(2).any(|w| w[0] == flag
                        && cfgd_core::to_posix_string(std::path::Path::new(&w[1]))
                            == expected(dir)),
                    "{spelling}: {flag} is not {} in {argv:?}",
                    expected(dir)
                );
            }
        }
    }

    #[test]
    #[serial_test::serial]
    fn windows_service_binpath_argv_parses_via_cli() {
        let cfg = std::path::Path::new("C:/ProgramData/cfgd/cfgd.yaml");
        let no_dirs = cfgd_core::daemon::DaemonDirOverrides::default();
        let both_dirs = cfgd_core::daemon::DaemonDirOverrides {
            state_dir: Some(std::path::PathBuf::from("C:/cfgd-state")),
            runtime_dir: Some(std::path::PathBuf::from("C:/cfgd-run")),
            ..Default::default()
        };
        let state_only = cfgd_core::daemon::DaemonDirOverrides {
            state_dir: Some(std::path::PathBuf::from("C:/cfgd-state")),
            runtime_dir: None,
            ..Default::default()
        };
        let cases = [
            (None, false, cfgd_core::Scope::User, &no_dirs),
            (Some("laptop"), true, cfgd_core::Scope::User, &no_dirs),
            (None, true, cfgd_core::Scope::System, &no_dirs),
            (Some("srv"), true, cfgd_core::Scope::System, &no_dirs),
            (None, false, cfgd_core::Scope::User, &both_dirs),
            (Some("srv"), true, cfgd_core::Scope::System, &both_dirs),
            (None, false, cfgd_core::Scope::System, &state_only),
        ];
        for (profile, event_log, scope, dirs) in cases {
            let argv =
                cfgd_core::daemon::service_binpath_argv(cfg, profile, event_log, scope, dirs);
            if let Some(dir) = dirs.state_dir.as_deref() {
                assert!(
                    argv.windows(2)
                        .any(|w| w[0] == "--state-dir" && w[1] == cfgd_core::to_posix_string(dir)),
                    "argv {argv:?} dropped the --state-dir the install ran under",
                );
            }
            if let Some(dir) = dirs.runtime_dir.as_deref() {
                assert!(
                    argv.windows(2).any(
                        |w| w[0] == "--runtime-dir" && w[1] == cfgd_core::to_posix_string(dir)
                    ),
                    "argv {argv:?} dropped the --runtime-dir the install ran under",
                );
            }
            let full = std::iter::once("cfgd".to_string()).chain(argv.iter().cloned());
            let cli = Cli::try_parse_hermetic(full).unwrap_or_else(|e| {
                panic!(
                    "baked service argv {argv:?} rejected by the daemon-service clap parser: {e}"
                )
            });
            assert!(
                matches!(
                    cli.command,
                    Some(crate::cli::Command::Daemon {
                        command: Some(DaemonCommand::Service { .. })
                    })
                ),
                "argv {argv:?} did not parse to `daemon service`",
            );
            assert_eq!(
                cli.state_dir.as_deref(),
                dirs.state_dir.as_deref(),
                "argv {argv:?} did not round-trip --state-dir through clap",
            );
            assert_eq!(
                cli.runtime_dir.as_deref(),
                dirs.runtime_dir.as_deref(),
                "argv {argv:?} did not round-trip --runtime-dir through clap",
            );
        }
    }

    #[test]
    fn placeholder_status_defaults() {
        let s = placeholder_status();
        assert!(!s.running);
        assert_eq!(s.pid, 0);
        assert_eq!(s.uptime_secs, 0);
        assert!(s.last_reconcile.is_none());
        assert!(s.last_sync.is_none());
        assert_eq!(s.drift_count, 0);
        assert!(s.sources.is_empty());
        assert!(s.update_available.is_none());
        assert!(s.module_reconcile.is_empty());
    }

    #[test]
    fn build_daemon_status_doc_none_contains_not_running() {
        let (printer, cap) = Printer::for_test_doc();
        let doc = build_daemon_status_doc(None, &[], &[], DAEMON_STATUS_NOW, "->");
        printer.emit(doc);
        let human = cap.human();
        assert!(
            human.contains("not running"),
            "expected 'not running' in output, got: {human}"
        );
    }

    #[test]
    fn build_daemon_status_doc_none_json_payload() {
        let (printer, cap) = Printer::for_test_doc();
        let doc = build_daemon_status_doc(None, &[], &[], DAEMON_STATUS_NOW, "->");
        printer.emit(doc);
        let json = cap.json().expect("doc must carry JSON payload");
        assert_eq!(json["running"], false);
        assert_eq!(json["pid"], 0);
    }

    #[test]
    fn build_daemon_status_doc_some_contains_pid() {
        let status = make_status(true);
        let (printer, cap) = Printer::for_test_doc();
        let doc = build_daemon_status_doc(Some(&status), &[], &[], DAEMON_STATUS_NOW, "->");
        printer.emit(doc);
        let human = cap.human();
        assert!(
            human.contains("12345"),
            "expected PID 12345 in output, got: {human}"
        );
    }

    #[test]
    fn build_daemon_status_doc_some_json_payload() {
        let status = make_status(true);
        let (printer, cap) = Printer::for_test_doc();
        let doc = build_daemon_status_doc(Some(&status), &[], &[], DAEMON_STATUS_NOW, "->");
        printer.emit(doc);
        let json = cap.json().expect("doc must carry JSON payload");
        assert_eq!(json["running"], true);
        assert_eq!(json["pid"], 12345);
        assert_eq!(json["driftCount"], 2);
    }

    #[test]
    fn build_daemon_status_doc_renders_the_reported_intervals() {
        let mut status = make_status(true);
        status.reconcile_interval_secs = Some(300);
        status.sync_interval_secs = Some(900);
        let (printer, cap) = Printer::for_test_doc();
        printer.emit(build_daemon_status_doc(
            Some(&status),
            &[],
            &[],
            DAEMON_STATUS_NOW,
            printer.arrow(),
        ));
        let human = cap.human();
        assert!(
            human.contains("Reconcile Interval") && human.contains("300s"),
            "expected the reconcile interval row, got: {human}"
        );
        assert!(
            human.contains("Sync Interval") && human.contains("900s"),
            "expected the sync interval row, got: {human}"
        );
    }

    #[test]
    fn build_daemon_status_doc_omits_intervals_the_daemon_did_not_report() {
        let status = make_status(true);
        let (printer, cap) = Printer::for_test_doc();
        printer.emit(build_daemon_status_doc(
            Some(&status),
            &[],
            &[],
            DAEMON_STATUS_NOW,
            printer.arrow(),
        ));
        let human = cap.human();
        assert!(
            !human.contains("Reconcile Interval") && !human.contains("Sync Interval"),
            "an unreported cadence must not be rendered at all, got: {human}"
        );
    }

    #[test]
    fn build_daemon_status_doc_update_available_renders() {
        let mut status = make_status(true);
        status.update_available = Some("v1.2.3".to_string());
        let (printer, cap) = Printer::for_test_doc();
        let doc = build_daemon_status_doc(Some(&status), &[], &[], DAEMON_STATUS_NOW, "->");
        printer.emit(doc);
        let human = cap.human();
        assert!(
            human.contains("v1.2.3"),
            "expected version in output, got: {human}"
        );
    }

    #[test]
    fn build_daemon_install_doc_linux() {
        let payload = DaemonInstallOutput {
            platform: "linux".to_string(),
            service: "cfgd.service".to_string(),
            path: "/home/user/.config/systemd/user/cfgd.service".to_string(),
            manager_loads: true,
            started: false,
            running_previous: false,
            windows_event_log: None,
            start_refused: false,
        };
        let (printer, cap) = Printer::for_test_doc();
        let doc =
            build_daemon_install_doc(&payload, cfgd_core::Scope::User, &[], &[], printer.arrow());
        printer.emit(doc);
        let json = cap.json().expect("doc must carry JSON payload");
        assert_eq!(json["platform"], "linux");
        assert_eq!(json["service"], "cfgd.service");
        assert_eq!(json["started"], false);
        assert!(json.get("windowsEventLog").is_none());
        let human = cap.human();
        assert!(
            human.contains("cfgd.service"),
            "expected service name in output, got: {human}"
        );
    }

    #[test]
    fn build_daemon_install_doc_macos() {
        let payload = DaemonInstallOutput {
            platform: "macos".to_string(),
            service: "com.cfgd.daemon".to_string(),
            path: "/Users/user/Library/LaunchAgents/com.cfgd.daemon.plist".to_string(),
            manager_loads: true,
            started: false,
            running_previous: false,
            windows_event_log: None,
            start_refused: false,
        };
        let (printer, cap) = Printer::for_test_doc();
        let doc =
            build_daemon_install_doc(&payload, cfgd_core::Scope::User, &[], &[], printer.arrow());
        printer.emit(doc);
        let json = cap.json().expect("doc must carry JSON payload");
        assert_eq!(json["platform"], "macos");
        assert_eq!(json["service"], "com.cfgd.daemon");
        let human = cap.human();
        assert!(
            human.contains("launchctl"),
            "expected launchctl hint in output, got: {human}"
        );
    }

    #[test]
    fn build_daemon_install_doc_windows_event_log_some() {
        let payload = DaemonInstallOutput {
            platform: "windows".to_string(),
            service: "cfgd".to_string(),
            path: "C:/Windows/System32/config/systemprofile/AppData/Local/cfgd/daemon.log"
                .to_string(),
            manager_loads: true,
            started: true,
            running_previous: false,
            windows_event_log: Some(true),
            start_refused: false,
        };
        let (printer, cap) = Printer::for_test_doc();
        let doc =
            build_daemon_install_doc(&payload, cfgd_core::Scope::User, &[], &[], printer.arrow());
        printer.emit(doc);
        let json = cap.json().expect("doc must carry JSON payload");
        assert_eq!(json["platform"], "windows");
        assert_eq!(json["started"], true);
        assert_eq!(json["windowsEventLog"], true);
        let human = cap.human();
        assert!(
            human.contains("Event Log"),
            "expected event-log mention in output, got: {human}"
        );
    }

    #[test]
    fn build_daemon_install_doc_windows_event_log_disabled() {
        let payload = DaemonInstallOutput {
            platform: "windows".to_string(),
            service: "cfgd".to_string(),
            path: "C:/Windows/System32/config/systemprofile/AppData/Local/cfgd/daemon.log"
                .to_string(),
            manager_loads: true,
            started: true,
            running_previous: false,
            windows_event_log: Some(false),
            start_refused: false,
        };
        let (printer, cap) = Printer::for_test_doc();
        let doc =
            build_daemon_install_doc(&payload, cfgd_core::Scope::User, &[], &[], printer.arrow());
        printer.emit(doc);
        let json = cap.json().expect("doc must carry JSON payload");
        assert_eq!(json["windowsEventLog"], false);
        let human = cap.human();
        assert!(
            human.contains("windowsEventLog"),
            "expected event-log hint in output, got: {human}"
        );
    }

    #[test]
    fn build_daemon_uninstall_doc_linux() {
        let payload = DaemonUninstallOutput {
            platform: "linux".to_string(),
            service: "cfgd.service".to_string(),
            removed: true,
            stopped: true,
        };
        let (printer, cap) = Printer::for_test_doc();
        let doc = build_daemon_uninstall_doc(&payload, &[], cfgd_core::Scope::User, true);
        printer.emit(doc);
        let json = cap.json().expect("doc must carry JSON payload");
        assert_eq!(json["platform"], "linux");
        assert_eq!(json["service"], "cfgd.service");
        assert_eq!(json["removed"], true);
        let human = cap.human();
        assert!(
            human.contains("systemctl"),
            "expected systemctl in output, got: {human}"
        );
    }

    #[test]
    fn build_daemon_uninstall_doc_macos() {
        let payload = DaemonUninstallOutput {
            platform: "macos".to_string(),
            service: "com.cfgd.daemon".to_string(),
            removed: true,
            stopped: true,
        };
        let (printer, cap) = Printer::for_test_doc();
        let doc = build_daemon_uninstall_doc(&payload, &[], cfgd_core::Scope::User, true);
        printer.emit(doc);
        let human = cap.human();
        assert!(
            human.contains("launchctl"),
            "expected launchctl in output, got: {human}"
        );
        let json = cap.json().expect("doc must carry JSON payload");
        assert_eq!(json["platform"], "macos");
    }

    #[test]
    fn build_daemon_uninstall_doc_windows() {
        let payload = DaemonUninstallOutput {
            platform: "windows".to_string(),
            service: "cfgd".to_string(),
            removed: true,
            stopped: true,
        };
        let (printer, cap) = Printer::for_test_doc();
        let doc = build_daemon_uninstall_doc(&payload, &[], cfgd_core::Scope::User, true);
        printer.emit(doc);
        let human = cap.human();
        assert!(
            human.contains("Windows Service"),
            "expected Windows Service in output, got: {human}"
        );
        let json = cap.json().expect("doc must carry JSON payload");
        assert_eq!(json["platform"], "windows");
    }

    #[test]
    fn build_daemon_install_doc_windows_not_started_is_honest() {
        // A Windows install whose service did not reach RUNNING must NOT claim
        // "started": it reports the real state and where to find out why, so
        // `-o json` consumers and the human reader both see the truth.
        let payload = DaemonInstallOutput {
            platform: "windows".to_string(),
            service: "cfgd".to_string(),
            path: "C:/Windows/System32/config/systemprofile/AppData/Local/cfgd/daemon.log"
                .to_string(),
            manager_loads: true,
            started: false,
            running_previous: false,
            windows_event_log: Some(true),
            start_refused: false,
        };
        let (printer, cap) = Printer::for_test_doc();
        printer.emit(build_daemon_install_doc(
            &payload,
            cfgd_core::Scope::User,
            &[],
            &[],
            printer.arrow(),
        ));
        let human = cap.human();
        assert!(
            human.contains("Installed the cfgd service but it is not yet running")
                && human.contains("`sc.exe query cfgd`")
                && !human.contains("sc.exe start cfgd"),
            "not-started install must report the real state and where to find out why, got: {human}"
        );
        assert!(
            !human.contains("Installed and started"),
            "must NOT over-claim 'started' when the service is not running, got: {human}"
        );
        let json = cap.json().expect("doc must carry JSON payload");
        assert_eq!(json["started"], false);
    }

    #[test]
    fn build_daemon_install_doc_windows_started_reports_started() {
        let payload = DaemonInstallOutput {
            platform: "windows".to_string(),
            service: "cfgd".to_string(),
            path: "C:/Windows/System32/config/systemprofile/AppData/Local/cfgd/daemon.log"
                .to_string(),
            manager_loads: true,
            started: true,
            running_previous: false,
            windows_event_log: Some(false),
            start_refused: false,
        };
        let (printer, cap) = Printer::for_test_doc();
        printer.emit(build_daemon_install_doc(
            &payload,
            cfgd_core::Scope::User,
            &[],
            &[],
            printer.arrow(),
        ));
        let human = cap.human();
        assert!(
            human.contains("Installed and started the cfgd service"),
            "a running service must report 'started', got: {human}"
        );
        assert_eq!(cap.json().expect("payload")["started"], true);
    }

    #[test]
    fn daemon_install_output_serde_roundtrip_without_event_log() {
        let original = DaemonInstallOutput {
            platform: "linux".to_string(),
            service: "cfgd.service".to_string(),
            path: "/home/user/.config/systemd/user/cfgd.service".to_string(),
            manager_loads: true,
            started: false,
            running_previous: false,
            windows_event_log: None,
            start_refused: false,
        };
        let json = serde_json::to_string(&original).expect("serialize");
        assert!(
            json.contains("\"platform\""),
            "camelCase key missing: {json}"
        );
        assert!(
            json.contains("\"service\""),
            "camelCase key missing: {json}"
        );
        assert!(
            !json.contains("windowsEventLog"),
            "None field must be skipped: {json}"
        );
    }

    #[test]
    fn daemon_install_output_serde_roundtrip_with_event_log() {
        let original = DaemonInstallOutput {
            platform: "windows".to_string(),
            service: "cfgd".to_string(),
            path: "C:/Windows/System32/config/systemprofile/AppData/Local/cfgd/daemon.log"
                .to_string(),
            manager_loads: true,
            started: true,
            running_previous: false,
            windows_event_log: Some(true),
            start_refused: false,
        };
        let json = serde_json::to_string(&original).expect("serialize");
        assert!(
            json.contains("\"windowsEventLog\""),
            "windowsEventLog key missing: {json}"
        );
        assert!(json.contains("true"), "value missing: {json}");
    }

    #[test]
    fn daemon_uninstall_output_serde_roundtrip() {
        let original = DaemonUninstallOutput {
            platform: "linux".to_string(),
            service: "cfgd.service".to_string(),
            removed: true,
            stopped: true,
        };
        let json = serde_json::to_string(&original).expect("serialize");
        assert!(
            json.contains("\"platform\""),
            "camelCase key missing: {json}"
        );
        assert!(
            json.contains("\"service\""),
            "camelCase key missing: {json}"
        );
        assert!(
            json.contains("\"removed\""),
            "camelCase key missing: {json}"
        );
    }

    #[test]
    fn cmd_daemon_status_returns_ok_when_no_daemon() {
        let cli = make_cli();
        let printer = make_printer();
        let result = crate::cli::RunContext::for_test(&cli, &printer, cmd_daemon_status);
        result.expect("cmd_daemon_status must succeed when daemon is not running");
    }

    #[test]
    fn cmd_daemon_dispatches_status() {
        let cli = make_cli();
        let printer = make_printer();
        let result = crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_daemon(run, Some(&DaemonCommand::Status))
        });
        result.expect("daemon status dispatch must succeed");
    }

    #[test]
    #[serial_test::serial]
    fn cmd_daemon_install_writes_unit_file() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let _xdg = cfgd_core::with_test_dir_env("XDG_CONFIG_HOME", None);
        #[cfg(unix)]
        let _manager =
            cfgd_core::test_helpers::SystemdUserManagerShim::loading_from_the_home(tmp_home.path());
        let cli = make_cli();
        let printer = make_printer();
        let result = crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_daemon(run, Some(&DaemonCommand::Install))
        });
        result.expect("install must succeed with user-level systemd dir");
        #[cfg(target_os = "linux")]
        assert!(
            tmp_home
                .path()
                .join(".config/systemd/user/cfgd.service")
                .is_file(),
            "the unit lands in the directory the user manager loads from"
        );
    }

    #[test]
    #[serial_test::serial]
    fn cmd_daemon_install_reports_started_false_when_start_degrades() {
        // The start fails at the stand-in's `enable` (on macOS no launchctl
        // stand-in is set, so nothing is started), and the payload reports
        // started == false to -o json consumers.
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let _xdg = cfgd_core::with_test_dir_env("XDG_CONFIG_HOME", None);
        #[cfg(unix)]
        let _manager = cfgd_core::test_helpers::SystemdUserManagerShim::answering_and_failing(
            &cfgd_core::to_posix_string(tmp_home.path().join(".config/systemd/user")),
            "enable",
            "Failed to connect to bus: No medium found",
        );
        let cli = make_cli();
        let (printer, cap) = Printer::for_test_doc();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_daemon(run, Some(&DaemonCommand::Install))
        })
        .expect("install must succeed");
        let json = cap.json().expect("install doc must carry JSON payload");
        assert_eq!(
            json["started"], false,
            "degraded start must report started == false, got: {json}"
        );
    }

    #[test]
    #[serial_test::serial]
    fn cmd_daemon_uninstall_ok_when_no_service() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let _xdg = cfgd_core::with_test_dir_env("XDG_CONFIG_HOME", None);
        #[cfg(unix)]
        let _manager =
            cfgd_core::test_helpers::SystemdUserManagerShim::loading_from_the_home(tmp_home.path());
        let cli = make_cli();
        let printer = make_printer();
        let result = crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_daemon(run, Some(&DaemonCommand::Uninstall))
        });
        result.expect("uninstall must succeed when service file is absent");
    }

    // -----------------------------------------------------------------------
    // build_daemon_status_doc — content coverage for the populated-status arm.
    // Pins the human output and the data payload field names for downstream
    // consumers that parse `cfgd daemon status -o json`.
    // -----------------------------------------------------------------------

    #[test]
    fn build_daemon_status_doc_with_sources_emits_table_rows() {
        let mut status = make_status(true);
        status.sources = vec![
            // Stored tokens, from the constants: `synced` and `stale` are
            // spellings nothing writes into this field, so a row seeded with
            // either proves only what an unrecognised token renders as.
            cfgd_core::daemon::SourceStatus {
                name: "infra".into(),
                status: cfgd_core::state::SOURCE_STATUS_ACTIVE.into(),
                drift_count: None,
                last_sync: Some("2026-05-14T10:00:00Z".into()),
                last_commit: None,
            },
            cfgd_core::daemon::SourceStatus {
                name: "apps".into(),
                status: cfgd_core::state::SOURCE_STATUS_ERROR.into(),
                drift_count: None,
                last_sync: None,
                last_commit: None,
            },
        ];
        let (printer, cap) = Printer::for_test_doc();
        let doc = build_daemon_status_doc(Some(&status), &[], &[], DAEMON_STATUS_NOW, "->");
        printer.emit(doc);
        let human = cap.human();
        assert!(human.contains("infra"), "infra source must appear: {human}");
        assert!(human.contains("apps"), "apps source must appear: {human}");
        // The words, not the stored tokens: the cell renders through
        // `source_status_display` like every other source-status cell.
        assert!(
            human.contains("Active") && human.contains("Failed"),
            "each source's status must render as its display word: {human}"
        );
    }

    /// The daemon reports the implicit `local` layer, which no `spec.sources[]`
    /// entry declares. Its row read `Priority 0` / `Requires Signed no` —
    /// two facts nobody stated — because the row type could not say absent.
    /// Alone, the columns nothing can fill are dropped; beside a declared
    /// source they read `-`; and the row on the wire carries `null`.
    #[test]
    fn the_implicit_local_source_declares_no_priority_origin_or_signing_demand() {
        let mut status = make_status(true);
        status.sources = vec![cfgd_core::daemon::SourceStatus {
            name: cfgd_core::config::LOCAL_LAYER.into(),
            status: cfgd_core::state::SOURCE_STATUS_ACTIVE.into(),
            drift_count: None,
            last_sync: None,
            last_commit: None,
        }];
        let (printer, cap) = Printer::for_test_doc();
        printer.emit(build_daemon_status_doc(
            Some(&status),
            &[],
            &[],
            DAEMON_STATUS_NOW,
            printer.arrow(),
        ));
        let human = cap.human();
        let header = human
            .lines()
            .find(|l| l.trim_start().starts_with("Name"))
            .unwrap_or_else(|| panic!("a Sources header: {human}"));
        for column in ["Source", "Priority", "Requires Signed"] {
            assert!(
                !header.contains(column),
                "`{column}` has nothing to say about a row nothing declared and is dropped: {human}"
            );
        }

        let declared = SourceListEntry {
            name: "team".into(),
            url: Some("https://github.com/team/config".into()),
            priority: Some(100),
            version: None,
            status: cfgd_core::state::SOURCE_STATUS_ACTIVE.into(),
            last_fetched: None,
            signed: None,
            require_signed_commits: Some(true),
            last_commit: None,
            drift_count: None,
            locked_ref: None,
            locked_commit: None,
        };
        status.sources.push(cfgd_core::daemon::SourceStatus {
            name: "team".into(),
            status: cfgd_core::state::SOURCE_STATUS_ACTIVE.into(),
            drift_count: None,
            last_sync: None,
            last_commit: None,
        });
        let (printer, cap) = Printer::for_test_doc();
        printer.emit(build_daemon_status_doc(
            Some(&status),
            &[],
            std::slice::from_ref(&declared),
            DAEMON_STATUS_NOW,
            printer.arrow(),
        ));
        let human = cap.human();
        let local_row = human
            .lines()
            .find(|l| l.trim_start().starts_with("local"))
            .unwrap_or_else(|| panic!("a local row: {human}"));
        let cells: Vec<&str> = local_row.split_whitespace().collect();
        // Name, Source, Priority, Status, Last Sync, Requires Signed —
        // `Drift` is gone: no row can fill it (see `SourceStatus::drift_count`).
        assert_eq!(
            cells,
            vec!["local", "-", "-", "Active", "never", "-"],
            "every undeclared slot reads absent, never a default: {human}"
        );

        let row = daemon_source_row(&status.sources[0], std::slice::from_ref(&declared));
        let json = serde_json::to_value(&row).unwrap();
        assert_eq!(json["url"], serde_json::Value::Null);
        assert_eq!(json["priority"], serde_json::Value::Null);
        assert_eq!(json["requiresSignedCommits"], serde_json::Value::Null);
    }

    /// The daemon names the commit its own pull landed on, so the `Commit`
    /// column is filled from the live row (shortened) while the payload keeps
    /// the full id; the catalog's recorded commit is only the fallback.
    #[test]
    fn the_commit_column_reads_the_daemons_own_pull_in_full_on_the_wire() {
        const LANDED: &str = "719956f7587f0a1b2c3d4e5f60718293a4b5c6d7";
        let mut status = make_status(true);
        status.sources = vec![cfgd_core::daemon::SourceStatus {
            name: cfgd_core::config::LOCAL_LAYER.into(),
            status: cfgd_core::state::SOURCE_STATUS_ACTIVE.into(),
            drift_count: None,
            last_sync: Some("2026-05-14T11:00:00Z".into()),
            last_commit: Some(LANDED.into()),
        }];
        let (printer, cap) = Printer::for_test_doc();
        printer.emit(build_daemon_status_doc(
            Some(&status),
            &[],
            &[],
            DAEMON_STATUS_NOW,
            printer.arrow(),
        ));
        let human = cap.human();
        assert!(human.contains("Commit"), "the column is filled: {human}");
        assert!(
            human.contains(cfgd_core::short_commit(LANDED)) && !human.contains(LANDED),
            "the cell is the short form: {human}"
        );
        let json = cap.json().expect("doc captured json");
        assert_eq!(json["sources"][0]["lastCommit"], LANDED);

        let stale = SourceListEntry {
            name: cfgd_core::config::LOCAL_LAYER.into(),
            url: None,
            priority: None,
            version: None,
            status: cfgd_core::state::SOURCE_STATUS_ACTIVE.into(),
            last_fetched: None,
            signed: None,
            require_signed_commits: None,
            last_commit: Some("0000000000000000000000000000000000000000".into()),
            drift_count: None,
            locked_ref: None,
            locked_commit: None,
        };
        let row = daemon_source_row(&status.sources[0], std::slice::from_ref(&stale));
        assert_eq!(
            row.last_commit.as_deref(),
            Some(LANDED),
            "live beats recorded"
        );
    }

    #[test]
    fn build_daemon_status_doc_emits_last_reconcile_when_present() {
        let mut status = make_status(true);
        status.last_reconcile = Some("2026-05-14T10:00:00Z".into());
        let (printer, cap) = Printer::for_test_doc();
        let doc = build_daemon_status_doc(Some(&status), &[], &[], DAEMON_STATUS_NOW, "->");
        printer.emit(doc);
        let human = cap.human();
        let age = cfgd_core::humanize_age_since("2026-05-14T10:00:00Z", DAEMON_STATUS_NOW)
            .expect("the fixture stamp precedes the pinned now");
        assert!(
            human.contains(&format!("Last Reconcile  {age}")),
            "the last-reconcile row must carry the humanized age {age}: {human}"
        );
    }

    #[test]
    fn a_skipped_reconcile_is_shown_with_its_cause_and_age() {
        let mut status = make_status(true);
        let mut error = cfgd_core::daemon::TickError {
            message: "module resolution failed: module 'tmux' is invalid".into(),
            since: "2026-05-14T10:00:00Z".into(),
            module: None,
        };
        let mut render = |error: &cfgd_core::daemon::TickError| {
            status.last_error = Some(error.clone());
            let (printer, cap) = Printer::for_test_doc();
            let doc = build_daemon_status_doc(Some(&status), &[], &[], DAEMON_STATUS_NOW, "->");
            printer.emit(doc);
            (cap.human(), cap.json().unwrap())
        };
        let age = cfgd_core::humanize_age_cell(Some(&error.since), DAEMON_STATUS_NOW);
        let (human, json) = render(&error);
        assert!(
            human.contains("Daemon is skipping its reconcile")
                && human.contains(&format!("first skipped {age}"))
                && human.contains("module 'tmux' is invalid"),
            "{human}"
        );
        assert_eq!(json["lastError"]["since"], "2026-05-14T10:00:00Z", "{json}");
        assert_eq!(json["lastError"].get("module"), None, "{json}");
        error.module = Some("nvim".into());
        let (human, _) = render(&error);
        assert!(human.contains("its reconcile of module 'nvim'"), "{human}");
    }

    #[test]
    fn the_sync_age_is_reported_per_source_and_not_a_second_time_at_the_top() {
        let mut status = make_status(true);
        status.last_sync = Some("2026-05-14T11:00:00Z".into());
        status.sources = vec![cfgd_core::daemon::SourceStatus {
            name: "local".into(),
            last_sync: Some("2026-05-14T11:00:00Z".into()),
            drift_count: None,
            status: "Active".into(),
            last_commit: None,
        }];
        let (printer, cap) = Printer::for_test_doc();
        printer.emit(build_daemon_status_doc(
            Some(&status),
            &[],
            &[],
            DAEMON_STATUS_NOW,
            printer.arrow(),
        ));
        let human = cap.human();
        assert_eq!(
            human.matches("Last Sync").count(),
            1,
            "the Sources table's column is the only sync label: a top-level \
             row would say the same thing twice: {human}"
        );
        let age = cfgd_core::humanize_age_since("2026-05-14T11:00:00Z", DAEMON_STATUS_NOW)
            .expect("the fixture stamp is parseable");
        assert!(
            human.contains(&age),
            "the Sources table must carry the humanized age {age}: {human}"
        );
        assert!(
            !human.contains("2026-05-14T11:00:00Z"),
            "no surface renders the raw stamp once its age is computable: {human}"
        );
    }

    // -----------------------------------------------------------------------
    // build_daemon_install_doc — extra branch coverage for windows no-event-log
    // and arbitrary "unknown" platform falling through to systemd default.
    // -----------------------------------------------------------------------

    #[test]
    fn build_daemon_install_doc_unknown_platform_falls_to_systemd_arm() {
        // The `_ =>` arm in build_daemon_install_doc renders systemd hints
        // regardless of the platform string — pin that fallback so a future
        // refactor that introduces explicit platform handling doesn't silently
        // drop the fallback.
        let payload = DaemonInstallOutput {
            platform: "bsd-unknown".to_string(),
            service: "cfgd.service".to_string(),
            path: "/etc/init.d/cfgd".to_string(),
            manager_loads: true,
            started: false,
            running_previous: false,
            windows_event_log: None,
            start_refused: false,
        };
        let (printer, cap) = Printer::for_test_doc();
        let doc =
            build_daemon_install_doc(&payload, cfgd_core::Scope::User, &[], &[], printer.arrow());
        printer.emit(doc);
        let human = cap.human();
        assert!(
            human.contains("systemctl"),
            "unknown platform must fall through to systemd hint: {human}"
        );
    }

    #[test]
    fn build_daemon_install_doc_windows_event_log_none_emits_disabled_hint() {
        let payload = DaemonInstallOutput {
            platform: "windows".to_string(),
            service: "cfgd".to_string(),
            path: "C:/Windows/System32/config/systemprofile/AppData/Local/cfgd/daemon.log"
                .to_string(),
            manager_loads: true,
            started: true,
            running_previous: false,
            windows_event_log: None,
            start_refused: false,
        };
        let (printer, cap) = Printer::for_test_doc();
        let doc =
            build_daemon_install_doc(&payload, cfgd_core::Scope::User, &[], &[], printer.arrow());
        printer.emit(doc);
        let human = cap.human();
        assert!(
            human.contains("Event Log") || human.contains("windowsEventLog"),
            "windows with windows_event_log=None must still render event-log hint: {human}"
        );
    }

    // -----------------------------------------------------------------------
    // build_daemon_uninstall_doc — pin platform-specific detail wording so a
    // future refactor that re-shapes the message doesn't silently change the
    // operator-visible hint.
    // -----------------------------------------------------------------------

    #[test]
    fn build_daemon_uninstall_doc_unknown_platform_falls_to_systemd_default() {
        let payload = DaemonUninstallOutput {
            platform: "bsd-unknown".to_string(),
            service: "cfgd.service".to_string(),
            removed: true,
            stopped: true,
        };
        let (printer, cap) = Printer::for_test_doc();
        let doc = build_daemon_uninstall_doc(&payload, &[], cfgd_core::Scope::User, true);
        printer.emit(doc);
        let human = cap.human();
        assert!(
            human.contains("systemctl"),
            "unknown platform must fall through to systemd disable hint: {human}"
        );
    }

    #[test]
    fn build_daemon_uninstall_doc_includes_ok_status_line() {
        let payload = DaemonUninstallOutput {
            platform: "linux".to_string(),
            service: "cfgd.service".to_string(),
            removed: true,
            stopped: true,
        };
        let (printer, cap) = Printer::for_test_doc();
        let doc = build_daemon_uninstall_doc(&payload, &[], cfgd_core::Scope::User, true);
        printer.emit(doc);
        let human = cap.human();
        assert!(
            human.contains("Removed daemon service"),
            "uninstall must emit the Ok-status confirmation line: {human}"
        );
    }
}
