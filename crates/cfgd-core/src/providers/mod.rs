// Provider traits and registry — consumed by packages/, files/, secrets/, reconciler/

mod available;
mod installed;
mod secret_cache;
pub mod skill;

pub use secret_cache::SecretCache;

#[cfg(any(test, feature = "test-helpers"))]
pub(crate) use available::set_available_version_memo_ttl_override;
#[cfg(any(test, feature = "test-helpers"))]
pub(crate) use installed::set_enumeration_memo_ttl_override;
pub use installed::{InstalledEnumerations, InstalledPackages};

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use secrecy::SecretString;
use serde::{Deserialize, Serialize};

use crate::errors::Result;
use crate::output::{Printer, Role};

// --- PackageManager trait ---

/// The slice of persisted state a `PackageManager` may reach.
///
/// Declared here rather than importing `state::StateStore` so the trait layer
/// names the capability it needs and the storage layer supplies it — the
/// dependency runs `state` → `providers`, not the other way round. `StateStore`
/// implements this alongside its inherent methods.
pub trait PackageStateStore {
    /// The prefix previously resolved for `manager`, paired with whether it was
    /// the fallback rather than the manager's own configured prefix. `None` when
    /// nothing has been resolved yet.
    fn resolved_prefix(&self, manager: &str) -> Result<Option<(String, bool)>>;

    /// Record the global-install prefix `manager` resolved, replacing any
    /// earlier record for it.
    fn record_resolved_prefix(&self, manager: &str, prefix: &str, is_fallback: bool) -> Result<()>;
}

/// A `PackageStateStore` that remembers nothing — the fixture stub for a
/// `PackageManager` test whose subject never reaches `cx.state` (bootstrap,
/// install, uninstall), and the store a one-shot [`provision_tool`] runs under,
/// since a package cfgd needed for ITSELF is never a managed resource.
/// Re-exported as `test_helpers::NullPackageState`.
pub struct NoOpPackageState;

impl PackageStateStore for NoOpPackageState {
    fn resolved_prefix(&self, _manager: &str) -> Result<Option<(String, bool)>> {
        Ok(None)
    }

    fn record_resolved_prefix(
        &self,
        _manager: &str,
        _prefix: &str,
        _is_fallback: bool,
    ) -> Result<()> {
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageInfo {
    pub name: String,
    pub version: String,
}

/// What [`PackageManager::installed_packages_with_versions`] reports for a
/// package whose manager cannot state a version — the trait default's answer
/// for every manager that does not override the listing.
///
/// One spelling, because it is a SENTINEL two readers judge on: the planner's
/// pinned-source gate (`known_version`) and the live `minVersion` check
/// (`reconciler::package_version_floor`), which must both read it as "the
/// manager did not say" rather than as a version string that failed to parse.
pub const UNKNOWN_PACKAGE_VERSION: &str = "unknown";

/// The per-run context every state-touching `PackageManager` method receives:
/// the printer for user-facing output, plus the reconciler's already-open
/// `StateStore` connection. Threading `state` here — instead of a manager
/// opening its own `StateStore::open_default()` — is what makes a
/// `--state-dir`-scoped run's package-manager state (e.g. npm's persisted
/// global-prefix decision) honor that override rather than silently reading
/// and writing the default state location out from under it, and avoids a
/// second SQLite connection contending with the reconciler's own
/// `BEGIN EXCLUSIVE` writes. Mirrors the "no process-global mutable state"
/// precedent set by `register_bootstrapped_path_dirs`/`PATH_ENV_LOCK` — this
/// is struct-threaded, not global.
pub struct PackageContext<'a> {
    pub printer: &'a Printer,
    pub state: &'a dyn PackageStateStore,
    pub notes: &'a NoteSink,
    /// True when something further up already emits one status line for the
    /// action this call is part of, so a command's live-output window must
    /// collapse silently ([`Printer::run_silent`]) instead of settling a second
    /// line for the same work. Set by [`PackageContext::caller_owns_status`];
    /// false everywhere else, where a manager's command IS the action.
    pub caller_owns_status: bool,
    /// The concurrent lane this action is executing in, when the phase is
    /// running package work across managers. A command run under it feeds that
    /// lane's own window (or its capture, off a TTY) instead of opening a
    /// window at the ambient depth — ambient depth is per-renderer state, so N
    /// lanes reading it would interleave. `None` for every sequential context,
    /// which is every non-`Packages` phase and every read path.
    lane: Option<&'a dyn crate::output::LaneOutput>,
    /// The bootstrap method the PLAN resolved for this provision — the `via` of
    /// the `ManagerAction::Provision` being executed. `None` for every context
    /// that is not executing a planned provision (direct callers, `cfgd
    /// doctor`, fixtures), where a manager's bootstrap cascade re-probes as it
    /// always has.
    ///
    /// It travels here rather than as a `bootstrap()` parameter because it is
    /// per-RUN context, not part of what a `PackageManager` promises: the trait
    /// keeps its no-argument bootstrap contract while the one caller that holds
    /// a plan can bind execution to it.
    provision_via: Option<&'a str>,
    /// What each manager reported installed, memoized for this context — see
    /// [`PackageContext::installed_for`].
    ///
    /// Owned by the context on every path but one: a context is moved, never
    /// cloned, and each lane worker mints its own through `PackageExec::cx`.
    /// The exception is a host that OUTLIVES its contexts and rebuilds one per
    /// unit of work — the MCP server, whose per-tool-call context would
    /// otherwise re-enumerate every manager on every call — which owns the memo
    /// itself and lends it through
    /// [`PackageContext::with_shared_enumerations`]. Lending is safe because
    /// each slot has its own lock and every entry is bounded twice: by
    /// [`crate::command_resolution_generation`], which voids it the moment cfgd
    /// installs, uninstalls or provisions anything, and by an age ceiling,
    /// which voids it after 30 seconds so a package a HUMAN installed beside a
    /// long-lived holder is not answered around. Neither bound alone is enough
    /// for a holder that outlives one unit of work — no MCP tool call installs
    /// anything, so on that host the generation never moves.
    enumerations: EnumerationMemo<'a>,
}

/// Where a [`PackageContext`]'s installed-package memo lives.
enum EnumerationMemo<'a> {
    /// The context owns it, and it dies with the context. Every path but the
    /// long-lived-host one.
    Owned(installed::InstalledEnumerations),
    /// A host that outlives this context owns it and lends it for the call.
    Shared(&'a installed::InstalledEnumerations),
}

impl EnumerationMemo<'_> {
    fn get(&self) -> &installed::InstalledEnumerations {
        match self {
            Self::Owned(memo) => memo,
            Self::Shared(memo) => memo,
        }
    }
}

impl<'a> PackageContext<'a> {
    /// A context that collects no post-install notes — every read path, and
    /// every fixture. Notes pushed through it are discarded rather than
    /// retained, because nothing will drain them.
    pub fn new(printer: &'a Printer, state: &'a dyn PackageStateStore) -> Self {
        Self {
            printer,
            state,
            notes: NoteSink::discarded(),
            caller_owns_status: false,
            lane: None,
            provision_via: None,
            enumerations: EnumerationMemo::Owned(installed::InstalledEnumerations::default()),
        }
    }

    /// A context that answers `installed_for` out of a memo its CALLER owns, so
    /// a host rebuilding a context per unit of work does not re-enumerate every
    /// manager each time. The MCP server is that host: one server serves many
    /// tool calls, each of which needs its own short-lived context.
    ///
    /// Everything else about it matches [`PackageContext::new`] — notes are
    /// discarded, no lane, no provision.
    pub fn with_shared_enumerations(
        printer: &'a Printer,
        state: &'a dyn PackageStateStore,
        enumerations: &'a installed::InstalledEnumerations,
    ) -> Self {
        Self {
            printer,
            state,
            notes: NoteSink::discarded(),
            caller_owns_status: false,
            lane: None,
            provision_via: None,
            enumerations: EnumerationMemo::Shared(enumerations),
        }
    }

    /// A context whose notes travel back to the caller — the reconciler's
    /// install paths, where the drained notes render under the action's status.
    pub fn with_notes(
        printer: &'a Printer,
        state: &'a dyn PackageStateStore,
        notes: &'a NoteSink,
    ) -> Self {
        Self {
            printer,
            state,
            notes,
            caller_owns_status: false,
            lane: None,
            provision_via: None,
            enumerations: EnumerationMemo::Owned(installed::InstalledEnumerations::default()),
        }
    }

    /// Execute this context's commands inside `lane` — the concurrent
    /// `Packages` phase's one entry point.
    ///
    /// Takes the lane by reference rather than by value because the coordinator
    /// owns it: the lane's window has to be created at the action's depth,
    /// which only the coordinator knows, and collapsed after the action's
    /// status line is composed, which only the coordinator does.
    #[must_use]
    pub fn in_lane(mut self, lane: &'a dyn crate::output::LaneOutput) -> Self {
        self.lane = Some(lane);
        self
    }

    /// The lane this context executes in, if any. A `PackageManager` reaches
    /// it through its shell-out helper rather than by hand.
    pub fn lane(&self) -> Option<&'a dyn crate::output::LaneOutput> {
        self.lane
    }

    /// Bind this context's `bootstrap` to the method the plan named.
    ///
    /// The plan line the user read says `provision npm via apt`, and the
    /// concurrency lane the action was serialized on is that mediator's — so a
    /// bootstrap that re-probed and picked brew instead would both contradict
    /// the line and run outside the lock that keeps two dpkg-class installs
    /// apart.
    #[must_use]
    pub fn for_provision(mut self, via: &'a str) -> Self {
        self.provision_via = Some(via);
        self
    }

    /// The bootstrap method the plan resolved for this provision, or `None`
    /// when no plan chose one. A cascade honors `Some(m)` as BINDING: it runs
    /// that method's arm alone and fails rather than substituting another.
    pub fn planned_method(&self) -> Option<&'a str> {
        self.provision_via
    }

    /// Declare that the CALLER emits the one status line for this action.
    ///
    /// The reconciler's tree renders `✓ brew install ripgrep` from the plan,
    /// with the phase's alignment column and any drained notes under it. A
    /// manager command run under such a context shows its live window and then
    /// collapses without a line, so the action renders once rather than twice.
    #[must_use]
    pub fn caller_owns_status(mut self) -> Self {
        self.caller_owns_status = true;
        self
    }

    /// What `manager` reports installed, enumerated at most once per context
    /// per machine state.
    ///
    /// The ONE installed-state read for every surface that diffs against it —
    /// `diff`, `status --scan`, `doctor`, `verify`, `compliance`, the planner and
    /// the post-apply tracking GC. Each of those used to ask its manager
    /// directly, several of them once per declared package, so a module with
    /// five `apt` entries spawned five `dpkg-query` walks to answer one
    /// question five times.
    ///
    /// An entry is stamped with [`crate::command_resolution_generation`] and
    /// re-read whenever that has moved. The counter's two existing writers are
    /// every path that puts a binary on the machine or takes one off it —
    /// install, uninstall, provision, and a lifecycle script that runs an
    /// installer of its own — which is the same event that changes what a
    /// manager lists, so an installed-state memo needs no invalidation of its
    /// own. It is what lets the daemon hold one context across a tick's plan,
    /// its auto-apply and the tracking GC that follows: the GC re-enumerates
    /// exactly when the apply changed something.
    ///
    /// An error is NOT memoized — a manager that could not be queried is asked
    /// again by the next caller, which is what every call site did before.
    ///
    /// One enumeration means one COMMAND per manager, and for `dnf`/`yum` that
    /// is `rpm --query --all` rather than `dnf list --installed`: the two read
    /// the same rpm database and `%{NAME}` carries no `.arch` for
    /// `parse_dnf_lines` to strip, so the populations and folded names are
    /// equal and the rpm query is the cheaper of the two. Two second-order
    /// effects follow — a failure detail on a read path now names the rpm
    /// invocation, and a test shimming `CFGD_DNF_BIN` no longer redirects a
    /// read path (they resolve `RPM_BIN_ENV`).
    ///
    /// A `PackageManager` implementation must not call this from inside its own
    /// enumeration: the slot's lock is held across the call, so asking about
    /// itself would deadlock.
    pub fn installed_for(&self, manager: &dyn PackageManager) -> Result<Arc<InstalledPackages>> {
        self.enumerations
            .get()
            .get_or_enumerate(manager.name(), || {
                // Only reached on a cache miss, so a converged run that hits
                // the memo for every manager it asks about narrates nothing —
                // exactly the silence a fast run should have.
                //
                // Silent rather than `narrate`, whose failure settle assumes
                // the `Err` reaches the CLI boundary and is rendered there.
                // Here it does not: five callers swallow it and say so
                // themselves (a `Warning` compliance check, a `not installed`
                // doctor row, a package-drift row, a `tracing::warn`), so a
                // settled `Fail` line would report the same broken manager
                // twice — and `Fail` is the one role that survives
                // `Verbosity::Quiet`, so it would land beside a `-o json`
                // payload carrying the identical fact.
                let name = manager.name();
                self.printer
                    .narrate_silent(format!("Enumerating {name} packages"), |_| {
                        manager
                            .installed_packages_with_versions(self)
                            .map(|listed| InstalledPackages::from_listing(manager, listed))
                    })
            })
    }

    /// Report something that is NOT this action's status line — work done on
    /// the side, a degraded fallback, the expanded command a custom manager
    /// ran.
    ///
    /// The counterpart of `pkg_run` for prose: under a caller-owned status the
    /// message becomes a note rendered UNDER the action's one line, so a
    /// manager cannot add a second settled line beside the tree's; standalone
    /// it settles on its own, where the manager's output is all the user gets.
    /// A `PackageManager` must never call `cx.printer.status_simple` directly.
    pub fn report(&self, role: Role, manager: &str, message: impl Into<String>) {
        // Which sink, not how a report reaches the user: a manager whose caller
        // settles no line has nothing to attach to, so it reports into the sink
        // that has no drain and settles on its own. `NoteSink::report_tagged`
        // owns the routing for both contexts, so neither can drift — and a
        // caller-owned context over a discarded sink drops nothing, which a
        // bare `push` (which returns early when not collecting) would.
        let sink = if self.caller_owns_status {
            self.notes
        } else {
            NoteSink::discarded()
        };
        sink.report_tagged(self.printer, role, Some(manager), message);
    }
}

/// The diagnostic for a note body that repeats its own tag, or `None` when the
/// body is well-formed.
///
/// [`ActionNote::body`] composes `[{tag}] {message}` AROUND the tag, so a
/// message opening on the tag prints the same fact twice in one row:
/// `⚠ [npm] npm has no writable global prefix`. The tag's whole job is to say
/// who spoke, and two of the three caveats in a settled block naming their
/// speaker once while the third names it twice reads as though the prefix were
/// part of the captured tool output rather than cfgd's own structure — the
/// confusion the tag exists to remove. The twin of
/// [`crate::reconciler::system_key_doubling_error`], which states the
/// same rule for the other name-prefixed composition.
///
/// Judged on the OPENING word only: `report_abandoned_step`'s
/// `"{method} could not install {manager}"` names the manager mid-sentence as
/// the object of a different verb, which is information rather than a stutter.
pub fn note_tag_doubling_error(tag: &str, message: &str) -> Option<String> {
    fn opening(text: &str) -> String {
        text.split_whitespace()
            .next()
            .unwrap_or_default()
            .trim_end_matches([':', ',', '.'])
            .to_lowercase()
    }
    let tag_head = opening(tag);
    (!tag_head.is_empty() && opening(message) == tag_head).then(|| {
        format!(
            "note body `{message}` opens on its own tag `{tag}`; \
             `[{tag}] {message}` prints the same fact twice"
        )
    })
}

/// A narration line a provider emitted while one action ran — a brew caveat, an
/// npm warning, the unit a systemd configurator reloaded. Part of the provider
/// contract rather than of any one provider, because the reconciler is what
/// renders it: the note is attached to the action that produced it instead of
/// being printed from inside the provider, where it would land above the
/// action's own status line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionNote {
    /// The producing subsystem, rendered as a `[tag]` prefix. `None` when the
    /// owning action line already names the producer: a note under
    /// `system:shell.defaultShell` gains nothing from a `[shell]` prefix, while
    /// a package action's line names the package rather than the manager that
    /// spoke, so there the tag is the only thing identifying the speaker.
    pub tag: Option<String>,
    pub message: String,
    /// How the note renders under the action's line. A caveat or a degraded
    /// fallback is a [`Role::Warn`]; a report of work done on the side is a
    /// [`Role::Info`].
    pub role: Role,
    /// Whether this note is the run's own INSTRUCTION to the reader; the other
    /// notes report what happened. It is the one fact behind
    /// [`is_instruction`](Self::is_instruction), which is the key
    /// [`crate::reconciler::render_caveats`] closes a group on.
    ///
    /// Private, and set by [`instruction`](Self::instruction) alone. An absent
    /// tag cannot stand in for it: every `SystemConfigurator` report reaches
    /// [`NoteSink::report`] and is pushed untagged (its owning action line
    /// already names the producer), so the two classes would share one key.
    instruction: bool,
}

