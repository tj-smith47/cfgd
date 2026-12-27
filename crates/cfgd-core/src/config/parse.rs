use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::ai::AiConfig;
use super::compliance::ComplianceConfig;
use super::daemon::DaemonConfig;
use super::origin::OriginSpec;
use super::output::OutputConfig;
use cfgd_schema::{FileStrategy, MigrationPolicy};

use super::profile_spec::ProfileDocument;
use super::root::{CfgdConfig, ConfigMetadata, ConfigSpec, UpdateConfig};
use super::security::{ModulesConfig, SecurityConfig};
use super::source::{ConfigSourceDocument, SourceSpec};
use super::sync_secrets::SecretsConfig;
use super::theme::ThemeConfig;
use crate::PathDisplayExt;
use crate::errors::{ConfigError, Result};

/// Canonical discovery filename for the root cfgd config (YAML form). The single
/// source of truth so the CLI default and the directory-inference path can never
/// diverge onto a sibling filename.
pub const CONFIG_FILENAME: &str = "cfgd.yaml";

/// Canonical discovery filename for the root cfgd config (TOML form). TOML is a
/// first-class supported config form (see [`parse_config`]), so a config repo may
/// carry `cfgd.toml` instead of [`CONFIG_FILENAME`].
pub const CONFIG_FILENAME_TOML: &str = "cfgd.toml";

/// Maximum number of YAML anchors (`&name`) allowed in a single document.
/// Prevents billion-laughs-style anchor/alias expansion attacks (CVE-2019-11253).
const MAX_YAML_ANCHORS: usize = 256;

/// Pre-parse check for YAML anchor/alias bomb attacks.
/// Counts anchor definitions (`&name`) and rejects documents exceeding the limit.
pub(super) fn check_yaml_anchor_limit(contents: &str, context: &Path) -> Result<()> {
    // Count lines containing YAML anchor definitions (& followed by an identifier).
    // This is a conservative heuristic — it may count `&` in strings, but that's
    // acceptable since legitimate configs rarely have hundreds of anchors.
    let anchor_count = contents
        .as_bytes()
        .windows(2)
        .filter(|w| w[0] == b'&' && (w[1].is_ascii_alphanumeric() || w[1] == b'_'))
        .count();

    if anchor_count > MAX_YAML_ANCHORS {
        return Err(ConfigError::Invalid {
            message: format!(
                "{}: too many YAML anchors ({}, max {}) — possible anchor/alias bomb",
                context.posix(),
                anchor_count,
                MAX_YAML_ANCHORS
            ),
        }
        .into());
    }
    Ok(())
}

/// Keys `ThemeOverrides` used to accept and no longer does, with no replacement.
/// `iconInfo` briefly lived here after the field it names was actually dropped
/// from the struct, then silently went stale when the field was re-added
/// (`97aaa2eb`) — nothing re-checked this list against the struct it describes.
/// `legacy_theme_key_lists_stay_consistent_with_theme_overrides_schema` in
/// `tests.rs` derives the struct's live field set from its own `schemars`
/// schema and fails if an entry here (or in [`RENAMED_THEME_KEYS`]) is
/// contradicted by it. That guard is one-directional: it catches a key listed
/// here that is still a live field, not a field DROPPED from `ThemeOverrides`
/// with no entry added here — which ships the same drift silently, as a stale
/// user key that draws no advisory at all. Adding a key here is part of
/// removing or renaming a field, not a follow-up.
pub(super) const REMOVED_THEME_KEYS: &[&str] = &["subheader", "key", "value"];

/// Keys `ThemeOverrides` renamed, oldest name first. See [`REMOVED_THEME_KEYS`]
/// for why both sides of every pair are checked against the live struct.
pub(super) const RENAMED_THEME_KEYS: &[(&str, &str)] = &[
    ("iconSuccess", "iconOk"),
    ("iconWarning", "iconWarn"),
    ("iconError", "iconFail"),
];

