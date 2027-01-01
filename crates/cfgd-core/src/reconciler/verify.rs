use serde::Serialize;

use crate::config::{EnvScope, ResolvedProfile};
use crate::errors::Result;
use crate::modules::ResolvedModule;
use crate::providers::ProviderRegistry;
use crate::state::StateStore;
use crate::to_posix_string;

use super::env_engine::{
    EnvContent, EnvHostProbe, EnvOrigins, EnvPlatform, EnvTarget, ManagerPathDir, env_targets,
};

/// Verify all managed resources match their desired state.
///
/// Pure compute over the machine: nothing here writes `drift_events`. The
/// caller decides which results become recorded rows — a FULL-machine check
/// records every finding, a `--module` one only the rows in its own scope —
/// and a recorder buried in here forced every scope to record machine-wide
/// (`cli::live_drift`'s module doc states the contract).
///
/// `cx` is the caller's package context rather than one built here, so the
/// manager half of `cfgd verify` — planned separately, in the CLI — reads the
/// same enumeration this function does instead of walking every manager a
/// second time.
///
/// `machine_surfaces` gates the system and env halves, which compare
/// MACHINE-wide surfaces (the live configurator state, the deployed env
/// files) against the composed desired state. A module-scoped caller passes
/// `false`: its composition holds module-only config, and diffing that
/// against a machine-wide surface produces a claim about the machine no
/// single module can vouch for — the same scope rule the CLI's recording
/// seam applies to what it stores.
pub fn verify(
    resolved: &ResolvedProfile,
    registry: &ProviderRegistry,
    state: &StateStore,
    modules: &[ResolvedModule],
    cx: &crate::providers::PackageContext<'_>,
    machine_surfaces: bool,
) -> Result<VerifyReport> {
    // Verify packages — profile and module packages share one effective desired
    // set so a `(manager, name)` declared in both is checked once, and the
    // module-vs-profile attribution drives the result shape.
    let available_managers = registry.available_package_managers();
    let effective = crate::effective::effective_desired_packages(
        &resolved.merged,
        modules,
        Some(&registry.manager_map()),
    );
    // The declared-floor pass runs FIRST, so the presence loop can leave the
    // packages it already has a verdict about alone: both passes mint the one
    // `<manager>:<name>` id, and a second row under it would answer the same
    // key twice — `installed` beside `want: 2, have: 1.0.0`.
    let (mut results, mut check_errors) = package_version_drift(&effective, registry, cx)?;
    let (held_results, held_errors) = held_manager_version_drift(modules, registry, &results);
    results.extend(held_results);
    check_errors.extend(held_errors);
    // Only the ids the floor pass gave a VERDICT for. A package whose floor
    // could not be read has no verdict, so its presence — which this run did
    // answer — stands beside the error row rather than disappearing from the
    // ledger with it.
    let versioned: std::collections::HashSet<String> =
        results.iter().map(|r| r.resource_id.clone()).collect();
    for ep in &effective {
        // A `prefer: [script]` package has no queryable installed-state: a custom
        // install script can put anything anywhere, so there is no
        // installed_packages() set to diff it against. It is therefore invisible
        // to drift detection by design. Idempotency for these installs is the
        // script's responsibility, expressed via the package entry's
        // creates/onlyIf/unless guards (honored on the apply path in
        // reconciler::modules) — not something verify can re-derive here.
        if ep.manager == crate::SCRIPT_SENTINEL {
            continue;
        }

        // A manager that isn't available on this host cannot install or report
        // its packages, so a "missing" verdict here would be a false alarm. Skip
        // such packages for BOTH origins (profile packages were already skipped
        // by iterating only available managers; module packages used to be
        // reported missing — this makes the two consistent).
        let Some(mgr) = available_managers.iter().find(|m| m.name() == ep.manager) else {
            continue;
        };

        // Compare through package_identity so case-insensitive managers (choco/scoop/
        // winget: `wget` vs installed `Wget`) and name-remapping managers (go: module
        // path vs binary) match like with like. Read before the claimed-key
        // skip below because the listing is the context's memo: the floor pass
        // above already asked this manager, so the question costs nothing here.
        let Some(listing) = listing_or_check_error(*mgr, cx, &mut check_errors) else {
            continue;
        };
        let ok = listing.contains(&mgr.package_identity(&ep.name));

        // ONE identity per (manager, package), whichever origin declared it —
        // the same key every CLI live check mints, which is also why the floor
        // pass's rows are claimed here rather than answered twice. A
        // module-qualified key here made `verify` and `diff`/`status --scan`
        // record two rows for one missing package — and resolve each other's
        // as healed. The module attribution stays an ORIGIN fact
        // (`ep.origin`), not part of the row's identity.
        let resource_id = super::package_entry_drift_id(&ep.manager, &ep.name, Some(*mgr));
        if versioned.contains(&resource_id) {
            continue;
        }

        results.push(VerifyResult {
            resource_type: "package".to_string(),
            resource_id,
            matches: ok,
            expected: crate::PACKAGE_WANT_INSTALLED.to_string(),
            actual: if ok {
                crate::PACKAGE_WANT_INSTALLED.to_string()
            } else {
                // The stored literal for a missing package is the ONE
                // `Absence::NotInstalled` spelling every producer of this
                // row shape writes (`cli::live_drift` mints the same), so a
                // reader folding recorded operands never meets two words for
                // one fact.
                crate::Absence::NotInstalled.as_str().to_string()
            },
            unmanaged: false,
        });
    }

    if !machine_surfaces {
        return Ok(VerifyReport {
            results,
            check_errors,
        });
    }

    // Verify system configurators against the effective (profile ⊕ modules)
    // system map so module system config is verified too. A configurator
    // whose own probe fails becomes DATA, not an abort: the remaining folds,
    // the recording and the scan stamp all still happen at the caller, and
    // the errored configurator contributes no system row — so its recorded
    // rows stand rather than being healed by a check that never ran.
    let (system, _) = crate::effective::effective_system_map(&resolved.merged, modules);
    for sc in registry.available_system_configurators() {
        if let Some(desired) = system.get(sc.name()) {
            let drifts = match sc.shown_diff(desired) {
                Ok(drifts) => drifts,
                Err(e) => {
                    check_errors.push(SystemCheckError {
                        key: sc.name().to_string(),
                        error: crate::output::collapse_to_subject_line(e),
                    });
                    continue;
                }
            };
            if drifts.is_empty() {
                results.push(VerifyResult {
                    resource_type: "system".to_string(),
                    resource_id: sc.name().to_string(),
                    matches: true,
                    expected: "configured".to_string(),
                    actual: "configured".to_string(),
                    unmanaged: false,
                });
            } else {
                for drift in &drifts {
                    results.push(VerifyResult {
                        resource_type: "system".to_string(),
                        resource_id: super::system_resource_key(sc.name(), &drift.key),
                        matches: false,
                        expected: drift.expected.clone(),
                        actual: drift.actual.clone(),
                        unmanaged: false,
                    });
                }
            }
        }
    }

    // Managed-file verification is content-aware and lives in the binary crate
    // (`cli::live_drift`), which can reach `CfgdFileManager` to compare rendered
    // source bytes against the on-disk target. This reconciler cannot — the file
    // manager is across the crate boundary — so file results are folded in by the
    // caller rather than computed here as a presence-only check.

    // Verify env: re-derive the same targets the planner wrote and check each.
    let path_dirs = super::env::recorded_manager_path_dirs(state, &resolved.merged, modules);
    results.extend(env_verify_results(
        &LayeredEnv::of(resolved, modules),
        resolved.merged.env_scope,
        &path_dirs,
    )?);

    Ok(VerifyReport {
        results,
        check_errors,
    })
}

/// What a verify pass computed: one verdict per resource, plus the checks
/// that could not run. A check error travels as data rather than aborting,
/// so the caller still renders every other finding, records what WAS
/// checked, and escalates its exit to `Error` — the same first-class shape
/// `cli::live_drift`'s engine reports for `diff` and `status --scan`.
pub struct VerifyReport {
    pub results: Vec<VerifyResult>,
    pub check_errors: Vec<SystemCheckError>,
}

