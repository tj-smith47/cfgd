//! cfgd Custom Resource Definition spec types.
//!
//! This crate hosts the `cfgd.io/v1alpha1` CRD spec types (`MachineConfig`,
//! `ConfigPolicy`, `ClusterConfigPolicy`, `DriftAlert`, `Module`,
//! `BackupPolicy`), their `schemars`-derived JSON schemas, and the cross-field
//! `validate()` impls used by both the admission webhook and the CLI. It sits
//! at the bottom of the workspace dependency graph (depended on by
//! `cfgd-core`), so it carries no Kubernetes client/runtime, no HTTP server,
//! and no telemetry — only the schema-bearing types.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use kube::CustomResource;
use schemars::JsonSchema;
use semver::VersionReq;
use serde::{Deserialize, Serialize};

/// Ceiling on the `nonCompliantMachines` list a policy status enumerates.
///
/// A status object every operator replica watches has to stay well inside
/// etcd's ~1.5 MiB limit, and a policy violated fleet-wide would otherwise
/// carry one entry per machine. At the RFC 1123 worst case (a 253-character
/// namespace and name) 500 entries is ~250 KiB, which leaves the conditions
/// list and the rest of the object ample room.
///
/// The cap is on the ENUMERATION only: `nonCompliantCount` remains exact, so no
/// number a user reads is ever wrong. The truncation is applied to a sorted
/// list, so which machines fall outside is deterministic rather than
/// per-reconcile arbitrary — a machine beyond the cap is absent from the
/// transition memory and therefore re-fires its `PolicyViolation` event on each
/// evaluation, which is the documented degradation at that scale.
pub const MAX_NON_COMPLIANT_MACHINES: usize = 500;

// ---------------------------------------------------------------------------
// MachineConfig
// ---------------------------------------------------------------------------

#[derive(CustomResource, Deserialize, Serialize, Clone, Debug, JsonSchema)]
#[kube(
    group = "cfgd.io",
    version = "v1alpha1",
    kind = "MachineConfig",
    namespaced,
    status = "MachineConfigStatus",
    shortname = "mc",
    category = "cfgd",
    printcolumn = r#"{"name": "Hostname", "type": "string", "jsonPath": ".spec.hostname"}"#,
    printcolumn = r#"{"name": "Profile", "type": "string", "jsonPath": ".spec.profile"}"#,
    printcolumn = r#"{"name": "Reconciled", "type": "string", "jsonPath": ".status.conditions[?(@.type==\"Reconciled\")].status"}"#,
    printcolumn = r#"{"name": "Drift", "type": "string", "jsonPath": ".status.conditions[?(@.type==\"DriftDetected\")].status"}"#,
    printcolumn = r#"{"name": "Age", "type": "date", "jsonPath": ".metadata.creationTimestamp"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct MachineConfigSpec {
    /// Hostname of the machine this document describes. The agent reconciles
    /// only the MachineConfig whose hostname matches its own.
    pub hostname: String,
    /// Name of the profile the machine reconciles against. Resolved on the
    /// machine, from its own config directory or from a subscribed source.
    pub profile: String,
    /// Modules to install on the machine, each naming a cluster-scoped
    /// `Module` resource.
    #[serde(default)]
    pub module_refs: Vec<ModuleRef>,
    /// Packages to install on top of whatever the profile declares, each
    /// optionally version-pinned.
    #[serde(default)]
    pub packages: Vec<PackageRef>,
    /// Files to write on the machine, either inline or fetched from a source
    /// path.
    #[serde(default)]
    pub files: Vec<FileSpec>,
    /// System configurator settings to apply, keyed by
    /// `<configurator>.<setting>` (e.g. `sysctl.net.ipv4.ip_forward`). Empty,
    /// no system settings are reconciled.
    #[serde(default)]
    pub system_settings: BTreeMap<String, serde_json::Value>,
}

/// Reference to a package with optional version pin.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageRef {
    /// Package name as the machine's own package manager knows it.
    pub name: String,
    /// Exact version to pin to. Omitted, whatever the manager currently offers
    /// is installed and left alone once present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// Reference to a module that should be installed on the machine.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModuleRef {
    /// Name of the cluster-scoped `Module` resource to install.
    pub name: String,
    /// Whether a failure to resolve or install this module fails the whole
    /// reconcile. Default: `false`, so a missing module is reported and the
    /// rest of the machine still converges.
    #[serde(default)]
    pub required: bool,
}

/// A file the operator writes on a managed machine.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FileSpec {
    /// Destination path on the machine. A leading `~` expands to the home
    /// directory of the user the agent runs as.
    pub path: String,
    /// Literal file body, written as-is. Mutually exclusive with `source`.
    pub content: Option<String>,
    /// Path to a file holding the body, resolved against the machine's config
    /// directory. Mutually exclusive with `content`.
    pub source: Option<String>,
    /// Octal permission bits applied after the write. Default: `0644`.
    #[serde(default = "default_mode")]
    pub mode: String,
}

fn default_mode() -> String {
    "0644".to_string()
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MachineConfigStatus {
    pub last_reconciled: Option<String>,
    #[serde(default)]
    pub observed_generation: Option<i64>,
    #[serde(default)]
    pub conditions: Vec<Condition>,
    /// Installed versions of the packages the machine declares, keyed
    /// `<manager>/<package>` (e.g. {"brew/kubectl": "1.28.3"}). The manager
    /// qualifies the name because two managers may hold the same package at
    /// different versions, so a `ConfigPolicy` version requirement naming that
    /// package is met only when EVERY reported copy of it satisfies the
    /// requirement. Device-reported: written by the device gateway on every
    /// check-in, and a reconcile that cannot observe it preserves it.
    #[serde(default)]
    pub package_versions: BTreeMap<String, String>,
    /// Which layer owns each backup unit's schedule ON THIS MACHINE, keyed by
    /// unit name (`{"dotfiles": "local"}`). Device-reported, like
    /// `packageVersions`: no controller computes it, and a reconcile that
    /// cannot observe it preserves it.
    #[serde(default)]
    pub backup_schedule_owners: BTreeMap<String, String>,
    /// The compliance the machine last reported: how many of its checks pass,
    /// warn and fail, and every check that does not pass. Device-reported,
    /// like `packageVersions`: absent until a check-in carries a compliance
    /// snapshot, and a reconcile that cannot observe it preserves it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compliance: Option<DeviceCompliance>,
}

/// A machine's compliance snapshot as its check-in reports it.
#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCompliance {
    /// Checks that pass.
    pub compliant: u32,
    /// Checks that raised a warning.
    pub warning: u32,
    /// Checks that fail.
    pub violation: u32,
    /// The checks that do not pass, violations first, then warnings: the first
    /// 200 of them, with the counts above staying exact. An agent that
    /// predates the list reports the counts alone.
    // The cap is MAX_REPORTED_CHECKS, the free-text list's etcd ceiling.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = MAX_REPORTED_CHECKS))]
    pub checks: Vec<DeviceComplianceCheck>,
}

