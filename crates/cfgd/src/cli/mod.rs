pub mod alias;
pub mod apply;
pub mod backup;
pub mod checkin;
pub mod compliance;
pub mod config_cmd;
pub mod config_migration;
pub mod config_schema;
pub mod daemon;
pub mod decide;
pub mod diff;
mod docgen;
pub mod doctor;
pub mod error;
pub mod explain;
pub mod generate;
mod helpers;
pub mod host;
pub mod image;
pub mod init;
mod kubectl;
mod live_drift;
pub mod log;
pub mod module;
pub mod output_types;
pub mod paths;
pub mod plan;
mod plan_ops;
pub mod plugin;
pub mod profile;
pub mod pull;
mod registry;
pub mod rollback;
mod run_context;
pub mod secret;
pub mod skill;
pub mod source;
pub mod startup;
pub mod status;
pub mod sync;
#[cfg(test)]
pub(crate) mod test_support;
pub mod upgrade;
pub mod validate;
pub mod verify;
pub mod workflow;

pub(in crate::cli) use cfgd_core::reconciler::DecisionContents;
use cfgd_core::{
    CFGD_API_KEY_ENV, CFGD_CACHE_DIR_ENV, CFGD_COLOR_ENV, CFGD_CONFIG_DIR_ENV, CFGD_CONFIG_ENV,
    CFGD_DEVICE_ID_ENV, CFGD_ENROLL_TOKEN_ENV, CFGD_ENROLL_USERNAME_ENV, CFGD_LIST_ENVELOPE_ENV,
    CFGD_MASK_ENV_VALUES_ENV, CFGD_MIGRATION_POLICY_ENV, CFGD_PROFILE_ENV, CFGD_QUIET_ENV,
    CFGD_REQUIRE_COSIGN_ENV, CFGD_RUNTIME_DIR_ENV, CFGD_SCOPE_ENV, CFGD_SERVER_URL_ENV,
    CFGD_STATE_DIR_ENV, CFGD_THEME_ENV, CFGD_UPDATE_POLICY_ENV, CFGD_USAGE_HINTS_ENV,
    CFGD_VERBOSE_ENV, CFGD_YES_ENV,
};
pub use error::{
    CliErrorMeta, cli_error, cli_error_ctx, cli_error_ctx_with_hints,
    cli_error_ctx_with_hints_and_block, cli_error_with_hints, emit_not_found_ignored,
    exit_code_for_anyhow, invalid_argument, invalid_argument_among, reported_exit,
};
pub(crate) use helpers::run_state_dir;
pub(in crate::cli) use helpers::*;
pub use helpers::{effective_config_file, settle_config_path};
pub(in crate::cli) use output_types::*;
pub(in crate::cli) use plan_ops::*;
#[cfg(any(test, feature = "test-helpers"))]
pub use registry::workstation_daemon_hooks;
pub(in crate::cli) use registry::*;
pub use run_context::RunContext;
#[cfg(test)]
pub(in crate::cli) use source::{
    DEFAULT_NONINTERACTIVE_PRIORITY, add_source_to_config, format_conflict_preview_lines,
    infer_source_name, parse_priority_input, remove_source_from_config,
    resolve_non_interactive_profile,
};
pub(in crate::cli) use source::{
    build_pending_decisions_table_section, mutate_config_yaml, source_cache_dir,
};
use workflow::{
    LinkTargets, generate_release_workflow_yaml, maybe_update_workflow, scan_link_targets,
    scan_release_names,
};

use std::path::{Path, PathBuf};

use clap::{CommandFactory, Parser, Subcommand};
use serde::Serialize;

use crate::files::CfgdFileManager;
use crate::packages;
use crate::secrets;
use cfgd_core::composition;
use cfgd_core::config::{self, CfgdConfig, ResolvedProfile};
use cfgd_core::daemon::{PullFailure, PullFailureKind};
use cfgd_core::modules;
use cfgd_core::output::HintCommands;
use cfgd_core::platform::Platform;
use cfgd_core::providers::{
    FileAction, PackageAction, ProviderRegistry, SecretAction, SecretBackend,
};
// The in-sync verdict is imported rather than restated: the run skeleton owns
// both the wording and the role, so the CLI's verdict and the daemon's cannot
// drift apart, and no surface can call a machine up to date while a decision
// it just listed is still unanswered.
use cfgd_core::reconciler::{
    self, PhaseFilter, PhaseName, ReconcileContext, Reconciler, nothing_to_do_verdict,
};
use cfgd_core::sources::SourceManager;
use cfgd_core::state::StateStore;

const MSG_RUN_APPLY: &str = "Run `cfgd plan` to preview changes, then `cfgd apply`";

/// What a pull over a directory under no version control comes to. Not a
/// failure: there is no remote to be out of date with.
const MSG_NOT_A_REPOSITORY: &str = "Nothing to pull — the config directory is not a git repository";

/// What a reader DOES about a local config repository a pull could not move —
/// the local-layer twin of
/// [`source::source_failure_next_step`],
/// which words the same beat per error kind for a subscribed source. The
/// repository is the reader's own, so the fix is theirs.
///
/// Branched on the producer's own [`PullFailureKind`], never on libgit2's
/// prose or on a prefix parsed back out of it: the kind names which step
/// refused, so the advice cannot drift with a libgit2 message and a new step
/// does not compile until its fix is written. One wording per kind — a missing
/// `origin` and a diverged branch have nothing to do with each other, and
/// "resolve it by hand" told the reader neither. A shared arm is for the steps
/// whose only honest advice IS the general one.
///
/// `repo` is the repository that was pulled.
///
/// `command` is the verb that just reported the refusal, so the re-run names
/// the command the reader actually ran.
pub(in crate::cli) fn local_pull_next_step(
    failure: &PullFailure,
    repo: &Path,
    command: &str,
) -> HintCommands {
    let hint: HintCommands = match failure.kind {
        PullFailureKind::FindRemote => {
            format!("Add the remote with `git remote add origin <url>`, then re-run `{command}`")
                .into()
        }
        PullFailureKind::Fetch => format!(
            "Check the remote is reachable and your credentials are current, then re-run `{command}`"
        )
        .into(),
        // A `git init` with nothing committed has no HEAD to fast-forward, and
        // the fix is a first commit rather than anything about the remote.
        PullFailureKind::GetHead => HintCommands::new(
            "Make the first commit in the config directory:",
            ["git add -A && git commit -m 'initial'".to_string(), command.to_string()],
        ),
        PullFailureKind::LocalChanges => format!(
            "Commit the files or move them out of the config directory, then re-run `{command}`"
        )
        .into(),
        PullFailureKind::DetachedHead => format!(
            "Check out a branch with `git switch <branch>` in the config directory, then re-run `{command}`"
        )
        .into(),
        PullFailureKind::InProgress => format!(
            "Finish or abort the operation `git status` names in the config directory, then re-run `{command}`"
        )
        .into(),
        PullFailureKind::Conflict
        | PullFailureKind::RebaseLoses
        | PullFailureKind::Unrelated
        | PullFailureKind::Diverged
        | PullFailureKind::OpenRepo
        | PullFailureKind::BranchName
        | PullFailureKind::FindFetchHead
        | PullFailureKind::ResolveFetchHead
        | PullFailureKind::MergeAnalysis
        | PullFailureKind::Unapproved
        | PullFailureKind::ApprovalUnread
        | PullFailureKind::FindRef
        | PullFailureKind::SetTarget
        | PullFailureKind::SetHead
        | PullFailureKind::Checkout
        | PullFailureKind::Rebase => match failure.kind.manual_pull("the config directory", repo) {
            Some(step) => format!("Run {step}, then re-run `{command}`").into(),
            None => {
                format!("Inspect the config directory with `git status`, then re-run `{command}`")
                    .into()
            }
        },
    };
    // Every wording here follows a refused pull, so `spec.output.usageHints`
    // does not decide it: the reader is blocked and this is the way out.
    hint.ungated()
}

