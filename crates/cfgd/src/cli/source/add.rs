use super::*;
use cfgd_core::output::{Doc, OwnerLabel, Role};

/// The argument contradictions `cfgd source add` refuses before it reads the
/// config or clones anything.
fn argument_refusal(source_name: &str, args: &SourceAddArgs) -> Option<anyhow::Error> {
    // A pin selects its own git ref (tag or commit), so an explicit branch is
    // meaningless and contradictory.
    if args.branch.is_some() && args.pin_version.is_some() {
        return Some(crate::cli::cli_error(
            source_name,
            "branch_pin_conflict",
            "--branch and --pin-version are mutually exclusive; a pin selects its own ref",
            serde_json::json!({}),
        ));
    }

    // Argument-injection guard: a `-`-leading pin would be parsed as a git flag
    // by the downstream `git fetch`/`checkout`.
    if args
        .pin_version
        .as_deref()
        .is_some_and(|p| p.trim_start().starts_with('-'))
    {
        return Some(crate::cli::cli_error(
            source_name,
            "invalid_pin_version",
            "--pin-version must not start with '-' (a leading dash is reserved for git flags)",
            serde_json::json!({}),
        ));
    }
    None
}

/// The refusal for a name `document` already subscribes.
fn already_subscribed(document: Option<&CfgdConfig>, source_name: &str) -> Option<anyhow::Error> {
    document
        .is_some_and(|cfg| cfg.spec.sources.iter().any(|s| s.name == source_name))
        .then(|| {
            crate::cli::cli_error(
                source_name,
                "already_exists",
                format!(
                    "Source '{source_name}' already exists. Use `cfgd source update` to refresh."
                ),
                serde_json::json!({}),
            )
        })
}

pub fn cmd_source_add(run: &RunContext<'_>, args: &SourceAddArgs) -> anyhow::Result<()> {
    let config_path = &run.cli().config;
    let prepared = run_source_add(run, args, None, || {
        Ok(if config_path.exists() {
            Some(run.config()?)
        } else {
            None
        })
    })
    .map_err(|e| {
        use cfgd_core::errors::CfgdError;
        // A script of another source is allowed on that source's subscription,
        // which its own message says.
        let subscribed = |name: &str| {
            run.config_unannounced()
                .is_ok_and(|cfg| cfg.spec.sources.iter().any(|source| source.name == name))
        };
        let refused = e
            .downcast_ref::<CfgdError>()
            .filter(|e| !e.scripts_refused_of().is_some_and(subscribed));
        let Some((cause, kind)) = refused.and_then(|e| Some((e.scripts_refusal()?, e.kind())))
        else {
            return e;
        };
        let message = format!("{cause} (add --allow-scripts to this command to allow them)");
        let extras = serde_json::json!({ "message": message });
        crate::cli::cli_error_ctx(e, "", kind, message, extras)
    })?;
    if let Some(prepared) = prepared {
        let doc = subscribe_prepared(run, prepared)?;
        run.printer()
            .emit(doc.hint(super::success_next_step(super::Mutation::SourceSubscribed)));
    }
    Ok(())
}

/// A source that was fetched, verified and shown, with every choice about its
/// subscription made. Nothing about it is recorded until [`subscribe_prepared`].
pub(super) struct PreparedSource {
    pub(super) spec: config::SourceSpec,
    cached: cfgd_core::sources::CachedSource,
    /// The private directory the checkout was fetched into, so a source that is
    /// refused or declined leaves the cache as it was.
    staging: tempfile::TempDir,
}