/// The most checks a [`DeviceCompliance`] lists. Re-exported from
/// `cfgd-schema` so the agent that trims its report and the schema that
/// bounds it read one number.
pub use cfgd_schema::MAX_REPORTED_CHECKS;

impl DeviceCompliance {
    /// The report's counts: `12 compliant, 1 warning, 0 violation`.
    pub fn counts_line(&self) -> String {
        cfgd_schema::compliance_counts_line(self.compliant, self.warning, self.violation)
    }

    /// One line for a fleet table: the first check that does not pass, with a
    /// count of the ones after it. `None` when the report lists no check.
    ///
    /// The count comes from the totals, so checks past the listed ones are
    /// still counted.
    pub fn headline(&self) -> Option<String> {
        let (first, rest) = self.checks.split_first()?;
        // The counts are the device's own numbers, so no sum of them may
        // overflow a render.
        let more = self
            .warning
            .saturating_add(self.violation)
            .saturating_sub(1)
            .max(u32::try_from(rest.len()).unwrap_or(u32::MAX));
        let mut line = format!("{} {}", first.category, first.name);
        if let Some(detail) = &first.detail {
            line.push_str(": ");
            line.push_str(detail);
        }
        if more > 0 {
            use std::fmt::Write;
            let _ = write!(line, " (+{more} more)");
        }
        Some(line)
    }
}

/// One check a machine reported as not passing.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DeviceComplianceCheck {
    /// What kind of thing was checked (`file`, `package`, `watchPath`, ...).
    pub category: String,
    /// The file, package, key or path the check is about: the name
    /// `cfgd compliance -o json` carries for it (a file's absolute path).
    pub name: String,
    pub status: DeviceComplianceStatus,
    /// Why the check did not pass, in the machine's own words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// The outcome of a check that did not pass.
#[derive(Deserialize, Serialize, Clone, Copy, Debug, PartialEq, Eq, JsonSchema)]
pub enum DeviceComplianceStatus {
    Warning,
    Violation,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Condition {
    #[serde(rename = "type")]
    pub condition_type: String,
    pub status: String,
    pub reason: String,
    pub message: String,
    pub last_transition_time: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
}

// ---------------------------------------------------------------------------
// ConfigPolicy
// ---------------------------------------------------------------------------

/// Kubernetes-style label selector with `matchLabels` and `matchExpressions`.
#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LabelSelector {
    /// Labels a resource must carry verbatim to match. Every entry must match;
    /// an empty map matches everything.
    #[serde(default)]
    pub match_labels: BTreeMap<String, String>,
    /// Set-based requirements a resource must satisfy, evaluated alongside
    /// `matchLabels`. Every requirement must hold.
    #[serde(default)]
    pub match_expressions: Vec<LabelSelectorRequirement>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
pub enum SelectorOperator {
    In,
    NotIn,
    Exists,
    DoesNotExist,
}

/// A single requirement for label selector expressions.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LabelSelectorRequirement {
    /// Label key this requirement tests.
    pub key: String,
    /// How `values` is compared against the key: `In`, `NotIn`, `Exists`, or
    /// `DoesNotExist`.
    pub operator: SelectorOperator,
    /// Values the key is tested against. Required for `In` and `NotIn`, and
    /// must be empty for `Exists` and `DoesNotExist`.
    #[serde(default)]
    pub values: Vec<String>,
}

