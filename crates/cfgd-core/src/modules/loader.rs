//! Module loading and dependency resolution.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use crate::PathDisplayExt;
use crate::config::{parse_module, parse_module_depends};
use crate::errors::{CfgdError, ConfigError, ModuleError, Result};

use super::LoadedModule;

// ---------------------------------------------------------------------------
// Module loading
// ---------------------------------------------------------------------------

/// Cap on a single `module.yaml` to prevent memory exhaustion. Every
/// module load reads through it.
const MAX_MODULE_SIZE: u64 = 10 * 1024 * 1024; // 10 MB

/// Read a `module.yaml` after enforcing [`MAX_MODULE_SIZE`].
fn read_module_yaml_capped(name: &str, module_yaml: &Path) -> Result<String> {
    crate::record_config_input(module_yaml);
    if let Ok(meta) = std::fs::metadata(module_yaml)
        && meta.len() > MAX_MODULE_SIZE
    {
        return Err(ModuleError::InvalidSpec {
            name: name.to_string(),
            message: format!(
                "module file too large ({} bytes, max {})",
                meta.len(),
                MAX_MODULE_SIZE
            ),
        }
        .into());
    }

    std::fs::read_to_string(module_yaml).map_err(|e| {
        ConfigError::Invalid {
            message: format!("cannot read module file: {e}"),
        }
        .into()
    })
}

/// Put the module's name and file on a failure raised while loading it.
fn naming_the_module(name: &str, module_yaml: &Path, err: CfgdError) -> CfgdError {
    match err {
        CfgdError::Module(ModuleError::InvalidSpec { message, .. }) => ModuleError::InvalidSpec {
            name: name.to_string(),
            message: format!("{message} ({})", module_yaml.posix()),
        },
        source => ModuleError::Unloadable {
            name: name.to_string(),
            path: module_yaml.to_path_buf(),
            source: Box::new(source),
        },
    }
    .into()
}

/// The declared `modules/` directory under a config root — a config dir, a
/// source checkout or a generated repo alike. Distinct from the module CACHE
/// (`module_cache_root`), which holds materialized git sources.
pub fn declared_modules_dir(root: &Path) -> PathBuf {
    root.join("modules")
}

/// Each module declared under a config dir's `modules/`, by directory name,
/// with its directory. No module file is read, so an invalid one is listed like
/// any other.
pub fn declared_module_dirs(config_dir: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let modules_dir = declared_modules_dir(config_dir);
    // The LISTING is the input here, not any one manifest: a module directory
    // appearing or disappearing changes what this returns, and a directory's
    // own stamp is what reports that.
    crate::record_config_input(&modules_dir);
    let mut dirs = BTreeMap::new();
    // Only an absent directory declares nothing: a caller removing records on
    // the strength of an empty listing needs every other failure, a link whose
    // target is gone included.
    let entries = match std::fs::read_dir(&modules_dir) {
        Ok(entries) => entries,
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                && modules_dir.symlink_metadata().is_err() =>
        {
            return Ok(dirs);
        }
        Err(e) => {
            return Err(ConfigError::Invalid {
                message: format!("cannot read modules directory {}: {e}", modules_dir.posix()),
            }
            .into());
        }
    };

    for entry in entries {
        let entry = entry.map_err(|e| ConfigError::Invalid {
            message: format!("cannot read modules directory entry: {e}"),
        })?;
        let path = entry.path();
        if path.is_dir() && path.join("module.yaml").exists() {
            // Lossy: a name that is not UTF-8 never equals `metadata.name`, so
            // loading that one directory is what refuses it.
            let name = entry.file_name().to_string_lossy().into_owned();
            dirs.insert(name, path);
        }
    }

    Ok(dirs)
}

/// Load one directory [`declared_module_dirs`] listed under `name`. Its
/// `metadata.name` has to equal the directory's name.
pub(super) fn load_declared_module(name: &str, dir: &Path) -> Result<LoadedModule> {
    let module = load_module_as(name, dir)?;
    if module.name != name {
        return Err(naming_the_module(
            name,
            &dir.join("module.yaml"),
            ModuleError::InvalidSpec {
                name: name.to_string(),
                message: format!(
                    "module directory '{}' does not match metadata.name '{}'",
                    name, module.name
                ),
            }
            .into(),
        ));
    }
    Ok(module)
}

