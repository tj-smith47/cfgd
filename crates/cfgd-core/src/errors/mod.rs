// Domain error types — thiserror for library errors, anyhow only at CLI boundary

use std::path::PathBuf;

use crate::PathDisplayExt;

pub type Result<T> = std::result::Result<T, CfgdError>;

/// Render a path list as `'a', 'b', 'c'` (posix separators) for single-line
/// error messages that must name every candidate.
// absolute-path-ok: the list lands in a `thiserror` message, which keeps
// the path a reader can act on, as every other returned error does.
fn join_quoted_posix(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| format!("'{}'", p.posix()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// What [`DaemonError::ServiceMasked`] opens on: the mask file when one was
/// located, the unit alone when none was.
fn masked_subject(path: Option<&str>) -> String {
    match path {
        Some(path) => format!("{path} masks cfgd.service"),
        None => "cfgd.service is masked".to_string(),
    }
}

// A LABELLED variant prints `"<category>: <inner>"` because `{0}` expands the
// inner error's Display once. `main.rs` formats with `{}`, which emits this
// single-layer message. Do NOT switch `main.rs` to `{:#}` — that also walks
// `source()` (via `#[from]`) and would duplicate the inner text.
//
// A variant is labelled only when the label is LOAD-BEARING for some member of
// its inner enum: a sentence that already names its own subject reads perfectly
// without one, and on an action row — which carries its own ✗ and its own
// subject — the label is a third layer saying nothing. `CfgdError::kind()` is
// what a `-o json` consumer routes on, so nothing structured depends on the
// prose label. Every variant's verdict and its reason are pinned by
// `no_error_a_row_renders_opens_on_a_category_label` below.
#[derive(Debug, thiserror::Error)]
pub enum CfgdError {
    #[error("config error: {0}")]
    Config(#[from] ConfigError),

    #[error(transparent)]
    File(#[from] FileError),

    #[error(transparent)]
    Package(#[from] PackageError),

    #[error(transparent)]
    Secret(#[from] SecretError),

    #[error(transparent)]
    System(#[from] SystemError),

    #[error("state error: {0}")]
    State(#[from] StateError),

    #[error("daemon error: {0}")]
    Daemon(#[from] DaemonError),

    // Transparent: every `SourceError` sentence already names the source and
    // says what went wrong, so the wrapper's own prefix added a category label
    // ahead of a sentence that reads perfectly without one.
    #[error(transparent)]
    Source(#[from] SourceError),

    #[error(transparent)]
    Composition(Box<CompositionError>),

    #[error("upgrade error: {0}")]
    Upgrade(#[from] UpgradeError),

    #[error(transparent)]
    Module(#[from] ModuleError),

    #[error("generate error: {0}")]
    Generate(#[from] GenerateError),

    #[error("oci error: {0}")]
    Oci(#[from] OciError),

    #[error(transparent)]
    Skill(#[from] SkillError),

    #[error(transparent)]
    Backup(#[from] BackupError),

    #[error(transparent)]
    Script(#[from] ScriptError),

    /// A question put to a person that ended without an answer, as Ctrl-C ends
    /// it.
    #[error(transparent)]
    Prompt(#[from] inquire::InquireError),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

impl CfgdError {
    /// A stable, machine-readable name for the top-level variant — the
    /// domain a structured (`-o json`) consumer can route a failure on
    /// without parsing the human message. Snake_case to match every other
    /// `error_kind` string the CLI boundary already emits (`not_found`,
    /// `already_exists`, …).
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Config(_) => "config",
            Self::File(_) => "file",
            Self::Package(_) => "package",
            Self::Secret(_) => "secret",
            Self::System(_) => "system",
            Self::State(_) => "state",
            Self::Daemon(_) => "daemon",
            Self::Source(_) => "source",
            Self::Composition(_) => "composition",
            Self::Upgrade(_) => "upgrade",
            // The domain is the failure's own, as its exit code is.
            Self::Module(ModuleError::Unloadable { source, .. }) => source.kind(),
            Self::Module(_) => "module",
            Self::Generate(_) => "generate",
            Self::Oci(_) => "oci",
            Self::Skill(_) => "skill",
            Self::Backup(_) => "backup",
            Self::Script(_) => "script",
            Self::Prompt(_) => "prompt",
            Self::Io(_) => "io",
        }
    }

    /// The refusal of a script a source may not run, without the advice that
    /// follows it in the message: that advice edits a subscription, which a
    /// source being added does not have yet. `None` for every other error.
    pub fn scripts_refusal(&self) -> Option<String> {
        match self {
            Self::Composition(e) => match &**e {
                CompositionError::ScriptsNotAllowed { source_name, kind } => {
                    Some(source_scripts_refusal(source_name, kind))
                }
                _ => None,
            },
            Self::Module(ModuleError::ScriptsNotAllowed {
                source_name,
                module,
                kind,
            }) => Some(module_scripts_refusal(module, source_name, kind)),
            _ => None,
        }
    }

    /// The source whose script [`Self::scripts_refusal`] is about, which is not
    /// always the one being fetched: its profile can ask for another's module.
    pub fn scripts_refused_of(&self) -> Option<&str> {
        match self {
            Self::Composition(e) => match &**e {
                CompositionError::ScriptsNotAllowed { source_name, .. } => Some(source_name),
                _ => None,
            },
            Self::Module(ModuleError::ScriptsNotAllowed { source_name, .. }) => Some(source_name),
            _ => None,
        }
    }
}

fn source_scripts_refusal(source_name: &str, kind: &str) -> String {
    format!("source '{source_name}' carries {kind}, but it is not allowed to run scripts")
}

fn module_scripts_refusal(module: &str, source_name: &str, kind: &str) -> String {
    format!(
        "module '{module}' delivered by source '{source_name}' carries {kind}, but that source is not allowed to run scripts"
    )
}

// `Clone` so one load result can answer every reader of the startup
// document; the parser errors are not `Clone`, so they are shared.
#[derive(Debug, Clone, thiserror::Error)]
pub enum ConfigError {
    #[error("config file not found: {path}")]
    NotFound { path: PathBuf },

    #[error(
        "cannot resolve home directory ({vars} unset) to locate config at {path}; set {var} or pass --config <path>",
        path = crate::PathDisplayExt::posix(.path),
        vars = crate::HOME_ENV_VARS,
        var = crate::HOME_ENV_VAR
    )]
    HomeUnresolved { path: PathBuf },

    /// No home directory could be resolved, so the named per-user root has no
    /// location on this host.
    ///
    /// A separate variant, because nothing resolved and there is no path to name.
    #[error(
        "cannot locate the per-user {role} directory: no home directory found ({vars} unset); set {var}",
        vars = crate::HOME_ENV_VARS,
        var = crate::HOME_ENV_VAR
    )]
    HomeDirectoryUnresolved { role: &'static str },

    /// No home directory is set, and the work asked for runs in it.
    #[error(
        "no home directory found ({vars} unset); set {var}",
        vars = crate::HOME_ENV_VARS,
        var = crate::HOME_ENV_VAR
    )]
    HomeUnset,

    /// A path leads with `~` and no home directory resolves it. Used
    /// as written it would name a directory called `~` under the working
    /// directory, which nobody means and a later `rm -r ~` cleanup endangers.
    #[error(
        "cannot expand {path} for the {role}: no home directory found ({vars} unset); set {var} or give an absolute path",
        path = crate::PathDisplayExt::posix(.path),
        vars = crate::HOME_ENV_VARS,
        var = crate::HOME_ENV_VAR
    )]
    PathHomeUnresolved { role: &'static str, path: PathBuf },

    /// The run declares env vars, aliases or a manager `PATH` entry, and no
    /// home directory resolves the managed env file they are written to.
    /// Planned anyway, the file would land at `path` under the working
    /// directory, where no shell reads it.
    #[error(
        "cannot write the managed env file {path}: no home directory found ({vars} unset); set {var}",
        path = crate::PathDisplayExt::posix(.path),
        vars = crate::HOME_ENV_VARS,
        var = crate::HOME_ENV_VAR
    )]
    EnvHomeUnresolved { path: PathBuf },

    /// The generated env file stays as it is, because what it holds of the owners a
    /// run leaves out could not be read back from it.
    #[error("cannot write {path}: {reason}", path = crate::PathDisplayExt::posix(.path))]
    EnvFileKept { path: PathBuf, reason: String },

    #[error("invalid config: {message}")]
    Invalid { message: String },

    /// One entry patches a file another entry deploys whole. `whole` and `patch`
    /// each name the entry's owner and the file it is declared in; `within` names
    /// the deployed directory `path` is in, empty for a file deployed by itself.
    #[error(
        "{whole} deploys {path} whole{within}, and {patch} patches it: {fix}",
        fix = crate::config::PATCHED_WHOLE_FILE_FIX,
        path = crate::PathDisplayExt::posix(.path)
    )]
    PatchedWholeFile {
        whole: String,
        patch: String,
        path: PathBuf,
        within: String,
    },

    // The accepted set is read off the conversion table. A build carrying a
    // second row accepts a version `crate::API_VERSION` does not name, and a
    // refusal reading the constant would call it unsupported.
    #[error(
        "unsupported apiVersion {found:?}; this build supports {}",
        crate::config::readable_api_versions(crate::config::API_VERSION_CONVERSIONS)
    )]
    UnsupportedApiVersion { found: String },

    #[error("circular profile inheritance: {chain:?}")]
    CircularInheritance { chain: Vec<String> },

    #[error("profile not found: {name}")]
    ProfileNotFound { name: String },

    #[error("spec.hostProfiles: entry name {name:?} may hold only letters, digits and '-'")]
    HostProfileName { name: String },

    #[error(
        "spec.hostProfiles: entries {first:?} and {second:?} differ only in letter case; rename one"
    )]
    HostProfileNamesCollide { first: String, second: String },

    // No "in config" here: this variant renders under `CfgdError::Config`'s own
    // "config error: " prefix, and the two together said config twice.
    #[error(
        "key '{key}' not found{}",
        undeclared.as_ref().map(|segment| format!(" ('{segment}' is not declared)")).unwrap_or_default()
    )]
    KeyNotFound {
        key: String,
        /// The first segment of `key` the document does not declare, where
        /// it is shorter than `key`.
        undeclared: Option<String>,
    },

    #[error(
        "ambiguous profile '{name}': multiple forms exist ({forms}) — delete or rename one of them (the canonical form is '{name}/profile.yaml')",
        forms = join_quoted_posix(.paths)
    )]
    AmbiguousProfile { name: String, paths: Vec<PathBuf> },

    #[error("yaml parse error: {0}")]
    Yaml(#[source] std::sync::Arc<serde_yaml::Error>),

    #[error("toml parse error: {0}")]
    Toml(#[source] std::sync::Arc<toml::de::Error>),
}

impl ConfigError {
    /// Whether this refuses a run for want of a home directory.
    pub fn is_unresolved_home(&self) -> bool {
        matches!(
            self,
            Self::HomeUnresolved { .. }
                | Self::HomeDirectoryUnresolved { .. }
                | Self::HomeUnset
                | Self::PathHomeUnresolved { .. }
                | Self::EnvHomeUnresolved { .. }
        )
    }
}

impl From<serde_yaml::Error> for ConfigError {
    fn from(error: serde_yaml::Error) -> Self {
        Self::Yaml(std::sync::Arc::new(error))
    }
}

impl From<toml::de::Error> for ConfigError {
    fn from(error: toml::de::Error) -> Self {
        Self::Toml(std::sync::Arc::new(error))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error("source file not found: {path}")]
    SourceNotFound { path: PathBuf },

    #[error("target path not writable: {path}")]
    TargetNotWritable { path: PathBuf },

    #[error("template rendering failed for {path}: {message}")]
    TemplateError { path: PathBuf, message: String },

    #[error("permission denied setting mode {mode:#o} on {path}")]
    PermissionDenied { path: PathBuf, mode: u32 },

    #[error("io error on {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },

    #[error(
        "file conflict: {target} is targeted by both '{source_a}' and '{source_b}' with different content"
    )]
    Conflict {
        target: PathBuf,
        source_a: String,
        source_b: String,
    },

    #[error("source file changed between plan and apply: {path}")]
    SourceChanged { path: PathBuf },

    #[error("path {path} escapes root directory {root}")]
    PathTraversal { path: PathBuf, root: PathBuf },

    #[error(
        "source file '{path}' must be encrypted with '{backend}' but appears to be unencrypted"
    )]
    NotEncrypted { path: PathBuf, backend: String },

    #[error("unknown encryption backend '{backend}' — supported: sops, age")]
    UnknownEncryptionBackend { backend: String },

    #[error(
        "encryption mode 'Always' is incompatible with strategy '{strategy}' for '{path}' — use Copy or Template instead"
    )]
    EncryptionStrategyIncompatible { path: PathBuf, strategy: String },

    #[error("strategy 'Patch' for {path} requires a 'patch' block")]
    PatchBlockMissing { path: PathBuf },

    #[error(
        "cannot infer a patch format from the extension of {path} — set 'patch.format' explicitly (ini, json, yaml, toml)"
    )]
    PatchFormatUnknown { path: PathBuf },

    #[error("patch target {path} is not valid {format}: {message}")]
    PatchParse {
        path: PathBuf,
        format: String,
        message: String,
    },

    #[error("failed to serialize the patched {format} content for {path}: {message}")]
    PatchSerialize {
        path: PathBuf,
        format: String,
        message: String,
    },

    #[error("patch 'ensure' for {path} ({format}) is invalid: {message}")]
    PatchEnsureShape {
        path: PathBuf,
        format: String,
        message: String,
    },

    #[error("patch script '{script}' failed for {path}: {message}")]
    PatchScriptFailed {
        path: PathBuf,
        script: String,
        message: String,
    },

    #[error("patch block for {path} must set exactly one of 'ensure' or 'script'")]
    PatchSpecInvalid { path: PathBuf },

    #[error(
        "patch script for {path} is blocked: source '{source_name}' is not allowed to run scripts (constraints.noScripts); allow them with `cfgd source update {source_name} --allow-scripts`, which sets subscription.allowScripts: true"
    )]
    PatchScriptBlocked { path: PathBuf, source_name: String },

    #[error("failed to back up {path}: {message}")]
    BackupFailed { path: PathBuf, message: String },

    #[error(
        "{}target exists as unmanaged file: {} (--on-conflict fail)",
        .module.as_ref().map(|m| format!("module '{m}': ")).unwrap_or_default(),
        crate::PathDisplayExt::posix(.path)
    )]
    UnmanagedTarget {
        path: PathBuf,
        module: Option<String>,
    },

    /// A deployed file whose directory now leads, through a link, to where cfgd
    /// reads what it deploys.
    #[error(
        "the link {link} leads {path} to {source_path}, which cfgd deploys files from. Replace the link with a directory and run this again"
    )]
    LeadsToOwnSource {
        path: String,
        link: String,
        source_path: String,
    },

    #[error(
        "{} is its own source{}, so deploying it would delete {}: {}remove the entry, or give it another target",
        crate::PathDisplayExt::posix(.target),
        .link.as_ref().map(|l| format!(" through the link {}", crate::PathDisplayExt::posix(l))).unwrap_or_default(),
        crate::PathDisplayExt::posix(.source_path),
        .link.as_ref().map(|_| "replace that link with a directory, ").unwrap_or_default()
    )]
    TargetIsSource {
        target: PathBuf,
        source_path: PathBuf,
        /// The link above the target that leads to the source.
        link: Option<PathBuf>,
    },

    #[error("some of the files cfgd deployed in {} were not taken back", path.posix())]
    DirectoryNotWithdrawn { path: PathBuf },

    #[error("{} was not taken back: {reason}", path.posix())]
    NotWithdrawn { path: PathBuf, reason: String },

    #[error(
        "{} was changed after the plan was made, so it stays; nothing declares it any more",
        path.posix()
    )]
    EditedSincePlanned { path: PathBuf },

    #[error(
        "{} holds files cfgd did not write, so it stays: {}",
        crate::PathDisplayExt::posix(.path),
        .files.iter().map(crate::PathDisplayExt::display_posix).collect::<Vec<_>>().join(", ")
    )]
    DirectoryNotCleared {
        path: PathBuf,
        /// The files in the way.
        files: Vec<PathBuf>,
    },

    #[error(
        "{} stays as it is: it cannot be recorded for a rollback ({why}); move it elsewhere and run the command again",
        crate::PathDisplayExt::posix(.path)
    )]
    FileNotRecorded { path: PathBuf, why: String },

    #[error(
        "{} stays as it is: it cannot be recorded for a rollback ({why}); cfgd edits this file in place, so make it readable and 10 MB or smaller, then run the command again",
        crate::PathDisplayExt::posix(.path)
    )]
    EditNotRecorded { path: PathBuf, why: String },

    #[error(
        "{} stays as it is: {} cannot be recorded for a rollback ({why}); move that file elsewhere and apply again",
        crate::PathDisplayExt::posix(.dir),
        crate::PathDisplayExt::posix(.path)
    )]
    NotRecorded {
        dir: PathBuf,
        /// The file whose content would be lost.
        path: PathBuf,
        why: String,
    },

    #[error(
        "{cause}; already written: {}",
        .written.iter().map(crate::PathDisplayExt::display_posix).collect::<Vec<_>>().join(", ")
    )]
    AfterWriting {
        /// Why the rest was not written.
        cause: Box<CfgdError>,
        /// The files the same action wrote first.
        written: Vec<PathBuf>,
    },

    #[error(
        "`encryption` needs a file, and {} is a directory: declare each encrypted file on its own",
        crate::PathDisplayExt::posix(.path)
    )]
    EncryptionNeedsFile { path: PathBuf },

    #[error(
        "interrupted at the unmanaged-file prompt for {}; nothing was applied",
        crate::PathDisplayExt::posix(.path)
    )]
    AdoptionPromptInterrupted { path: PathBuf },
}