#[derive(CustomResource, Deserialize, Serialize, Clone, Debug, Default, JsonSchema)]
#[kube(
    group = "cfgd.io",
    version = "v1alpha1",
    kind = "ConfigPolicy",
    namespaced,
    status = "ConfigPolicyStatus",
    shortname = "cpol",
    category = "cfgd",
    printcolumn = r#"{"name": "Compliant", "type": "integer", "jsonPath": ".status.compliantCount"}"#,
    printcolumn = r#"{"name": "NonCompliant", "type": "integer", "jsonPath": ".status.nonCompliantCount"}"#,
    printcolumn = r#"{"name": "Enforced", "type": "string", "jsonPath": ".status.conditions[?(@.type==\"Enforced\")].status"}"#,
    printcolumn = r#"{"name": "Age", "type": "date", "jsonPath": ".metadata.creationTimestamp"}"#
)]
// `deny_unknown_fields` is intentionally OFF: schemars 0.8 maps it to
// `additionalProperties: false` in the generated JSON schema, which the k8s
// CRD structural-schema validator rejects when set alongside `properties:`
// (mutually exclusive). K8s already rejects unknown fields via the `properties`
// allowlist at admission time, so serde-side strictness is redundant here.
#[serde(rename_all = "camelCase")]
pub struct ConfigPolicySpec {
    /// Modules every selected MachineConfig must carry. A machine missing one
    /// is counted non-compliant.
    #[serde(default)]
    pub required_modules: Vec<ModuleRef>,
    /// Modules staged as debug-only (CSI volume without volumeMount on declared containers).
    #[serde(default)]
    pub debug_modules: Vec<ModuleRef>,
    /// Packages every selected MachineConfig must declare, each optionally
    /// version-pinned.
    #[serde(default)]
    pub packages: Vec<PackageRef>,
    /// System settings every selected MachineConfig must declare, keyed the
    /// same way as `MachineConfig.spec.systemSettings`.
    #[serde(default)]
    pub settings: BTreeMap<String, serde_json::Value>,
    /// Which MachineConfigs in this namespace the policy applies to. Empty,
    /// it applies to all of them.
    #[serde(default)]
    pub target_selector: LabelSelector,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConfigPolicyStatus {
    pub compliant_count: u32,
    pub non_compliant_count: u32,
    /// `namespace/name` of the MachineConfigs currently violating this policy,
    /// sorted and capped at 500 entries. Persisted so a `PolicyViolation` event
    /// fires on the transition into violation rather than once per observation —
    /// an in-process memory would re-announce every machine after an operator
    /// restart. `nonCompliantCount` is the exact total and is never capped.
    // The cap is MAX_NON_COMPLIANT_MACHINES, the shared etcd enumeration ceiling.
    #[serde(default)]
    #[schemars(length(max = MAX_NON_COMPLIANT_MACHINES))]
    pub non_compliant_machines: Vec<String>,
    #[serde(default)]
    pub conditions: Vec<Condition>,
}

// ---------------------------------------------------------------------------
// DriftAlert
// ---------------------------------------------------------------------------

/// Typed reference to a MachineConfig resource.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MachineConfigReference {
    /// Name of the referenced MachineConfig.
    pub name: String,
    /// Namespace the MachineConfig lives in. Omitted, the referring
    /// resource's own namespace is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

/// Drifted system settings a device reported at check-in.
///
/// A device's report covers its system settings alone — the answers of the
/// system configurators its profile declares (`sysctl`, `kernelModules`,
/// `macosDefaults`, `windowsRegistry`, ...). Packages, managed files, env vars
/// and aliases are checked on the device by `cfgd diff` and reach the fleet
/// through its compliance summary (`MachineConfig.status.compliance`); no
/// DriftAlert carries them, so a device with no DriftAlert is a device whose
/// system settings matched. It is not proven in sync.
#[derive(CustomResource, Deserialize, Serialize, Clone, Debug, JsonSchema)]
#[kube(
    group = "cfgd.io",
    version = "v1alpha1",
    kind = "DriftAlert",
    namespaced,
    status = "DriftAlertStatus",
    shortname = "da",
    category = "cfgd",
    printcolumn = r#"{"name": "Device", "type": "string", "jsonPath": ".spec.deviceId"}"#,
    printcolumn = r#"{"name": "Severity", "type": "string", "jsonPath": ".spec.severity"}"#,
    printcolumn = r#"{"name": "Resolved", "type": "string", "jsonPath": ".status.conditions[?(@.type==\"Resolved\")].status"}"#,
    printcolumn = r#"{"name": "Age", "type": "date", "jsonPath": ".metadata.creationTimestamp"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct DriftAlertSpec {
    /// Identifier of the device that reported the drift, as it enrolled.
    pub device_id: String,
    /// The MachineConfig whose desired state the device diverged from.
    pub machine_config_ref: MachineConfigReference,
    /// One entry per drifted system setting, each carrying what was declared and
    /// what the device found.
    #[serde(default)]
    pub drift_details: Vec<DriftDetail>,
    /// How serious the divergence is: `Low`, `Medium`, `High`, or `Critical`.
    /// Drives alert routing rather than any automatic remediation.
    pub severity: DriftSeverity,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DriftAlertStatus {
    pub detected_at: Option<String>,
    pub resolved_at: Option<String>,
    #[serde(default)]
    pub conditions: Vec<Condition>,
}

/// One system setting whose live value diverged from its declared value.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DriftDetail {
    /// The drifted setting, named `<configurator>.<key>` as the device reported
    /// it (e.g. `sysctl.net.ipv4.ip_forward`).
    ///
    /// The configurator qualifies the key because a key names a setting only
    /// within its own configurator: two of them may declare the same one, and
    /// this list merges by this field.
    pub field: String,
    /// The value the MachineConfig declares.
    pub expected: String,
    /// The value the device actually reported.
    pub actual: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
pub enum DriftSeverity {
    Low,
    Medium,
    High,
    Critical,
}

// ---------------------------------------------------------------------------
// ClusterConfigPolicy
// ---------------------------------------------------------------------------

#[derive(CustomResource, Deserialize, Serialize, Clone, Debug, Default, JsonSchema)]
#[kube(
    group = "cfgd.io",
    version = "v1alpha1",
    kind = "ClusterConfigPolicy",
    status = "ClusterConfigPolicyStatus",
    shortname = "ccpol",
    category = "cfgd",
    printcolumn = r#"{"name": "Compliant", "type": "integer", "jsonPath": ".status.compliantCount"}"#,
    printcolumn = r#"{"name": "NonCompliant", "type": "integer", "jsonPath": ".status.nonCompliantCount"}"#,
    printcolumn = r#"{"name": "Enforced", "type": "string", "jsonPath": ".status.conditions[?(@.type==\"Enforced\")].status"}"#,
    printcolumn = r#"{"name": "Age", "type": "date", "jsonPath": ".metadata.creationTimestamp"}"#
)]
// See note on ConfigPolicySpec: omitting `deny_unknown_fields` so schemars
// doesn't emit `additionalProperties: false` (k8s rejects it alongside
// `properties:`). K8s admission already gatekeeps unknown fields.
#[serde(rename_all = "camelCase")]
pub struct ClusterConfigPolicySpec {
    /// Select which namespaces this cluster policy applies to. Empty, it
    /// applies to every namespace in the cluster.
    #[serde(default)]
    pub namespace_selector: LabelSelector,
    /// Modules every MachineConfig in a selected namespace must carry.
    #[serde(default)]
    pub required_modules: Vec<ModuleRef>,
    /// Modules staged as debug-only across matching namespaces.
    #[serde(default)]
    pub debug_modules: Vec<ModuleRef>,
    /// Packages every MachineConfig in a selected namespace must declare.
    #[serde(default)]
    pub packages: Vec<PackageRef>,
    /// System settings every MachineConfig in a selected namespace must
    /// declare, keyed the same way as `MachineConfig.spec.systemSettings`.
    #[serde(default)]
    pub settings: BTreeMap<String, serde_json::Value>,
    /// Cluster-wide rules governing which modules may be admitted at all.
    #[serde(default)]
    pub security: SecurityPolicy,
}

/// Provenance rules a `Module` must satisfy to be admitted.
#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SecurityPolicy {
    /// Registry prefixes a module artifact may be pulled from; a trailing `*`
    /// or `/` widens the match. Empty, any registry is accepted.
    #[serde(default)]
    pub trusted_registries: Vec<String>,
    /// Whether a module carrying an unsigned OCI artifact may be admitted.
    /// Default: `false` — creating any ClusterConfigPolicy at all starts
    /// rejecting unsigned modules.
    #[serde(default)]
    pub allow_unsigned: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClusterConfigPolicyStatus {
    pub compliant_count: u32,
    pub non_compliant_count: u32,
    /// `namespace/name` of the MachineConfigs currently violating this policy,
    /// sorted and capped at 500 entries. Persisted so a `PolicyViolation` event
    /// fires on the transition into violation rather than once per observation —
    /// an in-process memory would re-announce every machine after an operator
    /// restart. `nonCompliantCount` is the exact total and is never capped.
    // The cap is MAX_NON_COMPLIANT_MACHINES, the shared etcd enumeration ceiling.
    #[serde(default)]
    #[schemars(length(max = MAX_NON_COMPLIANT_MACHINES))]
    pub non_compliant_machines: Vec<String>,
    #[serde(default)]
    pub conditions: Vec<Condition>,
}

