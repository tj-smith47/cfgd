//! Snapshot tests for `cfgd status`.
//!
//! Seven cases:
//!   - `status/clean.{txt,json}` — fleet status with a clean last-apply, no
//!     drift, no pending decisions, all modules installed. Exercises the
//!     Last Apply + No-drift + Modules + Managed Resources path.
//!   - `status/drift.{txt,json}` — drift events present, exit-code worthy.
//!     Exercises the Drift section's warn rendering plus the Config Sources
//!     table population.
//!   - `status/per_module.txt` — `cfgd status --module <name>` with no
//!     `--scan`: the declared counts, and a Drift section that says nothing
//!     was checked rather than claiming convergence.
//!   - `status/per_module_scanned.{txt,json}` — the same module after a live
//!     scan: the counts, then one row per finding.
//!   - `status/per_module_clean.txt` — scanned and converged, the only
//!     condition under which `✓ No drift detected` may be claimed.
//!   - `status/per_module_wide.txt` — `-o wide`: inventories in place of the
//!     counts, each finding inline on its own row, no Drift section.
//!   - `status/per_module_show_values.txt` — `--show-values`: the same
//!     inventories carrying the declared values in full.
//!
//! Goldens live under `tests/output_snapshots/status/`. Regenerate with:
//!     INSTA_UPDATE=always cargo test -p cfgd --test status_snapshots

use std::path::Path;

use cfgd::cli::status::{
    ManagedResourceDetail, ManagedResourceRow, ModuleDeclared, ModuleDrift, ModuleFilePresence,
    ModuleFileStatus, ModulePackagePresence, ModulePackageStatus, ModuleStatus, ModuleStatusEntry,
    ModuleStatusView, SURFACE_ENV, SURFACE_FILES, SURFACE_PACKAGES, StatusOutput,
    build_fleet_status_doc, build_module_status_doc, build_module_status_not_found_doc,
    fill_declared_managers, managed_resource_payload,
};
use cfgd_core::config::{EnvVar, ShellAlias};
use cfgd_core::modules::{DeclaredScript, HookScripts, ModuleSurfaces};
use cfgd_core::output::Printer;
use cfgd_core::reconciler::recorded_resource_kind;
use cfgd_core::state::{
    ApplyRecord, ApplyStatus, ConfigSourceRecord, DriftEvent, ManagedResource, PendingDecision,
};
use pretty_assertions::assert_eq;

const SNAPSHOT_ROOT: &str = "tests/output_snapshots";

/// Pinned "now" for every status render: the header's last-scan age is a
/// rendered value, so reading the wall clock here would re-date the golden on
/// every run. `clean_output`'s scan is 5m old (exactly the staleness
/// threshold, so no hint); the drift fixtures' are 2h old, which does hint.
const NOW: &str = "2026-05-14T10:05:00Z";

/// What the `dev-tools` module's own rows render from: the recorded id says
/// how many files and which packages, and this is what the live resolution
/// adds — where the files land, which manager installs each package, and the
/// hook count `-o json` carries.
fn dev_tools_declared() -> ModuleDeclared {
    let surfaces = declared_surfaces(18, 12);
    ModuleDeclared {
        file_root: Some("/home/user/.config/nvim".into()),
        package_managers: [
            ("cargo", "apt"),
            ("gcc", "apt"),
            ("git", "apt"),
            ("age", "brew"),
            ("fd", "brew"),
            ("neovim", "brew"),
        ]
        .into_iter()
        // One name can be declared under two managers, so the map holds a SET
        // per name: a row names a manager only when every name in it agrees.
        .map(|(pkg, mgr)| {
            (
                pkg.to_string(),
                std::collections::BTreeSet::from([mgr.to_string()]),
            )
        })
        .collect(),
        scripts: surfaces.script_total(),
    }
}