impl ActionNote {
    /// A tagged note the user must act on — a caveat, a fallback, a retry.
    pub fn warn(tag: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            tag: Some(tag.into()),
            message: message.into(),
            role: Role::Warn,
            instruction: false,
        }
    }

    /// A tagged note that only reports what happened.
    pub fn info(tag: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            tag: Some(tag.into()),
            message: message.into(),
            role: Role::Info,
            instruction: false,
        }
    }

    /// An untagged INSTRUCTION the reader has to act on once the run is over —
    /// re-sourcing a generated env file, opening a new shell. It names a file
    /// or a machine state, so it renders as a note row under its owner and no
    /// `usageHints` decision reaches it. It is [`Role::Info`]: nothing about it
    /// says the apply went wrong, so [`Role::Warn`] would misstate it.
    pub fn instruction(message: impl Into<String>) -> Self {
        Self {
            tag: None,
            message: message.into(),
            role: Role::Info,
            instruction: true,
        }
    }

    /// A note whose owning action line already names its producer.
    pub fn untagged(role: Role, message: impl Into<String>) -> Self {
        Self {
            tag: None,
            message: message.into(),
            role,
            instruction: false,
        }
    }

    /// Whether this note is the run's own instruction to the reader.
    ///
    /// The one question a render ordering a group's notes asks. Nothing else
    /// answers it: an untagged note is the ordinary shape of a
    /// `SystemConfigurator`'s report, so the tag says who spoke and nothing
    /// about what the note is for.
    pub fn is_instruction(&self) -> bool {
        self.instruction
    }

    /// Re-tag a note with the SUBJECT of the action that produced it.
    ///
    /// A note's tag names the speaker, which is enough while the note renders
    /// under the action's own line. The closing `Caveats` section has no such
    /// line: it groups by `kind:name` OWNER, so a `profile:base` that installed
    /// nine formulae stacked several `[brew]` bodies with nothing tying any of
    /// them to a package — and "Bash completion has been installed to" is a body
    /// several formulae emit. The subject already names the manager
    /// (`brew install gum`), so this fills the one existing slot rather than
    /// minting a second tag vocabulary.
    ///
    /// An UNTAGGED note is left alone: it carries no tag precisely because its
    /// owner group already identifies it (`system:shell.defaultShell`), and a
    /// next step is the run's closing instruction rather than a remark about
    /// one action.
    pub fn attributed_to(mut self, subject: &str) -> Self {
        if self.tag.is_some() {
            self.tag = Some(subject.to_string());
        }
        self
    }

    /// The rendered body of the note, the ONE derivation, so a tagged and an
    /// untagged note cannot drift into two layouts.
    ///
    /// This is also where a path inside a note folds: a configurator states the
    /// file it wrote, and a caveat spelling `/home/tj/.ssh/config` under rows
    /// that read `~/.ssh/config` names one file two ways in one report. Folded
    /// here rather than per call site, because [`Self::message`] is what a
    /// failure records. A note has two render points, and both fold: this one
    /// for a collected caveat, and
    /// [`NoteSink::report_tagged`](NoteSink::report_tagged)'s non-collecting arm
    /// for a note that settles straight onto the printer.
    pub fn body(&self) -> String {
        let shown = crate::fold_home_in_text(&self.message);
        match &self.tag {
            Some(tag) => format!("[{}] {}", tag, shown),
            None => shown,
        }
    }
}

/// Collector for the notes a manager produced during one action.
///
/// Interior mutability because every `PackageManager` method takes
/// `&PackageContext`.
pub struct NoteSink {
    notes: std::sync::Mutex<Vec<ActionNote>>,
    /// A sink nobody drains discards instead of growing. [`NoteSink::discarded`]
    /// hands out one `&'static` sink to every non-collecting context, so
    /// retaining pushes in it would be an unbounded leak with no reader — and
    /// storing nothing is also what keeps it from being the process-global
    /// mutable state [`PackageContext`]'s own contract rules out.
    collecting: bool,
}

impl Default for NoteSink {
    fn default() -> Self {
        Self {
            notes: std::sync::Mutex::new(Vec::new()),
            collecting: true,
        }
    }
}

