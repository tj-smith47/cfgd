use std::borrow::Borrow;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use cfgd_core::config::{
    CfgdConfig, LayerSources, PackagesSpec, ProfileSelection, ResolvedProfile,
};
use cfgd_core::errors::{CfgdError, StateError};
use cfgd_core::output::{Printer, Role};
use cfgd_core::providers::ProviderRegistry;
use cfgd_core::state::{StateStore, store_exists};

use super::helpers::{config_dir, resolve_profile_for};
use super::registry::{build_registry, open_state_store, state_store_exists};
use super::startup::StartupDocument;
use super::{Cli, packages};
use crate::packages::ManifestCache;

/// The objects one invocation builds at most once, however many of its phases
/// ask for them.
///
/// A single `cfgd status` used to parse `cfgd.yaml` twice, open the SQLite state
/// store twice and build the provider registry twice, because each half of the
/// command reached for what it needed independently. Every slot here is filled
/// on first ask and reused afterwards, so the cost of an object is paid by the
/// run that wants it and paid once — a command that never asks for the state
/// store still never opens one.
///
/// The config is the invocation's [`StartupDocument`], read and parsed before
/// dispatch; reading it through the context parses nothing.
///
/// Scoped to ONE run: `execute` builds the context and hands it to the verb,
/// which drops it when it returns. Construction is pure (it copies three
/// references and derives the config directory), so a daemon tick can hold one
/// per tick without paying for slots that tick does not use, and nothing here
/// can outlive the config it describes.
///
/// Not `Sync` by construction — the cells are single-threaded. Concurrent phases
/// receive the resolved objects (`&StateStore`, `&ProviderRegistry`), never the
/// context.
pub struct RunContext<'a> {
    cli: &'a Cli,
    printer: &'a Printer,
    config_dir: PathBuf,
    /// `cli.config` as parsed, with its deprecation notices still intact.
    startup: &'a StartupDocument,
    /// Whether those notices have already been surfaced. The drain is once per
    /// run and belongs to the first caller that reads the config for real —
    /// a command that only wants the active profile NAME must not print them,
    /// which is why the parse and the drain are separate steps.
    deprecations_drained: Cell<bool>,
    /// Which profile the run uses and why, chosen once.
    selection: OnceCell<ProfileSelection>,
    profile: OnceCell<(String, ResolvedProfile)>,
    state: OnceCell<StateStore>,
    /// The installed-state memo every [`Self::package_context`] lends.
    enumerations: cfgd_core::providers::InstalledEnumerations,
    base_registry: OnceCell<ProviderRegistry>,
    manifests: ManifestCache,
    /// Whether this run FETCHES the sources it composes, which decides
    /// [`Self::announce_cache_skips`].
    fetching_sources: Cell<bool>,
    /// Set by [`Self::alert_selection_notes`] once the selection's notes
    /// have been said this run.
    selection_notes_said: RefCell<BTreeSet<String>>,
    /// Set by [`Self::hold_store`] until the verb has asked everything that
    /// could refuse it.
    store_held: Cell<bool>,
    /// The recorded state a package query reads while the store is held.
    held_view: OnceCell<HeldView>,
    /// Source conflicts composed while the store was held, recorded once it
    /// opens.
    held_conflicts: RefCell<Vec<cfgd_core::composition::ConflictResolution>>,
    /// The commit of every source this run composed, which
    /// [`Self::approve_loaded_commits`] approves.
    loaded_commits: RefCell<Vec<cfgd_core::config::SourceLockEntry>>,
}

/// The store a held run reads, and why an existing one could not be read.
struct HeldView {
    records: HeldRecords,
    /// The read-only open's error for a `state.db` that exists. The home
    /// check cannot count what such a store recorded, so the run refuses
    /// with it before any writable open.
    unreadable: Option<StateError>,
}

impl HeldView {
    /// The `state.db` under the run's state directory opened read-only. With
    /// none there, an empty store in memory answers as the one the run would
    /// create does, and a run with no home, whose directory may not even
    /// resolve, reads nothing.
    fn read(state_dir: Option<&Path>, scope: cfgd_core::Scope) -> Self {
        let db = super::helpers::run_state_dir(state_dir, scope)
            .ok()
            .map(|dir| dir.join(cfgd_core::state::STATE_DB_FILENAME));
        let opened = db.and_then(|db| {
            let store = store_exists(&db)
                .and_then(|found| found.then(|| StateStore::open_read_only(&db)).transpose());
            Some((store.transpose()?, db))
        });
        match opened {
            // home-optional-ok: with no home there is no store this run would create
            None if cfgd_core::home_dir().is_err() => Self {
                records: HeldRecords::over(None),
                unreadable: None,
            },
            None => match StateStore::open_in_memory() {
                Ok(empty) => Self {
                    records: HeldRecords::over(Some(empty)),
                    unreadable: None,
                },
                Err(e) => Self {
                    records: HeldRecords::over(None),
                    unreadable: Some(StateError::Database(e.to_string())),
                },
            },
            Some((Ok(store), _)) => Self {
                records: HeldRecords::over(Some(store)),
                unreadable: None,
            },
            Some((Err(e), db)) => Self {
                records: HeldRecords::over(None),
                unreadable: Some(match e {
                    CfgdError::State(
                        e @ (StateError::StoreOfAnotherUser { .. }
                        | StateError::DirectoryOfAnotherUser { .. }),
                    ) => e,
                    e => StateError::Database(format!(
                        "cannot read {} without writing to it: {e}",
                        db.display() // native-ok: an error message, read by people
                    )),
                }),
            },
        }
    }

