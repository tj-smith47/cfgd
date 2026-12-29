use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::config::{
    EnvVar, LOCAL_LAYER, ProfileLayer, ProfileSpec, ResolvedProfile, validate_backup_specs,
    validate_managed_file_specs, validate_package_specs, validate_preferences,
    validate_secret_specs,
};
use crate::errors::{CfgdError, CompositionError, ModuleError, Result};
use cfgd_schema::DeliveryLimits;

use super::constraints::{check_locked_violations, collect_constraint_violations, delivery_limits};
use super::layers::{build_source_layers, override_layer};
use super::merge::merge_with_policy;
use super::packages::{filter_rejected, validate_reject_keys};
use super::policy::{has_content, policy_items_to_spec};
use super::{
    CompositionInput, CompositionResult, ConflictResolution, ConstraintMode, ConstraintViolation,
};

/// Compose multiple source configs with a local resolved profile.
/// Local config is always priority 1000. Sources are merged according to policy tiers.
///
/// The composition algorithm:
/// 1. Enforce each source's security constraints (FATAL): every profile-layer
///    spec and every non-empty policy tier (`locked`/`required`/`recommended`)
///    is checked against the source's `constraints` (no-scripts, allowed target
///    paths, system-change permission, encryption requirements); the subscriber's
///    `reject` keys are validated; and local config is checked for attempts to
///    override a source's `locked` resources. Any violation aborts composition.
/// 2. Start with the local resolved profile.
/// 3. For each source (sorted by priority ascending):
///    - Apply locked items unconditionally
///    - Apply required items (union for packages, source wins for files/env)
///    - Apply recommended items if accept_recommended && not rejected
///    - Apply optional items only if opted in
/// 4. Apply subscriber overrides on top.
/// 5. Validate secret specs from all sources.
pub fn compose(
    local: &ResolvedProfile,
    sources: &[CompositionInput],
    mode: ConstraintMode,
) -> Result<CompositionResult> {
    // Check source security constraints up front. In Enforce mode the first
    // violation aborts before any layer is built or merged (apply/plan/daemon —
    // compose() is the sole fail-closed chokepoint). In Report mode every source
    // is still visited and its violations accumulated, so a read path can surface
    // them without aborting.
    let mut constraint_violations: Vec<ConstraintViolation> = Vec::new();
    for input in sources {
        let mut found = source_constraint_violations(input, local);
        match mode {
            ConstraintMode::Enforce => {
                if !found.is_empty() {
                    return Err(found.remove(0));
                }
            }
            // Every violation, not just the first: the per-file degradation a
            // read path renders covers all of them, so a warning naming only
            // one would disagree with what the operator sees below it.
            ConstraintMode::Report => constraint_violations.extend(
                found
                    .into_iter()
                    .map(|e| violation_from_error(&input.source_name, e)),
            ),
        }
    }

    // Each layer beside what its content is held to: `None` for what the user
    // wrote, the overrides of a source included.
    let mut limited_layers: Vec<(Option<DeliveryLimits>, ProfileLayer)> = local
        .layers
        .iter()
        .map(|layer| (None, layer.clone()))
        .collect();
    let mut conflicts: Vec<ConflictResolution> = Vec::new();
    let mut source_env: HashMap<String, Vec<EnvVar>> = HashMap::new();

    // Sort sources by priority ascending (lower priority processed first, higher wins)
    let mut sorted_sources: Vec<&CompositionInput> = sources.iter().collect();
    sorted_sources.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then(a.source_name.cmp(&b.source_name))
    });

    for input in &sorted_sources {
        // Collect source-specific env for template sandboxing
        let mut env: Vec<EnvVar> = Vec::new();
        for layer in &input.layers {
            let applicable: Vec<EnvVar> = crate::platform::applicable_here(
                &layer.spec.env,
                crate::platform::Platform::current(),
            )
            .cloned()
            .collect();
            crate::fold_env_layer(&mut env, &applicable, crate::PATH_LIST_SEPARATOR);
        }
        source_env.insert(input.source_name.clone(), env);

        let limits = delivery_limits(&input.source_name, &input.constraints);
        limited_layers.extend(
            build_source_layers(input, &mut conflicts)?
                .into_iter()
                .map(|layer| (Some(limits.clone()), layer)),
        );
        limited_layers.extend(override_layer(input)?.map(|layer| (None, layer)));
    }

    // Sort all layers by priority, then merge
    limited_layers.sort_by_key(|(_, layer)| layer.priority);
    let (limits, all_layers): (Vec<_>, Vec<_>) = limited_layers.into_iter().unzip();

    let mut merged = merge_with_policy(&all_layers, &mut conflicts)?;

    // Tag files with their source origin for template sandboxing.
    // Build a HashMap<target, source> respecting layer priority order (higher priority wins).
    let mut file_origins: HashMap<PathBuf, String> = HashMap::new();
    let mut file_limits: HashMap<&Path, &DeliveryLimits> = HashMap::new();
    for (layer, limits) in all_layers.iter().zip(&limits) {
        for managed in layer.spec.files.iter().flat_map(|files| &files.managed) {
            // Later (higher-priority) layers overwrite earlier entries
            match limits {
                Some(limits) => file_limits.insert(&managed.target, limits),
                None => file_limits.remove(managed.target.as_path()),
            };
            if layer.source == LOCAL_LAYER {
                file_origins.remove(&managed.target);
            } else {
                file_origins.insert(managed.target.clone(), layer.source.clone());
            }
        }
    }
    for merged_file in &mut merged.files.managed {
        if merged_file.origin.is_none()
            && let Some(source) = file_origins.get(&merged_file.target)
        {
            merged_file.origin = Some(source.clone());
        }
    }

    // As for a file: the last layer to declare an item is the one the merge kept.
    let limits_of = |declares: &dyn Fn(&ProfileSpec) -> bool| {
        let mut layers = all_layers.iter().zip(&limits).rev();
        let kept = layers.find(|(layer, _)| declares(&layer.spec));
        kept.and_then(|(_, limits)| limits.clone())
    };
    let place = |target: &Path| {
        // home-optional-ok: a `~` target is refused where it is expanded for the write
        crate::expand_tilde(target, crate::FILE_TARGET_ROLE)
            .unwrap_or_else(|_| target.to_path_buf())
    };
    let files = merged.files.managed.iter().filter_map(|file| {
        let limits = file_limits.get(file.target.as_path())?;
        Some((place(&file.target), (*limits).clone()))
    });
    let secrets = merged.secrets.iter().filter_map(|secret| {
        let target = secret.target.as_ref()?;
        let limits = limits_of(&|spec| spec.secrets.iter().any(|s| s.source == secret.source))?;
        Some((place(target), limits))
    });
    let mut target_limits: HashMap<_, Vec<_>> = HashMap::new();
    for (target, limits) in files.chain(secrets) {
        target_limits.entry(target).or_default().push(limits);
    }
    merged.target_limits = target_limits;
    merged.source_env = source_env;
    for backup in &mut merged.backups {
        backup.limits = limits_of(&|spec| spec.backups.iter().any(|b| b.name == backup.name));
    }

    // Each layer's declared ranking, so an unknown candidate a source delivers
    // fails the way a local one does.
    for layer in &all_layers {
        validate_preferences(&layer.spec.preferences)?;
    }
    // Validate secrets from all sources (catches invalid specs from ConfigSources)
    validate_secret_specs(&merged.secrets)?;
    validate_managed_file_specs(&merged.files.managed)?;
    validate_package_specs(&merged.packages)?;
    validate_backup_specs(&merged.backups)?;
    cfgd_schema::validate_script_bodies("profile", &merged.scripts)
        .map_err(|e| crate::errors::ConfigError::Invalid { message: e.0 })?;

    Ok(CompositionResult {
        resolved: ResolvedProfile {
            layers: all_layers,
            merged,
        },
        conflicts,
        source_commits: HashMap::new(),
        source_module_roots: Vec::new(),
        constraint_violations,
    })
}