#[derive(Debug, thiserror::Error)]
pub enum PackageError {
    // The manager IS registered, and two paths reach it: a `--phase packages`
    // run that bypassed the `Bootstrap` phase, and an unfiltered run whose
    // provision node FAILED — the install is not a dependent of that node, so
    // it is still dispatched and still asks. Naming a filter is therefore a
    // guess, and it read as one ("or drop --phase" against a command line
    // carrying no --phase); what holds for both is the phase that owns
    // provisioning, which is where the filtered run's recovery and the failed
    // run's reason both live.
    #[error(
        "{manager} is not provisioned — provisioning is the Bootstrap phase's: `cfgd apply --phase bootstrap.managers`"
    )]
    ManagerNotAvailable { manager: String },

    #[error("{manager} install failed: {message}")]
    InstallFailed { manager: String, message: String },

    #[error("{manager} uninstall failed: {message}")]
    UninstallFailed { manager: String, message: String },

    #[error("{manager} failed to list installed packages: {message}")]
    ListFailed { manager: String, message: String },

    // Apart from every other refresh failure, which is best-effort: a refresh
    // the machine refused to let cfgd run is a failed action.
    #[error("{manager} index refresh denied: {message}")]
    RefreshDenied { manager: String, message: String },

    #[error("{manager} command failed: {source}")]
    CommandFailed {
        manager: String,
        source: std::io::Error,
    },

    // The message says what happened and names the manager it happened to, so
    // the variant adds no label of its own: `provision cargo via apt (rustc)`
    // already wears the ✗ and the subject, and `package error: cargo bootstrap
    // failed: cargo not on PATH …` said cargo three times and "bootstrap"
    // twice for one failure. The word was wrong as often as it was redundant —
    // a declared route runs no cascade at all.
    #[error("{message}")]
    BootstrapFailed { manager: String, message: String },

    // The manager IS on the machine and would run; what forbids it is the
    // declaring module's own floor, which this run already judged unmet. The
    // message carries the whole reason because `ManagerNotAvailable`'s recovery
    // (run the Bootstrap phase) is the wrong advice here: no phase raises a
    // toolchain, the operator does.
    #[error("{message}")]
    ManagerBelowFloor { manager: String, message: String },

    // The manager is not registered at all — no phase can provision a name
    // that does not exist, so this carries no phase-run guidance (unlike
    // `ManagerNotAvailable`, whose recovery is always the `Bootstrap`
    // phase).
    #[error("package manager '{manager}' not available")]
    ManagerNotFound { manager: String },

    // A worker thread that unwinds without reporting would leave the apply
    // coordinator waiting on a message that can no longer arrive, so a lane
    // catches its own unwind and fails the action instead of hanging the run.
    #[error("{manager} package work panicked")]
    LanePanicked { manager: String },

    // A coordinator invariant failure, not a package failure: `pick_next`
    // left this action `Waiting` with nothing running and nothing left to
    // dispatch, so no lane will ever run it. Reported as a failed action
    // (rather than silently dropped) so the run's status — and its exit
    // code — cannot read `Success` over a shortfall it walked away from.
    #[error("{manager} dispatch stalled — no lane ever became available for this action")]
    LaneStalled { manager: String },

    // The coordinator's inbox disconnected with work still outstanding: every
    // worker handle was dropped without a `Finished` message ever landing,
    // which a lane's own panic guard cannot see (a worker the OS killed, a
    // scoped thread that never started). Reported per outstanding action for
    // the same reason `LaneStalled` is — an action neither the exit code nor
    // the tree ever hears about is a shortfall the run would walk away from
    // reporting success.
    #[error("{manager} lane ended without reporting — this action never ran to completion")]
    LaneLost { manager: String },

    // A `Bootstrap` node whose dependency failed. It never ran: what it was
    // waiting to be handed does not exist, so running it anyway would be the
    // silent bootstrap that phase exists to replace. Named after the ROOT
    // failure rather than the nearest link, so the line points at what to fix.
    #[error("did not run — {dependency} failed earlier in this phase")]
    DependencyFailed { dependency: String },
}

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("sops not found — run `cfgd doctor --fix` to install it")]
    SopsNotFound,

    #[error("sops encryption failed for {path}: {message}")]
    EncryptionFailed { path: PathBuf, message: String },

    #[error("sops decryption failed for {path}: {message}")]
    DecryptionFailed { path: PathBuf, message: String },

    #[error("secret provider '{provider}' not available — {hint}")]
    ProviderNotAvailable { provider: String, hint: String },

    #[error("secret reference unresolvable: {reference}")]
    UnresolvableRef { reference: String },

    #[error("age key not found at {path}")]
    AgeKeyNotFound { path: PathBuf },
}

