// Daemon — file watchers, reconciliation loop, sync, notifications, health endpoint, service
// management
//
// Locking convention (enforced by code review, not the compiler):
//   * `DaemonState` lives behind `Arc<tokio::sync::Mutex<_>>`.
//   * Every `.lock().await` MUST drop the guard before any `.await` on
//     network / filesystem / subprocess I/O. The pattern is: acquire,
//     clone out the fields needed, drop the guard, then do work.
//   * Holding the lock across an await would serialize the daemon onto
//     one in-flight request and invites deadlock when handlers call
//     each other. All 19 current `.lock().await` sites follow this rule;
//     new sites must too.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, Write as IoWrite};
#[cfg(unix)]
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
#[cfg(unix)]
use tokio::net::UnixListener;
use tokio::sync::{Mutex, mpsc};

use crate::config::{
    self, CfgdConfig, LOCAL_LAYER, MergedProfile, NotifyMethod, OriginType, ResolvedProfile,
};
use crate::errors::{DaemonError, Result};
use crate::output::Printer;
use crate::providers::{
    FileAction, PackageAction, PackageContext, PackageManager, ProviderRegistry,
};
use crate::reconciler::WholeFiles;
use crate::state::StateStore;

/// A file plan together with the manager that produced it — see
/// [`DaemonHooks::plan_files_with_manager`]. The manager is optional because a
/// hook may own no concrete `FileManager`.
pub type PlannedFiles = (
    Vec<FileAction>,
    Option<Box<dyn crate::providers::FileManager>>,
);

/// Trait for binary-specific operations the daemon needs.
/// The workstation binary (`cfgd`) implements this with concrete provider types.
pub trait DaemonHooks: Send + Sync {
    /// Build a ProviderRegistry with all available providers for this binary.
    fn build_registry(&self, config: &CfgdConfig) -> ProviderRegistry;

    /// Plan file actions by comparing desired vs actual state.
    fn plan_files(&self, config_dir: &Path, resolved: &ResolvedProfile) -> Result<Vec<FileAction>>;

    /// [`Self::plan_files`] plus the file manager that produced the plan, for a
    /// caller that needs both and must not pay two constructions — a manager
    /// carries a config load and a secret-backend build, and the reconcile tick
    /// both plans files and asks what its link-deployed files now hold.
    ///
    /// The default hands back no manager, leaving such a caller with the plan
    /// alone; a binary that owns a concrete `FileManager` overrides this and
    /// implements [`Self::plan_files`] in terms of it. `whole` tells cfgd's line in
    /// an rc file from a change to it.
    fn plan_files_with_manager(
        &self,
        config_dir: &Path,
        resolved: &ResolvedProfile,
        _whole: WholeFiles,
    ) -> Result<PlannedFiles> {
        Ok((self.plan_files(config_dir, resolved)?, None))
    }

    /// A refusal for each file of `delivered` whose rendered content its source
    /// may not deploy, which [`Self::plan_files`] would refuse too. Reads the
    /// files only.
    fn barred_secrets(
        &self,
        _config_dir: &Path,
        _strategy: crate::config::FileStrategy,
        _delivered: crate::source_judge::Delivered<'_>,
    ) -> Vec<crate::errors::CfgdError> {
        Vec::new()
    }

    /// Plan package actions by comparing installed vs desired.
    ///
    /// `cfgd_installed` is the set of cfgd-tracked packages as
    /// `"<manager>/<identity>"` entries; it bounds declarative prune so only
    /// packages cfgd installed are ever removed. The daemon is a full, unscoped
    /// reconcile, so it passes the real tracked set and DOES prune.
    fn plan_packages(
        &self,
        profile: &MergedProfile,
        managers: &[&dyn PackageManager],
        cfgd_installed: &std::collections::HashSet<String>,
        cx: &PackageContext<'_>,
    ) -> Result<Vec<PackageAction>>;

    /// [`Self::plan_packages`] plus what its enumeration observed, as the
    /// [`crate::reconciler::ActualPackages`] the source-decision classification
    /// consumes.
    ///
    /// The default records nothing — a hook that does not capture its
    /// enumeration leaves the classification fail-closed, so nothing
    /// auto-accepts on a guess. The workstation binary overrides this with the
    /// planner's real observation.
    fn plan_packages_observed(
        &self,
        profile: &MergedProfile,
        managers: &[&dyn PackageManager],
        cfgd_installed: &std::collections::HashSet<String>,
        cx: &PackageContext<'_>,
    ) -> Result<(Vec<PackageAction>, crate::reconciler::ActualPackages)> {
        Ok((
            self.plan_packages(profile, managers, cfgd_installed, cx)?,
            crate::reconciler::ActualPackages::default(),
        ))
    }

    /// Extend the registry with custom (user-defined) package managers from the profile.
    fn extend_registry_custom_managers(
        &self,
        registry: &mut ProviderRegistry,
        packages: &config::PackagesSpec,
    );

    /// Build a content-aware file manager for compliance file checks, if this
    /// binary has one. The default returns `None`, leaving the daemon's compliance
    /// file checks at existence + permissions only; binaries that own a concrete
    /// `FileManager` (the workstation agent) override this so daemon-stored
    /// compliance snapshots report content drift exactly as the CLI does. `whole`
    /// is that of [`Self::plan_files_with_manager`].
    fn build_file_manager(
        &self,
        _config_dir: &Path,
        _resolved: &ResolvedProfile,
        _whole: WholeFiles,
    ) -> Result<Option<Box<dyn crate::providers::FileManager>>> {
        Ok(None)
    }

    /// Fold every `<manager>.file` manifest's packages (Brewfile, apt list,
    /// `package.json`, `Cargo.toml`) into `merged.packages`, claiming each under
    /// the layer that declared the manifest.
    ///
    /// The manifest parsers live in the binary that owns the package managers,
    /// so the default folds nothing. A reporting tick calls this so the packages
    /// it declares to the gateway are the ones `cfgd checkin` and
    /// `cfgd compliance` declare.
    fn resolve_manifest_packages(
        &self,
        _config_dir: &Path,
        _merged: &mut MergedProfile,
    ) -> Result<()> {
        Ok(())
    }

    /// Run persisted uninstall scripts for orphaned custom-manager packages and
    /// return the `(manager, package)` rows successfully removed, for the caller to
    /// GC. Default no-op for hooks that don't manage scripted packages.
    fn prune_orphaned_packages(
        &self,
        _orphans: &[crate::providers::OrphanedPackage],
        _cx: &PackageContext<'_>,
    ) -> Vec<(String, String)> {
        Vec::new()
    }
}

/// The module cache root a tick deploys into and judges ownership against.
///
/// The `--cache-dir`-aware root every daemon tick resolves modules from, and
/// the same root `cfgd apply` refuses to start without: a root that does not
/// resolve is refused here too, so the tick that asked skips. [`resolve_daemon_modules`]
/// and `reconcile::reconcile_tick`'s unmanaged-file sweep both call this, so a
/// re-rooted cache dir and the sweep's own idea of it cannot drift apart.
pub(super) fn tick_module_cache(
    scope: crate::Scope,
    over: Option<&Path>,
) -> crate::errors::Result<PathBuf> {
    crate::module_cache_root(over, scope)
}

/// The modules a snapshot or a check-in describes, and whether one was left out.
///
/// A module its source may not deliver is left out together with every module
/// that depends on it, because the machine holds none of what they declare and
/// the report already carries the violation. Every other failure is an `Err`,
/// as [`resolve_daemon_modules`] answers it for the reconcile tick.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_reported_modules(
    registry: &ProviderRegistry,
    requested: &[String],
    config_dir: &Path,
    source_roots: &[crate::modules::SourceModuleRoot],
    installed: Option<&PackageContext<'_>>,
    printer: &Printer,
    scope: crate::Scope,
    cache_dir_override: Option<&Path>,
) -> Result<(Vec<crate::modules::ResolvedModule>, bool)> {
    if requested.is_empty() {
        return Ok((Vec::new(), false));
    }
    let cache_base = tick_module_cache(scope, cache_dir_override)?;
    let delivered: Vec<String> = requested
        .iter()
        .filter(|name| {
            crate::modules::applicable_modules(
                config_dir,
                Some(&cache_base),
                source_roots,
                std::iter::once(*name),
            )
            .iter()
            .all(|module| crate::modules::refuse_barred_module(module, source_roots).is_ok())
        })
        .cloned()
        .collect();
    let modules = resolve_daemon_modules(
        registry,
        &delivered,
        config_dir,
        source_roots,
        installed,
        printer,
        scope,
        cache_dir_override,
    )?;
    Ok((modules, delivered.len() < requested.len()))
}

/// Resolve the modules `requested` names for a daemon tick.
///
/// Builds the platform + available-manager map + module cache base and drives
/// [`crate::modules::resolve_modules`]. The vector is empty only when `requested`
/// is. The reconcile tick asks this for what the profile declares; a snapshot and
/// a check-in ask through [`resolve_reported_modules`].
///
/// FAIL-CLOSED: a module set that does not resolve is an `Err`, and the caller
/// MUST skip what it was about to do. Standing an empty set in for it would tell
/// a reconcile that every module left the config, so it would rewrite the env
/// files without the modules' entries and aliases and resolve their drift, and
/// it would tell a snapshot or a check-in that the machine declares no module.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_daemon_modules(
    registry: &ProviderRegistry,
    requested: &[String],
    config_dir: &Path,
    source_roots: &[crate::modules::SourceModuleRoot],
    installed: Option<&PackageContext<'_>>,
    printer: &Printer,
    scope: crate::Scope,
    cache_dir_override: Option<&Path>,
) -> Result<Vec<crate::modules::ResolvedModule>> {
    if requested.is_empty() {
        return Ok(Vec::new());
    }
    let platform = crate::platform::Platform::current();
    let mgr_map = registry.manager_map();
    let cache_base = tick_module_cache(scope, cache_dir_override)?;
    crate::modules::resolve_modules(
        requested,
        config_dir,
        &cache_base,
        source_roots,
        platform,
        &mgr_map,
        installed,
        printer,
        &|route| {
            // Unattended: a tick that installs a toolchain nobody asked about
            // is the opposite of a confirmation, so no flag, environment
            // variable or config field reaches this answer. Logged once per
            // tick per route, at the one seam that already reports a failed
            // resolution.
            tracing::warn!(
                module = %route.module, package = %route.package, via = %route.via,
                floor = %route.floor, found = %route.found,
                "daemon: declared minVersion needs a manager bootstrap; run `cfgd apply --yes`"
            );
            Ok(crate::modules::FloorAnswer::NobodyToAsk)
        },
    )
}

