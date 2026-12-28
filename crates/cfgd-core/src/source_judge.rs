//! What a source delivers that its constraints forbid, in its profile items and
//! its module bodies alike.
//!
//! Composition judges the profile layers of a source and stops there: it reads no
//! module body and no state store. [`SourceJudge`] adds both, so the command that
//! accepts a commit, the one that reports on it and the plan that writes it reach
//! one verdict. The planner itself holds resolved modules, and judges where they
//! write through the same `Delivery` list.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::composition::{
    CompositionResult, ConstraintMode, ConstraintViolation, Followed, violation_from_error,
};
use crate::config::{
    EnvVar, FileStrategy, MergedProfile, ResolvedProfile, SourceSpec, UNKNOWN_PROFILE,
};
use crate::errors::{CfgdError, CompositionError, Result};
use crate::modules::{LoadedModule, ResolvedModule, SourceModuleRoot};
use crate::sources::SourceManager;
use crate::state::{Delivery, DeliveryChecks};

/// Judges a composed configuration as this machine would deliver it.
pub struct SourceJudge<'a> {
    pub config_dir: &'a Path,
    /// `None` where the module cache has no location, which leaves locked modules
    /// unread.
    pub module_cache: Option<PathBuf>,
    /// `spec.fileStrategy`.
    pub default_strategy: FileStrategy,
    /// The links that sources have delivered to this machine.
    pub links: DeliveryChecks<'a>,
    /// Refuses the files whose rendered content their source may not deploy.
    pub content: ContentCheck<'a>,
}

/// What the file manager says of the content a composed configuration deploys: a
/// refusal per file, or the one error that kept it from reading any.
pub type ContentCheck<'a> = Box<dyn Fn(Delivered<'_>) -> Vec<CfgdError> + 'a>;

/// The part of a composed configuration that is judged.
#[derive(Clone, Copy)]
pub struct Delivered<'c> {
    pub resolved: &'c ResolvedProfile,
    /// The variables each source's templates may read.
    pub source_env: &'c HashMap<String, Vec<EnvVar>>,
    /// The module directories of the sources.
    pub roots: &'c [SourceModuleRoot],
}

impl<'c> From<&'c CompositionResult> for Delivered<'c> {
    fn from(composed: &'c CompositionResult) -> Self {
        Self {
            resolved: &composed.resolved,
            source_env: &composed.source_env,
            roots: &composed.source_module_roots,
        }
    }
}