/// A configurator whose drift check itself failed — the machine's state for
/// that key is unknown, which no drifted/clean verdict may stand in for.
/// Serialized under `systemErrors` by every surface's `-o json` payload
/// (`diff`, `status`, `verify`), so an empty drift list beside a non-empty
/// `systemErrors` reads as "unknown", never "clean".
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemCheckError {
    pub key: String,
    pub error: String,
}

impl SystemCheckError {
    /// The key as a rendered row subject: the home directory folded to `~/`,
    /// because a key naming an env target or a managed file carries an absolute
    /// path the surrounding rows all show folded. `key` itself stays the stored
    /// spelling every payload serializes.
    #[must_use]
    pub fn subject(&self) -> String {
        crate::fold_home_in_text(&self.key)
    }
}

/// One manager's installed listing, or ONE erroring check standing for the
/// whole manager.
///
/// A manager whose enumeration failed knows nothing about any package declared
/// under it, so neither a presence verdict nor a floor verdict could be
/// anything but invented: the failure IS the check's answer, and it travels as
/// data the way a configurator's failed probe does. The key is the manager
/// name, because the manager is what could not be read; every package under it
/// contributes neither a finding nor a pass, so a recorded row for one of them
/// stands rather than being healed by a check that never ran.
///
/// The `check_errors` list both package passes thread is also the memo: a
/// manager already reported is not asked again, which matters because
/// [`crate::providers::PackageContext::installed_for`] memoizes successes only
/// and would otherwise re-shell once per package the manager declares.
fn listing_or_check_error(
    mgr: &dyn crate::providers::PackageManager,
    cx: &crate::providers::PackageContext<'_>,
    check_errors: &mut Vec<SystemCheckError>,
) -> Option<std::sync::Arc<crate::providers::InstalledPackages>> {
    if check_errors.iter().any(|ce| ce.key == mgr.name()) {
        return None;
    }
    match cx.installed_for(mgr) {
        Ok(listing) => Some(listing),
        Err(e) => {
            check_errors.push(SystemCheckError {
                key: mgr.name().to_string(),
                error: crate::output::collapse_to_subject_line(e),
            });
            None
        }
    }
}

/// Where a declared package's installed copy stands against the `minVersion`
/// floor its declaration pins.
///
/// PRESENCE is a different question, answered by the pass this one runs
/// beside: a package the manager does not report installed never reaches here,
/// and an entry that pins nothing is [`Met`](Self::Met) without a comparison
/// being attempted at all — a declaration that named no floor cannot be below
/// one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionFloor {
    /// No floor declared, or the installed copy clears it.
    Met,
    /// Installed below the declared floor. The two strings are the operands a
    /// drift row STORES: the floor exactly as the declaration spells it, and
    /// the version the manager reported — comparable to EACH OTHER under that
    /// manager's own grammar, which is often one the shared parser cannot read
    /// (`0.10.2_1`, `2:8.2.3995-1ubuntu2`). A terse report therefore reads the
    /// pair as `version mismatch` off the row's non-presence `expected` word,
    /// never by re-parsing either operand.
    Below { floor: String, installed: String },
    /// Installed, and the manager stated no version at all
    /// ([`UNKNOWN_PACKAGE_VERSION`](crate::providers::UNKNOWN_PACKAGE_VERSION),
    /// or nothing). The floor is neither met nor missed, and no verdict may
    /// stand in for that: the caller reports an erroring check and no row.
    Unreadable { detail: String },
}

/// One declared package's verdict against its declared `minVersion` floor.
///
/// The COMPARATOR is the manager's own (`version_meets_minimum`), because a
/// version scheme is the manager's: FreeBSD's `pkg` compares `8.5.0_2` through
/// `pkg version -t` where everyone else falls to loose semver. This function
/// only decides WHICH question the manager is asked, and reads the one answer
/// no comparator can give — a listing that states no version at all, which is
/// a check that could not run rather than a floor that was missed.
///
/// The listing scan is behind the `min_version` guard, so an unpinned package
/// — very nearly all of them — costs nothing beyond the `Option` test.
///
/// The spawn-failure arm is reachable from no registered manager today
/// (`pkg`, the one shelling comparator, lists no versions), so it is pinned
/// through the engine with a stub.
#[must_use]
pub fn package_version_floor(
    mgr: &dyn crate::providers::PackageManager,
    installed: &crate::providers::InstalledPackages,
    package: &str,
    min_version: Option<&str>,
) -> VersionFloor {
    let Some(floor) = min_version else {
        return VersionFloor::Met;
    };
    if !mgr.floor_comparable(floor) {
        // The DECLARATION is unreadable, which the listing cannot rescue: the
        // comparator's `false` would be an artifact of parsing the floor, not
        // a verdict about the machine.
        return VersionFloor::Unreadable {
            detail: format!(
                "the declared minVersion {floor} for {package} is not a version \
                 {} can compare against",
                mgr.name()
            ),
        };
    }
    let Some(entry) = installed.entry_for(mgr, package) else {
        // Not in the listing: the presence pass owns this package's verdict,
        // and a floor cannot be judged against a copy that is not there.
        return VersionFloor::Met;
    };
    let reported = entry.version.trim();
    if reported.is_empty() || reported == crate::providers::UNKNOWN_PACKAGE_VERSION {
        return VersionFloor::Unreadable {
            detail: format!(
                "{} reports no version for {package}, so the declared minVersion {floor} \
                 can be neither met nor missed",
                mgr.name()
            ),
        };
    }
    if !mgr.version_comparable(reported) {
        // The manager stated something its own comparator cannot judge, so its
        // `false` would be an artifact of the parse rather than a verdict —
        // and `Below`'s operands promise two comparable versions.
        return VersionFloor::Unreadable {
            detail: format!(
                "{} reports {package} at {reported}, which is not a version the declared \
                 minVersion {floor} can be compared against",
                mgr.name()
            ),
        };
    }
    match mgr.version_meets_minimum_checked(reported, floor) {
        Ok(true) => VersionFloor::Met,
        Ok(false) => {
            if mgr.upgrade_verb().is_none() {
                // A `Below` verdict promises a plan can raise this package. A
                // manager with no upgrade verb can never raise an already-held
                // copy, so reporting `Below` here would be drift no apply could
                // ever heal — the same class `Unreadable` exists to catch.
                VersionFloor::Unreadable {
                    detail: format!(
                        "cannot raise {package} to {floor}: {} has no upgrade verb",
                        mgr.name()
                    ),
                }
            } else {
                VersionFloor::Below {
                    floor: floor.to_string(),
                    installed: reported.to_string(),
                }
            }
        }
        Err(detail) => VersionFloor::Unreadable {
            detail: format!(
                "{} could not compare {package} {reported} against minVersion {floor}: {detail}",
                mgr.name()
            ),
        },
    }
}

