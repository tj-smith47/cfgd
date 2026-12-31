// Sources — multi-source config management
// Manages fetching, caching, and tracking external config sources (git repos),
// and is the single composition entry point (`SourceManager::compose`) shared by
// every command's desired-state resolution.
// Dependency rules: depends only on config/, output/, errors/, composition/,
// modules/. Must NOT import files/, packages/, secrets/, reconciler/, providers/.

mod approval;
pub mod lockfile;

pub(crate) use approval::unapproved_pull;
pub use approval::{PendingApproval, record_first_approvals};
pub use lockfile::{
    load_sources_lockfile, remove_source_lock_entry, save_sources_lockfile,
    update_source_lock_entry,
};

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use git2::{FetchOptions, RemoteCallbacks, Repository};
use semver::{Version, VersionReq};

use crate::PathDisplayExt;
use crate::config::{
    ConfigSourceDocument, OriginSpec, OriginType, ProfileDocument, ResolvedProfile,
    SourceLockEntry, SourceSpec, parse_config_source,
};
use crate::errors::{Result, SourceError};
use crate::output::{Printer, Role};

/// Tighten a cache directory cfgd just created to owner-only, reporting a refusal.
///
/// [`crate::restrict_to_owner`] follows no link: `cfgd sync` can be run
/// elevated, the source cache sits under a HOME the invoking user owns, and a
/// path-based chmod there lands on whatever a link they planted in the window
/// resolves to. A refusal is a fact about the machine (something
/// replaced the directory cfgd created one statement ago), so it is reported
/// rather than dropped, while the load itself continues: the mode is defence in
/// depth, and failing the fetch over it would strand a usable checkout.
fn restrict_cache_dir_to_owner(dir: &Path, printer: &Printer) {
    if let Err(e) = crate::restrict_to_owner(dir) {
        printer.status_simple(
            Role::Warn,
            crate::fold_home_in_text(&format!(
                "Could not restrict {} to owner-only access: {e}",
                dir.posix()
            )),
        );
    }
}

/// Create the source cache root when it is missing, owner-only.
fn ensure_cache_root(cache_dir: &Path, printer: &Printer) -> Result<()> {
    let created = !cache_dir.exists();
    crate::create_dir_all_retrying(cache_dir).map_err(|e| SourceError::CacheError {
        message: format!("cannot create cache dir: {e}"),
    })?;
    if created {
        restrict_cache_dir_to_owner(cache_dir, printer);
    }
    Ok(())
}

pub(crate) const SOURCE_MANIFEST_FILE: &str = "cfgd-source.yaml";
pub(crate) const PROFILES_DIR: &str = "profiles";
const MODULES_DIR: &str = "modules";

/// Whether git would treat this origin URL as a remote rather than a path on
/// this machine. Applies git's own rule: a `scheme://` URL is remote, and so is
/// the scp-style `[user@]host:path` form — recognised, as git recognises it, by
/// a colon appearing before the first slash. Everything else (absolute,
/// relative, UNC and drive-letter paths) is a location on this host.
///
/// Deliberately NOT [`crate::modules::is_git_source`], which is a strict
/// scheme-and-`git@` allow-list: it answers "is this a git URL" for module file
/// sources, where a bare `files/nvim` must stay a path, and rejects the legal
/// `deploy@host:acme/config.git` remote that a source origin may name. This
/// predicate answers the narrower question the source-origin guard asks — "does
/// resolving this reach the network or the local filesystem" — so widening
/// either one to serve the other would break the caller it was not written for.
fn is_remote_origin_url(url: &str) -> bool {
    let url = url.trim();
    if url.to_lowercase().starts_with("file://") {
        return false;
    }
    if url.contains("://") {
        return true;
    }
    match url.split_once(':') {
        Some((host, _)) => {
            // A one-letter "host" is a Windows drive letter (`C:/repo`), which
            // git resolves as a path on the host it runs on.
            !host.is_empty()
                && !host.contains('/')
                && !host.contains('\\')
                && !(host.len() == 1 && host.starts_with(|c: char| c.is_ascii_alphabetic()))
        }
        None => false,
    }
}

/// Render a source's origin for a row (`source show`, `source list`): the ONE
/// composer either surface reaches for. A URL (anything carrying a
/// `scheme://`, `file://` included, plus an scp-like `user@host:path` remote)
/// renders as stored, userinfo stripped by [`crate::display_url`]; a bare
/// local filesystem path (no scheme at all) is a path like any other display
/// slot, so it folds under `$HOME`.
///
/// The home fold runs on a PATH and leaves a URL alone: folding `<home>/`
/// inside a `file://` authority produces `file://~/...`, a string no tool
/// resolves back into a path, so a scheme ends the fold decision before it
/// starts.
pub fn display_source_origin(url: &str) -> String {
    let displayed = crate::display_url(url);
    if displayed.contains("://") || is_remote_origin_url(url) {
        return displayed;
    }
    crate::fold_home_in_text(&displayed)
}

/// Cached state for a single config source.
#[derive(Debug, Clone)]
pub struct CachedSource {
    pub name: String,
    pub origin_url: String,
    pub origin_branch: String,
    pub local_path: PathBuf,
    pub manifest: ConfigSourceDocument,
    pub last_commit: Option<String>,
    pub last_fetched: Option<String>,
    /// Resolved tag name when the source was loaded with a `pinVersion` semver
    /// range or exact tag. `None` for HEAD-tracking sources and commit-SHA pins.
    pub resolved_ref: Option<String>,
    /// Whether the checked-out HEAD carries a signature cfgd would accept, as
    /// answered by [`head_signature_accepted`] at load time. Recorded whether
    /// or not the source DEMANDS signed commits: a subscriber deciding whether
    /// to start demanding them needs to know what the source already does.
    pub head_signed: Option<bool>,
}

/// Manager for multiple config sources — handles fetching, caching, version checking.
pub struct SourceManager {
    cache_dir: PathBuf,
    sources: HashMap<String, CachedSource>,
    /// When true, skip signature verification even if a source requires it.
    allow_unsigned: bool,
    /// Every advisory this manager has emitted, in the order it emitted them.
    /// Recorded as well as printed so a caller that REUSES a composition can
    /// re-state a condition that still holds without re-composing to hear it
    /// again — a persistent warning that stops appearing reads as resolved. See
    /// [`Self::take_advisories`].
    advisories: Vec<SourceAdvisory>,
    /// Whether a cache-freshness skip is announced as it is recorded. See
    /// [`Self::set_announce_cache_skips`].
    announce_cache_skips: bool,
    /// Where `sources.lock` lives, once [`Self::set_config_dir`] says so.
    config_dir: Option<PathBuf>,
    /// See [`Self::set_subscribing`].
    subscribing: bool,
    /// The fetched commits held back per source, awaiting an answer.
    pending: HashMap<String, PendingApproval>,
}

/// One thing a composition said out loud, carried WITH the channel it was said
/// on.
///
/// A re-stating caller must not pick the channel: a bypass announced through
/// `alert` (which survives `Verbosity::Quiet` and structured output) and
/// re-stated through `status_simple(Role::Warn, …)` is filtered away on exactly
/// the runs it was written for — the daemon's quiet ticks — so the operator
/// hears it once and then hears an unchanged machine go silent. The channel
/// travels with the sentence so the first statement and every restatement are
/// the same statement.
#[derive(Clone, Debug)]
pub(crate) struct SourceAdvisory {
    message: String,
    channel: AdvisoryChannel,
}

/// The two channels a source advisory is ever said on.
#[derive(Clone, Copy, Debug)]
enum AdvisoryChannel {
    /// An ordinary warning, correctly suppressed at `Verbosity::Quiet` and
    /// under `-o json`: the source was skipped and the composition went on.
    Status,
    /// Always visible, stderr only: the run acted against a security policy the
    /// user declared.
    Alert,
}

impl std::fmt::Display for SourceAdvisory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl SourceAdvisory {
    /// A skip advisory built without a composition, for a test that drives a
    /// holder's restatement rather than the composition that produced one.
    #[cfg(test)]
    pub(crate) fn skipped(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            channel: AdvisoryChannel::Status,
        }
    }

    /// A bypass advisory built without a composition, for a test that drives a
    /// holder's restatement of the ALERT channel — the one whose whole claim is
    /// that it survives a quiet daemon tick.
    #[cfg(test)]
    pub(crate) fn bypassed(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            channel: AdvisoryChannel::Alert,
        }
    }

    /// Say it again, on the channel it was first said on.
    pub(crate) fn restate(&self, printer: &Printer) {
        match self.channel {
            AdvisoryChannel::Status => printer.status_simple(Role::Warn, &self.message),
            AdvisoryChannel::Alert => printer.alert(&self.message),
        }
    }
}

impl SourceManager {
    /// Create a new SourceManager using the given cache directory.
    pub fn new(cache_dir: &Path) -> Self {
        Self {
            cache_dir: cache_dir.to_path_buf(),
            sources: HashMap::new(),
            allow_unsigned: false,
            advisories: Vec::new(),
            announce_cache_skips: true,
            config_dir: None,
            subscribing: false,
            pending: HashMap::new(),
        }
    }

    /// A manager that composes `sources` from where their checkouts are and loads
    /// none.
    pub(crate) fn holding(sources: impl IntoIterator<Item = CachedSource>) -> Self {
        let sources = sources.into_iter();
        Self {
            sources: sources
                .map(|source| (source.name.clone(), source))
                .collect(),
            ..Self::new(Path::new(""))
        }
    }

    /// The checkout of `spec` under `cache_dir` as a composition reads it, or
    /// `None` when there is none, it was cloned from another repository, or its
    /// manifest does not read. Its signature is for the loads to judge, which
    /// refuse by name.
    pub(crate) fn checkout_of(cache_dir: &Path, spec: &SourceSpec) -> Option<CachedSource> {
        validate_source_name(&spec.name).ok()?;
        let local_path = cache_dir.join(&spec.name);
        if Self::cached_recorded_origin(&local_path).is_some_and(|url| url != spec.origin.url) {
            return None;
        }
        Some(CachedSource {
            name: spec.name.clone(),
            origin_url: spec.origin.url.clone(),
            origin_branch: spec.origin.branch.clone(),
            manifest: read_manifest(&spec.name, &local_path).ok()?,
            last_commit: Self::head_commit(&local_path),
            local_path,
            last_fetched: None,
            resolved_ref: None,
            head_signed: None,
        })
    }

    /// Name the config directory whose `sources.lock` records the commits the
    /// user approved. Every load compares against that record; without it the
    /// commit a source's cache holds counts as the approved one.
    pub fn set_config_dir(&mut self, config_dir: &Path) {
        self.config_dir = Some(config_dir.to_path_buf());
    }

    /// Set whether the load establishes a subscription. The user is approving
    /// the content by adding it, so nothing is held back.
    pub fn set_subscribing(&mut self, subscribing: bool) {
        self.subscribing = subscribing;
    }

    /// The commit the last [`Self::load_source`] fetched for `name` and held
    /// back because it asks for permissions nobody approved. The source is
    /// composed from its approved commit until [`Self::approve_pending`].
    pub fn pending_approval(&self, name: &str) -> Option<&PendingApproval> {
        self.pending.get(name)
    }

    /// Record the held-back commit of `spec` as approved, then check it out and
    /// compose it. The record is written first, so a failure to write it leaves
    /// the source on the commit that was approved before.
    pub fn approve_pending(&mut self, spec: &SourceSpec, printer: &Printer) -> Result<()> {
        let Some(pending) = self.pending.get(&spec.name).cloned() else {
            return Ok(());
        };
        if let Some(config_dir) = &self.config_dir {
            update_source_lock_entry(
                config_dir,
                SourceLockEntry {
                    name: spec.name.clone(),
                    url: spec.origin.url.clone(),
                    pin_version: spec.sync.pin_version.clone(),
                    resolved_ref: pending.resolved_ref.clone(),
                    resolved_commit: pending.commit.clone(),
                    locked_at: crate::utc_now_iso8601(),
                },
            )?;
        }
        let _cache_lock = crate::acquire_source_lock(&self.cache_dir, || {
            printer.alert(cache_wait_notice(&spec.name));
        })?;
        let source_dir = self.cache_dir.join(&spec.name);
        self.move_checkout(spec, &source_dir, &pending.commit)?;
        self.publish_checkout(spec, source_dir, pending.resolved_ref, printer)?;
        self.pending.remove(&spec.name);
        Ok(())
    }

    /// The commit each loaded source of `specs` is at, as `sources.lock` would
    /// record it.
    pub fn loaded_commits(&self, specs: &[SourceSpec]) -> Vec<SourceLockEntry> {
        let at = |spec: &SourceSpec| {
            let cached = self.sources.get(&spec.name)?;
            Some(SourceLockEntry {
                name: spec.name.clone(),
                url: spec.origin.url.clone(),
                pin_version: spec.sync.pin_version.clone(),
                resolved_ref: cached.resolved_ref.clone(),
                resolved_commit: cached.last_commit.clone()?,
                locked_at: crate::utc_now_iso8601(),
            })
        };
        specs.iter().filter_map(at).collect()
    }