/// One row of every recorded shape the table has to read: cfgd's own env file
/// and rc-file write, a module's three surfaces (its two package groups
/// recorded as the planner grouped them, one row per manager), and the
/// per-package rows a profile-level install writes, which the table groups
/// back into one row per manager.
fn managed_resources() -> Vec<ManagedResourceRow> {
    let mut rows = managed_resource_payload(
        [
            ("env", "/home/user/.cfgd.env"),
            ("file", "~/.bashrc"),
            ("module", "dev-tools:files:12"),
            ("module", "dev-tools:packages:gcc,cargo,git"),
            ("module", "dev-tools:packages:neovim,age,fd"),
            ("module", "dev-tools:script"),
            ("package", "brew/ripgrep"),
            ("package", "brew/bat"),
        ]
        .into_iter()
        .map(|(resource_type, resource_id)| ManagedResource {
            resource_type: resource_type.into(),
            resource_id: resource_id.into(),
            source: "local".into(),
            last_hash: Some("hash1".into()),
            last_applied: Some(1_715_680_800),
            kind: Some(recorded_resource_kind(resource_type, resource_id).into()),
            module: None,
            holds_secret: Some(false),
            manager: (resource_type == "package")
                .then(|| cfgd_core::state::split_package_resource_id(resource_id))
                .flatten()
                .map(|(manager, _)| manager.into()),
        })
        .collect(),
        Some("default"),
    );
    // The module rows carry no stored manager, as a store written before the
    // manager was recorded does, so `status` names the declared one.
    fill_declared_managers(
        &mut rows,
        &[("dev-tools".to_string(), dev_tools_declared())].into(),
    );
    rows
}

fn clean_output() -> StatusOutput {
    StatusOutput {
        profile: None,
        profile_reason: None,
        last_apply: Some(ApplyRecord {
            id: 1,
            timestamp: "2026-05-14T10:00:00Z".into(),
            profile: "default".into(),
            plan_hash: "deadbeef".into(),
            status: ApplyStatus::Success,
            summary: Some("12 actions applied".into()),
        }),
        drift: Vec::new(),
        sources: Vec::new(),
        pending_decisions: Vec::new(),
        modules: vec![
            ModuleStatusEntry {
                name: "base".into(),
                packages: 5,
                files: 3,
                scripts: 0,
                status: "installed".into(),
                platform_skip_reason: None,
                declared: ModuleDeclared::default(),
            },
            ModuleStatusEntry {
                name: "dev-tools".into(),
                packages: 18,
                files: 12,
                scripts: dev_tools_declared().scripts,
                status: "installed".into(),
                platform_skip_reason: None,
                declared: dev_tools_declared(),
            },
        ],
        managed_resources: managed_resources(),
        warnings: Vec::new(),
        classification_degraded: false,
        classification_degraded_code: None,
        classification_degraded_reason: None,
        drift_checked_live: false,
        last_scan_at: Some("2026-05-14T10:00:00Z".into()),
        scoped_scans: Default::default(),
        system_errors: Vec::new(),
        standing: Vec::new(),
        daemon_error: None,
    }
}

/// A host whose profile declares env vars and aliases from two layers, plus a
/// `PATH` both of them contribute to.
///
/// Each declared entry records its own row, so this is the shape that decides
/// whether the Managed Resources table stays readable: the plain table folds
/// an owner's entries of one kind and one recorded layer list into a single
/// row, and `-o wide` gives every entry its row back.
fn env_entry_resources() -> Vec<ManagedResourceRow> {
    managed_resource_payload(
        [
            ("env-var", "EDITOR", "local"),
            ("env-var", "PAGER", "local"),
            ("env-var", "LANG", "local"),
            // Both layers add directories to it, so the row records both.
            ("env-var", "PATH", "local, team-config"),
            ("env-var", "ACME_REGISTRY", "team-config"),
            ("alias", "gs", "local"),
            ("alias", "ll", "local"),
            ("alias", "k", "team-config"),
            // The surfaces the entries above are written into, so the table
            // shows the folded entries beside the files that carry them.
            ("env", "/home/user/.cfgd.env", "local"),
            ("env", "/home/user/.bashrc", "local"),
        ]
        .into_iter()
        .map(|(resource_type, resource_id, source)| ManagedResource {
            resource_type: resource_type.into(),
            resource_id: resource_id.into(),
            source: source.into(),
            last_hash: Some("hash1".into()),
            last_applied: Some(1_715_680_800),
            kind: Some(recorded_resource_kind(resource_type, resource_id).into()),
            module: None,
            holds_secret: Some(false),
            manager: (resource_type == "package")
                .then(|| cfgd_core::state::split_package_resource_id(resource_id))
                .flatten()
                .map(|(manager, _)| manager.into()),
        })
        .collect(),
        Some("default"),
    )
}

fn env_entry_output() -> StatusOutput {
    StatusOutput {
        profile: None,
        profile_reason: None,
        modules: Vec::new(),
        managed_resources: env_entry_resources(),
        ..clean_output()
    }
}