    /// The refusal for an existing `state.db` this view could not read
    /// without writing to it.
    fn readable(&self) -> anyhow::Result<()> {
        let refusal = match &self.unreadable {
            None => return Ok(()),
            Some(StateError::StoreOfAnotherUser { path, owner }) => {
                StateError::StoreOfAnotherUser {
                    path: path.clone(),
                    owner: owner.clone(),
                }
            }
            Some(StateError::DirectoryOfAnotherUser { path, owner }) => {
                StateError::DirectoryOfAnotherUser {
                    path: path.clone(),
                    owner: owner.clone(),
                }
            }
            Some(StateError::Database(message)) => StateError::Database(message.clone()),
            Some(other) => StateError::Database(other.to_string()),
        };
        Err(CfgdError::from(refusal).into())
    }
}

/// The state store a verb with no [`RunContext`] keeps closed while it
/// resolves, when no home resolves or no `state.db` exists: the hold
/// [`RunContext::hold_store`] takes, for `cfgd init`, which runs before its
/// config exists.
///
/// Over a store that exists and a home that resolves the store opens at once
/// and the hold is inert. Otherwise package queries read what an existing
/// `state.db` holds and record nothing, and [`Self::open_for`] opens the store
/// only once the profile and modules resolved and ask nothing a missing home
/// refuses.
pub(in crate::cli) struct DetachedStoreHold<'d> {
    state_dir: Option<&'d Path>,
    scope: cfgd_core::Scope,
    preview: bool,
    store: DetachedStore,
}

/// The store of a run. A `preview` on a machine with no `state.db` plans against
/// an empty store held in memory, so it creates no file.
fn open_detached(
    state_dir: Option<&Path>,
    scope: cfgd_core::Scope,
    preview: bool,
) -> anyhow::Result<StateStore> {
    if preview {
        let dir = super::helpers::run_state_dir(state_dir, scope)?;
        if !store_exists(&dir.join(cfgd_core::state::STATE_DB_FILENAME))? {
            return Ok(StateStore::open_in_memory()?);
        }
    }
    open_state_store(state_dir, scope)
}

enum DetachedStore {
    Open(StateStore),
    Held {
        view: Box<HeldView>,
        opened: OnceCell<StateStore>,
    },
}

impl<'d> DetachedStoreHold<'d> {
    /// Hold the store under `state_dir` / `scope` when no home resolves or no
    /// `state.db` exists, and open it now otherwise. A `preview` creates no
    /// `state.db`.
    ///
    /// # Errors
    ///
    /// An existing store failing to open for a run with a home, or a state
    /// directory that cannot be read.
    pub(in crate::cli) fn new(
        state_dir: Option<&'d Path>,
        scope: cfgd_core::Scope,
        preview: bool,
    ) -> anyhow::Result<Self> {
        // home-optional-ok: the hold exists for the run with no home
        let held = cfgd_core::home_dir().is_err() || !state_store_exists(state_dir, scope)?;
        let store = if held {
            DetachedStore::Held {
                view: Box::new(HeldView::read(state_dir, scope)),
                opened: OnceCell::new(),
            }
        } else {
            DetachedStore::Open(open_detached(state_dir, scope, preview)?)
        };
        Ok(Self {
            state_dir,
            scope,
            preview,
            store,
        })
    }

    /// The store a package query reads while the run resolves.
    pub(in crate::cli) fn package_state(&self) -> &dyn cfgd_core::providers::PackageStateStore {
        match &self.store {
            DetachedStore::Open(state) => state,
            DetachedStore::Held { view, .. } => &view.records,
        }
    }

    /// The recorded state a plan reads before the store may open for writing.
    /// `None` is a held run with no `state.db` it can read, which
    /// [`Self::open_for`] refuses when there is one.
    pub(in crate::cli) fn recorded_state(&self) -> Option<&StateStore> {
        match &self.store {
            DetachedStore::Open(state) => Some(state),
            DetachedStore::Held { view, .. } => view.records.on_disk(),
        }
    }

    /// The run's state store once `profile` and `modules` resolved and ask
    /// nothing a missing home refuses.
    ///
    /// # Errors
    ///
    /// The home refusal, a `state.db` the hold could not read without
    /// writing to it, or the store failing to open.
    pub(in crate::cli) fn open_for(
        &self,
        cfg: &CfgdConfig,
        profile: &cfgd_core::config::MergedProfile,
        modules: &[cfgd_core::modules::ResolvedModule],
    ) -> anyhow::Result<&StateStore> {
        let (view, opened) = match &self.store {
            DetachedStore::Open(state) => return Ok(state),
            DetachedStore::Held { view, opened } => (view, opened),
        };
        if let Some(state) = opened.get() {
            return Ok(state);
        }
        view.readable()?;
        if let Some(refusal) = super::helpers::unresolved_home_after_resolution(
            cfg,
            profile,
            modules,
            view.records.on_disk(),
        ) {
            return Err(cfgd_core::errors::CfgdError::from(refusal).into());
        }
        let state = open_detached(self.state_dir, self.scope, self.preview)?;
        view.records.replay(&state);
        Ok(opened.get_or_init(|| state))
    }
}