/// Map a source-constraint `CfgdError` into a [`ConstraintViolation`] for Report
/// mode. The `detail` is the error's Display verbatim, so reported wording is
/// byte-identical to the fail-closed message; `kind`/`path` are extracted from
/// the underlying `CompositionError` variant, through the module refusal that
/// wraps one. Any other error degrades to a generic kind carrying the message,
/// so no violation is ever silently dropped.
pub(crate) fn violation_from_error(source_name: &str, err: CfgdError) -> ConstraintViolation {
    let detail = err.to_string();
    let broken = match &err {
        CfgdError::Module(ModuleError::ConstraintViolated { source, .. }) => source.as_ref(),
        other => other,
    };
    let (kind, path) = match broken {
        CfgdError::Module(ModuleError::ScriptsNotAllowed { .. }) => ("scripts-not-allowed", None),
        CfgdError::Composition(boxed) => match boxed.as_ref() {
            CompositionError::EncryptionRequired { path, .. } => {
                ("encryption-required", Some(path.clone()))
            }
            CompositionError::EncryptionBackendMismatch { path, .. } => {
                ("encryption-backend-mismatch", Some(path.clone()))
            }
            CompositionError::EncryptionModeMismatch { path, .. } => {
                ("encryption-mode-mismatch", Some(path.clone()))
            }
            CompositionError::PathNotAllowed { path, .. } => {
                ("path-not-allowed", Some(path.clone()))
            }
            CompositionError::PathLeadsOutside { path, .. }
            | CompositionError::PathUnchecked { path, .. } => {
                ("path-not-allowed", Some(path.clone()))
            }
            CompositionError::ScriptsNotAllowed { .. } => ("scripts-not-allowed", None),
            CompositionError::SecretsNotAllowed { .. } => ("secrets-not-allowed", None),
            CompositionError::SystemChangeNotAllowed { setting, .. } => {
                ("system-change-not-allowed", Some(setting.clone()))
            }
            CompositionError::LockedResource { resource, .. } => {
                ("locked-violation", Some(resource.clone()))
            }
            CompositionError::InvalidReject { .. } => ("reject-key-invalid", None),
            _ => ("source-constraint", None),
        },
        _ => ("source-constraint", None),
    };
    ConstraintViolation {
        source_name: source_name.to_string(),
        path,
        kind: kind.to_string(),
        detail,
    }
}

