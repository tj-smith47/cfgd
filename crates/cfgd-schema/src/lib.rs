//! Config value types whose shape the local YAML parser and the Module CRD
//! schema must agree on.
//!
//! Both halves of cfgd describe the same file: `cfgd-core`'s parser reads it
//! out of `module.yaml`, and the cluster-side Module CRD accepts it as part of
//! a Kubernetes resource. Owning the types here — in a crate that depends on no
//! other cfgd crate and on neither kube nor k8s-openapi — is what lets the CRD
//! reuse them without the CSI node plugin, which builds `cfgd-core` with
//! `default-features = false`, inheriting that stack through them.

mod enum_de;

pub use enum_de::UnknownVariant;

// `case_insensitive_enum!` is `#[macro_export]`ed, so its expansion lands in
// crates that need not depend on serde themselves; `$crate::serde` is how it
// names the one this crate already has.
#[doc(hidden)]
pub use serde;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// File deployment strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, schemars::JsonSchema)]
pub enum FileStrategy {
    /// Create a symbolic link from target to source (default).
    #[default]
    Symlink,
    /// Copy source content to target.
    Copy,
    /// Render a Tera template and write the output (auto-selected for .tera files).
    Template,
    /// Create a hard link from target to source.
    Hardlink,
    /// Merge structured keys/values into the target, or pipe it through a
    /// script, leaving everything else untouched. Requires a `patch:` block.
    Patch,
}

case_insensitive_enum!(FileStrategy {
    "Symlink" => FileStrategy::Symlink,
    "Copy" => FileStrategy::Copy,
    "Template" => FileStrategy::Template,
    "Hardlink" => FileStrategy::Hardlink,
    "Patch" => FileStrategy::Patch,
});

impl FileStrategy {
    /// Whether the strategy is meaningful as the global `spec.fileStrategy`
    /// default.
    ///
    /// `Patch` is not: it is defined by a per-file `patch:` block, which a
    /// file inheriting the global default cannot have. The config parser and
    /// the published schema both derive their accepted value set from this, so
    /// an editor and `cfgd` can never disagree about it.
    pub fn valid_as_global_default(self) -> bool {
        !matches!(self, FileStrategy::Patch)
    }

    /// The lowercase word a report names this strategy by — a deploy row's
    /// child method, and the status table's Method column. Distinct from
    /// [`Self::as_str`], the canonical PascalCase wire/schema spelling: this
    /// is the ONE display spelling, so the two surfaces naming a resolved
    /// strategy cannot drift on casing the way an inline
    /// `.as_str().to_lowercase()` at each call site would invite.
    pub fn method_label(self) -> &'static str {
        match self {
            FileStrategy::Symlink => "symlink",
            FileStrategy::Copy => "copy",
            FileStrategy::Template => "template",
            FileStrategy::Hardlink => "hardlink",
            FileStrategy::Patch => "patch",
        }
    }

    /// The strategy a `module_file_manifest.strategy` column records, read
    /// back — the inverse of [`Self::as_str`], which is what the manifest
    /// writer persists. `None` for a value no variant spells, so a corrupt
    /// column degrades to an absent cell rather than a guessed method.
    pub fn from_recorded(recorded: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|s| recorded.eq_ignore_ascii_case(s.as_str()))
    }
}

/// File format used to interpret and re-serialize a `Patch`-strategy target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub enum PatchFormat {
    /// INI sections/keys, edited line-by-line to preserve comments and layout.
    Ini,
    /// JSON, re-serialized on write (no comments to preserve).
    Json,
    /// YAML; comments are NOT preserved across a merge (see docs for the caveat).
    Yaml,
    /// TOML, edited in place to preserve comments and layout.
    Toml,
}

case_insensitive_enum!(PatchFormat {
    "Ini" => PatchFormat::Ini,
    "Json" => PatchFormat::Json,
    "Yaml" => PatchFormat::Yaml,
    "Toml" => PatchFormat::Toml,
});

/// Configuration for the `Patch` file strategy: a structured merge (`ensure`)
/// or a content-rewriting script, applied on top of the target's current
/// content.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PatchSpec {
    /// File format to parse the target as. Inferred from the target's
    /// extension when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<PatchFormat>,
    /// Keys/values to deep-merge into the target, leaving unmentioned keys
    /// untouched. Values are literal (no template rendering). Mutually
    /// exclusive with `script`.
    #[serde(
        default,
        deserialize_with = "deserialize_ensure",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Option<serde_json::Value>")]
    pub ensure: Option<serde_yaml::Value>,
    /// A script path or an inline command that receives the target's current
    /// content on stdin and writes the new content to stdout. A relative path
    /// resolves against the module directory for a module file
    /// (`spec.files[]`) and against the config directory for a profile file
    /// (`spec.files.managed[]`); a value that resolves to no file is run as an
    /// inline command. Mutually exclusive with `ensure`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    /// Name of the source whose `constraints.noScripts` bars this filter, set
    /// by composition when the subscriber did not opt in.
    ///
    /// Not part of the config surface (`#[serde(skip)]`, so `deny_unknown_fields`
    /// rejects it in YAML and it never reaches the published schema): composition
    /// is the only writer. Poisoning the spec rather than dropping it keeps the
    /// file visible on read-only surfaces while making the filter unrunnable by
    /// construction — every evaluation path funnels through `compute_patched`,
    /// which refuses a marked spec.
    // plan-skip-ok: a plan file reads it back `None`, so the poison a composition
    // applied does not survive one — a file-driven run recomposes and leaves
    // the mark untrusted. Serializing it would add a key to the published schema
    // that `deny_unknown_fields` then refuses in YAML, and rewrite every stored
    // `plan_hash`, this spec riding inside `FileAction::{Create,Update}`.
    #[serde(skip)]
    pub blocked_by: Option<String>,
}

/// Read `patch.ensure`, refusing a mapping key that is not a string.
///
/// The field is declared to the world as `Option<serde_json::Value>`
/// (`#[schemars(with = ...)]`), and a JSON object keys on strings alone. The
/// YAML parser behind it is wider: `? [a, b]` gives a sequence-keyed mapping,
/// and `1: x` a number-keyed one. Such a value has no JSON spelling, so
/// `serde_json` refuses the whole action carrying it when the reconciler's plan
/// is written out or hashed, and a number key that does survive comes back as
/// the string `"1"`, which is a different patch from the one that was declared.
/// The refusal lands here, at the one parse boundary every holder shares (the
/// profile's managed files, a module body, the Module CRD, a plan file read
/// back), so no caller has to remember to ask.
fn deserialize_ensure<'de, D>(de: D) -> std::result::Result<Option<serde_yaml::Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_yaml::Value>::deserialize(de)?;
    if let Some(inner) = &value {
        refuse_unstringed_key("patch.ensure", inner).map_err(serde::de::Error::custom)?;
    }
    Ok(value)
}

/// Refuse a non-string mapping key anywhere under `value`, naming where it sits.
fn refuse_unstringed_key(path: &str, value: &serde_yaml::Value) -> std::result::Result<(), String> {
    match value {
        serde_yaml::Value::Mapping(map) => {
            for (key, nested) in map {
                let serde_yaml::Value::String(name) = key else {
                    let rendered = serde_yaml::to_string(key)
                        .unwrap_or_else(|_| format!("{key:?}"))
                        .trim()
                        .replace('\n', " ");
                    // A scalar key has a one-character remedy (quote it), and
                    // `1` was almost always meant as the section name `"1"`.
                    // A sequence- or mapping-keyed entry has no spelling that
                    // means the same thing, and quoting a TAGGED key drops the
                    // tag the author wrote, so no remedy is invented for any of
                    // the three.
                    let hint = match key {
                        serde_yaml::Value::Sequence(_)
                        | serde_yaml::Value::Mapping(_)
                        | serde_yaml::Value::Tagged(_) => String::new(),
                        _ => format!("; did you mean '\"{rendered}\"'?"),
                    };
                    return Err(format!(
                        "{path}: a mapping key must be a string, and this one is not: {rendered}{hint}"
                    ));
                };
                refuse_unstringed_key(&format!("{path}.{name}"), nested)?;
            }
            Ok(())
        }
        serde_yaml::Value::Sequence(items) => items
            .iter()
            .enumerate()
            .try_for_each(|(nth, item)| refuse_unstringed_key(&format!("{path}[{nth}]"), item)),
        serde_yaml::Value::Tagged(tagged) => refuse_unstringed_key(path, &tagged.value),
        _ => Ok(()),
    }
}

