use super::*;
use crate::cli::output_types::{SourceConstraintViolation, SourcePolicyOutput};
use cfgd_core::PathDisplayExt;
use cfgd_core::config::{ConfigSourceDocument, PolicyItems, SourceConstraints, SourceSpec};
use cfgd_core::output::{Doc, KvPair, Role, doc::SectionBuilder};

/// Build the not-found error returned by `cmd_source_show`. The central error
/// sink (`main.rs::render_cli_error`) renders the structured `{error, name,
/// available}` payload for `-o json` consumers and the user-visible `✗` line
/// exactly once; the available-sources hint is carried as a human-mode hint.
pub fn build_source_not_found_error(name: &str, available: &[String]) -> anyhow::Error {
    let mut hints = Vec::new();
    if !available.is_empty() {
        hints.push(cfgd_core::output::HintCommands::from(format!(
            "Available sources: {}",
            available.join(", ")
        )));
    }
    // Carry the typed `SourceError::NotFound` in the chain so the exit-code
    // downcast in `main.rs` resolves to ExitCode::NotFound (6); the attached
    // CliErrorMeta still drives the rich `not_found` payload + hints.
    crate::cli::cli_error_ctx_with_hints(
        cfgd_core::errors::CfgdError::Source(cfgd_core::errors::SourceError::NotFound {
            name: name.to_string(),
        })
        .into(),
        name,
        "not_found",
        format!("Source '{}' not found", name),
        serde_json::json!({ "available": available }),
        hints,
    )
}

/// Build the `cfgd source show` Doc: what a subscription DECLARES and what the
/// source's own manifest declares back.
///
/// What the state store remembers about the subscription — its status, the
/// commit it last fetched, the ref the lockfile pins, the resources it owns on
/// this machine — belongs to `cfgd source list` and `cfgd status`, which is
/// why nothing here opens one.
pub fn build_source_show_doc(
    output: &SourceShowOutput,
    manifest: Option<&ConfigSourceDocument>,
    profiles_dir: Option<&Path>,
    detail: crate::cli::InventoryDetail<'_>,
) -> Doc {
    // `Show source:acme`, not `Source: acme`: the subject IS an owner, and a
    // `Label: value` title spelled its kind a second way — every other surface
    // in the product (the apply header, `source add`, the conflict rows) names
    // this exact thing `source:acme`. The heading stays a HEADING, so the
    // blocks below it keep the top-level separation that makes ~60 rows of
    // eight blocks readable; only the words change.
    let mut doc = Doc::new()
        .heading_owner_prefixed(
            "Show",
            cfgd_core::output::OwnerLabel::new("source", &output.name),
        )
        // A bare local path folds under $HOME like any display path; a URL
        // (file:// included) renders as stored, since a fold inside its
        // scheme is a string no tool resolves back into a path.
        // acronym-ok: URL is an acronym, which Title Case keeps capitalized.
        .kv("URL", cfgd_core::display_source_origin(&output.url))
        .kv("Branch", &output.branch)
        .kv("Priority", output.priority.to_string())
        .kv(
            "Accept Recommended",
            cfgd_core::yes_no(Some(output.accept_recommended)),
        );

    if let Some(ref profile) = output.profile {
        // header-row-ok: the profile this SOURCE subscribes to, a declared
        // field of the row above it — not the profile a run resolved.
        doc = doc.kv("Profile", profile);
    }
    doc = doc
        .kv("Sync Interval", &output.sync_interval)
        .kv("Auto Apply", cfgd_core::yes_no(Some(output.auto_apply)));
    if let Some(ref pin) = output.pin_version {
        doc = doc.kv("Pin Version", pin);
    }

    // Modules this source DELIVERS — its manifest `provides.modules` allow-list
    // (the bodies a subscriber can resolve from this source).
    doc = doc.section_if_nonempty("Modules", &output.modules, |s, modules| {
        let mut s = s;
        for m in modules {
            s = s.status(Role::Info, m.clone());
        }
        s
    });

    if let Some(m) = manifest {
        // The policy the payload carries IS the policy the human render shows:
        // this builder is pure, so re-deriving one here from a spec would let a
        // caller's `-o json` disagree with its own screen.
        doc = source_manifest_doc_sections(doc, m, output.policy.as_ref(), profiles_dir, detail);
    }

    for violation in &output.constraint_violations {
        doc = doc.status_with(
            Role::Warn,
            crate::cli::helpers::constraint_violation_title(&violation.source),
            |f| f.detail(&violation.detail),
        );
    }

    doc.escaping_control_chars().with_data(output)
}