/// The presentation keys `spec` used to carry directly, each paired with the
/// `spec.output.*` path that replaced it.
///
/// Both spellings are read: the flat key still loads, folded into
/// [`OutputConfig`] by `fold_legacy_output`, and surfaces as a deprecation
/// naming its replacement. `legacy_output_key_lists_stay_consistent_with_the_config_schema`
/// in `tests.rs` derives both structs' live field sets from their own
/// `schemars` schemas and fails if an entry here is contradicted by either —
/// a flat key that came back, or a nested path that has since moved.
pub const LEGACY_OUTPUT_KEYS: &[(&str, &str)] = &[
    ("spec.theme", "spec.output.theme"),
    ("spec.usageHints", "spec.output.usageHints"),
];

/// Fold the legacy flat presentation keys into `spec.output`.
///
/// The new key wins where both are written, and each legacy key present
/// contributes one deprecation naming its replacement (a second line when the
/// nested key it duplicates is also set, since the flat one then changes
/// nothing). Returns the block every reader takes, plus the flat keys the
/// document still spells — which is what `cfgd doctor` reports as a row.
fn fold_legacy_output(
    nested: Option<OutputConfig>,
    theme: Option<ThemeConfig>,
    usage_hints: Option<bool>,
    deprecations: &mut Vec<String>,
) -> (Option<OutputConfig>, Vec<String>) {
    let mut legacy_keys: Vec<String> = Vec::new();
    if theme.is_none() && usage_hints.is_none() {
        return (nested, legacy_keys);
    }
    let mut block = nested.unwrap_or_default();
    let mut fold = |present: bool, occupied: bool, old: &str, new: &str| {
        if !present {
            return;
        }
        legacy_keys.push(old.to_string());
        if occupied {
            deprecations.push(format!(
                "config: {old} and {new} are both set; {new} wins and {old} is ignored. \
                 Remove {old} from your cfgd.yaml."
            ));
        } else {
            deprecations.push(format!(
                "config: {old} moved to {new}. Move the key; the flat spelling is \
                 still read."
            ));
        }
    };
    fold(
        theme.is_some(),
        block.theme.is_some(),
        LEGACY_OUTPUT_KEYS[0].0,
        LEGACY_OUTPUT_KEYS[0].1,
    );
    fold(
        usage_hints.is_some(),
        block.usage_hints.is_some(),
        LEGACY_OUTPUT_KEYS[1].0,
        LEGACY_OUTPUT_KEYS[1].1,
    );
    // option-section-ok: folds the legacy flat key into the nested block
    if block.theme.is_none() {
        block.theme = theme;
    }
    // option-section-ok: folds the legacy flat key into the nested block
    if block.usage_hints.is_none() {
        block.usage_hints = usage_hints;
    }
    (Some(block), legacy_keys)
}

/// Collect a deprecation message for every legacy `theme.overrides.*` key present
/// in the raw YAML. Removed keys ([`REMOVED_THEME_KEYS`]) and renamed keys
/// ([`RENAMED_THEME_KEYS`]) are silently dropped by `ThemeOverrides`'s typed
/// deserialize; this pre-pass surfaces them so users can migrate their
/// `cfgd.yaml` instead of wondering why an override did nothing. Returns the
/// messages rather than logging them directly: this is a core function with
/// many callers, none of which hold a `Printer`, so the caller that owns a
/// terminal drains the result through `printer.deprecation()`.
pub(super) fn warn_on_legacy_theme_keys(raw_yaml: &str) -> Vec<String> {
    let mut messages = Vec::new();
    let Ok(value) = serde_yaml::from_str::<serde_yaml::Value>(raw_yaml) else {
        return messages;
    };
    // The block is read under both spellings: a document still carrying the
    // flat `spec.theme` loads, so its overrides are checked the same way the
    // nested ones are.
    let spec = value.get("spec");
    let overrides = spec
        .and_then(|s| s.get("output"))
        .and_then(|o| o.get("theme"))
        .or_else(|| spec.and_then(|s| s.get("theme")))
        .and_then(|t| t.get("overrides"));
    let Some(serde_yaml::Value::Mapping(m)) = overrides else {
        return messages;
    };

    for k in REMOVED_THEME_KEYS {
        if m.contains_key(serde_yaml::Value::String((*k).into())) {
            messages.push(format!(
                "config: theme.overrides.{k} is no longer supported (capability removed in v0.4); \
                 the field will be ignored. Remove it from your cfgd.yaml."
            ));
        }
    }
    for (old, new) in RENAMED_THEME_KEYS {
        if m.contains_key(serde_yaml::Value::String((*old).into())) {
            messages.push(format!(
                "config: theme.overrides.{old} is renamed to {new}; \
                 the old name still works for now but will be removed in a future release."
            ));
        }
    }
    messages
}