/// Compose the daemon's local profile with configured sources, CACHE-ONLY.
///
/// The reconcile loop must see the same source-composed desired state every
/// other command does, but the tight tick must never touch the network — the
/// daemon's own repo-sync task handles fetch cadence. So this loads each source
/// from its on-disk cache ([`crate::sources::SourceManager::load_sources_cached`]), warns+skips
/// never-synced sources, then runs the shared [`crate::sources::SourceManager::compose`] path.
/// With no sources configured it returns the local profile unchanged and empty
/// module roots.
///
/// `mode` is [`crate::composition::ConstraintMode::Report`] for the compliance
/// tick, the reconcile tick and the startup check-in, which all report a
/// source-constraint violation to the gateway; the violations come back in
/// [`DaemonComposition::constraint_violations`], and the reconcile tick
/// applies nothing while any stands. The backup timers compose in `Enforce`,
/// which stops on the first violation.
///
/// FAIL-CLOSED: a real compose error — a cached manifest that is malformed,
/// whose signature fails, or (in `Enforce`) whose contribution violates a
/// source constraint — is propagated as an `Err`, and the caller MUST skip the tick.
/// Substituting the LOCAL profile here would be catastrophic: the reconcile is a
/// PRUNING reconcile, so a source-delivered package/module that drops out of the
/// (now local-only) desired set looks like phantom drift and, under
/// `autoApply`, gets UNINSTALLED. A transient cache corruption must never tear
/// down working state. A benign never-synced cache-miss is NOT an error — it is
/// handled inside `load_sources_cached` as warn+skip, so it stays a happy path
/// and reconcile proceeds local-only.
///
/// ONE caller degrades instead of skipping: the backup timer resolution
/// ([`backup::resolve_backup_tasks`]) falls back to the local set and marks it
/// `degraded`. The reasoning above does not transfer to it — a backup prunes
/// only its own recorded runs and writes only into its own destination, so the
/// local set cannot uninstall anything, while skipping would silently stop the
/// machine's backups. The degradation is bounded rather than swallowed: it is
/// visible in the startup banner, it is refused outright on a reload (the
/// running set is kept), and it re-resolves on a timer until it succeeds.
pub(crate) fn compose_daemon_desired_state(
    cfg: &config::CfgdConfig,
    config_dir: &Path,
    local: &ResolvedProfile,
    printer: &Printer,
    scope: crate::Scope,
    cache_dir_override: Option<&Path>,
    mode: crate::composition::ConstraintMode,
) -> Result<DaemonComposition> {
    if cfg.spec.sources.is_empty() {
        return Ok(DaemonComposition {
            resolved: local.clone(),
            source_module_roots: Vec::new(),
            advisories: Vec::new(),
            constraint_violations: Vec::new(),
        });
    }
    let cache_dir = crate::resolve_cache_dir(cache_dir_override, scope)?.join("sources");
    let mut mgr = crate::sources::SourceManager::new(&cache_dir);
    mgr.set_allow_unsigned(cfg.spec.security_effective().allow_unsigned);
    mgr.set_config_dir(config_dir);
    mgr.load_sources_cached(&cfg.spec.sources, printer)?;
    let result = mgr.compose(&cfg.spec.sources, local, mode)?;
    Ok(DaemonComposition {
        resolved: result.resolved,
        source_module_roots: result.source_module_roots,
        advisories: mgr.take_advisories(),
        constraint_violations: result.constraint_violations,
    })
}

/// What judges the sources of `cfg` for a daemon task. Composing reads neither
/// the module bodies nor the links this machine recorded, so every task that
/// composes asks this too.
pub(super) fn daemon_judge<'a>(
    cfg: &CfgdConfig,
    config_dir: &'a Path,
    hooks: &'a dyn DaemonHooks,
    state_dir: Option<&Path>,
    scope: crate::Scope,
    cache_dir: Option<&Path>,
) -> Result<crate::source_judge::SourceJudge<'a>> {
    let strategy = cfg.spec.file_strategy;
    Ok(crate::source_judge::SourceJudge {
        config_dir,
        module_cache: Some(tick_module_cache(scope, cache_dir)?),
        default_strategy: strategy,
        links: crate::state::DeliveryChecks::recorded_at(daemon_state_db(state_dir, scope)),
        content: Box::new(move |delivered| hooks.barred_secrets(config_dir, strategy, delivered)),
    })
}

/// What composing the daemon's desired state produced.
pub(crate) struct DaemonComposition {
    pub(crate) resolved: ResolvedProfile,
    pub(crate) source_module_roots: Vec<crate::modules::SourceModuleRoot>,
    /// The lines the composition printed about its sources, each carrying the
    /// channel it was printed on, kept so a caller REUSING this composition can
    /// re-state them AS THEY WERE SAID. The conditions they describe persist
    /// until someone runs `cfgd sync` (or drops `--allow-unsigned`), and a
    /// warning that stops appearing reads as resolved.
    pub(crate) advisories: Vec<crate::sources::SourceAdvisory>,
    /// The source-constraint violations a `Report` composition collected;
    /// always empty under `Enforce`, where the first one is an `Err`.
    pub(crate) constraint_violations: Vec<crate::composition::ConstraintViolation>,
}

impl DaemonComposition {
    /// The part of it that [`daemon_judge`] judges.
    pub(super) fn delivered(&self) -> crate::source_judge::Delivered<'_> {
        crate::source_judge::Delivered {
            resolved: &self.resolved,
            roots: &self.source_module_roots,
        }
    }

    /// Add the violations that composing in `Report` mode does not see.
    fn judged(
        mut self,
        cfg: &CfgdConfig,
        config_dir: &Path,
        hooks: &dyn DaemonHooks,
        state_dir: Option<&Path>,
        scope: crate::Scope,
        cache_dir: Option<&Path>,
    ) -> Result<Self> {
        if !cfg.spec.sources.is_empty() {
            let mut violations = std::mem::take(&mut self.constraint_violations);
            daemon_judge(cfg, config_dir, hooks, state_dir, scope, cache_dir)?
                .report(self.delivered(), &mut violations);
            self.constraint_violations = violations;
        }
        Ok(self)
    }
}

const DEBOUNCE_MS: u64 = 500;

/// Per-user socket name placed under the resolved runtime directory.
pub const IPC_SOCKET_FILE: &str = "cfgd.sock";

/// Windows IPC endpoint (user scope). Named pipes are kernel objects in the
/// `\\.\pipe\` namespace — per-session, not file-system objects — so the
/// per-user-directory dance Unix needs does not apply here.
#[cfg(windows)]
const WINDOWS_PIPE_PATH: &str = r"\\.\pipe\cfgd";

/// Windows IPC endpoint (system scope). A system-scope daemon runs as a Windows
/// Service and must NOT share a pipe name with a per-user daemon, or a user CLI
/// would connect to (and control) the machine-wide service. A distinct global
/// name keeps the two endpoints separate, mirroring the Unix `/run/cfgd` vs
/// per-user-runtime-dir split.
#[cfg(windows)]
const WINDOWS_SYSTEM_PIPE_PATH: &str = r"\\.\pipe\cfgd-system";

/// Resolve the daemon IPC endpoint.
///
/// Single source of truth shared by the server-side bind (`run_daemon_with`),
/// the client-side connect (`connect_daemon_ipc`), and `cfgd paths`, so all
/// agree on the socket location. Precedence:
/// 1. `CFGD_DAEMON_IPC_PATH`: the override (test harnesses, operators), a
///    leading `~` expanded; with no home directory to resolve it, an error.
/// 2. `cfgd.sock` under [`crate::resolve_runtime_dir`]`(runtime_over)`, honoring the
///    `--runtime-dir` flag / `CFGD_RUNTIME_DIR` env / `$XDG_RUNTIME_DIR/cfgd`
///    (per-user tmpfs on Linux) / `$HOME/.cache/cfgd/runtime` (Linux fallback)
///    / `$HOME/Library/Application Support/cfgd/runtime` (macOS). World-writable
///    `/tmp` is deliberately avoided — see the v0.4.0 hijack-vector audit.
/// 3. Unix last-ditch `/tmp/cfgd.sock` only when home resolution fails entirely
///    (no `$HOME`, no override); the bind path later refuses to listen if the
///    parent dir is not owner-only.
/// 4. Windows: a named-pipe path selected by `scope` (per-session kernel object,
///    so the per-user-directory dance does not apply) — `\\.\pipe\cfgd` for user
///    scope, `\\.\pipe\cfgd-system` for the system service so the two never
///    collide.
///
/// `runtime_over` is the explicit `--runtime-dir` override; pass `None` to take
/// the env/default. `scope` selects the per-user vs system runtime root so the
/// system socket lives under `/run/cfgd`. Bind and connect agree automatically
/// under env/default; a user passing `--runtime-dir`/`--scope system` must pass it
/// consistently to both sides.
pub fn resolve_default_ipc_path(
    runtime_over: Option<&Path>,
    scope: crate::Scope,
) -> Result<PathBuf> {
    if let Some(override_path) = crate::dir_env_os(crate::CFGD_DAEMON_IPC_PATH_ENV) {
        // home-refusal-ok: the daemon's socket: the daemon refuses it at start and a client probe
        // reads no home as no daemon
        return crate::expand_tilde(Path::new(&override_path), "daemon socket");
    }
    #[cfg(unix)]
    {
        Ok(crate::resolve_runtime_dir(runtime_over, scope)?
            .map(|dir| dir.join(IPC_SOCKET_FILE))
            .unwrap_or_else(|| PathBuf::from("/tmp/cfgd.sock")))
    }
    #[cfg(windows)]
    {
        // The runtime dir is irrelevant to named pipes (kernel objects, not
        // filesystem paths), but scope still selects the namespace: a system
        // service and a per-user daemon must resolve to distinct pipe names so a
        // user CLI never connects to the machine-wide service.
        let _ = runtime_over;
        Ok(if scope.is_system() {
            PathBuf::from(WINDOWS_SYSTEM_PIPE_PATH)
        } else {
            PathBuf::from(WINDOWS_PIPE_PATH)
        })
    }
}
/// The reconcile interval a daemon runs at when `spec.daemon.reconcile.interval`
/// is unset — also the staleness threshold `cfgd status`'s recorded-state
/// header compares its last-scan age against: on a machine with a live daemon
/// this is exactly how far behind "now" the recorded state can be and still be
/// current, so a `status` reading past it is worth a hint toward `--scan`.
pub const DEFAULT_RECONCILE_SECS: u64 = 300; // 5m
#[cfg(unix)]
const LAUNCHD_LABEL: &str = "com.cfgd.daemon";
#[cfg(unix)]
const LAUNCHD_AGENTS_DIR: &str = "Library/LaunchAgents";
#[cfg(unix)]
const LAUNCHD_DAEMONS_DIR: &str = "/Library/LaunchDaemons";
#[cfg(unix)]
const SYSTEMD_USER_DIR: &str = ".config/systemd/user";
#[cfg(unix)]
const SYSTEMD_SYSTEM_DIR: &str = "/etc/systemd/system";

// --- Sync Task ---

pub(super) struct SyncTask {
    source_name: String,
    repo_path: PathBuf,
    auto_pull: bool,
    auto_push: bool,
    auto_apply: bool,
    interval: Duration,
    last_synced: Option<Instant>,
    /// When true, verify commit signatures after pull (source requires it).
    require_signed_commits: bool,
    /// When true, skip signature verification (global allow-unsigned).
    allow_unsigned: bool,
    /// The config directory whose `sources.lock` records the approved commit,
    /// for a subscribed source; `None` for the config repository itself.
    approvals: Option<PathBuf>,
}