/// The state a package query reads when nothing may be recorded: what the
/// store holds, when there is one, and nothing a query would record in return.
pub(in crate::cli) struct RecordNothing<S>(pub Option<S>);

impl<S: Borrow<StateStore>> cfgd_core::providers::PackageStateStore for RecordNothing<S> {
    fn resolved_prefix(&self, manager: &str) -> cfgd_core::errors::Result<Option<(String, bool)>> {
        match &self.0 {
            Some(store) => {
                cfgd_core::providers::PackageStateStore::resolved_prefix(store.borrow(), manager)
            }
            None => Ok(None),
        }
    }

    fn record_resolved_prefix(
        &self,
        _manager: &str,
        _prefix: &str,
        _is_fallback: bool,
    ) -> cfgd_core::errors::Result<()> {
        Ok(())
    }
}

/// The state a package query reads while the store is held: what the store
/// holds, with the prefixes the queries resolved meanwhile kept until it opens.
struct HeldRecords {
    recorded: RecordNothing<StateStore>,
    prefixes: RefCell<BTreeMap<String, (String, bool)>>,
}

impl HeldRecords {
    fn over(store: Option<StateStore>) -> Self {
        Self {
            recorded: RecordNothing(store),
            prefixes: RefCell::default(),
        }
    }

    fn on_disk(&self) -> Option<&StateStore> {
        self.recorded.0.as_ref()
    }

    /// Record the kept prefixes in the store that opened. Best effort, as the
    /// queries' own writes are: a run that finds none resolves it again.
    fn replay(&self, state: &StateStore) {
        for (manager, (prefix, is_fallback)) in self.prefixes.take() {
            if let Err(e) = state.record_package_manager_prefix(&manager, &prefix, is_fallback) {
                tracing::warn!(error = %e, manager, "cannot persist the resolved package prefix");
            }
        }
    }
}

impl cfgd_core::providers::PackageStateStore for HeldRecords {
    fn resolved_prefix(&self, manager: &str) -> cfgd_core::errors::Result<Option<(String, bool)>> {
        if let Some(kept) = self.prefixes.borrow().get(manager) {
            return Ok(Some(kept.clone()));
        }
        self.recorded.resolved_prefix(manager)
    }

    fn record_resolved_prefix(
        &self,
        manager: &str,
        prefix: &str,
        is_fallback: bool,
    ) -> cfgd_core::errors::Result<()> {
        self.prefixes
            .borrow_mut()
            .insert(manager.to_string(), (prefix.to_string(), is_fallback));
        Ok(())
    }
}

/// The state store held closed by [`RunContext::hold_store`].
///
/// Dropped without [`Self::release`], the hold lifts and what it kept is
/// discarded, so a run refused before its store opens leaves no `state.db`
/// behind.
pub(in crate::cli) struct StoreHold<'r, 'a> {
    run: &'r RunContext<'a>,
}

impl<'r, 'a> StoreHold<'r, 'a> {
    /// The recorded state a run reads before it may write: the store on disk
    /// opened read-only while the hold is on (an empty one where there is
    /// none), and the run's own store once nothing is held. `None` is a run
    /// with no home and no `state.db`.
    ///
    /// # Errors
    ///
    /// A `state.db` the hold cannot read without writing to it.
    pub(in crate::cli) fn recorded_state(&self) -> anyhow::Result<Option<&'r StateStore>> {
        self.run.recorded_state()
    }

    /// Open the run's state store once `profile` and `modules` ask nothing a
    /// missing home refuses and `last` answers, recording the source conflicts
    /// the composition kept. `last` is what the verb still asks of its own
    /// arguments once the desired state has resolved, so an argument it
    /// refuses creates no `state.db`.
    ///
    /// A failure of `last` or of the resolution before it, for any reason but
    /// the missing home, still records those conflicts in a store that exists
    /// ([`Self::refused`]).
    pub(in crate::cli) fn open_once<T>(
        self,
        last: impl FnOnce() -> anyhow::Result<T>,
    ) -> anyhow::Result<(T, &'r StateStore)> {
        match last() {
            Ok(answer) => {
                let state = self.release()?;
                Ok((answer, state))
            }
            Err(e) => Err(self.refused(e)),
        }
    }

    /// `e`, the refusal of a run before its store opened, once the source
    /// conflicts its composition kept are recorded, as a run that never held
    /// the store records them while it composes. With no `state.db` they are
    /// dropped: a refused run creates none.
    pub(in crate::cli) fn refused(self, e: anyhow::Error) -> anyhow::Error {
        let run = self.run;
        let conflicts = run.held_conflicts.take();
        drop(self);
        if !conflicts.is_empty()
            && !is_unresolved_home(&e)
            && run.has_store().unwrap_or(false)
            && let Some(state) = run.state_opt()
        {
            record_conflicts(state, &conflicts);
        }
        e
    }

    /// Open the run's state store once `profile` and the `modules` a verb
    /// resolved ask nothing a missing home refuses, recording the source
    /// conflicts its composition kept.
    ///
    /// # Errors
    ///
    /// The home refusal, a `state.db` the hold could not read without
    /// writing to it, or the store failing to open.
    pub(in crate::cli) fn open_for(
        self,
        cfg: &CfgdConfig,
        profile: &cfgd_core::config::MergedProfile,
        modules: &[cfgd_core::modules::ResolvedModule],
    ) -> anyhow::Result<&'r StateStore> {
        self.may_write(cfg, profile, modules)?;
        self.release()
    }

    /// Whether the run may write under this home, and could read an existing
    /// `state.db`: the questions [`Self::open_for`] asks before it opens.
    ///
    /// # Errors
    ///
    /// The home refusal, or a `state.db` the hold could not read without
    /// writing to it.
    pub(in crate::cli) fn may_write(
        &self,
        cfg: &CfgdConfig,
        profile: &cfgd_core::config::MergedProfile,
        modules: &[cfgd_core::modules::ResolvedModule],
    ) -> anyhow::Result<()> {
        self.run.held_readable()?;
        match super::helpers::unresolved_home_after_resolution(
            cfg,
            profile,
            modules,
            self.run.held_store(),
        ) {
            Some(refusal) => Err(CfgdError::from(refusal).into()),
            None => Ok(()),
        }
    }

    /// Open the run's state store once the verb has put every question it has
    /// to the home, recording the source conflicts its composition kept. A
    /// verb whose home work is narrower than its whole desired state (one
    /// module's env, a backup unit's paths, a compliance check's targets) asks
    /// its own questions and releases the hold here, where
    /// [`Self::open_for`] asks the whole resolution's.
    ///
    /// # Errors
    ///
    /// A `state.db` the hold could not read without writing to it, or the
    /// store failing to open.
    pub(in crate::cli) fn release(self) -> anyhow::Result<&'r StateStore> {
        let run = self.run;
        run.held_readable()?;
        drop(self);
        let state = run.state()?;
        record_conflicts(state, &run.held_conflicts.take());
        if let Some(view) = run.held_view.get() {
            view.records.replay(state);
        }
        Ok(state)
    }
}