// ---------------------------------------------------------------------------
// Module
// ---------------------------------------------------------------------------

/// An entry in a Module's package list: the package to install plus the hints
/// that decide which manager on a machine installs it.
#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageEntry {
    /// Default package name, used on every manager `aliases` names no
    /// override for.
    pub name: String,
    /// Per-manager package name overrides (e.g. {"brew": "gnu-sed", "apt": "sed"})
    /// for a package spelled differently by each manager.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub aliases: BTreeMap<String, String>,
    /// Minimum acceptable installed version, loosely parsed (`"1.2"`, `"1"`).
    /// An installed copy below this is treated as not satisfying the module.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
    /// Manager preference order for this package, overriding the machine's
    /// default manager priority (e.g. `[brew, apt]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prefer: Vec<String>,
    /// Package managers never used for this package, even where one is
    /// available and the machine's own priority would pick it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<String>,
    /// Platform tags gating this package alone. Empty means every platform the
    /// declaring module is not already gated off of. Tags are matched against
    /// the machine's OS, distro, and arch; use `macos` for macOS.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub platforms: Vec<String>,
}

/// A file managed by a Module.
#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModuleFileSpec {
    /// Path to the file inside the module artifact. Empty only when
    /// `strategy` is `Patch`, which rewrites the target's own content and
    /// reads no source.
    #[serde(default)]
    pub source: String,
    /// Destination path the file is deployed to inside the pod or on the
    /// machine.
    pub target: String,
    /// Per-file deployment strategy override. Omitted, the machine-wide
    /// default applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<cfgd_schema::FileStrategy>,
    /// The source file is local-only: auto-added to .gitignore, and silently
    /// skipped on a machine where it does not exist. Default: `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub private: bool,
    /// Encryption the source file must satisfy. Rejected on a `Patch` entry,
    /// which has no source to encrypt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encryption: Option<cfgd_schema::EncryptionSpec>,
    /// Unix permission bits (e.g. "600", "644") applied after deployment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<String>,
    /// Structured merge or rewriting script for `strategy: Patch`. Required
    /// when `strategy` is `Patch`, rejected otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<cfgd_schema::PatchSpec>,
}

/// Scripts that run during module lifecycle.
#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModuleScripts {
    /// Path of a script to run once after the module is mounted into a pod,
    /// relative to the module's own directory (`setup.sh`, `bin/init.sh`). The
    /// admission webhook runs it from an init container that mounts the module
    /// at `/cfgd-modules/<name>`, so it names a file the module's artifact
    /// ships rather than a command line. Omitted, nothing runs.
    ///
    /// The inline commands a machine's agent runs around a deployment are
    /// `spec.hooks`, which carries a body per lifecycle hook.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_apply: Option<String>,
}

impl ModuleScripts {
    /// The post-apply script path this module declares, if it declares one.
    ///
    /// A blank path names no file, so it is no declaration: [`ModuleSpec::validate`]
    /// refuses one, and every reader asks this rather than `post_apply.is_some()`
    /// so a module already admitted under an older webhook cannot have an init
    /// container built around a path there is nothing at.
    pub fn post_apply_body(&self) -> Option<&str> {
        self.post_apply
            .as_deref()
            .map(str::trim)
            .filter(|body| !body.is_empty())
    }
}

/// An environment variable set by a Module.
#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModuleEnvVar {
    /// Variable name, as exported into the container or shell environment.
    pub name: String,
    /// Value assigned to the variable.
    pub value: String,
    /// Append to the variable's existing value with the platform's path
    /// separator instead of replacing it. Default: `false`.
    #[serde(default)]
    pub append: bool,
    /// Platform tags gating this entry alone. Empty means every platform the
    /// declaring module is not already gated off of. Tags are matched against
    /// the machine's OS, distro, and arch; use `macos` for macOS. A pod is a
    /// Linux container, so the pod-mutating webhook injects an entry when this
    /// is empty or names any Linux-family tag (`linux`, a Linux distro, or an
    /// architecture); `macos`, `windows` and `freebsd` withhold it. The
    /// webhook does not know the node's architecture at admission, so an
    /// architecture tag admits on every node.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub platforms: Vec<String>,
}

/// A shell alias a Module contributes.
#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModuleAlias {
    /// Alias name, as typed at the shell prompt.
    pub name: String,
    /// Command the alias expands to, written in the syntax of the shell it is
    /// generated for. cfgd quotes the whole value per dialect when it writes
    /// the alias definition, so the text reaches the shell exactly as declared.
    pub command: String,
    /// Platform tags gating this entry alone. Empty means every platform the
    /// declaring module is not already gated off of. Tags are matched against
    /// the machine's OS, distro, and arch; use `macos` for macOS.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub platforms: Vec<String>,
}

/// Cosign configuration for OCI artifact signature verification.
#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CosignSignature {
    /// PEM-encoded public key for static key verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key: Option<String>,
    /// Enable keyless verification via Fulcio/Rekor (OIDC identity-based).
    #[serde(default)]
    pub keyless: bool,
    /// Certificate identity pattern for keyless verification (regex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate_identity: Option<String>,
    /// Certificate OIDC issuer pattern for keyless verification (regex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate_oidc_issuer: Option<String>,
}

/// Signature configuration for a Module's OCI artifact.
#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModuleSignature {
    /// How the artifact's cosign signature is verified. Omitted, no signature
    /// is required of this module.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cosign: Option<CosignSignature>,
}