/// What a mutating `source` or `module` verb just did, for
/// [`success_next_step`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::cli) enum Mutation<'a> {
    /// `source add` recorded a subscription.
    SourceSubscribed,
    /// `source update` fetched, or wrote a subscription knob. `trust_changed`
    /// is the `requireSignedCommits` knob — the one edit whose effect lands on
    /// the NEXT FETCH rather than the next apply.
    SourceUpdated { trust_changed: bool },
    /// `source remove` took a subscription out of the composition.
    SourceRemoved,
    /// `source replace` re-homed a subscription.
    SourceReplaced,
    /// `source override` set or rejected one of the source's recommendations.
    SourceOverridden,
    /// `source priority` re-ranked a subscription's layer.
    SourceReprioritized,
    /// `module create` scaffolded a module no profile lists yet.
    ModuleCreated { name: &'a str },
    /// `module update` / `module edit` changed a module the composition may
    /// already carry.
    ModuleUpdated,
    /// `module add` / `module upgrade` locked a remote module in
    /// `modules.lock`.
    ModuleLocked,
    /// `module build` produced an OCI-ready directory nothing has pushed.
    ModuleBuilt { output: &'a str },
    /// `module push` (or `module build --artifact`) put an artifact in a
    /// registry; `applied` names the Module resource a `--apply` registered.
    ///
    /// Deliberately NOT the directory or the artifact reference: the hint
    /// once recomposed the push from those two, which dropped `--sign --key`,
    /// `--platform` and `--attest` on the floor — following it re-pushed a
    /// fresh digest the cosign signature did not cover — and handed the
    /// CLIENT's registry address (`localhost:5001/…`) to a Module resource
    /// the CLUSTER resolves by its own. A completed invocation is never
    /// re-spelled, and a reference resolved on this side of the network is
    /// never interpolated into an instruction for the other.
    ///
    /// Nor does it name a file this verb CONSUMES. `kubectl apply -f
    /// <module>.yaml` substitutes to `module.yaml` — this verb's own required
    /// input, `kind: Module` with the pushed module's `metadata.name`, and on
    /// screen two lines above the hint. Applying it succeeds and replaces the
    /// Module with one carrying no `ociArtifact` and no signature, silently
    /// undoing the push and the signing the rows above just reported. The
    /// resource to register is one the reader still has to write — that is
    /// what `--apply` is for — so the placeholder is
    /// `<module-resource>.yaml`, which substitutes to a name this verb reads
    /// nothing from, while `-f` keeps the invocation runnable as printed: bare
    /// `kubectl apply` exits 1 on `must specify one of -f and -k` without ever
    /// contacting a cluster. The qualifier hangs off the MODULE (which points
    /// at the address) rather than off `Register` (which happens at the API
    /// server).
    ModulePushed { applied: Option<&'a str> },
    /// `module pull` extracted a module; `name` is what its manifest said,
    /// when it had one.
    ModulePulled { name: Option<&'a str> },
    /// `module registry add` recorded a registry.
    RegistryAdded,
    /// `module keys generate` wrote a cosign key pair into `dir`.
    KeysGenerated { dir: &'a str },
    /// `module keys rotate` replaced the pair in `dir`; `resigned` is whether
    /// it re-signed the artifacts it was given.
    KeysRotated { dir: &'a str, resigned: bool },
    /// `profile create` scaffolded a profile nothing has switched to.
    ProfileCreated { name: &'a str },
    /// `profile update` / `profile edit` changed a composition the machine may
    /// already be running.
    ProfileUpdated,
    /// `profile switch` pointed `spec.profile` at another composition.
    ProfileSwitched,
    /// `secret init` wrote the age key and `.sops.yaml`; nothing is encrypted
    /// yet.
    SecretsInitialized,
    /// `secret encrypt` encrypted a file no profile references yet.
    SecretEncrypted,
    /// `secret edit` changed the plaintext behind a secret the composition may
    /// already deploy.
    SecretEdited,
    /// `rollback` restored the machine to an earlier apply, which is the one
    /// mutation that moves the MACHINE away from the config rather than the
    /// config towards the machine — so its next step reads the divergence it
    /// just created, and never `cfgd apply`, which would undo it.
    RolledBack,
    /// `backup rollback` put a unit's pre-restore contents back over its
    /// source, and what it put back was held only by the sidecar the
    /// rollback's own safety copy just displaced — `cfgd diff` never reaches
    /// `spec.backups[].source`, so it reports nothing about the unit, and the
    /// rollback stays recoverable only until something else displaces that
    /// sidecar. `unit` is the `spec.backups[]` name to snapshot.
    BackupRolledBack { unit: &'a str },
    /// `config migrate --write` materialized the fields this build's schema
    /// carries that the document did not declare. Every one of them is a knob
    /// the composition reads, so the edit is a composition edit.
    ConfigMigrated,
    /// `host set` created or changed a `spec.hostProfiles` entry; a machine
    /// matching it runs the profile it names from the next apply on.
    HostSet,
    /// `host delete` removed a `spec.hostProfiles` entry.
    HostDeleted,
    /// `host bind` recorded which entry this machine runs.
    HostBound,
    /// `host unbind` recorded that this machine runs `spec.profile`.
    HostUnbound,
}

/// The next step a mutating `source`, `module`, `profile`, `secret` or
/// `rollback` verb closes on when it SUCCEEDS — one composer for every family,
/// so a verb cannot drift from its siblings hint by hint.
///
/// `source update --require-signed-commits` ended on `√ Updated 1 source` and
/// the prompt, on the one command in the take whose effect is on the next
/// fetch, while every other mutating beat said what to type next; `module
/// push` ended on `√ Signed artifact with cosign` and the operator hand-typed
/// the `kubectl apply` that `--apply` performs; `profile update` ended on
/// `√ 3 changes written` — the one composition verb `module create`'s own hint
/// routes the reader INTO — and taught nothing about how those changes reach
/// the machine. A trust edit points at `cfgd sync`, where the demand is met;
/// every edit to the COMPOSITION points at the preview and the apply that
/// settle it; a verb that produced an ARTIFACT somebody else consumes names the
/// consumer; a verb that moved the MACHINE names what now reads the difference.
pub(in crate::cli) fn success_next_step(mutation: Mutation<'_>) -> HintCommands {
    match mutation {
        Mutation::SourceUpdated {
            trust_changed: true,
        } => "Run `cfgd sync` to fetch under the new policy".into(),
        Mutation::SourceSubscribed
        | Mutation::SourceUpdated {
            trust_changed: false,
        }
        | Mutation::ConfigMigrated
        | Mutation::HostSet
        | Mutation::HostDeleted
        | Mutation::HostBound
        | Mutation::HostUnbound
        | Mutation::SourceRemoved
        | Mutation::SourceReplaced
        | Mutation::SourceOverridden
        | Mutation::SourceReprioritized
        | Mutation::ModuleUpdated
        | Mutation::ModuleLocked
        | Mutation::ModulePulled { name: None }
        | Mutation::ProfileUpdated
        | Mutation::ProfileSwitched
        | Mutation::SecretEdited => MSG_RUN_APPLY.into(),
        Mutation::ProfileCreated { name } => {
            format!("Activate it with `cfgd profile switch {name}`").into()
        }
        Mutation::SecretsInitialized => "Encrypt a file with `cfgd secret encrypt <file>`".into(),
        Mutation::SecretEncrypted => {
            "Reference it with `cfgd profile update <profile> --secret <file>:<target>`".into()
        }
        Mutation::RolledBack => {
            "Run `cfgd diff` to see how the machine now differs from your config".into()
        }
        Mutation::BackupRolledBack { unit } => {
            format!("Run `cfgd backup run {unit}` to take a snapshot of what was just put back")
                .into()
        }
        Mutation::ModuleCreated { name } => {
            format!("Add it to a profile with `cfgd profile update <profile> --module {name}`")
                .into()
        }
        Mutation::ModuleBuilt { output } => {
            format!("Push it with `cfgd module push {output} --artifact <registry>/<name>:<tag>`")
                .into()
        }
        Mutation::ModulePushed {
            applied: Some(name),
            ..
        } => format!("Check it with `kubectl get module {name}`").into(),
        Mutation::ModulePushed { applied: None } => HintCommands::new(
            "Register it as a Module pointing at the cluster's registry address \
             (or push it with `cfgd module push <dir> --artifact <ref> --apply` next time):",
            ["kubectl apply -f <module-resource>.yaml"],
        ),
        Mutation::ModulePulled { name: Some(name) } => {
            format!("Review it with `cfgd module show {name}`, then run `cfgd apply`").into()
        }
        Mutation::RegistryAdded => "Search for modules with `cfgd module search <query>`".into(),
        Mutation::KeysGenerated { dir } => format!(
            // gated-hint-ok: the key path is the argument of the `--key` this
            // command names, and `module keys generate` states it in an
            // unconditional `Private Key` row before reaching the hint.
            "Sign with `cfgd module push <dir> --artifact <ref> --sign --key {dir}/cosign.key`"
        )
        .into(),
        Mutation::KeysRotated {
            dir,
            resigned: true,
        } => {
            // gated-hint-ok: the key directory is the one the reader named, or
            // the current directory `module keys rotate` defaults to, and the
            // path is the argument of the `cosign verify --key` this hint names.
            format!("Verify with `cosign verify --key {dir}/cosign.pub <artifact>`").into()
        }
        Mutation::KeysRotated {
            dir,
            resigned: false,
        } => format!(
            // gated-hint-ok: the key directory is the one the reader named, or
            // the current directory `module keys rotate` defaults to, and the
            // path is the argument of the `--key` this hint names.
            "Re-sign each artifact with `cfgd module push <dir> --artifact <ref> --sign --key {dir}/cosign.key`"
        )
        .into(),
    }
}

/// The next step a drift report offers once it has FOUND drift, scoped the way
/// the report was.
///
/// Every verdict surface — `diff`, `diff --module`, `status`,
/// `status --module`, either of those with `--scan`, `verify` — described the
/// divergence and then stopped, leaving the reader to know on their own which
/// command heals it. One wording, one home, so the whole-machine and
/// per-module forms cannot drift apart. Distinct from [`MSG_RUN_APPLY`], which
/// invites a preview of changes the reader has not seen yet: here they have
/// just read them.
///
/// What earns it is that the report SHOWS unresolved drift a standing check
/// backs, not that this run did the checking: a recorded finding under a scan
/// stamp fresher than the reconcile interval is pending work the reader can
/// act on, and only once that evidence goes stale does the invitation to look
/// again outrank the heal.
pub(in crate::cli) fn heal_drift_hint(module: Option<&str>) -> String {
    match module {
        Some(module) => format!("Run `cfgd apply --module {module}` to reconcile"),
        None => "Run `cfgd apply` to reconcile".to_string(),
    }
}

/// How a preview was SCOPED, for [`perform_preview_hint`] to re-state on the
/// command that performs it.
///
/// Every field but `init` is a flag `plan` and `apply --dry-run` share, so one
/// struct serves both; `init --dry-run` has none of them and takes
/// [`PreviewScope::of_init`], since only `init` itself can carry it out.
#[derive(Clone, Copy, Default)]
pub(in crate::cli) struct PreviewScope<'a> {
    pub module: &'a [String],
    pub with_profile: bool,
    pub phase: Option<&'a PhaseArg>,
    pub only: &'a [String],
    pub skip: &'a [String],
    pub skip_scripts: bool,
    /// The preview was `cfgd init --dry-run`.
    pub init: bool,
}

impl PreviewScope<'_> {
    /// The preview `cfgd init --dry-run` made.
    pub(in crate::cli) fn of_init() -> Self {
        Self {
            init: true,
            ..Self::default()
        }
    }

    /// A preview no scoping flag could have narrowed.
    pub(in crate::cli) fn unscoped() -> Self {
        Self::default()
    }

    /// The flags as they would be typed again, in the order `--help` lists
    /// them. Empty when nothing narrowed the preview.
    fn flags(&self) -> String {
        let mut parts = Vec::new();
        for name in self.module {
            parts.push(format!("--module {name}"));
        }
        if self.with_profile {
            parts.push("--with-profile".to_string());
        }
        if let Some(phase) = self.phase {
            parts.push(format!("--phase {phase}"));
        }
        for path in self.only {
            parts.push(format!(
                "--only {}",
                plan_ops::current_pattern_spelling(path)
            ));
        }
        for path in self.skip {
            parts.push(format!(
                "--skip {}",
                plan_ops::current_pattern_spelling(path)
            ));
        }
        if self.skip_scripts {
            parts.push("--skip-scripts".to_string());
        }
        parts.join(" ")
    }
}

/// The next step a PREVIEW closes on, once it has listed work the machine has
/// not done yet.
///
/// The third of three next-step wordings, split by what the reader has just
/// seen. [`MSG_RUN_APPLY`] invites a preview of changes they have NOT seen (a
/// mutating verb just edited the config out from under them).
/// [`heal_drift_hint`] follows a report that FOUND drift. This one follows the
/// preview itself, so it neither re-offers the preview that just ran nor
/// claims a drift check was made.
///
/// Scoped exactly as the preview was, because a bare `cfgd apply` after
/// `cfgd plan --only packages` performs work the reader was never shown — the
/// one way a next step can be worse than none.
pub(in crate::cli) fn perform_preview_hint(scope: &PreviewScope<'_>) -> String {
    let flags = scope.flags();
    if scope.init {
        "Run the same `cfgd init` without the dry run to make these changes".to_string()
    } else if flags.is_empty() {
        "Run `cfgd apply` to make these changes".to_string()
    } else {
        format!("Run `cfgd apply {flags}` to make these changes")
    }
}

/// Collapse a `--flag` / `--no-flag` pair into the edit it asks for. `None` is
/// "the caller said nothing", which must stay distinct from `Some(false)` — a
/// stored `true` has to survive an invocation that never mentioned the knob.
/// clap's `conflicts_with` rejects both halves at once, so the pair can never
/// arrive contradicting itself.
pub fn paired_flag(set: bool, unset: bool) -> Option<bool> {
    match (set, unset) {
        (true, _) => Some(true),
        (_, true) => Some(false),
        _ => None,
    }
}

/// The ONE help string every `--resolved` flag reads.
///
/// The flag is per verb rather than global — it changes WHAT a read verb
/// renders, not how — so the wording has to come from one place or two verbs
/// describe the same switch differently.
/// `every_resolved_and_show_values_flag_reads_one_help` walks clap for a
/// second wording.
pub const RESOLVED_HELP: &str = "Render what this host resolves the declaration to";

/// The ONE help string every `--show-values` flag reads. A declared env value
/// is masked on every surface that renders one, and this flag is the single
/// spelling of the unmask.
pub const SHOW_VALUES_HELP: &str = "Show full env variable values (default: masked)";

/// Which declared env values THIS run renders masked, and the names it needs
/// to answer that per value.
///
/// [`cfgd_core::config::MaskEnvValues`] alone cannot answer for
/// [`MaskEnvValues::Secrets`](cfgd_core::config::MaskEnvValues::Secrets): that
/// word names a SET of env vars — every name any `spec.secrets[].envs` of the
/// resolved chain exports — which only a command that has resolved its
/// configuration holds. So the policy travels from the printer and the set is
/// attached later, by the command, through [`Self::with_secret_envs`].
///
/// A `Secrets` run whose command could not resolve a chain masks everything:
/// the set it would have had to consult is the only thing that could have said
/// a value is safe to print, and a resolution that failed says nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct EnvValueMasking<'a> {
    policy: cfgd_core::config::MaskEnvValues,
    secret_envs: Option<&'a std::collections::BTreeSet<String>>,
}

impl<'a> EnvValueMasking<'a> {
    /// The run's policy, with no secret names resolved yet.
    #[must_use]
    pub fn of(policy: cfgd_core::config::MaskEnvValues) -> Self {
        Self {
            policy,
            secret_envs: None,
        }
    }

    /// Mask nothing: what `--show-values` and `--show-all` ask for.
    #[must_use]
    pub fn revealing() -> Self {
        Self::of(cfgd_core::config::MaskEnvValues::None)
    }

    /// The same policy with the run's declared secret env names in hand.
    #[must_use]
    pub fn with_secret_envs(self, names: &'a std::collections::BTreeSet<String>) -> Self {
        Self {
            secret_envs: Some(names),
            ..self
        }
    }

    /// Whether the value beside `name` renders masked.
    #[must_use]
    pub fn masks(&self, name: &str) -> bool {
        match self.policy {
            cfgd_core::config::MaskEnvValues::All => true,
            cfgd_core::config::MaskEnvValues::None => false,
            cfgd_core::config::MaskEnvValues::Secrets => {
                self.secret_envs.is_none_or(|names| names.contains(name))
            }
        }
    }

    /// Whether EVERY value masks whatever its name, which is what lets a
    /// surface skip resolving the secret names at all — and what decides
    /// whether `cfgd status <module>` itemizes its declared inventories.
    #[must_use]
    pub fn masks_every_value(&self) -> bool {
        self.policy.masks()
    }

    /// Whether this run still has to resolve the secret names before it can
    /// answer [`Self::masks`] for real.
    #[must_use]
    pub fn wants_secret_envs(&self) -> bool {
        self.policy.masks_only_secrets() && self.secret_envs.is_none()
    }
}

/// What an invocation asked a module's inventories to reveal: which declared
/// env values render in full, and the form its declared scripts render in.
///
/// `cfgd module show` reads its three flags through `of`; the default is the
/// view an invocation that passed none of them asks for.
#[derive(Debug, Clone, Copy, Default)]
pub struct InventoryDetail<'a> {
    /// Which declared env values render masked.
    pub masking: EnvValueMasking<'a>,
    /// The form the `Scripts` section takes.
    pub scripts: cfgd_core::output::ScriptsForm,
}

impl<'a> InventoryDetail<'a> {
    /// The view the `--show-values` / `--show-scripts` / `--show-all` trio asks
    /// for; `--show-all` is each of the other two.
    pub fn of(masking: EnvValueMasking<'a>, scripts: bool, all: bool) -> Self {
        Self {
            masking: if all {
                EnvValueMasking::revealing()
            } else {
                masking
            },
            scripts: if scripts || all {
                cfgd_core::output::ScriptsForm::Full
            } else {
                cfgd_core::output::ScriptsForm::Condensed
            },
        }
    }

    /// The same view with the run's declared secret env names in hand.
    #[must_use]
    pub fn with_secret_envs(self, names: &'a std::collections::BTreeSet<String>) -> Self {
        Self {
            masking: self.masking.with_secret_envs(names),
            ..self
        }
    }
}

/// The masking one read verb runs under: the run-wide policy the printer
/// carries, unless the verb's own `--show-values` asked for every value.
#[must_use]
pub fn env_value_masking(
    printer: &cfgd_core::output::Printer,
    show_values: bool,
) -> EnvValueMasking<'static> {
    if show_values {
        EnvValueMasking::revealing()
    } else {
        EnvValueMasking::of(printer.mask_env_values())
    }
}

/// The `--config` default as a user would write it: with no home directory it
/// keeps its `~`, which config discovery refuses as `ConfigError::HomeUnresolved`.
pub fn default_config_file() -> PathBuf {
    cfgd_core::config::config_document_in(&cfgd_core::default_config_dir_spelling(
        cfgd_core::Scope::User,
    ))
}

/// Returns true if `flag` is a global flag on `Cli` that consumes the next
/// argv slot as its value (space form: `--flag value` or `-x value`).
///
/// Mirrors the `#[arg(global = true)]` flags on the `Cli` struct that are NOT
/// `ArgAction::Count` / `bool`.
/// `every_value_taking_global_flag_is_skipped_by_the_subcommand_locator` walks the clap definition
/// against this list and its inline sibling, so a new global flag that forgets them fails that
/// test; otherwise the locator would read the flag's value as the subcommand. The
/// short-flag-glued form (`-oVALUE`) is not covered: cfgd's docs and tests only show the space
/// form (`-o VALUE`) and the inline-`=` form (`-o=VALUE`), both of which this scanner handles
/// via the same helpers used for long flags — no dedicated short-flag branch.
fn is_value_taking_flag(flag: &str) -> bool {
    matches!(
        flag,
        "--config"
            | "--profile"
            | "--output"
            | "-o"
            | "--jsonpath"
            | "--state-dir"
            | "--config-dir"
            | "--cache-dir"
            | "--runtime-dir"
            | "--scope"
            | "--theme"
            | "--color"
            | "--mask-env-values"
            | "--migration-policy"
            | "--update-policy"
    )
}

/// Returns true if `arg` is the inline-`=` form of a value-taking global
/// flag (e.g. `--config=foo.yaml`, `-o=json`). The value is glued to the
/// flag, so the next argv slot is NOT consumed.
fn is_value_taking_flag_inline(arg: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "--config=",
        "--profile=",
        "--output=",
        "-o=",
        "--jsonpath=",
        "--state-dir=",
        "--config-dir=",
        "--cache-dir=",
        "--runtime-dir=",
        "--scope=",
        "--theme=",
        "--color=",
        "--mask-env-values=",
        "--migration-policy=",
        "--update-policy=",
    ];
    PREFIXES.iter().any(|p| arg.starts_with(p))
}

/// Locate the index of the first positional argument in `args` (i.e. the
/// subcommand slot), skipping global flags and their values.
///
/// Value-taking global flags (`--config`, `--profile`, `--output` / `-o`,
/// `--jsonpath`, `--state-dir`) consume the next argv slot in space form;
/// the `--flag=value` / `-o=value` inline form glues the value to the flag.
/// Boolean flags (`--verbose`, `-v`, `--quiet`, `-q`, `--no-color`) take no
/// value. Stops scanning at the first `--` separator (POSIX end-of-options).
///
/// Returns `None` when no positional appears (only flags). Pure helper —
/// split out so the value-skipping rules are testable without depending on
/// alias-loading I/O.
pub(super) fn find_subcommand_index(args: &[String]) -> Option<usize> {
    let mut i = 1; // skip argv[0]
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            return None;
        }
        if arg.starts_with('-') {
            if is_value_taking_flag(arg.as_str()) {
                i += 1;
            } else if is_value_taking_flag_inline(arg.as_str()) {
                // inline value, no skip
            }
            // boolean flags fall through with no extra skip
        } else {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Expand CLI aliases before clap parsing.
///
/// Finds the first positional argument (non-flag, non-flag-value), checks if it
/// matches an alias, and replaces it with the alias's command tokens. Any remaining
/// arguments after the alias name are appended.
///
/// Returns the potentially-expanded args, and the config document the
/// invocation names: the one read every reader before dispatch shares, loaded
/// whether or not an alias applies.
pub fn expand_aliases(args: Vec<String>) -> (Vec<String>, startup::StartupDocument) {
    expand_aliases_with(args, Cli::command())
}

/// `command` with no help or version flag at any level, so a `--help`
/// written anywhere reads as an unknown argument the alias pass drops, where
/// clap would stop the parse to print help.
fn without_help(command: clap::Command) -> clap::Command {
    command
        .disable_help_flag(true)
        .disable_version_flag(true)
        .disable_help_subcommand(true)
        .mut_subcommands(without_help)
}

/// [`expand_aliases`] against `command`, the definition the config location
/// is parsed from.
fn expand_aliases_with(
    args: Vec<String>,
    command: clap::Command,
) -> (Vec<String>, startup::StartupDocument) {
    let startup = startup::StartupDocument::load(&alias_pass_config_path(&args, command));
    let expanded = expand_aliases_from(args, startup.config());
    (expanded, startup)
}

/// The subcommand an alias token is parsed under while the alias pass reads
/// the config location, so the arguments after it are still parsed.
const ALIAS_SLOT: &str = "__cfgd_alias";

/// The config document `args` names, read through clap's own definition of
/// the global flags and their env bindings, and settled the way the startup
/// path settles it.
///
/// The argv has not been expanded yet, so the alias token stands where clap
/// expects a subcommand; it is parsed as a hidden one taking any arguments.
/// A flag only the expansion's target command knows is dropped and the parse
/// retried, so a `--config` written after it is still read.
fn alias_pass_config_path(args: &[String], command: clap::Command) -> PathBuf {
    let mut argv = args.to_vec();
    if let Some(at) = find_subcommand_index(&argv)
        && command.find_subcommand(&argv[at]).is_none()
    {
        argv[at] = ALIAS_SLOT.to_string();
    }
    let mut command = without_help(command).subcommand(
        clap::Command::new(ALIAS_SLOT).hide(true).arg(
            clap::Arg::new("args")
                .num_args(0..)
                .action(clap::ArgAction::Append),
        ),
    );
    let matches = loop {
        match command.try_get_matches_from_mut(&argv) {
            Ok(matches) => break Some(matches),
            Err(error) => {
                let unknown = (error.kind() == clap::error::ErrorKind::UnknownArgument)
                    .then(|| error.get(clap::error::ContextKind::InvalidArg))
                    .flatten()
                    .and_then(|value| match value {
                        clap::error::ContextValue::String(arg) => Some(arg.clone()),
                        _ => None,
                    });
                let at = unknown.and_then(|arg| {
                    let inline = format!("{arg}=");
                    argv.iter()
                        .skip(1)
                        .position(|a| *a == arg || a.starts_with(&inline))
                        .map(|i| i + 1)
                });
                match at {
                    Some(at) => {
                        argv.remove(at);
                    }
                    // A malformed value or a missing required argument
                    // still leaves the flags around it parsed.
                    None => {
                        break command.ignore_errors(true).try_get_matches_from(&argv).ok();
                    }
                }
            }
        }
    };
    let Some(matches) = matches else {
        return settle_config_path(default_config_file(), false, None, cfgd_core::Scope::User);
    };
    let explicit = matches.value_source("config") != Some(clap::parser::ValueSource::DefaultValue);
    // clap computes a derived default once per process; asking again honours
    // a home redirected since, and names the same file in a real run.
    let config = matches
        .get_one::<PathBuf>("config")
        .filter(|_| explicit)
        .cloned()
        .unwrap_or_else(default_config_file);
    let scope = matches
        .get_one::<ScopeArg>("scope_arg")
        .copied()
        .unwrap_or_default();
    settle_config_path(
        config,
        explicit,
        matches
            .get_one::<PathBuf>("config_dir")
            .map(PathBuf::as_path),
        scope.into(),
    )
}

fn expand_aliases_from(
    args: Vec<String>,
    doc: Option<&cfgd_core::config::CfgdConfig>,
) -> Vec<String> {
    if args.len() < 2 {
        return args;
    }

    let subcommand_idx = match find_subcommand_index(&args) {
        Some(idx) => idx,
        None => return args,
    };

    let candidate = &args[subcommand_idx];

    let expansion = match doc.and_then(|config| config.spec.aliases.get(candidate)) {
        Some(cmd) => cmd,
        None => return args,
    };

    // Build expanded args: argv[0] + globals + expanded tokens + remaining args
    let mut result = Vec::with_capacity(args.len() + 4);
    result.extend_from_slice(&args[..subcommand_idx]);
    result.extend(expansion.split_whitespace().map(String::from));
    result.extend_from_slice(&args[subcommand_idx + 1..]);
    result
}

/// When to colorize output, in the `auto`/`always`/`never` spelling every
/// other CLI uses. The tri-state lives here rather than reusing
/// [`cfgd_core::output::ColorChoice`] directly so clap owns the parsing and the
/// core type stays free of a clap dependency.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
#[value(rename_all = "lower")]
pub enum ColorWhen {
    /// Follow the terminal, `NO_COLOR` and `TERM=dumb`.
    #[default]
    Auto,
    /// Colorize even when stderr is not a terminal — for a pager that renders
    /// escapes (`less -R`) or a captured transcript.
    Always,
    /// Never colorize.
    Never,
}

impl From<ColorWhen> for cfgd_core::output::ColorChoice {
    fn from(value: ColorWhen) -> Self {
        match value {
            ColorWhen::Auto => Self::Auto,
            ColorWhen::Always => Self::Always,
            ColorWhen::Never => Self::Never,
        }
    }
}

/// Resolve the two colour flags every entry point (the primary CLI, the
/// kubectl plugin) exposes into the one choice the printer is built from.
/// `--no-color` is the older spelling of `--color never` and wins when both
/// appear, because it can only ever have been typed to turn colour off.
pub fn resolve_color_choice(no_color: bool, color: ColorWhen) -> cfgd_core::output::ColorChoice {
    if no_color {
        cfgd_core::output::ColorChoice::Never
    } else {
        color.into()
    }
}

/// Read the `spec.output.theme` block every entry point builds its printer from,
/// off the document the process read at startup ([`startup::StartupDocument`]).
///
/// Best-effort by design: a missing, unreadable or malformed config (`doc` is
/// `None`) reads as an empty document, so the block is the `default` preset: a
/// printer has to exist before there is anything to report the failure ON.
///
/// The whole block travels, not just its name — `overrides` is a documented
/// field, and a printer built from the preset name alone drops it. Shared by
/// the primary CLI and the kubectl plugin for the same reason
/// [`resolve_color_choice`] is: the plugin rendered the default palette on a
/// themed machine for as long as it resolved this itself, by not resolving it
/// at all.
///
/// `preset` is the `--theme` / `CFGD_THEME` override. It replaces the block's
/// `name` and nothing else, so the flag means exactly what `cfgd config set
/// theme.name <preset>` would have persisted: the config's `overrides` still
/// layer on top.
// knob-resolver-ok: composes a whole ThemeConfig block; its default comes from theme_effective.
pub fn resolve_theme_config(
    doc: Option<&cfgd_core::config::CfgdConfig>,
    preset: Option<&str>,
) -> cfgd_core::config::ThemeConfig {
    let mut theme = doc
        .map_or(&*UNREAD_SPEC, |c| &c.spec)
        .output_effective()
        .theme_effective()
        .clone();
    if let Some(name) = preset {
        theme.name = name.to_string();
    }
    theme
}

/// The accepted preset list for a theme name no palette answers to, or `None`
/// for one [`cfgd_core::output::Theme::preset`] resolves.
///
/// The ONE question every surface handling a written theme name asks, so the
/// setter's refusal and the load-time warning cannot disagree about which
/// names exist. Case-sensitive on purpose: `Theme::preset` matches the
/// lowercase spelling alone, and `Theme::PRESET_NAMES` is the vocabulary
/// `--theme`, the published schema and `docs/configuration.md` all show.
pub fn unknown_theme_preset(name: &str) -> Option<String> {
    cfgd_core::output::Theme::preset(name)
        .is_none()
        .then(|| cfgd_core::output::Theme::PRESET_NAMES.join(", "))
}

/// Resolve one per-invocation knob the way every other one resolves: the flag
/// beats `env`, which beats what `stored` reads off the `spec`. `stored` reads
/// the field's `_effective` accessor, so a document that omits the field, or
/// no document at all, answers with the value `cfgd config get` reports.
/// `doc` is the document the process read at startup
/// ([`startup::StartupDocument::config`]), `None` when it did not load.
///
/// The variable is read HERE: clap's `env =` binding does not see it,
/// because that binding fills `flag` only where clap parsed an argv: every
/// caller holding a document and no argv — a test of a knob, any future entry
/// point resolving one before dispatch — would otherwise never see it. A knob
/// whose flag IS bound through clap (`--mask-env-values`) loses nothing: the
/// flag still answers first, and the read below finds the same value the
/// binding would have.
///
/// A word `T` cannot read is ignored by this resolution, and so is a config
/// that does not load: a printer has to exist before there is anything to
/// report either through, which is [`resolve_theme_config`]'s reasoning and the
/// reason every knob resolver is best-effort.
///
/// That leniency is this function's alone. Where the variable is ALSO bound to
/// a flag through clap's `env =`, clap validates it against the flag's own
/// value list while it parses, refusing an unreadable word there with the
/// accepted spellings named, so none ever reaches here. `CFGD_USAGE_HINTS` is
/// the one variable no flag binds, `--hints` and `--no-hints` having opposite
/// polarities, so it is the one whose unreadable word this ignores in silence.
// knob-resolver-ok: this IS the resolution every other resolver routes through.
pub fn resolve_knob<T>(
    doc: Option<&cfgd_core::config::CfgdConfig>,
    flag: Option<T>,
    env: &str,
    stored: impl FnOnce(&cfgd_core::config::ConfigSpec) -> T,
) -> T
where
    T: std::str::FromStr,
{
    if let Some(value) = flag {
        return value;
    }
    if let Ok(raw) = std::env::var(env) {
        if let Ok(value) = T::from_str(&raw) {
            return value;
        }
        // A boolean knob's variable is spelled the way every other `CFGD_*`
        // boolean is (`1`, `yes`, `on`), which `bool::from_str` refuses. The
        // fold runs SECOND so an enum that one day spells a variant `on` keeps
        // its own reading of the word.
        if let Some(canonical) = cfgd_core::canonical_bool_str(&raw)
            && let Ok(value) = T::from_str(canonical)
        {
            return value;
        }
    }
    stored(doc.map_or(&*UNREAD_SPEC, |c| &c.spec))
}

/// What a surface that prints the document's `spec.profile` shows where the
/// document names none.
pub(crate) const NO_PROFILE_LABEL: &str = "(none)";

/// The spec a missing or unreadable document reads as, so a resolver takes its
/// default from the same `_effective` accessor a declared document goes through.
static UNREAD_SPEC: std::sync::LazyLock<cfgd_core::config::ConfigSpec> =
    std::sync::LazyLock::new(cfgd_core::config::ConfigSpec::default);

/// What this invocation says the migration policy is, over whatever the
/// document declares: `--migration-policy` first, then
/// `CFGD_MIGRATION_POLICY`, and `None` when neither was given.
///
/// The env var has two readers, and which one answers depends on who built the
/// `Cli`. In the binary clap reads it first, through the `env =
/// "CFGD_MIGRATION_POLICY"` the flag declares, so `flag` already carries the
/// variable's word and clap has validated it against the flag's value list — a
/// bogus word is a usage error. The branch below answers for a `Cli` built
/// in-process (a test, a library caller), which clap never parsed. That is the
/// same shape `CFGD_THEME`, `CFGD_COLOR` and `CFGD_MASK_ENV_VALUES` carry
/// beside [`resolve_knob`]'s own env read.
///
/// This is the one knob whose stored half is NOT read here. The load-time
/// gate reads `spec.migrationPolicy` off the startup document it already
/// holds to find out what is missing from the file, so the stored half
/// travels with that document.
pub fn migration_policy_override(flag: Option<&str>) -> Option<cfgd_schema::MigrationPolicy> {
    use std::str::FromStr;
    if let Some(raw) = flag {
        return cfgd_schema::MigrationPolicy::from_str(raw).ok();
    }
    cfgd_schema::MigrationPolicy::from_str(&std::env::var(CFGD_MIGRATION_POLICY_ENV).ok()?).ok()
}

/// Resolve whether closing `→` usage hints render, folding the
/// `--hints`/`--no-hints` pair, `CFGD_USAGE_HINTS` and `spec.output.usageHints`
/// into the one decision every entry point's printer is built from
/// (`Printer::with_hints_enabled`).
///
/// Only a TUTORIAL hint asks this. A refusal's remediation carries
/// [`cfgd_core::output::HintCommands::unconditional`] and renders whatever
/// this returns, so turning tutorials off never leaves a reader without the
/// instruction a declined command's whole value is.
///
/// `CFGD_USAGE_HINTS` is read by [`resolve_knob`] and bound to neither
/// half via `#[arg(env = …)]`: `--no-hints` has the OPPOSITE polarity to the
/// env var, and binding the env var to `--hints` alone would let it be
/// outranked by nothing, since clap cannot express "this env var sets that
/// flag's negation". Boolish spellings are accepted through the same table
/// every other `CFGD_*` boolean env var uses.
pub fn resolve_hints_enabled(
    doc: Option<&cfgd_core::config::CfgdConfig>,
    hints: Option<bool>,
) -> bool {
    resolve_knob(doc, hints, CFGD_USAGE_HINTS_ENV, |spec| {
        spec.output_effective().usage_hints_effective()
    })
}

/// Resolve which declared env values this run renders masked, folding
/// `--mask-env-values`, `CFGD_MASK_ENV_VALUES` and `spec.output.maskEnvValues`
/// into the one decision the printer carries
/// (`Printer::with_mask_env_values`).
///
/// `CFGD_MASK_ENV_VALUES` is ALSO bound to the flag through clap's own `env`,
/// so a word neither spelling accepts is a usage error before this runs;
/// [`resolve_knob`]'s own read of it answers a caller that parsed no argv.
///
/// A missing, unreadable or malformed config masks, which is also the safe
/// direction — a config cfgd cannot read never reveals a value.
pub fn resolve_mask_env_values(
    doc: Option<&cfgd_core::config::CfgdConfig>,
    flag: Option<&str>,
) -> cfgd_core::config::MaskEnvValues {
    use std::str::FromStr;
    resolve_knob(
        doc,
        flag.and_then(|raw| cfgd_core::config::MaskEnvValues::from_str(raw).ok()),
        CFGD_MASK_ENV_VALUES_ENV,
        |spec| spec.output_effective().mask_env_values_effective(),
    )
}

/// A path a subcommand takes on its command line.
///
/// A shell leaves a quoted `~` alone, and an argv another program builds never
/// passes through one. The path is only readable through [`Self::resolve`] and
/// [`Self::text`], which expand a leading `~`, so no verb can use it as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathArg(PathBuf);

impl From<std::ffi::OsString> for PathArg {
    fn from(raw: std::ffi::OsString) -> Self {
        Self(raw.into())
    }
}

impl PathArg {
    /// The path with a leading `~` expanded. `role` names what the path is for
    /// in the refusal.
    ///
    /// # Errors
    ///
    /// The path leads with `~` and no home directory resolves it.
    pub fn resolve(&self, role: &'static str) -> cfgd_core::errors::Result<PathBuf> {
        // home-refusal-ok: resolved as the verb is dispatched, before it writes
        cfgd_core::expand_tilde(&self.0, role)
    }

    /// [`Self::resolve`] as text, for a verb that takes a string.
    ///
    /// # Errors
    ///
    /// As [`Self::resolve`], and when the path is not valid UTF-8.
    pub fn text(&self, role: &'static str) -> cfgd_core::errors::Result<String> {
        self.resolve(role)?
            .into_os_string()
            .into_string()
            .map_err(|raw| {
                cfgd_core::errors::ConfigError::Invalid {
                    message: format!("the {role} {} is not valid UTF-8", raw.to_string_lossy()), // native-ok: an error, read by people
                }
                .into()
            })
    }

    fn optional_text(
        arg: Option<&Self>,
        role: &'static str,
    ) -> cfgd_core::errors::Result<Option<String>> {
        arg.map(|path| path.text(role)).transpose()
    }
}

#[derive(Debug, Clone)]
pub struct OutputFormatArg(pub cfgd_core::output::OutputFormat);

impl std::str::FromStr for OutputFormatArg {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        use cfgd_core::output::OutputFormat;
        match s {
            "table" => Ok(Self(OutputFormat::Table)),
            "wide" => Ok(Self(OutputFormat::Wide)),
            "json" => Ok(Self(OutputFormat::Json)),
            "yaml" => Ok(Self(OutputFormat::Yaml)),
            "name" => Ok(Self(OutputFormat::Name)),
            other => {
                if let Some(expr) = other.strip_prefix("jsonpath=") {
                    // Reject a malformed jsonpath at parse time so clap surfaces
                    // a usage error (exit 2) rather than the walker panicking or
                    // a runtime emit silently producing nothing.
                    cfgd_core::output::validate_jsonpath_expr(expr)
                        .map_err(|e| format!("invalid jsonpath: {e}"))?;
                    Ok(Self(OutputFormat::Jsonpath(expr.to_string())))
                } else if let Some(tmpl) = other.strip_prefix("template=") {
                    // Reject a template that does not compile at parse time so a
                    // syntax error is a clap usage error (exit 2), never an
                    // exit-0 message printed to the stdout data channel.
                    tera::Tera::default()
                        .add_raw_template("__probe__", tmpl)
                        .map_err(|e| format!("invalid template: {e}"))?;
                    Ok(Self(OutputFormat::Template(tmpl.to_string())))
                } else if let Some(path) = other.strip_prefix("template-file=") {
                    Ok(Self(OutputFormat::TemplateFile(PathBuf::from(path))))
                } else {
                    Err(format!(
                        "unknown output format '{}'. Valid: table, wide, json, yaml, name, jsonpath=EXPR, template=TMPL, template-file=PATH",
                        other
                    ))
                }
            }
        }
    }
}

/// `format` with the `~` of a template file expanded. With no home to expand it
/// to, the error comes back beside the format to print it in: a config error like
/// every other path's, which the parse of the flag cannot raise.
pub fn settle_output_format(
    format: cfgd_core::output::OutputFormat,
) -> (
    cfgd_core::output::OutputFormat,
    Option<cfgd_core::errors::CfgdError>,
) {
    use cfgd_core::output::OutputFormat;
    let OutputFormat::TemplateFile(path) = format else {
        return (format, None);
    };
    // home-refusal-ok: both entry points refuse it before anything runs
    match cfgd_core::expand_tilde(&path, "template file") {
        Ok(path) => (OutputFormat::TemplateFile(path), None),
        Err(e) => (OutputFormat::Table, Some(e)),
    }
}

impl From<OutputFormatArg> for clap::builder::OsStr {
    fn from(_: OutputFormatArg) -> clap::builder::OsStr {
        clap::builder::OsStr::from("table")
    }
}

/// Clap value parser for an `os/arch[/variant]` flag, run through
/// [`cfgd_core::oci::parse_platform_target`] so a malformed value is a usage
/// error before any command starts.
fn platform_value(value: &str) -> Result<String, String> {
    cfgd_core::oci::parse_platform_target(value)
        .map(|_| value.to_string())
        .map_err(|e| e.to_string())
}

/// [`platform_value`] for a comma-separated list of `os/arch[/variant]` platforms.
fn platform_list_value(value: &str) -> Result<String, String> {
    for platform in value.split(',') {
        platform_value(platform)?;
    }
    Ok(value.to_string())
}

#[derive(Parser, Clone)]
#[command(
    name = "cfgd",
    version,
    about = "Declarative, GitOps-style machine configuration"
)]
pub struct Cli {
    /// Path to config file [default: ~/.config/cfgd/cfgd.yaml]
    // `hide_default_value` keeps the resolved absolute path out of `--help`
    // and the generated man page: the man page is built on a release runner
    // whose $HOME differs from the user's, so a rendered default would point
    // at the runner's path. The doc comment carries the portable default.
    #[arg(long, global = true, default_value_os_t = default_config_file(), hide_default_value = true, env = CFGD_CONFIG_ENV)]
    pub config: PathBuf,