impl SourceJudge<'_> {
    /// Compose the commit `mgr` holds for `spec` over `local` the way an apply
    /// would and refuse it for what every later apply would stop at. `None` is a
    /// machine whose config selects no profile that resolves.
    pub fn accept(
        &self,
        mgr: &SourceManager,
        spec: &SourceSpec,
        local: Option<&ResolvedProfile>,
    ) -> Result<CompositionResult> {
        let composed = compose_over(mgr, spec, local, ConstraintMode::Enforce)?;
        self.refuse((&composed).into())?;
        Ok(composed)
    }

    /// The first refusal of a configuration composed in
    /// [`ConstraintMode::Enforce`], as an error.
    pub fn refuse(&self, delivered: Delivered<'_>) -> Result<()> {
        let placed = self.refusals(&delivered.resolved.merged, delivered.roots);
        if let Some((_, refusal)) = placed.into_iter().next() {
            return Err(refusal);
        }
        (self.content)(delivered)
            .into_iter()
            .next()
            .map_or(Ok(()), Err)
    }

    /// Add to `violations`, which composing in [`ConstraintMode::Report`] found in
    /// the profile layers, everything else a source delivers against its
    /// constraints.
    pub fn report(&self, delivered: Delivered<'_>, violations: &mut Vec<ConstraintViolation>) {
        let placed = self.refusals(&delivered.resolved.merged, delivered.roots);
        // An error that kept the files from being read breaks no constraint, and
        // the plan names it.
        let content = (self.content)(delivered).into_iter().filter_map(|refusal| {
            let source = match &refusal {
                CfgdError::Composition(broken) => match broken.as_ref() {
                    CompositionError::SecretsNotAllowed { source_name, .. } => source_name.clone(),
                    _ => return None,
                },
                _ => return None,
            };
            Some((source, refusal))
        });
        for (source, refusal) in placed.into_iter().chain(content) {
            let violation = violation_from_error(&source, refusal);
            let place = place_of(&violation);
            // A path its list does not name is outside it on disk as well.
            if place.is_none() || !violations.iter().any(|known| place_of(known) == place) {
                violations.push(violation);
            }
        }
    }

    fn refusals(
        &self,
        merged: &MergedProfile,
        roots: &[SourceModuleRoot],
    ) -> Vec<(String, CfgdError)> {
        let modules = crate::modules::applicable_modules(
            self.config_dir,
            self.module_cache.as_deref(),
            roots,
            merged.modules.iter(),
        );
        self.refusals_of(merged, &modules, roots)
    }

    /// The first refusal of `module` by itself, as an error.
    pub fn refuse_module(&self, module: &LoadedModule, roots: &[SourceModuleRoot]) -> Result<()> {
        let modules = std::slice::from_ref(module);
        self.refusals_of(&MergedProfile::default(), modules, roots)
            .into_iter()
            .next()
            .map_or(Ok(()), |(_, refusal)| Err(refusal))
    }

    fn refusals_of(
        &self,
        merged: &MergedProfile,
        modules: &[LoadedModule],
        roots: &[SourceModuleRoot],
    ) -> Vec<(String, CfgdError)> {
        let mut refusals = Vec::new();
        for module in modules {
            let Some(source) = &module.origin else {
                continue;
            };
            let refused = crate::modules::module_refusals(module, roots).into_iter();
            refusals.extend(refused.map(|refusal| (source.clone(), refusal)));
        }
        let limits: Vec<_> = modules
            .iter()
            .map(|module| crate::modules::module_limits(module, roots))
            .collect();
        let mut deliveries =
            profile_deliveries(merged, Some(self.config_dir), self.default_strategy);
        for (module, limits) in modules.iter().zip(&limits) {
            deliveries.extend(module_deliveries(
                limits.as_slice(),
                self.files_of(module),
                self.default_strategy,
            ));
        }
        let places = self.links.refusals(&deliveries).into_iter();
        refusals.extend(places.map(|(source, refusal)| (source, refusal.into())));
        refusals
    }

    /// What resolving `module` would say of each of its files, fetching nothing.
    fn files_of(&self, module: &LoadedModule) -> Vec<ModuleFile> {
        let files = module.spec.files.iter().filter_map(|file| {
            let source = if file.source.is_empty() {
                None
            } else if crate::modules::is_git_source(&file.source) {
                self.fetched(&file.source)
            } else {
                Some(module.dir.join(&file.source))
            };
            if file.private && source.as_ref().is_some_and(|source| !source.exists()) {
                return None;
            }
            // home-optional-ok: with no home this file is written nowhere, and the
            // run refuses it by name
            let target =
                crate::expand_tilde(Path::new(&file.target), crate::FILE_TARGET_ROLE).ok()?;
            Some((source, target, file.strategy))
        });
        files.collect()
    }

    /// Where the module cache keeps, or would keep, the tree `source` names.
    fn fetched(&self, source: &str) -> Option<PathBuf> {
        let cache = self.module_cache.as_deref()?;
        let git = crate::modules::parse_git_source(source).ok()?;
        let checkout = crate::modules::git_checkout_dir(cache, &git.repo_url, git.requested_ref())
            .unwrap_or_else(|_| crate::modules::git_cache_dir(cache, &git.repo_url));
        Some(match &git.subdir {
            Some(subdir) => checkout.join(subdir),
            None => checkout,
        })
    }
}

/// Compose the one source `spec` over `local`, or over a profile that declares
/// nothing.
pub fn compose_over(
    mgr: &SourceManager,
    spec: &SourceSpec,
    local: Option<&ResolvedProfile>,
    mode: ConstraintMode,
) -> Result<CompositionResult> {
    let nothing;
    let local = match local {
        Some(local) => local,
        None => {
            nothing = ResolvedProfile::of_modules(&[], UNKNOWN_PROFILE);
            &nothing
        }
    };
    mgr.compose(std::slice::from_ref(spec), local, mode)
}