/// What the cached commit of `spec` delivers against its constraints, composed
/// over the profile that decides which of its modules this machine takes.
fn delivered_violations(
    run: &RunContext<'_>,
    mgr: &SourceManager,
    spec: &SourceSpec,
) -> cfgd_core::errors::Result<Vec<SourceConstraintViolation>> {
    // active-profile-ok: which modules of the source are judged depends on the
    // ones this machine's profile lists
    let local = super::helpers::local_profile(run);
    let composed = cfgd_core::source_judge::compose_over(
        mgr,
        spec,
        local.as_ref(),
        cfgd_core::composition::ConstraintMode::Report,
    )?;
    let judge = cfgd_core::source_judge::SourceJudge {
        // This command opens no state store.
        links: cfgd_core::state::DeliveryChecks::recorded_at(None),
        ..crate::cli::helpers::source_judge(run)
    };
    let mut violations = composed.constraint_violations.clone();
    judge.report((&composed).into(), &mut violations);
    Ok(violations
        .iter()
        .map(SourceConstraintViolation::from)
        .collect())
}

/// The ONE render of what a config source IS — its manifest, the profiles it
/// provides (with their content), and the policy it enforces.
///
/// `cfgd source add` shows it before the subscribe confirm and `cfgd source
/// show` after the subscription's own state; before this existed the two
/// rendered the same `ConfigSourcePolicy` two different ways (status lines
/// against kv rows, item counts against the items themselves) and neither
/// rendered what the source's profiles actually declare — so what a subscriber
/// approved and what they could inspect afterwards were different screens.
///
/// `policy` is the ALREADY-DERIVED effective policy — [`effective_source_policy`]
/// runs once at the call site and feeds both this render and the caller's
/// payload, so no screen can contradict its own `-o json`. `None` renders no
/// Policy block at all, which is the honest answer for a caller that could not
/// derive one. `profiles_dir` is the source's checked-out `profiles/`
/// directory — absent, or unreadable for one profile, the profile still gets
/// its heading and description and simply carries no inventory.
///
/// Everything on it came from the source, and a subscription is approved from
/// it, so its control characters show as visible text.
pub fn source_manifest_doc_sections(
    doc: Doc,
    manifest: &ConfigSourceDocument,
    policy: Option<&SourcePolicyOutput>,
    profiles_dir: Option<&Path>,
    detail: crate::cli::InventoryDetail<'_>,
) -> Doc {
    manifest_sections(doc, manifest, policy, profiles_dir, detail).escaping_control_chars()
}