/// A declared script that did not do its work: a lifecycle hook, a module's
/// script or a package's install script.
///
/// A script runs only once an apply is under way, so each of these exits as a
/// failed apply does. The config that declares the script is valid.
#[derive(Debug, thiserror::Error)]
pub enum ScriptError {
    /// Ended with a failure status, or ran past one of its timeouts.
    #[error("{message}")]
    Failed { message: String },

    #[error("script '{script}' interrupted by signal")]
    Interrupted { script: String },

    /// Never started: a missing working directory or interpreter, a file with
    /// no executable bit, a setting this script cannot take.
    #[error("{message}")]
    CannotRun { message: String },

    /// The run ended because a hook that has to succeed before it did not.
    #[error("pre-script failed, aborting apply: {action}")]
    StoppedApply { action: String },
}

/// Failures of a declarative backup (`spec.backups[]`).
///
/// Most of these are recorded as the `error` of a failed run rather than
/// returned to the caller — see [`crate::backup::run_backup`]. They are typed
/// anyway so every surface (recorded row, terminal line, future `-o json`)
/// renders the same wording for the same failure.
#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("backup '{name}': source does not exist: {}", .path.posix())]
    SourceMissing { name: String, path: PathBuf },

    #[error("backup '{name}': cannot read source {}: {source}", .path.posix())]
    SourceUnreadable {
        name: String,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("backup '{name}': cannot write snapshot to {}: {source}", .path.posix())]
    CopyFailed {
        name: String,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error(
        "backup '{name}': namePattern rendered the unusable snapshot name '{rendered}' ({message}); \
         {{filename}} was '{source_filename}' — if the filename itself is what makes the name \
         unusable, set an explicit namePattern that does not use it"
    )]
    InvalidSnapshotName {
        name: String,
        rendered: String,
        source_filename: String,
        message: String,
    },

    #[error("backup '{name}': {source}")]
    DestinationNotAllowed {
        name: String,
        #[source]
        source: Box<CompositionError>,
    },

    #[error(
        "backup '{name}': destination {} is inside source {} — every snapshot would be copied into the next one, without end; move the destination outside the source",
        .destination.posix(), .source_path.posix()
    )]
    DestinationInsideSource {
        name: String,
        source_path: PathBuf,
        destination: PathBuf,
    },

    #[error(
        "backup '{name}': the snapshot path {} collides with source {} — taking it would destroy the data being backed up; change namePattern or destination",
        .snapshot.posix(), .source_path.posix()
    )]
    SnapshotCollidesWithSource {
        name: String,
        source_path: PathBuf,
        snapshot: PathBuf,
    },

    #[error("backup '{name}': {phase} hook failed: {message}")]
    HookFailed {
        name: String,
        phase: &'static str,
        message: String,
    },

    /// `cfgd backup run <name>` (or the daemon) named a backup that is not in
    /// the active profile's `spec.backups[]`. `valid` lists every declared
    /// name so the caller can render "did you mean" without a second lookup.
    #[error(
        "backup '{name}' not found{}",
        if .valid.is_empty() {
            String::new()
        } else {
            format!(" — valid backups: {}", .valid.join(", "))
        }
    )]
    UnknownName { name: String, valid: Vec<String> },

    /// Another process (or another thread of this one) is already running this
    /// exact backup. Reported instead of waiting: the engine's staging path,
    /// destination replace, and retention prune all assume a single writer per
    /// unit, and two runs of one unit a second apart produce a torn snapshot
    /// recorded as a success.
    #[error(
        "backup '{name}' is already running ({holder}); wait for it to finish or stop the other run"
    )]
    Busy { name: String, holder: String },

    /// `cfgd backup restore <name>` on a unit that has never produced a
    /// snapshot. Distinct from [`BackupError::SnapshotNotFound`]: there is no
    /// list of alternatives to offer, only a run to take first.
    #[error("backup '{name}': no snapshots to restore — run `cfgd backup run {name}` first")]
    NoSnapshots { name: String },

    /// `--at` named a snapshot this unit has no record of. `available` lists
    /// every restorable snapshot, newest first, so the caller can render the
    /// alternatives without a second lookup — the same shape
    /// [`BackupError::UnknownName`] uses for backup names.
    #[error(
        "backup '{name}': no snapshot matches '{requested}'{}",
        if .available.is_empty() {
            String::new()
        } else {
            format!(" — available snapshots: {}", .available.join(", "))
        }
    )]
    SnapshotNotFound {
        name: String,
        requested: String,
        available: Vec<String>,
    },

    /// `--at` was given a timestamp fragment that more than one snapshot name
    /// contains. Refused rather than resolved to the newest match: a restore
    /// overwrites live data, and guessing which snapshot the operator meant is
    /// the one place that must not be guessed.
    #[error(
        "backup '{name}': '{requested}' matches {} snapshots ({}); pass the full snapshot name",
        .matches.len(), .matches.join(", ")
    )]
    AmbiguousSnapshot {
        name: String,
        requested: String,
        matches: Vec<String>,
    },

    /// The selected snapshot vanished between being listed and being staged —
    /// a concurrent prune, or a hand-deleted destination.
    #[error(
        "backup '{name}': snapshot {} is no longer on disk; it may have been pruned since it was listed",
        .path.posix()
    )]
    SnapshotMissing { name: String, path: PathBuf },

    #[error("backup '{name}': cannot stage snapshot {} for restore: {source}", .path.posix())]
    StagingFailed {
        name: String,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("backup '{name}': cannot restore into {}: {source}", .path.posix())]
    RestoreFailed {
        name: String,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// The snapshot and the restore target disagree about what they are. A
    /// file snapshot published over a directory target would delete the whole
    /// directory on the way to the rename, which is well past overlay
    /// semantics, so both directions are refused before anything is touched.
    #[error(
        "backup '{name}': the snapshot is a {snapshot_kind} but the restore target {} is a {target_kind}; \
         remove or rename the target, or restore elsewhere with --to",
        .target.posix()
    )]
    RestoreKindMismatch {
        name: String,
        target: PathBuf,
        snapshot_kind: &'static str,
        target_kind: &'static str,
    },

    /// The safety copy taken immediately before a restore-to-source could not
    /// be written. The restore is abandoned: overwriting live data
    /// whose current contents were NOT captured is the failure mode the safety
    /// copy exists to prevent.
    #[error(
        "backup '{name}': the safety copy of the current source failed ({message}); \
         refusing to overwrite data that is not backed up — fix the failure, or pass --to to restore elsewhere"
    )]
    SafetyBackupFailed { name: String, message: String },

    /// `cfgd backup rollback <name>` on a unit whose source has no
    /// `.cfgd-backup` sidecar beside it. Nothing displaced the source, so
    /// there is nothing to put back — and the verb that would leave one is
    /// the one the message names.
    #[error(
        "backup '{name}': no rollback copy beside {}; a rollback puts back the sidecar a restore or an apply left there",
        .source_path.posix()
    )]
    NoRollbackCopy { name: String, source_path: PathBuf },

    /// A fatal failure aborted a restore while the unit's `postBackup` hook
    /// ALSO failed on the way out. Carried as one error because the abort is
    /// the primary condition, but a structured-output consumer would never
    /// see a hook failure reported only as a stderr status line.
    #[error("{fatal}; additionally: {post_message}")]
    RestoreAbortHookFailed {
        #[source]
        fatal: Box<CfgdError>,
        post_message: String,
    },

    /// A `--to` that points at (or into) the unit's own snapshot destination.
    /// Restoring there would overwrite the snapshot store with one of its own
    /// snapshots and desynchronize it from the run records retention walks.
    #[error(
        "backup '{name}': restore target {} is inside the snapshot destination {}; \
         restoring there would overwrite the snapshot store",
        .target.posix(), .destination.posix()
    )]
    RestoreTargetInsideDestination {
        name: String,
        target: PathBuf,
        destination: PathBuf,
    },
}