#[derive(CustomResource, Deserialize, Serialize, Clone, Debug, Default, JsonSchema)]
#[kube(
    group = "cfgd.io",
    version = "v1alpha1",
    kind = "Module",
    status = "ModuleStatus",
    shortname = "mod",
    category = "cfgd",
    printcolumn = r#"{"name": "Artifact", "type": "string", "jsonPath": ".spec.ociArtifact"}"#,
    printcolumn = r#"{"name": "Signature", "type": "string", "jsonPath": ".status.signature"}"#,
    printcolumn = r#"{"name": "Platforms", "type": "string", "jsonPath": ".status.platformsSummary"}"#,
    printcolumn = r#"{"name": "Available", "type": "string", "jsonPath": ".status.conditions[?(@.type==\"Available\")].status"}"#,
    printcolumn = r#"{"name": "Age", "type": "date", "jsonPath": ".metadata.creationTimestamp"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct ModuleSpec {
    /// Packages this module installs. Each entry names the package and the
    /// hints that decide which manager installs it: per-manager name
    /// overrides, a version floor, a manager preference order, a manager
    /// denylist, and the platform tags gating the entry.
    #[serde(default)]
    pub packages: Vec<PackageEntry>,
    /// Files this module deploys out of its artifact.
    #[serde(default)]
    pub files: Vec<ModuleFileSpec>,
    /// Lifecycle commands run around the module's deployment.
    #[serde(default)]
    pub scripts: ModuleScripts,
    /// Environment variables this module contributes to containers that mount
    /// it.
    #[serde(default)]
    pub env: Vec<ModuleEnvVar>,
    /// Names of other `Module` resources that must be applied first.
    #[serde(default)]
    pub depends: Vec<String>,
    /// OCI reference the module's content is pulled from
    /// (`ghcr.io/acme/nvim:1.2.0`). Omitted, the module carries its content
    /// inline and nothing is fetched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oci_artifact: Option<String>,
    /// How the artifact's provenance is verified before it is admitted.
    /// Omitted, verification is governed by the cluster policy alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<ModuleSignature>,
    /// Controls how the module is mounted in pods.
    /// `Always` (default): CSI volume + volumeMount on all declared containers + env vars.
    /// `Debug`: CSI volume only — no volumeMount or env on declared containers.
    ///   Only accessible via ephemeral debug containers (`kubectl cfgd debug`).
    #[serde(default)]
    pub mount_policy: MountPolicy,
    /// Platform tags gating the whole module on a machine reconciling it.
    /// When non-empty and the machine matches none of them, the module is
    /// skipped entirely (it still appears, as a skipped action). Tags are
    /// matched against the machine's OS, distro, and arch; use `macos` for
    /// macOS.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub platforms: Vec<String>,
    /// Shell aliases this module contributes to the machines that apply it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<ModuleAlias>,
    /// System configurator settings this module contributes, keyed by
    /// configurator name (`shell`, `sysctl`, `macosDefaults`, …). Deep-merged
    /// into the profile's system map, module values winning at leaf level.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub system: BTreeMap<String, serde_json::Value>,
    /// Lifecycle hooks the cfgd agent runs around this module's deployment,
    /// each a list of inline command bodies with their own guards and
    /// timeouts. Distinct from `scripts.postApply`, which is a script PATH
    /// inside the artifact that the pod-mutating webhook runs in an init
    /// container: these bodies are for the agent applying the module to a
    /// machine, and nothing in a pod runs them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks: Option<cfgd_schema::ScriptSpec>,
}

/// Controls how a module is exposed to pod containers.
#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, Eq, JsonSchema)]
pub enum MountPolicy {
    /// Mount into all declared containers with volumeMount and env vars.
    #[default]
    Always,
    /// Stage the CSI volume on the pod but do not mount into declared containers.
    /// Only accessible via ephemeral debug containers.
    Debug,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModuleStatus {
    /// The `metadata.generation` every other field here was computed from. A
    /// status whose `observedGeneration` is behind `metadata.generation`
    /// describes the PREVIOUS spec, which is what lets a caller wait for a
    /// verdict about the spec it just applied instead of reading the one it
    /// replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_artifact: Option<String>,
    #[serde(default)]
    pub available_platforms: Vec<String>,
    /// `availablePlatforms` rendered as one comma-joined string for the
    /// `Platforms` printer column, and the only field that column may be bound
    /// to: a column resolving to an array prints the Go rendering of the
    /// slice, so an empty one reads as the literal `[]` where an absent value
    /// leaves the cell empty. Absent when no platform is known, so the
    /// JSONPath resolves to nothing and the cell stays blank.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platforms_summary: Option<String>,
    #[serde(default)]
    pub verified: bool,
    /// The signature verdict as ONE word (`verified` / `unverified` /
    /// `unsigned` / `unknown`), and the only field the `Signature` printer
    /// column may be bound to. `verified` is the same verdict as a raw bool,
    /// which reads as `true` in a column beside a `kubectl cfgd status` row
    /// saying `(verified)` about the same module — one fact, two vocabularies.
    /// Absent when no reconcile has written it, so the JSONPath resolves to
    /// nothing and the cell stays blank.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// Digest of the cosign signature (if verified).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_digest: Option<String>,
    /// Attestation types found on the artifact (e.g. "slsaprovenance1").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attestations: Vec<String>,
    #[serde(default)]
    pub conditions: Vec<Condition>,
}

/// A module whose declared signature was checked against its key and held.
pub const SIGNATURE_VERIFIED: &str = "verified";
/// A module whose declared signature was checked and rejected — the artifact
/// carries no signature, or none the declared key accepts.
pub const SIGNATURE_UNVERIFIED: &str = "unverified";
/// A module that declares no signature at all — nothing to verify, which is a
/// different fact from a signature that failed.
pub const SIGNATURE_UNSIGNED: &str = "unsigned";
/// A module whose signature could not be checked at all: the verifier is
/// missing, the artifact's registry could not be reached, or no reconcile has
/// run yet. A fact about the CHECK, not about the signature, and the reason
/// no surface may collapse it into [`SIGNATURE_UNVERIFIED`] — nor derive any
/// other word from the spec and the raw bool, which cannot express it.
pub const SIGNATURE_UNKNOWN: &str = "unknown";

impl ModuleStatus {
    /// The ONE derivation of [`ModuleStatus::platforms_summary`] from
    /// [`ModuleStatus::available_platforms`]. Every writer of the status goes
    /// through it, so the column and the list it summarizes cannot disagree.
    #[must_use]
    pub fn summarize_platforms(platforms: &[String]) -> Option<String> {
        (!platforms.is_empty()).then(|| platforms.join(", "))
    }
}

// ---------------------------------------------------------------------------
// BackupPolicy
// ---------------------------------------------------------------------------

/// Which layer owns a backup unit's schedule. Re-exported from `cfgd-schema`
/// so the word a policy status reports and the word the machine's own
/// `spec.backups[].scheduleOwner` serializes are one vocabulary.
pub use cfgd_schema::ScheduleOwner;

/// A fleet-wide backup schedule, applied to the machines its selector matches.
///
/// A policy overrides the cadence of a backup unit the machine's own profile
/// already defines; it never defines the unit. `source` and `destination` are
/// machine-local paths a cluster object cannot know, so a unit this policy
/// names on a machine whose profile does not define it is reported and
/// otherwise left alone.
#[derive(CustomResource, Deserialize, Serialize, Clone, Debug, Default, JsonSchema)]
#[kube(
    group = "cfgd.io",
    version = "v1alpha1",
    kind = "BackupPolicy",
    namespaced,
    status = "BackupPolicyStatus",
    shortname = "bpol",
    category = "cfgd",
    printcolumn = r#"{"name": "Units", "type": "string", "jsonPath": ".status.unitsSummary"}"#,
    printcolumn = r#"{"name": "Machines", "type": "integer", "jsonPath": ".status.machinesMatched"}"#,
    printcolumn = r#"{"name": "Applied", "type": "string", "jsonPath": ".status.conditions[?(@.type==\"Applied\")].status"}"#,
    printcolumn = r#"{"name": "Age", "type": "date", "jsonPath": ".metadata.creationTimestamp"}"#
)]
// See the note on ConfigPolicySpec: `deny_unknown_fields` stays off so schemars
// does not emit `additionalProperties: false`, which the API server rejects
// beside `properties:`.
#[serde(rename_all = "camelCase")]
pub struct BackupPolicySpec {
    /// Which MachineConfigs in this namespace the policy schedules backups
    /// for. Empty, it applies to all of them.
    #[serde(default)]
    pub selector: LabelSelector,
    /// Schedule overrides, each naming a backup unit the matched machine's own
    /// profile defines. Required, and at least one entry: a policy that
    /// schedules nothing sets no cadence anywhere.
    pub units: Vec<BackupPolicyUnit>,
}