// --- Reconcile Task (per-module or default) ---

pub(super) struct ReconcileTask {
    /// Module name, or `"__default__"` for non-patched resources.
    entity: String,
    interval: Duration,
    auto_apply: bool,
    drift_policy: config::DriftPolicy,
    last_reconciled: Option<Instant>,
}

// --- Per-source status ---

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceStatus {
    pub name: String,
    pub last_sync: Option<String>,
    /// Outstanding drift attributable to THIS source, or `None` for "cannot
    /// say".
    ///
    /// Nothing fills it today, and the `Drift` column it feeds is dropped from
    /// every render as a result (`Table::without_unfillable_columns`). Drift is
    /// recorded per RESOURCE and the resource's declaring layer is not on the
    /// row: four of the seven action kinds hardcode `LOCAL_LAYER` as their
    /// origin, and the file watcher records with no origin at all, so a count
    /// derived from what is stored would attribute a `team` module's script to
    /// `local`. The machine-wide total lives on
    /// [`DaemonStatusResponse::drift_count`] and is stated once, in the header.
    #[serde(default)]
    pub drift_count: Option<u32>,
    pub status: String,
    /// The commit the source's checkout is at, full length: seeded from the
    /// repository HEAD when the daemon starts and moved by every pull the
    /// sync tick accepts. The `Commit` column renders it through
    /// `short_commit`; the payload keeps the whole id. `None` is "not a
    /// repository" (a `local` layer that is not under git), never "unknown
    /// commit".
    #[serde(default)]
    pub last_commit: Option<String>,
}

// --- Shared Daemon State ---

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonStatusResponse {
    pub running: bool,
    pub pid: u32,
    pub uptime_secs: u64,
    pub last_reconcile: Option<String>,
    pub last_sync: Option<String>,
    pub drift_count: u32,
    pub sources: Vec<SourceStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_available: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub module_reconcile: Vec<ModuleReconcileStatus>,
    /// The cadence the running loop is actually on — the shortest of the
    /// resolved per-module reconcile intervals, re-read after every SIGHUP
    /// reload. `None` from a daemon that predates the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconcile_interval_secs: Option<u64>,
    /// The shortest of the resolved per-source sync intervals, on the same
    /// terms as [`Self::reconcile_interval_secs`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_interval_secs: Option<u64>,
    /// The config file the running loop was started against, POSIX-folded, and
    /// the profile it resolved. Every other surface reporting on a machine's
    /// configuration opens with the pair (`cfgd status`, every run header);
    /// the daemon is the one that runs unattended, so a dashboard that cannot
    /// say WHICH config the loop is reconciling is the one that most needs to.
    /// `None` from a daemon that predates the fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// What selected `profile`: `flag`, `env`, the `spec.hostProfiles` entry
    /// (`hostProfiles:<entry>`, with ` (unbound)` before the first writing run
    /// records it), or `spec.profile`. Absent when no profile is selected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_reason: Option<String>,
    /// Every module that profile resolves to, in the resolver's own order —
    /// the row every other surface reporting on a resolved profile opens with,
    /// derived through the same [`crate::output::HeaderModule::of_resolved`]
    /// they read. Written by the reconcile tick, so it is empty until the
    /// first one completes, and from a profile that resolves to none.
    ///
    /// Not a duplicate of [`Self::module_reconcile`], which lists only the
    /// modules whose resolved reconcile settings earned them a dedicated timer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modules: Vec<crate::output::HeaderModule>,
    /// The resolved profile's `inherits:` chain, nearest parent first — the
    /// same fact [`Self::modules`] is to `HeaderModule::of_resolved`, read off
    /// [`crate::config::ResolvedProfile::inherits_chain`] by the reconcile
    /// tick that wrote [`Self::profile`]. Empty for a profile that declares no
    /// `inherits:`, and from a daemon that predates the field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profile_inherits: Vec<String>,
    /// Why the loop is skipping its reconcile ticks: the profile-wide tick's
    /// cause, or the first module's when only a module on its own interval is
    /// skipped. Absent once that tick reconciles again, and from a daemon that
    /// predates the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<TickError>,
}

/// The cause of a run of skipped reconcile ticks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TickError {
    pub message: String,
    /// When the first tick this cause skipped ran.
    pub since: String,
    /// The module whose own tick is skipped; absent for the profile-wide one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleReconcileStatus {
    pub name: String,
    pub interval: String,
    pub auto_apply: bool,
    pub drift_policy: String,
    pub last_reconcile: Option<String>,
}

pub(super) struct DaemonState {
    started_at: Instant,
    last_reconcile: Option<String>,
    last_sync: Option<String>,
    drift_count: u32,
    sources: Vec<SourceStatus>,
    // Seeded once at startup from what `run_daemon` was invoked with; a SIGHUP
    // reload re-reads the same file. `profile` moves with the selection each
    // profile-wide tick makes.
    config_path: Option<String>,
    pub(super) profile: Option<String>,
    pub(super) profile_reason: Option<String>,
    pub(super) modules: Vec<crate::output::HeaderModule>,
    pub(super) profile_inherits: Vec<String>,
    // The `spec.sources[]` subscriptions the config declares
    // (`ComposedSource::from_declared`), in declaration order — seeded at
    // startup and re-stated by every reconcile tick, so an unattended run names
    // where its configuration comes from whether or not this machine has synced
    // and whichever profile the last tick resolved.
    pub(super) composed_sources: Vec<crate::reconciler::ComposedSource>,
    update_available: Option<String>,
    // The stale-skill signature ("user:N,project:M") last surfaced via the
    // notifier, so the consolidated skill-stale notice fires at most once per
    // distinct staleness state (not on every check tick).
    skills_stale_notified: Option<String>,
    module_last_reconcile: HashMap<String, String>,
    // Why each scope's last tick was skipped, keyed by the module on its own
    // interval or `None` for the profile-wide tick, which sorts first.
    tick_errors: BTreeMap<Option<String>, TickError>,
    // State DB path the `/drift` endpoint should read. `None` means "no store"
    // (used in tests so endpoint returns empty events without touching the
    // user's real `~/.local/state/cfgd/state.db`).
    store_path: Option<PathBuf>,
    // The pump cadences, held as the live handles the loop itself reads rather
    // than as copies taken at startup: SIGHUP rewrites both in place, and an
    // interval reported from a copy describes a timer that is no longer running.
    reconcile_secs: Option<Arc<std::sync::atomic::AtomicU64>>,
    sync_secs: Option<Arc<std::sync::atomic::AtomicU64>>,
    /// Raised by a check-in whose answer changed the cluster-owned backup
    /// cadences, so the loop re-resolves its timer set.
    ///
    /// A notification rather than a flag: the backup branch parks on the
    /// soonest fire, which is hours away on a nightly unit, and a set the
    /// operator just rescheduled must not wait out the deadline it is being
    /// replaced. It lives here because the check-in runs inside a blocking
    /// reconcile tick, which holds this state and nothing else the loop owns.
    backup_reresolve: Arc<tokio::sync::Notify>,
    /// Raised by a profile-wide tick that selected a different profile than
    /// the one before it, so the loop re-derives the watch list, the
    /// per-module reconcile tasks and the backup timers from the new one and
    /// takes a compliance snapshot under it.
    selection_moved: Arc<tokio::sync::Notify>,
    /// The snapshot the last compliance tick collected, which the reconcile
    /// tick's check-in reports.
    ///
    /// Held in memory: the store's newest row can be one `cfgd compliance
    /// --profile other` wrote, or one a previous configuration left, and neither
    /// describes what this daemon observes. `None` until the first compliance
    /// tick, and again after a tick that could not collect one.
    pub(super) reported_compliance: Option<Arc<crate::compliance::ComplianceSnapshot>>,
}

impl DaemonState {
    fn new() -> Self {
        Self {
            started_at: Instant::now(),
            last_reconcile: None,
            last_sync: None,
            drift_count: 0,
            sources: vec![SourceStatus {
                name: LOCAL_LAYER.to_string(),
                last_sync: None,
                drift_count: None,
                status: "active".to_string(),
                last_commit: None,
            }],
            config_path: None,
            profile: None,
            profile_reason: None,
            modules: Vec::new(),
            profile_inherits: Vec::new(),
            composed_sources: Vec::new(),
            update_available: None,
            skills_stale_notified: None,
            module_last_reconcile: HashMap::new(),
            tick_errors: BTreeMap::new(),
            store_path: None,
            reconcile_secs: None,
            sync_secs: None,
            backup_reresolve: Arc::new(tokio::sync::Notify::new()),
            selection_moved: Arc::new(tokio::sync::Notify::new()),
            reported_compliance: None,
        }
    }

    /// Record why the tick of `scope` was skipped. `false` when that cause is
    /// already on record, for this scope or another, and so already notified.
    fn tick_skipped(&mut self, scope: Option<String>, message: String) -> bool {
        let known = self.tick_errors.values().any(|e| e.message == message);
        if self
            .tick_errors
            .get(&scope)
            .is_none_or(|held| held.message != message)
        {
            let error = TickError {
                message,
                since: crate::utc_now_iso8601(),
                module: scope.clone(),
            };
            self.tick_errors.insert(scope, error);
        }
        !known
    }

    /// Forget the skipped ticks of `scope`, which has reconciled. A
    /// profile-wide tick also forgets the modules it no longer resolves, whose
    /// own ticks have ended.
    fn tick_reconciled(&mut self, scope: Option<&str>) {
        match scope {
            Some(_) => {
                self.tick_errors.remove(&scope.map(str::to_string));
            }
            None => {
                let modules = &self.modules;
                self.tick_errors.retain(|module, _| {
                    module
                        .as_ref()
                        .is_some_and(|name| modules.iter().any(|m| m.name == *name))
                });
            }
        }
    }

    /// Forget the skipped ticks of every module `tasks` gives no timer: the
    /// profile-wide tick reconciles it from now on and reports its errors.
    fn keep_timed_errors(&mut self, tasks: &[ReconcileTask]) {
        self.tick_errors.retain(|module, _| {
            module
                .as_ref()
                .is_none_or(|name| tasks.iter().any(|task| task.entity == *name))
        });
    }

    /// The handle both ends of the re-resolve signal take: the loop awaits it,
    /// a check-in that moved the cadences raises it.
    pub(super) fn backup_reresolve(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.backup_reresolve)
    }

    /// The handle both ends of the selection signal take: the loop awaits it,
    /// a tick that moved the profile raises it.
    pub(super) fn selection_moved(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.selection_moved)
    }

    fn with_store_path(mut self, path: PathBuf) -> Self {
        self.store_path = Some(path);
        self
    }

    fn set_interval_handles(
        &mut self,
        reconcile_secs: Arc<std::sync::atomic::AtomicU64>,
        sync_secs: Arc<std::sync::atomic::AtomicU64>,
    ) {
        self.reconcile_secs = Some(reconcile_secs);
        self.sync_secs = Some(sync_secs);
    }

    #[cfg(test)]
    pub(super) fn store_path_for_test(&self) -> Option<&Path> {
        self.store_path.as_deref()
    }

    fn to_response(&self) -> DaemonStatusResponse {
        DaemonStatusResponse {
            running: true,
            pid: std::process::id(),
            uptime_secs: self.started_at.elapsed().as_secs(),
            last_reconcile: self.last_reconcile.clone(),
            last_sync: self.last_sync.clone(),
            drift_count: self.drift_count,
            sources: self.sources.clone(),
            update_available: self.update_available.clone(),
            module_reconcile: vec![],
            reconcile_interval_secs: self
                .reconcile_secs
                .as_ref()
                .map(|v| v.load(std::sync::atomic::Ordering::Relaxed)),
            sync_interval_secs: self
                .sync_secs
                .as_ref()
                .map(|v| v.load(std::sync::atomic::Ordering::Relaxed)),
            config_path: self.config_path.clone(),
            profile: self.profile.clone(),
            profile_reason: self.profile_reason.clone(),
            modules: self.modules.clone(),
            profile_inherits: self.profile_inherits.clone(),
            last_error: self.tick_errors.values().next().cloned(),
        }
    }
}