    /// Whether the config path was supplied by the user (`--config`,
    /// `CFGD_CONFIG`, or `--config-dir`) rather than derived as the default.
    /// Not a parsed argument: `main.rs` sets it from clap's `ValueSource`,
    /// the only classifier that cannot mistake an explicitly-typed value for
    /// the default (a path-literal comparison would misclassify a user who
    /// typed the default path). Commands that distinguish "fresh machine, no
    /// config yet" from "config missing at the path the user pointed at"
    /// (e.g. `doctor`) key off this.
    #[arg(skip)]
    pub config_explicit: bool,

    /// Profile to use (overrides config file)
    #[arg(long, global = true, env = CFGD_PROFILE_ENV)]
    pub profile: Option<String>,

    /// Whether `profile` came from `CFGD_PROFILE` and not `--profile`. Set by
    /// `main.rs` from clap's `ValueSource`; a `Cli` built with `profile`
    /// assigned and this left `false` reads as the flag.
    #[arg(skip)]
    pub profile_from_env: bool,

    /// Verbose output (-v = debug, -vv = trace). Also accepts CFGD_VERBOSE as an on/off flag.
    #[arg(
        long,
        short,
        global = true,
        action = clap::ArgAction::Count,
        env = CFGD_VERBOSE_ENV,
        conflicts_with = "quiet"
    )]
    pub verbose: u8,

    /// Print only errors, warnings about the run, deprecations and stdout data
    #[arg(
        long,
        short,
        global = true,
        env = CFGD_QUIET_ENV,
        conflicts_with = "verbose"
    )]
    pub quiet: bool,

    /// Skip confirmation prompts (answer yes to every question except new
    /// permissions a source asks for)
    #[arg(long, short, global = true, env = CFGD_YES_ENV)]
    pub yes: bool,

    /// Disable colored output (alias for --color never)
    #[arg(long, global = true)]
    pub no_color: bool,

    /// When to colorize output: auto (follow the terminal), always, never
    #[arg(
        long,
        global = true,
        value_name = "WHEN",
        env = CFGD_COLOR_ENV,
        default_value = "auto"
    )]
    pub color: ColorWhen,

    /// Theme preset for this invocation (overrides spec.output.theme.name; its overrides still
    /// apply). `cfgd init` also writes a `--theme` into the config it scaffolds or clones
    #[arg(
        long,
        global = true,
        value_name = "NAME",
        env = CFGD_THEME_ENV,
        value_parser = clap::builder::PossibleValuesParser::new(cfgd_core::output::Theme::PRESET_NAMES)
    )]
    pub theme: Option<String>,

    /// Whether `theme` came from `CFGD_THEME` and not `--theme`. Set by
    /// `main.rs` from clap's `ValueSource`. `init` writes a `--theme` into the
    /// config it scaffolds and leaves an exported `CFGD_THEME` per-invocation.
    #[arg(skip)]
    pub theme_from_env: bool,

    /// Which declared env values render masked: all (the default), secrets
    /// (only a value a declared secret exports) or none.
    /// `spec.output.maskEnvValues` does the same thing persistently; this flag
    /// wins over it, and a verb's own `--show-values` is the per-verb spelling
    /// of `none`.
    // `spec.output.maskEnvValues` serializes PascalCase, so the flag and its
    // env var accept that spelling as well as the lowercase one this list
    // prints. Without the fold, an exported `CFGD_MASK_ENV_VALUES=All` is a
    // usage error on every invocation.
    #[arg(
        long = "mask-env-values",
        global = true,
        value_name = "MODE",
        env = CFGD_MASK_ENV_VALUES_ENV,
        ignore_case = true,
        value_parser = clap::builder::PossibleValuesParser::new(["all", "secrets", "none"])
    )]
    pub mask_env_values: Option<String>,

    /// What to do when cfgd.yaml is behind this build's schema: prompt (the
    /// default), warn, update or ignore. `spec.migrationPolicy` does the same
    /// thing persistently; this flag wins over it.
    // `spec.migrationPolicy` serializes PascalCase, so the flag and its env
    // var accept that spelling as well as the lowercase one this list prints.
    #[arg(
        long = "migration-policy",
        global = true,
        value_name = "POLICY",
        env = CFGD_MIGRATION_POLICY_ENV,
        ignore_case = true,
        value_parser = clap::builder::PossibleValuesParser::new(["prompt", "warn", "update", "ignore"])
    )]
    pub migration_policy: Option<String>,

    /// Update posture for this invocation: auto (apply an available update),
    /// prompt (ask first), notify (report only) or manual (no automatic
    /// check at all). `spec.update.policy` does the same thing persistently;
    /// this flag wins over it. The explicit `cfgd upgrade` runs regardless of
    /// this setting.
    // `spec.update.policy` serializes PascalCase, so the flag and its env var
    // accept that spelling as well as the lowercase one this list prints.
    #[arg(
        long = "update-policy",
        global = true,
        value_name = "POLICY",
        env = CFGD_UPDATE_POLICY_ENV,
        ignore_case = true,
        value_parser = clap::builder::PossibleValuesParser::new(["auto", "prompt", "notify", "manual"])
    )]
    pub update_policy: Option<String>,

    /// Output format: table, wide, json, yaml, name, jsonpath=EXPR, template=TMPL,
    /// template-file=PATH
    #[arg(long, short = 'o', global = true, default_value = "table")]
    pub output: OutputFormatArg,

    /// Wrap top-level array payloads under -o json/yaml in a KRM List envelope ({apiVersion, kind:
    /// List, items})
    #[arg(long, global = true, env = CFGD_LIST_ENVELOPE_ENV)]
    pub list_envelope: bool,

    /// Render closing `→` usage hints for this invocation. `CFGD_USAGE_HINTS=true`
    /// and `spec.output.usageHints: true` do the same persistently; this flag wins.
    #[arg(long = "hints", global = true, conflicts_with = "no_hints")]
    pub hints: bool,

    /// Suppress closing `→` usage hints for this invocation, over a config or
    /// env var that turned them on. No env attached: `CFGD_USAGE_HINTS` has the
    /// OPPOSITE polarity and is read in `resolve_hints_enabled`.
    #[arg(long = "no-hints", global = true)]
    pub no_hints: bool,

    /// [DEPRECATED — use --output jsonpath=EXPR] JSONPath expression to extract from structured
    /// output
    #[arg(long, global = true, hide = true)]
    pub jsonpath: Option<String>,

    /// Override state directory (default: $CFGD_STATE_DIR or platform data dir)
    #[arg(long, global = true, env = CFGD_STATE_DIR_ENV)]
    pub state_dir: Option<PathBuf>,

    /// Override config directory (default: $CFGD_CONFIG_DIR or platform config dir). --config wins.
    #[arg(long, global = true, env = CFGD_CONFIG_DIR_ENV)]
    pub config_dir: Option<PathBuf>,

    /// Override cache directory for sources + modules (default: $CFGD_CACHE_DIR or platform cache
    /// dir)
    #[arg(long, global = true, env = CFGD_CACHE_DIR_ENV)]
    pub cache_dir: Option<PathBuf>,

    /// Override runtime directory for sockets + locks (default: $CFGD_RUNTIME_DIR or platform
    /// runtime dir)
    #[arg(long, global = true, env = CFGD_RUNTIME_DIR_ENV)]
    pub runtime_dir: Option<PathBuf>,

    /// Installation scope: `user` (per-user XDG / `~/...` roots — the default) or
    /// `system` (machine-wide roots: FHS on Linux — /etc/cfgd, /var/lib/cfgd,
    /// /var/cache/cfgd, /run/cfgd — the /Library mirror on macOS, %ProgramData%\cfgd
    /// on Windows; cfgd runs as root). Selects the directory family for every
    /// config/state/cache/runtime root. Matches the `.scope` field of `cfgd paths -o json`.
    #[arg(
        long = "scope",
        global = true,
        value_enum,
        value_name = "SCOPE",
        default_value = "user",
        env = CFGD_SCOPE_ENV
    )]
    pub scope_arg: ScopeArg,

    // Optional so `cfgd` with no args prints help and exits 0. A required
    // subcommand (non-Option) makes clap emit a "usage" error and exit with
    // code 2, which package-manager validators (winget's, chocolatey's)
    // treat as install failure since they smoke-test the installed binary
    // with no args.
    #[command(subcommand)]
    pub command: Option<Command>,
}

impl Cli {
    /// The profile this invocation names for itself, `--profile` or
    /// `CFGD_PROFILE`, as the resolver takes it.
    pub fn profile_override(&self) -> Option<cfgd_core::config::ProfileOverride> {
        use cfgd_core::config::ProfileOverride;
        self.profile.clone().map(if self.profile_from_env {
            ProfileOverride::Env
        } else {
            ProfileOverride::Flag
        })
    }

    /// Expand a leading `~` in the directory flags (`--config-dir`,
    /// `--state-dir`, `--cache-dir`, `--runtime-dir` and their `CFGD_*`
    /// variables) to the home directory, once, right after the parse.
    ///
    /// No shell expands a `~` read from an environment file or a quoted
    /// argument. Expanded here, every reader of these directories, the argv a
    /// service install bakes into its unit included, sees the same absolute
    /// path. With no home directory to resolve, a path keeps its `~`, and the
    /// directory resolvers refuse it ([`cfgd_core::expand_tilde`]).
    pub fn expand_path_flags(&mut self) {
        for dir in [
            &mut self.config_dir,
            &mut self.state_dir,
            &mut self.cache_dir,
            &mut self.runtime_dir,
        ]
        .into_iter()
        .flatten()
        {
            // home-optional-ok: with no home the `~` stays, and the resolver
            // reading the directory refuses it under its own role.
            // home-refusal-ok: the `~` stays for the directory's own resolver, judged at its call
            if let Ok(expanded) = cfgd_core::expand_tilde(dir, "directory flag") {
                *dir = expanded;
            }
        }
    }

    /// The daemon directory flags this invocation ran under, so an installed
    /// unit and a foreground run resolve the same directories.
    pub fn daemon_dir_overrides(&self) -> cfgd_core::daemon::DaemonDirOverrides {
        cfgd_core::daemon::DaemonDirOverrides {
            runtime_dir: self.runtime_dir.clone(),
            state_dir: self.state_dir.clone(),
            cache_dir: self.cache_dir.clone(),
        }
    }

    /// Installation scope selected by `--scope` (`CFGD_SCOPE`): [`cfgd_core::Scope::System`]
    /// for `system`, [`cfgd_core::Scope::User`] otherwise. Threaded into every directory
    /// resolver so the whole CLI surface agrees on one root.
    pub fn scope(&self) -> cfgd_core::Scope {
        self.scope_arg.into()
    }

    /// The update posture this invocation named through `--update-policy` or
    /// `CFGD_UPDATE_POLICY`, or `None` when neither is set and the config's
    /// `spec.update.policy` governs.
    pub fn update_policy_override(&self) -> Option<cfgd_core::config::UpdatePolicy> {
        // clap has already refused any word outside the value list, so a parse
        // failure here cannot happen for a value that reached this field.
        self.update_policy
            .as_deref()
            .and_then(|raw| raw.parse().ok())
    }
}

#[derive(Parser, Clone)]
pub struct ApplyArgs {
    /// Apply the plan recorded by `cfgd plan -o json`, with no second
    /// planning pass. The file is the approval: cfgd refuses it if the config changed
    /// or an apply has run since it was written, and every filter is refused
    /// with it — the file already says what this run does.
    #[arg(long, value_name = "FILE", conflicts_with_all = [
        "from", "host_profile", "phase", "skip", "only", "module", "with_profile",
        "skip_scripts", "context",
    ], value_hint = clap::ValueHint::FilePath)]
    pub plan: Option<PathArg>,
    /// Config source: git URL on any host, GitHub `owner/repo` shorthand, or local path
    /// to an existing config directory (an existing path wins over the shorthand)
    #[arg(long)]
    pub from: Option<String>,
    /// Bind this machine to the named spec.hostProfiles entry of the --from config
    /// (errors if not found); under --dry-run the entry is used and nothing is recorded
    #[arg(long, value_name = "ENTRY", requires = "from")]
    pub host_profile: Option<String>,
    /// Preview changes without applying
    #[arg(long)]
    pub dry_run: bool,
    /// Apply only a specific phase, optionally scoped to `<phase>.<selector>`
    /// (an owner group — `bootstrap.managers` — or a manager name —
    /// `bootstrap.brew`). Phases: pre-scripts, bootstrap, modules,
    /// packages, system, files, secrets, post-scripts
    #[arg(long, value_parser = PhaseArgValueParser)]
    pub phase: Option<PhaseArg>,
    /// Skip confirmation prompt
    #[arg(from_global)]
    pub yes: bool,
    /// Skip specific items by dot-notation path (e.g., packages.brew.ripgrep, system.sysctl)
    #[arg(long)]
    pub skip: Vec<String>,
    /// Apply only items matching dot-notation paths (e.g., packages, files)
    #[arg(long)]
    pub only: Vec<String>,
    /// Resolve and apply ONLY the named module and its dependencies, isolated
    /// from the active profile (repeatable: --module a --module b applies the
    /// union of both). The profile's schedule-less backups still run first, and
    /// your shell keeps the variables and aliases the profile declares.
    /// Pair with --with-profile to apply the full profile PLUS this module
    /// instead of isolating it.
    #[arg(long)]
    pub module: Vec<String>,
    /// Compose the --module names WITH the full active profile instead of
    /// isolating them. Meaningless — and rejected — without --module.
    #[arg(long)]
    pub with_profile: bool,
    /// Skip all script hooks (pre/post/onChange)
    #[arg(long)]
    pub skip_scripts: bool,
    /// Reconciliation context: apply (default) or reconcile
    #[arg(long, default_value = "apply")]
    pub context: String,
    /// Force every inline lifecycle script to run under this interpreter,
    /// overriding any `shell:` field set on individual entries. File/shebang
    /// scripts are unaffected. Intended for debugging.
    #[arg(long, value_enum)]
    pub shell: Option<ApplyShell>,
    /// How to handle a managed target that already exists as an unmanaged file
    #[arg(long, value_enum, default_value_t = OnConflict::Ask)]
    pub on_conflict: OnConflict,
}