/// Controls when encryption is required for a managed file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, schemars::JsonSchema)]
pub enum EncryptionMode {
    /// File must be encrypted when stored in the repository.
    #[default]
    InRepo,
    /// File must always be encrypted, including at rest on disk.
    Always,
}

case_insensitive_enum!(EncryptionMode {
    "InRepo" => EncryptionMode::InRepo,
    "Always" => EncryptionMode::Always,
});

/// Encryption settings for a managed file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EncryptionSpec {
    /// The encryption backend to use (e.g. "sops", "age").
    pub backend: String,
    /// When encryption must be enforced. Defaults to `InRepo`.
    #[serde(default)]
    pub mode: EncryptionMode,
}

/// Interpreter for inline lifecycle scripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ScriptShell {
    /// Platform default: `sh` on Unix, `cmd.exe` on Windows.
    #[default]
    Auto,
    Sh,
    Bash,
    Zsh,
    Pwsh,
    Cmd,
}

case_insensitive_enum!(ScriptShell {
    "auto" => ScriptShell::Auto,
    "sh" => ScriptShell::Sh,
    "bash" => ScriptShell::Bash,
    "zsh" => ScriptShell::Zsh,
    "pwsh" => ScriptShell::Pwsh,
    "cmd" => ScriptShell::Cmd,
});

/// A lifecycle script entry: either a bare command string, or a mapping for
/// one that needs a timeout, shell, or guard condition.
///
/// ```yaml
/// preApply: "echo starting"
/// # or
/// postApply:
///   run: brew update
///   timeout: 2m
///   onlyIf: command -v brew
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ScriptEntry {
    /// A bare command string, run with the platform's default shell and no
    /// timeout/guard.
    Simple(String),
    /// The mapping form, carrying the body and its knobs.
    // A named type rather than an inline variant so `cfgd explain` shows a
    // reader `<(string | ScriptCommand)>` — a name they can look up — instead
    // of `<(string | object)>`.
    Full(ScriptCommand),
}

/// The mapping form of a script entry: a command with a timeout, shell,
/// guard condition or working directory.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ScriptCommand {
    /// The command or script body to run.
    pub run: String,
    /// Kill the script if it runs longer than this duration (`"30s"`, `"2m"`).
    /// Unset means no timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
    /// Kill the script if it produces no stdout/stderr output for this duration.
    /// Prevents scripts from silently hanging on unresponsive resources.
    /// Format: "30s", "2m", etc. If unset, no idle timeout is enforced.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "idleTimeout"
    )]
    pub idle_timeout: Option<String>,
    /// Treat a non-zero exit as success, so reconciliation continues and the
    /// run does not fail. Default: `false`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "continueOnError"
    )]
    pub continue_on_error: Option<bool>,
    /// Interpreter to use for inline commands. Ignored (and rejected) on file scripts.
    #[serde(default, skip_serializing_if = "is_shell_auto")]
    pub shell: ScriptShell,
    /// Run the script only if this command exits zero. A non-zero exit skips
    /// the script (the condition for running was not met). Evaluated with the
    /// same shell, working directory, and environment as the body.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "onlyIf")]
    pub only_if: Option<String>,
    /// Run the script only if this command exits NON-zero. A zero exit
    /// (success) skips the script (the guarded state already holds).
    /// Evaluated with the same shell, working directory, and environment as
    /// the body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unless: Option<String>,
    /// Skip the script if this path already exists. A leading `~` expands to
    /// the home directory; a relative path resolves against the script's
    /// working directory. Existence follows symlinks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creates: Option<String>,
    /// Run the script attached to the terminal (inherited stdin/stdout/stderr,
    /// no spinner, no output capture, no idle timeout) so it can prompt the
    /// user — e.g. `echo "press Enter when done"; read`. Requires a TTY: when
    /// stdin is not a terminal (CI, piped input, or any daemon-run phase) the
    /// script is skipped with a warning, so it cannot hang on instant EOF.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interactive: bool,
    /// Working directory for the script. By default every lifecycle script
    /// runs in the user's home directory — never the config source tree — so
    /// a relative write can't pollute the user's GitOps repo. Set `workdir`
    /// to override: a leading `~` expands to home and `$VAR`/`${VAR}` expand
    /// against the script environment (which always carries `$CFGD_MODULE_DIR`
    /// and `$CFGD_CONFIG_DIR`), so `workdir: ~/.local/share/app`,
    /// `workdir: $CFGD_MODULE_DIR`, or an absolute path all work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
}

fn is_shell_auto(s: &ScriptShell) -> bool {
    *s == ScriptShell::Auto
}

impl ScriptEntry {
    /// Extract the run command string from any variant.
    pub fn run_str(&self) -> &str {
        match self {
            ScriptEntry::Simple(s) => s,
            ScriptEntry::Full(ScriptCommand { run, .. }) => run,
        }
    }
}

impl std::fmt::Display for ScriptEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.run_str())
    }
}

/// `spec.scripts`: lifecycle hooks run at specific points in the reconcile cycle.
///
/// ```yaml
/// scripts:
///   preApply: "echo starting apply"
///   postApply:
///     - run: brew cleanup
///       continueOnError: true
///   onDrift: "notify-send 'cfgd: drift detected'"
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScriptSpec {
    /// Run once before any action in an apply.
    #[serde(default)]
    pub pre_apply: Vec<ScriptEntry>,
    /// Run once after every action in an apply completes.
    #[serde(default)]
    pub post_apply: Vec<ScriptEntry>,
    /// Run once before a daemon reconcile tick begins.
    #[serde(default)]
    pub pre_reconcile: Vec<ScriptEntry>,
    /// Run once after a daemon reconcile tick completes.
    #[serde(default)]
    pub post_reconcile: Vec<ScriptEntry>,
    /// Run when the daemon detects drift, before any auto-apply decision.
    #[serde(default)]
    pub on_drift: Vec<ScriptEntry>,
    /// Run when a watched file changes on disk (requires `daemon.reconcile.onChange`).
    #[serde(default)]
    pub on_change: Vec<ScriptEntry>,
}

impl ScriptSpec {
    /// Every lifecycle hook paired with the entries declared for it, in the
    /// canonical hook order: each context's `pre` before its `post` (apply,
    /// then reconcile), then the event hooks. An apply and a reconcile are
    /// separate runs, so no single run reaches all six.
    ///
    /// The ONE enumeration of the hook set: a surface that lists, counts or
    /// names hooks reads from here, so none of them can miss a hook the YAML
    /// accepts or disagree about the order they are reported in.
    pub fn hooks(&self) -> [(&'static str, &[ScriptEntry]); 6] {
        // hook-table-ok: this is the one hook set.
        // Destructured, so a seventh hook field does not compile until it is
        // listed here — the mechanism behind "no surface can miss a hook".
        let Self {
            pre_apply,
            post_apply,
            pre_reconcile,
            post_reconcile,
            on_drift,
            on_change,
        } = self;
        [
            ("preApply", pre_apply),
            (POST_APPLY_HOOK, post_apply),
            ("preReconcile", pre_reconcile),
            ("postReconcile", post_reconcile),
            ("onDrift", on_drift),
            ("onChange", on_change),
        ]
    }
}

/// The hook name `post_apply` is paired with by [`ScriptSpec::hooks`].
///
/// Read by a caller naming this one hook rather than reporting all six, so a
/// renamed field cannot leave one looking up a hook nothing declares.
pub const POST_APPLY_HOOK: &str = "postApply";

/// Why a declared script step was refused, as a complete sentence naming the
/// hook and the step it judged.
///
/// The message is the whole error: a caller with its own error type wraps this
/// one's `Display` (or its field) rather than re-wording the refusal, so every
/// surface that parses `spec.scripts` states a rejection identically.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ScriptShapeError(pub String);

/// Refuse a declared step whose `run` is empty or holds only whitespace.
///
/// Such a step runs nothing, and every surface listing a module's hooks gives
/// it a row with no body in it, so the declaration is an authoring mistake
/// rather than a deliberate no-op. The hooks are read through
/// [`ScriptSpec::hooks`], so the refusal names the hook and the step's position
/// the way the YAML spells them.
pub fn validate_script_bodies(subject: &str, spec: &ScriptSpec) -> Result<(), ScriptShapeError> {
    for (hook, entries) in spec.hooks() {
        for (index, entry) in entries.iter().enumerate() {
            validate_script_body(
                subject,
                &format!("scripts.{hook}[{index}]"),
                ScriptBodyShape::Step,
                entry.run_str(),
            )?;
        }
    }
    Ok(())
}

/// Refuse ONE declared body whose text is empty or holds only whitespace,
/// naming the slot the caller was reading.
///
/// The refusal every hook declaration answers to, whether it arrives as a list
/// of steps or as the single command a scalar hook field carries: a blank body
/// runs nothing wherever it was declared, and one wording keeps two surfaces
/// from refusing the same document differently.
pub fn validate_script_body(
    subject: &str,
    slot: &str,
    shape: ScriptBodyShape,
    body: &str,
) -> Result<(), ScriptShapeError> {
    if body.trim().is_empty() {
        return Err(ScriptShapeError(format!(
            "{subject}: {slot} {}",
            shape.blank_fault()
        )));
    }
    Ok(())
}

/// How a declared script body was written, which decides how a refusal words
/// itself.
///
/// A reader fixes the authoring mistake by editing the YAML in front of them, so
/// the refusal describes the shape it judged: a step in a list has a `run` key to
/// name, while a scalar hook field holds the command itself and has no `run` key
/// for a message to point at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptBodyShape {
    /// A step in a hook's list, carrying its body under a `run` key.
    Step,
    /// A hook field holding one command as a plain scalar.
    Scalar,
}