// --- Notifier ---

pub(super) struct Notifier {
    method: NotifyMethod,
    webhook_url: Option<String>,
    /// Test-only sink capturing every `(title, message)` dispatched. Lets tests
    /// assert an alert was raised without scraping tracing output across the
    /// `spawn_blocking` thread boundary (where a thread-local log subscriber
    /// cannot see it). Absent from release builds — zero production cost.
    #[cfg(test)]
    captured: std::sync::Mutex<Vec<(String, String)>>,
}

/// Upper bound on a single desktop-notification attempt before the notifier
/// gives up and falls back to stdout. `notify_rust::show()` blocks on the OS
/// notification service and can hang indefinitely in a headless session, so
/// this bound keeps a drift notification from ever stalling the reconcile loop.
const DESKTOP_NOTIFY_TIMEOUT: Duration = Duration::from_secs(5);

impl Notifier {
    fn new(method: NotifyMethod, webhook_url: Option<String>) -> Self {
        Self {
            method,
            webhook_url,
            #[cfg(test)]
            captured: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Drain the captured `(title, message)` notifications (test-only).
    #[cfg(test)]
    fn captured(&self) -> Vec<(String, String)> {
        self.captured.lock().map(|c| c.clone()).unwrap_or_default()
    }

    fn notify(&self, title: &str, message: &str) {
        #[cfg(test)]
        if let Ok(mut c) = self.captured.lock() {
            c.push((title.to_string(), message.to_string()));
        }
        match self.method {
            NotifyMethod::Desktop => self.notify_desktop(title, message),
            NotifyMethod::Stdout => self.notify_stdout(title, message),
            NotifyMethod::Webhook => self.notify_webhook(title, message),
        }
    }

    fn notify_desktop(&self, title: &str, message: &str) {
        // `notify_rust::show()` blocks on the OS notification service. In a
        // headless session (no GUI login, or a wedged Notification Center) it
        // can block indefinitely instead of returning an error, so the
        // Err→stdout fallback below never fires and the caller — the reconcile
        // loop — stalls. Run the attempt on a detached thread bounded by
        // DESKTOP_NOTIFY_TIMEOUT so the notifier always returns: fall back to
        // stdout on either an error or a timeout.
        let (tx, rx) = std::sync::mpsc::channel();
        let title_owned = title.to_string();
        let message_owned = message.to_string();
        std::thread::spawn(move || {
            let outcome = notify_rust::Notification::new()
                .summary(&title_owned)
                .body(&message_owned)
                .appname("cfgd")
                .show()
                .map(|_| ())
                .map_err(|e| e.to_string());
            // The receiver is gone once the timeout below fires; ignore the drop.
            let _ = tx.send(outcome);
        });

        match rx.recv_timeout(DESKTOP_NOTIFY_TIMEOUT) {
            Ok(Ok(())) => tracing::debug!(title = %title, "daemon: desktop notification sent"),
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "daemon: desktop notification failed, falling back to the log");
                self.notify_stdout(title, message);
            }
            Err(_) => {
                tracing::warn!(
                    timeout_secs = DESKTOP_NOTIFY_TIMEOUT.as_secs(),
                    "daemon: desktop notification timed out, falling back to the log"
                );
                self.notify_stdout(title, message);
            }
        }
    }

    fn notify_stdout(&self, title: &str, message: &str) {
        tracing::info!("daemon: {title} — {message}");
    }

    fn notify_webhook(&self, title: &str, message: &str) {
        let Some(ref url) = self.webhook_url else {
            tracing::warn!("daemon: webhook notification requested but no webhook-url configured");
            return;
        };

        let url = url.clone();
        let body = build_webhook_payload(title, message, &crate::utc_now_iso8601());

        // Run webhook POST via spawn_blocking (uses tokio's bounded threadpool)
        // spawn-blocking-ok: closure resolves no home paths (HTTP POST to a pre-built URL)
        tokio::task::spawn_blocking(move || post_webhook(&url, &body));
    }
}

/// Post one webhook notification and log how it went.
pub(super) fn post_webhook(url: &str, body: &str) {
    match crate::http::http_agent(crate::http::HTTP_WEBHOOK_TIMEOUT)
        .post(url)
        .header("Content-Type", "application/json")
        .send(body)
    {
        Ok(_) => {
            tracing::debug!(url = %crate::display_url(url), "daemon: webhook notification sent")
        }
        Err(e) => {
            tracing::warn!(error = %crate::display_urls_in(&e.to_string()), "daemon: webhook notification failed")
        }
    }
}

/// Build the JSON payload posted by `Notifier::notify_webhook`. Split out so
/// the schema is testable without spawning a tokio thread or hitting the
/// network. The `timestamp_iso` is injected so tests get deterministic
/// output rather than `utc_now_iso8601()` at call time.
pub(super) fn build_webhook_payload(title: &str, message: &str, timestamp_iso: &str) -> String {
    serde_json::json!({
        "event": title,
        "message": message,
        "timestamp": timestamp_iso,
        "source": "cfgd",
    })
    .to_string()
}

// --- Submodule declarations ---

mod backup;
mod checkin;
mod daemon_config;
mod drift;
mod git;
mod health_ipc;
mod reconcile;
mod runner;
mod service;
mod sync;

/// The daemon's own periodic check-in, for the pin that reads it beside the
/// CLI's: the two are separate crates, and only a test holding both can say
/// they do the same thing with a configuration the gateway pushed.
#[cfg(any(test, feature = "test-helpers"))]
pub use checkin::{CheckinOutcome, try_server_checkin};
pub(crate) mod tick_cache;

#[cfg(test)]
mod tests;

use backup::BackupTimers;
use checkin::*;
use daemon_config::*;
use git::*;
use health_ipc::*;
use reconcile::*;
use runner::*;

// --- Public re-exports (preserve crate::daemon::<name> API) ---

pub use git::{
    PullFailure, PullFailureKind, PullOutcome, RefMovement, git_pull_sync, is_git_repository,
    pull_failure_summary,
};
pub use health_ipc::query_daemon_status;
pub use service::{
    InstalledService, ServiceNote, ServiceResult, StartedService, UninstalledService,
    WINDOWS_SERVICE_RESTART, WindowsStart, WindowsStop, install_daemon_service,
    run_as_windows_service, service_binpath_argv, start_daemon_service, uninstall_daemon_service,
    windows_marked_for_deletion_note, windows_reread_failed_note, windows_start_report,
    windows_stop_report,
};
#[cfg(unix)]
pub use service::{launchd_disabled_note, launchd_running_previous_note};

// --- Pre-loop setup (synchronous; pulled out so the SETUP arms are unit-testable) ---

/// Bundle of values built up from config + profile resolution before the
/// daemon loop spawns its watcher, health server, and timer pumps.
///
/// Constructed by [`build_pre_loop_setup`]. Tests can drive that function
/// against tempdir fixtures and assert on the populated fields without the
/// rest of `run_daemon`'s side-effect machinery (mpsc pumps, signal handlers,
/// Unix socket binds, network startup check-ins).
pub(super) struct PreLoopSetup {
    pub cfg: CfgdConfig,
    pub parsed: ParsedDaemonConfig,
    pub notifier: Arc<Notifier>,
    pub compliance_config: Option<config::ComplianceConfig>,
    pub compliance_interval: Option<Duration>,
    pub config_dir: PathBuf,
    pub sync_tasks: Vec<SyncTask>,
    pub initial_source_status: Vec<SourceStatus>,
    /// The config directory's HEAD, when it is a repository: what the `local`
    /// row's `Commit` column reads before the first pull moves it.
    pub local_head_commit: Option<String>,
    pub managed_paths: Vec<PathBuf>,
    pub reconcile_tasks: Vec<ReconcileTask>,
    /// One timer per SCHEDULED `spec.backups[]` entry, plus the re-resolve
    /// deadline a degraded resolution arms. Schedule-less entries are absent —
    /// those run during `cfgd apply`.
    pub backup_timers: BackupTimers,
    pub shortest_reconcile: Duration,
    pub shortest_sync: Duration,
    pub server_checkin_url: Option<String>,
    /// The profile the loop selected ([`config::select_profile`]'s order), and
    /// what selected it, for `daemon status` to name beside the config path.
    /// `None` when nothing selects one: every task then skips.
    pub selection: config::ProfileSelection,
}

/// What the loop derives from the selected profile and holds between ticks.
pub(super) struct ProfileTasks {
    pub managed_paths: Vec<PathBuf>,
    pub reconcile_tasks: Vec<ReconcileTask>,
}

/// The managed file targets and the reconcile tasks `profile` stands for under
/// `cfg`: the pre-loop setup derives them once, and the loop again whenever a
/// tick selects a different profile or a SIGHUP reloads the config.
pub(super) fn derive_profile_tasks(
    config_path: &Path,
    cfg: &CfgdConfig,
    profile: Option<&str>,
) -> ProfileTasks {
    let daemon_cfg = cfg.spec.daemon_effective();
    let parsed = parse_daemon_config(daemon_cfg);
    let profiles_dir = profiles_dir_for(config_path);
    let resolved_profile =
        profile.and_then(|name| config::resolve_profile(name, &profiles_dir).ok());
    let profile_chain: Vec<String> = match (&resolved_profile, profile) {
        (Some(r), _) => r.layers.iter().map(|l| l.profile_name.clone()).collect(),
        (None, Some(name)) => vec![name.to_string()],
        (None, None) => Vec::new(),
    };
    let chain_refs: Vec<&str> = profile_chain.iter().map(|s| s.as_str()).collect();
    ProfileTasks {
        managed_paths: discover_managed_paths(config_path, profile),
        reconcile_tasks: build_reconcile_tasks(
            daemon_cfg,
            resolved_profile.as_ref(),
            &chain_refs,
            parsed.reconcile_interval,
            parsed.auto_apply,
        ),
    }
}

