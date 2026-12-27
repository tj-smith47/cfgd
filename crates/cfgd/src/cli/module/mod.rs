use std::path::{Path, PathBuf};

use cfgd_core::PathDisplayExt;
use serde::Serialize;

use super::*;

const NO_REGISTRIES_MSG: &str = "No module registries configured";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleListEntry {
    pub name: String,
    pub active: bool,
    pub source: String,
    pub status: String,
    /// Whether any check covers this module — a machine-wide scan on record,
    /// or a scoped one that stamped this module. `module list` runs no check
    /// of its own, so an uncovered row states the record's own fact
    /// (`Installed`) rather than a `Synced` nothing earned. Display only: the
    /// `status` token beside it is the untouched wire value a `-o json`
    /// consumer reads.
    #[serde(skip)]
    pub checked: bool,
    pub packages: usize,
    pub files: usize,
    pub depends: usize,
}

/// The manifest-derived `metadata` of the `module show` payload — so
/// `-o jsonpath='{.metadata.version}'` answers "what version is this module?"
/// without anything parsing YAML. The module's name is not repeated here; the
/// payload's top-level `name` is the one selector for that fact.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleShowMetadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleShowOutput {
    pub name: String,
    pub metadata: ModuleShowMetadata,
    pub directory: String,
    pub source: String,
    /// Why the source delivering this module is not allowed to deliver it, for
    /// a module `apply` would refuse.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub violation: Option<String>,
    pub depends: Vec<String>,
    pub spec: cfgd_core::config::ModuleSpec,
    /// What this host resolves the declared packages to, present only under
    /// `--resolved`. The declared entries above are the default payload: this
    /// surface renders the module's document, and the resolution is one host's
    /// reading of it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved: Option<Vec<list_show::PackageDisplay>>,
}

/// Failure modes of [`load_module_document`], distinguished so callers can emit
/// the correct structured-error code: a genuinely absent module is `not_found`,
/// while a present-but-malformed `module.yaml` is `parse_failed`.
///
/// The `Parse` variant carries the underlying [`cfgd_core::errors::CfgdError`]
/// so that converting to `anyhow::Error` keeps it downcastable — `main.rs` maps
/// exit codes by downcasting the top-level anyhow error to `CfgdError`, so a
/// parse failure must surface its `ConfigError` to earn exit code 4.
#[derive(Debug)]
pub(super) enum ModuleLoadError {
    /// The module's `module.yaml` does not exist.
    NotFound(String),
    /// The module's `module.yaml` exists but could not be read or parsed.
    Parse(cfgd_core::errors::CfgdError),
}

impl ModuleLoadError {
    /// Structured-error code for the `-o json` `error` field. Matches the
    /// spellings used elsewhere (`config_cmd.rs` parse path → `parse_failed`).
    pub(super) fn error_code(&self) -> &'static str {
        match self {
            ModuleLoadError::NotFound(_) => "not_found",
            ModuleLoadError::Parse(_) => "parse_failed",
        }
    }
}

impl std::fmt::Display for ModuleLoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ModuleLoadError::NotFound(msg) => f.write_str(msg),
            ModuleLoadError::Parse(err) => write!(f, "{err}"),
        }
    }
}

impl From<ModuleLoadError> for anyhow::Error {
    fn from(err: ModuleLoadError) -> Self {
        match err {
            // Preserve the typed CfgdError as the top-level anyhow error so
            // main.rs::exit_code_for_anyhow downcasts it to the parse exit code.
            ModuleLoadError::Parse(inner) => inner.into(),
            ModuleLoadError::NotFound(msg) => {
                crate::cli::cli_error("", "not_found", msg, serde_json::json!({}))
            }
        }
    }
}

pub(super) fn load_module_document(
    config_dir: &Path,
    module_name: &str,
) -> Result<(config::ModuleDocument, PathBuf), ModuleLoadError> {
    let module_dir = cfgd_core::declared_modules_dir(config_dir).join(module_name);
    let module_yaml = module_dir.join("module.yaml");
    if !module_yaml.exists() {
        return Err(ModuleLoadError::NotFound(format!(
            "Module '{}' not found at {}",
            module_name,
            module_yaml.posix()
        )));
    }
    let contents = std::fs::read_to_string(&module_yaml)
        .map_err(|e| ModuleLoadError::Parse(cfgd_core::errors::CfgdError::Io(e)))?;
    let doc = config::parse_module(&contents).map_err(ModuleLoadError::Parse)?;
    Ok((doc, module_yaml))
}