/// One backup unit's cluster-side schedule.
#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BackupPolicyUnit {
    /// Name of the unit in the machine's own `spec.backups[]` this entry
    /// schedules. Unique within the list.
    pub name: String,
    /// Cron expression (`0 3 * * *`) or interval (`6h`) the unit runs on,
    /// evaluated against the machine's local clock — a nightly window means
    /// 3am where each machine sits, not 3am in the cluster's timezone. A
    /// weekday name is accepted only in the weekday field and a month name
    /// only in the month field (`0 0 * * jan` is refused), `L` in the weekday
    /// field must follow a weekday (`5L`; a bare `L` is refused), and the
    /// weekday range `SUN-SUN` means Sundays only.
    pub schedule: String,
    /// How many snapshots the unit keeps. Omitted, the machine's own profile
    /// decides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<u32>,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BackupPolicyStatus {
    /// The `metadata.generation` every other field here was computed from. A
    /// status whose `observedGeneration` is behind `metadata.generation`
    /// describes the PREVIOUS spec.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
    /// Sorted by (hostname, name) and capped at 500 rows; `machinesMatched`
    /// stays exact.
    // The cap is MAX_NON_COMPLIANT_MACHINES, the shared etcd enumeration ceiling.
    #[serde(default)]
    #[schemars(length(max = MAX_NON_COMPLIANT_MACHINES))]
    pub units: Vec<BackupPolicyUnitStatus>,
    /// The unit names in `units`, deduplicated and comma-joined, and the only
    /// field the `Units` printer column may be bound to: a column resolving to
    /// an array prints the Go rendering of the slice, so an empty one reads as
    /// the literal `[]` where an absent value leaves the cell empty. Absent
    /// when no unit has been reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub units_summary: Option<String>,
    /// How many machines the selector matched, exact and never capped.
    pub machines_matched: u32,
    #[serde(default)]
    pub conditions: Vec<Condition>,
}

/// One machine's copy of one backup unit, as the policy last observed it.
#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BackupPolicyUnitStatus {
    /// Name of the backup unit.
    pub name: String,
    /// Hostname of the machine this row reports on.
    pub hostname: String,
    /// Which layer owns this unit's schedule on that machine: `cluster` when
    /// this policy's schedule projects onto it, `local` when the machine's own
    /// profile pinned the unit with `scheduleOwner: Local` and the policy
    /// reports it without scheduling it.
    pub owner: String,
    /// The schedule the machine reported running the unit on: the one this
    /// policy projected onto it where `owner` is `cluster`, the one the
    /// machine's own profile declared where `owner` is `local`. Absent while
    /// the machine has not reported the unit yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<String>,
    /// The retention the machine reported, on the same terms as `schedule`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<u32>,
    /// When the unit last ran, as an RFC 3339 timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run: Option<String>,
    /// When the unit is next due, as an RFC 3339 timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run: Option<String>,
    /// Why this row is not what the policy asked for: the machine pinned the
    /// unit's schedule itself, or it reported an owner for the unit that no
    /// layer spells. Absent on a row the policy scheduled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl BackupPolicyStatus {
    /// The ONE derivation of [`BackupPolicyStatus::units_summary`] from
    /// [`BackupPolicyStatus::units`]. Every writer of the status goes through
    /// it, so the column and the list it summarizes cannot disagree. One unit
    /// spans one row per machine, so the names are deduplicated; they are
    /// ordered by name rather than by the list's (hostname, name) order, which
    /// would otherwise reshuffle the cell whenever the matched machine set
    /// changed.
    #[must_use]
    pub fn summarize_units(units: &[BackupPolicyUnitStatus]) -> Option<String> {
        let names: BTreeSet<&str> = units.iter().map(|u| u.name.as_str()).collect();
        (!names.is_empty()).then(|| names.into_iter().collect::<Vec<_>>().join(", "))
    }
}

// ---------------------------------------------------------------------------
// Shared validation
// ---------------------------------------------------------------------------

fn validate_policy_fields(
    packages: &[PackageRef],
    required_modules: &[ModuleRef],
    settings: &BTreeMap<String, serde_json::Value>,
) -> Vec<String> {
    let mut errors = Vec::new();
    for (i, pkg) in packages.iter().enumerate() {
        push_package_name_errors(&mut errors, &format!("spec.packages[{i}].name"), &pkg.name);
        if let Some(ver) = &pkg.version
            && VersionReq::parse(ver).is_err()
        {
            errors.push(format!(
                "spec.packages[{i}].version '{ver}' is not a valid semver requirement"
            ));
        }
    }
    for (i, mr) in required_modules.iter().enumerate() {
        if mr.name.is_empty() {
            errors.push(format!("spec.requiredModules[{i}].name must not be empty"));
        }
    }
    for key in settings.keys() {
        if key.is_empty() {
            errors.push("spec.settings key must not be empty".to_string());
        }
    }
    errors
}

impl MachineConfigSpec {
    /// Validate the spec, returning all validation errors found.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();