/// The live `minVersion` pass over an effective desired package set: one drift
/// row per package the machine holds BELOW its declared floor, and one erroring
/// check per pinned package whose manager states no version.
///
/// The ONE version check, read by [`verify`]'s package half and by the CLI's
/// full-machine live scan (`cli::live_drift`), so `verify`, `diff` and `status
/// --scan` cannot disagree about whether an out-of-date package is drift. It
/// runs BESIDE a presence pass rather than inside one, because the two surfaces
/// answer presence differently (`verify` diffs the desired set, the CLI scan
/// prices a package plan) while the floor question is identical — and a row it
/// mints carries the SAME `<manager>:<name>` id the presence row carries, the
/// version fact living in the operands, or the recorded row could never be
/// resolved by the scan that finds the machine converged.
///
/// A manager that is not available on this host is skipped exactly as the
/// presence checks skip it: it can report neither presence nor version, and a
/// verdict either way would be a false alarm. `script` packages have no
/// queryable installed state at all.
pub fn package_version_drift(
    effective: &[crate::effective::EffectivePackage],
    registry: &ProviderRegistry,
    cx: &crate::providers::PackageContext<'_>,
) -> Result<(Vec<VerifyResult>, Vec<SystemCheckError>)> {
    let mut results = Vec::new();
    let mut check_errors = Vec::new();
    let available = registry.available_package_managers();
    for ep in effective.iter().filter(|ep| ep.min_version.is_some()) {
        if ep.manager == crate::SCRIPT_SENTINEL {
            continue;
        }
        let Some(mgr) = available.iter().find(|m| m.name() == ep.manager) else {
            continue;
        };
        let Some(installed) = listing_or_check_error(*mgr, cx, &mut check_errors) else {
            continue;
        };
        match package_version_floor(*mgr, &installed, &ep.name, ep.min_version.as_deref()) {
            VersionFloor::Met => {}
            VersionFloor::Unreadable { detail } => check_errors.push(SystemCheckError {
                key: super::package_entry_drift_id(&ep.manager, &ep.name, Some(*mgr)),
                error: detail,
            }),
            VersionFloor::Below { floor, installed } => results.push(VerifyResult {
                resource_type: "package".to_string(),
                resource_id: super::package_entry_drift_id(&ep.manager, &ep.name, Some(*mgr)),
                matches: false,
                expected: floor,
                actual: installed,
                unmanaged: false,
            }),
        }
    }
    Ok((results, check_errors))
}

/// The declared-floor pass over the managers a host already HOLDS — the answer
/// [`crate::modules::PackageResolution::HeldByManager`] resolved a declared
/// package to.
///
/// [`package_version_drift`] asks a manager's LISTING, which knows nothing
/// about a manager delivered by its own installer (a rustup cargo appears in
/// no apt listing), so a held entry checked that way is checked by nobody. The
/// binary's own `tool_version()` is the fact that answers it: a toolchain
/// downgraded below the declared floor is reported as drift, and a healthy one
/// is green.
///
/// Rows carry the same `<manager>:<name>` id every other package row carries,
/// so a converged scan heals one. One row per id, because two modules flooring
/// the same manager are one fact about the machine; the version is read once
/// per manager for the same reason, and the floor comes from
/// [`super::types::fold_held_floors`], the same fold the planner's node takes,
/// so the row this pass writes and the row a tick writes hold one number.
///
/// `claimed` is the rows [`package_version_drift`] already minted. A package
/// whose name equals its manager's (`npm install -g npm`, a `brew` formula of
/// brew) is one key two passes can both reach, and the store UPSERTs on it, so
/// one answer would silently overwrite the other. The listing's verdict wins:
/// it measured the copy the manager itself installed, which is the one an
/// apply can raise.
pub fn held_manager_version_drift(
    modules: &[ResolvedModule],
    registry: &ProviderRegistry,
    claimed: &[VerifyResult],
) -> (Vec<VerifyResult>, Vec<SystemCheckError>) {
    let mut results: Vec<VerifyResult> = Vec::new();
    let mut check_errors: Vec<SystemCheckError> = Vec::new();
    let available = registry.available_package_managers();
    // Every declarant of one manager folds to the number the planner's node
    // carries, before anything is judged: the two passes write one drift row
    // under one id, and the store keeps whichever answered last.
    let folded = super::types::fold_held_floors(
        modules.iter().flat_map(|m| m.held_managers.iter()),
        |name| available.iter().find(|m| m.name() == name).copied(),
    );
    let mut versions: std::collections::HashMap<&str, Option<String>> =
        std::collections::HashMap::new();
    let mut seen: std::collections::HashSet<String> = claimed
        .iter()
        .map(|r| r.resource_id.clone())
        .collect::<std::collections::HashSet<String>>();
    for held in modules.iter().flat_map(|m| m.held_managers.iter()) {
        // A manager that has since left the host can report neither version
        // nor package, exactly as the listing pass skips an absent manager.
        let Some(mgr) = available.iter().find(|m| m.name() == held.package) else {
            continue;
        };
        let version = versions
            .entry(mgr.name())
            .or_insert_with(|| mgr.tool_version())
            .clone();
        let floor = folded
            .get(&held.package)
            .map(|f| f.floor.as_str())
            .unwrap_or(held.floor.as_str());
        // Judged again, with nothing read off the node: an operator who changed
        // toolchains since the resolution changed the answer, and this pass
        // exists to see that. Judged against the FOLDED floor, so every
        // declarant of one manager reaches the same verdict and the dedup
        // below cannot pick a weaker one by walk order.
        let live = crate::modules::HeldManager {
            aliases: Vec::new(),
            floor: floor.to_string(),
            judgment: crate::modules::judge_declared_floor(
                *mgr,
                &held.package,
                floor,
                version.as_deref(),
            ),
            ..held.clone()
        };
        // The row the planner's node stands for, composed where both producers
        // reach it: the id is the one the presence pass mints for the same
        // manager, so a verdict that pass already reported keeps its own row
        // and this one adds none. `actual` is the one part left to this pass,
        // which measured a version the planned node cannot.
        let super::types::DriftRow {
            resource_type,
            resource_id,
            expected,
            ..
        } = super::types::held_floor_drift_row(&held.package, floor, Some(*mgr));
        if !seen.insert(resource_id.clone()) {
            continue;
        }
        match &live.judgment {
            crate::modules::FloorJudgment::Met { .. } => {}
            crate::modules::FloorJudgment::Short { version } => results.push(VerifyResult {
                resource_type,
                resource_id,
                matches: false,
                expected: expected.unwrap_or_else(|| floor.to_string()),
                actual: version.clone(),
                unmanaged: false,
            }),
            crate::modules::FloorJudgment::Unproven { .. } => check_errors.push(SystemCheckError {
                key: resource_id,
                error: live.clause(Some(*mgr)),
            }),
        }
    }
    (results, check_errors)
}

/// Result of verifying a single resource.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyResult {
    pub resource_type: String,
    pub resource_id: String,
    pub matches: bool,
    pub expected: String,
    pub actual: String,
    /// Whether a `file` result's target holds a file cfgd never wrote. Appended
    /// last and `false` for every other resource type, so an existing reader
    /// sees the payload it always saw with one field added at the end.
    pub unmanaged: bool,
}

/// Merge every module's `env`/`aliases` over the profile's, and record which
/// LAYER each merged entry came from — a profile in the inheritance chain, a
/// subscribed source, or a module.
///
/// The origins travel with the merge because they are decided BY it: a later
/// module overriding an earlier one owns the value that survives, and the same
/// last-writer rule has to answer "whose is this" or the comment beside a line
/// names a module whose value is not there. Both surfaces that derive env-file
/// content call this — the planner and `verify` — so the two cannot disagree
/// about a file's bytes and report the difference as permanent drift.
pub(super) fn merge_module_env_aliases(
    profile_env: &[crate::config::EnvVar],
    profile_aliases: &[crate::config::ShellAlias],
    layer_owners: &crate::config::EntryOwners,
    modules: &[ResolvedModule],
) -> (
    Vec<crate::config::EnvVar>,
    Vec<crate::config::ShellAlias>,
    EnvOrigins,
) {
    let mut merged = profile_env.to_vec();
    let mut merged_aliases = profile_aliases.to_vec();
    // Seeded from the layer merge that produced `profile_env`/`profile_aliases`,
    // so a profile-chain or source-delivered entry keeps the layer that
    // declared it; modules then claim over it, last writer winning exactly as
    // the value merge below does.
    let mut origins = EnvOrigins::from_owners(layer_owners);
    for module in modules {
        // A module's own entries were filtered when it resolved, so this fold
        // sees only what applies here; `PATH` concatenates onto the profile's
        // declaration rather than replacing it.
        crate::fold_env_layer(&mut merged, &module.env, crate::PATH_LIST_SEPARATOR);
        crate::merge_aliases(&mut merged_aliases, &module.aliases);
        origins.claim_module_entries(module);
    }
    (merged, merged_aliases, origins)
}