impl NoteSink {
    /// The shared sink for a context that collects nothing. Every push into it
    /// is dropped, so it holds no state and needs no drain.
    pub fn discarded() -> &'static NoteSink {
        static DISCARDED: std::sync::OnceLock<NoteSink> = std::sync::OnceLock::new();
        DISCARDED.get_or_init(|| NoteSink {
            notes: std::sync::Mutex::new(Vec::new()),
            collecting: false,
        })
    }

    /// A note with nothing to say is refused here rather than at each
    /// producer: a blank message renders as a lone glyph beside an owner tag
    /// (`⚠ [npm] `), which is a caveat that tells the reader nothing and costs
    /// them a line to work that out. Every producer — a manager's caveat
    /// extraction, a `PackageAction::Skip` whose `reason` is empty, a
    /// configurator's narration — routes through this one gate.
    pub fn push(&self, note: ActionNote) {
        if !self.collecting || note.message.trim().is_empty() {
            return;
        }
        self.notes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(note);
    }

    /// Narrate under whichever action line is open, without the caller having to
    /// know which one that is — the ONE routing rule, shared by both provider
    /// contexts so neither re-decides it.
    ///
    /// A collecting sink holds the line for the drain that will render it
    /// attached; a discarded sink has no drain to reach, so the line settles on
    /// the printer — standalone, that message is the only output the user gets,
    /// and dropping it is never right. That fallback is why this exists beside
    /// [`push`](Self::push), which returns early when not collecting.
    pub fn report_tagged(
        &self,
        printer: &Printer,
        role: Role,
        tag: Option<&str>,
        message: impl Into<String>,
    ) {
        let message = crate::display_urls_in(&message.into());
        if message.trim().is_empty() {
            return;
        }
        // The AUTHORED half of the population: every body reaching here is a
        // cfgd `format!`, so a doubling is a wording defect rather than a
        // tool's own choice of words. The captured half is held one layer out,
        // by `npm_warn_parts` / `strip_caveat_self_tag`, and is deliberately
        // not asserted on — cfgd does not panic over somebody else's string.
        debug_assert!(
            tag.is_none_or(|t| note_tag_doubling_error(t, &message).is_none()),
            "{}",
            tag.and_then(|t| note_tag_doubling_error(t, &message))
                .unwrap_or_default()
        );
        if self.collecting {
            self.push(ActionNote {
                tag: tag.map(str::to_string),
                message,
                role,
                instruction: false,
            });
        } else {
            // Untagged once it settles: a standalone line has no action line
            // above it that a `[tag]` prefix would disambiguate it from. The
            // fold is the one `ActionNote::body` applies on the collecting
            // path, so a home-rooted note reads the same either way.
            printer.status_simple(role, crate::fold_home_in_text(&message));
        }
    }

    /// [`report_tagged`](Self::report_tagged) for a producer whose owning action
    /// line already names it — every `SystemConfigurator`.
    pub fn report(&self, printer: &Printer, role: Role, message: impl Into<String>) {
        self.report_tagged(printer, role, None, message);
    }

    /// The same routing for an INSTRUCTION — [`ActionNote::instruction`] under
    /// a collecting sink, a note row standalone — so an instruction never goes
    /// out through [`report`](Self::report) wearing a report's glyph.
    pub fn instruction(&self, printer: &Printer, message: impl Into<String>) {
        let message = crate::display_urls_in(&message.into());
        if message.trim().is_empty() {
            return;
        }
        if self.collecting {
            self.push(ActionNote::instruction(message));
        } else {
            // The same row the collecting path settles as, and the same home
            // fold `report_tagged` applies, so a configurator's instruction
            // reads identically on both routes.
            printer.status_simple(Role::Info, crate::fold_home_in_text(&message));
        }
    }

    /// Drain — called by the reconciler once per action, after its status.
    pub fn take(&self) -> Vec<ActionNote> {
        std::mem::take(&mut *self.notes.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// What provisioning a package manager takes on this host: the tools its own
/// `bootstrap` cascade shells out to, the method that cascade will pick, and the
/// PATH directories the install creates.
///
/// A manager that cannot be provisioned at all — it ships with the OS (`winget`),
/// it is a sub-manager of one that does (`brew-tap`), or nothing on this host can
/// install it — answers [`PackageManagerExt::bootstrap_plan`] with `None`. `Some` is
/// the plan this run would carry out, resolved against what is available NOW: two
/// hosts with different system managers get different methods for the same
/// manager, which is what makes the plan a plan rather than a description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootstrapPlan {
    /// Tools the chosen method shells out to (`curl`, `pip3`) — the population
    /// a prerequisite is drawn from.
    pub requires: Vec<String>,
    /// The method the cascade will use, as plan and doctor display it
    /// (`rustup`, `homebrew installer`, or the manager doing the installing).
    pub method: String,
    /// PATH directories the install deterministically creates on this platform,
    /// folded to `/` because they are compared against recorded dirs and written
    /// into the generated env file. Empty when the install lands somewhere
    /// already on the system PATH (`apt install snapd`), or when the directory is
    /// only knowable after the install (npm's resolved global prefix).
    pub creates_path_dirs: Vec<String>,
}

impl BootstrapPlan {
    /// A plan that needs no tool and creates no PATH directory.
    pub fn new(method: impl Into<String>) -> Self {
        Self {
            requires: Vec::new(),
            method: method.into(),
            creates_path_dirs: Vec::new(),
        }
    }

    /// Name the tools the chosen method shells out to.
    pub fn requiring<I>(mut self, tools: I) -> Self
    where
        I: IntoIterator,
        I::Item: Into<String>,
    {
        self.requires = tools.into_iter().map(Into::into).collect();
        self
    }

    /// Declare the PATH directories the install creates. Values are folded to
    /// `/` here rather than at each provider, so no caller can leave a
    /// host-native separator in a value that crosses into the env file.
    pub fn creating<I>(mut self, dirs: I) -> Self
    where
        I: IntoIterator,
        I::Item: AsRef<std::path::Path>,
    {
        self.creates_path_dirs = dirs
            .into_iter()
            .map(|d| crate::to_posix_string(d.as_ref()))
            .collect();
        self
    }
}

pub trait PackageManager: Send + Sync {
    fn name(&self) -> &str;
    fn is_available(&self) -> bool;

    /// The provisioning plan for this host, or `None` when this manager cannot
    /// be provisioned at all. Implementations resolve the cascade the same way
    /// `bootstrap` does, so the plan names what will actually run.
    ///
    /// `delivered` answers whether a manager will be on the machine by the
    /// time this plan runs — because it is there now, or because the run being
    /// planned provisions it first. A cascade that probes a mediator (`brew`)
    /// asks `delivered` BEFORE the host: the planner prices a plan that
    /// installs brew two rows up, and a probe of the host alone answered "no
    /// brew" and sent npm through 534 apt packages. The plan-time question is
    /// "will it be there"; `bootstrap` asks the execute-time one, "is it there",
    /// against a host the provision ahead of it has already changed.
    /// [`PackageManagerExt::bootstrap_plan`] is the host-only view.
    fn bootstrap_plan_given(&self, delivered: &dyn Fn(&str) -> bool) -> Option<BootstrapPlan>;

    fn bootstrap(&self, cx: &PackageContext<'_>) -> Result<()>;

    /// The version this manager's own binary reports, read off the machine
    /// NOW, or `None` when it cannot be asked (absent, no version flag, an
    /// unparseable banner).
    ///
    /// The fact a provision PRODUCES that its subject cannot already state:
    /// `provision brew via homebrew installer` names the manager and the
    /// method, so the only thing left for the row's detail is what landed —
    /// `— 4.6.3`. Read by the executor after its post-install verification,
    /// the way the package arm re-reads its count; never at plan time, which
    /// has nothing to read yet.
    fn tool_version(&self) -> Option<String> {
        None
    }

    /// The packages `via` installs to deliver THIS manager, when this manager's
    /// bootstrap through `via` is an ordinary package install.
    ///
    /// `None` — the default — means the bootstrap via `via` is not a plain
    /// install (a vendor script, `rustup`, `nvm`), or `via` is not one of this
    /// manager's mediators at all. Only a `Some` answer can share one command
    /// with another manager's provisioning, so this is what decides whether the
    /// planner may collapse two provisions onto one node and one install.
    ///
    /// An implementation MUST return the same names its own `bootstrap` hands
    /// the mediator for that arm; a batch that installed anything else would
    /// deliver something the solo path never would.
    fn mediated_packages(&self, via: &str) -> Option<Vec<String>> {
        let _ = via;
        None
    }

    fn installed_packages(&self, cx: &PackageContext<'_>) -> Result<HashSet<String>>;
    fn install(&self, packages: &[String], cx: &PackageContext<'_>) -> Result<()>;
    fn uninstall(&self, packages: &[String], cx: &PackageContext<'_>) -> Result<()>;

    /// Refresh this manager's package metadata so the installs below it read a
    /// current index.
    ///
    /// **Metadata only.** Installing, upgrading or removing a package here is a
    /// change the user never declared, made under a line that says an index was
    /// refreshed: six managers once spelled this "upgrade everything on the
    /// machine", so every `cfgd apply` ran `npm update -g`, `pipx upgrade-all`
    /// and `winget upgrade --all` behind a `refresh <manager> index` tick.
    ///
    /// The default is the no-op a manager with no local index wants. Such a
    /// manager also answers [`PackageManager::has_index`] with `false`, so no
    /// refresh node is planned for it and no line claims one ran.
    fn refresh_index(&self, cx: &PackageContext<'_>) -> Result<()> {
        let _ = cx;
        Ok(())
    }

    /// Whether this manager keeps a local package index that
    /// [`PackageManager::refresh_index`] updates.
    ///
    /// `false` — the default — means its install resolves against the remote
    /// every time, so the planner emits no refresh node for it. Override it
    /// together with `refresh_index`: the two are one answer, and a `true` with
    /// a no-op refresh is a planned action that does nothing.
    fn has_index(&self) -> bool {
        false
    }

    /// Whether this manager's "packages" are package SOURCES for its family —
    /// repositories the family's other managers then resolve from (`brew-tap`,
    /// whose entries are taps a `brew` formula may only exist in) — rather
    /// than packages themselves.
    ///
    /// Every ordering surface in the `Packages` phase puts such a manager's
    /// installs ahead of its siblings', so a formula delivered by a tap being
    /// added in the same run resolves instead of failing the install that
    /// needed it.
    fn registers_family_sources(&self) -> bool {
        false
    }

    /// Query the available version of a package without installing it.
    /// Returns None if the package is not found in the manager's index.
    fn available_version(&self, package: &str) -> Result<Option<String>>;

    /// Whether `available` satisfies a `>= min_version` floor. The default
    /// compares as loose semver. Managers whose version scheme is not semver —
    /// notably FreeBSD `pkg`, whose versions carry PORTEPOCH (`,N`) and
    /// PORTREVISION (`_N`) suffixes — override this to defer to the manager's
    /// own version comparator so the floor is evaluated correctly.
    fn version_meets_minimum(&self, available: &str, min_version: &str) -> bool {
        crate::version_meets_floor(available, min_version)
    }

    /// The fallible twin of [`version_meets_minimum`](Self::version_meets_minimum),
    /// for a comparator that genuinely shells out (FreeBSD `pkg version -t`)
    /// and can fail to spawn. A spawn failure is a check that could not RUN,
    /// never a verdict that the floor was missed — the default answers `Ok`
    /// unconditionally because every other manager's comparator is pure.
    fn version_meets_minimum_checked(
        &self,
        available: &str,
        min_version: &str,
    ) -> std::result::Result<bool, String> {
        Ok(self.version_meets_minimum(available, min_version))
    }

    /// Whether [`version_meets_minimum`](Self::version_meets_minimum) can judge
    /// this version at all. A version scheme is the manager's, so only the
    /// manager can say that a string it listed carries no comparable version —
    /// a date stamp, a git description. The floor pass reports such a package
    /// as a check that could not RUN
    /// ([`VersionFloor::Unreadable`](crate::reconciler::VersionFloor)). It does
    /// not report a missed floor, because a `false` from a comparator that
    /// could not parse its input is not a verdict.
    fn version_comparable(&self, version: &str) -> bool {
        crate::parse_loose_version(version).is_some()
    }

    /// The symmetric twin of [`version_comparable`](Self::version_comparable),
    /// asked of the DECLARED floor rather than of the installed copy.
    ///
    /// A `minVersion` is authored by hand, so it arrives in shapes no
    /// comparator can read — `>=1.2`, `1.2.x`, a typo. Guarding only the
    /// installed side made such a floor a permanent `Below`: the comparator
    /// answered `false` because it could not parse its own argument, and every
    /// scan reported drift no apply could ever heal. A floor nothing can
    /// compare against is a check that could not RUN.
    ///
    /// Asked of the MANAGER rather than of a blanket parse, because a family
    /// whose comparator reads packaging fields reads them on this side too: an
    /// apt floor of `1:2.30` and a cask floor of `1.2.3,4567` are both
    /// genuinely comparable, and a blanket refusal would turn two working
    /// declarations into check errors. The `v` prefix every comparator's parse
    /// already tolerates needs no strip here.
    fn floor_comparable(&self, floor: &str) -> bool {
        self.version_comparable(floor)
    }

    /// The verb this manager raises an already-held package with. For a
    /// family whose install verb no-ops on a held package it is the distinct
    /// raise (`upgrade`, `update`, `refresh`); for a family whose install
    /// verb already replaces an older copy (`cargo install`, `npm install -g`,
    /// `go install`, `apt-get install`) it is that install verb. `None` only
    /// for a manager that cannot raise a package in place at all, which turns
    /// a below-floor verdict into a check error rather than drift no apply
    /// could heal. Deliberately no default: a manager inheriting `None`
    /// silently would report every below-floor package it holds as a false
    /// "has no upgrade verb" error and elide the raise from the plan.
    fn upgrade_verb(&self) -> Option<&'static str>;

    /// The environment variables this manager's binary needs set before it can
    /// answer for itself, beyond being on `PATH`.
    ///
    /// Empty (the default) for a manager whose binary is the tool. A family
    /// whose binary is a SHIM is the exception: `~/.cargo/bin/cargo` is rustup's
    /// shim and exits non-zero without `CARGO_HOME` / `RUSTUP_HOME`, which is
    /// the ordinary environment of a systemd unit, so a floor judged against it
    /// there reads as unmeasurable. The names belong to the family that needs
    /// them so the sentence reporting that outcome cannot list a variable no
    /// manager asked for.
    fn home_env_vars(&self) -> &'static [&'static str] {
        &[]
    }

    /// The command that raises THIS manager's own copy, where the copy is not
    /// its own to raise.
    ///
    /// [`PackageManager::upgrade_verb`] answers for a PACKAGE the manager
    /// holds, and reading it as the manager's own raise tells a reader to run
    /// `cargo install cargo`: cargo's copy comes from rustup, and brew updates
    /// itself through its own `update`, where `upgrade` raises a formula.
    /// `None` (the default) is a manager the package verb does raise, or one
    /// nothing cfgd can run raises at all.
    fn own_raise(&self) -> Option<std::borrow::Cow<'static, str>> {
        None
    }

    /// Directories to add to PATH after bootstrap. Empty for managers
    /// that are already on the system PATH (apt, dnf, etc.).
    ///
    /// Answered from what THIS run decided, never from a probe of live machine
    /// state: it is read once while the plan is built and again right after the
    /// bootstrap, and a probe can answer those two moments differently — the
    /// plan then promises one directory and the apply records another, which is
    /// a diff that never converges.
    fn path_dirs(&self, cx: &PackageContext<'_>) -> Vec<String> {
        let _ = cx;
        Vec::new()
    }

    /// PATH directories cfgd itself created on this machine for this manager.
    ///
    /// Separate from [`path_dirs`](Self::path_dirs), which answers where the
    /// manager's binaries live however it got there: these are directories that
    /// would not exist if cfgd had not made them, so they reach the generated
    /// env file even when the user installed the manager. A manager that only
    /// ever writes into locations the system or the user already owns returns
    /// nothing, which is the default.
    ///
    /// What this returns is ADDED to whatever cfgd already recorded for the
    /// manager, never written over it, so answering with a narrow subset of
    /// [`path_dirs`](Self::path_dirs) is safe: an implementor that creates one
    /// prefix while its bootstrap declares several does not cost the others
    /// their place in the generated env file. It is asked after every install,
    /// including one that failed, because the directory exists on disk either
    /// way.
    fn created_path_dirs(&self, cx: &PackageContext<'_>) -> Vec<String> {
        let _ = cx;
        Vec::new()
    }

    /// List all installed packages with their installed versions.
    /// Default implementation wraps `installed_packages()` with
    /// [`UNKNOWN_PACKAGE_VERSION`].
    fn installed_packages_with_versions(
        &self,
        cx: &PackageContext<'_>,
    ) -> Result<Vec<PackageInfo>> {
        Ok(self
            .installed_packages(cx)?
            .into_iter()
            .map(|name| PackageInfo {
                name,
                version: UNKNOWN_PACKAGE_VERSION.into(),
            })
            .collect())
    }

    /// Return alternative names / aliases for a canonical package name.
    /// Used for cross-manager package resolution. Default returns empty.
    fn package_aliases(&self, _canonical_name: &str) -> Result<Vec<String>> {
        Ok(vec![])
    }

    /// Map a name as reported by
    /// [`installed_packages_with_versions`](Self::installed_packages_with_versions)
    /// into the identity space [`installed_packages`](Self::installed_packages)
    /// reports — the space the planner diffs in.
    ///
    /// Identity for most managers, whose listings already report identity
    /// names; the case-insensitive managers (chocolatey, scoop, winget)
    /// override this to fold their display-case listing to the lowercase
    /// identity form. Deliberately NOT
    /// [`package_identity`](Self::package_identity): that maps a *declared
    /// entry* and need not be a fixed point over listed names (FreeBSD `pkg`
    /// strips a trailing `-VERSION`, so re-folding an already-stripped listed
    /// `drm-510-kmod` would collapse it onto the unrelated `drm`).
    fn listed_identity(&self, listed_name: &str) -> String {
        listed_name.to_string()
    }

    /// Map a profile package entry to the identity name that
    /// [`installed_packages`](Self::installed_packages) reports for it.
    ///
    /// Most managers install and list under the same name, so the default is
    /// identity. Managers whose install argument differs from the listed name —
    /// notably `go`, where `rsc.io/2fa@v1` installs but lists as the binary
    /// `2fa` — override this so install-diffing and prune compare like with
    /// like. The returned value is also the per-package tracking key suffix
    /// (`<manager>/<identity>`), keeping install-tracking and prune coherent.
    fn package_identity(&self, entry: &str) -> String {
        entry.to_string()
    }

    /// The uninstall command template to PERSIST alongside this package's tracking
    /// row, so the package can still be removed after its manager definition leaves
    /// the config. `None` for managers whose uninstall is derivable from code (every
    /// built-in manager); `Some` only for user-defined scripted managers, whose
    /// script vanishes with the config block.
    fn persisted_uninstall(&self) -> Option<String> {
        None
    }
}

/// The question-only view of [`PackageManagerExt::bootstrap_plan`], for call sites
/// that ask whether a manager can be provisioned without caring what that takes.
///
/// Blanket-implemented over every `PackageManager` — including `dyn
/// PackageManager` — rather than living on the trait as a defaulted method, so no
/// implementation can answer this question differently from its own plan. A
/// manager that returned `true` here while planning `None` would be claimed as a
/// candidate by [`crate::modules::resolve_package`] and then never provisioned.
pub trait PackageManagerExt {
    fn can_bootstrap(&self) -> bool;
    fn bootstrap_plan(&self) -> Option<BootstrapPlan>;
    fn feasible_bootstrap_plan(&self) -> Option<BootstrapPlan>;
    fn available_version_memoized(&self, package: &str) -> Result<Option<String>>;
}

impl<T: PackageManager + ?Sized> PackageManagerExt for T {
    fn can_bootstrap(&self) -> bool {
        self.feasible_bootstrap_plan().is_some()
    }

    /// [`PackageManager::bootstrap_plan_given`] against the host as it stands:
    /// nothing delivered but what is already there. For every caller outside a
    /// plan being built (`doctor`, the selector vocabulary, a recorded node's
    /// PATH directories).
    fn bootstrap_plan(&self) -> Option<BootstrapPlan> {
        self.bootstrap_plan_given(&|_| false)
    }

    /// [`PackageManager::available_version`], asked at most once per
    /// `(manager, package)` while the answer stands.
    ///
    /// Every version query in a run goes through here rather than through the
    /// trait method directly. The query is a subprocess and for `npm`, `cargo`
    /// and `pipx` a network round-trip, while the same package is asked about
    /// once per module that declares it, once per candidate manager, and again
    /// by any display fill — so the un-memoized call is a per-package cost paid
    /// several times over for one answer that cannot have changed in between.
    ///
    /// Answers are keyed by the REGISTERED manager name, never
    /// [`crate::manager_family`]: `brew` and `brew-cask` offer different
    /// packages under one binary, so folding them would answer a question about
    /// a cask with an answer about a formula.
    fn available_version_memoized(&self, package: &str) -> Result<Option<String>> {
        available::get_or_query(self.name(), package, || self.available_version(package))
    }

    /// The plan this host can actually carry out: a cascade exists AND every
    /// tool it shells out to is obtainable.
    ///
    /// Feasibility lives here rather than inside each `bootstrap_plan`, because
    /// the planner needs the plan of an INFEASIBLE bootstrap too — it is the
    /// only place the cause of the refusal is named (`curl is missing`). A
    /// provider that answered `None` for a missing tool would leave the planner
    /// unable to tell "no cascade on this platform" from "cascade blocked on a
    /// tool", and the user would get silence either way.
    fn feasible_bootstrap_plan(&self) -> Option<BootstrapPlan> {
        self.bootstrap_plan().filter(|plan| {
            plan.requires
                .iter()
                .all(|tool| prerequisite_obtainable(tool))
        })
    }
}

/// What one tool cfgd needs is called in each manager's repositories.
///
/// Keyed by the tool's BINARY name, because that is what a bootstrap cascade
/// shells out to and what [`crate::command_available`] answers for; the value
/// is one entry per manager in [`TOOL_INSTALLER_ORDER`], keyed by the REGISTERED
/// manager name. One declaration per tool, read by every caller that asks
/// "could this host get it", so a second hand-written copy of a package name
/// cannot make a node promise `apt install pip3`, which resolves nothing.
///
/// Every manager answers for every tool: a manager that packages the tool names
/// it, and one that does not carries an EMPTY package plus a
/// `// no-driven-route-ok: <why>` saying why, the same decline shape
/// `MediatedArms::arms` uses. [`tool_package`] reads an empty package as no
/// route, so a decline and an absence behave alike at every call site while
/// `every_installable_tool_names_every_manager_or_declines_it` keeps a new row
/// from shipping with a cell nobody classified.
///
/// The `pkg` entries name FreeBSD port ORIGINS, for the same reason
/// `MediatedArms` does: an origin is flavour-free and keeps naming the right
/// port as the default flavour moves. The `apt` entries for `sops` and `cosign`
/// hold from Debian 13 and Ubuntu 24.10 on; on an older release apt's own
/// "unable to locate package" error becomes the node's failure, which is a
/// truer answer than cfgd guessing at a release number.
pub const INSTALLABLE_TOOLS: &[(&str, &[(&str, &str)])] = &[
    (
        "curl",
        &[
            ("apt", "curl"),
            ("dnf", "curl"),
            ("yum", "curl"),
            ("zypper", "curl"),
            ("pacman", "curl"),
            ("apk", "curl"),
            ("pkg", "ftp/curl"),
            ("brew", "curl"),
            // no-driven-route-ok: curl ships with Windows 10, so the Windows
            // three have nothing to install.
            ("winget", ""),
            ("chocolatey", ""),
            ("scoop", ""),
        ],
    ),
    (
        "git",
        &[
            ("apt", "git"),
            ("dnf", "git"),
            ("yum", "git"),
            ("zypper", "git"),
            ("pacman", "git"),
            ("apk", "git"),
            ("pkg", "devel/git"),
            ("brew", "git"),
            ("winget", "Git.Git"),
            ("chocolatey", "git"),
            ("scoop", "git"),
        ],
    ),
    ("pip3", PYTHON_TOOL_ARMS),
    ("pip", PYTHON_TOOL_ARMS),
    (
        "bash",
        &[
            ("apt", "bash"),
            ("dnf", "bash"),
            ("yum", "bash"),
            ("zypper", "bash"),
            ("pacman", "bash"),
            ("apk", "bash"),
            ("pkg", "shells/bash"),
            ("brew", "bash"),
            // no-driven-route-ok: bash is named by npm's nvm arm alone, and
            // nvm is POSIX only.
            ("winget", ""),
            ("chocolatey", ""),
            ("scoop", ""),
        ],
    ),
    (
        "gpg",
        &[
            ("apt", "gnupg"),
            ("dnf", "gnupg2"),
            ("yum", "gnupg2"),
            ("zypper", "gpg2"),
            ("pacman", "gnupg"),
            ("apk", "gnupg"),
            ("pkg", "security/gnupg"),
            ("brew", "gnupg"),
            ("winget", "GnuPG.GnuPG"),
            ("chocolatey", "gnupg"),
            ("scoop", "gpg"),
        ],
    ),
    (
        "ssh-keygen",
        &[
            ("apt", "openssh-client"),
            ("dnf", "openssh-clients"),
            ("yum", "openssh-clients"),
            ("zypper", "openssh-clients"),
            ("pacman", "openssh"),
            ("apk", "openssh-keygen"),
            ("pkg", "security/openssh-portable"),
            // no-driven-route-ok: ssh-keygen ships with macOS and with
            // Windows 10, so neither platform has anything to install.
            ("brew", ""),
            ("winget", ""),
            ("chocolatey", ""),
            ("scoop", ""),
        ],
    ),
    (
        "gsettings",
        &[
            ("apt", "libglib2.0-bin"),
            ("dnf", "glib2"),
            ("yum", "glib2"),
            ("zypper", "glib2-tools"),
            ("pacman", "glib2"),
            ("apk", "glib"),
            ("pkg", "devel/glib20"),
            // no-driven-route-ok: gsettings configures a Linux desktop, which
            // neither macOS nor Windows runs.
            ("brew", ""),
            ("winget", ""),
            ("chocolatey", ""),
            ("scoop", ""),
        ],
    ),
    (
        "xfconf-query",
        &[
            ("apt", "xfconf"),
            ("dnf", "xfconf"),
            ("yum", "xfconf"),
            ("zypper", "xfconf"),
            ("pacman", "xfconf"),
            ("apk", "xfconf"),
            ("pkg", "x11/xfce4-conf"),
            // no-driven-route-ok: xfconf-query configures a Linux desktop,
            // which neither macOS nor Windows runs.
            ("brew", ""),
            ("winget", ""),
            ("chocolatey", ""),
            ("scoop", ""),
        ],
    ),
    (
        "kwriteconfig6",
        &[
            ("apt", "kde-cli-tools"),
            ("dnf", "kf6-kconfig"),
            ("yum", "kf6-kconfig"),
            ("zypper", "kconfig"),
            ("pacman", "kconfig"),
            ("apk", "kconfig"),
            ("pkg", "devel/kf6-kconfig"),
            // no-driven-route-ok: kwriteconfig6 configures a Linux desktop,
            // which neither macOS nor Windows runs.
            ("brew", ""),
            ("winget", ""),
            ("chocolatey", ""),
            ("scoop", ""),
        ],
    ),
    (
        "sops",
        &[
            ("apt", "sops"),
            ("zypper", "sops"),
            ("pacman", "sops"),
            ("apk", "sops"),
            ("pkg", "security/sops"),
            ("brew", "sops"),
            ("winget", "Mozilla.SOPS"),
            ("chocolatey", "sops"),
            ("scoop", "sops"),
            // no-driven-route-ok: Fedora and RHEL package no sops.
            ("dnf", ""),
            ("yum", ""),
        ],
    ),
    (
        "age",
        &[
            ("apt", "age"),
            ("dnf", "age"),
            ("yum", "age"),
            ("zypper", "age"),
            ("pacman", "age"),
            ("apk", "age"),
            ("pkg", "security/age"),
            ("brew", "age"),
            ("winget", "FiloSottile.age"),
            ("chocolatey", "age.portable"),
            // no-driven-route-ok: age lives in scoop's Extras bucket, and
            // cfgd's scoop install path adds no bucket.
            ("scoop", ""),
        ],
    ),
    (
        "cosign",
        &[
            ("apt", "cosign"),
            ("zypper", "cosign"),
            ("pacman", "cosign"),
            ("apk", "cosign"),
            ("pkg", "security/cosign"),
            ("brew", "cosign"),
            ("winget", "Sigstore.Cosign"),
            ("scoop", "cosign"),
            // no-driven-route-ok: Fedora and RHEL package no cosign.
            ("dnf", ""),
            ("yum", ""),
            // no-driven-route-ok: the chocolatey community repository carries
            // no cosign package.
            ("chocolatey", ""),
        ],
    ),
    (
        "op",
        &[
            ("brew", "1password-cli"),
            ("winget", "AgileBits.1Password.CLI"),
            ("chocolatey", "1password-cli"),
            ("scoop", "1password-cli"),
            // no-driven-route-ok: 1Password publishes its own repository and
            // tarball, and no distribution packages the CLI.
            ("apt", ""),
            ("dnf", ""),
            ("yum", ""),
            ("zypper", ""),
            ("pacman", ""),
            ("apk", ""),
            ("pkg", ""),
        ],
    ),
    (
        "bw",
        &[
            ("brew", "bitwarden-cli"),
            ("winget", "Bitwarden.CLI"),
            ("chocolatey", "bitwarden-cli"),
            ("scoop", "bitwarden-cli"),
            // no-driven-route-ok: Bitwarden publishes its own tarball and npm
            // package, and no distribution packages the CLI.
            ("apt", ""),
            ("dnf", ""),
            ("yum", ""),
            ("zypper", ""),
            ("pacman", ""),
            ("apk", ""),
            ("pkg", ""),
        ],
    ),
    (
        "vault",
        &[
            ("brew", "hashicorp/tap/vault"),
            ("winget", "Hashicorp.Vault"),
            ("chocolatey", "vault"),
            ("scoop", "vault"),
            // no-driven-route-ok: HashiCorp publishes its own repository, and
            // no distribution packages the CLI.
            ("apt", ""),
            ("dnf", ""),
            ("yum", ""),
            ("zypper", ""),
            ("pacman", ""),
            ("apk", ""),
            ("pkg", ""),
        ],
    ),
    (
        "lpass",
        &[
            ("brew", "lastpass-cli"),
            // no-driven-route-ok: LastPass publishes no packaged CLI for a
            // Unix distribution, and none at all for Windows.
            ("apt", ""),
            ("dnf", ""),
            ("yum", ""),
            ("zypper", ""),
            ("pacman", ""),
            ("apk", ""),
            ("pkg", ""),
            ("winget", ""),
            ("chocolatey", ""),
            ("scoop", ""),
        ],
    ),
];

/// The Python distribution each manager packages `pip3` and `pip` in.
///
/// One list for both binary names: a cascade names whichever of the two its own
/// probe found, and the package that delivers one delivers the other.
const PYTHON_TOOL_ARMS: &[(&str, &str)] = &[
    ("apt", "python3-pip"),
    ("dnf", "python3-pip"),
    ("yum", "python3-pip"),
    ("zypper", "python3-pip"),
    ("pacman", "python-pip"),
    ("apk", "py3-pip"),
    ("pkg", "devel/py-pip"),
    ("brew", "python"),
    ("winget", "Python.Python.3.13"),
    ("chocolatey", "python"),
    ("scoop", "python"),
];

/// The order a tool's installing manager is chosen in: this host's own system
/// manager first, then brew.
///
/// brew trails every system manager because a tool a distribution packages
/// belongs to the distribution: a Linux host running both gets `apt install
/// git`, and a mac, where no system manager answers, falls through to brew.
/// One run installs a given tool through one manager, so the order is a
/// constant rather than a per-caller choice.
pub const TOOL_INSTALLER_ORDER: &[&str] = &[
    "apt",
    "dnf",
    "yum",
    "zypper",
    "pacman",
    "apk",
    "pkg",
    "winget",
    "chocolatey",
    "scoop",
    "brew",
];

/// The manager this run installs a tool through, and the package it installs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolRoute {
    /// The REGISTERED manager name, as `ProviderRegistry` spells it.
    pub manager: &'static str,
    /// What that manager calls the tool.
    pub package: &'static str,
}

/// The executable a registered manager's name resolves to: the name itself for
/// every manager but chocolatey, whose command is `choco`.
///
/// A caller holding no registry probes `PATH` for a manager by this name, so a
/// second spelling of the exception is a manager that reads as absent wherever
/// the registry is not in hand.
pub fn system_manager_command(name: &str) -> &str {
    match name {
        "chocolatey" => "choco",
        other => other,
    }
}

/// What `manager` installs `tool` under, or `None` when it declines the tool.
pub fn tool_package(tool: &str, manager: &str) -> Option<&'static str> {
    INSTALLABLE_TOOLS
        .iter()
        .find(|(name, _)| *name == tool)
        .and_then(|(_, arms)| arms.iter().find(|(m, _)| *m == manager))
        // An empty package is the table's decline, so every caller reads a
        // declined cell exactly as it reads a manager the table never named.
        .filter(|(_, package)| !package.is_empty())
        .map(|(_, package)| *package)
}

/// Every manager [`INSTALLABLE_TOOLS`] names for `tool`, in
/// [`TOOL_INSTALLER_ORDER`]. Empty for a tool no manager packages, which is
/// what a refusal has to say rather than trailing off after "none of".
pub fn tool_route_managers(tool: &str) -> Vec<&'static str> {
    TOOL_INSTALLER_ORDER
        .iter()
        .copied()
        .filter(|manager| tool_package(tool, manager).is_some())
        .collect()
}