/// The first half of `cfgd source add`: fetch, verify and show the source and
/// settle its subscription, writing neither the config nor the state store.
/// `None` is a subscription the operator declined, whose cancellation is
/// already printed.
///
/// `replacing` is the subscription a `source replace` is putting this source in
/// the place of: the name is already subscribed by design, the title says so,
/// the old origin's SSH host-key policy governs the fetch, and the old
/// subscription's knobs are carried onto the new one.
/// `read_document` yields the config the add checks the name against (`None`
/// when there is no file yet); it is asked only after the argument refusals, so
/// a contradiction is reported ahead of a config that does not load.
pub(super) fn run_source_add<'d>(
    run: &RunContext<'_>,
    args: &SourceAddArgs,
    replacing: Option<&config::SourceSpec>,
    read_document: impl FnOnce() -> anyhow::Result<Option<&'d CfgdConfig>>,
) -> anyhow::Result<Option<PreparedSource>> {
    let verb = if replacing.is_some() {
        "Replace"
    } else {
        "Add"
    };
    let cli = run.cli();
    let printer = run.printer();
    // Resolve the reference before anything reads the URL, so the inferred name,
    // the clone, and the persisted `spec.sources[].origin` all carry one string.
    // An existing local path stays itself (and is then refused by `load_source`
    // as a source origin, which is a truthful answer to what the user named);
    // a GitHub `owner/repo` shorthand expands; any other shape passes through.
    let resolved_url = cfgd_core::resolve_repo_reference(&args.url)?;
    let url = &*resolved_url;
    let name = args.name.as_deref();
    let branch = args.branch.as_deref();
    let profile = args.source_profile.as_deref();
    let accept_recommended = args.accept_recommended;
    let priority = args.priority;
    let opt_in = &args.opt_in;
    let sync_interval = args.sync_interval.as_deref();
    let auto_apply = args.auto_apply;
    let pin_version = args.pin_version.as_deref();
    // Infer name from URL if not provided
    let source_name = name
        .map(|s| s.to_string())
        .unwrap_or_else(|| infer_source_name(url));
    // The argument refusals come first so a contradiction is reported ahead of
    // a config that does not load; every refusal shares the one title below.
    let mut document = None;
    let refusal = match argument_refusal(&source_name, args) {
        Some(refusal) => Some(refusal),
        None => {
            document = read_document()?;
            replacing
                .is_none()
                .then(|| already_subscribed(document, &source_name))
                .flatten()
        }
    };
    if let Some(refusal) = refusal {
        // heading-first-ok: a refusal reaching no clone narrates nothing, so
        // the title has no wait to land with — it heads the error line below it
        printer.heading_owner_prefixed(verb, &OwnerLabel::new("source", &source_name));
        return Err(refusal);
    }

    // Clone and parse the source
    let cache_dir = source_cache_dir(cli)?;
    // A cache nothing can be staged in fails the load below, which judges the
    // URL first and words the failure.
    let staging = cfgd_core::sources::staging_cache_dir(&cache_dir, printer);
    let mut mgr = SourceManager::new(staging.as_ref().map_or(&*cache_dir, |s| s.path()));
    let allow_unsigned = document.is_some_and(|c| c.spec.security_effective().allow_unsigned);
    mgr.set_allow_unsigned(allow_unsigned);
    mgr.set_subscribing(true);
    let mut spec = SourceManager::build_source_spec(&source_name, url, profile);
    if let Some(b) = branch {
        spec.origin.branch = b.to_string();
    }
    if let Some(old) = replacing {
        spec.origin.ssh_strict_host_key_checking = old.origin.ssh_strict_host_key_checking;
    }
    // Apply the pin at clone time so resolution selects the pinned ref now,
    // not just when it is later persisted to config.
    if let Some(pin) = pin_version {
        spec.sync.pin_version = Some(pin.to_string());
    }
    // Set BEFORE the clone, unlike `source update`'s counterpart: there is no
    // prior fetch this demand could be read as describing, so a subscription
    // that demands a signature is verified by the very fetch that establishes
    // it rather than accepting an unsigned HEAD once and refusing it later.
    spec.subscription.require_signed_commits = args.require_signed_commits;
    spec.subscription.allow_scripts = args.allow_scripts;
    // Surface lib-side load failure with the same {"error": "load_failed", ...}
    // structured shape as the "Ok-but-no-cache-entry" fallback below, so both
    // load-failure paths look identical to structured consumers.
    // The clone is the wait, and it runs BEFORE anything is painted: the title
    // lands with what the fetch produced rather than over its bar. The bar
    // retires silently on both arms because the failure below is already
    // worded as its own line, and the clone runs against a Quiet sink so git's
    // own transcript does not commit lines above a title this run has not
    // printed yet — `source update`'s shape.
    let silent_printer = printer.at_verbosity(cfgd_core::output::Verbosity::Quiet);
    let load = printer.narrate_silent(format!("Fetching source:{source_name}"), |_| {
        mgr.load_source(&spec, &silent_printer)
    });
    printer.heading_owner_prefixed(verb, &OwnerLabel::new("source", &source_name));
    let staging = match load.and(staging) {
        Ok(staging) => staging,
        Err(e) => {
            return Err(crate::cli::cli_error(
                &source_name,
                "load_failed",
                // Only the cause: this line already names the source, and the
                // wrapped error would name it again.
                format!(
                    "Failed to load source '{}' from {}: {}",
                    source_name,
                    cfgd_core::sources::display_source_origin(url),
                    super::source_failure_detail(&e)
                ),
                serde_json::json!({ "url": cfgd_core::display_url(url) }),
            ));
        }
    };

    let cached = match mgr.get(&source_name) {
        Some(c) => c.clone(),
        None => {
            return Err(crate::cli::cli_error(
                &source_name,
                "load_failed",
                format!(
                    "Failed to load source '{}' from {}",
                    source_name,
                    cfgd_core::sources::display_source_origin(url)
                ),
                serde_json::json!({ "url": cfgd_core::display_url(url) }),
            ));
        }
    };

    // What the source IS, through the same composer `cfgd source show` renders
    // afterwards: the policy is EFFECTIVE for the subscription about to be
    // written, since `spec` already carries the two subscriber knobs
    // (`--require-signed-commits`, `--allow-scripts`) that combine with the
    // manifest's constraints.
    let manifest = &cached.manifest;
    let provided_profiles = cfgd_core::config::source_profile_names(&manifest.spec.provides);
    // A profile the source does not offer composes to nothing, so it is refused
    // here, ahead of every prompt and every write.
    if let Some(profile) = profile
        && !provided_profiles.iter().any(|p| p == profile)
    {
        let url = cfgd_core::sources::display_source_origin(url);
        let offer = if provided_profiles.is_empty() {
            "it provides none".to_string()
        } else {
            format!("it provides {}", provided_profiles.join(", "))
        };
        return Err(crate::cli::cli_error_ctx(
            cfgd_core::errors::CfgdError::Source(cfgd_core::errors::SourceError::ProfileNotFound {
                name: source_name.clone(),
                profile: profile.to_string(),
            })
            .into(),
            &source_name,
            "not_found",
            format!("The source at {url} has no profile '{profile}'; {offer}"),
            serde_json::json!({
                "url": url,
                "profile": profile,
                "available": provided_profiles,
            }),
        ));
    }
    let profiles_dir = mgr.source_profiles_dir(&source_name).ok();
    let policy = super::show::effective_source_policy(
        Some(&spec),
        &manifest.spec.policy.constraints,
        allow_unsigned,
    );
    // This screen is what the reader approves the subscription FROM, so the
    // env values a remote profile declares render in the clear and its scripts
    // in full: a masked value or a cut body is one the subscriber accepts
    // without having seen it. `source show`
    // masks, because by then the subscription is already in place. A program
    // reads one document, which is the subscription's or the refusal's.
    if !printer.is_structured() {
        printer.emit(super::show::source_manifest_doc_sections(
            Doc::new(),
            manifest,
            Some(&policy),
            profiles_dir.as_deref(),
            crate::cli::InventoryDetail::of(crate::cli::EnvValueMasking::revealing(), true, false),
        ));
    }

    // Profile selection: explicit flag > platform auto-detect > single profile > interactive
    let auto_detected_profile =
        if profile.is_none() && !manifest.spec.provides.platform_profiles.is_empty() {
            let platform = cfgd_core::config::detect_platform();
            cfgd_core::config::match_platform_profile(
                &platform,
                &manifest.spec.provides.platform_profiles,
            )
            .inspect(|matched| {
                printer.status_simple(
                    Role::Ok,
                    format!(
                        "Auto-selected profile '{}' for platform {}",
                        cfgd_core::escape_control_chars(matched),
                        platform.distro.as_deref().unwrap_or(&platform.os)
                    ),
                );
            })
        } else {
            None
        };

    let selected_profile: Option<String> = match resolve_non_interactive_profile(
        profile,
        auto_detected_profile.as_deref(),
        &provided_profiles,
    ) {
        Some(p) => Some(p),
        None if provided_profiles.is_empty() => None,
        None => {
            crate::cli::error::refuse_unattended_choice(
                printer,
                &source_name,
                "The profile to subscribe to",
                "--source-profile <name>",
                &provided_profiles,
            )?;
            let selection =
                printer.prompt_select("Select a profile to subscribe to:", &provided_profiles)?;
            Some(selection.clone())
        }
    };

    // Interactive priority prompt (when --priority not specified on command line)
    let resolved_priority = if let Some(p) = priority {
        checked_priority(p, "--priority")?
    } else if args.yes {
        DEFAULT_NONINTERACTIVE_PRIORITY
    } else {
        crate::cli::error::refuse_unattended_value(
            printer,
            &source_name,
            "The source's priority",
            "--priority <n>, or --yes for the default",
        )?;
        let input = printer.prompt_text("Set priority", "500")?;
        parse_priority_input(&input)?
    };

    // Build the source spec with user choices
    let mut source_spec =
        SourceManager::build_source_spec(&source_name, url, selected_profile.as_deref());
    if let Some(b) = branch {
        source_spec.origin.branch = b.to_string();
    }
    source_spec.origin.ssh_strict_host_key_checking = spec.origin.ssh_strict_host_key_checking;
    source_spec.subscription.accept_recommended = accept_recommended;
    source_spec.subscription.priority = resolved_priority;
    source_spec.subscription.require_signed_commits = args.require_signed_commits;
    source_spec.subscription.allow_scripts = args.allow_scripts;
    if !opt_in.is_empty() {
        source_spec.subscription.opt_in = opt_in.to_vec();
    }
    if let Some(interval) = sync_interval {
        source_spec.sync.interval = interval.to_string();
    }
    if auto_apply {
        source_spec.sync.auto_apply = true;
    }
    if let Some(pin) = pin_version {
        source_spec.sync.pin_version = Some(pin.to_string());
    }
    if let Some(old) = replacing {
        // Every knob is a decision the operator never revoked, and
        // `SourceAddArgs` expresses only some of them, so both blocks are
        // carried whole. A pin names a ref of the old repository and goes with it.
        source_spec.subscription = config::SubscriptionSpec {
            profile: source_spec.subscription.profile.take(),
            ..old.subscription.clone()
        };
        source_spec.sync = config::SourceSyncSpec {
            pin_version: None,
            ..old.sync.clone()
        };
    }

    // Composed under the subscription about to be written, so a source that
    // cannot be applied is refused before the confirmation.
    let local = document.and_then(|_| super::helpers::local_profile(run));
    let composed = super::helpers::compose_subscription(run, &mgr, &source_spec, local.as_ref())?;
    if local.is_some() {
        let lines = format_conflict_preview_lines(&composed.conflicts);
        if lines.is_empty() {
            // Role::Ok marks the conflict-check step as having passed cleanly
            // (consistent with other clean-state preview steps).
            // verdict-row-ok: a comparison verdict on what cfgd found
            printer.status_simple(Role::Ok, "No conflicts with current config");
        } else {
            let conflicts_sec = printer.section("Conflicts with Current Config");
            for line in &lines {
                conflicts_sec.status_simple(Role::Warn, line.clone());
            }
        }
    }

    // Confirm subscription
    if !args.yes
        && !crate::cli::error::confirm_or_refuse(
            printer,
            "Subscribe to this source?",
            &source_name,
            &format!("Subscribing to source '{source_name}'"),
            "subscribe",
        )?
    {
        printer.emit(
            Doc::new()
                .status(Role::Info, "Cancelled")
                .with_data(serde_json::json!({
                    "name": source_name,
                    "url": cfgd_core::display_url(url),
                    "cancelled": true,
                })),
        );
        return Ok(None);
    }

    Ok(Some(PreparedSource {
        spec: source_spec,
        cached,
        staging,
    }))
}