fn manifest_sections(
    doc: Doc,
    manifest: &ConfigSourceDocument,
    policy: Option<&SourcePolicyOutput>,
    profiles_dir: Option<&Path>,
    detail: crate::cli::InventoryDetail<'_>,
) -> Doc {
    let mut doc = doc.section("Manifest", |s| {
        // Name, then what the source SAYS it is, then which revision of it —
        // the order every surface naming a description beside a version reads
        // (`module pull`'s block, `module registry search`'s table).
        let mut rows = vec![KvPair::new("Name", &manifest.metadata.name)];
        if let Some(ref desc) = manifest.metadata.description {
            // A `|` block ends in a line break its author never meant as text.
            rows.push(KvPair::new("Description", desc.trim_end_matches('\n')));
        }
        if let Some(ref version) = manifest.metadata.version {
            rows.push(KvPair::new("Version", version));
        }
        s.kv_rows(rows)
    });

    let provided = cfgd_core::config::source_profile_names(&manifest.spec.provides);
    doc = doc.section_if_nonempty("Profiles", &provided, |s, names| {
        names.iter().fold(s, |s, name| {
            let entry = manifest
                .spec
                .provides
                .profile_details
                .iter()
                .find(|e| &e.name == name);
            // The same `profile:<name>` token an apply header names a layer
            // with — one screen must not name a profile two ways.
            s.subsection_owner(
                &cfgd_core::output::OwnerLabel::new("profile", name),
                |sub| {
                    let mut sub = match entry.and_then(|e| e.description.as_deref()) {
                        Some(desc) => sub.paragraph(desc),
                        None => sub,
                    };
                    // Three outcomes, three different facts, and only ONE of
                    // them is the source promising a profile it does not ship.
                    // "There is no checkout to look in" claims nothing; a
                    // profile whose manifest is right there but malformed
                    // (unparseable YAML, an inheritance cycle, an invalid
                    // secret/file/backup spec) sends the operator hunting for a
                    // missing file if it reads as absence — the same "could not
                    // look" vs "is absent" split `try_file_identity` draws.
                    match profiles_dir.map(|dir| cfgd_core::config::resolve_profile(name, dir)) {
                        Some(Ok(resolved)) => {
                            // The secret names a `Secrets` run masks by are
                            // the ones THIS profile declares: the source's own
                            // chain is what the rows below come from, not the
                            // chain the reader's machine runs under.
                            let secret_envs = resolved.secret_env_names();
                            let detail = detail.with_secret_envs(&secret_envs);
                            // A provided profile runs on top of the ones it
                            // inherits, so a layer with no entry of its own on
                            // this screen is listed under the profile that
                            // brings it.
                            let own = crate::cli::profile::show::own_profile_spec(&resolved);
                            if let Some(own) = own.filter(|own| !own.inherits.is_empty()) {
                                // header-row-ok: what a provided profile
                                // inherits, on a screen about the source.
                                sub = sub.kv("Inherits", own.inherits.join(", "));
                            }
                            for layer in &resolved.layers {
                                if layer.profile_name == *name {
                                    sub = profile_blocks(sub, &layer.spec, detail);
                                } else if !names.contains(&layer.profile_name) {
                                    sub = sub.subsection_owner(
                                        &cfgd_core::output::OwnerLabel::new(
                                            "profile",
                                            &layer.profile_name,
                                        ),
                                        |inner| profile_blocks(inner, &layer.spec, detail),
                                    );
                                }
                            }
                            sub
                        }
                        Some(Err(e)) if profile_is_absent(&e) => sub.status(
                            Role::Warn,
                            "Declared by the manifest but not found in the source",
                        ),
                        Some(Err(e)) => sub.status_with(
                            Role::Warn,
                            format!("Profile {name} could not be loaded"),
                            |f| f.detail(cfgd_core::output::collapse_to_subject_line(&e)),
                        ),
                        None => sub,
                    }
                },
            )
        })
    });

    // The Policy block holds two independent halves: the DERIVED constraint
    // rows (which need `policy`) and the manifest's own TIER items (which do
    // not). A caller with no derived policy still renders the tiers — dropping
    // them would hide what the source locks and requires over a value that
    // describes something else entirely.
    let tiers = &manifest.spec.policy;
    let tiers_rendered: Vec<(&str, Vec<PolicyRow>)> = [
        ("Locked", &tiers.locked),
        ("Required", &tiers.required),
        ("Recommended", &tiers.recommended),
    ]
    .into_iter()
    .map(|(name, items)| (name, policy_rows(items, detail)))
    .filter(|(_, rows)| !rows.is_empty())
    .collect();
    if policy.is_none() && tiers_rendered.is_empty() {
        return doc;
    }
    doc.section("Policy", |s| {
        let mut s = s;
        if let Some(policy) = policy {
            // `allowUnsigned` bypasses the demand entirely — the screen must
            // say so beside the flag, or `true` reads as enforced when the
            // check never runs.
            let require_signed_commits =
                cfgd_core::yes_no(Some(policy.require_signed_commits)).to_string();
            let require_signed_commits_row = if policy.signed_commits_bypassed {
                KvPair::annotated(
                    "Require Signed Commits",
                    require_signed_commits,
                    "bypassed: security.allowUnsigned",
                )
            } else {
                KvPair::new("Require Signed Commits", require_signed_commits)
            };
            let mut rows = vec![
                require_signed_commits_row,
                KvPair::new(
                    "Scripts Allowed",
                    cfgd_core::yes_no(Some(policy.scripts_allowed)),
                ),
                KvPair::new(
                    "Secrets Read Allowed",
                    cfgd_core::yes_no(Some(policy.secrets_read_allowed)),
                ),
                KvPair::new(
                    "System Changes Allowed",
                    cfgd_core::yes_no(Some(policy.system_changes_allowed)),
                ),
            ];
            if !policy.allowed_target_paths.is_empty() {
                rows.push(KvPair::new(
                    "Allowed Target Paths",
                    policy.allowed_target_paths.join(", "),
                ));
            }
            s = s.kv_rows(rows);
            if let Some(ref enc) = policy.encryption {
                s = s.subsection("Encryption", |sub| {
                    let mut sub = sub;
                    if !enc.required_targets.is_empty() {
                        sub = sub.kv("Required Targets", enc.required_targets.join(", "));
                    }
                    if let Some(ref backend) = enc.backend {
                        sub = sub.kv("Backend", backend);
                    }
                    if let Some(ref mode) = enc.mode {
                        sub = sub.kv("Mode", mode);
                    }
                    sub
                });
            }
        }
        for (name, rows) in tiers_rendered {
            s = s.subsection(name, |inner| {
                rows.into_iter().fold(inner, |inner, row| {
                    inner.status_with(Role::Info, row.kind, |f| {
                        f.qualifier(row.name).detail_opt(row.detail.as_deref())
                    })
                })
            });
        }
        s
    })
}