/// The route this host takes to `tool`: the first manager in
/// [`TOOL_INSTALLER_ORDER`] that packages it and that `available` says yes to.
///
/// The availability question is the caller's, because the two askers cannot see
/// each other's inputs: a provider holding no registry probes `PATH`, and the
/// planner holds the registry and asks each manager itself.
pub fn tool_route(tool: &str, available: &dyn Fn(&str) -> bool) -> Option<ToolRoute> {
    TOOL_INSTALLER_ORDER.iter().find_map(|manager| {
        tool_package(tool, manager)
            .filter(|_| available(manager))
            .map(|package| ToolRoute { manager, package })
    })
}

/// Why `tool` cannot be had here, naming the managers that would have installed
/// it.
///
/// The reader learns which manager to make available, rather than being sent
/// off to find the tool themselves.
pub fn tool_unobtainable_reason(tool: &str) -> String {
    let routes = tool_route_managers(tool);
    match routes.split_last() {
        None => format!("{tool} is not installed and no manager cfgd drives packages it"),
        Some((last, [])) => {
            format!("{tool} is not installed and {last} is not available on this host")
        }
        Some((last, rest)) => format!(
            "{tool} is not installed and none of {}, {last} is available on this host",
            rest.join(", ")
        ),
    }
}

/// Whether a tool a bootstrap cascade shells out to can be had on this host: it
/// is on `PATH` already, or [`INSTALLABLE_TOOLS`] names a manager for it that
/// is available.
///
/// Gating a plan on the tool being present *right now* is what dropped a
/// manager silently — `resolve_package` stopped treating it as a candidate and
/// the package resolved elsewhere or not at all, with nothing said.
pub fn prerequisite_obtainable(tool: &str) -> bool {
    crate::command_available(tool) || host_tool_route(tool).is_some()
}

/// Install `packages` through `pm` and make what it landed resolvable to the
/// rest of this process.
///
/// The ONE spawn path for a tool cfgd installs for itself: the `Prerequisite`
/// node's executor and [`provision_tool`] both run it, so a tool installed
/// during an apply and the same tool installed by a one-shot command cannot
/// reach the machine two different ways. An install can land a binary in a
/// directory that was already on `PATH` (the whole point of `apt install
/// curl`), which registers no new directory and would leave a memoized "not
/// found" standing, so the resolution memo is retired whichever way the install
/// went.
///
/// The directories are registered for [`crate::command_path`] resolution at the
/// PROCESS level only, and mint no bootstrap record: a manager's own bin
/// directory is one it always had, not something cfgd created, so nothing about
/// it belongs in the generated env file. `PackageManager::created_path_dirs` is
/// the only path to that surface, and answers separately.
pub fn install_tool_packages(
    pm: &dyn PackageManager,
    packages: &[String],
    cx: &PackageContext<'_>,
) -> crate::errors::Result<()> {
    let result = pm.install(packages, cx);
    crate::invalidate_command_resolution();
    let dirs: Vec<String> = pm
        .path_dirs(cx)
        .iter()
        .map(|dir| crate::to_posix_string(std::path::Path::new(dir)))
        .collect();
    if !dirs.is_empty() {
        crate::register_bootstrapped_path_dirs(&dirs);
    }
    result
}

/// The sibling of [`crate::require_tool`] for a command that can get the tool
/// instead of describing it: install `tool` through the first manager
/// [`INSTALLABLE_TOOLS`] names that is registered here and available.
///
/// `seam_env` is the tool's own `CFGD_*_BIN` override, `""` for a tool with
/// none, so a test pointing a seam at a shim is answered before any manager is
/// consulted. The refusal is [`require_tool`](crate::require_tool)'s, worded
/// with the routes that were considered, because a reader who is told which
/// managers would have worked can make one available; a reader handed a URL
/// cannot.
pub fn provision_tool(
    tool: &str,
    seam_env: &str,
    registry: &ProviderRegistry,
    cx: &PackageContext<'_>,
) -> std::result::Result<(), String> {
    // provision-route: this function is what cfgd doctor --fix and an apply's
    // prerequisite node both run, so the probe is the route's own first step.
    if crate::require_tool_with_seam(seam_env, tool, None).is_ok() {
        return Ok(());
    }
    let route = tool_route(tool, &|manager| {
        registry
            .package_managers()
            .iter()
            .any(|pm| pm.name() == manager && pm.is_available())
    })
    .ok_or_else(|| tool_unobtainable_reason(tool))?;
    let Some(pm) = registry
        .package_managers()
        .iter()
        .find(|pm| pm.name() == route.manager)
    else {
        return Err(tool_unobtainable_reason(tool));
    };
    install_tool_packages(pm.as_ref(), &[route.package.to_string()], cx)
        .map_err(|e| format!("{} install {} failed: {e}", route.manager, route.package))?;
    // The install reported success, which is the manager's answer about its own
    // package, not about the binary the caller is waiting for: a package that
    // delivers the tool under another name, or into a directory this process
    // cannot see, leaves the caller to fail on the next line with no cause
    // named.
    // provision-route: the install cfgd doctor --fix just ran, re-probed.
    if crate::require_tool_with_seam(seam_env, tool, None).is_ok() {
        return Ok(());
    }
    Err(format!(
        "{tool} is still not on PATH after {} installed {}",
        route.manager, route.package
    ))
}

/// [`tool_route`] answered from `PATH` alone, for every caller that holds no
/// registry.
pub fn host_tool_route(tool: &str) -> Option<ToolRoute> {
    tool_route(tool, &|manager| {
        crate::command_available(system_manager_command(manager))
    })
}

/// The registered names of the managers that ship with an operating system, or
/// are that system's own way of getting software, and so are the only source a
/// mediated bootstrap may run through.
///
/// The ONE population, because two questions have to agree on it and neither
/// can see the other's inputs: a provider's `bootstrap_plan` asks "could this
/// host obtain the tool my cascade needs" holding no registry, and the planner
/// asks "which registered manager installs it" holding no PATH probes of its
/// own. A list on one side only means a plan that promises a provisioning the
/// planner then cannot schedule.
pub const SYSTEM_MANAGER_NAMES: &[&str] = &[
    "apt",
    "dnf",
    "yum",
    "zypper",
    "pacman",
    "apk",
    "pkg",
    "winget",
    "chocolatey",
    "scoop",
];

/// Whether a registered manager name is one of [`SYSTEM_MANAGER_NAMES`].
pub fn is_system_manager(name: &str) -> bool {
    SYSTEM_MANAGER_NAMES.contains(&name)
}

// --- SystemConfigurator trait ---

/// One setting a [`SystemConfigurator`] found diverging from the desired state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemDrift {
    /// The setting's identity WITHIN this configurator — never prefixed with the
    /// configurator's own name.
    ///
    /// The reconciler composes `system:<configurator>.<key>` around it for the
    /// plan line, the persisted `managed_resources` id and the journal
    /// `resource_id`, so a self-prefixed key doubles the name into all three at
    /// once (`system:sshKeys.sshKeys.default.exists`). Because the id is
    /// persisted, correcting such a key is not a display change — it strands
    /// every row written under the old shape until a migration rewrites them.
    pub key: String,
    pub expected: String,
    pub actual: String,
}

/// The per-call context [`SystemConfigurator::apply`] receives.
///
/// The `SystemConfigurator` counterpart of [`PackageContext`], and deliberately
/// the same [`NoteSink`] — package notes and system notes are drained and
/// rendered by one mechanism, so there is exactly one place that decides how a
/// note attaches to the action that produced it.
///
/// Both fields are PRIVATE, and that is the whole enforcement of the
/// invariant: the reconciler settles one `system:<name>.<key>` line per call,
/// so a configurator reaching a `Printer` could put a second settled line
/// beside it and step outside the phase tree. The two things a configurator
/// legitimately needs from a printer — narrating ([`report`](Self::report)) and opening a
/// command window that does NOT settle ([`run_silent`](Self::run_silent)) — are
/// exposed as named methods, so the bypass is not expressible rather than merely
/// discouraged. Never add a `printer()` accessor: it re-opens the hole for every
/// configurator at once.
pub struct SystemContext<'a> {
    printer: &'a Printer,
    notes: &'a NoteSink,
    written: std::sync::Mutex<Vec<WrittenFile>>,
    /// The declared names and values that hold a URL.
    urls: Vec<String>,
}

impl<'a> SystemContext<'a> {
    /// A context nothing drains — every standalone caller and every fixture.
    /// Reports settle on the printer, because nothing above will render them.
    pub fn new(printer: &'a Printer) -> Self {
        Self {
            printer,
            notes: NoteSink::discarded(),
            written: Default::default(),
            urls: Vec::new(),
        }
    }

    /// A context whose narration travels back to the caller. Constructed only
    /// where the caller settles the action's one status line and drains the
    /// sink after it, which is why there is no separate `caller_owns_status`
    /// flag here: collecting and owning the line are the same fact for a
    /// configurator, and splitting them would make an undrained sink
    /// representable.
    pub fn with_notes(printer: &'a Printer, notes: &'a NoteSink) -> Self {
        Self {
            printer,
            notes,
            written: Default::default(),
            urls: Vec::new(),
        }
    }

    /// The context for applying `desired`. A note repeating one of its URLs then
    /// loses the userinfo whole, a blank in it included.
    pub fn applying(mut self, desired: &serde_yaml::Value) -> Self {
        note_urls(desired, &mut self.urls);
        self
    }

    /// Write `content` at `path` with [`crate::atomic_write`] and remember what
    /// was written, so a backup ahead of the next apply can tell it from an edit.
    pub fn write_file(&self, path: &Path, content: &[u8]) -> std::io::Result<()> {
        let hash = crate::atomic_write(path, content)?;
        self.wrote(path, hash);
        Ok(())
    }

    /// [`Self::write_file`] for `content` that keeps part of what the file holds:
    /// the settings somebody else put there.
    pub fn edit_file(&self, path: &Path, content: &[u8]) -> std::io::Result<()> {
        let made_from = crate::hash_of_file(path).ok();
        let hash = crate::atomic_write(path, content)?;
        self.remember(WrittenFile {
            made_from,
            ..WrittenFile::copied(path, hash)
        });
        Ok(())
    }

    /// Remember that this configurator left content hashing to `hash` at `path`,
    /// all of it cfgd's, through a write of its own.
    pub fn wrote(&self, path: &Path, hash: String) {
        self.remember(WrittenFile::copied(path, hash));
    }

    /// Remember a write of this configurator's own.
    pub fn remember(&self, file: WrittenFile) {
        self.written
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(file);
    }

    /// The files written through this context, in order.
    pub fn take_written(&self) -> Vec<WrittenFile> {
        std::mem::take(&mut self.written.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Report execution narration — the unit reloaded, the key generated, the
    /// fallback taken.
    ///
    /// Under a caller-owned status this becomes a detail line rendered UNDER
    /// that action's line; standalone it settles on its own.
    pub fn report(&self, role: Role, message: impl Into<String>) {
        let message = crate::without_userinfo_of(&self.urls, &message.into());
        self.notes.report(self.printer, role, message);
    }

    /// An INSTRUCTION for the reader — source a file, open a new shell — which
    /// is never a report, and renders as a note row under the owner that
    /// produced it. The role of every note a configurator emits is settled on
    /// one axis: must the reader act? A caveat or a degraded fallback is
    /// [`Role::Warn`]; a report of work done on the side is [`Role::Info`]; an
    /// instruction is this, and no `usageHints` decision reaches it.
    pub fn instruction(&self, message: impl Into<String>) {
        let message = crate::without_userinfo_of(&self.urls, &message.into());
        self.notes.instruction(self.printer, message);
    }

    /// Run a command with a live output window that collapses WITHOUT settling a
    /// line.
    ///
    /// The one command surface a configurator gets, and deliberately not
    /// [`Printer::run`]: the reconciler already settles this action's single
    /// line, so a window that settled its own would render the same work twice.
    pub fn run_silent(
        &self,
        cmd: &mut std::process::Command,
        label: impl Into<String>,
    ) -> std::io::Result<crate::output::CommandOutput> {
        self.printer.run_silent(cmd, label)
    }

    /// The theme's arrow glyph, for a note describing an `old {arrow} new`
    /// relationship — a copy's source and destination, a rename. Narrower
    /// than the banned `printer()` accessor: it hands back one glyph, not
    /// the bypass that method would re-open.
    pub fn arrow(&self) -> &str {
        self.printer.arrow()
    }
}

/// Every string and key of `value` that holds a URL.
fn note_urls(value: &serde_yaml::Value, urls: &mut Vec<String>) {
    match value {
        serde_yaml::Value::String(text) if text.contains("//") => urls.push(text.clone()),
        serde_yaml::Value::Sequence(items) => items.iter().for_each(|item| note_urls(item, urls)),
        serde_yaml::Value::Mapping(map) => map.iter().for_each(|(key, value)| {
            note_urls(key, urls);
            note_urls(value, urls);
        }),
        _ => {}
    }
}

/// The dotted path of every key of `value` that holds a URL.
fn declared_url_keys(
    value: &serde_yaml::Value,
    prefix: &str,
    keys: &mut std::collections::BTreeSet<String>,
) {
    for (key, value) in value.as_mapping().into_iter().flatten() {
        let Some(key) = key.as_str() else { continue };
        let path = match prefix {
            "" => key.to_string(),
            _ => format!("{prefix}.{key}"),
        };
        declared_url_keys(value, &path, keys);
        if path.contains("//") {
            keys.insert(path);
        }
    }
}

pub trait SystemConfigurator: Send + Sync {
    /// Configurator name — must match the key in the profile's `system:` map
    fn name(&self) -> &str;
    fn is_available(&self) -> bool;

    /// The binary this configurator drives, when its absence is the whole
    /// reason [`Self::is_available`] answers `false`.
    ///
    /// Named so the planner can look the tool up in [`INSTALLABLE_TOOLS`] and
    /// schedule the install in `Bootstrap`, ahead of the `System` phase that
    /// needs it. A configurator whose availability turns on something no
    /// package can supply (a running init system, a platform, a kernel
    /// interface) declares nothing and keeps the default, because installing a
    /// package would not change its answer.
    fn required_tool(&self) -> Option<&'static str> {
        None
    }

    /// Read current state from the system
    fn current_state(&self) -> Result<serde_yaml::Value>;

    /// Diff desired vs actual, return list of changes
    fn diff(&self, desired: &serde_yaml::Value) -> Result<Vec<SystemDrift>>;

    /// [`Self::diff`] as every report, record and payload takes it: the
    /// userinfo of each URL is removed from the key and from both operands
    /// ([`crate::display_url_value`]). A setting that diverges in its credentials
    /// alone would then read the same twice, so `actual` says what differs, and
    /// two settings whose keys differ in them alone are numbered
    /// ([`crate::display_url_names`]).
    ///
    /// [`Self::apply`] reads the declared map, so nothing stripped here is ever
    /// written to the machine.
    fn shown_diff(&self, desired: &serde_yaml::Value) -> Result<Vec<SystemDrift>> {
        let mut drifts = self.diff(desired)?;
        let mut keys = drifts.iter().map(|drift| drift.key.clone()).collect();
        declared_url_keys(desired, "", &mut keys);
        let names = crate::display_url_names(keys.iter().map(String::as_str));
        for drift in &mut drifts {
            let expected = crate::display_url_value(&drift.expected);
            let mut actual = crate::display_url_value(&drift.actual);
            if expected == actual && drift.expected != drift.actual {
                actual.push_str(" (different credentials)");
            }
            if let Some(name) = names.get(drift.key.as_str()) {
                drift.key.clone_from(name);
            }
            drift.expected = expected;
            drift.actual = actual;
        }
        Ok(drifts)
    }

    /// The refusal [`Self::diff`] or [`Self::apply`] would meet over `desired`
    /// because a path it reads or writes leads with `~` and no home directory
    /// resolves, or `None` when nothing it touches lives under the home.
    ///
    /// Asked before a run opens its state store, so a configurator that
    /// expands a `~` path answers here from the same resolution its `diff`
    /// uses, and a homeless run refuses before its first action runs.
    fn home_refusal(&self, _desired: &serde_yaml::Value) -> Option<crate::errors::ConfigError> {
        None
    }

    /// Apply desired state.
    ///
    /// The CALLER owns the action's SETTLED status line: the reconciler emits
    /// one `system:<name>.<key>` line for this call, from the plan. A shell-out
    /// here therefore goes through [`SystemContext::run_silent`], the only
    /// command surface the context exposes — a window that settled its own line
    /// would render the same action twice.
    ///
    /// Narration of a configurator's own goes through
    /// [`SystemContext::report`], which attaches it under that action's line
    /// rather than emitting a competing line beside it.
    fn apply(&self, desired: &serde_yaml::Value, cx: &SystemContext<'_>) -> Result<()>;

    /// The files [`Self::apply`] writes for `desired` through
    /// [`SystemContext::write_file`]. A backup reads from it that the config
    /// still deploys them. Files a tool writes are not named.
    ///
    /// # Errors
    ///
    /// A path under the home of a user whose home does not resolve.
    fn deployed_files(&self, _desired: &serde_yaml::Value) -> Result<Vec<PathBuf>> {
        Ok(Vec::new())
    }

    /// Which of those files hold environment variables. A rollback puts them
    /// back as it does the shell env files; every other system change is left
    /// for its user to review.
    fn environment_files(&self, _desired: &serde_yaml::Value) -> Result<Vec<PathBuf>> {
        Ok(Vec::new())
    }

    /// Whether those files are all [`Self::apply`] changes on this machine. A
    /// rollback that restored them then leaves nothing of the setting to review.
    fn changes_environment_files_alone(&self) -> bool {
        false
    }

    /// Provide the active config directory so a configurator can resolve
    /// config-relative file paths (e.g. systemd `unitFile`) the same way file
    /// and secret sources are resolved. Most configurators reference no external
    /// files and keep the default no-op.
    fn set_config_dir(&mut self, _config_dir: &std::path::Path) {}
}

// --- FileManager trait ---

use std::collections::BTreeMap;

#[derive(Debug)]
pub struct FileLayer {
    pub source_dir: PathBuf,
    pub origin_source: String,
    pub priority: u32,
}

#[derive(Debug)]
pub struct FileTree {
    pub files: BTreeMap<PathBuf, FileEntry>,
}

#[derive(Debug)]
pub struct FileEntry {
    pub content_hash: String,
    pub permissions: Option<u32>,
    pub is_template: bool,
    pub source_path: PathBuf,
    pub origin_source: String,
}

#[derive(Debug)]
pub struct FileDiff {
    pub target: PathBuf,
    pub kind: FileDiffKind,
}

#[derive(Debug)]
pub enum FileDiffKind {
    Created { source: PathBuf },
    Modified { source: PathBuf, diff: String },
    Deleted,
    PermissionsChanged { current: u32, desired: u32 },
    Unchanged,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum FileAction {
    Create {
        #[serde(serialize_with = "crate::serialize_fs_path")]
        source: PathBuf,
        #[serde(serialize_with = "crate::serialize_fs_path")]
        target: PathBuf,
        origin: String,
        strategy: crate::config::FileStrategy,
        /// SHA256 of source content at plan time (for TOCTOU verification).
        source_hash: Option<String>,
        /// Merge spec carried from the profile entry, set exactly when
        /// `strategy` is `Patch`. Apply re-runs it against the target's live
        /// content, so `source` is empty and `source_hash` is `None`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        patch: Option<crate::config::PatchSpec>,
    },
    Update {
        #[serde(serialize_with = "crate::serialize_fs_path")]
        source: PathBuf,
        #[serde(serialize_with = "crate::serialize_fs_path")]
        target: PathBuf,
        diff: String,
        origin: String,
        strategy: crate::config::FileStrategy,
        /// SHA256 of source content at plan time (for TOCTOU verification).
        source_hash: Option<String>,
        /// See [`FileAction::Create::patch`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        patch: Option<crate::config::PatchSpec>,
    },
    Delete {
        #[serde(serialize_with = "crate::serialize_fs_path")]
        target: PathBuf,
        origin: String,
    },
    SetPermissions {
        #[serde(serialize_with = "crate::serialize_fs_path")]
        target: PathBuf,
        mode: u32,
        origin: String,
        /// The file whose mode moves, when it is not `target` itself.
        ///
        /// `Some(source)` for a `strategy: Symlink` entry, whose declared mode
        /// belongs to the source file the link points at: the drift check
        /// compares against that file's mode, and Linux has no `lchmod`, so a
        /// chmod on the link would leave the entry drifted forever. For a
        /// `strategy: Patch` entry whose target is a link, the file the link
        /// resolves to, which is the one the merge writes. `None` for every
        /// other entry, which deploys a regular file at `target`.
        ///
        /// Either way the chmod never resolves a link at `target`, because
        /// whoever owns that directory could replace what cfgd deployed and aim
        /// an elevated chmod at any file on the machine. The planner names the
        /// path from the resolved strategy: a probe at apply time would lose
        /// that race.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            serialize_with = "crate::serialize_opt_fs_path"
        )]
        chmod_path: Option<PathBuf>,
    },
    Skip {
        #[serde(serialize_with = "crate::serialize_fs_path")]
        target: PathBuf,
        reason: String,
        origin: String,
    },
}

/// Content-drift outcome for a single managed file: whether the on-disk target
/// matches the rendered source content (presence AND bytes), plus the
/// human-readable `expected`/`actual` descriptions used to build a drift report.
///
/// The `expected` a file finding carries when the DESIRED content could not be
/// determined at all (the managed source is not on disk).
///
/// A wire-ish literal shared with its one producer because a reader has to tell
/// that finding apart from a content comparison and the type carries only
/// strings: `mark_unmanaged_drift` re-words a content finding and must leave
/// this one saying why it could not look.
pub const SOURCE_MISSING_EXPECTED: &str = "managed source present";

/// `target` is the display path of the managed target. `matches` is `true` only
/// when the target exists and its bytes equal the rendered source; a missing
/// source or missing target yields `matches: false` with `actual` describing the
/// reason rather than an error.
#[derive(Debug, Clone)]
pub struct FileDriftResult {
    pub target: String,
    pub matches: bool,
    pub expected: String,
    pub actual: String,
    /// Whether the target holds a file cfgd never wrote. Additive: a converged
    /// or cfgd-owned target reads `false`, exactly as every reader saw before
    /// the field existed.
    pub unmanaged: bool,
}

/// Serialized in the same shape as a `VerifyResult`: `resourceType` is the
/// constant `"file"` and the target path is the `resourceId`.
///
/// Hand-written rather than derived because `resourceType` is not a field —
/// making it one would let a construction site set it to something other than
/// `"file"`, and the whole point is that a structured consumer can read a
/// drifted file and a failed verify check through one code path.
impl serde::Serialize for FileDriftResult {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("FileDriftResult", 6)?;
        state.serialize_field("resourceType", "file")?;
        state.serialize_field("resourceId", &self.target)?;
        state.serialize_field("matches", &self.matches)?;
        state.serialize_field("expected", &self.expected)?;
        state.serialize_field("actual", &self.actual)?;
        state.serialize_field("unmanaged", &self.unmanaged)?;
        state.end()
    }
}