fn drift_output() -> StatusOutput {
    StatusOutput {
        profile: None,
        profile_reason: None,
        last_apply: Some(ApplyRecord {
            id: 2,
            // Before `NOW`, or the rendered `Age` has no age to render: an
            // apply dated after the moment it is being read at is not a state
            // this machine can be in.
            timestamp: "2026-05-14T09:30:00Z".into(),
            profile: "default".into(),
            plan_hash: "cafebabe".into(),
            status: ApplyStatus::Success,
            summary: None,
        }),
        // Before `NOW` too, and older than the staleness window: a recorded
        // row's own timestamp is evidence a check ran, and the report's
        // freshness note and scan-hint gate both read the freshest of these
        // and the machine-wide stamp.
        drift: vec![
            DriftEvent {
                id: 10,
                timestamp: "2026-05-14T09:58:00Z".into(),
                resource_type: "file".into(),
                resource_id: "~/.zshrc".into(),
                // The file producer's own stored literals
                // (`files/plan.rs`), so the golden's child row reads the
                // documented terse cause instead of echoing a synthetic
                // operand no producer ever writes.
                expected: Some("content matches source".into()),
                actual: Some("content differs from source".into()),
                resolved_by: None,
                source: "local".into(),
                want: None,
                have: None,
            },
            DriftEvent {
                id: 11,
                timestamp: "2026-05-14T09:59:00Z".into(),
                resource_type: "package".into(),
                resource_id: "ripgrep".into(),
                expected: Some("14.1.0".into()),
                actual: Some("13.0.0".into()),
                resolved_by: None,
                source: "team-config".into(),
                want: None,
                have: None,
            },
        ],
        sources: vec![ConfigSourceRecord {
            id: 1,
            name: "team-config".into(),
            origin_url: "https://github.com/team/config".into(),
            origin_branch: "main".into(),
            last_fetched: Some("2026-05-14T09:00:00Z".into()),
            last_commit: Some("abc123".into()),
            source_version: Some("3.1.0".into()),
            pinned_version: None,
            // The token a real writer records; `synced` is not one any
            // `config_sources.status` row ever holds.
            status: cfgd_core::state::SOURCE_STATUS_ACTIVE.into(),
            last_commit_signed: Some(true),
        }],
        pending_decisions: vec![PendingDecision {
            id: 5,
            source: "team-config".into(),
            resource: "package/curl".into(),
            tier: "recommended".into(),
            action: "install".into(),
            summary: "install curl 8.5.0".into(),
            created_at: "2026-05-14T08:00:00Z".into(),
            resolved_at: None,
            resolution: None,
            content_hash: None,
        }],
        modules: vec![ModuleStatusEntry {
            name: "shell-config".into(),
            packages: 0,
            files: 4,
            scripts: 0,
            status: "installed".into(),
            platform_skip_reason: None,
            declared: ModuleDeclared::default(),
        }],
        managed_resources: Vec::new(),
        warnings: Vec::new(),
        classification_degraded: false,
        classification_degraded_code: None,
        classification_degraded_reason: None,
        drift_checked_live: false,
        last_scan_at: Some("2026-05-14T08:00:00Z".into()),
        scoped_scans: Default::default(),
        system_errors: Vec::new(),
        standing: Vec::new(),
        daemon_error: None,
    }
}

/// One declared script step for the fixtures below: the body plus whichever of
/// the three timing knobs the step sets, which is what the full Scripts form
/// states above it. The remaining knobs are spelled out rather than defaulted,
/// so a knob added to `DeclaredScript` reaches this fixture as a compile error.
fn declared_step(
    body: &str,
    timeout: Option<&str>,
    idle_timeout: Option<&str>,
    continue_on_error: bool,
) -> DeclaredScript {
    DeclaredScript {
        body: body.into(),
        timeout: timeout.map(Into::into),
        idle_timeout: idle_timeout.map(Into::into),
        continue_on_error,
        shell: None,
        workdir: None,
        only_if: None,
        unless: None,
        creates: None,
        interactive: false,
    }
}