/// Whether a profile's `modules:` list reaches the module named `module_name`,
/// bare or through a registry.
pub(in crate::cli) fn lists_module(listed: &[String], module_name: &str) -> bool {
    listed
        .iter()
        .any(|m| modules::resolve_profile_module_name(m) == module_name)
}

/// The profiles that list `module_name`, and the ones that do not parse, whose
/// references are unknown.
pub(in crate::cli) struct ModuleReferences {
    pub using: Vec<String>,
    pub unreadable: Vec<String>,
}

pub(in crate::cli) fn profiles_using_module(
    profiles_dir: &Path,
    module_name: &str,
) -> anyhow::Result<ModuleReferences> {
    Ok(references_in(
        &profile_module_lists(profiles_dir)?,
        module_name,
    ))
}

/// One profile and the modules it lists.
struct ProfileModules {
    profile: String,
    listed: Vec<String>,
    unreadable: bool,
}

/// Every profile of `profiles_dir` and what it lists.
fn profile_module_lists(profiles_dir: &Path) -> anyhow::Result<Vec<ProfileModules>> {
    let manifests = cfgd_core::config::scan_profile_manifests(profiles_dir)
        .map_err(cfgd_core::errors::CfgdError::Config)?;
    Ok(manifests
        .into_iter()
        .map(|prof| {
            let mut entry = ProfileModules {
                profile: prof.name,
                listed: Vec::new(),
                unreadable: false,
            };
            // For an ambiguous name the winning form is unknowable; the impact
            // list must never under-report, so a reference in ANY candidate
            // manifest marks the profile as affected.
            for path in &prof.paths {
                match config::load_profile(path) {
                    Ok(doc) => entry.listed.extend(doc.spec.modules),
                    Err(_) => entry.unreadable = true,
                }
            }
            entry
        })
        .collect())
}

fn references_in(profiles: &[ProfileModules], module_name: &str) -> ModuleReferences {
    let mut references = ModuleReferences {
        using: Vec::new(),
        unreadable: Vec::new(),
    };
    for prof in profiles {
        if lists_module(&prof.listed, module_name) {
            references.using.push(prof.profile.clone());
        } else if prof.unreadable {
            references.unreadable.push(prof.profile.clone());
        }
    }
    references
}

/// The sources the run's config subscribes to; none without a config file.
fn subscribed_sources<'a>(run: &RunContext<'a>) -> anyhow::Result<&'a [config::SourceSpec]> {
    use cfgd_core::errors::{CfgdError, ConfigError};
    match run.config_unannounced() {
        Ok(cfg) => Ok(&cfg.spec.sources),
        Err(CfgdError::Config(ConfigError::NotFound { .. })) => Ok(&[]),
        Err(e) => Err(e.into()),
    }
}

/// Where the reasons to keep a module's records are looked for: the config
/// repository, the sources it subscribes to and the cache they are read from.
pub(in crate::cli) struct ModuleUsers<'a> {
    pub(in crate::cli) config_dir: &'a Path,
    pub(in crate::cli) sources: &'a [config::SourceSpec],
    pub(in crate::cli) cache_dir: Option<&'a Path>,
    pub(in crate::cli) scope: cfgd_core::Scope,
}

impl<'a> ModuleUsers<'a> {
    pub(in crate::cli) fn of(run: &'a RunContext<'_>) -> anyhow::Result<Self> {
        Ok(Self {
            config_dir: run.config_dir(),
            sources: subscribed_sources(run)?,
            cache_dir: run.cli().cache_dir.as_deref(),
            scope: run.cli().scope(),
        })
    }
}

/// A module that stays on this machine and the names its `depends:` holds;
/// `None` when its document cannot be read.
struct RemainingModule {
    name: String,
    /// It has a directory in the config repo, which no profile edit removes.
    local: bool,
    depends: Option<Vec<String>>,
}