    /// Put the cached checkout of `name` back on `commit`, for a caller that
    /// refuses what the last load checked out.
    pub fn return_to_commit(&self, name: &str, commit: &str, printer: &Printer) -> Result<()> {
        validate_source_name(name)?;
        let _cache_lock = crate::acquire_source_lock(&self.cache_dir, || {
            printer.alert(cache_wait_notice(name));
        })?;
        reset_checkout_to(&self.cache_dir.join(name), commit, LocalEdits::Discard).map_err(
            |message| {
                SourceError::GitError {
                    name: name.to_string(),
                    message,
                }
                .into()
            },
        )
    }

    /// Set whether to allow unsigned source content (bypasses signature verification).
    pub fn set_allow_unsigned(&mut self, allow: bool) {
        self.allow_unsigned = allow;
    }

    /// Set whether a cache-freshness skip is ANNOUNCED as it is recorded.
    ///
    /// Both such advisories end in "run `cfgd sync`", so the verb that IS the
    /// fetch prints a remedy already in progress. It stays RECORDED either
    /// way: a caller that restates advisories later still sees it.
    pub fn set_announce_cache_skips(&mut self, announce: bool) {
        self.announce_cache_skips = announce;
    }

    /// Say — and remember — that a source was skipped and the composition went
    /// on without it.
    ///
    /// The ONE emission point for a skip advisory, so the sentence a caller
    /// re-states later is byte-identical to the one it first printed rather than
    /// a second copy that can drift from it.
    fn skip_advisory(&mut self, printer: &Printer, message: String) {
        let advisory = SourceAdvisory {
            message,
            channel: AdvisoryChannel::Status,
        };
        if self.announce_cache_skips {
            advisory.restate(printer);
        }
        self.advisories.push(advisory);
    }

    /// Say — and remember — that a policy this source declared was BYPASSED and
    /// the composition went on anyway.
    ///
    /// `alert`, not `skip_advisory`'s `status_simple(Role::Warn, …)`: a bypass
    /// is a statement about what the run actually did with the user's own
    /// security setting, and every path that loads a source hands `load_source`
    /// a `Verbosity::Quiet` printer (`cfgd sync`, `cfgd compliance`, the daemon)
    /// under which a Warn status is filtered away. `alert` survives Quiet AND
    /// structured output, which is the whole reason it exists. It is remembered
    /// for the same reason a skip is: a holder that caches a composition across
    /// ticks must re-state it, or a bypass that goes quiet reads as one that
    /// stopped happening. `SourceAdvisory` carries that choice with the
    /// sentence, so a re-stating caller cannot undo it.
    fn bypass_advisory(&mut self, printer: &Printer, message: String) {
        let advisory = SourceAdvisory {
            message,
            channel: AdvisoryChannel::Alert,
        };
        advisory.restate(printer);
        self.advisories.push(advisory);
    }

    /// Take the advisories emitted since the last take.
    ///
    /// For a caller that holds a composition across more than one unit of work:
    /// the conditions these describe (a source never synced, a checkout cloned
    /// from an origin the spec no longer names, a signature check bypassed)
    /// persist until someone runs `cfgd sync` or drops `--allow-unsigned`, so a
    /// holder re-states them rather than letting them fall silent behind a cache
    /// hit.
    pub(crate) fn take_advisories(&mut self) -> Vec<SourceAdvisory> {
        std::mem::take(&mut self.advisories)
    }

    /// Default source cache directory: `<cache-root>/sources` under the single
    /// unified cfgd cache root (Linux `~/.cache/cfgd/sources`, macOS
    /// `~/Library/Caches/cfgd/sources`, Windows `%LOCALAPPDATA%\cfgd\sources`).
    pub fn default_cache_dir() -> Result<PathBuf> {
        Self::default_cache_dir_for(crate::Scope::User)
    }

    /// Default source cache directory (`<cache-root>/sources`) for the given
    /// [`crate::Scope`]: per-user under [`crate::Scope::User`], the FHS /
    /// platform system cache root under [`crate::Scope::System`].
    pub fn default_cache_dir_for(scope: crate::Scope) -> Result<PathBuf> {
        Ok(crate::default_cache_dir_for(scope)?.join("sources"))
    }

    /// Load all sources from config, fetching if needed.
    ///
    /// A source marked `sync.required: true` is fail-closed: any load failure
    /// propagates immediately (naming the source), so a security or team
    /// baseline that cannot be fetched aborts apply/plan rather than being
    /// silently composed out. Non-required sources keep best-effort behaviour —
    /// a per-source failure is warn-logged and skipped, and an error is only
    /// returned when sources were specified but every one of them failed.
    ///
    /// # Errors
    ///
    /// A source named [`LOCAL_LAYER`](crate::config::LOCAL_LAYER) is refused before
    /// any is loaded: composed without it, a pruning run would uninstall what it
    /// delivered.
    pub fn load_sources(&mut self, sources: &[SourceSpec], printer: &Printer) -> Result<()> {
        self.refuse_local_name(sources)?;
        let mut loaded = 0;
        // Each source is a clone or a fetch over the network, which is the
        // longest wait any composing command takes and the one that used to
        // happen with nothing on screen. Narrated here rather than at the call
        // sites, so every command that composes gets it from one place.
        // SILENT on both arms, the rule every wait in this file keeps: a bar
        // whose failure is also RETURNED retires silently, because the
        // receiver's own line is the settled failure. A settled `Fail` here
        // would say it twice, and `Role::Fail` survives `Verbosity::Quiet`, so
        // the second copy would land beside a `-o json` payload too.
        printer.narrate_silent("Refreshing sources", |sp| -> Result<()> {
            for spec in sources {
                sp.set_message(format!("Refreshing source:{}", spec.name));
                let load = self.load_source(spec, printer).and_then(|()| {
                    match self.pending.get(&spec.name) {
                        Some(pending) if !self.sources.contains_key(&spec.name) => {
                            Err(SourceError::InvalidManifest {
                                name: spec.name.clone(),
                                message: format!(
                                    "the approved commit's manifest cannot be read, and commit {} waits for `cfgd sync` to approve it",
                                    crate::short_commit(&pending.commit)
                                ),
                            }
                            .into())
                        }
                        _ => Ok(()),
                    }
                });
                match load {
                    Ok(()) => {
                        loaded += 1;
                        if let Some(pending) = self.pending.get(&spec.name) {
                            printer
                                .status(
                                    Role::Warn,
                                    format!(
                                        "Source '{}' asks for new permissions at commit {}",
                                        spec.name,
                                        crate::short_commit(&pending.commit)
                                    ),
                                )
                                .detail(format!(
                                    "{}; using the approved commit until `cfgd sync` approves it",
                                    pending.summary()
                                ));
                        }
                    }
                    Err(e) if spec.sync.required => {
                        return Err(SourceError::FetchFailed {
                            name: spec.name.clone(),
                            message: format!("required source failed to load: {e}"),
                        }
                        .into());
                    }
                    Err(e) => {
                        printer.status_simple(
                            Role::Warn,
                            format!(
                                "Failed to load source '{}': {}",
                                spec.name,
                                crate::output::collapse_to_subject_line(&e)
                            ),
                        );
                    }
                }
            }
            Ok(())
        })?;
        if !sources.is_empty() && loaded == 0 {
            return Err(SourceError::GitError {
                name: "all".to_string(),
                message: "all sources failed to load".to_string(),
            }
            .into());
        }
        Ok(())
    }

    /// Load all sources from their existing on-disk cache WITHOUT touching the
    /// network. A source whose cache directory does not yet exist (never synced)
    /// is warned about and skipped, leaving local-only state intact. This is the
    /// read-path loader: `diff`/`status`/`verify`/`compliance`/`checkin` and the
    /// daemon reconcile loop compose the desired state offline and fast, relying
    /// on the daemon's repo-sync (or an explicit `cfgd sync`) for fetch cadence.
    ///
    /// Unlike [`load_sources`](Self::load_sources), a cache miss is not a fatal
    /// "all sources failed" condition — it degrades to local-only for that
    /// source. A source that IS cached but whose manifest is malformed or whose
    /// signature fails still surfaces as an error (a broken desired-state config
    /// must be reported, not silently dropped).
    pub fn load_sources_cached(&mut self, sources: &[SourceSpec], printer: &Printer) -> Result<()> {
        self.refuse_local_name(sources)?;
        // No network here, but a cached checkout is still parsed, its manifest
        // read and its signature verified per source — narrated for the same
        // reason the refreshing loop is, and with the label that says which of
        // the two a run is actually doing. Silent on both arms for the same
        // reason `load_sources` is: `load_source_cached` words its own failure.
        printer.narrate_silent("Loading cached sources", |sp| -> Result<()> {
            for spec in sources {
                sp.set_message(format!("Loading source:{}", spec.name));
                self.load_source_cached(spec, printer)?;
            }
            Ok(())
        })
    }

    /// Load a single source from its on-disk cache without fetching. A
    /// never-synced source (no cache dir) is warned about and skipped; a cached
    /// source with a broken manifest or failed signature is a hard error, and
    /// that refusal un-composes the source: nothing a subscription's demand
    /// refuses stays in the map [`SourceManager::get`] answers from, the same
    /// rule the fetch path holds when it rolls a refused fetch back to the
    /// accepted commit. The checkout itself stays on disk for `cfgd sync` to
    /// repair.
    pub fn load_source_cached(&mut self, spec: &SourceSpec, printer: &Printer) -> Result<()> {
        self.refuse_local_name(std::slice::from_ref(spec))?;
        self.read_cached(spec, printer)
    }

    /// Load the cached checkout of `spec` and hold it under `alias`, so what a
    /// source named [`LOCAL_LAYER`](crate::config::LOCAL_LAYER) delivers can be
    /// told from what the user declares. Answers whether a usable checkout was
    /// there.
    pub fn load_cached_as(
        &mut self,
        spec: &SourceSpec,
        alias: &str,
        printer: &Printer,
    ) -> Result<bool> {
        self.read_cached(spec, printer)?;
        let Some(cached) = self.sources.remove(&spec.name) else {
            return Ok(false);
        };
        let name = alias.to_string();
        self.sources
            .insert(name.clone(), CachedSource { name, ..cached });
        Ok(true)
    }

    fn read_cached(&mut self, spec: &SourceSpec, printer: &Printer) -> Result<()> {
        validate_source_name(&spec.name)?;

        let source_dir = self.cache_dir.join(&spec.name);
        // The checkout DIRECTORY is an input of its own: a source that has never
        // synced contributes nothing, and the arrival of its cache is what
        // changes that answer — a fact no manifest read can report, because on
        // this arm there is no manifest to read.
        crate::record_config_input(&source_dir);
        if !source_dir.exists() {
            self.skip_advisory(
                printer,
                format!(
                    "Source '{}' has no local cache yet — run `cfgd sync` to fetch it; using local state only",
                    spec.name
                ),
            );
            return Ok(());
        }

        // A read path never fetches, but it must not COMPOSE a checkout that was
        // cloned from a repository the spec no longer names — that is another
        // source's content wearing this one's name. Degrade exactly like the
        // cache-miss above: the sync path is what discards and re-clones. Only
        // a RECORDED origin that disagrees takes this arm — a cache that is not
        // a repository falls through to the parse/signature checks below, whose
        // hard errors are the fail-closed contract for a corrupt cache.
        if Self::cached_recorded_origin(&source_dir)
            .is_some_and(|recorded| recorded != spec.origin.url)
        {
            self.skip_advisory(
                printer,
                format!(
                    "Source '{}': cached checkout was cloned from a different origin, run `cfgd sync` to re-fetch it; skipped without verifying its signature, using local state only",
                    spec.name
                ),
            );
            return Ok(());
        }

        // A cached source still gets its signature verified — a tampered cache
        // must not silently feed a read path.
        let manifest = self.judge_cached_head(spec, &source_dir, printer)?;

        let last_commit = Self::head_commit(&source_dir);
        let head_signed = head_signature_accepted(&spec.name, &source_dir);

        let cached = CachedSource {
            name: spec.name.clone(),
            origin_url: spec.origin.url.clone(),
            origin_branch: spec.origin.branch.clone(),
            local_path: source_dir,
            manifest,
            last_commit,
            last_fetched: None,
            resolved_ref: None,
            head_signed,
        };

        self.sources.insert(spec.name.clone(), cached);
        Ok(())
    }

    /// Reject the name every record gives to what the user's own config declares:
    /// a source holding it would be taken for the user. Asked only where a source
    /// is loaded, so one an earlier version accepted can still be removed.
    fn refuse_local_name(&self, sources: &[SourceSpec]) -> Result<()> {
        let name = crate::config::LOCAL_LAYER;
        if !sources.iter().any(|spec| spec.name == name) {
            return Ok(());
        }
        let then = if self.subscribing {
            String::new()
        } else {
            format!(", then drop this one with `cfgd source remove {name} --remove-all`")
        };
        Err(SourceError::GitError {
            name: name.to_string(),
            message: format!(
                "invalid source name: '{name}' stands for your own config; give the source \
                 another name with `cfgd source add <url> --name <name>`{then}"
            ),
        }
        .into())
    }