/// The env, aliases and lifecycle hooks the fixture modules declare: two hooks
/// in run order, `preApply` carrying one bare step that declares no knob, and
/// `postApply` two steps that do, so the Scripts section renders both a
/// position-only marker and a marker stating knobs.
fn declared_surfaces(packages: usize, files: usize) -> ModuleSurfaces {
    ModuleSurfaces {
        packages,
        files,
        env: vec![
            EnvVar {
                name: "PAGER".into(),
                value: "less -R".into(),
                platforms: vec![],
            },
            EnvVar {
                name: "EDITOR".into(),
                value: "nvim".into(),
                platforms: vec![],
            },
        ],
        aliases: vec![ShellAlias {
            name: "gs".into(),
            command: "git status --short".into(),
            platforms: vec![],
        }],
        scripts: vec![
            HookScripts {
                hook: "preApply",
                // A bare-string step: it declares no knob, so its marker
                // states its position alone. Terminated the way the YAML
                // parser hands a block scalar over, so the goldens carry the
                // shape a declared body really has.
                steps: vec![declared_step(
                    "set -euo pipefail\nmkdir -p ~/.config/nvim\n",
                    None,
                    None,
                    false,
                )],
            },
            HookScripts {
                hook: "postApply",
                steps: vec![
                    declared_step(
                        "nvim --headless '+Lazy! sync' +qa",
                        Some("900s"),
                        Some("30s"),
                        true,
                    ),
                    // The LAST declared body of the report, and a terminated
                    // multi-line one: the stray row a terminator-as-a-line
                    // composer leaves behind sits beside the blank the
                    // closing hint arms for itself, which is the doubling
                    // `every_golden_separates_sibling_blocks_with_one_blank_line`
                    // refuses.
                    declared_step("echo done\nexit 0\n", Some("120s"), None, false),
                ],
            },
        ],
        system: vec!["shell".into()],
        depends: vec!["base".into()],
    }
}

/// The recorded-only render: no `--scan`, so no file's content and no
/// package's presence has been checked. Every row says so rather than letting
/// `Path::exists` stand in for health.
fn per_module_output() -> ModuleStatus {
    let declared = declared_surfaces(2, 12);
    ModuleStatus {
        name: "dev-tools".into(),
        packages: declared.packages,
        files: declared.files,
        env: declared.env.len(),
        aliases: declared.aliases.len(),
        scripts: declared.hook_names(),
        declared,
        system: vec!["shell".into()],
        depends: vec!["base".into()],
        status: "installed".into(),
        last_applied: Some("2026-05-14T10:00:00Z".into()),
        // The four facts only the state store and the lockfile hold: the two
        // digests that apply wrote, and the commit and integrity the lockfile
        // pinned this remote module to.
        packages_hash: Some("abc123def456".into()),
        files_hash: Some("789ghi012jkl".into()),
        commit: Some("deadbeef1234567890abcdef1234567890abcdef".into()),
        integrity: Some("sha256:cafef00d".into()),
        scope: None,
        package_state: vec![
            ModulePackageStatus {
                held: None,
                route: None,
                name: "neovim".into(),
                manager: None,
                state: ModulePackagePresence::NotScanned,
            },
            ModulePackageStatus {
                held: None,
                route: None,
                name: "ripgrep".into(),
                manager: None,
                state: ModulePackagePresence::NotScanned,
            },
        ],
        deployed_files: vec![
            ModuleFileStatus {
                path: "/home/user/.config/nvim/init.lua".into(),
                state: ModuleFilePresence::NotScanned,
            },
            ModuleFileStatus {
                path: "/home/user/.gitconfig".into(),
                state: ModuleFilePresence::Missing,
            },
        ],
        drift: Vec::new(),
        drift_checked_live: false,
        system_errors: Vec::new(),
        standing: Vec::new(),
        last_scan_at: None,
        scoped_scans: Default::default(),
    }
}