/// A `SystemConfigurator` could not be driven.
#[derive(Debug, thiserror::Error)]
pub enum SystemError {
    #[error("'{configurator}' is unavailable: {tool} is not on PATH")]
    ConfiguratorUnavailable { configurator: String, tool: String },
}

#[derive(Debug, thiserror::Error)]
pub enum StateError {
    #[error("no apply found with ID {apply_id}")]
    ApplyNotFound { apply_id: i64 },

    #[error("state database error: {0}")]
    Database(String),

    #[error(
        "the oldest record of {path} holds content cfgd deployed, so what stood there before cfgd is not known"
    )]
    OriginalUnknown { path: String },

    #[error(
        "the link {link} leads {path} elsewhere, and cfgd has no record of what delivered it (replace the link with a directory, or declare the file again and run `cfgd apply`, which records it)"
    )]
    DeliveryUnknown { path: String, link: String },

    #[error(
        "{path} is a link, and cfgd has no record of what wrote through it (declare the file again and run `cfgd apply`, which records it)"
    )]
    LinkWriterUnknown { path: String },

    #[error("migration failed: {message}")]
    MigrationFailed { message: String },

    /// The store's `store_identity` table holds no row, which only a
    /// hand-edited database reaches: migration 30 mints one for every store.
    #[error("the state store carries no identity: its store_identity table is empty")]
    IdentityMissing,

    #[error("state directory not writable: {path}")]
    DirectoryNotWritable { path: PathBuf },

    #[error("the state store {path} belongs to {owner}, and this user cannot read it")]
    StoreOfAnotherUser { path: PathBuf, owner: String },

    /// The directory the state store is in refuses this user, so nothing can
    /// be said about the store itself.
    #[error("the state directory {path} belongs to {owner}, and this user cannot open it")]
    DirectoryOfAnotherUser { path: PathBuf, owner: String },

    #[error("state filesystem I/O failed at {path}: {source}")]
    FilesystemIo {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("state serialization failed ({context}): {source}")]
    Serialize {
        context: &'static str,
        #[source]
        source: serde_json::Error,
    },

    // The plan hash IS the serialization of the actions, so an action that
    // cannot be written has no hash to contribute and no honest one to omit:
    // dropping it would let two different plans record the same
    // `applies.plan_hash`. The action is named the way every other reader of
    // one names it, by its `(type, id)` pair.
    #[error("the {rtype} action '{rid}' cannot be serialized, so the plan has no hash: {source}")]
    PlanActionUnserializable {
        rtype: String,
        rid: String,
        #[source]
        source: serde_json::Error,
    },

    #[error("apply lock held by another process: {holder}")]
    ApplyLockHeld { holder: String },

    // The lock-acquire identity re-check spent its budget without ever
    // confirming the locked file was still the one the path names. Nobody is
    // known to hold anything, so this deliberately names the file rather than
    // a holder: sending the operator after a PID would be a lie, and the
    // source-lock path must not read the failure as contention.
    #[error(
        "could not safely acquire the lock at {path}: the lock file kept changing underneath the acquire"
    )]
    LockFileUnstable { path: PathBuf },

    // Every SQLite access from a concurrent install lane is a message to the
    // coordinator, which owns the one connection; this is that message failing
    // to make the round trip.
    #[error("package state unreachable from an install lane: {reason}")]
    LaneUnreachable { reason: String },
}