/// One layer's OWN declared contribution to the generated env surface, under
/// the owner token the block header names it by — outranked entries included,
/// because the file IS the inheritance debugger and the shell's own last-wins
/// is what resolves it.
///
/// Platform-filtered exactly as `merge_layers` filters before folding: an
/// entry this host is not part of the desired state of must not be printed
/// into a file the shell then actually runs.
#[derive(Debug, Clone)]
pub struct EnvLayer {
    /// The `kind:name` token the block header names this layer by
    /// (`profile:work`, `source:team`, `module:nvim`, `secrets`).
    pub owner: String,
    /// The merge priority this layer holds in the fold, which its block header
    /// states so a reader can see WHY the blocks stand in the order they do.
    /// `None` for a layer the fold ranks by position:
    /// a module (it folds on top of the whole layer merge) and the resolved
    /// secrets (they reach the file after every merge).
    pub priority: Option<u32>,
    /// The env vars this layer declares, less `PATH`.
    pub env: Vec<crate::config::EnvVar>,
    /// The aliases this layer declares.
    pub aliases: Vec<crate::config::ShellAlias>,
}

impl EnvLayer {
    /// One layer's declarations, platform-filtered exactly as `merge_layers`
    /// filters before folding.
    ///
    /// `PATH` is in no block: its declarations CONCATENATE, so it has as many
    /// authors as contributed to it and one composed line of its own. N
    /// verbatim `export PATH=` lines would each clobber the last.
    fn declared(
        owner: &str,
        priority: Option<u32>,
        env: &[crate::config::EnvVar],
        aliases: &[crate::config::ShellAlias],
    ) -> Self {
        let platform = crate::platform::Platform::current();
        Self {
            owner: owner.to_string(),
            priority,
            env: crate::platform::applicable_here(env, platform)
                .filter(|ev| ev.name != "PATH")
                .cloned()
                .collect(),
            aliases: crate::platform::applicable_here(aliases, platform)
                .cloned()
                .collect(),
        }
    }
}

/// One block per module, in resolution order. A module's entries were already
/// filtered when it resolved, so the filter above runs twice and states no
/// second policy.
fn module_layers(modules: &[ResolvedModule]) -> impl Iterator<Item = EnvLayer> + '_ {
    modules.iter().map(|module| {
        EnvLayer::declared(
            &crate::reconciler::Owner::module(&module.name).token(),
            // A module carries no priority: it folds on top of the whole layer
            // merge, whatever numbers those layers held.
            None,
            &module.env,
            &module.aliases,
        )
    })
}

/// One CONTIGUOUS run of one owner AT ONE RANK, joined into that run's own
/// block.
///
/// A source delivers several layers at the SAME priority — its recommended
/// tier, each opted-in profile and its standard profiles all take the
/// subscription's own number (`composition::layers`) — and they all spell
/// `source:<name>` (`ProfileLayer::owner_token`). A block is headed by an owner
/// and a rank, so those would read as one repeated section, and joining them
/// keeps every declaration in the order the layers were declared in.
///
/// A rank change ends the run even under one owner. A subscriber override
/// rides one step above the source's own items, and the header's number is
/// what tells the two apart: joining them would put a line declared at 600
/// under a header saying 601, and would drop the outranked line entirely
/// (a block holds one line per name). Those two tiers stand as two blocks,
/// exactly as the tiers of an owner whose layers straddle a local one already
/// do — whether some third owner's layer happens to sit between them is no
/// longer what decides whether an outranked line survives.
/// Which block an entry the merge settled but no layer declares is written to.
///
/// An owner holds one block per rank it declares at, so naming the owner does
/// not name a block. The entry belongs with the declarations it was resolved
/// against, which is the owner's highest-ranked block that declares anything:
/// the last position a shell folding the blocks in order reads before the next
/// owner's. Taking the owner's last block instead would print the entry under
/// a header stating a rank at which the owner declared nothing.
///
/// An owner whose blocks all declare nothing states no rank at all, so the last
/// of them is the only position left. An entry no claim answers for falls to
/// whichever block declares last, a block holding nothing rendering neither a
/// header nor a line and so being no position at all.
fn placement_slot(layers: &[EnvLayer], owner: Option<&str>) -> Option<usize> {
    let declares = |layer: &EnvLayer| !layer.env.is_empty() || !layer.aliases.is_empty();
    owner
        .and_then(|owner| {
            layers
                .iter()
                .rposition(|layer| layer.owner == owner && declares(layer))
                .or_else(|| layers.iter().rposition(|layer| layer.owner == owner))
        })
        .or_else(|| layers.iter().rposition(declares))
        .or_else(|| layers.len().checked_sub(1))
}

fn fold_layers_of_one_owner(layers: Vec<EnvLayer>) -> Vec<EnvLayer> {
    let mut folded: Vec<EnvLayer> = Vec::with_capacity(layers.len());
    for layer in layers {
        match folded
            .last_mut()
            .filter(|held| held.owner == layer.owner && held.priority == layer.priority)
        {
            Some(held) => {
                held.env.extend(layer.env);
                held.aliases.extend(layer.aliases);
            }
            None => folded.push(layer),
        }
    }
    folded
}

/// Every layer's own declared contribution, low precedence first, carried
/// beside the winner set the merge already produced.
///
/// The blocks read the merge's INPUTS — each `ProfileLayer`'s own `spec.env` /
/// `spec.aliases`, then each module's — and the winners stay the merge's own
/// answer, taken off `resolved.merged` through `merge_module_env_aliases`.
/// Neither half re-derives the other, so nothing here is a second
/// implementation of last-writer-wins; what could still drift is the two
/// halves disagreeing about the result, which is what
/// `the_layered_env_folds_back_to_the_merge` holds.
///
/// The claim map is consulted for ONE thing: an entry the merge holds that no
/// block declares, env var or alias alike. A resolved preference is folded in
/// after the layer loop and claimed by the last layer that ranked it, so it is
/// placed by its owner token and needs no header of its own — in that owner's
/// LAST block where the owner holds more than one, so that no layer declaring
/// the same name is rendered below it: the claim records the last layer that
/// ranked the entry, and no layer after it ranked it either. An entry no claim
/// answers for lands in the last block that DECLARES something, because the
/// generated file has to set every winner and a block holding nothing renders
/// no header and no line, so it is no position a shell folding the blocks in
/// order resolves at.
#[derive(Debug, Clone)]
pub struct LayeredEnv {
    /// One block per CONTIGUOUS RUN of one owner token AT ONE RANK, low
    /// precedence first, then one per module. A subscription delivering
    /// several layers spells one token for all of them
    /// (`ProfileLayer::owner_token`), so the ones it delivers at its own
    /// priority arrive as a single block holding their declarations in
    /// declaration order, while each of its other tiers — a subscriber
    /// override one step above, a required tier that outranks local — takes a
    /// block of its own headed by that tier's number. A block left holding
    /// neither an env var nor an alias is dropped, so no header stands with
    /// nothing under it.
    pub layers: Vec<EnvLayer>,
    /// The surviving env vars, as the merge decided them.
    pub merged: Vec<crate::config::EnvVar>,
    /// The surviving aliases, as the merge decided them.
    pub merged_aliases: Vec<crate::config::ShellAlias>,
    // `pub(super)`: `EnvOrigins` is `pub(super)` in `env_engine`,
    // and a `pub` field may not carry a type this crate's consumers cannot
    // name. Every reader of it is inside `reconciler`.
    pub(super) origins: EnvOrigins,
}

