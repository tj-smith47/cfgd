// Composition — multi-source merge engine with policy enforcement
// Dependency rules: depends only on config/, errors/. Must NOT import
// files/, packages/, secrets/, reconciler/, daemon/, providers/.

use std::collections::HashMap;

use crate::config::{
    ConfigSourcePolicy, EnvVar, ProfileLayer, ResolvedProfile, SourceConstraints, SourceSpec,
};

mod constraints;
mod engine;
mod layers;
mod merge;
mod packages;
mod permissions;
mod policy;
mod record;

#[cfg(test)]
mod tests;

pub(crate) use constraints::{
    Followed, ListedDirs, NewLinks, check_place, lifecycle_script_surface, link_key,
    module_constraint_violations, real_place,
};
pub use constraints::{check_locked_violations, delivery_limits, script_surfaces};
pub use engine::compose;
pub(crate) use engine::violation_from_error;
pub use packages::merge_packages;
pub(crate) use permissions::{NamedItems, TierItem, growth, tier_items};
pub use permissions::{PermissionChange, detect_permission_changes};

// Re-export sibling submodule items at the parent level so the externalized
// tests submodule can reach them via `super::*`. The `#[cfg(test)]` guard
// keeps these at module-private scope and only compiles them when tests run.
#[cfg(test)]
use {constraints::*, layers::*, packages::*, policy::*, record::*};

/// Constraint-enforcement mode threaded from the command layer into [`compose`].
///
/// A source security-constraint violation is fatal on the mutating/reconcile
/// paths but reportable on read paths: `apply`/`plan`/daemon must abort, while
/// `compliance`/`status`/`diff`/`verify`/`checkin` exist to *surface* state and
/// so collect violations as report data instead of aborting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConstraintMode {
    /// Fail-closed: a source security-constraint violation aborts composition
    /// (apply/plan/daemon — the mutating + reconcile paths).
    Enforce,
    /// Report: violations are collected into
    /// [`CompositionResult::constraint_violations`] and composition CONTINUES
    /// (compliance/status/diff/verify/checkin — read paths that exist to surface
    /// state, not mutate it).
    Report,
}

/// A source security-constraint violation surfaced as report data (Report mode).
///
/// Carries enough to render a compliance check: which source tripped, the file
/// path (when the violation is file-scoped), a stable `kind` tag, and the human
/// `detail` message (verbatim from the corresponding `CompositionError` Display
/// so wording is identical to the fail-closed path).
#[derive(Debug, Clone)]
pub struct ConstraintViolation {
    pub source_name: String,
    pub path: Option<String>,
    /// Stable machine tag, e.g. `encryption-required`,
    /// `encryption-backend-mismatch`, `encryption-mode-mismatch`,
    /// `path-not-allowed`, `scripts-not-allowed`, `system-change-not-allowed`,
    /// `locked-violation`, `reject-key-invalid`.
    pub kind: String,
    pub detail: String,
}

/// Resolution record for conflict reporting.
#[derive(Debug, Clone)]
pub struct ConflictResolution {
    pub resource_id: String,
    pub resolution_type: ResolutionType,
    pub winning_source: String,
    pub details: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolutionType {
    Locked,
    Required,
    Override,
    Rejected,
    Default,
}

impl ResolutionType {
    pub fn label(&self) -> &str {
        match self {
            ResolutionType::Locked => "LOCKED",
            ResolutionType::Required => "REQUIRED",
            ResolutionType::Override => "OVERRIDE",
            ResolutionType::Rejected => "REJECTED",
            ResolutionType::Default => "DEFAULT",
        }
    }
}

/// Input to the composition engine: a source with its resolved profile layers and policy.
#[derive(Debug)]
pub struct CompositionInput {
    pub source_name: String,
    pub priority: u32,
    pub policy: ConfigSourcePolicy,
    pub constraints: SourceConstraints,
    pub layers: Vec<ProfileLayer>,
    pub subscription: SubscriptionConfig,
    /// Subscriber opt-in (`subscription.allowScripts`) to permit this source's
    /// lifecycle scripts even when `constraints.noScripts` would otherwise
    /// reject them. Threaded into the constraint check so the profile-layer
    /// no-scripts check honors the same opt-in as the module-delivery path.
    pub allow_scripts: bool,
}

/// Subscription config extracted from the user's cfgd.yaml for this source.
#[derive(Debug, Clone, Default)]
pub struct SubscriptionConfig {
    pub accept_recommended: bool,
    pub opt_in: Vec<String>,
    pub overrides: serde_yaml::Value,
    pub reject: serde_yaml::Value,
}

impl SubscriptionConfig {
    pub fn from_spec(spec: &SourceSpec) -> Self {
        Self {
            accept_recommended: spec.subscription.accept_recommended,
            opt_in: spec.subscription.opt_in.clone(),
            overrides: spec.subscription.overrides.clone(),
            reject: spec.subscription.reject.clone(),
        }
    }
}

/// Result of composition: merged profile + conflict report.
#[derive(Debug)]
pub struct CompositionResult {
    pub resolved: ResolvedProfile,
    pub conflicts: Vec<ConflictResolution>,
    /// Per-source env var sets for template sandboxing.
    /// Source templates must only access their own env vars + system facts,
    /// NOT the subscriber's personal env vars.
    pub source_env: HashMap<String, Vec<EnvVar>>,
    /// Source name → commit hash, populated by the caller that has access to
    /// `SourceManager` (not by `compose()` itself, which only sees layers).
    pub source_commits: HashMap<String, String>,
    /// Source-delivered module roots (cache dir + `provides.modules` allow-list +
    /// subscription priority), populated by the caller with `SourceManager`
    /// access. Threaded into `modules::resolve_modules` so a subscribed profile's
    /// module references resolve to bodies the source ships.
    pub source_module_roots: Vec<crate::modules::SourceModuleRoot>,
    /// Source security-constraint violations collected when composing in
    /// [`ConstraintMode::Report`]. Empty in [`ConstraintMode::Enforce`] (the
    /// first violation aborts there). Read paths render these as compliance data.
    pub constraint_violations: Vec<ConstraintViolation>,
}