/// One `apiVersion` this build can read a document written under.
///
/// The conversion is a table because the document kinds share one validator: a
/// version added here is accepted by `cfgd.yaml`, a profile, a module and a
/// ConfigSource in one edit.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ApiVersionConversion {
    /// The version as the document spells it.
    pub(crate) from: &'static str,
    /// The version it is read as. Always [`crate::API_VERSION`].
    pub(crate) to: &'static str,
}

/// Every `apiVersion` this build accepts. One entry today — the identity —
/// because `cfgd.io/v1alpha1` is the only version cfgd has ever published;
/// a second version adds a row plus the field rewrite it needs, and reaches
/// every parse path through the one validator below.
pub(crate) const API_VERSION_CONVERSIONS: &[ApiVersionConversion] = &[ApiVersionConversion {
    from: crate::API_VERSION,
    to: crate::API_VERSION,
}];

/// The version `found` is read as, or `None` when no entry names it.
/// `table` is a parameter so a test can prove the route with a synthetic
/// older version without waiting for one to ship.
pub(crate) fn convertible_from(
    table: &[ApiVersionConversion],
    found: &str,
) -> Option<&'static str> {
    table.iter().find(|e| e.from == found).map(|e| e.to)
}

/// Every `apiVersion` in `table`, in table order, joined for a refusal to name.
///
/// The refusal names the whole readable set, [`crate::API_VERSION`] included:
/// a build carrying a second conversion row accepts a document the constant
/// does not name, and a message spelling the constant alone would call that
/// document's version unsupported in the same breath as accepting it. `table`
/// is a parameter for the reason [`convertible_from`]'s is, and for one more:
/// while the shipped table is the identity alone its `from` and `to` are the
/// same bytes, so only a synthetic table can tell a composer reading the wrong
/// column from one reading the right one.
///
/// Called from the error's `Display`, so the parse path that accepts a document
/// allocates nothing.
pub(crate) fn readable_api_versions(table: &[ApiVersionConversion]) -> String {
    table
        .iter()
        .map(|entry| entry.from)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Reject a document whose `apiVersion` names no row of [`API_VERSION_CONVERSIONS`].
///
/// Every document parse path ([`parse_config`], [`load_profile`], `parse_module`,
/// [`parse_config_source`]) routes through this single check so an unknown version
/// (e.g. a future `cfgd.io/v1alpha2`) fails loudly with a typed
/// [`ConfigError::UnsupportedApiVersion`] instead of silently deserializing under
/// the current schema. The typed variant is the matchable hook a future
/// version-migration path plugs into.
pub(crate) fn validate_api_version(api_version: &str) -> Result<()> {
    if convertible_from(API_VERSION_CONVERSIONS, api_version).is_none() {
        return Err(ConfigError::UnsupportedApiVersion {
            found: api_version.to_string(),
        }
        .into());
    }
    Ok(())
}

/// Reject `spec.fileStrategy: Patch`.
///
/// The global strategy is the fallback for files that declare none, and a
/// `Patch` file is defined by its own `patch:` block — which a file
/// inheriting the global cannot have. Every such file would fail at apply with
/// `PatchBlockMissing`, and the unmanaged-file prompt (which reads the file's
/// *declared* strategy) would back the target up before the merge, destroying
/// the content `Patch` exists to preserve. It is only ever meaningful per
/// file.
pub(crate) fn validate_global_file_strategy(strategy: FileStrategy) -> Result<()> {
    if !strategy.valid_as_global_default() {
        return Err(ConfigError::Invalid {
            message: "spec.fileStrategy: 'Patch' cannot be a global default — it requires a \
                      per-file 'patch' block, so set 'strategy: Patch' on the individual file"
                .to_string(),
        }
        .into());
    }
    Ok(())
}

/// Refuse a `spec.hostProfiles` entry name outside `[A-Za-z0-9-]+`: the one
/// grammar the parser and every CLI verb naming an entry answer to.
pub fn validate_host_profile_name(name: &str) -> std::result::Result<(), ConfigError> {
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(ConfigError::HostProfileName {
            name: name.to_string(),
        });
    }
    Ok(())
}