    /// Load a single source — clone or fetch, parse manifest, check version.
    pub fn load_source(&mut self, spec: &SourceSpec, printer: &Printer) -> Result<()> {
        validate_source_name(&spec.name)?;
        self.refuse_local_name(std::slice::from_ref(spec))?;

        // A URL beginning with '-' would be parsed by git as an option rather
        // than the positional remote (clone/ls-remote take the URL positionally).
        // Reject it; the trailing positionals are additionally guarded with
        // --end-of-options as defense in depth. Judged BEFORE the local-origin
        // check below and independently of CFGD_ALLOW_LOCAL_SOURCES, because an
        // injected git option is an attack whatever the origin resolves to, and
        // naming it a "local path" would describe the wrong defect.
        if spec.origin.url.trim_start().starts_with('-') {
            return Err(SourceError::GitError {
                name: spec.name.clone(),
                message: "source origin URL must not begin with '-'".to_string(),
            }
            .into());
        }

        // Reject local file URLs and filesystem paths to prevent local filesystem
        // access from composed sources. A source delivers files, packages and
        // scripts to the machine, so its origin has to be a remote a subscriber
        // can verify and pin — not a directory whose contents anything on the
        // host can rewrite. The check is on what GIT would treat as local rather
        // than on a leading `/`: a bare `acme/config` or `../config` is a
        // relative path git clones from the current directory just as readily as
        // an absolute one, so accepting those left the guard naming a rule it did
        // not enforce. CFGD_ALLOW_LOCAL_SOURCES bypasses this for dev/test
        // environments only.
        let allow_local = std::env::var(crate::CFGD_ALLOW_LOCAL_SOURCES_ENV).is_ok();
        if !allow_local && !is_remote_origin_url(&spec.origin.url) {
            return Err(SourceError::GitError {
                name: spec.name.clone(),
                message: format!(
                    "'{}' is a local path or file:// URL, which is not allowed as a source \
                     origin (pass a git URL, e.g. https://github.com/acme/config.git)",
                    crate::display_url(&spec.origin.url)
                ),
            }
            .into());
        }

        // The cache root is a precondition of everything below, the lock file
        // included, so it is created here with the wording a caller who cannot
        // create it needs — before the lock's own silent `create_dir_all` would
        // report the same failure as a bare io error. A root cfgd creates is
        // owner-only; one the operator already made keeps the mode they gave
        // it, because a cache directory can be deliberately shared and
        // re-tightening it on every load would take that choice away.
        //
        // A load that then FAILS leaves the root and its lock file standing.
        // Taking them back would mean deleting a lock file this process holds,
        // which is precisely what strands a contender already blocked on it, so
        // an empty cache root and a zero-byte `cache.lock` are the deliberate
        // residue: the next load reuses both, and neither says anything untrue
        // about the machine.
        ensure_cache_root(&self.cache_dir, printer)?;
        remove_abandoned_staging(&self.cache_dir);

        self.load_source_locked(spec, printer)
    }

    /// Take the source-cache lock and run the load under it.
    fn load_source_locked(&mut self, spec: &SourceSpec, printer: &Printer) -> Result<()> {
        // Everything from here to the end of the load is a check-then-act over
        // a directory two cfgd processes can be told to own: the origin check
        // reads `.git/config`, the discard removes the tree, and the clone or
        // fetch rebuilds it. Unserialized, a second process's fetch resolves
        // `origin` after this one re-pointed it, or clones into a tree this one
        // is still removing.
        //
        // The notice goes through `alert`, not `status_simple`: the wait is
        // unbounded and can cover another process's network clone, and the
        // command most likely to contend (`cfgd sync`) hands `load_source` a
        // Quiet printer that swallows every role but `Fail`. An advisory about
        // what this run is actually doing has to survive that, so it takes the
        // always-visible stderr channel `alert` and `deprecation` share.
        let _cache_lock = crate::acquire_source_lock(&self.cache_dir, || {
            printer.alert(cache_wait_notice(&spec.name));
        })?;

        self.load_source_guarded(spec, printer)
    }

    /// The body of [`Self::load_source`] that runs under the source-cache lock,
    /// from the origin check through the completed clone or fetch.
    fn load_source_guarded(&mut self, spec: &SourceSpec, printer: &Printer) -> Result<()> {
        self.pending.remove(&spec.name);
        let source_dir = self.cache_dir.join(&spec.name);

        // The cache is keyed by the source NAME alone, so nothing else ties an
        // existing checkout to the origin it was cloned from. Left unchecked, a
        // subscription whose origin changed — or two configs sharing one cache
        // under the same name — fetches whatever repository the stale clone
        // still points at and serves content the spec never named. A clone
        // whose recorded origin disagrees is discarded and re-cloned rather
        // than re-pointed: unrelated histories refuse the fast-forward, which
        // would quietly keep serving the OLD checkout after a "successful"
        // fetch. A directory that is not a repository (or records no origin)
        // is equally unfetchable, so it takes the same discard-and-reclone
        // self-heal here on the sync path.
        if source_dir.exists()
            && Self::cached_recorded_origin(&source_dir)
                .is_none_or(|recorded| recorded != spec.origin.url)
        {
            printer
                .status(
                    Role::Warn,
                    format!(
                        "Source '{}': cached checkout was cloned from a different origin",
                        spec.name
                    ),
                )
                .detail(format!(
                    "discarding it and re-cloning from '{}'",
                    display_source_origin(&spec.origin.url)
                ));
            std::fs::remove_dir_all(&source_dir).map_err(|e| SourceError::CacheError {
                message: format!(
                    "failed to discard stale cache for source '{}': {e}",
                    spec.name
                ),
            })?;
        }

        // A pin resolves to a concrete git ref (tag or commit SHA) rather than
        // tracking a branch. Resolution happens on every load so a semver-range
        // pin re-selects the highest matching tag when the remote gains one.
        //
        // When the pin no longer matches any remote ref, the resolution returns
        // `PinRefNotFound`. For a non-required source that already has a
        // resolved checkout on disk, this is NOT fatal: keep the
        // previously-resolved checkout (parse + compose it) instead of dropping
        // the source. A required source — or a first-ever load with no cache —
        // still fails fast. Only the pin-not-found case gets this fallback; a
        // network/ls-remote error (GitError) still propagates.
        let pinned_ref = match spec.sync.pin_version.as_deref() {
            Some(pin) => match self.resolve_pinned_ref(spec, pin) {
                Ok(resolved) => Some(resolved),
                Err(e)
                    if matches!(
                        e,
                        crate::errors::CfgdError::Source(SourceError::PinRefNotFound { .. })
                    ) && !spec.sync.required
                        && source_dir.exists() =>
                {
                    printer.status_simple(
                        Role::Warn,
                        format!(
                            "Source '{}': pin '{}' no longer matches any ref; keeping the previously-resolved checkout",
                            spec.name, pin
                        ),
                    );
                    return self.load_from_existing_cache(spec, &source_dir, printer);
                }
                Err(e) => return Err(e),
            },
            None => None,
        };

        // Verify-then-publish. The fetch below moves the working checkout onto
        // the fetched head before anything can judge it — half the demand
        // (`constraints.requireSignedCommits`) lives in the manifest inside
        // that tree, so it cannot be read until the tree is there — which means
        // the commit that WAS accepted has to be read first and put back when
        // the new one is refused. Left published, a single refused fetch
        // strands the cache on the very commit it rejected, and every later
        // read of that source fails on it forever: the read path verifies the
        // cached head too, and `cfgd sync` composes from the cache before it
        // fetches, so the one command that could replace the commit is the one
        // the commit locks out.
        let accepted_head = Self::head_commit(&source_dir);

        let published = self.publish_fetched_source(spec, &source_dir, pinned_ref, printer);
        if published.is_err() {
            self.restore_accepted_checkout(
                &spec.name,
                &source_dir,
                accepted_head.as_deref(),
                printer,
            );
        }
        published
    }

    /// Fetch (or clone) the subscribed ref, judge what arrived, and publish it
    /// into the in-memory source map. Every `Err` leaves the checkout for
    /// [`Self::restore_accepted_checkout`] to put back — this function never
    /// decides what a refusal costs.
    fn publish_fetched_source(
        &mut self,
        spec: &SourceSpec,
        source_dir: &Path,
        pinned_ref: Option<ResolvedRef>,
        printer: &Printer,
    ) -> Result<()> {
        let cached_before = source_dir.exists();
        let target = match (&pinned_ref, cached_before) {
            (Some(resolved), true) => {
                Some(self.fetch_pinned_ref(spec, source_dir, resolved, printer)?)
            }
            (Some(resolved), false) => {
                self.clone_pinned_source(spec, source_dir, resolved, printer)?;
                None
            }
            (None, true) => self.fetch_source(spec, source_dir, printer)?,
            (None, false) => {
                self.clone_source(spec, source_dir, printer)?;
                None
            }
        };
        let resolved_ref = pinned_ref.and_then(|r| match r {
            ResolvedRef::Tag { tag, .. } => Some(tag),
            ResolvedRef::Commit(_) => None,
        });

        // Judged before the checkout moves: a run that is killed or refused
        // here leaves the cache on content the user approved.
        if let Some((commit, changes)) =
            self.hold_back_unapproved(spec, source_dir, cached_before, target, printer)?
        {
            // Approved content that cannot be read composes nothing. Failing the
            // load over it would leave no run able to approve the commit that
            // repairs it.
            if self.parse_manifest(&spec.name, source_dir).is_ok() {
                self.publish_checkout(spec, source_dir.to_path_buf(), None, printer)?;
            } else {
                self.sources.remove(&spec.name);
            }
            self.pending.insert(
                spec.name.clone(),
                PendingApproval {
                    commit,
                    resolved_ref,
                    changes,
                },
            );
            return Ok(());
        }
        if let Some(target) = target {
            self.move_checkout(spec, source_dir, &target.to_string())?;
        }
        self.publish_checkout(spec, source_dir.to_path_buf(), resolved_ref, printer)
    }

    /// The commit a load may not check out yet, with what it asks for on top of
    /// the approved one, or `None` when nothing was added. `target` is where
    /// the checkout would move, `None` when it is there already (a fresh clone,
    /// or a branch with nothing new). On `Some` the checkout holds approved
    /// content.
    fn hold_back_unapproved(
        &self,
        spec: &SourceSpec,
        source_dir: &Path,
        cached_before: bool,
        target: Option<git2::Oid>,
        printer: &Printer,
    ) -> Result<Option<(String, Vec<crate::composition::PermissionChange>)>> {
        if self.subscribing {
            return Ok(None);
        }
        let to_git_err = |e: git2::Error| SourceError::GitError {
            name: spec.name.clone(),
            message: e.to_string(),
        };
        let repo = Repository::open(source_dir).map_err(to_git_err)?;
        let head = repo
            .head()
            .and_then(|h| h.peel_to_commit())
            .map_err(to_git_err)?
            .id();
        let target = target.unwrap_or(head);

        let recorded = match self.recorded_commit(spec)? {
            Some(oid) if oid != target && repo.find_commit(oid).is_err() => {
                let sha = oid.to_string();
                match self.fetch_approved_commit(spec, source_dir, &sha, printer) {
                    Ok(()) => Some(oid),
                    // The cache was approved commit by commit, so it can stand
                    // in for a record that upstream no longer serves. A fresh
                    // clone has nothing to stand in.
                    Err(_) if cached_before => None,
                    Err(_) => {
                        return Err(SourceError::GitError {
                            name: spec.name.clone(),
                            message: format!(
                                "the approved commit {} recorded in sources.lock is no longer in the repository, so its permissions cannot be compared; remove the source's entry from sources.lock to approve the current content",
                                crate::short_commit(&sha)
                            ),
                        }
                        .into());
                    }
                }
            }
            recorded => recorded,
        };
        let Some(approved) = recorded.or(cached_before.then_some(head)) else {
            return Ok(None);
        };

        let changes = approval::added_permissions(&repo, &spec.name, approved, target)?;
        if changes.is_empty() {
            return Ok(None);
        }
        let commit = target.to_string();
        // A signature the source has to carry is judged before anybody is asked
        // about the content it covers.
        let constraints = approval::manifest_at(&repo, &spec.name, target)?
            .spec
            .policy
            .constraints;
        if spec.requires_signed_commits(constraints.require_signed_commits) && !self.allow_unsigned
        {
            verify_signature_at(&spec.name, source_dir, &commit)?;
        }
        if !approval::added_permissions(&repo, &spec.name, approved, head)?.is_empty() {
            reset_checkout_to(source_dir, &approved.to_string(), LocalEdits::Discard).map_err(
                |message| SourceError::GitError {
                    name: spec.name.clone(),
                    message,
                },
            )?;
        }
        Ok(Some((commit, changes)))
    }

    /// Bring the recorded commit into a clone that does not hold it.
    ///
    /// A clone is one commit deep, and a second commit fetched at the same depth
    /// has no recorded ancestry to the first: the branch could then never
    /// fast-forward from the approved commit to the current one. So the history
    /// comes first, and the commit is fetched by itself only when the branch
    /// does not lead to it.
    fn fetch_approved_commit(
        &self,
        spec: &SourceSpec,
        source_dir: &Path,
        sha: &str,
        printer: &Printer,
    ) -> Result<()> {
        let mut cmd = crate::git_cmd_safe(
            Some(&spec.origin.url),
            Some(spec.origin.ssh_strict_host_key_checking),
        );
        cmd.args([
            "-C",
            // absolute-path-ok: git argv, which takes the absolute path
            &source_dir.display().to_string(),
            "fetch",
            "--unshallow",
            "origin",
        ]);
        // A complete clone refuses `--unshallow`, and the lookup below is what
        // decides either way.
        let _ = crate::command_output_with_timeout(&mut cmd, crate::GIT_NETWORK_TIMEOUT);
        let holds_it = Repository::open(source_dir)
            .and_then(|repo| repo.find_commit(git2::Oid::from_str(sha)?).map(|_| ()))
            .is_ok();
        if holds_it {
            return Ok(());
        }
        self.fetch_ref_with_fallback(spec, source_dir, sha, sha, printer)
    }