/// The names a module directory's `depends:` holds, read apart from the rest of
/// the document, so a module that is invalid for another reason still answers.
/// `None` when the file, its YAML or the list itself cannot be read.
pub fn module_depends(dir: &Path) -> Option<Vec<String>> {
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    let contents = read_module_yaml_capped(&name, &dir.join("module.yaml")).ok()?;
    match parse_module_depends(&contents) {
        Ok(depends) => Some(depends),
        Err(e) => {
            tracing::debug!("cannot read `depends:` of module '{name}': {e}");
            None
        }
    }
}

/// Load all modules from the `modules/` directory under the given config dir.
/// Returns a map of module name → LoadedModule. The first invalid module, by
/// name, is the error; [`super::DeclaredModules`] loads one module by itself.
pub fn load_modules(config_dir: &Path) -> Result<HashMap<String, LoadedModule>> {
    declared_module_dirs(config_dir)?
        .into_iter()
        .map(|(name, dir)| {
            let module = load_declared_module(&name, &dir)?;
            Ok((name, module))
        })
        .collect()
}

/// Refuse a module name that cannot be the owner half of a drift row.
///
/// A module name is the OWNER half of every `module` drift row
/// (`<name>/<target>`, `<name>:script`), and it is joined onto a directory to
/// find the body: a name carrying either separator attributes its own rows to
/// a shorter name that owns none of them, and reaches outside the directory it
/// was offered under. [`crate::validate_plain_name`] answers everything a
/// created name must satisfy — no empty or `.`/`..` segment, no drive or root
/// prefix, no `:`, which Windows reads as a drive or data-stream separator —
/// and this adds the one question a module name asks on top of it: a name is a
/// SINGLE segment, so a separator of any kind is refused rather than read as a
/// path. Every name that becomes a key of the module map answers here, whether
/// it came from a directory listing, a module body's own `metadata.name`, a
/// lockfile entry or a source manifest's `spec.provides.modules`.
pub fn validate_module_name(name: &str) -> Result<()> {
    let refuse = |message: String| {
        Err(crate::errors::CfgdError::from(ModuleError::InvalidSpec {
            name: name.to_string(),
            message,
        }))
    };
    if let Err(why) = crate::validate_plain_name(name) {
        return refuse(format!("module name is not usable: {why}"));
    }
    if name.contains(['/', '\\']) {
        return refuse(
            "module name must be a single path segment, with no '/' or '\\'".to_string(),
        );
    }
    Ok(())
}

/// Load a single module from a given directory.
pub fn load_module(module_dir: &Path) -> Result<LoadedModule> {
    let name = module_dir
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| ModuleError::InvalidSpec {
            name: module_dir.display_posix(),
            message: "invalid module directory name".into(),
        })?;
    load_module_as(name, module_dir)
}

/// [`load_module`] for a directory whose own name is not the module's, such as
/// a git checkout: a failure is reported under `name`.
pub fn load_module_as(name: &str, module_dir: &Path) -> Result<LoadedModule> {
    let module_yaml = module_dir.join("module.yaml");
    crate::record_config_input(&module_yaml);
    if !module_yaml.exists() {
        return Err(ModuleError::NotFound {
            name: name.to_string(),
        }
        .into());
    }

    let doc = read_module_yaml_capped(name, &module_yaml)
        .and_then(|contents| parse_module(&contents))
        .and_then(|doc| {
            validate_module_name(&doc.metadata.name)?;
            Ok(doc)
        })
        .map_err(|e| naming_the_module(name, &module_yaml, e))?;

    Ok(LoadedModule {
        name: doc.metadata.name,
        spec: doc.spec,
        dir: module_dir.to_path_buf(),
        version: doc.metadata.version,
        origin: None,
    })
}