/// Refuse a `spec.hostProfiles` entry name outside `[A-Za-z0-9-]+`, and two
/// names that differ only in letter case.
fn validate_host_profile_names(entries: &BTreeMap<String, String>) -> Result<()> {
    let mut seen: HashMap<String, &str> = HashMap::with_capacity(entries.len());
    for name in entries.keys() {
        validate_host_profile_name(name)?;
        if let Some(first) = seen.insert(name.to_ascii_lowercase(), name) {
            return Err(ConfigError::HostProfileNamesCollide {
                first: first.to_string(),
                second: name.clone(),
            }
            .into());
        }
    }
    Ok(())
}

/// Parse a ConfigSource manifest from YAML content.
pub fn parse_config_source(contents: &str) -> Result<ConfigSourceDocument> {
    check_yaml_anchor_limit(contents, Path::new("ConfigSource"))?;
    let doc: ConfigSourceDocument = serde_yaml::from_str(contents).map_err(ConfigError::from)?;

    if doc.kind != "ConfigSource" {
        return Err(ConfigError::Invalid {
            message: format!("expected kind 'ConfigSource', got '{}'", doc.kind),
        }
        .into());
    }
    validate_api_version(&doc.api_version)?;

    Ok(doc)
}

/// Resolve a config path that may name a directory to the concrete config file
/// inside it. A directory argument (`--config <dir>`, `CFGD_CONFIG=<dir>`, or a
/// default that resolves to a dir) infers the conventional discovery filename:
/// [`CONFIG_FILENAME`] if present, else [`CONFIG_FILENAME_TOML`], else falls back
/// to the `.yaml` path so the NotFound error names a concrete file the user can
/// create rather than the bare directory. Non-directory paths pass through
/// unchanged.
///
/// Callers that derive sibling locations from the config path (e.g. the
/// `profiles/` directory next to it) should normalize through this first so the
/// loaded file and its derived siblings agree on a single resolved path.
pub fn resolve_config_path(path: &Path) -> PathBuf {
    if !path.is_dir() {
        return path.to_path_buf();
    }
    // document-name-ok: the resolver every other site asks
    let yaml = path.join(CONFIG_FILENAME);
    if yaml.exists() {
        return yaml;
    }
    // document-name-ok: the resolver every other site asks
    let toml = path.join(CONFIG_FILENAME_TOML);
    if toml.exists() {
        return toml;
    }
    yaml
}

/// The config document a config directory names, whether or not the
/// directory exists yet: [`resolve_config_path`]'s answer for a directory
/// (`cfgd.yaml`, else `cfgd.toml`, else `cfgd.yaml`), and the
/// [`CONFIG_FILENAME`] a new document would be written as inside a path that
/// is not one. A caller holding a directory reaches for this, so a directory
/// carrying a `cfgd.toml` is read through that file.
pub fn config_document_in(dir: &Path) -> PathBuf {
    if dir.is_dir() {
        resolve_config_path(dir)
    } else {
        // document-name-ok: a directory that does not exist yet holds no document
        dir.join(CONFIG_FILENAME)
    }
}

/// Load and parse the root cfgd.yaml config file
pub fn load_config(path: &Path) -> Result<CfgdConfig> {
    read_config_document(path).map(|(config, _)| config)
}

/// [`load_config`], keeping the bytes the document was parsed from beside it.
///
/// For a caller that compares the parse against the text on disk (the
/// load-time migration gate asks which keys the text leaves out) and must not
/// read the file a second time to get them. The path resolution, the size cap
/// and the error for a missing file are [`load_config`]'s, because it is this
/// function.
pub fn read_config_document(path: &Path) -> Result<(CfgdConfig, String)> {
    let resolved = resolve_config_path(path);
    let path = resolved.as_path();
    crate::record_config_input(path);
    if !path.exists() {
        // A leading `~` survived expansion only because no home directory could
        // be resolved (HOME unset on Unix, USERPROFILE/HOME unset on Windows).
        // Reporting the literal `~` leaves the user no path to act on, so name
        // the cause instead.
        if path.starts_with("~") {
            return Err(ConfigError::HomeUnresolved {
                path: path.to_path_buf(),
            }
            .into());
        }
        return Err(ConfigError::NotFound {
            path: path.to_path_buf(),
        }
        .into());
    }

    // Reject excessively large config files to prevent memory exhaustion (YAML bomb defense)
    const MAX_CONFIG_SIZE: u64 = 50 * 1024 * 1024; // 50 MB
    if let Ok(meta) = std::fs::metadata(path)
        && meta.len() > MAX_CONFIG_SIZE
    {
        return Err(ConfigError::Invalid {
            message: format!(
                "{} is too large ({} bytes, max {})",
                path.posix(),
                meta.len(),
                MAX_CONFIG_SIZE
            ),
        }
        .into());
    }

    let contents = std::fs::read_to_string(path).map_err(|e| ConfigError::Invalid {
        message: format!("failed to read {}: {}", path.posix(), e),
    })?;

    let config = parse_config(&contents, path)?;
    Ok((config, contents))
}