/// Record `prepared` in the state store beside the config write that subscribes
/// it: `write` runs as the last step of the transaction, so a failure of either
/// leaves both as they were.
fn record_with_config(
    state: &cfgd_core::state::StateStore,
    prepared: &PreparedSource,
    before: impl FnOnce() -> cfgd_core::errors::Result<()>,
    write: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let PreparedSource { spec, cached, .. } = prepared;
    state.in_transaction(|| {
        before()?;
        state.upsert_config_source(&cfgd_core::state::ConfigSourceUpsert {
            name: &spec.name,
            origin_url: &spec.origin.url,
            origin_branch: &spec.origin.branch,
            last_commit: cached.last_commit.as_deref(),
            source_version: cached.manifest.metadata.version.as_deref(),
            pinned_version: None,
            last_commit_signed: cached.head_signed,
        })?;
        write()
    })
}

/// Record the resolved commit SHA in the sources lockfile, so composition is
/// bit-reproducible across machines. Warn-only: the subscription is recorded
/// already, and the next sync writes the entry.
fn record_lock_entry(run: &RunContext<'_>, prepared: &PreparedSource) {
    let PreparedSource { spec, cached, .. } = prepared;
    let dir = config_dir(run.cli());
    let recorded = match &cached.last_commit {
        Some(commit) => cfgd_core::update_source_lock_entry(
            &dir,
            cfgd_core::config::SourceLockEntry {
                name: spec.name.clone(),
                url: spec.origin.url.clone(),
                pin_version: spec.sync.pin_version.clone(),
                resolved_ref: cached.resolved_ref.clone(),
                resolved_commit: commit.clone(),
                locked_at: cfgd_core::utc_now_iso8601(),
            },
        ),
        // An entry left by the source this one replaces names another
        // repository's commit.
        None => cfgd_core::remove_source_lock_entry(&dir, &spec.name),
    };
    if let Err(e) = recorded {
        run.printer()
            .status_simple(Role::Warn, super::sources_lock_update_warning(&e));
    }
}