/// One path a file action wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenFile {
    pub path: PathBuf,
    /// The hash the write returned for its bytes; `None` for a link, whose
    /// content is its source's.
    pub hash: Option<String>,
    /// Whether a secret reference was resolved into the bytes.
    pub holds_secret: bool,
    /// The hash of the content the write changed part of and kept the rest of.
    /// `None` when every byte came from the config, which can write them again.
    pub made_from: Option<String>,
}

impl WrittenFile {
    /// A file whose whole content came from the config.
    pub fn copied(path: &std::path::Path, hash: String) -> Self {
        Self {
            path: path.to_path_buf(),
            hash: Some(hash),
            holds_secret: false,
            made_from: None,
        }
    }

    /// A file where cfgd changed part of `before`, its content until then: a
    /// patch, a line in an rc file, a block of its own. An empty `before` leaves
    /// nothing to keep.
    pub fn edited(path: &std::path::Path, before: impl AsRef<[u8]>, hash: String) -> Self {
        let before = before.as_ref();
        Self {
            made_from: (!before.is_empty()).then(|| crate::sha256_hex(before)),
            ..Self::copied(path, hash)
        }
    }

    pub fn linked(path: &std::path::Path) -> Self {
        Self {
            path: path.to_path_buf(),
            hash: None,
            holds_secret: false,
            made_from: None,
        }
    }
}

pub trait FileManager: Send + Sync {
    fn scan_source(&self, layers: &[FileLayer]) -> Result<FileTree>;
    fn scan_target(&self, paths: &[PathBuf]) -> Result<FileTree>;
    fn diff(&self, source: &FileTree, target: &FileTree) -> Result<Vec<FileDiff>>;
    /// Carry out `actions`, returning every file and link they wrote.
    fn apply(&self, actions: &[FileAction], printer: &Printer) -> Result<Vec<WrittenFile>>;

    /// Content-aware drift check for a single source/target pair.
    ///
    /// Renders the source (tera template when applicable, otherwise read as-is)
    /// and byte-compares it to the on-disk target, returning a
    /// [`FileDriftResult`]. A missing source or missing target yields a
    /// non-matching result (`matches: false`) rather than an error, so a single
    /// unresolvable entry cannot mask drift elsewhere.
    ///
    /// `strategy` is the file's per-entry deployment strategy override (`None`
    /// defers to whatever default the implementor resolves) — required so a
    /// directory-shaped source/target pair is judged the right way: link
    /// identity for Symlink/Hardlink, a recursive content comparison for
    /// Copy/Template. Without it, a directory deployed by `strategy: copy`
    /// (the usual Windows choice when Developer Mode is off) has no symlink and
    /// no shared inode to find, so a caller that always checked link identity
    /// reported it permanently drifted on a machine that had just converged.
    fn content_drift(
        &self,
        source: &Path,
        target: &Path,
        origin: Option<&str>,
        strategy: Option<crate::config::FileStrategy>,
    ) -> Result<FileDriftResult>;

    /// What each LINK-DEPLOYED managed entry currently holds.
    ///
    /// One row per `spec.files.managed` entry the profile deploys by
    /// Symlink/Hardlink whose target is converged (the link really names the
    /// managed source). Convergence for those
    /// two strategies is link IDENTITY, so an edit made through the link is not
    /// drift and plans no action — which is exactly the case that leaves cfgd's
    /// recorded content hash describing bytes the deployed file no longer holds.
    ///
    /// The hash is taken over the SOURCE bytes because for a link the deployed
    /// file IS the source file; a Copy/Template entry is not reported here, its
    /// target being a separate copy whose divergence from the source is real
    /// drift the plan already carries.
    fn link_deployed_content_hashes(
        &self,
        profile: &crate::config::MergedProfile,
    ) -> Result<Vec<LinkDeployedRow>>;

    /// Each file the last plan made here left alone because it holds the content
    /// it is declared with. A template with a secret in it is never one: what is
    /// on disk differs from its source, so every apply writes it. A patch over
    /// what such a template wrote is.
    fn found_as_declared(&self) -> Vec<FoundFile>;
}

/// A file a plan found holding the content it is declared with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundFile {
    pub path: PathBuf,
    /// The hash of that content.
    pub hash: String,
    /// Whether any profile or source layer writes a secret to the file, one a
    /// later layer overrides included: a patch keeps what an earlier apply wrote.
    pub holds_secret: bool,
    /// Whether the file is patched, so that `hash` covers what its user keeps in
    /// it as well.
    pub patched: bool,
}

/// One converged link entry as the recorded-hash refresh sees it: the
/// `~`-expanded target its `managed_resources` row is keyed on, the digest of
/// what the link deploys ([`crate::reconciler::link_deployed_digest`]), and
/// the per-file `<path>:<sha256>` breakdown behind that digest — one entry
/// for a file, one per regular file for a directory link — which is what
/// lets the refresh count the files that MOVED rather than the files the
/// row covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkDeployedRow {
    pub target: PathBuf,
    pub hash: String,
    pub file_hashes: Vec<String>,
}

// --- PackageAction ---

#[derive(Debug, Serialize, Deserialize)]
pub enum PackageAction {
    Install {
        manager: String,
        packages: Vec<String>,
        origin: String,
    },
    Uninstall {
        manager: String,
        packages: Vec<String>,
        origin: String,
    },
    Skip {
        manager: String,
        reason: String,
        origin: String,
    },
}

/// A tracked package whose custom/scripted manager has left the config. Carries
/// the manager and package names plus the uninstall command persisted at install
/// time (`None` for rows tracked before the persisted-uninstall column existed),
/// so the GC pass can run the script and prune the row — or warn when there is no
/// script to run. Crosses the `DaemonHooks` boundary, so it lives here alongside
/// [`PackageAction`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrphanedPackage {
    pub manager: String,
    pub package: String,
    pub uninstall_cmd: Option<String>,
}

// --- SecretBackend trait ---

pub trait SecretBackend: Send + Sync {
    fn name(&self) -> &str;
    fn is_available(&self) -> bool;
    /// The binary this backend shells out to, for the same reason
    /// [`SystemConfigurator::required_tool`] names one: a declared secret whose
    /// backend is merely uninstalled is work this run can still do, once
    /// `Bootstrap` has installed the tool.
    fn required_tool(&self) -> Option<&'static str> {
        None
    }
    fn encrypt_file(&self, path: &Path) -> Result<()>;
    fn decrypt_file(&self, path: &Path) -> Result<SecretString>;
    fn edit_file(&self, path: &Path) -> Result<()>;
    /// The refusal every operation meets because the key this backend reads
    /// lives under a home directory that does not resolve, or `None` when the
    /// key has a location.
    fn home_refusal(&self) -> Option<crate::errors::ConfigError> {
        None
    }
}

// --- SecretProvider trait ---

pub trait SecretProvider: Send + Sync {
    fn name(&self) -> &str;
    fn is_available(&self) -> bool;
    /// The binary this provider shells out to; see
    /// [`SecretBackend::required_tool`].
    fn required_tool(&self) -> Option<&'static str> {
        None
    }
    fn resolve(&self, reference: &str) -> Result<SecretString>;
}

// --- SecretAction ---

#[derive(Debug, Serialize, Deserialize)]
pub enum SecretAction {
    Decrypt {
        #[serde(serialize_with = "crate::serialize_fs_path")]
        source: PathBuf,
        #[serde(serialize_with = "crate::serialize_fs_path")]
        target: PathBuf,
        backend: String,
        origin: String,
    },
    Resolve {
        provider: String,
        reference: String,
        #[serde(serialize_with = "crate::serialize_fs_path")]
        target: PathBuf,
        /// `spec.secrets[].template`: rendered around the resolved value
        /// before it is written (see [`render_secret_template`]).
        template: Option<String>,
        origin: String,
    },
    /// Resolve a secret and inject its value as environment variables into the
    /// managed shell env file (`~/.cfgd.env`, `~/.cfgd-env.ps1`, fish conf.d).
    ResolveEnv {
        provider: String,
        reference: String,
        envs: Vec<String>,
        /// `spec.secrets[].template`: rendered around the resolved value
        /// before it is exported (see [`render_secret_template`]).
        template: Option<String>,
        origin: String,
    },
    Skip {
        source: String,
        reason: String,
        origin: String,
    },
}

// --- ProviderRegistry ---

pub struct ProviderRegistry {
    /// Private because registering a provider has to retire the availability
    /// sweep taken before it — see [`ProviderRegistry::add_package_manager`].
    /// Read through [`ProviderRegistry::package_managers`].
    package_managers: Vec<Box<dyn PackageManager>>,
    system_configurators: Vec<Box<dyn SystemConfigurator>>,
    pub file_manager: Option<Box<dyn FileManager>>,
    pub secret_backend: Option<Box<dyn SecretBackend>>,
    pub secret_providers: Vec<Box<dyn SecretProvider>>,
    pub default_file_strategy: crate::config::FileStrategy,
    /// Which registered providers answered `is_available()` yes, and what that
    /// answer was keyed to. See [`AvailabilityMemo`].
    available_managers: std::sync::Mutex<Option<AvailabilityMemo>>,
    available_configurators: std::sync::Mutex<Option<AvailabilityMemo>>,
}

/// One availability sweep's result, plus everything that can invalidate it.
///
/// `is_available()` is a `PATH` probe for nearly every provider, and the sweep
/// runs it over the whole registry — per system action, twice inside
/// `plan_system`, three times per compliance snapshot, once per daemon tick.
/// The result is reusable exactly as long as no install has happened since —
/// the shared [`crate::command_resolution_generation`] — and no longer than
/// [`AVAILABILITY_MEMO_TTL`]. Registration is the other thing that would
/// invalidate it, and cannot be observed here: the provider vectors are private
/// and every mutator clears the memo outright, so a sweep never has to be judged
/// against a registry that has changed shape under it.
struct AvailabilityMemo {
    generation: u64,
    computed: std::time::Instant,
    available: Vec<usize>,
}

/// How long a sweep stands before the registry is probed again.
///
/// The generation counter covers every install, uninstall, provision and
/// lifecycle script cfgd performs itself, and for a registry that dies with its
/// run that is the whole space of events. It is NOT the whole space for a
/// registry a DAEMON holds across ticks: nothing the daemon does moves the
/// generation while it is merely watching, so a manager a human installed in
/// another terminal would be answered around for as long as the daemon lives.
/// Thirty seconds, matching [`crate::command_path`]'s memo, the installed
/// enumeration memo and the available-version memo, for the same reason — see
/// the 30-second convention in `shared-utils.md`.
const AVAILABILITY_MEMO_TTL: std::time::Duration = std::time::Duration::from_secs(30);

/// Millisecond override of [`AVAILABILITY_MEMO_TTL`], or [`u64::MAX`] for "no
/// override", so a test never depends on wall time.
#[cfg(any(test, feature = "test-helpers"))]
static AVAILABILITY_MEMO_TTL_OVERRIDE: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(u64::MAX);

/// How long a sweep stands, honouring the test override.
fn availability_memo_ttl() -> std::time::Duration {
    #[cfg(any(test, feature = "test-helpers"))]
    {
        let millis = AVAILABILITY_MEMO_TTL_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed);
        if millis != u64::MAX {
            return std::time::Duration::from_millis(millis);
        }
    }
    AVAILABILITY_MEMO_TTL
}

/// Pin the availability memo's ceiling, or hand back the default with `None`.
/// Returns what was pinned before, so a guard can put it back.
///
/// Reach for it through `test_helpers::AvailabilityMemoTtlGuard`, never directly.
#[cfg(any(test, feature = "test-helpers"))]
pub(crate) fn set_availability_memo_ttl_override(millis: Option<u64>) -> Option<u64> {
    let prior = AVAILABILITY_MEMO_TTL_OVERRIDE.swap(
        millis.unwrap_or(u64::MAX),
        std::sync::atomic::Ordering::Relaxed,
    );
    (prior != u64::MAX).then_some(prior)
}

impl AvailabilityMemo {
    /// The indices, or `None` when the sweep behind them can no longer be
    /// trusted.
    fn indices(&self, generation: u64) -> Option<&[usize]> {
        (self.generation == generation && self.computed.elapsed() < availability_memo_ttl())
            .then_some(&self.available)
    }
}