/// Build everything `run_daemon` needs before it starts spawning tasks.
///
/// This is purely synchronous: config load + profile resolution + pure
/// helpers from `daemon_config`, `checkin`, and `reconcile` submodules. No
/// sockets, no spawned tasks, no network. Production callers use this from
/// `run_daemon`; tests use it to exercise the SETUP arms directly.
pub(super) fn build_pre_loop_setup(
    config_path: &Path,
    profile_override: Option<&crate::config::ProfileOverride>,
    hooks: &dyn DaemonHooks,
    scope: crate::Scope,
    printer: &Printer,
    state_dir: Option<&Path>,
    cache_dir: Option<&Path>,
) -> Result<PreLoopSetup> {
    let mut cfg = config::load_config(config_path)?;
    // Once per process lifetime, not per reconcile tick: the daemon reloads
    // config on every tick to detect drift, and re-draining there would repeat
    // the same notice every interval for as long as the daemon runs.
    cfg.drain_deprecations(printer);
    let daemon_cfg = cfg.spec.daemon_effective().clone();
    let parsed = parse_daemon_config(&daemon_cfg);
    let notifier = Arc::new(Notifier::new(
        parsed.notify_method.clone(),
        parsed.webhook_url.clone(),
    ));

    let compliance_config = cfg.spec.compliance.clone();
    let compliance_interval = compliance_config
        .as_ref()
        .filter(|c| c.enabled)
        .and_then(|c| crate::parse_duration_str(&c.interval).ok());

    let config_dir = config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let allow_unsigned = cfg.spec.security_effective().allow_unsigned;

    let source_cache_dir = match crate::resolve_cache_dir(cache_dir, scope) {
        Ok(dir) => dir.join("sources"),
        Err(e) if !cfg.spec.sources.is_empty() => return Err(e),
        // With no source to sync nothing reads it.
        Err(_) => PathBuf::new(),
    };
    let sync_tasks = build_sync_tasks(
        &config_dir,
        &parsed,
        &cfg.spec.sources,
        allow_unsigned,
        &source_cache_dir,
        |source_dir| {
            crate::sources::detect_source_manifest(source_dir)
                .ok()
                .flatten()
                .map(|m| m.spec.policy.constraints.require_signed_commits)
        },
    );
    let initial_source_status = build_initial_source_status(&cfg.spec.sources, &source_cache_dir);
    let local_head_commit = crate::sources::SourceManager::head_commit(&config_dir);

    let db = daemon_state_db(state_dir, scope);
    let selection = config::read_selection(&cfg.spec, profile_override, db.as_deref(), config_path);
    log_selection(WATCH_LIST_TASK, config_path, &selection);
    let ProfileTasks {
        managed_paths,
        reconcile_tasks,
    } = derive_profile_tasks(config_path, &cfg, selection.name.as_deref());

    let shortest_reconcile = reconcile_tasks
        .iter()
        .map(|t| t.interval)
        .min()
        .unwrap_or(parsed.reconcile_interval);
    let shortest_sync = sync_tasks
        .iter()
        .map(|t| t.interval)
        .min()
        .unwrap_or(parsed.sync_interval);

    let now = std::time::Instant::now();
    // Both failure shapes arm the retry, because startup has no prior timer set
    // to fall back on: a profile that will not resolve yet (saved mid-edit, or
    // owed by a source the sync task is about to fetch) costs every timer until
    // it does, and only the retry gets them back without a restart. The reconcile
    // path reports the same profile failure every tick, so the retry stays quiet
    // in `tracing` rather than repeating it on the operator's terminal.
    let backup_timers = match backup::resolve_backup_tasks(
        &cfg,
        config_path,
        profile_override,
        hooks,
        printer,
        scope,
        state_dir,
        cache_dir,
        now,
    ) {
        Ok(resolved) => BackupTimers::new(resolved, now),
        Err(e) => {
            tracing::warn!(
                error = %e,
                "daemon: backup timers — profile resolution failed, no scheduled backups installed, retrying"
            );
            BackupTimers::empty_with_retry(now)
        }
    };

    let server_checkin_url = find_server_url(&cfg);

    Ok(PreLoopSetup {
        cfg,
        parsed,
        notifier,
        compliance_config,
        compliance_interval,
        config_dir,
        sync_tasks,
        initial_source_status,
        local_head_commit,
        managed_paths,
        reconcile_tasks,
        backup_timers,
        shortest_reconcile,
        shortest_sync,
        server_checkin_url,
        selection,
    })
}

/// One compliance tick and then one reconcile tick of the daemon loop, over a
/// config on disk, with the check-in each tick makes. Only a test holding the
/// workstation hooks as well as the CLI can say that the daemon and
/// `cfgd checkin` post the same payload for one machine, and those hooks live
/// in the `cfgd` crate.
#[cfg(any(test, feature = "test-helpers"))]
pub async fn run_compliance_and_reconcile_ticks(
    config_path: &Path,
    hooks: Arc<dyn DaemonHooks>,
    state_dir: &Path,
    cache_dir: Option<&Path>,
) -> Result<()> {
    let (ctx, mut setup) = loop_for_test(config_path, hooks, state_dir, cache_dir)?;
    handle_compliance_tick(&ctx).await?;
    handle_reconcile_tick(&ctx, &mut setup.reconcile_tasks).await
}

/// One sync tick of the daemon loop, over a config on disk.
#[cfg(any(test, feature = "test-helpers"))]
pub async fn run_sync_tick(
    config_path: &Path,
    hooks: Arc<dyn DaemonHooks>,
    state_dir: &Path,
    cache_dir: Option<&Path>,
) -> Result<()> {
    let (ctx, mut setup) = loop_for_test(config_path, hooks, state_dir, cache_dir)?;
    handle_sync_tick(&ctx, &mut setup.sync_tasks, &mut PullEchoes::default()).await
}

#[cfg(any(test, feature = "test-helpers"))]
fn loop_for_test(
    config_path: &Path,
    hooks: Arc<dyn DaemonHooks>,
    state_dir: &Path,
    cache_dir: Option<&Path>,
) -> Result<(DaemonLoopContext, PreLoopSetup)> {
    let printer = Arc::new(crate::test_helpers::test_printer());
    let scope = crate::Scope::User;
    let setup = build_pre_loop_setup(
        config_path,
        None,
        &*hooks,
        scope,
        &printer,
        Some(state_dir),
        cache_dir,
    )?;
    let ctx = DaemonLoopContext {
        update_policy_override: None,
        state: Arc::new(Mutex::new(DaemonState::new())),
        abort: Arc::new(crate::AbortFlag::new()),
        hooks,
        notifier: Arc::clone(&setup.notifier),
        config_path: config_path.to_path_buf(),
        profile_override: None,
        on_change_reconcile: setup.parsed.on_change_reconcile,
        notify_on_drift: setup.parsed.notify_on_drift,
        compliance_config: setup.compliance_config.clone(),
        printer,
        state_dir_override: Some(state_dir.to_path_buf()),
        explicit_state_dir: true,
        cache_dir_override: cache_dir.map(Path::to_path_buf),
        managed_paths: WatchList::fixed(setup.managed_paths.clone()),
        scope,
        cfgd_version: env!("CARGO_PKG_VERSION").to_string(),
        tick_cache: Arc::new(tick_cache::TickCache::new()),
    };
    Ok((ctx, setup))
}

// --- Main Daemon Entry Point ---

/// The directory roots a caller relocates when the process-level `--runtime-dir`
/// / `--state-dir` / `--cache-dir` flags are set. `None` for any of them falls
/// through to its env var (`CFGD_RUNTIME_DIR` / `CFGD_STATE_DIR` /
/// `CFGD_CACHE_DIR`), then to the scope default.
#[derive(Debug, Clone, Default)]
pub struct DaemonDirOverrides {
    pub runtime_dir: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
    /// Threaded to every source/module cache resolution the reconcile loop
    /// makes, so a daemon started with `--cache-dir` reads the SAME cache every
    /// non-daemon verb already honors through `resolve_cache_dir` — a daemon
    /// silently resolving the default cache while `cfgd sync` fills a caller-named
    /// one would compose sources whose checkout the reconcile loop never sees.
    pub cache_dir: Option<PathBuf>,
}

/// `cfgd_version` is the running binary's `env!("CARGO_PKG_VERSION")` — the
/// daemon's self-update check and skill-staleness probes compare against the
/// binary that is actually running, never cfgd-core's own crate version (the
/// crates version independently).
///
/// `update_policy` is the posture the starting invocation named
/// (`--update-policy`, which clap fills from `CFGD_UPDATE_POLICY`). `Some`
/// replaces `spec.update.policy` on every version tick for the life of the
/// daemon; `None` leaves each tick reading the policy off the config file, so
/// editing it retunes a running daemon.
#[allow(clippy::too_many_arguments)]
pub async fn run_daemon(
    config_path: PathBuf,
    profile_override: Option<crate::config::ProfileOverride>,
    dirs: DaemonDirOverrides,
    printer: Arc<Printer>,
    hooks: Arc<dyn DaemonHooks>,
    scope: crate::Scope,
    update_policy: Option<crate::config::UpdatePolicy>,
    cfgd_version: &str,
) -> Result<()> {
    run_daemon_with(
        config_path,
        profile_override,
        printer,
        hooks,
        cli_run_overrides(dirs, scope, update_policy)?,
        cfgd_version,
    )
    .await
}

/// Turn the process-level directory flags into [`DaemonRunOverrides`].
///
/// Resolves the bind socket once here so the `--runtime-dir` flag reaches the
/// daemon (env/default when `None`); the client side resolves identically via
/// [`resolve_default_ipc_path`].
///
/// `--state-dir` rides this route deliberately: without it the loop falls through to
/// `default_state_dir_for(scope)`, which honors `CFGD_STATE_DIR` but NOT the
/// flag — so a `cfgd --state-dir X daemon` would write its drift events,
/// backups, and apply lock somewhere `cfgd --state-dir X status` never looks,
/// and the CLI and daemon apply locks would stop mutually excluding.
///
/// Split out of [`run_daemon`] so the flag plumbing is testable without
/// starting a loop that binds a real socket.
pub(super) fn cli_run_overrides(
    dirs: DaemonDirOverrides,
    scope: crate::Scope,
    update_policy: Option<crate::config::UpdatePolicy>,
) -> Result<DaemonRunOverrides> {
    Ok(DaemonRunOverrides {
        ipc_path: Some(resolve_default_ipc_path(
            dirs.runtime_dir.as_deref(),
            scope,
        )?),
        state_dir_override: dirs.state_dir,
        cache_dir_override: dirs.cache_dir,
        scope,
        update_policy,
        ..DaemonRunOverrides::default()
    })
}