/// The scanned render. It pins two things: a drifted file carries that verdict
/// on its own Deployed Files row in the wide view (which has no Drift section),
/// never a converged one; and the compact Drift section groups its rows by
/// surface and sorts alphabetically within each group — the findings below are
/// deliberately listed in neither order.
fn per_module_scanned_output() -> ModuleStatus {
    let declared = declared_surfaces(2, 12);
    ModuleStatus {
        name: "dev-tools".into(),
        packages: declared.packages,
        files: declared.files,
        env: declared.env.len(),
        aliases: declared.aliases.len(),
        scripts: declared.hook_names(),
        declared,
        system: vec!["shell".into()],
        depends: vec!["base".into()],
        status: "installed".into(),
        last_applied: Some("2026-05-14T10:00:00Z".into()),
        // The four facts only the state store and the lockfile hold: the two
        // digests that apply wrote, and the commit and integrity the lockfile
        // pinned this remote module to.
        packages_hash: Some("abc123def456".into()),
        files_hash: Some("789ghi012jkl".into()),
        commit: Some("deadbeef1234567890abcdef1234567890abcdef".into()),
        integrity: Some("sha256:cafef00d".into()),
        scope: None,
        package_state: vec![
            ModulePackageStatus {
                held: None,
                route: None,
                name: "neovim".into(),
                manager: Some("brew".into()),
                state: ModulePackagePresence::Installed,
            },
            ModulePackageStatus {
                held: None,
                route: None,
                name: "ripgrep".into(),
                manager: Some("brew".into()),
                state: ModulePackagePresence::NotInstalled,
            },
        ],
        // `module_deployed_files` reads `ORDER BY file_path`, so the rows a
        // real scan hands the renderer are alphabetical.
        deployed_files: vec![
            ModuleFileStatus {
                path: "/home/user/.config/nvim/init.lua".into(),
                state: ModuleFilePresence::Drifted,
            },
            ModuleFileStatus {
                path: "/home/user/.gitconfig".into(),
                state: ModuleFilePresence::Missing,
            },
            ModuleFileStatus {
                path: "/home/user/.zshrc".into(),
                state: ModuleFilePresence::Drifted,
            },
        ],
        // Each producer's own strings — `files/plan.rs` for a file, the
        // `installed`/`missing` pair `cmd_status_module` records for a package
        // — so the terse cause each row renders is derived from what a real
        // scan writes. Listed package-first and file-reverse on purpose: the
        // golden is what proves the section sorts them.
        drift: vec![
            ModuleDrift {
                event: DriftEvent {
                    id: 21,
                    timestamp: "2026-05-14T12:00:01Z".into(),
                    resource_type: "package".into(),
                    resource_id: "brew:ripgrep".into(),
                    expected: Some("installed".into()),
                    actual: Some("missing".into()),
                    resolved_by: None,
                    source: "local".into(),
                    want: None,
                    have: None,
                },
                owner: "dev-tools".into(),
                surface: SURFACE_PACKAGES,
                item: "ripgrep".into(),
            },
            ModuleDrift {
                event: DriftEvent {
                    id: 20,
                    timestamp: "2026-05-14T12:00:00Z".into(),
                    resource_type: "module".into(),
                    resource_id: "dev-tools/home/user/.zshrc".into(),
                    expected: Some("content matches source".into()),
                    actual: Some("content differs from source".into()),
                    resolved_by: None,
                    source: "local".into(),
                    want: None,
                    have: None,
                },
                owner: "dev-tools".into(),
                surface: SURFACE_FILES,
                item: "/home/user/.zshrc".into(),
            },
            ModuleDrift {
                event: DriftEvent {
                    id: 22,
                    timestamp: "2026-05-14T12:00:02Z".into(),
                    resource_type: "module".into(),
                    resource_id: "dev-tools/home/user/.config/nvim/init.lua".into(),
                    expected: Some("content matches source".into()),
                    actual: Some("content differs from source".into()),
                    resolved_by: None,
                    source: "local".into(),
                    want: None,
                    have: None,
                },
                owner: "dev-tools".into(),
                surface: SURFACE_FILES,
                item: "/home/user/.config/nvim/init.lua".into(),
            },
            // A shell item the scan found drifted: under `--show-values` its
            // row keeps the warning shape and its cause while its clean
            // siblings render as key/value pairs, so the golden carries both
            // shapes side by side. The operands are the markers
            // `env_item_verify_results` stores.
            ModuleDrift {
                event: DriftEvent {
                    id: 23,
                    timestamp: "2026-05-14T12:00:03Z".into(),
                    resource_type: "env-var".into(),
                    resource_id: "PAGER".into(),
                    expected: Some("current".into()),
                    actual: Some("missing or changed".into()),
                    resolved_by: None,
                    source: "local".into(),
                    want: None,
                    have: None,
                },
                owner: "dev-tools".into(),
                surface: SURFACE_ENV,
                item: "PAGER".into(),
            },
        ],
        drift_checked_live: true,
        system_errors: Vec::new(),
        standing: Vec::new(),
        last_scan_at: None,
        scoped_scans: Default::default(),
    }
}

/// The scanned-and-converged render: the scan ran and found nothing, which is
/// the only condition under which the Drift section may claim it.
fn per_module_clean_scanned_output() -> ModuleStatus {
    let mut output = per_module_scanned_output();
    output.package_state = vec![
        ModulePackageStatus {
            held: None,
            route: None,
            name: "neovim".into(),
            manager: Some("brew".into()),
            state: ModulePackagePresence::Installed,
        },
        ModulePackageStatus {
            held: None,
            route: None,
            name: "ripgrep".into(),
            manager: Some("brew".into()),
            state: ModulePackagePresence::Installed,
        },
    ];
    output.deployed_files = vec![ModuleFileStatus {
        path: "/home/user/.config/nvim/init.lua".into(),
        state: ModuleFilePresence::Deployed,
    }];
    output.drift = Vec::new();
    output
}