/// The second half of `cfgd source replace`: put the prepared source in the old
/// one's place. The old source's package rows stay under its name, which the new
/// one takes over, so the next full apply uninstalls what the new source no
/// longer declares. Its other rows become local, its content hash and its
/// decisions go, and the `sources[]` element is overwritten where it stands,
/// all or none of it. The lock entry and the checkout follow, warn-only.
pub(super) fn replace_with_prepared(
    run: &RunContext<'_>,
    prepared: &PreparedSource,
) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    let name = &prepared.spec.name;
    let state = open_state_store(cli.state_dir.as_deref(), cli.scope())?;
    let resources = state.managed_resources_by_source(name)?;
    // First because it is the one step that is safe to repeat.
    super::remove::keep_entry_declarations(run, name, &resources)?;
    record_with_config(
        &state,
        prepared,
        || {
            super::remove::keep_all_but_packages(&state, &resources, name)?;
            super::remove::forget_source(&state, name)
        },
        || replace_source_in_config(&cli.config, &prepared.spec),
    )?;

    record_lock_entry(run, prepared);
    let staging = prepared.staging.path();
    let checkout = source_cache_dir(cli)?.join(name);
    let deployed = super::deployed::deployed_paths(&state, &resources)?;
    super::deployed::detach_from_checkout(
        deployed
            .iter()
            .map(String::as_str)
            .filter(|path| !super::deployed::survives_in(Path::new(path), &checkout, staging)),
        &checkout,
        printer,
    );
    publish_checkout(run, prepared)
}