impl LayeredEnv {
    /// The layered view of a resolved profile plus its modules: one block per
    /// contiguous run of one owner token at one rank, in `resolved.layers`'
    /// own order, then one per module.
    ///
    /// Neighbouring layers sharing a token AND a priority are joined into that
    /// run's one block, an owner's other tiers each keep a block so precedence
    /// survives, and a block declaring nothing is dropped, so the result is
    /// neither `resolved.layers.len()` blocks nor one block per module.
    pub fn of(resolved: &ResolvedProfile, modules: &[ResolvedModule]) -> Self {
        let mut declared: Vec<EnvLayer> = resolved
            .layers
            .iter()
            .map(|layer| {
                EnvLayer::declared(
                    &layer.owner_token(),
                    Some(layer.priority),
                    &layer.spec.env,
                    &layer.spec.aliases,
                )
            })
            .collect();
        declared.extend(module_layers(modules));
        Self::assemble(
            declared,
            merge_module_env_aliases(
                &resolved.merged.env,
                &resolved.merged.aliases,
                &resolved.merged.entry_owners,
                modules,
            ),
        )
    }

    /// The view of `held`, what an env file holds, with the blocks of `modules`
    /// written from what they declare now: each where the file has it, a new one last.
    ///
    /// A `PATH` line names its owners and not which of them put a directory there, so
    /// a module only ever adds to it.
    pub(super) fn onto_held(held: super::env_files::HeldEnv, modules: &[ResolvedModule]) -> Self {
        let mut layers = held.layers;
        for own in module_layers(modules) {
            match layers.iter_mut().find(|layer| layer.owner == own.owner) {
                Some(layer) => *layer = own,
                None => layers.push(own),
            }
        }
        let (mut env, mut aliases) = (Vec::new(), Vec::new());
        let mut owners = crate::config::EntryOwners::default();
        if let Some((value, named)) = held.path {
            env.push(crate::config::EnvVar {
                name: "PATH".to_string(),
                value,
                platforms: Vec::new(),
            });
            for owner in named.split_whitespace() {
                owners.claim_env_names(owner, ["PATH"]);
            }
        }
        for layer in &layers {
            crate::fold_env_layer(&mut env, &layer.env, crate::PATH_LIST_SEPARATOR);
            crate::merge_aliases(&mut aliases, &layer.aliases);
            owners.claim(&layer.owner, &layer.env, &layer.aliases);
        }
        let entries = |env: &[crate::config::EnvVar]| -> std::collections::BTreeSet<String> {
            let path = env.iter().filter(|ev| ev.name == "PATH");
            path.flat_map(|ev| ev.value.split(crate::PATH_LIST_SEPARATOR))
                .map(|entry| crate::normalize_path_entry(entry, None))
                .collect()
        };
        for module in modules {
            let path: Vec<_> = (module.env.iter())
                .filter(|ev| ev.name == "PATH")
                .cloned()
                .collect();
            let mut added = env.clone();
            crate::fold_env_layer(&mut added, &path, crate::PATH_LIST_SEPARATOR);
            // Folding a directory in again would move it to the front.
            if entries(&added) != entries(&env) {
                env = added;
                let owner = crate::reconciler::Owner::module(&module.name).token();
                owners.claim_env_names(&owner, ["PATH"]);
            }
        }
        Self::assemble(layers, (env, aliases, EnvOrigins::from_owners(&owners)))
    }

    /// The same view for a caller holding one layer's declarations and no
    /// [`ResolvedProfile`]: `owner` is that layer's `kind:name` token, taken as
    /// spelled (never rebuilt from a profile name), `env`/`aliases` are
    /// what it declares, and the modules follow it.
    pub fn from_parts(
        owner: &str,
        env: &[crate::config::EnvVar],
        aliases: &[crate::config::ShellAlias],
        modules: &[ResolvedModule],
    ) -> Self {
        let mut layer_owners = crate::config::EntryOwners::default();
        layer_owners.claim(owner, env, aliases);
        let mut declared = vec![EnvLayer::declared(
            owner,
            Some(crate::config::LOCAL_LAYER_PRIORITY),
            env,
            aliases,
        )];
        declared.extend(module_layers(modules));
        Self::assemble(
            declared,
            merge_module_env_aliases(env, aliases, &layer_owners, modules),
        )
    }

    /// The blocks and the merge, joined. The ONE thing the claim map answers:
    /// an entry the merge holds that no block declares belongs in the block of
    /// the layer that claimed it — a resolved preference is folded in after the
    /// layer loop and claimed by the last layer that ranked it, so it lands
    /// there and needs no header of its own, and an entry no claim answers for
    /// lands in the last block that DECLARES something. Env vars and aliases
    /// are placed the same way, each over its own half of the claim map. A
    /// block left with nothing is dropped.
    fn assemble(
        layers: Vec<EnvLayer>,
        merged: (
            Vec<crate::config::EnvVar>,
            Vec<crate::config::ShellAlias>,
            EnvOrigins,
        ),
    ) -> Self {
        let (merged, merged_aliases, origins) = merged;
        let mut layers = fold_layers_of_one_owner(layers);
        // The declared names are gathered once and then asked per merged
        // entry: the question is membership, and asking it by walking every
        // block's declarations per entry re-reads the whole declaration for
        // each of its own members.
        let mut placed_env: Vec<(Option<String>, crate::config::EnvVar)> = Vec::new();
        let mut placed_aliases: Vec<(Option<String>, crate::config::ShellAlias)> = Vec::new();
        {
            let declared_env: std::collections::HashSet<&str> = layers
                .iter()
                .flat_map(|layer| layer.env.iter().map(|ev| ev.name.as_str()))
                .collect();
            let declared_aliases: std::collections::HashSet<&str> = layers
                .iter()
                .flat_map(|layer| layer.aliases.iter().map(|alias| alias.name.as_str()))
                .collect();
            for ev in merged.iter().filter(|ev| ev.name != "PATH") {
                if declared_env.contains(ev.name.as_str()) {
                    continue;
                }
                placed_env.push((origins.env_owner(&ev.name).map(str::to_string), ev.clone()));
            }
            for alias in &merged_aliases {
                if declared_aliases.contains(alias.name.as_str()) {
                    continue;
                }
                placed_aliases.push((
                    origins.alias_owner(&alias.name).map(str::to_string),
                    alias.clone(),
                ));
            }
        }
        for (owner, ev) in placed_env {
            if let Some(i) = placement_slot(&layers, owner.as_deref()) {
                layers[i].env.push(ev);
            }
        }
        for (owner, alias) in placed_aliases {
            if let Some(i) = placement_slot(&layers, owner.as_deref()) {
                layers[i].aliases.push(alias);
            }
        }
        layers.retain(|layer| !layer.env.is_empty() || !layer.aliases.is_empty());
        Self {
            layers,
            merged,
            merged_aliases,
            origins,
        }
    }

    /// A one-block view for a pin about something OTHER than layering — a
    /// dialect's quoting, the target set, the `PATH` fold. `env` and `aliases`
    /// are both the winner set and the single layer's declarations, and
    /// `origins` is passed through untouched, so a pin asserting on the `PATH`
    /// line's comment sees exactly the claims it supplied.
    #[cfg(any(test, feature = "test-helpers"))]
    pub(super) fn for_test(
        env: &[crate::config::EnvVar],
        aliases: &[crate::config::ShellAlias],
        origins: &EnvOrigins,
    ) -> Self {
        Self {
            layers: vec![EnvLayer {
                owner: crate::reconciler::Owner::profile("test").token(),
                priority: Some(crate::config::LOCAL_LAYER_PRIORITY),
                env: env.iter().filter(|ev| ev.name != "PATH").cloned().collect(),
                aliases: aliases.to_vec(),
            }],
            merged: env.to_vec(),
            merged_aliases: aliases.to_vec(),
            origins: origins.clone(),
        }
    }

    /// The resolved secret exports, appended as the last layer: a secret's
    /// VALUE exists only once a backend has resolved it, so it reaches the file
    /// here, outside the merge.
    pub fn with_secret_envs(mut self, secret_envs: &[(String, String)]) -> Self {
        let env: Vec<crate::config::EnvVar> = secret_envs
            .iter()
            .map(|(name, value)| crate::config::EnvVar {
                name: name.clone(),
                value: value.clone(),
                platforms: Vec::new(),
            })
            .collect();
        if !env.is_empty() {
            self.layers.push(EnvLayer {
                owner: super::env_files::SECRETS_OWNER.to_string(),
                priority: None,
                env,
                aliases: Vec::new(),
            });
        }
        self
    }
}