impl From<rusqlite::Error> for StateError {
    fn from(e: rusqlite::Error) -> Self {
        StateError::Database(e.to_string())
    }
}

impl From<CompositionError> for CfgdError {
    fn from(e: CompositionError) -> Self {
        CfgdError::Composition(Box::new(e))
    }
}

impl From<rusqlite::Error> for CfgdError {
    fn from(e: rusqlite::Error) -> Self {
        CfgdError::State(StateError::Database(e.to_string()))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[error("source '{name}' not found")]
    NotFound { name: String },

    #[error("failed to fetch source '{name}': {}", crate::display_urls_in(.message))]
    FetchFailed { name: String, message: String },

    #[error("invalid ConfigSource manifest in '{name}': {message}")]
    InvalidManifest { name: String, message: String },

    #[error("no git ref matched pin '{pin}' for source '{name}'{}", .available.as_ref().map(|a| format!(" (available tags: {a})")).unwrap_or_default())]
    PinRefNotFound {
        name: String,
        pin: String,
        available: Option<String>,
    },

    #[error("source '{name}' provides neither profiles nor modules")]
    EmptyProvides { name: String },

    #[error("profile '{profile}' not found in source '{name}'")]
    ProfileNotFound { name: String, profile: String },

    #[error("source cache error: {message}")]
    CacheError { message: String },

    #[error("git error for source '{name}': {}", crate::display_urls_in(.message))]
    GitError { name: String, message: String },

    #[error("signature verification failed for source '{name}': {message}")]
    SignatureVerificationFailed { name: String, message: String },

    #[error("source '{name}' is cached at commit {}, which asks for permissions nobody approved: {changes}", crate::short_commit(.commit))]
    UnapprovedPermissions {
        name: String,
        commit: String,
        changes: String,
    },
}

impl SourceError {
    /// The failure WITHOUT the source's own name, for a row already rendered
    /// under a `source:<name>` owner. [`Display`] keeps the full sentence for a
    /// top-level boundary that has no heading to inherit the subject from;
    /// under one, repeating the name puts it on the line twice.
    ///
    /// [`Display`]: std::fmt::Display
    pub fn cause(&self) -> String {
        match self {
            Self::NotFound { .. } => "not found".to_string(),
            Self::FetchFailed { message, .. } => {
                format!("fetch failed: {}", crate::display_urls_in(message))
            }
            Self::InvalidManifest { message, .. } => {
                format!("invalid ConfigSource manifest: {message}")
            }
            Self::PinRefNotFound { pin, available, .. } => format!(
                "no git ref matched pin '{pin}'{}",
                available
                    .as_ref()
                    .map(|a| format!(" (available tags: {a})"))
                    .unwrap_or_default()
            ),
            Self::EmptyProvides { .. } => "provides neither profiles nor modules".to_string(),
            Self::ProfileNotFound { profile, .. } => format!("profile '{profile}' not found"),
            // The one variant carrying no name: its Display already reads as a
            // cause, so the two forms coincide rather than one being derived.
            Self::CacheError { message } => format!("source cache error: {message}"),
            Self::GitError { message, .. } => {
                format!("git error: {}", crate::display_urls_in(message))
            }
            Self::SignatureVerificationFailed { message, .. } => {
                format!("signature verification failed: {message}")
            }
            Self::UnapprovedPermissions {
                commit, changes, ..
            } => format!(
                "the cached commit {} asks for permissions nobody approved: {changes}",
                crate::short_commit(commit)
            ),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CompositionError {
    #[error("cannot override locked resource '{resource}' from source '{source_name}'")]
    LockedResource {
        source_name: String,
        resource: String,
    },

    #[error("cannot remove required resource '{resource}' from source '{source_name}'")]
    RequiredResource {
        source_name: String,
        resource: String,
    },

    #[error(
        "source '{source_name}' writes to '{path}', which its constraints.allowedTargetPaths does not allow (the source's author can add the path to that list in cfgd-source.yaml, or change the target)"
    )]
    PathNotAllowed { source_name: String, path: String },

    #[error(
        "source '{source_name}' writes to '{path}', which a symlink leads to '{place}', outside its constraints.allowedTargetPaths (replace that link; the source's author can add the path it leads to to that list in cfgd-source.yaml)"
    )]
    PathLeadsOutside {
        source_name: String,
        path: String,
        place: String,
    },

    #[error(
        "source '{source_name}' writes to '{path}', which a symlink leads to '{place}', and cfgd cannot tell whether a source delivered that link: {reason}"
    )]
    PathUnchecked {
        source_name: String,
        path: String,
        place: String,
        reason: String,
    },

    #[error("invalid overrides for source '{source_name}': {message}")]
    InvalidOverrides {
        source_name: String,
        message: String,
    },

    #[error(
        "unknown reject key '{key}' for source '{source_name}' (allowed: packages, env, aliases, modules)"
    )]
    InvalidReject { source_name: String, key: String },

    #[error(
        "{} (allow them with `cfgd source update {source_name} --allow-scripts`, which sets subscription.allowScripts: true; the source's author can set constraints.noScripts: false)",
        source_scripts_refusal(source_name, kind)
    )]
    ScriptsNotAllowed { source_name: String, kind: String },

    #[error(
        "source '{source_name}' carries {kind}, but its constraints.noSecretsRead does not allow it to read secrets (only the source's author can change this: remove the secret, or set spec.policy.constraints.noSecretsRead: false in cfgd-source.yaml)"
    )]
    SecretsNotAllowed { source_name: String, kind: String },

    #[error(
        "required source '{source_name}' is not available (not synced or failed to load); fix the source or set its sync.required to false"
    )]
    RequiredSourceUnavailable { source_name: String },

    #[error("source '{source_name}' template attempted to access local variable '{variable}'")]
    TemplateSandboxViolation {
        source_name: String,
        variable: String,
    },

    #[error(
        "source '{source_name}' attempted to modify system setting '{setting}' without permission"
    )]
    SystemChangeNotAllowed {
        source_name: String,
        setting: String,
    },

    #[error("conflict on '{resource}' between sources: {source_names:?}")]
    UnresolvableConflict {
        resource: String,
        source_names: Vec<String>,
    },

    #[error(
        "file '{path}' matches required-encryption target '{pattern}' in source '{source_name}' but has no encryption block"
    )]
    EncryptionRequired {
        source_name: String,
        path: String,
        pattern: String,
    },

    #[error(
        "file '{path}' matches required-encryption target '{pattern}' in source '{source_name}' but uses backend '{actual_backend}' instead of required '{required_backend}'"
    )]
    EncryptionBackendMismatch {
        source_name: String,
        path: String,
        pattern: String,
        actual_backend: String,
        required_backend: String,
    },

    #[error(
        "file '{path}' matches required-encryption target '{pattern}' in source '{source_name}' but uses mode '{actual_mode}' instead of required '{required_mode}'"
    )]
    EncryptionModeMismatch {
        source_name: String,
        path: String,
        pattern: String,
        actual_mode: String,
        required_mode: String,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum UpgradeError {
    #[error("failed to query GitHub releases: {message}")]
    ApiError { message: String },

    #[error(
        "GitHub API rate limit of {limit} requests is used up until {reset_at}; set {} or {} to a GitHub token to raise it",
        crate::upgrade::GITHUB_TOKEN_VARS[0],
        crate::upgrade::GITHUB_TOKEN_VARS[1]
    )]
    RateLimited { limit: u64, reset_at: String },

    #[error("no release found for {os}/{arch}")]
    NoAsset { os: String, arch: String },

    #[error("download failed: {message}")]
    DownloadFailed { message: String },

    #[error("checksum verification failed for {file}")]
    ChecksumMismatch { file: String },

    #[error("no checksum (.sha256) published for {file}")]
    ChecksumMissing { file: String },

    #[error("published checksum file was empty or malformed")]
    ChecksumsEmpty,

    #[error("failed to install binary: {message}")]
    InstallFailed { message: String },

    #[error("version parse error: {message}")]
    VersionParse { message: String },

    #[error(
        "strict cosign verification required but unavailable: {reason} — re-run without --require-cosign / unset CFGD_REQUIRE_COSIGN to allow SHA256-only fallback"
    )]
    CosignRequired { reason: String },
}

