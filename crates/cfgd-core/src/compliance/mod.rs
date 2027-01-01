// Compliance snapshot — types, collection logic, summary computation, export

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{ComplianceExport, ComplianceFormat, ComplianceScope, MergedProfile};
use crate::effective::{Origin, effective_files};
use crate::errors::Result;
use crate::modules::ResolvedModule;
use crate::output::Printer;
use crate::platform::Platform;
use crate::providers::{PackageContext, ProviderRegistry, SystemDrift};
use crate::state::StateStore;
use crate::to_posix_string;

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComplianceSnapshot {
    pub timestamp: String,
    pub machine: MachineInfo,
    pub profile: String,
    pub sources: Vec<String>,
    pub checks: Vec<ComplianceCheck>,
    pub summary: ComplianceSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MachineInfo {
    pub hostname: String,
    pub os: String,
    pub arch: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ComplianceCheck {
    pub category: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub status: ComplianceStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manager: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

impl ComplianceCheck {
    /// The one identifier this check is reported under: its target, name, key
    /// or path, whichever it carries first.
    ///
    /// Every surface naming a check reads it here — the `cfgd compliance`
    /// rows, the diff that pairs two snapshots, and the check-in that tells the
    /// gateway which checks failed — so the fleet and the machine name a row
    /// the same way.
    pub fn subject_name(&self) -> &str {
        self.target
            .as_deref()
            .or(self.name.as_deref())
            .or(self.key.as_deref())
            .or(self.path.as_deref())
            .unwrap_or("(unknown)")
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum ComplianceStatus {
    #[default]
    Compliant,
    Warning,
    Violation,
}

impl ComplianceStatus {
    /// Every status, least severe first.
    pub const ALL: [Self; 3] = [Self::Compliant, Self::Warning, Self::Violation];

    /// This status's index in [`Self::ALL`]. The match has no wildcard, so a
    /// new status does not compile until it is given a place here, and the
    /// test over this index fails until `ALL` holds it.
    pub const fn ordinal(self) -> usize {
        match self {
            Self::Compliant => 0,
            Self::Warning => 1,
            Self::Violation => 2,
        }
    }

    /// The word a person reads for this status, WITH the role that colours it.
    ///
    /// One producer of both halves, for the same reason `ApplyStatus` has one:
    /// a slot taking the pair cannot render a title-cased status word colour-
    /// less, and no call site has to match on the word to recover its severity.
    pub fn human_display(self) -> (&'static str, crate::output::Role) {
        match self {
            Self::Compliant => ("Compliant", crate::output::Role::Ok),
            Self::Warning => ("Warning", crate::output::Role::Warn),
            Self::Violation => ("Violation", crate::output::Role::Fail),
        }
    }
}

// No `Display`, and no word-alone accessor: the whole point of the pair is
// that a call site cannot reach the word without its role, and `{status}` /
// `.to_string()` is exactly the roleless spelling the defect this type
// replaced was written in.

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplianceSummary {
    pub compliant: usize,
    pub warning: usize,
    pub violation: usize,
}

impl ComplianceSummary {
    /// The counts as every command and the fleet dashboard spell them:
    /// `12 compliant, 1 warning, 0 violation`.
    pub fn counts_line(&self) -> String {
        cfgd_schema::compliance_counts_line(self.compliant, self.warning, self.violation)
    }
}

// ---------------------------------------------------------------------------
// Collection
// ---------------------------------------------------------------------------

/// Collect a full compliance snapshot for the current machine state.
///
/// The collected state is the *effective* desired state — the profile combined
/// with the modules it pulls in — so module-contributed files, packages, and
/// system settings appear in compliance reporting exactly as they do on the
/// write/verify paths. `config_dir` resolves profile-relative file sources so
/// file checks can compare content; `modules` are the profile's resolved modules
/// (empty slice for a module-free profile).
///
/// File checks are content-aware when `registry.file_manager` is set: a managed
/// file present on disk but whose bytes drifted from its rendered source is a
/// violation, matching the live drift paths. When no file manager is wired, file
/// checks degrade to existence + permissions only.
///
/// `system_diffs` is for a caller that already asked every configurator for its
/// drift and needs the answers for something else too — `cfgd checkin` reports
/// them to the gateway — so the machine is diffed once per command rather than
/// once per consumer. `None` collects them here.
///
/// `constraint_violations` are the source security-constraint violations a
/// `ConstraintMode::Report` composition collected; each becomes a `Violation`
/// check, so every command that collects a snapshot reports them the same way.
///
/// Pass what a caller ALREADY has, never a collection made for this call: the
/// diff shells out to every configurator the profile declares, so a caller that
/// collects eagerly to fill this argument has paid for a scan whose second
/// consumer may never run. `cmd_checkin` holds the collection in a `OnceCell`
/// and hands it over only when compliance is enabled, because its other
/// consumer — the drift report — runs after the gateway answers and not at all
/// when that call fails.
#[allow(clippy::too_many_arguments)]
pub fn collect_snapshot(
    profile_name: &str,
    profile: &MergedProfile,
    modules: &[ResolvedModule],
    config_dir: &Path,
    registry: &ProviderRegistry,
    scope: &ComplianceScope,
    sources: &[String],
    printer: &Printer,
    state: &StateStore,
    system_diffs: Option<&[SystemDiff]>,
    constraint_violations: &[crate::composition::ConstraintViolation],
) -> Result<ComplianceSnapshot> {
    let storeless = StorelessChecks::collect(
        profile_name,
        profile,
        modules,
        config_dir,
        registry,
        scope,
        system_diffs,
    )?;
    storeless.finish(
        profile_name,
        profile,
        modules,
        registry,
        scope,
        sources,
        printer,
        state,
        constraint_violations,
    )
}

/// The checks of a snapshot that read no state store: the file, system,
/// secret and watch-path checks, which are also the ones that expand a `~`
/// against the home. A caller that has not opened its store yet collects these
/// first, so a run the home refuses has opened none; [`Self::finish`] adds the
/// package checks the store serves.
pub struct StorelessChecks {
    files: Vec<ComplianceCheck>,
    system: Vec<ComplianceCheck>,
    secrets: Vec<ComplianceCheck>,
    watch_paths: Vec<ComplianceCheck>,
}

impl StorelessChecks {
    /// Collect the checks `scope` enables that read no state store. The
    /// arguments mean what they mean to [`collect_snapshot`].
    pub fn collect(
        profile_name: &str,
        profile: &MergedProfile,
        modules: &[ResolvedModule],
        config_dir: &Path,
        registry: &ProviderRegistry,
        scope: &ComplianceScope,
        system_diffs: Option<&[SystemDiff]>,
    ) -> Result<Self> {
        let files = if scope.files {
            collect_file_checks(profile_name, profile, modules, config_dir, registry)?
        } else {
            Vec::new()
        };
        let system = match (scope.system, system_diffs) {
            (false, _) => Vec::new(),
            (true, Some(collected)) => system_checks_from_diffs(collected),
            (true, None) => collect_system_checks(profile, modules, registry)?,
        };
        let secrets = if scope.secrets {
            collect_secret_checks(profile)?
        } else {
            Vec::new()
        };
        let mut watch_paths = Vec::new();
        for watch_path in &scope.watch_paths {
            watch_paths.extend(collect_watch_path_checks(watch_path)?);
        }
        Ok(Self {
            files,
            system,
            secrets,
            watch_paths,
        })
    }

    /// The snapshot these checks and the store-served package checks make,
    /// in the order every snapshot lists its checks. The arguments mean what
    /// they mean to [`collect_snapshot`].
    #[allow(clippy::too_many_arguments)]
    pub fn finish(
        self,
        profile_name: &str,
        profile: &MergedProfile,
        modules: &[ResolvedModule],
        registry: &ProviderRegistry,
        scope: &ComplianceScope,
        sources: &[String],
        printer: &Printer,
        state: &StateStore,
        constraint_violations: &[crate::composition::ConstraintViolation],
    ) -> Result<ComplianceSnapshot> {
        let platform = Platform::current();
        let machine = MachineInfo {
            hostname: crate::hostname_string(),
            os: platform.os.as_str().to_owned(),
            arch: platform.arch.as_str().to_owned(),
        };
        let cx = PackageContext::new(printer, state);

        let mut checks = self.files;
        if scope.packages {
            checks.extend(collect_package_checks(profile, modules, registry, &cx)?);
        }
        checks.extend(self.system);
        checks.extend(self.secrets);
        checks.extend(self.watch_paths);
        for manager_name in &scope.watch_package_managers {
            checks.extend(collect_watched_package_manager_checks(
                manager_name,
                registry,
                &cx,
            )?);
        }
        checks.extend(constraint_violation_checks(constraint_violations));

        let summary = compute_summary(&checks);

        Ok(ComplianceSnapshot {
            timestamp: crate::utc_now_iso8601(),
            machine,
            profile: profile_name.to_owned(),
            sources: sources.to_vec(),
            checks,
            summary,
        })
    }
}

/// Map a source-constraint violation `kind` to a compliance check category.
/// Encryption constraints are filed under `file-encryption`, the category the
/// file-encryption checks already use; every other constraint shares
/// `source-constraint`.
fn constraint_violation_category(kind: &str) -> &'static str {
    match kind {
        "encryption-required" | "encryption-backend-mismatch" | "encryption-mode-mismatch" => {
            "file-encryption"
        }
        _ => "source-constraint",
    }
}

/// Each source-constraint violation as a `Violation` check, sorted by
/// category, then target, then detail, so the order does not depend on the
/// order the sources were visited in.
fn constraint_violation_checks(
    violations: &[crate::composition::ConstraintViolation],
) -> Vec<ComplianceCheck> {
    let mut checks: Vec<ComplianceCheck> = violations
        .iter()
        .map(|v| ComplianceCheck {
            category: constraint_violation_category(&v.kind).to_string(),
            target: v.path.clone(),
            status: ComplianceStatus::Violation,
            detail: Some(v.detail.clone()),
            ..Default::default()
        })
        .collect();
    checks.sort_by(|a, b| {
        a.category
            .cmp(&b.category)
            .then(a.target.cmp(&b.target))
            .then(a.detail.cmp(&b.detail))
    });
    checks
}

/// Compute summary counts from a list of checks.
pub fn compute_summary(checks: &[ComplianceCheck]) -> ComplianceSummary {
    let mut compliant = 0usize;
    let mut warning = 0usize;
    let mut violation = 0usize;

    for check in checks {
        match check.status {
            ComplianceStatus::Compliant => compliant += 1,
            ComplianceStatus::Warning => warning += 1,
            ComplianceStatus::Violation => violation += 1,
        }
    }

    ComplianceSummary {
        compliant,
        warning,
        violation,
    }
}

// ---------------------------------------------------------------------------
// Export
// ---------------------------------------------------------------------------

/// Snapshot members that describe the observation rather than the machine, and
/// so are excluded from [`snapshot_content_hash`].
///
/// `timestamp` is stamped fresh by [`collect_snapshot`] on every collection, so
/// a digest covering it changes on every tick no matter what the machine looks
/// like — which is the one thing the digest's only consumer must be able to
/// tell apart. It is not lost by being excluded: `compliance_snapshots` stores
/// it in its own column and the snapshot keeps it verbatim in `snapshot_json`.
const VOLATILE_SNAPSHOT_FIELDS: &[&str] = &["timestamp"];

/// Digest an already-serialized snapshot's CONTENT, ignoring
/// `VOLATILE_SNAPSHOT_FIELDS`.
///
/// Takes the serialized form rather than the struct so the state migration that
/// re-derives `content_hash` from a stored `snapshot_json` reaches the same
/// normalization as the write path instead of restating it in SQL. Normalizing
/// through `serde_json::Value` also fixes a canonical member order, so the
/// digest cannot move if the struct's field order ever does.
pub fn snapshot_json_content_hash(json: &str) -> Result<String> {
    let mut value: serde_json::Value = serde_json::from_str(json)
        .map_err(|e| std::io::Error::other(format!("JSON deserialization failed: {}", e)))?;
    if let Some(map) = value.as_object_mut() {
        for field in VOLATILE_SNAPSHOT_FIELDS {
            map.remove(*field);
        }
    }
    let canonical = serde_json::to_string(&value)
        .map_err(|e| std::io::Error::other(format!("JSON serialization failed: {}", e)))?;
    Ok(crate::sha256_hex(canonical.as_bytes()))
}

/// Serialize a snapshot for storage and digest the content of what is stored.
///
/// The ONE derivation behind `compliance_snapshots`: the returned JSON is what
/// `StateStore::store_compliance_snapshot` writes to `snapshot_json`, and the
/// returned digest is what it writes to `content_hash`. Both writers of a
/// snapshot — the daemon's reconcile tick and `cfgd compliance` — take the hash
/// from here for their change-detection compare, so a snapshot cannot hash
/// differently depending on which of them observed it. They previously did: one
/// hashed `to_string_pretty` while the other hashed the compact form the store
/// persists, so a tick following a CLI run always read "changed".
///
/// The digest covers the machine's state, not the observation of it, so two
/// collections of an unchanged machine hash equal and the daemon's skip branch
/// can fire. A digest of the stored bytes verbatim never could: the bytes carry
/// the collection timestamp.
pub fn snapshot_content_hash(snapshot: &ComplianceSnapshot) -> Result<(String, String)> {
    let json = serde_json::to_string(snapshot)
        .map_err(|e| std::io::Error::other(format!("JSON serialization failed: {}", e)))?;
    let hash = snapshot_json_content_hash(&json)?;
    Ok((json, hash))
}

/// Export a compliance snapshot to a file based on the export configuration.
///
/// Steps: expand tilde in path, create directory, build timestamped filename,
/// serialize to JSON or YAML, and atomically write.
///
/// Returns the path of the written file.
pub fn export_snapshot_to_file(
    snapshot: &ComplianceSnapshot,
    export: &ComplianceExport,
) -> Result<PathBuf> {
    export_snapshot_into(snapshot, export, &export_dir(export)?)
}

/// The directory `export` names, with a leading `~` expanded against the home.
/// A caller that must know the home can hold the export before it opens its
/// state store resolves this first and exports through [`export_snapshot_into`].
pub fn export_dir(export: &ComplianceExport) -> Result<PathBuf> {
    crate::expand_tilde(Path::new(&export.path), "compliance export directory")
}

/// [`export_snapshot_to_file`] into the already resolved `export_dir`.
pub fn export_snapshot_into(
    snapshot: &ComplianceSnapshot,
    export: &ComplianceExport,
    export_dir: &Path,
) -> Result<PathBuf> {
    std::fs::create_dir_all(export_dir)?;

    let timestamp_safe = crate::iso8601_to_filename_safe(&snapshot.timestamp);
    let ext = match export.format {
        ComplianceFormat::Json => "json",
        ComplianceFormat::Yaml => "yaml",
    };
    let filename = format!("compliance-{}.{}", timestamp_safe, ext);
    let file_path = export_dir.join(&filename);

    let content = match export.format {
        ComplianceFormat::Json => serde_json::to_string_pretty(snapshot)
            .map_err(|e| std::io::Error::other(format!("JSON serialization failed: {}", e)))?,
        ComplianceFormat::Yaml => serde_yaml::to_string(snapshot)
            .map_err(|e| std::io::Error::other(format!("YAML serialization failed: {}", e)))?,
    };

    crate::write_recorded(&file_path, &content)?;
    Ok(file_path)
}

// ---------------------------------------------------------------------------
// File checks
// ---------------------------------------------------------------------------

/// Detail suffix attributing a check to the module that contributed it. Empty
/// for profile-declared resources so existing profile-file detail is unchanged.
fn origin_suffix(origin: &Origin) -> String {
    match origin {
        Origin::Profile => String::new(),
        Origin::Module(name) => format!(" (module: {})", name),
    }
}

/// Check managed files across the effective desired state (profile AND modules):
/// content drift, existence, permissions, and encryption declaration.
///
/// When `registry.file_manager` is set, each present file's on-disk bytes are
/// compared to its rendered source via `FileManager::content_drift` — a file that
/// exists but drifted is a violation, matching the live drift paths. Without a
/// file manager, content checking is skipped and only existence + permissions are
/// reported (honest degradation). A `strategy: Patch` file is content-checked by
/// re-evaluating its merge against the target instead, which needs no file
/// manager. Module-contributed files are attributed in each check's detail so a
/// reader can tell their origin.
pub fn collect_file_checks(
    profile_name: &str,
    profile: &MergedProfile,
    modules: &[ResolvedModule],
    config_dir: &Path,
    registry: &ProviderRegistry,
) -> Result<Vec<ComplianceCheck>> {
    let mut checks = Vec::new();
    // The RESOLVED strategy for every declared target, so an entry that names
    // none is judged against the profile-wide default here exactly as it is on
    // the apply path.
    let strategies = crate::effective::effective_file_strategies(
        profile,
        modules,
        config_dir,
        registry.default_file_strategy,
    )?;

    for file in effective_files(profile, modules, config_dir) {
        let target = crate::expand_tilde(&file.target, crate::FILE_TARGET_ROLE)?;
        let exists = target.exists();
        let suffix = origin_suffix(&file.origin);

        if !exists {
            checks.push(ComplianceCheck {
                category: "file".into(),
                target: Some(to_posix_string(&target)),
                status: ComplianceStatus::Violation,
                detail: Some(format!(
                    "managed file {}{}",
                    crate::Absence::Missing,
                    suffix
                )),
                ..Default::default()
            });
            continue;
        }

        // Content drift: compare on-disk bytes to the rendered source. When a
        // file manager is wired this check is the existence signal (content
        // matching proves the file is present), so the legacy "present" check is
        // suppressed below to avoid two Compliant rows for the same signal.
        // Without a file manager, content checking is skipped and the "present"
        // check stands in as the existence signal.
        let content_checked = if let Some(ref spec) = file.patch {
            // A `Patch` file has no source to compare against: it has
            // converged when re-running its merge over the target's current
            // content would change nothing.
            // A snapshot never writes, so the scripts see `CFGD_CONTEXT=reconcile`.
            let evaluated = crate::reconciler::PatchBinding::for_origin(
                config_dir,
                profile_name,
                crate::reconciler::ReconcileContext::Reconcile,
                modules,
                &file.origin,
            )
            .and_then(|binding| {
                crate::reconciler::evaluate_patch(spec, &target, &binding.context())
            });
            match evaluated {
                Ok(outcome) if outcome.is_up_to_date() => checks.push(ComplianceCheck {
                    category: "file-content".into(),
                    target: Some(to_posix_string(&target)),
                    status: ComplianceStatus::Compliant,
                    detail: Some(format!("content satisfies patch spec{}", suffix)),
                    ..Default::default()
                }),
                Ok(_) => checks.push(ComplianceCheck {
                    category: "file-content".into(),
                    target: Some(to_posix_string(&target)),
                    status: ComplianceStatus::Violation,
                    detail: Some(format!("content differs from patch spec{}", suffix)),
                    ..Default::default()
                }),
                Err(e) => checks.push(ComplianceCheck {
                    category: "file-content".into(),
                    target: Some(to_posix_string(&target)),
                    status: ComplianceStatus::Warning,
                    detail: Some(format!(
                        "{}{}",
                        crate::reconciler::patch_failure_detail(&e),
                        suffix
                    )),
                    ..Default::default()
                }),
            }
            true
        } else if let Some(ref fm) = registry.file_manager {
            match fm.content_drift(
                Path::new(&file.source),
                &file.target,
                file.tera_origin.as_deref(),
                Some(strategies.for_target(&target)),
            ) {
                Ok(drift) => {
                    if drift.matches {
                        checks.push(ComplianceCheck {
                            category: "file-content".into(),
                            target: Some(to_posix_string(&target)),
                            status: ComplianceStatus::Compliant,
                            detail: Some(format!("content matches source{}", suffix)),
                            ..Default::default()
                        });
                    } else {
                        checks.push(ComplianceCheck {
                            category: "file-content".into(),
                            target: Some(to_posix_string(&target)),
                            status: ComplianceStatus::Violation,
                            detail: Some(format!("{}{}", drift.actual, suffix)),
                            ..Default::default()
                        });
                    }
                }
                Err(e) => {
                    checks.push(ComplianceCheck {
                        category: "file-content".into(),
                        target: Some(to_posix_string(&target)),
                        status: ComplianceStatus::Warning,
                        detail: Some(format!("cannot compare content: {}{}", e, suffix)),
                        ..Default::default()
                    });
                }
            }
            true
        } else {
            false
        };

        // Check permissions if declared
        if let Some(ref perm_str) = file.permissions {
            if let Ok(desired_mode) = crate::parse_octal_mode(perm_str) {
                let actual_mode = target
                    .metadata()
                    .ok()
                    .and_then(|m| crate::file_permissions_mode(&m));
                match actual_mode {
                    Some(mode) if mode == desired_mode => {
                        checks.push(ComplianceCheck {
                            category: "file".into(),
                            target: Some(to_posix_string(&target)),
                            status: ComplianceStatus::Compliant,
                            detail: Some(format!("permissions {:#o}{}", mode, suffix)),
                            ..Default::default()
                        });
                    }
                    Some(mode) => {
                        checks.push(ComplianceCheck {
                            category: "file".into(),
                            target: Some(to_posix_string(&target)),
                            status: ComplianceStatus::Warning,
                            detail: Some(format!(
                                "permissions {:#o}, expected {:#o}{}",
                                mode, desired_mode, suffix
                            )),
                            ..Default::default()
                        });
                    }
                    None => {
                        // Windows or metadata unavailable — compliant by default
                        checks.push(ComplianceCheck {
                            category: "file".into(),
                            target: Some(to_posix_string(&target)),
                            status: ComplianceStatus::Compliant,
                            detail: Some(format!(
                                "permissions not applicable on this platform{}",
                                suffix
                            )),
                            ..Default::default()
                        });
                    }
                }
            } else {
                // Malformed permission string
                checks.push(ComplianceCheck {
                    category: "file".into(),
                    target: Some(to_posix_string(&target)),
                    status: ComplianceStatus::Warning,
                    detail: Some(format!("invalid permission string: {}{}", perm_str, suffix)),
                    ..Default::default()
                });
            }
        } else if !content_checked {
            // No permissions declared and no content check ran (no file manager):
            // the "present" check is the existence signal. When a content check
            // ran it already proved presence, so this would double-count.
            checks.push(ComplianceCheck {
                category: "file".into(),
                target: Some(to_posix_string(&target)),
                status: ComplianceStatus::Compliant,
                detail: Some(format!("present{}", suffix)),
                ..Default::default()
            });
        }

        // Check encryption declaration (if encryption is specified, just verify it is declared)
        if let Some(ref enc) = file.encryption {
            checks.push(ComplianceCheck {
                category: "file-encryption".into(),
                target: Some(to_posix_string(&target)),
                status: ComplianceStatus::Compliant,
                detail: Some(format!("encryption: backend={}{}", enc.backend, suffix)),
                ..Default::default()
            });
        }
    }

    Ok(checks)
}

// ---------------------------------------------------------------------------
// Package checks
// ---------------------------------------------------------------------------

/// Check that the effective desired packages (profile AND modules) are installed
/// via their respective managers.
///
/// The desired set is derived from
/// [`crate::effective::effective_desired_packages`] and intersected with the
/// registry's available managers: a package whose manager is unavailable on this
/// host is skipped (consistent with the verify path), and a manager that cannot
/// be queried yields a single per-manager warning. Module packages now appear,
/// attributed to their module in the check detail.
///
/// An installed package's declared `minVersion` floor is judged by the same
/// engine every live surface reads
/// ([`package_version_floor`](crate::reconciler::package_version_floor)); only
/// the VOCABULARY is compliance's own — a missed floor is a violation naming
/// both operands, and a version nothing can compare is a warning rather than a
/// finding against the host.
pub fn collect_package_checks(
    profile: &MergedProfile,
    modules: &[ResolvedModule],
    registry: &ProviderRegistry,
    cx: &PackageContext<'_>,
) -> Result<Vec<ComplianceCheck>> {
    use std::collections::HashMap;

    let mut checks = Vec::new();

    // Group desired packages by manager, preserving origin for attribution.
    let mut by_manager: HashMap<String, Vec<(String, Origin, Option<String>)>> = HashMap::new();
    for ep in crate::effective::effective_desired_packages(
        profile,
        modules,
        Some(&registry.manager_map()),
    ) {
        by_manager
            .entry(ep.manager)
            .or_default()
            .push((ep.name, ep.origin, ep.min_version));
    }

    for pm in registry.available_package_managers() {
        let Some(desired) = by_manager.get(pm.name()) else {
            continue;
        };
        if desired.is_empty() {
            continue;
        }

        let installed = match cx.installed_for(pm) {
            Ok(set) => set,
            Err(e) => {
                // Cannot query this manager — report as warning
                checks.push(ComplianceCheck {
                    category: "package".into(),
                    manager: Some(pm.name().to_owned()),
                    status: ComplianceStatus::Warning,
                    detail: Some(format!("cannot query {}: {}", pm.name(), e)),
                    ..Default::default()
                });
                continue;
            }
        };

        for (pkg, origin, min_version) in desired {
            let suffix = origin_suffix(origin);
            // package_identity: match case-insensitive managers (choco/scoop/winget)
            // and name-remapping ones (go) like with like against installed_packages.
            if installed.contains(&pm.package_identity(pkg)) {
                let (status, detail) = match crate::reconciler::package_version_floor(
                    pm,
                    &installed,
                    pkg,
                    min_version.as_deref(),
                ) {
                    crate::reconciler::VersionFloor::Met => {
                        (ComplianceStatus::Compliant, format!("installed{}", suffix))
                    }
                    crate::reconciler::VersionFloor::Below { floor, installed } => (
                        ComplianceStatus::Violation,
                        format!("installed {installed}, below minVersion {floor}{suffix}"),
                    ),
                    crate::reconciler::VersionFloor::Unreadable { detail } => {
                        (ComplianceStatus::Warning, format!("{detail}{suffix}"))
                    }
                };
                checks.push(ComplianceCheck {
                    category: "package".into(),
                    name: Some(pkg.clone()),
                    manager: Some(pm.name().to_owned()),
                    status,
                    detail: Some(detail),
                    ..Default::default()
                });
            } else {
                checks.push(ComplianceCheck {
                    category: "package".into(),
                    name: Some(pkg.clone()),
                    manager: Some(pm.name().to_owned()),
                    status: ComplianceStatus::Violation,
                    detail: Some(format!("{}{}", crate::Absence::NotInstalled, suffix)),
                    ..Default::default()
                });
            }
        }
    }

    // A held manager is a declaration no desired-package set can carry: its
    // delivery IS the manager, so nothing installs it and no listing lists it.
    // Without a row of its own the control plane sees a module declaring
    // nothing at all. The name and the manager are the same word, which is the
    // fact the row reports. The map allocates a key per registered manager and
    // is read only here, so a profile declaring no held manager never builds it.
    let mgr_map = if modules.iter().any(|m| !m.held_managers.is_empty()) {
        registry.manager_map()
    } else {
        std::collections::HashMap::new()
    };
    for module in modules {
        for held in &module.held_managers {
            let suffix = origin_suffix(&Origin::Module(module.name.clone()));
            let (status, detail) = match &held.judgment {
                crate::modules::FloorJudgment::Met { version } => (
                    ComplianceStatus::Compliant,
                    format!("held at {version}{suffix}"),
                ),
                crate::modules::FloorJudgment::Short { .. } => (
                    ComplianceStatus::Violation,
                    format!(
                        "{}{suffix}",
                        held.clause(mgr_map.get(&held.package).copied())
                    ),
                ),
                crate::modules::FloorJudgment::Unproven { .. } => (
                    ComplianceStatus::Warning,
                    format!(
                        "{}{suffix}",
                        held.clause(mgr_map.get(&held.package).copied())
                    ),
                ),
            };
            checks.push(ComplianceCheck {
                category: "package".into(),
                name: Some(held.package.clone()),
                manager: Some(held.package.clone()),
                status,
                detail: Some(detail),
                ..Default::default()
            });
        }
    }

    Ok(checks)
}

// ---------------------------------------------------------------------------
// System checks
// ---------------------------------------------------------------------------

/// One configurator's answer for the effective system map.
///
/// The system diff is asked for TWICE in one `cfgd checkin` — once to fill the
/// compliance snapshot's system checks and once to build the drift report — and
/// each ask spawns whatever the configurator spawns. Collecting it once and
/// deriving both from the result is what keeps a checkin from diffing the whole
/// machine twice.
pub struct SystemDiff {
    /// The configurator's registered name, as `system_resource_key` composes it.
    pub configurator: String,
    pub outcome: SystemDiffOutcome,
    /// The declaring module of each drifted setting a module declares, keyed by
    /// [`SystemDrift::key`]. A setting absent here is the profile's.
    pub modules: std::collections::BTreeMap<String, String>,
}

/// What asking one configurator for its drift produced.
pub enum SystemDiffOutcome {
    /// The profile declares settings for a configurator the registry has none
    /// available for.
    Unavailable,
    /// The configurator answered; the vec is empty when nothing has drifted.
    Drifts(Vec<SystemDrift>),
    /// The configurator failed to answer, with its already-rendered reason.
    Failed(String),
}

/// Ask every configurator named by the effective desired state (profile system
/// settings deep-merged with every module's, so module system tweaks surface
/// exactly as they do on the write path) for its drift, ONCE.
pub fn collect_system_diffs(
    profile: &MergedProfile,
    modules: &[ResolvedModule],
    registry: &ProviderRegistry,
) -> Vec<SystemDiff> {
    let available = registry.available_system_configurators();
    let (system, claims) = crate::effective::effective_system_map(profile, modules);

    system
        .iter()
        .map(|(key, desired)| {
            let outcome = match available.iter().find(|c| c.name() == key) {
                None => SystemDiffOutcome::Unavailable,
                Some(configurator) => match configurator.shown_diff(desired) {
                    Ok(drifts) => SystemDiffOutcome::Drifts(drifts),
                    Err(e) => SystemDiffOutcome::Failed(crate::display_urls_in(&e.to_string())),
                },
            };
            let modules = match &outcome {
                SystemDiffOutcome::Drifts(drifts) => drifts
                    .iter()
                    .filter_map(|drift| {
                        let id = crate::reconciler::system_resource_key(key, &drift.key);
                        let module = claims.system_owner(&id)?.module.clone()?;
                        Some((drift.key.clone(), module))
                    })
                    .collect(),
                _ => Default::default(),
            };
            SystemDiff {
                configurator: key.clone(),
                outcome,
                modules,
            }
        })
        .collect()
}

/// What every available manager reports installed for the packages this
/// machine DECLARES, keyed by [`crate::state::package_resource_id`]
/// (`<manager>/<package>`), or `None` when the map was not observed whole.
///
/// The device half of `MachineConfig.status.packageVersions`, which a
/// `ConfigPolicy` reads to judge a version pin. The declared set alone, never a
/// full listing: a machine's whole `brew list` is thousands of rows nothing in
/// the cluster asked about, and etcd holds the answer. A manager that states no
/// version for a package ([`crate::providers::UNKNOWN_PACKAGE_VERSION`])
/// contributes no entry rather than a placeholder a policy would compare
/// against.
///
/// A manager holding at least one declared package that could not be queried
/// withholds the WHOLE map. The gateway applies what it is sent as an
/// observation of everything this machine declares, retiring every key the
/// body leaves out, so a map missing one locked package database would flip
/// that manager's every version pin to non-compliant. `None` is sent as no
/// `packageVersions` key at all, which leaves the versions the cluster already
/// holds where they are. A manager holding no declared package is never
/// consulted and so can never withhold the map.
pub fn declared_package_versions(
    profile: &MergedProfile,
    modules: &[ResolvedModule],
    registry: &ProviderRegistry,
    cx: &PackageContext<'_>,
) -> Option<std::collections::BTreeMap<String, String>> {
    use std::collections::{BTreeMap, HashMap};

    let mut by_manager: HashMap<String, Vec<String>> = HashMap::new();
    for ep in crate::effective::effective_desired_packages(
        profile,
        modules,
        Some(&registry.manager_map()),
    ) {
        by_manager.entry(ep.manager).or_default().push(ep.name);
    }

    let mut reported = BTreeMap::new();
    for pm in registry.available_package_managers() {
        let Some(declared) = by_manager.get(pm.name()) else {
            continue;
        };
        let installed = match cx.installed_for(pm) {
            Ok(set) => set,
            Err(e) => {
                tracing::warn!(
                    manager = pm.name(),
                    error = %e,
                    "{} could not be queried, withholding packageVersions from the check-in",
                    pm.name()
                );
                return None;
            }
        };
        for package in declared {
            let Some(entry) = installed.entry_for(pm, package) else {
                continue;
            };
            let version = entry.version.trim();
            if version.is_empty() || version == crate::providers::UNKNOWN_PACKAGE_VERSION {
                continue;
            }
            reported.insert(
                crate::state::package_resource_id(pm.name(), package),
                version.to_string(),
            );
        }
    }
    // A held manager answers for itself: no listing carries the copy its own
    // installer delivered, so the version comes from the judgment the
    // resolution already made. An unproven floor contributes no key, for the
    // same reason a manager stating no version for a package contributes none:
    // a placeholder is a version a policy would compare against.
    for module in modules {
        for held in &module.held_managers {
            let version = match &held.judgment {
                crate::modules::FloorJudgment::Met { version }
                | crate::modules::FloorJudgment::Short { version } => version,
                crate::modules::FloorJudgment::Unproven { .. } => continue,
            };
            reported.insert(
                crate::state::package_resource_id(&held.package, &held.package),
                version.clone(),
            );
        }
    }
    Some(reported)
}

/// Every drift the collected answers carry, each paired with the configurator
/// that reported it, in the order they were collected.
///
/// The pairing is what makes the walk's output identifiable. A
/// [`SystemDrift::key`] names a setting only WITHIN its own configurator, so
/// two configurators declaring the same key (a shared `default.exists`) answer
/// with two indistinguishable drifts. Flattening the configurator away here
/// once left the device gateway holding one row where the machine had two, and
/// the DriftAlert CRD merges `driftDetails` by `field` — so the collision was
/// silent and lossy. Every consumer composes the qualified identity from the
/// pair through [`crate::reconciler::system_resource_key`].
pub fn system_drifts(diffs: &[SystemDiff]) -> Vec<(&str, &SystemDrift)> {
    diffs
        .iter()
        .filter_map(|d| match &d.outcome {
            SystemDiffOutcome::Drifts(drifts) => {
                Some(drifts.iter().map(|drift| (d.configurator.as_str(), drift)))
            }
            _ => None,
        })
        .flatten()
        .collect()
}

/// Render collected answers as compliance checks.
pub fn system_checks_from_diffs(diffs: &[SystemDiff]) -> Vec<ComplianceCheck> {
    let mut checks = Vec::new();

    for diff in diffs {
        let key = &diff.configurator;
        match &diff.outcome {
            SystemDiffOutcome::Unavailable => checks.push(ComplianceCheck {
                category: "system".into(),
                key: Some(key.clone()),
                status: ComplianceStatus::Warning,
                detail: Some(format!("no configurator available for '{}'", key)),
                ..Default::default()
            }),
            SystemDiffOutcome::Drifts(drifts) if drifts.is_empty() => {
                checks.push(ComplianceCheck {
                    category: "system".into(),
                    key: Some(key.clone()),
                    status: ComplianceStatus::Compliant,
                    detail: Some("no drift".into()),
                    ..Default::default()
                })
            }
            SystemDiffOutcome::Drifts(drifts) => {
                for drift in drifts {
                    let suffix = diff
                        .modules
                        .get(&drift.key)
                        .map(|module| origin_suffix(&Origin::Module(module.clone())))
                        .unwrap_or_default();
                    checks.push(ComplianceCheck {
                        category: "system".into(),
                        key: Some(crate::reconciler::system_resource_key(key, &drift.key)),
                        status: ComplianceStatus::Violation,
                        detail: Some(format!(
                            "expected {}, actual {}{}",
                            drift.expected, drift.actual, suffix
                        )),
                        value: Some(drift.actual.clone()),
                        ..Default::default()
                    });
                }
            }
            SystemDiffOutcome::Failed(reason) => checks.push(ComplianceCheck {
                category: "system".into(),
                key: Some(key.clone()),
                status: ComplianceStatus::Warning,
                detail: Some(format!("diff failed: {}", reason)),
                ..Default::default()
            }),
        }
    }

    checks
}

/// Check system configurator state for drift, collecting the answers first.
pub fn collect_system_checks(
    profile: &MergedProfile,
    modules: &[ResolvedModule],
    registry: &ProviderRegistry,
) -> Result<Vec<ComplianceCheck>> {
    Ok(system_checks_from_diffs(&collect_system_diffs(
        profile, modules, registry,
    )))
}

// ---------------------------------------------------------------------------
// Secret checks
// ---------------------------------------------------------------------------

/// Check secrets: for secrets with file targets, verify the target file exists
/// and check its permissions. NEVER reads or logs secret values.
pub fn collect_secret_checks(profile: &MergedProfile) -> Result<Vec<ComplianceCheck>> {
    let mut checks = Vec::new();

    for secret in &profile.secrets {
        let Some(ref target_path) = secret.target else {
            // Env-only secret — no file to check
            continue;
        };

        let target = crate::expand_tilde(target_path, crate::SECRET_TARGET_ROLE)?;
        if target.exists() {
            checks.push(ComplianceCheck {
                category: "secret".into(),
                target: Some(to_posix_string(&target)),
                status: ComplianceStatus::Compliant,
                detail: Some("target file present".into()),
                ..Default::default()
            });
        } else {
            checks.push(ComplianceCheck {
                category: "secret".into(),
                target: Some(to_posix_string(&target)),
                status: ComplianceStatus::Violation,
                detail: Some(format!("target file {}", crate::Absence::Missing)),
                ..Default::default()
            });
        }
    }

    Ok(checks)
}

// ---------------------------------------------------------------------------
// Watch path checks
// ---------------------------------------------------------------------------

/// Stat a watch path and report basic info.
fn collect_watch_path_checks(path_str: &str) -> Result<Vec<ComplianceCheck>> {
    let path = crate::expand_tilde(Path::new(path_str), "watch path")?;
    Ok(watch_path_checks(&path))
}

fn watch_path_checks(path: &Path) -> Vec<ComplianceCheck> {
    if !path.exists() {
        return vec![ComplianceCheck {
            category: "watchPath".into(),
            path: Some(to_posix_string(path)),
            status: ComplianceStatus::Warning,
            detail: Some("path does not exist".into()),
            ..Default::default()
        }];
    }

    let meta = match path.metadata() {
        Ok(m) => m,
        Err(e) => {
            return vec![ComplianceCheck {
                category: "watchPath".into(),
                path: Some(to_posix_string(path)),
                status: ComplianceStatus::Warning,
                detail: Some(format!("cannot stat: {}", e)),
                ..Default::default()
            }];
        }
    };

    let perms = crate::file_permissions_mode(&meta);
    let kind = if meta.is_dir() {
        "directory"
    } else if meta.is_file() {
        "file"
    } else {
        "other"
    };

    let detail = match perms {
        Some(mode) => format!("{}, permissions {:#o}", kind, mode),
        None => kind.to_string(),
    };

    vec![ComplianceCheck {
        category: "watchPath".into(),
        path: Some(to_posix_string(path)),
        status: ComplianceStatus::Compliant,
        detail: Some(detail),
        ..Default::default()
    }]
}

// ---------------------------------------------------------------------------
// Watch package manager checks
// ---------------------------------------------------------------------------

/// Enumerate all installed packages from a named package manager.
/// Each installed package is reported as a `watchPackage` category check,
/// providing a full inventory of what is installed (not just managed packages).
fn collect_watched_package_manager_checks(
    manager_name: &str,
    registry: &ProviderRegistry,
    cx: &PackageContext<'_>,
) -> Result<Vec<ComplianceCheck>> {
    let pm = registry
        .available_package_managers()
        .into_iter()
        .find(|pm| pm.name() == manager_name);

    let Some(pm) = pm else {
        return Ok(vec![ComplianceCheck {
            category: "watchPackage".into(),
            manager: Some(manager_name.to_owned()),
            status: ComplianceStatus::Warning,
            detail: Some(format!("package manager '{}' not available", manager_name)),
            ..Default::default()
        }]);
    };

    // The same context the declared-package checks above read, so a snapshot
    // that both watches a manager and declares packages under it enumerates it
    // once rather than once per section.
    let installed = match cx.installed_for(pm) {
        Ok(set) => set,
        Err(e) => {
            return Ok(vec![ComplianceCheck {
                category: "watchPackage".into(),
                manager: Some(manager_name.to_owned()),
                status: ComplianceStatus::Warning,
                detail: Some(format!("cannot query {}: {}", manager_name, e)),
                ..Default::default()
            }]);
        }
    };

    let mut checks: Vec<ComplianceCheck> = installed
        .identities()
        .map(|pkg| ComplianceCheck {
            category: "watchPackage".into(),
            name: Some(pkg.to_owned()),
            manager: Some(manager_name.to_owned()),
            status: ComplianceStatus::Compliant,
            detail: Some("installed".into()),
            ..Default::default()
        })
        .collect();

    // Sort for deterministic output
    checks.sort_by(|a, b| a.name.cmp(&b.name));

    Ok(checks)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