/// Re-derive the exact env targets the planner would write for this scope
/// and check each against what is actually on disk. Never touches the state
/// store — recording is the caller's, per scope (`verify`'s doc above). Every
/// non-matching row carries only the opaque `current`/`missing or changed`
/// markers: a declared value can be sensitive and a recorded row is read back
/// by `status`/`diff` AND shipped to the device gateway, so the real content
/// is recomputed from config at render time, never stored.
// NOTE: Secret-backed env vars (from SecretSpec.envs) are not included in
// verification because they require provider resolution. This means cfgd status
// may report env file drift after secret envs are written. This will be addressed
// when compliance snapshots track secret env metadata.
pub fn env_verify_results(
    layered: &LayeredEnv,
    scope: EnvScope,
    path_dirs: &[ManagerPathDir],
) -> Result<Vec<VerifyResult>> {
    let mut results = Vec::new();
    let merged = &layered.merged;
    let merged_aliases = &layered.merged_aliases;
    let origins = &layered.origins;

    if merged.is_empty() && merged_aliases.is_empty() && path_dirs.is_empty() {
        return Ok(results);
    }

    // Re-derive the exact target set the planner wrote, so verify never reports
    // a file the current scope intentionally left unwritten as drift.
    let home = crate::home_dir()?;
    let probe = EnvHostProbe::detect(&home);
    let platform = EnvPlatform::current();
    // `env_targets` always pushes the primary managed file (bash/zsh's
    // `.cfgd.env`, PowerShell's `.cfgd-env.ps1`) first when there is anything
    // to write, so the first `ManagedFile` this loop sees is the one file
    // whose dialect `verify_env_items` is built to read.
    let mut primary_checked = false;
    let fold = super::env_engine::primary_folded_path(merged, path_dirs, origins, &home, platform)?;
    for target in env_targets(
        EnvContent::of(layered, path_dirs),
        scope,
        &home,
        &probe,
        platform,
    )? {
        match target {
            EnvTarget::ManagedFile { path, content, .. } => {
                if !primary_checked {
                    primary_checked = true;
                    verify_env_items(
                        &path,
                        merged,
                        merged_aliases,
                        platform,
                        fold.as_ref(),
                        &mut results,
                    )?;
                }
                verify_env_file(&path, &content, &mut results);
            }
            EnvTarget::SourceLine { rc_path, line } => {
                let has_line = std::fs::read_to_string(&rc_path)
                    .map(|content| content.contains(&line))
                    .unwrap_or(false);
                results.push(VerifyResult {
                    resource_type: super::ENV_RC_RESOURCE_TYPE.to_string(),
                    resource_id: to_posix_string(&rc_path),
                    matches: has_line,
                    expected: "source line present".to_string(),
                    actual: if has_line {
                        "source line present".to_string()
                    } else {
                        "source line missing".to_string()
                    },
                    unmanaged: false,
                });
            }
            // The live-session refresh is best-effort and ephemeral (a re-login
            // clears it); it is not a verified-drift surface — the durable file
            // targets above are authoritative.
            EnvTarget::LiveSession { .. } => {}
        }
    }
    Ok(results)
}

/// What a module-scoped env check answered: the per-item rows it could judge,
/// or the one probe failure that kept it from judging any.
pub struct EnvItemCheck {
    pub results: Vec<VerifyResult>,
    /// The primary env file exists but could not be read, so every item
    /// verdict is unknown — the same first-class "error checking drift" row an
    /// erroring system configurator mints, never a silent clean.
    pub check_error: Option<SystemCheckError>,
}

/// The per-item half of the env check ALONE, for a `--module`-scoped surface.
///
/// Each env var and alias the scope's merge declares is judged against the
/// line the primary managed env file holds — and nothing else is evaluated.
/// The whole-file staleness row, the rc source lines and the folded `PATH`
/// line are the whole profile's shared artifacts: a module isolate can
/// neither vouch for nor blame them ([`EntryOwners`](crate::config::EntryOwners)
/// records `PATH` with as many owners as contributed, because its
/// declarations concatenate across layers — which is why even a module that
/// declares `PATH` entries does not get a `PATH` row here).
///
/// A file that is NOT THERE answers per item: every declared line is
/// genuinely absent, and reporting nothing would read a deleted env surface
/// as converged. A file that exists but cannot be read answers nothing —
/// `check_error` says so instead.
///
/// That third state is reachable on EVERY platform, which is what lets one
/// test cover it: unix mode bits are the obvious way to reach it and the one
/// that does not travel (`fs_perms` no-ops permissions on Windows), but a
/// DIRECTORY at the path fails the read with something other than `NotFound`
/// everywhere, root included. There is no per-platform carve-out to state
/// here: the contract is the same three answers on all four.
///
/// # Errors
///
/// [`ConfigError::HomeUnset`](crate::errors::ConfigError::HomeUnset) when no home
/// directory is set, and a declared value's `~` that no home resolves.
pub fn env_item_verify_results(layered: &LayeredEnv) -> Result<EnvItemCheck> {
    let merged: Vec<&crate::config::EnvVar> = layered
        .merged
        .iter()
        .filter(|ev| ev.name != "PATH")
        .collect();
    let merged_aliases = &layered.merged_aliases;
    let mut check = EnvItemCheck {
        results: Vec::new(),
        check_error: None,
    };
    if merged.is_empty() && merged_aliases.is_empty() {
        return Ok(check);
    }
    let home = crate::home_dir()?;
    let platform = EnvPlatform::current();
    let path = super::env_engine::primary_env_file_path(&home, platform);
    let actual = match std::fs::read_to_string(&path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            check.check_error = Some(SystemCheckError {
                key: to_posix_string(&path),
                error: e.to_string(),
            });
            return Ok(check);
        }
    };
    // `fold` is only ever consulted for a `PATH` row, and `PATH` was retained
    // out above.
    verify_env_items_in(
        &actual,
        &merged,
        merged_aliases,
        platform,
        None,
        &mut check.results,
    )?;
    Ok(check)
}

/// Per-declared-item drift for the primary managed env file: whether the
/// line each declared alias and env var renders as is still present in what
/// is actually on disk. Follows the same read-the-generated-file-and-compare
/// pattern `verify_env_file` uses for the file as a whole, at row
/// granularity, so a status/diff consumer can attribute a mismatch to the
/// specific alias or env var that produced it instead of only "the file is
/// stale". A missing or unreadable file is left to the whole-file check this
/// function's caller also runs, which already reports it once at file
/// granularity.
fn verify_env_items(
    path: &std::path::Path,
    env: &[crate::config::EnvVar],
    aliases: &[crate::config::ShellAlias],
    platform: EnvPlatform,
    fold: Option<&super::env_engine::FoldedPath>,
    results: &mut Vec<VerifyResult>,
) -> Result<()> {
    let Ok(actual) = std::fs::read_to_string(path) else {
        return Ok(());
    };
    let env: Vec<&crate::config::EnvVar> = env.iter().collect();
    verify_env_items_in(&actual, &env, aliases, platform, fold, results)
}