/// Why the records of each of `names` are still needed, keyed by name: a
/// profile, a subscribed source's cached profile, its policy or its overrides
/// lists the module, or another module depends on it. What cannot be read may
/// do either, so it counts too. A name nothing needs is absent.
///
/// `edited` is a profile whose saved file no longer says what it lists.
///
/// # Errors
///
/// The profiles, the modules, the lockfile or the config cannot be listed.
pub(in crate::cli) fn modules_still_needed(
    users: &ModuleUsers<'_>,
    names: &std::collections::BTreeSet<&str>,
    edited: Option<(&str, &[String])>,
) -> anyhow::Result<std::collections::BTreeMap<String, String>> {
    let mut needed = std::collections::BTreeMap::new();
    if names.is_empty() {
        return Ok(needed);
    }
    let config_dir = users.config_dir;
    let mut profiles = profile_module_lists(&config_dir.join("profiles"))?;
    if let Some((profile, listed)) = edited {
        profiles.retain(|p| p.profile != profile);
        profiles.push(ProfileModules {
            profile: profile.to_string(),
            listed: listed.to_vec(),
            unreadable: false,
        });
    }

    let mut remaining: Vec<RemainingModule> = Vec::new();
    let mut unfetched: Option<&str> = None;
    if !users.sources.is_empty() {
        let cache = cfgd_core::resolve_cache_dir(users.cache_dir, users.scope)?.join("sources");
        let manager = cfgd_core::sources::SourceManager::new(&cache);
        for source in users.sources {
            let overrides = source.subscription.overrides.get("modules");
            let names = overrides.and_then(|modules| modules.as_sequence());
            profiles.push(ProfileModules {
                profile: format!("the overrides of source '{}'", source.name),
                listed: names
                    .into_iter()
                    .flatten()
                    .filter_map(|name| name.as_str().map(str::to_string))
                    .collect(),
                unreadable: false,
            });
            let root = cache.join(&source.name);
            if !root.is_dir() {
                unfetched = unfetched.or(Some(&source.name));
                continue;
            }
            // A tier the subscription does not take now is counted too: taking it
            // is one edit away, and the records would be gone.
            let policy = manager.parse_manifest(&source.name, &root);
            profiles.push(ProfileModules {
                profile: format!("the policy of source '{}'", source.name),
                unreadable: policy.is_err(),
                listed: policy.map_or_else(
                    |_| Vec::new(),
                    |doc| {
                        let policy = doc.spec.policy;
                        [
                            policy.locked,
                            policy.required,
                            policy.recommended,
                            policy.optional,
                        ]
                        .into_iter()
                        .flat_map(|tier| tier.modules)
                        .collect()
                    },
                ),
            });
            for mut prof in profile_module_lists(&manager.cached_profiles_dir(&source.name))? {
                prof.profile = format!("{} of source '{}'", prof.profile, source.name);
                profiles.push(prof);
            }
            for (name, dir) in modules::declared_module_dirs(&root)? {
                remaining.push(RemainingModule {
                    depends: modules::module_depends(&dir),
                    name,
                    local: true,
                });
            }
        }
    }

    // home-optional-ok: with no cache location a locked module's document is unknown
    let cache_base = module_cache_dir_for(users.cache_dir, users.scope).ok();
    let declared = modules::DeclaredModules::open(config_dir, cache_base.as_deref(), &[])?;
    remaining.extend(declared.names().into_iter().map(|name| RemainingModule {
        local: declared.is_local(&name),
        depends: declared.cached_depends(&name),
        name,
    }));

    // Keeping one module keeps what it depends on, so repeat until nothing is
    // added.
    loop {
        let before = needed.len();
        for &name in names {
            if needed.contains_key(name) {
                continue;
            }
            let references = references_in(&profiles, name);
            let others = || {
                remaining.iter().filter(|m| {
                    m.name != name
                        && (m.local
                            || !names.contains(m.name.as_str())
                            || needed.contains_key(&m.name))
                })
            };
            let why = if !references.using.is_empty() {
                format!("still listed by {}", references.using.join(", "))
            } else if let Some(module) =
                others().find(|m| m.depends.as_deref().is_some_and(|d| lists_module(d, name)))
            {
                format!("module '{}' depends on it", module.name)
            } else if !references.unreadable.is_empty() {
                format!(
                    "{} cannot be read and may list it",
                    references.unreadable.join(", ")
                )
            } else if let Some(module) = others().find(|m| m.depends.is_none()) {
                format!(
                    "module '{}' cannot be read and may depend on it",
                    module.name
                )
            } else if let Some(source) = unfetched {
                format!("source '{source}' is not downloaded yet and may list it")
            } else {
                continue;
            };
            needed.insert(name.to_string(), why);
        }
        if needed.len() == before {
            return Ok(needed);
        }
    }
}