/// What `apply` does with a managed target that already holds an unmanaged
/// file — one the user (or another tool) put there and cfgd has never written.
///
/// The default is [`OnConflict::Ask`], which resolves to a prompt when there is
/// a human at stdin and to [`OnConflict::Backup`] when there is not, so
/// `--yes` keeps meaning "do not stop to ask" rather than "discard my file".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum OnConflict {
    /// Ask per file; falls back to `backup` when nothing can be asked (default)
    #[default]
    Ask,
    /// Copy the existing file to `<target>.cfgd-backup`, then write
    Backup,
    /// Replace the existing file, keeping no copy of it
    Overwrite,
    /// Leave the existing file alone and skip cfgd's write
    Skip,
    /// Abort the apply without touching the file
    Fail,
}

#[derive(Parser, Clone)]
pub struct PlanArgs {
    /// Config source: git URL on any host, GitHub `owner/repo` shorthand, or local path
    /// to an existing config directory (an existing path wins over the shorthand)
    #[arg(long)]
    pub from: Option<String>,
    /// Plan only a specific phase, optionally scoped to `<phase>.<selector>`
    /// (an owner group — `bootstrap.managers` — or a manager name —
    /// `bootstrap.brew`). Phases: pre-scripts, bootstrap, modules,
    /// packages, system, files, secrets, post-scripts
    #[arg(long, value_parser = PhaseArgValueParser)]
    pub phase: Option<PhaseArg>,
    /// Skip specific items by dot-notation path (e.g., packages.brew.ripgrep, system.sysctl)
    #[arg(long)]
    pub skip: Vec<String>,
    /// Plan only items matching dot-notation paths (e.g., packages, files)
    #[arg(long)]
    pub only: Vec<String>,
    /// Resolve and plan ONLY the named module and its dependencies, isolated
    /// from the active profile (repeatable: --module a --module b plans the
    /// union of both). Your shell keeps the variables and aliases the profile
    /// declares. Pair with --with-profile to plan the full profile PLUS this
    /// module instead of isolating it.
    #[arg(long)]
    pub module: Vec<String>,
    /// Compose the --module names WITH the full active profile instead of
    /// isolating them. Meaningless — and rejected — without --module.
    #[arg(long)]
    pub with_profile: bool,
    /// Skip all script hooks (pre/post/onChange)
    #[arg(long)]
    pub skip_scripts: bool,
    /// Reconciliation context: apply (default) or reconcile
    #[arg(long, default_value = "apply")]
    pub context: String,
}

#[derive(Subcommand, Clone)]
pub enum Command {
    /// Initialize a new cfgd configuration repository
    #[command(
        long_about = "Scaffold or clone a cfgd configuration repository.\n\n--from accepts any git URL, a local path, or the GitHub shorthand `owner/repo`.\nAn existing path always wins over the shorthand.\n\n--apply, --apply-profile and --apply-module ask before they change the machine.\nWithout a terminal, or under -o json, pass --yes: without it init exits 1 before\nit clones or writes anything.\n\nExamples:\n  cfgd init\n  cfgd init --from acme/cfgd-config                         # GitHub shorthand\n  cfgd init --from https://github.com/acme/cfgd-config\n  cfgd init --from https://gitlab.example.com/acme/cfgd-config.git\n  cfgd init --from git@git.example.com:acme/cfgd-config.git\n  cfgd init --from ~/existing/config\n  cfgd init ~/cfgd --theme solarized-dark --apply\n  cfgd init --from acme/cfgd-config --apply --yes --on-conflict backup\n  cfgd init --from acme/cfgd-config --host-profile laptop   # bind this machine to an entry"
    )]
    Init {
        /// Directory to initialize (default: current directory)
        #[arg(value_hint = clap::ValueHint::DirPath)]
        path: Option<String>,

        /// Config source: git URL on any host, GitHub `owner/repo` shorthand, or local path
        /// to an existing config directory (an existing path wins over the shorthand)
        #[arg(long)]
        from: Option<String>,

        /// Git branch to clone (default: the remote's default branch)
        #[arg(long)]
        branch: Option<String>,

        /// Config name in metadata (default: directory name)
        #[arg(long)]
        name: Option<String>,

        /// Also apply configuration after scaffolding
        #[arg(long)]
        apply: bool,

        /// Print what this run would clone, create and apply, and change nothing
        #[arg(long)]
        dry_run: bool,

        /// Skip all confirmation prompts (used with --apply)
        #[arg(from_global)]
        yes: bool,

        /// Install daemon service after init
        #[arg(long)]
        install_daemon: bool,

        /// Activate and apply a specific profile (errors if not found); under
        /// spec.hostProfiles it sets the entry this machine runs
        #[arg(long)]
        apply_profile: Option<String>,

        /// Bind this machine to the named spec.hostProfiles entry (errors if not found)
        #[arg(long, value_name = "ENTRY")]
        host_profile: Option<String>,

        /// Apply specific modules (repeatable, errors if not found)
        #[arg(long = "apply-module")]
        apply_modules: Vec<String>,

        /// How to handle a managed target that already exists as an unmanaged file
        #[arg(long, value_enum, default_value_t = OnConflict::Ask)]
        on_conflict: OnConflict,
    },

    /// Apply the configuration (use --dry-run to preview without applying)
    #[command(
        long_about = "Apply the active profile to this machine.\n\n--from accepts any git URL, a local path, or the GitHub shorthand `owner/repo`.\n\n--phase and --skip take a dotted `<phase>[.<selector>]` path: the whole phase,\none owner group within it, or one manager (family-collapsed, e.g. `brew` also\ncovers `brew-tap`/`brew-cask`).\n\n--module resolves and applies ONLY the named module(s) and their dependencies,\nisolated from the active profile — repeat it for several modules. Your shell\nkeeps the variables and aliases the profile declares. Add\n--with-profile to apply the full profile PLUS the named module(s).\n--only module:<name>/--skip module:<name> filter an ALREADY-composed plan by\nowner and never resolve a module of their own — pair with --module to bring an\nout-of-profile module into scope first.\n\n--plan replays the plan `cfgd plan -o json` recorded, with no second planning\npass: the file is the approval, so cfgd refuses it once the config it was\nderived from has changed or another apply has run since it was written.\nEvery selector is refused alongside it — the file already says what this\nrun does.\n\n--on-conflict decides what happens when a managed target already holds a file\ncfgd has never written: ask (default — prompts, or backs up when nothing can be\nasked), backup, overwrite, skip, fail. A target that already holds exactly the\ndesired bytes is left alone under every policy.\n\ncfgd asks before it changes the machine. Without a terminal, or under -o json,\npass --yes: without it a run with something to apply exits 1.\n\nExamples:\n  cfgd apply\n  cfgd apply --dry-run\n  cfgd apply --plan plan.json                                    # replay a recorded plan\n  cfgd apply --phase packages --yes\n  cfgd apply --phase bootstrap.managers --yes                    # one owner group\n  cfgd apply --skip bootstrap.session                            # skip the broadcast half\n  cfgd apply --skip bootstrap.shell                              # env file only, no rc line\n  cfgd apply --skip bootstrap.brew                               # skip one manager\n  cfgd apply --module nettools                                   # nettools + deps, isolated\n  cfgd apply --module nettools --module lpass-tools              # several modules\n  cfgd apply --module nettools --with-profile                    # full profile PLUS nettools\n  cfgd apply --yes --on-conflict backup                          # copy each conflict aside\n  cfgd apply --yes --on-conflict fail                            # refuse to touch strangers\n  cfgd apply --from acme/cfgd-config --yes                       # GitHub shorthand\n  cfgd apply --from acme/cfgd-config --host-profile laptop --yes # bind to an entry\n  cfgd apply --from https://gitlab.example.com/acme/config.git --yes\n  cfgd apply --context reconcile"
    )]
    Apply(ApplyArgs),

    /// Preview the reconciliation plan without applying
    #[command(
        long_about = "Render the reconciliation plan without applying it.\n\n--from accepts any git URL, a local path, or the GitHub shorthand `owner/repo`.\n\n--phase and --skip take a dotted `<phase>[.<selector>]` path: the whole phase,\none owner group within it, or one manager (family-collapsed, e.g. `brew` also\ncovers `brew-tap`/`brew-cask`).\n\n--module resolves and previews ONLY the named module(s) and their dependencies,\nisolated from the active profile — repeat it for several modules. Your shell\nkeeps the variables and aliases the profile declares. Add\n--with-profile to preview the full profile PLUS the named module(s).\n\nExamples:\n  cfgd plan\n  cfgd plan --phase system\n  cfgd plan --phase bootstrap.managers                           # one owner group\n  cfgd plan --skip bootstrap.session                             # skip the broadcast half\n  cfgd plan --skip bootstrap.shell                               # env file only, no rc line\n  cfgd plan --module nettools                                    # nettools + deps, isolated\n  cfgd plan --module nettools --with-profile                     # full profile PLUS nettools\n  cfgd plan --from acme/cfgd-config                              # GitHub shorthand\n  cfgd plan --from https://gitlab.example.com/acme/config.git\n  cfgd plan --skip packages.brew --only files"
    )]
    Plan(PlanArgs),

    /// Show configuration status and drift
    #[command(
        long_about = "Show apply status, drift, and pending decisions.\n\nThe display reflects recorded drift (from the daemon or a prior verify/diff/status --scan).\n--scan instead performs a live, read-only drift scan of this machine right now and\nfolds its findings into the display. --exit-code implies --scan (so CI gating works\neven on a host with no daemon and no prior scan) and additionally exits:\n  0  no drift detected\n  1  runtime error\n  5  drift detected\n\n--module shows one module: counts plus the drift a scan found. `-o wide` replaces\nthose counts with the itemized inventories (packages, files, env, aliases), each row\ncarrying its own verdict. --show-values renders those same inventories with the\ndeclared env values, and implies `-o wide`. Nothing checks a module's script after the\nrun that executes it, so `cfgd module show` lists them and this command does not.\n\nExamples:\n  cfgd status\n  cfgd status --module nettools\n  cfgd status --module nettools -o wide\n  cfgd status --module nettools --show-values\n  cfgd status --scan\n  cfgd status --scan --module nettools\n  cfgd status --exit-code"
    )]
    Status {
        /// Show status for a specific module (no profile required)
        #[arg(long)]
        module: Option<String>,
        /// Perform a live, read-only drift scan and fold its findings into the display
        #[arg(long)]
        scan: bool,
        /// Exit 5 when drift is detected (for CI gating); implies --scan
        #[arg(long = "exit-code", short = 'e')]
        exit_code: bool,
        #[arg(long, help = SHOW_VALUES_HELP, conflicts_with = "mask_env_values")]
        show_values: bool,
        /// Retired: `cfgd status` no longer lists scripts.
        #[arg(short = 's', long = "show-scripts", hide = true)]
        show_scripts: bool,
        /// Retired: the itemized view is `-o wide`.
        #[arg(short = 'a', long = "show-all", hide = true)]
        show_all: bool,
    },

    /// Show detailed diffs
    #[command(
        long_about = "Show line-level diffs between desired and actual state.\n\nWith --exit-code, exit codes are:\n  0  no drift detected\n  1  runtime error\n  5  drift detected\n\nExamples:\n  cfgd diff\n  cfgd diff --module nettools\n  cfgd diff --exit-code"
    )]
    Diff {
        /// Show diff for a specific module only
        #[arg(long)]
        module: Option<String>,
        /// Exit 5 when drift is detected (for CI gating)
        #[arg(long = "exit-code", short = 'e')]
        exit_code: bool,
    },

    /// Show apply history
    #[command(
        long_about = "Show history of past apply operations.\n\nExamples:\n  cfgd log\n  cfgd log -n 50\n  cfgd log --show-output 42"
    )]
    Log {
        /// Number of entries to show
        #[arg(long, short = 'n', default_value = "20")]
        limit: u32,
        /// Show captured script output for a specific apply ID
        #[arg(long)]
        show_output: Option<i64>,
    },

    /// Sync with remote
    #[command(
        long_about = "Pull the config repo and every configured source, and report what changed.\n\nNothing on the machine changes until `cfgd apply` runs.\n\nExamples:\n  cfgd sync"
    )]
    Sync,

    /// Pull remote changes
    #[command(
        long_about = "Pull remote changes for the config repo without applying.\n\nExamples:\n  cfgd pull"
    )]
    Pull,

    /// Manage the daemon
    #[command(
        long_about = "Run or manage the cfgd reconciliation daemon.\n\nExamples:\n  cfgd daemon               # run in foreground (default)\n  cfgd daemon status\n  cfgd daemon install       # install as a system service\n  cfgd daemon uninstall"
    )]
    Daemon {
        #[command(subcommand)]
        command: Option<DaemonCommand>,
    },

    /// Manage secrets
    #[command(
        long_about = "Encrypt, decrypt, and edit SOPS-managed secret files.\n\nExamples:\n  cfgd secret init\n  cfgd secret encrypt secrets.yaml\n  cfgd secret edit secrets.yaml\n  cfgd secret decrypt secrets.yaml"
    )]
    Secret {
        #[command(subcommand)]
        command: SecretCommand,
    },

    /// Manage profiles
    #[command(
        long_about = "List, inspect, and switch between profiles.\n\nExamples:\n  cfgd profile list\n  cfgd profile use laptop\n  cfgd profile show server\n  cfgd profile delete old --ignore-not-found\n  cfgd profile migrate --all"
    )]
    Profile {
        #[command(subcommand)]
        command: ProfileCommand,
    },

    /// Verify all managed resources match desired state
    #[command(
        long_about = "Verify managed state matches the applied profile.\n\nWith --exit-code, exit codes are:\n  0  all resources match desired state\n  1  runtime error\n  5  one or more resources do not match (drift)\n\nExamples:\n  cfgd verify\n  cfgd verify --module nettools\n  cfgd verify --exit-code"
    )]
    Verify {
        /// Verify only a specific module (no profile required)
        #[arg(long)]
        module: Option<String>,
        /// Exit 5 when any resource does not match desired state (for CI gating)
        #[arg(long = "exit-code", short = 'e')]
        exit_code: bool,
    },

    /// Check system health and dependencies
    #[command(
        long_about = "Diagnose environment prerequisites, tool versions, and config validity.\n\nChecks what cfgd needs in order to run here: config validity, required tools, secret backends, declared package managers, module resolution, profile layout, and cfgd's own state store. It does not compare your managed files, env vars or system settings against the machine — run `cfgd diff` or `cfgd status` for that.\n\nWith --fix, every required tool a check reports missing is installed through the package manager this host already has, and the report then states what is there afterwards.\n\nExamples:\n  cfgd doctor\n  cfgd doctor --fix\n  cfgd --output json doctor"
    )]
    Doctor {
        /// Install every required tool a check reports missing
        #[arg(long)]
        fix: bool,
    },

    /// Show the directory roots cfgd reads and writes
    #[command(
        long_about = "Print the resolved config, state, cache, and runtime directories, their source (flag/env/default), and the files cfgd owns in each.\n\nExamples:\n  cfgd paths\n  cfgd --output json paths"
    )]
    Paths,

    /// Manage modules
    #[command(
        long_about = "Create, inspect, push, and manage modules.\n\nA registry URL may be any git URL, or the GitHub shorthand `owner/repo`.\n\nExamples:\n  cfgd module list\n  cfgd module push ./my-module --artifact ghcr.io/me/my-module:1.0.0\n  cfgd module registry add my-org/cfgd-modules                                    # GitHub shorthand\n  cfgd module registry add https://github.com/my-org/cfgd-modules --name my-org\n  cfgd module registry add https://gitlab.example.com/my-org/cfgd-modules.git --name my-org\n  cfgd module delete old --ignore-not-found"
    )]
    Module {
        #[command(subcommand)]
        command: ModuleCommand,
    },

    /// Manage config sources
    #[command(
        long_about = "Subscribe to, override, or remove upstream config sources.\n\nA source URL may be any git URL, or the GitHub shorthand `owner/repo`.\n\nExamples:\n  cfgd source add team/config --priority 700                       # GitHub shorthand\n  cfgd source add https://github.com/team/config --priority 700\n  cfgd source add https://gitlab.example.com/team/config.git\n  cfgd source add git@git.example.com:team/config.git\n  cfgd source add team/config --require-signed-commits            # demand a signed HEAD\n  cfgd source list\n  cfgd source update team --require-signed-commits               # start demanding one\n  cfgd source update team --no-require-signed-commits            # stop demanding one\n  cfgd source update team --allow-scripts\n  cfgd source replace team team/config-v2\n  cfgd source override team set env.EDITOR vim\n  cfgd source remove team --keep-all\n  cfgd source remove team --ignore-not-found"
    )]
    Source {
        #[command(subcommand)]
        command: SourceCommand,
    },

    /// Run declarative backups (`spec.backups[]`)
    #[command(
        long_about = "Run, inspect, restore, or roll back declarative backups declared in `spec.backups[]`.\n\nA schedule-less backup (no `schedule`) also runs automatically at the start of `cfgd apply`, before anything is changed (skipped in --dry-run). A scheduled backup runs on the daemon's timer, and on demand via this command.\n\n`backup restore` overlays a snapshot back onto the backup's source, leaving a safety copy of the current contents beside it first (skipped when --to points outside the source). `backup rollback` puts that safety copy back.\n\nExamples:\n  cfgd backup run\n  cfgd backup run notes-db\n  cfgd backup list\n  cfgd backup list notes-db --snapshots\n  cfgd backup restore notes-db\n  cfgd backup restore notes-db --at 20260730T120000Z\n  cfgd backup restore notes-db --to /tmp/inspect --yes\n  cfgd backup rollback\n  cfgd backup rollback notes-db --yes\n  cfgd backup gc\n  cfgd backup gc notes-db\n  cfgd --output json backup list"
    )]
    Backup {
        #[command(subcommand)]
        command: BackupCommand,
    },

    /// Check for and install updates
    #[command(
        long_about = "Check for, download, and install a newer cfgd release.\n\nWith --check, exit codes are:\n  0  already at latest version\n  1  network / IO error\n  2  update available (action needed, not an error)\n\ncfgd downloads the release archive and verifies its `<archive>.sha256`\nchecksum. When the `cosign` CLI is installed and the release attaches a\ncosign bundle, it also verifies the keyless cosign signature over that\nchecksum — proving the artifact came from cfgd's GitHub release workflow\n(Sigstore: Fulcio certificate + OIDC identity, recorded in the Rekor\ntransparency log; no public key to distribute). If cosign is missing or no\nbundle is attached, verification falls back to SHA256-only with a loud\nwarning (the human warning surfaces it, but a structured-output consumer\nmight miss it). Pass --require-cosign (or set CFGD_REQUIRE_COSIGN=1) to fail\nthe upgrade instead of falling back — recommended for unattended / CI\nupdates where a tampered GitHub asset would otherwise pass.\n\nExamples:\n  cfgd upgrade\n  cfgd upgrade --check\n  cfgd upgrade --require-cosign\n  CFGD_REQUIRE_COSIGN=1 cfgd upgrade"
    )]
    Upgrade {
        /// Only check if an update is available (exit 0 = current, exit 2 = update available, exit
        /// 1 = error)
        #[arg(long)]
        check: bool,

        /// Fail the upgrade if cosign signature verification cannot be performed
        /// (missing cosign bundle, or cosign CLI not installed)
        /// instead of falling back to SHA256-only.
        #[arg(long, env = CFGD_REQUIRE_COSIGN_ENV)]
        require_cosign: bool,
    },

    /// Accept or reject pending source decisions
    #[command(
        long_about = "Accept or reject pending decisions from subscribed sources.\n\nWith no arguments, lists the pending decisions without resolving anything.\n\nExamples:\n  cfgd decide\n  cfgd decide accept packages.brew.ripgrep\n  cfgd decide reject --source team\n  cfgd decide accept --all"
    )]
    Decide {
        /// Action: accept or reject. Omit to list pending decisions
        #[arg(value_enum)]
        action: Option<DecideAction>,

        /// Resource path to decide on (e.g. packages.brew.k9s). Omit for batch operations.
        #[arg(conflicts_with_all = ["source", "all"])]
        resource: Option<String>,

        /// Apply decision to all pending items from this source
        #[arg(long, conflicts_with = "all")]
        source: Option<String>,

        /// Apply decision to all pending items
        #[arg(long)]
        all: bool,
    },

    /// Show schema and field documentation for cfgd resource types
    #[command(
        long_about = "Render schema + field docs for a cfgd resource type.\n\nExamples:\n  cfgd explain module\n  cfgd explain profile.spec.packages --recursive"
    )]
    Explain {
        /// Resource type or field path (e.g., "module", "profile.spec.packages")
        #[arg(value_hint = clap::ValueHint::Other)]
        resource: Option<String>,

        /// Show all fields expanded recursively
        #[arg(long)]
        recursive: bool,
    },

    /// Author and validate MachineConfig CRD documents
    // `name` pins the one-word noun (the registry kind lower-cased); clap would
    // otherwise kebab-case the variant to `machine-config`, diverging from the
    // `cfgd <kind> validate` surface the skill teaches.
    #[command(
        name = "machineconfig",
        long_about = "Work with MachineConfig CRD documents (the cluster-side per-machine config resource).\n\nExamples:\n  cfgd machineconfig validate machineconfig.yaml\n  cat machineconfig.yaml | cfgd machineconfig validate -\n  cfgd machineconfig validate mc.yaml -o json"
    )]
    MachineConfig {
        #[command(subcommand)]
        command: MachineConfigCommand,
    },

    /// Author and validate ConfigPolicy CRD documents
    #[command(
        name = "configpolicy",
        long_about = "Work with ConfigPolicy CRD documents (namespaced config-convergence policy).\n\nExamples:\n  cfgd configpolicy validate configpolicy.yaml\n  cat configpolicy.yaml | cfgd configpolicy validate -\n  cfgd configpolicy validate cp.yaml -o json"
    )]
    ConfigPolicy {
        #[command(subcommand)]
        command: ConfigPolicyCommand,
    },

    /// Author and validate ClusterConfigPolicy CRD documents
    #[command(
        name = "clusterconfigpolicy",
        long_about = "Work with ClusterConfigPolicy CRD documents (cluster-scoped config-convergence policy).\n\nExamples:\n  cfgd clusterconfigpolicy validate clusterconfigpolicy.yaml\n  cat clusterconfigpolicy.yaml | cfgd clusterconfigpolicy validate -\n  cfgd clusterconfigpolicy validate ccp.yaml -o json"
    )]
    ClusterConfigPolicy {
        #[command(subcommand)]
        command: ClusterConfigPolicyCommand,
    },

    /// Install, list, update, or remove agent skills for authoring cfgd resources
    #[command(
        long_about = "Install, list, update, or remove agent skills that teach a coding agent (Claude Code, Gemini, Copilot, Codex, Cursor) how to author cfgd resources.\n\nEach author kind (module, profile, source, machineconfig, configpolicy, clusterconfigpolicy) renders to every detected provider's native skill primitive.\n\nExamples:\n  cfgd skill install module\n  cfgd skill install profile --global\n  cfgd skill install source --provider claude-code --provider gemini\n  cfgd skill ls\n  cfgd skill update --all\n  cfgd skill rm module"
    )]
    Skill {
        #[command(subcommand)]
        command: SkillCommand,
    },

    /// View or edit the cfgd configuration
    #[command(
        long_about = "Show, edit, get, set, unset, or migrate config values.\n\nExamples:\n  cfgd config show\n  cfgd config show --resolved\n  cfgd config ls\n  cfgd config get theme\n  cfgd config set theme dracula\n  cfgd config unset theme\n  cfgd config rm theme\n  cfgd config migrate\n  cfgd config migrate --write"
    )]
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },

    /// Manage user-level CLI aliases stored in cfgd.yaml spec.aliases
    #[command(
        long_about = "Add, remove, show, or list CLI aliases (entries under spec.aliases in cfgd.yaml).\n\nExamples:\n  cfgd alias set greet 'status'\n  cfgd alias ls\n  cfgd alias show greet\n  cfgd alias rm greet"
    )]
    Alias {
        #[command(subcommand)]
        command: AliasCommand,
    },

    /// Manage spec.hostProfiles: which profile each machine runs
    #[command(
        long_about = "List, show, set, delete, bind or unbind entries under spec.hostProfiles in cfgd.yaml. Each entry maps a machine name to a profile; a machine whose short hostname matches an entry (ignoring case) runs that profile and is bound to it on its first writing run.\n\nExamples:\n  cfgd host set laptop work\n  cfgd host ls\n  cfgd host show --resolved\n  cfgd host bind laptop\n  cfgd host unbind\n  cfgd host rm laptop"
    )]
    Host {
        #[command(subcommand)]
        command: HostCommand,
    },

    /// Manage GitHub Actions workflows for config repo releases
    #[command(
        long_about = "Generate or refresh GitHub Actions workflows for releasing config repo modules.\n\nExamples:\n  cfgd workflow generate\n  cfgd workflow generate --force"
    )]
    Workflow {
        #[command(subcommand)]
        command: WorkflowCommand,
    },

    /// Check in with the device gateway and report status
    #[command(
        long_about = "Report compliance status to the device gateway.\n\nExamples:\n  cfgd checkin --server-url https://gateway.example.com\n  CFGD_SERVER_URL=https://gw.example.com cfgd checkin"
    )]
    Checkin {
        /// Device gateway URL
        #[arg(long, env = CFGD_SERVER_URL_ENV)]
        server_url: String,

        /// API key for authentication
        #[arg(long, env = CFGD_API_KEY_ENV)]
        api_key: Option<String>,

        /// Device identifier (defaults to hostname)
        #[arg(long, env = CFGD_DEVICE_ID_ENV)]
        device_id: Option<String>,
    },

    /// Enroll with a device gateway (token or key-based)
    #[command(
        long_about = "Enroll this device with a gateway via bootstrap token or SSH/GPG signing key.\n\nExamples:\n  cfgd enroll --server-url https://gw.example.com --token $BOOTSTRAP\n  cfgd enroll --server-url https://gw.example.com --ssh-key ~/.ssh/id_ed25519\n  cfgd enroll --server-url https://gw.example.com --gpg-key 0xABCDEF"
    )]
    Enroll {
        /// Device gateway URL
        #[arg(long, env = CFGD_SERVER_URL_ENV)]
        server_url: String,

        /// Bootstrap token for token-based enrollment
        #[arg(long, env = CFGD_ENROLL_TOKEN_ENV)]
        token: Option<String>,

        /// SSH key file for signing (default: auto-detect from agent or ~/.ssh/)
        #[arg(long, conflicts_with = "gpg_key", value_hint = clap::ValueHint::FilePath)]
        ssh_key: Option<PathArg>,

        /// GPG key ID for signing
        #[arg(long, conflicts_with = "ssh_key")]
        gpg_key: Option<String>,

        /// Username to enroll as (default: current system user)
        #[arg(long, env = CFGD_ENROLL_USERNAME_ENV)]
        username: Option<String>,
    },

    /// Generate shell completion script
    #[command(
        alias = "completions",
        long_about = "Emit shell-completion script for bash/zsh/fish/elvish/powershell on stdout.\n\nExamples:\n  cfgd completion bash > /etc/bash_completion.d/cfgd\n  cfgd completion zsh > ~/.zfunc/_cfgd"
    )]
    Completion {
        /// Shell to generate completion for
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },

    /// Generate the man page of cfgd or of one of its commands
    #[command(
        long_about = "Emit a roff(7) man page on stdout: the page of cfgd, or of the command named after `man`.\n\nExamples:\n  cfgd man > cfgd.1 && man ./cfgd.1\n  cfgd man > /usr/local/share/man/man1/cfgd.1\n  cfgd man apply > cfgd-apply.1\n  cfgd man module registry add > cfgd-module-registry-add.1"
    )]
    Man {
        /// Command to print the page of, one word per level (default: cfgd itself)
        #[arg(value_name = "COMMAND", value_hint = clap::ValueHint::Other)]
        command: Vec<String>,
    },

    /// AI-guided configuration generation
    #[command(
        long_about = "Generate config fragments (profiles, modules) with an LLM backend.\n\nExamples:\n  cfgd generate                    # scan system and propose full structure\n  cfgd generate module kubectl\n  cfgd generate profile laptop --model claude-opus-5\n  cfgd generate --scan-only --shell zsh --home ~/\n  cfgd generate --yes              # skip confirmation prompts"
    )]
    Generate(generate::GenerateArgs),

    /// Roll back a previous apply by restoring file backups
    #[command(
        long_about = "Restore files to their pre-apply state using captured backups.\n\ncfgd asks before it restores. Without a terminal, or under -o json, pass --yes:\nwithout it the command exits 1 and restores nothing.\n\nExamples:\n  cfgd log\n  cfgd rollback 42 --yes"
    )]
    Rollback {
        /// Apply ID to roll back (from `cfgd log`)
        apply_id: i64,

        /// Skip confirmation prompt
        #[arg(from_global)]
        yes: bool,
    },

    /// Start MCP server for AI editor integration
    #[command(
        name = "mcp-server",
        long_about = "Run an MCP server on stdio for AI/editor tool integration.\n\nExamples:\n  cfgd mcp-server"
    )]
    McpServer,

    /// Compliance status and evidence export
    #[command(
        long_about = "Export or inspect compliance snapshots for audit.\n\nExamples:\n  cfgd compliance export\n  cfgd compliance history --since 7d\n  cfgd compliance diff 42 47"
    )]
    Compliance {
        #[command(subcommand)]
        command: Option<ComplianceCommand>,
    },

    /// Pack a host directory into a standard OCI image and push it to a registry
    #[command(
        long_about = "Pack a local directory into a standard OCI image (mountable as a Kubernetes volume.image) and push it to a registry.\n\nUnlike `cfgd module push`, which uses cfgd-custom media types, `cfgd image pack` emits standard OCI image config and layer media types so the result is mountable via containerd's image volume support.\n\nExamples:\n  cfgd image pack ./config registry.example.com/myapp/config:v1.0.0\n  cfgd image pack ./data ghcr.io/myorg/mydata:latest --platform linux/arm64\n  cfgd image pack ./config ghcr.io/myorg/config:v1.0.0 --sign --attest\n  cfgd image pack ./app ghcr.io/myorg/app:v1.0.0 --label version=1.0.0 --label maintainer=ops"
    )]
    Image {
        #[command(subcommand)]
        command: ImageCommand,
    },
}