impl ScriptBodyShape {
    /// What is wrong with a blank body of this shape, as the clause closing a
    /// refusal that has already named the slot.
    fn blank_fault(self) -> &'static str {
        match self {
            Self::Step => "has an empty 'run'",
            Self::Scalar => "is blank",
        }
    }
}

/// The most failing checks one check-in reports, and one MachineConfig status
/// lists.
///
/// The list is written to a status object every operator replica watches, which
/// has to stay well inside etcd's ~1.5 MiB limit. Unlike the policy violator
/// lists, whose entries are bounded `namespace/name` pairs, a check carries a
/// path and a free-text detail of any length, so the cap is lower than theirs:
/// at ~1 KiB per check, 200 is ~200 KiB. The counts beside the list stay
/// exact; only the enumeration stops.
pub const MAX_REPORTED_CHECKS: usize = 200;

/// A compliance report's counts as every command and the dashboard spell them:
/// `12 compliant, 1 warning, 0 violation`.
///
/// The machine's own report, the daemon's journal, the check-in and the fleet
/// dashboard all state these three numbers, and a reader comparing two of them
/// should not have to reconcile two spellings.
pub fn compliance_counts_line(
    compliant: impl std::fmt::Display,
    warning: impl std::fmt::Display,
    violation: impl std::fmt::Display,
) -> String {
    format!("{compliant} compliant, {warning} warning, {violation} violation")
}

/// Which layer owns a backup unit's schedule.
///
/// `Cluster` (the default) leaves the unit open to a cluster `BackupPolicy`,
/// which may set or replace its `schedule` and `retention`. `Local` pins the
/// unit to the machine: the policy still reports it, but projects no schedule
/// onto it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, schemars::JsonSchema)]
pub enum ScheduleOwner {
    /// A cluster `BackupPolicy` may override this unit's schedule (default).
    #[default]
    Cluster,
    /// The profile keeps this unit's schedule; no policy projects onto it.
    Local,
}

case_insensitive_enum!(ScheduleOwner {
    "Cluster" => ScheduleOwner::Cluster,
    "Local" => ScheduleOwner::Local,
});

/// What cfgd does when the config document on disk is behind the schema this
/// build reads: a field the binary now carries that the document never names,
/// or an `apiVersion` an older release wrote.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub enum MigrationPolicy {
    /// Ask once, on an interactive run, before writing anything (default).
    #[default]
    Prompt,
    /// Report what is behind and write nothing. What a non-interactive run
    /// under `Prompt` does.
    Warn,
    /// Write the alignment without asking.
    Update,
    /// Say nothing and write nothing.
    Ignore,
}

case_insensitive_enum!(MigrationPolicy {
    "Prompt" => MigrationPolicy::Prompt,
    "Warn" => MigrationPolicy::Warn,
    "Update" => MigrationPolicy::Update,
    "Ignore" => MigrationPolicy::Ignore,
});

impl ScheduleOwner {
    /// The lowercase word a listing's Schedule Owner cell shows. Distinct from
    /// [`Self::as_str`], the canonical PascalCase wire/schema spelling: this is
    /// the ONE display spelling, so every surface naming the owning layer
    /// cannot drift on casing the way an inline `.as_str().to_lowercase()` at
    /// each call site would invite.
    pub fn label(self) -> &'static str {
        match self {
            ScheduleOwner::Cluster => "cluster",
            ScheduleOwner::Local => "local",
        }
    }

    /// The word a backup LISTING reads in its Schedule Owner cell.
    ///
    /// [`Self::label`] names the layer that may own the cadence; a listing has
    /// to answer the narrower question its neighbouring cells raise, because
    /// the Schedule and Retention beside it are the values in effect and a
    /// reader has no other clue that they are not the ones the profile spells.
    /// So a `Cluster` unit whose cluster answer REPLACED the declared cadence
    /// reads `projected`, a cluster that merely restated it keeps `cluster`,
    /// and a pinned unit keeps `local`. `overridden` is the caller's own
    /// answer, the same one that filled its effective slots.
    ///
    /// Display only, and the listing's alone: the stored spelling and every
    /// `scheduleOwner` on the wire stay [`Self::as_str`] / [`Self::label`].
    pub fn listing_label(self, overridden: bool) -> &'static str {
        match self {
            ScheduleOwner::Cluster if overridden => "projected",
            other => other.label(),
        }
    }
}

/// One backup unit's cluster-owned cadence, as the device gateway answers a
/// check-in with it.
///
/// Carried on the wire only: it is what a cluster `BackupPolicy` decided for a
/// unit the machine left open (`scheduleOwner: Cluster`), and it never reaches
/// the profile on disk. A unit the machine pinned `Local` is never projected,
/// so a value arriving for one is ignored rather than merged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BackupScheduleProjection {
    /// Cron expression or interval the unit runs on, in the grammar
    /// `validate_backup_schedule_grammar` accepts.
    pub schedule: String,
    /// How many snapshots the unit keeps. Absent, the machine's own
    /// `retention` stands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<u32>,
}