    /// The commit `sources.lock` records as approved for `spec`.
    fn recorded_commit(&self, spec: &SourceSpec) -> Result<Option<git2::Oid>> {
        match self.config_dir.as_deref() {
            Some(dir) => approval::recorded_commit(dir, &spec.name, &spec.origin.url),
            None => Ok(None),
        }
    }

    /// Move the checkout to `commit`, which its object store holds: detached
    /// for a pinned source, on the tracked branch for any other.
    fn move_checkout(&self, spec: &SourceSpec, source_dir: &Path, commit: &str) -> Result<()> {
        if spec.sync.pin_version.is_some() {
            return self.git_checkout_detached(spec, source_dir, commit);
        }
        let to_git_err = |e: git2::Error| SourceError::GitError {
            name: spec.name.clone(),
            message: e.to_string(),
        };
        let repo = Repository::open(source_dir).map_err(to_git_err)?;
        let refname = format!("refs/heads/{}", spec.origin.branch);
        if let Ok(mut reference) = repo.find_reference(&refname) {
            let target = git2::Oid::from_str(commit).map_err(to_git_err)?;
            reference
                .set_target(target, "cfgd source fetch")
                .map_err(to_git_err)?;
        }
        repo.set_head(&refname).map_err(to_git_err)?;
        repo.checkout_head(Some(git2::build::CheckoutBuilder::default().force()))
            .map_err(to_git_err)?;
        Ok(())
    }

    /// Judge the checkout at `source_dir` and publish it into the in-memory
    /// source map.
    fn publish_checkout(
        &mut self,
        spec: &SourceSpec,
        source_dir: PathBuf,
        resolved_ref: Option<String>,
        printer: &Printer,
    ) -> Result<()> {
        let manifest = self.parse_manifest(&spec.name, &source_dir)?;

        // Signature verification: if the source requires signed commits, verify HEAD
        self.verify_commit_signature(
            spec,
            &source_dir,
            &manifest.spec.policy.constraints,
            printer,
        )?;

        let last_commit = Self::head_commit(&source_dir);
        let head_signed = head_signature_accepted(&spec.name, &source_dir);

        let cached = CachedSource {
            name: spec.name.clone(),
            origin_url: spec.origin.url.clone(),
            origin_branch: spec.origin.branch.clone(),
            local_path: source_dir,
            manifest,
            last_commit,
            last_fetched: Some(crate::utc_now_iso8601()),
            resolved_ref,
            head_signed,
        };

        self.sources.insert(spec.name.clone(), cached);
        Ok(())
    }

    /// Put the cache back where a refused fetch found it: on the last accepted
    /// commit, or — when this run is the one that created the checkout — gone.
    ///
    /// The two arms are what make composing a refused commit unrepresentable:
    /// after this returns the cache holds a commit some earlier load accepted,
    /// or it holds nothing at all and the next load clones afresh. A reset that
    /// itself fails falls through to the removal rather than leaving the
    /// rejected commit standing. Called under the source-cache lock (from
    /// [`Self::load_source_guarded`]), which is why the removal is inline
    /// rather than through [`discard_cached_checkout`], whose own acquire
    /// would deadlock against the guard already held.
    fn restore_accepted_checkout(
        &mut self,
        name: &str,
        source_dir: &Path,
        accepted_head: Option<&str>,
        printer: &Printer,
    ) {
        if let Some(commit) = accepted_head {
            match reset_checkout_to(source_dir, commit, LocalEdits::Discard) {
                Ok(()) => {
                    // The map still describes that commit, so the entry an
                    // earlier load left is exactly what the checkout now holds.
                    printer.status_simple(
                        Role::Info,
                        format!(
                            "Source '{name}': kept the previously accepted commit {}",
                            crate::short_commit(commit)
                        ),
                    );
                    return;
                }
                // The removal below is what discards the checkout, and it may
                // fail too, so claiming the discard HERE in the past tense
                // would report one event as two contradictory lines.
                Err(e) => printer.status_simple(
                    Role::Warn,
                    format!(
                        "Source '{name}': could not restore the previously accepted commit ({e})"
                    ),
                ),
            }
        }

        // Nothing accepted survives here, so nothing may stay composed either.
        self.sources.remove(name);
        match std::fs::remove_dir_all(source_dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => printer.status_simple(
                Role::Warn,
                format!("Source '{name}': could not discard the refused checkout: {e}"),
            ),
        }
    }

    /// Parse and signature-verify a cached checkout, answering its manifest.
    ///
    /// A refusal UN-COMPOSES the source: `self.sources` loses whatever an
    /// earlier accepted load of the same name left there, the same rule
    /// `restore_accepted_checkout` holds on the fetch path. Nothing a
    /// subscription's demand refuses may stay composed — the map is what
    /// [`SourceManager::get`] answers from, and a caller that reports the
    /// failure and reads on (`cfgd source show`) would otherwise render the
    /// manifest of a head it had just refused. The checkout itself stays on
    /// disk, `cfgd sync` being the one command that can repair it.
    ///
    /// Both read-path refusals settle here, so neither can hold the rule
    /// differently: the ordinary cached load, and the pin-not-found fallback
    /// that returns straight out of `load_source` past the verify-then-publish
    /// block below it.
    fn judge_cached_head(
        &mut self,
        spec: &SourceSpec,
        source_dir: &Path,
        printer: &Printer,
    ) -> Result<ConfigSourceDocument> {
        self.parse_manifest(&spec.name, source_dir)
            .and_then(|manifest| {
                self.verify_commit_signature(
                    spec,
                    source_dir,
                    &manifest.spec.policy.constraints,
                    printer,
                )?;
                if let Some(approved) = self.recorded_commit(spec)? {
                    approval::refuse_unapproved_head(&spec.name, source_dir, approved)?;
                }
                Ok(manifest)
            })
            .inspect_err(|_| {
                self.sources.remove(&spec.name);
            })
    }

    /// Insert a source from its existing on-disk checkout without re-fetching.
    /// Used when a `pinVersion` no longer resolves but a prior successful load
    /// left a usable checkout: judge the cached head through
    /// [`Self::judge_cached_head`] and keep it composed at the
    /// previously-resolved ref. A corrupt manifest or failed signature still
    /// surfaces as an error, un-composing the source with it — only the
    /// pin-not-found case routes here.
    fn load_from_existing_cache(
        &mut self,
        spec: &SourceSpec,
        source_dir: &Path,
        printer: &Printer,
    ) -> Result<()> {
        let manifest = self.judge_cached_head(spec, source_dir, printer)?;

        let last_commit = Self::head_commit(source_dir);
        let head_signed = head_signature_accepted(&spec.name, source_dir);

        let cached = CachedSource {
            name: spec.name.clone(),
            origin_url: spec.origin.url.clone(),
            origin_branch: spec.origin.branch.clone(),
            local_path: source_dir.to_path_buf(),
            manifest,
            last_commit,
            last_fetched: None,
            resolved_ref: None,
            head_signed,
        };

        self.sources.insert(spec.name.clone(), cached);
        Ok(())
    }

    /// The origin URL the cached checkout at `source_dir` records, or `None`
    /// for a directory that is not a repository or has no `origin` remote.
    /// `None` is deliberately NOT an answer about mismatch: the sync path
    /// discards it as unfetchable either way, while the read path falls
    /// through so a corrupt cache keeps hitting the parse/signature hard
    /// errors it always has instead of being quietly skipped.
    fn cached_recorded_origin(source_dir: &Path) -> Option<String> {
        // The verdict derived from this read is replayed to the operator on
        // every tick that reuses the composition, so the file it rests on has to
        // be part of what retires that composition. Re-pointing an origin in
        // place need not move the checkout directory's own stamp.
        crate::record_config_input(&source_dir.join(".git").join("config"));
        let repo = Repository::open(source_dir).ok()?;
        let remote = repo.find_remote("origin").ok()?;
        remote.url().ok().map(str::to_owned)
    }

    /// Fetch updates for an already-cloned source, leaving its checkout where
    /// it is. Answers the commit the tracked branch can fast-forward to.
    fn fetch_source(
        &self,
        spec: &SourceSpec,
        source_dir: &Path,
        printer: &Printer,
    ) -> Result<Option<git2::Oid>> {
        let to_git_err = |e: git2::Error| SourceError::GitError {
            name: spec.name.clone(),
            message: e.to_string(),
        };

        // Try git CLI first with live progress output.
        let mut cmd = crate::git_cmd_safe(
            Some(&spec.origin.url),
            Some(spec.origin.ssh_strict_host_key_checking),
        );
        cmd.args([
            "-C",
            // absolute-path-ok: git argv, which takes the absolute path
            &source_dir.display().to_string(),
            "fetch",
            "origin",
            &spec.origin.branch,
        ]);

        // Silent on success: every caller already says the outcome (`Updated 1
        // source`, the plan header), and a failure falls through to the
        // libgit2 arm below, which settles its own line.
        let label = format!("Fetching source:{}", spec.name);
        let cli_result = printer.run_silent(&mut cmd, &label);
        let cli_ok = matches!(&cli_result, Ok(output) if output.status.success());

        if !cli_ok {
            // Fall back to libgit2. `Repository::open`/`find_remote` are local
            // handle acquisition, not the fetch the spinner narrates — hoisted
            // above it so an early `?` here never leaves a running spinner
            // behind with nothing left to settle it.
            let repo = Repository::open(source_dir).map_err(to_git_err)?;
            let mut remote = repo.find_remote("origin").map_err(to_git_err)?;

            let spinner = printer.spinner(format!("Fetching source:{} (libgit2)", spec.name));

            let mut fo = FetchOptions::new();
            let mut callbacks = RemoteCallbacks::new();
            callbacks.credentials(crate::git_ssh_credentials);
            fo.remote_callbacks(callbacks);

            let fetch_result = remote
                .fetch(&[&spec.origin.branch], Some(&mut fo), None)
                .map_err(|e| SourceError::FetchFailed {
                    name: spec.name.clone(),
                    message: crate::join_clauses([e.to_string(), git_cli_failure(&cli_result)]),
                });

            match &fetch_result {
                Ok(_) => {
                    let _ = spinner.finish_ok(format!("Fetched source '{}' (libgit2)", spec.name));
                }
                // Silent on the failing arm: the failure this bar would settle
                // is the error the call RETURNS, and every receiver words it.
                Err(_) => spinner.finish_silent(),
            }
            fetch_result?;
        }

        let repo = Repository::open(source_dir).map_err(to_git_err)?;

        let fetch_head = repo.find_reference("FETCH_HEAD").map_err(to_git_err)?;
        let fetch_commit = repo
            .reference_to_annotated_commit(&fetch_head)
            .map_err(to_git_err)?;

        let (analysis, _) = repo.merge_analysis(&[&fetch_commit]).map_err(to_git_err)?;
        Ok(analysis.is_fast_forward().then(|| fetch_commit.id()))
    }

    /// Clone a new source repo. Tries git CLI first (respects system credential
    /// helpers and SSH config), falls back to libgit2.
    fn clone_source(&self, spec: &SourceSpec, source_dir: &Path, printer: &Printer) -> Result<()> {
        // Ensure parent dir exists but not source_dir itself (git clone creates it)
        if let Some(parent) = source_dir.parent() {
            std::fs::create_dir_all(parent).map_err(|e| SourceError::CacheError {
                message: format!("cannot create cache dir: {}", e),
            })?;
        }

        // Try git CLI first with live progress output.
        // --depth=1: only fetch latest commit (limits repo size for DoS protection)
        // --no-recurse-submodules: prevent malicious submodule URLs (SSRF, credential theft)
        // --single-branch: only fetch the target branch
        let mut cmd = crate::git_cmd_safe(
            Some(&spec.origin.url),
            Some(spec.origin.ssh_strict_host_key_checking),
        );
        cmd.args([
            "clone",
            "--depth=1",
            "--single-branch",
            "--no-recurse-submodules",
            "--branch",
            &spec.origin.branch,
            "--end-of-options",
            &spec.origin.url,
            // absolute-path-ok: the clone destination in git argv, which takes the absolute path
            &source_dir.display().to_string(),
        ]);

        // Silent on success, like the fetch above and for the same reason: the
        // caller's own line already names the source, so a settled clone row
        // prints the owner twice on two consecutive lines. A failure falls
        // through to the libgit2 arm below, which settles its own.
        let label = format!("Cloning source:{}", spec.name);
        let cli_result = printer.run_silent(&mut cmd, &label);
        if matches!(&cli_result, Ok(output) if output.status.success()) {
            // Restrict cloned directory to owner-only access
            restrict_cache_dir_to_owner(source_dir, printer);
            return Ok(());
        }

        // Clean up partial clone before libgit2 retry
        let _ = std::fs::remove_dir_all(source_dir);

        // Fall back to libgit2 with spinner
        let spinner = printer.spinner(format!("Cloning source:{} (libgit2)", spec.name));

        let mut fo = FetchOptions::new();
        if spec.origin.url.starts_with("git@") || spec.origin.url.starts_with("ssh://") {
            let mut callbacks = RemoteCallbacks::new();
            callbacks.credentials(crate::git_ssh_credentials);
            fo.remote_callbacks(callbacks);
        }

        // libgit2's local transport refuses a shallow fetch, and a local clone
        // has no transfer for the depth to bound.
        if !is_local_git_url(&spec.origin.url) {
            fo.depth(1);
        }
        let mut builder = git2::build::RepoBuilder::new();
        builder.fetch_options(fo);
        builder.branch(&spec.origin.branch);

        let clone_result =
            builder
                .clone(&spec.origin.url, source_dir)
                .map_err(|e| SourceError::FetchFailed {
                    name: spec.name.clone(),
                    message: crate::join_clauses([e.to_string(), git_cli_failure(&cli_result)]),
                });

        match &clone_result {
            Ok(_) => {
                let _ = spinner.finish_ok(format!("Cloned source '{}' (libgit2)", spec.name));
            }
            // Silent on the failing arm: the failure this bar would settle is
            // the error the call RETURNS, and every receiver words it.
            Err(_) => spinner.finish_silent(),
        }
        clone_result?;

        // Restrict cloned directory to owner-only access
        restrict_cache_dir_to_owner(source_dir, printer);

        Ok(())
    }