/// Parse config from string, supporting both YAML and TOML based on file extension
pub fn parse_config(contents: &str, path: &Path) -> Result<CfgdConfig> {
    tracing::debug!(path = %path.display(), "parsing config document"); // native-ok: log line
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("yaml");

    let mut deprecations = if ext != "toml" {
        check_yaml_anchor_limit(contents, path)?;
        warn_on_legacy_theme_keys(contents)
    } else {
        Vec::new()
    };

    let raw: RawCfgdConfig = match ext {
        "toml" => toml::from_str(contents).map_err(ConfigError::from)?,
        _ => serde_yaml::from_str(contents).map_err(ConfigError::from)?,
    };

    validate_api_version(&raw.api_version)?;
    validate_global_file_strategy(raw.spec.file_strategy)?;
    validate_host_profile_names(&raw.spec.host_profiles)?;

    // Normalize origin to Vec
    let origin = match raw.spec.origin {
        Some(RawOrigin::Single(o)) => vec![o],
        Some(RawOrigin::Multiple(v)) => v,
        None => vec![],
    };

    let (output, legacy_output_keys) = fold_legacy_output(
        raw.spec.output,
        raw.spec.theme,
        raw.spec.usage_hints,
        &mut deprecations,
    );

    Ok(CfgdConfig {
        api_version: raw.api_version,
        kind: raw.kind,
        metadata: raw.metadata,
        spec: ConfigSpec {
            profile: raw.spec.profile,
            host_profiles: raw.spec.host_profiles,
            origin,
            daemon: raw.spec.daemon,
            secrets: raw.spec.secrets,
            sources: raw.spec.sources,
            output,
            modules: raw.spec.modules,
            file_strategy: raw.spec.file_strategy,
            security: raw.spec.security,
            aliases: raw.spec.aliases,
            ai: raw.spec.ai,
            compliance: raw.spec.compliance,
            update: raw.spec.update,
            migration_policy: raw.spec.migration_policy,
        },
        deprecations,
        legacy_output_keys,
    })
}