/// The declared catalog `cfgd status` renders its `Sources` table from — the
/// same shape `cfgd source list` and `cfgd daemon status` build, so all three
/// goldens pin one column set.
fn declared_sources() -> Vec<cfgd::cli::output_types::SourceListEntry> {
    vec![cfgd::cli::output_types::SourceListEntry {
        name: "team-config".into(),
        url: Some("https://github.com/team/config".into()),
        priority: Some(100),
        version: Some("3.1.0".into()),
        status: cfgd_core::state::SOURCE_STATUS_ACTIVE.into(),
        last_fetched: Some("2026-05-14T09:00:00Z".into()),
        signed: Some(true),
        require_signed_commits: Some(true),
        last_commit: Some("abc1234567890def".into()),
        drift_count: None,
        locked_ref: None,
        locked_commit: None,
    }]
}

/// The header's view of the fixture's resolved modules, the shape
/// `cmd_status` derives from its own resolution.
fn header_modules(output: &StatusOutput) -> Vec<cfgd_core::output::HeaderModule> {
    output
        .modules
        .iter()
        .map(|m| cfgd_core::output::HeaderModule {
            dep_pulled: false,
            name: m.name.clone(),
            platform_skip_reason: None,
        })
        .collect()
}

#[test]
fn status_clean_human() {
    let output = clean_output();
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_fleet_status_doc(
        &output,
        &cfgd_core::output::ConfigHeader {
            config_path: Some(Path::new("/etc/cfgd/cfgd.yaml")),
            sources: &[],
            profile: Some("default"),
            profile_reason: None,
            profile_inherits: &[],
            modules: &header_modules(&output),
            arrow: printer.arrow(),
        },
        &[],
        NOW,
        &Default::default(),
        &Default::default(),
    ));
    drop(printer);
    cap.assert_human_snapshot_in(Path::new(SNAPSHOT_ROOT), "status/clean.txt");
}

#[test]
fn status_clean_json() {
    let output = clean_output();
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_fleet_status_doc(
        &output,
        &cfgd_core::output::ConfigHeader {
            config_path: Some(Path::new("/etc/cfgd/cfgd.yaml")),
            sources: &[],
            profile: Some("default"),
            profile_reason: None,
            profile_inherits: &[],
            modules: &header_modules(&output),
            arrow: printer.arrow(),
        },
        &[],
        NOW,
        &Default::default(),
        &Default::default(),
    ));
    drop(printer);
    let expected = serde_json::to_value(&output).unwrap();
    let actual = cap.json().expect("doc captured json");
    assert_eq!(
        actual, expected,
        "emit -o json must match serde_json::to_value(output)"
    );
    cap.assert_json_snapshot_in(Path::new(SNAPSHOT_ROOT), "status/clean.json");
}

/// The plain table: an owner's declared entries of one kind and one recorded
/// layer list fold into a single row naming the count, and an owner declaring
/// exactly one of a kind gets that entry named instead of a count of one.
#[test]
fn status_env_entries_human() {
    emit_fleet(
        &env_entry_output(),
        &Default::default(),
        "status/env_entries.txt",
    );
}

/// `-o wide`: every declared entry gets its own row back, with the verb its
/// surface was written under in the Method column.
#[test]
fn status_env_entries_wide_human() {
    emit_fleet(
        &env_entry_output(),
        &cfgd::cli::status::ManagedResourceDetail {
            wide: true,
            ..Default::default()
        },
        "status/env_entries_wide.txt",
    );
}

/// Render one fleet status doc against the fixture header every golden here
/// shares.
fn emit_fleet(output: &StatusOutput, resources: &ManagedResourceDetail, golden: &str) {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_fleet_status_doc(
        output,
        &cfgd_core::output::ConfigHeader {
            config_path: Some(Path::new("/etc/cfgd/cfgd.yaml")),
            sources: &[],
            profile: Some("default"),
            profile_reason: None,
            profile_inherits: &[],
            modules: &header_modules(output),
            arrow: printer.arrow(),
        },
        &[],
        NOW,
        &Default::default(),
        resources,
    ));
    drop(printer);
    cap.assert_human_snapshot_in(Path::new(SNAPSHOT_ROOT), golden);
}