    /// Clone a source pinned to a resolved git ref (tag or commit SHA).
    ///
    /// Tags use the same fully-hardened shallow `--branch <tag>` clone as the
    /// branch path (libgit2 fallback included). Commit SHAs cannot be cloned
    /// via `--branch`, so the default branch is cloned shallow and the commit is
    /// fetched-by-SHA then checked out (detached); a server that refuses
    /// `allowReachableSHA1InWant` triggers a deeper fetch fallback (announced via
    /// a Printer note so the depth relaxation is never silent). Every clone of a
    /// remote keeps `--depth=1`, and every clone fetches no submodule and keeps
    /// `0o700` directory perms.
    fn clone_pinned_source(
        &self,
        spec: &SourceSpec,
        source_dir: &Path,
        resolved: &ResolvedRef,
        printer: &Printer,
    ) -> Result<()> {
        match resolved {
            ResolvedRef::Tag { tag, .. } => {
                let tag_spec = SourceSpec {
                    origin: OriginSpec {
                        branch: tag.clone(),
                        ..spec.origin.clone()
                    },
                    ..spec.clone()
                };
                self.clone_source(&tag_spec, source_dir, printer)
            }
            ResolvedRef::Commit(sha) => self.clone_commit_source(spec, source_dir, sha, printer),
        }
    }

    /// Clone the default/declared branch shallow, then fetch + checkout a commit SHA.
    /// On ANY failure the partial clone is removed so the next `load_source` does
    /// not mistake a broken directory for a usable cache entry.
    fn clone_commit_source(
        &self,
        spec: &SourceSpec,
        source_dir: &Path,
        sha: &str,
        printer: &Printer,
    ) -> Result<()> {
        self.clone_commit_source_inner(spec, source_dir, sha, printer)
            .inspect_err(|_| {
                let _ = std::fs::remove_dir_all(source_dir);
            })
    }

    fn clone_commit_source_inner(
        &self,
        spec: &SourceSpec,
        source_dir: &Path,
        sha: &str,
        printer: &Printer,
    ) -> Result<()> {
        if let Some(parent) = source_dir.parent() {
            std::fs::create_dir_all(parent).map_err(|e| SourceError::CacheError {
                message: format!("cannot create cache dir: {}", e),
            })?;
        }

        let mut cmd = crate::git_cmd_safe(
            Some(&spec.origin.url),
            Some(spec.origin.ssh_strict_host_key_checking),
        );
        cmd.args([
            "clone",
            "--depth=1",
            "--single-branch",
            "--no-recurse-submodules",
            "--end-of-options",
            &spec.origin.url,
            &source_dir.display().to_string(),
        ]);
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());
        // Silent on success: the failure arm below carries its own error.
        let label = format!("Cloning source:{}", spec.name);
        let cli_result = printer.run_silent(&mut cmd, &label);
        if !matches!(&cli_result, Ok(output) if output.status.success()) {
            return Err(SourceError::FetchFailed {
                name: spec.name.clone(),
                message: crate::join_clauses([
                    format!("failed to clone '{}' for commit pin", spec.origin.url),
                    git_cli_failure(&cli_result),
                ]),
            }
            .into());
        }
        restrict_cache_dir_to_owner(source_dir, printer);