/// Subcommands for `cfgd image`.
#[derive(Subcommand, Clone)]
pub enum ImageCommand {
    /// Pack a directory into a standard OCI image and push to a registry
    #[command(
        long_about = "Pack a local directory into a standard OCI image and push it to a registry.\n\nProduces a standard OCI image (linux/amd64 or specified platform) whose single layer contains the directory contents as a gzipped tar archive. The result is mountable as a Kubernetes volume.image via containerd.\n\nExamples:\n  cfgd image pack ./config registry.example.com/myapp/config:v1.0.0\n  cfgd image pack ./data ghcr.io/myorg/mydata:latest --platform linux/arm64\n  cfgd image pack ./config ghcr.io/myorg/config:v1.0.0 --sign\n  cfgd image pack ./app ghcr.io/myorg/app:v1.0.0 --label version=1.0.0 --env APP_MODE=prod"
    )]
    Pack {
        /// Path to the directory to pack into the image
        #[arg(value_hint = clap::ValueHint::DirPath)]
        dir: PathArg,
        /// OCI artifact reference to push to (e.g. ghcr.io/myorg/myapp:v1.0.0)
        artifact: String,
        /// Target platform as os/arch or os/arch/variant (e.g. linux/amd64, linux/arm/v7).
        /// Defaults to host platform.
        #[arg(long, value_parser = platform_value)]
        platform: Option<String>,
        /// Image ENTRYPOINT entries (repeatable; e.g. --entrypoint /bin/sh)
        #[arg(long = "entrypoint", value_name = "ARG")]
        entrypoint: Vec<String>,
        /// Image CMD entries (repeatable; e.g. --cmd -c --cmd "echo hi")
        #[arg(long = "cmd", value_name = "ARG")]
        cmd: Vec<String>,
        /// Image environment variables in KEY=VALUE form (repeatable)
        #[arg(long = "env", value_name = "KEY=VALUE")]
        env: Vec<String>,
        /// Working directory inside the image (sets image config WorkingDir)
        #[arg(long, value_name = "PATH")]
        working_dir: Option<String>,
        /// User inside the image (sets image config User)
        #[arg(long, value_name = "USER")]
        user: Option<String>,
        /// Image config labels in KEY=VALUE form (repeatable)
        #[arg(long = "label", value_name = "KEY=VALUE")]
        label: Vec<String>,
        /// OCI manifest annotations in KEY=VALUE form (repeatable)
        #[arg(long = "annotation", value_name = "KEY=VALUE")]
        annotation: Vec<String>,
        /// Sign the image with cosign after push
        #[arg(long)]
        sign: bool,
        /// Path to cosign private key (omit for keyless signing via Fulcio/Rekor)
        #[arg(long, value_hint = clap::ValueHint::FilePath)]
        key: Option<PathArg>,
        /// Attach SLSA provenance attestation after push
        #[arg(long)]
        attest: bool,
        /// Base image to layer the packed directory on top of (e.g. ghcr.io/org/app:v1)
        #[arg(long, value_name = "REF")]
        base: Option<String>,
        /// Record the resolved digest in an image lockfile for `kubectl cfgd deploy`
        /// (default file: cfgd-images.lock). Pass a path to override.
        #[arg(long, value_name = "FILE", num_args = 0..=1, default_missing_value = crate::cli::image::lockfile::DEFAULT_IMAGE_LOCKFILE, value_hint = clap::ValueHint::FilePath)]
        lock: Option<PathArg>,
    },
}

#[derive(Subcommand, Clone)]
pub enum ComplianceCommand {
    /// Export compliance snapshot to file or stdout
    Export,
    /// Show compliance snapshot history
    History {
        /// Show only snapshots since this duration ago (e.g. 7d, 24h, 30m)
        #[arg(long)]
        since: Option<String>,
    },
    /// Compare two recorded compliance snapshots
    #[command(
        long_about = "Compare two recorded compliance snapshots.\n\nCompares snapshot history out of the state store — it reads nothing off the machine. Run `cfgd diff` to compare the machine against its declared config.\n\nExamples:\n  cfgd compliance diff 42 47\n  cfgd compliance diff 42 47 -o json"
    )]
    Diff {
        /// Base snapshot ID (the reference to compare against)
        #[arg(value_name = "BASE_ID")]
        base_id: i64,
        /// Target snapshot ID (the snapshot being compared)
        #[arg(value_name = "TARGET_ID")]
        target_id: i64,
    },
}

#[derive(Parser, Clone)]
pub struct SourceAddArgs {
    /// Git URL of the source, on any host — or the GitHub shorthand `owner/repo`
    pub url: String,
    /// Name for this source (default: inferred from URL)
    #[arg(long)]
    pub name: Option<String>,
    /// Git branch to subscribe to.
    ///
    /// Deliberately has NO default value: leaving this unset
    /// stores `None` in the source config so downstream syncs resolve against the
    /// remote's current default (via `origin/HEAD`). Only set `--branch` when you
    /// need to pin the subscription to a specific ref.
    #[arg(long)]
    pub branch: Option<String>,
    /// The source's profile to subscribe to. Named `--source-profile` because
    /// the global `--profile` picks this run's own profile.
    #[arg(long = "source-profile", value_name = "PROFILE")]
    pub source_profile: Option<String>,
    /// Accept recommended items
    #[arg(long)]
    pub accept_recommended: bool,
    /// Priority for conflict resolution (default: 500, local config: 1000)
    #[arg(long)]
    pub priority: Option<u32>,
    /// Opt-in to specific items (repeatable)
    #[arg(long = "opt-in")]
    pub opt_in: Vec<String>,
    /// Sync interval (e.g., "30m", "1h", "6h")
    #[arg(long)]
    pub sync_interval: Option<String>,
    /// Reconcile and apply immediately after a refresh that changed this
    /// source, regardless of `daemon.reconcile.driftPolicy`. The decision
    /// policy still applies: an item awaiting a decision stays withheld
    #[arg(long)]
    pub auto_apply: bool,
    /// Pin to a semver version range (e.g., "~1.0", ">=2.0")
    #[arg(long = "pin-version")]
    pub pin_version: Option<String>,
    /// Demand that this source's HEAD commit carry a valid GPG/SSH signature.
    /// Only ever adds strictness — a source whose own manifest already demands
    /// signatures is verified either way
    #[arg(long, action = clap::ArgAction::SetTrue)]
    pub require_signed_commits: bool,
    /// Let this source's lifecycle scripts run even when its own
    /// `constraints.noScripts` would reject them
    #[arg(long, action = clap::ArgAction::SetTrue)]
    pub allow_scripts: bool,
    /// Skip confirmation prompt
    #[arg(from_global)]
    pub yes: bool,
}

#[derive(Subcommand, Clone)]
pub enum SourceCommand {
    /// Subscribe to a config source
    Add(Box<SourceAddArgs>),

    /// List subscribed sources
    #[command(alias = "ls")]
    List,

    /// Show details of a source
    Show {
        /// Source name
        name: String,
        #[arg(long, help = SHOW_VALUES_HELP, conflicts_with = "mask_env_values")]
        show_values: bool,
    },

    /// Remove a source subscription
    #[command(alias = "rm")]
    Remove {
        /// Source name
        name: String,

        /// Keep everything it delivered: packages stay installed, managed only
        /// if declared elsewhere; anything else becomes locally managed
        #[arg(long, conflicts_with = "remove_all")]
        keep_all: bool,

        /// Remove everything it delivered: files now, packages at the next full apply
        #[arg(long, conflicts_with = "keep_all")]
        remove_all: bool,

        /// Skip confirmation prompt (defaults to --keep-all behavior)
        #[arg(from_global)]
        yes: bool,

        /// Exit 0 with a message when the source does not exist (without the flag, exit 6)
        #[arg(long)]
        ignore_not_found: bool,
    },

    /// Update sources (fetch latest)
    Update {
        /// Specific source to update (default: all)
        name: Option<String>,

        /// Demand that this source's HEAD commit carry a valid GPG/SSH signature
        #[arg(long, requires = "name", conflicts_with = "no_require_signed_commits")]
        require_signed_commits: bool,

        /// Stop demanding a signature on this source's HEAD commit. A source
        /// whose own manifest demands one is still verified
        #[arg(long, requires = "name")]
        no_require_signed_commits: bool,

        /// Let this source's lifecycle scripts run even when its own
        /// `constraints.noScripts` would reject them
        #[arg(long, requires = "name", conflicts_with = "no_allow_scripts")]
        allow_scripts: bool,

        /// Stop letting this source's lifecycle scripts run
        #[arg(long, requires = "name")]
        no_allow_scripts: bool,
    },

    /// Override a source's recommendation
    Override {
        /// Source name
        source: String,

        /// Action: set or reject
        #[arg(value_enum)]
        action: SourceOverrideAction,

        /// Resource path (e.g., env.EDITOR, packages.brew.formulae)
        path: String,

        /// Value (for set action)
        value: Option<String>,
    },

    /// Set or view the priority of a source
    Priority {
        /// Source name
        name: String,

        /// New priority value (omit to view current)
        value: Option<u32>,
    },

    /// Replace one source with another
    Replace {
        /// Source to replace
        old_name: String,

        /// Git URL of the new source, on any host — or the GitHub shorthand `owner/repo`
        new_url: String,
    },

    /// Open cfgd-source.yaml in $EDITOR
    Edit,

    /// Create a new cfgd-source.yaml in the current directory
    Create {
        /// Source name
        name: Option<String>,

        /// Description
        #[arg(long)]
        description: Option<String>,

        /// Version string
        #[arg(long)]
        version: Option<String>,
    },

    /// Validate a ConfigSource document against the schema
    Validate {
        /// Path to a ConfigSource YAML document, or `-` to read from stdin
        #[arg(value_hint = clap::ValueHint::FilePath)]
        source: PathArg,
    },
}

#[derive(Subcommand, Clone)]
pub enum BackupCommand {
    /// Run one declarative backup, or every declared backup when name is omitted
    Run {
        /// Backup name (default: run every backup declared in the active profile)
        name: Option<String>,
    },

    /// List declared backups and their last recorded run, or one backup's snapshots
    #[command(alias = "ls")]
    List {
        /// Backup name (default: list every backup declared in the active profile)
        name: Option<String>,

        /// List the named backup's snapshots instead of the backup itself
        #[arg(long, requires = "name")]
        snapshots: bool,
    },

    /// Restore a snapshot back over the backup's source
    #[command(
        long_about = "Restore a snapshot back over the backup's source.\n\nThe newest snapshot is restored unless --at names another one; --at matches a\nfull snapshot name or just the timestamp portion of one. A directory snapshot\nis overlaid, so files present only in the target survive; a target entry whose\nkind differs from the snapshot's is replaced.\n\nA safety copy of the current contents is left beside the source first (the\nsame <path>.cfgd-backup sidecar cfgd leaves beside any file it displaces;\n`cfgd backup rollback` puts it back), unless --to points outside the source (nothing of the\nbackup's is being overwritten) or the source does not exist yet. The unit's preBackup /\npostBackup hooks wrap the whole restore once, with CFGD_OPERATION=restore.\n\ncfgd asks before overwriting live data; --yes (or CFGD_YES=1) skips the prompt,\nand is required without a terminal or under -o json.\n\nExamples:\n  cfgd backup restore notes-db\n  cfgd backup restore notes-db --at 20260730T120000Z\n  cfgd backup restore notes-db --at notes.db.20260730T120000Z\n  cfgd backup restore notes-db --to /tmp/inspect --yes\n  cfgd --output json backup restore notes-db --yes"
    )]
    Restore {
        /// Backup name
        name: String,

        /// Snapshot to restore — its full name, or the timestamp portion of it
        /// (default: the newest snapshot)
        #[arg(long)]
        at: Option<String>,

        /// Restore into this path instead of the backup's source; a path
        /// outside the source leaves the live source untouched and skips the
        /// safety copy
        #[arg(long, value_hint = clap::ValueHint::AnyPath)]
        to: Option<PathArg>,

        /// Skip the confirmation prompt
        #[arg(from_global)]
        yes: bool,
    },

    /// Remove the snapshots a destination change orphaned
    #[command(
        long_about = "Remove the snapshots a `destination:` change left behind.\n\nWhen a backup's `destination:` moves, the snapshots already written under the old\ndirectory fall outside the unit's retention: nothing prunes them, because pruning\nonly ever deletes what is inside the current destination. The next `cfgd backup\nrun` marks each such recorded run `Orphaned` and `cfgd backup gc` collects it —\nremoving the path the state store recorded, then the record itself.\n\nOnly a path cfgd recorded is ever removed. The old destination is never listed, so\nanything you put there yourself is not cfgd's to find and is left alone. A change\nto `namePattern` orphans nothing: retention counts recorded runs, not names, so\nthe old-named snapshots stay inside the destination and age out normally.\n\nWith no name, every backup declared in the active profile is collected.\n\nExamples:\n  cfgd backup gc\n  cfgd backup gc notes-db\n  cfgd --output json backup gc"
    )]
    Gc {
        /// Backup name (default: collect every backup declared in the active profile)
        name: Option<String>,
    },

    /// Put a backup's pre-restore copy back over its source
    #[command(
        long_about = "Put the copy a restore (or an apply) left beside a backup's source back over it.\n\nEvery time cfgd displaces a file it copies the current contents aside first, as\nthe <path>.cfgd-backup sidecar beside them; `backup restore` leaves one before\nit overlays a snapshot. A rollback puts the newest such copy back, which is how\na restore of the wrong snapshot is undone. One copy is retained per source, so\na rollback always undoes the most recent displacement.\n\nWith no name, lists the backups that have a copy to put back and leaves the\nmachine alone.\n\nThe unit's preBackup / postBackup hooks wrap the rollback once, with\nCFGD_OPERATION=rollback. The contents the rollback displaces are copied aside\nfirst, as their own sidecar, so a rollback is itself reversible: rolling back\ntwice returns the source to where it started.\n\ncfgd asks before overwriting live data; --yes (or CFGD_YES=1) skips the prompt,\nand is required without a terminal or under -o json.\n\nExamples:\n  cfgd backup rollback\n  cfgd backup rollback notes-db\n  cfgd backup rollback notes-db --yes\n  cfgd --output json backup rollback"
    )]
    Rollback {
        /// Backup name (default: list every backup that has a copy to put back)
        name: Option<String>,

        /// Skip the confirmation prompt
        #[arg(from_global)]
        yes: bool,
    },
}