/// Whether `e` is a refusal for want of a home directory.
pub(in crate::cli) fn is_unresolved_home(e: &anyhow::Error) -> bool {
    use cfgd_core::errors::ConfigError;
    // Every link is asked: a refusal reached through module resolution arrives
    // wrapped in an error of another kind.
    e.chain()
        .any(|cause| match cause.downcast_ref::<CfgdError>() {
            Some(CfgdError::Config(c)) => c.is_unresolved_home(),
            Some(_) => false,
            None => cause
                .downcast_ref::<ConfigError>()
                .is_some_and(ConfigError::is_unresolved_home),
        })
}

impl Drop for StoreHold<'_, '_> {
    fn drop(&mut self) {
        self.run.store_held.set(false);
    }
}

/// Best effort: a conflict the store refuses is logged, so a read-only store
/// never blocks a composition.
fn record_conflicts(state: &StateStore, conflicts: &[cfgd_core::composition::ConflictResolution]) {
    for conflict in conflicts {
        if let Err(e) = state.record_source_conflict(
            &conflict.winning_source,
            "composition",
            &conflict.resource_id,
            conflict.resolution_type.label(),
            Some(&conflict.details),
        ) {
            tracing::warn!(
                error = %e,
                winning_source = %conflict.winning_source,
                resource_id = %conflict.resource_id,
                "failed to persist source conflict to state store; conflict history may be incomplete",
            );
        }
    }
}

impl<'a> RunContext<'a> {
    pub(in crate::cli) fn new(
        cli: &'a Cli,
        printer: &'a Printer,
        startup: &'a StartupDocument,
    ) -> Self {
        Self {
            cli,
            printer,
            config_dir: config_dir(cli),
            startup,
            deprecations_drained: Cell::new(false),
            selection: OnceCell::new(),
            profile: OnceCell::new(),
            state: OnceCell::new(),
            enumerations: cfgd_core::providers::InstalledEnumerations::default(),
            base_registry: OnceCell::new(),
            manifests: ManifestCache::default(),
            fetching_sources: Cell::new(false),
            selection_notes_said: RefCell::default(),
            store_held: Cell::new(false),
            held_view: OnceCell::new(),
            held_conflicts: RefCell::new(Vec::new()),
            loaded_commits: RefCell::default(),
        }
    }

    /// Declare that this run fetches the sources it composes, so the
    /// composition stops advising the reader to run the command they are
    /// running.
    ///
    /// The two advisories a cached load can raise — a source with no checkout
    /// yet, and one cloned from an origin the spec no longer names — both end
    /// in "run `cfgd sync`". Emitted by `cfgd sync` itself, three lines above
    /// the section that does the fetching, they name a remedy already in
    /// progress. Nothing else the composition says is touched: a constraint
    /// violation, a conflict preview and the `allowScripts` disclosure are all
    /// facts the fetching verb is the right place to hear.
    pub(in crate::cli) fn fetching_sources(&self) {
        self.fetching_sources.set(true);
    }

    /// Whether a source-cache skip should be announced on this run.
    pub(in crate::cli) fn announce_cache_skips(&self) -> bool {
        !self.fetching_sources.get()
    }