        // Shallow-first/stepped-deepen/unbounded fetch of the pinned commit, then
        // detached checkout. `fetch_ref_with_fallback` inserts `--end-of-options`.
        self.fetch_ref_with_fallback(spec, source_dir, sha, sha, printer)?;
        self.git_checkout_detached(spec, source_dir, sha)
    }

    /// Parse the ConfigSource manifest from a source directory.
    pub fn parse_manifest(&self, name: &str, source_dir: &Path) -> Result<ConfigSourceDocument> {
        read_manifest(name, source_dir)
    }

    /// Verify the HEAD commit of a source repo has a valid GPG or SSH signature.
    ///
    /// The requirement is [`SourceSpec::requires_signed_commits`]: the
    /// subscriber's `subscription.requireSignedCommits` ORed with the manifest's
    /// `constraints.requireSignedCommits`. It takes the SPEC rather than a name
    /// precisely so the subscriber's half cannot be forgotten here — the
    /// manifest half arrives from inside the cached clone, which is the one
    /// thing a planted cache controls. `allow_unsigned` on this SourceManager
    /// still bypasses both.
    pub(crate) fn verify_commit_signature(
        &mut self,
        spec: &SourceSpec,
        source_dir: &Path,
        constraints: &crate::config::SourceConstraints,
        printer: &Printer,
    ) -> Result<()> {
        if !spec.requires_signed_commits(constraints.require_signed_commits) {
            return Ok(());
        }

        let name = spec.name.as_str();
        if self.allow_unsigned {
            self.bypass_advisory(
                printer,
                format!(
                    "Source '{name}' requires signed commits, but --allow-unsigned is set — composing it WITHOUT verifying its signature"
                ),
            );
            return Ok(());
        }

        verify_head_signature(name, source_dir)?;
        // The user asked for signed commits, so the check having RUN is part of
        // what they asked for. An ordinary status: a read path composes at
        // `Verbosity::Quiet` and correctly says nothing, and a failure is an
        // error rather than a line.
        printer.status_simple(
            Role::Ok,
            format!("Source '{name}': HEAD commit signature verified"),
        );
        Ok(())
    }

    /// Resolve a `pinVersion` value to a concrete git ref against the remote.
    ///
    /// The pin is interpreted (in order):
    /// 1. A semver range (after [`normalize_semver_pin`]) — list the remote's
    ///    tags, strip a leading `v`, filter by the range, and select the highest
    ///    matching tag.
    /// 2. A 7–40 hex commit SHA.
    /// 3. An exact tag name that matches a remote tag verbatim.
    ///
    /// This pins against the remote's git refs rather than the source's
    /// self-reported `metadata.version`, so a source cannot bypass the pin by
    /// editing its own manifest. (Signature verification of the resulting HEAD
    /// is a separate step — see [`Self::verify_commit_signature`].)
    fn resolve_pinned_ref(&self, spec: &SourceSpec, pin: &str) -> Result<ResolvedRef> {
        let tags = list_remote_tags(&spec.name, &spec.origin)?;
        resolve_ref_from_tags(&spec.name, pin, &tags)
    }

    /// Fetch a previously-resolved pinned ref into an already-cloned source and
    /// answer the commit it names. Re-resolution of a semver range may have
    /// selected a different (higher) tag than the last load, and a SHA re-pin may
    /// target a commit absent from the existing shallow clone. The checkout stays
    /// where it is.
    fn fetch_pinned_ref(
        &self,
        spec: &SourceSpec,
        source_dir: &Path,
        resolved: &ResolvedRef,
        printer: &Printer,
    ) -> Result<git2::Oid> {
        // The existing shallow clone was created for a different ref, so the
        // newly-resolved tag/commit may be absent. Fetch it (with the same
        // stepped-depth fallback as the initial commit clone) before checkout.
        match resolved {
            ResolvedRef::Tag { tag, .. } => self.fetch_ref_with_fallback(
                spec,
                source_dir,
                &format!("refs/tags/{tag}:refs/tags/{tag}"),
                tag,
                printer,
            )?,
            ResolvedRef::Commit(sha) => {
                self.fetch_ref_with_fallback(spec, source_dir, sha, sha, printer)?
            }
        }

        let revision = match resolved {
            ResolvedRef::Tag { tag, .. } => format!("refs/tags/{tag}"),
            ResolvedRef::Commit(sha) => sha.clone(),
        };
        Repository::open(source_dir)
            .and_then(|repo| Ok(repo.revparse_single(&revision)?.peel_to_commit()?.id()))
            .map_err(|e| {
                SourceError::GitError {
                    name: spec.name.clone(),
                    message: e.to_string(),
                }
                .into()
            })
    }

    /// Fetch a single ref (tag refspec or bare commit SHA) into an existing
    /// clone, preserving the shallow-first/stepped-deepen/unbounded ladder.
    ///
    /// `fetch_arg` is the positional passed to `git fetch origin <fetch_arg>`
    /// (a `refs/tags/x:refs/tags/x` refspec or a SHA); `display` names the ref
    /// in the Printer note. Each step inserts `--end-of-options` so an
    /// attacker-shaped tag/refspec can never be parsed as a git flag.
    fn fetch_ref_with_fallback(
        &self,
        spec: &SourceSpec,
        source_dir: &Path,
        fetch_arg: &str,
        display: &str,
        printer: &Printer,
    ) -> Result<()> {
        let dir = source_dir.display().to_string();
        let run_fetch = |depth: Option<u32>| -> std::result::Result<(), String> {
            let mut cmd = crate::git_cmd_safe(
                Some(&spec.origin.url),
                Some(spec.origin.ssh_strict_host_key_checking),
            );
            cmd.args(["-C", &dir, "fetch"]);
            if let Some(d) = depth {
                cmd.arg(format!("--depth={d}"));
            }
            cmd.args(["origin", "--end-of-options", fetch_arg]);
            let attempt = crate::command_output_with_timeout(&mut cmd, crate::GIT_NETWORK_TIMEOUT);
            match &attempt {
                Ok(output) if output.status.success() => Ok(()),
                Ok(output) => Err(git_cli_refusal(
                    &output.status,
                    &crate::stderr_lossy_trimmed(output),
                )),
                Err(e) => Err(git_cli_unavailable(e)),
            }
        };

        // 1) shallow. 2) stepped deepen (keeps a size bound for the common case).
        // 3) unbounded — last resort for a deeply-buried commit.
        if run_fetch(Some(1)).is_ok() {
            return Ok(());
        }
        printer.note(format!(
            "Source '{}': shallow fetch of {} failed; deepening fetch (--depth=50)",
            spec.name, display
        ));
        if run_fetch(Some(50)).is_ok() {
            return Ok(());
        }
        printer.note(format!(
            "Source '{}': stepped deepen of {} failed; fetching full history",
            spec.name, display
        ));
        run_fetch(None).map_err(|git_cli| {
            SourceError::FetchFailed {
                name: spec.name.clone(),
                message: crate::join_clauses([
                    format!("could not fetch ref '{}' from origin", display),
                    git_cli,
                ]),
            }
            .into()
        })
    }

    /// Run a detached-HEAD `git checkout <target>` in the source dir.
    ///
    /// The (attacker-influenced) target is guarded by
    /// [`crate::refuse_option_like_revision`] and a TRAILING `--`, never by
    /// `--end-of-options`, which `git checkout` rejects outright on git 2.43.0
    /// and older (accepted only from 2.43.7 on).
    fn git_checkout_detached(
        &self,
        spec: &SourceSpec,
        source_dir: &Path,
        target: &str,
    ) -> Result<()> {
        crate::refuse_option_like_revision(target).map_err(|message| SourceError::GitError {
            name: spec.name.clone(),
            message,
        })?;
        let mut checkout = crate::git_cmd_local();
        checkout.args([
            "-C",
            &source_dir.display().to_string(),
            "-c",
            "advice.detachedHead=false",
            "checkout",
            "--detach",
            target,
            "--",
        ]);
        checkout.stdout(std::process::Stdio::piped());
        checkout.stderr(std::process::Stdio::piped());
        let output = crate::command_output_with_timeout(&mut checkout, crate::COMMAND_TIMEOUT)
            .map_err(|e| SourceError::GitError {
                name: spec.name.clone(),
                message: format!("failed to checkout '{}': {}", target, e),
            })?;
        if !output.status.success() {
            return Err(SourceError::GitError {
                name: spec.name.clone(),
                message: format!(
                    "checkout of '{}' failed: {}",
                    target,
                    crate::stderr_lossy_trimmed(&output)
                ),
            }
            .into());
        }
        Ok(())
    }

    /// Get the HEAD commit hash for a repo. `None` when the path is no
    /// checkout yet, which is how a caller asking BEFORE a fetch learns there
    /// was nothing to move from.
    pub fn head_commit(source_dir: &Path) -> Option<String> {
        let repo = Repository::open(source_dir).ok()?;
        let head = repo.head().ok()?;
        head.target().map(|oid| oid.to_string())
    }

    /// Get a cached source by name.
    pub fn get(&self, name: &str) -> Option<&CachedSource> {
        self.sources.get(name)
    }

    /// Get all cached sources.
    pub fn all_sources(&self) -> &HashMap<String, CachedSource> {
        &self.sources
    }

    /// Load a profile from a source's profiles directory.
    pub fn load_source_profile(
        &self,
        source_name: &str,
        profile_name: &str,
    ) -> Result<ProfileDocument> {
        let cached = self
            .sources
            .get(source_name)
            .ok_or_else(|| SourceError::NotFound {
                name: source_name.to_string(),
            })?;

        // Chokepoint lookup: accepts both the canonical bundle form
        // (profiles/<name>/profile.yaml) and the legacy flat form, and fails
        // closed when both coexist in the clone.
        let profiles_dir = cached.local_path.join(PROFILES_DIR);
        let profile_path = match crate::config::find_profile_path(&profiles_dir, profile_name) {
            Ok(path) => path,
            Err(crate::errors::ConfigError::ProfileNotFound { .. }) => {
                return Err(SourceError::ProfileNotFound {
                    name: source_name.to_string(),
                    profile: profile_name.to_string(),
                }
                .into());
            }
            Err(other) => return Err(other.into()),
        };

        crate::config::load_profile(&profile_path)
    }

    /// Get the source profiles directory path.
    pub fn source_profiles_dir(&self, source_name: &str) -> Result<PathBuf> {
        let cached = self
            .sources
            .get(source_name)
            .ok_or_else(|| SourceError::NotFound {
                name: source_name.to_string(),
            })?;
        Ok(cached.local_path.join(PROFILES_DIR))
    }

    /// Deterministic on-disk profiles-directory path for a source name, derived
    /// from the cache layout WITHOUT requiring the source to be loaded into the
    /// in-memory map. Unlike [`source_profiles_dir`](Self::source_profiles_dir),
    /// this never fails on an unloaded source and performs no network or
    /// signature work — it is the offline-scan entry point (e.g. a CLI smart
    /// error that wants to know whether a subscribed source would provide a
    /// given profile). The returned path may not exist.
    pub fn cached_profiles_dir(&self, source_name: &str) -> PathBuf {
        self.cache_dir.join(source_name).join(PROFILES_DIR)
    }

    /// Get the source modules directory path (`<cache>/modules`), where bodies
    /// for the names in the manifest's `provides.modules` allow-list live.
    pub fn source_modules_dir(&self, source_name: &str) -> Result<PathBuf> {
        let cached = self
            .sources
            .get(source_name)
            .ok_or_else(|| SourceError::NotFound {
                name: source_name.to_string(),
            })?;
        Ok(crate::declared_modules_dir(&cached.local_path))
    }

    /// The module names this source declares as deliverable — the manifest's
    /// `spec.provides.modules` allow-list. A module body present in the cache but
    /// absent from this list is NOT delivered to subscribers.
    pub fn available_source_modules(&self, source_name: &str) -> Result<Vec<String>> {
        let cached = self
            .sources
            .get(source_name)
            .ok_or_else(|| SourceError::NotFound {
                name: source_name.to_string(),
            })?;
        Ok(cached.manifest.spec.provides.modules.clone())
    }

    /// Get the source files directory path.
    pub fn source_files_dir(&self, source_name: &str) -> Result<PathBuf> {
        let cached = self
            .sources
            .get(source_name)
            .ok_or_else(|| SourceError::NotFound {
                name: source_name.to_string(),
            })?;
        Ok(cached.local_path.join("files"))
    }

    /// Remove a source from cache.
    pub fn remove_source(&mut self, name: &str, printer: &Printer) -> Result<()> {
        self.sources
            .remove(name)
            .ok_or_else(|| SourceError::NotFound {
                name: name.to_string(),
            })?;

        discard_cached_checkout(&self.cache_dir, name, printer)
    }

    /// Compose this manager's already-loaded sources with a local resolved
    /// profile into the effective desired state.
    ///
    /// This is the single composition code path shared by every command (CLI
    /// read/write paths and the daemon reconcile loop): build a
    /// [`CompositionInput`](crate::composition::CompositionInput) per loaded
    /// source, run [`compose`](crate::composition::compose) (fatal on constraint
    /// violations — the sole fail-closed chokepoint), then populate the
    /// `source_commits` and `source_module_roots` that only a `SourceManager`
    /// can supply. Sources listed in `cfg_sources` but not currently loaded
    /// (e.g. cache-miss on a read path) are skipped here.
    ///
    /// Conflict *display* and *persistence* are left to the caller (it owns the
    /// printer-section style and the state store); the returned
    /// [`CompositionResult::conflicts`](crate::composition::CompositionResult)
    /// carries them.
    pub fn compose(
        &self,
        cfg_sources: &[SourceSpec],
        local: &ResolvedProfile,
        mode: crate::composition::ConstraintMode,
    ) -> Result<crate::composition::CompositionResult> {
        use crate::composition::{CompositionInput, SubscriptionConfig};

        // Authoritative fail-closed gate. This is the single chokepoint every
        // read/refresh/daemon path flows through, so enforcing `sync.required`
        // here — rather than only in the refresh-time `load_sources` — covers
        // the cache-only paths (diff/status/verify/compliance/checkin, daemon
        // reconcile) by construction. A required source that did not load for
        // ANY reason (cache miss, warn-skip, fetch/manifest/signature failure)
        // is absent from `self.sources`; without this check the loop below would
        // silently `continue` past it, and the daemon's pruning reconcile would
        // then uninstall its packages/modules as phantom drift.
        for spec in cfg_sources {
            if spec.sync.required && self.get(&spec.name).is_none() {
                return Err(crate::errors::CompositionError::RequiredSourceUnavailable {
                    source_name: spec.name.clone(),
                }
                .into());
            }
        }

        let mut inputs = Vec::new();
        let mut skipped_sources = Vec::new();
        for spec in cfg_sources {
            let Some(cached) = self.get(&spec.name) else {
                skipped_sources.push(spec.name.clone());
                continue;
            };

            let mut layers = Vec::new();
            if let Some(ref profile_name) = spec.subscription.profile {
                let profiles_dir = self.source_profiles_dir(&spec.name)?;
                if profiles_dir.exists() {
                    layers = crate::config::resolve_profile(profile_name, &profiles_dir)?.layers;
                }
            }

            inputs.push(CompositionInput {
                source_name: spec.name.clone(),
                priority: spec.subscription.priority,
                policy: cached.manifest.spec.policy.clone(),
                constraints: cached.manifest.spec.policy.constraints.clone(),
                layers,
                subscription: SubscriptionConfig::from_spec(spec),
                allow_scripts: spec.subscription.allow_scripts,
            });
        }

        // No source actually loaded (e.g. every source cache-missed on a read
        // path): return the local profile UNCHANGED. Re-composing with zero
        // inputs would rebuild `merged` from `local.layers` alone, discarding any
        // pre-merged state a caller passed in.
        if inputs.is_empty() {
            let mut resolved = local.clone();
            resolved.merged.skipped_sources = skipped_sources;
            return Ok(crate::composition::CompositionResult {
                resolved,
                conflicts: Vec::new(),
                source_commits: HashMap::new(),
                source_module_roots: Vec::new(),
                constraint_violations: Vec::new(),
            });
        }

        let mut result = crate::composition::compose(local, &inputs, mode)?;
        result.resolved.merged.skipped_sources = skipped_sources;
        result.resolved.merged.loaded_sources =
            inputs.into_iter().map(|input| input.source_name).collect();

        for name in &result.resolved.merged.loaded_sources {
            if let Some(cached) = self.get(name) {
                result
                    .resolved
                    .merged
                    .source_dirs
                    .insert(name.clone(), cached.local_path.clone());
            }
        }

        for spec in cfg_sources {
            if let Some(cached) = self.get(&spec.name)
                && let Some(ref commit) = cached.last_commit
            {
                result
                    .source_commits
                    .insert(spec.name.clone(), commit.clone());
            }
        }

        for spec in cfg_sources {
            if let Some(cached) = self.get(&spec.name) {
                let modules_dir = self.source_modules_dir(&spec.name)?;
                let offered = self.available_source_modules(&spec.name)?;
                // A source's scripts are permitted iff the subscriber opted in or
                // the source does not constrain scripts. This is the same decision
                // the profile-layer enforcement applies (see compose), carried onto
                // the module-resolution path which lives in a different code path.
                let scripts_permitted = spec.subscription.allow_scripts
                    || !cached.manifest.spec.policy.constraints.no_scripts;
                result
                    .source_module_roots
                    .push(crate::modules::SourceModuleRoot {
                        source_name: spec.name.clone(),
                        priority: spec.subscription.priority,
                        modules_dir,
                        offered,
                        scripts_permitted,
                        constraints: cached.manifest.spec.policy.constraints.clone(),
                    });
            }
        }

        Ok(result)
    }

    /// Build a SourceSpec for adding a new source.
    pub fn build_source_spec(name: &str, url: &str, profile: Option<&str>) -> SourceSpec {
        SourceSpec {
            name: name.to_string(),
            origin: OriginSpec {
                origin_type: OriginType::Git,
                url: url.to_string(),
                branch: "master".to_string(),
                auth: None,
                ssh_strict_host_key_checking: Default::default(),
            },
            subscription: crate::config::SubscriptionSpec {
                profile: profile.map(|s| s.to_string()),
                ..Default::default()
            },
            sync: Default::default(),
        }
    }
}

/// The advisory a contended source-cache acquire announces, so the two callers
/// that can wait on it cannot describe the same wait two ways.
fn cache_wait_notice(name: &str) -> String {
    format!("Source '{name}': waiting for another cfgd process to finish updating the source cache")
}

/// Remove the cached checkout of `name` under `cache_dir`, holding the
/// source-cache lock across the removal.
///
/// The ONE deletion of a source's checkout, and why it is not an inline
/// `remove_dir_all` at either caller: unserialized, `cfgd source remove` deletes
/// the tree a concurrent `cfgd sync` is cloning into, which is the same
/// interleaving the lock exists to close on the load side. `cfgd source remove`
/// reaches it directly rather than through
/// [`SourceManager::remove_source`], because that command never populates the
/// in-memory `sources` map its `NotFound` is judged against.
///
/// A checkout that is already gone is not an error: the caller asked for its
/// absence, and another process winning the race delivered exactly that.
pub fn discard_cached_checkout(cache_dir: &Path, name: &str, printer: &Printer) -> Result<()> {
    validate_source_name(name)?;
    let checkout = cache_dir.join(name);
    // Judged before the lock so a removal with no cache at all neither creates
    // the cache root nor leaves a lock file in one.
    if !checkout.exists() {
        return Ok(());
    }
    let _cache_lock = crate::acquire_source_lock(cache_dir, || {
        printer.alert(cache_wait_notice(name));
    })?;
    remove_checkout(&checkout, name)
}

/// The removal itself, for a caller already holding the source-cache lock.
fn remove_checkout(checkout: &Path, name: &str) -> Result<()> {
    match std::fs::remove_dir_all(checkout) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(SourceError::CacheError {
            message: format!("failed to remove cache for '{name}': {e}"),
        }
        .into()),
    }
}

/// What a staging directory's name starts with.
const STAGING_PREFIX: &str = ".staged-";

/// Remove every staging directory older than a day, which no clone still runs in.
/// Best-effort: one that cannot be read or removed takes space and nothing else.
fn remove_abandoned_staging(cache_dir: &Path) {
    const ABANDONED_AFTER: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
    let Ok(entries) = std::fs::read_dir(cache_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let abandoned = entry
            .file_name()
            .to_string_lossy()
            .starts_with(STAGING_PREFIX)
            && entry
                .metadata()
                .and_then(|meta| meta.modified())
                .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > ABANDONED_AFTER));
        if abandoned && let Err(e) = std::fs::remove_dir_all(entry.path()) {
            tracing::debug!(path = %entry.path().display(), error = %e, "abandoned staging directory not removed");
        }
    }
}

/// A private directory inside `cache_dir` to load a source into while the
/// checkout cached under the same name stays as it is. Removed on drop.
///
/// It sits inside the cache root so that [`publish_staged_checkout`] moves the
/// result with a rename on one filesystem. A run killed mid-clone leaves its
/// directory behind, so this and every source load remove the ones older than a
/// day.
pub fn staging_cache_dir(cache_dir: &Path, printer: &Printer) -> Result<tempfile::TempDir> {
    ensure_cache_root(cache_dir, printer)?;
    remove_abandoned_staging(cache_dir);
    tempfile::Builder::new()
        .prefix(STAGING_PREFIX)
        .tempdir_in(cache_dir)
        .map_err(|e| {
            SourceError::CacheError {
                message: format!("cannot create a staging directory: {e}"),
            }
            .into()
        })
}

/// Move the checkout of `name` loaded under `staging` (from
/// [`staging_cache_dir`]) to its place under `cache_dir`, replacing the one
/// that is there. Holds the source-cache lock across the swap.
pub fn publish_staged_checkout(
    cache_dir: &Path,
    staging: &Path,
    name: &str,
    printer: &Printer,
) -> Result<()> {
    validate_source_name(name)?;
    let _cache_lock = crate::acquire_source_lock(cache_dir, || {
        printer.alert(cache_wait_notice(name));
    })?;
    let checkout = cache_dir.join(name);
    remove_checkout(&checkout, name)?;
    // unrecorded-write-ok: places a source checkout in the cache
    std::fs::rename(staging.join(name), &checkout).map_err(|e| {
        SourceError::CacheError {
            message: format!("failed to cache '{name}': {e}"),
        }
        .into()
    })
}