#[derive(Subcommand, Clone)]
pub enum DaemonCommand {
    /// Run daemon in foreground (default when no subcommand given)
    Run,
    /// Install as a system service (launchd on macOS, systemd on Linux, Windows Service on Windows)
    Install,
    /// Uninstall the system service
    Uninstall,
    /// Show daemon status
    Status,
    /// Run as a Windows Service (called by SCM, not directly by users)
    #[clap(hide = true)]
    Service {
        /// Mirror tracing events into the Windows Event Log. `daemon install`
        /// bakes this into the service binPath when `daemon.windowsEventLog:
        /// true`; the SCM-launched process reads it back from argv
        /// (`event_log_requested`). Declared here so that argv parses instead
        /// of dying at clap validation before the service dispatcher runs.
        #[arg(long, hide = true)]
        enable_event_log: bool,
    },
}

#[derive(Subcommand, Clone)]
pub enum SecretCommand {
    /// Encrypt a file
    Encrypt {
        /// File to encrypt
        #[arg(value_hint = clap::ValueHint::FilePath)]
        file: PathArg,
    },
    /// Decrypt a file
    Decrypt {
        /// File to decrypt
        #[arg(value_hint = clap::ValueHint::FilePath)]
        file: PathArg,
    },
    /// Edit an encrypted file
    Edit {
        /// File to edit
        #[arg(value_hint = clap::ValueHint::FilePath)]
        file: PathArg,
    },
    /// Initialize age key and .sops.yaml
    Init,
}

#[derive(Subcommand, Clone)]
pub enum ConfigCommand {
    /// Show the current cfgd configuration (alias: ls)
    #[command(alias = "ls")]
    Show {
        #[arg(long, help = RESOLVED_HELP)]
        resolved: bool,
    },
    /// Open cfgd.yaml in $EDITOR
    Edit,
    /// Get a config value by dotted key path (e.g., theme, daemon.reconcile.interval)
    Get {
        /// Dotted key path using YAML field names
        key: String,
    },
    /// Set a config value by dotted key path
    Set {
        /// Dotted key path using YAML field names
        key: String,
        /// Value to set
        value: String,
    },
    /// Remove a config value (resets to default) (alias: rm)
    #[command(alias = "rm")]
    Unset {
        /// Dotted key path to remove
        key: String,
    },
    /// Bring cfgd.yaml up to the schema this build reads
    #[command(
        long_about = "Report the fields this build's schema carries that cfgd.yaml does not declare, and materialize them under --write.\n\nExamples:\n  cfgd config migrate\n  cfgd config migrate --write"
    )]
    Migrate {
        /// Write the alignment to cfgd.yaml (without this, the pending
        /// changes are reported and nothing is written)
        #[arg(long)]
        write: bool,
    },
}

#[derive(Subcommand, Clone)]
pub enum WorkflowCommand {
    /// Generate or regenerate GitHub Actions workflows for releases
    Generate {
        /// Overwrite existing workflow files (the global --yes / CFGD_YES also overwrites)
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand, Clone)]
pub enum AliasCommand {
    /// Add or update an alias (alias: add)
    #[command(alias = "add")]
    Set {
        /// Alias name
        name: String,
        /// Command string the alias expands to (e.g. "profile update --file")
        command: String,
    },
    /// Show the command for a single alias
    Show {
        /// Alias name
        name: String,
    },
    /// List all configured aliases (alias: ls)
    #[command(alias = "ls")]
    List,
    /// Delete an alias (alias: rm)
    #[command(alias = "rm")]
    Delete {
        /// Alias name
        name: String,
    },
}

#[derive(Subcommand, Clone)]
pub enum HostCommand {
    /// List the hostProfiles entries and the one this machine is bound to (alias: ls)
    #[command(alias = "ls")]
    List,
    /// Show the entry this machine runs
    Show {
        #[arg(long, help = RESOLVED_HELP)]
        resolved: bool,
    },
    /// Create or update an entry (alias: add)
    #[command(alias = "add")]
    Set {
        /// Entry name: a short hostname, letters, digits and '-' only
        name: String,
        /// Profile the entry runs; must exist in this config's profiles/
        #[arg(value_name = "PROFILE")]
        entry_profile: String,
    },
    /// Delete an entry (alias: rm)
    #[command(alias = "rm")]
    Delete {
        /// Entry name
        name: String,
    },
    /// Bind this machine to an entry, whatever its hostname
    Bind {
        /// Entry name
        name: String,
    },
    /// Unbind this machine, so it runs spec.profile
    Unbind,
}

#[derive(Parser, Clone)]
#[allow(rustdoc::invalid_html_tags)]
pub struct ProfileCreateArgs {
    /// Profile name
    pub name: String,
    /// Inherit from other profiles (repeatable)
    #[arg(long = "inherit")]
    pub inherits: Vec<String>,
    /// Modules to include (repeatable)
    #[arg(long = "module")]
    pub modules: Vec<String>,
    /// Packages to include: <manager>[.<list>]:<name>, or a bare name for the
    /// platform's native manager (repeatable, e.g. --package curl, --package
    /// brew:curl, --package brew.taps:tj-smith47/tap)
    #[arg(long = "package")]
    pub packages: Vec<String>,
    /// Environment variables as key=value (repeatable)
    #[arg(long = "env")]
    pub env: Vec<String>,
    /// Shell aliases as name=command (repeatable)
    #[arg(long = "alias")]
    pub aliases: Vec<String>,
    /// System settings as key=value (repeatable)
    #[arg(long = "system")]
    pub system: Vec<String>,
    /// Files to manage (repeatable). Use <path> to adopt in place, or <source>:<target> for
    /// explicit mapping.
    #[arg(long = "file")]
    pub files: Vec<String>,
    /// Mark all --file entries as private (local-only, excluded from git).
    #[arg(long = "private-files")]
    pub private: bool,
    /// Secrets as source:target (repeatable, e.g. --secret secrets/api-key.enc:~/.config/app/key)
    #[arg(long = "secret")]
    pub secrets: Vec<String>,
    /// Pre-apply scripts (repeatable)
    #[arg(long = "pre-apply")]
    pub pre_apply: Vec<String>,
    /// Post-apply scripts (repeatable)
    #[arg(long = "post-apply")]
    pub post_apply: Vec<String>,
    /// Pre-reconcile scripts (repeatable)
    #[arg(long = "pre-reconcile")]
    pub pre_reconcile: Vec<String>,
    /// Post-reconcile scripts (repeatable)
    #[arg(long = "post-reconcile")]
    pub post_reconcile: Vec<String>,
    /// On-change scripts (repeatable)
    #[arg(long = "on-change")]
    pub on_change: Vec<String>,
    /// On-drift scripts (repeatable)
    #[arg(long = "on-drift")]
    pub on_drift: Vec<String>,
}

#[derive(Parser, Clone)]
#[allow(rustdoc::invalid_html_tags)]
pub struct ProfileUpdateArgs {
    /// Profile name (default: active profile)
    pub name: Option<String>,
    /// Inherited profiles (repeatable, prefix with - to remove)
    #[arg(long = "inherit", allow_hyphen_values = true)]
    pub inherits: Vec<String>,
    /// Modules (repeatable, prefix with - to remove)
    #[arg(long = "module", allow_hyphen_values = true)]
    pub modules: Vec<String>,
    /// Packages: <manager>[.<list>]:<name>, or a bare name for the platform's
    /// native manager (repeatable, prefix with - to remove, e.g. --package
    /// brew:jq --package brew.casks:firefox --package -brew:old)
    #[arg(long = "package", allow_hyphen_values = true)]
    pub packages: Vec<String>,
    /// Files (repeatable, prefix with - to remove by target path)
    #[arg(long = "file", allow_hyphen_values = true)]
    pub files: Vec<String>,
    /// Env vars as KEY=VALUE (repeatable, prefix with - to remove by key —
    /// removing takes every platform variant of that key)
    #[arg(long = "env", allow_hyphen_values = true)]
    pub env: Vec<String>,
    /// Shell aliases as name=command (repeatable, prefix with - to remove by
    /// name — removing takes every platform variant of that name)
    #[arg(long = "alias", allow_hyphen_values = true)]
    pub aliases: Vec<String>,
    /// System settings as key=value (repeatable, prefix with - to remove by key)
    #[arg(long = "system", allow_hyphen_values = true)]
    pub system: Vec<String>,
    /// Secrets as source:target (repeatable, prefix with - to remove by target)
    #[arg(long = "secret", allow_hyphen_values = true)]
    pub secrets: Vec<String>,
    /// Pre-apply scripts (repeatable, prefix with - to remove)
    #[arg(long = "pre-apply", allow_hyphen_values = true)]
    pub pre_apply: Vec<String>,
    /// Post-apply scripts (repeatable, prefix with - to remove)
    #[arg(long = "post-apply", allow_hyphen_values = true)]
    pub post_apply: Vec<String>,
    /// Pre-reconcile scripts (repeatable, prefix with - to remove)
    #[arg(long = "pre-reconcile", allow_hyphen_values = true)]
    pub pre_reconcile: Vec<String>,
    /// Post-reconcile scripts (repeatable, prefix with - to remove)
    #[arg(long = "post-reconcile", allow_hyphen_values = true)]
    pub post_reconcile: Vec<String>,
    /// On-change scripts (repeatable, prefix with - to remove)
    #[arg(long = "on-change", allow_hyphen_values = true)]
    pub on_change: Vec<String>,
    /// On-drift scripts (repeatable, prefix with - to remove)
    #[arg(long = "on-drift", allow_hyphen_values = true)]
    pub on_drift: Vec<String>,
    /// Mark all --file entries as private (local-only, excluded from git).
    #[arg(long = "private-files")]
    pub private: bool,
    /// Skip confirmation prompt (for non-interactive use)
    #[arg(from_global)]
    pub yes: bool,
    /// Allow unsigned modules even when require-signatures is enabled
    #[arg(long)]
    pub allow_unsigned: bool,
}

#[derive(Subcommand, Clone)]
pub enum ProfileCommand {
    /// List available profiles
    #[command(alias = "ls")]
    List,
    /// Switch to a different profile (alias: use)
    #[command(alias = "use")]
    Switch {
        /// Profile name
        name: String,
    },
    /// Show what a profile declares: its inherits chain and its own spec
    Show {
        /// Profile name (default: active profile)
        name: Option<String>,
        #[arg(long, help = RESOLVED_HELP)]
        resolved: bool,
        #[arg(long, help = SHOW_VALUES_HELP, conflicts_with = "mask_env_values")]
        show_values: bool,
    },
    /// Create a new profile
    Create(Box<ProfileCreateArgs>),
    /// Modify an existing profile
    Update(Box<ProfileUpdateArgs>),
    /// Open a profile in $EDITOR
    Edit {
        /// Profile name
        name: String,
    },
    /// Delete a profile
    #[command(alias = "rm")]
    Delete {
        /// Profile name
        name: String,
        /// Skip confirmation prompt
        #[arg(from_global)]
        yes: bool,
        /// Exit 0 with a message when the profile does not exist (without the flag, exit 6)
        #[arg(long)]
        ignore_not_found: bool,
    },
    /// Validate a Profile document against the schema
    Validate {
        /// Path to a Profile YAML document, or `-` to read from stdin
        #[arg(value_hint = clap::ValueHint::FilePath)]
        source: PathArg,
    },
    /// Migrate legacy flat profiles to the canonical bundle layout
    #[command(
        long_about = "Move a legacy flat profile manifest (profiles/<name>.yaml) into the canonical bundle layout (profiles/<name>/profile.yaml). The bundle directory may already exist holding files/ — the manifest joins its payload.\n\nUses 'git mv' when the config directory is a git work tree (preserving history), a plain rename otherwise. Profile references are by name, so no manifest content changes.\n\nExamples:\n  cfgd profile migrate work\n  cfgd profile migrate --all\n  cfgd profile migrate --all --dry-run\n  cfgd profile migrate work --yes"
    )]
    Migrate {
        /// Profile name (or use --all)
        #[arg(required_unless_present = "all", conflicts_with = "all")]
        name: Option<String>,
        /// Migrate every legacy profile
        #[arg(long)]
        all: bool,
        /// Print the move plan without changing anything
        #[arg(long)]
        dry_run: bool,
        /// Skip confirmation prompt
        #[arg(from_global)]
        yes: bool,
    },
}

#[derive(Parser, Clone)]
#[allow(rustdoc::invalid_html_tags)]
pub struct ModuleCreateArgs {
    /// Module name
    pub name: String,
    /// Module description
    #[arg(long)]
    pub description: Option<String>,
    /// Dependencies on other modules (repeatable)
    #[arg(long = "depends")]
    pub depends: Vec<String>,
    /// Packages to include: <manager>[.<list>]:<name>, or a bare name for the
    /// platform's native manager (repeatable, e.g. --package brew.casks:firefox)
    #[arg(long = "package")]
    pub packages: Vec<String>,
    /// Files to import (repeatable). Use <path> to adopt in place, or <source>:<target> for
    /// explicit mapping.
    #[arg(long = "file")]
    pub files: Vec<String>,
    /// Mark all --file entries as private (local-only, excluded from git).
    #[arg(long = "private-files")]
    pub private: bool,
    /// Environment variables as KEY=VALUE (repeatable)
    #[arg(long = "env")]
    pub env: Vec<String>,
    /// Shell aliases as name=command (repeatable)
    #[arg(long = "alias")]
    pub aliases: Vec<String>,
    /// Post-apply scripts (repeatable)
    #[arg(long = "post-apply")]
    pub post_apply: Vec<String>,
    /// Helm-style overrides: package.<name>.<field>=<value>
    #[arg(long = "set")]
    pub sets: Vec<String>,
    /// Apply the module immediately after creating it
    #[arg(long)]
    pub apply: bool,
    /// Skip confirmation prompts (used with --apply)
    #[arg(from_global)]
    pub yes: bool,
}

#[derive(Parser, Clone)]
#[allow(rustdoc::invalid_html_tags)]
pub struct ModuleUpdateArgs {
    /// Module name
    pub name: String,
    /// Packages: <manager>[.<list>]:<name>, or a bare name for the platform's
    /// native manager (repeatable, prefix with - to remove)
    #[arg(long = "package", allow_hyphen_values = true)]
    pub packages: Vec<String>,
    /// Files (repeatable, prefix with - to remove by target path)
    #[arg(long = "file", allow_hyphen_values = true)]
    pub files: Vec<String>,
    /// Env vars as KEY=VALUE (repeatable, prefix with - to remove by key —
    /// removing takes every platform variant of that key)
    #[arg(long = "env", allow_hyphen_values = true)]
    pub env: Vec<String>,
    /// Shell aliases as name=command (repeatable, prefix with - to remove by
    /// name — removing takes every platform variant of that name)
    #[arg(long = "alias", allow_hyphen_values = true)]
    pub aliases: Vec<String>,
    /// Dependencies (repeatable, prefix with - to remove)
    #[arg(long = "depends", allow_hyphen_values = true)]
    pub depends: Vec<String>,
    /// Post-apply scripts (repeatable, prefix with - to remove)
    #[arg(long = "post-apply", allow_hyphen_values = true)]
    pub post_apply: Vec<String>,
    /// Mark all --file entries as private (local-only, excluded from git).
    #[arg(long = "private-files")]
    pub private: bool,
    /// Set description
    #[arg(long)]
    pub description: Option<String>,
    /// Helm-style overrides: package.<name>.<field>=<value>
    #[arg(long = "set")]
    pub sets: Vec<String>,
}

#[derive(Subcommand, Clone)]
pub enum ModuleCommand {
    /// List available modules and their status
    #[command(alias = "ls")]
    List,
    /// Show what a module declares: packages, files, env, aliases, scripts
    Show {
        /// Module name
        name: String,
        #[arg(long, help = RESOLVED_HELP)]
        resolved: bool,
        #[arg(long, help = SHOW_VALUES_HELP, conflicts_with = "mask_env_values")]
        show_values: bool,
        /// Show each script's full body (default: its first line)
        #[arg(long = "show-scripts", short = 's')]
        show_scripts: bool,
        /// Both --show-values and --show-scripts
        #[arg(long = "show-all", short = 'a')]
        show_all: bool,
    },
    /// Create a new local module
    #[command(
        long_about = "Create a new local module.\n\n--apply asks before it changes the machine. Without a terminal, or under\n-o json, pass --yes: without it the command exits 1 and creates nothing.\n\nExamples:\n  cfgd module create nvim --package neovim\n  cfgd module create nvim --package neovim --apply --yes"
    )]
    Create(Box<ModuleCreateArgs>),
    /// Modify an existing local module (add/remove packages, files, deps; --set overrides)
    Update(Box<ModuleUpdateArgs>),
    /// Open a module's module.yaml in $EDITOR
    Edit {
        /// Module name
        name: String,
    },
    /// Delete a local module
    #[command(alias = "rm")]
    Delete {
        /// Module name
        name: String,
        /// Skip confirmation prompt
        #[arg(from_global)]
        yes: bool,
        /// Also remove files deployed by this module to target locations
        #[arg(long)]
        purge: bool,
        /// Exit 0 with a message when the module does not exist (without the flag, exit 6)
        #[arg(long)]
        ignore_not_found: bool,
    },
    /// Upgrade a remote module to a new version
    Upgrade {
        /// Module name (must be a locked remote module)
        name: String,
        /// New ref to pin to (tag or commit SHA)
        #[arg(long)]
        ref_: Option<String>,
        /// Skip confirmation prompt (for non-interactive use)
        #[arg(from_global)]
        yes: bool,
        /// Allow unsigned modules even when require-signatures is enabled
        #[arg(long)]
        allow_unsigned: bool,
    },
    /// Search module registries for available modules
    Search {
        /// Search query
        query: String,
    },
    /// Manage module registries (searchable indexes of reusable modules)
    Registry {
        #[command(subcommand)]
        command: ModuleRegistryCommand,
    },
    /// Export a module to another format
    Export {
        /// Module name
        name: String,
        /// Export format (renamed from --format to avoid shadowing the global -o / --output)
        #[arg(long = "as", value_name = "FORMAT", value_enum)]
        as_format: ExportFormat,
        /// Directory to write exported files (default: current directory)
        #[arg(long, value_hint = clap::ValueHint::DirPath)]
        dir: Option<PathArg>,
    },
    /// Push a module directory to an OCI registry as an artifact
    Push {
        /// Path to the module directory (must contain module.yaml)
        #[arg(value_hint = clap::ValueHint::DirPath)]
        dir: PathArg,
        /// OCI artifact reference (e.g. ghcr.io/myorg/mymodule:v1.0.0)
        #[arg(long)]
        artifact: String,
        /// Platform the module is built for (default: this host's OS/arch)
        #[arg(long, value_parser = platform_value)]
        platform: Option<String>,
        /// After push, apply a Module CRD to the cluster referencing the artifact
        #[arg(long)]
        apply: bool,
        /// Sign the artifact with cosign after push
        #[arg(long)]
        sign: bool,
        /// Path to cosign private key (omit for keyless signing via Fulcio/Rekor)
        #[arg(long, value_hint = clap::ValueHint::FilePath)]
        key: Option<PathArg>,
        /// Attach SLSA provenance attestation after push
        #[arg(long)]
        attest: bool,
    },
    /// Pull a module from an OCI registry
    Pull {
        /// OCI artifact reference (e.g. ghcr.io/myorg/mymodule:v1.0.0)
        #[arg(name = "ref")]
        artifact_ref: String,
        /// Directory to extract the module into
        #[arg(long, value_hint = clap::ValueHint::DirPath)]
        dir: PathArg,
        /// Platform to pull out of a multi-platform artifact (default: this host's OS/arch)
        #[arg(long, value_parser = platform_value)]
        platform: Option<String>,
        /// Require a cosign signature on the artifact
        #[arg(long)]
        require_signature: bool,
        /// Verify SLSA provenance attestation on the artifact
        #[arg(long = "verify-attest", alias = "verify-attestation")]
        verify_attestation: bool,
        /// Path to cosign public key for verification (omit for keyless)
        #[arg(long, value_hint = clap::ValueHint::FilePath)]
        key: Option<PathArg>,
        /// Certificate identity regexp for keyless verification
        #[arg(long)]
        certificate_identity: Option<String>,
        /// Certificate OIDC issuer regexp for keyless verification
        #[arg(long)]
        certificate_oidc_issuer: Option<String>,
    },
    /// Build a module into an OCI-ready artifact using Docker/Podman
    Build {
        /// Path to the module directory (must contain module.yaml)
        #[arg(value_hint = clap::ValueHint::DirPath)]
        dir: PathArg,
        /// Target platform(s), comma-separated (e.g. linux/amd64,linux/arm64)
        #[arg(long, value_parser = platform_list_value)]
        target: Option<String>,
        /// Base container image (default: ubuntu:22.04)
        #[arg(long)]
        base_image: Option<String>,
        /// OCI artifact reference — if provided, push the built artifact
        #[arg(long)]
        artifact: Option<String>,
        /// Sign the artifact after push (requires --artifact and cosign)
        #[arg(long)]
        sign: bool,
        /// Path to cosign private key for signing
        #[arg(long, value_hint = clap::ValueHint::FilePath)]
        key: Option<PathArg>,
    },
    /// Manage cosign signing keys for module artifacts
    Keys {
        #[command(subcommand)]
        command: ModuleKeysCommand,
    },
    /// Validate a Module document against the schema
    Validate {
        /// Path to a Module YAML document, or `-` to read from stdin
        #[arg(value_hint = clap::ValueHint::FilePath)]
        source: PathArg,
    },
}