/// A declarative backup: snapshot `source` (a file or directory) into
/// `destination`, retaining the newest `retention` snapshots.
///
/// The shape is validated at parse time and run by the backup engine.
/// Schedule-less backups (no `schedule`) run automatically on every
/// `cfgd apply`; every backup — scheduled or not — can also be run directly
/// with `cfgd backup run [name]`.
//
// Every `///` line on this struct and its fields is copied verbatim into
// schemas/cfgd-profile.schema.json, which editors render as YAML completion
// help. Keep them plain prose: a rustdoc intra-doc link renders as literal
// `[`name`]` noise to a user who has no rustdoc to follow it to.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BackupSpec {
    /// Unique identifier for this backup within `spec.backups`, unique across
    /// the list. Keys the `destination` default, run records, and CLI
    /// selection. Becomes a directory component (`<state_dir>/backups/<name>/`)
    /// and a lock filename (`<state_dir>/locks/backup-<name>.lock`), so it must
    /// be non-empty and non-blank, a single segment (no `/` or `\`), neither a
    /// directory reference (`.`, `..`) nor rooted (`/daily`, `C:/daily`), and
    /// free of `:` anywhere — a drive and NTFS data-stream separator on Windows.
    /// Windows shapes are rejected on every platform so a name written on one
    /// OS stays valid on the others.
    pub name: String,
    /// File or directory to snapshot. A leading `~` expands to the home
    /// directory. Must not contain, or sit inside, the resolved `destination` —
    /// a nested pair is rejected before any copy, with symlinks resolved on both
    /// sides. Its filename is what `{filename}` interpolates, so a source whose
    /// filename contains `:` (legal on Unix, a drive and data-stream separator
    /// on Windows) needs an explicit `namePattern` that leaves `{filename}` out.
    pub source: PathBuf,
    /// Where snapshots are written. Defaults to `<state_dir>/backups/<name>/`
    /// when omitted — resolved by the backup engine at run time, since the
    /// state dir depends on runtime scope/overrides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<PathBuf>,
    /// Filename template for each snapshot. Supports `{name}`, `{filename}`,
    /// and `{timestamp}` (UTC, `%Y%m%dT%H%M%SZ`). Unknown `{var}` tokens are
    /// rejected at parse time. A literal `/` nests the snapshot in a
    /// subdirectory of the destination. At run time the rendered value must be
    /// relative and every segment must name something: `.` and `..` segments,
    /// empty segments (`a//b`, `daily/`), rooted values (`/daily`, `C:/daily`,
    /// `C:daily`, `\\server\share`), and `:` anywhere are all rejected. Windows
    /// shapes are rejected on every platform, so a pattern is valid everywhere
    /// or nowhere. A rejection names the `{filename}` it interpolated, so a
    /// colon in the source filename points at itself. Defaults to
    /// `"{filename}.{timestamp}"`.
    #[serde(default = "default_backup_name_pattern")]
    pub name_pattern: String,
    /// When to run this backup: a duration interval (e.g. `"6h"`) or a cron
    /// expression, validated at parse time. Cron expressions may be 5-field
    /// (`minute hour day month weekday`, e.g. `"0 3 * * *"`) or 6-field with a
    /// leading seconds field (`second minute hour day month weekday`, e.g.
    /// `"30 0 3 * * *"`), and are evaluated in the machine's LOCAL timezone,
    /// like a crontab entry. A weekday name is accepted only in the weekday
    /// field and a month name only in the month field (`"0 0 * * jan"` is
    /// refused), `L` in the weekday field must follow a weekday (`"5L"`; a bare
    /// `L` is refused), and the weekday range `SUN-SUN` means Sundays only.
    /// An interval is measured from the unit's last
    /// recorded run, so a `"1d"` backup on a machine rebooted daily still fires
    /// daily. Setting this hands the backup to the daemon's timers and takes it
    /// out of apply; omitted means "run on every apply".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<String>,
    /// Which layer owns this unit's schedule. `Cluster` (the default) lets a
    /// cluster `BackupPolicy` set or replace this unit's `schedule` and
    /// `retention`; `Local` pins the unit to the machine, so a policy reports
    /// it but projects no schedule onto it. Parsed case-insensitively.
    #[serde(default)]
    pub schedule_owner: ScheduleOwner,
    /// Number of newest snapshots to keep for this backup; older snapshots are
    /// pruned from disk and from the run history. Must be at least 1 (`0` would
    /// keep no backups, which is a misconfiguration; there is no "unlimited"
    /// mode). Defaults to 10.
    #[serde(default = "default_backup_retention")]
    #[schemars(range(min = 1))]
    pub retention: u32,
    /// Scripts run before the snapshot is taken (e.g. stop a service that
    /// holds `source` open so the snapshot is consistent). A failure skips the
    /// snapshot and records a failed run; `postBackup` still runs.
    #[serde(default)]
    pub pre_backup: Vec<ScriptEntry>,
    /// Scripts run after the copy step (e.g. restart the service stopped by
    /// `preBackup`). Attempted after a failed `preBackup` or a failed copy too.
    /// A run whose `source` holds what the newest snapshot holds takes no copy,
    /// and runs these only when `preBackup` declares a hook.
    #[serde(default)]
    pub post_backup: Vec<ScriptEntry>,
    /// What the source that delivered this backup may write to. `None` for a
    /// backup of the machine's own.
    // plan-skip-ok: a plan file carries no backup; every run that takes one
    // composes the config, which fills this in.
    #[serde(skip)]
    pub limits: Option<DeliveryLimits>,
}

impl BackupSpec {
    /// Every hook paired with the entries declared for it, in the order they
    /// run.
    pub fn hooks(&self) -> [(&'static str, &[ScriptEntry]); 2] {
        // hook-table-ok: a backup's own hooks, which `ScriptSpec` does not carry.
        [
            ("preBackup", &self.pre_backup),
            ("postBackup", &self.post_backup),
        ]
    }
}

/// What a subscribed source may write to and read, carried beside what it
/// delivers so the write itself can be held to it.
#[derive(Debug, Clone, Default)]
pub struct DeliveryLimits {
    pub source_name: String,
    /// The source's `constraints.allowedTargetPaths`.
    pub allowed_target_paths: Vec<String>,
    /// The source's `constraints.noSecretsRead`.
    pub no_secrets_read: bool,
}

/// The `namePattern` a backup takes when it declares none.
pub fn default_backup_name_pattern() -> String {
    "{filename}.{timestamp}".to_string()
}

/// The number of snapshots a backup retains when it declares no `retention`.
pub fn default_backup_retention() -> u32 {
    10
}

/// Why a file entry's `source` / `strategy` / `patch` / `encryption` shape was
/// refused, as a complete sentence naming the entry it judged.
///
/// The message is the whole error: a caller with its own error type wraps this
/// one's `Display` (or its field) rather than re-wording the refusal, so the
/// local YAML parser and the Module CRD state a rejection identically.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct FileShapeError(pub String);

/// Validate the `source` / `strategy` / `patch` / `encryption` shape shared by
/// `ManagedFileSpec` and `ModuleFileEntry`: `source` is required unless
/// `strategy` is `Patch`; a `patch` block is required when `strategy` is
/// `Patch` and rejected otherwise; within a `patch` block exactly one of
/// `ensure`/`script` must be set; `encryption` is rejected on a `Patch` entry.
pub fn validate_file_patch_shape(
    subject: &str,
    source_is_empty: bool,
    strategy: Option<FileStrategy>,
    patch: Option<&PatchSpec>,
    encryption_declared: bool,
    private: bool,
) -> Result<(), FileShapeError> {
    let is_patch = matches!(strategy, Some(FileStrategy::Patch));
    // `private` marks the SOURCE file local-only (gitignored, skipped where it
    // is absent). `Patch` has no source, so the flag can only ever be a no-op
    // that reads as a promise the strategy never keeps.
    if is_patch && private {
        return Err(FileShapeError(format!(
            "{subject}: 'private' is not supported with strategy 'patch'"
        )));
    }
    // Every `encryption` mode constrains the SOURCE file a strategy deploys
    // ("must be encrypted in the repo"). `Patch` has no source — it rewrites
    // the target's own plaintext structure — so the constraint could only be
    // silently ignored. Reject it instead of pretending it was honoured.
    if is_patch && encryption_declared {
        return Err(FileShapeError(format!(
            "{subject}: 'encryption' is not supported with strategy 'patch'"
        )));
    }
    match (is_patch, patch) {
        (true, None) => Err(FileShapeError(format!(
            "{subject}: strategy 'patch' requires a 'patch' block"
        ))),
        (false, Some(_)) => Err(FileShapeError(format!(
            "{subject}: 'patch' is only valid when strategy is 'patch'"
        ))),
        (true, Some(m)) => match (m.ensure.is_some(), m.script.is_some()) {
            (true, true) => Err(FileShapeError(format!(
                "{subject}: 'patch' must set exactly one of 'ensure' or 'script', not both"
            ))),
            (false, false) => Err(FileShapeError(format!(
                "{subject}: 'patch' must set exactly one of 'ensure' or 'script'"
            ))),
            _ => Ok(()),
        },
        (false, None) => {
            if source_is_empty {
                Err(FileShapeError(format!(
                    "{subject}: 'source' is required unless strategy is 'patch'"
                )))
            } else {
                Ok(())
            }
        }
    }
}

/// Refuse a file entry whose `target` cannot key a server-side-apply merge:
/// an empty one, or one an earlier entry in the same list already claimed.
///
/// The Module CRD declares `spec.files` an SSA map keyed by `target`, so two
/// entries sharing a target make the API server refuse the whole resource with
/// a message naming neither of them. Both refusals name their entry by the
/// caller's own `subject`. A duplicate is a fact about the PAIR: where the two
/// subjects differ the message names both halves of the collision, and where
/// the caller derives its subject from the target itself, so both halves spell
/// the same thing, it says the entry was declared twice instead. `seen` is the
/// caller's own map, carried across its loop, so one pass answers both
/// questions for a whole list.
pub fn validate_file_target<'a>(
    subject: &str,
    target: &'a str,
    seen: &mut std::collections::HashMap<&'a str, String>,
) -> Result<(), FileShapeError> {
    if target.is_empty() {
        return Err(FileShapeError(format!(
            "{subject}: target must not be empty"
        )));
    }
    match seen.entry(target) {
        std::collections::hash_map::Entry::Occupied(first) => {
            Err(FileShapeError(if first.get() == subject {
                format!("{subject}: declared twice")
            } else {
                format!("{subject}: target '{target}' duplicates {}", first.get())
            }))
        }
        std::collections::hash_map::Entry::Vacant(slot) => {
            slot.insert(subject.to_string());
            Ok(())
        }
    }
}