/// Sweep `providers` for availability, or reuse `memo` when nothing that could
/// change the answer has happened since it was taken.
fn memoized_available<T: ?Sized>(
    providers: &[Box<T>],
    memo: &std::sync::Mutex<Option<AvailabilityMemo>>,
    is_available: impl Fn(&T) -> bool,
) -> Vec<usize> {
    let generation = crate::command_resolution_generation();
    // A poisoned lock still holds a usable sweep; and re-sweeping is always
    // correct, so neither arm here can be wrong about availability.
    if let Some(hit) = memo
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.indices(generation))
        .map(<[usize]>::to_vec)
    {
        return hit;
    }
    // The sweep runs with NO lock held: a provider's `is_available()` may probe
    // the filesystem or take the PATH read guard, and holding a lock another
    // thread wants across that is how a deadlock is built. Two threads racing
    // here duplicate one sweep and agree on its result, which costs a walk and
    // risks nothing.
    let available: Vec<usize> = providers
        .iter()
        .enumerate()
        .filter(|(_, p)| is_available(p.as_ref()))
        .map(|(i, _)| i)
        .collect();
    // Stamped with the generation read BEFORE the sweep, so a sweep the
    // generation outran is rejected by the next lookup rather than trusted.
    *memo.lock().unwrap_or_else(|e| e.into_inner()) = Some(AvailabilityMemo {
        generation,
        computed: std::time::Instant::now(),
        available: available.clone(),
    });
    available
}

impl ProviderRegistry {
    pub fn new() -> Self {
        Self {
            package_managers: Vec::new(),
            system_configurators: Vec::new(),
            file_manager: None,
            secret_backend: None,
            secret_providers: Vec::new(),
            default_file_strategy: crate::config::FileStrategy::Symlink,
            available_managers: std::sync::Mutex::new(None),
            available_configurators: std::sync::Mutex::new(None),
        }
    }

    /// Every registered package manager, available or not.
    pub fn package_managers(&self) -> &[Box<dyn PackageManager>] {
        &self.package_managers
    }

    /// Every registered package manager keyed by its registered name — the
    /// shape [`crate::modules::resolve_package`] and its siblings take.
    ///
    /// The ONE construction of that map. Four crates' worth of call sites built
    /// the same `name → &dyn` collect by hand, including two inside the daemon
    /// alone, and a copy that reached for [`crate::manager_family`] instead of
    /// the registered name would silently answer a `brew-cask` question with
    /// `brew`'s managers.
    pub fn manager_map(&self) -> std::collections::HashMap<String, &dyn PackageManager> {
        self.package_managers
            .iter()
            .map(|m| (m.name().to_string(), m.as_ref()))
            .collect()
    }

    /// Every registered system configurator, available or not.
    pub fn system_configurators(&self) -> &[Box<dyn SystemConfigurator>] {
        &self.system_configurators
    }

    /// Register one package manager, retiring the availability sweep taken
    /// before it.
    ///
    /// Registration is the one event besides an install that changes what a
    /// sweep should answer, and it is why the vector behind it is private: a
    /// caller that could push directly would leave a sweep standing that
    /// describes a registry it no longer matches.
    pub fn add_package_manager(&mut self, manager: Box<dyn PackageManager>) {
        self.package_managers.push(manager);
        self.clear_manager_availability();
    }

    /// Register several package managers, retiring the sweep once.
    pub fn extend_package_managers(
        &mut self,
        managers: impl IntoIterator<Item = Box<dyn PackageManager>>,
    ) {
        self.package_managers.extend(managers);
        self.clear_manager_availability();
    }

    /// Replace the registered package managers wholesale.
    pub fn set_package_managers(&mut self, managers: Vec<Box<dyn PackageManager>>) {
        self.package_managers = managers;
        self.clear_manager_availability();
    }

    /// Register one system configurator, retiring the availability sweep taken
    /// before it.
    pub fn add_system_configurator(&mut self, configurator: Box<dyn SystemConfigurator>) {
        self.system_configurators.push(configurator);
        self.clear_configurator_availability();
    }

    /// Register several system configurators, retiring the sweep once.
    pub fn extend_system_configurators(
        &mut self,
        configurators: impl IntoIterator<Item = Box<dyn SystemConfigurator>>,
    ) {
        self.system_configurators.extend(configurators);
        self.clear_configurator_availability();
    }

    fn clear_manager_availability(&mut self) {
        // `&mut self` is the whole synchronisation: no other reference to this
        // registry can exist, so the lock cannot be contended.
        *self
            .available_managers
            .get_mut()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn clear_configurator_availability(&mut self) {
        *self
            .available_configurators
            .get_mut()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn available_package_managers(&self) -> Vec<&dyn PackageManager> {
        memoized_available(&self.package_managers, &self.available_managers, |pm| {
            pm.is_available()
        })
        .into_iter()
        .filter_map(|i| self.package_managers.get(i).map(Box::as_ref))
        .collect()
    }

    pub fn available_system_configurators(&self) -> Vec<&dyn SystemConfigurator> {
        memoized_available(
            &self.system_configurators,
            &self.available_configurators,
            |sc| sc.is_available(),
        )
        .into_iter()
        .filter_map(|i| self.system_configurators.get(i).map(Box::as_ref))
        .collect()
    }

    /// The set of registered (config-present) package-manager names — used to
    /// detect orphaned tracked packages whose custom manager left the config.
    pub fn manager_names(&self) -> HashSet<String> {
        self.package_managers
            .iter()
            .map(|m| m.name().to_string())
            .collect()
    }

    /// Hand the active config directory to every system configurator so those
    /// that reference config-relative files (e.g. systemd `unitFile`) resolve
    /// them against the config dir rather than the process CWD.
    pub fn set_system_config_dir(&mut self, config_dir: &std::path::Path) {
        for sc in self.system_configurators.iter_mut() {
            sc.set_config_dir(config_dir);
        }
    }
}

impl Default for ProviderRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// The placeholder a `spec.secrets[].template` carries where the resolved
/// value goes. Distinct from the file-content `${secret:<ref>}` syntax, which
/// names a reference; this one stands for the value of the entry it is on.
pub const SECRET_TEMPLATE_PLACEHOLDER: &str = "${secret:value}";

/// Render `spec.secrets[].template` around a resolved value: every
/// [`SECRET_TEMPLATE_PLACEHOLDER`] in `template` is replaced by `value`.
/// Nothing else in the template is interpreted, so a `$HOME` or a `${other}`
/// in it reaches the target byte-for-byte.
pub fn render_secret_template(template: &str, value: &str) -> String {
    template.replace(SECRET_TEMPLATE_PLACEHOLDER, value)
}

/// Every `spec.secrets[].source` scheme cfgd accepts, paired with the provider
/// it selects. A provider may answer to more than one scheme: the long form
/// names the provider, the short form is the spelling its own CLI already uses
/// (`op://` is what `op read` takes, `bw://` mirrors it for Bitwarden), so a
/// reference copied out of 1Password's UI works unchanged. Schemes must stay
/// distinct from every real URI scheme cfgd reads elsewhere (`file://`,
/// `https://`, `ssh://`, `git://`).
pub const SECRET_REFERENCE_SCHEMES: &[(&str, &str)] = &[
    ("1password://", "1password"),
    ("op://", "1password"),
    ("bitwarden://", "bitwarden"),
    ("bw://", "bitwarden"),
    ("lastpass://", "lastpass"),
    ("lpass://", "lastpass"),
    ("lp://", "lastpass"),
    ("vault://", "vault"),
];

/// Parse a secret reference string to determine the provider.
/// Formats (see [`SECRET_REFERENCE_SCHEMES`]):
///   - `1password://Vault/Item/Field` or `op://Vault/Item/Field` → 1Password
///   - `bitwarden://folder/item` or `bw://folder/item` → Bitwarden
///   - `lastpass://folder/item/field`, `lpass://…` or `lp://…` → LastPass
///   - `vault://secret/path#field` → HashiCorp Vault
///
/// Returns (provider_name, reference_path).
pub fn parse_secret_reference(source: &str) -> Option<(&str, &str)> {
    SECRET_REFERENCE_SCHEMES
        .iter()
        .find_map(|(scheme, provider)| source.strip_prefix(scheme).map(|rest| (*provider, rest)))
}

/// Whether [`parse_secret_reference`] can answer with this provider.
pub(crate) fn is_secret_provider(name: &str) -> bool {
    SECRET_REFERENCE_SCHEMES
        .iter()
        .any(|(_, provider)| *provider == name)
}

/// Configurable mock for `PackageManager`. Available to all test modules within cfgd-core.
#[cfg(test)]
pub(crate) struct StubPackageManager {
    pub name: String,
    pub available: bool,
    pub installed: HashSet<String>,
    pub versions: std::collections::HashMap<String, String>,
    /// Versions the machine HOLDS, keyed by installed name — the answer to a
    /// different question than `versions`, which is what the manager OFFERS.
    /// Empty means the trait's default listing (every name at `"unknown"`),
    /// which no declared floor can clear.
    pub installed_versions: std::collections::HashMap<String, String>,
    pub bootstrap_capable: bool,
    /// The tools the stub's bootstrap plan shells out to. Empty by default, so
    /// a `bootstrappable()` stub describes a cascade every host can carry out.
    pub bootstrap_requires: Vec<String>,
    /// When Some, `installed_packages()` returns an Err carrying this message.
    /// Lets tests drive the "cannot query" arms in compliance + reconciler code.
    pub installed_error: Option<String>,
    /// When true, `package_identity` lowercases its entry, mimicking a
    /// case-insensitive manager (choco/scoop/winget) whose `installed_packages`
    /// reports a different letter case than the desired name. Lets tests guard
    /// the identity-routed comparison sites (verify, compliance, diff).
    pub fold_case: bool,
    /// How many times this stub was asked what it OFFERS. The observable behind
    /// every "asked once per (manager, package), and never on a read path"
    /// claim — a count, never a duration — and shared, so a stub already handed
    /// out as a `&dyn PackageManager` can still be read back for it.
    version_queries: Arc<std::sync::atomic::AtomicUsize>,
    /// How many times this stub was asked what it HOLDS, failing reads
    /// included. The observable behind "one enumeration per manager per run":
    /// `installed_for` memoizes successes only, so a caller retrying a failed
    /// read per package shows up here as a count, never a duration.
    enumerations: Arc<std::sync::atomic::AtomicUsize>,
    /// Whether `version_meets_minimum_checked` fails instead of answering —
    /// the FreeBSD `pkg version -t` shape, whose comparator genuinely shells
    /// out and can fail to spawn.
    comparisons_fail: bool,
    /// Whether `upgrade_verb()` answers `None` — a manager that cannot raise
    /// a package in place at all (`brew-tap`, a scripted installer). `false`
    /// by default: every manager that lists versions carries a raise verb,
    /// distinct or its own install.
    no_upgrade_verb: bool,
}

#[cfg(test)]
impl StubPackageManager {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            available: true,
            installed: HashSet::new(),
            versions: std::collections::HashMap::new(),
            installed_versions: std::collections::HashMap::new(),
            bootstrap_capable: false,
            bootstrap_requires: Vec::new(),
            installed_error: None,
            fold_case: false,
            version_queries: Arc::default(),
            enumerations: Arc::default(),
            comparisons_fail: false,
            no_upgrade_verb: false,
        }
    }

    /// The `pkg version -t` shape: the version comparator fails to spawn
    /// rather than answering, so a caller judging a floor gets a check error
    /// instead of a `bool`.
    pub fn failing_version_comparisons(mut self) -> Self {
        self.comparisons_fail = true;
        self
    }

    /// A manager that cannot raise an already-held package in place at all —
    /// `upgrade_verb()` answers `None`, so a below-floor package becomes a
    /// check error rather than a planned raise.
    pub fn without_upgrade_verb(mut self) -> Self {
        self.no_upgrade_verb = true;
        self
    }

    /// The shared counter of this stub's version queries, taken BEFORE the stub
    /// is handed to a resolver.
    pub fn version_query_counter(&self) -> Arc<std::sync::atomic::AtomicUsize> {
        Arc::clone(&self.version_queries)
    }

    /// The shared counter of this stub's enumerations, taken BEFORE the stub
    /// is handed to a resolver. Failed reads count too — they are the ones a
    /// caller can accidentally retry per package, since only successes memoize.
    pub fn enumeration_counter(&self) -> Arc<std::sync::atomic::AtomicUsize> {
        Arc::clone(&self.enumerations)
    }

    /// Mark this stub as a case-insensitive manager so `package_identity`
    /// lowercases desired names before comparison.
    pub fn case_folding(mut self) -> Self {
        self.fold_case = true;
        self
    }

    pub fn unavailable(mut self) -> Self {
        self.available = false;
        self
    }

    pub fn bootstrappable(mut self) -> Self {
        self.bootstrap_capable = true;
        self
    }

    /// Name the tools this stub's cascade shells out to, for a test about
    /// feasibility. A bare `bootstrappable()` stub names none, so it is
    /// workable on every host.
    pub fn requiring_tools(mut self, tools: &[&str]) -> Self {
        self.bootstrap_capable = true;
        self.bootstrap_requires = tools.iter().map(|t| (*t).to_string()).collect();
        self
    }

    pub fn with_installed(mut self, pkgs: &[&str]) -> Self {
        for p in pkgs {
            self.installed.insert((*p).to_string());
        }
        self
    }

    /// Report a package as installed AT a version, so a `minVersion` floor has
    /// something to be judged against.
    pub fn with_installed_at(mut self, pkg: &str, ver: &str) -> Self {
        self.installed.insert(pkg.to_string());
        self.installed_versions
            .insert(pkg.to_string(), ver.to_string());
        self
    }

    pub fn with_installed_error(mut self, message: &str) -> Self {
        self.installed_error = Some(message.to_string());
        self
    }

    pub fn with_package(mut self, pkg: &str, ver: &str) -> Self {
        self.versions.insert(pkg.to_string(), ver.to_string());
        self
    }
}

#[cfg(test)]
impl PackageManager for StubPackageManager {
    fn name(&self) -> &str {
        &self.name
    }
    fn is_available(&self) -> bool {
        self.available
    }
    fn bootstrap_plan_given(&self, _delivered: &dyn Fn(&str) -> bool) -> Option<BootstrapPlan> {
        self.bootstrap_capable
            .then(|| BootstrapPlan::new("stub").requiring(self.bootstrap_requires.clone()))
    }
    fn bootstrap(&self, _cx: &PackageContext<'_>) -> Result<()> {
        Ok(())
    }
    fn installed_packages(&self, _cx: &PackageContext<'_>) -> Result<HashSet<String>> {
        self.enumerations
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some(ref msg) = self.installed_error {
            return Err(crate::errors::CfgdError::Io(std::io::Error::other(
                msg.clone(),
            )));
        }
        Ok(self.installed.clone())
    }
    fn installed_packages_with_versions(
        &self,
        cx: &PackageContext<'_>,
    ) -> Result<Vec<PackageInfo>> {
        Ok(self
            .installed_packages(cx)?
            .into_iter()
            .map(|name| PackageInfo {
                version: self
                    .installed_versions
                    .get(&name)
                    .cloned()
                    .unwrap_or_else(|| UNKNOWN_PACKAGE_VERSION.into()),
                name,
            })
            .collect())
    }
    fn install(&self, _packages: &[String], _cx: &PackageContext<'_>) -> Result<()> {
        Ok(())
    }
    fn uninstall(&self, _packages: &[String], _cx: &PackageContext<'_>) -> Result<()> {
        Ok(())
    }
    fn available_version(&self, package: &str) -> Result<Option<String>> {
        self.version_queries
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(self.versions.get(package).cloned())
    }
    fn package_identity(&self, entry: &str) -> String {
        if self.fold_case {
            entry.to_ascii_lowercase()
        } else {
            entry.to_string()
        }
    }
    fn version_meets_minimum_checked(
        &self,
        available: &str,
        min_version: &str,
    ) -> std::result::Result<bool, String> {
        if self.comparisons_fail {
            return Err("stub comparator failed to spawn".to_string());
        }
        Ok(self.version_meets_minimum(available, min_version))
    }
    fn upgrade_verb(&self) -> Option<&'static str> {
        (!self.no_upgrade_verb).then_some("upgrade")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // The trait layer must not depend on the store, but its own tests need a
    // real implementation to hand `PackageContext`; the import is test-only.
    use crate::state::StateStore;

    /// A tool name no host has on `PATH` and no system manager installs under
    /// that name, so the blocked-cascade arm is exercised on every platform.
    const ABSENT_TOOL: &str = "cfgd-absent-prerequisite-tool";

    fn test_cx<'a>(printer: &'a Printer, state: &'a StateStore) -> PackageContext<'a> {
        PackageContext::new(printer, state)
    }

    /// A manager that counts how often it is asked whether it is available and
    /// reads the answer from a flag the test owns — the shape of a manager a
    /// bootstrap puts on the machine while the run is still going.
    struct CountingManager {
        mgr_name: String,
        available: std::sync::Arc<std::sync::atomic::AtomicBool>,
        asked: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl CountingManager {
        fn new(
            name: &str,
            available: &std::sync::Arc<std::sync::atomic::AtomicBool>,
        ) -> (Self, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
            let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            (
                Self {
                    mgr_name: name.to_string(),
                    available: std::sync::Arc::clone(available),
                    asked: std::sync::Arc::clone(&asked),
                },
                asked,
            )
        }
    }

    impl PackageManager for CountingManager {
        fn name(&self) -> &str {
            &self.mgr_name
        }
        fn upgrade_verb(&self) -> Option<&'static str> {
            Some("upgrade")
        }
        fn is_available(&self) -> bool {
            self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.available.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn bootstrap_plan_given(&self, _delivered: &dyn Fn(&str) -> bool) -> Option<BootstrapPlan> {
            None
        }
        fn bootstrap(&self, _cx: &PackageContext<'_>) -> Result<()> {
            Ok(())
        }
        fn installed_packages(&self, _cx: &PackageContext<'_>) -> Result<HashSet<String>> {
            Ok(HashSet::new())
        }
        fn install(&self, _packages: &[String], _cx: &PackageContext<'_>) -> Result<()> {
            Ok(())
        }
        fn uninstall(&self, _packages: &[String], _cx: &PackageContext<'_>) -> Result<()> {
            Ok(())
        }
        fn available_version(&self, _package: &str) -> Result<Option<String>> {
            Ok(None)
        }
    }