/// Move the staged checkout of a recorded source to its place in the cache.
/// Warn-only: the next sync finds a checkout of another origin, or none, and
/// clones the subscribed one.
fn publish_checkout(run: &RunContext<'_>, prepared: &PreparedSource) -> anyhow::Result<()> {
    let printer = run.printer();
    if let Err(e) = cfgd_core::sources::publish_staged_checkout(
        &source_cache_dir(run.cli())?,
        prepared.staging.path(),
        &prepared.spec.name,
        printer,
    ) {
        printer.status_simple(
            Role::Warn,
            format!(
                "Could not cache the fetched source: {}",
                cfgd_core::output::collapse_to_subject_line(&e)
            ),
        );
    }
    Ok(())
}

/// The second half of `cfgd source add`: record the prepared source in
/// cfgd.yaml, the state store and the lockfile. Returns the `Subscribed`
/// document, which the caller emits.
fn subscribe_prepared(run: &RunContext<'_>, prepared: PreparedSource) -> anyhow::Result<Doc> {
    let cli = run.cli();
    let state = open_state_store(cli.state_dir.as_deref(), cli.scope())?;
    record_with_config(
        &state,
        &prepared,
        || Ok(()),
        || add_source_to_config(&cli.config, &prepared.spec),
    )?;
    record_lock_entry(run, &prepared);
    publish_checkout(run, &prepared)?;
    let PreparedSource { spec, cached, .. } = prepared;
    let manifest = &cached.manifest;

    // No `Profile` row: the manifest render above already showed the profile
    // this subscription activates, under its own `profile:<name>` owner, and a
    // headingless key/value pair restating it cannot be read on its own. The
    // payload below still carries the field.
    Ok(Doc::new()
        .status(Role::Ok, "Subscribed")
        .with_data(serde_json::json!({
            "name": spec.name,
            "url": cfgd_core::display_url(&spec.origin.url),
            "branch": spec.origin.branch,
            "commit": cached.last_commit.as_deref().unwrap_or_default(),
            "profile": spec.subscription.profile,
            "priority": spec.subscription.priority,
            // Additive: the same manifest object `source show` carries, so a
            // consumer scripting a subscription reads what it subscribed TO
            // without a second `source show` call.
            "manifest": super::show::source_manifest_output(manifest),
        })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cfgd_core::output::{OutputFormat, Printer};

    fn base_args(url: &str) -> SourceAddArgs {
        SourceAddArgs {
            url: url.to_string(),
            name: None,
            branch: None,
            source_profile: None,
            accept_recommended: false,
            priority: None,
            opt_in: Vec::new(),
            sync_interval: None,
            auto_apply: false,
            pin_version: None,
            yes: true,
            require_signed_commits: false,
            allow_scripts: false,
        }
    }

    fn cli_for(config: PathBuf) -> Cli {
        let state_dir = Some(config.with_file_name("test-state"));
        Cli {
            config,
            config_explicit: false,
            profile_from_env: false,
            theme_from_env: false,
            profile: None,
            verbose: 0,
            quiet: true,
            no_color: true,
            color: crate::cli::ColorWhen::Auto,
            output: crate::cli::OutputFormatArg(OutputFormat::Table),
            list_envelope: false,
            hints: false,
            no_hints: false,
            theme: None,
            mask_env_values: None,
            migration_policy: None,
            update_policy: None,
            jsonpath: None,
            yes: false,
            state_dir,
            config_dir: None,
            cache_dir: None,
            runtime_dir: None,
            scope_arg: crate::cli::ScopeArg::User,
            command: None,
        }
    }

    fn meta_of(err: &anyhow::Error) -> &crate::cli::CliErrorMeta {
        err.downcast_ref::<crate::cli::CliErrorMeta>()
            .expect("source add handler must return CliErrorMeta")
    }

    #[test]
    fn add_rejects_branch_and_pin_version_together() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cli = cli_for(dir.path().join("cfgd.yaml"));
        let (printer, _cap) = Printer::for_test_doc();

        let mut args = base_args("https://example.com/acme/dev.git");
        args.branch = Some("main".into());
        args.pin_version = Some("v1.0.0".into());

        let err =
            crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_source_add(run, &args))
                .expect_err("branch + pin must be rejected before any clone");
        drop(printer);

        let meta = meta_of(&err);
        assert_eq!(
            meta.error_kind, "branch_pin_conflict",
            "expected branch_pin_conflict, got: {meta:?}"
        );
        assert_eq!(
            meta.name, "dev",
            "error name must be the source name inferred from the URL's final path segment"
        );
    }

    #[test]
    fn add_rejects_pin_version_with_leading_dash() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cli = cli_for(dir.path().join("cfgd.yaml"));
        let (printer, _cap) = Printer::for_test_doc();

        let mut args = base_args("https://example.com/acme/dev.git");
        args.pin_version = Some("--upload-pack=evil".into());

        let err =
            crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_source_add(run, &args))
                .expect_err("dash-leading pin is an argument-injection risk and must be rejected");
        drop(printer);

        let meta = meta_of(&err);
        assert_eq!(
            meta.error_kind, "invalid_pin_version",
            "expected invalid_pin_version, got: {meta:?}"
        );
    }

    #[test]
    fn add_rejects_pin_version_with_leading_whitespace_dash() {
        // The guard trims leading whitespace before the dash check, so a
        // " -flag" pin must also be rejected.
        let dir = tempfile::tempdir().expect("tempdir");
        let cli = cli_for(dir.path().join("cfgd.yaml"));
        let (printer, _cap) = Printer::for_test_doc();

        let mut args = base_args("https://example.com/acme/dev.git");
        args.pin_version = Some("  -x".into());

        let err =
            crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_source_add(run, &args))
                .expect_err("whitespace+dash pin rejected");
        drop(printer);

        assert_eq!(meta_of(&err).error_kind, "invalid_pin_version");
    }

    #[test]
    fn add_rejects_duplicate_source_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_path = dir.path().join("cfgd.yaml");
        // Seed a config that already subscribes to a source named "dev"
        // (the name inferred from the URL below's final path segment).
        std::fs::write(
            &config_path,
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n  sources:\n    - name: dev\n      origin:\n        type: Git\n        url: https://example.com/acme/dev.git\n        branch: main\n",
        )
        .expect("write seed config");
        let cli = cli_for(config_path);
        let (printer, _cap) = Printer::for_test_doc();

        let args = base_args("https://example.com/acme/dev.git");

        let err =
            crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_source_add(run, &args))
                .expect_err("re-adding an existing source name must error before clone");
        drop(printer);

        let meta = meta_of(&err);
        assert_eq!(
            meta.error_kind, "already_exists",
            "expected already_exists, got: {meta:?}"
        );
        assert_eq!(meta.name, "dev");
        assert!(
            meta.message.contains("cfgd source update"),
            "already_exists message must point to 'source update', got: {}",
            meta.message
        );
    }

    #[test]
    fn add_names_a_github_shorthand_the_same_as_its_full_url() {
        // `cfgd source add acme/dev` and `cfgd source add https://github.com/acme/dev`
        // must land on ONE subscription, which is a claim about the inferred
        // name only: `infer_source_name` reads the last path segment, so it
        // answers `dev` either way and this test would pass with no expansion
        // at all. What the expansion itself does to the URL is pinned by
        // `add_hands_the_expanded_shorthand_to_the_source_load` below.
        let dir = tempfile::tempdir().expect("tempdir");
        let config_path = dir.path().join("cfgd.yaml");
        std::fs::write(
            &config_path,
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n  sources:\n    - name: dev\n      origin:\n        type: Git\n        url: https://github.com/acme/dev.git\n        branch: main\n",
        )
        .expect("write seed config");
        let cli = cli_for(config_path);
        let (printer, _cap) = Printer::for_test_doc();

        let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_source_add(run, &base_args("acme/dev"))
        })
        .expect_err("shorthand for an already-subscribed repo must error before clone");
        drop(printer);

        let meta = meta_of(&err);
        assert_eq!(
            meta.error_kind, "already_exists",
            "expected already_exists, got: {meta:?}"
        );
        assert_eq!(meta.name, "dev");
    }

    /// A `cli` whose source cache cannot be created, so `load_source` fails at
    /// its first filesystem step — before any clone, and with no network. That
    /// is the earliest point at which the URL the command resolved becomes
    /// observable: it is carried verbatim in the `load_failed` payload.
    fn cli_with_unusable_cache(dir: &std::path::Path, config: PathBuf) -> Cli {
        std::fs::write(dir.join("blocker"), "not a directory").expect("write blocker file");
        let mut cli = cli_for(config);
        cli.cache_dir = Some(dir.join("blocker").join("cache"));
        cli
    }

    fn load_failed_url(err: &anyhow::Error) -> String {
        let meta = meta_of(err);
        assert_eq!(
            meta.error_kind, "load_failed",
            "expected the load to fail offline, got: {meta:?}"
        );
        meta.extras
            .get("url")
            .and_then(|v| v.as_str())
            .expect("load_failed payload carries the resolved url")
            .to_string()
    }

    #[test]
    #[serial_test::serial]
    fn add_hands_the_expanded_shorthand_to_the_source_load() {
        // The shorthand has to be expanded before `build_source_spec`, or the
        // subscription is recorded against a string git cannot clone. The
        // `load_failed` payload reports the URL that reached the load, so
        // dropping the expansion flips this assertion.
        //
        // `acme/dev` is resolved against the process CWD, which is global and
        // which its negative sibling below moves into a directory holding a
        // real `acme/dev`. Unserialized, the two overlap and this test reads
        // the other one's world: the shorthand resolves to a local path, no
        // expansion happens, and a correct build goes red. Both the guard and
        // the `serial` are the fix — a guard alone only excludes other serial
        // tests, and `serial` alone leaves the answer to whatever the suite was
        // started from.
        let dir = tempfile::tempdir().expect("tempdir");
        let _cwd = cfgd_core::test_helpers::CwdGuard::set(dir.path()).expect("cwd guard");
        let cli = cli_with_unusable_cache(dir.path(), dir.path().join("cfgd.yaml"));
        let (printer, _cap) = Printer::for_test_doc();

        let mut args = base_args("acme/dev");
        args.name = Some("shorthand".into());

        let err =
            crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_source_add(run, &args))
                .expect_err("an uncreatable source cache fails the load before any clone");
        drop(printer);

        assert_eq!(
            load_failed_url(&err),
            "https://github.com/acme/dev.git",
            "the shorthand must reach the source load already expanded"
        );
    }

    #[test]
    #[serial_test::serial]
    fn add_keeps_an_existing_relative_path_out_of_github() {
        // The same value, with a directory of that name on disk: it means the
        // directory, and `source add` says so instead of silently subscribing
        // to a stranger's github.com/acme/dev.
        let dir = tempfile::tempdir().expect("tempdir");
        let _cwd = cfgd_core::test_helpers::CwdGuard::set(dir.path()).expect("cwd guard");
        std::fs::create_dir_all(dir.path().join("acme").join("dev")).expect("create local repo");
        let cli = cli_with_unusable_cache(dir.path(), dir.path().join("cfgd.yaml"));
        let (printer, _cap) = Printer::for_test_doc();

        let mut args = base_args("acme/dev");
        args.name = Some("on-disk".into());

        let err =
            crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_source_add(run, &args))
                .expect_err("a local path is not a valid source origin");
        drop(printer);

        assert_eq!(
            load_failed_url(&err),
            "acme/dev",
            "an existing relative path must never be expanded into a GitHub URL"
        );
        assert!(
            meta_of(&err).message.contains("local path"),
            "the failure must name what the user actually pointed at, got: {}",
            meta_of(&err).message
        );
    }

    #[test]
    fn add_explicit_name_overrides_inferred_for_duplicate_check() {
        // With --name set, the duplicate check keys off the explicit name, not
        // the URL-inferred one.
        let dir = tempfile::tempdir().expect("tempdir");
        let config_path = dir.path().join("cfgd.yaml");
        std::fs::write(
            &config_path,
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n  sources:\n    - name: custom\n      origin:\n        type: Git\n        url: https://example.com/acme/dev.git\n        branch: main\n",
        )
        .expect("write seed config");
        let cli = cli_for(config_path);
        let (printer, _cap) = Printer::for_test_doc();

        let mut args = base_args("https://example.com/acme/dev.git");
        args.name = Some("custom".into());

        let err =
            crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_source_add(run, &args))
                .expect_err("duplicate explicit name must error");
        drop(printer);

        let meta = meta_of(&err);
        assert_eq!(meta.error_kind, "already_exists");
        assert_eq!(
            meta.name, "custom",
            "duplicate check must use the explicit --name"
        );
    }
}