/// The source a violation of a path is about and that path in one spelling.
fn place_of(violation: &ConstraintViolation) -> Option<(&str, String)> {
    let path = Path::new(violation.path.as_ref()?);
    // home-optional-ok: only compared, and both sides keep the same `~`
    let path = crate::expand_tilde(path, crate::FILE_TARGET_ROLE).unwrap_or(path.to_path_buf());
    Some((
        &violation.source_name,
        crate::to_posix_string(crate::lexically_normalized(&path)),
    ))
}

/// A module file's source where it has one, its target with `~` expanded, and its
/// own strategy.
type ModuleFile = (Option<PathBuf>, PathBuf, Option<FileStrategy>);

/// Every path a plan of `profile` and `modules` would write to.
pub(crate) fn resolved_deliveries<'l>(
    profile: &'l MergedProfile,
    modules: &'l [ResolvedModule],
    config_dir: Option<&Path>,
    default_strategy: FileStrategy,
) -> Vec<Delivery<'l>> {
    let mut deliveries = profile_deliveries(profile, config_dir, default_strategy);
    for module in modules {
        let files = module.files.iter().map(|file| {
            let source = (!file.source.as_os_str().is_empty()).then(|| file.source.clone());
            (source, file.target.clone(), file.strategy)
        });
        deliveries.extend(module_deliveries(
            module.limits.as_slice(),
            files,
            default_strategy,
        ));
    }
    deliveries
}

fn module_deliveries<'l>(
    limits: &'l [cfgd_schema::DeliveryLimits],
    files: impl IntoIterator<Item = ModuleFile>,
    default_strategy: FileStrategy,
) -> impl Iterator<Item = Delivery<'l>> {
    files.into_iter().map(move |(source, target, strategy)| {
        let strategy = strategy.unwrap_or(default_strategy);
        Delivery {
            limits,
            target,
            followed: Followed::by(Some(strategy)),
            link_to: source.filter(|_| strategy == FileStrategy::Symlink),
        }
    })
}

/// The paths a profile's files, secrets and backups are written to. One under a
/// home directory this run does not have is left out: the run refuses it by name.
fn profile_deliveries<'l>(
    profile: &'l MergedProfile,
    config_dir: Option<&Path>,
    default_strategy: FileStrategy,
) -> Vec<Delivery<'l>> {
    let files = profile.files.managed.iter().filter_map(|file| {
        // home-optional-ok: with no home the file is written nowhere
        let target = crate::expand_tilde(&file.target, crate::FILE_TARGET_ROLE).ok()?;
        let linked = file.strategy.unwrap_or(default_strategy) == FileStrategy::Symlink
            && !crate::is_tera_template(Path::new(&file.source));
        Some(Delivery {
            limits: profile.limits_at(&target),
            followed: Followed::by(file.strategy),
            link_to: config_dir
                .filter(|_| linked)
                .and_then(|dir| crate::resolve_managed_file_source(&file.source, dir)),
            target,
        })
    });
    let secrets = profile.secrets.iter().filter_map(|secret| {
        // home-optional-ok: with no home the secret is written nowhere
        let target =
            crate::expand_tilde(secret.target.as_ref()?, crate::SECRET_TARGET_ROLE).ok()?;
        Some(Delivery {
            limits: profile.limits_at(&target),
            target,
            followed: Followed::Parent,
            link_to: None,
        })
    });
    let backups = profile.backups.iter().filter_map(|backup| {
        // home-optional-ok: with no home no snapshot is taken
        let target =
            crate::expand_tilde(backup.destination.as_ref()?, "backup destination").ok()?;
        Some(Delivery {
            limits: backup.limits.as_slice(),
            target,
            followed: Followed::Whole,
            link_to: None,
        })
    });
    files.chain(secrets).chain(backups).collect()
}
