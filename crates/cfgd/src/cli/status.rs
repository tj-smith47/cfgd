use super::*;
use cfgd_core::config::LOCAL_LAYER;
use cfgd_core::output::{Doc, KvPair, Role, SectionBuilder, renderer::Table};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusOutput {
    /// The profile this machine runs, as the header's `Profile` row names it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// What chose `profile`: `flag`, `env`, `hostProfiles:<entry>`,
    /// `hostProfiles:<entry> (unbound)` or `spec.profile`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_reason: Option<String>,
    pub last_apply: Option<cfgd_core::state::ApplyRecord>,
    pub drift: Vec<cfgd_core::state::DriftEvent>,
    pub sources: Vec<cfgd_core::state::ConfigSourceRecord>,
    pub pending_decisions: Vec<cfgd_core::state::PendingDecision>,
    pub modules: Vec<ModuleStatusEntry>,
    pub managed_resources: Vec<ManagedResourceRow>,
    /// Source batches no decision row can name (a dotted custom manager) —
    /// withheld from every plan fail-closed, so the dashboard names them here
    /// instead of showing clean-empty. Same lines the `plan` payload's
    /// `warnings` carries; absent when there are none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// True when the source-decision classification failed and
    /// `pendingDecisions` is missing the classified-but-unrecorded items — a
    /// degraded listing is otherwise indistinguishable from a clean empty one
    /// to a `-o json` consumer.
    pub classification_degraded: bool,
    /// The machine-stable cause class, present only when degraded — the
    /// reason string beside it is the human detail and carries no stability
    /// promise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub classification_degraded_code: Option<super::output_types::ClassificationDegradedCode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub classification_degraded_reason: Option<String>,
    /// Whether `drift` is the verdict of a LIVE scan of this machine or the
    /// events something previously recorded. Plain `status` is the fast
    /// recorded-drift dashboard, so on a host with no daemon its `drift` is
    /// empty however far the machine has drifted; only `--scan` (and
    /// `--exit-code`, which implies it) scans.
    /// A consumer differencing an empty list needs to know which of those two
    /// it is holding, and the human line says the same thing in words.
    pub drift_checked_live: bool,
    /// When this machine was last scanned for live drift (`--scan`,
    /// `--exit-code`, `diff`, `verify`, or a daemon reconcile tick) — `None`
    /// when it never has been.
    ///
    /// A scanning run reports its OWN scan here, so the field always describes
    /// the `drift` array beside it. The recorded-state header's age line is
    /// computed from the value read BEFORE any scan, because that line exists
    /// to date state the run did NOT check — and it renders only on the
    /// non-scanning branch, where the two values are the same.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_scan_at: Option<String>,
    /// When each SCOPED check last ran, keyed by the owner token
    /// [`cfgd_core::reconciler::Owner::token`] spells (`module:nvim`) — what
    /// `cfgd diff --module`, `cfgd verify --module` and `cfgd status <module>
    /// --scan` stamp, since none of them may move the machine-wide
    /// `lastScanAt`. A verdict's coverage is read from here and `lastScanAt`
    /// together: a scoped scan checks a module's own files, packages and env
    /// ITEMS, never the env FILES or the profile's packages, so only a module
    /// token can appear as a key.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub scoped_scans: std::collections::BTreeMap<String, String>,
    /// System configurators whose live drift probe itself errored during a
    /// `--scan`. "Could not check" is an unknown verdict, not a clean one:
    /// each renders as its own Drift-section row and `--exit-code` escalates
    /// to the Error exit ahead of `DriftDetected` — the same split `diff`
    /// carries. Empty (and absent from `-o json`) on the recorded-state
    /// branch, which probes nothing.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub system_errors: Vec<super::output_types::SystemCheckError>,
    /// Rows this run owns but could not re-examine, under the same
    /// `standing` key `diff` and `verify` carry: the store's own answer, kept
    /// out of `drift` so a consumer can tell what this run found from what it
    /// carried forward. Populated only on the scanning branch — the
    /// recorded-state dashboard reads `drift` alone.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub standing: Vec<cfgd_core::state::DriftEvent>,
    /// Why the daemon running this config is skipping its reconcile, as
    /// `cfgd daemon status` reports it. Absent when it is reconciling and when
    /// no daemon runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daemon_error: Option<cfgd_core::daemon::TickError>,
}

impl StatusOutput {
    /// Whether this machine stands on any drift a reader must act on: a row
    /// this run found, or one it owns and could not re-examine. The ONE
    /// composition — the closing hint and the `--exit-code` gate both read it,
    /// the same shape `VerifyOutput` and `DiffSummary` carry.
    pub fn any_drift(&self) -> bool {
        !self.drift.is_empty() || !self.standing.is_empty()
    }
}

/// One recorded row as a reader and a `-o json` consumer both receive it: the
/// stored fact, plus the owner the Managed Resources table prints in its Owner
/// column.
///
/// The owner is derived from the module recorded beside the row and the profile
/// this run resolved. One derivation fills the column and the payload, which is what lets the documented
/// `jq '.managedResources[] | select(.owner == "module:nvim")'` name the rows
/// the table shows under `module:nvim`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedResourceRow {
    #[serde(flatten)]
    pub resource: cfgd_core::state::ManagedResource,
    pub owner: String,
}

impl std::ops::Deref for ManagedResourceRow {
    type Target = cfgd_core::state::ManagedResource;

    fn deref(&self) -> &Self::Target {
        &self.resource
    }
}

/// Every recorded row with its owner derived once, for the payload and the
/// table alike.
pub fn managed_resource_payload(
    items: Vec<cfgd_core::state::ManagedResource>,
    profile: Option<&str>,
) -> Vec<ManagedResourceRow> {
    let profile_owner = profile.map_or_else(
        || NO_DETAIL.to_string(),
        |p| cfgd_core::reconciler::Owner::profile(p).token(),
    );
    items
        .into_iter()
        .map(|mut resource| {
            let owner = recorded_row_owner(&resource, &profile_owner);
            if !resource.hash_is_printable() {
                resource.last_hash = None;
            }
            ManagedResourceRow { resource, owner }
        })
        .collect()
}

/// Give each module package row that recorded no manager the one its module's
/// current declaration resolves to.
///
/// A row written before the store kept the manager has none, and the id never
/// spells it. Filled once on the payload, so the table's `npm: cowsay` and
/// `-o json`'s `manager` are one value; a row whose module the config no
/// longer declares keeps none.
pub fn fill_declared_managers(
    rows: &mut [ManagedResourceRow],
    declared: &std::collections::BTreeMap<String, ModuleDeclared>,
) {
    for row in rows.iter_mut() {
        let resource = &mut row.resource;
        if resource.manager.is_some() {
            continue;
        }
        let Some((module, rest)) = module_id_parts(&resource.resource_type, &resource.resource_id)
        else {
            continue;
        };
        let Some(("packages", item)) = rest.split_once(':') else {
            continue;
        };
        let manager =
            row_manager(&module_package_names(item), declared.get(module)).map(str::to_string);
        resource.manager = manager;
    }
}

/// The owner token one recorded row belongs to.
///
/// A row naming a module, in its id or in the module the last apply recorded
/// beside it, is that module's; everything else asks [`recorded_owner`], which
/// is the reconciler's own split.
///
/// `profile_owner` is [`cfgd_core::reconciler::Owner::profile`]'s token for what
/// [`derivable_profile`] answered, which the recorded row does not carry: the
/// owner reads the same vocabulary the reconciler assigns the very actions that
/// wrote these rows, so a package the profile declared reads that token here
/// exactly as the plan and apply trees head its group and as `diff` reports its
/// drift. The header leaves its `Profile` row out for a run that resolved none,
/// so the same derivation decides the owner: a nameless token here would name a
/// profile the row above says nothing has, which is the shape
/// [`derivable_profile`] exists to refuse. Those rows carry [`NO_DETAIL`]
/// instead.
fn recorded_row_owner(r: &cfgd_core::state::ManagedResource, profile_owner: &str) -> String {
    let named = module_id_parts(&r.resource_type, &r.resource_id).map(|(module, _)| module);
    match named.or(r.module.as_deref()) {
        Some(module) => cfgd_core::reconciler::Owner::module(module).token(),
        None => recorded_owner(r, profile_owner),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleStatusEntry {
    pub name: String,
    /// What this host manages for the module — the counts its Managed
    /// Resources rows add up to, from `recorded_module_tallies`, never a
    /// second count taken off the resolved declaration.
    pub packages: usize,
    pub files: usize,
    /// How many scripts the module's recorded `script` row stands for, and 0
    /// for a module with no such row.
    ///
    /// `-o json` only. A script is declared and then run, and nothing checks
    /// one afterwards, so no human row of this report states a fact about a
    /// module's scripts; a consumer reading the recorded rows still gets the
    /// tally beside them.
    pub scripts: usize,
    pub status: String,
    /// Why this host resolves the module to nothing — the reason the header's
    /// `Modules` row prints in its skipped annotation. Absent for a module
    /// that applies here. Without it a gated module reached `-o json` as an
    /// ordinary entry reading `not applied`, and a consumer could not
    /// reconstruct what the human dashboard states.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform_skip_reason: Option<String>,
    /// What resolution can still say about the module's recorded Managed
    /// Resources rows. Display-only — the recorded row is the fact a consumer
    /// reads out of `managedResources`, so the payload shape is the same with
    /// or without it.
    #[serde(skip)]
    pub declared: ModuleDeclared,
}

/// The detail the Managed Resources table renders beside one module's recorded
/// rows: the id records WHAT was applied, and this is what the current
/// resolution can add about it (which directory the files land in, which
/// manager installs a package).
///
/// Empty for a module the config no longer carries — the row still names what
/// cfgd manages, with only the recorded id behind it.
#[derive(Debug, Clone, Default)]
pub struct ModuleDeclared {
    /// Directory the module's declared file targets share, POSIX-folded.
    pub file_root: Option<String>,
    /// Package name to every manager the module declares it under, under BOTH
    /// spellings resolution knows it by: the canonical name the module wrote
    /// and the resolved name its manager installs (`gcc` and apt's
    /// `build-essential` are one package). A recorded row holds whichever
    /// spelling the apply that wrote it had, and a row whose names this map
    /// cannot find loses its manager prefix and renders as a bare list beside
    /// rows spelled `apt:`, `npm:`, `pipx:`.
    ///
    /// A SET per name, because one name can be declared twice: `nvim` resolves
    /// `neovim` under the host's native manager AND under `npm`. Keyed
    /// name-to-one-manager, the second declaration overwrote the first and the
    /// native row's names then disagreed about who installs them.
    pub package_managers: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    /// How many scripts the module declares, from
    /// [`cfgd_core::modules::ModuleSurfaces`] — the `-o json` tally beside the
    /// module's recorded `script` row, which no human row of this report reads.
    pub scripts: usize,
}

impl ModuleDeclared {
    fn of(module: &cfgd_core::modules::ResolvedModule) -> Self {
        let surfaces = cfgd_core::modules::ModuleSurfaces::of_resolved(module);
        Self {
            file_root: common_target_root(&module.files),
            package_managers: module.packages.iter().fold(
                std::collections::BTreeMap::new(),
                |mut map, p| {
                    for name in [&p.canonical_name, &p.resolved_name] {
                        map.entry(name.clone())
                            .or_default()
                            .insert(p.manager.clone());
                    }
                    map
                },
            ),
            scripts: surfaces.script_total(),
        }
    }
}

/// The deepest directory every one of `files` deploys under, POSIX-folded.
///
/// A module deploying one file answers with that file: it IS the whole of what
/// the module put on the machine, and naming its parent would claim a
/// directory cfgd does not manage.
///
/// Breadth is the accepted degrade: a module scattering dotfiles directly under
/// `$HOME` answers with the home directory, which is true but says little. What
/// is NOT accepted is answering with the filesystem root — targets sharing no
/// directory at all have no common root worth naming, and the row falls back to
/// the count alone.
fn common_target_root(files: &[cfgd_core::modules::ResolvedFile]) -> Option<String> {
    let mut targets = files.iter().map(|f| f.target.as_path());
    let mut root: Vec<std::path::Component<'_>> = targets.next()?.components().collect();
    for target in targets {
        let shared = root
            .iter()
            .zip(target.components())
            .take_while(|(a, b)| **a == *b)
            .count();
        root.truncate(shared);
    }
    // `RootDir` (and a Windows `Prefix`) survives truncation, so an emptiness
    // test would let `/` and `C:\` through as roots. The question is whether a
    // DIRECTORY below the filesystem root is still shared.
    if !root
        .iter()
        .any(|c| matches!(c, std::path::Component::Normal(_)))
    {
        return None;
    }
    Some(cfgd_core::to_posix_string(
        root.iter().collect::<std::path::PathBuf>(),
    ))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleStatus {
    pub name: String,
    pub packages: usize,
    pub files: usize,
    /// Counts of the declared surfaces apply runs a phase for but that carry
    /// no per-item recorded state: a phase that ran with nothing to say about
    /// it in status is a phase the reader watched happen and then could not
    /// find. `cfgd module show` itemizes what these summarize.
    ///
    /// Aliases precede env vars here as they do on every surface naming the
    /// pair, so the wire order and the rendered order read alike.
    pub aliases: usize,
    pub env: usize,
    /// Lifecycle hooks the module declares, by name (`preApply`, `onDrift`, …).
    pub scripts: Vec<String>,
    /// The declared surfaces this report renders from: the counts above come
    /// from it, and the wide inventories list its items. Display-only — every
    /// fact it carries that a consumer needs is already a field of its own
    /// beside it, so the payload shape is the same with or without it.
    #[serde(skip)]
    pub declared: cfgd_core::modules::ModuleSurfaces,
    /// System configurators the module contributes settings to, by name.
    pub system: Vec<String>,
    pub depends: Vec<String>,
    pub status: String,
    pub last_applied: Option<String>,
    /// The digests the last apply recorded for this module's declared package
    /// set and its declared files — what the next reconcile compares against
    /// to decide the module is unchanged. RECORDED, so they belong here
    /// rather than on `cfgd module show`, which reads the declaration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub packages_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files_hash: Option<String>,
    /// What the lockfile REMEMBERS about a remote module: the commit its
    /// checkout is pinned at and the integrity digest of the directory that
    /// commit delivered. Absent for a local module, which no lockfile entry
    /// names.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub integrity: Option<String>,
    /// What the run that last applied this module was scoped to, when that was
    /// an isolated `--module` run (`module:nvim`). A profile-wide run leaves it
    /// empty: the profile applied every module it carries, and naming it here
    /// would answer a question about the machine on a report about one module.
    ///
    /// Omitted rather than serialized as `null`, so a payload that has no scope
    /// to state is byte-identical to the one this field was added to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// One row per DECLARED package, carrying what the machine holds — the
    /// state half of the count above. Every row reads `notScanned` unless
    /// `--scan` asked a manager.
    pub package_state: Vec<ModulePackageStatus>,
    /// One row per file this module has deployed, carrying the same verdict
    /// the drift scan reached. Never a bare presence check: a drifted file is
    /// present, and reporting presence as health is the contradiction this
    /// field exists to make unrepresentable.
    pub deployed_files: Vec<ModuleFileStatus>,
    /// Drift on this module's files and packages: a live scan's findings
    /// under `--scan` (or `--exit-code`, which implies it), otherwise the
    /// RECORDED rows the store holds for this module's chain — what a daemon
    /// tick, a `diff`, or an earlier scoped scan found and nothing has
    /// resolved since. See `drift_checked_live` for which one this is.
    pub drift: Vec<ModuleDrift>,
    /// Whether `drift` is the verdict of a live scan of this module or the
    /// rows something previously recorded. Mirrors
    /// `StatusOutput::drift_checked_live` so the two `-o json` shapes read
    /// the same way.
    pub drift_checked_live: bool,
    /// When the machine was last scanned for live drift — the same
    /// machine-wide stamp the fleet dashboard reads, which is what dates the
    /// recorded rows above (a scoped scan never writes it). `None` when no
    /// full check has ever run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_scan_at: Option<String>,
    /// The scoped scan stamps, the same map and the same keys the fleet
    /// payload carries: a `--module` check of THIS module dates its own
    /// report, so `cfgd status nvim` after `cfgd status nvim --scan` reads as
    /// checked without any machine-wide scan having run.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub scoped_scans: std::collections::BTreeMap<String, String>,
    /// A `--scan` run's checks that could not run, from the two passes a
    /// module scan makes: the env probe, keyed by the managed env file's own
    /// path (it exists but could not be read, so every env verdict of this
    /// scan is unknown), and the declared-floor pass, keyed
    /// `<manager>:<package>` for a pinned `minVersion` its manager could not
    /// compare. The itemized view files each row under the section its items
    /// belong to, and only the env probe withholds the Shell verdicts.
    ///
    /// The SAME `systemErrors` shape the fleet payload carries for the same
    /// fact, so a consumer parses one list of `{key, error}` rows on both
    /// surfaces. Rendered as the first-class `error checking drift` row `diff`
    /// mints for the identical check, and it drives the `Error` exit ahead of
    /// `DriftDetected` — unknown outranks known.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub system_errors: Vec<super::output_types::SystemCheckError>,
    /// Rows this module's scope owns that the scan above did not re-check —
    /// the same `standing` key `diff --module` and `verify --module` carry.
    /// `drift` above already folds these in for rendering; populated only
    /// on the scanning branch.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub standing: Vec<cfgd_core::state::DriftEvent>,
}

impl ModuleStatus {
    /// The ONE derivation of this module's verdict: the word the human `Status`
    /// row renders and the word the payload's `state` field carries come from
    /// this single call, so a reader and a machine consumer can never be shown
    /// two different answers about one module.
    ///
    /// `Drifted` is derived, never stored: it is read off the very rows that
    /// fill the Drift section below — a live scan's findings, or the RECORDED
    /// rows the fallback renders — so the verdict word and the section can
    /// never disagree, and this surface cannot call a module `Applied`
    /// while the fleet's Component Health calls the same rows `Drifted`.
    /// `Unknown` comes from the same section's erroring checks, for the same
    /// reason: the Drift section prints them, so the headline above it cannot
    /// claim the verdict they withheld.
    fn state_display(&self) -> (&'static str, Role) {
        cfgd_core::state::module_status_display(&self.status, self.drift_verdict())
    }

    /// Whether this module stands on any drift a reader must act on: a row
    /// this run found, or one its scope owns and could not re-examine. The ONE
    /// composition — the verdict, the closing hint and the `--exit-code` gate
    /// all read it, the same shape `VerifyOutput` and `DiffSummary` carry.
    fn any_drift(&self) -> bool {
        !self.drift.is_empty() || !self.standing.is_empty()
    }

    /// The ONE composition of this module's two drift facts — rows in the
    /// Drift section, checks that could not run — into the verdict both the
    /// `Status` word and the `--exit-code` gate read, so the word a reader
    /// sees and the code a script sees cannot rank the two facts differently.
    ///
    /// A module no check covers reads `Unchecked` rather than the `Clean` an
    /// empty Drift section would otherwise earn: this module's own scoped
    /// stamp counts, so `cfgd status nvim` after `cfgd status nvim --scan`
    /// still reports a verdict a check stands behind.
    fn drift_verdict(&self) -> cfgd_core::state::DriftVerdict {
        covered_verdict(
            cfgd_core::state::DriftVerdict::from_checks(
                self.any_drift(),
                !self.system_errors.is_empty(),
            ),
            check_covers(
                &cfgd_core::reconciler::Owner::module(&self.name).token(),
                self.drift_checked_live,
                self.last_scan_at.as_deref(),
                &self.scoped_scans,
            ),
        )
    }
}

/// The `-o json` body of a module status report: every field of
/// [`ModuleStatus`] plus the derived verdict the human `Status` row shows.
///
/// `state` is composed HERE rather than stored on [`ModuleStatus`], because a
/// stored copy is a second thing to keep in step with the row it must agree
/// with — both halves read one [`ModuleStatus::state_display`] call instead.
/// `status` beside it stays the untouched stored token.
/// `scriptCounts` is derived the same way: `scripts` beside it keeps the hook
/// NAMES it always carried, and the per-hook tally is additive rather than a
/// reshaping of that field.
#[derive(Serialize)]
struct ModuleStatusPayload<'a> {
    #[serde(flatten)]
    module: &'a ModuleStatus,
    state: &'static str,
    /// One entry per declaring hook, in EXECUTION order — an array of
    /// `{hook, count}` rather than an object, because the payload is rebuilt
    /// through `serde_json::Value` on its way out and a JSON object there is a
    /// sorted map: as an object the pairs came back alphabetically, which is
    /// not the order the hooks run in.
    #[serde(rename = "scriptCounts")]
    script_counts: Vec<HookCount>,
}

#[derive(Serialize)]
struct HookCount {
    hook: String,
    count: usize,
}

/// One live-scan finding, carrying both the recorded-shape event a consumer
/// reads and the three display slots a drift row renders from.
///
/// The two halves live on ONE value rather than in two parallel lists so a row
/// can never name an owner, a surface or an item that belongs to a different
/// finding. The event is flattened, so `-o json` sees exactly the
/// [`cfgd_core::state::DriftEvent`] object it always did.
#[derive(Serialize)]
pub struct ModuleDrift {
    #[serde(flatten)]
    pub event: cfgd_core::state::DriftEvent,
    /// The module the finding belongs to — the asked module, or one of the
    /// dependencies its resolution pulled in.
    #[serde(skip)]
    pub owner: String,
    /// Which declared surface it was found on: one of the `SURFACE_*` keys,
    /// or `""` for a recorded whole-module verdict with no surface of its own
    /// (the daemon's bare-name spelling).
    #[serde(skip)]
    pub surface: &'static str,
    /// The thing itself — a deployed path, the package name(s), or an
    /// env/alias name; a whole-module verdict carries its `script` / `skip`
    /// facet here, or nothing for the bare legacy id.
    #[serde(skip)]
    pub item: String,
}

/// The surfaces a per-module drift row can name, spelled as the module
/// document's own `spec` keys so a drift row names the block the reader
/// edits. A live scan mints the first two; the recorded fallback also
/// attributes the machine-scope env/alias rows a scoped diff records.
pub const SURFACE_FILES: &str = "files";
pub const SURFACE_PACKAGES: &str = "packages";
pub const SURFACE_ALIASES: &str = "aliases";
pub const SURFACE_ENV: &str = "env";

/// Classifies recorded drift events by which member of the chain owns them,
/// appending each attributable row to `drift` (and `drifted_ids` /
/// `scanned_packages` where its surface needs them for the sibling sections).
///
/// Ownership is ONE decision, [`super::live_drift::chain_owns_row`] — the
/// same predicate over the same resolved scopes the scoped scans and the
/// daemon's per-module tick ask — so a recorded row cannot be attributed two
/// different ways depending on which path last read it. Everything after
/// that decision is display: the surface a row files under and the item
/// name its row prints.
struct ChainOwnership<'a> {
    /// The module's dependency chain in fold order, as `resolve_modules`
    /// resolves it — platform-gated members and entries already dropped.
    chain: &'a [cfgd_core::modules::ResolvedModule],
    /// One scope per chain member, `chain_scopes` over `chain`, built once by
    /// the caller.
    scopes: &'a [cfgd_core::reconciler::ModuleScope],
    /// Display only: the package arm re-mints a resolved package's drift id
    /// to find the declared name its row prints. Takes no part in ownership.
    managers: &'a std::collections::HashMap<&'a str, &'a dyn cfgd_core::providers::PackageManager>,
    mod_name: &'a str,
}

fn classify_recorded_drift_for_chain(
    events: impl IntoIterator<Item = cfgd_core::state::DriftEvent>,
    cx: &ChainOwnership<'_>,
    drift: &mut Vec<ModuleDrift>,
    drifted_ids: &mut std::collections::HashSet<String>,
    scanned_packages: &mut std::collections::HashMap<
        String,
        std::collections::VecDeque<(String, ModulePackagePresence)>,
    >,
) {
    for event in events {
        let Some(owner) = super::live_drift::chain_owns_row(
            cx.chain,
            cx.scopes,
            &event.resource_type,
            &event.resource_id,
        ) else {
            continue;
        };
        let (surface, item) = match event.resource_type.as_str() {
            "module" => {
                match super::live_drift::split_module_file_resource_id(&event.resource_id) {
                    Some((_, item)) => {
                        drifted_ids.insert(event.resource_id.clone());
                        (SURFACE_FILES, item)
                    }
                    // A faceted legacy id (`<module>:script`,
                    // `<module>:skip`) keeps its facet as the item; the bare
                    // legacy whole-module id has none. No producer mints
                    // either one now.
                    None => (
                        "",
                        cfgd_core::reconciler::module_row_facet(&event.resource_id)
                            .unwrap_or_default()
                            .to_string(),
                    ),
                }
            }
            "env-var" => (SURFACE_ENV, event.resource_id.clone()),
            "alias" => (SURFACE_ALIASES, event.resource_id.clone()),
            "package" => {
                let manager =
                    cfgd_core::reconciler::split_package_drift_resource_id(&event.resource_id)
                        .map(|(manager, _)| manager)
                        .unwrap_or_default();
                // The declared name of the resolved package whose drift id IS
                // this row, minted through the same composer the scope was.
                let resolved = owner
                    .packages
                    .iter()
                    .find(|p| {
                        cfgd_core::reconciler::package_entry_drift_id(
                            &p.manager,
                            &p.resolved_name,
                            cx.managers.get(p.manager.as_str()).copied(),
                        ) == event.resource_id
                    })
                    .map(|p| p.canonical_name.clone());
                // A held manager's floor row is minted under the same package
                // grammar with the manager on both sides, and the scope claims
                // it there too, so it reaches this arm with no resolved
                // package to name it: the entry the reader wrote is the
                // manager.
                let declared = resolved.clone().or_else(|| {
                    owner
                        .held_managers
                        .iter()
                        .find(|h| {
                            // held-id-reader-ok: matched against a recorded row, no floor read
                            cfgd_core::reconciler::package_entry_drift_id(
                                &h.package,
                                &h.package,
                                cx.managers.get(h.package.as_str()).copied(),
                            ) == event.resource_id
                        })
                        .map(|h| h.package.clone())
                });
                let declared = declared.unwrap_or_else(|| event.resource_id.clone());
                // The recorded verdict seeds the same joined package state a
                // live scan fills, so the wide inventory row for a package
                // this report's Drift section names can never read `not
                // scanned` beside the finding — the file rows' rule, applied
                // to every resource kind. A held manager is on the machine and
                // nothing installs it, so its row seeds nothing: its inventory
                // row states the floor verdict.
                if owner.name == cx.mod_name && resolved.is_some() {
                    scanned_packages
                        .entry(declared.clone())
                        .or_default()
                        .push_back((manager.to_string(), ModulePackagePresence::NotInstalled));
                }
                (SURFACE_PACKAGES, declared)
            }
            // The predicate vouches for no other type today; a type it learns
            // to own still needs a surface of its own here.
            _ => continue,
        };
        drift.push(ModuleDrift {
            owner: owner.name.clone(),
            surface,
            item,
            event,
        });
    }
}

/// What a manager reports about one declared package.
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub enum ModulePackagePresence {
    Installed,
    NotInstalled,
    /// Nothing asked: no `--scan`, a `script` package with no manager to ask,
    /// or a manager this host does not have registered.
    NotScanned,
    /// The module's own `platforms` gate rules this package out on this host,
    /// so nothing was ever going to install it. Distinct from `NotScanned`,
    /// which says nobody looked: here the answer is known and `cfgd module
    /// show` renders the same words for the same package.
    PlatformSkipped,
}

impl ModulePackagePresence {
    fn role(self) -> Role {
        match self {
            Self::Installed => Role::Ok,
            Self::NotInstalled => Role::Warn,
            Self::NotScanned | Self::PlatformSkipped => Role::Info,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Installed => "installed",
            Self::NotInstalled => cfgd_core::Absence::NotInstalled.as_str(),
            Self::NotScanned => NOT_SCANNED,
            Self::PlatformSkipped => PLATFORM_SKIPPED,
        }
    }
}

/// What this run can say about one file the module deployed.
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub enum ModuleFilePresence {
    Deployed,
    /// Present, and its content is not what the module declares — the same
    /// verdict the Drift section reports for it, so the two can never disagree.
    Drifted,
    Missing,
    /// Present on disk, content unchecked (no `--scan`). Presence alone is not
    /// health.
    NotScanned,
}

impl ModuleFilePresence {
    fn role(self) -> Role {
        match self {
            Self::Deployed => Role::Ok,
            Self::Drifted => Role::Warn,
            Self::Missing => Role::Fail,
            Self::NotScanned => Role::Info,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Deployed => "deployed",
            Self::Drifted => "drifted",
            Self::Missing => cfgd_core::Absence::Missing.as_str(),
            Self::NotScanned => NOT_SCANNED,
        }
    }
}

/// The one spelling of "cfgd did not ask", shared by both state vocabularies
/// so a reader meets one phrase per report rather than one per section.
const NOT_SCANNED: &str = "not scanned";

/// The wording `cfgd module show` renders for a platform-gated package
/// (`module/list_show.rs`); the two surfaces answer about one declared package
/// and must say the same thing.
pub(in crate::cli) const PLATFORM_SKIPPED: &str = "skipped (platform filter)";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModulePackageStatus {
    pub name: String,
    /// The manager behind this row: the one that answered where a check ran,
    /// and the one the entry resolves to where none did — a name declared
    /// twice under two managers is two rows, and a row naming neither tells a
    /// reader nothing about which entry it is. `None` only for an entry no
    /// manager can take (a platform gate rules it out, or resolution failed),
    /// where naming one would claim a route that does not exist.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manager: Option<String>,
    pub state: ModulePackagePresence,
    /// The floor answer for an entry whose delivery IS the manager it names,
    /// already on this host. `None` for every other row, whose state is the
    /// whole answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held: Option<HeldFloor>,
    /// The bootstrap route a declared floor no available manager meets could
    /// take. `None` for every row whose floor nothing has to be provisioned
    /// for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route: Option<FloorRoute>,
}

/// The route a declared floor no available manager meets could take.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FloorRoute {
    /// The whole answer in words, from the one composer every surface that
    /// STATES a route reads. A `status` installs nothing, so the row carries
    /// the route as a fact and the question stays with the verbs that can act
    /// on the answer.
    pub clause: String,
}

/// What the declared floor of a held manager came to on this host.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeldFloor {
    /// The whole answer in words, from the one composer every surface naming a
    /// held manager reads.
    pub clause: String,
    /// Whether that answer cleared the floor. The presence state says the
    /// manager is here, which stays true below the floor and while its version
    /// cannot be read, so the row's own verdict is decided here.
    pub met: bool,
    /// The version the manager's own binary reported, `null` where the
    /// judgment could read none. A consumer comparing the two operands reads
    /// them as fields; the clause is the sentence for a person.
    pub version: Option<String>,
    pub min_version: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleFileStatus {
    pub path: String,
    pub state: ModuleFilePresence,
}

/// The per-module "Drift" section's frame — the one owner's findings under
/// one heading, which on the module surface already IS the nesting the fleet
/// surface does under each Component Health owner row. The empty branch lives
/// here so the one distinction that matters — a live scan may report a
/// detection, a recorded dashboard may only report what it holds — cannot be
/// made twice and answered differently; the fleet surface's empty verdict is
/// the Component Health heading annotation ([`drift_checked_note`]).
///
/// `verified` is whether ANY check stands behind an empty section: this run
/// scanned, or a scan is on record. Without one the verdict is a report of
/// absence, and it takes `Role::Info` — the role its sibling `No applies
/// recorded yet` already takes on the same screen — never `Role::Ok`, which
/// `diff` refuses for a check that could not run (`Drift undetermined`) and
/// which here painted a green tick over `never scanned`.
fn drift_section<T>(
    doc: Doc,
    drift: &[T],
    check_errors: &[super::output_types::SystemCheckError],
    checked_live: bool,
    verified: bool,
    scan_note: Option<&str>,
    row: impl Fn(SectionBuilder, &T) -> SectionBuilder,
) -> Doc {
    doc.section("Drift", |s| {
        // drift-chain-ok: this section's own empty-ROLE question, which
        // `drift_section` is the one place to answer; the surface's verdict
        // comes from `DriftVerdict::from_checks`.
        if drift.is_empty() && check_errors.is_empty() {
            let role = if verified { Role::Ok } else { Role::Info };
            // Only the live scan may claim a detection. The recorded dashboard
            // has asked nothing of the machine, and "No drift detected" over a
            // host whose last apply left a declared package uninstalled is an
            // assurance no query backs.
            // No hint on this line: the report closes with ONE, and the two
            // together put two spellings of "go check the machine" on a single
            // screen — this one and the header's `--scan` line.
            let subject = if checked_live {
                "No drift detected"
            } else {
                "No drift recorded"
            };
            // When the recording was taken qualifies what "no drift" is worth,
            // so it rides the verdict rather than sitting in a header row the
            // reader has to carry down the page.
            s.status_with(role, subject, |f| match scan_note {
                Some(note) => f.detail(note),
                None => f,
            })
        } else {
            // The same fact, one line above the findings: with rows to state,
            // the verdict line the detail would ride does not exist. It is a
            // label for the rows beneath it rather than a finding of its own,
            // so it takes the iconless role — a glyph here would read as an
            // eighth drift row.
            let s = match scan_note {
                Some(note) => s.status(Role::Secondary, note),
                None => s,
            };
            let s = drift.iter().fold(s, &row);
            // A check that could not run is a finding of its own — never
            // silence, never a drift row: exactly the row `diff` renders for
            // the same failed probe, worded the same way so the two surfaces
            // read as one report.
            check_errors.iter().fold(s, |s, err| {
                s.status_with(Role::Warn, err.subject(), |f| {
                    f.qualifier("error checking drift").detail(&err.error)
                })
            })
        }
    })
}

/// One recorded finding worded for its nested slot under a Component Health
/// owner row: the subject the reader can act on, the terse cause in the muted
/// detail slot, and the source token as the trailing label when a non-local
/// layer declared it — the same vocabulary `cfgd sync` and `cfgd source *`
/// head their groups with.
struct HealthFinding {
    subject: String,
    cause: String,
    label: Option<cfgd_core::output::component::StatusLabel>,
}

impl HealthFinding {
    /// Word one recorded event for the nested slot. `subject` is the item the
    /// owner row above already attributes, so a module FILE finding names the
    /// bare folded path rather than repeating its owner; every other kind
    /// takes [`cfgd_core::output::drift_item_subject`]'s spelling.
    fn of(event: &cfgd_core::state::DriftEvent, subject: Option<String>) -> Self {
        let subject = subject.unwrap_or_else(|| {
            let display_id = cfgd_core::fold_home_in_text(&event.resource_id);
            cfgd_core::output::drift_item_subject(&event.resource_type, &display_id)
        });
        // The recomputed pair when a surface could read one off the machine
        // (`want`/`have`, filled by the heal-on-read pass), the stored pair
        // otherwise; the payload keeps the bytes the row was stored with.
        let want = event
            .want
            .as_deref()
            .or(event.expected.as_deref())
            .unwrap_or_default();
        let have = event
            .have
            .as_deref()
            .or(event.actual.as_deref())
            .unwrap_or_default();
        let cause = cfgd_core::output::drift_cause(&event.resource_type, want, have);
        let label =
            (event.source != LOCAL_LAYER).then(|| cfgd_core::output::component::StatusLabel {
                role: Role::Secondary,
                text: cfgd_core::reconciler::Owner::source(&event.source).token(),
            });
        Self {
            subject,
            cause,
            label,
        }
    }
}

/// The order a drift row's surface sorts in: the `spec` blocks in the order
/// [`SURFACE_ORDER`] lists them, then anything else, alphabetically.
fn surface_rank(surface: &str) -> usize {
    SURFACE_ORDER
        .iter()
        .position(|s| *s == surface)
        .unwrap_or(SURFACE_ORDER.len())
}

/// The surface grouping of the per-module Drift section, in render order:
/// the two scanned surfaces, then the shell pair with aliases leading env
/// vars, as on every surface naming that pair. A whole-module verdict
/// (`surface == ""`) ranks off the end, closing the section.
const SURFACE_ORDER: [&str; 4] = [
    SURFACE_FILES,
    SURFACE_PACKAGES,
    SURFACE_ALIASES,
    SURFACE_ENV,
];

/// Render the per-module "Drift" section: one row per finding, named by the
/// owner and surface it was found on rather than by the id it is stored under
/// (`module:nvim:files /home/u/.zshrc — content differs`).
///
/// Rows are grouped by surface and alphabetical by item within each group,
/// stated here rather than inherited from scan order: a scan visits files and
/// packages in whatever order resolution reached them, so an unsorted section
/// re-orders itself between two runs that found the same drift.
fn render_module_drift_section(
    doc: Doc,
    drift: &[ModuleDrift],
    check_errors: &[super::output_types::SystemCheckError],
    checked_live: bool,
    verified: bool,
    scan_note: Option<&str>,
) -> Doc {
    let mut ordered: Vec<&ModuleDrift> = drift.iter().collect();
    ordered.sort_by(|a, b| {
        surface_rank(a.surface)
            .cmp(&surface_rank(b.surface))
            .then_with(|| a.surface.cmp(b.surface))
            .then_with(|| a.item.cmp(&b.item))
    });
    drift_section(
        doc,
        &ordered,
        check_errors,
        checked_live,
        verified,
        scan_note,
        |s, d| {
            // A whole-module verdict has no surface to name: the subject is
            // the owner token, carrying whatever facet a legacy row spelled
            // after it, and the recorded cause speaks. Nothing mints such a row
            // now; one already in the store renders plain here, counted in no
            // owner's clause.
            let subject = if d.surface.is_empty() {
                let owner = cfgd_core::reconciler::Owner::module(&d.owner).token();
                if d.item.is_empty() {
                    owner
                } else {
                    format!("{owner}:{}", d.item)
                }
            } else {
                format!(
                    "{}:{} {}",
                    cfgd_core::reconciler::Owner::module(&d.owner).token(),
                    d.surface,
                    cfgd_core::fold_home_in_text(&d.item)
                )
            };
            // The module report's rows are terse at every kind, shell
            // included: the subject already names the item, and this section
            // is the inventory a reader scans before running `cfgd diff` for
            // the bytes.
            let cause = cfgd_core::output::drift_terse_cause(
                &d.event.resource_type,
                d.event.expected.as_deref().unwrap_or_default(),
                d.event.actual.as_deref().unwrap_or_default(),
            );
            s.status_with(Role::Warn, subject, |f| f.detail(cause))
        },
    )
}

/// The profile name a `Profile` row may state, or `None` when there is none to
/// state.
///
/// A module-scoped run resolves no profile and stamps the placeholder its
/// callers fall back to (`active_profile_name`), which then reaches the
/// recorded apply and the dashboard reading it. A row saying the profile is
/// `unknown` tells a reader that cfgd lost track of something, when the truth
/// is that the run was never scoped to a profile at all — so the row is left
/// out instead of naming a profile nothing has. The placeholder is no longer
/// RECORDED (an isolated run records its modules, and an underivable profile
/// records nothing), and is still refused here because a store written by an
/// older cfgd still holds rows carrying it.
pub(super) fn derivable_profile(name: &str) -> Option<&str> {
    match name.trim() {
        "" | cfgd_core::config::UNKNOWN_PROFILE => None,
        name => Some(name),
    }
}

/// The row a recorded apply's scope renders as: `Profile base` for a
/// profile-scoped run, `Scope module:nvim` for an isolated one, nothing when
/// the run named neither.
///
/// The key is decided by the value because the two are the same column: a
/// module-scoped run has no profile, and labelling `module:nvim` as a profile
/// would name a profile that does not exist.
pub(super) fn recorded_scope_row(recorded: &str) -> Option<(&'static str, &str)> {
    let value = derivable_profile(recorded)?;
    let owner_prefix = format!("{}:", cfgd_core::reconciler::OwnerKind::Module.as_str());
    Some(if value.starts_with(&owner_prefix) {
        ("Scope", value)
    } else {
        // header-row-ok: what the RECORDED run was scoped to, which can differ
        // from the profile this report is running under
        ("Profile", value)
    })
}

/// The recorded-state header's staleness threshold: a daemon's default
/// reconcile interval. Past this age, the recorded drift a plain `cfgd status`
/// shows could easily be older than a live daemon would ever let it get, so
/// the header hints at `--scan` instead of leaving the reader to guess.
const SCAN_STALENESS_SECS: i64 = cfgd_core::daemon::DEFAULT_RECONCILE_SECS as i64;

/// Build the fleet-wide `cfgd status` Doc. Caller supplies the precomputed
/// payload, the four header facts every surface reporting on a resolved
/// configuration states ([`cfgd_core::output::ConfigHeader`], whose `profile`
/// the caller has already put through `derivable_profile`) and the declared
/// source catalog, which carries the columns the status payload does not
/// (priority, origin, signing demand).
pub fn build_fleet_status_doc(
    output: &StatusOutput,
    head: &cfgd_core::output::ConfigHeader<'_>,
    configured_sources: &[SourceListEntry],
    now: &str,
    decision_contents: &super::DecisionContents,
    resources: &ManagedResourceDetail,
) -> Doc {
    // One derivation for the whole document: the header's `Profile` row and
    // each recorded row's serialized owner come from the same
    // `derivable_profile` answer, so both name the profile or neither does.
    let profile = head.profile;
    let mut doc = Doc::new()
        .heading("Status")
        .kv_rows(cfgd_core::output::config_header_rows(head));
    if let Some(error) = &output.daemon_error {
        doc = super::daemon::tick_error_row(doc, error, now);
    }

    // Only the recorded-state dashboard needs a staleness signal: a `--scan`/
    // `--exit-code` run just checked the machine itself, and the Component
    // Health heading annotation says so (`checked live now`).
    //
    // The date rides that one annotation, and the hint it earns is emitted
    // ONCE at the foot of the report: a header row, a dated verdict and a
    // closing hint were three spellings of one suggestion.
    let freshest = freshest_check_stamp(
        output.last_scan_at.as_deref(),
        output.scoped_scans.values().map(String::as_str),
        output.drift.iter().map(|d| d.timestamp.as_str()),
    );
    let stale = !output.drift_checked_live
        && freshest.is_none_or(|ts| cfgd_core::is_stale_since(ts, now, SCAN_STALENESS_SECS));

    match &output.last_apply {
        Some(last) => {
            doc = doc.section("Last Apply", |s| {
                // The verdict leads: a reader scanning the dashboard needs to
                // know whether the apply succeeded before they need to know
                // what it was scoped to or how stale it is. One `kv_rows`
                // block: the Result row needs a role-tinted value, which only
                // a `KvPair` can carry, and `kv_rows` does not coalesce with
                // a preceding `kv` block.
                let (result_word, result_role) = last.status.human_display();
                let mut rows = vec![KvPair::role_valued("Result", result_word, result_role)];
                // long-line-ok: a hatch is read off its own line, so it cannot wrap
                // decision-summary-ok: the `applies` record's own summary column, unrelated to any pending decision
                if let Some(summary) = &last.summary {
                    // Prose, never the stored column: the wire shape is what
                    // `-o json` carries, and a human row reading
                    // `{"failed":0,"succeeded":22,"total":22}` makes the reader
                    // parse JSON to learn the apply went fine.
                    rows.push(KvPair::new(
                        "Summary",
                        cfgd_core::state::ApplySummary::prose(summary),
                    ));
                }
                if let Some((key, value)) = recorded_scope_row(&last.profile) {
                    rows.push(KvPair::scope_valued(key, value));
                }
                // `Age`, not the stored instant: `-o json`'s `lastApply.timestamp`
                // is where an exact moment is read from, and the dashboard row
                // is answering how stale the machine's last apply is.
                rows.push(KvPair::new(
                    "Age",
                    cfgd_core::humanize_age_magnitude_cell(Some(&last.timestamp), now),
                ));
                s.kv_rows(rows)
            });
        }
        None => {
            doc = doc.status(Role::Info, "No applies recorded yet");
        }
    }

    if !configured_sources.is_empty() {
        doc = doc.section(super::source::list::SOURCES_SECTION, |s| {
            s.table(super::source::list::sources_table(
                configured_sources,
                false,
                now,
            ))
        });
    }

    doc = doc.section_if_nonempty(
        cfgd_core::reconciler::pending_decisions_title(
            output.pending_decisions.len(),
            cfgd_core::reconciler::DecisionsTitleScope::Listing,
        ),
        &output.pending_decisions,
        |s, rows| super::build_pending_decisions_table_section(s, rows, decision_contents),
    );
    // Rendered beside the pending rows those batches would otherwise be:
    // "why isn't requests installed?" must be answerable from the dashboard,
    // not only from a plan/apply run header.
    doc = output
        .warnings
        .iter()
        .fold(doc, |d, w| d.status(Role::Warn, w));

    let health = component_health_rows(output, &resources.item_owners, profile);
    if !health.rows.is_empty() || !health.loose.is_empty() || !output.system_errors.is_empty() {
        doc = doc.section_annotated(
            COMPONENT_HEALTH_SECTION,
            drift_checked_note(output.drift_checked_live, freshest, now),
            |s| {
                let s = health.rows.into_iter().fold(s, |s, row| {
                    // Subject is the owner token, exactly as the tree that
                    // applied the component heads its group; the verdict LEADS
                    // in the role's own colour and the counts are the muted
                    // parenthetical under it — comma-joined onto the end,
                    // `Synced` read as a fourth inventory item, and `Failed` —
                    // the one word the reader is scanning for — landed last
                    // and least prominent behind three counts. Each unresolved
                    // recorded finding nests one step below its owner's row,
                    // so the verdict and its why read as one block.
                    let HealthRow {
                        owner,
                        verdict,
                        role,
                        counts,
                        findings,
                    } = row;
                    let s = s.status_owner_with(role, owner.label(), |f| {
                        let f = f.verdict(verdict);
                        match counts {
                            Some(counts) => f.detail(counts),
                            None => f,
                        }
                    });
                    findings
                        .into_iter()
                        .fold(s, |s, f| s.child_row_labeled(f.subject, f.cause, f.label))
                });
                // A finding no owner row can carry still renders — a plain
                // row, never a silent drop from the one section reporting
                // drift.
                let s = health.loose.into_iter().fold(s, |s, f| {
                    s.status_with(Role::Warn, f.subject, |fields| {
                        let fields = fields.detail(f.cause);
                        match f.label {
                            Some(label) => fields.label(label.role, label.text),
                            None => fields,
                        }
                    })
                });
                // A check that could not run is a finding of its own — never
                // silence, never a drift row: exactly the row `diff` renders
                // for the same failed probe, worded the same way so the two
                // surfaces read as one report.
                output.system_errors.iter().fold(s, |s, err| {
                    s.status_with(Role::Warn, err.subject(), |f| {
                        f.qualifier("error checking drift").detail(&err.error)
                    })
                })
            },
        );
    }

    // Rows the scan owns but could not re-examine, after the live rows it
    // did: the record's own answer, never a member of what this run found.
    doc = super::live_drift::standing_section(doc, &output.standing);

    doc = doc.section_if_nonempty(
        "Managed Resources",
        &output.managed_resources,
        |s, items| {
            // The Method column is declared unconditionally and filled only
            // under `-o wide`, so the shared unfillable-column settle is what
            // keeps it off the default table — one mechanism, not a second
            // header list.
            let mut t = Table::new(["Type", "Owner", "Resource", "Method", "Source"])
                // A package list is what the reader acts on, so a narrow
                // terminal wraps it rather than cutting names off the tail.
                .wrapping()
                .owner_column("Owner");
            for row in managed_resource_rows(items, &output.modules, resources) {
                t = t.row(row);
            }
            s.table(t.without_unfillable_columns())
        },
    );

    // The Pending Decisions section above named the rows; the instruction for
    // answering them joins the foot of the report rather than sitting indented
    // inside that section. It leads the closing block because the scan/heal
    // hint below is the one this report is required to close on
    // (`the_scan_hint_is_said_once_and_last`).
    if !output.pending_decisions.is_empty() {
        doc = doc.hint(cfgd_core::reconciler::answer_decisions_hint(
            output.pending_decisions.len(),
        ));
    }

    // A report that SHOWS drift owes the reader the command that heals it, and
    // that outranks the invitation to look again: an unresolved finding a
    // recent check still stands behind is pending work, whether this run did
    // the looking or read what the last one recorded. Only once that evidence
    // has gone stale does the look outrank the heal.
    if output.any_drift() && !stale {
        doc = doc.hint(super::heal_drift_hint(None));
    } else if stale {
        doc = doc.hint(SCAN_HINT);
    }

    doc.with_data(output)
}

/// The ONE line a recorded-state report closes with when its drift is
/// unchecked or stale: the one command that looks, at the foot of the report.
pub(super) const SCAN_HINT: &str = "`cfgd diff` checks the live machine for drift";

use cfgd_core::reconciler::{ENV_RC_RESOURCE_TYPE, ENV_RESOURCE_TYPE, ENV_SESSION_RESOURCE_TYPE};

/// Stand-in for a resource column with nothing left to say — the same `-` the
/// Config Sources table renders for a version nobody has fetched.
const NO_DETAIL: &str = cfgd_core::ABSENT;

/// What the Managed Resources table renders beyond the recorded rows
/// themselves: whether this run is `-o wide`, and the per-file facts a wide
/// table's rows are made of.
///
/// `module_files` holds each listed module's recorded file manifest — the
/// rows the same apply wrote beside the `files:<n>` aggregate id — and
/// `strategies` is the effective resolution a profile file's Method cell
/// reads. Both stay empty on a surface that renders no per-file rows; the
/// aggregate rendering degrades to the recorded count alone.
#[derive(Default)]
pub struct ManagedResourceDetail {
    pub wide: bool,
    pub module_files: std::collections::BTreeMap<String, Vec<cfgd_core::state::ModuleFileRecord>>,
    pub strategies: cfgd_core::effective::FileStrategies,
    /// Who declares each system setting, env var and alias, which a drift
    /// finding about one is attributed by.
    pub item_owners: cfgd_core::reconciler::ItemOwners,
}

/// The Managed Resources rows, as `[Type, Owner, Resource, Method, Source]`.
///
/// A row [`records_a_script`] claims is not one of them, and the Component
/// Health counts skip the same rows, so the table and the counts above it
/// cannot disagree about what this host manages.
///
/// A recorded row is a state-matching key rather than a report: a `module`
/// row's id carries the owner and the surface inside it, and a `package` row
/// is ONE package where a reader wants the list a manager installed. Both are
/// split out here, so the table can say whose each resource is and can render
/// one row per manager rather than one per package.
///
/// A declared env var and a declared alias each record their own row, so a
/// machine declaring twenty of them would otherwise push every other resource
/// off the screen. They fold the same way a module's files do: one row per
/// owner and kind naming the count, or the entry itself where an owner
/// declared exactly one.
///
/// `-o wide` is the fleet table at full granularity: a module's `files:<n>`
/// aggregate blows up into one row per manifest file, every declared entry gets
/// its own row back, and the Method column fills — a deployed file's resolved
/// strategy in
/// [`cfgd_core::config::FileStrategy::method_label`]'s words, an env surface's
/// own verb from [`cfgd_core::reconciler::recorded_env_method`]. On the
/// default table every Method cell stays [`NO_DETAIL`], and the shared
/// unfillable-column settle drops the column whole; `-o json` carries the raw
/// aggregate ids either way — the pinned wire contract.
///
/// The Owner column is each row's own [`ManagedResourceRow::owner`], derived
/// once by [`recorded_row_owner`] and never re-derived here.
fn managed_resource_rows(
    items: &[ManagedResourceRow],
    modules: &[ModuleStatusEntry],
    detail: &ManagedResourceDetail,
) -> Vec<[String; 5]> {
    let mut rows: Vec<[String; 5]> = Vec::with_capacity(items.len());
    // Keyed by (owner, manager, source) rather than manager alone: two sources
    // delivering one manager's packages are two facts, and a merged row would
    // attribute both to whichever source sorted first. The owner is the one
    // the rows themselves carry, so a group cannot be filed under a second
    // derivation of it.
    let mut own_packages: std::collections::BTreeMap<(&str, &str, &str), Vec<&str>> =
        std::collections::BTreeMap::new();
    // The declared env vars and aliases of one owner, keyed the same way and
    // for the same reason: two layers declaring entries are two facts, and a
    // merged row would file both under whichever source sorted first.
    let mut own_entries: std::collections::BTreeMap<(&str, &str, &str), Vec<&str>> =
        std::collections::BTreeMap::new();

    let aggregates = ModuleAggregates::of(items);
    for r in items {
        if records_a_script(&r.resource_type, &r.resource_id) || aggregates.name(r) {
            continue;
        }
        if let Some((manager, package)) = package_id_parts(&r.resource_type, &r.resource_id) {
            own_packages
                .entry((r.owner.as_str(), manager, r.source.as_str()))
                .or_default()
                .push(package);
            continue;
        }
        let Some((module, rest)) = module_id_parts(&r.resource_type, &r.resource_id) else {
            if !detail.wide && cfgd_core::reconciler::records_an_env_item(&r.resource_type) {
                own_entries
                    .entry((
                        r.owner.as_str(),
                        r.resource_type.as_str(),
                        r.source.as_str(),
                    ))
                    .or_default()
                    .push(r.resource_id.as_str());
                continue;
            }
            let resource = if is_session_env_row(r) {
                session_env_resource()
            } else {
                cfgd_core::fold_home_in_text(&r.resource_id)
            };
            // The recorded kind. Only a row inserted outside the store's
            // writers lacks one, and for an `env` row the verb it was written
            // under then says which of the three env surfaces it is.
            let kind = r.kind.as_deref().unwrap_or_else(|| {
                if r.resource_type == ENV_RESOURCE_TYPE {
                    recorded_env_drift_type(r)
                } else {
                    r.resource_type.as_str()
                }
            });
            rows.push([
                display_type(kind).to_string(),
                r.owner.clone(),
                resource,
                recorded_row_method(r, detail),
                r.source.clone(),
            ]);
            continue;
        };
        let owner = r.owner.clone();
        let declared = modules
            .iter()
            .find(|m| m.name == module)
            .map(|m| &m.declared);
        let (surface, item) = rest.split_once(':').unwrap_or((rest, ""));
        let kind = r.kind.as_deref().unwrap_or(surface);
        if surface == "files" {
            let manifest = detail
                .module_files
                .get(module)
                .map_or(&[][..], Vec::as_slice);
            if detail.wide && !manifest.is_empty() {
                // Full granularity: the aggregate blows up into the manifest
                // the same apply recorded beside it, one row per deployed
                // file with the strategy that row itself carries.
                for rec in manifest {
                    rows.push([
                        display_type(kind).to_string(),
                        owner.clone(),
                        cfgd_core::fold_home_in_text(&rec.file_path),
                        cfgd_core::config::FileStrategy::from_recorded(&rec.strategy)
                            .map_or(NO_DETAIL, |s| s.method_label())
                            .to_string(),
                        r.source.clone(),
                    ]);
                }
                continue;
            }
            rows.push([
                display_type(kind).to_string(),
                owner,
                module_files_resource(item, declared, manifest),
                NO_DETAIL.to_string(),
                r.source.clone(),
            ]);
            continue;
        }
        let resource = match surface {
            "packages" => module_packages_resource(item, r.manager.as_deref()),
            _ if item.is_empty() => NO_DETAIL.to_string(),
            _ => item.to_string(),
        };
        rows.push([
            display_type(kind).to_string(),
            owner,
            resource,
            NO_DETAIL.to_string(),
            r.source.clone(),
        ]);
    }

    for ((owner, manager, source), mut packages) in own_packages {
        packages.sort_unstable();
        rows.push([
            display_type("package").to_string(),
            owner.to_string(),
            format!("{manager}: {}", packages.join(", ")),
            NO_DETAIL.to_string(),
            source.to_string(),
        ]);
    }
    for ((owner, kind, source), mut entries) in own_entries {
        entries.sort_unstable();
        let resource = match entries.as_slice() {
            [only] => (*only).to_string(),
            many => cfgd_core::pluralize(many.len(), display_type(kind)),
        };
        rows.push([
            display_type(kind).to_string(),
            owner.to_string(),
            resource,
            NO_DETAIL.to_string(),
            source.to_string(),
        ]);
    }
    // The recorded order is the state store's (type, id); grouping and
    // splitting break it, so the table sorts what it renders instead of
    // letting the shape of the rows decide the order. Owner first, through the
    // reconciler's own comparator, so a reader moving between this table and a
    // plan or apply tree meets the owners in one order.
    let order = owner_render_order(&rows);
    // Wide multiplies the row count, so the owner rank is a map lookup per
    // comparison rather than a linear scan of the order list.
    let rank: std::collections::HashMap<&str, usize> = order
        .iter()
        .enumerate()
        .map(|(i, owner)| (owner.as_str(), i))
        .collect();
    let rank_of = |token: &String| rank.get(token.as_str()).copied().unwrap_or(order.len());
    rows.sort_unstable_by(|a, b| rank_of(&a[1]).cmp(&rank_of(&b[1])).then_with(|| a.cmp(b)));
    rows
}

/// What each module's own `packages:<names>` and `files:<n>` rows already list.
///
/// A module's install records its action's row and one tracking row per
/// package, which is what a later prune reads. Both are the module's, and a
/// report naming the package twice would count one install as two.
struct ModuleAggregates<'a> {
    /// `(owner, manager, package)`; an empty manager is a row that recorded
    /// none and whose module no longer declares one.
    packages: std::collections::BTreeSet<(&'a str, &'a str, String)>,
    files: std::collections::BTreeSet<&'a str>,
}

impl<'a> ModuleAggregates<'a> {
    fn of(items: &'a [ManagedResourceRow]) -> Self {
        let mut packages = std::collections::BTreeSet::new();
        let mut files = std::collections::BTreeSet::new();
        for r in items {
            let Some((_, rest)) = module_id_parts(&r.resource_type, &r.resource_id) else {
                continue;
            };
            let owner = r.owner.as_str();
            match rest.split_once(':').unwrap_or((rest, "")) {
                ("packages", names) => {
                    let manager = r.manager.as_deref().unwrap_or_default();
                    for name in module_package_names(names) {
                        packages.insert((owner, manager, name.to_lowercase()));
                        packages.insert((owner, manager, installed_name(name)));
                    }
                }
                ("files", _) => {
                    files.insert(owner);
                }
                _ => {}
            }
        }
        Self { packages, files }
    }

    /// Whether `r` is a second record of what a module's own row lists.
    fn name(&self, r: &ManagedResourceRow) -> bool {
        if r.resource_type == "file" {
            return self.files.contains(r.owner.as_str());
        }
        package_id_parts(&r.resource_type, &r.resource_id).is_some_and(|(manager, package)| {
            [manager, ""].into_iter().any(|manager| {
                self.packages
                    .contains(&(r.owner.as_str(), manager, package.to_lowercase()))
            })
        })
    }
}

/// The name a tracking row holds for a package a module spells as an import
/// path with a version: `go` records `example.com/cmd/tool@latest` as `tool`.
fn installed_name(declared: &str) -> String {
    let (path, _version) = declared.rsplit_once('@').unwrap_or((declared, ""));
    let path = if path.is_empty() { declared } else { path };
    path.rsplit('/').next().unwrap_or(path).to_lowercase()
}

/// The Method cell of a recorded row that names no module — filled only under
/// `-o wide`, so the default table's settle drops the column whole.
///
/// An env file's method is the verb its own apply ran (`write` / `inject`),
/// reconstructed by [`cfgd_core::reconciler::recorded_env_method`]; the
/// live-session row names an act, not a file, and carries none. A profile
/// file's method is its RESOLVED strategy, asked of the one effective lookup
/// and only for a target the effective state still declares — a recorded row
/// outliving its declaration reads [`NO_DETAIL`] rather than a guessed
/// default. Every other kind (a package, a script, a system setting, a
/// secret) deploys nothing a method could name.
fn recorded_row_method(
    r: &cfgd_core::state::ManagedResource,
    detail: &ManagedResourceDetail,
) -> String {
    if !detail.wide {
        return NO_DETAIL.to_string();
    }
    if r.resource_type == ENV_RESOURCE_TYPE {
        if is_session_env_row(r) {
            return NO_DETAIL.to_string();
        }
        return cfgd_core::reconciler::recorded_env_method(&r.resource_id).to_string();
    }
    if r.resource_type == "file" {
        // home-optional-ok: a recorded id that names no resolvable path
        // declares no target, and the cell shows none.
        return cfgd_core::expand_tilde(
            std::path::Path::new(&r.resource_id),
            cfgd_core::FILE_TARGET_ROLE,
        )
        .ok()
        .and_then(|target| detail.strategies.for_declared_target(&target))
        .map_or(NO_DETAIL, |s| s.method_label())
        .to_string();
    }
    NO_DETAIL.to_string()
}

/// The Owner column's token for a recorded row no module declares.
///
/// The split is the reconciler's own, and asked of the reconciler rather than
/// re-derived: an `env` row is a file cfgd authored, a source line cfgd planted
/// in a file the user owns, or a session cfgd published, and each carries the
/// same group suffix `reconciler::owner_of` heads its tree group with. The
/// write-vs-inject half of that question has exactly one answerer,
/// [`cfgd_core::reconciler::recorded_env_method`], because the recorded id
/// drops the verb; asking it a second way here is how a table and a tree came
/// to disagree about which group owns `~/.bashrc`.
///
/// Everything else in this branch is the profile's: a row a module declares
/// carries that module, and [`recorded_row_owner`] answers it first.
fn recorded_owner(r: &cfgd_core::state::ManagedResource, profile_owner: &str) -> String {
    if r.resource_type != ENV_RESOURCE_TYPE {
        return profile_owner.to_string();
    }
    cfgd_core::reconciler::Owner::cfgd(recorded_env_group(r)).token()
}

/// The cfgd group a recorded `env` row belongs to: the session for the one row
/// whose id names the act, and otherwise the group the verb that wrote it
/// belongs to. The ONE reading, shared by the Owner column, the Type cell and
/// the Component Health counts, so the three cannot classify one row three
/// ways.
fn recorded_env_group(r: &cfgd_core::state::ManagedResource) -> &'static str {
    if is_session_env_row(r) {
        return cfgd_core::reconciler::SESSION_GROUP;
    }
    env_method_group(cfgd_core::reconciler::recorded_env_method(&r.resource_id))
}

/// The cfgd group an env verb's output belongs to, the same split
/// `reconciler::owner_of` makes over the ACTIONS, made here over the verb a
/// recorded row survives with.
fn env_method_group(method: &str) -> &'static str {
    if method == cfgd_core::reconciler::ENV_VERB_INJECT {
        cfgd_core::reconciler::SHELL_GROUP
    } else {
        cfgd_core::reconciler::ENV_GROUP
    }
}

/// The owner a rendered token names, read back so the table can be ordered by
/// the same comparator that ordered the run.
///
/// A cell naming an owner comes from [`cfgd_core::reconciler::Owner::token`]
/// and parses. The one cell that does not is [`NO_DETAIL`], the `-` a
/// profile-declared row carries when the run resolved no profile to name it
/// after: `None` is that cell, and [`owner_render_order`] leaves it out of the
/// order, which sorts every such row after the last named owner.
fn owner_from_token(token: &str) -> Option<cfgd_core::reconciler::Owner> {
    let (kind, name) = cfgd_core::output::split_owner_token(token)?;
    Some(cfgd_core::reconciler::Owner {
        kind: cfgd_core::reconciler::OwnerKind::from_token(kind)?,
        name: name.to_string(),
    })
}

/// The Owner column's tokens in the order the plan and apply trees render
/// their groups, asked of [`cfgd_core::reconciler::Owner::order`] — the one
/// way to order owners outside the phase builder, so this table and the tree
/// beside it read the same sequence rather than two.
///
/// A cell naming no owner ([`NO_DETAIL`]) is not in the returned order, so the
/// caller's rank puts it past every named one: a row nothing can attribute
/// sorts under the rows that can be.
fn owner_render_order(rows: &[[String; 5]]) -> Vec<String> {
    let mut owners: Vec<cfgd_core::reconciler::Owner> = rows
        .iter()
        .filter_map(|r| owner_from_token(&r[1]))
        .collect();
    cfgd_core::reconciler::Owner::order(&mut owners);
    owners
        .iter()
        .map(cfgd_core::reconciler::Owner::token)
        .collect()
}

/// Whether this recorded row is the live-session env surface — the one row
/// whose stored id names the ACT (`refresh`) rather than a resource.
fn is_session_env_row(r: &cfgd_core::state::ManagedResource) -> bool {
    r.resource_type == ENV_RESOURCE_TYPE
        && r.resource_id == cfgd_core::state::ENV_SESSION_RESOURCE_ID
}

/// What the Resource column calls the live-session env surface.
///
/// A heading reading `Managed Resources` has to name a resource, and on a host
/// with nothing to publish INTO, the row says so with the same sentence the
/// apply settles that action with — the dashboard resolving it from the same
/// probe rather than reporting a surface it cannot reach as ordinary state.
fn session_env_resource() -> String {
    let noun = cfgd_core::output::drift_kind_label(ENV_SESSION_RESOURCE_TYPE);
    if cfgd_core::session_manager_available() {
        noun.to_string()
    } else {
        format!("{noun} — {}", cfgd_core::NO_SESSION_MANAGER)
    }
}

/// The drift `resource_type` a recorded `env` row's own surface is reported
/// under, so both the Type cell and the Component Health count noun read
/// through the ONE vocabulary every other row uses ([`display_type`] and
/// [`cfgd_core::output::drift_kind_label`]) rather than a second word list
/// that could drift from what `verify` calls the same resource.
fn recorded_env_drift_type(r: &cfgd_core::state::ManagedResource) -> &'static str {
    match recorded_env_group(r) {
        cfgd_core::reconciler::SESSION_GROUP => ENV_SESSION_RESOURCE_TYPE,
        cfgd_core::reconciler::SHELL_GROUP => ENV_RC_RESOURCE_TYPE,
        _ => ENV_RESOURCE_TYPE,
    }
}

/// The `(manager, package)` halves of a `package` row's id, read through the
/// producer's own [`cfgd_core::state::split_package_resource_id`]. `None` for
/// every other resource type, and for an id the split cannot read — such a
/// row is rendered as it stands rather than half-parsed into a row claiming a
/// manager it never named.
fn package_id_parts<'a>(resource_type: &str, resource_id: &'a str) -> Option<(&'a str, &'a str)> {
    if resource_type != "package" {
        return None;
    }
    cfgd_core::state::split_package_resource_id(resource_id)
}

/// The `(module, remainder)` halves of a `module` row's `<name>:<surface>[…]`
/// id.
fn module_id_parts<'a>(resource_type: &str, resource_id: &'a str) -> Option<(&'a str, &'a str)> {
    if resource_type != "module" {
        return None;
    }
    resource_id
        .split_once(':')
        .filter(|(module, rest)| !module.is_empty() && !rest.is_empty())
}

/// Whether a recorded row names a script a run executed rather than a resource
/// this host manages: a module's `<name>:script` row, and the profile-level
/// `script` / `Running script` rows an inline lifecycle step writes.
///
/// A script is declared and then run, and no check ever looks at it again, so
/// there is no status to state about one. Both walks that read recorded rows
/// ask this — the Managed Resources table and the Component Health counts that
/// must agree with it — and `-o json` still carries every row raw.
///
/// The module arm reads the tail through
/// [`cfgd_core::reconciler::module_row_facet`], the one reader of that
/// grammar.
fn records_a_script(resource_type: &str, resource_id: &str) -> bool {
    resource_type == "script"
        || resource_type == "Running script"
        || (resource_type == "module"
            && cfgd_core::reconciler::module_row_facet(resource_id) == Some("script"))
}

/// A module's file deployment: where the files land, and how many the apply
/// that recorded the row declared. The count is the recorded fact; the root is
/// what the current resolution says about it. Full paths are
/// `cfgd status -o wide`'s job — except a manifest of ONE, where the bare
/// folded path IS the whole deployment: a count of one is not an aggregate,
/// and `<root> (1 file)` spends a parenthetical restating the row beside it.
fn module_files_resource(
    recorded_count: &str,
    declared: Option<&ModuleDeclared>,
    manifest: &[cfgd_core::state::ModuleFileRecord],
) -> String {
    if module_files_count(recorded_count) == Some(1)
        && let [only] = manifest
    {
        return cfgd_core::fold_home_in_text(&only.file_path);
    }
    let count = module_files_count(recorded_count).map(|n| cfgd_core::pluralize(n, "file"));
    let root = declared
        .and_then(|d| d.file_root.as_deref())
        .map(cfgd_core::fold_home_in_text);
    match (root, count) {
        (Some(root), Some(count)) => format!("{root} ({count})"),
        (Some(root), None) => root,
        (None, Some(count)) => count,
        (None, None) => NO_DETAIL.to_string(),
    }
}

/// A module's package install: the names the apply recorded, alphabetical, led
/// by the manager that installs them.
///
/// One recorded row is one manager's group (the planner groups them that way),
/// and `manager` is the row's own: the one the apply recorded, or for an older
/// row the one [`fill_declared_managers`] resolved, the same value `-o json`
/// carries.
fn module_packages_resource(recorded: &str, manager: Option<&str>) -> String {
    let names = module_package_names(recorded);
    if names.is_empty() {
        return NO_DETAIL.to_string();
    }
    let list = names.join(", ");
    match manager {
        Some(manager) => format!("{manager}: {list}"),
        None => list,
    }
}

/// The manager that installed every name in one recorded row, or `None` when
/// resolution cannot say.
///
/// The INTERSECTION of the per-name manager sets, not their union: the planner
/// emits one action — and so one recorded row — per manager, so every name in a
/// row shares an installer, and a name declared under two managers narrows to
/// the one its row-mates agree on. Taking one manager per name instead let
/// `neovim`, declared natively AND under npm, decide the whole native row's
/// answer was ambiguous.
///
/// A name the module no longer declares is skipped rather than answered for:
/// resolution says nothing about it, and letting it veto the row dropped the
/// manager prefix from a row whose other fifteen names all named one.
fn row_manager<'a>(names: &[&str], declared: Option<&'a ModuleDeclared>) -> Option<&'a str> {
    let declared = declared?;
    let mut shared: Option<std::collections::BTreeSet<&str>> = None;
    for name in names {
        let Some(declared_managers) = declared.package_managers.get(*name) else {
            continue;
        };
        let managers: std::collections::BTreeSet<&str> =
            declared_managers.iter().map(String::as_str).collect();
        shared = Some(match shared {
            Some(acc) => acc.intersection(&managers).copied().collect(),
            None => managers,
        });
    }
    let shared = shared?;
    (shared.len() == 1)
        .then(|| shared.into_iter().next())
        .flatten()
}

/// The package names one `module:<name>:packages:<a,b,c>` id records, sorted.
///
/// The ONE read of that field, shared by the table cell and the per-module
/// tally the Component Health row reports — a count derived a second way is
/// how the headline came to claim 28 packages over a table listing 24.
fn module_package_names(recorded: &str) -> Vec<&str> {
    let mut names: Vec<&str> = recorded.split(',').filter(|n| !n.is_empty()).collect();
    names.sort_unstable();
    names
}

/// The file count one `module:<name>:files:<n>` id records.
fn module_files_count(recorded: &str) -> Option<usize> {
    recorded.parse::<usize>().ok()
}

/// One module's share of the Managed Resources table: a slot per module-owned
/// kind the Type column spells (`env` is cfgd's own, so it has none here),
/// plus the script count only `-o json` reads.
///
/// A named struct rather than a tuple because the headline reads every slot in
/// order and a kind reaching the table has to be given one — an unnamed
/// position is what let the `script` rows fall out of the summary silently.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct ModuleTally {
    pub packages: usize,
    pub files: usize,
    /// `-o json`'s `scripts`, which the table states no row for and the
    /// headline counts no clause for.
    pub scripts: usize,
}

/// What the Managed Resources table says this host manages for each module.
///
/// A module's Component Health row reports these counts rather than the
/// module's resolved declaration, because the two answer different questions
/// and the report put them one section apart: resolution says what the module
/// WOULD put on a host, the recorded rows say what cfgd HAS put on this one.
/// Only the second is what the table beneath the health rows lists, and a
/// health row that disagrees with the table under it is a report arguing with
/// itself.
///
/// `declared` is what the table's own cells read for the same rows, so the two
/// renderings of one row cannot name different numbers. The `scripts` slot is
/// the exception: it serves `-o json` alone, the table rendering no script row
/// and the health clause counting no scripts.
pub(super) fn recorded_module_tallies(
    items: &[ManagedResourceRow],
    declared: &std::collections::BTreeMap<String, ModuleDeclared>,
) -> std::collections::BTreeMap<String, ModuleTally> {
    let mut tallies: std::collections::BTreeMap<String, ModuleTally> =
        std::collections::BTreeMap::new();
    let aggregates = ModuleAggregates::of(items);
    for r in items {
        let Some((module, rest)) = module_id_parts(&r.resource_type, &r.resource_id) else {
            if let Some(module) = r.module.as_deref().filter(|_| !aggregates.name(r)) {
                match r.resource_type.as_str() {
                    "package" => tallies.entry(module.to_string()).or_default().packages += 1,
                    "file" => tallies.entry(module.to_string()).or_default().files += 1,
                    _ => {}
                }
            }
            continue;
        };
        let (surface, detail) = rest.split_once(':').unwrap_or((rest, ""));
        let entry = tallies.entry(module.to_string()).or_default();
        match surface {
            "packages" => entry.packages += module_package_names(detail).len(),
            "files" => entry.files += module_files_count(detail).unwrap_or(0),
            // Every hook a module runs collapses onto one `module:<name>:script`
            // id, so the recorded row carries no count of its own and the number
            // comes from the declaration — assigned, not accumulated, because a
            // second such row is the same row.
            "script" => entry.scripts = declared.get(module).map_or(0, |d| d.scripts),
            _ => {}
        }
    }
    tallies
}

/// The section naming every owner that holds managed state on this host, one
/// row per component with its verdict leading.
const COMPONENT_HEALTH_SECTION: &str = "Component Health";

/// The ONE human rendering of a drift check's freshness, over all three
/// states a report can be in: this run checked the machine itself (`checked
/// live now`), a recorded check stands (`checked 3m ago`), or nothing ever
/// has (`drift never checked`). Both surfaces dating a drift verdict read it
/// — the fleet Component Health heading's muted annotation, where the empty
/// verdict LIVES on the fleet surface, and the module Drift section's
/// qualifier — so one screen cannot date one fact in two vocabularies. The
/// age and its unsubtractable-stamp fallback come from
/// [`cfgd_core::humanize_age_cell`], the same degradation every other age
/// slot takes; the ISO instant stays in `-o json`'s `lastScanAt`. `None` with
/// `checked_live` false is a host nothing has ever checked — neither a
/// machine-wide scan nor a scoped one, since [`freshest_check_stamp`] folds
/// both before this is asked.
fn drift_checked_note(checked_live: bool, last_scan_at: Option<&str>, now: &str) -> String {
    if checked_live {
        return "checked live now".to_string();
    }
    match last_scan_at {
        Some(ts) => format!("checked {}", cfgd_core::humanize_age_cell(Some(ts), now)),
        None => "drift never checked".to_string(),
    }
}

/// The most recent instant a check stands behind a recorded report, folded
/// over all three things that can date one: the machine-wide scan stamp, the
/// scoped scans' own stamps, and a recorded drift row minted after either. A
/// scoped scan deliberately never moves the machine-wide stamp — one module's
/// files and packages are not evidence the machine was checked — so it dates
/// the report through `scoped_stamps` instead, and a scoped scan that healed
/// every row it found leaves a date rather than reading as never checked.
/// Both recorded surfaces feed their freshness note and staleness gate from
/// this one fold. ISO 8601 UTC stamps from [`cfgd_core::utc_now_iso8601`]
/// compare lexically.
fn freshest_check_stamp<'a>(
    last_scan_at: Option<&'a str>,
    scoped_stamps: impl Iterator<Item = &'a str>,
    row_stamps: impl Iterator<Item = &'a str>,
) -> Option<&'a str> {
    row_stamps.chain(scoped_stamps).chain(last_scan_at).max()
}

/// Whether a check stands behind a verdict for `owner_token`: a scoped scan
/// stamped this owner, or a check the scan REACHES ran — this run live, or the
/// machine-wide stamp.
///
/// The ONE coverage question every surface deriving a component's word asks,
/// so a `Synced` can never render beside an annotation saying nothing was ever
/// checked. The question is per OWNER because a machine-wide scan is not a
/// machine-wide answer: it evaluates the resource types
/// [`super::live_drift::FULL_CHECK_RESOLVABLE_TYPES`] names, and every owner
/// outside that reach ([`scan_reaches`]) stays as unchecked after a `--scan`
/// as before it. Only a module token can be a `scoped` key — a scoped scan
/// checks a module's own files, packages and env ITEMS, never the env FILES or
/// the profile's packages — so `cfgd:env` and `profile:*` are covered by a
/// live check or the machine-wide stamp alone, without a second branch here.
fn check_covers(
    owner_token: &str,
    checked_live: bool,
    last_scan_at: Option<&str>,
    scoped: &std::collections::BTreeMap<String, String>,
) -> bool {
    scoped.contains_key(owner_token)
        || (scan_reaches(owner_token) && (checked_live || last_scan_at.is_some()))
}

/// Whether a full live check evaluates anything this owner owns.
///
/// The ONE exclusion, derived from what the scan actually looks at: every
/// resource type in [`super::live_drift::FULL_CHECK_RESOLVABLE_TYPES`] belongs
/// to a module, the profile, `cfgd:env`, `cfgd:shell` or `cfgd:managers`, and
/// none of them to `cfgd:session` — the live session is published, never
/// probed, so no scan can vouch for it and its row keeps stating the record's
/// own fact. `every_owner_the_scan_never_reaches_is_excluded_from_coverage`
/// derives that reached set through [`finding_owner`] and fails if this
/// disagrees.
fn scan_reaches(owner_token: &str) -> bool {
    !matches!(
        cfgd_core::output::split_owner_token(owner_token),
        Some((kind, name))
            if kind == cfgd_core::reconciler::OwnerKind::Cfgd.as_str()
                && name == cfgd_core::reconciler::SESSION_GROUP
    )
}

/// [`check_covers`] applied to a verdict: an owner no check covers cannot earn
/// the `Clean` [`cfgd_core::state::DriftVerdict::from_checks`] returns when it
/// found nothing, and reads [`cfgd_core::state::DriftVerdict::Unchecked`]
/// instead. `Drifted` and `Unknown` come through untouched — an unresolved
/// finding and a check that errored are each themselves evidence, and a row
/// rendering the finding beneath it must not call the owner unchecked.
fn covered_verdict(
    verdict: cfgd_core::state::DriftVerdict,
    covered: bool,
) -> cfgd_core::state::DriftVerdict {
    match verdict {
        cfgd_core::state::DriftVerdict::Clean if !covered => {
            cfgd_core::state::DriftVerdict::Unchecked
        }
        other => other,
    }
}

/// One Component Health row: the owner the run's trees head their groups
/// with, the verdict word and role from the workspace's one module-state
/// vocabulary, the counts clause (a clean owner's inventory, a drifted
/// owner's SHORTFALL — `1 of 6 files`, never the raw inventory a reader
/// would have to subtract from), and the owner's unresolved recorded
/// findings, nested one step below the row.
struct HealthRow {
    owner: cfgd_core::reconciler::Owner,
    verdict: &'static str,
    role: cfgd_core::output::Role,
    counts: Option<String>,
    findings: Vec<HealthFinding>,
}

/// The whole Component Health derivation: the owner rows, and the findings
/// no owner row can carry (a profile-declared row on a machine with no
/// derivable profile, or a package neither a module's resolution nor the
/// profile's recorded rows declare) — rendered as plain rows so a recorded
/// finding never silently drops from the one section that reports drift.
struct ComponentHealth {
    rows: Vec<HealthRow>,
    loose: Vec<HealthFinding>,
}

/// How one finding lands under its Component Health owner row: a nested
/// child with a subject of its own, or the owner row's OWN verdict — the
/// daemon's whole-module spelling names nothing but the module, so a child
/// row would only repeat the token one line above it.
enum FindingSlot {
    /// A child row; `None` subject takes
    /// [`cfgd_core::output::drift_item_subject`]'s spelling.
    Child(Option<String>),
    /// No child: the owner row flips to `Drifted` and that IS the finding.
    OwnerVerdict,
}

/// Who declares each `(manager, package)` pair this render knows about,
/// derived ONCE off a [`StatusOutput`] before the findings are walked.
///
/// [`package_owner`] used to answer each finding by scanning `modules` and then
/// `managed_resources` from the top, splitting every recorded row's package
/// list as it went: a machine with a few hundred findings and a few thousand
/// recorded rows paid hundreds of thousands of string splits per render. The
/// answer is the same one; only the number of times the rows are read changed.
///
/// The two halves stay separate because the precedence is: a module declaring
/// ANY of a row's names outranks a profile row holding one of them, and a
/// merged map would let the name order decide instead.
struct PackageOwners {
    /// `(manager, package)` to the FIRST module of `output.modules` whose
    /// resolution declares it, carrying that module's index so a row naming
    /// several packages answers with the earliest-declared module, as the
    /// `find` over modules this replaced did.
    by_module: std::collections::BTreeMap<(String, String), (usize, cfgd_core::reconciler::Owner)>,
    /// The `(manager, package)` pairs the profile's own recorded rows hold.
    by_profile: std::collections::BTreeSet<(String, String)>,
}

impl PackageOwners {
    fn of(output: &StatusOutput) -> Self {
        use cfgd_core::reconciler::Owner;
        let mut by_module = std::collections::BTreeMap::new();
        for (index, module) in output.modules.iter().enumerate() {
            for (name, managers) in &module.declared.package_managers {
                for manager in managers {
                    by_module
                        .entry((manager.clone(), name.clone()))
                        .or_insert_with(|| (index, Owner::module(&module.name)));
                }
            }
        }
        let mut by_profile = std::collections::BTreeSet::new();
        for row in output
            .managed_resources
            .iter()
            .filter(|r| r.module.is_none())
        {
            let Some((manager, declared)) = package_id_parts(&row.resource_type, &row.resource_id)
            else {
                continue;
            };
            for name in declared.split(',').map(str::trim) {
                by_profile.insert((manager.to_string(), name.to_string()));
            }
        }
        Self {
            by_module,
            by_profile,
        }
    }
}

/// Which owner a `<manager>:<names>` package row belongs to: the module whose
/// current resolution declares one of the names under that manager, then the
/// profile when the profile's own recorded package rows hold one of them.
///
/// A package NOBODY declares gets no owner at all — pinning it on the profile
/// reported a wrong owner as drifted while the real one read clean. Shared by
/// the finding walk and the erroring-check walk, which mint the same id.
fn package_owner(
    resource_id: &str,
    owners: &PackageOwners,
    profile_owner: Option<&cfgd_core::reconciler::Owner>,
) -> Option<cfgd_core::reconciler::Owner> {
    // The id's own producer owns its grammar; a hand-guessed separator here is
    // how a declared package rendered loose while its owner read clean.
    let (manager, names) = cfgd_core::reconciler::split_package_drift_resource_id(resource_id)?;
    let names = || names.iter().map(|name| name.trim());
    // A legacy comma-joined row names several packages, and the module that
    // declares one FIRST owns it however the names are ordered in the id.
    if let Some((_, owner)) = names()
        .filter_map(|name| {
            owners
                .by_module
                .get(&(manager.to_string(), name.to_string()))
        })
        .min_by_key(|(index, _)| *index)
    {
        return Some(owner.clone());
    }
    // The profile's declaration is its own recorded package rows, read back
    // through the same split their producer's composer is pinned against.
    let profile_declares = names().any(|name| {
        owners
            .by_profile
            .contains(&(manager.to_string(), name.to_string()))
    });
    profile_declares.then(|| profile_owner.cloned()).flatten()
}

/// Whether a check-error key names an env surface, the first of the three key
/// grammars the erroring-check producers mint.
///
/// Judged by SHAPE rather than by a `/` substring: a slash is legal inside a
/// package name (`npm:@scope/name`, `go:github.com/foo/bar`), so a substring
/// test hands those to the env surface — the env owner reads `Unknown` while
/// the module that declared the package still reads `Synced`. The env producer
/// mints its key from a real path, which is absolute wherever a home directory
/// resolved and keeps its leading `~/` where none did; both are accepted,
/// because the tilde form is what the producer emits on a host with no `HOME`,
/// and no package id takes either shape.
///
/// The ONE answer to that question: the Component Health attribution below and
/// the module report's split of its erroring checks across the Packages and
/// Shell sections both ask it, so neither can read a key the way the other
/// would not.
///
/// Asked of the SHAPE, because the file's name is one the env engine spells
/// differently per platform and per dialect: the producer folds the path it
/// actually probed through `to_posix_string`, so a Windows key keeps its drive
/// and answers `is_absolute` there exactly as a POSIX key does here. Matching a
/// basename instead would accept a key that is no path at all, and every key
/// this predicate sees was minted on the host now reading it.
fn check_key_names_env_surface(key: &str) -> bool {
    std::path::Path::new(key).is_absolute() || key.starts_with("~/")
}

/// Which Component Health owner a check that could not run belongs to, so the
/// owner's verdict states the unknown instead of a word only an answered
/// check earns.
///
/// One arm per key grammar the three producers mint: an env surface's own
/// path, a package floor's `<manager>:<package>` drift id, and a system
/// configurator's bare name, which belongs to the last declaration to
/// configure it, as a drifted key no declaration spells does. A key no owner claims stays loose, and
/// its row still renders at the foot of the section.
///
/// A path key is classified by the verb that wrote it, through the same one
/// answerer [`recorded_owner`] asks, so a failed check on `~/.bashrc` lands on
/// the owner whose row lists it rather than on its neighbour.
///
/// The env arm is [`check_key_names_env_surface`].
fn check_error_owner(
    key: &str,
    owners: &PackageOwners,
    items: &cfgd_core::reconciler::ItemOwners,
    profile_owner: Option<&cfgd_core::reconciler::Owner>,
) -> Option<cfgd_core::reconciler::Owner> {
    use cfgd_core::reconciler::Owner;
    if check_key_names_env_surface(key) {
        return Some(Owner::cfgd(env_method_group(
            cfgd_core::reconciler::recorded_env_method(key),
        )));
    }
    if key.contains(':') {
        return package_owner(key, owners, profile_owner);
    }
    item_owner("system", key, items, profile_owner)
}

/// Whose a system setting, an env var or an alias is: the module whose value
/// the merge kept, and the profile's otherwise.
fn item_owner(
    resource_type: &str,
    id: &str,
    items: &cfgd_core::reconciler::ItemOwners,
    profile_owner: Option<&cfgd_core::reconciler::Owner>,
) -> Option<cfgd_core::reconciler::Owner> {
    items
        .module(resource_type, id)
        .map(cfgd_core::reconciler::Owner::module)
        .or_else(|| profile_owner.cloned())
}

/// Which Component Health owner one unresolved recorded finding belongs to,
/// the drifted-noun its shortfall counts under — `None` noun for a
/// whole-module verdict, which flips the row without a countable unit — and
/// the slot it renders in.
///
/// One arm per producer id grammar, the same derivations every producer
/// minted the id through: a `module` row splits on
/// [`super::live_drift::split_module_file_resource_id`], and everything that
/// does not split is attributed through
/// [`cfgd_core::reconciler::module_row_owner`] — the ONE reading of a recorded
/// module row, so a `<module>:script` id names the module rather than becoming
/// an owner of its own; a shell row belongs to whichever cfgd group
/// `owner_of` heads its action's tree group with (the generated file to
/// `cfgd:env`, an rc source line to `cfgd:shell`, the session refresh row to
/// `cfgd:session`); a system setting, an env var and an alias to
/// [`item_owner`]; a `provision:`/`refuse:` package row to `cfgd:managers`;
/// any other package row to the module whose current resolution declares
/// one of its names under the id's own manager, then to the profile when the
/// profile's own recorded package rows hold one of the names under that
/// manager. A package NOBODY declares gets no owner at all — pinning it on
/// the profile reported a wrong owner as drifted while the real one read
/// clean — so it renders as a loose finding.
fn finding_owner(
    event: &cfgd_core::state::DriftEvent,
    owners: &PackageOwners,
    items: &cfgd_core::reconciler::ItemOwners,
    profile_owner: Option<&cfgd_core::reconciler::Owner>,
) -> (
    Option<cfgd_core::reconciler::Owner>,
    Option<&'static str>,
    FindingSlot,
) {
    use cfgd_core::reconciler::{
        ALIAS_RESOURCE_TYPE, ENV_GROUP, ENV_VAR_RESOURCE_TYPE, MANAGERS_GROUP, Owner,
        SESSION_GROUP, SHELL_GROUP,
    };
    match event.resource_type.as_str() {
        "module" => match super::live_drift::split_module_file_resource_id(&event.resource_id) {
            Some((owner, target)) => (
                Some(Owner::module(owner)),
                Some("file"),
                // The owner row above already names the module, so the
                // nested subject is the bare folded target.
                FindingSlot::Child(Some(cfgd_core::fold_home_in_text(&target))),
            ),
            // Not a per-file id: the bare whole-module id a tick recorded
            // before per-file rows became the one grammar, or a faceted legacy
            // id (`<module>:script`, `<module>:skip`) no producer mints any
            // more. The OWNER is the module the row belongs to — taking the
            // whole id instead minted a second Component Health row named
            // `nvim:script` beside the real `nvim`, which then read clean while
            // its phantom carried the finding.
            //
            // No noun either way: the owner's own inventory prices no scripts
            // and a `skip` names no countable resource, so such a row flips its
            // owner to a bare verdict with no counts clause.
            None => (
                Some(Owner::module(cfgd_core::reconciler::module_row_owner(
                    &event.resource_id,
                ))),
                None,
                FindingSlot::OwnerVerdict,
            ),
        },
        // The live-session surface is its own resource TYPE — the one spelling
        // `action_drift_rows` mints and the apply heals. Reading it off an
        // `env` row's id instead matched a shape no producer wrote, and the
        // env-file redundancy drop below would have swallowed it anyway.
        ENV_SESSION_RESOURCE_TYPE => (
            Some(Owner::cfgd(SESSION_GROUP)),
            Some(cfgd_core::output::drift_kind_label(
                ENV_SESSION_RESOURCE_TYPE,
            )),
            FindingSlot::Child(None),
        ),
        // The rc source line is cfgd's edit to a file the user owns, so it is
        // the shell group's; the file cfgd generates whole is the env group's.
        ENV_RC_RESOURCE_TYPE => (
            Some(Owner::cfgd(SHELL_GROUP)),
            Some(cfgd_core::output::drift_kind_label(ENV_RC_RESOURCE_TYPE)),
            FindingSlot::Child(None),
        ),
        ENV_RESOURCE_TYPE => (
            Some(Owner::cfgd(ENV_GROUP)),
            Some("env file"),
            FindingSlot::Child(None),
        ),
        item @ (ENV_VAR_RESOURCE_TYPE | ALIAS_RESOURCE_TYPE | "system") => {
            // `display_type`'s singulars, on `'static` literals as below.
            let noun = match item {
                ENV_VAR_RESOURCE_TYPE => "env var",
                ALIAS_RESOURCE_TYPE => "alias",
                _ => SYSTEM_NOUN,
            };
            (
                item_owner(item, &event.resource_id, items, profile_owner),
                Some(noun),
                FindingSlot::Child(None),
            )
        }
        "package" => {
            let Some((manager, _)) =
                cfgd_core::reconciler::split_package_drift_resource_id(&event.resource_id)
            else {
                return (
                    profile_owner.cloned(),
                    Some("package"),
                    FindingSlot::Child(None),
                );
            };
            if matches!(manager, "provision" | "refuse") {
                return (
                    Some(Owner::cfgd(MANAGERS_GROUP)),
                    Some("manager"),
                    FindingSlot::Child(None),
                );
            }
            (
                package_owner(&event.resource_id, owners, profile_owner),
                Some("package"),
                FindingSlot::Child(None),
            )
        }
        other => {
            // `display_type`'s singulars, restated on `'static` literals so a
            // shortfall clause can hold the noun beyond the event's borrow.
            let noun = match other {
                "file" | "files" => "file",
                _ => "item",
            };
            (profile_owner.cloned(), Some(noun), FindingSlot::Child(None))
        }
    }
}

/// The word a health count uses for a system setting, recorded or drifted.
const SYSTEM_NOUN: &str = "setting";

/// Every owner the dashboard can report health for, in
/// [`cfgd_core::reconciler::Owner::order`]'s order: the resolved modules,
/// each non-module owner whose recorded Managed Resources rows the table
/// below renders — the profile and cfgd's own env surfaces — and any owner
/// only an unresolved recorded finding names.
///
/// The owner is the one each [`ManagedResourceRow`] already carries and the
/// module counts are the recorded tallies already on `output.modules`, so this
/// section and the table cannot attribute one row to two owners or two counts.
/// The verdicts pass [`cfgd_core::state::module_status_display`] the RECORDED
/// drift verdict — whether this owner holds an unresolved recorded finding — so
/// a row reads `Drifted`/warn exactly when its nested findings say why, over
/// the SAME one walk ([`finding_owner`] per event, never a second pass). A
/// drifted owner's counts clause states the shortfall (`1 of 6 files`); a clean
/// owner keeps its inventory.
fn component_health_rows(
    output: &StatusOutput,
    items: &cfgd_core::reconciler::ItemOwners,
    profile: Option<&str>,
) -> ComponentHealth {
    use cfgd_core::reconciler::Owner;
    let profile_owner = profile.map(Owner::profile);
    let profile_token = profile_owner.as_ref().map(Owner::token);
    // Per-owner, per-noun counts of the recorded non-module rows. Keyed by
    // the rendered token because `Owner` carries no ordering of its own here;
    // `owner_from_token` reads each key back for the comparator below.
    let mut recorded: std::collections::BTreeMap<String, std::collections::BTreeMap<&str, usize>> =
        std::collections::BTreeMap::new();
    for r in &output.managed_resources {
        if module_id_parts(&r.resource_type, &r.resource_id).is_some()
            || records_a_script(&r.resource_type, &r.resource_id)
        {
            continue;
        }
        let noun = if r.resource_type == ENV_RESOURCE_TYPE {
            // The word `verify` prints for the same resource, so the count and
            // the row it counts name one thing.
            cfgd_core::output::drift_kind_label(recorded_env_drift_type(r))
        } else {
            // A profile-declared row with no derivable profile has no owner a
            // component row could name; the table renders it under `-`.
            if profile_token.is_none() && r.module.is_none() {
                continue;
            }
            // The module's own tally counts these two.
            if r.module.is_some() && matches!(r.resource_type.as_str(), "package" | "file") {
                continue;
            }
            match r.resource_type.as_str() {
                "system" => SYSTEM_NOUN,
                kind => display_type(kind),
            }
        };
        *recorded
            .entry(r.owner.clone())
            .or_default()
            .entry(noun)
            .or_default() += 1;
    }

    // Who declares each package, derived once: the findings walk and the
    // erroring-check walk below both ask, and each answer used to re-read every
    // module and every recorded row.
    let package_owners = PackageOwners::of(output);

    // ONE walk over the unresolved recorded findings: each event lands under
    // its owner's token with its worded child row and its shortfall noun, or
    // in `loose` when no owner can carry it. The managed env FILE's own
    // freshness row drops when per-item rows already name what the file is
    // missing, exactly as the flat section it replaces dropped it.
    let drop_env_file_row = cfgd_core::output::env_file_row_is_redundant(
        output.drift.iter().map(|e| e.resource_type.as_str()),
    );
    let mut findings: std::collections::BTreeMap<String, Vec<HealthFinding>> =
        std::collections::BTreeMap::new();
    let mut drifted: std::collections::BTreeMap<
        String,
        std::collections::BTreeMap<&'static str, usize>,
    > = std::collections::BTreeMap::new();
    let mut loose = Vec::new();
    for event in &output.drift {
        if drop_env_file_row && event.resource_type == ENV_RESOURCE_TYPE {
            continue;
        }
        let (owner, noun, slot) =
            finding_owner(event, &package_owners, items, profile_owner.as_ref());
        match owner {
            Some(owner) => {
                let token = owner.token();
                if let Some(noun) = noun {
                    *drifted
                        .entry(token.clone())
                        .or_default()
                        .entry(noun)
                        .or_default() += 1;
                }
                // An OwnerVerdict finding leaves the entry EMPTY: its
                // presence flips the row, and the verdict word is the whole
                // finding — a child would only repeat the token above it.
                let slot_findings = findings.entry(token).or_default();
                if let FindingSlot::Child(subject) = slot {
                    slot_findings.push(HealthFinding::of(event, subject));
                }
            }
            None => {
                let subject = match slot {
                    FindingSlot::Child(subject) => subject,
                    FindingSlot::OwnerVerdict => None,
                };
                loose.push(HealthFinding::of(event, subject));
            }
        }
    }

    // The same walk over the checks that could not run: an owner one of them
    // names has not been found clean, whatever its findings say, so its row
    // states the unknown rather than a word only an answered check earns.
    let unanswered: std::collections::BTreeSet<String> = output
        .system_errors
        .iter()
        .filter_map(|err| {
            check_error_owner(&err.key, &package_owners, items, profile_owner.as_ref())
        })
        .map(|owner| owner.token())
        .collect();

    let mut owners: Vec<Owner> = Vec::with_capacity(recorded.len() + output.modules.len());
    owners.extend(recorded.keys().filter_map(|token| owner_from_token(token)));
    owners.extend(output.modules.iter().map(|m| Owner::module(&m.name)));
    owners.extend(findings.keys().filter_map(|token| owner_from_token(token)));
    owners.extend(
        unanswered
            .iter()
            .filter_map(|token| owner_from_token(token)),
    );
    Owner::order(&mut owners);
    owners.dedup_by_key(|o| o.token());

    let rows = owners
        .into_iter()
        .map(|owner| {
            let token = owner.token();
            // Key presence, not vec emptiness: a whole-module verdict flips
            // its owner while leaving the child list deliberately empty.
            let own_findings = findings.remove(&token);
            let is_drifted = own_findings.is_some();
            let own_findings = own_findings.unwrap_or_default();
            let drift = covered_verdict(
                cfgd_core::state::DriftVerdict::from_checks(
                    is_drifted,
                    unanswered.contains(&token),
                ),
                check_covers(
                    &token,
                    output.drift_checked_live,
                    output.last_scan_at.as_deref(),
                    &output.scoped_scans,
                ),
            );
            let shortfall = drifted.get(&token).filter(|kinds| !kinds.is_empty());
            let module = (owner.kind == cfgd_core::reconciler::OwnerKind::Module)
                .then(|| output.modules.iter().find(|m| m.name == owner.name))
                .flatten();
            let (verdict, role, counts) = match module {
                Some(m) => {
                    let (word, role) = cfgd_core::state::module_status_display(&m.status, drift);
                    // No script clause: the table below lists no script row, and
                    // a health row counts what the table lists.
                    let mut totals = vec![("package", m.packages), ("file", m.files)];
                    if let Some(kinds) = recorded.get(&token) {
                        totals.extend(ordered_kind_counts(kinds));
                    }
                    let counts = match shortfall {
                        Some(kinds) => shortfall_counts(kinds, &totals),
                        // Drifted with no countable noun (the whole-module
                        // verdict): the raw inventory would read as "all of
                        // this drifted", so the row is the bare verdict.
                        None if is_drifted => None,
                        None => health_counts(totals.into_iter()),
                    };
                    (word, role, counts)
                }
                None => {
                    let (word, role) = cfgd_core::state::module_status_display(
                        cfgd_core::state::MODULE_STATUS_INSTALLED,
                        drift,
                    );
                    let inventory = recorded.get(&token);
                    let counts = match shortfall {
                        Some(kinds) => {
                            let totals: Vec<(&str, usize)> = inventory
                                .map(|kinds| ordered_kind_counts(kinds).collect())
                                .unwrap_or_default();
                            shortfall_counts(kinds, &totals)
                        }
                        // Same rule as the module arm: drifted with nothing
                        // countable renders its bare verdict.
                        None if is_drifted => None,
                        None => {
                            inventory.and_then(|kinds| health_counts(ordered_kind_counts(kinds)))
                        }
                    };
                    (word, role, counts)
                }
            };
            HealthRow {
                owner,
                verdict,
                role,
                counts,
                findings: own_findings,
            }
        })
        .collect();
    ComponentHealth { rows, loose }
}

/// A drifted owner's counts clause: one part per drifted noun, `n of
/// <total>` when the owner's own inventory prices the noun (`1 of 6 files`),
/// the bare drifted count when it does not — never the raw inventory, which
/// would make the reader subtract to learn how much is wrong.
fn shortfall_counts(
    kinds: &std::collections::BTreeMap<&'static str, usize>,
    totals: &[(&str, usize)],
) -> Option<String> {
    let parts: Vec<String> = ordered_kind_counts(kinds)
        .map(|(noun, n)| {
            let total = totals
                .iter()
                .find(|(t_noun, _)| *t_noun == noun)
                .map(|(_, t)| *t)
                .unwrap_or_default();
            if total >= n && total > 0 {
                format!("{n} of {}", cfgd_core::pluralize(total, noun))
            } else {
                cfgd_core::pluralize(n, noun)
            }
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// The nonzero inventory counts of one component, pluralized and joined in
/// the caller's order — the parenthetical under its verdict. `None` when the
/// component holds nothing to count, so a bare verdict renders no `()`.
fn health_counts<'a>(kinds: impl Iterator<Item = (&'a str, usize)>) -> Option<String> {
    let parts: Vec<String> = kinds
        .filter(|(_, n)| *n > 0)
        .map(|(noun, n)| cfgd_core::pluralize(n, noun))
        .collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// A recorded owner's kind counts in render order: the two nouns every
/// module row also leads with, then anything else in the map's own
/// alphabetical order.
fn ordered_kind_counts<'a>(
    kinds: &'a std::collections::BTreeMap<&'a str, usize>,
) -> impl Iterator<Item = (&'a str, usize)> {
    const LEAD: [&str; 2] = ["package", "file"];
    LEAD.iter()
        .filter_map(|noun| kinds.get(*noun).map(|n| (*noun, *n)))
        .chain(
            kinds
                .iter()
                .filter(|(noun, _)| !LEAD.contains(noun))
                .map(|(noun, n)| (*noun, *n)),
        )
}

/// The word the Type column reads for a recorded `resource_type` or for a
/// module row's own surface.
///
/// The recorded vocabularies are state-matching keys and stay exactly as they
/// are; the column names the KIND, and names it in the singular the way
/// `kubectl get` does — the Resource column beside it already carries the
/// count, so a plural here only made one table spell one kind two ways
/// depending on which producer recorded the row.
fn display_type(kind: &str) -> &str {
    match kind {
        "file" | "files" => "file",
        "package" | "packages" => "package",
        ENV_RC_RESOURCE_TYPE => "rc",
        ENV_SESSION_RESOURCE_TYPE => "session",
        cfgd_core::reconciler::ENV_VAR_RESOURCE_TYPE => "env var",
        cfgd_core::reconciler::ALIAS_RESOURCE_TYPE => "alias",
        other => other,
    }
}

/// A recorded string fact as the report should carry it: `None` for a record
/// that holds none and for one whose column was never filled in.
fn recorded_fact(raw: Option<&str>) -> Option<String> {
    raw.filter(|value| !value.is_empty())
        .map(|value| value.to_string())
}

/// Build the per-module `cfgd status <module>` Doc.
///
/// Every row's subject is the thing's identity and its detail is what the
/// machine holds — the same grammar the fleet doc's module rows read in, so
/// one report never states a fact the other contradicts.
///
/// `now` is a parameter, not a clock read, so the `Last Applied` age pins in a
/// golden.
pub fn build_module_status_doc(
    output: &ModuleStatus,
    view: ModuleStatusView<'_>,
    now: &str,
) -> Doc {
    // One aligned block: the Status row needs a role-tinted value, which only
    // `kv_rows` can carry, and `kv_rows` does not coalesce with a preceding
    // `kv` block — so every row of the header is built here.
    let (state_word, role) = output.state_display();
    // No Scope row: a report the invocation named the module for cannot tell
    // the reader anything by naming it back. The recorded scope stays in
    // `-o json` for a consumer that never saw the command line.
    let mut rows = vec![KvPair::role_valued("Status", state_word, role)];
    if let Some(last) = &output.last_applied {
        // The age, not the recorded instant: `-o json`'s `lastApplied` carries
        // the exact moment, and the row a person reads answers how long ago.
        rows.push(KvPair::new(
            "Last Applied",
            cfgd_core::humanize_age_cell(Some(last), now),
        ));
    }
    // The four recorded facts behind that apply: the two digests it wrote, and
    // what the lockfile pinned the checkout it read to. `-o json` carries each
    // whole; the commit renders short, as every human slot naming one does.
    if let Some(hash) = &output.packages_hash {
        rows.push(KvPair::new("Packages Hash", hash));
    }
    if let Some(hash) = &output.files_hash {
        rows.push(KvPair::new("Files Hash", hash));
    }
    if let Some(commit) = &output.commit {
        rows.push(KvPair::new("Commit", cfgd_core::short_commit(commit)));
    }
    if let Some(integrity) = &output.integrity {
        rows.push(KvPair::new("Integrity", integrity));
    }
    // The counts are what the compact view has INSTEAD of the inventories: a
    // report that showed both would state every fact twice.
    if matches!(view, ModuleStatusView::Compact) {
        rows.push(KvPair::new("Packages", output.packages.to_string()));
        rows.push(KvPair::new("Files", output.files.to_string()));
        // `Aliases` and `Env` are the two halves of the shell surface `diff`
        // reports under `Shell` and the drift engine records as the `shell`
        // kind, so the dashboard names them the same way: a total with the
        // halves nested under it. Aliases lead, the order every surface
        // naming the pair renders them in.
        if output.env > 0 || output.aliases > 0 {
            rows.push(KvPair::new(
                "Shell",
                (output.env + output.aliases).to_string(),
            ));
            if output.aliases > 0 {
                rows.push(KvPair::nested("Aliases", output.aliases.to_string()));
            }
            if output.env > 0 {
                rows.push(KvPair::nested("Env", output.env.to_string()));
            }
        }
        if !output.system.is_empty() {
            rows.push(KvPair::new("System", output.system.join(", ")));
        }
        if !output.depends.is_empty() {
            rows.push(KvPair::new("Dependencies", output.depends.join(", ")));
        }
    }

    let mut doc = Doc::new()
        .heading_title("Status", &output.name)
        .kv_rows(rows);

    // The freshest evidence any of this report's verdicts stands on: the
    // machine-wide stamp and the recorded rows' own timestamps. Both views
    // read it — the wide one has no Drift section to date, but its closing
    // hint turns on the same staleness.
    let freshest = freshest_check_stamp(
        output.last_scan_at.as_deref(),
        output.scoped_scans.values().map(String::as_str),
        output.drift.iter().map(|d| d.event.timestamp.as_str()),
    );
    let stale = !output.drift_checked_live
        && freshest.is_none_or(|ts| cfgd_core::is_stale_since(ts, now, SCAN_STALENESS_SECS));

    doc = match view {
        ModuleStatusView::Compact => {
            // Same split as the fleet dashboard: only the recorded branch
            // dates its Drift section. A stamp is the empty section's
            // `verified` claim — the machine-wide walk, or a scoped scan of
            // THIS module, which covered its own files and packages.
            let (verified, note) = if output.drift_checked_live {
                (true, None)
            } else {
                (
                    check_covers(
                        &cfgd_core::reconciler::Owner::module(&output.name).token(),
                        false,
                        output.last_scan_at.as_deref(),
                        &output.scoped_scans,
                    ),
                    Some(drift_checked_note(false, freshest, now)),
                )
            };
            // A run that found nothing but carries rows it could not
            // re-examine has no clean verdict to offer: the `Standing` section
            // below is the report, and "No drift detected" over it would
            // contradict the rows on the next line.
            //
            // drift-chain-ok: whether the section has a verdict to state at
            // all; `any_drift` answers whether the run stands on drift.
            if output.drift.is_empty()
                && output.system_errors.is_empty()
                && !output.standing.is_empty()
            {
                doc
            } else {
                render_module_drift_section(
                    doc,
                    &output.drift,
                    &output.system_errors,
                    output.drift_checked_live,
                    verified,
                    note.as_deref(),
                )
            }
        }
        // No Drift section: every finding is already an inline verdict on the
        // inventory row for the thing it was found on, and repeating it below
        // would let one report state a verdict twice.
        ModuleStatusView::Inventory { masking } => render_module_inventories(doc, output, masking),
    };

    // Rows this module's scope owns but the scan could not re-examine, after
    // whatever the view rendered of what it did check: the record's own
    // answer, on both views, never folded in among the live rows.
    doc = super::live_drift::standing_section(doc, &output.standing);

    // Same rule as the fleet report, same staleness gate, and it belongs to
    // the REPORT rather than to either view: the wide view states its drifted
    // verdicts on the inventory rows instead of in a section, and a report
    // showing drift owes the reader the healing command either way. A
    // recorded view invites a check only once its freshest evidence has gone
    // stale — a fresh record re-invited the look it was just handed.
    doc = if output.any_drift() && !stale {
        doc.hint(super::heal_drift_hint(Some(&output.name)))
    } else if stale {
        doc.hint(SCAN_HINT)
    } else {
        doc
    };

    doc.with_data(ModuleStatusPayload {
        module: output,
        state: state_word,
        script_counts: output
            .declared
            .script_counts()
            .into_iter()
            .map(|(hook, count)| HookCount { hook, count })
            .collect(),
    })
}

/// How much of a module a status report itemizes.
#[derive(Debug, Clone, Copy)]
pub enum ModuleStatusView<'a> {
    /// Counts, then the drift the scan found (the default).
    Compact,
    /// One row per declared item, with each one's verdict inline (`-o wide`).
    /// `masking` decides, per name, whether the declared value renders
    /// beside it or the row states the name alone.
    Inventory {
        masking: crate::cli::EnvValueMasking<'a>,
    },
}

/// A Shell row's clause column: what the row itself reports, with the entry's
/// own `platforms:` gate named beside it.
///
/// The gate is a declared property like a package's `prefer` or `min`, and
/// [`cfgd_core::platform::PlatformGated::platform_annotation`] leaves the
/// punctuation to the call site. Comma-joined, the way
/// `module show` joins a declared package's clauses, so the two surfaces read
/// the same gate the same way.
fn shell_row_clauses(cause: &str, gate: Option<&str>) -> String {
    match gate {
        Some(tags) if cause.is_empty() => tags.to_string(),
        Some(tags) => format!("{cause}, {tags}"),
        None => cause.to_string(),
    }
}

/// The wide view's inventories: one section per declared surface, each row
/// carrying its own verdict.
fn render_module_inventories(
    doc: Doc,
    output: &ModuleStatus,
    masking: crate::cli::EnvValueMasking<'_>,
) -> Doc {
    // A check that could not run belongs to the section whose rows it is about,
    // read through the ONE key-grammar answerer the Component Health
    // attribution asks: an env surface's own path is a finding about the Shell
    // rows, and a package floor (`<manager>:<package>`) about the Packages
    // rows. A declared `minVersion` nothing could compare once degraded every
    // alias and env var to `not scanned` on the strength of a failure that
    // never looked at them. A key in NEITHER grammar falls with the package
    // rows rather than being dropped: the two passes a module scan makes mint
    // only those two shapes, so nothing reaches the fallback today, and a
    // misfiled row still states the failure a silent one would hide.
    let (env_probe_errors, package_check_errors): (Vec<_>, Vec<_>) = output
        .system_errors
        .iter()
        .partition(|err| check_key_names_env_surface(&err.key));

    let mut doc = if output.package_state.is_empty() && package_check_errors.is_empty() {
        doc
    } else {
        doc.section("Packages", |s| {
            let mut sorted: Vec<&ModulePackageStatus> = output.package_state.iter().collect();
            sorted.sort_by(|a, b| a.name.cmp(&b.name));
            let s = sorted.into_iter().fold(s, |s, pkg| {
                // An installed row names the manager that has it and nothing
                // else: the ✓ is the verdict, so repeating the word would say
                // it twice. Every other row leads with the verdict, because
                // that is the exception it reports, and names its manager
                // after it — one name may be declared twice under two
                // managers, and two rows reading `neovim — not scanned` say
                // nothing about which entry is which.
                let detail = match (&pkg.held, &pkg.route, &pkg.manager, pkg.state) {
                    // A held manager's row names what its own binary reports
                    // against the declared floor: the manager alone would say
                    // only that the package is itself.
                    (Some(held), _, _, _) => held.clause.clone(),
                    // A route names a manager this host does not have, so the
                    // manager column states nothing and the shortfall plus the
                    // bootstrap that would meet it is the whole row.
                    (None, Some(route), _, _) => route.clause.clone(),
                    (None, None, Some(m), ModulePackagePresence::Installed) => m.clone(),
                    (None, None, Some(m), state) => format!("{} ({m})", state.label()),
                    (None, None, None, state) => state.label().to_string(),
                };
                // Presence says the manager is here, which a shortfall and an
                // unreadable version both leave true, so a held row takes its
                // verdict from the floor answer instead. A route is a floor
                // nothing on this host meets, so its row reads the same way.
                let role = match (&pkg.held, &pkg.route) {
                    (Some(held), _) if !held.met => Role::Warn,
                    (_, Some(_)) => Role::Warn,
                    _ => pkg.state.role(),
                };
                s.status_with(role, &pkg.name, |f| f.detail(detail))
            });
            // The same row the compact Drift section and `diff` render for the
            // identical check, so `--exit-code`'s Error exit is never invisible
            // on the wide report.
            package_check_errors.iter().fold(s, |s, err| {
                s.status_with(Role::Warn, err.subject(), |f| {
                    f.qualifier("error checking drift").detail(&err.error)
                })
            })
        })
    };

    // The cause a drifted file's row carries, keyed through the id producer
    // both halves already agree on (`drifted_ids` matches the same way): a
    // deployed path and a finding's item are two spellings of one file, and
    // comparing them directly misses whenever they differ (a relative
    // manifest path against an absolute finding).
    let file_causes: std::collections::HashMap<String, String> = output
        .drift
        .iter()
        .filter(|d| d.surface == SURFACE_FILES)
        .map(|d| {
            (
                super::live_drift::module_file_resource_id(&d.owner, &d.item),
                // A files-surface row is one kind and never shell; terse is
                // the module report's grammar for all of them.
                cfgd_core::output::drift_terse_cause(
                    &d.event.resource_type,
                    d.event.expected.as_deref().unwrap_or_default(),
                    d.event.actual.as_deref().unwrap_or_default(),
                ),
            )
        })
        .collect();

    doc = doc.section_if_nonempty("Deployed Files", &output.deployed_files, |s, files| {
        files.iter().fold(s, |s, file| {
            // The row folds home like every display slot; the cause lookup
            // and the payload keep the absolute path the id was recorded with.
            let shown = cfgd_core::fold_home_in_text(&file.path);
            match file.state {
                // A converged row says the path and stops: "deployed" under a
                // heading that already says Deployed Files is a word per row
                // that adds nothing.
                ModuleFilePresence::Deployed => s.status(Role::Ok, shown),
                ModuleFilePresence::Drifted => {
                    let cause = file_causes
                        .get(&super::live_drift::module_file_resource_id(
                            &output.name,
                            &file.path,
                        ))
                        .cloned()
                        .unwrap_or_else(|| file.state.label().to_string());
                    s.status_with(file.state.role(), shown, |f| f.detail(cause))
                }
                _ => s.status_with(file.state.role(), shown, |f| f.detail(file.state.label())),
            }
        })
    });

    // The same grouping the compact header uses, and the one `diff` reports
    // under: env vars and aliases are two halves of one surface, and listing
    // them as siblings of `Files` said they were two. An erroring env probe
    // opens the section too — the failure IS a shell finding, and this view
    // has no Drift section to carry it.
    if !output.declared.env.is_empty()
        || !output.declared.aliases.is_empty()
        || !env_probe_errors.is_empty()
    {
        // A Shell row carries the report's own drift verdict for its item —
        // recorded or scanned, whatever filled `output.drift` — so an
        // inventory row can never read clean while the same invocation's
        // `-o json` carries its finding; the file rows' rule, applied to
        // every resource kind.
        let shell_cause = |surface: &str, name: &str| -> Option<String> {
            output
                .drift
                .iter()
                .find(|d| d.surface == surface && d.item == name)
                .map(|d| {
                    // Terse by the module report's rule, not for want of
                    // operands: an inventory row states the KIND of
                    // divergence and leaves the declared line to `cfgd diff`.
                    cfgd_core::output::drift_terse_cause(
                        &d.event.resource_type,
                        d.event.expected.as_deref().unwrap_or_default(),
                        d.event.actual.as_deref().unwrap_or_default(),
                    )
                })
        };
        // With the env probe errored, every unanswered Shell verdict is
        // unknown: the item rows degrade to `not scanned` instead of a green
        // the scan never reached. Judged on the env probe's own failures —
        // a package floor the scan could not read says nothing about whether
        // an alias was checked.
        let probe_errored = !env_probe_errors.is_empty();
        // A live scan (`do_scan`) is a real check standing behind an item
        // with no cause: absence of a finding there means "checked and
        // clean", the same as a converged `Deployed Files` row. Without a
        // scan there is no such check — only the recorded findings above
        // caught anything — so a name with none is a bare declaration, not
        // a verdict, and renders through the declaration-shaped composer
        // instead of borrowing the ✓ a scan would have earned.
        let checked_live = output.drift_checked_live;
        // The gate a declared entry carries is a property of the entry, so it
        // rides the clause column each of these rows already has — the name
        // column is what a reader scans down, and an annotation there pads
        // every ungated sibling out to the width of the longest gate.
        let clean_row = move |s: SectionBuilder, subject: String, gate: Option<String>| {
            if probe_errored {
                s.status_with(Role::Info, subject, |f| {
                    f.detail(shell_row_clauses(NOT_SCANNED, gate.as_deref()))
                })
            } else if checked_live {
                match gate {
                    Some(tags) => s.status_with(Role::Ok, subject, |f| f.detail(tags)),
                    None => s.status(Role::Ok, subject),
                }
            } else {
                s.command_list([(subject, gate.unwrap_or_default())])
            }
        };
        doc = doc.section("Shell", |s| {
            let s = s.subsection_if_nonempty("Aliases", &output.declared.aliases, |s, aliases| {
                let mut sorted: Vec<&cfgd_core::config::ShellAlias> = aliases.iter().collect();
                sorted.sort_by(|a, b| a.name.cmp(&b.name));
                sorted.into_iter().fold(s, |s, alias| {
                    let gate = cfgd_core::platform::PlatformGated::platform_annotation(alias);
                    match shell_cause(SURFACE_ALIASES, &alias.name) {
                        Some(cause) => {
                            let detail = shell_row_clauses(&cause, gate.as_deref());
                            s.status_with(Role::Warn, alias.name.clone(), |f| f.detail(detail))
                        }
                        // `--show-values` asks to see the declared document, so
                        // a row with nothing to report is the kv pair `cfgd
                        // module show` renders for the same item: the name in
                        // the key column, the value plain beside it. Painted as
                        // one subject the whole assignment read as a key, with
                        // the declared value in the colour of the name. An
                        // errored probe is not nothing to report, so that row
                        // keeps the `not scanned` verdict `clean_row` gives it.
                        // facts-block-ok: this branch renders the inventory row
                        // in the place of a status row, and the rows around it
                        // are the same inventory with no run result among them.
                        None if !masking.masks(&alias.name) && !probe_errored => s.kv(
                            &alias.name,
                            super::module::list_show::gated_value(alias.command.clone(), alias),
                        ),
                        None => clean_row(s, alias.name.clone(), gate),
                    }
                })
            });
            let s = s.subsection_if_nonempty("Env", &output.declared.env, |s, env| {
                let mut sorted: Vec<&cfgd_core::config::EnvVar> = env.iter().collect();
                sorted.sort_by(|a, b| a.name.cmp(&b.name));
                sorted.into_iter().fold(s, |s, ev| {
                    // Declared state, so a gated entry is listed with its gate
                    // named in the clause column beside whatever else the row
                    // reports — the same column `module show` hangs a declared
                    // package's gate off.
                    let gate = cfgd_core::platform::PlatformGated::platform_annotation(ev);
                    match shell_cause(SURFACE_ENV, &ev.name) {
                        Some(cause) => {
                            let detail = shell_row_clauses(&cause, gate.as_deref());
                            s.status_with(Role::Warn, ev.name.clone(), |f| f.detail(detail))
                        }
                        // facts-block-ok: the inventory row this branch
                        // renders stands in for a status row, beside other
                        // rows of the same inventory.
                        None if !masking.masks(&ev.name) && !probe_errored => s.kv(
                            &ev.name,
                            super::module::list_show::gated_value(ev.value.clone(), ev),
                        ),
                        None => clean_row(s, ev.name.clone(), gate),
                    }
                })
            });
            // A check that could not run is a finding of its own here too —
            // the same row the compact Drift section and `diff` render for
            // the identical probe, so `--exit-code`'s Error exit is never
            // invisible on the wide report.
            env_probe_errors.iter().fold(s, |s, err| {
                s.status_with(Role::Warn, err.subject(), |f| {
                    f.qualifier("error checking drift").detail(&err.error)
                })
            })
        });
    }

    doc
}

/// Doc for the `cfgd status <module>` not-found path. Renders the module
/// header and an info note; structured consumers get a payload with packages=0
/// and `status: "not found"`. Returns Ok(()) — no main-side error rendering.
pub fn build_module_status_not_found_doc(name: &str) -> Doc {
    let payload = ModuleStatus {
        packages_hash: None,
        files_hash: None,
        commit: None,
        integrity: None,
        name: name.to_string(),
        packages: 0,
        files: 0,
        env: 0,
        aliases: 0,
        scripts: Vec::new(),
        declared: cfgd_core::modules::ModuleSurfaces::default(),
        system: Vec::new(),
        depends: Vec::new(),
        status: "not found".into(),
        last_applied: None,
        scope: None,
        package_state: Vec::new(),
        deployed_files: Vec::new(),
        drift: Vec::new(),
        drift_checked_live: false,
        last_scan_at: None,
        scoped_scans: Default::default(),
        system_errors: Vec::new(),
        standing: Vec::new(),
    };
    // status-word-ok: the payload's own field; this branch renders no state
    let (state_word, _) = payload.state_display();
    Doc::new()
        .heading_title("Status", name)
        .status(Role::Info, format!("Module '{}' not found", name))
        .with_data(ModuleStatusPayload {
            module: &payload,
            state: state_word,
            script_counts: Vec::new(),
        })
}

/// What one `cfgd status` invocation asked for beyond the scope it named: the
/// two flags that change what the run DOES, and the one knob that changes how
/// much of a module it itemizes.
///
/// A named shape because three adjacent booleans in a call are three chances
/// to transpose two of them, and every one of these reads as plausible in any
/// position.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct StatusRun {
    /// Exit nonzero when the run stands on drift, and scan to find out.
    pub exit_code: bool,
    /// Check the machine rather than reporting what is recorded.
    pub scan: bool,
    /// Which declared env values render beside their names.
    pub mask_env_values: cfgd_core::config::MaskEnvValues,
}

/// A retired `cfgd status` spelling: the flag, the sentence a run naming it is
/// given, and the command that does the job now.
///
/// A removed flag that clap no longer declares gets the bare "unexpected
/// argument", which tells a script's author nothing about where the display
/// went. Both spellings stay declared and hidden so the refusal can name the
/// replacement, the way [`crate::cli::plan_ops::LEGACY_PHASE_TOKENS`] owns the
/// one wording of a retired `--phase` spelling.
///
/// A replacement is a command a reader can run, so it re-parses; a `<word>`
/// placeholder stands for the argument only the reader knows.
pub(crate) type LegacyStatusFlag = (&'static str, &'static str, &'static str);

pub(crate) const LEGACY_STATUS_FLAGS: &[LegacyStatusFlag] = &[
    (
        "--show-scripts",
        "`cfgd status` no longer lists scripts",
        "cfgd module show <module>",
    ),
    (
        "--show-all",
        "`cfgd status` no longer takes `--show-all`",
        // name-row-ok: the replacement column is the bare command its two
        // readers quote for themselves, the sentence in backticks and the hint
        // block as a `$` line; backticks here would reach the screen.
        "cfgd status -o wide",
    ),
];

/// The retired spelling this invocation carried, in table order.
pub(super) fn retired_status_flags(
    show_scripts: bool,
    show_all: bool,
) -> Option<&'static LegacyStatusFlag> {
    let carried = [show_scripts, show_all];
    LEGACY_STATUS_FLAGS
        .iter()
        .zip(carried)
        .find_map(|(flag, given)| given.then_some(flag))
}

/// The refusal a retired spelling earns: one sentence naming the replacement,
/// and the replacement again as a command block a reader can copy.
pub(super) fn retired_status_flag_error(flag: &LegacyStatusFlag) -> anyhow::Error {
    let (spelling, reason, replacement) = flag;
    crate::cli::cli_error_with_hints(
        *spelling,
        "invalid_argument",
        format!("{reason}; run `{replacement}` instead."),
        // A retired switch carries no value of its own; `true` is how clap
        // reads a switch that was given.
        serde_json::json!({ "flag": spelling, "value": "true", "replacement": replacement }),
        vec![cfgd_core::output::HintCommands::new(
            "Run this instead:",
            [replacement.to_string()],
        )],
    )
}

pub(super) fn cmd_status(
    run: &RunContext<'_>,
    module_filter: Option<&str>,
    options: StatusRun,
) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    let StatusRun {
        exit_code,
        scan,
        mask_env_values,
    } = options;
    // `--exit-code` implies the live scan `--scan` names explicitly: a CI
    // gate has to reflect reality regardless of whether the caller also asked
    // to see it. `exit_code` alone still decides whether the run EXITS
    // nonzero on drift — `--scan` on its own never changes the exit code.
    let do_scan = exit_code || scan;
    if let Some(mod_name) = module_filter {
        // `--show-values` is a request to see the declared items themselves,
        // which only the itemized view has rows for, so it implies that view
        // rather than silently doing nothing beside the counts. So does any
        // policy under which SOME value would render: a run masking every one
        // of them has nothing to itemize that the counts do not already say.
        let masking = crate::cli::EnvValueMasking::of(mask_env_values);
        // Resolved only where the answer depends on it, because a `show`-class
        // report should not load a profile to decide it has nothing to reveal.
        let secret_envs = masking.wants_secret_envs().then(|| run.secret_env_names());
        let masking = match secret_envs.as_ref().and_then(Option::as_ref) {
            Some(names) => masking.with_secret_envs(names),
            None => masking,
        };
        let view = if printer.is_wide() || !masking.masks_every_value() {
            ModuleStatusView::Inventory { masking }
        } else {
            ModuleStatusView::Compact
        };
        return cmd_status_module(run, mod_name, exit_code, do_scan, view);
    }

    let (cfg, profile_name, local_resolved) = run.config_and_profile()?;
    // The live env check below folds the `PATH` line against the home, so a
    // run with none is refused here, before the state store opens and leaves
    // a `state.db` behind for a run that read nothing from it.
    cfgd_core::home_dir()?;
    let state = run.state()?;

    let last_apply = state.last_apply()?;
    // Read before this run's own scan (if any) overwrites it: the header's
    // staleness signal is about what the RECORDED state was last checked
    // against, not about the scan this very invocation is about to perform.
    let last_scan_at = state.last_scan_at()?;
    // One read for the whole render: every Component Health verdict below asks
    // whether a check covers its own owner, and a per-row query would be one
    // statement per component on a dashboard that is already the fast path.
    let scoped_scans = state.scoped_scan_stamps()?;
    let drift_events = state.unresolved_drift()?;
    let source_records = if !cfg.spec.sources.is_empty() {
        let mut records = state.config_sources()?;
        for record in &mut records {
            record.origin_url = cfgd_core::display_url(&record.origin_url);
        }
        records
    } else {
        vec![]
    };
    // Only rows `cfgd decide` can still act on: a decision outliving the source
    // that raised it withholds nothing from a plan, so listing it here would
    // report work awaiting an answer that no answer can release.
    let mut pending = reconciler::Subscriptions::known(cfg.spec.sources.iter().map(|s| &s.name))
        .answerable(state.pending_decisions()?);
    // The owner the table prints is derived, so it is derived once, here, and
    // carried on the row every consumer of this run reads.
    let mut resources =
        managed_resource_payload(state.managed_resources()?, derivable_profile(profile_name));

    let config_dir = config_dir(cli);

    // Compose with sources (cache-only — read paths stay offline) and resolve the
    // effective module set once, so the module dashboard and the `-e` live scan
    // both reflect the same source-composed desired state that `apply` writes.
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
    // Taken ONLY for the live scan below, the one half that reads a registry: a
    // plain `cfgd status` is an offline dashboard, and building a registry it
    // never reads would construct every package manager and configurator the
    // host supports for nothing. Taken here rather than at the scan because the
    // two field moves below are partial moves out of `desired`, which block
    // the `&mut self` the accessor needs — and `Some` exactly when `do_scan`,
    // so the scan below can bind it instead of re-testing the flag.
    let registry = do_scan.then(|| desired.take_registry(cfg));
    let composed_sources = desired.sources;
    let mut resolved = desired.resolved;
    let resolved_modules = desired.modules;
    // Built on a plain `status` too, which refuses the config every other command
    // refuses.
    let whole = cfgd_core::reconciler::WholeFiles::of(
        Some(state),
        &config_dir,
        cfg.spec.file_strategy,
        &resolved,
        &resolved_modules,
    )?;
    // The ownership record the machine will honour, read by the decision rows
    // below so an item a module or a higher layer outranks says so.
    let entry_owners = reconciler::merged_entry_owners(&resolved, &resolved_modules);
    // ONE merge for the whole command: every recompute below asks the same
    // declaration, and building it per drift row clones the profile's env, its
    // aliases and both origin maps once per finding.
    let layered = cfgd_core::reconciler::LayeredEnv::of(&resolved, &resolved_modules);
    let merged_env_items = cfgd_core::reconciler::MergedEnvItems::new(
        &layered,
        &cfgd_core::reconciler::recorded_manager_path_dirs(
            state,
            &resolved.merged,
            &resolved_modules,
        ),
    )?;

    // The plan withholds items no run has recorded a row for yet; a dashboard
    // that hides them contradicts the plan it summarizes. Same classification
    // source `plan` reads, still read-only — the `id` 0 rows mark items whose
    // row `cfgd decide` (or the next apply/tick) will mint. Unlike the gate in
    // plan/apply, a dashboard DEGRADES rather than dying: a classification
    // failure (a malformed package manifest, say) costs the unrecorded rows
    // and says so, never the whole status surface. And with no sources there
    // is nothing to classify, so none of the classification's work runs.
    let mut classification_degraded: Option<(
        super::output_types::ClassificationDegradedCode,
        String,
    )> = None;
    let mut warnings: Vec<String> = Vec::new();
    if !cfg.spec.sources.is_empty() {
        // The dashboard enumerates no package state (it is offline by design),
        // so the classification sees an empty observation and auto-accepts
        // nothing — installed-but-undecided items keep their pending rows
        // here and are released by the next plan/apply/tick, which does
        // enumerate.
        match plan_ops::withheld_for_run(
            run,
            state,
            cfg,
            plan_ops::DesiredOwnership {
                resolved: &resolved,
                entry_owners: &entry_owners,
            },
            true,
            plan_ops::DecisionWrites::ReadOnly,
            &reconciler::ActualPackages::default(),
        ) {
            Ok((withheld, _review)) => {
                warnings = withheld.undecidable.iter().map(|b| b.warning()).collect();
                pending.extend(withheld.pending.into_iter().filter(|d| d.id == 0));
            }
            Err(e) => {
                let code = super::output_types::ClassificationDegradedCode::from_error(&e);
                let reason = cfgd_core::output::collapse_to_subject_line(format!("{e:#}"));
                printer.status_simple(
                    Role::Warn,
                    format!("Source decisions not classified: {reason}"),
                );
                classification_degraded = Some((code, reason));
            }
        }
    }

    let state_map = module_state_map(state);
    let declared: std::collections::BTreeMap<String, ModuleDeclared> = resolved_modules
        .iter()
        .map(|module| (module.name.clone(), ModuleDeclared::of(module)))
        .collect();
    fill_declared_managers(&mut resources, &declared);
    let tallies = recorded_module_tallies(&resources, &declared);
    let module_entries: Vec<ModuleStatusEntry> = resolved_modules
        .iter()
        .map(|module| {
            let status = state_map
                .get(&module.name)
                .map(|s| s.status.clone())
                .unwrap_or_else(|| "not applied".into());
            let tally = tallies.get(&module.name).copied().unwrap_or_default();
            ModuleStatusEntry {
                name: module.name.clone(),
                packages: tally.packages,
                files: tally.files,
                scripts: tally.scripts,
                status,
                platform_skip_reason: module.platform_skip_reason.clone(),
                declared: declared.get(&module.name).cloned().unwrap_or_default(),
            }
        })
        .collect();

    // The declared catalog, not just the names: the shared `Sources` table
    // carries columns (origin, priority, signing demand) the status payload
    // never held.
    // declared-lock-ok: the lockfile's pinned ref and commit reach the row
    // payload alone; no cell of the shared `Sources` table reads either.
    let lock = cfgd_core::load_sources_lockfile(&config_dir).unwrap_or_default();
    let configured_sources = super::source::list::configured_source_entries(cfg, state, &lock);

    // The per-file half of the table: each listed module's recorded manifest,
    // and — only when the wide table will read them — the resolved
    // profile-file strategies. A default table consumes a manifest only for a
    // `files:1` row (a manifest of one names the file it shows bare), so
    // every other module skips the query.
    let wide = printer.is_wide();
    let mut module_files: std::collections::BTreeMap<
        String,
        Vec<cfgd_core::state::ModuleFileRecord>,
    > = std::collections::BTreeMap::new();
    for r in &resources {
        if let Some((module, rest)) = module_id_parts(&r.resource_type, &r.resource_id)
            && (rest == "files" || rest.starts_with("files:"))
            && (wide || rest == "files:1")
            && let std::collections::btree_map::Entry::Vacant(slot) =
                module_files.entry(module.to_string())
        {
            slot.insert(state.module_deployed_files(module)?);
        }
    }
    let strategies = if wide {
        cfgd_core::effective::effective_file_strategies(
            &resolved.merged,
            &resolved_modules,
            &config_dir,
            cfg.spec.file_strategy,
        )?
    } else {
        cfgd_core::effective::FileStrategies::with_default(cfg.spec.file_strategy)
    };
    let resource_detail = ManagedResourceDetail {
        wide,
        module_files,
        strategies,
        item_owners: cfgd_core::reconciler::ItemOwners::of(&resolved, &resolved_modules),
    };

    let mut output = StatusOutput {
        profile: run.selection().ok().and_then(|s| s.name.clone()),
        profile_reason: run
            .selection()
            .ok()
            .filter(|s| s.name.is_some())
            .map(|s| s.reason.to_string()),
        last_apply,
        drift: drift_events,
        sources: source_records,
        pending_decisions: pending,
        modules: module_entries,
        managed_resources: resources,
        warnings,
        classification_degraded: classification_degraded.is_some(),
        classification_degraded_code: classification_degraded.as_ref().map(|(c, _)| *c),
        classification_degraded_reason: classification_degraded.map(|(_, r)| r),
        drift_checked_live: do_scan,
        last_scan_at,
        scoped_scans,
        system_errors: Vec::new(),
        standing: Vec::new(),
        daemon_error: super::daemon::running_daemon_error(cli),
    };

    // A RECORDED env-var/alias row holds the opaque markers `verify_env_items`
    // persists, so without this the dashboard and `--scan` word the same env
    // var two different ways — one naming no value at all. The recompute lands
    // in the ADDITIVE display pair rather than over `expected`/`actual`: those
    // describe the row stored under this `id`, and a fresher reading written
    // into them describes a row nobody wrote. Nothing here is written back.
    //
    // Only a shell kind can answer at all, and the gate is what keeps a file,
    // package or system row from paying the profile-and-modules env merge to
    // be told so. A `--scan` run skips the recompute outright: the live scan
    // below clears this vector and refills it from its own findings, so any
    // work spent on the recorded rows here would be discarded unrendered.
    if !do_scan {
        let recomputed = output
            .drift
            .iter()
            .map(|event| {
                if cfgd_core::output::is_shell_drift_kind(&event.resource_type) {
                    merged_env_items.display_values(&event.resource_type, &event.resource_id)
                } else {
                    Ok(None)
                }
            })
            .collect::<cfgd_core::errors::Result<Vec<_>>>()?;
        let mut recomputed = recomputed.into_iter();
        output.drift.retain_mut(|event| {
            let Some((want, have)) = recomputed.next().flatten() else {
                return true;
            };
            // The recompute just read the machine: a row whose declared line
            // is the line the file holds has HEALED since it was recorded,
            // and rendering it would put `want: X, have: X` under a warning
            // glyph — a finding that refutes itself. It leaves the `-o json`
            // payload with the human row (this vector IS `drift[]`), which is
            // the point: a machine consumer must read the same converged
            // verdict a reader does. The exit code stays in agreement for
            // free — it counts the LIVE scan's findings, and a content-aware
            // scan does not report a converged entry either. Nothing is
            // written back: plain `status` reads state, and the stored row
            // clears on the next apply or scan that touches it.
            if want == have {
                return false;
            }
            event.want = Some(want);
            event.have = Some(have);
            true
        });
    }

    // Plain `status` (no --scan/--exit-code) keeps the fast RECORDED-drift
    // dashboard by deliberate design. `--scan` (and `--exit-code`, which
    // implies it), however, must reflect REALITY: a host with no daemon and no
    // prior scan has zero recorded events even when a managed file was just
    // edited out-of-band. So when scanning, run the LIVE scan (the same
    // checks `diff`/`verify` run — the engine records every finding and
    // resolves what it did not re-find, and the last-scan stamp this header
    // reads back next time is written here) BEFORE emitting, fold what it
    // leaves the store holding into the displayed Drift section, then exit 5
    // if `--exit-code` asked for it and any of it stands. This keeps the human
    // verdict and the exit code in agreement instead of printing "No drift
    // detected" alongside exit 5.
    if let Some(mut registry) = registry {
        run.resolve_manifest_packages(
            &mut resolved.merged.packages,
            &mut resolved.merged.layer_sources,
        )?;
        registry.set_system_config_dir(&config_dir);
        let cfgd_installed = cfgd_installed_packages(state, &resolved)?;
        let pkg_cx = run.package_context()?;
        let mut fm = crate::files::CfgdFileManager::new(
            &config_dir,
            &resolved,
            registry.default_file_strategy,
        )?;
        fm.set_whole_files(whole);
        let module_cache = module_cache_dir(cli)?;
        let report = super::live_drift::live_drift_results(
            &config_dir,
            &resolved,
            &registry,
            &resolved_modules,
            &cfgd_installed,
            &module_cache,
            state,
            &pkg_cx,
            &fm,
        )?;
        output.system_errors = report.all_check_errors();
        let drift = report.findings;
        // The payload's `lastScanAt` must describe the scan that PRODUCED it,
        // or a consumer pairing it with `driftCheckedLive: true` reads
        // "scanned live, last scanned two hours ago". A refused write leaves
        // the pre-scan value read above standing, so the field never names a
        // stamp the store does not hold. The header row read that same value
        // and is not rendered on this branch anyway.
        if let Some(stamped) = state.record_scan() {
            output.last_scan_at = Some(stamped);
        }
        // The scan is a FULL-machine check, so the recorded rows read above
        // are stale on this branch: a row the scan re-found is worded fresher
        // by the scan itself, and a row it did not re-find was just resolved
        // as healed. What it could NOT re-check it deliberately left standing
        // (`live_drift`'s keep-set), and those rows are still the store's
        // answer the moment this command returns — dropping them would price a
        // verdict the record contradicts. They are the STORE's answer rather
        // than this scan's, so they stay out of `drift` and render under their
        // own heading after the live rows; a key can appear in both (a package
        // the presence pass found drifted whose floor check also errored), and
        // the live finding is the one that keeps it.
        output.drift.clear();
        for r in &drift {
            output
                .drift
                .push(super::live_drift::drift_event_from(r, &merged_env_items)?);
        }
        output.standing = report
            .standing
            .into_iter()
            .filter(|e| {
                !drift
                    .iter()
                    .any(|r| r.resource_type == e.resource_type && r.resource_id == e.resource_id)
            })
            .collect();
    }

    // Built from the composition this command already resolved: the rows say
    // what each withheld item would put on the machine, and re-deriving that
    // at the render would be a second parse of the same config.
    let decision_contents = super::DecisionContents::for_decisions(
        &resolved,
        &output.pending_decisions,
        &config_dir,
        &entry_owners,
    );
    let profile_reason = run.profile_reason_note();
    printer.emit(build_fleet_status_doc(
        &output,
        &cfgd_core::output::ConfigHeader {
            config_path: Some(&cli.config),
            sources: &composed_sources,
            profile: derivable_profile(profile_name),
            profile_reason: profile_reason.as_deref(),
            profile_inherits: &resolved.inherits_chain(),
            modules: &cfgd_core::output::HeaderModule::of_resolved(&resolved_modules),
            arrow: printer.arrow(),
        },
        &configured_sources,
        &cfgd_core::utc_now_iso8601(),
        &decision_contents,
        &resource_detail,
    ));

    if exit_code {
        // `--exit-code` implies the scan, so the price is what the scan just
        // rendered: its findings AND the rows it kept standing. Pricing the
        // findings alone would exit 0 on a machine whose store — written by
        // this very command — still holds unresolved drift. The two facts rank
        // through the same verdict the module surface prices, so a check that
        // could not run outranks drift it might have found.
        exit_on_drift_verdict(cfgd_core::state::DriftVerdict::from_checks(
            output.any_drift(),
            !output.system_errors.is_empty(),
        ))?;
    }

    Ok(())
}

/// The `--exit-code` price of a drift verdict, the ONE mapping both status
/// surfaces exit through: `Unknown` is `Error` (1) — the answer is missing,
/// not clean — ahead of `Drifted`'s `DriftDetected` (5); `Clean` returns.
fn exit_on_drift_verdict(verdict: cfgd_core::state::DriftVerdict) -> anyhow::Result<()> {
    match verdict {
        cfgd_core::state::DriftVerdict::Unknown => {
            Err(crate::cli::reported_exit(cfgd_core::exit::ExitCode::Error))
        }
        cfgd_core::state::DriftVerdict::Drifted => Err(crate::cli::reported_exit(
            cfgd_core::exit::ExitCode::DriftDetected,
        )),
        // `--exit-code` implies a scan, so the verdict is always an answered
        // one here; an uncovered owner exits clean for the same reason a clean
        // one does — this gate prices findings, and there are none.
        cfgd_core::state::DriftVerdict::Clean | cfgd_core::state::DriftVerdict::Unchecked => Ok(()),
    }
}

/// Pair each DECLARED package with the scan verdict resolution produced for it.
///
/// The two lists are joined by name and by ORDER, never by name alone: one name
/// may be declared twice under two managers (the `brew` / `brew-cask` shape),
/// and a single slot per name kept only the last verdict and rendered both rows
/// as that one manager. A gated entry is answered before the queue is drawn
/// from — it produced no resolution, so consuming one would hand it the verdict
/// belonging to its same-named sibling.
///
/// A name nothing answered for still names its manager, resolved through
/// [`modules::resolve_package`] — the ONE resolver — so the two rows of a name
/// declared twice are told apart on every report. `installed` is the run's own
/// package context, which is what `cfgd module show` resolves against: which
/// manager already HOLDS a bare entry is part of what resolution means, so
/// without it a package a non-default manager holds would be named under the
/// platform default here and under its holder there.
fn join_package_state(
    declared: &[cfgd_core::config::ModulePackageEntry],
    scanned: &mut std::collections::HashMap<
        String,
        std::collections::VecDeque<(String, ModulePackagePresence)>,
    >,
    here: &Platform,
    module_name: &str,
    managers: &std::collections::HashMap<String, &dyn cfgd_core::providers::PackageManager>,
    installed: Option<&cfgd_core::providers::PackageContext<'_>>,
) -> Vec<ModulePackageStatus> {
    declared
        .iter()
        .map(|p| {
            if !here.matches_any(&p.platforms) {
                return ModulePackageStatus {
                    name: p.name.clone(),
                    manager: None,
                    state: ModulePackagePresence::PlatformSkipped,
                    held: None,
                    route: None,
                };
            }
            // A package the Drift section names never reads `not scanned`:
            // a recorded or scanned VERDICT outranks the scan's own
            // `NotScanned` seed for a script entry, whichever was pushed
            // first, so the wide row and `-o json` agree with the finding
            // beside them. Only a verdict for the SAME manager as the queue
            // head may jump the queue: the two seeds of one entry name one
            // manager, and a same-named sibling under another manager keeps
            // its own row, per the order rule above.
            match scanned.get_mut(&p.name).and_then(|queue| {
                let head = queue.front().map(|(manager, _)| manager.clone());
                let at = queue
                    .iter()
                    .position(|(manager, state)| {
                        *state != ModulePackagePresence::NotScanned
                            && Some(manager) == head.as_ref()
                    })
                    .unwrap_or(0);
                queue.remove(at)
            }) {
                Some((manager, state)) => ModulePackageStatus {
                    name: p.name.clone(),
                    manager: Some(manager),
                    state,
                    held: None,
                    route: None,
                },
                None => {
                    // A route names a manager this host does not have, so the
                    // column states nothing, exactly as it did for the refusal
                    // that route replaced. A HELD manager is the opposite: it
                    // is on this host, so the row is installed and states what
                    // its own binary reports against the declared floor.
                    let (manager, state, held, route) =
                        match modules::resolve_package(p, module_name, here, managers, installed) {
                            Ok(Some(modules::PackageResolution::Package(resolved))) => (
                                Some(resolved.manager),
                                ModulePackagePresence::NotScanned,
                                None,
                                None,
                            ),
                            Ok(Some(modules::PackageResolution::HeldByManager(held))) => {
                                let clause = held.clause(managers.get(&held.package).copied());
                                (
                                    Some(held.package.clone()),
                                    ModulePackagePresence::Installed,
                                    Some(HeldFloor {
                                        clause,
                                        met: held.judgment.met(),
                                        version: held.judgment.version().map(str::to_string),
                                        min_version: held.floor.clone(),
                                    }),
                                    None,
                                )
                            }
                            // Nothing on this host delivers the declared floor,
                            // and a route could. The row says so in the words
                            // `doctor` and `module show --resolved` use, so a
                            // reader who meets the floor question on one
                            // surface meets the same sentence on the others.
                            Ok(Some(modules::PackageResolution::Bootstrap(route))) => (
                                None,
                                ModulePackagePresence::NotScanned,
                                None,
                                Some(FloorRoute {
                                    clause: route.provisionable_clause(),
                                }),
                            ),
                            Ok(None) | Err(_) => {
                                (None, ModulePackagePresence::NotScanned, None, None)
                            }
                        };
                    ModulePackageStatus {
                        name: p.name.clone(),
                        manager,
                        state,
                        held,
                        route,
                    }
                }
            }
        })
        .collect()
}

// no-header-ok: the invocation named the module, and this report answers for
// that one module alone; its header
// leads on the module's own Status row (`the_status_row_leads_a_module_report`)
// and carries no Scope row for the same reason. The config, sources and
// profile behind it are what `cfgd status` states.
pub(super) fn cmd_status_module(
    ctx: &RunContext<'_>,
    mod_name: &str,
    exit_code: bool,
    do_scan: bool,
    view: ModuleStatusView<'_>,
) -> anyhow::Result<()> {
    let cli = ctx.cli();
    let printer = ctx.printer();
    let config_dir = ctx.config_dir();
    // Propagate (vs. unwrap_or_default in cmd_status): the module-scoped path
    // queries a single named module, so a missing cache dir means the query
    // cannot be answered, and it must error rather than silently claim the
    // module was not found.
    let cache_base = module_cache_dir(cli)?;
    let loaded = modules::DeclaredModules::open(config_dir, Some(&cache_base), &[])?
        .load(mod_name, printer)?;

    let module = match &loaded {
        Some(m) => m,
        None => {
            printer.emit(build_module_status_not_found_doc(mod_name));
            return Ok(());
        }
    };

    let platform = cfgd_core::platform::Platform::current();
    // Deliberately the config-FREE registry: a module resolves against the
    // managers it declares and cannot reach the profile's `packages.custom`,
    // so resolving it through a config-aware registry would map a module
    // package onto a manager the module cannot use. Both branches resolve the
    // chain through it — the scan against the installed listing, the
    // recorded fallback without one — so the scopes a recorded row is judged
    // against are the scopes the scan would have used.
    let registry = ctx.base_registry();
    let mgr_map = registry.manager_map();
    let managers: std::collections::HashMap<&str, &dyn cfgd_core::providers::PackageManager> =
        mgr_map.iter().map(|(k, v)| (k.as_str(), *v)).collect();
    let resolve_chain = |installed: Option<&cfgd_core::providers::PackageContext<'_>>| {
        modules::resolve_modules(
            &[mod_name.to_string()],
            config_dir,
            &cache_base,
            &[],
            platform,
            &mgr_map,
            installed,
            printer,
            &modules::refuse_floor_bootstrap,
        )
    };
    // The scan's chain is resolved, and its shell check (which reads the
    // managed env file under the home whenever the chain declares env or
    // aliases) is run, before the store opens: a scan the home refuses leaves
    // the store as it found it. Until then, with no home, the package queries
    // read the store read-only and record nothing. The run's one package
    // context serves the chain resolution and the declared-floor check, so
    // each manager is asked for its installed listing once.
    let store_hold = ctx.hold_store_while_homeless();
    let scan = if do_scan {
        let pkg_cx = ctx.package_context()?;
        let resolved_modules = resolve_chain(Some(&pkg_cx))?;
        let resolved = profile_for_module(ctx, mod_name);
        // The isolate's one layered view, read by the display recompute and
        // by the per-item shell check.
        let layered = cfgd_core::reconciler::LayeredEnv::of(&resolved, &resolved_modules);
        let env_check = cfgd_core::reconciler::env_item_verify_results(&layered)?;
        // The merge below folds its `PATH` line against the home whatever the
        // chain declares, and reads the recorded manager directories off the
        // open store, so the home is asked here, before the store opens.
        cfgd_core::home_dir()?;
        Some((pkg_cx, resolved_modules, resolved, layered, env_check))
    } else {
        // For the refusal alone, which reads no state.
        let named = [mod_name.to_string()];
        let declared = modules::declared_modules(config_dir, Some(&cache_base), &[], &named);
        let resolved = profile_for_module(ctx, mod_name);
        cfgd_core::reconciler::WholeFiles::of(
            None,
            config_dir,
            ctx.file_strategy(),
            &resolved,
            &declared,
        )?;
        None
    };

    let state = store_hold.release()?;
    let state_rec = state.module_state_by_name(mod_name)?;
    // What the lockfile remembers about this module, for the two recorded rows
    // a remote module carries. A lockfile this run cannot read leaves them out
    // rather than ending a report about the machine's state.
    let lockfile = modules::load_lockfile(config_dir).unwrap_or_default();
    let lock_entry = lockfile.modules.iter().find(|e| e.name == mod_name);

    let status = state_rec
        .as_ref()
        .map(|s| s.status.clone())
        .unwrap_or_else(|| "not applied".into());
    let last_applied = state_rec.as_ref().map(|s| s.installed_at.clone());
    // The apply this module's recorded state came from is what knows the scope
    // it ran under; the module row itself records only when it landed.
    let scope = state_rec
        .as_ref()
        .and_then(|s| s.last_applied)
        .and_then(|id| state.get_apply(id).transpose())
        .transpose()?
        .map(|record| record.profile);

    // Same live, read-only re-check `diff --module` performs, and the same
    // deliberate gate as the profile-wide command: plain `status --module`
    // stays a fast recorded-only dashboard — it reads back the drift rows the
    // daemon and the scoped scans recorded for this module's chain, exactly as
    // the fleet dashboard does — and only `--scan`/`--exit-code` (which
    // implies `--scan`) pays for a real scan of the file content and
    // installed packages.
    // Without this, a module that was sabotaged out-of-band read as clean
    // forever, because "Deployed Files" below only checks presence.
    // The scan's findings are recorded MODULE-SCOPED (`live_drift`'s module
    // doc): its own rows land and resolve, and nothing beyond them.
    // Deliberately no `record_scan` below, unlike the fleet-wide path and the
    // sibling scans in `diff`/`verify`: the stamp dates the FLEET-wide
    // dashboard's header, and one module's files and packages are not evidence
    // the machine was checked. The chain's own scopes are stamped instead, by
    // `record_scoped_scan_findings` itself.
    //
    let mut drift: Vec<ModuleDrift> = Vec::new();
    // The raw stored rows behind `drift` above, for the payload's own
    // `standing` key — populated only on the scanning branch, since the
    // recorded fallback never re-checks anything and has no scan-vs-carried
    // split of its own to report.
    let mut standing_rows: Vec<cfgd_core::state::DriftEvent> = Vec::new();
    // The verify ids of the files this scan found drifted. The Deployed Files
    // rows are judged against it, so the two sections state one verdict per
    // file instead of a content check and a presence check disagreeing.
    let mut drifted_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    // Keyed by DECLARED name, so the rows below can be built from the declared
    // list and the two can never differ in length: a package resolution
    // dropped (a platform gate) is a package nothing asked about, not a
    // package that vanished from the report.
    // One name may be declared TWICE under two managers (the `brew` /
    // `brew-cask` shape), so each key holds a QUEUE in resolution order and
    // each declared row consumes its own verdict. A single slot per name kept
    // only the last, and rendered both rows as that one manager.
    let mut scanned_packages: std::collections::HashMap<
        String,
        std::collections::VecDeque<(String, ModulePackagePresence)>,
    > = std::collections::HashMap::new();
    let mut system_errors: Vec<super::output_types::SystemCheckError> = Vec::new();
    if let Some((pkg_cx, resolved_modules, resolved, layered, env_check)) = scan {
        // File and package rows only — the recompute is a no-op for both, but
        // `drift_event_from` takes the merge rather than deciding per row.
        let merged_env_items = cfgd_core::reconciler::MergedEnvItems::new(
            &layered,
            &cfgd_core::reconciler::recorded_manager_path_dirs(
                state,
                &resolved.merged,
                &resolved_modules,
            ),
        )?;
        let mut fm = CfgdFileManager::new(config_dir, &resolved, registry.default_file_strategy)?;
        fm.set_whole_files(cfgd_core::reconciler::WholeFiles::of(
            Some(state),
            config_dir,
            ctx.file_strategy(),
            &resolved,
            &resolved_modules,
        )?);
        // One spinner across this module's live scan, narrated per pass.
        printer.narrate(
            format!("Scanning module:{mod_name} files"),
            |sp| -> anyhow::Result<()> {
                // The scoped record's two halves: every key this scan
                // re-checked, and the non-matching subset in its producer's
                // own literals.
                let mut checked: Vec<(String, String)> = Vec::new();
                let mut findings: Vec<cfgd_core::reconciler::VerifyResult> = Vec::new();
                let file_results = super::live_drift::module_file_verify_results(
                    &fm,
                    config_dir,
                    &resolved,
                    &resolved_modules,
                    registry.default_file_strategy,
                    &cache_base,
                    state,
                )?;
                for r in &file_results {
                    checked.push((r.resource_type.clone(), r.resource_id.clone()));
                }
                for r in file_results.into_iter().filter(|r| !r.matches) {
                    findings.push(r.clone());
                    drifted_ids.insert(r.resource_id.clone());
                    // The id is where a file finding carries its owner and its
                    // path; a row names them separately. An id that splits into
                    // neither attributes itself to the module under report,
                    // which is the only module a caller asked about.
                    let (owner, item) =
                        super::live_drift::split_module_file_resource_id(&r.resource_id)
                            .map(|(m, target)| (m.to_string(), target))
                            .unwrap_or_else(|| (mod_name.to_string(), r.resource_id.clone()));
                    drift.push(ModuleDrift {
                        event: super::live_drift::drift_event_from(&r, &merged_env_items)?,
                        owner,
                        surface: SURFACE_FILES,
                        item,
                    });
                }

                sp.set_message(format!("Scanning module:{mod_name} packages"));
                // The declared-floor pass over this chain's own packages,
                // through the ONE engine the full walk reads: this surface
                // RESOLVES version rows, so it evaluates them.
                let (version_rows, package_check_errors) = super::live_drift::scoped_version_drift(
                    &resolved,
                    &resolved_modules,
                    registry,
                    &pkg_cx,
                )?;
                system_errors.extend(package_check_errors.iter().cloned());
                for resolved_module in &resolved_modules {
                    for pkg in &resolved_module.packages {
                        // A `script` package and a manager this host has not
                        // registered are both questions nothing can answer —
                        // `package_missing_drift` returns `None` for each, and
                        // reading that as "installed" would report a verdict
                        // no manager gave. Only an answerable entry joins the
                        // scope the record can vouch for.
                        let scannable = pkg.manager != cfgd_core::SCRIPT_SENTINEL
                            && mgr_map.contains_key(pkg.manager.as_str());
                        if scannable {
                            checked.push((
                                "package".to_string(),
                                super::diff::package_entry_drift_id(
                                    &pkg.manager,
                                    &pkg.resolved_name,
                                    mgr_map.get(pkg.manager.as_str()).copied(),
                                ),
                            ));
                        }
                        let presence = if !scannable {
                            ModulePackagePresence::NotScanned
                        } else if let Some(pd) =
                            super::diff::package_missing_drift(pkg, &mgr_map, &pkg_cx)
                        {
                            let finding = cfgd_core::reconciler::VerifyResult {
                                resource_type: "package".to_string(),
                                resource_id: super::diff::package_entry_drift_id(
                                    &pkg.manager,
                                    &pkg.resolved_name,
                                    mgr_map.get(pkg.manager.as_str()).copied(),
                                ),
                                matches: false,
                                expected: cfgd_core::PACKAGE_WANT_INSTALLED.to_string(),
                                actual: cfgd_core::Absence::NotInstalled.to_string(),
                                unmanaged: false,
                            };
                            findings.push(finding.clone());
                            drift.push(ModuleDrift {
                                event: super::live_drift::drift_event_from(
                                    &finding,
                                    &merged_env_items,
                                )?,
                                // The module whose resolution declared this
                                // package, which is not always the one under
                                // report: a dependency's missing package is
                                // still why the asked module does not work.
                                owner: resolved_module.name.clone(),
                                surface: SURFACE_PACKAGES,
                                item: pd.packages.join(", "),
                            });
                            ModulePackagePresence::NotInstalled
                        } else {
                            // Present, but the declared floor is a second
                            // question: a package the machine holds below it
                            // is drift, under the same id its presence row
                            // would carry.
                            let id = super::diff::package_entry_drift_id(
                                &pkg.manager,
                                &pkg.resolved_name,
                                mgr_map.get(pkg.manager.as_str()).copied(),
                            );
                            if let Some(row) = version_rows.iter().find(|r| r.resource_id == id) {
                                findings.push(row.clone());
                                drift.push(ModuleDrift {
                                    event: super::live_drift::drift_event_from(
                                        row,
                                        &merged_env_items,
                                    )?,
                                    owner: resolved_module.name.clone(),
                                    surface: SURFACE_PACKAGES,
                                    item: pkg.resolved_name.clone(),
                                });
                            }
                            ModulePackagePresence::Installed
                        };
                        // Drift is collected for the dependency modules this
                        // resolution pulled in too (they are why the named
                        // module works); the package ROWS report the module
                        // the reader asked about, whose declared count heads
                        // the report.
                        if resolved_module.name == mod_name {
                            scanned_packages
                                .entry(pkg.canonical_name.clone())
                                .or_default()
                                .push_back((pkg.manager.clone(), presence));
                        }
                    }
                }

                sp.set_message(format!("Scanning module:{mod_name} shell"));
                // The same per-item check and the same chain-ownership scope
                // as `diff --module`'s Shell pass, so a module-only workflow
                // records, resolves, renders and exits in ONE scope — a scan
                // can clear the very env rows a scoped diff recorded, instead
                // of stranding them for a machine-wide walk. A name whose
                // recorded winner is a layer outside this chain stays out of
                // `checked`: a scoped "clean" may not heal a claim it never
                // re-checked.
                let owners =
                    cfgd_core::reconciler::merged_entry_owners(&resolved, &resolved_modules);
                let tokens: std::collections::HashMap<String, &str> = resolved_modules
                    .iter()
                    .map(|m| {
                        (
                            cfgd_core::reconciler::Owner::module(&m.name).token(),
                            m.name.as_str(),
                        )
                    })
                    .collect();
                for r in env_check.results {
                    let owner = if r.resource_type == "alias" {
                        owners.aliases.get(&r.resource_id)
                    } else {
                        owners.env.get(&r.resource_id)
                    };
                    let Some(owner_module) = owner.and_then(|o| tokens.get(o.as_str()).copied())
                    else {
                        continue;
                    };
                    checked.push((r.resource_type.clone(), r.resource_id.clone()));
                    if r.matches {
                        continue;
                    }
                    drift.push(ModuleDrift {
                        event: super::live_drift::drift_event_from(&r, &merged_env_items)?,
                        owner: owner_module.to_string(),
                        surface: if r.resource_type == "alias" {
                            SURFACE_ALIASES
                        } else {
                            SURFACE_ENV
                        },
                        item: r.resource_id.clone(),
                    });
                    findings.push(r);
                }
                system_errors.extend(env_check.check_error);

                // Rows this scope owns that the scan above did not re-check
                // (a bare legacy module id, a batched package id no scanned
                // package matches) — classified through the SAME chain
                // walk the recorded fallback uses, so this scope's scan and
                // its own recorded-fallback read can never attribute one
                // standing row two different ways.
                let standing = super::live_drift::record_scoped_scan_findings(
                    state,
                    &checked,
                    &findings,
                    &system_errors,
                    &resolved_modules,
                    registry,
                );
                // Classified but kept OUT of `drift`: the payload's
                // `standing` is exactly the rows the human render lists under
                // its own heading, and they are the store's answer rather than
                // this scan's. The classification still runs, because the
                // inventory rows a standing row names must read its verdict
                // (`drifted_ids`, `scanned_packages`) — what it decides is the
                // section a row renders in, never whether the row is known.
                if !standing.rows.is_empty() {
                    let mut classified: Vec<ModuleDrift> = Vec::new();
                    classify_recorded_drift_for_chain(
                        standing.rows,
                        &ChainOwnership {
                            chain: &resolved_modules,
                            scopes: &standing.scopes,
                            managers: &managers,
                            mod_name,
                        },
                        &mut classified,
                        &mut drifted_ids,
                        &mut scanned_packages,
                    );
                    standing_rows = classified.into_iter().map(|d| d.event).collect();
                }
                Ok(())
            },
        )?;
    } else {
        // The recorded fallback: the daemon's tick and the scoped scans in
        // `diff`/`verify` record their findings, and a dashboard that holds
        // rows for this module may not render an empty section over them —
        // exactly the fleet dashboard's recorded read, filtered to this
        // module's chain by the one ownership predicate every scoped scan
        // asks. The chain is resolved without an installed listing (no live
        // probe on the recorded path), and only once a row exists to judge.
        let rows = state.unresolved_drift()?;
        if !rows.is_empty() {
            let resolved_modules = resolve_chain(None)?;
            let scopes = super::live_drift::chain_scopes(&resolved_modules, &managers);
            classify_recorded_drift_for_chain(
                rows,
                &ChainOwnership {
                    chain: &resolved_modules,
                    scopes: &scopes,
                    managers: &managers,
                    mod_name,
                },
                &mut drift,
                &mut drifted_ids,
                &mut scanned_packages,
            );
        }
    }

    // The same installed state `cfgd module show` resolves against, shared
    // with this run's scan so a manager is enumerated once.
    let pkg_cx = ctx.package_context()?;
    let package_state = join_package_state(
        &module.spec.packages,
        &mut scanned_packages,
        platform,
        mod_name,
        &mgr_map,
        Some(&pkg_cx),
    );

    let deployed_files: Vec<ModuleFileStatus> = state
        .module_deployed_files(mod_name)?
        .into_iter()
        .map(|f| {
            // Absence is definite whether or not a scan ran; presence is not.
            // A drifted verdict outranks the not-scanned honesty: the live
            // scan fills `drifted_ids` directly and the recorded fallback
            // seeds it from the stored module-file rows, so a file some
            // check DID look inside never claims nothing looked while the
            // same report's Drift section carries its finding. A file no
            // row names keeps `NotScanned` — `Path::exists` cannot tell a
            // converged file from a tampered one.
            let state = if !std::path::Path::new(&f.file_path).exists() {
                ModuleFilePresence::Missing
            } else if drifted_ids.contains(&super::live_drift::module_file_resource_id(
                mod_name,
                &f.file_path,
            )) {
                ModuleFilePresence::Drifted
            } else if !do_scan {
                ModuleFilePresence::NotScanned
            } else {
                ModuleFilePresence::Deployed
            };
            ModuleFileStatus {
                path: f.file_path,
                state,
            }
        })
        .collect();

    // Every declared count and list in the report is read off ONE tally, so
    // the count a summary row states and the list the inventory renders cannot
    // describe different modules.
    let declared = cfgd_core::modules::ModuleSurfaces::of(&module.spec);
    let output = ModuleStatus {
        name: mod_name.to_string(),
        packages: declared.packages,
        files: declared.files,
        env: declared.env.len(),
        aliases: declared.aliases.len(),
        scripts: declared.hook_names(),
        system: declared.system.clone(),
        depends: declared.depends.clone(),
        declared,
        status,
        last_applied,
        // Each of the four is a plain `String` on its record, and a record
        // written before the fact was known holds the empty string; an empty
        // value is nothing to report, so it reads as absent on both surfaces.
        packages_hash: recorded_fact(state_rec.as_ref().map(|s| s.packages_hash.as_str())),
        files_hash: recorded_fact(state_rec.as_ref().map(|s| s.files_hash.as_str())),
        commit: recorded_fact(lock_entry.map(|e| e.commit.as_str())),
        integrity: recorded_fact(lock_entry.map(|e| e.integrity.as_str())),
        scope,
        package_state,
        deployed_files,
        drift_checked_live: do_scan,
        // Carried on both branches: the scan branch's payload states when the
        // RECORDED stamp was taken too, since a module scan deliberately never
        // moves it.
        last_scan_at: state.last_scan_at()?,
        // Read AFTER the scan above, so a scanning run's payload carries the
        // stamp that scan just wrote rather than the one it replaced.
        scoped_scans: state.scoped_scan_stamps()?,
        drift,
        system_errors,
        standing: standing_rows,
    };

    printer.emit(build_module_status_doc(
        &output,
        view,
        &cfgd_core::utc_now_iso8601(),
    ));

    if exit_code {
        // The verdict the `Status` row just rendered, priced: `Unknown`
        // outranking `Drifted` is what puts a probe that could not run ahead
        // of drift it might have found, as on every `--exit-code` surface.
        exit_on_drift_verdict(output.drift_verdict())?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::HermeticParse;
    use cfgd_core::output::Printer;
    use cfgd_core::output::Verbosity;
    use cfgd_core::state::{ApplyRecord, ApplyStatus};

    /// Every retired `cfgd status` spelling is still declared, still reaches its
    /// own table row, and names a replacement a reader can actually run.
    ///
    /// The table and [`retired_status_flags`] agree by POSITION, so a third
    /// entry added to one and not the other would refuse the wrong flag; the
    /// walk drives each spelling through clap and asks which row comes back.
    /// A `<word>` in a replacement stands for the argument only the reader
    /// knows, so the parse substitutes a concrete token for it.
    #[test]
    fn every_retired_status_flag_names_its_replacement() {
        for (n, entry) in LEGACY_STATUS_FLAGS.iter().enumerate() {
            let (spelling, reason, replacement) = entry;
            let parsed = crate::cli::Cli::try_parse_hermetic(["cfgd", "status", spelling])
                .unwrap_or_else(|e| panic!("`cfgd status {spelling}` must still parse: {e}"));
            let Some(crate::cli::Command::Status {
                show_scripts,
                show_all,
                ..
            }) = parsed.command
            else {
                panic!("`cfgd status {spelling}` parsed as another command");
            };
            let carried = retired_status_flags(show_scripts, show_all)
                .unwrap_or_else(|| panic!("`{spelling}` reaches no row of the table"));
            assert_eq!(
                carried, entry,
                "`{spelling}` reaches row {n}'s neighbour; the table and \
                 `retired_status_flags` disagree about order"
            );

            assert!(
                !reason.trim().is_empty(),
                "`{spelling}` states no reason a run naming it is refused"
            );
            assert!(
                !replacement.trim().is_empty(),
                "`{spelling}` names no replacement, so the refusal tells a \
                 script's author nothing about where the display went"
            );
            let runnable: Vec<String> = replacement
                .split_whitespace()
                .map(|word| {
                    if word.starts_with('<') && word.ends_with('>') {
                        "x".to_string()
                    } else {
                        word.to_string()
                    }
                })
                .collect();
            crate::cli::Cli::try_parse_hermetic(&runnable).unwrap_or_else(|e| {
                panic!("the replacement `{replacement}` does not re-parse: {e}")
            });

            let rendered = retired_status_flag_error(entry).to_string();
            assert!(
                rendered.contains(replacement),
                "the refusal for `{spelling}` must name `{replacement}`: {rendered}"
            );
        }
        assert!(
            LEGACY_STATUS_FLAGS.len() >= 2,
            "the table has stopped holding the spellings this command retired"
        );
    }

    /// A held manager's floor row is minted under the package grammar with the
    /// manager on both sides (`cargo:cargo`), and the module declares no
    /// package of that name — so the name the row prints comes from the held
    /// entry, or a reader who wrote `cargo` is shown `cargo:cargo`. Nothing
    /// installs a manager the host already has, so the row seeds no inventory
    /// absence either: the package row states the floor verdict.
    #[test]
    fn a_recorded_held_manager_row_is_named_by_the_manager_the_module_declared() {
        let mut module = cfgd_core::test_helpers::make_resolved_module("rust");
        module.packages = Vec::new();
        module.held_managers = vec![cfgd_core::modules::HeldManager {
            aliases: Vec::new(),
            package: "cargo".to_string(),
            module: "rust".to_string(),
            floor: "1.85".to_string(),
            judgment: cfgd_core::modules::FloorJudgment::Short {
                version: "1.80".to_string(),
            },
        }];
        let chain = vec![module];
        let managers = std::collections::HashMap::new();
        let scopes = super::super::live_drift::chain_scopes(&chain, &managers);
        let event = cfgd_core::state::DriftEvent {
            id: 1,
            timestamp: cfgd_core::utc_now_iso8601(),
            resource_type: "package".to_string(),
            resource_id: cfgd_core::reconciler::package_entry_drift_id("cargo", "cargo", None),
            expected: Some("1.85".to_string()),
            actual: None,
            resolved_by: None,
            source: cfgd_core::config::LOCAL_LAYER.to_string(),
            want: None,
            have: None,
        };
        let mut drift = Vec::new();
        let mut drifted_ids = std::collections::HashSet::new();
        let mut scanned_packages = std::collections::HashMap::new();
        super::classify_recorded_drift_for_chain(
            [event],
            &super::ChainOwnership {
                chain: &chain,
                scopes: &scopes,
                managers: &managers,
                mod_name: "rust",
            },
            &mut drift,
            &mut drifted_ids,
            &mut scanned_packages,
        );
        assert_eq!(drift.len(), 1, "the module's own scope claims the row");
        assert_eq!(
            (drift[0].surface, drift[0].item.as_str()),
            (super::SURFACE_PACKAGES, "cargo"),
            "the row prints the manager the module declared; the minted id stays off it"
        );
        assert!(
            scanned_packages.is_empty(),
            "a manager this host holds is not a package an apply would install"
        );
    }

    /// A recorded row whose producer stated NO operands reads as a
    /// divergence, not as an absence — on the shell kinds too.
    ///
    /// The Component Health slot renders a shell row's two operands, because
    /// a shell row's `want` IS the declared line a reader heals toward. A
    /// daemon-recorded env row states neither half (the file's content
    /// changed; there is no pair), and the absence fold turns an empty
    /// operand into `missing` — so the row read `want: missing, have:
    /// missing`, which says no divergence at all. The env file is taken from
    /// the generator's own answer for this host, never spelled.
    #[test]
    fn a_recorded_shell_row_with_no_operands_reads_as_drift_detected() {
        let home = tempfile::tempdir().unwrap();
        let env_file = cfgd_core::reconciler::primary_env_file(home.path());
        let event = cfgd_core::state::DriftEvent {
            id: 1,
            timestamp: cfgd_core::utc_now_iso8601(),
            resource_type: "env".to_string(),
            resource_id: cfgd_core::to_posix_string(&env_file),
            expected: None,
            actual: None,
            resolved_by: None,
            source: cfgd_core::config::LOCAL_LAYER.to_string(),
            want: None,
            have: None,
        };
        let finding = HealthFinding::of(&event, None);
        assert_eq!(
            finding.cause,
            cfgd_core::output::DRIFT_DETECTED_CAUSE,
            "an operand-less row names the divergence, not an absence"
        );
        assert!(
            !finding.cause.contains("have:"),
            "nothing states operands the producer never wrote: {}",
            finding.cause
        );
    }

    /// The `cfgd status -o json` surface must emit the unified camelCase status
    /// token at `.lastApply.status`. InProgress is the variant where the apply/
    /// status/log spellings historically drifted (`InProgress`/`in_progress`/
    /// `inProgress`); this pins the JSON path to `display_str`.
    #[test]
    fn status_json_last_apply_status_is_camelcase_token() {
        let output = StatusOutput {
            profile: None,
            profile_reason: None,
            last_apply: Some(ApplyRecord {
                id: 1,
                timestamp: "2026-01-02T03:04:05Z".to_string(),
                profile: "default".to_string(),
                plan_hash: "deadbeef".to_string(),
                status: ApplyStatus::InProgress,
                summary: Some("running".to_string()),
            }),
            drift: Vec::new(),
            sources: Vec::new(),
            pending_decisions: Vec::new(),
            modules: Vec::new(),
            managed_resources: Vec::new(),
            warnings: Vec::new(),
            classification_degraded: false,
            classification_degraded_code: None,
            classification_degraded_reason: None,
            drift_checked_live: false,
            last_scan_at: None,
            scoped_scans: Default::default(),
            system_errors: Vec::new(),
            standing: Vec::new(),
            daemon_error: None,
        };
        let json = serde_json::to_value(&output).unwrap();
        assert_eq!(json["lastApply"]["status"], serde_json::json!("inProgress"));
        assert_eq!(
            json["lastApply"]["status"],
            serde_json::json!(ApplyStatus::InProgress.display_str())
        );
        assert_eq!(json["classificationDegraded"], serde_json::json!(false));
        assert!(
            json.get("classificationDegradedCode").is_none()
                && json.get("classificationDegradedReason").is_none(),
            "a clean payload carries no code or reason field"
        );
    }

    /// `rows` as `cmd_status` hands them to the table: each module package
    /// row that recorded no manager filled from `entries`' declarations.
    fn filled(
        mut rows: Vec<ManagedResourceRow>,
        entries: &[ModuleStatusEntry],
    ) -> Vec<ManagedResourceRow> {
        let declared = entries
            .iter()
            .map(|entry| (entry.name.clone(), entry.declared.clone()))
            .collect();
        fill_declared_managers(&mut rows, &declared);
        rows
    }

    /// A recorded row as a run carries it: the stored fact plus the owner the
    /// Owner column and `-o json` both read off the row. Under `base`;
    /// `recorded_under` is for a fixture whose rows belong to another profile.
    fn recorded(resource_type: &str, resource_id: &str) -> ManagedResourceRow {
        recorded_under(Some("base"), resource_type, resource_id)
    }

    fn recorded_under(
        profile: Option<&str>,
        resource_type: &str,
        resource_id: &str,
    ) -> ManagedResourceRow {
        managed_resource_payload(
            vec![cfgd_core::state::ManagedResource {
                resource_type: resource_type.to_string(),
                resource_id: resource_id.to_string(),
                source: "local".to_string(),
                last_hash: None,
                last_applied: None,
                kind: None,
                manager: None,
                module: None,
                holds_secret: None,
            }],
            profile,
        )
        .remove(0)
    }

    /// A declared-package map keyed the way `ModuleDeclared::of` builds it:
    /// one name can be declared under two managers, so the value is a set.
    fn declared_managers(
        pairs: &[(&str, &str)],
    ) -> std::collections::BTreeMap<String, std::collections::BTreeSet<String>> {
        let mut map: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> =
            std::collections::BTreeMap::new();
        for (package, manager) in pairs {
            map.entry((*package).to_string())
                .or_default()
                .insert((*manager).to_string());
        }
        map
    }

    fn nvim_entry(declared: ModuleDeclared) -> ModuleStatusEntry {
        ModuleStatusEntry {
            name: "nvim".to_string(),
            packages: 3,
            files: 6,
            scripts: declared.scripts,
            status: "installed".to_string(),
            platform_skip_reason: None,
            declared,
        }
    }

    fn deployed_to(target: &str) -> cfgd_core::modules::ResolvedFile {
        cfgd_core::modules::ResolvedFile {
            source: std::path::PathBuf::from("/src"),
            target: std::path::PathBuf::from(target),
            is_git_source: false,
            strategy: None,
            encryption: None,
            permissions: None,
            patch: None,
        }
    }

    /// `Component::RootDir` survives the common-prefix truncation, so files
    /// sharing no directory at all would otherwise report `/` — a root cfgd
    /// does not manage. The files row falls back to its count instead.
    #[test]
    fn files_sharing_no_directory_report_no_root() {
        assert_eq!(
            common_target_root(&[
                deployed_to("/etc/ssh/sshd_config"),
                deployed_to("/home/u/.bashrc"),
            ]),
            None
        );
        assert_eq!(
            module_files_resource("2", Some(&ModuleDeclared::default()), &[]),
            "2 files"
        );
    }

    /// A shared directory below the root is still a root worth naming, and one
    /// file answers with itself.
    #[test]
    fn files_sharing_a_directory_report_it() {
        assert_eq!(
            common_target_root(&[
                deployed_to("/home/u/.config/nvim/init.lua"),
                deployed_to("/home/u/.config/nvim/lua/opts.lua"),
            ])
            .as_deref(),
            Some("/home/u/.config/nvim")
        );
        assert_eq!(
            common_target_root(&[deployed_to("/home/u/.bashrc")]).as_deref(),
            Some("/home/u/.bashrc")
        );
    }

    /// Profile-level `package` rows are recorded one package per row, which is
    /// a state-matching key rather than a report. The table renders one row per
    /// manager, names alphabetical whatever order they were recorded in, and
    /// under the owner the plan and apply trees head their group with — the
    /// profile declared them, so `cfgd` would name the wrong document.
    #[test]
    fn profile_packages_collapse_into_one_row_per_manager() {
        let rows = managed_resource_rows(
            &[
                recorded("package", "brew/ripgrep"),
                recorded("package", "apt/git"),
                recorded("package", "brew/bat"),
            ],
            &[],
            &ManagedResourceDetail::default(),
        );
        assert_eq!(
            rows,
            vec![
                [
                    "package".to_string(),
                    "profile:base".to_string(),
                    "apt: git".to_string(),
                    cfgd_core::ABSENT.to_string(),
                    "local".to_string()
                ],
                [
                    "package".to_string(),
                    "profile:base".to_string(),
                    "brew: bat, ripgrep".to_string(),
                    cfgd_core::ABSENT.to_string(),
                    "local".to_string()
                ],
            ]
        );
    }

    /// One owner vocabulary across the report and the run that produced it: a
    /// resource the profile declared is the PROFILE's, spelled with the token
    /// the plan and apply trees head its group with and `diff` reports its
    /// drift under, and `cfgd` is left for what cfgd manages on its own behalf.
    /// The dashboard showed `package  cfgd  brew: gum` two commands after the
    /// apply that installed it printed the same work under `profile:base`.
    ///
    /// Both halves are compared against the reconciler's own owner values
    /// rather than literals — the constructors the planner heads its groups
    /// with, put in order by [`cfgd_core::reconciler::Owner::order`], the ONE
    /// comparator — so neither the spelling nor the order of the Owner column
    /// can drift from the tree without failing here.
    #[test]
    fn a_profile_declared_row_carries_the_owner_the_apply_tree_heads_its_group_with() {
        use cfgd_core::reconciler::{ENV_GROUP, Owner, SESSION_GROUP, SHELL_GROUP};

        let rows = managed_resource_rows(
            &[
                recorded("package", "brew/gum"),
                recorded("module", "nvim:files:1"),
                recorded("file", "/home/u/.gitconfig"),
                recorded("env", "/home/u/.cfgd.env"),
                recorded("env", "/home/u/.bashrc"),
                recorded("env", cfgd_core::state::ENV_SESSION_RESOURCE_ID),
            ],
            &[],
            &ManagedResourceDetail::default(),
        );

        let mut expected = vec![
            Owner::module("nvim"),
            Owner::cfgd(SESSION_GROUP),
            Owner::profile("base"),
            Owner::cfgd(SHELL_GROUP),
            Owner::cfgd(ENV_GROUP),
        ];
        Owner::order(&mut expected);
        let expected: Vec<String> = expected.iter().map(Owner::token).collect();

        let mut owners: Vec<String> = rows.iter().map(|r| r[1].clone()).collect();
        owners.dedup();
        assert_eq!(owners, expected, "{rows:?}");
        // The three `env` rows are cfgd's own and each carries the group
        // suffix the tree heads IT with — the generated file's, the rc line's
        // and the session's are three groups, named by the verb that wrote
        // them; the file and the package are the profile's.
        assert_eq!(
            rows.iter()
                .map(|r| (r[0].as_str(), r[1].as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("file", "profile:base"),
                ("package", "profile:base"),
                ("env", "cfgd:env"),
                ("rc", "cfgd:shell"),
                ("session", "cfgd:session"),
                ("file", "module:nvim"),
            ],
            "{rows:?}"
        );
    }

    /// The write-vs-inject question has ONE answerer, and it lives beside the
    /// generator that mints the targets.
    ///
    /// A recorded env id drops the verb, so the only way back to it is the
    /// target's basename — and every basename a CLI source could test against
    /// is a name `env_targets` already spells, which is why the tells come from
    /// `cfgd_core::reconciler::env_target_basenames` rather than from a list
    /// here. A host adding a dialect (or renaming one) then moves the tree's
    /// group while a surface keeps classifying by a name nothing writes, which
    /// is how a table and a tree came to disagree about `~/.bashrc`.
    ///
    /// The walk is the whole `cli/` production slice, not this file alone: the
    /// rule is about the recorded id's verb, and any command holding one can
    /// break it. A site that names a generated basename for a reason that is
    /// not the verb — a plan caveat asking whether a file is SOURCEABLE, a
    /// migration WRITING an rc file — carries `// basename-ok: <why>`, which
    /// hatches the literals under it up to the next blank line.
    #[test]
    fn no_status_site_classifies_an_env_target_by_its_basename() {
        // Every name the target builders really spell, derived from
        // `env_targets` rather than re-typed here. Matched per PATH SEGMENT and
        // exactly, so neither `spec.profile` nor a bare `profile` reads as
        // `~/.profile`.
        let basename_tells = cfgd_core::reconciler::env_target_basenames().unwrap();
        assert!(
            basename_tells.len() >= 10,
            "the env engine no longer offers its target names: {basename_tells:?}"
        );
        fn names_a_target(literal: &str, tell: &str) -> bool {
            literal.split('/').any(|seg| seg == tell)
        }

        let cli_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/cli");
        let mut files = 0usize;
        let mut literals = 0usize;
        for path in cfgd_core::test_helpers::rust_sources_under(&cli_root) {
            if cfgd_core::test_helpers::is_test_source(&path) {
                continue;
            }
            files += 1;
            let rel = path.strip_prefix(&cli_root).unwrap_or(&path).to_owned();
            let rel = cfgd_core::to_posix_string(&rel);
            let production = cfgd_core::test_helpers::production_slice_of(&path);
            let mut hatched = false;
            for (n, line) in production.lines().enumerate() {
                if line.trim().is_empty() {
                    hatched = false;
                }
                if cfgd_core::test_helpers::carries_hatch(line, "basename-ok:") {
                    hatched = true;
                }
                if hatched || line.trim_start().starts_with("//") {
                    continue;
                }
                for literal in string_literals(line) {
                    literals += 1;
                    for tell in &basename_tells {
                        assert!(
                            !names_a_target(&literal, tell),
                            "{rel}:{}: `{literal}` names an env target by its \
                             basename — ask \
                             `cfgd_core::reconciler::recorded_env_method` \
                             instead, or say why with `// basename-ok: <why>`",
                            n + 1
                        );
                    }
                }
            }
        }
        assert!(
            files >= 30 && literals >= 2000,
            "the walk no longer reads the cli crate's production sources: \
             {files} files, {literals} literals"
        );
        // And the one answerer really is reached, so the walk above cannot
        // pass by this file having stopped classifying env rows at all.
        let production = cfgd_core::test_helpers::production_slice_of(
            &cfgd_core::test_helpers::workspace_root().join("crates/cfgd/src/cli/status.rs"),
        );
        assert!(
            production.matches("recorded_env_method(").count() >= 2,
            "the Owner column and the erroring-check key both ask the one answerer"
        );
    }

    /// Coverage is per owner, and the owners a `--scan` never reaches are
    /// derived from the scan's own allow-list rather than listed here.
    ///
    /// `check_covers` answers from [`scan_reaches`], whose exclusion has to
    /// match what a full check can actually resolve: every type in
    /// `FULL_CHECK_RESOLVABLE_TYPES`, folded through [`finding_owner`], is an
    /// owner a scan can speak for. The live session is the one cfgd group no
    /// type there names — nothing re-reads a `launchctl`/`systemctl --user`
    /// environment — so a `--scan` that healed the whole machine still leaves
    /// it as unchecked as before, and a row claiming `Synced` off that scan is
    /// a claim no check earned.
    #[test]
    fn every_owner_the_scan_never_reaches_is_excluded_from_coverage() {
        use cfgd_core::reconciler::{CFGD_GROUP_ORDER, Owner};

        let output = empty_output();
        let profile_owner = Owner::profile("base");
        let mut reached: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for rtype in super::super::live_drift::FULL_CHECK_RESOLVABLE_TYPES {
            // Every id shape its own producer mints for this type, so
            // `finding_owner` takes each arm the scan's rows really take — a
            // `package` row is a module's, the profile's OR a manager cfgd
            // provisions, and one specimen would have hidden two of the three.
            let ids: &[&str] = match *rtype {
                "module" => &["nvim/init.lua", "nvim:script"],
                "package" => &["brew:bat", "provision:npm", "refuse:npm"],
                "system" => &["sysctl.net.ipv4.ip_forward"],
                _ => &["/home/u/.bashrc"],
            };
            for id in ids {
                let event = cfgd_core::state::DriftEvent {
                    id: 1,
                    timestamp: cfgd_core::utc_now_iso8601(),
                    resource_type: (*rtype).to_string(),
                    resource_id: (*id).to_string(),
                    expected: None,
                    actual: None,
                    resolved_by: None,
                    source: cfgd_core::config::LOCAL_LAYER.to_string(),
                    want: None,
                    have: None,
                };
                let (owner, _, _) = finding_owner(
                    &event,
                    &PackageOwners::of(&output),
                    &Default::default(),
                    Some(&profile_owner),
                );
                if let Some(owner) = owner {
                    reached.insert(owner.token());
                }
            }
        }
        assert!(
            reached.len() >= 4,
            "the walk no longer reaches the scan's own types: {reached:?}"
        );
        for group in CFGD_GROUP_ORDER {
            let token = Owner::cfgd(*group).token();
            assert_eq!(
                scan_reaches(&token),
                reached.contains(&token),
                "`{token}` disagrees with what the scan's own types resolve to: {reached:?}"
            );
        }
        assert!(
            scan_reaches(&profile_owner.token()) && scan_reaches(&Owner::module("nvim").token()),
            "a profile and a module are both reached: {reached:?}"
        );

        // The session's exclusion is the whole point: a live check AND a
        // machine-wide stamp still leave it uncovered.
        let scoped = std::collections::BTreeMap::new();
        let session = Owner::cfgd(cfgd_core::reconciler::SESSION_GROUP).token();
        assert!(
            !check_covers(&session, true, Some("2026-09-07T00:00:00Z"), &scoped),
            "no check the scan runs stands behind the live session"
        );
        assert!(
            check_covers(
                &Owner::cfgd(cfgd_core::reconciler::SHELL_GROUP).token(),
                true,
                None,
                &scoped
            ),
            "the rc lines ARE re-read by a full check"
        );
    }

    /// Every type a full scan reports a finding under, asked for one a module
    /// declares. A type added to the scan has to be given its owner here.
    #[test]
    fn a_finding_of_every_type_belongs_to_the_module_declaring_it() {
        use cfgd_core::reconciler::{ENV_GROUP, ItemOwners, Owner, SHELL_GROUP};
        let mut dev = cfgd_core::test_helpers::make_resolved_module("dev");
        dev.system.insert(
            "git".to_string(),
            serde_yaml::from_str("{user.name: Ada}").unwrap(),
        );
        dev.env = serde_yaml::from_str("[{name: EDITOR, value: vi}]").unwrap();
        dev.aliases = serde_yaml::from_str("[{name: ll, command: ls -l}]").unwrap();
        let package = dev.packages[0].clone();
        let resolved = cfgd_core::test_helpers::make_empty_resolved();
        let items = ItemOwners::of(&resolved, std::slice::from_ref(&dev));
        let mut output = empty_output();
        output.modules.push(ModuleStatusEntry {
            name: "dev".to_string(),
            packages: 0,
            files: 0,
            scripts: 0,
            status: "installed".to_string(),
            platform_skip_reason: None,
            declared: ModuleDeclared::of(&dev),
        });
        let owners = PackageOwners::of(&output);
        let profile = Owner::profile("base");
        for rtype in super::super::live_drift::FULL_CHECK_RESOLVABLE_TYPES {
            let (id, expected) = match *rtype {
                "module" => ("dev/init.lua".to_string(), Owner::module("dev")),
                "package" => (
                    format!("{}:{}", package.manager, package.resolved_name),
                    Owner::module("dev"),
                ),
                "system" => ("git.user.name".to_string(), Owner::module("dev")),
                "env-var" => ("EDITOR".to_string(), Owner::module("dev")),
                "alias" => ("ll".to_string(), Owner::module("dev")),
                // A module's file is a `module` finding: this type is the
                // profile's own files.
                "file" => ("/home/u/.gitconfig".to_string(), profile.clone()),
                ENV_RESOURCE_TYPE => ("/home/u/.cfgd.env".to_string(), Owner::cfgd(ENV_GROUP)),
                ENV_RC_RESOURCE_TYPE => ("/home/u/.bashrc".to_string(), Owner::cfgd(SHELL_GROUP)),
                other => panic!("no owner is stated for a `{other}` finding"),
            };
            let event = cfgd_core::state::DriftEvent {
                id: 1,
                timestamp: cfgd_core::utc_now_iso8601(),
                resource_type: (*rtype).to_string(),
                resource_id: id,
                expected: None,
                actual: None,
                resolved_by: None,
                source: cfgd_core::config::LOCAL_LAYER.to_string(),
                want: None,
                have: None,
            };
            let (owner, _, _) = finding_owner(&event, &owners, &items, Some(&profile));
            assert_eq!(owner, Some(expected), "{rtype}");
        }
        assert_eq!(
            check_error_owner("git", &owners, &items, Some(&profile)),
            Some(Owner::module("dev")),
            "a configurator that could not be read"
        );
    }

    /// A module's own `packages` and `files` rows already list what its install
    /// tracked, under whichever name the manager records.
    #[test]
    fn a_modules_resource_is_listed_and_counted_once() {
        let row = |resource_type: &str, id: &str, manager: Option<&str>, module: Option<&str>| {
            cfgd_core::state::ManagedResource {
                resource_type: resource_type.to_string(),
                resource_id: id.to_string(),
                source: "local".to_string(),
                last_hash: None,
                last_applied: None,
                kind: None,
                manager: manager.map(str::to_string),
                module: module.map(str::to_string),
                holds_secret: None,
            }
        };
        let go = "dev:packages:example.com/cmd/tool@latest";
        let rows = managed_resource_payload(
            vec![
                row("module", go, Some("go"), None),
                row("module", "dev:packages:Git", Some("choco"), None),
                row("module", "dev:files:1", None, None),
                row("package", "go/tool", Some("go"), Some("dev")),
                row("package", "choco/git", Some("choco"), Some("dev")),
                row("package", "choco/jq", Some("choco"), Some("dev")),
                row("package", "go/git", Some("go"), None),
                row("file", "/home/u/.toolrc", None, Some("dev")),
            ],
            Some("base"),
        );
        let table = managed_resource_rows(&rows, &[], &ManagedResourceDetail::default());
        let listed: Vec<(&str, &str)> = table
            .iter()
            .map(|cells| (cells[1].as_str(), cells[2].as_str()))
            .collect();
        assert_eq!(
            listed,
            [
                ("profile:base", "go: git"),
                ("module:dev", "1 file"),
                ("module:dev", "choco: Git"),
                ("module:dev", "choco: jq"),
                ("module:dev", "go: example.com/cmd/tool@latest"),
            ]
        );
        let tally = recorded_module_tallies(&rows, &Default::default())["dev"];
        assert_eq!((tally.packages, tally.files), (3, 1));
    }

    /// The `owner` key `-o json` carries on a managed-resource row is the
    /// token the human Owner column prints for that same row.
    ///
    /// One derivation fills both, and this reads the payload's own
    /// serialization against the table the doc builder renders.
    #[test]
    fn every_managed_resource_row_serializes_the_owner_its_column_prints() {
        let rows = managed_resource_payload(
            vec![
                cfgd_core::state::ManagedResource {
                    resource_type: "module".to_string(),
                    resource_id: "nvim:files:6".to_string(),
                    source: "local".to_string(),
                    last_hash: None,
                    last_applied: None,
                    kind: None,
                    manager: None,
                    module: None,
                    holds_secret: None,
                },
                cfgd_core::state::ManagedResource {
                    resource_type: "package".to_string(),
                    resource_id: cfgd_core::state::package_resource_id("brew", "bat"),
                    source: "local".to_string(),
                    last_hash: None,
                    last_applied: None,
                    kind: None,
                    manager: None,
                    module: None,
                    holds_secret: None,
                },
                cfgd_core::state::ManagedResource {
                    resource_type: "file".to_string(),
                    resource_id: "/home/u/.gitconfig".to_string(),
                    source: "local".to_string(),
                    last_hash: None,
                    last_applied: None,
                    kind: None,
                    manager: None,
                    module: None,
                    holds_secret: None,
                },
            ],
            Some("base"),
        );
        let payload = serde_json::to_value(&rows).expect("the payload serializes");
        let owners: Vec<&str> = payload
            .as_array()
            .expect("an array of rows")
            .iter()
            .map(|row| row["owner"].as_str().expect("every row carries an owner"))
            .collect();
        assert_eq!(
            owners,
            vec!["module:nvim", "profile:base", "profile:base"],
            "got: {payload}"
        );
        // The stored fact is still the payload's, flattened beside the owner.
        assert_eq!(payload[0]["resourceId"], "nvim:files:6", "got: {payload}");

        let table = managed_resource_rows(&rows, &[], &ManagedResourceDetail::default());
        for owner in &owners {
            assert!(
                table.iter().any(|row| row[1] == *owner),
                "the payload names `{owner}` and the Owner column does not: {table:?}"
            );
        }
        let columns: std::collections::BTreeSet<&str> =
            table.iter().map(|row| row[1].as_str()).collect();
        let serialized: std::collections::BTreeSet<&str> = owners.into_iter().collect();
        assert_eq!(
            columns, serialized,
            "the two sides name different owner sets: {table:?}"
        );
    }

    /// Two sources delivering one manager's packages are two facts. Merging
    /// them would attribute both to whichever source sorted first.
    #[test]
    fn one_manager_delivered_by_two_sources_stays_two_rows() {
        let mut remote = recorded("package", "brew/fd");
        remote.resource.source = "acme".to_string();
        let rows = managed_resource_rows(
            &[recorded("package", "brew/bat"), remote],
            &[],
            &ManagedResourceDetail::default(),
        );
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0][2], "brew: bat");
        assert_eq!(rows[0][4], "local");
        assert_eq!(rows[1][2], "brew: fd");
        assert_eq!(rows[1][4], "acme");
    }

    /// A run that resolved no profile names one nowhere: the header leaves its
    /// `Profile` row out and the Owner column says `-` rather than inventing a
    /// token for a profile nothing has.
    ///
    /// The row also sorts BELOW every named owner — a module row included —
    /// because a row nothing can attribute belongs under the rows that can be.
    #[test]
    fn a_row_no_profile_can_be_named_for_reads_a_dash_and_sorts_last() {
        let rows = managed_resource_rows(
            &[
                recorded_under(None, "package", "brew/bat"),
                recorded_under(None, "module", "nvim:files:2"),
                recorded_under(None, "env", "~/.cfgd.env"),
            ],
            &[],
            &ManagedResourceDetail::default(),
        );
        let owners: Vec<&str> = rows.iter().map(|r| r[1].as_str()).collect();
        assert_eq!(
            owners,
            ["cfgd:env", "module:nvim", cfgd_core::ABSENT],
            "{rows:?}"
        );
    }

    /// A legacy comma-joined package row answers with the module that declares
    /// one of its names FIRST, whatever order the names sit in the id.
    ///
    /// `package_drift_resource_id` mints exactly one package per row, so only a
    /// row written by an older cfgd carries several. The owner lookup is a map
    /// now rather than a scan over the modules, and a map answers by the key it
    /// is asked for: asking name by name would let the id's own ordering pick
    /// the owner, so the module INDEX rides along and the earliest wins.
    #[test]
    fn a_legacy_multi_name_package_row_answers_with_the_first_module_that_declares_one() {
        let first = ModuleStatusEntry {
            name: "alpha".to_string(),
            declared: ModuleDeclared {
                package_managers: declared_managers(&[("a", "brew")]),
                ..ModuleDeclared::default()
            },
            ..nvim_entry(ModuleDeclared::default())
        };
        let second = ModuleStatusEntry {
            name: "beta".to_string(),
            declared: ModuleDeclared {
                package_managers: declared_managers(&[("b", "brew")]),
                ..ModuleDeclared::default()
            },
            ..nvim_entry(ModuleDeclared::default())
        };
        let mut output = empty_output();
        output.modules = vec![first, second];
        let owners = PackageOwners::of(&output);

        // `b` leads the id, `a` is declared by the earlier module.
        let owner = package_owner("brew:b,a", &owners, None);
        assert_eq!(
            owner.map(|o| o.token()).as_deref(),
            Some("module:alpha"),
            "the earliest-declared module owns the row"
        );
        assert_eq!(
            package_owner("brew:a,b", &owners, None).map(|o| o.token()),
            package_owner("brew:b,a", &owners, None).map(|o| o.token()),
            "the id's name order does not decide the owner"
        );
    }

    /// A module row's id carries the owner and the surface; the detail the
    /// reader wants (where files land, which manager installs) lives in the
    /// resolution beside it.
    #[test]
    fn a_module_row_names_its_owner_and_reads_its_detail_from_the_resolution() {
        let declared = ModuleDeclared {
            file_root: Some("/home/u/.config/nvim".to_string()),
            package_managers: declared_managers(&[("git", "apt"), ("gcc", "apt")]),
            scripts: 9,
        };
        let entries = [nvim_entry(declared)];
        let rows = managed_resource_rows(
            &filled(
                vec![
                    recorded("module", "nvim:files:6"),
                    recorded("module", "nvim:packages:git,gcc"),
                ],
                &entries,
            ),
            &entries,
            &ManagedResourceDetail::default(),
        );
        let resources: Vec<&str> = rows.iter().map(|r| r[2].as_str()).collect();
        assert!(rows.iter().all(|r| r[1] == "module:nvim"), "{rows:?}");
        assert_eq!(
            resources,
            vec!["/home/u/.config/nvim (6 files)", "apt: gcc, git"]
        );
    }

    /// The manager prefix is recovered from the resolution, so a row whose
    /// names do not all agree on one manager names none — better silent than
    /// claiming a manager that installs only part of its own list.
    #[test]
    fn a_package_row_names_a_manager_only_when_every_name_agrees() {
        let split = ModuleDeclared {
            package_managers: declared_managers(&[("git", "apt"), ("neovim", "brew")]),
            ..ModuleDeclared::default()
        };
        let entries = [nvim_entry(split)];
        let rows = managed_resource_rows(
            &filled(
                vec![recorded("module", "nvim:packages:neovim,git")],
                &entries,
            ),
            &entries,
            &ManagedResourceDetail::default(),
        );
        assert_eq!(rows[0][2], "git, neovim");
    }

    /// Every package row spells the manager the plan resolved, whichever
    /// spelling of its names the recorded id happens to hold.
    ///
    /// Resolution knows one package under two names — the canonical one the
    /// module wrote and the one its manager installs (`gcc` is apt's
    /// `build-essential`) — so the map [`ModuleDeclared::of`] builds is keyed
    /// under both. It was keyed under the resolved name alone, and a row
    /// recorded under canonical names then found nothing and rendered a bare
    /// list beside rows spelled `apt:`, `brew:`, `npm:`. A name the module no
    /// longer declares is skipped rather than vetoing the row.
    #[test]
    fn a_package_row_names_the_manager_the_plan_resolved_under_either_spelling() {
        let declared_package =
            |canonical: &str, resolved: &str| cfgd_core::modules::ResolvedPackage {
                canonical_name: canonical.to_string(),
                resolved_name: resolved.to_string(),
                manager: "apt".to_string(),
                manager_declared: false,
                version: None,
                script: None,
                creates: None,
                only_if: None,
                unless: None,
                min_version: None,
            };
        let module = cfgd_core::modules::ResolvedModule {
            name: "nvim".to_string(),
            packages: vec![
                declared_package("gcc", "build-essential"),
                declared_package("pip", "python3-pip"),
                declared_package("curl", "curl"),
            ],
            files: vec![],
            ..cfgd_core::test_helpers::make_resolved_module("nvim")
        };
        let declared = ModuleDeclared::of(&module);
        // Every name in these two rows resolves under a spelling of its own, so
        // neither row has a name whose canonical and resolved spellings match
        // and could carry the prefix for its row-mates: keyed by the resolved
        // name alone, the canonical row finds nothing and renders bare.
        for recorded_names in ["gcc,pip", "build-essential,python3-pip"] {
            assert_eq!(
                row_manager(&module_package_names(recorded_names), Some(&declared)),
                Some("apt"),
                "the row resolves the manager for `{recorded_names}`"
            );
        }
        assert_eq!(
            row_manager(&module_package_names("curl,ghost"), Some(&declared)),
            Some("apt"),
            "a name the module no longer declares does not veto the manager"
        );
    }

    /// A module the current config no longer resolves still has recorded rows.
    /// Each keeps whatever the id itself carries and says nothing it cannot
    /// know.
    #[test]
    fn an_unresolvable_module_keeps_the_facts_its_own_id_carries() {
        let rows = managed_resource_rows(
            &[
                recorded("module", "gone:files:4"),
                recorded("module", "gone:packages:zsh"),
                recorded("module", "gone:script"),
            ],
            &[],
            &ManagedResourceDetail::default(),
        );
        let resources: Vec<&str> = rows.iter().map(|r| r[2].as_str()).collect();
        assert_eq!(resources, vec!["4 files", "zsh"]);
    }

    /// The live-session row names the RESOURCE cfgd manages, not the act it
    /// performed on it — every other row in the table is a noun — and when the
    /// host has no session manager the row says so, from the same probe the
    /// apply resolves the action with. A bare `refresh` left the reader with a
    /// verb and no way to tell whether anything is being managed at all.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    #[serial_test::serial]
    fn the_session_env_row_names_the_resource_and_says_when_none_can_be_reached() {
        let session_cell = || {
            let rows = managed_resource_rows(
                &[recorded("env", cfgd_core::state::ENV_SESSION_RESOURCE_ID)],
                &[],
                &ManagedResourceDetail::default(),
            );
            rows[0][2].clone()
        };

        let _missing = cfgd_core::test_helpers::EnvVarGuard::set(
            cfgd_core::SYSTEMCTL_BIN_ENV,
            "/no/such/systemctl",
        );
        assert_eq!(
            session_cell(),
            format!("live session — {}", cfgd_core::NO_SESSION_MANAGER),
            "with nothing to publish to, the row says so"
        );

        let present = std::env::current_exe().expect("the test binary is a real file");
        let _available = cfgd_core::test_helpers::EnvVarGuard::set(
            cfgd_core::SYSTEMCTL_BIN_ENV,
            &present.to_string_lossy(),
        );
        assert_eq!(
            session_cell(),
            "live session",
            "a reachable session manager needs no qualifier"
        );
    }

    /// A recorded type is a state-matching token; the Type column names the
    /// surface in the same words a module row's own id spells them, so one
    /// table never calls one thing two names depending on who declared it.
    ///
    /// A profile's inline script is recorded under its own type and reaches no
    /// column at all: it was declared and then run, and nothing checks one
    /// afterwards, so the table states no fact about it.
    #[test]
    fn the_type_column_names_the_surface_not_the_recorded_token() {
        let rows = managed_resource_rows(
            &[
                recorded("file", "/home/u/.bashrc"),
                recorded("env", "/home/u/.cfgd.env"),
                recorded("Running script", "echo hi"),
            ],
            &[],
            &ManagedResourceDetail::default(),
        );
        // Owner order, so the surfaces are named in the order the tree
        // renders them: the profile's managed file, then cfgd's own env file.
        // The script the profile ran renders no row.
        let types: Vec<&str> = rows.iter().map(|r| r[0].as_str()).collect();
        assert_eq!(types, vec!["file", "env"]);
        // The env file is cfgd's own and the managed file is the profile's,
        // and each row says which.
        let owners: Vec<&str> = rows.iter().map(|r| r[1].as_str()).collect();
        assert_eq!(owners, vec!["profile:base", "cfgd:env"]);
    }

    /// Every kind the Type column can print, in the singular — `kubectl get`'s
    /// shape, where the column names WHAT a row is and the row beside it
    /// carries how many.
    ///
    /// The population is both producers: every `resource_type`
    /// `action_resource_info` records and the two surfaces a module row's own
    /// id spells, less the script rows [`records_a_script`] keeps out of the
    /// table altogether. A new kind reaching this column without an arm
    /// renders whatever its producer spelled, so it is listed here or it is
    /// not covered.
    #[test]
    fn every_kind_the_type_column_prints_is_singular() {
        const RECORDED_KINDS: &[&str] = &[
            "file",
            "package",
            "secret",
            "system",
            "module",
            "env",
            "env-rc",
            "env-session",
            "manager",
        ];
        const MODULE_SURFACES: &[&str] = &["files", "packages"];

        for kind in RECORDED_KINDS.iter().chain(MODULE_SURFACES) {
            let word = display_type(kind);
            assert!(
                !word.ends_with('s') || word.ends_with("ss"),
                "{kind:?} prints as the plural {word:?}"
            );
            assert!(
                !word.contains(' '),
                "{kind:?} prints as a phrase, not a kind: {word:?}"
            );
        }
        // The two spellings of one surface collapse onto one word, which is the
        // whole point: a `files` module row and a `file` profile row are the
        // same kind of thing.
        assert_eq!(display_type("files"), display_type("file"));
        assert_eq!(display_type("packages"), display_type("package"));
        // The three env surfaces are three kinds, not one: the table says
        // which of them a row is, so no two of them fold onto one word.
        assert_eq!(display_type("env"), "env");
        assert_eq!(display_type("env-rc"), "rc");
        assert_eq!(display_type("env-session"), "session");
    }

    /// No table wording a kind names a script, because no row reaches one.
    ///
    /// The population above says what the Type column prints; this says what
    /// it must not. `script` and `Running script` are `resource_type` values an
    /// apply still records, so the exclusion is the only thing keeping them off
    /// the screen: [`records_a_script`] answers for each of them and for a
    /// module's own `<name>:script` row, and neither of the two bodies that
    /// word a kind — the fold `display_type` applies, the lead order
    /// `ordered_kind_counts` counts in — spells either literal. An arm added
    /// there would word a row nothing renders.
    #[test]
    fn no_table_wording_a_kind_names_a_script() {
        for resource_type in ["script", "Running script"] {
            assert!(
                records_a_script(resource_type, "anything"),
                "{resource_type:?} is a recorded row the table states nothing about"
            );
        }
        assert!(
            records_a_script("module", "nvim:script"),
            "a module's own recorded script row is the same class"
        );
        for signature in ["fn display_type(", "fn ordered_kind_counts<"] {
            let body = production_fn_body(signature);
            let literals = string_literals(&body);
            assert!(
                !literals.is_empty(),
                "{signature} no longer spells the kinds it words"
            );
            assert!(
                literals.iter().all(|word| !word.contains("script")),
                "{signature} words a script kind: {literals:?}"
            );
        }
    }

    /// A config dir whose profile resolves to something its DECLARED list does
    /// not say: one module pulled in by a `depends`, and one gated off this
    /// host. It also declares a `spec.backups[]` unit, so the surfaces that
    /// report under this profile include the backup verbs, and subscribes to
    /// one config source, so every header naming what this machine composed
    /// from has a source to name.
    fn setup_env_with_resolved_modules() -> ResolvedModulesEnv {
        let allow_local =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
        let config_dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().join("cfgd.yaml");
        // A profile the source PUBLISHES and this machine subscribes to,
        // declaring nothing of its own: the layer is what the `Sources` row
        // names, and a layer that changed the resolved module set would make
        // this fixture unable to say which surface disagreed about which fact.
        let remote = cfgd_core::test_helpers::BareGitRepo::builder()
            .commit(
                "team source",
                &[
                    (
                        "cfgd-source.yaml",
                        "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: team\nspec:\n  provides:\n    profiles:\n      - shared\n",
                    ),
                    (
                        "profiles/shared.yaml",
                        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: shared\nspec: {}\n",
                    ),
                ],
            )
            .build();
        std::fs::write(
            &config_path,
            format!(
                "{CONFIG_YAML}  sources:\n    - name: team\n      origin:\n        type: Git\n        url: {}\n        branch: {}\n      subscription:\n        profile: shared\n",
                remote.url(),
                remote.head_branch(),
            ),
        )
        .unwrap();
        let profiles_dir = config_dir.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        let backup_source = config_dir.path().join("data").join("notes.txt");
        std::fs::create_dir_all(backup_source.parent().unwrap()).unwrap();
        std::fs::write(&backup_source, "hello backup").unwrap();
        std::fs::write(
            profiles_dir.join("default.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules:\n    - editor\n    - off-host\n  backups:\n    - name: docs\n      source: {}\n      retention: 3\n",
                cfgd_core::to_posix_string(&backup_source)
            ),
        )
        .unwrap();
        let module = |name: &str, body: &str| {
            let dir = config_dir.path().join("modules").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("module.yaml"),
                format!(
                    "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {name}\nspec:\n{body}"
                ),
            )
            .unwrap();
        };
        module("core", "  packages: []\n");
        module("editor", "  depends:\n    - core\n  packages: []\n");
        // The tag this host is not, so the gate fires wherever the suite runs.
        let elsewhere = if cfg!(windows) { "linux" } else { "windows" };
        module(
            "off-host",
            &format!("  platforms:\n    - {elsewhere}\n  packages: []\n"),
        );
        ResolvedModulesEnv {
            config_path,
            _config_dir: config_dir,
            state_dir,
            _remote: remote,
            _allow_local: allow_local,
        }
    }

    /// What [`setup_env_with_resolved_modules`] hands back. A struct rather
    /// than a tuple because the source's bare repository and the local-origin
    /// allowance have to outlive the surfaces being driven, and a `_`-prefixed
    /// tuple slot at a call site is one rename away from being dropped early.
    struct ResolvedModulesEnv {
        config_path: std::path::PathBuf,
        _config_dir: tempfile::TempDir,
        state_dir: tempfile::TempDir,
        _remote: cfgd_core::test_helpers::BareGitRepo,
        _allow_local: cfgd_core::test_helpers::EnvVarGuard,
    }

    /// The header block's rows in the ONE ruled order, ASSERTING as it reads
    /// that each sits where the reader is scanning: in the order `Config`,
    /// `Sources`, `Profile`, `Modules`, and all in one key column.
    ///
    /// A surface that emits a row outside its header block renders it at a
    /// different indent — which is what `sync` did with `Modules`, printing it
    /// at column 0 beside a `Profile` two spaces in — and no comparison of the
    /// words alone can see that. A surface that orders the block its own way
    /// is invisible to a per-row comparison for the same reason. The interior
    /// run of each row collapses: the key column is padded to the widest key
    /// of each surface's own row set, a layout fact rather than a
    /// disagreement about what the machine is configured from.
    ///
    /// A row a surface legitimately has no fact for is absent, not empty, so
    /// the returned rows are only the ones it rendered.
    fn rendered_header_rows(out: &str) -> Vec<String> {
        const KEYS: [&str; 4] = ["Config", "Sources", "Profile", "Modules"];
        // A `Sources` SECTION heading and a `Config` block heading wear the
        // same word with no value beside them, so a row is recognised by the
        // key being followed by its value.
        let row_of = |key: &str| {
            out.lines().enumerate().find(|(_, l)| {
                let code = l.trim_start();
                code.strip_prefix(key)
                    .is_some_and(|rest| rest.starts_with(' ') && !rest.trim().is_empty())
            })
        };
        let found: Vec<(usize, usize, String)> = KEYS
            .iter()
            .filter_map(|key| row_of(key))
            .map(|(n, line)| {
                (
                    n,
                    line.len() - line.trim_start().len(),
                    line.split_whitespace().collect::<Vec<_>>().join(" "),
                )
            })
            .collect();
        assert!(!found.is_empty(), "no header row rendered at all:\n{out}");
        for pair in found.windows(2) {
            assert!(
                pair[0].0 < pair[1].0,
                "the header block reads {:?} before {:?}, and the ruled order is \
                 Config, Sources, Profile, Modules:\n{out}",
                pair[1].2,
                pair[0].2
            );
            assert_eq!(
                pair[0].1, pair[1].1,
                "{:?} left the header's key column:\n{out}",
                pair[1].2
            );
        }
        found.into_iter().map(|(_, _, row)| row).collect()
    }

    // A daemon is reached over a Unix socket here; on Windows it is a pipe.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn status_shows_why_the_daemon_on_this_config_skips_its_reconcile() {
        use std::io::{Read, Write};
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let env = setup_env_with_resolved_modules();
        let mut cli = test_cli_for(env.config_path.clone(), env.state_dir.path());
        cli.cache_dir = Some(env.state_dir.path().to_path_buf());

        let status_beside = |daemon_config: &Path| {
            let socket = tmp_home.path().join("d.sock");
            let _ = std::fs::remove_file(&socket);
            let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
            let body = serde_json::json!({
                "running": true, "pid": 1, "uptimeSecs": 1, "driftCount": 0, "sources": [],
                "configPath": daemon_config,
                "lastError": { "message": "config load failed: bad line", "since": "2026-05-14T10:00:00Z" },
            })
            .to_string();
            // thread-env-ok: a fake daemon on a socket already bound resolves no directory
            let daemon = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                stream.shutdown(std::net::Shutdown::Write).unwrap();
                let _ = stream.read_to_end(&mut Vec::new());
            });
            let _path = cfgd_core::with_test_dir_env(
                cfgd_core::CFGD_DAEMON_IPC_PATH_ENV,
                Some(socket.to_str().unwrap()),
            );
            let (printer, cap) = cfgd_core::output::Printer::for_test_doc();
            crate::cli::RunContext::for_test(&cli, &printer, |run| {
                cmd_status(run, None, StatusRun::default())
            })
            .unwrap();
            // Reaches the socket when the report asked nothing, so a failure
            // is an assertion and the thread always ends.
            let _ = std::os::unix::net::UnixStream::connect(&socket);
            daemon.join().unwrap();
            (cap.human(), cap.json().unwrap())
        };

        let (human, json) = status_beside(&env.config_path);
        assert!(
            human.contains("Daemon is skipping its reconcile")
                && human.contains("config load failed: bad line"),
            "{human}"
        );
        assert_eq!(
            json["daemonError"]["message"], "config load failed: bad line",
            "{json}"
        );

        let (human, json) = status_beside(&tmp_home.path().join("other.yaml"));
        assert!(!human.contains("skipping its reconcile"), "{human}");
        assert_eq!(json.get("daemonError"), None, "{json}");
    }

    /// The dashboard opens on the same `Modules` row `cfgd diff` does — two
    /// surfaces, two independent resolutions of one profile.
    ///
    /// A `cfgd status` naming a profile and nothing it resolved to, two
    /// commands above an apply header that named `nvim`, is one machine with
    /// two headers, only one of which said what was on it. The
    /// fixture is what makes the two capable of DISAGREEING: `editor` pulls
    /// `core` in through `depends`, so the resolved set differs from the
    /// declared list in membership and in order, and `off-host` is gated off
    /// this host, so a surface passing no skips would list it as an ordinary
    /// member.
    #[test]
    #[serial_test::serial]
    fn status_header_names_the_profiles_modules_like_the_apply_header() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let env = setup_env_with_resolved_modules();
        let mut cli = test_cli_for(env.config_path.clone(), env.state_dir.path());
        cli.cache_dir = Some(env.state_dir.path().to_path_buf());

        let (printer, buf) = test_printers();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(run, None, StatusRun::default())
        })
        .unwrap();
        drop(printer);
        let dashboard = cfgd_core::test_helpers::captured_text(&buf);

        let (printer, buf) = test_printers();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            crate::cli::diff::cmd_diff(run, None, false)
        })
        .unwrap();
        drop(printer);
        let diff = cfgd_core::test_helpers::captured_text(&buf);

        // `core` is `editor`'s dependency, so it is the row's ANNOTATION, not
        // one of its names — the `Profile` row's own `inherits:` shape.
        let expected = "Modules editor (depends: core; off-host skipped: platform not matched \
                        (requires: windows))";
        let expected = if cfg!(windows) {
            expected.replace("windows", "linux")
        } else {
            expected.to_string()
        };
        assert_eq!(
            rendered_header_rows(&dashboard),
            rendered_header_rows(&diff),
            "two surfaces reporting on one profile must name its modules \
             identically:\n{dashboard}\n---\n{diff}"
        );
        assert!(
            rendered_header_rows(&dashboard).contains(&expected),
            "the dashboard names the resolved set and its gate:\n{dashboard}"
        );
        drop(env);
    }

    /// The gated module reaches `-o json` carrying the reason the human
    /// `Modules` row prints in its skipped annotation.
    ///
    /// Without it a module this host resolves to nothing arrived as an
    /// ordinary entry reading `not applied`, and a consumer could not tell it
    /// apart from one that simply has not been applied yet.
    #[test]
    #[serial_test::serial]
    fn status_json_carries_the_skip_reason_its_modules_row_prints() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let env = setup_env_with_resolved_modules();
        let mut cli = test_cli_for(env.config_path.clone(), env.state_dir.path());
        cli.cache_dir = Some(env.state_dir.path().to_path_buf());

        let (printer, buf) = test_printers_json();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(run, None, StatusRun::default())
        })
        .unwrap();
        drop(printer);
        let payload: serde_json::Value =
            serde_json::from_str(&cfgd_core::test_helpers::captured_text(&buf))
                .expect("status emits a payload");

        let modules = payload["modules"].as_array().expect("modules array");
        let entry = |name: &str| {
            modules
                .iter()
                .find(|m| m["name"] == name)
                .unwrap_or_else(|| panic!("no {name} entry in {payload}"))
        };
        let elsewhere = if cfg!(windows) { "linux" } else { "windows" };
        assert_eq!(
            entry("off-host")["platformSkipReason"],
            serde_json::json!(format!("platform not matched (requires: {elsewhere})")),
        );
        assert_eq!(
            entry("editor").get("platformSkipReason"),
            None,
            "a module that applies here carries no skip reason"
        );
        drop(env);
    }

    /// Every surface reporting on a resolved configuration opens on one
    /// identical header block, in the one ruled order.
    ///
    /// The class, not the pair: `status`, `diff`, `sync`, `daemon status`, the
    /// two plan-running verbs and the three backup verbs each reach their own
    /// resolution, and three of them once named the profile's DECLARED list —
    /// so a profile of one module that `depends` on another read `editor` on
    /// three surfaces and `core, editor` on two. `Sources` was further gone
    /// still: a run header was the only surface in the CLI that named the
    /// sources at all, and it named them UNDER the profile they had composed.
    ///
    /// A verb that resolves no profile of its own has nothing to agree about
    /// and is not in the equality class, but the ruled ORDER binds it like
    /// every other surface — so `module create --apply` is read through the
    /// same reader, which asserts it.
    #[test]
    #[serial_test::serial]
    fn every_surface_reporting_a_resolved_profile_names_the_same_header() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let env = setup_env_with_resolved_modules();
        let mut cli = test_cli_for(env.config_path.clone(), env.state_dir.path());
        cli.cache_dir = Some(env.state_dir.path().to_path_buf());

        let render = |run: &dyn Fn(&Printer)| {
            let (printer, buf) = test_printers();
            run(&printer);
            drop(printer);
            rendered_header_rows(&cfgd_core::test_helpers::captured_text(&buf))
        };

        // Read COLD, before anything has fetched the subscribed checkout: read
        // paths compose cache-only, so a header derived from the composition
        // would drop its `Sources` row here and the key would be answering
        // "has this machine synced yet" rather than what the config declares.
        let cold = render(&|p| {
            crate::cli::RunContext::for_test(&cli, p, |run| {
                cmd_status(run, None, StatusRun::default())
            })
            .unwrap()
        });
        assert_eq!(
            cold.len(),
            4,
            "a cold cache changes nothing about the header: {cold:?}"
        );

        let status = render(&|p| {
            crate::cli::RunContext::for_test(&cli, p, |run| {
                cmd_status(run, None, StatusRun::default())
            })
            .unwrap()
        });
        let diff = render(&|p| {
            crate::cli::RunContext::for_test(&cli, p, |run| {
                crate::cli::diff::cmd_diff(run, None, false)
            })
            .unwrap()
        });
        let sync = render(&|p| {
            crate::cli::RunContext::for_test(&cli, p, crate::cli::sync::cmd_sync).unwrap()
        });
        // The two verbs that build a `Plan`: their header reads its module
        // gating off the plan's own `Skip` actions rather than off the
        // resolution, which is the one branch that can disagree with the five
        // surfaces above without any of them being wrong about the machine.
        let plan = render(&|p| {
            crate::cli::RunContext::for_test(&cli, p, |run| {
                crate::cli::plan::cmd_plan(run, &header_plan_args())
            })
            .unwrap();
        });
        let apply = render(&|p| {
            crate::cli::RunContext::for_test(&cli, p, |run| {
                crate::cli::apply::run_apply(run, &header_apply_args())
            })
            .unwrap();
        });
        // `spec.backups[]` is profile-declared, so a backup run reports under a
        // resolved profile exactly as an apply does.
        let backup = render(&|p| {
            crate::cli::RunContext::for_test(&cli, p, |run| {
                crate::cli::backup::run_backup_run(run, Some("docs"))
            })
            .unwrap();
        });
        // The two verbs that put data back report under the same profile, off
        // the same resolution — and a restore is what leaves the safety copy a
        // rollback puts back, so the legs run in that order.
        let restore = render(&|p| {
            crate::cli::RunContext::for_test(&cli, p, |run| {
                crate::cli::backup::run_backup_restore(
                    run,
                    &crate::cli::backup::RestoreArgs {
                        name: "docs",
                        at: None,
                        to: None,
                        yes: true,
                    },
                )
            })
            .unwrap();
        });
        let rollback = render(&|p| {
            crate::cli::RunContext::for_test(&cli, p, |run| {
                crate::cli::backup::run_backup_rollback(run, "docs", true)
            })
            .unwrap();
        });

        // The daemon's reader is another process: it renders the modules the
        // reconcile tick put on the wire and the sources its own config
        // declares, holding no composition of its own.
        let (probe, _) = test_printers();
        let startup = crate::cli::startup::StartupDocument::load(&cli.config);
        let ctx = crate::cli::RunContext::new(&cli, &probe, &startup);
        let (cfg, profile_name, local_resolved) = ctx.config_and_profile().unwrap();
        let declared = cfgd_core::reconciler::ComposedSource::from_declared(&cfg.spec.sources);
        let profile_name = profile_name.to_string();
        let desired = crate::cli::helpers::resolve_desired_state(
            &ctx,
            cfg,
            local_resolved,
            &[],
            false,
            &probe,
            false,
            cfgd_core::composition::ConstraintMode::Report,
            &cfgd_core::modules::refuse_floor_bootstrap,
        )
        .unwrap();
        let mut response = crate::cli::daemon::placeholder_status();
        response.running = true;
        response.config_path = Some(cli.config.display().to_string());
        response.profile = Some(profile_name);
        response.modules = cfgd_core::output::HeaderModule::of_resolved(&desired.modules);
        let daemon = render(&|p| {
            p.emit(crate::cli::daemon::build_daemon_status_doc(
                Some(&response),
                &declared,
                &[],
                "2026-05-12T14:30:25Z",
                p.arrow(),
            ))
        });

        assert_eq!(
            status.len(),
            4,
            "the fixture declares a source, a profile and its modules, so every \
             row of the block is fillable: {status:?}"
        );
        for (surface, rows) in [
            ("diff", &diff),
            ("sync", &sync),
            ("plan", &plan),
            ("apply", &apply),
            ("daemon status", &daemon),
            ("backup run", &backup),
            ("backup restore", &restore),
            ("backup rollback", &rollback),
        ] {
            assert_eq!(
                &status, rows,
                "`cfgd {surface}` opens on a different header block from `cfgd status`"
            );
        }

        // The runs that resolve NO profile: not in the equality class, since
        // each names its own module set, but the config each of them read
        // declares the same subscriptions — where a run's configuration comes
        // from is a fact about the config, not about a profile having
        // resolved. Read through the same reader, which fails on a block out
        // of the ruled order or out of the key column.
        let sources_row = status
            .iter()
            .find(|row| row.starts_with("Sources "))
            .expect("the fixture declares a source")
            .clone();
        let config_row = format!("Config {}", cfgd_core::to_posix_string(&cli.config));
        let created = render(&|p| {
            crate::cli::RunContext::for_test(&cli, p, |run| {
                crate::cli::module::cmd_module_create(run, &header_module_create_args())
            })
            .unwrap();
        });
        let diff_isolate = render(&|p| {
            crate::cli::RunContext::for_test(&cli, p, |run| {
                crate::cli::diff::cmd_diff(run, Some("editor"), false)
            })
            .unwrap()
        });
        let apply_isolate = render(&|p| {
            let mut args = header_apply_args();
            args.module = vec!["editor".to_string()];
            crate::cli::RunContext::for_test(&cli, p, |run| {
                crate::cli::apply::run_apply(run, &args)
            })
            .unwrap();
        });
        for (surface, rows, module) in [
            // A run the invocation named states only what its invocation did
            // not: `scratch` was just created by name and depends on
            // nothing, so its row says nothing.
            ("module create --apply", &created, None),
            // Every isolate surface renders the SAME delta-only row: what the
            // resolution ADDED, in the `Profile` row's own annotated shape,
            // and nothing when it added nothing.
            (
                "diff --module",
                &diff_isolate,
                Some("editor (depends: core)"),
            ),
            (
                "apply --module",
                &apply_isolate,
                Some("editor (depends: core)"),
            ),
        ] {
            let mut expected = vec![config_row.clone(), sources_row.clone()];
            expected.extend(module.map(|m| format!("Modules {m}")));
            assert_eq!(
                rows, &expected,
                "`cfgd {surface}` names its config, the subscriptions that config \
                 declares and whatever its invocation did not already state, and no \
                 `Profile` row — it resolves none: {rows:?}"
            );
        }

        drop(env);
    }

    /// A profile a `spec.hostProfiles` entry chose is named the same way on
    /// every surface that reports on a run under it: the `Profile` row carries
    /// the entry, through the one header builder, the daemon's reader included.
    #[test]
    #[serial_test::serial]
    fn every_surface_names_the_host_profiles_entry_that_chose_the_profile() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let env = setup_env_with_resolved_modules();
        let mut doc = std::fs::read_to_string(&env.config_path).unwrap();
        doc.push_str("  hostProfiles:\n    laptop: default\n");
        std::fs::write(&env.config_path, doc).unwrap();
        cfgd_core::state::StateStore::open_in_dir(env.state_dir.path())
            .unwrap()
            .set_host_binding(&env.config_path, Some("laptop"), None)
            .unwrap();
        let mut cli = test_cli_for(env.config_path.clone(), env.state_dir.path());
        cli.cache_dir = Some(env.state_dir.path().to_path_buf());

        let profile_row = |run: &dyn Fn(&Printer)| {
            let (printer, buf) = test_printers();
            run(&printer);
            drop(printer);
            rendered_header_rows(&cfgd_core::test_helpers::captured_text(&buf))
                .into_iter()
                .find(|row| row.starts_with("Profile "))
                .expect("the run names its profile")
        };
        let want = "Profile default (hostProfiles: laptop)";
        type Surface<'a> = (&'a str, &'a dyn Fn(&Printer));
        let surfaces: [Surface<'_>; 5] = [
            ("status", &|p| {
                crate::cli::RunContext::for_test(&cli, p, |run| {
                    cmd_status(run, None, StatusRun::default())
                })
                .unwrap()
            }),
            ("diff", &|p| {
                crate::cli::RunContext::for_test(&cli, p, |run| {
                    crate::cli::diff::cmd_diff(run, None, false)
                })
                .unwrap()
            }),
            ("sync", &|p| {
                crate::cli::RunContext::for_test(&cli, p, crate::cli::sync::cmd_sync).unwrap()
            }),
            ("plan", &|p| {
                crate::cli::RunContext::for_test(&cli, p, |run| {
                    crate::cli::plan::cmd_plan(run, &header_plan_args())
                })
                .unwrap();
            }),
            ("apply", &|p| {
                crate::cli::RunContext::for_test(&cli, p, |run| {
                    crate::cli::apply::run_apply(run, &header_apply_args())
                })
                .unwrap();
            }),
        ];
        for (surface, run) in surfaces {
            assert_eq!(profile_row(run), want, "`cfgd {surface}`");
        }

        let mut response = crate::cli::daemon::placeholder_status();
        response.running = true;
        response.profile = Some("default".into());
        response.profile_reason = Some("hostProfiles:laptop".into());
        let daemon = profile_row(&|p| {
            p.emit(crate::cli::daemon::build_daemon_status_doc(
                Some(&response),
                &[],
                &[],
                "2026-05-12T14:30:25Z",
                p.arrow(),
            ))
        });
        assert_eq!(daemon, want, "`cfgd daemon status`");

        // `-o json` carries the same fact as the reason token beside the
        // profile name.
        let mut json_cli = test_cli_for(env.config_path.clone(), env.state_dir.path());
        json_cli.cache_dir = Some(env.state_dir.path().to_path_buf());
        json_cli.output = OutputFormatArg(cfgd_core::output::OutputFormat::Json);
        let (printer, buf) = test_printers_json();
        crate::cli::RunContext::for_test(&json_cli, &printer, |run| {
            cmd_status(run, None, StatusRun::default())
        })
        .unwrap();
        drop(printer);
        let json: serde_json::Value =
            serde_json::from_str(&cfgd_core::test_helpers::captured_text(&buf)).unwrap();
        assert_eq!(json["profile"], "default");
        assert_eq!(json["profileReason"], "hostProfiles:laptop");
        drop(env);
    }

    /// An unfiltered `cfgd plan`, for the header pin above.
    fn header_plan_args() -> crate::cli::PlanArgs {
        crate::cli::PlanArgs {
            from: None,
            phase: None,
            skip: vec![],
            only: vec![],
            module: vec![],
            with_profile: false,
            skip_scripts: false,
            context: "apply".to_string(),
        }
    }

    /// `plan --from <dir>` and `apply --from <dir>` run against the document
    /// that directory holds, in either format: the header names that file and
    /// its profile, and the default config (declaring another profile) is
    /// never read.
    #[test]
    #[serial_test::serial]
    fn a_from_run_on_a_local_directory_reads_the_document_it_holds() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let (_default_dir, state_dir, default_config) = setup_env();
        let from_yaml = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: from\nspec:\n  profile: other\n";
        let from_toml = "apiVersion = \"cfgd.io/v1alpha1\"\nkind = \"Config\"\n\n[metadata]\nname = \"from\"\n\n[spec]\nprofile = \"other\"\n";
        let other_profile = PROFILE_YAML.replace("name: default", "name: other");
        for (name, body) in [("cfgd.yaml", from_yaml), ("cfgd.toml", from_toml)] {
            let from_dir = tempfile::tempdir().unwrap();
            let document = from_dir.path().join(name);
            std::fs::write(&document, body).unwrap();
            std::fs::create_dir_all(from_dir.path().join("profiles")).unwrap();
            std::fs::write(from_dir.path().join("profiles/other.yaml"), &other_profile).unwrap();
            let cli = test_cli_for(default_config.clone(), state_dir.path());
            let from = Some(from_dir.path().display().to_string());
            let plan_args = crate::cli::PlanArgs {
                from: from.clone(),
                ..header_plan_args()
            };
            let apply_args = crate::cli::ApplyArgs {
                from,
                ..header_apply_args()
            };
            let config = cfgd_core::fold_home_in_text(&cfgd_core::to_posix_string(&document));
            for verb in ["plan", "apply"] {
                let (printer, buf) = test_printers();
                if verb == "plan" {
                    crate::cli::RunContext::for_test(&cli, &printer, |run| {
                        crate::cli::plan::cmd_plan(run, &plan_args)
                    })
                    .unwrap();
                } else {
                    crate::cli::RunContext::for_test(&cli, &printer, |run| {
                        crate::cli::apply::run_apply(run, &apply_args)
                    })
                    .unwrap();
                }
                drop(printer);
                let rows = rendered_header_rows(&cfgd_core::test_helpers::captured_text(&buf));
                assert!(
                    rows.iter().any(|row| row == &format!("Config {config}")),
                    "{verb} --from, {name}: the header names the document the directory holds: {rows:?}"
                );
                assert!(
                    rows.iter().any(|row| row == "Profile other"),
                    "{verb} --from, {name}: the run reads that document's profile: {rows:?}"
                );
            }
        }
    }

    /// A preview `cfgd apply`: the same header over the same plan, without the
    /// pin having to converge a machine to read it.
    fn header_apply_args() -> crate::cli::ApplyArgs {
        crate::cli::ApplyArgs {
            plan: None,
            on_conflict: crate::cli::OnConflict::Ask,
            from: None,
            host_profile: None,
            dry_run: true,
            phase: None,
            yes: true,
            skip: vec![],
            only: vec![],
            module: vec![],
            with_profile: false,
            skip_scripts: false,
            context: "apply".to_string(),
            shell: None,
        }
    }

    /// A module with nothing in it, applied: the header is the whole of what
    /// the pin reads.
    fn header_module_create_args() -> crate::cli::ModuleCreateArgs {
        crate::cli::ModuleCreateArgs {
            name: "scratch".to_string(),
            // Answered, because an unanswered one is a prompt and this pin has
            // no terminal to answer it on.
            description: Some("a module with nothing in it".to_string()),
            depends: vec![],
            packages: vec![],
            files: vec![],
            private: false,
            env: vec![],
            aliases: vec![],
            post_apply: vec![],
            sets: vec![],
            apply: true,
            yes: true,
        }
    }

    /// The module health line's units agree with their own counts: a module
    /// with one of each reads `1 package, 1 file`, many stay plural, and a
    /// zero count is dropped rather than reported — a module holding nothing
    /// reads its bare verdict with no parenthetical at all. The scripts the
    /// entries declare are counted by no clause: the table below lists no
    /// script row.
    #[test]
    fn module_status_line_units_agree_with_their_counts() {
        let output = StatusOutput {
            profile: None,
            profile_reason: None,
            last_apply: None,
            drift: Vec::new(),
            sources: Vec::new(),
            pending_decisions: Vec::new(),
            modules: vec![
                ModuleStatusEntry {
                    name: "tmux".to_string(),
                    packages: 1,
                    files: 1,
                    scripts: 1,
                    status: "installed".to_string(),
                    platform_skip_reason: None,
                    declared: ModuleDeclared::default(),
                },
                ModuleStatusEntry {
                    name: "nvim".to_string(),
                    packages: 3,
                    files: 12,
                    scripts: 7,
                    status: "installed".to_string(),
                    platform_skip_reason: None,
                    declared: ModuleDeclared::default(),
                },
                ModuleStatusEntry {
                    name: "git".to_string(),
                    packages: 0,
                    files: 0,
                    scripts: 0,
                    status: "installed".to_string(),
                    platform_skip_reason: None,
                    declared: ModuleDeclared::default(),
                },
            ],
            managed_resources: Vec::new(),
            warnings: Vec::new(),
            classification_degraded: false,
            classification_degraded_code: None,
            classification_degraded_reason: None,
            drift_checked_live: false,
            // A scan on record, so the rows carry the verdict whose
            // parenthetical this test is about rather than the bare recorded
            // fact an unchecked host states.
            last_scan_at: Some("2026-05-12T14:00:00Z".to_string()),
            scoped_scans: Default::default(),
            system_errors: Vec::new(),
            standing: Vec::new(),
            daemon_error: None,
        };

        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        printer.emit(build_fleet_status_doc(
            &output,
            &cfgd_core::output::ConfigHeader {
                config_path: Some(std::path::Path::new("/etc/cfgd/cfgd.yaml")),
                sources: &[],
                profile: Some("default"),
                profile_reason: None,
                profile_inherits: &[],
                modules: &[],
                arrow: printer.arrow(),
            },
            &[],
            "2026-05-12T14:30:25Z",
            &Default::default(),
            &Default::default(),
        ));
        drop(printer);
        let out = cfgd_core::test_helpers::captured_text(&buf);

        assert!(
            out.contains("Synced (1 package, 1 file)"),
            "a single package and file must read singular: {out}"
        );
        assert!(
            out.contains("Synced (3 packages, 12 files)"),
            "many must stay plural: {out}"
        );
        assert!(
            !out.contains("script"),
            "a declared script is counted by no health clause: {out}"
        );
        let git_row = out
            .lines()
            .find(|l| l.contains("module:git"))
            .unwrap_or_default();
        assert!(
            git_row.contains("Synced") && !git_row.contains('('),
            "a module holding nothing reads its bare verdict, no `(0 …)` inventory: {git_row}"
        );
    }

    /// When the shown state was last checked rides the Component Health
    /// heading its verdicts sit under, and the report hints at the live check
    /// once that answer is old enough to be misleading. The threshold is the
    /// daemon's default reconcile interval: past it, the dashboard is showing
    /// something a live daemon would never have let get this stale.
    ///
    /// No separate `Last Scan` row: it sat in the header, pages above the
    /// verdicts it qualifies, leaving the reader to carry a timestamp down to
    /// each health row and decide for themselves what those verdicts were
    /// worth. The `-o json` payload keeps `lastScan` either way.
    ///
    /// A run that DID scan says so in the same slot — `(checked live now)` —
    /// which is the branch that keeps `--scan`'s own output from carrying a
    /// hint pointing back at itself.
    #[test]
    fn status_dates_the_drift_verdict_and_hints_when_it_is_stale() {
        fn header(last_scan_at: Option<&str>, checked_live: bool) -> String {
            let output = StatusOutput {
                profile: None,
                profile_reason: None,
                last_apply: None,
                drift: Vec::new(),
                sources: Vec::new(),
                pending_decisions: Vec::new(),
                modules: Vec::new(),
                // One recorded owner, so the Component Health section whose
                // heading carries the freshness annotation renders.
                managed_resources: managed_resource_payload(
                    vec![cfgd_core::state::ManagedResource {
                        resource_type: "file".to_string(),
                        resource_id: "~/.gitconfig".to_string(),
                        source: "local".to_string(),
                        last_hash: Some("hash1".to_string()),
                        last_applied: Some(1_715_680_800),
                        kind: None,
                        manager: None,
                        module: None,
                        holds_secret: Some(false),
                    }],
                    Some("base"),
                ),
                warnings: Vec::new(),
                classification_degraded: false,
                classification_degraded_code: None,
                classification_degraded_reason: None,
                drift_checked_live: checked_live,
                last_scan_at: last_scan_at.map(str::to_string),
                scoped_scans: Default::default(),
                system_errors: Vec::new(),
                standing: Vec::new(),
                daemon_error: None,
            };
            let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
            // Hints are off by default; the drift verdict's hint is asserted.
            let printer = printer.with_hints_enabled(true);
            printer.emit(build_fleet_status_doc(
                &output,
                &cfgd_core::output::ConfigHeader {
                    config_path: Some(std::path::Path::new("/etc/cfgd/cfgd.yaml")),
                    sources: &[],
                    profile: Some("default"),
                    profile_reason: None,
                    profile_inherits: &[],
                    modules: &[],
                    arrow: printer.arrow(),
                },
                &[],
                // Pinned, never the wall clock: the age is a rendered value.
                "2026-05-14T10:05:00Z",
                &Default::default(),
                &Default::default(),
            ));
            drop(printer);
            cfgd_core::test_helpers::captured_text(&buf)
        }

        let hint = "checks the live machine for drift";

        // Exactly at the threshold is not yet stale — `is_stale_since` is
        // "more than", so the boundary belongs to the fresh side and a daemon
        // reconciling on schedule never trips the hint.
        // The date is ON the section heading, not in a header row of its own.
        let heading = |out: &str| {
            out.lines()
                .find(|l| l.contains("Component Health"))
                .unwrap_or_else(|| panic!("no Component Health heading rendered: {out}"))
                .to_string()
        };

        let fresh = header(Some("2026-05-14T10:00:00Z"), false);
        assert!(
            !fresh.contains("Last Scan"),
            "the date rides the heading, it is not a header row: {fresh}"
        );
        assert!(
            heading(&fresh).contains("(checked 5m ago)"),
            "wrong age rendered: {fresh}"
        );
        assert!(!fresh.contains(hint), "a fresh scan must not hint: {fresh}");

        let stale = header(Some("2026-05-14T08:00:00Z"), false);
        assert!(
            heading(&stale).contains("(checked 2h ago)"),
            "wrong age rendered: {stale}"
        );
        assert!(stale.contains(hint), "a stale scan must hint: {stale}");

        let never = header(None, false);
        assert!(
            heading(&never).contains("(drift never checked)"),
            "an unscanned host says so on the heading: {never}"
        );
        assert!(never.contains(hint), "an unscanned host must hint: {never}");

        let scanned = header(Some("2026-05-14T08:00:00Z"), true);
        assert!(
            heading(&scanned).contains("(checked live now)") && !scanned.contains(hint),
            "a run that just scanned says so and never hints at itself: {scanned}"
        );
        assert!(
            !scanned.contains("Last Scan"),
            "no scan row on any branch: {scanned}"
        );
    }

    /// An empty Drift section wears the tick only when a check stands behind
    /// it: this run scanned, or a scan is on record. `never scanned` under a
    /// green `✓` claimed a verdict nothing had produced, while `diff` refuses
    /// exactly that (`Drift undetermined`, no tick) — the two are pinned here
    /// to one role for one fact: neither paints `Ok` over an unverified one.
    ///
    /// The fleet surface has no Drift section, so its half of this rule is
    /// its Component Health ROWS: an owner no check covers states the
    /// record's own fact rather than a verdict, asserted below and walked in
    /// full by `a_component_health_row_earns_synced_only_from_a_check_that_covers_it`.
    /// Its heading annotation is pinned by
    /// `the_fleet_heading_annotation_states_the_checks_freshness` and
    /// `status_dates_the_drift_verdict_and_hints_when_it_is_stale`.
    #[test]
    fn no_recorded_verdict_claims_a_check_that_never_ran() {
        let tick = cfgd_core::output::Theme::default().icon_ok;
        let verdict = |out: &str| {
            out.lines()
                .find(|l| l.contains("No drift"))
                .unwrap_or_else(|| panic!("no drift verdict rendered: {out}"))
                .trim()
                .to_string()
        };

        // The per-module view answers the same three ways: a live scan or a
        // recorded one stands behind its empty section, and nothing else does.
        let module = |last_scan_at: Option<&str>, checked_live: bool| {
            let output = ModuleStatus {
                packages_hash: None,
                files_hash: None,
                commit: None,
                integrity: None,
                name: "nvim".to_string(),
                packages: 0,
                files: 0,
                env: 0,
                aliases: 0,
                scripts: Vec::new(),
                system: Vec::new(),
                depends: Vec::new(),
                declared: Default::default(),
                status: "installed".to_string(),
                last_applied: None,
                scope: None,
                package_state: Vec::new(),
                deployed_files: Vec::new(),
                drift_checked_live: checked_live,
                last_scan_at: last_scan_at.map(str::to_string),
                scoped_scans: Default::default(),
                system_errors: Vec::new(),
                standing: Vec::new(),
                drift: Vec::new(),
            };
            let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
            printer.emit(build_module_status_doc(
                &output,
                ModuleStatusView::Compact,
                "2026-05-14T10:05:00Z",
            ));
            drop(printer);
            verdict(&cfgd_core::test_helpers::captured_text(&buf))
        };
        assert!(
            !module(None, false).starts_with(&tick),
            "an unscanned module wears no tick: {}",
            module(None, false)
        );
        assert!(
            module(Some("2026-05-14T10:00:00Z"), false).starts_with(&tick),
            "a scan on record earns the module tick too: {}",
            module(Some("2026-05-14T10:00:00Z"), false)
        );
        assert!(
            module(None, true).starts_with(&tick),
            "a scanned module earns it: {}",
            module(None, true)
        );

        // The sibling surface, for the same fact: a check that could not run
        // is no verdict either.
        let payload = DiffOutput {
            summary: DiffSummary {
                env_check_failed: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        printer.emit(super::super::diff::build_diff_doc(
            &payload,
            super::super::diff::DiffScope::Machine,
        ));
        drop(printer);
        let diff = cfgd_core::test_helpers::captured_text(&buf);
        let undetermined = diff
            .lines()
            .find(|l| l.contains("Drift undetermined"))
            .unwrap_or_else(|| panic!("diff names the gap: {diff}"))
            .trim();
        assert!(
            !undetermined.starts_with(&tick),
            "diff paints no tick over an unverified fact either: {undetermined}"
        );

        // The fleet surface's half of the same rule, on its ROWS: an owner no
        // check covers states the record's own fact, never a verdict. Its
        // heading already says nothing was checked, and `Synced` beneath that
        // annotation is the contradiction this rule exists to forbid.
        let fleet = StatusOutput {
            profile: None,
            profile_reason: None,
            last_apply: None,
            drift: Vec::new(),
            sources: Vec::new(),
            pending_decisions: Vec::new(),
            modules: vec![ModuleStatusEntry {
                name: "nvim".into(),
                packages: 0,
                files: 1,
                scripts: 0,
                status: cfgd_core::state::MODULE_STATUS_INSTALLED.into(),
                platform_skip_reason: None,
                declared: Default::default(),
            }],
            managed_resources: Vec::new(),
            warnings: Vec::new(),
            classification_degraded: false,
            classification_degraded_code: None,
            classification_degraded_reason: None,
            drift_checked_live: false,
            last_scan_at: None,
            scoped_scans: Default::default(),
            system_errors: Vec::new(),
            standing: Vec::new(),
            daemon_error: None,
        };
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        printer.emit(build_fleet_status_doc(
            &fleet,
            &cfgd_core::output::ConfigHeader {
                config_path: Some(std::path::Path::new("/etc/cfgd/cfgd.yaml")),
                sources: &[],
                profile: Some("default"),
                profile_reason: None,
                profile_inherits: &[],
                modules: &[],
                arrow: printer.arrow(),
            },
            &[],
            "2026-05-14T10:05:00Z",
            &Default::default(),
            &Default::default(),
        ));
        drop(printer);
        let unchecked_fleet = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            !unchecked_fleet.contains("Synced"),
            "an unchecked fleet row claims no verdict: {unchecked_fleet}"
        );
        assert!(
            unchecked_fleet.contains("module:nvim") && unchecked_fleet.contains("— Applied"),
            "it states the record's own fact instead: {unchecked_fleet}"
        );
    }

    /// A module whose own report carries an unresolved erroring check has not
    /// been found clean — the check that would have said so never ran. The
    /// headline is the slot a reader scans first, so it obeys the ranking
    /// `--exit-code` already encodes: unknown outranks known, and `Synced` is
    /// a claim only an answered check can earn.
    #[test]
    fn no_module_headline_claims_synced_over_an_erroring_check() {
        let errored = ModuleStatus {
            packages_hash: None,
            files_hash: None,
            commit: None,
            integrity: None,
            name: "nvim".to_string(),
            packages: 1,
            files: 0,
            env: 0,
            aliases: 0,
            scripts: Vec::new(),
            system: Vec::new(),
            depends: Vec::new(),
            declared: cfgd_core::modules::ModuleSurfaces::default(),
            status: "installed".to_string(),
            last_applied: None,
            scope: None,
            package_state: Vec::new(),
            deployed_files: Vec::new(),
            drift_checked_live: true,
            last_scan_at: None,
            scoped_scans: Default::default(),
            system_errors: vec![super::super::output_types::SystemCheckError {
                key: "brew:neovim".to_string(),
                error: "brew reports neovim at 0.12.5_1".to_string(),
            }],
            standing: Vec::new(),
            drift: Vec::new(),
        };
        let report = |output: &ModuleStatus| {
            let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
            printer.emit(build_module_status_doc(
                output,
                ModuleStatusView::Compact,
                "2026-05-14T10:05:00Z",
            ));
            drop(printer);
            cfgd_core::test_helpers::captured_text(&buf)
        };
        // The `Status: <module>` heading names the report; the row under it
        // is the verdict slot.
        let status_row = |rendered: &str| -> Option<String> {
            rendered
                .lines()
                .map(str::trim)
                .find(|l| l.starts_with("Status") && !l.starts_with("Status:"))
                .map(str::to_string)
        };
        let rendered = report(&errored);
        let headline = status_row(&rendered)
            .unwrap_or_else(|| panic!("the report carries a Status row: {rendered}"));
        assert!(
            !headline.contains("Synced"),
            "a headline never claims a verdict its own erroring check withheld: {headline}"
        );
        assert!(
            headline.contains("Unknown"),
            "the headline states the check could not answer: {headline}"
        );

        // The must-not-regress half: the same module with every check
        // answered still reads its clean verdict.
        let answered = ModuleStatus {
            system_errors: Vec::new(),
            standing: Vec::new(),
            ..errored
        };
        let clean = report(&answered);
        let headline = status_row(&clean)
            .unwrap_or_else(|| panic!("the report carries a Status row: {clean}"));
        assert!(
            headline.contains("Synced"),
            "an answered check still earns the clean verdict: {headline}"
        );
    }

    /// The fleet twin of the headline rule: a Component Health row is the same
    /// verdict slot, one per owner, and an owner holding an unresolved
    /// erroring check has not been found clean either.
    ///
    /// Both owners render from ONE output, so a downgrade that reached the
    /// wrong owner — or every owner — fails here rather than passing two
    /// separate renders. `npm:@scope/pkg` is the key grammar that proves the
    /// attribution is by the producers' grammars: a package name holding a
    /// slash belongs to the module that declared it, never to the env surface.
    #[test]
    fn no_component_health_row_claims_synced_over_its_owners_erroring_check() {
        let module = |name: &str, package: Option<(&str, &str)>| ModuleStatusEntry {
            name: name.to_string(),
            packages: usize::from(package.is_some()),
            files: 0,
            scripts: 0,
            status: "installed".to_string(),
            platform_skip_reason: None,
            declared: ModuleDeclared {
                package_managers: package
                    .map(|(pkg, mgr)| [(pkg.to_string(), [mgr.to_string()].into())].into())
                    .unwrap_or_default(),
                ..Default::default()
            },
        };
        let output = StatusOutput {
            profile: None,
            profile_reason: None,
            last_apply: None,
            drift: Vec::new(),
            sources: Vec::new(),
            pending_decisions: Vec::new(),
            modules: vec![
                module("nvim", Some(("neovim", "brew"))),
                module("zsh", None),
            ],
            managed_resources: Vec::new(),
            warnings: Vec::new(),
            classification_degraded: false,
            classification_degraded_code: None,
            classification_degraded_reason: None,
            drift_checked_live: true,
            last_scan_at: None,
            scoped_scans: Default::default(),
            system_errors: vec![super::super::output_types::SystemCheckError {
                key: "brew:neovim".to_string(),
                error: "brew reports neovim at 0.12.5_1".to_string(),
            }],
            standing: Vec::new(),
            daemon_error: None,
        };
        let health_row = |rendered: &str, owner: &str| -> String {
            rendered
                .lines()
                .find(|l| l.contains(owner))
                .unwrap_or_else(|| panic!("{owner} has a health row: {rendered}"))
                .to_string()
        };
        let rendered = dashboard(&output);
        let nvim = health_row(&rendered, "module:nvim");
        assert!(
            !nvim.contains("Synced"),
            "the owner of an erroring check claims no clean verdict: {nvim}"
        );
        assert!(
            nvim.contains("Unknown"),
            "the row states that the check could not answer: {nvim}"
        );
        // Same render: the ranking is per owner, never a blanket downgrade of
        // the dashboard, and never a downgrade that lands on the wrong row.
        let zsh = health_row(&rendered, "module:zsh");
        assert!(
            zsh.contains("Synced"),
            "an owner the failed check does not name still reads clean: {zsh}"
        );

        // A drift finding UNDER an erroring check: the row states the unknown
        // that outranks it, and the finding it withheld still renders below.
        let drifted = StatusOutput {
            profile: None,
            profile_reason: None,
            drift: vec![cfgd_core::state::DriftEvent {
                id: 1,
                timestamp: "2026-05-14T10:02:00Z".to_string(),
                resource_type: "package".to_string(),
                resource_id: "brew:neovim".to_string(),
                expected: Some("installed".to_string()),
                actual: Some(cfgd_core::Absence::NotInstalled.to_string()),
                resolved_by: None,
                source: LOCAL_LAYER.to_string(),
                want: None,
                have: None,
            }],
            ..output
        };
        let rendered = dashboard(&drifted);
        let nvim = health_row(&rendered, "module:nvim");
        assert!(
            nvim.contains("Unknown"),
            "an unanswered check outranks the drift it withheld: {nvim}"
        );
        assert!(
            rendered.contains(&cfgd_core::Absence::NotInstalled.to_string()),
            "the finding the unknown outranks still renders under it: {rendered}"
        );

        // A package name carrying a slash is the declaring module's, not the
        // env surface's: the substring test that once claimed it downgraded
        // `cfgd:env` and left the real owner reading clean.
        let scoped = StatusOutput {
            profile: None,
            profile_reason: None,
            modules: vec![
                module("node", Some(("@scope/pkg", "npm"))),
                module("zsh", None),
            ],
            system_errors: vec![super::super::output_types::SystemCheckError {
                key: "npm:@scope/pkg".to_string(),
                error: "npm reports a version this manager cannot compare".to_string(),
            }],
            ..drifted
        };
        let rendered = dashboard(&StatusOutput {
            profile: None,
            profile_reason: None,
            drift: Vec::new(),
            ..scoped
        });
        let node = health_row(&rendered, "module:node");
        assert!(
            node.contains("Unknown"),
            "the module declaring the scoped package owns its check error: {node}"
        );
        assert!(
            !rendered.contains("cfgd:env"),
            "no env owner is invented for a package name holding a slash: {rendered}"
        );
    }

    /// The wide view (`-o wide`) has no Drift section, so a scan whose env
    /// probe failed must report the failure on the inventory surface itself:
    /// `status <mod> --scan --show-values --exit-code` exits `Error` on it,
    /// and an exit 1 whose report shows nothing wrong is invisible. The
    /// failed probe also means every Shell verdict is unknown, so the item
    /// rows degrade to `not scanned` instead of claiming a green the scan
    /// never reached.
    #[test]
    fn a_wide_module_view_reports_an_erroring_env_check() {
        let home = tempfile::tempdir().unwrap();
        let env_file = cfgd_core::reconciler::primary_env_file(home.path());
        let env_file_name = env_file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .expect("the primary env file is a file");
        let output = ModuleStatus {
            packages_hash: None,
            files_hash: None,
            commit: None,
            integrity: None,
            name: "nvim".to_string(),
            packages: 0,
            files: 0,
            env: 1,
            aliases: 0,
            scripts: Vec::new(),
            system: Vec::new(),
            depends: Vec::new(),
            declared: cfgd_core::modules::ModuleSurfaces {
                env: vec![cfgd_core::config::EnvVar {
                    name: "EDITOR".to_string(),
                    value: "vim".to_string(),
                    platforms: Vec::new(),
                }],
                ..Default::default()
            },
            status: "installed".to_string(),
            last_applied: None,
            scope: None,
            package_state: Vec::new(),
            deployed_files: Vec::new(),
            drift_checked_live: true,
            last_scan_at: None,
            scoped_scans: Default::default(),
            // Composed the way the producer composes it, off the file this host
            // would actually have probed: the key is classified by whether it
            // is an absolute path, and a POSIX path spelled by hand is not one
            // on Windows, where the rows then kept verdicts no check earned.
            system_errors: vec![super::super::output_types::SystemCheckError {
                key: cfgd_core::to_posix_string(&env_file),
                error: "Is a directory (os error 21)".to_string(),
            }],
            standing: Vec::new(),
            drift: Vec::new(),
        };
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        printer.emit(build_module_status_doc(
            &output,
            // The invocation the wording above describes: `--show-values`,
            // under which a clean row is a kv pair. An errored probe is not a
            // clean row, so the verdict has to survive the flag.
            ModuleStatusView::Inventory {
                masking: crate::cli::EnvValueMasking::revealing(),
            },
            "2026-05-14T10:05:00Z",
        ));
        drop(printer);
        let rendered = cfgd_core::test_helpers::captured_text(&buf);
        let error_line = rendered
            .lines()
            .find(|l| l.contains("error checking drift"))
            .unwrap_or_else(|| panic!("the wide view renders the failed check: {rendered}"));
        assert!(
            error_line.contains(&env_file_name) && error_line.contains("Is a directory"),
            "the row names the probed file and the failure: {error_line}"
        );
        let editor_line = rendered
            .lines()
            .find(|l| l.contains("EDITOR"))
            .unwrap_or_else(|| panic!("the declared env row still lists: {rendered}"));
        assert!(
            editor_line.contains(NOT_SCANNED),
            "an unanswered check leaves no green verdict on the item rows: {editor_line}"
        );
    }

    /// A `minVersion` the scan could not compare is a fact about a PACKAGE.
    /// Judging the Shell rows on it degraded every alias and env var to
    /// `not scanned` over a failure that never looked at them, and rendered the
    /// package's own row among the Shell inventory. The key grammar is read
    /// through the one answerer [`check_error_owner`] asks, so the two surfaces
    /// cannot classify one key two ways.
    #[test]
    fn a_package_floor_check_error_leaves_the_shell_rows_their_verdicts() {
        let output = ModuleStatus {
            packages_hash: None,
            files_hash: None,
            commit: None,
            integrity: None,
            name: "nvim".to_string(),
            packages: 1,
            files: 0,
            env: 1,
            aliases: 1,
            scripts: Vec::new(),
            system: Vec::new(),
            depends: Vec::new(),
            declared: cfgd_core::modules::ModuleSurfaces {
                env: vec![cfgd_core::config::EnvVar {
                    name: "EDITOR".to_string(),
                    value: "vim".to_string(),
                    platforms: Vec::new(),
                }],
                aliases: vec![cfgd_core::config::ShellAlias {
                    name: "gs".to_string(),
                    command: "git status --short".to_string(),
                    platforms: Vec::new(),
                }],
                ..Default::default()
            },
            status: "installed".to_string(),
            last_applied: None,
            scope: None,
            package_state: vec![ModulePackageStatus {
                route: None,
                held: None,
                name: "fd".to_string(),
                manager: Some("npm".to_string()),
                state: ModulePackagePresence::Installed,
            }],
            deployed_files: Vec::new(),
            drift_checked_live: true,
            last_scan_at: None,
            scoped_scans: Default::default(),
            system_errors: vec![super::super::output_types::SystemCheckError {
                key: "npm:fd".to_string(),
                error: "npm ls reported no version".to_string(),
            }],
            standing: Vec::new(),
            drift: Vec::new(),
        };
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        printer.emit(build_module_status_doc(
            &output,
            ModuleStatusView::Inventory {
                masking: crate::cli::EnvValueMasking::revealing(),
            },
            "2026-05-14T10:05:00Z",
        ));
        drop(printer);
        let rendered = cfgd_core::test_helpers::captured_text(&buf);
        let line_of = |needle: &str| {
            rendered
                .lines()
                .position(|l| l.contains(needle))
                .unwrap_or_else(|| panic!("the report holds {needle}: {rendered}"))
        };
        assert!(
            line_of("error checking drift") < line_of("Shell"),
            "the failed floor check renders under Packages, ahead of the Shell \
             section it says nothing about: {rendered}"
        );
        assert!(
            line_of("Packages") < line_of("error checking drift"),
            "the row sits inside the Packages section: {rendered}"
        );
        for item in ["EDITOR", "gs"] {
            let row = rendered
                .lines()
                .find(|l| l.contains(item))
                .unwrap_or_else(|| panic!("the declared {item} row lists: {rendered}"));
            assert!(
                !row.contains(NOT_SCANNED),
                "a package floor nothing could read leaves the Shell verdicts \
                 alone: {row}"
            );
        }
        let editor_row = rendered
            .lines()
            .find(|l| l.contains("EDITOR"))
            .map(|l| l.split_whitespace().collect::<Vec<&str>>())
            .unwrap_or_default();
        assert_eq!(
            editor_row,
            vec!["EDITOR", "vim"],
            "the clean env row is the kv pair `--show-values` asks for: {rendered}"
        );
    }

    /// A package whose delivery is a manager this host already holds states
    /// the version that manager reports and the floor it clears. Its manager
    /// name IS the package name, so the ordinary installed row would read
    /// `cargo — cargo` and say nothing.
    #[test]
    fn a_held_managers_package_row_names_the_version_and_the_floor_it_clears() {
        let output = ModuleStatus {
            packages_hash: None,
            files_hash: None,
            commit: None,
            integrity: None,
            name: "rust".to_string(),
            packages: 1,
            files: 0,
            env: 0,
            aliases: 0,
            scripts: Vec::new(),
            system: Vec::new(),
            depends: Vec::new(),
            declared: cfgd_core::modules::ModuleSurfaces::default(),
            status: "installed".to_string(),
            last_applied: None,
            scope: None,
            package_state: vec![ModulePackageStatus {
                route: None,
                held: Some(HeldFloor {
                    clause: crate::cli::tests::held_manager_clause(
                        crate::cli::tests::floor_met_at("1.90"),
                    ),
                    met: true,
                    version: Some("1.90".to_string()),
                    min_version: "1.85".to_string(),
                }),
                name: "cargo".to_string(),
                manager: Some("cargo".to_string()),
                state: ModulePackagePresence::Installed,
            }],
            deployed_files: Vec::new(),
            drift_checked_live: true,
            last_scan_at: None,
            scoped_scans: Default::default(),
            system_errors: Vec::new(),
            standing: Vec::new(),
            drift: Vec::new(),
        };
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        printer.emit(build_module_status_doc(
            &output,
            ModuleStatusView::Inventory {
                masking: crate::cli::EnvValueMasking::revealing(),
            },
            "2026-05-14T10:05:00Z",
        ));
        drop(printer);
        let rendered = cfgd_core::test_helpers::captured_text(&buf);
        let row = rendered
            .lines()
            .find(|l| l.contains("cargo"))
            .unwrap_or_else(|| panic!("the package has a row: {rendered}"));
        assert_eq!(
            row.trim(),
            "✓ cargo — cargo 1.90 is on this host, at or above the declared minVersion 1.85"
        );
    }

    /// Presence says the manager is here, which stays true below the declared
    /// floor, so the row cannot take its verdict from presence alone: a ✓
    /// beside a sentence saying the copy is too old contradicts itself.
    #[test]
    fn a_held_manager_below_its_floor_does_not_wear_the_installed_check() {
        let output = ModuleStatus {
            packages_hash: None,
            files_hash: None,
            commit: None,
            integrity: None,
            name: "rust".to_string(),
            packages: 1,
            files: 0,
            env: 0,
            aliases: 0,
            scripts: Vec::new(),
            system: Vec::new(),
            depends: Vec::new(),
            declared: cfgd_core::modules::ModuleSurfaces::default(),
            status: "installed".to_string(),
            last_applied: None,
            scope: None,
            package_state: vec![ModulePackageStatus {
                route: None,
                held: Some(HeldFloor {
                    clause: crate::cli::tests::held_manager_clause(
                        cfgd_core::modules::FloorJudgment::Short {
                            version: "1.80".into(),
                        },
                    ),
                    met: false,
                    version: Some("1.80".to_string()),
                    min_version: "1.85".to_string(),
                }),
                name: "cargo".to_string(),
                manager: Some("cargo".to_string()),
                state: ModulePackagePresence::Installed,
            }],
            deployed_files: Vec::new(),
            drift_checked_live: true,
            last_scan_at: None,
            scoped_scans: Default::default(),
            system_errors: Vec::new(),
            standing: Vec::new(),
            drift: Vec::new(),
        };
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        printer.emit(build_module_status_doc(
            &output,
            ModuleStatusView::Inventory {
                masking: crate::cli::EnvValueMasking::revealing(),
            },
            "2026-05-14T10:05:00Z",
        ));
        drop(printer);
        let rendered = cfgd_core::test_helpers::captured_text(&buf);
        let row = rendered
            .lines()
            .find(|l| l.contains("cargo"))
            .unwrap_or_else(|| panic!("the package has a row: {rendered}"));
        assert_eq!(
            row.trim(),
            format!(
                "⚠ cargo — {}",
                crate::cli::tests::held_manager_clause(cfgd_core::modules::FloorJudgment::Short {
                    version: "1.80".into()
                })
            )
        );
    }

    /// A floor no available manager meets is a row this surface states, in the
    /// words `doctor` and `module show --resolved` state it in. A blank detail
    /// beside a bare package name told a reader the entry was simply unscanned,
    /// which is the one thing it is not.
    #[test]
    fn a_floor_route_row_states_the_route_the_other_surfaces_name() {
        let output = ModuleStatus {
            packages_hash: None,
            files_hash: None,
            commit: None,
            integrity: None,
            name: "rust".to_string(),
            packages: 1,
            files: 0,
            env: 0,
            aliases: 0,
            scripts: Vec::new(),
            system: Vec::new(),
            depends: Vec::new(),
            declared: cfgd_core::modules::ModuleSurfaces::default(),
            status: "installed".to_string(),
            last_applied: None,
            scope: None,
            package_state: vec![ModulePackageStatus {
                route: Some(FloorRoute {
                    clause: crate::cli::tests::floor_route_clause(),
                }),
                held: None,
                name: "cargo".to_string(),
                manager: None,
                state: ModulePackagePresence::NotScanned,
            }],
            deployed_files: Vec::new(),
            drift_checked_live: true,
            last_scan_at: None,
            scoped_scans: Default::default(),
            system_errors: Vec::new(),
            standing: Vec::new(),
            drift: Vec::new(),
        };
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        printer.emit(build_module_status_doc(
            &output,
            ModuleStatusView::Inventory {
                masking: crate::cli::EnvValueMasking::revealing(),
            },
            "2026-05-14T10:05:00Z",
        ));
        drop(printer);
        let rendered = cfgd_core::test_helpers::captured_text(&buf);
        let row = rendered
            .lines()
            .find(|l| l.contains("cargo"))
            .unwrap_or_else(|| panic!("the package has a row: {rendered}"));
        assert_eq!(
            row.trim(),
            format!("⚠ cargo — {}", crate::cli::tests::floor_route_clause())
        );
    }

    /// The dating survives findings being present. With rows to state there is
    /// no verdict line to hang a detail off, and the fact still qualifies every
    /// row beneath it — a recorded dashboard whose findings carry no date is
    /// exactly the header row this change removed, minus the date.
    #[test]
    fn a_recorded_drift_finding_is_dated_by_the_same_scan_note_the_verdict_carries() {
        let output = StatusOutput {
            profile: None,
            profile_reason: None,
            last_apply: None,
            drift: vec![cfgd_core::state::DriftEvent {
                id: 1,
                timestamp: "2026-05-14T08:00:00Z".to_string(),
                resource_type: "file".to_string(),
                resource_id: "~/.zshrc".to_string(),
                expected: Some("hash-desired".to_string()),
                actual: Some("hash-actual".to_string()),
                resolved_by: None,
                source: "local".to_string(),
                want: None,
                have: None,
            }],
            sources: Vec::new(),
            pending_decisions: Vec::new(),
            modules: Vec::new(),
            managed_resources: Vec::new(),
            warnings: Vec::new(),
            classification_degraded: false,
            classification_degraded_code: None,
            classification_degraded_reason: None,
            drift_checked_live: false,
            last_scan_at: Some("2026-05-14T08:00:00Z".to_string()),
            scoped_scans: Default::default(),
            system_errors: Vec::new(),
            standing: Vec::new(),
            daemon_error: None,
        };

        let out = dashboard(&output);
        assert!(
            out.contains("checked 2h ago"),
            "findings are dated too, not only the empty verdict: {out}"
        );
        assert!(
            !out.contains("Last Scan"),
            "the date never returns to a header row: {out}"
        );

        // A live scan speaks for its own currency on both branches.
        let live = StatusOutput {
            profile: None,
            profile_reason: None,
            drift_checked_live: true,
            ..output
        };
        let live_out = dashboard(&live);
        assert!(
            live_out.contains("(checked live now)") && !live_out.contains("ago"),
            "a run that just scanned says so instead of dating its own findings: {live_out}"
        );
        assert!(
            live_out.contains(&super::heal_drift_hint(None)),
            "a live drift verdict offers the machine-wide heal: {live_out}"
        );
        assert!(
            !out.contains(&super::heal_drift_hint(None)),
            "a recorded finding is not healed on the strength of an old scan: {out}"
        );
    }

    /// A recorded `module` row that names no file is attributed to its MODULE,
    /// not to an owner named after the whole id.
    ///
    /// The defect: `nvim:script` fell to `Owner::module(&resource_id)`, and the
    /// owner-token split downstream cut it back at its first colon, so the
    /// fleet table grew a second `module:nvim:script` row carrying the finding
    /// while the real `module:nvim` read Synced — a machine reporting itself as
    /// both drifted and clean in one screen.
    #[test]
    fn a_script_shaped_module_row_lands_on_its_module_and_mints_no_second_owner() {
        let mut output = empty_output();
        output.modules = vec![ModuleStatusEntry {
            name: "nvim".to_string(),
            packages: 0,
            files: 0,
            scripts: 1,
            status: "installed".to_string(),
            platform_skip_reason: None,
            declared: ModuleDeclared {
                scripts: 1,
                ..ModuleDeclared::default()
            },
        }];
        output.drift = vec![cfgd_core::state::DriftEvent {
            id: 1,
            timestamp: "2026-05-14T10:02:00Z".to_string(),
            resource_type: "module".to_string(),
            resource_id: "nvim:script".to_string(),
            expected: None,
            actual: None,
            resolved_by: None,
            source: LOCAL_LAYER.to_string(),
            want: None,
            have: None,
        }];

        let out = dashboard(&output);
        let owners: Vec<&str> = out
            .lines()
            .filter(|l| l.contains("module:"))
            .map(str::trim)
            .collect();
        assert_eq!(
            owners.iter().filter(|l| l.contains("module:nvim")).count(),
            1,
            "one owner row for one module: {out}"
        );
        assert!(
            !out.contains("module:nvim:script"),
            "no owner token whose NAME carries a colon: {out}"
        );
        let nvim = owners
            .iter()
            .find(|l| l.contains("module:nvim"))
            .unwrap_or_else(|| panic!("module:nvim has a health row: {out}"));
        assert!(
            nvim.contains("Drifted"),
            "the finding lands on the module that owns it: {nvim}"
        );
        assert!(
            !nvim.contains("script"),
            "and nothing counts it as a resource, so the row earns no \
             `(1 script)` parenthetical: {nvim}"
        );
    }

    /// The whole dashboard for a `StatusOutput`, rendered the way `cmd_status`
    /// renders it. Every clock-reading input is supplied, so a render pins.
    fn dashboard(output: &StatusOutput) -> String {
        // Hints are off by default; this surface's closing instructions are
        // part of what a dashboard render is read for.
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        let printer = printer.with_hints_enabled(true);
        printer.emit(build_fleet_status_doc(
            output,
            &cfgd_core::output::ConfigHeader {
                config_path: Some(std::path::Path::new("/etc/cfgd/cfgd.yaml")),
                sources: &[],
                profile: Some("default"),
                profile_reason: None,
                profile_inherits: &[],
                modules: &[],
                arrow: printer.arrow(),
            },
            &[],
            "2026-05-14T10:05:00Z",
            &Default::default(),
            &Default::default(),
        ));
        drop(printer);
        cfgd_core::test_helpers::captured_text(&buf)
    }

    fn empty_output() -> StatusOutput {
        StatusOutput {
            profile: None,
            profile_reason: None,
            last_apply: None,
            drift: Vec::new(),
            sources: Vec::new(),
            pending_decisions: Vec::new(),
            modules: Vec::new(),
            managed_resources: Vec::new(),
            warnings: Vec::new(),
            classification_degraded: false,
            classification_degraded_code: None,
            classification_degraded_reason: None,
            drift_checked_live: false,
            // Old enough for the scan hint to be earned; the fresh case sets
            // its own stamp.
            last_scan_at: Some("2026-05-14T08:00:00Z".to_string()),
            scoped_scans: Default::default(),
            system_errors: Vec::new(),
            standing: Vec::new(),
            daemon_error: None,
        }
    }

    /// The Summary row is a sentence. It read the stored wire shape verbatim:
    /// `Summary  {"failed":0,"succeeded":22,"total":22}`.
    #[test]
    fn the_summary_row_never_shows_a_stored_wire_shape() {
        let mut output = empty_output();
        output.last_apply = Some(ApplyRecord {
            id: 4,
            timestamp: "2026-05-14T09:00:00Z".to_string(),
            profile: "default".to_string(),
            plan_hash: "deadbeef".to_string(),
            status: ApplyStatus::Success,
            summary: Some(
                cfgd_core::state::ApplySummary::Actions {
                    after_plan: 0,
                    total: 22,
                    succeeded: 21,
                    skipped: 1,
                    failed: 0,
                    not_attempted: 0,
                    not_run: None,
                    aborted: false,
                    stopped_by: None,
                }
                .to_column(),
            ),
        });
        let out = dashboard(&output);
        assert!(
            out.contains("21 succeeded, 1 skipped"),
            "the Summary row must read as prose: {out}"
        );
        assert!(
            !out.contains("{\"") && !out.contains("\"succeeded\""),
            "a stored wire shape reached a human surface: {out}"
        );
    }

    /// One screen, one hint for one need. The Drift section stated the absence
    /// AND pointed at `--scan`, and the header pointed at it again; the report
    /// now closes with the one hint, naming the one command that checks the
    /// machine, and only while the recorded state is old enough for it to
    /// matter — with nothing recorded and nothing owned there is no verdict
    /// line for the absence to double up on.
    #[test]
    fn the_scan_hint_is_said_once_and_last() {
        let out = dashboard(&empty_output());
        assert!(
            !out.contains("No drift"),
            "no verdict line restates what the hint already carries: {out}"
        );
        let hint_lines: Vec<&str> = out.lines().filter(|l| l.contains("cfgd diff")).collect();
        assert_eq!(hint_lines.len(), 1, "one hint, one need: {out}");
        let last = out
            .lines()
            .rfind(|l| !l.trim().is_empty())
            .unwrap_or_default();
        assert!(
            last.contains("cfgd diff"),
            "a next step closes the report: {out}"
        );

        // A host whose recorded state is current has no need to be told, so
        // the report closes on its own content.
        let mut fresh = empty_output();
        fresh.last_scan_at = Some("2026-05-14T10:04:00Z".to_string());
        assert!(
            !dashboard(&fresh).contains("cfgd diff"),
            "a fresh scan needs no hint"
        );
    }

    /// A module's Component Health row and the Managed Resources table answer
    /// the same question and must give the same number: the row said `28 packages`
    /// over a table listing 24.
    ///
    /// The module declares scripts, which neither surface states: the table
    /// lists no script row at either width, so the headline counts none. The
    /// recorded `nvim:script` row is still in the input, because `-o json`
    /// carries it.
    #[test]
    fn the_module_headline_counts_what_the_table_lists() {
        let resources = vec![
            recorded("module", "nvim:packages:ripgrep,fd,bat"),
            recorded("module", "nvim:packages:neovim"),
            recorded("module", "nvim:files:6"),
            recorded("module", "nvim:script"),
        ];
        let declared = ModuleDeclared {
            scripts: 7,
            ..ModuleDeclared::default()
        };
        let declared_map =
            std::collections::BTreeMap::from([("nvim".to_string(), declared.clone())]);
        let tallies = recorded_module_tallies(&resources, &declared_map);
        let tally = tallies.get("nvim").copied().unwrap_or_default();

        let mut output = empty_output();
        output.modules = vec![ModuleStatusEntry {
            name: "nvim".to_string(),
            packages: tally.packages,
            files: tally.files,
            scripts: tally.scripts,
            status: "installed".to_string(),
            platform_skip_reason: None,
            declared,
        }];
        output.managed_resources = resources.clone();
        let out = dashboard(&output);

        let rows = managed_resource_rows(
            &resources,
            &output.modules,
            &ManagedResourceDetail::default(),
        );
        let listed: usize = rows
            .iter()
            .filter(|row| row[0] == "package")
            .map(|row| {
                row[2]
                    .rsplit(": ")
                    .next()
                    .map_or(0, |names| names.split(", ").count())
            })
            .sum();
        assert_eq!(tally.packages, listed, "headline vs table: {out}");
        assert!(
            rows.iter().all(|row| row[0] != "script"),
            "a declared script is no managed resource: {rows:?}"
        );
        assert!(
            out.contains("4 packages, 6 files") && !out.contains("script"),
            "the headline counts what the table lists: {out}"
        );

        // The same invariant under wide: the exploded per-file rows count
        // what the headline says. The two derive from different stores — the
        // `files:<n>` aggregate and the manifest — which agree only because
        // the deploy prunes the manifest to the declared set it records the
        // aggregate for.
        let manifest: Vec<cfgd_core::state::ModuleFileRecord> = (0..6)
            .map(|i| cfgd_core::state::ModuleFileRecord {
                module_name: "nvim".to_string(),
                file_path: format!("/home/u/.config/nvim/f{i}.lua"),
                content_hash: String::new(),
                strategy: "Copy".to_string(),
                last_applied: None,
            })
            .collect();
        let wide_rows = managed_resource_rows(
            &resources,
            &output.modules,
            &ManagedResourceDetail {
                wide: true,
                module_files: std::collections::BTreeMap::from([("nvim".to_string(), manifest)]),
                strategies: Default::default(),
                item_owners: Default::default(),
            },
        );
        let file_rows = wide_rows
            .iter()
            .filter(|r| r[0] == "file" && r[1] == "module:nvim")
            .count();
        assert_eq!(
            tally.files, file_rows,
            "wide table vs headline: {wide_rows:?}"
        );
        assert!(
            wide_rows.iter().all(|row| row[0] != "script"),
            "wide lists no script row either: {wide_rows:?}"
        );
    }

    /// A recorded `file` row outliving its declaration claims no method: the
    /// effective lookup answers only for a target the config still declares,
    /// so the wide cell reads the absence token rather than a strategy
    /// nothing resolved.
    #[test]
    fn a_file_row_outliving_its_declaration_reads_an_absent_method() {
        let rows = managed_resource_rows(
            &[recorded("file", "~/.stale")],
            &[],
            &ManagedResourceDetail {
                wide: true,
                ..Default::default()
            },
        );
        assert_eq!(rows[0][3], cfgd_core::ABSENT, "{rows:?}");
    }

    /// The non-module Component Health rows count what the Managed Resources
    /// table lists — the profile/`cfgd` twin of
    /// `the_module_headline_counts_what_the_table_lists`, minted for the same defect: the two are
    /// separate walks over one recorded slice, sharing only their
    /// classifiers, so an edit to either branch's owner attribution or a new
    /// resource kind reintroduces the 28-vs-24 disagreement with nothing to
    /// catch it. The expected counts are DERIVED from the table's own rows (a
    /// grouped package row counts its names; every other kind is one row
    /// each), never restated as literals beside them.
    #[test]
    fn the_component_health_counts_what_the_table_lists() {
        let resources = vec![
            recorded_under(Some("default"), "file", "~/.bashrc"),
            recorded_under(Some("default"), "file", "~/.vimrc"),
            recorded_under(Some("default"), "package", "brew/ripgrep"),
            recorded_under(Some("default"), "package", "brew/bat"),
            recorded_under(Some("default"), "package", "apt/git"),
            recorded_under(Some("default"), "env", "/home/user/.cfgd.env"),
            recorded_under(
                Some("default"),
                "env",
                "/home/user/.config/fish/conf.d/cfgd-env.fish",
            ),
            recorded_under(Some("default"), "env", "/home/user/.bashrc"),
            recorded_under(Some("default"), "env", "/home/user/.zshenv"),
            recorded_under(Some("default"), "env", "/home/user/.profile"),
            recorded_under(
                Some("default"),
                "env",
                cfgd_core::state::ENV_SESSION_RESOURCE_ID,
            ),
        ];
        let mut output = empty_output();
        output.managed_resources = resources.clone();

        let table = managed_resource_rows(&resources, &[], &ManagedResourceDetail::default());
        let rows_of =
            |owner: &str, ty: &str| table.iter().filter(|r| r[1] == owner && r[0] == ty).count();
        // A package row's Resource cell is `manager: a, b`; its unit is the
        // NAMES, which is what the health row counts.
        let names_of = |owner: &str| -> usize {
            table
                .iter()
                .filter(|r| r[1] == owner && r[0] == "package")
                .map(|r| {
                    r[2].rsplit(": ")
                        .next()
                        .map_or(0, |n| n.split(", ").count())
                })
                .sum()
        };
        let (packages, files) = (
            names_of("profile:default"),
            rows_of("profile:default", "file"),
        );
        // Each of cfgd's three env groups is counted under the Type word its
        // own rows carry, so a row moving between groups moves both counts.
        let (env_files, rc_lines, sessions) = (
            rows_of("cfgd:env", "env"),
            rows_of("cfgd:shell", "rc"),
            rows_of("cfgd:session", "session"),
        );
        // Grounded against the fixture, so a classifier change dropping rows
        // from BOTH derivations cannot agree its way past this pin.
        assert_eq!(
            (packages, files, env_files, rc_lines, sessions),
            (3, 2, 2, 3, 1),
            "the table no longer lists the fixture's rows:\n{table:?}"
        );

        let out = dashboard(&output);
        let expectations = [
            (
                "profile:default",
                format!(
                    "({}, {})",
                    cfgd_core::pluralize(packages, "package"),
                    cfgd_core::pluralize(files, "file")
                ),
            ),
            (
                "cfgd:env",
                format!("({})", cfgd_core::pluralize(env_files, "env file")),
            ),
            (
                "cfgd:shell",
                format!("({})", cfgd_core::pluralize(rc_lines, "rc line")),
            ),
            (
                "cfgd:session",
                format!("({})", cfgd_core::pluralize(sessions, "live session")),
            ),
        ];
        // Only the health section's own rows: the table below carries the
        // same owner tokens with different cell shapes.
        let section = out
            .split_once("Component Health")
            .map(|(_, after)| after.split("Managed Resources").next().unwrap_or(after))
            .unwrap_or_else(|| panic!("no Component Health section:\n{out}"));
        for (owner, counts) in expectations {
            let line = section
                .lines()
                .find(|l| l.contains(owner))
                .unwrap_or_else(|| panic!("no `{owner}` health row in:\n{section}"));
            assert!(
                line.contains(&counts),
                "`{owner}`'s health counts disagree with the table's rows, want `{counts}` in:\n{line}"
            );
        }
    }

    /// Every kind the Managed Resources table can call a module's has a slot in
    /// the headline three lines above it.
    ///
    /// The population is read off the literal arms of `display_type` — the fn
    /// that folds a recorded token onto the Type word — so a kind reaching that
    /// column cannot skip this walk: the literals it folds are exactly the
    /// module-owned ones, cfgd's own env tokens naming their group through
    /// consts and belonging to no module. The headline dropped rows whose
    /// tally was an unnamed pair, which is why the slot is proven by rendering
    /// rather than by counting fields.
    #[test]
    fn every_module_owned_kind_the_table_lists_has_a_slot_in_the_headline() {
        let words = folded_type_column_words();
        assert!(
            words.len() >= 2,
            "the walk no longer reaches `display_type`'s arms: {words:?}"
        );
        for word in &words {
            // The recorded id one row of this surface is stored under, in the
            // shape `action_resource_info` mints, standing for exactly one thing.
            let (id, declared) = match word.as_str() {
                "package" => ("nvim:packages:neovim", ModuleDeclared::default()),
                "file" => ("nvim:files:1", ModuleDeclared::default()),
                other => panic!(
                    "the Type column prints {other:?}, which this walk cannot record — \
                     give it a recorded id here and a slot in `ModuleTally`"
                ),
            };
            let resources = vec![recorded("module", id)];
            let declared_map =
                std::collections::BTreeMap::from([("nvim".to_string(), declared.clone())]);
            let tally = recorded_module_tallies(&resources, &declared_map)
                .get("nvim")
                .copied()
                .unwrap_or_default();

            let mut output = empty_output();
            output.modules = vec![ModuleStatusEntry {
                name: "nvim".to_string(),
                packages: tally.packages,
                files: tally.files,
                scripts: tally.scripts,
                status: "installed".to_string(),
                platform_skip_reason: None,
                declared,
            }];
            output.managed_resources = resources;
            let out = dashboard(&output);
            // The headline alone: the table's own cell for this row names the
            // same count, and an assertion over the whole report would pass on
            // the row while the line above it stayed silent.
            let headline = out
                .split("Managed Resources")
                .next()
                .and_then(|head| head.lines().find(|l| l.contains("module:nvim")))
                .unwrap_or_default();
            assert!(
                headline.contains(&format!("1 {word}")),
                "a module recording only {word} rows renders a headline that never names them: {out}"
            );
        }
    }

    /// The text of one production function of this file, for a claim about the
    /// arms it spells. The signature and the closing brace are both required,
    /// so a rename fails the reader rather than handing back an empty body a
    /// walk would pass over.
    fn production_fn_body(signature: &str) -> String {
        let source = cfgd_core::test_helpers::production_slice_of(
            &cfgd_core::test_helpers::workspace_root().join("crates/cfgd/src/cli/status.rs"),
        );
        let start = source.find(signature).expect("the named production fn");
        let body = &source[start..];
        let end = body.find("\n}\n").expect("the fn's closing brace");
        body[..end].to_string()
    }

    /// The Type words `display_type` FOLDS a recorded token onto — its match
    /// arms read off this file, so the walk above sees a kind added there.
    fn folded_type_column_words() -> Vec<String> {
        // Four arms name their token through a const, but their WORDS are
        // literals in the same body. None of the four belongs to a module:
        // cfgd writes its own env surfaces, and a declared env var or alias
        // belongs to the layer that declared it. All four are dropped here
        // rather than by spelling.
        let not_module_owned = [
            display_type(ENV_RC_RESOURCE_TYPE),
            display_type(ENV_SESSION_RESOURCE_TYPE),
            display_type(cfgd_core::reconciler::ENV_VAR_RESOURCE_TYPE),
            display_type(cfgd_core::reconciler::ALIAS_RESOURCE_TYPE),
        ];
        let mut words: Vec<String> = string_literals(&production_fn_body("fn display_type("))
            .into_iter()
            .map(|token| display_type(&token).to_string())
            .filter(|word| !not_module_owned.contains(&word.as_str()))
            .collect();
        words.sort();
        words.dedup();
        words
    }

    /// The double-quoted literals in `body`, which carry no escapes here.
    fn string_literals(body: &str) -> Vec<String> {
        body.split('"')
            .skip(1)
            .step_by(2)
            .map(str::to_string)
            .collect()
    }

    /// A packages row names the manager that installs it. One row rendered
    /// bare beside `apt:`, `cargo:`, `npm:` and `pipx:` siblings, because the
    /// declaration map held one manager per NAME and a package declared twice
    /// (natively and under npm) collapsed onto whichever won.
    #[test]
    fn every_packages_row_spells_its_manager() {
        for manager in cfgd_core::config::ALL_MANAGER_NAMES {
            let declared = ModuleDeclared {
                package_managers: declared_managers(&[("thing", manager)]),
                ..ModuleDeclared::default()
            };
            let entries = [nvim_entry(declared)];
            let rows = managed_resource_rows(
                &filled(vec![recorded("module", "nvim:packages:thing")], &entries),
                &entries,
                &ManagedResourceDetail::default(),
            );
            assert_eq!(
                rows[0][2],
                format!("{manager}: thing"),
                "a {manager} row lost its prefix"
            );
        }

        // The name declared under TWO managers still names the manager of the
        // row it is in: the recorded row is per manager, so every name in one
        // row shares an installer.
        let both = ModuleDeclared {
            package_managers: declared_managers(&[("neovim", "apt"), ("neovim", "npm")]),
            ..ModuleDeclared::default()
        };
        let entries = [nvim_entry(both)];
        let rows = managed_resource_rows(
            &filled(vec![recorded("module", "nvim:packages:neovim")], &entries),
            &entries,
            &ManagedResourceDetail::default(),
        );
        assert_eq!(
            rows[0][2], "neovim",
            "two managers claim it, so no row may claim one of them"
        );
    }

    /// A degraded classification must be visible IN the `-o json` payload:
    /// the human warning is suppressed under structured output, so without
    /// these fields a broken classification is indistinguishable from a clean
    /// machine with nothing pending.
    #[test]
    fn status_json_degraded_classification_is_structural() {
        let output = StatusOutput {
            profile: None,
            profile_reason: None,
            last_apply: None,
            drift: Vec::new(),
            sources: Vec::new(),
            pending_decisions: Vec::new(),
            modules: Vec::new(),
            managed_resources: Vec::new(),
            warnings: Vec::new(),
            classification_degraded: true,
            classification_degraded_code: Some(
                crate::cli::output_types::ClassificationDegradedCode::SourceUnreadable,
            ),
            classification_degraded_reason: Some(
                "source 'acme': cached config is unreadable".to_string(),
            ),
            drift_checked_live: false,
            last_scan_at: None,
            scoped_scans: Default::default(),
            system_errors: Vec::new(),
            standing: Vec::new(),
            daemon_error: None,
        };
        let json = serde_json::to_value(&output).unwrap();
        assert_eq!(json["classificationDegraded"], serde_json::json!(true));
        assert_eq!(
            json["classificationDegradedCode"],
            serde_json::json!("sourceUnreadable"),
            "the code is the closed, camelCase machine token"
        );
        assert_eq!(
            json["classificationDegradedReason"],
            serde_json::json!("source 'acme': cached config is unreadable")
        );
    }

    // Minimal config + default profile YAML used by every test that exercises
    // `RunContext::config_and_profile`. The active profile must materialize as
    // a profile file under `profiles/` for resolve_profile to succeed.
    const CONFIG_YAML: &str = "apiVersion: cfgd.io/v1alpha1\n\
                               kind: Config\n\
                               metadata:\n  name: t\n\
                               spec:\n  profile: default\n";

    const PROFILE_YAML: &str = "apiVersion: cfgd.io/v1alpha1\n\
                                kind: Profile\n\
                                metadata:\n  name: default\n\
                                spec: {}\n";

    /// Profile that references `test-mod`; used by tests that exercise the
    /// per-module rendering and structured output paths.
    const PROFILE_WITH_MODULE_YAML: &str = "apiVersion: cfgd.io/v1alpha1\n\
                                            kind: Profile\n\
                                            metadata:\n  name: default\n\
                                            spec:\n  modules:\n    - test-mod\n";

    const MODULE_YAML: &str = "apiVersion: cfgd.io/v1alpha1\n\
                               kind: Module\n\
                               metadata:\n  name: test-mod\n\
                               spec:\n  packages:\n    - name: ripgrep\n";

    fn test_cli_for(config_path: std::path::PathBuf, state_dir: &std::path::Path) -> Cli {
        Cli {
            config: config_path,
            config_explicit: false,
            profile_from_env: false,
            theme_from_env: false,
            profile: None,
            verbose: 0,
            quiet: true,
            no_color: true,
            color: crate::cli::ColorWhen::Auto,
            output: OutputFormatArg(cfgd_core::output::OutputFormat::Table),
            list_envelope: false,
            hints: false,
            no_hints: false,
            theme: None,
            mask_env_values: None,
            migration_policy: None,
            update_policy: None,
            jsonpath: None,
            yes: false,
            state_dir: Some(state_dir.to_path_buf()),
            config_dir: None,
            cache_dir: None,
            runtime_dir: None,
            scope_arg: crate::cli::ScopeArg::User,
            command: None,
        }
    }

    /// Hints ON: a printer starts with them off, as a cfgd run renders them,
    /// and this surface's closing instructions are what most of these tests
    /// are reading.
    fn test_printers() -> (Printer, std::sync::Arc<std::sync::Mutex<String>>) {
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        (printer.with_hints_enabled(true), buf)
    }

    fn test_printers_json() -> (Printer, std::sync::Arc<std::sync::Mutex<String>>) {
        Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json)
    }

    /// Isolated config-dir + state-dir pair with a minimal valid `cfgd.yaml`
    /// and matching `profiles/default.yaml`.
    fn setup_env() -> (tempfile::TempDir, tempfile::TempDir, std::path::PathBuf) {
        let config_dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().join("cfgd.yaml");
        std::fs::write(&config_path, CONFIG_YAML).unwrap();
        let profiles_dir = config_dir.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(profiles_dir.join("default.yaml"), PROFILE_YAML).unwrap();
        std::fs::create_dir_all(config_dir.path().join("modules")).unwrap();
        (config_dir, state_dir, config_path)
    }

    /// Same as `setup_env` but the default profile references `test-mod` and
    /// the corresponding `modules/test-mod/module.yaml` is materialized.
    fn setup_env_with_module() -> (tempfile::TempDir, tempfile::TempDir, std::path::PathBuf) {
        let config_dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().join("cfgd.yaml");
        std::fs::write(&config_path, CONFIG_YAML).unwrap();
        let profiles_dir = config_dir.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(profiles_dir.join("default.yaml"), PROFILE_WITH_MODULE_YAML).unwrap();
        let mod_dir = config_dir.path().join("modules").join("test-mod");
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(mod_dir.join("module.yaml"), MODULE_YAML).unwrap();
        (config_dir, state_dir, config_path)
    }

    /// Isolated config-dir + state-dir pair whose active profile `base`
    /// inherits `core`, which inherits `shared` — the real resolution path
    /// `cmd_status` drives, not a synthesized `ResolvedProfile`.
    fn setup_env_with_inheriting_profile()
    -> (tempfile::TempDir, tempfile::TempDir, std::path::PathBuf) {
        const CONFIG_YAML: &str = "apiVersion: cfgd.io/v1alpha1\n\
                                   kind: Config\n\
                                   metadata:\n  name: t\n\
                                   spec:\n  profile: base\n";
        const SHARED_YAML: &str = "apiVersion: cfgd.io/v1alpha1\n\
                                   kind: Profile\n\
                                   metadata:\n  name: shared\n\
                                   spec:\n  inherits: []\n";
        const CORE_YAML: &str = "apiVersion: cfgd.io/v1alpha1\n\
                                 kind: Profile\n\
                                 metadata:\n  name: core\n\
                                 spec:\n  inherits:\n    - shared\n";
        const BASE_YAML: &str = "apiVersion: cfgd.io/v1alpha1\n\
                                 kind: Profile\n\
                                 metadata:\n  name: base\n\
                                 spec:\n  inherits:\n    - core\n";

        let config_dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().join("cfgd.yaml");
        std::fs::write(&config_path, CONFIG_YAML).unwrap();
        let profiles_dir = config_dir.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(profiles_dir.join("shared.yaml"), SHARED_YAML).unwrap();
        std::fs::write(profiles_dir.join("core.yaml"), CORE_YAML).unwrap();
        std::fs::write(profiles_dir.join("base.yaml"), BASE_YAML).unwrap();
        std::fs::create_dir_all(config_dir.path().join("modules")).unwrap();
        (config_dir, state_dir, config_path)
    }

    // --- cmd_status (aggregate) -------------------------------------------

    /// End-to-end proof that a real active profile's resolved inheritance
    /// chain reaches the rendered header: `base` inherits `core` inherits
    /// `shared`, driven through `cmd_status`'s own resolution, not a
    /// synthesized `ResolvedProfile`. This is the pin that fails if any
    /// `ConfigHeader` call site threads an empty chain instead of
    /// `resolved.inherits_chain()`, or if the chain's order inverts.
    #[test]
    fn cmd_status_renders_the_resolved_inheritance_chain() {
        let (_cfg_dir, state_dir, config_path) = setup_env_with_inheriting_profile();
        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, buf) = test_printers();

        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(run, None, StatusRun::default())
        })
        .unwrap();
        drop(printer);

        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            output.contains("(inherits: core → shared)"),
            "expected the Profile row annotated with its nearest-parent-first \
             chain, got: {output}"
        );
    }

    /// `--show-values` names items, and only the itemized view has rows to
    /// name them on — so it selects that view without `-o wide` being asked
    /// for, and renders the declared value beside the name as the kv pair
    /// `cfgd module show` renders for the same item: the name in the key
    /// column, the value plain beside it. Rendered as one subject
    /// (`EDITOR="nvim"`) the whole assignment took the key's colour, which
    /// painted the declared value as though it were part of the name.
    #[test]
    fn show_values_selects_the_itemized_view_without_wide() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let (config_dir, state_dir, config_path) = setup_env_with_module();
        std::fs::write(
            config_dir
                .path()
                .join("modules")
                .join("test-mod")
                .join("module.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: test-mod\nspec:\n  env:\n    - name: EDITOR\n      value: nvim\n",
        )
        .unwrap();

        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, buf) = test_printers();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(
                run,
                Some("test-mod"),
                StatusRun {
                    mask_env_values: cfgd_core::config::MaskEnvValues::None,
                    ..StatusRun::default()
                },
            )
        })
        .unwrap();
        drop(printer);

        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            out.contains("\nShell\n") && out.contains("\n  Env\n"),
            "--show-values must itemize env under Shell: {out}"
        );
        let row = out
            .lines()
            .find(|l| l.split_whitespace().next() == Some("EDITOR"))
            .unwrap_or_else(|| panic!("no EDITOR row: {out}"));
        assert_eq!(
            row.split_whitespace().collect::<Vec<_>>(),
            vec!["EDITOR", "nvim"],
            "the row is the key and the declared value, not a quoted assignment: {row}"
        );
    }

    /// The two halves of the value rule, driven against ONE fixture: asked for,
    /// a declared env value renders in the clear; not asked for, it is not on
    /// the screen at all.
    ///
    /// `status <module>` is the one env-rendering surface with no masked middle
    /// state — `module show`, `profile show` and `source show` mask a value
    /// they always render, while this report renders the name alone until
    /// `--show-values` asks for the rest. Pinned as a pair because each half
    /// alone passes on a report that renders every value always, or none ever.
    #[test]
    fn an_env_value_renders_in_the_clear_only_where_show_values_asked_for_it() {
        const SECRET: &str = "s3cr3t-token-value";
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let (config_dir, state_dir, config_path) = setup_env_with_module();
        std::fs::write(
            config_dir
                .path()
                .join("modules")
                .join("test-mod")
                .join("module.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: test-mod\nspec:\n  env:\n    - name: API_TOKEN\n      value: {SECRET}\n"
            ),
        )
        .unwrap();
        // Both halves render the ITEMIZED view, so the only difference between
        // the two runs is the flag: the counts view has no item row to carry a
        // value in the first place.
        let mut cli = test_cli_for(config_path, state_dir.path());
        cli.output = super::OutputFormatArg(cfgd_core::output::OutputFormat::Wide);

        let render = |show_values: bool| {
            let (printer, cap) =
                Printer::for_test_doc_with_format(cfgd_core::output::OutputFormat::Wide);
            crate::cli::RunContext::for_test(&cli, &printer, |run| {
                cmd_status(
                    run,
                    Some("test-mod"),
                    StatusRun {
                        mask_env_values: if show_values {
                            cfgd_core::config::MaskEnvValues::None
                        } else {
                            cfgd_core::config::MaskEnvValues::All
                        },
                        ..StatusRun::default()
                    },
                )
            })
            .unwrap();
            drop(printer);
            cap.human()
        };

        let asked = render(true);
        let row = asked
            .lines()
            .find(|l| l.split_whitespace().next() == Some("API_TOKEN"))
            .unwrap_or_else(|| panic!("no API_TOKEN row: {asked}"));
        assert_eq!(
            row.split_whitespace().collect::<Vec<_>>(),
            vec!["API_TOKEN", SECRET],
            "--show-values renders the declared value in the clear, unmasked \
             and unquoted: {row}"
        );

        let unasked = render(false);
        assert!(
            unasked.contains("API_TOKEN"),
            "the declared name is still inventory: {unasked}"
        );
        assert!(
            !unasked.contains(SECRET)
                && !unasked.contains(crate::cli::module::keys::mask_value(SECRET).as_str()),
            "without the flag the report renders no value at all, masked or \
             otherwise: {unasked}"
        );
    }

    /// `-o wide` reaches the same view through the global output flag, with no
    /// values shown.
    #[test]
    fn wide_output_selects_the_itemized_view() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let (_config_dir, state_dir, config_path) = setup_env_with_module();

        let mut cli = test_cli_for(config_path, state_dir.path());
        cli.output = super::OutputFormatArg(cfgd_core::output::OutputFormat::Wide);
        let (printer, cap) =
            Printer::for_test_doc_with_format(cfgd_core::output::OutputFormat::Wide);
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(run, Some("test-mod"), StatusRun::default())
        })
        .unwrap();
        drop(printer);

        let out = cap.human();
        assert!(
            out.contains("\nPackages\n") && out.contains("ripgrep"),
            "-o wide must itemize the declared packages: {out}"
        );
        assert!(
            !out.contains("Packages      1"),
            "the itemized view replaces the counts rather than adding to them: {out}"
        );
    }

    #[test]
    fn cmd_status_missing_config_returns_err() {
        let state_dir = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let cli = test_cli_for(dir.path().join("nope.yaml"), state_dir.path());
        let (printer, _) = test_printers();

        let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(run, None, StatusRun::default())
        })
        .unwrap_err();
        let msg = err.to_string().to_lowercase();
        assert!(
            msg.contains("not found") || msg.contains("nope.yaml"),
            "expected config-not-found error, got: {err}"
        );
    }

    #[test]
    fn cmd_status_empty_state_renders_no_applies_and_no_drift() {
        let (_cfg_dir, state_dir, config_path) = setup_env();
        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, buf) = test_printers();

        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(run, None, StatusRun::default())
        })
        .unwrap();
        drop(printer);

        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            output.contains("Status"),
            "should render Status heading, got: {output}"
        );
        assert!(
            output.contains("No applies recorded yet"),
            "empty applies state should render info line, got: {output}"
        );
        // No owners and no findings: nothing for Component Health to verdict
        // on, so no health section and no drift wording — the closing hint
        // carries the reader to the live check instead.
        assert!(
            !output.contains("Component Health") && !output.contains("No drift"),
            "an empty recorded dashboard claims no verdict, got: {output}"
        );
        assert!(
            output.contains("cfgd diff"),
            "the empty dashboard closes on the live-check hint, got: {output}"
        );
    }

    #[test]
    fn cmd_status_with_apply_record_prints_last_apply_block() {
        let (_cfg_dir, state_dir, config_path) = setup_env();
        let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
        store
            .record_apply(
                "default",
                "deadbeef",
                ApplyStatus::Success,
                Some("test apply summary"),
            )
            .unwrap();

        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, buf) = test_printers();

        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(run, None, StatusRun::default())
        })
        .unwrap();
        drop(printer);

        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            output.contains("Last Apply"),
            "should render Last Apply section, got: {output}"
        );
        assert!(
            output.contains("default"),
            "should print profile, got: {output}"
        );
        assert!(
            output.contains("Success"),
            "should print success status, got: {output}"
        );
        assert!(
            output.contains("test apply summary"),
            "should include summary text, got: {output}"
        );
    }

    #[test]
    fn cmd_status_drift_present_renders_warning_line() {
        let (_cfg_dir, state_dir, config_path) = setup_env();
        let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
        store
            .record_drift(
                "file",
                "/etc/hosts",
                Some("desired-hash"),
                Some("actual-hash"),
                "local",
            )
            .unwrap();

        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, buf) = test_printers();

        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(run, None, StatusRun::default())
        })
        .unwrap();
        drop(printer);

        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            !output.contains("No drift detected"),
            "drift recorded — should NOT print all-clear line, got: {output}"
        );
        assert!(
            output.contains("Drifted"),
            "the finding's owner row wears the Drifted verdict, got: {output}"
        );
        let finding = output
            .lines()
            .find(|l| l.contains("/etc/hosts"))
            .unwrap_or_else(|| panic!("drift event should appear in output, got: {output}"));
        // The nested finding states the terse cause; the stored operand pair
        // stays in `-o json`, so the desired hash never renders here.
        assert!(
            finding.contains("actual-hash") && !output.contains("desired-hash"),
            "the finding nests under its owner with its cause, got: {output}"
        );
    }

    #[test]
    fn cmd_status_drift_non_local_source_includes_source_tag() {
        let (_cfg_dir, state_dir, config_path) = setup_env();
        let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
        store
            .record_drift(
                "package",
                "ripgrep",
                Some("1.0"),
                Some("0.9"),
                "team-config",
            )
            .unwrap();

        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, buf) = test_printers();

        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(run, None, StatusRun::default())
        })
        .unwrap();
        drop(printer);

        let output = cfgd_core::test_helpers::captured_text(&buf);
        // The label is appended only when source != "local", and it carries the
        // owner token so the attribution reads the same here as it does over a
        // `cfgd sync` group.
        assert!(
            output.contains("source:team-config"),
            "non-local drift should carry the source owner token, got: {output}"
        );
    }

    #[test]
    fn cmd_status_managed_resources_renders_table() {
        let (_cfg_dir, state_dir, config_path) = setup_env();
        let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
        store
            .upsert_managed_resource(
                "file",
                "/etc/managed.conf",
                "file",
                None,
                "local",
                Some("hashval"),
                None,
            )
            .unwrap();

        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, buf) = test_printers();

        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(run, None, StatusRun::default())
        })
        .unwrap();
        drop(printer);

        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            output.contains("Managed Resources"),
            "should print Managed Resources section, got: {output}"
        );
        assert!(
            output.contains("/etc/managed.conf"),
            "managed resource row should be present, got: {output}"
        );
    }

    // onChange scripts persist under resource_type "Running script"
    // (execute_script's own return value), distinct from the main
    // pre/post-apply phase scripts' "script" type (apply_script_action's
    // return value). Neither reaches the human table: a script is declared and
    // then run, and nothing checks one afterwards. The stored id stays the raw
    // multi-line body, which `-o json` carries (the test below).
    #[test]
    fn cmd_status_renders_no_table_row_for_a_recorded_script() {
        let (_cfg_dir, state_dir, config_path) = setup_env();
        let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
        let raw_body = " echo one\necho two\necho three";
        store
            .upsert_managed_resource(
                "Running script",
                raw_body,
                "Running script",
                None,
                "local",
                None,
                None,
            )
            .unwrap();

        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, buf) = test_printers();

        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(run, None, StatusRun::default())
        })
        .unwrap();
        drop(printer);

        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            !output.contains("echo one") && !output.contains("echo two"),
            "no row of the human report names a script cfgd ran: {output}"
        );
    }

    #[test]
    fn cmd_status_running_script_json_preserves_raw_resource_id() {
        let (_cfg_dir, state_dir, config_path) = setup_env();
        let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
        let raw_body = " echo one\necho two\necho three";
        store
            .upsert_managed_resource(
                "Running script",
                raw_body,
                "Running script",
                None,
                "local",
                None,
                None,
            )
            .unwrap();

        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, buf) = test_printers_json();

        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(run, None, StatusRun::default())
        })
        .unwrap();
        drop(printer);

        let output = cfgd_core::test_helpers::captured_text(&buf);
        let parsed: serde_json::Value = serde_json::from_str(&output).unwrap();
        let resources = parsed["managedResources"].as_array().unwrap();
        assert_eq!(
            resources[0]["resourceId"], raw_body,
            "JSON payload must preserve the raw multi-line resource_id byte-identical, got: {output}"
        );
    }

    /// The table and `-o json` name one recorded row the same way: the Type
    /// cell is `-o json`'s `kind` in the table's words, and the manager the
    /// Resource cell leads with is `-o json`'s `manager`. The config here
    /// declares no module at all, so a manager the table prints can only come
    /// from the row the store recorded.
    #[test]
    fn cmd_status_table_and_json_agree_on_a_rows_kind_and_manager() {
        let (_cfg_dir, state_dir, config_path) = setup_env();
        let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
        store
            .upsert_managed_resource(
                "module",
                "npmtest:packages:cowsay",
                "package",
                Some("npm"),
                "local",
                None,
                None,
            )
            .unwrap();
        store
            .upsert_managed_resource(
                ENV_RESOURCE_TYPE,
                "/home/u/.bashrc",
                ENV_RC_RESOURCE_TYPE,
                None,
                "local",
                None,
                None,
            )
            .unwrap();
        drop(store);

        let render = |json: bool| {
            let cli = test_cli_for(config_path.clone(), state_dir.path());
            let (printer, buf) = if json {
                test_printers_json()
            } else {
                test_printers()
            };
            crate::cli::RunContext::for_test(&cli, &printer, |run| {
                cmd_status(run, None, StatusRun::default())
            })
            .unwrap();
            drop(printer);
            cfgd_core::test_helpers::captured_text(&buf)
        };
        let table = render(false);
        let parsed: serde_json::Value = serde_json::from_str(&render(true)).unwrap();
        let rows = parsed["managedResources"].as_array().unwrap();

        for (resource_id, resource_cell) in [
            ("npmtest:packages:cowsay", "cowsay"),
            ("/home/u/.bashrc", ".bashrc"),
        ] {
            let row = rows
                .iter()
                .find(|r| r["resourceId"] == resource_id)
                .unwrap_or_else(|| panic!("`-o json` carries {resource_id}: {parsed}"));
            let kind = row["kind"]
                .as_str()
                .unwrap_or_else(|| panic!("{resource_id} carries a kind: {row}"));
            let line = table
                .lines()
                .find(|l| l.contains(resource_cell) && !l.contains("—"))
                .unwrap_or_else(|| panic!("the table shows {resource_id}: {table}"));
            assert_eq!(
                line.split_whitespace().next(),
                Some(display_type(kind)),
                "the Type cell words `-o json`'s kind `{kind}`: {line}"
            );
            match row["manager"].as_str() {
                Some(manager) => assert!(
                    line.contains(&format!("{manager}: {resource_cell}")),
                    "the Resource cell leads with `-o json`'s manager `{manager}`: {line}"
                ),
                None => assert!(
                    !line.contains(&format!(": {resource_cell}")),
                    "the table names no manager `-o json` does not: {line}"
                ),
            }
        }
        let npm = rows
            .iter()
            .find(|r| r["resourceId"] == "npmtest:packages:cowsay")
            .unwrap();
        assert_eq!(npm["kind"], "package", "{npm}");
        assert_eq!(npm["manager"], "npm", "{npm}");
    }

    /// A module package row recorded before the store kept its manager reads
    /// the manager the module's declaration still resolves to, and the table
    /// and `-o json` read that ONE value: the table's prefix is never a
    /// manager `-o json` reports as unknown.
    #[test]
    fn cmd_status_table_and_json_agree_on_a_declared_manager_the_store_never_recorded() {
        let (config_dir, state_dir, config_path) = setup_env_with_module();
        // The `script` pseudo-manager resolves on every host, so the fixture's
        // manager does not depend on what this machine has installed.
        std::fs::write(
            config_dir.path().join("modules/test-mod/module.yaml"),
            "apiVersion: cfgd.io/v1alpha1\n\
             kind: Module\n\
             metadata:\n  name: test-mod\n\
             spec:\n  packages:\n    - name: cowsay\n      prefer: [script]\n      script: \"true\"\n",
        )
        .unwrap();
        let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
        store
            .upsert_managed_resource(
                "module",
                "test-mod:packages:cowsay",
                "package",
                None,
                "local",
                None,
                None,
            )
            .unwrap();
        drop(store);

        let render = |json: bool| {
            let cli = test_cli_for(config_path.clone(), state_dir.path());
            let (printer, buf) = if json {
                test_printers_json()
            } else {
                test_printers()
            };
            crate::cli::RunContext::for_test(&cli, &printer, |run| {
                cmd_status(run, None, StatusRun::default())
            })
            .unwrap();
            drop(printer);
            cfgd_core::test_helpers::captured_text(&buf)
        };
        let table = render(false);
        let parsed: serde_json::Value = serde_json::from_str(&render(true)).unwrap();
        let row = parsed["managedResources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["resourceId"] == "test-mod:packages:cowsay")
            .unwrap_or_else(|| panic!("`-o json` carries the row: {parsed}"));
        assert_eq!(row["manager"], "script", "{row}");
        let line = table
            .lines()
            .find(|l| l.contains("cowsay") && !l.contains("—"))
            .unwrap_or_else(|| panic!("the table shows the row: {table}"));
        assert!(
            line.contains("script: cowsay"),
            "the Resource cell leads with `-o json`'s manager: {line}"
        );
    }

    #[test]
    fn cmd_status_exit_code_false_with_drift_returns_ok() {
        // Guard: when --exit-code is not set, drift presence must NOT ask for
        // a nonzero exit.
        let (_cfg_dir, state_dir, config_path) = setup_env();
        let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
        store
            .record_drift("file", "/etc/x", Some("a"), Some("b"), "local")
            .unwrap();

        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, _) = test_printers();

        let res = crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(run, None, StatusRun::default())
        });
        assert!(res.is_ok(), "exit_code=false must return Ok, got: {res:?}");
    }

    #[test]
    fn cmd_status_exit_code_true_no_drift_returns_ok() {
        // Complement to the test above: with `exit_code=true` but a clean host,
        // the live-scan gate finds no drift, so the function asks for no exit
        // and returns Ok.
        let (_cfg_dir, state_dir, config_path) = setup_env();
        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, _) = test_printers();

        let res = crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(
                run,
                None,
                StatusRun {
                    exit_code: true,
                    scan: true,
                    ..StatusRun::default()
                },
            )
        });
        assert!(
            res.is_ok(),
            "exit_code=true with no drift must return Ok, got: {res:?}"
        );
    }

    /// A scan the store refuses to record must leave `lastScanAt` naming the
    /// stamp the row still holds, never the one this run tried to write.
    ///
    /// The store half of that contract is pinned in cfgd-core; the harm lives
    /// here, on the payload: a stamp no row holds reports the machine as
    /// scanned more recently than anything can prove, and the next run that
    /// reads the row sends the dashboard backwards.
    #[test]
    fn cmd_status_scan_keeps_the_recorded_stamp_when_the_write_is_refused() {
        let (_cfg_dir, state_dir, config_path) = setup_env();
        let frozen = "2000-01-01T00:00:00Z";
        {
            let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
            cfgd_core::test_helpers::freeze_last_scan_at(&store, frozen).unwrap();
        }

        let mut cli = test_cli_for(config_path, state_dir.path());
        cli.output = OutputFormatArg(cfgd_core::output::OutputFormat::Json);
        let (printer, buf) = test_printers_json();

        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(
                run,
                None,
                StatusRun {
                    scan: true,
                    ..StatusRun::default()
                },
            )
        })
        .unwrap();
        drop(printer);

        let captured = cfgd_core::test_helpers::captured_text(&buf);
        let parsed: serde_json::Value = serde_json::from_str(captured.trim())
            .unwrap_or_else(|e| panic!("invalid JSON: {e}, got: {captured}"));
        assert_eq!(
            parsed["driftCheckedLive"], true,
            "`--scan` ran the live scan, so the payload must say so: {parsed}"
        );
        assert_eq!(
            parsed["lastScanAt"], frozen,
            "a refused write must leave the stored stamp standing: {parsed}"
        );
    }

    /// WARN regression (re-review of the QP13 fix round): `cfgd status
    /// --scan`'s live-drift payload must carry a drifted env-var/alias's real
    /// declared line, not the opaque `current`/`missing or changed` markers
    /// `verify_env_items` persists. `drift_event_from` (`live_drift.rs`)
    /// shapes every live-scan finding into the exact `StatusOutput.drift`
    /// vec this test reads back from `-o json`; the human render nests the
    /// finding under its owner with the terse cause, so the opaque marker
    /// must surface on neither. This is the sibling of
    /// `cmd_diff_reports_no_env_drift_when_bootstrap_path_dirs_are_recorded`'s
    /// fix, on `status`'s parallel live-scan path rather than `diff`'s.
    #[test]
    fn cmd_status_scan_shows_the_declared_env_value_not_the_opaque_marker() {
        let tmp = tempfile::tempdir().unwrap();
        let config_path = tmp.path().join("cfgd.yaml");
        std::fs::write(&config_path, CONFIG_YAML).unwrap();
        let profiles_dir = tmp.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(
            profiles_dir.join("default.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  envScope: Interactive\n  env:\n    - name: EDITOR\n      value: vim\n",
        )
        .unwrap();
        std::fs::create_dir_all(tmp.path().join("modules")).unwrap();

        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        // Header only, no `EDITOR` line — the per-item check reports the
        // declared var as drifted (opaque "missing or changed" before this
        // fix; the real declared line after it).
        std::fs::write(
            cfgd_core::reconciler::primary_env_file(tmp_home.path()),
            "# managed by cfgd \u{2014} do not edit\n",
        )
        .unwrap();
        // The declared line's dialect is platform-dependent (bash `export`
        // vs PowerShell `$env:`), so the expected needle is derived from
        // `MergedEnvItems::declared_line` — production's own per-item renderer for
        // the running platform — rather than a hardcoded POSIX literal.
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
        std::fs::create_dir_all(&state_dir).unwrap();
        let mut cli = test_cli_for(config_path, &state_dir);
        cli.output = OutputFormatArg(cfgd_core::output::OutputFormat::Json);
        let (printer, buf) = test_printers_json();

        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(
                run,
                None,
                StatusRun {
                    scan: true,
                    ..StatusRun::default()
                },
            )
        })
        .unwrap();
        drop(printer);

        let captured = cfgd_core::test_helpers::captured_text(&buf);
        let parsed: serde_json::Value = serde_json::from_str(captured.trim())
            .unwrap_or_else(|e| panic!("invalid JSON: {e}, got: {captured}"));
        let drift = parsed["drift"].as_array().expect("drift array");
        let editor_row = drift
            .iter()
            .find(|d| d["resourceType"] == "env-var" && d["resourceId"] == "EDITOR")
            .unwrap_or_else(|| panic!("expected an EDITOR env-var drift row: {parsed}"));
        assert_eq!(
            editor_row["expected"],
            serde_json::json!(declared_line),
            "the -o json payload must carry the declared line, not the opaque \
             marker: {editor_row}"
        );
        assert_ne!(
            editor_row["expected"],
            serde_json::json!("current"),
            "must not regress to the opaque marker: {editor_row}"
        );

        // The human render shares the same `DriftEvent`, so the fix must show
        // up there too — a reader healing drift needs the declared value in
        // front of them, not only the terse absence word.
        let (human_printer, human_buf) = test_printers();
        crate::cli::RunContext::for_test(&cli, &human_printer, |run| {
            cmd_status(
                run,
                None,
                StatusRun {
                    scan: true,
                    ..StatusRun::default()
                },
            )
        })
        .unwrap();
        drop(human_printer);
        let human = cfgd_core::test_helpers::captured_text(&human_buf);
        let editor_line = human
            .lines()
            .find(|l| l.contains("env: EDITOR"))
            .unwrap_or_else(|| panic!("expected an EDITOR env drift line, got: {human}"));
        assert!(
            editor_line.contains(&declared_line),
            "the human render must show the declared line, got: {editor_line}"
        );
        assert!(
            !editor_line.contains("want: current"),
            "the EDITOR row must not show the opaque marker, got: {editor_line}"
        );
        assert!(
            editor_line.contains(&cfgd_core::output::drift_detail(
                &declared_line,
                cfgd_core::Absence::Missing.as_str()
            )),
            "both operands must be real: the declared line against the absence \
             the file reports, got: {editor_line}"
        );
    }

    /// Plain `cfgd status` renders RECORDED rows and `--scan` renders live
    /// ones, and both used to word the same drifted env var differently: the
    /// scan recomputed the declared line while the dashboard printed the
    /// stored `want: current, have: missing or changed`, which names no value
    /// at all. Seeds a recorded row carrying exactly the opaque markers
    /// production persists, then pins that both modes render the same line.
    #[test]
    fn plain_status_words_a_recorded_env_row_the_same_way_a_scan_does() {
        let tmp = tempfile::tempdir().unwrap();
        let config_path = tmp.path().join("cfgd.yaml");
        std::fs::write(&config_path, CONFIG_YAML).unwrap();
        let profiles_dir = tmp.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(
            profiles_dir.join("default.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  envScope: Interactive\n  env:\n    - name: EDITOR\n      value: vim\n",
        )
        .unwrap();
        std::fs::create_dir_all(tmp.path().join("modules")).unwrap();

        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        std::fs::write(
            cfgd_core::reconciler::primary_env_file(tmp_home.path()),
            "# managed by cfgd \u{2014} do not edit\n",
        )
        .unwrap();

        let state_dir = tmp.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        {
            let state = cfgd_core::state::StateStore::open(&state_dir.join("state.db")).unwrap();
            state
                .record_drift(
                    "env-var",
                    "EDITOR",
                    Some("current"),
                    Some("missing or changed"),
                    cfgd_core::config::LOCAL_LAYER,
                )
                .unwrap();
        }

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

        let expected_detail =
            cfgd_core::output::drift_detail(&declared_line, cfgd_core::Absence::Missing.as_str());

        let mut cli = test_cli_for(config_path, &state_dir);
        for scan in [false, true] {
            let (printer, buf) = test_printers();
            crate::cli::RunContext::for_test(&cli, &printer, |run| {
                cmd_status(
                    run,
                    None,
                    StatusRun {
                        scan,
                        ..StatusRun::default()
                    },
                )
            })
            .unwrap();
            drop(printer);
            let human = cfgd_core::test_helpers::captured_text(&buf);
            let editor_line = human
                .lines()
                .find(|l| l.contains("env: EDITOR"))
                .unwrap_or_else(|| panic!("expected an EDITOR env drift line, got: {human}"));
            assert!(
                editor_line.contains(&expected_detail),
                "scan={scan} must render the same real operands, got: {editor_line}"
            );
        }

        // The recompute is a DISPLAY truth. The payload's `expected`/`actual`
        // stay the bytes the row was stored with — a keyed record describes
        // its own row — and the recompute rides the additive pair beside them.
        cli.output = OutputFormatArg(cfgd_core::output::OutputFormat::Json);
        let (printer, buf) = test_printers_json();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(run, None, StatusRun::default())
        })
        .unwrap();
        drop(printer);
        let captured = cfgd_core::test_helpers::captured_text(&buf);
        let parsed: serde_json::Value = serde_json::from_str(captured.trim())
            .unwrap_or_else(|e| panic!("invalid JSON: {e}, got: {captured}"));
        let row = parsed["drift"]
            .as_array()
            .and_then(|d| {
                d.iter()
                    .find(|d| d["resourceType"] == "env-var" && d["resourceId"] == "EDITOR")
            })
            .unwrap_or_else(|| panic!("expected a recorded EDITOR row: {parsed}"));
        assert_eq!(
            (&row["expected"], &row["actual"]),
            (
                &serde_json::json!("current"),
                &serde_json::json!("missing or changed")
            ),
            "the stored operands describe the stored row and must not move: {row}"
        );
        assert_eq!(
            (&row["want"], &row["have"]),
            (
                &serde_json::json!(declared_line),
                &serde_json::json!(cfgd_core::Absence::Missing.as_str())
            ),
            "the recompute rides its own additive pair: {row}"
        );
    }

    /// A recorded env row the machine has since converged must leave no trace.
    ///
    /// The recompute reads the machine, so a row whose declared line IS the
    /// line the file holds has healed since it was recorded — rendering it
    /// puts `want: X, have: X` under a warning glyph, a finding that refutes
    /// itself. Dropped from the display on BOTH modes: plain `status` reads
    /// the recorded row and `--scan` renders it beside the live findings, so
    /// a fix on one surface alone leaves the other still self-refuting.
    #[test]
    fn a_recorded_env_row_the_machine_has_since_converged_is_not_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let config_path = tmp.path().join("cfgd.yaml");
        std::fs::write(&config_path, CONFIG_YAML).unwrap();
        let profiles_dir = tmp.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(
            profiles_dir.join("default.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  envScope: Interactive\n  env:\n    - name: EDITOR\n      value: vim\n",
        )
        .unwrap();
        std::fs::create_dir_all(tmp.path().join("modules")).unwrap();

        let declared_env = vec![cfgd_core::config::EnvVar {
            name: "EDITOR".to_string(),
            value: "vim".to_string(),
            platforms: vec![],
        }];
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let layered = cfgd_core::reconciler::LayeredEnv::from_parts(
            "profile:default",
            &declared_env,
            &[],
            &[],
        );
        let merged = cfgd_core::reconciler::MergedEnvItems::new(&layered, &[]).unwrap();
        let declared_line = merged
            .declared_line("env-var", "EDITOR")
            .unwrap()
            .expect("EDITOR renders a declared line");
        // The machine HOLDS the declared line: whatever the recorded row says,
        // this entry is converged right now. Planted from the generator, so
        // the file is the shape a reader of it has to resolve.
        cfgd_core::test_helpers::plant_managed_env_files(
            &merged,
            tmp_home.path(),
            cfgd_core::config::EnvScope::Interactive,
        );

        let state_dir = tmp.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        {
            let state = cfgd_core::state::StateStore::open(&state_dir.join("state.db")).unwrap();
            state
                .record_drift(
                    "env-var",
                    "EDITOR",
                    Some("current"),
                    Some("missing or changed"),
                    cfgd_core::config::LOCAL_LAYER,
                )
                .unwrap();
        }

        let cli = test_cli_for(config_path.clone(), &state_dir);
        for scan in [false, true] {
            let (printer, buf) = test_printers();
            crate::cli::RunContext::for_test(&cli, &printer, |run| {
                cmd_status(
                    run,
                    None,
                    StatusRun {
                        scan,
                        ..StatusRun::default()
                    },
                )
            })
            .unwrap();
            drop(printer);
            let human = cfgd_core::test_helpers::captured_text(&buf);
            assert!(
                !human.contains("env: EDITOR"),
                "scan={scan} must not report a converged entry, got: {human}"
            );
            assert!(
                !human.contains(&cfgd_core::output::drift_detail(
                    &declared_line,
                    &declared_line
                )),
                "scan={scan} must never render a row that refutes itself, got: {human}"
            );
        }

        // The drop is a payload fact, not a display trim: the vector the
        // recompute filters IS `drift[]`, so a machine consumer must read the
        // same converged verdict the human row shows.
        for scan in [false, true] {
            let mut cli = test_cli_for(config_path.clone(), &state_dir);
            cli.output = OutputFormatArg(cfgd_core::output::OutputFormat::Json);
            let (printer, buf) = test_printers_json();
            crate::cli::RunContext::for_test(&cli, &printer, |run| {
                cmd_status(
                    run,
                    None,
                    StatusRun {
                        scan,
                        ..StatusRun::default()
                    },
                )
            })
            .unwrap();
            drop(printer);
            let captured = cfgd_core::test_helpers::captured_text(&buf);
            let parsed: serde_json::Value = serde_json::from_str(captured.trim())
                .unwrap_or_else(|e| panic!("invalid JSON: {e}, got: {captured}"));
            let drift = parsed["drift"].as_array().expect("drift array");
            assert!(
                !drift
                    .iter()
                    .any(|e| e["resourceType"] == "env-var" && e["resourceId"] == "EDITOR"),
                "scan={scan}: a healed row must leave drift[] with the human row, got: {parsed}"
            );
        }
    }

    /// A recorded row and a live scan reporting the SAME entry render once.
    ///
    /// The env recompute keeps a recorded row that is still drifting, and a
    /// `--scan` of the same machine then finds the same entry and words it
    /// identically — without the replacement the report rendered one drift as
    /// two rows and `drift[]` carried it twice. The scan is a FULL-machine
    /// check, so a recorded row it did not re-find (here a package this
    /// profile never declared, in the live check's own `<manager>:<name>`
    /// grammar — a bare name would be a daemon spelling the scan keeps)
    /// resolves as healed and leaves both the display and the record.
    #[test]
    fn a_recorded_row_the_scan_also_reports_renders_once() {
        let tmp = tempfile::tempdir().unwrap();
        let config_path = tmp.path().join("cfgd.yaml");
        std::fs::write(&config_path, CONFIG_YAML).unwrap();
        let profiles_dir = tmp.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(
            profiles_dir.join("default.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  envScope: Interactive\n  env:\n    - name: EDITOR\n      value: vim\n",
        )
        .unwrap();
        std::fs::create_dir_all(tmp.path().join("modules")).unwrap();

        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        // The managed env file exists but holds no EDITOR line: the entry is
        // genuinely drifting, so the recompute keeps the recorded row and the
        // live scan reports the same key.
        std::fs::write(
            cfgd_core::reconciler::primary_env_file(tmp_home.path()),
            "# managed by cfgd \u{2014} do not edit\n",
        )
        .unwrap();

        let state_dir = tmp.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        {
            let state = cfgd_core::state::StateStore::open(&state_dir.join("state.db")).unwrap();
            state
                .record_drift(
                    "env-var",
                    "EDITOR",
                    Some("current"),
                    Some("missing or changed"),
                    cfgd_core::config::LOCAL_LAYER,
                )
                .unwrap();
            state
                .record_drift(
                    "package",
                    "brew:ghost-tool",
                    Some("installed"),
                    Some("not installed"),
                    cfgd_core::config::LOCAL_LAYER,
                )
                .unwrap();
        }

        let cli = test_cli_for(config_path.clone(), &state_dir);
        let (printer, buf) = test_printers();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(
                run,
                None,
                StatusRun {
                    scan: true,
                    ..StatusRun::default()
                },
            )
        })
        .unwrap();
        drop(printer);
        let human = cfgd_core::test_helpers::captured_text(&buf);
        assert_eq!(
            human.matches("env: EDITOR").count(),
            1,
            "one drift must render as one row, got: {human}"
        );

        let mut cli = test_cli_for(config_path, &state_dir);
        cli.output = OutputFormatArg(cfgd_core::output::OutputFormat::Json);
        let (printer, buf) = test_printers_json();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(
                run,
                None,
                StatusRun {
                    scan: true,
                    ..StatusRun::default()
                },
            )
        })
        .unwrap();
        drop(printer);
        let captured = cfgd_core::test_helpers::captured_text(&buf);
        let parsed: serde_json::Value = serde_json::from_str(captured.trim())
            .unwrap_or_else(|e| panic!("invalid JSON: {e}, got: {captured}"));
        let drift = parsed["drift"].as_array().expect("drift array");
        assert_eq!(
            drift
                .iter()
                .filter(|e| e["resourceType"] == "env-var" && e["resourceId"] == "EDITOR")
                .count(),
            1,
            "drift[] must carry one entry for one drift, got: {parsed}"
        );
        assert!(
            !drift
                .iter()
                .any(|e| e["resourceType"] == "package" && e["resourceId"] == "brew:ghost-tool"),
            "a recorded row the full scan did not re-find has healed and must not render, got: {parsed}"
        );
        let store = cfgd_core::state::StateStore::open(&state_dir.join("state.db")).unwrap();
        assert!(
            !store
                .unresolved_drift()
                .unwrap()
                .iter()
                .any(|e| e.resource_id == "brew:ghost-tool"),
            "the full scan must resolve the recorded row it did not re-find"
        );
    }

    #[test]
    fn cmd_status_json_output_emits_expected_shape() {
        let (_cfg_dir, state_dir, config_path) = setup_env();
        let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
        store
            .record_apply("default", "abc123", ApplyStatus::Success, Some("ok"))
            .unwrap();
        store
            .record_drift("file", "/etc/foo", Some("want"), Some("have"), "local")
            .unwrap();

        let mut cli = test_cli_for(config_path, state_dir.path());
        cli.output = OutputFormatArg(cfgd_core::output::OutputFormat::Json);
        let (printer, buf) = test_printers_json();

        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(run, None, StatusRun::default())
        })
        .unwrap();
        drop(printer);

        let captured = cfgd_core::test_helpers::captured_text(&buf);
        let parsed: serde_json::Value = serde_json::from_str(captured.trim())
            .unwrap_or_else(|e| panic!("invalid JSON: {e}, got: {captured}"));
        assert!(
            parsed["lastApply"].is_object(),
            "lastApply should be an object, got: {parsed}"
        );
        assert_eq!(parsed["lastApply"]["profile"], "default");
        let drift = parsed["drift"].as_array().expect("drift array");
        assert_eq!(drift.len(), 1, "expected 1 drift entry, got: {parsed}");
        assert_eq!(drift[0]["resourceType"], "file");
        assert_eq!(drift[0]["resourceId"], "/etc/foo");
        // Empty arrays should still be present (not omitted).
        assert!(parsed["sources"].is_array());
        assert!(parsed["pendingDecisions"].is_array());
        assert!(parsed["modules"].is_array());
        assert!(parsed["managedResources"].is_array());
    }

    #[test]
    fn cmd_status_module_filter_routes_to_per_module_path() {
        // When `module_filter` is Some, cmd_status delegates to
        // cmd_status_module — the aggregate "Status" heading must NOT appear.
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let (_cfg_dir, state_dir, config_path) = setup_env_with_module();

        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, buf) = test_printers();

        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(run, Some("test-mod"), StatusRun::default())
        })
        .unwrap();
        drop(printer);

        let output = cfgd_core::test_helpers::captured_text(&buf);
        // Per-module heading is "Status: <name>" — must be present.
        assert!(
            output.contains("Status: test-mod"),
            "should route to per-module heading, got: {output}"
        );
        // Aggregate-only sections (no apply record was made → 'No applies'
        // would have appeared in the main path) must NOT appear.
        assert!(
            !output.contains("No applies recorded yet"),
            "should not fall through to aggregate path, got: {output}"
        );
    }

    // --- cmd_status_module ------------------------------------------------

    #[test]
    fn cmd_status_module_unknown_module_table_prints_not_found() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let (_cfg_dir, state_dir, config_path) = setup_env();

        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, buf) = test_printers();

        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "ghost",
            false,
            false,
            ModuleStatusView::Compact,
        )
        .unwrap();
        drop(printer);

        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            output.contains("Status: ghost"),
            "should print module heading, got: {output}"
        );
        assert!(
            output.contains("not found"),
            "unknown module should print not-found info, got: {output}"
        );
    }

    #[test]
    fn cmd_status_module_unknown_module_json_emits_not_found_shape() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let (_cfg_dir, state_dir, config_path) = setup_env();

        let mut cli = test_cli_for(config_path, state_dir.path());
        cli.output = OutputFormatArg(cfgd_core::output::OutputFormat::Json);
        let (printer, buf) = test_printers_json();

        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "ghost",
            false,
            false,
            ModuleStatusView::Compact,
        )
        .unwrap();
        drop(printer);

        let captured = cfgd_core::test_helpers::captured_text(&buf);
        let parsed: serde_json::Value = serde_json::from_str(captured.trim())
            .unwrap_or_else(|e| panic!("invalid JSON: {e}, got: {captured}"));
        assert_eq!(parsed["name"], "ghost");
        assert_eq!(parsed["status"], "not found");
        assert_eq!(parsed["packages"], 0);
        assert_eq!(parsed["files"], 0);
        assert!(parsed["lastApplied"].is_null());
    }

    #[test]
    fn cmd_status_module_known_module_with_state_renders_details() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let (_cfg_dir, state_dir, config_path) = setup_env_with_module();

        // Pre-populate module state.
        let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
        store
            .upsert_module_state(
                "test-mod",
                None,
                "pkg-hash-xyz",
                "files-hash-abc",
                None,
                "installed",
            )
            .unwrap();

        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, buf) = test_printers();

        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "test-mod",
            false,
            false,
            ModuleStatusView::Compact,
        )
        .unwrap();
        drop(printer);

        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            output.contains("Status: test-mod"),
            "should print module heading, got: {output}"
        );
        assert!(
            output.contains("Packages") && output.contains('1'),
            "module declares 1 package, got: {output}"
        );
        // No check has run on this host, so the recorded fact is the whole
        // verdict — `Synced` here would claim an answer nothing produced, and
        // the word for what the record alone can say is `Applied`. Read off
        // the Status ROW, because the header's `Last Applied` age carries the
        // same word in a slot that answers a different question.
        assert!(
            status_row_reads(&output, "Applied"),
            "should print state-store status, got: {output}"
        );
    }

    /// Whether the module report's own `Status` row reads `word`.
    ///
    /// The whole render is not the assertion: `Last Applied` is a different
    /// row answering a different question, and a bare `contains` on the
    /// vocabulary's words matches it. The CELL is compared, never a suffix of
    /// it, because `NotApplied` ends with `Applied` and would otherwise
    /// satisfy a claim about the converged word.
    fn status_row_reads(output: &str, word: &str) -> bool {
        output.lines().any(|line| {
            line.trim_start().starts_with("Status") && line.split_whitespace().last() == Some(word)
        })
    }

    fn declared(name: &str, platforms: &[&str]) -> cfgd_core::config::ModulePackageEntry {
        cfgd_core::config::ModulePackageEntry {
            name: name.to_string(),
            platforms: platforms.iter().map(|p| (*p).to_string()).collect(),
            ..Default::default()
        }
    }

    /// The same entry with the manager its author named, the shape a module
    /// takes when it declares one name under two managers.
    fn declared_under(name: &str, manager: &str) -> cfgd_core::config::ModulePackageEntry {
        cfgd_core::config::ModulePackageEntry {
            name: name.to_string(),
            prefer: vec![manager.to_string()],
            ..Default::default()
        }
    }

    /// One name declared twice under two managers is two rows with two
    /// verdicts. Keyed by name alone, the second resolution overwrote the
    /// first and both rows rendered the same manager.
    #[test]
    fn two_declarations_of_one_name_each_keep_their_own_manager() {
        let mut scanned = std::collections::HashMap::new();
        scanned.insert(
            "docker".to_string(),
            std::collections::VecDeque::from(vec![
                ("brew".to_string(), ModulePackagePresence::Installed),
                ("brew-cask".to_string(), ModulePackagePresence::NotInstalled),
            ]),
        );

        let rows = join_package_state(
            &[declared("docker", &[]), declared("docker", &[])],
            &mut scanned,
            Platform::current(),
            "test-mod",
            &std::collections::HashMap::new(),
            None,
        );

        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].manager.as_deref(), Some("brew"));
        assert_eq!(rows[0].state, ModulePackagePresence::Installed);
        assert_eq!(rows[1].manager.as_deref(), Some("brew-cask"));
        assert_eq!(rows[1].state, ModulePackagePresence::NotInstalled);
    }

    /// A `NotScanned` seed jumps to a later verdict only for ITS OWN manager:
    /// one name declared twice, first `prefer: [script]` (seeded `NotScanned`
    /// by the scan) and second under `brew` (seeded `Installed`), keeps
    /// `script` on row 1 and `brew` on row 2 — the order rule above — rather
    /// than handing row 1 its sibling's manager and verdict.
    #[test]
    fn a_not_scanned_seed_never_takes_a_same_named_siblings_verdict_under_another_manager() {
        let mut scanned = std::collections::HashMap::new();
        scanned.insert(
            "tool".to_string(),
            std::collections::VecDeque::from(vec![
                ("script".to_string(), ModulePackagePresence::NotScanned),
                ("brew".to_string(), ModulePackagePresence::Installed),
            ]),
        );

        let rows = join_package_state(
            &[declared("tool", &[]), declared("tool", &[])],
            &mut scanned,
            Platform::current(),
            "test-mod",
            &std::collections::HashMap::new(),
            None,
        );

        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].manager.as_deref(), Some("script"));
        assert_eq!(rows[0].state, ModulePackagePresence::NotScanned);
        assert_eq!(rows[1].manager.as_deref(), Some("brew"));
        assert_eq!(rows[1].state, ModulePackagePresence::Installed);
    }

    /// Nothing asked, and the two rows for one name still read differently:
    /// the manager each entry RESOLVES to goes on its row, through the one
    /// resolver `cfgd module show` reads, so a reader can tell `neovim` under
    /// `brew` from `neovim` under `npm`. Both rows read `◉ neovim — not
    /// scanned` before this, which says nothing about either entry.
    #[test]
    fn an_unscanned_row_names_the_manager_its_entry_resolves_to() {
        let brew = cfgd_core::test_helpers::MockPackageManager::new("brew");
        let npm = cfgd_core::test_helpers::MockPackageManager::new("npm");
        let managers: std::collections::HashMap<String, &dyn cfgd_core::providers::PackageManager> =
            [
                (
                    "brew".to_string(),
                    &brew as &dyn cfgd_core::providers::PackageManager,
                ),
                (
                    "npm".to_string(),
                    &npm as &dyn cfgd_core::providers::PackageManager,
                ),
            ]
            .into_iter()
            .collect();

        let rows = join_package_state(
            &[
                declared_under("neovim", "brew"),
                declared_under("neovim", "npm"),
            ],
            &mut std::collections::HashMap::new(),
            Platform::current(),
            "test-mod",
            &managers,
            None,
        );

        assert_eq!(rows.len(), 2);
        for row in &rows {
            assert_eq!(row.state, ModulePackagePresence::NotScanned);
        }
        assert_eq!(rows[0].manager.as_deref(), Some("brew"));
        assert_eq!(rows[1].manager.as_deref(), Some("npm"));
    }

    /// A bare entry names the manager that already HOLDS it, not the manager
    /// this platform installs by default: which manager has a package is part
    /// of what resolution means, and `cfgd module show` resolves against the
    /// same installed state. Resolved without it, the row named the platform
    /// default while `module show` named the holder, for one package.
    #[test]
    fn an_unscanned_bare_entry_names_the_manager_that_holds_it() {
        let apt = cfgd_core::test_helpers::MockPackageManager::new("apt");
        let npm = cfgd_core::test_helpers::MockPackageManager::new("npm").with_installed(&["fd"]);
        let managers: std::collections::HashMap<String, &dyn cfgd_core::providers::PackageManager> =
            [
                (
                    "apt".to_string(),
                    &apt as &dyn cfgd_core::providers::PackageManager,
                ),
                (
                    "npm".to_string(),
                    &npm as &dyn cfgd_core::providers::PackageManager,
                ),
            ]
            .into_iter()
            .collect();
        let printer = cfgd_core::test_helpers::test_printer();
        let state = cfgd_core::test_helpers::test_state();
        let installed = cfgd_core::test_helpers::test_package_context(&printer, &state);

        let rows = join_package_state(
            &[declared("fd", &[])],
            &mut std::collections::HashMap::new(),
            Platform::current(),
            "test-mod",
            &managers,
            Some(&installed),
        );

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, ModulePackagePresence::NotScanned);
        assert_eq!(rows[0].manager.as_deref(), Some("npm"));

        // And the holder is what the context ADDS: with none in hand the same
        // entry falls to whatever this platform installs by default.
        let blind = join_package_state(
            &[declared("fd", &[])],
            &mut std::collections::HashMap::new(),
            Platform::current(),
            "test-mod",
            &managers,
            None,
        );
        assert_ne!(
            blind[0].manager.as_deref(),
            Some("npm"),
            "the holder is only knowable from the installed state"
        );
    }

    /// A gated entry resolved to nothing, so it must not consume the verdict
    /// its same-named sibling earned.
    #[test]
    fn a_gated_declaration_does_not_consume_its_siblings_verdict() {
        let mut scanned = std::collections::HashMap::new();
        scanned.insert(
            "docker".to_string(),
            std::collections::VecDeque::from(vec![(
                "brew".to_string(),
                ModulePackagePresence::Installed,
            )]),
        );

        let rows = join_package_state(
            &[declared("docker", &["plan9"]), declared("docker", &[])],
            &mut scanned,
            Platform::current(),
            "test-mod",
            &std::collections::HashMap::new(),
            None,
        );

        assert_eq!(rows[0].state, ModulePackagePresence::PlatformSkipped);
        assert_eq!(rows[0].manager, None);
        assert_eq!(rows[1].manager.as_deref(), Some("brew"));
        assert_eq!(rows[1].state, ModulePackagePresence::Installed);
    }

    /// A declared package naming a manager this host holds is an installed row
    /// carrying the one composer's sentence and the judgment behind it.
    ///
    /// The row states presence, which stays true below the floor, so the
    /// verdict a reader acts on lives in `met` and the words come from
    /// `HeldManager::clause`. Asserted against the composer over the real
    /// resolution, because the bytes this surface shows were typed by hand
    /// once and promised a raise the resolution never named.
    #[test]
    fn a_held_managers_floor_judgment_rides_on_its_status_row() {
        let cargo = cfgd_core::test_helpers::MockPackageManager::new("cargo")
            .offering("cargo", "1.75")
            .reporting_version("1.80");
        let managers: std::collections::HashMap<String, &dyn cfgd_core::providers::PackageManager> =
            [(
                "cargo".to_string(),
                &cargo as &dyn cfgd_core::providers::PackageManager,
            )]
            .into_iter()
            .collect();
        let mut entry = declared_under("cargo", "cargo");
        entry.min_version = Some("1.85".to_string());

        let mut rows = join_package_state(
            &[entry],
            &mut std::collections::HashMap::new(),
            Platform::current(),
            "rust",
            &managers,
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
        assert_eq!(rows[0].manager.as_deref(), Some("cargo"));
        assert_eq!(rows[0].state, ModulePackagePresence::Installed);
        let held = rows[0]
            .held
            .as_ref()
            .unwrap_or_else(|| panic!("the row carries the floor answer: {:?}", rows[0].state));
        assert_eq!(held.clause, expected);
        assert!(
            !held.met,
            "a manager below its declared floor has not met it"
        );
        // The two operands the sentence compares also travel as fields, under
        // the names `cfgd module show` already publishes: a consumer deciding
        // how far short a host is should read numbers and parse no prose, and
        // two surfaces answering one question in different shapes is the drift
        // this half pins.
        assert_eq!(
            held.version.as_deref(),
            Some("1.80"),
            "the row states what the binary reported"
        );
        assert_eq!(
            held.min_version, "1.85",
            "and the floor it was judged against"
        );
        // Serialized where the documentation says to look for it: a consumer
        // reaches these numbers down `packageState[].held`, so a rename
        // anywhere along that path breaks the promise even while the inner
        // struct still serializes. The route a floor nothing met would take is
        // published beside them, down its own documented path, and is added
        // here as a row of its own because this host holds the manager and so
        // can never produce one.
        let routed = ModulePackageStatus {
            route: Some(FloorRoute {
                clause: crate::cli::tests::floor_route_clause(),
            }),
            held: None,
            name: "ripgrep".to_string(),
            manager: None,
            state: ModulePackagePresence::NotScanned,
        };
        let published = ModuleStatus {
            packages_hash: None,
            files_hash: None,
            commit: None,
            integrity: None,
            name: "rust".to_string(),
            packages: 2,
            files: 0,
            env: 0,
            aliases: 0,
            scripts: Vec::new(),
            system: Vec::new(),
            depends: Vec::new(),
            declared: cfgd_core::modules::ModuleSurfaces::default(),
            status: "installed".to_string(),
            last_applied: None,
            scope: None,
            package_state: vec![rows.remove(0), routed],
            deployed_files: Vec::new(),
            drift_checked_live: true,
            last_scan_at: None,
            scoped_scans: Default::default(),
            system_errors: Vec::new(),
            standing: Vec::new(),
            drift: Vec::new(),
        };
        let wire = serde_json::to_value(&published).expect("the status payload serializes");
        assert_eq!(
            wire["packageState"][0]["held"]["version"], "1.80",
            "under the name module show publishes"
        );
        assert_eq!(
            wire["packageState"][0]["held"]["minVersion"], "1.85",
            "and so does the floor"
        );
        assert_eq!(
            wire["packageState"][1]["route"]["clause"],
            serde_json::Value::String(crate::cli::tests::floor_route_clause()),
            "and a route rides under the key path the reference documents"
        );
    }

    /// A package the module's own `platforms` gate rules out is not "not
    /// scanned" — nobody was ever going to look. `cfgd module show` says
    /// `skipped (platform filter)` for the same package, and two surfaces
    /// answering one question differently is the drift this pins.
    #[test]
    fn a_platform_gated_package_reads_skipped_not_unscanned() {
        let _pm = crate::cli::registry::PackageManagerFactoryGuard::hermetic_native();
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let config_dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().join("cfgd.yaml");
        std::fs::write(&config_path, CONFIG_YAML).unwrap();
        let profiles_dir = config_dir.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(profiles_dir.join("default.yaml"), PROFILE_WITH_MODULE_YAML).unwrap();
        let mod_dir = config_dir.path().join("modules").join("test-mod");
        std::fs::create_dir_all(&mod_dir).unwrap();
        // `plan9` is no OS, distro or arch cfgd targets, so the gate closes on
        // every host the suite runs on.
        std::fs::write(
            mod_dir.join("module.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: test-mod\nspec:\n  packages:\n    - name: ripgrep\n    - name: plan9-only\n      platforms:\n        - plan9\n",
        )
        .unwrap();

        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, buf) = test_printers();
        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "test-mod",
            false,
            false,
            ModuleStatusView::Inventory {
                masking: crate::cli::EnvValueMasking::default(),
            },
        )
        .unwrap();
        drop(printer);

        let output = cfgd_core::test_helpers::captured_text(&buf);
        let gated = output
            .lines()
            .find(|l| l.contains("plan9-only"))
            .unwrap_or_else(|| panic!("gated package must render a row, got:\n{output}"));
        assert!(
            gated.contains(PLATFORM_SKIPPED),
            "gated package must read the platform-filter wording, got: {gated}"
        );
        let ungated = output
            .lines()
            .find(|l| l.contains("ripgrep"))
            .unwrap_or_else(|| panic!("ungated package must render a row, got:\n{output}"));
        assert!(
            ungated.contains(NOT_SCANNED),
            "an ungated package with no scan still reads not scanned, got: {ungated}"
        );
    }

    /// The whole shape of the bug: a module whose declared packages the machine
    /// already holds plans nothing, so `Reconciler::apply` — the only writer of
    /// `module_state` — never runs. The run must still record the module, or
    /// `cfgd status` and `cfgd module list` both call a fully converged module
    /// `NotApplied` forever.
    #[test]
    fn a_converged_module_apply_still_records_the_module_as_applied() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let config_dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().join("cfgd.yaml");
        std::fs::write(&config_path, CONFIG_YAML).unwrap();
        let profiles_dir = config_dir.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        // `fakemgr` reports itself present and reports `ripgrep` installed —
        // `echo` runs on every host cfgd targets, so the fixture describes the
        // same machine everywhere and no real package manager is reached.
        std::fs::write(
            profiles_dir.join("default.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules:\n    - test-mod\n  packages:\n    custom:\n      - name: fakemgr\n        check: echo ok\n        listInstalled: echo ripgrep\n        install: echo install\n        uninstall: echo uninstall\n",
        )
        .unwrap();
        let mod_dir = config_dir.path().join("modules").join("test-mod");
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(
            mod_dir.join("module.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: test-mod\nspec:\n  packages:\n    - name: ripgrep\n      prefer:\n        - fakemgr\n",
        )
        .unwrap();

        let cli = test_cli_for(config_path, state_dir.path());
        let (apply_printer, apply_buf) = test_printers();
        let args = crate::cli::ApplyArgs {
            plan: None,
            on_conflict: crate::cli::OnConflict::Ask,
            from: None,
            host_profile: None,
            dry_run: false,
            phase: None,
            yes: true,
            skip: vec![],
            only: vec![],
            module: vec![],
            with_profile: false,
            skip_scripts: false,
            context: "apply".to_string(),
            shell: None,
        };
        crate::cli::RunContext::for_test(&cli, &apply_printer, |run| {
            crate::cli::apply::cmd_apply(run, &args)
        })
        .unwrap();
        drop(apply_printer);
        let applied = cfgd_core::test_helpers::captured_text(&apply_buf);

        let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
        let record = store
            .module_state_by_name("test-mod")
            .unwrap()
            .unwrap_or_else(|| {
                panic!("a converged apply must still record module_state, apply said:\n{applied}")
            });
        assert_eq!(record.status, "installed");
        assert!(
            !record.packages_hash.is_empty(),
            "the recorded packages_hash must describe the declared set, got: {record:?}"
        );

        let (printer, buf) = test_printers();
        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "test-mod",
            false,
            false,
            ModuleStatusView::Compact,
        )
        .unwrap();
        drop(printer);
        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            status_row_reads(&output, "Applied") && !output.contains("NotApplied"),
            "a converged module must not report itself unapplied, got: {output}"
        );
    }

    /// The inverse of the converged-apply case above: a `--skip` that empties
    /// an otherwise non-empty plan must
    /// not record the module as installed. `fakemgr` here reports the package
    /// absent, so the plan holds a real install action before filtering; the
    /// skip token removes it entirely, leaving a machine that is NOT
    /// converged with nothing left to apply. Recording `module_state` from
    /// that emptied plan would claim a package the machine never received.
    #[test]
    fn a_filter_emptied_plan_does_not_record_the_module_as_applied() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let config_dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().join("cfgd.yaml");
        std::fs::write(&config_path, CONFIG_YAML).unwrap();
        let profiles_dir = config_dir.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        // `fakemgr` reports the package absent, so the reconciler plans a real
        // install before any filter runs.
        std::fs::write(
            profiles_dir.join("default.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules:\n    - test-mod\n  packages:\n    custom:\n      - name: fakemgr\n        check: echo ok\n        listInstalled: echo none\n        install: echo install\n        uninstall: echo uninstall\n",
        )
        .unwrap();
        let mod_dir = config_dir.path().join("modules").join("test-mod");
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(
            mod_dir.join("module.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: test-mod\nspec:\n  packages:\n    - name: ripgrep\n      prefer:\n        - fakemgr\n",
        )
        .unwrap();

        let cli = test_cli_for(config_path, state_dir.path());
        let (apply_printer, apply_buf) = test_printers();
        let args = crate::cli::ApplyArgs {
            plan: None,
            on_conflict: crate::cli::OnConflict::Ask,
            from: None,
            host_profile: None,
            dry_run: false,
            phase: None,
            yes: true,
            skip: vec!["module:test-mod".to_string()],
            only: vec![],
            module: vec![],
            with_profile: false,
            skip_scripts: false,
            context: "apply".to_string(),
            shell: None,
        };
        crate::cli::RunContext::for_test(&cli, &apply_printer, |run| {
            crate::cli::apply::cmd_apply(run, &args)
        })
        .unwrap();
        drop(apply_printer);
        let applied = cfgd_core::test_helpers::captured_text(&apply_buf);

        let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
        assert!(
            store.module_state_by_name("test-mod").unwrap().is_none(),
            "a --skip that empties the plan must not mint a converged \
             module_state row for a module the machine never applied, \
             apply said:\n{applied}"
        );
    }

    #[test]
    fn cmd_status_module_without_state_record_reads_not_applied() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let (_cfg_dir, state_dir, config_path) = setup_env_with_module();

        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, buf) = test_printers();

        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "test-mod",
            false,
            false,
            ModuleStatusView::Compact,
        )
        .unwrap();
        drop(printer);

        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            output.contains("NotApplied"),
            "no state-store record should produce 'NotApplied', got: {output}"
        );
    }

    #[test]
    fn cmd_status_module_renders_deployed_files_section() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let (_cfg_dir, state_dir, config_path) = setup_env_with_module();

        // Materialize an existing deployed file so the path-exists branch runs
        // (and a separate missing-file path so the error-line branch runs).
        let real_file = tmp_home.path().join("real.conf");
        std::fs::write(&real_file, b"x").unwrap();

        let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
        let apply_id = store
            .record_apply("default", "h", ApplyStatus::Success, None)
            .unwrap();
        store
            .upsert_module_file(
                "test-mod",
                &cfgd_core::to_posix_fs_key(&real_file),
                "hash-exists",
                "copy",
                apply_id,
            )
            .unwrap();
        store
            .upsert_module_file(
                "test-mod",
                "/nonexistent/missing.conf",
                "hash-missing",
                "copy",
                apply_id,
            )
            .unwrap();

        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, buf) = test_printers();

        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "test-mod",
            false,
            false,
            ModuleStatusView::Inventory {
                masking: crate::cli::EnvValueMasking::default(),
            },
        )
        .unwrap();
        drop(printer);

        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            output.contains("Deployed Files"),
            "deployed files section should be present, got: {output}"
        );
        // The row folds the test home to `~/`, like every display slot.
        assert!(
            output.contains(&cfgd_core::fold_home_in_text(&cfgd_core::to_posix_string(
                &real_file
            ))),
            "existing file should appear, got: {output}"
        );
        assert!(
            output.contains("/nonexistent/missing.conf") && output.contains("— missing"),
            "missing file should be flagged, got: {output}"
        );
        // No scan ran, so the present file's CONTENT is unchecked and the row
        // must say that rather than claim health `Path::exists` cannot back.
        let shown = cfgd_core::fold_home_in_text(&cfgd_core::to_posix_string(&real_file));
        let present_row = output
            .lines()
            .find(|l| l.contains(&shown))
            .unwrap_or_else(|| panic!("no row for the present file: {output}"));
        assert!(
            present_row.contains(NOT_SCANNED) && !present_row.contains('✓'),
            "an unscanned present file must not read converged: {present_row}"
        );
    }

    #[test]
    fn cmd_status_module_known_module_json_shape() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let (_cfg_dir, state_dir, config_path) = setup_env_with_module();

        let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
        store
            .upsert_module_state("test-mod", None, "pkgh", "fileh", None, "installed")
            .unwrap();

        let mut cli = test_cli_for(config_path, state_dir.path());
        cli.output = OutputFormatArg(cfgd_core::output::OutputFormat::Json);
        let (printer, buf) = test_printers_json();

        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "test-mod",
            false,
            false,
            ModuleStatusView::Compact,
        )
        .unwrap();
        drop(printer);

        let captured = cfgd_core::test_helpers::captured_text(&buf);
        let parsed: serde_json::Value = serde_json::from_str(captured.trim())
            .unwrap_or_else(|e| panic!("invalid JSON: {e}, got: {captured}"));
        assert_eq!(parsed["name"], "test-mod");
        assert_eq!(parsed["packages"], 1);
        assert_eq!(parsed["files"], 0);
        assert_eq!(parsed["status"], "installed");
        assert!(
            parsed["lastApplied"].is_string(),
            "lastApplied should be the installed_at timestamp, got: {parsed}"
        );
        assert!(parsed["depends"].is_array());
    }

    /// A module whose one declared file already matches its deployed copy, so
    /// a live scan of it finds nothing and the only thing left to observe is
    /// what the payload SAYS about having scanned.
    ///
    /// Held as a struct rather than returned loose because every field is a
    /// live guard: dropping a `TempDir` deletes the tree the run is reading,
    /// and dropping the home guard hands the run the real `$HOME`.
    struct ConvergedModuleEnv {
        config_path: std::path::PathBuf,
        state_dir: tempfile::TempDir,
        target: std::path::PathBuf,
        _config_dir: tempfile::TempDir,
        _target_dir: tempfile::TempDir,
        _home: cfgd_core::TestHomeGuard,
    }

    fn converged_module_env() -> ConvergedModuleEnv {
        module_env_with("same content\n", TEST_MOD_WITHOUT_PACKAGES)
    }

    /// The `test-mod` document declaring no package, its target spelled
    /// `__TARGET__` for [`module_env_with`] to fill.
    const TEST_MOD_WITHOUT_PACKAGES: &str = "apiVersion: cfgd.io/v1alpha1\nkind: Module\n\
        metadata:\n  name: test-mod\nspec:\n  packages: []\n  files:\n\
        \x20   - source: conf\n      target: __TARGET__\n";

    /// `converged_module_env` with the two knobs the state-rendering tests
    /// turn: what the deployed target actually holds (content identical to the
    /// module's source converges, anything else is content drift), and the
    /// whole `module.yaml`, whose `__TARGET__` names the deployed target. The
    /// document is a complete literal so a walk reading test fixtures parses
    /// the packages the test declares.
    fn module_env_with(target_content: &str, module_yaml: &str) -> ConvergedModuleEnv {
        let tmp_home = tempfile::tempdir().unwrap();
        let home = cfgd_core::with_test_home_guard(tmp_home.path());
        let config_dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let target_dir = tempfile::tempdir().unwrap();
        let target = target_dir.path().join("converged.conf");
        std::fs::write(&target, target_content).unwrap();

        let config_path = config_dir.path().join("cfgd.yaml");
        std::fs::write(&config_path, CONFIG_YAML).unwrap();
        let profiles_dir = config_dir.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(profiles_dir.join("default.yaml"), PROFILE_WITH_MODULE_YAML).unwrap();
        let mod_dir = config_dir.path().join("modules").join("test-mod");
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(mod_dir.join("conf"), "same content\n").unwrap();
        let module_yaml = module_yaml.replace("__TARGET__", &cfgd_core::to_posix_string(&target));
        std::fs::write(mod_dir.join("module.yaml"), module_yaml).unwrap();

        ConvergedModuleEnv {
            config_path,
            state_dir,
            target,
            _config_dir: config_dir,
            _target_dir: target_dir,
            _home: home,
        }
    }

    /// Record `target` as a file this module deployed, so the Deployed Files
    /// section has a row to state a verdict about.
    fn record_deployed(env: &ConvergedModuleEnv) {
        let store = open_state_store(Some(env.state_dir.path()), cfgd_core::Scope::User).unwrap();
        let apply_id = store
            .record_apply("default", "h", ApplyStatus::Success, None)
            .unwrap();
        store
            .upsert_module_file(
                "test-mod",
                &cfgd_core::to_posix_fs_key(&env.target),
                "hash-deployed",
                "copy",
                apply_id,
            )
            .unwrap();
    }

    /// Everything the report says under its `Deployed Files` heading.
    fn deployed_files_section(output: &str) -> &str {
        output
            .split_once("Deployed Files")
            .unwrap_or_else(|| panic!("no Deployed Files section: {output}"))
            .1
    }

    /// A file whose content drifted carries that verdict on its own Deployed
    /// Files row. It is present on disk, so the bare `Path::exists` check this
    /// row used to be rendered it converged — beside, in the compact view, its
    /// own drift finding.
    #[test]
    fn cmd_status_module_drifted_file_is_never_ok_under_deployed_files() {
        let env = module_env_with("tampered\n", TEST_MOD_WITHOUT_PACKAGES);
        record_deployed(&env);

        let cli = test_cli_for(env.config_path.clone(), env.state_dir.path());
        let (printer, buf) = test_printers();
        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "test-mod",
            false,
            true,
            ModuleStatusView::Inventory {
                masking: crate::cli::EnvValueMasking::default(),
            },
        )
        .unwrap();
        drop(printer);

        let out = cfgd_core::test_helpers::captured_text(&buf);
        let deployed = deployed_files_section(&out);
        let path = cfgd_core::to_posix_string(&env.target);
        let row = deployed
            .lines()
            .find(|l| l.contains(&path))
            .unwrap_or_else(|| panic!("no deployed row for {path}: {out}"));
        assert!(
            row.contains("content differs"),
            "the row must carry the cause the scan found, not a bare presence check: {row}"
        );
        assert!(
            !row.contains('✓'),
            "a drifted file must not render converged: {row}"
        );
    }

    /// The same module with nothing tampered: the row reads converged, so the
    /// drift marking above is a verdict rather than a constant.
    #[test]
    fn cmd_status_module_converged_file_reads_deployed_after_a_scan() {
        let env = converged_module_env();
        record_deployed(&env);

        let cli = test_cli_for(env.config_path.clone(), env.state_dir.path());
        let (printer, buf) = test_printers();
        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "test-mod",
            false,
            true,
            ModuleStatusView::Inventory {
                masking: crate::cli::EnvValueMasking::default(),
            },
        )
        .unwrap();
        drop(printer);

        let out = cfgd_core::test_helpers::captured_text(&buf);
        let deployed = deployed_files_section(&out);
        let path = cfgd_core::to_posix_string(&env.target);
        let row = deployed
            .lines()
            .find(|l| l.contains(&path))
            .unwrap_or_else(|| panic!("no deployed row for {path}: {out}"));
        assert!(
            row.contains('✓') && !row.contains("content differs"),
            "a scanned, converged file must read converged: {row}"
        );
    }

    /// P1: the packages phase has a STATE presentation, not just a declared
    /// count. A `script` package is the deterministic arm — no manager can be
    /// asked about it on any host — so the row names the manager that would
    /// have answered and says plainly that nothing did.
    #[test]
    fn cmd_status_module_scan_renders_package_state_per_declared_package() {
        let env = module_env_with(
            "same content\n",
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: test-mod\nspec:\n\
             \x20 packages:\n    - name: rustup\n      prefer:\n        - script\n\
             \x20     script: \"true\"\n  files:\n    - source: conf\n      target: __TARGET__\n",
        );
        let cli = test_cli_for(env.config_path.clone(), env.state_dir.path());
        let (printer, buf) = test_printers();
        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "test-mod",
            false,
            true,
            ModuleStatusView::Inventory {
                masking: crate::cli::EnvValueMasking::default(),
            },
        )
        .unwrap();
        drop(printer);

        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            out.contains("\nPackages\n"),
            "the packages phase must have a section of its own: {out}"
        );
        let row = out
            .lines()
            .find(|l| l.contains("rustup"))
            .unwrap_or_else(|| panic!("no package row: {out}"));
        assert!(
            row.contains(NOT_SCANNED) && row.contains("(script)"),
            "the row must name the manager and the verdict it gave: {row}"
        );
    }

    /// Without `--scan` the section still stands — a declared package with no
    /// state is still a package the apply installed — and every row says
    /// nothing asked, rather than borrowing the ✓ a scan would have earned.
    #[test]
    fn cmd_status_module_without_scan_lists_declared_packages_as_unscanned() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let (_cfg_dir, state_dir, config_path) = setup_env_with_module();

        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, buf) = test_printers();
        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "test-mod",
            false,
            false,
            ModuleStatusView::Inventory {
                masking: crate::cli::EnvValueMasking::default(),
            },
        )
        .unwrap();
        drop(printer);

        let out = cfgd_core::test_helpers::captured_text(&buf);
        let row = out
            .lines()
            .find(|l| l.contains("ripgrep"))
            .unwrap_or_else(|| panic!("the declared package must appear: {out}"));
        assert!(
            row.contains(NOT_SCANNED) && !row.contains('✓'),
            "an unscanned package must not read installed: {row}"
        );
    }

    /// A declared alias and env var with no check standing behind them:
    /// `Packages` and `Deployed Files` already degrade an unchecked
    /// declaration to `not scanned` (the two pins above), but `Shell` rendered
    /// every row `Role::Ok` regardless — the same doctrine
    /// (`no_recorded_verdict_claims_a_check_that_never_ran`) extended to every
    /// inventory row: a row reporting a bare declaration renders as a
    /// declaration, never a verdict it never earned.
    ///
    /// The module declares a `postApply` hook too, and this report names it
    /// nowhere: a script is never checked, so the one honest thing to say
    /// about it is nothing.
    #[test]
    fn no_declared_inventory_row_wears_a_verdict_glyph() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let (config_dir, state_dir, config_path) = setup_env_with_module();
        std::fs::write(
            config_dir
                .path()
                .join("modules")
                .join("test-mod")
                .join("module.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: test-mod\n\
             spec:\n  env:\n    - name: EDITOR\n      value: nvim\n  aliases:\n    \
             - name: ll\n      command: ls -la\n  scripts:\n    postApply:\n      \
             - echo hello\n",
        )
        .unwrap();

        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, buf) = test_printers();
        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "test-mod",
            false,
            false,
            ModuleStatusView::Inventory {
                masking: crate::cli::EnvValueMasking::default(),
            },
        )
        .unwrap();
        drop(printer);

        let out = cfgd_core::test_helpers::captured_text(&buf);
        let shell_onward = out
            .split_once("\nShell\n")
            .unwrap_or_else(|| panic!("no Shell section: {out}"))
            .1;
        assert!(
            shell_onward.contains("EDITOR") && shell_onward.contains("ll"),
            "every declared item must still be named: {shell_onward}"
        );
        assert!(
            !out.contains("postApply") && !out.contains("Scripts"),
            "a declared script is not a fact this report states: {out}"
        );
        assert!(
            !shell_onward.contains('✓'),
            "a declared-only row with nothing checked must not wear a verdict \
             glyph: {shell_onward}"
        );
    }

    /// `--scan` without `-e` scans, and the payload must say so.
    ///
    /// The two flags are separate now, and every other module test passes them
    /// together — which is exactly the pairing under which a payload reporting
    /// the WRONG one of the two still reads correct. A consumer differencing
    /// an empty `drift` array has only this flag to tell "checked, and the
    /// machine is clean" from "never checked".
    #[test]
    fn cmd_status_module_scan_without_exit_code_reports_the_scan_it_ran() {
        let env = converged_module_env();
        let mut cli = test_cli_for(env.config_path.clone(), env.state_dir.path());
        cli.output = OutputFormatArg(cfgd_core::output::OutputFormat::Json);
        let (printer, buf) = test_printers_json();

        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "test-mod",
            false,
            true,
            ModuleStatusView::Compact,
        )
        .unwrap();
        drop(printer);

        let captured = cfgd_core::test_helpers::captured_text(&buf);
        let parsed: serde_json::Value = serde_json::from_str(captured.trim())
            .unwrap_or_else(|e| panic!("invalid JSON: {e}, got: {captured}"));
        assert_eq!(
            parsed["driftCheckedLive"], true,
            "`--scan` ran the live scan, so the payload must not report otherwise: {parsed}"
        );
        assert_eq!(
            parsed["drift"],
            serde_json::json!([]),
            "a converged module's live scan must find nothing, got: {parsed}"
        );
    }

    // The drift-catching, exit(5) branch is proven by the real subprocess in
    // `tests/cli_integration.rs::status_module_exit_code_catches_module_file_drift`.
    // This test proves the complementary path: a converged module's live scan
    // finds nothing, so `--exit-code` returns Ok and asks for no exit.
    #[test]
    fn cmd_status_module_exit_code_true_no_drift_returns_ok() {
        let env = converged_module_env();
        let mut cli = test_cli_for(env.config_path.clone(), env.state_dir.path());
        cli.output = OutputFormatArg(cfgd_core::output::OutputFormat::Json);
        let (printer, buf) = test_printers_json();

        let res = cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "test-mod",
            true,
            true,
            ModuleStatusView::Compact,
        );
        assert!(
            res.is_ok(),
            "exit_code=true with a converged module must return Ok, got: {res:?}"
        );
        drop(printer);

        let captured = cfgd_core::test_helpers::captured_text(&buf);
        let parsed: serde_json::Value = serde_json::from_str(captured.trim())
            .unwrap_or_else(|e| panic!("invalid JSON: {e}, got: {captured}"));
        assert_eq!(
            parsed["driftCheckedLive"], true,
            "exit_code=true must have actually run the live scan, got: {parsed}"
        );
        assert_eq!(
            parsed["drift"],
            serde_json::json!([]),
            "a converged module's live scan must find nothing, got: {parsed}"
        );
    }

    /// The Last Apply block names what the run was scoped to. A profile-scoped
    /// run reads `Profile`; an isolated one reads `Scope`, because
    /// `module:nvim` is not a profile and labelling it as one names a profile
    /// nothing has. A store written by an older cfgd still holds the
    /// `unknown` placeholder, which renders as no row at all.
    #[test]
    fn a_recorded_scope_is_labelled_by_what_it_names() {
        assert_eq!(
            super::recorded_scope_row("module:nvim"),
            Some(("Scope", "module:nvim"))
        );
        assert_eq!(
            super::recorded_scope_row("module:nvim, module:zsh"),
            Some(("Scope", "module:nvim, module:zsh"))
        );
        assert_eq!(super::recorded_scope_row("base"), Some(("Profile", "base")));
        assert_eq!(super::recorded_scope_row("unknown"), None);
        assert_eq!(super::recorded_scope_row(""), None);
    }

    fn module_status_with_scope(scope: Option<&str>) -> ModuleStatus {
        ModuleStatus {
            packages_hash: None,
            files_hash: None,
            commit: None,
            integrity: None,
            name: "nvim".into(),
            packages: 0,
            files: 0,
            env: 0,
            aliases: 0,
            scripts: Vec::new(),
            declared: cfgd_core::modules::ModuleSurfaces::default(),
            system: Vec::new(),
            depends: Vec::new(),
            status: cfgd_core::state::MODULE_STATUS_INSTALLED.to_string(),
            last_applied: Some("2026-05-14T10:00:00Z".into()),
            scope: scope.map(str::to_string),
            package_state: Vec::new(),
            deployed_files: Vec::new(),
            drift: Vec::new(),
            drift_checked_live: false,
            system_errors: Vec::new(),
            standing: Vec::new(),
            last_scan_at: None,
            scoped_scans: Default::default(),
        }
    }

    /// Two hours after the fixture's `last_applied`, so the rendered age is a
    /// fixed `2h ago` rather than moving with the suite's clock.
    const MODULE_STATUS_NOW: &str = "2026-05-14T12:00:00Z";

    fn module_status_render(scope: Option<&str>) -> String {
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        printer.emit(build_module_status_doc(
            &module_status_with_scope(scope),
            ModuleStatusView::Compact,
            MODULE_STATUS_NOW,
        ));
        drop(printer);
        cfgd_core::test_helpers::captured_text(&buf)
    }

    /// The `Status` row leads a module's report — nothing between it and the
    /// recorded `Last Applied`.
    ///
    /// No `Scope` row sits under it: a scoped command never echoes its
    /// invocation-named scope back as an annotation, so `cfgd status nvim`
    /// naming `module:nvim` would tell the reader only what they had just
    /// typed. The recorded scope stays in `-o json`.
    #[test]
    fn the_status_row_leads_a_module_report() {
        for recorded in [Some("module:nvim"), Some("base"), Some(""), None] {
            let out = module_status_render(recorded);
            assert!(
                !out.contains("Scope"),
                "no Scope row for a recorded {recorded:?}: {out}"
            );
        }

        let out = module_status_render(Some("module:nvim"));
        // `Status: nvim` is the heading, so the Status ROW is the one indented
        // under it — the first line whose trimmed text opens on the key alone.
        let status = out
            .lines()
            .position(|l| l.trim_start().starts_with("Status "))
            .unwrap_or_else(|| panic!("the Status row renders: {out}"));
        let last_applied = out
            .lines()
            .position(|l| l.trim_start().starts_with("Last Applied"))
            .unwrap_or_else(|| panic!("the Last Applied row renders: {out}"));
        assert!(status < last_applied, "Status, then Last Applied: {out}");
        assert!(
            !out.contains("Scope"),
            "a report the invocation scoped names no Scope row: {out}"
        );
    }

    /// The payload gains a field only when there is a scope to state, so every
    /// reader of a profile-wide module report sees the object it always saw
    /// rather than a new `null` key.
    #[test]
    fn a_scopeless_module_payload_carries_no_scope_key() {
        let absent = serde_json::to_value(module_status_with_scope(None))
            .expect("a module status serializes");
        assert!(
            absent.get("scope").is_none(),
            "no scope key without a scope: {absent}"
        );

        let present = serde_json::to_value(module_status_with_scope(Some("module:nvim")))
            .expect("a module status serializes");
        assert_eq!(
            present.get("scope").and_then(serde_json::Value::as_str),
            Some("module:nvim"),
            "an isolated run's scope reaches the payload: {present}"
        );
    }

    /// Config dir + state dir whose profile manages ONE file, applied for
    /// real, so the machine holds a target cfgd itself wrote — the fixture
    /// every record-fed drift pin below starts from.
    fn applied_managed_file_env(
        home: &std::path::Path,
    ) -> (tempfile::TempDir, tempfile::TempDir, std::path::PathBuf) {
        let config_dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().join("cfgd.yaml");
        std::fs::write(&config_path, CONFIG_YAML).unwrap();
        let files_dir = config_dir.path().join("files");
        std::fs::create_dir_all(&files_dir).unwrap();
        std::fs::write(files_dir.join("managed.txt"), "declared content\n").unwrap();
        let target = home.join("deployed.txt");
        let profiles_dir = config_dir.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(
            profiles_dir.join("default.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  files:\n    managed:\n      - source: files/managed.txt\n        target: {}\n        strategy: Copy\n",
                cfgd_core::to_posix_string(&target)
            ),
        )
        .unwrap();
        std::fs::create_dir_all(config_dir.path().join("modules")).unwrap();

        let cli = test_cli_for(config_path.clone(), state_dir.path());
        let args = crate::cli::ApplyArgs {
            plan: None,
            on_conflict: crate::cli::OnConflict::Ask,
            from: None,
            host_profile: None,
            dry_run: false,
            phase: None,
            yes: true,
            skip: vec![],
            only: vec![],
            module: vec![],
            with_profile: false,
            skip_scripts: false,
            context: "apply".to_string(),
            shell: None,
        };
        let printer = cfgd_core::test_helpers::test_printer();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            crate::cli::apply::cmd_apply(run, &args)
        })
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "declared content\n",
            "the fixture's apply must deploy the managed file"
        );
        (config_dir, state_dir, config_path)
    }

    /// A drift a live check finds is a fact the record keeps: `cfgd diff`
    /// records every finding as a `drift_events` row, so the next plain
    /// `cfgd status` — the recorded dashboard, no scan — lists it instead of
    /// claiming a machine the last check saw drifting is clean.
    #[test]
    #[serial_test::serial]
    fn a_drift_a_live_check_finds_is_visible_to_the_next_recorded_status() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let (_config_dir, state_dir, config_path) = applied_managed_file_env(tmp_home.path());
        let target = tmp_home.path().join("deployed.txt");

        std::fs::write(&target, "edited out of band\n").unwrap();

        let cli = test_cli_for(config_path.clone(), state_dir.path());
        let printer = cfgd_core::test_helpers::test_printer();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            crate::cli::diff::cmd_diff(run, None, false)
        })
        .unwrap();

        let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
        let rows = store.unresolved_drift().unwrap();
        assert!(
            rows.iter()
                .any(|e| e.resource_type == "file" && e.resource_id.contains("deployed.txt")),
            "`cfgd diff` must record the file drift it found, got: {rows:?}"
        );

        let (printer, buf) = test_printers();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(run, None, StatusRun::default())
        })
        .unwrap();
        drop(printer);
        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            out.contains("deployed.txt"),
            "the recorded status view must list the drifted file, got: {out}"
        );
        assert!(
            !out.contains("No drift recorded"),
            "a machine the last check saw drifting is not clean, got: {out}"
        );
    }

    /// The resolve half of the same contract: a full live check that no
    /// longer finds a recorded drift proves it healed, so the row resolves
    /// and the next recorded `status` reads clean again.
    #[test]
    #[serial_test::serial]
    fn a_healed_drift_the_next_live_check_clears_from_the_recorded_status() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let (_config_dir, state_dir, config_path) = applied_managed_file_env(tmp_home.path());
        let target = tmp_home.path().join("deployed.txt");

        std::fs::write(&target, "edited out of band\n").unwrap();
        let cli = test_cli_for(config_path.clone(), state_dir.path());
        let printer = cfgd_core::test_helpers::test_printer();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            crate::cli::diff::cmd_diff(run, None, false)
        })
        .unwrap();
        {
            let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
            assert!(
                !store.unresolved_drift().unwrap().is_empty(),
                "the fixture's first diff must record the drift"
            );
        }

        // Heal by hand and check again: the second diff re-finds nothing,
        // which is the evidence the recorded row needs to resolve.
        std::fs::write(&target, "declared content\n").unwrap();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            crate::cli::diff::cmd_diff(run, None, false)
        })
        .unwrap();

        let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
        let rows = store.unresolved_drift().unwrap();
        assert!(
            rows.is_empty(),
            "a full check that re-found nothing must resolve the recorded rows, got: {rows:?}"
        );

        let (printer, buf) = test_printers();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(run, None, StatusRun::default())
        })
        .unwrap();
        drop(printer);
        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            out.contains("Synced") && !out.contains("Drifted"),
            "a healed machine's recorded status must read clean, got: {out}"
        );
        assert!(
            !out.contains("edited out of band"),
            "no healed finding may linger on the recorded view, got: {out}"
        );
    }

    /// A module-scoped scan is evidence about ONE module, not the machine, and
    /// dates itself accordingly: it stamps its own scope, leaves the
    /// machine-wide `last_scan` where a full check left it, resolves no other
    /// module's (or the machine's) recorded rows, and still records and
    /// resolves rows inside its own scope.
    #[test]
    #[serial_test::serial]
    fn a_module_scoped_scan_moves_no_machine_wide_stamp_and_touches_only_its_own_rows() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let config_dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().join("cfgd.yaml");
        std::fs::write(&config_path, CONFIG_YAML).unwrap();
        let profiles_dir = config_dir.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(profiles_dir.join("default.yaml"), PROFILE_WITH_MODULE_YAML).unwrap();
        let mod_dir = config_dir.path().join("modules").join("test-mod");
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(mod_dir.join("conf"), "module content\n").unwrap();
        let module_target = tmp_home.path().join("mod-file.txt");
        std::fs::write(
            mod_dir.join("module.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: test-mod\nspec:\n  files:\n    - source: conf\n      target: {}\n",
                cfgd_core::to_posix_string(&module_target)
            ),
        )
        .unwrap();

        // Rows OUTSIDE the scan's scope: another module's file, and a
        // machine-wide file. A scoped scan may vouch for neither.
        {
            let store =
                cfgd_core::state::StateStore::open(&state_dir.path().join("state.db")).unwrap();
            store
                .record_drift(
                    "module",
                    "other-mod/etc/other.conf",
                    None,
                    Some("x"),
                    "local",
                )
                .unwrap();
            store
                .record_drift("file", "/etc/hosts", None, Some("x"), "local")
                .unwrap();
        }

        let cli = test_cli_for(config_path, state_dir.path());
        let printer = cfgd_core::test_helpers::test_printer();
        // The module target is missing, so the scoped scan FINDS drift.
        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "test-mod",
            false,
            true,
            ModuleStatusView::Compact,
        )
        .unwrap();

        let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
        assert_eq!(
            store.last_scan_at().unwrap(),
            None,
            "one module's scan must not date the machine-wide dashboard"
        );
        assert_eq!(
            store
                .scoped_scan_stamps()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
            vec!["module:test-mod".to_string()],
            "the scan dates the scope it did cover"
        );
        let rows = store.unresolved_drift().unwrap();
        assert!(
            rows.iter()
                .any(|e| e.resource_type == "module" && e.resource_id.starts_with("test-mod/")),
            "the scoped scan must record its own module's finding, got: {rows:?}"
        );
        assert!(
            rows.iter()
                .any(|e| e.resource_id == "other-mod/etc/other.conf"),
            "another module's recorded row must stand, got: {rows:?}"
        );
        assert!(
            rows.iter().any(|e| e.resource_id == "/etc/hosts"),
            "a machine-wide recorded row must stand, got: {rows:?}"
        );

        // Heal the module file and scan again through the OTHER scoped
        // surface (`diff --module`): its own row resolves, the out-of-scope
        // rows still stand, the stamp is still unwritten.
        std::fs::write(&module_target, "module content\n").unwrap();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            crate::cli::diff::cmd_diff(run, Some("test-mod"), false)
        })
        .unwrap();

        let rows = store.unresolved_drift().unwrap();
        assert!(
            !rows
                .iter()
                .any(|e| e.resource_type == "module" && e.resource_id.starts_with("test-mod/")),
            "a scoped check that re-found nothing in its scope must resolve its own rows, got: {rows:?}"
        );
        assert!(
            rows.iter()
                .any(|e| e.resource_id == "other-mod/etc/other.conf")
                && rows.iter().any(|e| e.resource_id == "/etc/hosts"),
            "out-of-scope rows must survive a scoped check, got: {rows:?}"
        );
        assert_eq!(
            store.last_scan_at().unwrap(),
            None,
            "a scoped check must never write the machine-wide stamp"
        );
        assert!(
            store
                .scoped_scan_stamps()
                .unwrap()
                .contains_key("module:test-mod"),
            "the second scoped surface dates its own scope too"
        );
    }

    /// A scoped check stamps EVERY member of the chain it resolved, not just
    /// the module the invocation named: the dependency's rows were re-checked
    /// by the same pass, so its verdicts stand on the same evidence. The
    /// stamps are owner tokens, the grammar every reader looks a scope up by,
    /// and the machine-wide stamp stays unwritten.
    #[test]
    #[serial_test::serial]
    fn a_scoped_scan_stamps_every_member_of_its_chain() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let config_dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().join("cfgd.yaml");
        std::fs::write(&config_path, CONFIG_YAML).unwrap();
        let profiles_dir = config_dir.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(profiles_dir.join("default.yaml"), PROFILE_WITH_MODULE_YAML).unwrap();

        let dep_dir = config_dir.path().join("modules").join("dep-mod");
        std::fs::create_dir_all(&dep_dir).unwrap();
        std::fs::write(dep_dir.join("conf"), "dep content\n").unwrap();
        std::fs::write(
            dep_dir.join("module.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: dep-mod\nspec:\n  files:\n    - source: conf\n      target: {}\n",
                cfgd_core::to_posix_string(tmp_home.path().join("dep-file.txt"))
            ),
        )
        .unwrap();
        let mod_dir = config_dir.path().join("modules").join("test-mod");
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(mod_dir.join("conf"), "module content\n").unwrap();
        std::fs::write(
            mod_dir.join("module.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: test-mod\nspec:\n  depends:\n    - dep-mod\n  files:\n    - source: conf\n      target: {}\n",
                cfgd_core::to_posix_string(tmp_home.path().join("mod-file.txt"))
            ),
        )
        .unwrap();

        let cli = test_cli_for(config_path, state_dir.path());
        let printer = cfgd_core::test_helpers::test_printer();
        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "test-mod",
            false,
            true,
            ModuleStatusView::Compact,
        )
        .unwrap();

        let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
        let stamps = store.scoped_scan_stamps().unwrap();
        for name in ["test-mod", "dep-mod"] {
            let token = cfgd_core::reconciler::Owner::module(name).token();
            assert!(
                stamps.contains_key(&token),
                "`{token}` must be stamped by the scan that re-checked it, got: {stamps:?}"
            );
        }
        assert_eq!(
            store.last_scan_at().unwrap(),
            None,
            "a scoped check must never write the machine-wide stamp"
        );
    }

    /// The full sequence: a recorded row, a scoped scan that heals it,
    /// then the fleet dashboard. The scan resolves every row it found and
    /// writes no machine-wide stamp, so before the scoped stamp existed the
    /// report had nothing left to date itself by and read `drift never
    /// checked` — under rows the same store had just proved clean.
    #[test]
    #[serial_test::serial]
    fn a_scoped_scan_that_heals_everything_still_dates_the_report() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let config_dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().join("cfgd.yaml");
        std::fs::write(&config_path, CONFIG_YAML).unwrap();
        let profiles_dir = config_dir.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(profiles_dir.join("default.yaml"), PROFILE_WITH_MODULE_YAML).unwrap();
        let mod_dir = config_dir.path().join("modules").join("test-mod");
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(mod_dir.join("conf"), "module content\n").unwrap();
        let module_target = tmp_home.path().join("mod-file.txt");
        std::fs::write(&module_target, "module content\n").unwrap();
        std::fs::write(
            mod_dir.join("module.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: test-mod\nspec:\n  files:\n    - source: conf\n      target: {}\n",
                cfgd_core::to_posix_string(&module_target)
            ),
        )
        .unwrap();
        {
            let store =
                cfgd_core::state::StateStore::open(&state_dir.path().join("state.db")).unwrap();
            store
                .record_drift(
                    "module",
                    // The id the scan itself will mint, from the one composer
                    // over a `/`-folded target: a native spelling here matches
                    // no checked id on Windows, so the row would never heal.
                    &super::super::live_drift::module_file_resource_id(
                        "test-mod",
                        &cfgd_core::to_posix_string(&module_target),
                    ),
                    None,
                    Some("x"),
                    "local",
                )
                .unwrap();
        }

        let cli = test_cli_for(config_path, state_dir.path());
        let printer = cfgd_core::test_helpers::test_printer();
        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "test-mod",
            false,
            true,
            ModuleStatusView::Compact,
        )
        .unwrap();

        let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
        assert!(
            store.unresolved_drift().unwrap().is_empty(),
            "the scan healed everything it found, leaving no row to date the report by"
        );
        assert_eq!(store.last_scan_at().unwrap(), None);

        let (printer, buf) = test_printers();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_status(run, None, StatusRun::default())
        })
        .unwrap();
        drop(printer);
        let rendered = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            !rendered.contains("drift never checked"),
            "a scoped scan dates the report it left:\n{rendered}"
        );
        assert!(
            rendered.contains("Component Health (checked "),
            "the heading reads the scoped stamp's age:\n{rendered}"
        );
    }

    /// Drift another surface RECORDED for this module — a daemon tick, `cfgd
    /// diff`, a scoped scan — renders in a plain `status --module` (no
    /// `--scan`), with the recorded wording and the recorded-scan freshness
    /// note, instead of `No drift recorded` over rows the store already
    /// holds. Every producer's id grammar is covered: the scoped scans'
    /// `<module>/<path>` file rows, the daemon's BARE module name (a
    /// whole-module verdict with no file granularity), the `manager:pkgs`
    /// package rows, and the machine-scope `env-var`/`alias` rows a scoped
    /// diff records, each attributed through the one ownership predicate
    /// over the chain the module resolves to. Rows outside the module's
    /// chain stay off the report, and the Deployed Files rows read
    /// the recorded file verdict instead of a `not scanned` the same
    /// invocation's `-o json` contradicts.
    #[test]
    #[serial_test::serial]
    fn a_module_status_shows_its_recorded_drift_without_a_scan() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let config_dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().join("cfgd.yaml");
        std::fs::write(&config_path, CONFIG_YAML).unwrap();
        let profiles_dir = config_dir.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(profiles_dir.join("default.yaml"), PROFILE_WITH_MODULE_YAML).unwrap();
        let mod_dir = config_dir.path().join("modules").join("test-mod");
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(
            mod_dir.join("module.yaml"),
            "apiVersion: cfgd.io/v1alpha1\n\
             kind: Module\n\
             metadata:\n  name: test-mod\n\
             spec:\n  packages:\n    - name: ripgrep\n      prefer: [script]\n      script: \"true\"\n\
             \x20 env:\n    - name: EDITOR\n      value: vim\n\
             \x20 aliases:\n    - name: ll\n      command: ls -l\n",
        )
        .unwrap();

        let module_target = cfgd_core::to_posix_string(tmp_home.path().join("mod-file.txt"));
        {
            let store =
                cfgd_core::state::StateStore::open(&state_dir.path().join("state.db")).unwrap();
            // This module's rows, in both id grammars a producer mints; the
            // file id comes from the real producer so the fixture cannot
            // drift from the trim-and-restore round trip it exercises.
            store
                .record_drift(
                    "module",
                    &super::super::live_drift::module_file_resource_id("test-mod", &module_target),
                    Some("content matches source"),
                    Some("content differs from source"),
                    "local",
                )
                .unwrap();
            store
                .record_drift(
                    "package",
                    "script:ripgrep",
                    Some("installed"),
                    Some("missing"),
                    "local",
                )
                .unwrap();
            // The daemon's whole-module spelling: the BARE module name, no
            // file path, minted from the planned action's resource info.
            store
                .record_drift("module", "test-mod", None, Some("drift detected"), "local")
                .unwrap();
            // A scoped diff's env rows: machine-scope ids, attributed here by
            // the name the module's chain declares.
            store
                .record_drift(
                    "env-var",
                    "EDITOR",
                    Some("current"),
                    Some("missing or changed"),
                    "local",
                )
                .unwrap();
            store
                .record_drift(
                    "alias",
                    "ll",
                    Some("current"),
                    Some("missing or changed"),
                    "local",
                )
                .unwrap();
            // Rows OUTSIDE the module's chain: none may reach the report —
            // another module's file, a bare name that is no chain member, an
            // env var nothing in the chain declares, a machine-wide file row.
            store
                .record_drift(
                    "module",
                    "other-mod/etc/other.conf",
                    None,
                    Some("x"),
                    "local",
                )
                .unwrap();
            store
                .record_drift("module", "stray-mod", None, Some("x"), "local")
                .unwrap();
            store
                .record_drift(
                    "env-var",
                    "PAGER",
                    Some("current"),
                    Some("missing or changed"),
                    "local",
                )
                .unwrap();
            store
                .record_drift("file", "/etc/hosts", None, Some("x"), "local")
                .unwrap();
        }

        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, buf) = test_printers();
        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "test-mod",
            false,
            false,
            ModuleStatusView::Compact,
        )
        .unwrap();
        drop(printer);
        let out = cfgd_core::test_helpers::captured_text(&buf);

        assert!(
            !out.contains("No drift recorded"),
            "recorded module drift must not render as an empty section: {out}"
        );
        assert!(
            out.contains("module:test-mod:files ~/mod-file.txt"),
            "the recorded file finding renders under its owner and surface, \
             the restored root folded to `~/` with no doubled separator: {out}"
        );
        assert!(
            out.contains("ripgrep"),
            "the recorded package finding renders: {out}"
        );
        assert!(
            !out.contains("drift never checked") && out.contains("checked"),
            "the report dates itself from its freshest evidence — the rows \
             just recorded — never `drift never checked` over dated rows: {out}"
        );
        assert!(
            out.lines().any(|l| l.contains("module:test-mod")
                && l.contains("drift detected")
                && !l.contains(":files")),
            "the daemon's bare-name row renders as a whole-module verdict: {out}"
        );
        assert!(
            out.contains("module:test-mod:env EDITOR"),
            "a recorded env row renders under the declaring module: {out}"
        );
        assert!(
            out.contains("module:test-mod:aliases ll"),
            "a recorded alias row renders under the declaring module: {out}"
        );
        assert!(
            out.find("module:test-mod:aliases ll").unwrap()
                < out.find("module:test-mod:env EDITOR").unwrap(),
            "aliases lead env vars, as on every surface naming the pair: {out}"
        );
        assert!(
            !out.contains("other-mod")
                && !out.contains("stray-mod")
                && !out.contains("PAGER")
                && !out.contains("/etc/hosts"),
            "rows outside the module's chain stay off a module report: {out}"
        );
        assert!(
            !out.contains("No drift detected"),
            "an unscanned report may not claim a live verdict: {out}"
        );
        assert!(
            !out.contains(SCAN_HINT),
            "fresh recorded evidence does not re-invite the look it was just \
             handed — the scan hint is stale-gated, as on the fleet report: {out}"
        );
    }

    /// The recorded module-file verdict and the Deployed Files inventory come
    /// from one invocation, so the file's row may not read `not scanned`
    /// while the Drift section (and `-o json`'s `drift`) carries its recorded
    /// finding: the recorded verdict seeds the same `drifted_ids` set a live
    /// scan fills.
    #[test]
    #[serial_test::serial]
    fn a_recorded_file_finding_marks_its_deployed_files_row_drifted() {
        let _pm = crate::cli::registry::PackageManagerFactoryGuard::hermetic_native();
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let config_dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().join("cfgd.yaml");
        std::fs::write(&config_path, CONFIG_YAML).unwrap();
        let profiles_dir = config_dir.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(profiles_dir.join("default.yaml"), PROFILE_WITH_MODULE_YAML).unwrap();
        let mod_dir = config_dir.path().join("modules").join("test-mod");
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(mod_dir.join("module.yaml"), MODULE_YAML).unwrap();

        let target = tmp_home.path().join("mod-file.txt");
        std::fs::write(&target, "deployed\n").unwrap();
        let module_target = cfgd_core::to_posix_string(&target);
        {
            let store =
                cfgd_core::state::StateStore::open(&state_dir.path().join("state.db")).unwrap();
            let apply_id = store
                .record_apply(
                    "default",
                    "hash",
                    cfgd_core::state::ApplyStatus::Success,
                    None,
                )
                .unwrap();
            store
                .upsert_module_file(
                    "test-mod",
                    &module_target,
                    "sha256:x",
                    cfgd_core::config::FileStrategy::Copy.as_str(),
                    apply_id,
                )
                .unwrap();
            store
                .record_drift(
                    "module",
                    &super::super::live_drift::module_file_resource_id("test-mod", &module_target),
                    Some("content matches source"),
                    Some("content differs from source"),
                    "local",
                )
                .unwrap();
        }

        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, buf) = test_printers();
        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "test-mod",
            false,
            false,
            ModuleStatusView::Inventory {
                masking: crate::cli::EnvValueMasking::default(),
            },
        )
        .unwrap();
        drop(printer);
        let out = cfgd_core::test_helpers::captured_text(&buf);

        let file_line = out
            .lines()
            .find(|l| l.contains("mod-file.txt"))
            .unwrap_or_default()
            .to_string();
        assert!(
            !file_line.contains("not scanned"),
            "a file with a recorded finding may not claim nothing looked: {out}"
        );
        assert!(
            file_line.contains("drifted") || file_line.contains("content differs"),
            "the recorded verdict lands on the inventory row: {out}"
        );
    }

    /// The recorded verdicts reach EVERY wide inventory row, not only the
    /// file rows: a recorded package finding seeds the same joined state a
    /// live scan fills (so the row reads `not installed (script)` while the
    /// Drift section carries the finding, never `not scanned` beside it),
    /// and a recorded env-var/alias row lands its cause on the Shell rows.
    /// `-o json`'s `packageState` reads the same seed, so wide and machine
    /// consumers agree for every resource kind.
    #[test]
    #[serial_test::serial]
    fn a_recorded_finding_reaches_every_wide_inventory_row() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let config_dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().join("cfgd.yaml");
        std::fs::write(&config_path, CONFIG_YAML).unwrap();
        let profiles_dir = config_dir.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(profiles_dir.join("default.yaml"), PROFILE_WITH_MODULE_YAML).unwrap();
        let mod_dir = config_dir.path().join("modules").join("test-mod");
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(
            mod_dir.join("module.yaml"),
            "apiVersion: cfgd.io/v1alpha1\n\
             kind: Module\n\
             metadata:\n  name: test-mod\n\
             spec:\n  packages:\n    - name: ripgrep\n      prefer: [script]\n      script: \"true\"\n\
             \x20 env:\n    - name: EDITOR\n      value: vim\n\
             \x20 aliases:\n    - name: ll\n      command: ls -l\n",
        )
        .unwrap();
        {
            let store =
                cfgd_core::state::StateStore::open(&state_dir.path().join("state.db")).unwrap();
            store
                .record_drift(
                    "package",
                    "script:ripgrep",
                    Some("installed"),
                    Some(cfgd_core::Absence::NotInstalled.as_str()),
                    "local",
                )
                .unwrap();
            store
                .record_drift(
                    "env-var",
                    "EDITOR",
                    Some("current"),
                    Some("missing or changed"),
                    "local",
                )
                .unwrap();
            store
                .record_drift(
                    "alias",
                    "ll",
                    Some("current"),
                    Some("missing or changed"),
                    "local",
                )
                .unwrap();
        }

        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, buf) = test_printers();
        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "test-mod",
            false,
            false,
            ModuleStatusView::Inventory {
                masking: crate::cli::EnvValueMasking::default(),
            },
        )
        .unwrap();
        drop(printer);
        let out = cfgd_core::test_helpers::captured_text(&buf);

        // Word-match: a substring scan for `ll` matches any line carrying
        // the letters, the `Installed` of a verdict included.
        let row = |needle: &str| {
            out.lines()
                .find(|l| l.split_whitespace().any(|w| w == needle))
                .unwrap_or_else(|| panic!("no `{needle}` inventory row in: {out}"))
                .to_string()
        };
        let ripgrep = row("ripgrep");
        assert!(
            !ripgrep.contains(NOT_SCANNED),
            "a package with a recorded finding may not claim nothing looked: {ripgrep}"
        );
        assert!(
            ripgrep.contains(cfgd_core::Absence::NotInstalled.as_str())
                && ripgrep.contains("script"),
            "the recorded verdict and its manager land on the row: {ripgrep}"
        );
        for shell_item in ["EDITOR", "ll"] {
            let line = row(shell_item);
            assert!(
                line.contains(cfgd_core::Absence::Missing.as_str()),
                "a recorded shell finding lands its cause on the Shell row: {line}"
            );
        }
    }

    /// The no-scan recorded fallback decides a recorded row's owner through
    /// the ONE predicate the scoped scans and the daemon's per-module tick
    /// ask — `row_attributable_to_module` over the chain's resolved scopes —
    /// so the three surfaces cannot disagree about one row on one store.
    /// A row the scope rejects is exactly what a declared-entry match
    /// accepted: a package gated off this host (`brew:pkg-gated`), a row
    /// under a route the entry denies (`apt:jq`, the module resolving to
    /// `brew`), and a stale manager row for a `prefer: [script]` entry
    /// (`brew:demo`), and a legacy comma-batch id (`brew:jq,rg`) that no
    /// scope entry is ever spelled as. A row the scope owns still attributes
    /// by the manager's own identity fold (`go` mints `2fa` off the declared
    /// `rsc.io/2fa`, `chocolatey` lowercases `Wget`) and a declared env var
    /// attributes by name. `-o json` agrees.
    ///
    /// Every host manager is pinned missing and each named one planted at its
    /// own seam, so the resolution the scope is built from is the same on
    /// every host that can run the probe.
    #[test]
    #[serial_test::serial]
    #[cfg(unix)]
    fn a_no_scan_status_attributes_rows_through_the_one_ownership_predicate() {
        use cfgd_core::test_helpers::EnvVarGuard;
        let _path_lock = cfgd_core::test_helpers::path_env_mutation_guard();
        let _dirs = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
        let _fresh = cfgd_core::test_helpers::CommandPathMemoTtlGuard::always_expired();
        let _sweep = cfgd_core::test_helpers::AvailabilityMemoTtlGuard::always_expired();
        let _managers = cfgd_core::test_helpers::NoHostManagers::pinned_missing();
        let planted = tempfile::tempdir().unwrap();
        let plant = |stem: &str| {
            let tool = cfgd_core::test_helpers::write_probe_tool(planted.path(), stem);
            tool.to_str().expect("utf-8 tempdir").to_string()
        };
        let (go, choco, brew) = (plant("go"), plant("choco"), plant("brew"));
        let _path = EnvVarGuard::set("PATH", planted.path().to_str().expect("utf-8 tempdir"));
        let _go = EnvVarGuard::set(&crate::packages::shared::tool_seam_var("go"), &go);
        let _choco = EnvVarGuard::set(&crate::packages::shared::tool_seam_var("choco"), &choco);
        let _brew = EnvVarGuard::set(crate::packages::shared::BREW_BIN_ENV, &brew);
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let config_dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().join("cfgd.yaml");
        std::fs::write(&config_path, CONFIG_YAML).unwrap();
        let profiles_dir = config_dir.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(profiles_dir.join("default.yaml"), PROFILE_WITH_MODULE_YAML).unwrap();
        let mod_dir = config_dir.path().join("modules").join("test-mod");
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(
            mod_dir.join("module.yaml"),
            // `plan9` is no OS, distro or arch cfgd targets, so the gate closes
            // on every host the suite runs on.
            "apiVersion: cfgd.io/v1alpha1\n\
                 kind: Module\n\
                 metadata:\n\
                 \x20 name: test-mod\n\
                 spec:\n\
                 \x20 env:\n\
                 \x20   - name: EDITOR\n\
                 \x20     value: vim\n\
                 \x20 packages:\n\
                 \x20   - name: rsc.io/2fa\n\
                 \x20     prefer: [go]\n\
                 \x20   - name: Wget\n\
                 \x20     prefer: [chocolatey]\n\
                 \x20   - name: rg\n\
                 \x20     prefer: [brew]\n\
                 \x20   - name: pkg-gated\n\
                 \x20     platforms: [plan9]\n\
                 \x20   - name: jq\n\
                 \x20     prefer: [brew, script]\n\
                 \x20     deny: [apt]\n\
                 \x20     script: \"true\"\n\
                 \x20   - name: demo\n\
                 \x20     prefer: [script]\n\
                 \x20     script: \"true\"\n",
        )
        .unwrap();
        {
            let store =
                cfgd_core::state::StateStore::open(&state_dir.path().join("state.db")).unwrap();
            for (rtype, rid) in [
                ("package", "go:2fa"),
                // `chocolatey`'s identity fold lowercases the declared `Wget`.
                ("package", "chocolatey:wget"),
                // A legacy batch id no single scope entry is ever spelled as,
                // though both names are declared under that manager.
                ("package", "brew:jq,rg"),
                ("package", "brew:pkg-gated"),
                ("package", "apt:jq"),
                ("package", "brew:demo"),
                ("env-var", "EDITOR"),
            ] {
                store
                    .record_drift(
                        rtype,
                        rid,
                        Some("installed"),
                        Some(cfgd_core::Absence::NotInstalled.as_str()),
                        "local",
                    )
                    .unwrap();
            }
        }

        let cli = test_cli_for(config_path.clone(), state_dir.path());
        let (printer, buf) = test_printers();
        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "test-mod",
            false,
            false,
            ModuleStatusView::Compact,
        )
        .unwrap();
        drop(printer);
        let out = cfgd_core::test_helpers::captured_text(&buf);
        for owned in ["rsc.io/2fa", "Wget", "EDITOR"] {
            assert!(
                out.contains(owned),
                "a row the module's resolved scope owns renders on the no-scan \
                 report ({owned}): {out}"
            );
        }
        // A plain substring check is the wrong tool for `rg`: two characters
        // are cheap to find inside an unrelated word (a target path, a
        // heading) that has nothing to do with the rejected package, so the
        // assertion would fail for a reason that names no real regression.
        // Word-bounded matching is what "this package name did not render"
        // actually means, and it is the correct check for every name here.
        fn renders_as_a_word(haystack: &str, word: &str) -> bool {
            let bytes = haystack.as_bytes();
            haystack.match_indices(word).any(|(i, _)| {
                let before_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
                let after = i + word.len();
                let after_ok = after >= bytes.len() || !bytes[after].is_ascii_alphanumeric();
                before_ok && after_ok
            })
        }
        for rejected in ["pkg-gated", "jq", "demo", "rg"] {
            assert!(
                !renders_as_a_word(&out, rejected),
                "a row the scope rejects — gated off, denied route, stale manager \
                 for a script entry — is not this module's to render ({rejected}): {out}"
            );
        }

        let mut json_cli = test_cli_for(config_path, state_dir.path());
        json_cli.output = OutputFormatArg(cfgd_core::output::OutputFormat::Json);
        let (json_printer, json_buf) = test_printers_json();
        cmd_status_module(
            &RunContext::new(
                &json_cli,
                &json_printer,
                &crate::cli::startup::StartupDocument::load(&json_cli.config),
            ),
            "test-mod",
            false,
            false,
            ModuleStatusView::Compact,
        )
        .unwrap();
        drop(json_printer);
        let captured = cfgd_core::test_helpers::captured_text(&json_buf);
        let parsed: serde_json::Value = serde_json::from_str(captured.trim())
            .unwrap_or_else(|e| panic!("invalid JSON: {e}, got: {captured}"));
        let mut drift_ids: Vec<&str> = parsed["drift"]
            .as_array()
            .unwrap_or_else(|| panic!("drift must be an array, got: {parsed}"))
            .iter()
            .map(|e| e["resourceId"].as_str().unwrap_or_default())
            .collect();
        drift_ids.sort_unstable();
        assert_eq!(
            drift_ids,
            vec!["EDITOR", "chocolatey:wget", "go:2fa"],
            "`-o json` carries exactly the rows the human render listed: {parsed}"
        );
    }

    /// A package a report names never reads `not scanned` beside its finding,
    /// on the scan branch as on the recorded one: a `prefer:
    /// [script]` entry is seeded `NotScanned` by the scan (no manager to
    /// ask) and `NotInstalled` by its standing row, and `-o json`'s
    /// `packageState` must carry the verdict whichever seed landed first.
    #[test]
    #[serial_test::serial]
    fn a_scanned_script_package_with_a_standing_row_reads_its_verdict_in_package_state() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let config_dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().join("cfgd.yaml");
        std::fs::write(&config_path, CONFIG_YAML).unwrap();
        let profiles_dir = config_dir.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(profiles_dir.join("default.yaml"), PROFILE_WITH_MODULE_YAML).unwrap();
        let mod_dir = config_dir.path().join("modules").join("test-mod");
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(
            mod_dir.join("module.yaml"),
            "apiVersion: cfgd.io/v1alpha1\n\
             kind: Module\n\
             metadata:\n  name: test-mod\n\
             spec:\n  packages:\n    - name: mytool\n      prefer: [script]\n      script: \"true\"\n",
        )
        .unwrap();
        cfgd_core::state::StateStore::open(&state_dir.path().join("state.db"))
            .unwrap()
            .record_drift(
                "package",
                "script:mytool",
                Some(cfgd_core::PACKAGE_WANT_INSTALLED),
                Some(cfgd_core::Absence::NotInstalled.as_str()),
                "local",
            )
            .unwrap();

        let mut json_cli = test_cli_for(config_path, state_dir.path());
        json_cli.output = OutputFormatArg(cfgd_core::output::OutputFormat::Json);
        let (json_printer, json_buf) = test_printers_json();
        cmd_status_module(
            &RunContext::new(
                &json_cli,
                &json_printer,
                &crate::cli::startup::StartupDocument::load(&json_cli.config),
            ),
            "test-mod",
            false,
            true,
            ModuleStatusView::Compact,
        )
        .unwrap();
        drop(json_printer);
        let captured = cfgd_core::test_helpers::captured_text(&json_buf);
        let parsed: serde_json::Value = serde_json::from_str(captured.trim())
            .unwrap_or_else(|e| panic!("invalid JSON: {e}, got: {captured}"));
        assert_eq!(
            parsed["standing"][0]["resourceId"],
            serde_json::json!("script:mytool"),
            "the row the scan could not re-check stands under its own key, got: {parsed}"
        );
        assert_eq!(
            parsed["drift"],
            serde_json::json!([]),
            "a standing row is not something this scan found, got: {parsed}"
        );
        assert_eq!(
            parsed["packageState"][0],
            serde_json::json!({"manager": "script", "name": "mytool", "state": "notInstalled"}),
            "packageState carries the verdict beside the finding, never `notScanned`, got: {parsed}"
        );
    }

    /// `status --module --scan`'s `-o json` `standing` set IS the set the
    /// human render's Standing section lists — driven from the one store,
    /// twice, once per format. The package this scan could not re-check (a
    /// `script`-managed package: no manager to ask, so it never joins
    /// `checked`) stands in both; a recorded row for a package the module
    /// gates off this host is in neither, because the scope every scoped
    /// surface judges by never minted it. A `script` package is the one
    /// declared shape that both stays owned by the chain and never re-enters
    /// `checked`, so a row recorded for it on an earlier run survives a fresh
    /// scan as `standing` rather than being healed or freshly found.
    #[test]
    #[serial_test::serial]
    fn a_scoped_scans_json_standing_names_what_its_own_render_lists() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let config_dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().join("cfgd.yaml");
        std::fs::write(&config_path, CONFIG_YAML).unwrap();
        let profiles_dir = config_dir.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(profiles_dir.join("default.yaml"), PROFILE_WITH_MODULE_YAML).unwrap();
        let mod_dir = config_dir.path().join("modules").join("test-mod");
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(
            mod_dir.join("module.yaml"),
            // `plan9` gates the entry off every host the suite runs on.
            "apiVersion: cfgd.io/v1alpha1\n\
                 kind: Module\n\
                 metadata:\n\
                 \x20 name: test-mod\n\
                 spec:\n\
                 \x20 packages:\n\
                 \x20   - name: mytool\n\
                 \x20     prefer: [script]\n\
                 \x20     script: \"true\"\n\
                 \x20   - name: pkg-gated\n\
                 \x20     platforms: [plan9]\n",
        )
        .unwrap();
        {
            let store =
                cfgd_core::state::StateStore::open(&state_dir.path().join("state.db")).unwrap();
            for rid in ["script:mytool", "brew:pkg-gated"] {
                store
                    .record_drift(
                        "package",
                        rid,
                        Some(cfgd_core::PACKAGE_WANT_INSTALLED),
                        Some(cfgd_core::Absence::NotInstalled.as_str()),
                        "local",
                    )
                    .unwrap();
            }
        }

        let mut json_cli = test_cli_for(config_path.clone(), state_dir.path());
        json_cli.output = OutputFormatArg(cfgd_core::output::OutputFormat::Json);
        let (json_printer, json_buf) = test_printers_json();
        cmd_status_module(
            &RunContext::new(
                &json_cli,
                &json_printer,
                &crate::cli::startup::StartupDocument::load(&json_cli.config),
            ),
            "test-mod",
            false,
            true,
            ModuleStatusView::Compact,
        )
        .unwrap();
        drop(json_printer);
        let captured = cfgd_core::test_helpers::captured_text(&json_buf);
        let parsed: serde_json::Value = serde_json::from_str(captured.trim())
            .unwrap_or_else(|e| panic!("invalid JSON: {e}, got: {captured}"));
        let standing_ids: Vec<&str> = parsed["standing"]
            .as_array()
            .unwrap_or_else(|| panic!("standing must be an array, got: {parsed}"))
            .iter()
            .map(|e| e["resourceId"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(
            standing_ids,
            vec!["script:mytool"],
            "the unrecheckable script package must stand, and the gated-off \
             package's row is nobody's, got: {parsed}"
        );
        let drift_ids: Vec<&str> = parsed["drift"]
            .as_array()
            .unwrap_or_else(|| panic!("drift must be an array, got: {parsed}"))
            .iter()
            .map(|e| e["resourceId"].as_str().unwrap_or_default())
            .collect();
        assert!(
            drift_ids.is_empty(),
            concat!(
                "a row the scan could not re-check is the store's answer; this run found ",
                "nothing of its own there, got: {}"
            ),
            parsed
        );

        let human_cli = test_cli_for(config_path, state_dir.path());
        let (human_printer, human_buf) = test_printers();
        cmd_status_module(
            &RunContext::new(
                &human_cli,
                &human_printer,
                &crate::cli::startup::StartupDocument::load(&human_cli.config),
            ),
            "test-mod",
            false,
            true,
            ModuleStatusView::Compact,
        )
        .unwrap();
        drop(human_printer);
        let out = cfgd_core::test_helpers::captured_text(&human_buf);
        assert!(
            out.contains("mytool"),
            "the human render's Drift section must name the same package \
             `-o json`'s standing carries, got: {out}"
        );
        assert!(
            !out.contains("pkg-gated"),
            "a row the scope rejected renders nowhere, got: {out}"
        );
    }

    /// A module-scoped `--scan` evaluates the env/alias entries the module's
    /// chain owns — the same per-item check a scoped `diff` runs — so it
    /// reports the drift a scoped diff would, records it, and HEALS the row
    /// once the machine converges: a module-only workflow closes its own
    /// loop, never stranding rows only a machine-wide walk could resolve.
    #[test]
    #[serial_test::serial]
    fn a_module_scan_evaluates_and_heals_the_env_rows_its_chain_owns() {
        let tmp_home = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp_home.path());
        let config_dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().join("cfgd.yaml");
        std::fs::write(&config_path, CONFIG_YAML).unwrap();
        let profiles_dir = config_dir.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(profiles_dir.join("default.yaml"), PROFILE_WITH_MODULE_YAML).unwrap();
        let mod_dir = config_dir.path().join("modules").join("test-mod");
        std::fs::create_dir_all(&mod_dir).unwrap();
        std::fs::write(
            mod_dir.join("module.yaml"),
            "apiVersion: cfgd.io/v1alpha1\n\
             kind: Module\n\
             metadata:\n  name: test-mod\n\
             spec:\n  env:\n    - name: EDITOR\n      value: vim\n",
        )
        .unwrap();

        // The module-owned line is absent, so the scan finds and records it.
        std::fs::write(
            cfgd_core::reconciler::primary_env_file(tmp_home.path()),
            "# managed by cfgd \u{2014} do not edit\n",
        )
        .unwrap();
        let cli = test_cli_for(config_path, state_dir.path());
        let (printer, buf) = test_printers();
        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "test-mod",
            false,
            true,
            ModuleStatusView::Compact,
        )
        .unwrap();
        drop(printer);
        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            out.contains("module:test-mod:env EDITOR"),
            "the scan reports the module-owned missing entry: {out}"
        );
        let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
        let rows = store.unresolved_drift().unwrap();
        assert!(
            rows.iter()
                .any(|r| r.resource_type == "env-var" && r.resource_id == "EDITOR"),
            "the scan records the finding it reported: {rows:?}"
        );
        drop(store);

        // The machine converges; the next scoped scan clears the row. The
        // line's dialect is the running platform's, so it comes from
        // production's own per-item renderer rather than a bash literal.
        let declared_env = vec![cfgd_core::config::EnvVar {
            name: "EDITOR".to_string(),
            value: "vim".to_string(),
            platforms: vec![],
        }];
        let layered = cfgd_core::reconciler::LayeredEnv::from_parts(
            "module:test-mod",
            &declared_env,
            &[],
            &[],
        );
        cfgd_core::test_helpers::plant_managed_env_files(
            &cfgd_core::reconciler::MergedEnvItems::new(&layered, &[]).unwrap(),
            tmp_home.path(),
            cfgd_core::config::EnvScope::default(),
        );
        let printer = cfgd_core::test_helpers::test_printer();
        cmd_status_module(
            &RunContext::new(
                &cli,
                &printer,
                &crate::cli::startup::StartupDocument::load(&cli.config),
            ),
            "test-mod",
            false,
            true,
            ModuleStatusView::Compact,
        )
        .unwrap();
        let store = open_state_store(Some(state_dir.path()), cfgd_core::Scope::User).unwrap();
        let rows = store.unresolved_drift().unwrap();
        assert!(
            !rows
                .iter()
                .any(|r| r.resource_type == "env-var" && r.resource_id == "EDITOR"),
            "a scoped scan heals what a scoped scan recorded: {rows:?}"
        );
    }
}