// Internal raw types for flexible origin deserialization
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawCfgdConfig {
    api_version: String,
    kind: String,
    metadata: ConfigMetadata,
    spec: RawConfigSpec,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawConfigSpec {
    #[serde(default)]
    profile: Option<String>,
    #[serde(default, deserialize_with = "crate::config::null_as_default")]
    host_profiles: BTreeMap<String, String>,
    #[serde(default)]
    origin: Option<RawOrigin>,
    #[serde(default)]
    daemon: Option<DaemonConfig>,
    #[serde(default)]
    secrets: Option<SecretsConfig>,
    #[serde(default)]
    sources: Vec<SourceSpec>,
    #[serde(default)]
    output: Option<OutputConfig>,
    /// The pre-`spec.output` spelling of `spec.output.theme`, still read.
    #[serde(default)]
    theme: Option<ThemeConfig>,
    #[serde(default)]
    modules: Option<ModulesConfig>,
    #[serde(default)]
    file_strategy: FileStrategy,
    #[serde(default)]
    security: Option<SecurityConfig>,
    #[serde(default, deserialize_with = "crate::config::null_as_default")]
    aliases: HashMap<String, String>,
    #[serde(default)]
    ai: Option<AiConfig>,
    #[serde(default)]
    compliance: Option<ComplianceConfig>,
    #[serde(default)]
    update: Option<UpdateConfig>,
    #[serde(default)]
    migration_policy: MigrationPolicy,
    /// The pre-`spec.output` spelling of `spec.output.usageHints`, still read.
    #[serde(default)]
    usage_hints: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawOrigin {
    Single(OriginSpec),
    Multiple(Vec<OriginSpec>),
}

/// Load a profile document from a YAML file
pub fn load_profile(path: &Path) -> Result<ProfileDocument> {
    crate::record_config_input(path);
    if !path.exists() {
        return Err(ConfigError::NotFound {
            path: path.to_path_buf(),
        }
        .into());
    }

    let contents = std::fs::read_to_string(path).map_err(|e| ConfigError::Invalid {
        message: format!("failed to read {}: {}", path.posix(), e),
    })?;

    parse_profile_text(&contents, path)
}

/// The profile document `contents` holds; `path` is what an error names.
pub(crate) fn parse_profile_text(contents: &str, path: &Path) -> Result<ProfileDocument> {
    check_yaml_anchor_limit(contents, path)?;
    let doc: ProfileDocument = serde_yaml::from_str(contents).map_err(ConfigError::from)?;
    validate_api_version(&doc.api_version)?;
    Ok(doc)
}

/// Fixed manifest filename inside a canonical profile bundle directory
/// (`profiles/<name>/profile.yaml`). Mirrors the module convention
/// (`modules/<name>/module.yaml`): fixed manifest names take no `.yml` variant.
pub const PROFILE_FILENAME: &str = "profile.yaml";

/// The on-disk layout form a profile manifest was discovered in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ProfileForm {
    /// Bundle form: `profiles/<name>/profile.yaml` (the canonical layout).
    Canonical,
    /// Flat form: `profiles/<name>.yaml` / `.yml` (supported until 1.0).
    LegacyFlat,
}

/// A profile discovered by [`scan_profiles`]: its name, manifest path, and
/// which layout form it uses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProfileEntry {
    pub name: String,
    pub path: PathBuf,
    pub form: ProfileForm,
}

/// Canonical (write-side) manifest path for a profile:
/// `<profiles_dir>/<name>/profile.yaml`. Pure path construction — no I/O and
/// no existence check; readers go through [`find_profile_path`] instead.
pub fn canonical_profile_path(profiles_dir: &Path, name: &str) -> PathBuf {
    profiles_dir.join(name).join(PROFILE_FILENAME)
}

/// Find a profile manifest by name, probing the canonical bundle form
/// (`<name>/profile.yaml`) first, then the legacy flat forms (`<name>.yaml`,
/// `<name>.yml`).
///
/// Fails closed on ambiguity: if more than one form exists (canonical plus a
/// legacy file, or both legacy extensions), returns
/// [`ConfigError::AmbiguousProfile`] naming every coexisting path. Returns
/// [`ConfigError::ProfileNotFound`] when no form exists.
pub fn find_profile_path(
    profiles_dir: &Path,
    name: &str,
) -> std::result::Result<PathBuf, ConfigError> {
    // Probe order doubles as the reporting order (canonical, .yaml, .yml).
    let mut observed: Vec<PathBuf> = [
        canonical_profile_path(profiles_dir, name),
        profiles_dir.join(format!("{}.yaml", name)),
        profiles_dir.join(format!("{}.yml", name)),
    ]
    .into_iter()
    // Every spelling is recorded, including the ones that do not exist, and the
    // recording deliberately precedes the filter: the same profile reappearing
    // under a different extension changes which file the run reads, and an
    // absent-input entry is the only thing that can report it. Folded into the
    // `.filter()` below, a daemon holding a derivation would never re-derive.
    .inspect(|p| crate::record_config_input(p))
    .filter(|p| p.is_file())
    .collect();

    match observed.len() {
        0 => Err(ConfigError::ProfileNotFound {
            name: name.to_string(),
        }),
        1 => Ok(observed.remove(0)),
        _ => Err(ConfigError::AmbiguousProfile {
            name: name.to_string(),
            paths: observed,
        }),
    }
}