        if self.hostname.trim().is_empty() {
            errors.push("spec.hostname must not be empty".to_string());
        }
        if self.profile.trim().is_empty() {
            errors.push("spec.profile must not be empty".to_string());
        }
        for (i, m) in self.module_refs.iter().enumerate() {
            if m.name.is_empty() {
                errors.push(format!("spec.moduleRefs[{i}].name must not be empty"));
            }
        }
        for (i, pkg) in self.packages.iter().enumerate() {
            push_package_name_errors(&mut errors, &format!("spec.packages[{i}].name"), &pkg.name);
        }
        for (i, file) in self.files.iter().enumerate() {
            if file.path.is_empty() {
                errors.push(format!("spec.files[{i}].path must not be empty"));
            }
            if file.path.contains("..") {
                errors.push(format!(
                    "spec.files[{i}].path '{}' must not contain path traversal (..)",
                    file.path
                ));
            }
            if file.content.is_none() && file.source.is_none() {
                errors.push(format!(
                    "spec.files[{i}] ('{}') must have either content or source",
                    file.path
                ));
            }
            match u32::from_str_radix(&file.mode, 8) {
                Ok(mode) if mode > 0o7777 => {
                    errors.push(format!(
                        "spec.files[{i}].mode '{}' exceeds maximum 7777",
                        file.mode
                    ));
                }
                Err(_) => {
                    errors.push(format!(
                        "spec.files[{i}].mode '{}' is not valid octal",
                        file.mode
                    ));
                }
                _ => {}
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// A spec whose file path contains `..` traversal, for tests that exercise
    /// the cross-field validation rejection path.
    pub fn example_with_traversal_path() -> Self {
        MachineConfigSpec {
            hostname: "host1".to_string(),
            profile: "default".to_string(),
            module_refs: Vec::new(),
            packages: Vec::new(),
            files: vec![FileSpec {
                path: "/etc/../shadow".to_string(),
                content: Some("data".to_string()),
                source: None,
                mode: "0644".to_string(),
            }],
            system_settings: BTreeMap::new(),
        }
    }
}

impl ConfigPolicySpec {
    /// Validate the spec, returning all validation errors found.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let errors = validate_policy_fields(&self.packages, &self.required_modules, &self.settings);
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

impl ClusterConfigPolicySpec {
    /// Validate the spec, returning all validation errors found.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let errors = validate_policy_fields(&self.packages, &self.required_modules, &self.settings);
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

impl BackupPolicySpec {
    /// Validate the spec, returning all validation errors found.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        if self.units.is_empty() {
            errors.push(
                "spec.units must declare at least one unit; a policy that schedules nothing sets no cadence anywhere"
                    .to_string(),
            );
        }
        let mut seen = HashSet::with_capacity(self.units.len());
        for (i, unit) in self.units.iter().enumerate() {
            // The name is matched against a unit the machine's own profile
            // defines, so a name no local profile could legally carry is
            // refused here rather than reported per machine forever after.
            if let Err(why) = cfgd_schema::validate_backup_unit_name(&unit.name) {
                errors.push(format!("spec.units[{i}].name: {why}"));
            }
            if let Err(e) =
                cfgd_schema::validate_backup_unit_shape(&unit.name, unit.retention, &mut seen)
            {
                errors.push(format!("spec.units[{i}].{e}"));
            }
            if let Err(why) = cfgd_schema::validate_backup_schedule_grammar(&unit.schedule) {
                errors.push(format!("spec.units[{i}].{why}"));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

impl DriftAlertSpec {
    /// Validate the spec, returning all validation errors found.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        if self.device_id.is_empty() {
            errors.push("spec.deviceId must not be empty".to_string());
        }
        if self.machine_config_ref.name.is_empty() {
            errors.push("spec.machineConfigRef.name must not be empty".to_string());
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

/// Collect a package name's refusal under the field path that holds it, so a
/// name the machine's own parser would reject never reaches a machine.
fn push_package_name_errors(errors: &mut Vec<String>, subject: &str, name: &str) {
    if let Err(e) = cfgd_schema::validate_package_name(subject, name) {
        errors.push(e.to_string());
    }
}

/// Collect a `platforms:` list's refusals under the field path that holds it,
/// so a tag no host can match is named where it was written.
fn push_tag_errors(errors: &mut Vec<String>, subject: impl Fn() -> String, tags: &[String]) {
    for (i, tag) in tags.iter().enumerate() {
        if let Err(e) = cfgd_schema::validate_platform_tag(tag) {
            errors.push(format!("{}[{i}]: {e}", subject()));
        }
    }
}

impl ModuleSpec {
    /// Validate the spec, returning all validation errors found.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        for (i, pkg) in self.packages.iter().enumerate() {
            push_package_name_errors(&mut errors, &format!("spec.packages[{i}].name"), &pkg.name);
            for (manager, alias) in &pkg.aliases {
                push_package_name_errors(
                    &mut errors,
                    &format!("spec.packages[{i}].aliases.{manager}"),
                    alias,
                );
            }
            for (j, manager) in pkg.prefer.iter().enumerate() {
                push_package_name_errors(
                    &mut errors,
                    &format!("spec.packages[{i}].prefer[{j}]"),
                    manager,
                );
            }
            for (j, manager) in pkg.deny.iter().enumerate() {
                push_package_name_errors(
                    &mut errors,
                    &format!("spec.packages[{i}].deny[{j}]"),
                    manager,
                );
            }
            push_tag_errors(
                &mut errors,
                || format!("spec.packages[{i}].platforms"),
                &pkg.platforms,
            );
        }
        let mut seen_targets = std::collections::HashMap::with_capacity(self.files.len());
        for (i, file) in self.files.iter().enumerate() {
            let subject = format!("spec.files[{i}]");
            if let Err(e) =
                cfgd_schema::validate_file_target(&subject, &file.target, &mut seen_targets)
            {
                errors.push(e.to_string());
            }
            if let Err(e) = cfgd_schema::validate_file_patch_shape(
                &subject,
                file.source.is_empty(),
                file.strategy,
                file.patch.as_ref(),
                file.encryption.is_some(),
                file.private,
            ) {
                errors.push(e.to_string());
            }
        }
        push_tag_errors(
            &mut errors,
            || "spec.platforms".to_string(),
            &self.platforms,
        );
        for (i, alias) in self.aliases.iter().enumerate() {
            push_tag_errors(
                &mut errors,
                || format!("spec.aliases[{i}].platforms"),
                &alias.platforms,
            );
        }
        for (i, var) in self.env.iter().enumerate() {
            push_tag_errors(
                &mut errors,
                || format!("spec.env[{i}].platforms"),
                &var.platforms,
            );
        }
        for (i, dep) in self.depends.iter().enumerate() {
            if dep.is_empty() {
                errors.push(format!("spec.depends[{i}] must not be empty"));
            }
        }
        if let Some(ref hooks) = self.hooks
            && let Err(e) = cfgd_schema::validate_script_bodies("spec.hooks", hooks)
        {
            errors.push(e.to_string());
        }
        if let Some(ref post_apply) = self.scripts.post_apply
            && let Err(e) = cfgd_schema::validate_script_body(
                "spec",
                &format!("scripts.{}", cfgd_schema::POST_APPLY_HOOK),
                cfgd_schema::ScriptBodyShape::Scalar,
                post_apply,
            )
        {
            errors.push(e.to_string());
        }
        if let Some(ref oci) = self.oci_artifact
            && !is_valid_oci_reference(oci)
        {
            errors.push(format!(
                "spec.ociArtifact '{}' is not a valid OCI reference",
                oci
            ));
        }
        if let Some(ref sig) = self.signature
            && let Some(ref cosign) = sig.cosign
            && let Some(ref pk) = cosign.public_key
            && !is_valid_pem_public_key(pk)
        {
            errors.push(
                "spec.signature.cosign.publicKey is not a valid PEM-encoded public key".to_string(),
            );
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

/// Cross-field validation contract shared across CRD spec types.
///
/// Every spec type carries an inherent `validate()` that enforces its
/// cross-field invariants; this trait exposes that single implementation behind
/// one bound so generic dispatchers (the admission webhook and the unified
/// resource-kind registry) validate against the same logic and cannot diverge.
pub trait Validatable {
    /// Validate the spec, returning every cross-field error found.
    fn validate(&self) -> Result<(), Vec<String>>;
}

impl Validatable for MachineConfigSpec {
    fn validate(&self) -> Result<(), Vec<String>> {
        MachineConfigSpec::validate(self)
    }
}

impl Validatable for ConfigPolicySpec {
    fn validate(&self) -> Result<(), Vec<String>> {
        ConfigPolicySpec::validate(self)
    }
}

impl Validatable for ClusterConfigPolicySpec {
    fn validate(&self) -> Result<(), Vec<String>> {
        ClusterConfigPolicySpec::validate(self)
    }
}

impl Validatable for DriftAlertSpec {
    fn validate(&self) -> Result<(), Vec<String>> {
        DriftAlertSpec::validate(self)
    }
}

impl Validatable for ModuleSpec {
    fn validate(&self) -> Result<(), Vec<String>> {
        ModuleSpec::validate(self)
    }
}

impl Validatable for BackupPolicySpec {
    fn validate(&self) -> Result<(), Vec<String>> {
        BackupPolicySpec::validate(self)
    }
}

/// Reject a Module whose `spec.oci_artifact` is set but carries no verifiable
/// signature, when `disallow_unsigned` is true.
///
/// This is the operator admission webhook's `disallowUnsigned` rule, which
/// calls straight into here, hoisted into this crate so any consumer of
/// `ModuleSpec` — the webhook, the CLI's `module push --apply` construction
/// tests — exercises the exact same predicate instead of an approximation, with
/// no dependency on the operator's server/gateway code.
pub fn check_unsigned_policy(spec: &ModuleSpec, disallow_unsigned: bool) -> Result<(), String> {
    if disallow_unsigned && spec.oci_artifact.is_some() {
        let has_signing = spec
            .signature
            .as_ref()
            .and_then(|s| s.cosign.as_ref())
            .map(|c| c.keyless || c.public_key.as_ref().is_some_and(|pk| !pk.is_empty()))
            .unwrap_or(false);
        if !has_signing {
            return Err(
                "unsigned modules are not allowed: configure spec.signature.cosign with publicKey or keyless"
                    .to_string(),
            );
        }
    }
    Ok(())
}

/// Validate the syntactic shape of an OCI artifact reference.
///
/// This is a self-contained validity predicate — the full parser that extracts
/// registry/repository/tag lives in `cfgd_core::oci::OciReference`, which
/// cannot be depended on here (this crate sits beneath `cfgd-core`). It mirrors
/// the parser's reject rules: empty input, embedded whitespace/control
/// characters, a bare `host:port` with no repository path, and a reference that
/// resolves to an empty repository.
pub fn is_valid_oci_reference(reference: &str) -> bool {
    if reference.is_empty()
        || reference
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }

    // Strip the tag/digest the same way the parser does, so a bare `host:port`
    // (numeric "tag" with no repository slash) is rejected.
    let name_part = if let Some((name, _digest)) = reference.split_once('@') {
        name
    } else if let Some((name, tag)) = reference.rsplit_once(':') {
        if tag.chars().all(|c| c.is_ascii_digit()) && !name.contains('/') {
            // host:port with no repository — invalid.
            return false;
        }
        if tag.contains('/') {
            // The colon was a port separator, not a tag separator.
            reference
        } else {
            name
        }
    } else {
        reference
    };

    // The repository component (everything after a registry host, if present)
    // must be non-empty. This mirrors the parser exactly: a single-segment name
    // (no '/') is always non-empty because the parser prefixes it with
    // `library/` (so even an empty name part, e.g. `@sha256:...`, resolves to a
    // valid `library/` repository); only the registry-host case (`host/rest`)
    // can yield an empty repository when `rest` is empty.
    let parts: Vec<&str> = name_part.splitn(2, '/').collect();
    if parts.len() == 1 {
        return true;
    }
    let first = parts[0];
    let repository = if first.contains('.') || first.contains(':') || first == "localhost" {
        parts[1]
    } else {
        name_part
    };

    !repository.is_empty()
}

/// Check if a string looks like a PEM-encoded public key.
pub fn is_valid_pem_public_key(key: &str) -> bool {
    let trimmed = key.trim();
    trimmed.starts_with("-----BEGIN PUBLIC KEY-----")
        && trimmed.ends_with("-----END PUBLIC KEY-----")
}

/// The `apiVersion` (`group/version`) shared by every cfgd CRD kind, read from
/// the kube-derived [`kube::Resource`] impl so it can never drift from the
/// `#[kube(group = …, version = …)]` attributes. `cfgd-core::API_VERSION` — the
/// string config parsing accepts — is guard-tested against this value, so a
/// `version = "v1beta1"` bump on the derives can't silently leave parsing
/// pinned to the old apiVersion.
#[must_use]
pub fn api_version() -> String {
    use kube::Resource;
    MachineConfig::api_version(&()).into_owned()
}

#[cfg(test)]
mod tests;