/// Every security-policy violation a single source commits, in the order the
/// checks run. Reject-key, per-layer/per-tier constraint, and locked-override
/// checks are all covered.
///
/// The caller decides what to do with the list: `Enforce` aborts on the first
/// entry, `Report` maps every entry to a [`ConstraintViolation`] and continues
/// to the next source.
fn source_constraint_violations(
    input: &CompositionInput,
    local: &ResolvedProfile,
) -> Vec<CfgdError> {
    let mut violations = Vec::new();

    // Reject-key typos would silently fail to filter, applying the unwanted item.
    if let Err(e) = validate_reject_keys(&input.source_name, &input.subscription.reject) {
        violations.push(e);
    }

    // Every profile-layer spec the source ships must satisfy its constraints.
    for layer in &input.layers {
        violations.extend(collect_constraint_violations(
            &input.source_name,
            &input.constraints,
            &layer.spec,
            input.allow_scripts,
        ));
    }

    // A recommendation the subscriber did not take is never applied, so it breaks
    // no constraint.
    let subscription = &input.subscription;
    let taken = subscription
        .accept_recommended
        .then(|| filter_rejected(&input.policy.recommended, &subscription.reject));
    for tier in [&input.policy.locked, &input.policy.required]
        .into_iter()
        .chain(&taken)
    {
        if has_content(tier) {
            violations.extend(collect_constraint_violations(
                &input.source_name,
                &input.constraints,
                &policy_items_to_spec(tier),
                input.allow_scripts,
            ));
        }
    }

    // Local config may not override a resource the source has locked.
    if let Err(e) = check_locked_violations(&input.source_name, &input.policy.locked, &local.merged)
    {
        violations.push(e);
    }

    violations
}