    pub(in crate::cli) fn cli(&self) -> &'a Cli {
        self.cli
    }

    pub(in crate::cli) fn printer(&self) -> &'a Printer {
        self.printer
    }

    /// The document this run reads its config from, for the verbs that also
    /// need its path or the text it was parsed from.
    pub(in crate::cli) fn startup(&self) -> &'a StartupDocument {
        self.startup
    }

    /// The directory holding `cli.config`, which relative source paths and
    /// manifest references resolve against.
    pub(in crate::cli) fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    /// The run's config WITHOUT surfacing its deprecation notices. Only the
    /// callers that need nothing but a name off the config (the active profile
    /// a module-only run stamps into `CFGD_PROFILE`), and the best-effort reads
    /// of a verb that reports on something other than the config (the daemon's
    /// status), read through here.
    ///
    /// Every read reports the document as a config input, as a read from disk
    /// would: a saved plan records what its derivation read, and the startup
    /// read happened before the plan opened its recorder.
    pub(in crate::cli) fn config_unannounced(&self) -> cfgd_core::errors::Result<&'a CfgdConfig> {
        cfgd_core::record_config_input(self.startup.path());
        self.startup.config_result()
    }

    /// The run's config, with its deprecation notices surfaced exactly once.
    pub(in crate::cli) fn config(&self) -> cfgd_core::errors::Result<&'a CfgdConfig> {
        let cfg = self.config_unannounced()?;
        if !self.deprecations_drained.replace(true) {
            for msg in &cfg.deprecations {
                self.printer.deprecation(msg);
            }
        }
        Ok(cfg)
    }

    /// The run's config, the name of the profile in force, and that profile's
    /// resolution, resolved at most once per run.
    pub(in crate::cli) fn config_and_profile(
        &self,
    ) -> anyhow::Result<(&CfgdConfig, &str, &ResolvedProfile)> {
        let cfg = self.config()?;
        if let Some((name, resolved)) = self.profile.get() {
            return Ok((cfg, name, resolved));
        }
        let pair = resolve_profile_for(self.cli, cfg, self.selection()?.required()?)?;
        let (name, resolved) = self.profile.get_or_init(|| pair);
        Ok((cfg, name, resolved))
    }

    /// Every env var name a declared secret exports, across the profile chain
    /// this run resolves — the set `MaskEnvValues::Secrets` masks by.
    ///
    /// `None` where the run could not resolve a chain at all, which a caller
    /// reads as "say nothing", never as "no secrets": a `Secrets` run holding
    /// no set masks every value rather than printing one it cannot vouch for.
    pub(in crate::cli) fn secret_env_names(&self) -> Option<BTreeSet<String>> {
        self.config_and_profile()
            .ok()
            .map(|(_, _, resolved)| resolved.secret_env_names())
    }

    /// The profile this run uses and why ([`cfgd_core::config::select_profile`]),
    /// chosen once per run from the startup document and the host binding the
    /// state store records, read without creating or writing anything. The
    /// selection's notes print the first time it is asked for.
    pub(in crate::cli) fn selection(&self) -> cfgd_core::errors::Result<&ProfileSelection> {
        if let Some(selection) = self.selection.get() {
            return Ok(selection);
        }
        let cfg = self.config_unannounced()?;
        let selection = super::helpers::profile_selection(self.cli, cfg, self.startup.path());
        self.alert_selection_notes(&selection.notes);
        Ok(self.selection.get_or_init(|| selection))
    }

    /// Say a profile selection's notes as alerts, each note once per run.
    /// The selection this run makes and the one a `host` verb makes for the
    /// machine alone read the same binding row, so they carry the same notes;
    /// a note already said is skipped, and a note no reader has said yet still
    /// prints.
    pub(in crate::cli) fn alert_selection_notes(&self, notes: &[String]) {
        let mut said = self.selection_notes_said.borrow_mut();
        for note in notes {
            if said.insert(note.clone()) {
                self.printer.alert(note);
            }
        }
    }

    /// The note a header's `Profile` row carries for this run's selection,
    /// when something other than `spec.profile` chose the profile.
    pub(in crate::cli) fn profile_reason_note(&self) -> Option<String> {
        self.selection().ok().and_then(|s| s.reason.header_note())
    }

    /// Best-effort name of the profile a module-only command runs under: the
    /// run's selection, else [`cfgd_core::config::UNKNOWN_PROFILE`].
    ///
    /// Module-only commands never resolve a profile, but the scripts they run
    /// (a `patch.script` filter, a lifecycle hook) still receive
    /// `CFGD_PROFILE`, so the name is the real one wherever one is selected.
    pub(in crate::cli) fn active_profile_name(&self) -> String {
        self.selection()
            .ok()
            .and_then(|s| s.name.clone())
            .unwrap_or_else(|| cfgd_core::config::UNKNOWN_PROFILE.to_string())
    }

    /// A context whose selection is `name`, a `spec.hostProfiles` entry the
    /// reader chose, so a writing run binds the machine to it. The selection
    /// is filled before the context is returned, so nothing can read another
    /// one first. Refuses a config declaring no `hostProfiles` and a name no
    /// entry answers to.
    pub(in crate::cli) fn with_host_entry(
        cli: &'a Cli,
        printer: &'a Printer,
        startup: &'a StartupDocument,
        name: &str,
    ) -> anyhow::Result<Self> {
        let mut ctx = Self::new(cli, printer, startup);
        let spec = &ctx.config()?.spec;
        if spec.host_profiles.is_empty() {
            return Err(super::host::no_host_profiles("bind"));
        }
        let selection = cfgd_core::config::chosen_selection(
            spec,
            name,
            cli.profile_override().as_ref(),
            &cfgd_core::config::MachineIdentity::for_spec(spec),
        )
        .ok_or_else(|| super::host::unknown_entry(spec, name))?;
        ctx.selection = OnceCell::from(selection);
        Ok(ctx)
    }

    /// Record the host binding this run's selection asks for in `state`, the
    /// step a writing run (`apply`, `init`) takes once its store is open. A
    /// config declaring no `hostProfiles` writes nothing.
    pub(in crate::cli) fn record_profile_binding(
        &self,
        state: &StateStore,
    ) -> cfgd_core::errors::Result<()> {
        cfgd_core::config::persist_selection(state, self.startup.path(), self.selection()?)?;
        Ok(())
    }

    /// Keep the commits a composition of this run loaded.
    pub(in crate::cli) fn hold_loaded_commits(
        &self,
        loaded: Vec<cfgd_core::config::SourceLockEntry>,
    ) {
        self.loaded_commits.replace(loaded);
    }

    /// Record the composed commit of each source `carried_out` names as approved
    /// when `sources.lock` has no record of the source. An apply takes this step
    /// once nothing it still asks can stop it.
    pub(in crate::cli) fn approve_loaded_commits(&self, carried_out: impl Fn(&str) -> bool) {
        let mut loaded = self.loaded_commits.take();
        loaded.retain(|entry| carried_out(&entry.name));
        if let Err(e) = cfgd_core::sources::record_first_approvals(self.config_dir(), &loaded) {
            self.printer
                .status_simple(Role::Warn, super::source::sources_lock_update_warning(&e));
        }
    }

    /// The run's state store, opened at most once. A preview on a machine with
    /// no `state.db` reads an empty one held in memory and creates no file.
    ///
    /// The cache root resolves first, through the resolver every module and
    /// source read takes, so a run that cannot place its cache refuses before
    /// the open creates a `state.db` it would leave behind.
    pub(in crate::cli) fn state(&self) -> anyhow::Result<&StateStore> {
        if let Some(state) = self.state.get() {
            return Ok(state);
        }
        debug_assert!(
            !self.store_held.get(),
            "the state store opened while a StoreHold kept it closed"
        );
        super::helpers::module_cache_dir(self.cli)?;
        let command = self.cli.command.as_ref();
        // A replay counts as a preview for the migration gate, and it applies.
        let replays = matches!(command, Some(super::Command::Apply(args)) if !args.dry_run);
        let state = open_detached(
            self.cli.state_dir.as_deref(),
            self.cli.scope(),
            super::config_schema::is_preview(command) && !replays,
        )?;
        Ok(self.state.get_or_init(|| state))
    }

    /// The run's state store, or `None` when it cannot be opened — for the
    /// advisory paths that record if they can and carry on if they cannot.
    pub(in crate::cli) fn state_opt(&self) -> Option<&StateStore> {
        self.state().ok()
    }

    /// Whether the run's `state.db` exists, creating nothing.
    ///
    /// # Errors
    ///
    /// No state directory resolving, or one that cannot be read.
    pub(in crate::cli) fn has_store(&self) -> anyhow::Result<bool> {
        state_store_exists(self.cli.state_dir.as_deref(), self.cli.scope())
    }

    /// Keep the state store closed while this run asks what could refuse it,
    /// when opening it could leave behind a `state.db` a refused run has no
    /// use for: none exists yet, or no home directory resolves.
    ///
    /// A command refused because of its own arguments, or a subject that does
    /// not exist, creates no store. With no home, whether the run may write at
    /// all also turns on the `~/` work the resolved profile, sources and
    /// modules declare, which only the resolution knows;
    /// [`StoreHold::may_write`] asks that question. Meanwhile a package query
    /// reads the recorded state and its prefix waits to be recorded, as a
    /// source conflict does. Over a store that exists and a home that
    /// resolves, or once the store is open, the hold is inert.
    pub(in crate::cli) fn hold_store(&self) -> StoreHold<'_, 'a> {
        // home-optional-ok: a run with no home is one the hold exists for
        let homeless = cfgd_core::home_dir().is_err();
        // A directory this user cannot read is the open's to refuse.
        let absent = || !self.has_store().unwrap_or(true);
        self.store_held
            .set(self.state.get().is_none() && (homeless || absent()));
        StoreHold { run: self }
    }

    /// The recorded state of this run: the held view while a [`StoreHold`]
    /// keeps the store closed, and the store itself otherwise. `None` is a run
    /// with no home and no `state.db`.
    ///
    /// # Errors
    ///
    /// A `state.db` the hold cannot read without writing to it, or the store
    /// failing to open.
    pub(in crate::cli) fn recorded_state(&self) -> anyhow::Result<Option<&StateStore>> {
        if !self.store_held.get() {
            return self.state().map(Some);
        }
        self.held_readable()?;
        Ok(self.held_store())
    }

    /// Record `conflicts` in the run's state store, or keep them for
    /// [`StoreHold::release`] while the store is held.
    pub(in crate::cli) fn record_source_conflicts(
        &self,
        conflicts: &[cfgd_core::composition::ConflictResolution],
    ) {
        if self.store_held.get() {
            self.held_conflicts
                .borrow_mut()
                .extend(conflicts.iter().cloned());
        } else if let Some(state) = self.state_opt() {
            record_conflicts(state, conflicts);
        }
    }

    /// The recorded state while the store is held ([`HeldView::read`]), which
    /// neither migrates an existing `state.db` nor creates a file.
    fn held_view(&self) -> &HeldView {
        self.held_view
            .get_or_init(|| HeldView::read(self.cli.state_dir.as_deref(), self.cli.scope()))
    }

    /// The store [`Self::held_view`] read, while the hold is on.
    fn held_store(&self) -> Option<&StateStore> {
        if !self.store_held.get() {
            return None;
        }
        self.held_view().records.on_disk()
    }

    /// The refusal for a held run whose existing `state.db` could not be read
    /// without writing to it.
    fn held_readable(&self) -> anyhow::Result<()> {
        if self.store_held.get() {
            self.held_view().readable()?;
        }
        Ok(())
    }

    /// A package context over this run's installed-state memo and `state`,
    /// for a run that reads the store without opening it through
    /// [`Self::state`], which creates one that is not there.
    pub(in crate::cli) fn package_context_over<'s>(
        &'s self,
        state: &'s dyn cfgd_core::providers::PackageStateStore,
    ) -> cfgd_core::providers::PackageContext<'s> {
        cfgd_core::providers::PackageContext::with_shared_enumerations(
            self.printer,
            state,
            &self.enumerations,
        )
    }

    /// A package context over this run's ONE installed-state memo.
    ///
    /// Every context built here lends [`Self::enumerations`], so module
    /// resolution (which asks which manager already holds a bare entry), the
    /// profile planner and the reconciler's elision all read one enumeration
    /// per manager for the whole invocation — a context built with
    /// `PackageContext::new` owns a memo of its own and re-asks.
    pub(in crate::cli) fn package_context(
        &self,
    ) -> anyhow::Result<cfgd_core::providers::PackageContext<'_>> {
        if self.store_held.get() {
            return Ok(self.package_context_over(&self.held_view().records));
        }
        let state = self.state()?;
        Ok(
            cfgd_core::providers::PackageContext::with_shared_enumerations(
                self.printer,
                state,
                &self.enumerations,
            ),
        )
    }

    /// The config-free provider registry, built at most once.
    ///
    /// This is the registry a module-only path asks for: it carries the
    /// built-in managers and every configurator this host supports, and knows
    /// nothing of the profile's custom managers or secret backend. A path that
    /// needs the config-aware registry takes the one
    /// [`super::helpers::resolve_desired_state`] hands back instead.
    pub(in crate::cli) fn base_registry(&self) -> &ProviderRegistry {
        self.base_registry.get_or_init(|| self.module_registry())
    }

    /// [`Self::base_registry`] built anew, for a path that changes it.
    pub(in crate::cli) fn module_registry(&self) -> ProviderRegistry {
        // file-strategy-ok: the strategy is set on the next line
        let mut registry = build_registry();
        registry.default_file_strategy = self.file_strategy();
        registry
    }

    /// `spec.fileStrategy`, the strategy a file that declares none deploys under.
    /// The one function every verb asks, a `--module` run included; a config that
    /// does not load answers what an absent field does.
    pub(in crate::cli) fn file_strategy(&self) -> cfgd_core::config::FileStrategy {
        self.config_unannounced()
            // file-strategy-ok: the one reader
            .map_or_else(|_| Default::default(), |cfg| cfg.spec.file_strategy)
    }

    /// Merge every manifest file `spec` references into its inline package
    /// lists, reading each file at most once per run.
    ///
    /// `sources` is the merged profile's own claims, extended in place with
    /// one claim per folded package so a row recorded for a package that only
    /// a source-declared Brewfile names still points at that source.
    pub(in crate::cli) fn resolve_manifest_packages(
        &self,
        spec: &mut PackagesSpec,
        sources: &mut LayerSources,
    ) -> cfgd_core::errors::Result<()> {
        packages::resolve_manifest_packages_cached(spec, sources, &self.config_dir, &self.manifests)
    }
}