/// Test-shaped knobs for [`run_daemon_with`]. Production callers go through
/// [`run_daemon`] which uses `DaemonRunOverrides::default()` and matches the
/// pre-refactor behaviour byte-for-byte. Tests set the fields they need to
/// bypass real-world side effects:
///
/// * `ipc_path` — point the health socket / already-running check at a
///   tempdir so concurrent tests don't fight over the per-user runtime
///   socket resolved by [`resolve_default_ipc_path`].
/// * `state_dir_override` — redirect both the `DaemonState` store path and
///   the per-tick `handle_reconcile` / `handle_compliance_snapshot` state
///   dir to a tempdir so the real `~/.local/state/cfgd/` is never touched.
/// * `skip_health_server` — don't spawn the HTTP/IPC health server. Useful
///   when a test doesn't need `/healthz` or `/drift` and wants to avoid the
///   socket bind entirely.
/// * `skip_startup_checkin` — even if the parsed config has a Server origin,
///   suppress the startup `try_server_checkin` call. Keeps tests offline.
/// * `external_triggers` — when supplied, the function bypasses all
///   real-world trigger sources (file_watcher, interval pumps, SIGHUP /
///   SIGINT / SIGTERM handlers) and drives the loop entirely from the
///   provided receivers. The test owns the matching senders and pushes
///   events to drive specific arms in `run_daemon_loop`.
pub(super) struct DaemonRunOverrides {
    pub ipc_path: Option<PathBuf>,
    pub state_dir_override: Option<PathBuf>,
    /// The `--cache-dir` twin of `state_dir_override`: threaded to every source
    /// and module cache resolution the loop makes (compose, module resolution,
    /// the startup source-cache scan). `None` falls through to `CFGD_CACHE_DIR`
    /// then the scope default, exactly like every non-daemon verb's `--cache-dir`.
    pub cache_dir_override: Option<PathBuf>,
    pub skip_health_server: bool,
    pub skip_startup_checkin: bool,
    pub(in crate::daemon) external_triggers: Option<DaemonTriggers>,
    pub scope: crate::Scope,
    /// The posture `--update-policy` named for this daemon, carried to
    /// `DaemonLoopContext::update_policy_override`. `None` keeps the
    /// per-tick re-read of `spec.update.policy`.
    pub update_policy: Option<crate::config::UpdatePolicy>,
}

impl Default for DaemonRunOverrides {
    fn default() -> Self {
        Self {
            ipc_path: None,
            cache_dir_override: None,
            state_dir_override: None,
            skip_health_server: false,
            skip_startup_checkin: false,
            external_triggers: None,
            scope: crate::Scope::User,
            update_policy: None,
        }
    }
}

/// Bundle of trigger receivers + the task handles that feed them. Production
/// callers build this from spawned pumps + signal handlers; tests build it
/// from externally-owned senders with `pump` / `shutdown_task` fields left
/// `None`. Lives in `run_daemon_with` only — not exposed.
struct TriggerSetup {
    triggers: DaemonTriggers,
    reconcile_pump: Option<tokio::task::JoinHandle<()>>,
    sync_pump: Option<tokio::task::JoinHandle<()>>,
    version_check_pump: Option<tokio::task::JoinHandle<()>>,
    compliance_pump: Option<tokio::task::JoinHandle<()>>,
    sighup_pump: Option<tokio::task::JoinHandle<()>>,
    shutdown_task: Option<tokio::task::JoinHandle<()>>,
}

pub(super) async fn run_daemon_with(
    config_path: PathBuf,
    profile_override: Option<crate::config::ProfileOverride>,
    printer: Arc<Printer>,
    hooks: Arc<dyn DaemonHooks>,
    overrides: DaemonRunOverrides,
    cfgd_version: &str,
) -> Result<()> {
    let ipc_path = match overrides.ipc_path.clone() {
        Some(path) => path,
        None => resolve_default_ipc_path(None, overrides.scope)?,
    };
    // Ahead of the config work: a second daemon cannot start whatever the
    // config says, and composing sources first meant the loser printed a
    // profile's worth of warnings before finding that out.
    check_already_running(&ipc_path, overrides.scope)?;

    // Materialize the state dir from scope when no explicit override is given,
    // so every downstream site (reconcile ticks, /drift endpoint, the backup
    // timers' restart seeding) all agree on the same path rather than each
    // re-deriving it independently from scope. The operator-explicit bit is
    // captured FIRST: once the default is materialized, `is_some()` can no
    // longer say whether `--state-dir` was passed, and store ownership hangs
    // on exactly that fact.
    let explicit_state_dir = overrides.state_dir_override.is_some();
    let resolved_state_dir: Option<PathBuf> = match overrides.state_dir_override {
        Some(ref d) => Some(d.clone()),
        None => Some(crate::state::default_state_dir_for(overrides.scope)?),
    };

    let setup = build_pre_loop_setup(
        &config_path,
        profile_override.as_ref(),
        &*hooks,
        overrides.scope,
        &printer,
        resolved_state_dir.as_deref(),
        overrides.cache_dir_override.as_deref(),
    )?;

    let (daemon_state, state_dir_warning) =
        init_daemon_state_with_warning(resolved_state_dir.as_deref(), overrides.scope);
    if let Some(msg) = state_dir_warning {
        tracing::warn!("daemon: {msg}");
    }
    let state = Arc::new(Mutex::new(daemon_state));

    // Initialize per-source status entries
    {
        let mut st = state.lock().await;
        st.config_path = Some(crate::PathDisplayExt::display_posix(&config_path));
        st.profile = setup.selection.name.clone();
        st.profile_reason = selection_reason(&setup.selection);
        for s in st.sources.iter_mut().filter(|s| s.name == LOCAL_LAYER) {
            s.last_commit = setup.local_head_commit.clone();
        }
        // Declared, not composed: a scheduled run that fires before the first
        // reconcile tick — or under a profile no tick resolved — still names
        // what the config subscribes to.
        st.composed_sources =
            crate::reconciler::ComposedSource::from_declared(&setup.cfg.spec.sources);
        st.sources.extend(setup.initial_source_status.clone());
    }

    // External-triggers mode supplies its own file_rx; production wires up a
    // notify-based watcher and pushes via file_tx → file_rx.
    let using_external_triggers = overrides.external_triggers.is_some();
    // Installed here, ahead of the startup banner, so the banner's "press
    // Ctrl+C to stop" is true from the instant it is printed. Only the
    // production path takes it: a caller supplying its own triggers is a test,
    // and installing process-wide handlers would change the behaviour of the
    // process running the suite.
    let shutdown_signals = (!using_external_triggers).then(ShutdownSignals::install);
    let (file_rx_for_triggers, watch_list): (Option<mpsc::Receiver<PathBuf>>, WatchList) =
        if using_external_triggers {
            (None, WatchList::fixed(setup.managed_paths.clone()))
        } else {
            let (file_tx, file_rx) = mpsc::channel::<PathBuf>(256);
            let list =
                WatchList::watching(file_tx, setup.managed_paths.clone(), &setup.config_dir)?;
            (Some(file_rx), list)
        };

    // Start health server (skippable in tests that don't need /healthz).
    let health_handle = if overrides.skip_health_server {
        None
    } else {
        let health_state = Arc::clone(&state);
        let health_ipc_path = ipc_path.to_string_lossy().to_string();
        Some(tokio::spawn(async move {
            if let Err(e) = run_health_server(&health_ipc_path, health_state).await {
                tracing::error!(error = %e, "daemon: health server error");
            }
        }))
    };

    let intervals = format_interval_lines(
        &setup.parsed,
        setup.compliance_interval,
        setup.backup_timers.len(),
        setup.backup_timers.degraded_reason(),
    );
    print_startup_banner(
        &printer,
        &intervals,
        &ipc_path.to_string_lossy(),
        cfgd_version,
    );

    // Initial server check-in at startup (skippable for offline tests).
    if setup.server_checkin_url.is_some() && !overrides.skip_startup_checkin {
        let startup_cfg = setup.cfg.clone();
        let startup_config_path = config_path.clone();
        let startup_profile_override = profile_override.clone();
        let startup_state_dir = resolved_state_dir.clone();
        let startup_reresolve = { state.lock().await.backup_reresolve() };
        let startup_hooks = Arc::clone(&hooks);
        let startup_printer = Arc::clone(&printer);
        let startup_scope = overrides.scope;
        let startup_cache_dir = overrides.cache_dir_override.clone();
        crate::spawn_blocking_with_test_home(move || {
            run_startup_checkin_blocking(
                &startup_config_path,
                startup_profile_override.as_ref(),
                &startup_cfg,
                startup_state_dir.as_deref(),
                &startup_reresolve,
                &*startup_hooks,
                &startup_printer,
                startup_scope,
                startup_cache_dir.as_deref(),
            );
        })
        .await
        .map_err(|e| DaemonError::WatchError {
            message: format!("startup check-in task failed: {}", e),
        })?;
    }

    let abort = Arc::new(crate::AbortFlag::new());

    // Shared atomics: SIGHUP updates these so pump tasks pick up the new
    // cadence on the next tick. (See `runner::apply_sighup_reload`.)
    let reconcile_secs = Arc::new(std::sync::atomic::AtomicU64::new(
        setup.shortest_reconcile.as_secs(),
    ));
    let sync_secs = Arc::new(std::sync::atomic::AtomicU64::new(
        setup.shortest_sync.as_secs(),
    ));
    state
        .lock()
        .await
        .set_interval_handles(Arc::clone(&reconcile_secs), Arc::clone(&sync_secs));

    // Build the triggers + spawn the production pumps/signal handlers, OR
    // adopt the externally-supplied triggers verbatim. The cleanup path at
    // the bottom only aborts what was actually spawned.
    let TriggerSetup {
        triggers,
        reconcile_pump,
        sync_pump,
        version_check_pump,
        compliance_pump,
        sighup_pump,
        shutdown_task,
    } = if let Some(t) = overrides.external_triggers {
        TriggerSetup {
            triggers: t,
            reconcile_pump: None,
            sync_pump: None,
            version_check_pump: None,
            compliance_pump: None,
            sighup_pump: None,
            shutdown_task: None,
        }
    } else {
        let (reconcile_tx, reconcile_rx) = mpsc::channel::<()>(8);
        let (sync_tx, sync_rx) = mpsc::channel::<()>(8);
        let (version_check_tx, version_check_rx) = mpsc::channel::<()>(8);
        let (compliance_tx, compliance_rx) = mpsc::channel::<()>(8);
        let (sighup_tx, sighup_rx) = mpsc::channel::<()>(8);

        let reconcile_pump = spawn_interval_pump(Arc::clone(&reconcile_secs), reconcile_tx);
        let sync_pump = spawn_interval_pump(Arc::clone(&sync_secs), sync_tx);

        let version_check_secs = Arc::new(std::sync::atomic::AtomicU64::new(
            crate::upgrade::version_check_interval().as_secs(),
        ));
        let version_check_pump = spawn_interval_pump(version_check_secs, version_check_tx);

        let compliance_pump = setup.compliance_interval.map(|d| {
            let secs = Arc::new(std::sync::atomic::AtomicU64::new(d.as_secs()));
            spawn_interval_pump(secs, compliance_tx)
        });

        #[cfg(unix)]
        let sighup_pump = Some(spawn_sighup_pump(sighup_tx)?);
        #[cfg(not(unix))]
        let sighup_pump: Option<tokio::task::JoinHandle<()>> = {
            let _ = sighup_tx; // suppress unused warning on Windows
            None
        };

        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let shutdown_abort = Arc::clone(&abort);
        let signals = shutdown_signals.ok_or_else(|| DaemonError::WatchError {
            message: "internal: production path did not install shutdown signals".to_string(),
        })?;
        let shutdown_task = tokio::spawn(async move {
            let code = signals.wait().await;
            // Raised BEFORE the trigger: the loop may be awaiting a blocking
            // backup hook, and the select! arm that observes the trigger cannot
            // run until that await returns. The flag is what lets it return.
            shutdown_abort.set(code);
            let _ = shutdown_tx.send(());
        });

        let file_rx = file_rx_for_triggers.ok_or_else(|| DaemonError::WatchError {
            message: "internal: production path did not initialise file watcher".to_string(),
        })?;
        TriggerSetup {
            triggers: DaemonTriggers {
                file_rx,
                reconcile_rx,
                sync_rx,
                version_check_rx,
                compliance_rx,
                sighup_rx,
                shutdown_rx,
            },
            reconcile_pump: Some(reconcile_pump),
            sync_pump: Some(sync_pump),
            version_check_pump: Some(version_check_pump),
            compliance_pump,
            sighup_pump,
            shutdown_task: Some(shutdown_task),
        }
    };

    let ctx = DaemonLoopContext {
        update_policy_override: overrides.update_policy,
        state: Arc::clone(&state),
        abort: Arc::clone(&abort),
        hooks: Arc::clone(&hooks),
        notifier: Arc::clone(&setup.notifier),
        config_path: config_path.clone(),
        profile_override: profile_override.clone(),
        on_change_reconcile: setup.parsed.on_change_reconcile,
        notify_on_drift: setup.parsed.notify_on_drift,
        compliance_config: setup.compliance_config.clone(),
        printer: Arc::clone(&printer),
        state_dir_override: resolved_state_dir.clone(),
        explicit_state_dir,
        cache_dir_override: overrides.cache_dir_override.clone(),
        managed_paths: watch_list,
        scope: overrides.scope,
        cfgd_version: cfgd_version.to_string(),
        tick_cache: Arc::new(tick_cache::TickCache::new()),
    };

    let loop_result = run_daemon_loop(
        ctx,
        triggers,
        setup.reconcile_tasks,
        setup.sync_tasks,
        setup.backup_timers,
        reconcile_secs,
        sync_secs,
    )
    .await;

    // Shut down whatever the trigger-builder block actually spawned.
    if let Some(h) = reconcile_pump {
        h.abort();
    }
    if let Some(h) = sync_pump {
        h.abort();
    }
    if let Some(h) = version_check_pump {
        h.abort();
    }
    if let Some(h) = compliance_pump {
        h.abort();
    }
    if let Some(h) = sighup_pump {
        h.abort();
    }
    if let Some(h) = shutdown_task {
        h.abort();
    }

    // Shutdown health server (only present when not skipped).
    if let Some(h) = health_handle {
        h.abort();
        // Drain the cancellation; the JoinError is always Cancelled here
        // (abort was just sent), nothing actionable to surface.
        let _ = h.await;
    }
    cleanup_ipc_socket(&ipc_path);

    // The bookend to the startup line, and on the same stream: a run whose
    // start is in the journal and whose end is on a stdout nobody kept is a run
    // nobody can tell apart from one still going.
    tracing::info!("daemon: stopped");
    loop_result
}