/// What moving a checkout does with changes nobody committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalEdits {
    /// Leave them, and refuse a move that would overwrite one.
    Keep,
    /// Overwrite them: the checkout is a cache cfgd owns.
    Discard,
}

/// Put the checkout at `repo_dir` back on `commit` — branch ref, index and
/// working tree together.
///
/// The rollback half of verify-then-publish, shared by the two paths that move
/// a checkout before its new HEAD can be judged: `SourceManager`'s fetch (see
/// its `restore_accepted_checkout`) and the daemon's auto-pull leg.
/// Neither may leave a refused commit checked out — the composition that runs
/// next reads whatever is on disk — and neither can verify first, the pull and
/// the fetch both being what makes the commit readable at all.
///
/// `edits` says whose working tree it is. A source cache holds only what cfgd
/// cloned, so [`LocalEdits::Discard`] puts every file back with the ref. The
/// user's own repository takes [`LocalEdits::Keep`]: files the two commits
/// agree on keep their edits, and the pull being undone refused to move over
/// an edit to any other.
///
/// `Err` carries the reason as prose for the caller to word: the two callers
/// owe different things afterwards (a refused cache may be discarded outright,
/// the operator's own repository may only be reported on), so this reports and
/// never decides.
pub fn reset_checkout_to(
    repo_dir: &Path,
    commit: &str,
    edits: LocalEdits,
) -> std::result::Result<(), String> {
    crate::refuse_option_like_revision(commit)?;
    let output = crate::command_output_with_timeout(
        crate::git_cmd_local().args([
            "-C",
            &repo_dir.display().to_string(), // native-ok: argv for local git invocation on this host
            "reset",
            match edits {
                LocalEdits::Keep => "--keep",
                LocalEdits::Discard => "--hard",
            },
            "--quiet",
            commit,
            "--",
        ]),
        crate::COMMAND_TIMEOUT,
    )
    .map_err(|e| format!("failed to run git: {e}"))?;

    if !output.status.success() {
        return Err(format!(
            "git reset failed ({}): {}",
            crate::exit_status_reason(&output.status),
            crate::stderr_lossy_trimmed(&output)
        ));
    }
    Ok(())
}

/// Reject a source name that cannot serve as a cache directory of its own.
///
/// The name is the only thing separating one source's cache from another's, and
/// the sync path removes and re-clones that directory. A name of `.` would point
/// at the cache root shared by every source.
fn validate_source_name(name: &str) -> Result<()> {
    crate::validate_plain_name(name).map_err(|e| SourceError::GitError {
        name: name.to_string(),
        message: format!("invalid source name: {e}"),
    })?;
    // A source's checkout is `<cache_dir>/<name>`, and the cache lock is a file
    // at `<cache_dir>/cache.lock`. A source claiming that name would put a
    // directory where the lock file goes, so neither could be opened.
    if name
        .split(['/', '\\'])
        .next()
        .is_some_and(|first| first.eq_ignore_ascii_case(crate::SOURCE_CACHE_LOCK_FILENAME))
    {
        return Err(SourceError::GitError {
            name: name.to_string(),
            message: format!(
                "invalid source name: '{}' is reserved for the source-cache lock",
                crate::SOURCE_CACHE_LOCK_FILENAME
            ),
        }
        .into());
    }
    Ok(())
}

/// Read and parse a cfgd-source.yaml manifest from a directory.
fn read_manifest(name: &str, source_dir: &Path) -> Result<ConfigSourceDocument> {
    let manifest_path = source_dir.join(SOURCE_MANIFEST_FILE);
    crate::record_config_input(&manifest_path);
    if !manifest_path.exists() {
        return Err(SourceError::InvalidManifest {
            name: name.to_string(),
            message: format!("{} not found", SOURCE_MANIFEST_FILE),
        }
        .into());
    }

    let contents =
        std::fs::read_to_string(&manifest_path).map_err(|e| SourceError::InvalidManifest {
            name: name.to_string(),
            message: e.to_string(),
        })?;

    parse_manifest_text(name, &contents)
}

/// Parse a manifest's text, refusing one that offers nothing.
fn parse_manifest_text(name: &str, contents: &str) -> Result<ConfigSourceDocument> {
    let doc = parse_config_source(contents).map_err(|e| SourceError::InvalidManifest {
        name: name.to_string(),
        message: e.to_string(),
    })?;

    if doc.spec.provides.profiles.is_empty()
        && doc.spec.provides.profile_details.is_empty()
        && doc.spec.provides.modules.is_empty()
    {
        return Err(SourceError::EmptyProvides {
            name: name.to_string(),
        }
        .into());
    }

    Ok(doc)
}

/// Check if a directory contains a cfgd-source.yaml manifest.
/// Returns Ok(Some(doc)) if found and valid, Ok(None) if not present,
/// Err if file exists but is invalid.
pub fn detect_source_manifest(dir: &Path) -> Result<Option<ConfigSourceDocument>> {
    let manifest_path = dir.join(SOURCE_MANIFEST_FILE);
    if !manifest_path.exists() {
        return Ok(None);
    }
    let name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown");
    read_manifest(name, dir).map(Some)
}

/// Verify that the HEAD commit of a git repo has a valid GPG or SSH signature.
/// Uses `git log --format=%G?` to check signature status. Returns Ok(()) if the
/// signature is valid (G) or valid with unknown trust (U). Returns an error for
/// unsigned, bad, expired, revoked, or unverifiable signatures.
pub fn verify_head_signature(name: &str, repo_dir: &Path) -> Result<()> {
    verify_signature_at(name, repo_dir, "HEAD")
}

/// [`verify_head_signature`] for any `revision` the repository holds.
fn verify_signature_at(name: &str, repo_dir: &Path, revision: &str) -> Result<()> {
    let status = signature_code(repo_dir, revision).map_err(|message| {
        SourceError::SignatureVerificationFailed {
            name: name.to_string(),
            message,
        }
    })?;
    classify_signature_status(name, &status)
}

/// Whether HEAD at `repo_dir` carries a signature cfgd would ACCEPT — the
/// display half of [`verify_head_signature`], reading the same `%G?` code
/// through the same classifier, so `source list`'s `Signed` column can never
/// disagree with what verification would decide about the same checkout.
///
/// `None` is "cannot say" (no git on PATH, not a repository, git refused) and
/// renders `-`, never `no`: a checkout cfgd could not read is a different fact
/// from a commit that carries no signature.
pub fn head_signature_accepted(name: &str, repo_dir: &Path) -> Option<bool> {
    let code = signature_code(repo_dir, "HEAD").ok()?;
    Some(classify_signature_status(name, &code).is_ok())
}

/// The raw `git log -1 --format=%G?` code for `revision` at `repo_dir`, or the reason
/// it could not be read. The ONE place that shells out for it, so the enforcing
/// and the reporting reader run the same command with the same timeout.
// absolute-path-ok: the string handed back is git's own `%G?` code, and the one
// path render is an argv token this host resolves, already marked `native-ok`.
fn signature_code(repo_dir: &Path, revision: &str) -> std::result::Result<String, String> {
    if !crate::command_available("git") {
        return Err(
            "git CLI is required for signature verification but is not available on PATH".into(),
        );
    }

    let output = crate::command_output_with_timeout(
        crate::git_cmd_local().args([
            "-C",
            &repo_dir.display().to_string(), // native-ok: argv for local git invocation on this host
            "log",
            "--format=%G?",
            "-1",
            revision,
            "--",
        ]),
        crate::COMMAND_TIMEOUT,
    )
    .map_err(|e| format!("failed to run git: {}", e))?;

    if !output.status.success() {
        return Err(format!(
            "git log failed ({}): {}",
            crate::exit_status_reason(&output.status),
            crate::stderr_lossy_trimmed(&output)
        ));
    }

    Ok(crate::stdout_lossy_trimmed(&output))
}

/// Map a `git log --format=%G?` status code to a `Result`.
///
/// Status codes per `git-log(1)`:
/// - `G`: good (valid) signature
/// - `U`: good signature with unknown validity (untrusted key)
/// - `N`: no signature
/// - `B`: bad signature
/// - `E`: signature cannot be checked
/// - `X`: good signature that has expired
/// - `Y`: good signature made by an expired key
/// - `R`: good signature made by a revoked key
///
/// `G` and `U` are accepted (cfgd treats untrusted-key as "key not in keyring
/// yet" rather than a hard failure). Anything else is a verification failure.
pub(super) fn classify_signature_status(name: &str, status: &str) -> Result<()> {
    match status {
        "G" | "U" => {
            tracing::debug!(
                source = %name,
                "Source '{}' HEAD commit signature verified (status: {})",
                name, status
            );
            Ok(())
        }
        "N" => Err(SourceError::SignatureVerificationFailed {
            name: name.to_string(),
            message: "HEAD commit is not signed (source requires signed commits)".into(),
        }
        .into()),
        "B" => Err(SourceError::SignatureVerificationFailed {
            name: name.to_string(),
            message: "HEAD commit has a bad (invalid) signature".into(),
        }
        .into()),
        "E" => Err(SourceError::SignatureVerificationFailed {
            name: name.to_string(),
            message: "signature cannot be checked (ensure the signing key is imported)".into(),
        }
        .into()),
        "X" | "Y" => Err(SourceError::SignatureVerificationFailed {
            name: name.to_string(),
            message: "HEAD commit signature or signing key has expired".into(),
        }
        .into()),
        "R" => Err(SourceError::SignatureVerificationFailed {
            name: name.to_string(),
            message: "HEAD commit was signed with a revoked key".into(),
        }
        .into()),
        other => Err(SourceError::SignatureVerificationFailed {
            name: name.to_string(),
            message: format!("unexpected signature status '{}' from git", other),
        }
        .into()),
    }
}

/// Normalize shorthand semver pins.
/// `~2` means "any 2.x.x" (maps to `>=2.0.0, <3.0.0`, i.e., caret semantics).
/// `~2.1` means "any 2.1.x" (maps to `~2.1.0`, tilde semantics).
/// `~2.1.0` is passed through directly.
/// `^N` uses caret semantics as-is.
fn normalize_semver_pin(pin: &str) -> String {
    let trimmed = pin.trim();

    if let Some(rest) = trimmed.strip_prefix('~') {
        let dots = rest.matches('.').count();
        match dots {
            // ~2 -> ^2.0.0 (user means "any v2")
            0 => format!("^{}.0.0", rest),
            // ~2.1 -> ~2.1.0 (user means "any 2.1.x")
            1 => format!("~{}.0", rest),
            _ => trimmed.to_string(),
        }
    } else if let Some(rest) = trimmed.strip_prefix('^') {
        let dots = rest.matches('.').count();
        match dots {
            0 => format!("^{}.0.0", rest),
            1 => format!("^{}.0", rest),
            _ => trimmed.to_string(),
        }
    } else {
        trimmed.to_string()
    }
}

/// A `pinVersion` value resolved to a concrete git ref.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ResolvedRef {
    /// A git tag and the highest semver it parsed to (for diagnostics/sorting).
    Tag { tag: String, version: Version },
    /// A commit SHA (7–40 hex chars).
    Commit(String),
}

/// A `(sha, tag_name)` pair from `git ls-remote --tags`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RemoteTag {
    pub sha: String,
    pub name: String,
}

/// List the remote's tags via `git ls-remote --tags`, parsed into `RemoteTag`s.
/// Peeled-tag lines (`refs/tags/<name>^{}`) are ignored so annotated tags are
/// not double-counted. Bounded by [`crate::GIT_NETWORK_TIMEOUT`].
pub(super) fn list_remote_tags(name: &str, origin: &OriginSpec) -> Result<Vec<RemoteTag>> {
    let mut cmd = crate::git_cmd_safe(Some(&origin.url), Some(origin.ssh_strict_host_key_checking));
    cmd.args(["ls-remote", "--tags", "--end-of-options", &origin.url]);
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());

    let output =
        crate::command_output_with_timeout(&mut cmd, crate::GIT_NETWORK_TIMEOUT).map_err(|e| {
            SourceError::GitError {
                name: name.to_string(),
                message: format!("ls-remote failed: {}", e),
            }
        })?;
    if !output.status.success() {
        return Err(SourceError::GitError {
            name: name.to_string(),
            message: format!(
                "ls-remote --tags failed: {}",
                crate::stderr_lossy_trimmed(&output)
            ),
        }
        .into());
    }

    Ok(parse_ls_remote_tags(&crate::stdout_lossy_trimmed(&output)))
}

/// Parse `git ls-remote --tags` stdout into `(sha, name)` pairs, dropping the
/// `^{}` peeled-tag lines so annotated tags appear once.
pub(super) fn parse_ls_remote_tags(stdout: &str) -> Vec<RemoteTag> {
    let mut tags = Vec::new();
    for line in stdout.lines() {
        let mut parts = line.split('\t');
        let (Some(sha), Some(refname)) = (parts.next(), parts.next()) else {
            continue;
        };
        let Some(name) = refname.strip_prefix("refs/tags/") else {
            continue;
        };
        if name.ends_with("^{}") {
            continue;
        }
        tags.push(RemoteTag {
            sha: sha.trim().to_string(),
            name: name.to_string(),
        });
    }
    tags
}