// ---------------------------------------------------------------------------
// Dependency resolution — topological sort with cycle detection
// ---------------------------------------------------------------------------

/// Resolve module dependencies using topological sort (Kahn's algorithm).
/// Returns module names in dependency order (leaves first).
pub fn resolve_dependency_order(
    requested: &[String],
    all_modules: &HashMap<String, LoadedModule>,
) -> Result<Vec<String>> {
    // Safety limits to prevent DoS from malicious module graphs
    const MAX_MODULES: usize = 500;
    const MAX_DEPENDENCY_DEPTH: usize = 50;

    // Collect the full set of modules needed (requested + transitive deps)
    let mut needed: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<(String, usize)> = requested.iter().map(|r| (r.clone(), 0)).collect();

    while let Some((name, depth)) = queue.pop_front() {
        if needed.contains(&name) {
            continue;
        }

        if depth > MAX_DEPENDENCY_DEPTH {
            return Err(ModuleError::DependencyCycle {
                chain: vec![format!(
                    "dependency depth exceeds {} (at '{}')",
                    MAX_DEPENDENCY_DEPTH, name
                )],
            }
            .into());
        }

        if needed.len() >= MAX_MODULES {
            return Err(ModuleError::DependencyCycle {
                chain: vec![format!("total module count exceeds {} limit", MAX_MODULES)],
            }
            .into());
        }

        let module = all_modules
            .get(&name)
            .ok_or_else(|| ModuleError::NotFound { name: name.clone() })?;

        needed.insert(name.clone());

        for dep in &module.spec.depends {
            if !all_modules.contains_key(dep) {
                return Err(ModuleError::MissingDependency {
                    module: name.clone(),
                    dependency: dep.clone(),
                }
                .into());
            }
            if !needed.contains(dep) {
                queue.push_back((dep.clone(), depth + 1));
            }
        }
    }

    // Build adjacency and in-degree for the needed subset
    let mut in_degree: HashMap<String, usize> = HashMap::new();
    let mut dependents: HashMap<String, Vec<String>> = HashMap::new();

    for name in &needed {
        in_degree.entry(name.clone()).or_insert(0);
        let module = &all_modules[name];
        for dep in &module.spec.depends {
            if needed.contains(dep) {
                *in_degree.entry(name.clone()).or_insert(0) += 1;
                dependents
                    .entry(dep.clone())
                    .or_default()
                    .push(name.clone());
            }
        }
    }

    // Kahn's algorithm
    let mut queue: VecDeque<String> = in_degree
        .iter()
        .filter(|(_, deg)| **deg == 0)
        .map(|(name, _)| name.clone())
        .collect();

    // Sort the initial queue for deterministic output
    let mut sorted_initial: Vec<String> = queue.drain(..).collect();
    sorted_initial.sort();
    queue.extend(sorted_initial);

    let mut order = Vec::new();

    while let Some(name) = queue.pop_front() {
        order.push(name.clone());

        if let Some(deps) = dependents.get(&name) {
            let mut next: Vec<String> = Vec::new();
            for dep in deps {
                if let Some(deg) = in_degree.get_mut(dep) {
                    *deg -= 1;
                    if *deg == 0 {
                        next.push(dep.clone());
                    }
                }
            }
            // Sort for deterministic output
            next.sort();
            queue.extend(next);
        }
    }

    if order.len() != needed.len() {
        // Cycle detected — find the cycle members (use HashSet for O(1) lookup)
        let ordered: HashSet<&str> = order.iter().map(|s| s.as_str()).collect();
        let mut in_cycle: Vec<String> = needed
            .into_iter()
            .filter(|n| !ordered.contains(n.as_str()))
            .collect();
        // `needed` is a `HashSet`, so its iteration order is random per
        // process; sort so the same cycle prints the same member list on
        // every run, matching the "sort for deterministic output" style
        // already used for the Kahn's-algorithm queue above.
        in_cycle.sort();
        return Err(ModuleError::DependencyCycle { chain: in_cycle }.into());
    }

    Ok(order)
}