#[test]
fn status_drift_human() {
    let output = drift_output();
    let sources = declared_sources();
    let (printer, cap) = Printer::for_test_doc();
    let printer = printer.with_hints_enabled(true);
    printer.emit(build_fleet_status_doc(
        &output,
        &cfgd_core::output::ConfigHeader {
            config_path: Some(Path::new("/etc/cfgd/cfgd.yaml")),
            sources: &[],
            profile: Some("default"),
            profile_reason: None,
            profile_inherits: &[],
            modules: &header_modules(&output),
            arrow: printer.arrow(),
        },
        &sources,
        NOW,
        &Default::default(),
        &Default::default(),
    ));
    drop(printer);
    cap.assert_human_snapshot_in(Path::new(SNAPSHOT_ROOT), "status/drift.txt");
}

#[test]
fn status_drift_json() {
    let output = drift_output();
    let sources = declared_sources();
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_fleet_status_doc(
        &output,
        &cfgd_core::output::ConfigHeader {
            config_path: Some(Path::new("/etc/cfgd/cfgd.yaml")),
            sources: &[],
            profile: Some("default"),
            profile_reason: None,
            profile_inherits: &[],
            modules: &header_modules(&output),
            arrow: printer.arrow(),
        },
        &sources,
        NOW,
        &Default::default(),
        &Default::default(),
    ));
    drop(printer);
    let expected = serde_json::to_value(&output).unwrap();
    let actual = cap.json().expect("doc captured json");
    assert_eq!(
        actual, expected,
        "emit -o json must match serde_json::to_value(output)"
    );
    cap.assert_json_snapshot_in(Path::new(SNAPSHOT_ROOT), "status/drift.json");
}

fn emit_module(output: &ModuleStatus, view: ModuleStatusView, golden: &str) {
    let (printer, cap) = Printer::for_test_doc();
    let printer = printer.with_hints_enabled(true);
    printer.emit(build_module_status_doc(output, view, NOW));
    drop(printer);
    cap.assert_human_snapshot_in(Path::new(SNAPSHOT_ROOT), golden);
}

#[test]
fn status_per_module_human() {
    emit_module(
        &per_module_output(),
        ModuleStatusView::Compact,
        "status/per_module.txt",
    );
}

/// Compact with drift: the counts, then one row per finding naming the module,
/// the surface it was found on and a cause a reader can act on.
#[test]
fn status_per_module_scanned_human() {
    emit_module(
        &per_module_scanned_output(),
        ModuleStatusView::Compact,
        "status/per_module_scanned.txt",
    );
}

/// Compact and converged: `✓ No drift detected` is claimed only because the
/// scan ran — `per_module.txt` (no scan) must say something else.
#[test]
fn status_per_module_clean_human() {
    emit_module(
        &per_module_clean_scanned_output(),
        ModuleStatusView::Compact,
        "status/per_module_clean.txt",
    );
}

/// `-o wide`: inventories instead of counts, each finding inline on the row
/// for the thing it was found on, and no Drift section to state it twice.
#[test]
fn status_per_module_wide_human() {
    emit_module(
        &per_module_scanned_output(),
        ModuleStatusView::Inventory {
            masking: cfgd::cli::EnvValueMasking::default(),
        },
        "status/per_module_wide.txt",
    );
}

/// `--show-values`: the same inventories with the declared value beside each
/// name.
#[test]
fn status_per_module_show_values_human() {
    emit_module(
        &per_module_scanned_output(),
        ModuleStatusView::Inventory {
            masking: cfgd::cli::EnvValueMasking::revealing(),
        },
        "status/per_module_show_values.txt",
    );
}

/// The human render and the `-o json` payload state the same per-file and
/// per-package verdicts: a consumer reading `deployedFiles[].state` must not
/// see `deployed` for the file the human render marks drifted.
#[test]
fn status_per_module_scanned_json() {
    let output = per_module_scanned_output();
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_module_status_doc(
        &output,
        ModuleStatusView::Compact,
        NOW,
    ));
    drop(printer);
    // The payload is the struct's own serialization plus the two derived
    // fields, so the expectation is built that way: `state` is pinned to the
    // verdict this fixture's live scan reached and `scriptCounts` to the
    // per-hook tally, and nothing else may differ.
    let mut expected = serde_json::to_value(&output).unwrap();
    expected["state"] = serde_json::Value::String("Drifted".to_string());
    expected["scriptCounts"] =
        serde_json::json!([{"hook": "preApply", "count": 1}, {"hook": "postApply", "count": 2}]);
    let actual = cap.json().expect("doc captured json");
    assert_eq!(
        actual, expected,
        "emit -o json must match serde_json::to_value(output) plus the derived state"
    );
    cap.assert_json_snapshot_in(Path::new(SNAPSHOT_ROOT), "status/per_module_scanned.json");
}