#[cfg(any(test, feature = "test-helpers"))]
impl RunContext<'_> {
    /// Run `verb` against a context over `cli`'s config as it stands now, read
    /// the way the process reads it before dispatch.
    pub fn for_test<T>(cli: &Cli, printer: &Printer, verb: impl FnOnce(&RunContext<'_>) -> T) -> T {
        let startup = StartupDocument::load(&cli.config);
        verb(&RunContext::new(cli, printer, &startup))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cfgd_core::test_helpers::test_printer;

    const CONFIG_YAML: &str = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n";
    const PROFILE_YAML: &str = "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  env:\n    - name: editor\n      value: vim\n";

    fn cli_in(dir: &Path) -> Cli {
        Cli {
            config: dir.join("cfgd.yaml"),
            config_explicit: false,
            profile_from_env: false,
            theme_from_env: false,
            profile: None,
            verbose: 0,
            quiet: true,
            no_color: true,
            color: crate::cli::ColorWhen::Auto,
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
            state_dir: Some(dir.join("test-state")),
            config_dir: None,
            cache_dir: None,
            runtime_dir: None,
            scope_arg: crate::cli::ScopeArg::User,
            command: None,
        }
    }

    fn write_config(dir: &Path) {
        std::fs::write(dir.join("cfgd.yaml"), CONFIG_YAML).unwrap();
        std::fs::create_dir_all(dir.join("profiles")).unwrap();
        std::fs::write(dir.join("profiles").join("default.yaml"), PROFILE_YAML).unwrap();
    }

    #[test]
    fn the_run_never_rereads_the_config_from_disk() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path());
        let printer = test_printer();
        let cli = cli_in(dir.path());
        let startup = StartupDocument::load(&cli.config);
        let ctx = RunContext::new(&cli, &printer, &startup);

        let first = ctx.config().unwrap() as *const CfgdConfig;
        // The file is gone: a `config()` that still answers read nothing from
        // disk.
        std::fs::remove_file(dir.path().join("cfgd.yaml")).unwrap();
        let second = ctx.config().unwrap() as *const CfgdConfig;

        assert_eq!(first, second);
    }

    /// The chosen entry is the selection the context answers with from its
    /// first ask, and asks a writing run to record it.
    #[test]
    fn a_context_built_for_a_chosen_entry_selects_it() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path());
        std::fs::write(
            dir.path().join("cfgd.yaml"),
            format!("{CONFIG_YAML}  hostProfiles:\n    laptop: default\n"),
        )
        .unwrap();
        let printer = test_printer();
        let cli = cli_in(dir.path());
        let startup = StartupDocument::load(&cli.config);

        let ctx = RunContext::with_host_entry(&cli, &printer, &startup, "LAPTOP").unwrap();
        let selection = ctx.selection().unwrap();
        assert_eq!(selection.name.as_deref(), Some("default"));
        assert_eq!(selection.reason.to_string(), "hostProfiles:laptop");
        assert!(matches!(
            &selection.write,
            cfgd_core::config::BindingWrite::Set { entry, .. } if entry == "laptop"
        ));
        assert!(RunContext::with_host_entry(&cli, &printer, &startup, "desk").is_err());
    }

    #[test]
    fn each_selection_note_is_said_once_and_a_new_note_still_prints() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path());
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let cli = cli_in(dir.path());
        let startup = StartupDocument::load(&cli.config);
        let ctx = RunContext::new(&cli, &printer, &startup);

        ctx.alert_selection_notes(&["first note".to_string()]);
        ctx.alert_selection_notes(&["first note".to_string(), "second note".to_string()]);
        drop(ctx);
        drop(printer);
        let out = cfgd_core::test_helpers::captured_text(&buf);

        assert_eq!(out.matches("first note").count(), 1, "{out}");
        assert_eq!(out.matches("second note").count(), 1, "{out}");
    }

    #[test]
    fn the_profile_is_resolved_once_per_run() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path());
        let printer = test_printer();
        let cli = cli_in(dir.path());
        let startup = StartupDocument::load(&cli.config);
        let ctx = RunContext::new(&cli, &printer, &startup);

        let (_, name, resolved) = ctx.config_and_profile().unwrap();
        assert_eq!(name, "default");
        let first = resolved as *const ResolvedProfile;

        std::fs::remove_dir_all(dir.path().join("profiles")).unwrap();
        let (_, _, resolved) = ctx.config_and_profile().unwrap();

        assert_eq!(first, resolved as *const ResolvedProfile);
    }

    #[test]
    fn the_state_store_is_opened_once_per_run() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path());
        let state_dir = dir.path().join("state");
        let printer = test_printer();
        let mut cli = cli_in(dir.path());
        cli.state_dir = Some(state_dir.clone());
        let startup = StartupDocument::load(&cli.config);
        let ctx = RunContext::new(&cli, &printer, &startup);

        let first = ctx.state().unwrap() as *const StateStore;
        // A second open would re-create the directory it was told to use, so
        // the directory still being absent afterwards is the proof there was
        // no second open. Unix-only: Windows refuses to unlink the database
        // file the held connection keeps open, so there the proof rests on
        // the OnceCell identity alone.
        #[cfg(unix)]
        std::fs::remove_dir_all(&state_dir).unwrap();
        let second = ctx.state().unwrap() as *const StateStore;

        assert_eq!(first, second);
        #[cfg(unix)]
        assert!(!state_dir.exists());
    }

    #[test]
    fn the_base_registry_is_built_once_per_run() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path());
        let printer = test_printer();
        let cli = cli_in(dir.path());
        let startup = StartupDocument::load(&cli.config);
        let ctx = RunContext::new(&cli, &printer, &startup);

        let first = ctx.base_registry() as *const ProviderRegistry;
        let second = ctx.base_registry() as *const ProviderRegistry;

        assert_eq!(first, second);
    }

    /// The parse is memoized, but the deprecation drain is a separate step, so
    /// reusing the parse cannot start printing notices where the old
    /// name-only path printed none — nor print them twice where it printed
    /// once.
    #[test]
    fn deprecations_are_announced_once_and_never_by_the_name_only_read() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path());
        std::fs::write(
            dir.path().join("cfgd.yaml"),
            format!("{CONFIG_YAML}  theme:\n    overrides:\n      subheader: red\n"),
        )
        .unwrap();
        let (printer, buf) = cfgd_core::output::Printer::for_test();
        let cli = cli_in(dir.path());
        let startup = StartupDocument::load(&cli.config);
        let ctx = RunContext::new(&cli, &printer, &startup);

        assert_eq!(ctx.active_profile_name(), "default");
        assert!(
            cfgd_core::test_helpers::captured_text(&buf).is_empty(),
            "the name-only read parsed the config but must not announce it"
        );

        ctx.config().unwrap();
        ctx.config().unwrap();
        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert_eq!(out.matches("theme.overrides.subheader").count(), 1, "{out}");
    }

    /// A run's config is the startup document's own parse, by reference.
    #[test]
    fn the_run_reads_the_startup_document() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path());
        let printer = test_printer();
        let cli = cli_in(dir.path());
        let startup = StartupDocument::load(&cli.config);
        let ctx = RunContext::new(&cli, &printer, &startup);

        assert!(std::ptr::eq(
            ctx.config().unwrap(),
            startup.config().unwrap()
        ));
    }
}