#[derive(Debug, thiserror::Error)]
pub enum ModuleError {
    #[error("module not found: {name}")]
    NotFound { name: String },

    #[error(
        "module '{name}' is declared by source '{source_name}' (provides.modules) but its body is missing from that source — the publisher must add modules/{name}/module.yaml, or run `cfgd source update {source_name}`"
    )]
    OfferedButMissing { name: String, source_name: String },

    #[error("module registry not found: {name}")]
    RegistryNotFound { name: String },

    #[error("module dependency cycle: {chain:?}")]
    DependencyCycle { chain: Vec<String> },

    #[error("module '{module}' depends on '{dependency}' which is not available")]
    MissingDependency { module: String, dependency: String },

    #[error(
        "module '{module}' depends on '{dependency}', which is skipped on this platform ({dependency} requires: {platforms})"
    )]
    DependencyPlatformSkipped {
        module: String,
        dependency: String,
        platforms: String,
    },

    #[error("package '{package}' in module '{module}' cannot be resolved: {reason}")]
    UnresolvablePackage {
        module: String,
        package: String,
        reason: String,
    },

    #[error(
        "failed to fetch git source for module '{}': {}: {}",
        crate::display_url(.module),
        crate::display_url(.url),
        crate::display_output_naming(Some(.url), .message)
    )]
    GitFetchFailed {
        module: String,
        url: String,
        message: String,
    },

    #[error("module '{}' has invalid spec: {message}", crate::display_url(.name))]
    InvalidSpec { name: String, message: String },

    /// A module's own file could not be read or parsed. The parser knows
    /// neither the module nor the file, so the loader adds both here.
    #[error("module '{name}' ({path}): {source}", path = .path.posix())]
    Unloadable {
        name: String,
        path: PathBuf,
        #[source]
        source: Box<CfgdError>,
    },

    #[error(
        "{} (allow them with `cfgd source update {source_name} --allow-scripts`, which sets subscription.allowScripts: true; the source's author can set constraints.noScripts: false)",
        module_scripts_refusal(module, source_name, kind)
    )]
    ScriptsNotAllowed {
        source_name: String,
        module: String,
        kind: String,
    },

    /// A source-delivered module does something its source's constraints forbid.
    #[error("module '{module}': {source}")]
    ConstraintViolated {
        module: String,
        #[source]
        source: Box<CfgdError>,
    },

    #[error(
        "lockfile integrity check failed for module '{name}': expected {expected}, got {actual}"
    )]
    IntegrityMismatch {
        name: String,
        expected: String,
        actual: String,
    },

    #[error(
        "remote module '{}' requires a pinned ref (tag or commit) — branch tracking is not allowed for security",
        crate::display_url(.name)
    )]
    UnpinnedRemoteModule { name: String },

    #[error(
        "module source fetch failed for '{}': {}",
        crate::display_url(.url),
        crate::display_output_naming(Some(.url), .message)
    )]
    SourceFetchFailed { url: String, message: String },
}

#[derive(Debug, thiserror::Error)]
pub enum GenerateError {
    #[error("validation failed: {message}")]
    ValidationFailed { message: String },

    #[error("file access denied: {path} — {reason}")]
    FileAccessDenied { path: PathBuf, reason: String },

    #[error("AI provider error: {message}")]
    ProviderError { message: String },

    #[error("API key not found in environment variable '{env_var}'")]
    ApiKeyNotFound { env_var: String },
}

#[derive(Debug, thiserror::Error)]
pub enum SkillError {
    #[error(
        "unknown provider '{name}'{}",
        if .valid.is_empty() {
            String::new()
        } else {
            format!(" — valid providers: {}", .valid.join(", "))
        }
    )]
    UnknownProvider { name: String, valid: Vec<String> },

    #[error("failed to render skill for provider '{provider}': {message}")]
    Render { provider: String, message: String },

    #[error("provider detection failed for '{provider}': {message}")]
    Detect { provider: String, message: String },

    #[error("failed to write skill file: {0}")]
    Write(#[source] std::io::Error),

    #[error("failed to acquire skill-file lock: {0}")]
    Lock(#[source] Box<CfgdError>),
}

#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    #[error("daemon already running (pid {pid})")]
    AlreadyRunning { pid: u32 },

    #[error("health socket unavailable: {message}")]
    HealthSocketError { message: String },

    #[error("service install failed: {message}")]
    ServiceInstallFailed { message: String },

    #[error("service error: {message}")]
    ServiceError { message: String },

    /// `cfgd.service` is masked (`systemctl mask`, or an empty file), which a
    /// unit cfgd wrote would replace or override. `path` is the mask file,
    /// `None` when the manager answered masked and no mask file could be
    /// located. `remedy` is the clause saying how to remove that mask: the
    /// `systemctl unmask` form that acts on its directory, deleting the file,
    /// or, with no file located, the `systemctl status` command that shows it.
    #[error("{}, so no unit was written; {remedy}", masked_subject(.path.as_deref()))]
    ServiceMasked {
        path: Option<String>,
        remedy: String,
    },

    #[error("watch error: {message}")]
    WatchError { message: String },
}

/// A daemon service verb (`install_daemon_service`, `start_daemon_service`,
/// `uninstall_daemon_service`) that failed after it had already found something to
/// report, carrying those lines beside the failure.
///
/// A stop that failed before the unit could not be removed, or the line naming
/// where a unit was going before its write failed, is still true after the
/// failure, and the reader needs it to act on the failure.
#[derive(Debug, thiserror::Error)]
#[error("{error}")]
pub struct ServiceVerbError {
    /// What failed.
    pub error: Box<CfgdError>,
    /// The lines the verb had to report before it failed, in order.
    pub notes: Vec<crate::daemon::ServiceNote>,
}

impl ServiceVerbError {
    /// `error`, carrying the lines collected before it.
    pub fn with_notes(error: impl Into<CfgdError>, notes: Vec<crate::daemon::ServiceNote>) -> Self {
        Self {
            error: Box::new(error.into()),
            notes,
        }
    }
}

impl From<CfgdError> for ServiceVerbError {
    fn from(error: CfgdError) -> Self {
        Self::with_notes(error, Vec::new())
    }
}

impl From<DaemonError> for ServiceVerbError {
    fn from(error: DaemonError) -> Self {
        Self::with_notes(error, Vec::new())
    }
}

impl From<StateError> for ServiceVerbError {
    fn from(error: StateError) -> Self {
        Self::with_notes(error, Vec::new())
    }
}

impl From<ServiceVerbError> for CfgdError {
    fn from(error: ServiceVerbError) -> Self {
        *error.error
    }
}

#[derive(Debug, thiserror::Error)]
pub enum OciError {
    #[error("invalid OCI reference: {reference}")]
    InvalidReference { reference: String },