/// The compact view states no fact about the module's scripts: a script is
/// declared and then run, and nothing checks one afterwards. `cfgd module
/// show` is where a reader sees them; `-o json` keeps the tally.
#[test]
fn status_per_module_compact_states_nothing_about_scripts() {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_module_status_doc(
        &per_module_output(),
        ModuleStatusView::Compact,
        NOW,
    ));
    drop(printer);
    let human = cap.human();
    assert!(
        !human.contains("Scripts") && !human.contains("postApply"),
        "no script row on the compact report: {human}"
    );
    assert_eq!(
        cap.json().expect("doc captured json")["scriptCounts"],
        serde_json::json!([{"hook": "preApply", "count": 1}, {"hook": "postApply", "count": 2}]),
        "the tally a structured consumer reads is unchanged"
    );
}

/// `scripts` keeps the hook NAMES byte-exact; `scriptCounts` is the additive
/// per-hook tally beside it, so a machine consumer reads the same breakdown
/// the human rows show.
///
/// It is an ARRAY, and the assertion is order-sensitive on purpose: execution
/// order is the whole point of the breakdown, and a JSON object cannot carry
/// it — the payload round-trips through `serde_json::Value`, whose map sorts
/// its keys, so an object would have handed a consumer `postApply` first.
#[test]
fn status_per_module_json_carries_script_counts() {
    let output = per_module_output();
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_module_status_doc(
        &output,
        ModuleStatusView::Compact,
        NOW,
    ));
    drop(printer);
    let json = cap.json().expect("doc captured json");
    assert_eq!(
        json["scripts"],
        serde_json::json!(["preApply", "postApply"])
    );
    assert_eq!(
        json["scriptCounts"],
        serde_json::json!([{"hook": "preApply", "count": 1}, {"hook": "postApply", "count": 2}])
    );
}

/// The four recorded facts behind a module's last apply reach both halves of
/// `cfgd status <module>`: the human rows carry the commit in the short form
/// every human slot naming one uses, `-o json` carries every value whole, and
/// a module whose record holds none of them renders no row at all rather than
/// four empty ones.
#[test]
fn status_per_module_renders_and_serializes_its_recorded_facts() {
    let output = per_module_output();
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_module_status_doc(
        &output,
        ModuleStatusView::Compact,
        NOW,
    ));
    drop(printer);
    let human = cap.human();
    for row in [
        "Packages Hash  abc123def456",
        "Files Hash     789ghi012jkl",
        "Commit         deadbeef1234", // space-run-ok: a rendered kv row's own column padding.
        "Integrity      sha256:cafef00d", // space-run-ok: a rendered kv row's own column padding.
    ] {
        assert!(human.contains(row), "missing row {row:?}: {human}");
    }
    assert!(
        !human.contains("deadbeef1234567890"),
        "the commit row renders short: {human}"
    );
    let json = cap.json().expect("doc captured json");
    assert_eq!(json["packagesHash"], "abc123def456");
    assert_eq!(json["filesHash"], "789ghi012jkl");
    assert_eq!(json["commit"], "deadbeef1234567890abcdef1234567890abcdef");
    assert_eq!(json["integrity"], "sha256:cafef00d");

    let mut bare = per_module_output();
    bare.packages_hash = None;
    bare.files_hash = None;
    bare.commit = None;
    bare.integrity = None;
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_module_status_doc(
        &bare,
        ModuleStatusView::Compact,
        NOW,
    ));
    drop(printer);
    let human = cap.human();
    for key in ["Packages Hash", "Files Hash", "Commit", "Integrity"] {
        assert!(
            !human.contains(key),
            "a record holding no {key} renders no row: {human}"
        );
    }
    let json = cap.json().expect("doc captured json");
    for key in ["packagesHash", "filesHash", "commit", "integrity"] {
        assert!(
            json.get(key).is_none(),
            "{key} must stay off the wire: {json}"
        );
    }
}

#[test]
fn status_per_module_not_found_human() {
    let (printer, cap) = Printer::for_test_doc();
    printer.emit(build_module_status_not_found_doc("ghost"));
    drop(printer);
    cap.assert_human_snapshot_in(Path::new(SNAPSHOT_ROOT), "status/not_found.txt");
}