    fn asked_count(counter: &std::sync::atomic::AtomicUsize) -> usize {
        counter.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// A manager that counts how often it was asked to enumerate.
    struct EnumeratingManager {
        mgr_name: String,
        installed: HashSet<String>,
        enumerations: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl EnumeratingManager {
        fn new(name: &str, installed: &[&str]) -> Self {
            Self {
                mgr_name: name.to_string(),
                installed: installed.iter().map(|p| (*p).to_string()).collect(),
                enumerations: std::sync::Arc::default(),
            }
        }

        fn counter(&self) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
            std::sync::Arc::clone(&self.enumerations)
        }
    }

    impl PackageManager for EnumeratingManager {
        fn name(&self) -> &str {
            &self.mgr_name
        }
        fn upgrade_verb(&self) -> Option<&'static str> {
            Some("upgrade")
        }
        fn is_available(&self) -> bool {
            true
        }
        fn bootstrap_plan_given(&self, _delivered: &dyn Fn(&str) -> bool) -> Option<BootstrapPlan> {
            None
        }
        fn bootstrap(&self, _cx: &PackageContext<'_>) -> Result<()> {
            Ok(())
        }
        fn installed_packages(&self, _cx: &PackageContext<'_>) -> Result<HashSet<String>> {
            self.enumerations
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(self.installed.clone())
        }
        fn install(&self, _packages: &[String], _cx: &PackageContext<'_>) -> Result<()> {
            Ok(())
        }
        fn uninstall(&self, _packages: &[String], _cx: &PackageContext<'_>) -> Result<()> {
            Ok(())
        }
        fn available_version(&self, _package: &str) -> Result<Option<String>> {
            Ok(None)
        }
    }

    #[test]
    #[serial_test::serial(enumeration_memo)]
    fn installed_for_asks_one_manager_once_however_many_packages_are_checked() {
        // A memo-hit count is only measurable while the resolution generation
        // holds still — any test in this binary that installs something retires
        // every entry, and the second read would legitimately re-enumerate. The
        // age ceiling is the memo's other bound, and pinning it is what keeps
        // the claim about the mechanism rather than about how long five
        // adjacent statements took.
        let _ttl = crate::test_helpers::EnumerationMemoTtlGuard::never_expires();
        let asked = crate::test_helpers::measured_in_a_stable_generation(|| {
            let (printer, _cap) = Printer::for_test();
            let state = StateStore::open_in_memory().expect("store");
            let cx = test_cx(&printer, &state);
            let mgr = EnumeratingManager::new("apt", &["ripgrep", "fd", "bat"]);
            let counter = mgr.counter();

            for name in ["ripgrep", "fd", "bat", "jq", "curl"] {
                let installed = cx.installed_for(&mgr).expect("enumeration");
                assert_eq!(installed.contains(name), mgr.installed.contains(name));
            }

            asked_count(&counter)
        });

        assert_eq!(asked, 1, "five package questions must cost one enumeration");
    }

    #[test]
    #[serial_test::serial(enumeration_memo)]
    fn a_lent_memo_survives_the_context_that_borrowed_it() {
        // The MCP server answers one tool call per context but lives for the
        // whole session. Lending it the memo is what stops every call from
        // re-enumerating every manager.
        let _ttl = crate::test_helpers::EnumerationMemoTtlGuard::never_expires();
        let (shared_asked, owned_asked) =
            crate::test_helpers::measured_in_a_stable_generation(|| {
                let (printer, _cap) = Printer::for_test();
                let state = StateStore::open_in_memory().expect("store");
                let mgr = EnumeratingManager::new("apt", &["ripgrep"]);
                let counter = mgr.counter();

                let enumerations = InstalledEnumerations::default();
                for _ in 0..3 {
                    let cx =
                        PackageContext::with_shared_enumerations(&printer, &state, &enumerations);
                    assert!(
                        cx.installed_for(&mgr)
                            .expect("enumeration")
                            .contains("ripgrep")
                    );
                }
                let shared = asked_count(&counter);

                // The control: a context that owns its memo takes the answer
                // with it, so the same three calls cost three enumerations.
                let owned_mgr = EnumeratingManager::new("apt", &["ripgrep"]);
                let owned_counter = owned_mgr.counter();
                for _ in 0..3 {
                    let cx = test_cx(&printer, &state);
                    assert!(
                        cx.installed_for(&owned_mgr)
                            .expect("enumeration")
                            .contains("ripgrep")
                    );
                }

                (shared, asked_count(&owned_counter))
            });

        assert_eq!(
            shared_asked, 1,
            "three lent contexts must cost one enumeration"
        );
        assert_eq!(owned_asked, 3);
    }

    #[test]
    #[serial_test::serial(enumeration_memo)]
    fn a_lent_memo_is_retired_once_it_is_older_than_the_ceiling() {
        // Nothing an MCP tool call does bumps the resolution generation — none
        // of them installs anything — so the age ceiling is the ONLY thing
        // standing between a session-long holder and an inventory taken at the
        // first call. Pinned to zero, every entry is expired the moment it is
        // stored.
        let _ttl = crate::test_helpers::EnumerationMemoTtlGuard::always_expired();
        let (printer, _cap) = Printer::for_test();
        let state = StateStore::open_in_memory().expect("store");
        let mgr = EnumeratingManager::new("apt", &["ripgrep"]);
        let counter = mgr.counter();

        let enumerations = InstalledEnumerations::default();
        for _ in 0..3 {
            let cx = PackageContext::with_shared_enumerations(&printer, &state, &enumerations);
            assert!(
                cx.installed_for(&mgr)
                    .expect("enumeration")
                    .contains("ripgrep")
            );
        }

        assert_eq!(
            asked_count(&counter),
            3,
            "an aged-out enumeration must be asked again"
        );
    }

    #[test]
    #[serial_test::serial(enumeration_memo)]
    fn installed_for_keeps_one_managers_answer_out_of_anothers() {
        let _ttl = crate::test_helpers::EnumerationMemoTtlGuard::never_expires();
        let (apt_asked, npm_asked) = crate::test_helpers::measured_in_a_stable_generation(|| {
            let (printer, _cap) = Printer::for_test();
            let state = StateStore::open_in_memory().expect("store");
            let cx = test_cx(&printer, &state);
            let apt = EnumeratingManager::new("apt", &["ripgrep"]);
            let npm = EnumeratingManager::new("npm", &["typescript"]);
            let (apt_count, npm_count) = (apt.counter(), npm.counter());

            assert!(cx.installed_for(&apt).expect("apt").contains("ripgrep"));
            assert!(!cx.installed_for(&npm).expect("npm").contains("ripgrep"));
            assert!(cx.installed_for(&npm).expect("npm").contains("typescript"));

            (asked_count(&apt_count), asked_count(&npm_count))
        });

        assert_eq!(apt_asked, 1);
        assert_eq!(npm_asked, 1);
    }

    #[test]
    #[serial_test::serial(enumeration_memo)]
    fn installed_for_re_enumerates_once_a_run_changes_what_is_installed() {
        let (printer, _cap) = Printer::for_test();
        let state = StateStore::open_in_memory().expect("store");
        // Only the memo-HIT half is measured in a stable generation: anything
        // else in this binary that installs something retires the entry between
        // the two reads, and the second would legitimately re-enumerate. The
        // invalidation half below cannot be measured that way — it moves the
        // generation itself — and does not need to be: two calls cost at most
        // two enumerations however many foreign bumps land between them.
        let _ttl = crate::test_helpers::EnumerationMemoTtlGuard::never_expires();
        let (cx, mgr, counter, asked) =
            crate::test_helpers::measured_in_a_stable_generation(|| {
                // Built inside, so a retry measures a context and a counter no
                // abandoned attempt already warmed.
                let cx = test_cx(&printer, &state);
                let mgr = EnumeratingManager::new("apt", &["ripgrep"]);
                let counter = mgr.counter();

                cx.installed_for(&mgr).expect("first");
                cx.installed_for(&mgr).expect("memoized");
                let asked = asked_count(&counter);
                (cx, mgr, counter, asked)
            });
        assert_eq!(asked, 1);

        // What an install through the exec path does, and the only thing it has
        // to do for a later read to see the machine as it now is.
        crate::invalidate_command_resolution();

        cx.installed_for(&mgr).expect("after the install");
        assert_eq!(
            asked_count(&counter),
            2,
            "an install must retire the observation that predates it"
        );
    }

    #[test]
    fn a_fresh_context_never_inherits_another_contexts_observation() {
        let (printer, _cap) = Printer::for_test();
        let state = StateStore::open_in_memory().expect("store");
        let mgr = EnumeratingManager::new("apt", &["ripgrep"]);
        let counter = mgr.counter();

        test_cx(&printer, &state)
            .installed_for(&mgr)
            .expect("first context");
        test_cx(&printer, &state)
            .installed_for(&mgr)
            .expect("second context");

        assert_eq!(asked_count(&counter), 2);
    }

    #[test]
    fn an_enumeration_error_is_not_memoized() {
        let (printer, _cap) = Printer::for_test();
        let state = StateStore::open_in_memory().expect("store");
        let cx = test_cx(&printer, &state);
        let mut mgr = StubPackageManager::new("apt");
        mgr.installed_error = Some("database locked".to_string());

        assert!(cx.installed_for(&mgr).is_err());
        mgr.installed_error = None;
        mgr.installed.insert("ripgrep".to_string());

        assert!(
            cx.installed_for(&mgr)
                .expect("the retry must reach the manager")
                .contains("ripgrep"),
            "a manager that could not be queried must be asked again, not remembered as empty"
        );
    }

    /// The sweep is `is_available()` over every registered provider, and it runs
    /// per system action, twice inside `plan_system` and once per daemon tick —
    /// so repeating the question costs one sweep, not one per asking.
    #[test]
    #[serial_test::serial]
    fn repeated_availability_sweeps_ask_each_manager_once() {
        // The claim is that a memoized sweep STANDS, so the ceiling is pinned
        // out of reach rather than left to be a statement about how long five
        // adjacent calls took on a loaded runner.
        let _ttl = crate::test_helpers::AvailabilityMemoTtlGuard::never_expires();
        // Re-runnable: a retry builds its own registry, so the sweep it counts
        // is its own.
        let (here_asked, gone_asked) = crate::test_helpers::measured_in_a_stable_generation(|| {
            let present = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            let absent = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (here, here_asked) = CountingManager::new("here", &present);
            let (gone, gone_asked) = CountingManager::new("gone", &absent);
            let mut registry = ProviderRegistry::new();
            registry.add_package_manager(Box::new(here));
            registry.add_package_manager(Box::new(gone));

            for _ in 0..5 {
                let available = registry.available_package_managers();
                assert_eq!(available.len(), 1);
                assert_eq!(available[0].name(), "here");
            }
            (asked_count(&here_asked), asked_count(&gone_asked))
        });

        assert_eq!(here_asked, 1);
        assert_eq!(gone_asked, 1);
    }

    /// A manager that becomes available mid-run must appear in the very next
    /// sweep — that is what the bootstrap's invalidation buys, and the reason
    /// the dispatcher keeps ASKING the registry rather than snapshotting it.
    #[test]
    #[serial_test::serial]
    fn a_bootstrap_invalidation_lets_a_new_manager_into_the_sweep() {
        // Half of this test's claim is that the sweep stands until something
        // reports itself, so the age ceiling is pinned out of the way.
        let _ttl = crate::test_helpers::AvailabilityMemoTtlGuard::never_expires();
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (pending, asked) = CountingManager::new("pending", &flag);
        let mut registry = ProviderRegistry::new();
        registry.add_package_manager(Box::new(pending));

        // Everything before the invalidation is a memo-hit claim, so it is
        // measured inside one generation. The flag is raised inside it: a
        // manager becomes available while the run holds a sweep taken before.
        let (while_memoized, asked_again) =
            crate::test_helpers::measured_in_a_stable_generation(|| {
                flag.store(false, std::sync::atomic::Ordering::SeqCst);
                assert!(registry.available_package_managers().is_empty());
                let after_first = asked_count(&asked);
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
                (
                    registry.available_package_managers().len(),
                    asked_count(&asked) - after_first,
                )
            });
        assert_eq!(
            while_memoized, 0,
            "the memoized sweep stands until an install reports itself"
        );
        assert_eq!(asked_again, 0, "and it is not re-swept to say so");

        crate::invalidate_command_resolution();

        let available = registry.available_package_managers();
        assert_eq!(available.len(), 1);
        assert_eq!(available[0].name(), "pending");
    }

    /// The generation covers every install cfgd performs; the ceiling covers the
    /// one it cannot see. It exists for the holder that outlives a run — the
    /// daemon keeps ONE registry across ticks now — where a generation-only memo
    /// would answer "not installed" for the rest of the process's life about a
    /// manager a human installed by hand thirty seconds after startup.
    #[test]
    #[serial_test::serial]
    fn a_sweep_older_than_the_ceiling_is_taken_again() {
        // The half inside the ceiling is a memo-hit claim, so it is measured in
        // a generation nothing else moved — a foreign invalidation re-sweeps the
        // registry and reports the manager the pin says is still hidden. Its
        // subject is built inside for the same reason: a retry must count its
        // own sweeps.
        let (registry, asked, while_memoized, swept) =
            crate::test_helpers::measured_in_a_stable_generation(|| {
                let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let (pending, asked) = CountingManager::new("pending", &flag);
                let mut registry = ProviderRegistry::new();
                registry.add_package_manager(Box::new(pending));

                let _ttl = crate::test_helpers::AvailabilityMemoTtlGuard::never_expires();
                assert!(registry.available_package_managers().is_empty());
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
                let while_memoized = registry.available_package_managers().len();
                let swept = asked_count(&asked);
                (registry, asked, while_memoized, swept)
            });
        assert_eq!(while_memoized, 0, "inside the ceiling the sweep stands");
        assert_eq!(swept, 1);

        let _ttl = crate::test_helpers::AvailabilityMemoTtlGuard::always_expired();
        let available = registry.available_package_managers();
        assert_eq!(
            available.len(),
            1,
            "past the ceiling the machine is re-asked"
        );
        assert_eq!(asked_count(&asked), 2);
    }

    /// Registration is the second thing that retires a sweep: the CLI builds a
    /// registry in stages and adds custom managers after a plan has already
    /// asked what is available, so a memo the mutators did not clear would
    /// answer the later sweep with indices taken over a shorter registry.
    #[test]
    #[serial_test::serial]
    fn a_provider_registered_after_the_first_sweep_is_swept_too() {
        let present = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let (first, _) = CountingManager::new("first", &present);
        let mut registry = ProviderRegistry::new();
        registry.add_package_manager(Box::new(first));
        assert_eq!(registry.available_package_managers().len(), 1);

        let (second, _) = CountingManager::new("second", &present);
        registry.add_package_manager(Box::new(second));

        let available = registry.available_package_managers();
        assert_eq!(available.len(), 2);
        assert_eq!(available[1].name(), "second");
    }

    /// Every other way into the registry retires its sweep too — the reason the
    /// vectors are private is that one that did not would answer for providers
    /// it never asked.
    #[test]
    #[serial_test::serial]
    fn every_registration_path_retires_the_sweep() {
        let present = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let mut registry = ProviderRegistry::new();
        assert!(registry.available_package_managers().is_empty());
        assert!(registry.available_system_configurators().is_empty());

        let (batched, _) = CountingManager::new("batched", &present);
        registry.extend_package_managers([Box::new(batched) as Box<dyn PackageManager>]);
        assert_eq!(registry.available_package_managers().len(), 1);

        let (replacement, _) = CountingManager::new("replacement", &present);
        registry.set_package_managers(vec![Box::new(replacement)]);
        let available = registry.available_package_managers();
        assert_eq!(available.len(), 1);
        assert_eq!(available[0].name(), "replacement");

        registry.add_system_configurator(Box::new(StubConfigurator {
            name: "late".to_string(),
            available: true,
        }));
        assert_eq!(registry.available_system_configurators().len(), 1);
    }

    /// The configurator sweep is the same memo over the other vector; a system
    /// action asks it once per action.
    #[test]
    #[serial_test::serial]
    fn repeated_configurator_sweeps_ask_each_configurator_once() {
        struct CountingConfigurator {
            asked: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        }
        impl SystemConfigurator for CountingConfigurator {
            fn name(&self) -> &str {
                "counting"
            }
            fn is_available(&self) -> bool {
                self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                true
            }
            fn current_state(&self) -> Result<serde_yaml::Value> {
                Ok(serde_yaml::Value::Null)
            }
            fn diff(&self, _desired: &serde_yaml::Value) -> Result<Vec<SystemDrift>> {
                Ok(Vec::new())
            }
            fn apply(&self, _desired: &serde_yaml::Value, _cx: &SystemContext<'_>) -> Result<()> {
                Ok(())
            }
        }

        let swept = crate::test_helpers::measured_in_a_stable_generation(|| {
            let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let mut registry = ProviderRegistry::new();
            registry.add_system_configurator(Box::new(CountingConfigurator {
                asked: std::sync::Arc::clone(&asked),
            }));

            for _ in 0..4 {
                assert_eq!(registry.available_system_configurators().len(), 1);
            }
            asked_count(&asked)
        });
        assert_eq!(swept, 1);
    }

    #[test]
    fn registry_filters_available_managers() {
        let mut registry = ProviderRegistry::new();
        registry.add_package_manager(Box::new(StubPackageManager::new("mock")));
        registry.add_package_manager(Box::new(StubPackageManager::new("mock2").unavailable()));

        let available = registry.available_package_managers();
        assert_eq!(available.len(), 1);
        assert_eq!(available[0].name(), "mock");
    }

    #[test]
    fn empty_registry() {
        let registry = ProviderRegistry::new();
        assert!(registry.available_package_managers().is_empty());
        assert!(registry.available_system_configurators().is_empty());
        assert!(registry.file_manager.is_none());
        assert!(registry.secret_backend.is_none());
    }

    #[test]
    fn test_default_installed_packages_with_versions_empty() {
        let mock = StubPackageManager::new("mock");
        let printer = crate::output::Printer::for_test().0;
        let state = StateStore::open_in_memory().unwrap();
        let pkgs = mock
            .installed_packages_with_versions(&test_cx(&printer, &state))
            .unwrap();
        assert!(pkgs.is_empty());
    }

    #[test]
    fn test_default_package_aliases_empty() {
        let mock = StubPackageManager::new("mock");
        let aliases = mock.package_aliases("fd").unwrap();
        assert!(aliases.is_empty());
    }

    #[test]
    fn parse_secret_reference_1password() {
        let (provider, rest) = parse_secret_reference("1password://Vault/Item/Field").unwrap();
        assert_eq!(provider, "1password");
        assert_eq!(rest, "Vault/Item/Field");
    }