#[derive(Subcommand, Clone)]
pub enum ModuleKeysCommand {
    /// Generate a new cosign key pair
    Generate {
        /// Output directory for the key pair (default: current directory)
        #[arg(long, short, value_hint = clap::ValueHint::DirPath)]
        dir: Option<PathArg>,
    },
    /// List known signing keys
    #[command(alias = "ls")]
    List {
        /// Directory to look in (default: the current directory and ~/.cfgd)
        #[arg(long, short, value_hint = clap::ValueHint::DirPath)]
        dir: Option<PathArg>,
    },
    /// Rotate signing keys: generate a new pair and re-sign specified artifacts
    Rotate {
        /// Directory containing the current cosign.key to replace
        #[arg(long, short, value_hint = clap::ValueHint::DirPath)]
        dir: Option<PathArg>,
        /// OCI artifact references to re-sign with the new key
        #[arg(long)]
        artifacts: Vec<String>,
    },
}

/// CRD-kind subcommand container: a verb-last noun tree currently holding only
/// `validate`, leaving room to grow (mirrors `module`/`source`). One enum per
/// CRD kind keeps each kind's help text and future verbs independent.
#[derive(Subcommand, Clone)]
pub enum MachineConfigCommand {
    /// Validate a MachineConfig document against the schema
    Validate {
        /// Path to a MachineConfig YAML document, or `-` to read from stdin
        #[arg(value_hint = clap::ValueHint::FilePath)]
        source: PathArg,
    },
}

#[derive(Subcommand, Clone)]
pub enum ConfigPolicyCommand {
    /// Validate a ConfigPolicy document against the schema
    Validate {
        /// Path to a ConfigPolicy YAML document, or `-` to read from stdin
        #[arg(value_hint = clap::ValueHint::FilePath)]
        source: PathArg,
    },
}

#[derive(Subcommand, Clone)]
pub enum ClusterConfigPolicyCommand {
    /// Validate a ClusterConfigPolicy document against the schema
    Validate {
        /// Path to a ClusterConfigPolicy YAML document, or `-` to read from stdin
        #[arg(value_hint = clap::ValueHint::FilePath)]
        source: PathArg,
    },
}

#[derive(Subcommand, Clone)]
pub enum SkillCommand {
    /// Install an agent skill for one author kind across detected providers
    #[command(
        long_about = "Install an agent skill for one author kind (module, profile, source, machineconfig, configpolicy, clusterconfigpolicy) across every detected coding-agent provider.\n\nExamples:\n  cfgd skill install module\n  cfgd skill install profile --global\n  cfgd skill install source --provider claude-code --provider gemini\n  cfgd skill install module --force"
    )]
    Install {
        /// The author kind the skill teaches
        #[arg(value_enum)]
        kind: skill::SkillKind,

        /// Install under the user's home configuration instead of the current project
        #[arg(short, long)]
        global: bool,

        /// Restrict to named providers (repeatable); default is all detected providers
        #[arg(long, value_name = "NAME")]
        provider: Vec<String>,

        /// Write even when a provider's agent is not detected, or overwrite an existing skill
        #[arg(long)]
        force: bool,

        /// Skip confirmation prompts
        #[arg(from_global)]
        yes: bool,
    },

    /// List installed agent skills
    #[command(alias = "ls")]
    List {
        /// List skills under the user's home configuration instead of the current project
        #[arg(short, long)]
        global: bool,
    },

    /// Remove an installed agent skill for one author kind
    #[command(alias = "rm")]
    Remove {
        /// The author kind whose skill to remove
        #[arg(value_enum)]
        kind: skill::SkillKind,

        /// Remove from the user's home configuration instead of the current project
        #[arg(short, long)]
        global: bool,

        /// Restrict to named providers (repeatable); default is all detected providers
        #[arg(long, value_name = "NAME")]
        provider: Vec<String>,

        /// Skip confirmation prompts
        #[arg(from_global)]
        yes: bool,
    },

    /// Update one or all installed agent skills to the current rendering
    Update {
        /// The author kind to update; omit and pass --all to update every installed kind
        #[arg(value_enum, required_unless_present = "all", conflicts_with = "all")]
        kind: Option<skill::SkillKind>,

        /// Update every installed kind
        #[arg(long)]
        all: bool,

        /// Update skills under the user's home configuration instead of the current project
        #[arg(short, long)]
        global: bool,

        /// Restrict to named providers (repeatable); default is all detected providers
        #[arg(long, value_name = "NAME")]
        provider: Vec<String>,
    },
}

#[derive(Clone, clap::ValueEnum)]
pub enum ExportFormat {
    /// DevContainer Feature (install.sh + devcontainer-feature.json)
    Devcontainer,
}

/// Clap-facing installation-scope selector for the global `--scope` flag.
/// Maps to [`cfgd_core::Scope`]; defined in the CLI layer so clap stays out of
/// `cfgd-core`. Variant names render as `user` / `system`, matching the `.scope`
/// field emitted by `cfgd paths -o json`.
#[derive(Clone, Copy, Default, clap::ValueEnum)]
pub enum ScopeArg {
    /// Per-user directories (XDG / `~/...` / `%APPDATA%`). The default.
    #[default]
    User,
    /// Machine-wide directories (FHS / `/Library` / `%ProgramData%`); cfgd runs as root.
    System,
}

impl From<ScopeArg> for cfgd_core::Scope {
    fn from(arg: ScopeArg) -> Self {
        cfgd_core::Scope::from_system_flag(matches!(arg, ScopeArg::System))
    }
}

/// Decide subcommand action.
#[derive(Clone, Copy, clap::ValueEnum)]
pub enum DecideAction {
    Accept,
    Reject,
}

impl DecideAction {
    /// Resolution string persisted in the state store.
    pub fn resolution(self) -> &'static str {
        match self {
            DecideAction::Accept => "accepted",
            DecideAction::Reject => "rejected",
        }
    }
}

/// `source override` subcommand action.
#[derive(Clone, Copy, clap::ValueEnum)]
pub enum SourceOverrideAction {
    /// Override a source value locally.
    Set,
    /// Reject a source recommendation.
    Reject,
}

/// Clap-facing phase selector for `apply --phase` / `plan --phase`.
/// Mirrors `cfgd_core::reconciler::PhaseName`; lives in the CLI layer so
/// the help text can use kebab-case consistently with the rest of cfgd.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum ApplyPhase {
    PreScripts,
    /// Everything the rest of the run consumes: the package managers
    /// themselves, the generated env file that publishes where their binaries
    /// live, and the live session broadcast.
    Bootstrap,
    /// Deprecated spelling of `bootstrap`.
    #[value(name = "prerequisites", hide = true)]
    Prerequisites,
    /// Deprecated spelling of `bootstrap`, from before the phase also
    /// provisioned package managers.
    #[value(name = "env", hide = true)]
    Env,
    Modules,
    Packages,
    System,
    Files,
    Secrets,
    PostScripts,
}

#[cfg(test)]
impl ApplyPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            ApplyPhase::PreScripts => "pre-scripts",
            ApplyPhase::Bootstrap => "bootstrap",
            ApplyPhase::Prerequisites => "prerequisites",
            ApplyPhase::Env => "env",
            ApplyPhase::Modules => "modules",
            ApplyPhase::Packages => "packages",
            ApplyPhase::System => "system",
            ApplyPhase::Files => "files",
            ApplyPhase::Secrets => "secrets",
            ApplyPhase::PostScripts => "post-scripts",
        }
    }
}

/// Clap value type for `--phase`'s dotted grammar:
/// `<phase>[.<selector>]`, e.g. `bootstrap`, `bootstrap.managers`,
/// `bootstrap.brew`. Not a `ValueEnum` because the selector half is open
/// (any owner-group name or any registered manager name); [`ApplyPhase`]
/// still gates the phase half to the closed, typo-checked vocabulary.
#[derive(Clone, Debug)]
pub struct PhaseArg {
    pub phase: ApplyPhase,
    pub selector: Option<String>,
}

impl PhaseArg {
    /// A selector-less `PhaseArg`, for call sites (mostly tests) that only
    /// ever named a bare phase before this grammar existed.
    #[cfg(test)]
    pub fn bare(phase: ApplyPhase) -> Self {
        PhaseArg {
            phase,
            selector: None,
        }
    }
}

impl std::fmt::Display for PhaseArg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Rendered back through clap's own vocabulary, so a `--phase` a hint
        // re-states re-parses by construction rather than through a second
        // table kept by hand. A retired spelling renders as the phase it
        // selects: re-emitting it would hand the reader a command that prints
        // a deprecation on its way to doing what `bootstrap` does.
        let name = match self.phase {
            ApplyPhase::Env | ApplyPhase::Prerequisites => {
                PhaseName::Bootstrap.as_str().to_string()
            }
            phase => <ApplyPhase as clap::ValueEnum>::to_possible_value(&phase)
                .map(|pv| pv.get_name().to_string())
                .unwrap_or_default(),
        };
        write!(f, "{name}")?;
        match &self.selector {
            Some(selector) => write!(f, ".{selector}"),
            None => Ok(()),
        }
    }
}

impl std::str::FromStr for PhaseArg {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (phase_str, selector) = match s.split_once('.') {
            Some((p, "")) => {
                return Err(format!(
                    "invalid phase '{s}': a trailing '.' has no selector after it — \
                     write '{p}' alone, or name one (e.g. '{p}.managers')"
                ));
            }
            Some((p, sel)) => (p, Some(sel.to_string())),
            None => (s, None),
        };
        let phase = <ApplyPhase as clap::ValueEnum>::from_str(phase_str, true).map_err(|_| {
            let variants: Vec<String> = <ApplyPhase as clap::ValueEnum>::value_variants()
                .iter()
                .filter_map(clap::ValueEnum::to_possible_value)
                .filter(|pv| !pv.is_hide_set())
                .map(|pv| pv.get_name().to_string())
                .collect();
            format!(
                "invalid phase '{phase_str}' [possible values: {}]",
                variants.join(", ")
            )
        })?;
        Ok(PhaseArg { phase, selector })
    }
}

/// The `value_parser` for `--phase`, standing in for a derive-generated one.
///
/// `PhaseArg` cannot derive `clap::ValueEnum` — the selector half of its
/// grammar is open — but a bare `#[arg(long)]` relying on `FromStr` alone
/// drops the possible-values list `--help` and `cfgd completions <shell>`
/// read from. Implementing `TypedValueParser` restores it: `parse_ref`
/// delegates to `FromStr`, and `possible_values` republishes `ApplyPhase`'s
/// own vocabulary so the bare-phase half stays visible even though the
/// selector half cannot be enumerated ahead of a loaded `ProviderRegistry`.
#[derive(Clone)]
struct PhaseArgValueParser;

impl clap::builder::TypedValueParser for PhaseArgValueParser {
    type Value = PhaseArg;

    fn parse_ref(
        &self,
        cmd: &clap::Command,
        arg: Option<&clap::Arg>,
        value: &std::ffi::OsStr,
    ) -> Result<Self::Value, clap::Error> {
        let inner = clap::builder::StringValueParser::new();
        let s = inner.parse_ref(cmd, arg, value)?;
        s.parse::<PhaseArg>().map_err(|e| {
            let mut err = clap::Error::new(clap::error::ErrorKind::ValueValidation).with_cmd(cmd);
            if let Some(arg) = arg {
                err.insert(
                    clap::error::ContextKind::InvalidArg,
                    clap::error::ContextValue::String(arg.to_string()),
                );
            }
            err.insert(
                clap::error::ContextKind::InvalidValue,
                clap::error::ContextValue::String(e),
            );
            err
        })
    }

    fn possible_values(
        &self,
    ) -> Option<Box<dyn Iterator<Item = clap::builder::PossibleValue> + '_>> {
        Some(Box::new(
            <ApplyPhase as clap::ValueEnum>::value_variants()
                .iter()
                .filter_map(clap::ValueEnum::to_possible_value),
        ))
    }
}

/// Map a clap-validated ApplyPhase to the reconciler's plan filter.
///
/// `--phase modules` is an owner filter rather than a phase name: module work
/// applies in the phase whose kind it is, so selecting a plan phase called
/// `modules` would reach only the platform-gated skips.
fn apply_phase_to_filter(p: ApplyPhase) -> PhaseFilter {
    match p {
        ApplyPhase::Modules => PhaseFilter::ModuleOwners,
        ApplyPhase::PreScripts => PhaseFilter::Phase(PhaseName::PreScripts),
        ApplyPhase::Bootstrap | ApplyPhase::Prerequisites | ApplyPhase::Env => {
            PhaseFilter::Phase(PhaseName::Bootstrap)
        }
        ApplyPhase::Packages => PhaseFilter::Phase(PhaseName::Packages),
        ApplyPhase::System => PhaseFilter::Phase(PhaseName::System),
        ApplyPhase::Files => PhaseFilter::Phase(PhaseName::Files),
        ApplyPhase::Secrets => PhaseFilter::Phase(PhaseName::Secrets),
        ApplyPhase::PostScripts => PhaseFilter::Phase(PhaseName::PostScripts),
    }
}

/// The phase filter a run was given, plus the notice a legacy spelling earns.
///
/// The ONE resolution of `--phase` for both `apply` and `plan`: a spelling
/// deprecated in one of them and silently accepted in the other would teach the
/// user the old name is fine wherever they happened not to read it.
///
/// Fallible because a selector combined with `--phase modules` has nothing to
/// scope to: `ApplyPhase::Modules` maps to `PhaseFilter::ModuleOwners`, which
/// already spans every phase module work can land in, not a single phase a
/// selector could narrow. Also fallible on a selector that names neither a
/// cfgd owner group nor a registered package manager: validated here against
/// `registry`, which the caller must have already extended with any
/// config-declared custom managers, so the vocabulary this checks against is
/// the same one the plan itself will match selectors against.
fn resolve_phase_filter(
    phase: Option<PhaseArg>,
    registry: &ProviderRegistry,
    printer: &cfgd_core::output::Printer,
) -> anyhow::Result<Option<PhaseFilter>> {
    let Some(PhaseArg { phase, selector }) = phase else {
        return Ok(None);
    };
    // Keyed on clap's own name for the variant, and worded from the one table
    // `--skip`/`--only` reads, so a token cannot be deprecated on one flag and
    // silently accepted — or explained differently — on another.
    let possible = <ApplyPhase as clap::ValueEnum>::to_possible_value(&phase);
    let token = possible
        .as_ref()
        .map(clap::builder::PossibleValue::get_name)
        .unwrap_or_default();
    if let Some(reason) = plan_ops::legacy_phase_reason(token) {
        printer.deprecation(format!(
            "`--phase {token}` is deprecated: {reason}. Use `--phase {}`.",
            PhaseName::Bootstrap.as_str()
        ));
    }
    let base = apply_phase_to_filter(phase);
    let Some(selector) = selector else {
        return Ok(Some(base));
    };
    let refuse =
        |message: String| invalid_argument("--phase", &format!("{token}.{selector}"), message);
    let PhaseFilter::Phase(name) = base else {
        return Err(refuse(format!(
            "`--phase modules.{selector}` is not valid: `modules` has no single phase to scope \
             a selector to — module work applies in whichever phase it landed in. Use \
             `--module {selector}` instead."
        )));
    };
    if name != PhaseName::Bootstrap {
        if name == PhaseName::Packages {
            return Err(refuse(format!(
                "`--phase packages.{selector}` is not valid: package manager work lives in \
                 `bootstrap`, not `packages`. Use `--phase bootstrap.{selector}` instead."
            )));
        }
        return Err(refuse(format!(
            "`--phase {token}.{selector}` is not valid: `{token}` has no dotted \
             selector grammar. Selectors are only valid on `--phase bootstrap`."
        )));
    }
    let mut legal: Vec<String> = reconciler::CFGD_GROUP_ORDER
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    // The planner's own vocabulary, not a second one derived here: a
    // prerequisite node is keyed on its TOOL, so a list of manager names alone
    // refused `--phase bootstrap.curl` while `--skip bootstrap.curl`
    // accepted it and the matcher was written to serve both.
    legal.extend(reconciler::prerequisite_selectors(registry));
    if !legal.contains(&selector) {
        let message = format!(
            "unknown selector '{selector}' for `--phase bootstrap`: legal values are {}",
            legal.join(", ")
        );
        return Err(invalid_argument_among(
            "--phase",
            &format!("{token}.{selector}"),
            &legal,
            message,
        ));
    }
    Ok(Some(PhaseFilter::Selector(name, selector)))
}

/// Clap-facing interpreter selector for `apply --shell`. Mirrors
/// `cfgd_core::config::ScriptShell`; lives in the CLI layer so the help text
/// stays kebab-cased and so cfgd-core does not have to depend on `clap`.
#[derive(Clone, Copy, clap::ValueEnum)]
pub enum ApplyShell {
    Auto,
    Sh,
    Bash,
    Zsh,
    Pwsh,
    Cmd,
}

/// Map a clap-validated ApplyShell to the core `ScriptShell`.
pub(crate) fn apply_shell_to_script_shell(s: ApplyShell) -> cfgd_core::config::ScriptShell {
    use cfgd_core::config::ScriptShell;
    match s {
        ApplyShell::Auto => ScriptShell::Auto,
        ApplyShell::Sh => ScriptShell::Sh,
        ApplyShell::Bash => ScriptShell::Bash,
        ApplyShell::Zsh => ScriptShell::Zsh,
        ApplyShell::Pwsh => ScriptShell::Pwsh,
        ApplyShell::Cmd => ScriptShell::Cmd,
    }
}

#[derive(Subcommand, Clone)]
pub enum ModuleRegistryCommand {
    /// Add a module registry
    Add {
        /// Git URL of the registry repo, on any host — or the GitHub shorthand `owner/repo`
        url: String,
        /// Custom name/alias (defaults to the GitHub org name; required for any other host)
        #[arg(long)]
        name: Option<String>,
    },
    /// Remove a module registry
    #[command(alias = "rm")]
    Remove {
        /// Registry name
        name: String,
        /// Exit 0 with a message when the registry does not exist (without the flag, exit 6)
        #[arg(long)]
        ignore_not_found: bool,
    },
    /// Rename a module registry (updates config references)
    Rename {
        /// Current registry name
        name: String,
        /// New name
        new_name: String,
    },
    /// List configured module registries
    #[command(alias = "ls")]
    List,
}

/// End a run [`execute`] returned from: record the migration answer the gate
/// held for want of a home, then exit with the code the result carries. A
/// [`error::ReportedExit`] exits with its own code and renders nothing; a
/// `clap::Error` prints and exits as clap's own usage errors do; any
/// other error renders through [`error::render_cli_error`]. A run that
/// succeeded but could not write its structured output exits nonzero too.
/// Every process exit after the gate passes through here, so none of them
/// skips the recording.
pub fn finish_run(
    printer: &cfgd_core::output::Printer,
    cli: &Cli,
    startup: &startup::StartupDocument,
    result: anyhow::Result<()>,
) {
    config_schema::record_held_answer_after_run(printer, cli, startup, &result);
    for exposed in cfgd_core::state::take_exposed_stores() {
        printer.alert(cfgd_core::fold_home_in_text(&exposed));
    }
    let Err(e) = result else {
        // A template render or context error, or an unreadable template file,
        // is reported on stderr by `emit`,
        // which cannot make `execute` return `Err` without threading a result
        // through every `emit` call site. The printer records it, and a `-o`
        // consumer must not see exit 0 over a polluted or empty data channel.
        // The message is already on stderr.
        if printer.had_output_error() {
            cfgd_core::exit::ExitCode::Error.exit();
        }
        return;
    };
    if let Some(error::ReportedExit(code)) = e.downcast_ref::<error::ReportedExit>() {
        std::process::exit(*code);
    }
    // A usage error a verb raised itself, printed the way clap prints its own.
    if let Some(usage) = e.downcast_ref::<clap::Error>() {
        if let Err(e) = usage.print() {
            tracing::debug!(error = %e, "failed to print usage error");
        }
        std::process::exit(usage.exit_code());
    }
    error::render_cli_error(printer, &e).exit();
}