/// One name yielded by the ambiguity-tolerant walk ([`scan_profiles_tolerant`]):
/// an unambiguous profile, or the [`ConfigError::AmbiguousProfile`] a strict
/// load of that name would raise.
#[derive(Debug)]
pub enum ProfileScanEntry {
    /// Exactly one manifest form exists for this name.
    Found(ProfileEntry),
    /// Multiple forms coexist on disk; `paths` is every observed form
    /// (ordered canonical → `.yaml` → `.yml`) and `error` is the fail-closed
    /// load error naming all of them.
    Ambiguous {
        name: String,
        paths: Vec<PathBuf>,
        error: ConfigError,
    },
}

impl ProfileScanEntry {
    /// The profile name, regardless of variant.
    pub fn name(&self) -> &str {
        match self {
            ProfileScanEntry::Found(entry) => &entry.name,
            ProfileScanEntry::Ambiguous { name, .. } => name,
        }
    }
}

/// Reporting rank of one manifest form within a profiles dir: canonical
/// bundle (a subdirectory's `profile.yaml`) first, then flat `.yaml`, then
/// flat `.yml` — the order [`find_profile_path`] probes in. Canonical is
/// detected structurally (not directly under `profiles_dir`) so a profile
/// literally named `profile` still ranks correctly.
fn manifest_form_rank(profiles_dir: &Path, path: &Path) -> u8 {
    if path.parent() != Some(profiles_dir) {
        0
    } else if path.extension().and_then(|e| e.to_str()) == Some("yaml") {
        1
    } else {
        2
    }
}

/// Classify one `profiles_dir` child as a profile manifest, or `None` when it
/// is not one. The single classifier shared by [`scan_profiles`] and
/// [`scan_profiles_tolerant`] so the two walks cannot drift.
fn classify_profile_dir_entry(entry: &std::fs::DirEntry) -> Option<(String, ProfileForm, PathBuf)> {
    let path = entry.path();
    // DirEntry::file_type reuses what readdir already returned (no extra
    // stat) — except for symlinks, where only a follow-stat can say what the
    // link points at, matching how is_dir/is_file classified them before.
    let file_type = entry.file_type().ok()?;
    let (is_dir, is_file) = if file_type.is_symlink() {
        match std::fs::metadata(&path) {
            Ok(meta) => (meta.is_dir(), meta.is_file()),
            Err(_) => return None, // broken symlink: not a profile
        }
    } else {
        (file_type.is_dir(), file_type.is_file())
    };
    if is_dir {
        let manifest = path.join(PROFILE_FILENAME);
        if !manifest.is_file() {
            return None; // legacy payload dir (e.g. <name>/files/), not a profile
        }
        let name = path.file_name().and_then(|n| n.to_str())?.to_string();
        Some((name, ProfileForm::Canonical, manifest))
    } else if is_file
        && matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("yaml") | Some("yml")
        )
    {
        // Exact lowercase extensions only: find_profile_path probes literal
        // `.yaml`/`.yml`, so a looser extension match would enumerate
        // profiles that are unresolvable by name.
        let stem = path.file_stem().and_then(|s| s.to_str())?.to_string();
        Some((stem, ProfileForm::LegacyFlat, path))
    } else {
        None
    }
}

/// Enumerate every profile in `profiles_dir` in a single directory walk.
///
/// Yields one [`ProfileEntry`] per profile, covering both layout forms:
/// subdirectories containing a `profile.yaml` (canonical) and flat
/// `<name>.yaml` / `.yml` files (legacy). A subdirectory *without* a
/// `profile.yaml` is not a profile — it is ignored (it's the payload dir of a
/// legacy flat profile). Entries are sorted by name. Ambiguity (both forms, or
/// both legacy extensions, for one name) fails closed with
/// [`ConfigError::AmbiguousProfile`]. A missing `profiles_dir` yields an empty
/// list; any other I/O failure is an error.
///
/// The fail-closed wrapper over [`scan_profiles_tolerant`] — use that when a
/// per-name report (including ambiguous names) is needed instead of a hard
/// stop at the first ambiguity.
pub fn scan_profiles(profiles_dir: &Path) -> std::result::Result<Vec<ProfileEntry>, ConfigError> {
    let mut entries = Vec::new();
    for entry in scan_profiles_tolerant(profiles_dir)? {
        match entry {
            ProfileScanEntry::Found(found) => entries.push(found),
            ProfileScanEntry::Ambiguous { error, .. } => return Err(error),
        }
    }
    Ok(entries)
}