/// The manifest as a structured payload — the `-o json` counterpart of
/// [`source_manifest_doc_sections`]'s `Manifest` and `Profiles` sections, so a
/// machine consumer reads the same facts the human render shows.
pub fn source_manifest_output(
    manifest: &ConfigSourceDocument,
) -> crate::cli::output_types::SourceManifestOutput {
    use crate::cli::output_types::{SourceManifestOutput, SourceManifestProfileOutput};
    let details = &manifest.spec.provides.profile_details;
    SourceManifestOutput {
        name: manifest.metadata.name.clone(),
        version: manifest.metadata.version.clone(),
        description: manifest.metadata.description.clone(),
        profiles: cfgd_core::config::source_profile_names(&manifest.spec.provides)
            .into_iter()
            .map(|name| {
                let entry = details.iter().find(|e| e.name == name);
                SourceManifestProfileOutput {
                    description: entry.and_then(|e| e.description.clone()),
                    inherits: entry.map(|e| e.inherits.clone()).unwrap_or_default(),
                    name,
                }
            })
            .collect(),
        modules: manifest.spec.provides.modules.clone(),
    }
}

/// What `source` enforces, combining the subscriber's own overrides with the
/// manifest's `policy.constraints` — the derivation `cmd_source_show` renders
/// and serializes so a `source show` reader never has to open the manifest
/// YAML to answer "what is enforced here". `allow_unsigned` is the
/// subscriber's own `spec.security.allowUnsigned`, which bypasses signature
/// verification entirely regardless of what `require_signed_commits`
/// demands — the returned `require_signed_commits` states the DEMAND, and
/// `signed_commits_bypassed` states whether this subscriber actually
/// enforces it, so the screen never renders an unqualified `true` for a
/// check that never runs.
/// `source_spec` is `None` for a caller that has no subscription yet (`cfgd
/// source add`, before the confirm): the manifest's own constraints are then
/// the whole answer, since there are no subscriber overrides to combine with.
pub fn effective_source_policy(
    source_spec: Option<&SourceSpec>,
    constraints: &SourceConstraints,
    allow_unsigned: bool,
) -> SourcePolicyOutput {
    let require_signed_commits = source_spec
        .map(|s| s.requires_signed_commits(constraints.require_signed_commits))
        .unwrap_or(constraints.require_signed_commits);
    SourcePolicyOutput {
        require_signed_commits,
        signed_commits_bypassed: require_signed_commits && allow_unsigned,
        scripts_allowed: source_spec.is_some_and(|s| s.subscription.allow_scripts)
            || !constraints.no_scripts,
        secrets_read_allowed: !constraints.no_secrets_read,
        system_changes_allowed: constraints.allow_system_changes,
        allowed_target_paths: constraints.allowed_target_paths.clone(),
        encryption: constraints.encryption.as_ref().map(|enc| {
            crate::cli::output_types::SourceEncryptionOutput {
                required_targets: enc.required_targets.clone(),
                backend: enc.backend.clone(),
                mode: enc.mode.as_ref().map(|m| m.as_str().to_string()),
            }
        }),
    }
}