/// Execute the given CLI command. Returns Ok(()) on success.
pub fn execute(
    cli: &Cli,
    printer: &cfgd_core::output::Printer,
    dir_sources: &paths::DirSources,
    startup: &startup::StartupDocument,
) -> anyhow::Result<()> {
    // No subcommand: print help and exit 0. Required for package-manager
    // validators (winget, chocolatey) that smoke-test the installed binary
    // with no arguments and treat any non-zero exit code as failure.
    let Some(command) = &cli.command else {
        use clap::CommandFactory;
        // print_help failures are non-fatal (typically a closed pipe — e.g.
        // `cfgd | head -1`), but log at debug for parity with the
        // structured-output discipline elsewhere in the CLI.
        if let Err(e) = Cli::command().print_help() {
            tracing::debug!(error = %e, "failed to print help");
        }
        return Ok(());
    };
    let run = RunContext::new(cli, printer, startup);
    match command {
        Command::Apply(args) => apply::cmd_apply(&run, args),
        Command::Plan(args) => plan::cmd_plan(&run, args),
        Command::Status {
            module,
            scan,
            exit_code,
            show_values,
            show_scripts,
            show_all,
        } => match status::retired_status_flags(*show_scripts, *show_all) {
            Some(flag) => Err(status::retired_status_flag_error(flag)),
            None => status::cmd_status(
                &run,
                module.as_deref(),
                status::StatusRun {
                    exit_code: *exit_code,
                    scan: *scan,
                    mask_env_values: if *show_values {
                        cfgd_core::config::MaskEnvValues::None
                    } else {
                        printer.mask_env_values()
                    },
                },
            ),
        },
        Command::Diff { module, exit_code } => diff::cmd_diff(&run, module.as_deref(), *exit_code),
        Command::Log { limit, show_output } => log::cmd_log(
            printer,
            *limit,
            *show_output,
            cli.state_dir.as_deref(),
            cli.scope(),
        ),
        Command::Verify { module, exit_code } => {
            verify::cmd_verify(&run, module.as_deref(), *exit_code)
        }
        Command::Profile { command } => match command {
            ProfileCommand::Show {
                name,
                resolved,
                show_values,
            } => profile::cmd_profile_show(
                &run,
                name.as_deref(),
                *resolved,
                InventoryDetail::of(env_value_masking(printer, *show_values), false, false),
            ),
            ProfileCommand::List => profile::cmd_profile_list(&run),
            ProfileCommand::Switch { name } => profile::cmd_profile_switch(&run, name),
            ProfileCommand::Create(args) => profile::cmd_profile_create(cli, printer, args),
            ProfileCommand::Update(args) => {
                let profile_name = resolve_profile_name(&run, args.name.as_deref())?;
                profile::cmd_profile_update(&run, &profile_name, args)
            }
            ProfileCommand::Edit { name } => profile::cmd_profile_edit(cli, printer, name),
            ProfileCommand::Delete {
                name,
                yes,
                ignore_not_found,
            } => profile::cmd_profile_delete(&run, name, *yes, *ignore_not_found),
            ProfileCommand::Validate { source } => {
                validate::cmd_profile_validate(printer, &source.text("document")?)
            }
            ProfileCommand::Migrate {
                name,
                all,
                dry_run,
                yes,
            } => profile::cmd_profile_migrate(cli, printer, name.as_deref(), *all, *dry_run, *yes),
        },
        Command::Doctor { fix } => doctor::cmd_doctor(&run, *fix),
        Command::Paths => paths::cmd_paths(cli, printer, dir_sources),
        Command::Init {
            path,
            from,
            branch,
            name,
            apply,
            dry_run,
            yes,
            install_daemon,
            apply_profile,
            host_profile,
            apply_modules,
            on_conflict,
        } => init::cmd_init(
            printer,
            startup,
            &init::InitArgs {
                path: path.as_deref(),
                from: from.as_deref(),
                branch: branch.as_deref(),
                name: name.as_deref(),
                apply: *apply,
                dry_run: *dry_run,
                yes: *yes,
                install_daemon: *install_daemon,
                theme: cli.theme.as_deref().filter(|_| !cli.theme_from_env),
                apply_profile: apply_profile.as_deref(),
                host_profile: host_profile.as_deref(),
                daemon_profile: cli.profile.as_deref(),
                apply_modules,
                cache_dir: cli.cache_dir.as_deref(),
                state_dir: cli.state_dir.as_deref(),
                runtime_dir: cli.runtime_dir.as_deref(),
                scope: cli.scope(),
                on_conflict: *on_conflict,
                migration_gate: config_schema::GateInvocation::of(cli, false),
            },
        ),
        Command::Module { command } => match command {
            ModuleCommand::List => module::cmd_module_list(&run),
            ModuleCommand::Show {
                name,
                resolved,
                show_values,
                show_scripts,
                show_all,
            } => module::cmd_module_show(
                cli,
                printer,
                startup,
                name,
                InventoryDetail::of(
                    env_value_masking(printer, *show_values),
                    *show_scripts,
                    *show_all,
                ),
                *resolved,
            ),
            ModuleCommand::Create(args) => module::cmd_module_create(&run, args),
            ModuleCommand::Update(args) => module::cmd_module_update_local(cli, printer, args),
            ModuleCommand::Edit { name } => module::cmd_module_edit(cli, printer, name),
            ModuleCommand::Delete {
                name,
                yes,
                purge,
                ignore_not_found,
            } => module::cmd_module_delete(&run, name, *yes, *purge, *ignore_not_found),
            ModuleCommand::Upgrade {
                name,
                ref_,
                yes,
                allow_unsigned,
            } => module::cmd_module_upgrade(&run, name, ref_.as_deref(), *yes, *allow_unsigned),
            ModuleCommand::Search { query } => module::cmd_module_search(&run, query),
            ModuleCommand::Registry { command } => match command {
                ModuleRegistryCommand::Add { url, name } => {
                    module::cmd_module_registry_add(cli, printer, url, name.as_deref())
                }
                ModuleRegistryCommand::Remove {
                    name,
                    ignore_not_found,
                } => module::cmd_module_registry_remove(cli, printer, name, *ignore_not_found),
                ModuleRegistryCommand::Rename { name, new_name } => {
                    module::cmd_module_registry_rename(&run, name, new_name)
                }
                ModuleRegistryCommand::List => module::cmd_module_registry_list(&run),
            },
            ModuleCommand::Export {
                name,
                as_format,
                dir,
            } => module::cmd_module_export(
                &RunContext::new(cli, printer, startup),
                name,
                as_format,
                PathArg::optional_text(dir.as_ref(), "export directory")?.as_deref(),
            ),
            ModuleCommand::Push {
                dir,
                artifact,
                platform,
                apply,
                sign,
                key,
                attest,
            } => module::cmd_module_push(
                printer,
                &dir.text("module directory")?,
                artifact,
                module::PushOptions {
                    platform: platform.as_deref(),
                    apply: *apply,
                    sign: *sign,
                    key: PathArg::optional_text(key.as_ref(), "cosign key")?.as_deref(),
                    attest: *attest,
                },
            ),
            ModuleCommand::Pull {
                artifact_ref,
                dir,
                platform,
                require_signature,
                verify_attestation,
                key,
                certificate_identity,
                certificate_oidc_issuer,
            } => module::cmd_module_pull(
                printer,
                artifact_ref,
                &dir.text("module directory")?,
                platform.as_deref(),
                *require_signature,
                *verify_attestation,
                cfgd_core::oci::VerifyOptions {
                    key: PathArg::optional_text(key.as_ref(), "cosign key")?.as_deref(),
                    identity: certificate_identity.as_deref(),
                    issuer: certificate_oidc_issuer.as_deref(),
                },
            ),
            ModuleCommand::Build {
                dir,
                target,
                base_image,
                artifact,
                sign,
                key,
            } => module::cmd_module_build(
                printer,
                &dir.text("module directory")?,
                target.as_deref(),
                base_image.as_deref(),
                artifact.as_deref(),
                *sign,
                PathArg::optional_text(key.as_ref(), "cosign key")?.as_deref(),
            ),
            ModuleCommand::Keys { command } => match command {
                ModuleKeysCommand::Generate { dir } => module::cmd_module_keys_generate(
                    printer,
                    PathArg::optional_text(dir.as_ref(), "key directory")?.as_deref(),
                ),
                ModuleKeysCommand::List { dir } => module::cmd_module_keys_list(
                    printer,
                    PathArg::optional_text(dir.as_ref(), "key directory")?.as_deref(),
                ),
                ModuleKeysCommand::Rotate { dir, artifacts } => module::cmd_module_keys_rotate(
                    printer,
                    PathArg::optional_text(dir.as_ref(), "key directory")?.as_deref(),
                    artifacts,
                ),
            },
            ModuleCommand::Validate { source } => {
                validate::cmd_module_validate(printer, &source.text("document")?)
            }
        },
        Command::Sync => sync::cmd_sync(&run),
        Command::Pull => pull::cmd_pull(&run),
        Command::Daemon { command } => daemon::cmd_daemon(&run, command.as_ref()),
        Command::Secret { command } => match command {
            SecretCommand::Encrypt { file } => {
                secret::cmd_secret_encrypt(&run, &file.resolve("secret file")?)
            }
            SecretCommand::Decrypt { file } => {
                secret::cmd_secret_decrypt(&run, &file.resolve("secret file")?)
            }
            SecretCommand::Edit { file } => {
                secret::cmd_secret_edit(&run, &file.resolve("secret file")?)
            }
            SecretCommand::Init => secret::cmd_secret_init(cli, printer),
        },
        Command::Source { command } => match command {
            SourceCommand::Add(args) => source::cmd_source_add(&run, args),
            SourceCommand::Priority { name, value } => {
                source::cmd_source_priority(&run, name, *value)
            }
            SourceCommand::List => source::cmd_source_list(&run),
            SourceCommand::Show { name, show_values } => source::cmd_source_show(
                &run,
                name,
                InventoryDetail::of(env_value_masking(printer, *show_values), false, false),
            ),
            SourceCommand::Remove {
                name,
                keep_all,
                remove_all,
                yes,
                ignore_not_found,
            } => source::cmd_source_remove(
                &run,
                name,
                *keep_all || (*yes && !*remove_all),
                *remove_all,
                *yes,
                *ignore_not_found,
            ),
            SourceCommand::Update {
                name,
                require_signed_commits,
                no_require_signed_commits,
                allow_scripts,
                no_allow_scripts,
            } => source::cmd_source_update(
                &run,
                name.as_deref(),
                source::SubscriptionEdits {
                    require_signed_commits: paired_flag(
                        *require_signed_commits,
                        *no_require_signed_commits,
                    ),
                    allow_scripts: paired_flag(*allow_scripts, *no_allow_scripts),
                },
            ),
            SourceCommand::Override {
                source,
                action,
                path,
                value,
            } => source::cmd_source_override(&run, source, *action, path, value.as_deref()),
            SourceCommand::Replace { old_name, new_url } => {
                source::cmd_source_replace(&run, old_name, new_url)
            }
            SourceCommand::Edit => source::cmd_source_edit(printer, &std::env::current_dir()?),
            SourceCommand::Create {
                name,
                description,
                version,
            } => source::cmd_source_create(
                printer,
                &std::env::current_dir()?,
                name.as_deref(),
                description.as_deref(),
                version.as_deref(),
            ),
            SourceCommand::Validate { source } => {
                validate::cmd_source_validate(printer, &source.text("document")?)
            }
        },
        Command::Backup { command } => match command {
            BackupCommand::Run { name } => backup::cmd_backup_run(&run, name.as_deref()),
            BackupCommand::List { name, snapshots } => {
                backup::cmd_backup_list(&run, name.as_deref(), *snapshots)
            }
            BackupCommand::Restore { name, at, to, yes } => backup::cmd_backup_restore(
                &run,
                &backup::RestoreArgs {
                    name,
                    at: at.as_deref(),
                    to: to
                        .as_ref()
                        .map(|path| path.resolve("restore target"))
                        .transpose()?
                        .as_deref(),
                    yes: *yes,
                },
            ),
            BackupCommand::Rollback { name, yes } => {
                backup::cmd_backup_rollback(&run, name.as_deref(), *yes)
            }
            BackupCommand::Gc { name } => backup::cmd_backup_gc(&run, name.as_deref()),
        },
        Command::Explain {
            resource,
            recursive,
        } => explain::cmd_explain(printer, resource.as_deref(), *recursive),
        Command::MachineConfig { command } => match command {
            MachineConfigCommand::Validate { source } => {
                validate::cmd_machineconfig_validate(printer, &source.text("document")?)
            }
        },
        Command::ConfigPolicy { command } => match command {
            ConfigPolicyCommand::Validate { source } => {
                validate::cmd_configpolicy_validate(printer, &source.text("document")?)
            }
        },
        Command::ClusterConfigPolicy { command } => match command {
            ClusterConfigPolicyCommand::Validate { source } => {
                validate::cmd_clusterconfigpolicy_validate(printer, &source.text("document")?)
            }
        },
        Command::Skill { command } => match command {
            SkillCommand::Install {
                kind,
                global,
                provider,
                force,
                yes,
            } => skill::cmd_skill_install(
                printer,
                *kind,
                *global,
                provider,
                *force,
                *yes,
                run_state_dir(cli.state_dir.as_deref(), cli.scope())
                    .ok()
                    .as_deref(),
            ),
            SkillCommand::List { global } => skill::cmd_skill_list(printer, *global),
            SkillCommand::Remove {
                kind,
                global,
                provider,
                yes,
            } => skill::cmd_skill_remove(
                printer,
                *kind,
                *global,
                provider,
                *yes,
                run_state_dir(cli.state_dir.as_deref(), cli.scope())
                    .ok()
                    .as_deref(),
            ),
            SkillCommand::Update {
                kind,
                all,
                global,
                provider,
            } => skill::cmd_skill_update(printer, *kind, *all, *global, provider),
        },
        Command::Upgrade {
            check,
            require_cosign,
        } => upgrade::cmd_upgrade(&run, *check, *require_cosign),
        Command::Decide {
            action,
            resource,
            source,
            all,
        } => decide::cmd_decide(&run, *action, resource.as_deref(), source.as_deref(), *all),
        Command::Config { command } => match command {
            ConfigCommand::Show { resolved } => config_cmd::cmd_config_show(&run, *resolved),
            ConfigCommand::Edit => config_cmd::cmd_config_edit(cli, printer),
            ConfigCommand::Get { key } => config_cmd::cmd_config_get(&run, key),
            ConfigCommand::Set { key, value } => {
                config_cmd::cmd_config_set(cli, printer, key, value)
            }
            ConfigCommand::Unset { key } => config_cmd::cmd_config_unset(cli, printer, key),
            ConfigCommand::Migrate { write } => config_schema::cmd_config_migrate(&run, *write),
        },
        Command::Alias { command } => {
            use config_cmd::{Asked, alias_key};
            match command {
                AliasCommand::Set { name, command: cmd } => {
                    let key = alias_key(name)?;
                    config_cmd::config_set_as(cli, printer, &key, cmd, Asked::alias(name))
                }
                AliasCommand::Delete { name } => {
                    let key = alias_key(name)?;
                    config_cmd::config_unset_as(cli, printer, &key, Asked::alias(name))
                }
                AliasCommand::Show { name } => {
                    let key = alias_key(name)?;
                    config_cmd::config_get_as(&run, &key, Asked::alias(name))
                }
                AliasCommand::List => alias::cmd_alias_list(&run),
            }
        }
        Command::Host { command } => match command {
            HostCommand::List => host::cmd_host_list(&run),
            HostCommand::Show { resolved } => host::cmd_host_show(&run, *resolved),
            HostCommand::Set {
                name,
                entry_profile,
            } => host::cmd_host_set(&run, name, entry_profile),
            HostCommand::Delete { name } => host::cmd_host_delete(&run, name),
            HostCommand::Bind { name } => host::cmd_host_bind(&run, name),
            HostCommand::Unbind => host::cmd_host_unbind(&run),
        },
        Command::Workflow { command } => match command {
            WorkflowCommand::Generate { force } => {
                workflow::cmd_workflow_generate(cli, printer, *force || cli.yes)
            }
        },
        Command::Checkin {
            server_url,
            api_key,
            device_id,
        } => checkin::cmd_checkin(&run, server_url, api_key.as_deref(), device_id.as_deref()),
        Command::Enroll {
            server_url,
            token,
            ssh_key,
            gpg_key,
            username,
        } => init::cmd_enroll(
            printer,
            server_url,
            token.as_deref(),
            PathArg::optional_text(ssh_key.as_ref(), "SSH key file")?.as_deref(),
            gpg_key.as_deref(),
            username.as_deref(),
        ),
        Command::Completion { shell } => {
            let script = docgen::completion_script(*shell)?;
            std::io::Write::write_all(&mut std::io::stdout(), script.as_bytes())?;
            Ok(())
        }
        Command::Man { command } => {
            let page = docgen::man_page(command)?;
            std::io::Write::write_all(&mut std::io::stdout(), page.as_bytes())?;
            Ok(())
        }
        Command::Generate(args) => generate::cmd_generate(&run, args),
        Command::Rollback { apply_id, yes } => {
            let state = open_state_store(cli.state_dir.as_deref(), cli.scope())?;
            rollback::require_apply(&state, *apply_id)?;
            helpers::record_unknown_origins(&run, &state)?;
            rollback::cmd_rollback(
                printer,
                *apply_id,
                *yes,
                &helpers::deploy_sources(&run),
                cli.state_dir.as_deref(),
                cli.scope(),
            )
        }
        Command::McpServer => {
            crate::mcp::server::run_mcp_server(&cli.config, cli.state_dir.as_deref(), cli.scope())
        }
        Command::Compliance { command } => match command {
            None => compliance::cmd_compliance_snapshot(&run),
            Some(ComplianceCommand::Export) => compliance::cmd_compliance_export(&run),
            Some(ComplianceCommand::History { since }) => {
                compliance::cmd_compliance_history(cli, printer, since.as_deref())
            }
            Some(ComplianceCommand::Diff { base_id, target_id }) => {
                compliance::cmd_compliance_diff(cli, printer, *base_id, *target_id)
            }
        },
        Command::Image { command } => match command {
            ImageCommand::Pack {
                dir,
                artifact,
                platform,
                entrypoint,
                cmd,
                env,
                working_dir,
                user,
                label,
                annotation,
                sign,
                key,
                attest,
                base,
                lock,
            } => image::cmd_image_pack(
                printer,
                &dir.resolve("image directory")?,
                artifact,
                image::ImagePackOptions {
                    platform: platform.as_deref(),
                    entrypoint: entrypoint.clone(),
                    cmd: cmd.clone(),
                    env: env.clone(),
                    working_dir: working_dir.as_deref(),
                    user: user.as_deref(),
                    labels: label.clone(),
                    annotations: annotation.clone(),
                    sign: *sign,
                    key: PathArg::optional_text(key.as_ref(), "cosign key")?.as_deref(),
                    attest: *attest,
                    base: base.as_deref(),
                    lock: PathArg::optional_text(lock.as_ref(), "image lockfile")?.as_deref(),
                },
            ),
        },
    }
}

/// Parse an argv in-process the way a test needs it: every `env =` binding
/// the command declares is dropped first, so a variable the developer or the
/// CI host exported (`CFGD_YES=1`, `CFGD_THEME=…`) never reaches the parse.
///
/// `Parser::parse_from` and `Parser::try_parse_from` read the process
/// environment for every `env =` argument, so a test calling them passes or
/// fails by what the shell running it exported.
/// `every_in_process_parse_goes_through_the_hermetic_parser` fails on a direct call.
#[cfg(any(test, feature = "test-helpers"))]
pub trait HermeticParse: Parser {
    /// Parse `argv` with no environment binding in force.
    fn try_parse_hermetic<I, T>(argv: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        Self::try_parse_reading_env(argv, &[])
    }

    /// Parse `argv` with only the bindings for the variables in `env` in
    /// force, for a test that exercises those variables on purpose.
    fn try_parse_reading_env<I, T>(argv: I, env: &[&str]) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        let matches = Self::try_matches_reading_env(argv, env)?;
        <Self as clap::FromArgMatches>::from_arg_matches(&matches)
    }

    /// The matches [`HermeticParse::try_parse_reading_env`] builds `Self`
    /// from, for a test that reads where a value came from.
    fn try_matches_reading_env<I, T>(argv: I, env: &[&str]) -> Result<clap::ArgMatches, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        keep_env_bindings(Self::command(), env).try_get_matches_from(argv)
    }
}

#[cfg(any(test, feature = "test-helpers"))]
impl<P: Parser> HermeticParse for P {}

/// `cmd` with every argument's `env =` binding cleared except those naming a
/// variable in `keep`, through every subcommand. A global argument is declared
/// on the root and copied down only when the command is built, so clearing it
/// at the root clears every copy.
#[cfg(any(test, feature = "test-helpers"))]
fn keep_env_bindings(cmd: clap::Command, keep: &[&str]) -> clap::Command {
    cmd.mut_args(|arg| {
        if arg
            .get_env()
            .is_some_and(|var| keep.iter().any(|k| var == *k))
        {
            arg
        } else {
            arg.env(None::<&str>)
        }
    })
    .mut_subcommands(|sub| keep_env_bindings(sub, keep))
}

#[cfg(test)]
mod tests;