/// Parse helm-style `--set` overrides and apply them to a ModuleDocument.
/// Supported paths:
///
/// ```text
/// package.<name>.minVersion=<value>
/// package.<name>.prefer=<a>,<b>,<c>
/// package.<name>.alias.<manager>=<alias>
/// package.<name>.platforms=<a>,<b>
/// package.<name>.script=<value>
/// ```
pub(super) fn apply_module_sets(
    sets: &[String],
    doc: &mut config::ModuleDocument,
) -> anyhow::Result<()> {
    for set_str in sets {
        let refuse = |message: String| crate::cli::invalid_argument("--set", set_str, message);
        let (path, value) = set_str.split_once('=').ok_or_else(|| {
            refuse(format!(
                "Invalid --set format '{}' — expected key=value",
                set_str
            ))
        })?;

        let parts: Vec<&str> = path.split('.').collect();
        if parts.len() < 3 || parts[0] != "package" || parts[1].is_empty() || parts[2].is_empty() {
            return Err(refuse(format!(
                "Invalid --set path '{}' — expected package.<name>.<field>[.<subfield>]",
                path
            )));
        }

        let pkg_name = parts[1];
        let field = parts[2];

        let pkg = doc
            .spec
            .packages
            .iter_mut()
            .find(|p| p.name == pkg_name)
            .ok_or_else(|| {
                crate::cli::cli_error(
                    pkg_name,
                    "not_found",
                    format!(
                        "Package '{}' not found in module — add it with --package first",
                        pkg_name
                    ),
                    serde_json::json!({ "flag": "--set" }),
                )
            })?;

        match field {
            "minVersion" => {
                pkg.min_version = Some(value.to_string());
            }
            "prefer" => {
                pkg.prefer = value.split(',').map(|s| s.trim().to_string()).collect();
            }
            "platforms" => {
                pkg.platforms = value.split(',').map(|s| s.trim().to_string()).collect();
            }
            "deny" => {
                pkg.deny = value.split(',').map(|s| s.trim().to_string()).collect();
            }
            "script" => {
                pkg.script = Some(value.to_string());
            }
            "alias" => {
                if parts.len() < 4 {
                    return Err(refuse(format!(
                        "Invalid alias path '{}' — expected package.<name>.alias.<manager>=<alias>",
                        path
                    )));
                }
                let manager = parts[3];
                pkg.aliases.insert(manager.to_string(), value.to_string());
            }
            _ => {
                return Err(refuse(format!(
                    "Unknown package field '{}' — valid fields: minVersion, prefer, deny, platforms, script, alias",
                    field
                )));
            }
        }
    }
    Ok(())
}
// --- Submodule declarations ---

mod build;
mod crud;
mod export;
mod export_files;
mod io;
pub(in crate::cli) mod keys;
pub mod list_show;
mod push_pull;
mod registry;
mod signature;

#[cfg(test)]
mod tests;

// --- Re-export pub(super) handlers so cli::mod can dispatch to them ---

pub use build::cmd_module_build;
pub use crud::{cmd_module_create, cmd_module_delete, cmd_module_edit, cmd_module_update_local};
pub use export::cmd_module_export;
pub use keys::{cmd_module_keys_generate, cmd_module_keys_list, cmd_module_keys_rotate};
pub(super) use list_show::{cmd_module_list, cmd_module_show};
#[cfg(test)]
pub(in crate::cli) use push_pull::apply_module_crd;
pub use push_pull::{PushOptions, cmd_module_pull, cmd_module_push};
#[cfg(test)]
pub(super) use registry::build_registry_module_url;
pub use registry::{
    cmd_module_add_from_registry, cmd_module_add_remote, cmd_module_registry_add,
    cmd_module_registry_list, cmd_module_registry_remove, cmd_module_registry_rename,
    cmd_module_search, cmd_module_upgrade,
};

// --- Cross-submodule helpers (private to cli::module) ---

#[cfg(test)]
use export::export_devcontainer;
use io::{save_module_document, scaffold_module_document};
use keys::mask_value;
use signature::enforce_signature_policy;