/// Reject a `platforms:` tag no host can ever match.
///
/// A platform tag is compared verbatim, so a misspelled one silently matches
/// nothing: on a whole module that is at least a visible Skip action, but on
/// one env var it is a variable that quietly never appears. Every tag cfgd
/// emits is lowercase `[a-z0-9_]`, and the four families of near-miss spelling
/// (`darwin`, `win`, `amd64`, `arm64`) are named against their canonical token
/// rather than merely refused.
///
/// Anything else lowercase is accepted: a distro or arch cfgd does not name is
/// still a legitimate tag for another host.
pub fn validate_platform_tag(tag: &str) -> Result<(), String> {
    let canonical = |t: &str| match t {
        "darwin" | "osx" | "mac" => Some("macos"),
        "win" | "win32" | "win64" => Some("windows"),
        "x64" | "amd64" => Some("x86_64"),
        "arm64" => Some("aarch64"),
        _ => None,
    };
    let lower = tag.to_ascii_lowercase();
    if let Some(canon) = canonical(&lower) {
        return Err(format!(
            "platform tag '{tag}' is not a platform: tags are matched exactly; use '{canon}'"
        ));
    }
    if tag.is_empty()
        || !tag
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(format!(
            "platform tag '{tag}' is not a platform: tags are matched exactly and every tag cfgd \
             knows is lowercase letters, digits and underscores (for example 'macos', 'ubuntu', 'x86_64')"
        ));
    }
    Ok(())
}

/// The serde hook every `platforms:` field is deserialized through, so a tag
/// no host can match is refused where it is written rather than at the machine
/// it silently skipped.
pub fn deserialize_platform_tags<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let tags = Vec::<String>::deserialize(deserializer)?;
    for tag in &tags {
        validate_platform_tag(tag).map_err(serde::de::Error::custom)?;
    }
    Ok(tags)
}

// ---------------------------------------------------------------------------
// Backup unit grammar
// ---------------------------------------------------------------------------

/// Parse a duration string like "30s", "5m", "1h", or a plain number (as seconds).
///
/// Returns an error description on invalid input.
pub fn parse_duration_str(s: &str) -> Result<std::time::Duration, String> {
    let s = s.trim();
    const SUFFIXES: &[(char, u64)] = &[('s', 1), ('m', 60), ('h', 3600), ('d', 86400)];
    for &(suffix, multiplier) in SUFFIXES {
        if let Some(n) = s.strip_suffix(suffix) {
            return n
                .trim()
                .parse::<u64>()
                .map(|v| std::time::Duration::from_secs(v * multiplier))
                .map_err(|_| format!("invalid timeout: {}", s));
        }
    }
    s.parse::<u64>()
        .map(std::time::Duration::from_secs)
        .map_err(|_| format!("invalid timeout '{}': use 30s, 5m, or 1h", s))
}

/// What `raw` is rooted at, when it is rooted at all: `Some("a drive or share")`
/// or `Some("a filesystem root")`, `None` for a value that resolves inside
/// whatever directory it is joined to.
///
/// Judged on the raw string rather than [`std::path::Path::components`], which
/// answers only for the host's own grammar: `C:\list.txt` and `\\server\share`
/// iterate as one ordinary component on unix, and `C:list.txt` is drive-relative
/// on Windows while parsing as an ordinary name everywhere else. A value written
/// on one OS reaches the others through a config repository or a source, so a
/// shape `Path::join` would read as rooted on ANY host is refused on all of them.
///
/// The drive test is ANY single ASCII letter before a colon, not only a letter
/// some host has a drive under, so a unix file genuinely named `a:b.txt` is
/// refused everywhere: Windows reads that same string as drive-relative.
pub fn path_is_rooted(raw: &str) -> Option<&'static str> {
    let mut chars = raw.chars();
    let drive_relative = matches!(
        (chars.next(), chars.next()),
        (Some(c), Some(':')) if c.is_ascii_alphabetic()
    );
    if raw.starts_with("\\\\") || drive_relative {
        return Some("a drive or share");
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Some("a filesystem root");
    }
    None
}

/// Validate that `raw` is a plain relative name: at least one segment, every
/// segment an ordinary name.
///
/// For strings that *name something being created* (a snapshot, a cache
/// directory for a source), where `.` is not path-writing convenience but a lie
/// about what is named. `daily/2026` is accepted; `.`, `daily/.`, `./daily`,
/// `/daily`, `daily/`, `daily//x`, `C:/daily` and `C:daily` are not.
///
/// Judged on the raw string rather than [`std::path::Path::components`], which
/// normalizes `.` away: `"daily/."` iterates as the single plain component
/// `daily` while the joined path still ends in `/.` and resolves to `daily`
/// itself — so a caller that then removes the "new" path removes the parent of
/// everything already inside it.
pub fn validate_plain_name(raw: &str) -> Result<(), String> {
    if raw.is_empty() {
        return Err("it is empty".to_string());
    }
    if let Some(kind) = path_is_rooted(raw) {
        return Err(format!(
            "it starts from {kind}; a name is resolved inside the directory it belongs to, \
             and `Path::join` throws the parent away when the value is rooted"
        ));
    }
    for segment in raw.split(['/', '\\']) {
        if segment.is_empty() {
            return Err(
                "it has an empty path segment; every segment must name something".to_string(),
            );
        }
        if segment == "." || segment == ".." {
            return Err(format!(
                "the segment '{segment}' is a directory reference; every segment must name something"
            ));
        }
        // Windows reads `C:name` as drive-relative and `name:stream` as an NTFS
        // alternate data stream, and unix parses neither as a prefix — so the
        // shape is refused on every host, keeping a name written on one OS valid
        // on the others rather than only where it happened to be created.
        if segment.contains(':') {
            return Err(format!(
                "the segment '{segment}' contains ':', a drive or data-stream separator on Windows"
            ));
        }
    }
    Ok(())
}

/// A schedule that reads as neither of the two forms cfgd accepts. Carries both
/// attempted interpretations' own errors, so a typo in either form is
/// diagnosable from the message alone.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ScheduleGrammarError(pub String);

/// Validate a backup unit's `schedule`: it must parse as either a
/// [`parse_duration_str`] interval or a `croner` cron expression.
///
/// The ONE grammar behind both the machine's own `spec.backups[].schedule` and
/// the cluster-side `BackupPolicy.spec.units[].schedule`. A policy exists only
/// to set a cadence, so a value the machine's scheduler cannot parse is refused
/// where it is written rather than projecting onto a unit that then silently
/// never fires.
pub fn validate_backup_schedule_grammar(schedule: &str) -> Result<(), ScheduleGrammarError> {
    let duration_err = match parse_duration_str(schedule) {
        Ok(_) => return Ok(()),
        Err(e) => e,
    };
    let cron_err = match schedule.parse::<croner::Cron>() {
        Ok(_) => return Ok(()),
        Err(e) => e,
    };
    Err(ScheduleGrammarError(format!(
        "schedule '{schedule}' is not a valid interval ({duration_err}) and not a valid cron expression ({cron_err})"
    )))
}

/// Validate a backup unit's `name`.
///
/// The name is a directory component (`<state_dir>/backups/<name>/`), a lock
/// filename (`<state_dir>/locks/backup-<name>.lock`), and the key the retention
/// pass prunes by — three roots cfgd creates and later deletes wholesale — so it
/// goes through [`validate_plain_name`], the shared gate for exactly that class.
/// Only the single-component rule is checked here on top: `validate_plain_name`
/// accepts a nested `daily/2026`, which a backup name must not be.
///
/// The ONE grammar behind both the machine's own `spec.backups[].name` and the
/// cluster-side `BackupPolicy.spec.units[].name`: a policy naming a unit no
/// local profile could legally define matches nothing on any machine.
pub fn validate_backup_unit_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("backup name must not be empty or whitespace-only".to_string());
    }
    if name.contains('/') || name.contains('\\') {
        return Err(format!(
            "backup name '{name}' must not contain path separators ('/' or '\\'); it is used as a directory component (<state_dir>/backups/<name>/)"
        ));
    }
    if let Err(why) = validate_plain_name(name) {
        return Err(format!(
            "backup name '{name}' is not usable as a name: {why}; it becomes a directory component (<state_dir>/backups/<name>/) and a lock file (<state_dir>/locks/backup-<name>.lock)"
        ));
    }
    Ok(())
}