/// The item loop of [`verify_env_items`] over content the caller already
/// read, so the scoped check below can decide for itself what an unreadable
/// file means instead of inheriting the silent early return the whole-file
/// check compensates for.
fn verify_env_items_in(
    actual: &str,
    env: &[&crate::config::EnvVar],
    aliases: &[crate::config::ShellAlias],
    platform: EnvPlatform,
    fold: Option<&super::env_engine::FoldedPath>,
    results: &mut Vec<VerifyResult>,
) -> Result<()> {
    let actual_lines: std::collections::HashSet<&str> = actual.lines().collect();
    // A quoted value keeps its newlines, so one declaration can span lines.
    let holds = |declared: &str| match declared.contains('\n') {
        true => actual.match_indices(declared).any(|(at, _)| {
            let after = &actual[at + declared.len()..];
            (at == 0 || actual[..at].ends_with('\n'))
                && (after.is_empty() || after.starts_with(['\n', '\r']))
        }),
        false => actual_lines.contains(declared),
    };

    for ev in env {
        let Some(line) = super::env_files::primary_env_var_line(ev, platform, fold)? else {
            continue;
        };
        // Line-anchored, not a substring search: `actual.contains(&line)` would
        // read a commented-out `# export EDITOR="nvim"` as present, since the
        // declared line is a substring of the commented one.
        let matches = holds(&line);
        results.push(VerifyResult {
            resource_type: super::ENV_VAR_RESOURCE_TYPE.to_string(),
            resource_id: ev.name.clone(),
            matches,
            // Opaque markers, not the rendered line: the line is the user's own
            // declared value (`export EDITOR="nvim"`), and the CLI recording
            // seam stores each result's operands verbatim in `drift_events`,
            // which flows on to the device gateway. A display surface that
            // wants the actual line recomputes it from the declared config at
            // render time — see `MergedEnvItems::declared_line`.
            expected: "current".to_string(),
            actual: if matches {
                "current".to_string()
            } else {
                "missing or changed".to_string()
            },
            unmanaged: false,
        });
    }

    for alias in aliases {
        let Some(line) = super::env_files::primary_alias_line(alias, platform) else {
            continue;
        };
        let matches = holds(&line);
        results.push(VerifyResult {
            resource_type: super::ALIAS_RESOURCE_TYPE.to_string(),
            resource_id: alias.name.clone(),
            matches,
            expected: "current".to_string(),
            actual: if matches {
                "current".to_string()
            } else {
                "missing or changed".to_string()
            },
            unmanaged: false,
        });
    }
    Ok(())
}

/// The profile-plus-modules env/alias merge, resolved ONCE and then asked per
/// drift row. The merge clones the profile's env and aliases, clones the two
/// origin maps and folds every resolved module in, and a command rendering a
/// drift report asks about one row at a time — built per row, one report paid
/// for that merge once per finding. It is scoped to a command's own render and
/// never held: it is a reading of the declaration as it stands right now.
pub struct MergedEnvItems<'a> {
    layered: &'a LayeredEnv,
    path: Option<super::env_engine::FoldedPath>,
    // Read back only by `env_targets_for`, which exists for the tests that
    // re-render a managed env surface; a shipped build stores nothing it cannot
    // read.
    #[cfg(any(test, feature = "test-helpers"))]
    path_dirs: Vec<ManagerPathDir>,
}

impl<'a> MergedEnvItems<'a> {
    /// The winner set a [`LayeredEnv`] already folded, held beside the one
    /// `PATH` line the file carries so a display can ask either per row.
    ///
    /// `path_dirs` is the second producer of the file's one `PATH` line — the
    /// recorded bootstrapped-manager directories, the same slice
    /// `env_verify_results` is given. Without it a `PATH` row would be shown a
    /// line assembled from half the producers, which is not a line the file
    /// holds.
    ///
    /// # Errors
    ///
    /// [`ConfigError::HomeUnset`](crate::errors::ConfigError::HomeUnset) when no
    /// home directory is set: the `PATH` line is folded against it.
    pub fn new(layered: &'a LayeredEnv, path_dirs: &[ManagerPathDir]) -> Result<Self> {
        let path = super::env_engine::primary_folded_path(
            &layered.merged,
            path_dirs,
            &layered.origins,
            &crate::home_dir()?,
            EnvPlatform::current(),
        )?;
        Ok(Self {
            layered,
            path,
            #[cfg(any(test, feature = "test-helpers"))]
            path_dirs: path_dirs.to_vec(),
        })
    }

    /// Every managed env FILE this host's engine writes for `scope`, as
    /// `(path, content)` — the whole-file counterpart of [`Self::declared_line`],
    /// and the only thing a fixture may reproduce a generated env file from.
    ///
    /// Both halves of that file are the running platform's: the name
    /// (`~/.cfgd.env` on POSIX, `~/.cfgd-env.ps1` on Windows) and every line's
    /// dialect. A fixture spelling either by hand writes where nothing reads,
    /// or a line the check can never match — and because the surfaces that
    /// broke assert an ABSENCE, the fixture passes anyway, blind rather than
    /// red. Which is also why the return is a LIST: Windows emits the
    /// PowerShell file always and the bash one too when Git Bash is on PATH, so
    /// a caller writing only the primary file leaves the second reading stale.
    ///
    /// Gated behind `test-helpers` on the [`with_env_host_probe_override_guard`]
    /// precedent: the feature is enabled in consumers' `[dev-dependencies]`
    /// only, so no shipped binary compiles it, and no production caller may
    /// take a shortcut past `env_targets`, which stays the one target set the
    /// planner and the verifier both read.
    ///
    /// [`with_env_host_probe_override_guard`]: super::with_env_host_probe_override_guard
    #[cfg(any(test, feature = "test-helpers"))]
    pub fn managed_env_files(
        &self,
        home: &std::path::Path,
        scope: crate::config::EnvScope,
    ) -> Result<Vec<(std::path::PathBuf, String)>> {
        Ok(self
            .env_targets_for(home, scope)?
            .into_iter()
            .filter_map(|t| match t {
                super::env_engine::EnvTarget::ManagedFile { path, content, .. } => {
                    Some((path, content))
                }
                _ => None,
            })
            .collect())
    }

    /// Every rc SOURCE LINE this host's engine appends for `scope`, as
    /// `(rc path, line)` — the other half of the same target list
    /// [`Self::managed_env_files`] returns the files of.
    ///
    /// Same gate and the same reason: which rc files are planned is the running
    /// host's (`$SHELL` picks `~/.bashrc` or `~/.zshrc`, the scope decides
    /// whether `~/.profile` joins them, Windows takes two PowerShell profiles
    /// instead) and the line's text is the dialect's. A fixture planting a
    /// converged env surface must plant BOTH halves: an unplanted rc target is
    /// an `env-rc` drift row, and unlike the whole-file freshness row nothing
    /// downstream drops it as redundant.
    #[cfg(any(test, feature = "test-helpers"))]
    pub fn managed_env_source_lines(
        &self,
        home: &std::path::Path,
        scope: crate::config::EnvScope,
    ) -> Result<Vec<(std::path::PathBuf, String)>> {
        Ok(self
            .env_targets_for(home, scope)?
            .into_iter()
            .filter_map(|t| match t {
                super::env_engine::EnvTarget::SourceLine { rc_path, line } => Some((rc_path, line)),
                _ => None,
            })
            .collect())
    }

    /// The one target list both accessors above read, so a fixture planting
    /// the files and a fixture planting the rc lines cannot be shown two
    /// different host answers.
    #[cfg(any(test, feature = "test-helpers"))]
    fn env_targets_for(
        &self,
        home: &std::path::Path,
        scope: crate::config::EnvScope,
    ) -> Result<Vec<super::env_engine::EnvTarget>> {
        super::env_engine::env_targets(
            super::env_engine::EnvContent::of(self.layered, &self.path_dirs),
            scope,
            home,
            &super::env_engine::EnvHostProbe::detect(home),
            EnvPlatform::current(),
        )
    }