/// Initialize a fresh `DaemonState`, attaching the state-DB path when one can
/// be resolved. When the platform default state dir is unavailable, the
/// returned state has no store path (the `/drift` IPC endpoint will return
/// empty events rather than crash). The `override_dir` parameter exists for
/// tests: passing `Some(dir)` skips the platform lookup entirely.
///
/// Test-only convenience that drops the warning string.
#[cfg(test)]
pub(super) fn init_daemon_state(override_dir: Option<&Path>, scope: crate::Scope) -> DaemonState {
    init_daemon_state_with_warning(override_dir, scope).0
}

/// Like the test-only `init_daemon_state` but also returns a printer-facing warning
/// message when the platform default state dir resolution fails — callers
/// can surface it in the startup banner so operators aren't dependent on
/// catching the `tracing::warn!` line.
pub(super) fn init_daemon_state_with_warning(
    override_dir: Option<&Path>,
    scope: crate::Scope,
) -> (DaemonState, Option<String>) {
    let dir_result = override_dir
        .map(|d| Ok(d.to_path_buf()))
        .unwrap_or_else(|| crate::state::default_state_dir_for(scope));
    match dir_result {
        Ok(dir) => (
            DaemonState::new().with_store_path(dir.join(crate::state::STATE_DB_FILENAME)),
            None,
        ),
        Err(e) => {
            // The sentence the caller logs, not a second copy of it: the
            // daemon's stream carries one statement per fact.
            let banner = format!("drift endpoint disabled: cannot resolve default state dir ({e})");
            (DaemonState::new(), Some(banner))
        }
    }
}

/// Verify no other cfgd daemon is reachable via the IPC endpoint. Returns
/// `Err(AlreadyRunning)` if a connect succeeds; clears a stale socket file
/// (Unix) otherwise. On Windows, falls back to the shared
/// `connect_daemon_ipc()` probe and ignores `_ipc_path` — named pipes are
/// kernel objects with no on-disk cleanup.
pub(super) fn check_already_running(_ipc_path: &Path, _scope: crate::Scope) -> Result<()> {
    #[cfg(unix)]
    {
        if _ipc_path.exists() {
            if StdUnixStream::connect(_ipc_path).is_ok() {
                return Err(DaemonError::AlreadyRunning {
                    pid: std::process::id(),
                }
                .into());
            }
            // Stale socket from crashed daemon — remove it
            let _ = std::fs::remove_file(_ipc_path);
        }
    }
    #[cfg(windows)]
    {
        if connect_daemon_ipc(None, _scope).is_some() {
            return Err(DaemonError::AlreadyRunning {
                pid: std::process::id(),
            }
            .into());
        }
    }
    Ok(())
}

/// Build the cadence segments the startup line joins with `, `. Sync,
/// compliance, and backup segments are conditional; reconcile is always
/// present.
///
/// Prose rather than `key=value`, because these land on the daemon's log —
/// the one stream a running daemon has — and every other line on it is a
/// sentence. `reconcile=30s` also states the wrong thing: it reads as a
/// setting's value when what it reports is how often something happens.
pub(super) fn format_interval_lines(
    parsed: &ParsedDaemonConfig,
    compliance_interval: Option<Duration>,
    scheduled_backups: usize,
    backups_degraded: Option<backup::DegradedReason>,
) -> Vec<String> {
    let mut intervals = vec![format!(
        "reconcile every {}s",
        parsed.reconcile_interval.as_secs()
    )];
    if parsed.auto_pull || parsed.auto_push {
        let directions = match (parsed.auto_pull, parsed.auto_push) {
            (true, true) => " (pull and push)",
            (true, false) => " (pull only)",
            _ => " (push only)",
        };
        intervals.push(format!(
            "sync every {}s{directions}",
            parsed.sync_interval.as_secs()
        ));
    }
    if let Some(interval) = compliance_interval {
        intervals.push(format!("compliance every {}s", interval.as_secs()));
    }
    if scheduled_backups > 0 || backups_degraded.is_some() {
        // The degraded note rides the count because the count alone is
        // misleading: it is whatever survived a partial resolution, and an
        // operator reading "2 scheduled backups" has no way to tell that a
        // source's third one is missing until it fails to happen. The two
        // causes are named apart because they need different remedies.
        let note = backups_degraded.map_or("", backup::DegradedReason::banner_note);
        intervals.push(format!(
            "{scheduled_backups} scheduled {}{note}",
            crate::plural_noun(scheduled_backups, "backup")
        ));
    }
    intervals
}

/// Announce the daemon's startup on the stream it will spend its life writing.
///
/// The banner used to be three `Printer` status lines above a log, which made
/// the first thing a reader saw the only thing on screen that carried no
/// timestamp and no subsystem — and under systemd, where the `Printer` writes
/// to a captured stdout nobody follows, it was the only startup evidence and it
/// landed in a different place from every line after it.
///
/// The Ctrl+C line stays a `Printer` row, and only where a human could press
/// the key: it reaches a process through a controlling terminal's line
/// discipline, which a service manager's child does not have. It is a note row
/// because a daemon holds the terminal until it is stopped and the three log
/// lines beside it say everything except how to stop it, so no `usageHints`
/// decision may leave a reader with no way out of a foreground process.
///
/// The version line is the banner's own, not a restatement of the cadence line
/// under it: it is the only place on the stream that says WHICH build is
/// running, and an operator reading a journal after an upgrade is asking
/// exactly that.
pub(super) fn print_startup_banner(
    printer: &Printer,
    intervals: &[String],
    ipc_path: &str,
    cfgd_version: &str,
) {
    tracing::info!("daemon: starting cfgd {cfgd_version}");
    tracing::info!("daemon: health endpoint at {ipc_path}"); // native-ok: a journal line, read by people
    tracing::info!("daemon: running — {}", intervals.join(", "));
    if printer.can_prompt() {
        // terminal-row-ok: a terminal answered, so there is a reader for it
        printer.status_simple(crate::output::Role::Info, "Press Ctrl+C to stop");
    }
}

/// The directory a config's profiles live in.
pub(super) fn profiles_dir_for(config_path: &Path) -> PathBuf {
    config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("profiles")
}

/// The `state.db` a daemon task reads the host binding from: the state
/// directory the loop materialized, else the scope default. Naming it creates
/// nothing.
pub(super) fn daemon_state_db(state_dir: Option<&Path>, scope: crate::Scope) -> Option<PathBuf> {
    let dir = match state_dir {
        Some(d) => d.to_path_buf(),
        // home-optional-ok: with no home there is no store holding a binding; selection
        // falls to the hostname match and spec.profile
        None => crate::state::default_state_dir_for(scope).ok()?,
    };
    Some(dir.join(crate::state::STATE_DB_FILENAME))
}

/// The profile a daemon task runs, selected the way every CLI run selects it
/// (`--profile`, the host binding or hostname match, then `spec.profile`),
/// reading the binding row without creating `state.db`. `None` is a task that
/// skips; `task` names it in the one error logged until the selection changes.
pub(super) fn daemon_profile(
    task: &'static str,
    config_path: &Path,
    cfg: &CfgdConfig,
    profile_override: Option<&crate::config::ProfileOverride>,
    state_dir: Option<&Path>,
    scope: crate::Scope,
) -> Option<String> {
    let db = daemon_state_db(state_dir, scope);
    let selection = config::read_selection(&cfg.spec, profile_override, db.as_deref(), config_path);
    log_selection(task, config_path, &selection);
    selection.name
}

/// What `daemon status` names as having chosen the profile: the reason's token
/// whenever a profile is selected, `None` when none is.
pub(super) fn selection_reason(selection: &config::ProfileSelection) -> Option<String> {
    selection
        .name
        .as_ref()
        .map(|_| selection.reason.to_string())
}

/// The task name the pre-loop setup's selection is logged under.
const WATCH_LIST_TASK: &str = "watch list";