/// Ambiguity-tolerant variant of [`scan_profiles`]: walks `profiles_dir` once
/// and yields one [`ProfileScanEntry`] per name. A name whose forms are
/// ambiguous (canonical + legacy, or both legacy extensions) is still
/// enumerated — as [`ProfileScanEntry::Ambiguous`] carrying the error a strict
/// load would raise — so callers can report each name individually
/// (e.g. `cfgd profile migrate --all`, `cfgd doctor`). Entries are sorted by
/// name. A missing `profiles_dir` yields an empty list; any other I/O failure
/// (e.g. permission denied) is an error, never an empty result.
pub fn scan_profiles_tolerant(
    profiles_dir: &Path,
) -> std::result::Result<Vec<ProfileScanEntry>, ConfigError> {
    let read_dir = match std::fs::read_dir(profiles_dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(ConfigError::Invalid {
                message: format!("failed to read {}: {}", profiles_dir.posix(), e),
            });
        }
    };

    // Name-keyed map: dedup is a lookup, not a linear rescan of every entry
    // seen so far, and BTreeMap iteration yields the sorted-by-name order the
    // callers rely on.
    let mut entries: std::collections::BTreeMap<String, ProfileScanEntry> =
        std::collections::BTreeMap::new();
    for entry in read_dir {
        let entry = entry.map_err(|e| ConfigError::Invalid {
            message: format!("failed to read {}: {}", profiles_dir.posix(), e),
        })?;
        let Some((name, form, manifest)) = classify_profile_dir_entry(&entry) else {
            continue;
        };

        match entries.entry(name) {
            std::collections::btree_map::Entry::Occupied(mut occupied) => {
                // read_dir order is filesystem-dependent; order the observed
                // forms the way find_profile_path reports them (canonical,
                // then `.yaml`, then `.yml`) so the error message is stable.
                let mut paths = match occupied.get_mut() {
                    ProfileScanEntry::Found(existing) => {
                        vec![existing.path.clone(), manifest]
                    }
                    ProfileScanEntry::Ambiguous { paths, .. } => {
                        let mut paths = std::mem::take(paths);
                        paths.push(manifest);
                        paths
                    }
                };
                paths.sort_by_key(|p| manifest_form_rank(profiles_dir, p));
                let name = occupied.key().clone();
                occupied.insert(ProfileScanEntry::Ambiguous {
                    name: name.clone(),
                    paths: paths.clone(),
                    error: ConfigError::AmbiguousProfile { name, paths },
                });
            }
            std::collections::btree_map::Entry::Vacant(vacant) => {
                let name = vacant.key().clone();
                vacant.insert(ProfileScanEntry::Found(ProfileEntry {
                    name,
                    path: manifest,
                    form,
                }));
            }
        }
    }

    Ok(entries.into_values().collect())
}

/// The on-disk manifest candidates behind one scanned profile name: exactly
/// one path for an unambiguous profile, every coexisting form for an
/// ambiguous one.
#[derive(Debug)]
pub struct ProfileManifests {
    pub name: String,
    /// Candidate manifest paths, ordered canonical → `.yaml` → `.yml`.
    pub paths: Vec<PathBuf>,
    /// The fail-closed error a strict load would raise; `Some` iff the
    /// name is ambiguous (multiple forms coexist on disk).
    pub ambiguity: Option<ConfigError>,
}

/// Enumerate every profile's manifest path(s) in `profiles_dir`, both layout
/// forms included. Built on [`scan_profiles_tolerant`]; the flattened view for
/// callers that sweep profile manifests (reference rewrites, impact scans)
/// and must never silently miss bundle-form or ambiguous profiles the way a
/// flat `*.yaml` directory walk does.
pub fn scan_profile_manifests(
    profiles_dir: &Path,
) -> std::result::Result<Vec<ProfileManifests>, ConfigError> {
    let mut out = Vec::new();
    for entry in scan_profiles_tolerant(profiles_dir)? {
        match entry {
            ProfileScanEntry::Found(found) => out.push(ProfileManifests {
                name: found.name,
                paths: vec![found.path],
                ambiguity: None,
            }),
            ProfileScanEntry::Ambiguous { name, paths, error } => {
                out.push(ProfileManifests {
                    name,
                    paths,
                    ambiguity: Some(error),
                });
            }
        }
    }
    Ok(out)
}