    /// The line a declared env var or alias renders as, for a DISPLAY surface
    /// that wants to show a drifted item's real value rather than the opaque
    /// `current`/`missing or changed` markers `verify_env_items` returns.
    /// Never called from a path that persists or ships its result: that is
    /// exactly the content the opaque markers exist to keep out of
    /// `drift_events` and the device gateway. `resource_type` is `"env-var"` or
    /// `"alias"`; any other kind (or an item no longer declared) answers `None`.
    ///
    /// The line shown is the line the file must hold, which carries no
    /// provenance of its own: the generated file states an entry's owner in
    /// its block header, so a line re-rendered with a claim map would quote
    /// something the file does not hold. The merge is still what holds the
    /// entry — a module's entries are not in the profile's own `env`/`aliases`
    /// at all, so without it a module-owned row could only ever answer `None`.
    ///
    /// # Errors
    ///
    /// [`ConfigError::PathHomeUnresolved`](crate::errors::ConfigError::PathHomeUnresolved)
    /// when the declared value carries a `~` and no home directory is set.
    pub fn declared_line(&self, resource_type: &str, resource_id: &str) -> Result<Option<String>> {
        let platform = EnvPlatform::current();
        Ok(match resource_type {
            super::ENV_VAR_RESOURCE_TYPE => {
                match self.layered.merged.iter().find(|e| e.name == resource_id) {
                    Some(e) => {
                        super::env_files::primary_env_var_line(e, platform, self.path.as_ref())?
                    }
                    None => None,
                }
            }
            super::ALIAS_RESOURCE_TYPE => self
                .layered
                .merged_aliases
                .iter()
                .find(|a| a.name == resource_id)
                .and_then(|a| super::env_files::primary_alias_line(a, platform)),
            _ => None,
        })
    }

    /// The env var this merge declares under `name`, as a caller COPYING the
    /// declaration needs it rather than as a rendered line.
    ///
    /// `cfgd source remove`'s Keep arm re-owns a removed source's entry rows
    /// to `local`, and an entry is regenerated from the declaration on every
    /// apply, so keeping the row means writing the declaration into the local
    /// profile. The merge is what holds it: a module's entries never reach the
    /// profile's own `env` list.
    pub fn declared_env(&self, name: &str) -> Option<&crate::config::EnvVar> {
        self.layered.merged.iter().find(|e| e.name == name)
    }

    /// The same for an alias.
    pub fn declared_alias(&self, name: &str) -> Option<&crate::config::ShellAlias> {
        self.layered.merged_aliases.iter().find(|a| a.name == name)
    }
}

/// The entry the primary managed env file ACTUALLY holds for `resource_id`
/// right now, whole when its value spans lines: the deployed one whose
/// dialect-rendered prefix the CURRENT declaration of that name claims, so a
/// hand-edited value is recognized as this item's. `None` when nothing on disk
/// claims the name — either because the file is not there at all, or because
/// nothing in it starts with the prefix the declaration renders.
///
/// Read from the END of the file: one name may be assigned by several blocks,
/// because every layer that declared it writes its own line, and the shell
/// sourcing the file is left with the last of them. The first claiming line is
/// an outranked layer's, which is not what the machine holds.
///
/// `Err` is reserved for "I could not look": a file that exists and cannot be
/// read (a lost `+r`, a sharing violation) says nothing about whether the entry
/// is deployed, and answering `Missing` there would report an absence the
/// machine never confirmed. Only `NotFound` reads as absent.
fn deployed_env_item(
    resource_type: &str,
    resource_id: &str,
    home: &std::path::Path,
) -> std::io::Result<Option<String>> {
    let platform = EnvPlatform::current();
    let claims: Vec<String> = match resource_type {
        super::ENV_VAR_RESOURCE_TYPE => {
            super::env_files::env_var_line_prefix(resource_id, platform)
                .into_iter()
                .collect()
        }
        super::ALIAS_RESOURCE_TYPE => super::env_files::alias_line_prefixes(resource_id, platform),
        _ => return Ok(None),
    };
    let content =
        match std::fs::read_to_string(super::env_engine::primary_env_file_path(home, platform)) {
            Ok(content) => content,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
    Ok(last_claimed_entry(&content, &claims, platform).map(str::to_string))
}

/// The last entry of `content` that opens on one of `claims`, to the end of its
/// value: a quoted value keeps its newlines, so one entry can span lines.
pub(super) fn last_claimed_entry<'a>(
    content: &'a str,
    claims: &[String],
    platform: EnvPlatform,
) -> Option<&'a str> {
    let mut rest = content;
    let mut last = None;
    while !rest.is_empty() {
        let (entry, after) = rest.split_at(entry_end(rest, platform));
        if claims.iter().any(|p| entry.starts_with(p.as_str())) {
            last = Some(entry.trim_end());
        }
        rest = after;
    }
    last
}

/// Where the entry `text` opens on ends: past the first line end outside every
/// quote, or past the first line when a quote is never closed.
fn entry_end(text: &str, platform: EnvPlatform) -> usize {
    let escape = match platform {
        EnvPlatform::Windows => b'`',
        _ => b'\\',
    };
    let first_line = text.find('\n').map_or(text.len(), |at| at + 1);
    let mut quote = None;
    let mut comment = false;
    let mut before = b'\n';
    let mut bytes = text.bytes().enumerate();
    while let Some((at, byte)) = bytes.next() {
        match (quote, byte) {
            (None, b'\n') => return at + 1,
            _ if comment => {}
            (Some(open), _) if byte == open => quote = None,
            (Some(b'\''), _) => {}
            _ if byte == escape => {
                bytes.next();
            }
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(byte),
            (None, b'#') => comment = before.is_ascii_whitespace(),
            (None, _) => {}
        }
        before = byte;
    }
    match quote {
        Some(_) => first_line,
        None => text.len(),
    }
}

impl MergedEnvItems<'_> {
    /// The DISPLAY `(want, have)` pair for one env-var/alias row, recomputed
    /// from the machine: `want` is the line the current declaration renders as
    /// ([`Self::declared_line`]), `have` is the line the managed file actually
    /// holds (`deployed_env_item`), or [`crate::Absence::Missing`] when
    /// no deployed line claims the name. `None` for any other resource kind,
    /// for an item no longer declared, and for a managed file that exists but
    /// could not be read — the caller keeps the operands it already has. Being
    /// unable to LOOK is not the same fact as the entry being gone, and only
    /// the second may be reported as an absence.
    ///
    /// This is the one place that recompute happens, so `diff`, `verify`,
    /// `status` and `status --scan` cannot word the same env var four ways.
    /// Same "never call this on a value about to be persisted or shipped to the
    /// gateway" rule as [`Self::declared_line`]: both halves are real values,
    /// which is exactly what the opaque `current` / `missing or changed`
    /// markers exist to keep out of `drift_events`.
    ///
    /// # Errors
    ///
    /// As [`Self::declared_line`], and
    /// [`ConfigError::HomeUnset`](crate::errors::ConfigError::HomeUnset)
    /// when no home directory locates the managed file.
    pub fn display_values(
        &self,
        resource_type: &str,
        resource_id: &str,
    ) -> Result<Option<(String, String)>> {
        let Some(declared) = self.declared_line(resource_type, resource_id)? else {
            return Ok(None);
        };
        let deployed = match deployed_env_item(resource_type, resource_id, &crate::home_dir()?) {
            Ok(Some(line)) => line,
            Ok(None) => crate::Absence::Missing.as_str().to_string(),
            Err(_) => return Ok(None),
        };
        Ok(Some((declared, deployed)))
    }
}

/// Verify a single env file's content matches expected.
pub(super) fn verify_env_file(
    path: &std::path::Path,
    expected: &str,
    results: &mut Vec<VerifyResult>,
) {
    match std::fs::read_to_string(path) {
        Ok(actual) if actual == expected => {
            results.push(VerifyResult {
                resource_type: "env".to_string(),
                resource_id: to_posix_string(path),
                matches: true,
                expected: "current".to_string(),
                actual: "current".to_string(),
                unmanaged: false,
            });
        }
        Ok(_) => {
            results.push(VerifyResult {
                resource_type: "env".to_string(),
                resource_id: to_posix_string(path),
                matches: false,
                expected: "current".to_string(),
                actual: "stale".to_string(),
                unmanaged: false,
            });
        }
        Err(_) => {
            results.push(VerifyResult {
                resource_type: "env".to_string(),
                resource_id: to_posix_string(path),
                matches: false,
                expected: "present".to_string(),
                actual: "missing".to_string(),
                unmanaged: false,
            });
        }
    }
}