/// Log a selection's notes, and a task's skip when it selects no profile, once
/// per change for each config file: every task re-selects on each of its
/// ticks, and a condition lasting a day would otherwise repeat its line on
/// every one.
pub(super) fn log_selection(
    task: &'static str,
    config_path: &Path,
    selection: &config::ProfileSelection,
) {
    let notes = crate::join_clauses(&selection.notes);
    if logged_changed("profile-selection", config_path, &notes) {
        for note in &selection.notes {
            tracing::warn!("daemon: {note}");
        }
    }
    let skipped = selection.name.is_none();
    if logged_changed(task, config_path, if skipped { "skipped" } else { "" }) && skipped {
        // The pre-loop setup derives what the loop holds and runs nothing, so
        // its line says what it left empty.
        let outcome = if task == WATCH_LIST_TASK {
            "watching no managed file"
        } else {
            "skipping"
        };
        tracing::error!(
            "{task}: no profile selected ({}) — {outcome}",
            selection.unselected_remedy()
        );
    }
}

/// Whether `message` differs from the last one recorded under `key` for
/// `config_path`, recording it. An empty message clears the key, so the
/// condition is reported again when it returns.
fn logged_changed(key: &'static str, config_path: &Path, message: &str) -> bool {
    type Last = HashMap<(&'static str, PathBuf), String>;
    static LAST: std::sync::Mutex<Option<Last>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let map = last.get_or_insert_with(HashMap::new);
    let slot = (key, config_path.to_path_buf());
    if map.get(&slot).map(String::as_str).unwrap_or("") == message {
        return false;
    }
    map.insert(slot, message.to_string());
    !message.is_empty()
}

/// Synchronous body of the startup server check-in, which reports NEITHER
/// device-observed map. Resolves the profile, posts the check-in, and clears
/// any pending server config so the first reconcile tick picks it up.
///
/// It composes the desired state the reconcile tick composes (sources from
/// cache, modules resolved) so the config hash it sends is the one every later
/// check-in sends, and the gateway does not read a restart as a config change.
/// It asks no package manager what is installed, and reporting one map while
/// leaving the other unobserved would have the gateway apply a status naming
/// only half of what this machine reports. The first reconcile tick is the
/// reporter; what startup is here for is the cadences the answer carries back,
/// in time for the timer set to be armed from them.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_startup_checkin_blocking(
    config_path: &Path,
    profile_override: Option<&crate::config::ProfileOverride>,
    cfg: &CfgdConfig,
    state_dir: Option<&Path>,
    backup_reresolve: &tokio::sync::Notify,
    hooks: &dyn DaemonHooks,
    printer: &Printer,
    scope: crate::Scope,
    cache_dir_override: Option<&Path>,
) {
    let profiles_dir = profiles_dir_for(config_path);
    let Some(profile_name) = daemon_profile(
        "startup check-in",
        config_path,
        cfg,
        profile_override,
        state_dir,
        scope,
    ) else {
        return;
    };
    let local = match config::resolve_profile(&profile_name, &profiles_dir) {
        Ok(resolved) => resolved,
        Err(e) => {
            tracing::warn!(error = %e, "daemon: startup check-in failed to resolve profile");
            return;
        }
    };
    let config_dir = config_path.parent().unwrap_or_else(|| Path::new("."));
    let quiet = printer.at_verbosity(crate::output::Verbosity::Quiet);
    let checkin = try_server_checkin(cfg, printer, || {
        let composed = compose_daemon_desired_state(
            cfg,
            config_dir,
            &local,
            &quiet,
            scope,
            cache_dir_override,
            crate::composition::ConstraintMode::Report,
        )
        .inspect_err(|e| {
            tracing::warn!(error = %crate::output::collapse_to_subject_line(e), "daemon: startup check-in skipped — source composition failed");
        })
        .ok()?;
        let mut registry = hooks.build_registry(cfg);
        hooks.extend_registry_custom_managers(&mut registry, &composed.resolved.merged.packages);
        let (modules, _) = resolve_reported_modules(
            &registry,
            &composed.resolved.merged.modules,
            config_dir,
            &composed.source_module_roots,
            None,
            &quiet,
            scope,
            cache_dir_override,
        )
        .inspect_err(|e| {
            tracing::warn!(error = %crate::output::collapse_to_subject_line(e), "daemon: startup check-in skipped — module resolution failed");
        })
        .ok()?;
        let mut facts = crate::server_client::CheckinFacts::collect(
            &composed.resolved.merged,
            &modules,
            &registry,
            None,
            None,
        )
        .inspect_err(|e| {
            tracing::warn!(error = %e, "daemon: startup check-in skipped — its facts could not be composed");
        })
        .ok()?;
        facts.backup_schedule_owners = None;
        Some(facts)
    });
    if checkin.config_changed {
        tracing::info!("daemon: server reports config changed at startup");
    }
    if let Some(ref projections) = checkin.backup_schedules
        && checkin::record_cluster_schedules_in(state_dir, projections)
    {
        backup_reresolve.notify_one();
    }
    // Consume any pending server config at startup so the first
    // reconcile tick picks up the changes.
    match crate::state::load_pending_server_config() {
        Ok(Some(_pending)) => {
            tracing::info!("daemon: found pending server config — first reconcile will apply it");
            if let Err(e) = crate::state::clear_pending_server_config() {
                tracing::warn!(error = %e, "daemon: failed to clear pending server config at startup");
            }
        }
        Ok(None) => {}
        Err(e) => {
            tracing::warn!(error = %e, "daemon: failed to load pending server config at startup");
        }
    }
}

/// Remove the daemon's IPC socket file at shutdown. No-op on Windows (named
/// pipes are kernel objects with no on-disk artifact).
pub(super) fn cleanup_ipc_socket(ipc_path: &Path) {
    // A named pipe leaves nothing on disk to unlink, so only the unix arm reads the path.
    #[cfg(not(unix))]
    let _ = ipc_path;
    #[cfg(unix)]
    {
        if ipc_path.exists() {
            let _ = std::fs::remove_file(ipc_path);
        }
    }
}

// --- Pump / shutdown task helpers ---

/// Spawn a task that pumps fixed-cadence ticks into `tx`. The interval is read
/// from `interval_secs` before every sleep, so SIGHUP-driven updates take
/// effect on the next iteration. Aborting the returned handle stops the pump.
fn spawn_interval_pump(
    interval_secs: Arc<std::sync::atomic::AtomicU64>,
    tx: mpsc::Sender<()>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let secs = interval_secs
                .load(std::sync::atomic::Ordering::Relaxed)
                .max(1);
            tokio::time::sleep(Duration::from_secs(secs)).await;
            if tx.send(()).await.is_err() {
                break;
            }
        }
    })
}

/// Spawn a task that pushes `()` to `tx` on every SIGHUP. Unix only.
#[cfg(unix)]
fn spawn_sighup_pump(tx: mpsc::Sender<()>) -> Result<tokio::task::JoinHandle<()>> {
    let mut signal = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
        .map_err(|e| DaemonError::WatchError {
            message: format!("failed to register SIGHUP handler: {}", e),
        })?;
    Ok(tokio::spawn(async move {
        while signal.recv().await.is_some() {
            if tx.send(()).await.is_err() {
                break;
            }
        }
    }))
}

/// The signal streams the daemon shuts down on, registered up front.
///
/// Registration is a separate, synchronous step from waiting because the OS
/// handler is installed when the stream is *built*, not when it is first
/// polled. Building them inside the spawned wait task therefore left a window
/// — from the startup banner until that task first ran — in which a SIGTERM
/// met the default disposition and killed the process outright: no cleanup, no
/// `Daemon stopped`, precisely the abrupt exit the daemon promises not to do,
/// while the banner already claimed it was running and interruptible.
/// [`ShutdownSignals::install`] runs before the banner is printed, so the
/// banner is true the moment it appears.
///
/// A registration failure is recorded as `None` and waited on as `pending`,
/// keeping a daemon that cannot hear one signal running and responsive to the
/// other rather than failing startup outright.
#[cfg(unix)]
struct ShutdownSignals {
    sigterm: Option<tokio::signal::unix::Signal>,
    sigint: Option<tokio::signal::unix::Signal>,
}

#[cfg(unix)]
impl ShutdownSignals {
    fn install() -> Self {
        // The live region's cursor hook must leave the signal to this loop.
        crate::output::claim_termination_signals();
        fn register(
            kind: tokio::signal::unix::SignalKind,
            name: &str,
        ) -> Option<tokio::signal::unix::Signal> {
            match tokio::signal::unix::signal(kind) {
                Ok(s) => Some(s),
                Err(e) => {
                    tracing::warn!(error = %e, signal = name, "daemon: failed to register shutdown handler");
                    None
                }
            }
        }
        Self {
            sigterm: register(tokio::signal::unix::SignalKind::terminate(), "SIGTERM"),
            sigint: register(tokio::signal::unix::SignalKind::interrupt(), "SIGINT"),
        }
    }

    /// Block until the operator asks the daemon to stop, returning the POSIX
    /// `128 + signum` code for the signal that arrived — the value in-flight
    /// work sees through [`crate::AbortFlag::aborted`].
    async fn wait(self) -> u8 {
        async fn recv(signal: Option<tokio::signal::unix::Signal>) {
            match signal {
                Some(mut s) => {
                    s.recv().await;
                }
                None => std::future::pending::<()>().await,
            }
        }
        tokio::select! {
            _ = recv(self.sigterm) => {
                tracing::info!("daemon: received SIGTERM, shutting down");
                143
            }
            _ = recv(self.sigint) => {
                tracing::info!("daemon: shutting down");
                130
            }
        }
    }
}

/// Windows counterpart: no SIGTERM exists, so Ctrl+C is the whole surface.
/// `tokio::signal::windows::ctrl_c` installs the console handler when it is
/// called, giving the same before-the-banner guarantee as the unix arm — the
/// portable `tokio::signal::ctrl_c` would defer it to the first poll.
#[cfg(windows)]
struct ShutdownSignals {
    ctrl_c: Option<tokio::signal::windows::CtrlC>,
}

#[cfg(windows)]
impl ShutdownSignals {
    fn install() -> Self {
        match tokio::signal::windows::ctrl_c() {
            Ok(c) => Self { ctrl_c: Some(c) },
            Err(e) => {
                tracing::warn!(error = %e, signal = "CTRL_C", "daemon: failed to register shutdown handler");
                Self { ctrl_c: None }
            }
        }
    }

    /// Block until the operator asks the daemon to stop, returning the POSIX
    /// `128 + signum` code the rest of the daemon speaks in.
    async fn wait(self) -> u8 {
        match self.ctrl_c {
            Some(mut c) => {
                c.recv().await;
            }
            None => std::future::pending::<()>().await,
        }
        tracing::info!("daemon: shutting down");
        130
    }
}

// --- Helpers ---

/// Module-local wrapper around [`crate::parse_duration_str`] that returns the
/// daemon's `DEFAULT_RECONCILE_SECS` (5 minutes) fallback when parsing fails.
///
/// Intentional duplication with `cfgd-operator::leader::parse_duration_secs`:
/// the two callers want different fallbacks (daemon reconcile loop default vs.
/// leader-election lease-window default), so a single shared helper with a
/// parameterised default would just push the default decision back to every
/// call site without saving any code. Kept local deliberately.
pub(crate) fn parse_duration_or_default(s: &str) -> Duration {
    crate::parse_duration_str(s).unwrap_or(Duration::from_secs(DEFAULT_RECONCILE_SECS))
}