/// Whether a `resolve_profile` failure means the profile is ABSENT from the
/// checkout, as opposed to present and unloadable.
///
/// Only the two not-found shapes may be reported as a source promising a
/// profile it does not ship; a parse error, an inheritance cycle and an invalid
/// secret/file/backup spec all describe a file that IS there.
fn profile_is_absent(err: &cfgd_core::errors::CfgdError) -> bool {
    matches!(
        err,
        cfgd_core::errors::CfgdError::Config(
            cfgd_core::errors::ConfigError::ProfileNotFound { .. }
                | cfgd_core::errors::ConfigError::NotFound { .. }
        )
    )
}

/// One profile layer's inventory, each block a subsection.
fn profile_blocks(
    section: SectionBuilder,
    spec: &cfgd_core::config::ProfileSpec,
    detail: crate::cli::InventoryDetail<'_>,
) -> SectionBuilder {
    crate::cli::profile::show::profile_inventory_blocks(spec, detail)
        .into_iter()
        .fold(section, |section, (block, body)| {
            section.subsection(block, body)
        })
}

/// One entry of a policy tier: its kind, its name, and what it declares.
struct PolicyRow {
    kind: String,
    name: String,
    detail: Option<String>,
}

/// Every entry of a policy tier. The rows are what a tier's emptiness is judged
/// by as well, so an entry cannot count without being shown.
// Every row here is `<kind>: <name>` (`brew formula: jq`, `env: EDITOR`), so
// the subject NAMES a declared kind and reports no outcome, and the kinds are
// spelled the way the schema spells them.
// name-row-ok: the subject is a `spec.packages` schema key, spelled as the schema spells it
fn policy_rows(items: &PolicyItems, detail: crate::cli::InventoryDetail<'_>) -> Vec<PolicyRow> {
    use crate::cli::module::list_show::gated_value;
    use crate::cli::profile::show::{
        env_display_value, file_notes, package_groups, secret_facts, system_settings,
    };
    // No `..`: a field added to `PolicyItems` fails to compile here until it is
    // shown.
    let PolicyItems {
        packages,
        files,
        env,
        aliases,
        system,
        profiles,
        modules,
        secrets,
    } = items;
    let row = |kind: &str, name: &str, detail: Option<String>| PolicyRow {
        kind: kind.to_string(),
        name: name.to_string(),
        detail,
    };
    let mut rows = Vec::new();
    rows.extend(profiles.iter().map(|name| row("profile", name, None)));
    rows.extend(modules.iter().map(|name| row("module", name, None)));
    for group in packages.iter().flat_map(package_groups) {
        rows.extend(group.values.iter().map(|v| row(&group.entry, v, None)));
    }
    rows.extend(files.iter().map(|file| {
        let notes = file_notes(file);
        row(
            "file",
            &cfgd_core::fold_home_in_text(&file.target.display_posix()),
            (!notes.is_empty()).then(|| notes.join("; ")),
        )
    }));
    rows.extend(env.iter().map(|ev| {
        let shown = gated_value(env_display_value(ev, detail), ev);
        row("env", &ev.name, Some(shown))
    }));
    rows.extend(aliases.iter().map(|al| {
        let command = gated_value(al.command.clone(), al);
        row("alias", &al.name, Some(command))
    }));
    rows.extend(
        system_settings(system, detail)
            .into_iter()
            .map(|(setting, value)| row("system", &setting, Some(value))),
    );
    rows.extend(secrets.iter().map(|secret| {
        let (value, notes) = secret_facts(secret);
        let facts: Vec<String> = std::iter::once(value).chain(notes).collect();
        row("secret", &secret.source, Some(facts.join("; ")))
    }));
    rows
}