/// Resolve a pin string against a tag list (the pure, network-free core).
///
/// Disambiguation order: a value that parses as a semver `VersionReq` (after
/// [`normalize_semver_pin`]) is treated as a RANGE over tags; otherwise a 7–40
/// hex value is a commit SHA; otherwise it is an exact tag name. No match for a
/// range/tag yields [`SourceError::PinRefNotFound`].
pub(super) fn resolve_ref_from_tags(
    name: &str,
    pin: &str,
    tags: &[RemoteTag],
) -> Result<ResolvedRef> {
    let trimmed = pin.trim();

    // Argument-injection guard: a `-`-leading pin (and, below, any `-`-leading
    // resolved tag a malicious source might publish) would be parsed as a git
    // flag by `git checkout`/`git fetch`. Reject before resolution; the git
    // call sites additionally pass `--end-of-options` as defense in depth.
    if trimmed.starts_with('-') {
        return Err(SourceError::PinRefNotFound {
            name: name.to_string(),
            pin: pin.to_string(),
            available: available_tags_hint(tags),
        }
        .into());
    }
    let pin_not_found = || -> crate::errors::CfgdError {
        SourceError::PinRefNotFound {
            name: name.to_string(),
            pin: pin.to_string(),
            available: available_tags_hint(tags),
        }
        .into()
    };

    // A bare, fully-specified `X.Y.Z` (no operator/shorthand) reads as "pin
    // exactly this version" — but the `semver` crate parses `2.0.0` with caret
    // semantics (matching 2.1.0 too). Rewrite it to `=X.Y.Z` so a full version
    // selects that tag, not a higher one. Shorthand (`~2`, `^1`) and explicit
    // operators (`>=1.0`, `=2.0.0`) keep their range semantics.
    let normalized = match parse_bare_full_version(trimmed) {
        Some(exact) => exact,
        None => normalize_semver_pin(trimmed),
    };
    // VersionReq is tried first by design: an all-numeric value like `2` parses
    // as a range (`^2`), not a commit SHA. This is intentional — a hex SHA that
    // is also a valid bare version (all-decimal, ≤3 dotted parts) is vanishingly
    // rare, and treating versions as ranges is the documented disambiguation.
    if let Ok(req) = VersionReq::parse(&normalized) {
        let mut best: Option<(Version, String)> = None;
        for tag in tags {
            let stripped = tag.name.strip_prefix('v').unwrap_or(&tag.name);
            let Ok(version) = Version::parse(stripped) else {
                continue;
            };
            if req.matches(&version) && best.as_ref().is_none_or(|(b, _)| version > *b) {
                best = Some((version, tag.name.clone()));
            }
        }
        return match best {
            // A semver tag cannot be `-`-leading (it would not parse), but guard
            // anyway so no `-`-prefixed name ever reaches a git positional.
            Some((_, tag)) if tag.starts_with('-') => Err(pin_not_found()),
            Some((version, tag)) => Ok(ResolvedRef::Tag { tag, version }),
            None => Err(pin_not_found()),
        };
    }

    if is_commit_sha(trimmed) {
        return Ok(ResolvedRef::Commit(trimmed.to_lowercase()));
    }

    if tags.iter().any(|t| t.name == trimmed) {
        // Re-parse to populate the version field; fall back to 0.0.0 for a
        // non-semver tag name selected verbatim.
        let version = Version::parse(trimmed.strip_prefix('v').unwrap_or(trimmed))
            .unwrap_or_else(|_| Version::new(0, 0, 0));
        return Ok(ResolvedRef::Tag {
            tag: trimmed.to_string(),
            version,
        });
    }

    Err(pin_not_found())
}

/// If `pin` is a bare, fully-specified `X.Y.Z` semver with no operator or
/// shorthand prefix, return the exact-match form `=X.Y.Z`; otherwise `None`.
fn parse_bare_full_version(pin: &str) -> Option<String> {
    let trimmed = pin.trim();
    if trimmed.starts_with(['~', '^', '=', '>', '<', '*']) {
        return None;
    }
    Version::parse(trimmed).ok().map(|_| format!("={trimmed}"))
}

/// True for a 7–40 char lowercase/uppercase hex string (a git commit SHA).
fn is_commit_sha(s: &str) -> bool {
    let s = s.trim();
    (7..=40).contains(&s.len()) && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// Bounded, comma-joined list of available tag names for error hints (max 10).
/// Sorted semver-descending (newest first) so a mis-pin error surfaces the most
/// relevant tags; non-semver names sort after all parseable versions, by name.
fn available_tags_hint(tags: &[RemoteTag]) -> Option<String> {
    if tags.is_empty() {
        return None;
    }
    let mut sorted: Vec<&str> = tags.iter().map(|t| t.name.as_str()).collect();
    sorted.sort_by(|a, b| {
        let va = Version::parse(a.strip_prefix('v').unwrap_or(a)).ok();
        let vb = Version::parse(b.strip_prefix('v').unwrap_or(b)).ok();
        match (va, vb) {
            (Some(x), Some(y)) => y.cmp(&x),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.cmp(b),
        }
    });
    let shown_len = sorted.len().min(10);
    let mut hint = sorted[..shown_len].join(", ");
    if sorted.len() > shown_len {
        hint.push_str(", …");
    }
    Some(hint)
}

/// Whether a clone URL resolves through git's local transport — a `file://` URL
/// or a plain filesystem path. Anything carrying a `scheme://` other than `file`,
/// or an `scp`-style `user@host:path`, is remote.
fn is_local_git_url(url: &str) -> bool {
    if let Some(rest) = url.split_once("://") {
        return rest.0 == "file";
    }
    // `user@host:path` is scp syntax; a bare path may still contain '@'.
    !url.contains(':') || Path::new(url).exists()
}

/// Why a git CLI attempt did not succeed, for a message that also says what it
/// was for or why the libgit2 retry failed.
fn git_cli_failure(attempt: &std::io::Result<crate::output::CommandOutput>) -> String {
    match attempt {
        Ok(output) => git_cli_refusal(&output.status, &output.stderr),
        Err(e) => git_cli_unavailable(e),
    }
}

fn git_cli_unavailable(error: &std::io::Error) -> String {
    format!("git CLI unavailable: {error}")
}

fn git_cli_refusal(status: &std::process::ExitStatus, stderr: &str) -> String {
    // git opens a clone's stderr with this progress line, which names the clone
    // destination: for a source, a staging directory already deleted.
    let reason: Vec<&str> = stderr
        .trim()
        .lines()
        .filter(|line| !line.starts_with("Cloning into "))
        .collect();
    let ended = format!("git CLI {}", crate::exit_status_reason(status));
    if reason.is_empty() {
        return ended;
    }
    format!("{ended}: {}", reason.join("\n"))
}

/// Clone a git repo with git CLI (with live progress), falling back to libgit2.
///
/// The destination must be absent or empty. Returns Ok(()) on success, Err with
/// description on failure.
pub fn git_clone_with_fallback(
    url: &str,
    target: &Path,
    printer: &Printer,
) -> std::result::Result<(), String> {
    // Establishing an empty destination up front is what makes the cleanup
    // between the two clone attempts safe: everything under `target` at that
    // point was put there by the attempt being undone. Without this gate, a CLI
    // clone that failed *because* the destination was populated took the
    // populated content with it — `cfgd init --from <repo>` re-run against an
    // already-initialized `~/.config/cfgd` deleted the user's cfgd.yaml,
    // profiles/, and files/ on its way to reporting the clone failure.
    let destination_is_empty = match std::fs::read_dir(target) {
        Ok(mut entries) => entries.next().is_none(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        // Undecidable emptiness is treated as non-empty: refusing costs a
        // clone, deleting costs the directory's contents.
        Err(e) => {
            return Err(format!(
                // native-ok: human-facing error message
                "Cannot inspect clone destination {}: {e}",
                // absolute-path-ok: a human-facing error names the directory as the filesystem does
                target.display()
            ));
        }
    };
    if !destination_is_empty {
        return Err(format!(
            // native-ok: human-facing error message
            "Refusing to clone {} into {}: directory is not empty",
            crate::display_url(url),
            // absolute-path-ok: a human-facing error names the directory as the filesystem does
            target.display()
        ));
    }

    // Try git CLI first with live progress output.
    let mut cmd = crate::git_cmd_safe(Some(url), None);
    // absolute-path-ok: the clone destination in git argv, which takes the absolute path
    let target_arg = target.display().to_string();
    let mut args = vec!["clone"];
    // Depth is a transfer-size guard for remotes, the same split the libgit2
    // fallback below makes: a local clone has no transfer to bound, and git
    // says so (`warning: --depth is ignored in local clones`) on a line that
    // would otherwise stream under the clone row.
    if !is_local_git_url(url) {
        args.push("--depth=1");
    }
    args.extend([
        "--no-recurse-submodules",
        "--end-of-options",
        url,
        target_arg.as_str(),
    ]);
    cmd.args(args);
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());

    // Silent on success: the libgit2 arm below settles a failure, and the
    // caller names the repository it asked for.
    let shown = crate::display_url(url);
    let label = format!("Cloning {shown}");
    let cli_result = printer.run_silent(&mut cmd, &label);
    if matches!(&cli_result, Ok(output) if output.status.success()) {
        return Ok(());
    }
    // When the libgit2 retry also fails it reports its own, usually less
    // specific, error. Carry the CLI's reason into the final message so the
    // actual cause is not lost.
    let cli_failure = git_cli_failure(&cli_result);

    // Clean up partial clone before libgit2 retry
    let _ = std::fs::remove_dir_all(target);
    let _ = std::fs::create_dir_all(target);

    // Fall back to libgit2 with spinner
    let spinner = printer.spinner("Cloning (libgit2)");

    let mut fetch_opts = git2::FetchOptions::new();
    // libgit2 rejects a shallow fetch over the local transport outright ("shallow
    // fetch is not supported by the local transport"), so asking for depth=1 on a
    // `file://` or bare-path URL turns the fallback into a guaranteed failure —
    // `cfgd init --from /path/to/repo.git` cannot clone at all on a host without
    // the git CLI. Depth is a transfer-size guard for remotes; a local clone has
    // no transfer to bound.
    if !is_local_git_url(url) {
        fetch_opts.depth(1);
    }
    if url.starts_with("git@") || url.starts_with("ssh://") {
        let mut callbacks = git2::RemoteCallbacks::new();
        callbacks.credentials(crate::git_ssh_credentials);
        fetch_opts.remote_callbacks(callbacks);
    }
    let mut builder = git2::build::RepoBuilder::new();
    builder.fetch_options(fetch_opts);

    let result = builder
        .clone(url, target)
        .map(|_| ())
        .map_err(|e| crate::display_url(&format!("Failed to clone {shown}: {e} [{cli_failure}]")));

    match &result {
        Ok(_) => {
            let _ = spinner.finish_ok(format!("Cloned {shown} (libgit2)"));
        }
        // Silent on the failing arm: the failure this bar would settle is the
        // error the call RETURNS, and its receiver words it (`init`'s `Clone
        // failed: <e>`).
        Err(_) => spinner.finish_silent(),
    }
    result
}

/// Fetch `branch` of `origin` into a clone that may hold other branches alone,
/// and have later fetches bring it along. `url` is what `origin` was cloned
/// from. `false` when the remote answered and holds no such branch.
pub fn git_fetch_branch(
    repo_path: &Path,
    url: &str,
    branch: &str,
) -> std::result::Result<bool, String> {
    let tracking = format!("refs/remotes/origin/{branch}");
    let refspec = format!("+refs/heads/{branch}:{tracking}");
    let failed = |e: git2::Error| crate::display_url(&e.to_string());
    let repo = git2::Repository::open(repo_path).map_err(failed)?;

    let mut cmd = crate::git_cmd_safe(Some(url), None);
    cmd.arg("-C").arg(repo_path).arg("fetch");
    if !is_local_git_url(url) {
        cmd.arg("--depth=1");
    }
    cmd.args(["--end-of-options", "origin", &refspec]);
    let fetched = {
        // A concurrent test emptying `PATH` would leave no git to spawn.
        #[cfg(any(test, feature = "test-helpers"))]
        let _path_guard = crate::test_helpers::path_env_read_guard();
        crate::command_output_with_timeout(&mut cmd, crate::GIT_NETWORK_TIMEOUT)
    };
    let cli_failure = match fetched {
        Ok(output) if output.status.success() => None,
        Ok(output) => Some(crate::stderr_lossy_trimmed(&output)),
        Err(e) => Some(e.to_string()),
    };
    if let Some(cli_failure) = cli_failure {
        if cli_failure.contains("couldn't find remote ref") {
            return Ok(false);
        }
        let mut options = git2::FetchOptions::new();
        if !is_local_git_url(url) {
            options.depth(1);
        }
        let mut callbacks = git2::RemoteCallbacks::new();
        callbacks.credentials(crate::git_ssh_credentials);
        options.remote_callbacks(callbacks);
        repo.find_remote("origin")
            .and_then(|mut origin| origin.fetch(&[&refspec], Some(&mut options), None))
            .map_err(|e| crate::display_url(&format!("{e} [{cli_failure}]")))?;
        // libgit2 fetches nothing, and says nothing, for a branch that is not there.
        if repo.find_reference(&tracking).is_err() {
            return Ok(false);
        }
    }
    repo.remote_add_fetch("origin", &refspec).map_err(failed)?;
    Ok(true)
}

#[cfg(test)]
mod tests;