/// A backup unit that breaks one of the shape rules a list of units answers to.
///
/// The message is the whole refusal and opens on the FIELD it is about, so a
/// caller with its own error type prefixes its own subject (`backup 'docs': `,
/// `spec.units[1].`) rather than re-wording the rejection — the same relabel
/// [`FileShapeError`] takes.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct BackupShapeError(pub String);

/// Validate one backup unit against the rules that are about the LIST it sits
/// in rather than about the unit alone: its `name` is not one an earlier unit
/// already took, and its `retention` keeps something.
///
/// `seen` is the caller's own set, carried across its loop, so one pass answers
/// the uniqueness question for a whole list. `retention` is the DECLARED value:
/// `None` is the field omitted, which takes the default and is always legal.
///
/// The ONE rule behind both the machine's own `spec.backups[]` and the
/// cluster-side `BackupPolicy.spec.units[]`. Two units sharing a name leave no
/// answer to which schedule the unit runs on, and a `0` retention would prune
/// every snapshot the unit takes, so a policy the API server admits is one a
/// machine's own parser also accepts.
pub fn validate_backup_unit_shape<'a>(
    name: &'a str,
    retention: Option<u32>,
    seen: &mut std::collections::HashSet<&'a str>,
) -> Result<(), BackupShapeError> {
    if !seen.insert(name.trim()) {
        return Err(BackupShapeError(
            "name is declared twice; a unit takes one schedule".to_string(),
        ));
    }
    if retention == Some(0) {
        // The rule is shared, so the sentence names no layer's own default:
        // omitting the field takes the machine's `default_backup_retention` in
        // a profile and leaves the machine's own number standing in a policy.
        return Err(BackupShapeError(
            "retention must be at least 1 (0 would keep no backups); omit the field to take the default"
                .to_string(),
        ));
    }
    Ok(())
}

/// The characters a package name may not carry.
///
/// On Windows a manager's executable is often a `.cmd`/`.bat` shim, which cfgd
/// runs as `cmd /c call <shim>`; the program is then `cmd.exe`, so Rust's own
/// batch-file argument quoting does not apply and every one of these reaches
/// cmd.exe's parser with its metacharacter meaning intact. `foo&calc` would
/// install `foo` and then run `calc`.
const REFUSED_PACKAGE_NAME_CHARS: &[char] =
    &['&', '<', '>', '(', ')', '^', '|', '"', '%', '!', '\n', '\r'];

/// Why a declared package name was refused, as a complete sentence naming the
/// entry it judged and the name it read.
///
/// The message is the whole error: a caller with its own error type prefixes
/// its own field path rather than re-wording the refusal, the same relabel
/// [`FileShapeError`] takes.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct PackageNameError(pub String);

/// Refuse a package name that cannot safely become a command-line argument.
///
/// A package list is DATA: a config source may declare one without the
/// `allowScripts` trust a source needs to run anything. A name carrying a
/// shell metacharacter erases that line on Windows, where several managers are
/// reached through a `cmd.exe` shim, so the name is refused where it is parsed
/// rather than per manager. Whitespace goes with it: a name holding a space
/// splits into two arguments under every `CommandLineToArgv` reader. So does a
/// leading `-`, which every manager reads as an option rather than as a
/// package, on every platform.
///
/// The ONE grammar behind both the machine's own `spec.packages` (profile,
/// module entry, per-manager alias and `prefer` target) and the cluster-side
/// `Module.spec.packages`, so a name the API server admits is one the machine's
/// own parser also accepts.
///
/// Ordinary packaging spellings survive: `@scope/pkg`, `foo@1.2`,
/// `libfoo-dev:amd64`, `Microsoft.VisualStudio.2022.Community`, `foo[extra]`,
/// `devel/py-pipx`, `github.com/x/y@latest`. So does cfgd's own version-pin
/// grammar (`tool@^14`, `tool@>=2.1`), whose range operators are judged as a
/// version spec rather than as part of the name.
pub fn validate_package_name(subject: &str, name: &str) -> Result<(), PackageNameError> {
    if name.trim().is_empty() {
        return Err(PackageNameError(format!(
            "{subject}: package name must not be empty or whitespace-only"
        )));
    }
    if let Some(c) = name.chars().find(|c| c.is_whitespace()) {
        return Err(PackageNameError(format!(
            "{subject}: package name '{name}' must not contain whitespace ({c:?} splits it into two arguments)"
        )));
    }
    // Every manager appends names positionally, and the system family runs
    // under sudo, so the manager reads a leading dash as an option on every
    // platform, shim or no shim.
    if name.starts_with('-') {
        return Err(PackageNameError(format!(
            "{subject}: package name '{name}' must not begin with '-'; a leading dash makes the package manager read it as an option"
        )));
    }
    // A version spec is spelled in range operators, three of which (`^`, `>`,
    // `<`) the name half refuses outright, so the two halves are judged apart:
    // the name against the metacharacter set, the spec against the characters
    // a version is written in.
    let (named, spec) = match name.rsplit_once('@') {
        Some((head, tail)) if !head.is_empty() && announces_version_spec(tail) => {
            (head, Some(tail))
        }
        _ => (name, None),
    };
    if let Some((at, c)) = named
        .char_indices()
        .find(|(_, c)| REFUSED_PACKAGE_NAME_CHARS.contains(c))
    {
        // A range operator inside the name half is almost always a pip-style
        // requirement (`black>=22`), which cfgd spells with the operator after
        // an `@`. Only these three range operators are in the refused set at
        // all: `~` and `=` are legal name characters, so a name carrying one
        // never reaches here.
        let hint = match c {
            '^' | '>' | '<' if at > 0 => {
                format!("; did you mean '{}@{}'?", &named[..at], &named[at..])
            }
            _ => String::new(),
        };
        return Err(PackageNameError(format!(
            "{subject}: package name '{name}' must not contain {c:?}; a package name becomes a command-line argument, and this character starts a second command on a Windows shim{hint}"
        )));
    }
    if let Some(spec) = spec
        && let Some(c) = spec.chars().find(|c| !is_version_spec_char(*c))
    {
        return Err(PackageNameError(format!(
            "{subject}: package name '{name}' declares the version spec '{spec}', which must not contain {c:?}; a version is spelled in digits, identifiers and range operators alone"
        )));
    }
    Ok(())
}

/// Whether the segment after an entry's last `@` ANNOUNCES itself as a version
/// spec rather than being part of the package's name.
///
/// The grammar is deliberately narrow, because `@` is also a legal name
/// character (brew's `python@3.12`, npm's `@scope/name`): the segment counts
/// only when it opens on a range operator (`^14`, `>=2.1`, `~1.4`, `*`) or on a
/// `v`-prefixed version (`v1.2.3`). The ONE statement of that test, read by the
/// name gate above and by the source-decision classifier that goes on to parse
/// the spec itself.
pub fn announces_version_spec(segment: &str) -> bool {
    segment.starts_with(['^', '~', '>', '<', '=', '*'])
        || (segment.starts_with(['v', 'V'])
            && segment[1..].starts_with(|c: char| c.is_ascii_digit()))
}