pub fn cmd_source_show(
    run: &RunContext<'_>,
    name: &str,
    detail: crate::cli::InventoryDetail<'_>,
) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    let cfg = run.config()?;

    let source_spec = match cfg.spec.sources.iter().find(|s| s.name == name) {
        Some(spec) => spec,
        None => {
            let available: Vec<String> = cfg.spec.sources.iter().map(|s| s.name.clone()).collect();
            return Err(build_source_not_found_error(name, &available));
        }
    };

    let mut output = SourceShowOutput {
        name: name.to_string(),
        url: cfgd_core::display_url(&source_spec.origin.url),
        branch: source_spec.origin.branch.clone(),
        priority: source_spec.subscription.priority,
        accept_recommended: source_spec.subscription.accept_recommended,
        profile: source_spec.subscription.profile.clone(),
        sync_interval: source_spec.sync.interval.clone(),
        auto_apply: source_spec.sync.auto_apply,
        pin_version: source_spec.sync.pin_version.clone(),
        modules: Vec::new(),
        policy: None,
        manifest: None,
        constraint_violations: Vec::new(),
    };

    let allow_unsigned = cfg.spec.security_effective().allow_unsigned;
    let cache_dir = source_cache_dir(cli)?;
    let mut mgr = SourceManager::new(&cache_dir);
    mgr.set_allow_unsigned(allow_unsigned);
    mgr.set_config_dir(run.config_dir());
    let silent_printer = printer.at_verbosity(cfgd_core::output::Verbosity::Quiet);
    // `show` is a read path (Report mode, output-module.md): it renders
    // whatever `add`/`update`/`sync` already cached rather than fetching, so
    // inspecting a source never needs network or credentials of its own.
    // `load_source` would clone/fetch on every call, which also means its
    // failure is a live one — `at_verbosity(Quiet)` still surfaces a
    // `Role::Fail` line, and that line reaches this printer's own sink, not a
    // discarded one, so it would sit beside the `-o json` payload every time
    // the machine were offline.
    // The spinner runs on the OWNING printer, not `silent_printer`: the quiet
    // one exists to keep the load's own chatter out of a `-o json` payload, and
    // routing the wait through it would suppress the wait too. A cached load
    // still verifies the manifest's signature, which is a cosign subprocess.
    // Silent on success and the same single Warn on failure, so the permanent
    // output either way is what it was before the spinner existed.
    let load_spinner = printer.spinner(format!("Loading source:{name}"));
    match mgr.load_source_cached(source_spec, &silent_printer) {
        Ok(()) => load_spinner.finish_silent(),
        Err(e) => {
            let _ = load_spinner
                .finish_warn("Failed to load source manifest")
                .qualifier(cfgd_core::output::collapse_to_subject_line(&e));
        }
    }
    let manifest = mgr.get(name).map(|c| &c.manifest);

    // Modules this source DELIVERS — its manifest `provides.modules` allow-list
    // (the bodies it offers to subscribers), distinct from the policy resources
    // above. Empty when the manifest could not be loaded.
    if let Some(m) = manifest {
        output.modules = m.spec.provides.modules.clone();
        output.policy = Some(effective_source_policy(
            Some(source_spec),
            &m.spec.policy.constraints,
            allow_unsigned,
        ));
        output.manifest = Some(source_manifest_output(m));
        match delivered_violations(run, &mgr, source_spec) {
            Ok(violations) => output.constraint_violations = violations,
            Err(e) => {
                printer
                    .status(Role::Warn, "Failed to compose source")
                    .qualifier(cfgd_core::output::collapse_to_subject_line(&e));
            }
        }
    }

    let profiles_dir = mgr.source_profiles_dir(name).ok();
    printer.emit(build_source_show_doc(
        &output,
        manifest,
        profiles_dir.as_deref(),
        detail,
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cfgd_core::output::Printer;

    fn source_show_output(url: String) -> crate::cli::output_types::SourceShowOutput {
        crate::cli::output_types::SourceShowOutput {
            name: "acme".into(),
            url,
            branch: "main".into(),
            priority: 100,
            accept_recommended: false,
            profile: None,
            sync_interval: "5m".into(),
            auto_apply: false,
            pin_version: None,
            modules: Vec::new(),
            policy: None,
            manifest: None,
            constraint_violations: Vec::new(),
        }
    }

    #[test]
    fn local_source_url_folds_home_on_the_path_not_the_file_scheme() {
        let home = tempfile::tempdir().unwrap();
        cfgd_core::with_test_home(home.path(), || {
            let local = home.path().join("s7-source-a");
            let url = cfgd_core::to_file_url(&local);
            let output = source_show_output(url.clone());
            let doc =
                build_source_show_doc(&output, None, None, crate::cli::InventoryDetail::default());
            let (printer, cap) = Printer::for_test_doc();
            printer.emit(doc);
            let rendered = cap.human();
            assert!(
                rendered.contains(&url),
                "expected the folded scheme to keep a resolvable file:// URL, got: {rendered}"
            );
            assert!(
                !rendered.contains("file://~"),
                "home fold must not run inside the file:// authority, got: {rendered}"
            );
        });
    }

    fn source_spec(allow_scripts: bool, require_signed_commits: bool) -> SourceSpec {
        let mut spec: SourceSpec = serde_yaml::from_str(
            "name: acme\norigin:\n  type: Git\n  url: https://example.com/acme.git\n",
        )
        .unwrap();
        spec.subscription.allow_scripts = allow_scripts;
        spec.subscription.require_signed_commits = require_signed_commits;
        spec
    }

    #[test]
    fn require_signed_commits_is_the_or_of_subscriber_and_manifest() {
        let manifest_only = SourceConstraints {
            require_signed_commits: true,
            ..SourceConstraints::default()
        };
        assert!(
            effective_source_policy(Some(&source_spec(false, false)), &manifest_only, false)
                .require_signed_commits,
            "the manifest alone must be enough"
        );

        assert!(
            effective_source_policy(
                Some(&source_spec(false, true)),
                &SourceConstraints::default(),
                false
            )
            .require_signed_commits,
            "the subscriber alone must be enough"
        );

        assert!(
            !effective_source_policy(
                Some(&source_spec(false, false)),
                &SourceConstraints::default(),
                false
            )
            .require_signed_commits,
            "neither side asking must stay false"
        );
    }

    #[test]
    fn scripts_allowed_is_the_subscribers_opt_in_or_no_constraint_at_all() {
        assert!(
            !effective_source_policy(
                Some(&source_spec(false, false)),
                &SourceConstraints::default(),
                false
            )
            .scripts_allowed,
            "the default constraint (no_scripts: true) with no opt-in must disallow"
        );

        assert!(
            effective_source_policy(
                Some(&source_spec(true, false)),
                &SourceConstraints::default(),
                false
            )
            .scripts_allowed,
            "the subscriber's own opt-in must override the constraint"
        );

        let unconstrained = SourceConstraints {
            no_scripts: false,
            ..SourceConstraints::default()
        };
        assert!(
            effective_source_policy(Some(&source_spec(false, false)), &unconstrained, false)
                .scripts_allowed,
            "a manifest that does not constrain scripts needs no opt-in"
        );
    }

    #[test]
    fn secrets_system_and_target_paths_pass_through_the_manifests_constraints() {
        let constraints = SourceConstraints {
            no_secrets_read: false,
            allow_system_changes: true,
            allowed_target_paths: vec!["~/.config/**".to_string()],
            ..SourceConstraints::default()
        };
        let policy = effective_source_policy(Some(&source_spec(false, false)), &constraints, false);
        assert!(policy.secrets_read_allowed);
        assert!(policy.system_changes_allowed);
        assert_eq!(
            policy.allowed_target_paths,
            vec!["~/.config/**".to_string()]
        );
    }

    /// `security.allowUnsigned` bypasses `require_signed_commits` for THIS
    /// subscriber, and the payload must say so explicitly rather than
    /// leaving `require_signed_commits: true` to read as enforced when the
    /// check never runs. Bypassed only when there was a demand to bypass —
    /// `allow_unsigned` with no demand at all reports no bypass, since
    /// nothing was skipped.
    #[test]
    fn allow_unsigned_bypasses_the_demand_and_says_so() {
        let manifest_demands = SourceConstraints {
            require_signed_commits: true,
            ..SourceConstraints::default()
        };
        let bypassed =
            effective_source_policy(Some(&source_spec(false, false)), &manifest_demands, true);
        assert!(bypassed.require_signed_commits, "the demand still stands");
        assert!(
            bypassed.signed_commits_bypassed,
            "allowUnsigned must say it bypassed the demand"
        );

        let enforced =
            effective_source_policy(Some(&source_spec(false, false)), &manifest_demands, false);
        assert!(
            !enforced.signed_commits_bypassed,
            "without allowUnsigned the demand is enforced, not bypassed"
        );

        let no_demand = effective_source_policy(
            Some(&source_spec(false, false)),
            &SourceConstraints::default(),
            true,
        );
        assert!(
            !no_demand.signed_commits_bypassed,
            "allowUnsigned with no demand at all bypasses nothing"
        );
    }

    /// The manifest's `policy.constraints.encryption` must reach the
    /// rendered/serialized policy — a prior revision omitted it entirely,
    /// so `source show` never told an operator a source requires encrypted
    /// files at all.
    #[test]
    fn encryption_constraint_passes_through_to_the_policy_output() {
        let constraints = SourceConstraints {
            encryption: Some(cfgd_core::config::EncryptionConstraint {
                required_targets: vec!["secrets/**".to_string()],
                backend: Some("sops".to_string()),
                mode: Some(cfgd_core::config::EncryptionMode::Always),
            }),
            ..SourceConstraints::default()
        };
        let policy = effective_source_policy(Some(&source_spec(false, false)), &constraints, false);
        let enc = policy
            .encryption
            .expect("encryption constraint must pass through");
        assert_eq!(enc.required_targets, vec!["secrets/**".to_string()]);
        assert_eq!(enc.backend.as_deref(), Some("sops"));
        assert_eq!(enc.mode.as_deref(), Some("Always"));
    }
}