    #[error("registry authentication failed for {registry}: {message}")]
    AuthFailed { registry: String, message: String },

    #[error("registry request failed: {message}")]
    RequestFailed { message: String },

    #[error("blob upload failed for {digest}: {message}")]
    BlobUploadFailed { digest: String, message: String },

    #[error("manifest push failed: {message}")]
    ManifestPushFailed { message: String },

    #[error("manifest not found: {reference}")]
    ManifestNotFound { reference: String },

    #[error(
        "cannot push a module to digest reference {reference}: a digest names one manifest \
         and cannot be re-pointed at an index of platforms; push to a tag"
    )]
    PushToDigest { reference: String },

    #[error(
        "{reference} holds a manifest with no {annotation} annotation, so its platform cannot \
         be listed in an index beside the one being pushed; delete that tag in the registry, \
         or push to a different tag"
    )]
    TagPlatformUnknown {
        reference: String,
        annotation: String,
    },

    #[error(
        "{reference} lists no manifest for {platform}; it holds {}",
        if available.is_empty() { "none".to_string() } else { available.join(", ") }
    )]
    PlatformNotInIndex {
        reference: String,
        platform: String,
        available: Vec<String>,
    },

    #[error("blob not found: {digest}")]
    BlobNotFound { digest: String },

    #[error("module.yaml not found in {dir}")]
    ModuleYamlNotFound { dir: PathBuf },

    #[error("archive error: {message}")]
    ArchiveError { message: String },

    #[error("build error: {message}")]
    BuildError { message: String },

    #[error("signing error: {message}")]
    SigningError { message: String },

    #[error("signature verification failed for {reference}: {message}")]
    VerificationFailed { reference: String, message: String },

    #[error("attestation error: {message}")]
    AttestationError { message: String },

    #[error("{tool} not found — install it or add it to PATH")]
    ToolNotFound { tool: String },

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fetch_error_names_its_url_without_the_credentials() {
        let url = || "https://u:s3cr3t@a.test/x.git".to_string();
        let git = |message| format!("fatal: unable to access '{message}'");
        let errors: Vec<CfgdError> = vec![
            SourceError::FetchFailed {
                name: "team".into(),
                message: git(url()),
            }
            .into(),
            SourceError::GitError {
                name: "team".into(),
                message: git(url()),
            }
            .into(),
            ModuleError::GitFetchFailed {
                module: "tool".into(),
                url: url(),
                message: git(url()),
            }
            .into(),
            ModuleError::SourceFetchFailed {
                url: url(),
                message: git(url()),
            }
            .into(),
        ];
        for error in &errors {
            let mut rendered = vec![error.to_string()];
            if let CfgdError::Source(source) = error {
                rendered.push(source.cause());
            }
            for text in rendered {
                assert!(
                    !text.contains("s3cr3t") && text.contains("https://a.test/x.git"),
                    "{text}"
                );
            }
        }
    }

    /// A path still under `~` is spelled with `/` throughout. cfgd joins file
    /// names onto what the user wrote, and Windows joins with `\\`.
    #[test]
    fn every_unset_home_error_spells_its_tilde_path_with_one_separator() {
        let path = PathBuf::from("~/s").join("cfgd.yaml");
        for error in [
            ConfigError::HomeUnresolved { path: path.clone() },
            ConfigError::PathHomeUnresolved {
                role: "state directory",
                path: path.clone(),
            },
            ConfigError::EnvHomeUnresolved { path: path.clone() },
        ] {
            let message = error.to_string();
            assert!(message.contains(" ~/s/cfgd.yaml"), "{message}");
        }
    }

    #[test]
    fn the_config_unset_home_error_names_the_home_variables_this_os_reads() {
        let message = ConfigError::HomeUnresolved {
            path: PathBuf::from("~/cfgd.yaml"),
        }
        .to_string();
        assert!(
            message.contains(&format!("({} unset)", crate::HOME_ENV_VARS))
                && message.contains(&format!("set {} or", crate::HOME_ENV_VAR)),
            "{message}"
        );
    }

    #[test]
    fn the_directory_unset_home_error_names_the_home_variables_this_os_reads() {
        let message = ConfigError::PathHomeUnresolved {
            role: "state directory",
            path: PathBuf::from("~/s"),
        }
        .to_string();
        assert!(
            message.contains(&format!("({} unset)", crate::HOME_ENV_VARS))
                && message.contains(&format!("set {} or", crate::HOME_ENV_VAR)),
            "{message}"
        );
    }

    /// No error a row renders opens on a category label.
    ///
    /// `✗ provision cargo via apt — package error: cargo bootstrap failed:
    /// cargo still not available after bootstrap` stacked three layers on one
    /// failure: the glyph already said failed, the row's subject already said
    /// cargo, and "package error" is a domain a `-o json` consumer reads off
    /// `CfgdError::kind()` rather than off the prose. A label earns its place
    /// only when it is LOAD-BEARING for some member of its inner enum — a
    /// sentence that does not name its own subject.
    ///
    /// The verdict is a judgment, not a predicate a scan can compute, so the
    /// table below IS the judgment: a new `CfgdError` variant fails this test
    /// until it is classified here, with the reason a labelled one keeps its
    /// label, and the source is checked against the verdict either way.
    #[test]
    fn no_error_a_row_renders_opens_on_a_category_label() {
        // (variant, label if the label is load-bearing, why)
        let verdicts: &[(&str, Option<&str>, &str)] = &[
            (
                "Config",
                Some("config error"),
                "`key '{key}' not found` names no config, and says so in its own comment",
            ),
            ("File", None, "every variant names a path or a target"),
            (
                "Package",
                None,
                "every variant names its manager, its dependency or its own cause",
            ),
            (
                "Secret",
                None,
                "every variant names sops, a provider, a path or a reference",
            ),
            (
                "System",
                None,
                "the one variant names the configurator and the tool",
            ),
            (
                "State",
                Some("state error"),
                "`migration failed: {message}` names no state",
            ),
            (
                "Daemon",
                Some("daemon error"),
                "`service error` / `watch error` name no daemon",
            ),
            ("Source", None, "every variant names the source"),
            (
                "Composition",
                None,
                "every variant names the source or the resource",
            ),
            (
                "Upgrade",
                Some("upgrade error"),
                "`download failed` / `version parse error` name no upgrade",
            ),
            ("Module", None, "every variant names the module or the url"),
            (
                "Generate",
                Some("generate error"),
                "`validation failed: {message}` names no generation",
            ),
            (
                "Oci",
                Some("oci error"),
                "`archive error` / `build error` / `signing error` name no artifact",
            ),
            (
                "Skill",
                None,
                "every variant names the provider or the skill file",
            ),
            ("Backup", None, "every variant opens `backup '{name}':`"),
            (
                "Script",
                None,
                "every sentence names the script, its guard or the module",
            ),
            (
                "Prompt",
                None,
                "an interrupted or cancelled prompt says so in full",
            ),
            (
                "Io",
                Some("io error"),
                "the inner is `std::io::Error`, whose Display names no subject at all",
            ),
        ];

        let src = crate::test_helpers::walked_file_body(
            &crate::test_helpers::workspace_root().join("crates/cfgd-core/src/errors/mod.rs"),
        );
        let start = src
            .find("pub enum CfgdError {")
            .expect("CfgdError is declared in this file");
        let body = &src[start..start + src[start..].find("\n}\n").expect("the enum closes")];

        let mut seen = Vec::new();
        let mut pending: Option<&str> = None;
        for line in body.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("#[error(") {
                pending = Some(if rest.starts_with("transparent") {
                    ""
                } else {
                    rest
                });
                continue;
            }
            let Some(attr) = pending else { continue };
            let Some(name) = trimmed.split('(').next().filter(|n| !n.is_empty()) else {
                continue;
            };
            pending = None;
            let (_, label, why) = verdicts.iter().find(|(v, _, _)| *v == name).unwrap_or_else(
                || {
                    panic!(
                        "`CfgdError::{name}` is unclassified: decide whether its inner sentences \
                         name their own subject, then add it to this table"
                    )
                },
            );
            match label {
                None => assert!(
                    attr.is_empty(),
                    "`CfgdError::{name}` is classified transparent ({why}) but its source \
                     still carries a label: {attr}"
                ),
                Some(label) => assert!(
                    attr.starts_with(&format!("\"{label}: ")),
                    "`CfgdError::{name}` keeps its label ({why}) but its source spells it {attr}"
                ),
            }
            seen.push(name);
        }
        assert_eq!(
            seen.len(),
            verdicts.len(),
            "the walk read every variant, found {seen:?}"
        );

        // The row the whole rule is about, end to end.
        let rendered = CfgdError::from(PackageError::BootstrapFailed {
            manager: "cargo".into(),
            message: "cargo not on PATH after apt installed rustc".into(),
        })
        .to_string();
        assert_eq!(rendered, "cargo not on PATH after apt installed rustc");
    }

    /// Table-driven: every `From<SubError> for CfgdError` variant in one test.
    #[test]
    fn all_sub_errors_convert_to_cfgd_error() {
        let cases: Vec<(CfgdError, &str)> = vec![
            (
                ConfigError::ProfileNotFound {
                    name: "test".into(),
                }
                .into(),
                "test",
            ),
            (
                ScriptError::StoppedApply {
                    action: "preApply: make".into(),
                }
                .into(),
                "preApply: make",
            ),
            (
                SourceError::NotFound {
                    name: "acme".into(),
                }
                .into(),
                "acme",
            ),
            (
                CompositionError::LockedResource {
                    source_name: "acme".into(),
                    resource: "~/.config/security.yaml".into(),
                }
                .into(),
                "locked",
            ),
            (
                UpgradeError::ChecksumMismatch {
                    file: "cfgd-0.2.0-linux-x86_64.tar.gz".into(),
                }
                .into(),
                "checksum",
            ),
            (
                ModuleError::NotFound {
                    name: "nvim".into(),
                }
                .into(),
                "nvim",
            ),
            (
                GenerateError::ValidationFailed {
                    message: "missing apiVersion".into(),
                }
                .into(),
                "missing apiVersion",
            ),
            (
                std::io::Error::new(std::io::ErrorKind::NotFound, "file missing").into(),
                "file missing",
            ),
        ];
        for (cfgd_err, needle) in &cases {
            assert!(
                cfgd_err.to_string().contains(needle),
                "expected '{}' in: {}",
                needle,
                cfgd_err,
            );
        }
    }

    #[test]
    fn rusqlite_error_converts_to_state_and_cfgd_errors() {
        let state_err: StateError = rusqlite::Error::QueryReturnedNoRows.into();
        assert!(
            matches!(state_err, StateError::Database(_)),
            "rusqlite error must map to StateError::Database",
        );

        let cfgd_err: CfgdError = rusqlite::Error::QueryReturnedNoRows.into();
        assert!(
            matches!(cfgd_err, CfgdError::State(StateError::Database(_))),
            "rusqlite error must map to CfgdError::State(Database)",
        );
    }

    #[test]
    fn kind_names_the_top_level_variant_not_the_literal_word_error() {
        let config_err: CfgdError = ConfigError::ProfileNotFound {
            name: "work".into(),
        }
        .into();
        assert_eq!(config_err.kind(), "config");

        let source_err: CfgdError = SourceError::NotFound {
            name: "acme".into(),
        }
        .into();
        assert_eq!(source_err.kind(), "source");

        let io_err: CfgdError = std::io::Error::new(std::io::ErrorKind::NotFound, "gone").into();
        assert_eq!(io_err.kind(), "io");

        let script_err: CfgdError = ScriptError::Interrupted {
            script: "make".into(),
        }
        .into();
        assert_eq!(script_err.kind(), "script");

        let prompt_err: CfgdError = inquire::InquireError::OperationInterrupted.into();
        assert_eq!(prompt_err.kind(), "prompt");
    }

    /// One of every [`SourceError`] variant, so a rule about how these read is
    /// asserted over the whole population rather than over whichever variants a
    /// test author happened to remember. A variant added without a line here
    /// fails to compile: the match below is exhaustive by construction.
    fn source_error_population(name: &str) -> Vec<SourceError> {
        let population = vec![
            SourceError::NotFound { name: name.into() },
            SourceError::FetchFailed {
                name: name.into(),
                message: "boom".into(),
            },
            SourceError::InvalidManifest {
                name: name.into(),
                message: "boom".into(),
            },
            SourceError::PinRefNotFound {
                name: name.into(),
                pin: "~1".into(),
                available: Some("v1.0.0".into()),
            },
            SourceError::EmptyProvides { name: name.into() },
            SourceError::ProfileNotFound {
                name: name.into(),
                profile: "work".into(),
            },
            SourceError::CacheError {
                message: "disk full".into(),
            },
            SourceError::GitError {
                name: name.into(),
                message: "boom".into(),
            },
            SourceError::SignatureVerificationFailed {
                name: name.into(),
                message: "boom".into(),
            },
            SourceError::UnapprovedPermissions {
                name: name.into(),
                commit: "a".repeat(40),
                changes: "Scripts have been enabled".into(),
            },
        ];
        // Exhaustiveness gate: a new variant has no arm here and fails to build,
        // which is what makes the population above a population rather than a list.
        for err in &population {
            match err {
                SourceError::NotFound { .. }
                | SourceError::FetchFailed { .. }
                | SourceError::InvalidManifest { .. }
                | SourceError::PinRefNotFound { .. }
                | SourceError::EmptyProvides { .. }
                | SourceError::ProfileNotFound { .. }
                | SourceError::CacheError { .. }
                | SourceError::GitError { .. }
                | SourceError::SignatureVerificationFailed { .. }
                | SourceError::UnapprovedPermissions { .. } => {}
            }
        }
        population
    }

    /// Every `SourceError` variant that embeds a source NAME must leave it out
    /// of `cause()`: the row rendering a cause sits under a `source:<name>`
    /// owner heading, and a cause repeating the name puts it on the line twice.
    /// Walk the whole population so the next variant trips here.
    #[test]
    fn every_named_source_error_leaves_its_name_out_of_its_cause() {
        const NAME: &str = "zzsentinelzz";
        let population: Vec<SourceError> = source_error_population(NAME)
            .into_iter()
            // The one nameless variant is asserted on separately below.
            .filter(|e| !matches!(e, SourceError::CacheError { .. }))
            .collect();
        for err in &population {
            let cause = err.cause();
            assert!(
                !cause.contains(NAME),
                "cause() must not name the source: {cause}"
            );
            assert!(!cause.is_empty(), "every variant states a cause");
            // Display keeps the full sentence, for a boundary with no heading.
            assert!(
                err.to_string().contains(NAME),
                "Display must still name the source: {err}"
            );
        }
        // The one nameless variant: cause and Display coincide.
        let cache = SourceError::CacheError {
            message: "disk full".into(),
        };
        assert_eq!(cache.cause(), cache.to_string());
    }

    /// A source failure renders under a `source:<name>` owner as
    /// `✗ sync failed — <cause>`, where the em-dash is the row's OWN glue
    /// between the outcome and its cause. A message that uses ` — ` again for
    /// a second clause puts two em-dashes with two different meanings on one
    /// line, which is the shape the source-error reword exists to remove —
    /// a second clause is parenthesised instead. Walk the whole population so
    /// the next variant, and the next literal in an existing one, trips here.
    #[test]
    fn no_source_error_uses_an_em_dash_as_a_clause_separator() {
        for err in source_error_population("acme") {
            for rendered in [err.to_string(), err.cause()] {
                assert!(
                    !rendered.contains(" — "),
                    "parenthesise the second clause instead: {rendered}"
                );
            }
        }
    }

    /// `CfgdError::Source` is transparent: no category prefix ahead of a
    /// sentence that already names the source and says what went wrong.
    #[test]
    fn a_wrapped_source_error_renders_without_a_category_prefix() {
        let wrapped: CfgdError = SourceError::NotFound {
            name: "acme".into(),
        }
        .into();
        assert_eq!(wrapped.to_string(), "source 'acme' not found");
        assert_eq!(wrapped.kind(), "source");
    }
}