/// Whether one character can appear in a semver requirement: a digit or
/// identifier character, a separator, or a range operator.
fn is_version_spec_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(c, '.' | '-' | '+' | '^' | '~' | '>' | '<' | '=' | '*' | ',')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every `patch.ensure` a parse accepts is one `serde_json` can write.
    ///
    /// The field is published as `Option<serde_json::Value>`, and a JSON object
    /// keys on strings alone. The YAML behind it is wider, so a mapping key that
    /// is not a string is refused where the value enters, naming the path it sits
    /// at and the key itself. Without the refusal such a spec rides into a
    /// `FileAction`, where `serde_json` refuses the whole action: the plan cannot
    /// be written out, and the hash `applies.plan_hash` stores cannot name it.
    ///
    /// A scalar key closes on the remedy, the way this file's other refusals do;
    /// a sequence-, mapping- or tagged-keyed entry has no quoted spelling
    /// meaning the same thing, so it states the rule alone.
    #[test]
    fn a_patch_ensure_key_that_is_not_a_string_is_refused_at_every_depth() {
        for (yaml, expected) in [
            (
                "ensure:\n  ? [a, b]\n  : c\n",
                "patch.ensure: a mapping key must be a string, and this one is not: - a - b",
            ),
            (
                "ensure:\n  outer:\n    1: on\n",
                "patch.ensure.outer: a mapping key must be a string, and this one is not: 1; did you mean '\"1\"'?",
            ),
            (
                "ensure:\n  items:\n    - nested:\n        true: yes\n",
                "patch.ensure.items[0].nested: a mapping key must be a string, and this one is not: true; did you mean '\"true\"'?",
            ),
        ] {
            let err = serde_yaml::from_str::<PatchSpec>(yaml)
                .expect_err("a key with no JSON spelling is refused");
            assert!(
                err.to_string().contains(expected),
                "the refusal names the field and the key it found: {err}"
            );
        }

        for yaml in [
            "ensure:\n  ? [a, b]\n  : c\n",
            "ensure:\n  ? {a: b}\n  : c\n",
            // Quoting a tagged key would hand back a plain string, which is a
            // different key from the tag the author wrote.
            "ensure:\n  ? !Ref foo\n  : c\n",
        ] {
            let refusal = serde_yaml::from_str::<PatchSpec>(yaml)
                .expect_err("a key with no JSON spelling is refused")
                .to_string();
            assert!(
                refusal.contains("a mapping key must be a string"),
                "the refusal is this rule's own; no parse failure produced it: {refusal}"
            );
            assert!(
                !refusal.contains("did you mean"),
                "a key no quoting can rescue is offered no remedy: {refusal}"
            );
        }

        let ok = serde_yaml::from_str::<PatchSpec>(
            "ensure:\n  outer:\n    inner: 1\n  items:\n    - a\n    - 2\n",
        )
        .expect("string-keyed mappings, and values of any shape, still parse");
        assert!(ok.ensure.is_some(), "the value survives the check: {ok:?}");
    }

    /// The ONE cadence grammar both `spec.backups[].schedule` and
    /// `BackupPolicy.spec.units[].schedule` answer to; a refusal names both
    /// attempted interpretations so a typo in either form is diagnosable.
    #[test]
    fn a_backup_schedule_is_an_interval_or_a_cron_expression() {
        for good in ["6h", "30s", "90", "0 3 * * *", "*/15 * * * *"] {
            assert!(
                validate_backup_schedule_grammar(good).is_ok(),
                "{good} is a schedule cfgd parses"
            );
        }
        for bad in ["", "  ", "nightly", "0 3 * *", "every day"] {
            let why = validate_backup_schedule_grammar(bad)
                .expect_err("{bad} is neither form")
                .to_string();
            assert!(
                why.contains("not a valid interval") && why.contains("not a valid cron expression"),
                "the refusal names both interpretations: {why}"
            );
        }
    }

    /// croner 5 refuses three shapes croner 4 parsed into a schedule nobody
    /// wrote: a weekday or month name outside its own field (`jan` in the
    /// weekday field ran on Mondays), and a bare `L` in the weekday field (it
    /// was dropped, so `0 0 * * L` never fired). Admission refuses them where
    /// they are written.
    #[test]
    fn a_cron_schedule_with_a_name_in_the_wrong_field_or_a_bare_weekday_l_is_refused() {
        for bad in [
            "0 0 * * jan",
            "mon * * * *",
            "0 0 * mon *",
            "0 0 * * L",
            "0 0 * * 1,L",
        ] {
            let why = validate_backup_schedule_grammar(bad)
                .expect_err("croner 5 refuses this cron shape")
                .to_string();
            assert!(
                why.contains("not a valid cron expression"),
                "{bad} is refused as a cron expression: {why}"
            );
        }
        for good in [
            "0 0 * jan mon",
            "0 0 L * *",
            "0 0 * * 5L",
            "0 0 * * SUN-SUN",
        ] {
            assert!(
                validate_backup_schedule_grammar(good).is_ok(),
                "{good} stays a schedule cfgd parses"
            );
        }
    }

    /// The ONE name grammar both sides answer to: a backup name becomes a
    /// directory component and a lock filename, so it is one plain segment.
    #[test]
    fn a_backup_unit_name_is_one_plain_segment() {
        for good in ["dotfiles", "daily-notes", "a.b.c"] {
            assert!(
                validate_backup_unit_name(good).is_ok(),
                "{good} is a usable unit name"
            );
        }
        for bad in ["", "   ", "daily/2026", r"daily\2026", ".", "..", "C:evil"] {
            assert!(
                validate_backup_unit_name(bad).is_err(),
                "{bad} is not a usable unit name"
            );
        }
    }

    /// The ONE package-name grammar both the machine's own `spec.packages` and
    /// the cluster-side `Module.spec.packages` answer to, stated against the
    /// spellings real ecosystems use so the refusal cannot quietly widen into
    /// them.
    #[test]
    fn a_package_name_carries_no_character_a_command_line_reads_as_syntax() {
        for good in [
            "@scope/pkg",
            "foo@1.2",
            "libfoo-dev:amd64",
            "Microsoft.VisualStudio.2022.Community",
            "foo[extra]",
            "devel/py-pipx",
            "github.com/x/y@latest",
            "foo_bar",
            "foo+bar",
            "foo~bar",
            "charmbracelet/tap",
            "python@3.12",
            // cfgd's own version-pin grammar, whose range operators the name
            // half refuses: the spec half is judged as a version instead.
            "tool@^14",
            "tool@>=2.1",
            "tool@v1.2.3",
            "tool@>=1.0,<2.0",
        ] {
            validate_package_name("pkg", good)
                .unwrap_or_else(|e| panic!("{good} is a name a real ecosystem uses: {e}"));
        }
        for bad in [
            "",
            "   ",
            "foo bar",
            "foo\tbar",
            "foo&calc",
            "foo<x",
            "foo>x",
            "foo(x",
            "foo)x",
            "foo^x",
            "foo|x",
            "foo\"x",
            "foo%x%",
            "foo!x!",
            "foo\nbar",
            "foo\rbar",
            // A leading dash needs no shell: it is an option to the manager,
            // and the system family runs under sudo.
            "-o",
            "--target-dir",
            "-ripgrep",
            // The spec half admits version characters alone, so a
            // metacharacter cannot ride in behind a range operator.
            "tool@^1&calc",
            "tool&calc@^1",
            "@^1",
        ] {
            let why = validate_package_name("spec.packages.brew[0]", bad)
                .expect_err("a name a command line reads as syntax is refused")
                .to_string();
            assert!(
                why.starts_with("spec.packages.brew[0]: "),
                "the refusal opens on the caller's own field path: {why}"
            );
        }
    }

    /// A pip-style requirement is the one real spelling this grammar refuses,
    /// so its refusal carries cfgd's own spelling of the same intent rather
    /// than leaving the reader to find it.
    #[test]
    fn a_range_operator_in_the_name_half_suggests_the_at_spelling() {
        for (bad, wanted) in [
            ("black>=22", "did you mean 'black@>=22'?"),
            ("tool<3", "did you mean 'tool@<3'?"),
            ("tool^1.2", "did you mean 'tool@^1.2'?"),
        ] {
            let why = validate_package_name("spec.packages.pipx[0]", bad)
                .expect_err("a range operator is refused in the name half")
                .to_string();
            assert!(
                why.ends_with(wanted),
                "the refusal closes on the fix: {why}"
            );
        }
        let why = validate_package_name("spec.packages.brew[0]", "foo&calc")
            .expect_err("a metacharacter is refused")
            .to_string();
        assert!(
            !why.contains("did you mean"),
            "a character that is no version operator gets no version suggestion: {why}"
        );
    }

    /// The refusal names the offending name itself, so a reader editing a long
    /// list knows which entry to change.
    #[test]
    fn a_refused_package_name_is_quoted_back_to_the_reader() {
        let why = validate_package_name("module 'nvim' package 2", "foo&calc")
            .expect_err("a metacharacter is refused")
            .to_string();
        assert!(
            why.contains("module 'nvim' package 2") && why.contains("foo&calc"),
            "the refusal names the subject and the name: {why}"
        );
    }

    #[test]
    fn parse_duration_str_seconds() {
        let d = parse_duration_str("30s").unwrap();
        assert_eq!(d, std::time::Duration::from_secs(30));
    }

    #[test]
    fn parse_duration_str_minutes() {
        let d = parse_duration_str("5m").unwrap();
        assert_eq!(d, std::time::Duration::from_secs(300));
    }

    #[test]
    fn parse_duration_str_hours() {
        let d = parse_duration_str("1h").unwrap();
        assert_eq!(d, std::time::Duration::from_secs(3600));
    }

    #[test]
    fn parse_duration_str_plain_seconds() {
        let d = parse_duration_str("60").unwrap();
        assert_eq!(d, std::time::Duration::from_secs(60));
    }

    #[test]
    fn parse_duration_str_whitespace() {
        let d = parse_duration_str(" 10 s ").unwrap();
        assert_eq!(d, std::time::Duration::from_secs(10));
    }

    #[test]
    fn parse_duration_str_days() {
        let d = parse_duration_str("30d").unwrap();
        assert_eq!(d, std::time::Duration::from_secs(30 * 86400));
    }

    #[test]
    fn parse_duration_str_invalid() {
        assert!(
            parse_duration_str("abc")
                .unwrap_err()
                .contains("invalid timeout"),
            "bare letters should fail with a useful message"
        );
        assert!(
            parse_duration_str("")
                .unwrap_err()
                .contains("invalid timeout"),
            "empty string should fail"
        );
        assert!(
            parse_duration_str("xs")
                .unwrap_err()
                .contains("invalid timeout"),
            "non-numeric prefix should fail"
        );
    }

    #[test]
    fn parse_duration_str_zero() {
        assert_eq!(
            parse_duration_str("0s").unwrap(),
            std::time::Duration::from_secs(0)
        );
        assert_eq!(
            parse_duration_str("0").unwrap(),
            std::time::Duration::from_secs(0)
        );
    }

    #[test]
    fn parse_duration_str_negative() {
        assert!(
            parse_duration_str("-5s").is_err(),
            "negative durations should be rejected"
        );
    }

    /// The rooted shapes a path may carry are refused whatever host reads the
    /// value, so a manifest or a name written on Windows is judged the same way
    /// on unix.
    #[test]
    fn path_is_rooted_names_what_a_rooted_value_starts_from_on_every_host() {
        for candidate in ["/x", r"C:\x", r"\\srv\share", "C:x", "a:b.txt"] {
            assert!(
                path_is_rooted(candidate).is_some(),
                "'{candidate}' is rooted and must be named as such"
            );
        }
        for candidate in ["./x", "lists/x"] {
            assert!(
                path_is_rooted(candidate).is_none(),
                "'{candidate}' resolves inside the directory it is joined to"
            );
        }
    }

    #[test]
    fn validate_plain_name_accepts_ordinary_names() {
        for candidate in ["snapshot", "daily/2026", "a.b.c", "..hidden", "x..y"] {
            assert!(
                validate_plain_name(candidate).is_ok(),
                "'{candidate}' should be a usable name"
            );
        }
    }

    #[test]
    fn validate_plain_name_rejects_every_directory_reference() {
        // `daily/.` is the one `Path::components()` cannot see: it normalizes to the
        // single component `daily` while the joined path still resolves to `daily`
        // itself rather than to something new inside it.
        for candidate in [".", "..", "daily/.", "./daily", "a/../b", "/daily", "a//b"] {
            assert!(
                validate_plain_name(candidate).is_err(),
                "'{candidate}' does not name something new and must be rejected"
            );
        }
        assert!(validate_plain_name("").is_err());
        // Windows separators are judged too — the check runs before any `Path` parse,
        // where a `\` would otherwise be an ordinary character on unix.
        assert!(validate_plain_name(r"daily\.").is_err());
    }

    #[test]
    fn validate_plain_name_rejects_a_rooted_value_on_every_host() {
        // `Path::join` discards the base for a rooted right-hand side, so any of
        // these would silently relocate whatever the caller was building. Windows
        // shapes are rejected on unix too: the name may have been written into
        // shared state by a Windows host.
        for candidate in [
            "/abs",
            r"\abs",
            "C:/evil",
            r"C:\evil",
            "C:evil",
            r"\\server\share",
        ] {
            assert!(
                validate_plain_name(candidate).is_err(),
                "'{candidate}' is rooted and must not be accepted as a name"
            );
        }
        // A colon anywhere is an NTFS alternate-data-stream selector, not a name.
        assert!(validate_plain_name("notes.txt:hidden").is_err());
        assert!(validate_plain_name("daily/C:evil").is_err());
    }

    #[test]
    fn a_patch_entry_declaring_encryption_is_refused() {
        let patch = PatchSpec {
            format: None,
            ensure: None,
            script: Some("cat".to_string()),
            blocked_by: None,
        };
        let err = validate_file_patch_shape(
            "module file 'x'",
            true,
            Some(FileStrategy::Patch),
            Some(&patch),
            true,
            false,
        )
        .expect_err("encryption on a patch entry must be refused");
        assert_eq!(
            err.to_string(),
            "module file 'x': 'encryption' is not supported with strategy 'patch'"
        );
    }

    #[test]
    fn a_patch_format_parses_case_insensitively_and_serializes_canonically() {
        let parsed: PatchFormat = serde_yaml::from_str("yaml").expect("lowercase token parses");
        assert_eq!(parsed, PatchFormat::Yaml);
        let rendered = serde_yaml::to_string(&parsed).expect("serialize");
        assert_eq!(rendered.trim(), "Yaml");
    }

    #[test]
    fn schedule_owner_defaults_to_cluster_and_parses_case_insensitively() {
        let absent: BackupSpec =
            serde_yaml::from_str("name: db\nsource: /var/lib/db\n").expect("backup spec parses");
        assert_eq!(absent.schedule_owner, ScheduleOwner::Cluster);

        let pinned: BackupSpec =
            serde_yaml::from_str("name: db\nsource: /var/lib/db\nscheduleOwner: LOCAL\n")
                .expect("a shouted token parses");
        assert_eq!(pinned.schedule_owner, ScheduleOwner::Local);

        let rendered = serde_yaml::to_string(&pinned).expect("serialize");
        assert!(
            rendered.contains("scheduleOwner: Local\n"),
            "the canonical wire spelling survives the round trip: {rendered}"
        );
        assert_eq!(pinned.schedule_owner.label(), "local");
    }

    /// A word read as a plain string — one a device reported, one another
    /// component stored — reaches the enum through the same matcher a document
    /// does, so the two cannot read one value two ways. Both refusals — the
    /// parse's and the document's — name the value and every token that would
    /// have been taken.
    #[test]
    fn a_string_valued_enum_parses_every_casing_and_names_what_it_refuses() {
        for word in ["Local", "local", "LOCAL", "lOcAl"] {
            assert_eq!(
                word.parse::<ScheduleOwner>().expect("a casing of a token"),
                ScheduleOwner::Local,
                "{word} is the same answer as {}",
                ScheduleOwner::Local.as_str()
            );
        }
        assert_eq!(
            "cluster".parse::<ScheduleOwner>().expect("the other token"),
            ScheduleOwner::Cluster
        );

        let refused = "Locale"
            .parse::<ScheduleOwner>()
            .expect_err("no variant spells 'Locale'")
            .to_string();
        assert!(
            refused.contains("Locale") && refused.contains("Cluster") && refused.contains("Local"),
            "the refusal names the value and the tokens: {refused}"
        );

        let deserialized = serde_yaml::from_str::<ScheduleOwner>("Locale")
            .expect_err("a document spelling no variant is refused too")
            .to_string();
        assert!(
            deserialized.contains("Locale")
                && deserialized.contains("Cluster")
                && deserialized.contains("Local"),
            "the Deserialize refusal names the value and the tokens: {deserialized}"
        );
    }

    #[test]
    fn a_backup_spec_round_trips_with_its_script_entries() {
        let yaml = "\
name: db
source: /var/lib/db
preBackup:
- run: x
  onlyIf: y
";
        let spec: BackupSpec = serde_yaml::from_str(yaml).expect("backup spec parses");
        assert_eq!(
            spec.pre_backup,
            vec![ScriptEntry::Full(ScriptCommand {
                run: "x".to_string(),
                only_if: Some("y".to_string()),
                ..ScriptCommand::default()
            })]
        );
        let rendered = serde_yaml::to_string(&spec).expect("serialize");
        assert!(
            rendered.contains("preBackup:\n- run: x\n  onlyIf: y\n"),
            "script entries must survive the round trip: {rendered}"
        );
    }
}