    #[test]
    fn parse_secret_reference_bitwarden() {
        let (provider, rest) = parse_secret_reference("bitwarden://folder/item").unwrap();
        assert_eq!(provider, "bitwarden");
        assert_eq!(rest, "folder/item");
    }

    #[test]
    fn parse_secret_reference_lastpass() {
        let (provider, rest) = parse_secret_reference("lastpass://folder/item/field").unwrap();
        assert_eq!(provider, "lastpass");
        assert_eq!(rest, "folder/item/field");
    }

    #[test]
    fn parse_secret_reference_vault() {
        let (provider, rest) = parse_secret_reference("vault://secret/path#field").unwrap();
        assert_eq!(provider, "vault");
        assert_eq!(rest, "secret/path#field");
    }

    #[test]
    fn parse_secret_reference_unknown_returns_none() {
        assert!(parse_secret_reference("plaintext").is_none());
        assert!(parse_secret_reference("file:///etc/passwd").is_none());
        assert!(parse_secret_reference("").is_none());
    }

    /// The short schemes are the spellings the provider CLIs themselves use,
    /// and they resolve to the SAME provider and path as the long form, so a
    /// reference pasted from `op` works unchanged.
    #[test]
    fn parse_secret_reference_short_schemes_alias_the_long_ones() {
        assert_eq!(
            parse_secret_reference("op://Vault/Item/Field"),
            parse_secret_reference("1password://Vault/Item/Field")
        );
        assert_eq!(
            parse_secret_reference("bw://folder/item"),
            parse_secret_reference("bitwarden://folder/item")
        );
        for short in ["lpass://folder/item/field", "lp://folder/item/field"] {
            assert_eq!(
                parse_secret_reference(short),
                parse_secret_reference("lastpass://folder/item/field"),
                "{short}"
            );
        }
        assert_eq!(
            parse_secret_reference("op://Vault/Item/Field"),
            Some(("1password", "Vault/Item/Field"))
        );
        assert_eq!(
            parse_secret_reference("bw://folder/item"),
            Some(("bitwarden", "folder/item"))
        );
    }

    /// Every accepted scheme is documented, and every documented scheme is
    /// accepted: `docs/secrets.md`'s provider table is the user's only list, and
    /// a scheme that appears on one side only is either an undocumented feature
    /// or a documented lie.
    #[test]
    fn every_secret_reference_scheme_is_documented_in_secrets_md() {
        let docs = include_str!("../../../../docs/secrets.md");
        for (scheme, provider) in SECRET_REFERENCE_SCHEMES {
            assert!(
                docs.contains(&format!("`{scheme}")),
                "docs/secrets.md never names the `{scheme}` scheme ({provider})"
            );
        }
        let documented: std::collections::BTreeSet<&str> = docs
            .split('`')
            .filter_map(|span| {
                let end = span.find("://")?;
                Some(&span[..end + 3])
            })
            .filter(|s| {
                s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == ':' || c == '/')
            })
            .collect();
        let accepted: std::collections::BTreeSet<&str> =
            SECRET_REFERENCE_SCHEMES.iter().map(|(s, _)| *s).collect();
        let stray: Vec<&str> = documented
            .iter()
            .filter(|s| {
                !accepted.contains(*s)
                    && !matches!(
                        **s,
                        "file://" | "https://" | "http://" | "ssh://" | "git://"
                    )
            })
            .copied()
            .collect();
        assert!(
            stray.is_empty(),
            "docs/secrets.md documents schemes cfgd does not accept: {stray:?}"
        );
    }

    #[test]
    fn provider_registry_default_matches_new() {
        let reg = ProviderRegistry::default();
        assert!(reg.package_managers().is_empty());
        assert!(reg.system_configurators().is_empty());
        assert!(reg.file_manager.is_none());
        assert!(reg.secret_backend.is_none());
        assert!(reg.secret_providers.is_empty());
    }

    struct StubConfigurator {
        name: String,
        available: bool,
    }

    impl SystemConfigurator for StubConfigurator {
        fn name(&self) -> &str {
            &self.name
        }
        fn is_available(&self) -> bool {
            self.available
        }
        fn current_state(&self) -> Result<serde_yaml::Value> {
            Ok(serde_yaml::Value::Null)
        }
        fn diff(&self, _desired: &serde_yaml::Value) -> Result<Vec<SystemDrift>> {
            Ok(Vec::new())
        }
        fn apply(&self, _desired: &serde_yaml::Value, _cx: &SystemContext<'_>) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn available_system_configurators_filters_unavailable() {
        let mut reg = ProviderRegistry::new();
        reg.add_system_configurator(Box::new(StubConfigurator {
            name: "shell".to_string(),
            available: true,
        }));
        reg.add_system_configurator(Box::new(StubConfigurator {
            name: "systemd".to_string(),
            available: false,
        }));

        let available = reg.available_system_configurators();
        assert_eq!(available.len(), 1);
        assert_eq!(available[0].name(), "shell");
    }

    #[test]
    fn bootstrap_plan_builder_folds_declared_dirs_to_posix() {
        // host-tool-ok: the assertions read the built plan's own fields; nothing
        // here asks the machine whether `curl` is on it.
        let plan = BootstrapPlan::new("rustup")
            .requiring(["curl"])
            .creating([std::path::PathBuf::from("/opt/x").join("bin")]);
        assert_eq!(plan.method, "rustup");
        assert_eq!(plan.requires, ["curl"]);
        // Declared dirs are compared against recorded ones and written into the
        // generated env file, so they carry no host-native separator.
        assert_eq!(plan.creates_path_dirs, ["/opt/x/bin"]);
        assert!(plan.creates_path_dirs.iter().all(|d| !d.contains('\\')));
    }

    #[test]
    fn a_manager_that_plans_nothing_cannot_be_bootstrapped() {
        // `can_bootstrap` is blanket-implemented over the plan, so the two can
        // never disagree about a manager.
        let planless = StubPackageManager::new("winget");
        assert!(planless.bootstrap_plan().is_none());
        assert!(!planless.can_bootstrap());

        let planned = StubPackageManager::new("brew").bootstrappable();
        assert!(planned.bootstrap_plan().is_some());
        assert!(planned.can_bootstrap());
    }

    #[test]
    fn a_cascade_blocked_on_an_unobtainable_tool_still_describes_itself() {
        // The plan is what names the cause of a refusal, so it must survive the
        // feasibility question rather than being erased by it.
        let blocked = StubPackageManager::new("npm").requiring_tools(&[ABSENT_TOOL]);
        let plan = blocked
            .bootstrap_plan()
            .expect("the cascade exists whatever this host has on PATH");
        assert_eq!(plan.requires, [ABSENT_TOOL]);
        assert!(
            blocked.feasible_bootstrap_plan().is_none(),
            "a tool nothing on this host installs makes the plan unworkable"
        );
        assert!(
            !blocked.can_bootstrap(),
            concat!(
                "and `can_bootstrap` answers from the feasible plan, so no caller treats ",
                "the manager as provisionable"
            )
        );
    }

    #[test]
    fn stub_builder_chain_full() {
        let stub = StubPackageManager::new("brew")
            .bootstrappable()
            .with_installed(&["jq", "ripgrep"])
            .with_package("jq", "1.7.1");
        let printer = crate::output::Printer::for_test().0;
        let state = StateStore::open_in_memory().unwrap();
        assert!(stub.is_available());
        assert!(stub.can_bootstrap());
        assert_eq!(
            stub.installed_packages(&test_cx(&printer, &state))
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            stub.available_version("jq").unwrap(),
            Some("1.7.1".to_string())
        );
        assert!(stub.available_version("missing").unwrap().is_none());
    }

    #[test]
    fn stub_with_installed_error_returns_err() {
        let stub =
            StubPackageManager::new("brew").with_installed_error("simulated brew list failure");
        let printer = crate::output::Printer::for_test().0;
        let state = StateStore::open_in_memory().unwrap();
        let err = stub
            .installed_packages(&test_cx(&printer, &state))
            .unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("simulated brew list failure"),
            "unexpected error message: {msg}"
        );
    }

    #[test]
    fn stub_default_installed_packages_with_versions_with_content() {
        let stub = StubPackageManager::new("brew").with_installed(&["fd", "jq"]);
        let printer = crate::output::Printer::for_test().0;
        let state = StateStore::open_in_memory().unwrap();
        let mut pkgs = stub
            .installed_packages_with_versions(&test_cx(&printer, &state))
            .unwrap();
        pkgs.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(pkgs.len(), 2);
        assert_eq!(pkgs[0].name, "fd");
        assert_eq!(pkgs[0].version, "unknown");
        assert_eq!(pkgs[1].name, "jq");
        assert_eq!(pkgs[1].version, "unknown");
    }

    #[test]
    fn stub_default_path_dirs_empty() {
        let stub = StubPackageManager::new("apt");
        let printer = crate::output::Printer::for_test().0;
        let state = StateStore::open_in_memory().unwrap();
        assert!(stub.path_dirs(&test_cx(&printer, &state)).is_empty());
    }

    #[test]
    fn stub_default_created_path_dirs_empty() {
        let stub = StubPackageManager::new("apt");
        let printer = crate::output::Printer::for_test().0;
        let state = StateStore::open_in_memory().unwrap();
        assert!(
            stub.created_path_dirs(&test_cx(&printer, &state))
                .is_empty()
        );
    }

    #[test]
    fn package_info_serde_round_trips() {
        let info = PackageInfo {
            name: "jq".to_string(),
            version: "1.7.1".to_string(),
        };
        let json = serde_json::to_string(&info).unwrap();
        assert!(json.contains("\"name\":\"jq\""));
        assert!(json.contains("\"version\":\"1.7.1\""));
        let parsed: PackageInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.name, info.name);
        assert_eq!(parsed.version, info.version);
    }

    /// A blank ends a URL in prose, so the password is known from the setting.
    #[test]
    fn a_note_repeating_a_declared_url_loses_a_password_holding_a_blank() {
        let printer = crate::output::Printer::for_test().0;
        let sink = NoteSink::default();
        let desired = serde_yaml::from_str(
            "{http.proxy: 'http://u:my s3cr3t@p.test:3128',
              list: [{'url.https://u:k s3cr3t@h.test/.insteadOf': x}]}",
        )
        .unwrap();
        let cx = SystemContext::with_notes(&printer, &sink).applying(&desired);
        cx.report(
            Role::Info,
            "git config http.proxy http://u:my s3cr3t@p.test:3128",
        );
        cx.instruction("unset url.https://u:k s3cr3t@h.test/.insteadOf first");
        let notes: Vec<_> = sink.take().into_iter().map(|note| note.message).collect();
        assert_eq!(
            notes,
            [
                "git config http.proxy http://p.test:3128",
                "unset url.https://h.test/.insteadOf first",
            ]
        );
    }

    /// A configurator's instruction reaches the reader as a NOTE ROW on both
    /// routes: pushed as `ActionNote::instruction` under a collecting sink,
    /// and settled as an `Info` status line standalone — never as a hint the
    /// `usageHints` gate can eat, and never wearing a report's warning glyph
    /// over a sentence that reports nothing.
    #[test]
    fn a_configurator_instruction_is_a_note_row_on_both_routes() {
        let (printer, buf) = crate::output::Printer::for_test_at(crate::output::Verbosity::Normal);
        let printer = printer.with_hints_enabled(false);
        let sink = NoteSink::default();
        SystemContext::with_notes(&printer, &sink)
            .instruction("Open a new shell for the updated environment");
        SystemContext::with_notes(&printer, &sink).instruction("   ");
        let notes = sink.take();
        assert_eq!(notes.len(), 1, "a blank instruction is refused: {notes:?}");
        assert_eq!(
            notes[0],
            ActionNote::instruction("Open a new shell for the updated environment")
        );
        assert!(
            crate::test_helpers::captured_text(&buf).is_empty(),
            "a collected instruction settles nothing on the printer"
        );

        SystemContext::new(&printer).instruction("Open a new shell");
        drop(printer);
        let out = crate::test_helpers::captured_text(&buf);
        assert!(
            out.contains("Open a new shell"),
            "standalone, the instruction settles on the printer: {out:?}"
        );
        assert!(
            !out.contains('\u{2192}'),
            "and as a note row the hint gate cannot suppress: {out:?}"
        );
    }

    /// A configurator's note may quote the command it ran, value included.
    #[test]
    fn a_configurator_note_never_carries_a_urls_credentials() {
        let (printer, buf) = crate::output::Printer::for_test_at(crate::output::Verbosity::Normal);
        let sink = NoteSink::default();
        let line = "git config --global http.proxy http://u:p@proxy.test:3128";
        for cx in [
            SystemContext::with_notes(&printer, &sink),
            SystemContext::new(&printer),
        ] {
            cx.report(crate::output::Role::Info, line);
            cx.instruction(line);
        }
        drop(printer);
        let mut shown: Vec<String> = sink.take().into_iter().map(|n| n.message).collect();
        shown.push(crate::test_helpers::captured_text(&buf));
        assert_eq!(shown.len(), 3, "{shown:?}");
        for text in shown {
            assert!(
                text.contains("http://proxy.test:3128") && !text.contains("u:p@"),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_shown_drift_carries_no_credentials_and_says_when_they_alone_differ() {
        let row = |key: &str, expected: &str, actual: &str| SystemDrift {
            key: key.into(),
            expected: expected.into(),
            actual: actual.into(),
        };
        let configurator =
            crate::test_helpers::MockSystemConfigurator::new("git").with_drift(vec![
                row(
                    "url.https://u:p@h.test/.insteadOf",
                    "https://h.test/",
                    "https://u:q@i.test/",
                ),
                row("http.proxy", "http://u:new@p.test", "http://u:old@p.test"),
                row("user.email", "me@corp.test", ""),
            ]);
        let shown: Vec<_> = configurator
            .shown_diff(&serde_yaml::Value::Null)
            .unwrap()
            .into_iter()
            .map(|d| (d.key, d.expected, d.actual))
            .collect();
        let want = [
            (
                "url.https://h.test/.insteadOf",
                "https://h.test/",
                "https://i.test/",
            ),
            (
                "http.proxy",
                "http://p.test",
                "http://p.test (different credentials)",
            ),
            ("user.email", "me@corp.test", ""),
        ]
        .map(|(k, e, a)| (k.to_string(), e.to_string(), a.to_string()));
        assert_eq!(shown, want);
    }

    /// The name one of them is given does not turn on whether the other drifted.
    #[test]
    fn settings_whose_names_differ_in_credentials_alone_are_shown_apart() {
        let key = |user: &str| format!("url.https://{user}:p@h.test/.insteadOf");
        let desired = serde_yaml::from_str(&format!(
            "{{'{}': one, url: {{'https://b:p@h.test/': {{insteadOf: two}}}}}}",
            key("a")
        ))
        .unwrap();
        let shown = |users: &[&str]| -> Vec<String> {
            let drifts = users.iter().map(|user| SystemDrift {
                key: key(user),
                expected: String::new(),
                actual: String::new(),
            });
            crate::test_helpers::MockSystemConfigurator::new("git")
                .with_drift(drifts.collect())
                .shown_diff(&desired)
                .unwrap()
                .into_iter()
                .map(|drift| drift.key)
                .collect()
        };
        let second = "url.https://h.test/.insteadOf (2)";
        assert_eq!(
            shown(&["a", "b"]),
            ["url.https://h.test/.insteadOf", second]
        );
        assert_eq!(shown(&["b"]), [second]);
    }
}

#[cfg(test)]
mod installable_tools_tests {
    use super::{INSTALLABLE_TOOLS, TOOL_INSTALLER_ORDER, tool_package};

    /// Every tool's arms answer for every manager cfgd would route through,
    /// and a cell that declines says why on the line above it.
    ///
    /// The table's declines used to be prose in its own doc comment: correct,
    /// but read by nothing, so a tool added with eight arms shipped three
    /// unclassified cells and the reader learned only that no route existed.
    /// An empty package is the decline, spelled the way `MediatedArms::arms`
    /// spells one, and `// no-driven-route-ok: <why>` carries the reason.
    ///
    /// Two halves, because neither answers the other's question: the data half
    /// asks whether the cell exists at all, and the source half asks whether it
    /// was classified. The read failing fails the walk.
    #[test]
    fn every_installable_tool_names_every_manager_or_declines_it() {
        let mut missing = Vec::new();
        for (tool, arms) in INSTALLABLE_TOOLS {
            for manager in TOOL_INSTALLER_ORDER {
                if !arms.iter().any(|(m, _)| m == manager) {
                    missing.push(format!("{tool} names no cell for {manager}"));
                }
            }
        }
        assert!(
            missing.is_empty(),
            "every tool answers for every manager, naming a package or declining with an \
             empty one:\n{}",
            missing.join("\n")
        );

        let source = crate::test_helpers::walked_file_body(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/providers/mod.rs"),
        );
        let table = source
            .split_once("pub const INSTALLABLE_TOOLS")
            .expect("the table is declared")
            .1
            .split_once("\n];\n")
            .expect("the table is closed")
            .0;
        let lines: Vec<&str> = table.lines().collect();
        let declines = lines
            .iter()
            .filter(|l| l.trim_end().ends_with("\"\"),"))
            .count();
        assert!(
            declines >= 59,
            "the source half no longer reaches the declines it judges: it found {declines}"
        );
        let mut unmarked = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            if !line.trim_end().ends_with("\"\"),") {
                continue;
            }
            // The reason is one comment block above a run of declines sharing
            // it, so the search walks back over the run rather than reading the
            // single line above.
            let marked = lines[..i]
                .iter()
                .rev()
                .take_while(|above| {
                    let text = above.trim();
                    text.starts_with("//") || text.ends_with("\"\"),")
                })
                .any(|above| crate::test_helpers::carries_hatch(above, "no-driven-route-ok:"));
            if !marked {
                unmarked.push(format!("{}: {}", i + 1, line.trim()));
            }
        }
        assert!(
            unmarked.is_empty(),
            "every declined cell carries `// no-driven-route-ok: <why>` on the comment \
             block above its run:\n{}",
            unmarked.join("\n")
        );

        assert_eq!(
            tool_package("curl", "winget"),
            None,
            "a declined cell reads as no route, the way a manager the table never named does"
        );
    }
}
