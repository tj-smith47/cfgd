use super::*;
use crate::PathDisplayExt;

// --- Sync Handler ---

/// Returns true if changes were detected during sync.
///
/// Async because state mutation goes through `tokio::sync::Mutex`. The
/// blocking git operations (pull/push) are dispatched via `spawn_blocking`
/// internally so callers may invoke `handle_sync` from any async context
/// without deadlock risk.
///
/// `subscribed` is `None` for the user's own config repository, whose commits are
/// the user's.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_sync(
    repo_path: &Path,
    auto_pull: bool,
    auto_push: bool,
    source_name: &str,
    state: &Arc<Mutex<DaemonState>>,
    require_signed_commits: bool,
    allow_unsigned: bool,
    subscribed: Option<&Subscribed>,
) -> bool {
    let timestamp = crate::utc_now_iso8601();
    let mut changes = false;
    let mut pulled_to: Option<String> = None;
    let mut push_blocked = false;
    let mut step_reported = false;

    // Ahead of the pull: an edit to a file the remote changed too is merged as
    // a commit, where an uncommitted one would have the pull refused each time.
    if auto_push {
        let repo = repo_path.to_path_buf();
        // long-line-ok: a hatch is read off its own line, so it cannot wrap
        // spawn-blocking-ok: closure resolves no home paths (git op on an explicit repo path)
        match tokio::task::spawn_blocking(move || git_auto_commit(&repo)).await {
            Ok(Ok(true)) => tracing::debug!("sync: committed local changes"),
            Ok(Ok(false)) => {}
            Ok(Err(e)) => {
                tracing::warn!(error = %crate::output::collapse_to_subject_line(&e), "sync: could not commit local changes");
            }
            Err(e) => tracing::error!(error = %e, "sync: commit task panicked"),
        }
    }

    if auto_pull {
        let repo = repo_path.to_path_buf();
        // libgit2 credential fallback discovers ~/.ssh keys via home_dir_var, so the
        // test-home override must survive the thread hop
        let source = subscribed.map(|to| (source_name.to_string(), to.config_dir.clone()));
        let pull_result = crate::spawn_blocking_with_test_home(move || match &source {
            Some((name, config_dir)) => git_pull_source(&repo, name, config_dir),
            None => git_pull_sync(&repo),
        })
        .await;
        match pull_result {
            Ok(PullOutcome::Moved(movement)) => {
                // Verify signature on new HEAD after pull if required
                if require_signed_commits && !allow_unsigned {
                    let src = source_name.to_string();
                    let repo = repo_path.to_path_buf();
                    // long-line-ok: a hatch is read off its own line, so it cannot wrap
                    // spawn-blocking-ok: closure resolves no home paths (git op on an explicit repo path)
                    let verify_result = tokio::task::spawn_blocking(move || {
                        crate::sources::verify_head_signature(&src, &repo)
                    })
                    .await;
                    match verify_result {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => {
                            tracing::error!(
                                source = %source_name,
                                error = %crate::output::collapse_to_subject_line(&e),
                                "sync: signature verification failed after pull"
                            );
                            let edits = if subscribed.is_some() {
                                crate::sources::LocalEdits::Discard
                            } else {
                                crate::sources::LocalEdits::Keep
                            };
                            put_back(source_name, repo_path, &movement.from, edits).await;
                            // Don't treat this as "changes" — the content is untrusted
                            return false;
                        }
                        Err(e) => {
                            tracing::error!(
                                source = %source_name,
                                error = %e,
                                "sync: signature verification task panicked"
                            );
                            return false;
                        }
                    }
                }
                if let Some(to) = subscribed {
                    let judge = Arc::clone(&to.judge);
                    let judged = crate::spawn_blocking_with_test_home(move || judge()).await;
                    let refusal = match judged {
                        Ok(Ok(())) => None,
                        Ok(Err(e)) => Some(crate::output::collapse_to_subject_line(&e)),
                        Err(e) => Some(format!("the check of it panicked: {e}")),
                    };
                    if let Some(reason) = refusal {
                        tracing::error!(
                            source = %source_name,
                            commit = %crate::short_commit(&movement.to),
                            reason = %reason,
                            "sync: pulled commit refused, no apply would accept it"
                        );
                        let edits = crate::sources::LocalEdits::Discard;
                        put_back(source_name, repo_path, &movement.from, edits).await;
                        return false;
                    }
                }
                // The log stream carries no theme — it is written with ANSI
                // off, to journald or to a file — so the relationship glyph is
                // the default arrow rather than a preset's override.
                let theme = crate::output::Theme::default();
                // `source` before the name: a source called `local` reads as an
                // adverb otherwise ("pulled locally, a → b"), and every sibling
                // line on this stream marks its subject the same way.
                tracing::info!(
                    "sync: pulled source {source_name} {} {} {}",
                    crate::short_commit(&movement.from),
                    theme.arrow(),
                    crate::short_commit(&movement.to)
                );
                pulled_to = Some(movement.to);
                changes = true;
            }
            Ok(PullOutcome::UpToDate) => tracing::debug!("sync: already up to date"),
            // A config directory under no version control has no remote to be
            // out of date with, so there is nothing to warn about — and this
            // leg runs on a timer, so a warning here repeats forever.
            Ok(PullOutcome::NotARepository) => {
                tracing::debug!(source = %source_name, "sync: source is not a git repository");
            }
            Ok(PullOutcome::Failed(e)) if e.kind == PullFailureKind::Unapproved => tracing::warn!(
                source = %source_name,
                reason = %crate::output::collapse_to_subject_line(&e),
                "sync: source kept at its approved commit, run `cfgd sync` to review the new one"
            ),
            Ok(PullOutcome::Failed(e)) if e.kind == PullFailureKind::ApprovalUnread => {
                tracing::warn!(
                    source = %source_name,
                    reason = %crate::output::collapse_to_subject_line(&e),
                    "sync: source kept at its current commit, the new one could not be checked against the permissions you approved"
                )
            }
            Ok(PullOutcome::Failed(e)) => {
                step_reported = warn_manual_pull(source_name, repo_path, &e, false);
                if !step_reported {
                    tracing::warn!(error = %crate::output::collapse_to_subject_line(&e), "sync: pull failed");
                }
                push_blocked = e.kind.blocks_push();
            }
            Err(e) => tracing::error!(error = %e, "sync: pull task panicked"),
        }
    }

    if auto_push && push_blocked {
        // The row naming a manual pull already says that nothing was pushed.
        if !step_reported {
            tracing::warn!(
                source = %source_name,
                "sync: nothing was pushed, because the pull before it was refused"
            );
        }
    } else if auto_push {
        let repo = repo_path.to_path_buf();
        // libgit2 credential fallback discovers ~/.ssh keys via home_dir_var, so the
        // test-home override must survive the thread hop
        match crate::spawn_blocking_with_test_home(move || git_push_unpushed(&repo, auto_pull))
            .await
        {
            Ok(report) => {
                if let Some(movement) = report.moved {
                    pulled_to = Some(movement.to);
                    changes = true;
                }
                match report.outcome {
                    Ok(true) => tracing::info!("sync: pushed source {source_name} to remote"),
                    Ok(false) => tracing::debug!("sync: nothing to push"),
                    Err(e) => {
                        let step_reported = matches!(
                            &e,
                            PushFailure::Reconcile(refused)
                                if warn_manual_pull(source_name, repo_path, refused, pulled_to.is_some())
                        );
                        if !step_reported {
                            tracing::warn!(
                                error = %crate::output::collapse_to_subject_line(&e),
                                "sync: push failed"
                            );
                        }
                    }
                }
            }
            Err(e) => tracing::error!(error = %e, "sync: push task panicked"),
        }
    }

    {
        let mut st = state.lock().await;
        st.last_sync = Some(timestamp.clone());
        for s in &mut st.sources {
            if s.name == source_name {
                s.last_sync = Some(timestamp.clone());
                if let Some(commit) = &pulled_to {
                    s.last_commit = Some(commit.clone());
                }
            }
        }
    }

    changes
}

/// What the daemon asks of a subscribed source's commit before it keeps it.
#[derive(Clone)]
pub(crate) struct Subscribed {
    /// Holds the `sources.lock` that records what the user approved.
    pub(super) config_dir: PathBuf,
    /// Whether an apply would accept the commit the checkout is at now.
    pub(super) judge: Arc<dyn Fn() -> Result<()> + Send + Sync>,
}

/// Judge the commit the cached checkout of `name` is at the way `cfgd sync` does.
/// A judgement that cannot be made is a refusal, and the next sync asks again.
#[allow(clippy::too_many_arguments)]
pub(super) fn judge_pulled(
    name: &str,
    hooks: &dyn DaemonHooks,
    config_path: &Path,
    profile_override: Option<&config::ProfileOverride>,
    state_dir: Option<&Path>,
    cache_dir: Option<&Path>,
    scope: crate::Scope,
    printer: &Printer,
) -> Result<()> {
    let cfg = config::load_config(config_path)?;
    let Some(spec) = cfg.spec.sources.iter().find(|spec| spec.name == name) else {
        return Ok(());
    };
    let config_dir = config_path.parent().unwrap_or_else(|| Path::new("."));
    let db = daemon_state_db(state_dir, scope);
    let local = config::read_selection(&cfg.spec, profile_override, db.as_deref(), config_path)
        .name
        .and_then(|name| config::resolve_profile(&name, &profiles_dir_for(config_path)).ok());
    let cache = crate::resolve_cache_dir(cache_dir, scope)?.join("sources");
    let mut mgr = crate::sources::SourceManager::new(&cache);
    mgr.set_allow_unsigned(cfg.spec.security_effective().allow_unsigned);
    mgr.set_config_dir(config_dir);
    let quiet = printer.at_verbosity(crate::output::Verbosity::Quiet);
    mgr.load_source_cached(spec, &quiet)?;
    let judge = super::daemon_judge(&cfg, config_dir, hooks, state_dir, scope, cache_dir)?;
    crate::source_judge::AcceptedSources::read(&cfg.spec.sources, &cache, local.as_ref())
        .accept(&judge, &mgr, spec)
        .map(drop)
}

/// Return the checkout to `accepted` after a pull moved it to a commit cfgd
/// refuses: the reconcile that follows composes whatever commit is on disk.
async fn put_back(
    source_name: &str,
    repo_path: &Path,
    accepted: &str,
    edits: crate::sources::LocalEdits,
) {
    let repo = repo_path.to_path_buf();
    let commit = accepted.to_string();
    // long-line-ok: a hatch is read off its own line, so it cannot wrap
    // spawn-blocking-ok: closure resolves no home paths (git op on an explicit repo path)
    let rolled_back = tokio::task::spawn_blocking(move || {
        crate::sources::reset_checkout_to(&repo, &commit, edits)
    })
    .await;
    match rolled_back {
        Ok(Ok(())) => tracing::warn!(
            source = %source_name,
            commit = %crate::short_commit(accepted),
            "sync: rolled the checkout back to the last accepted commit"
        ),
        Ok(Err(msg)) => tracing::error!(
            source = %source_name,
            error = %crate::output::collapse_to_subject_line(&msg),
            "sync: could not roll the checkout back off the refused commit"
        ),
        Err(e) => tracing::error!(
            source = %source_name,
            error = %e,
            "sync: rollback task panicked"
        ),
    }
}

/// Log the one row a sync gives a refusal that a `git pull` by hand settles,
/// naming that pull, and say whether `failure` is one. `pulled` says the branch
/// moved earlier in the same sync.
fn warn_manual_pull(
    source_name: &str,
    repo_path: &Path,
    failure: &PullFailure,
    pulled: bool,
) -> bool {
    let place = repo_path.display().to_string();
    let Some(step) = failure.kind.manual_pull(&place, repo_path) else {
        return false;
    };
    let held = if pulled { "pushed" } else { "pulled or pushed" };
    tracing::warn!(
        source = %source_name,
        reason = %crate::output::collapse_to_subject_line(failure),
        "sync: nothing was {held}, run {step}"
    );
    true
}

// --- Version Check Handler ---

/// Policy-driven self-update check for the daemon's periodic version tick.
///
/// The daemon is non-interactive, so the policy collapses to: `Manual` skips
/// the check entirely; `Auto` downloads + installs the update and restarts the
/// daemon; `Notify` and `Prompt` both surface a desktop notification (once per
/// version) without applying — `Prompt` degrades to notify because there is no
/// TTY to confirm against in the background.
///
/// Async because state mutation goes through `tokio::sync::Mutex` and the
/// blocking HTTP/install work is dispatched via `spawn_blocking` internally.
pub(crate) async fn handle_version_check(
    update_cfg: &config::UpdateConfig,
    state: &Arc<Mutex<DaemonState>>,
    notifier: &Arc<Notifier>,
    cfgd_version: &str,
) {
    use crate::config::UpdatePolicy;
    use crate::upgrade::UpdateAction;

    let policy = update_cfg.policy;
    let interval = crate::upgrade::resolved_interval(update_cfg);
    let now = crate::unix_secs_now();

    // Interval/Manual-gate first so a Manual policy or within-interval tick is a
    // no-op with no network call (the pump cadence is the upper bound; the
    // persisted timestamp gates across daemon restarts).
    if !crate::upgrade::should_check(policy, interval, now, crate::upgrade::last_checked_secs()) {
        tracing::debug!(
            ?policy,
            "daemon: version check gated (Manual or within interval)"
        );
        return;
    }

    tracing::info!("daemon: checking for cfgd updates");

    let channel = update_cfg.channel_effective().to_string();
    let version_for_check = cfgd_version.to_string();
    let check_result = crate::spawn_blocking_with_test_home(move || {
        crate::upgrade::check_latest(&version_for_check, None, &channel, None)
    })
    .await;

    crate::upgrade::record_check_at(now);

    let check = match check_result {
        Ok(Ok(c)) => c,
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "daemon: version check failed");
            return;
        }
        Err(e) => {
            tracing::error!(error = %e, "daemon: version check task panicked");
            return;
        }
    };

    if !check.update_available {
        tracing::debug!(version = %check.current, "daemon: cfgd is up to date");
        // Binary current → the consolidated skill-stale surface may apply.
        // It only runs when no binary update is pending, so the two surfaces
        // can never both fire.
        surface_stale_skills(update_cfg, state, notifier, cfgd_version).await;
        return;
    }

    let version_str = check.latest.to_string();
    tracing::debug!(current = %check.current, latest = %check.latest, "daemon: update available");
    tracing::info!(
        "daemon: update available — {} is newer than {}",
        check.latest,
        check.current
    );

    // Binary update pending → binary surface only (rule 1 suppresses the skill
    // surface). The Auto apply path's ride-along refreshes user-scope skills in
    // the same action via `install_release`.
    match crate::upgrade::resolve_action(policy, false, false) {
        UpdateAction::Apply if policy == UpdatePolicy::Auto => {
            apply_daemon_update(
                update_cfg,
                &check,
                &version_str,
                state,
                notifier,
                cfgd_version,
            )
            .await;
        }
        // Interactive Prompt cannot apply in the daemon; resolve_action already
        // degraded a non-interactive Prompt to Surface, so this arm only covers
        // the defensive case — surface rather than silently apply.
        UpdateAction::Apply | UpdateAction::Surface => {
            notify_update_available(&check, &version_str, state, notifier).await;
        }
        UpdateAction::Skip => {}
    }
}

/// Surface an available update via the notifier, deduped so the daemon notifies
/// at most once per version (tracked in `state.update_available`).
async fn notify_update_available(
    check: &crate::upgrade::UpdateCheck,
    version_str: &str,
    state: &Arc<Mutex<DaemonState>>,
    notifier: &Arc<Notifier>,
) {
    let already_notified = {
        let mut st = state.lock().await;
        let already = st.update_available.as_deref() == Some(version_str);
        st.update_available = Some(version_str.to_string());
        already
    };

    if !already_notified {
        notifier.notify(
            "cfgd: update available",
            &format!(
                "Version {} is available (current: {}). Run `cfgd upgrade` to update.",
                version_str, check.current
            ),
        );
    }
}

/// Emit the consolidated skill-stale surface in the daemon when the binary is
/// current. The decision + effectful orchestration (the scope table,
/// `Auto` refresh → re-aggregate → project-only remainder) is single-sourced in
/// [`run_standalone_skill_action`](crate::upgrade::run_standalone_skill_action);
/// this function only renders the returned outcome via the notifier:
///
/// * **Auto / Inherit→Auto** → user-scope already re-rendered; a project-only
///   remainder is notified (project-scope is never written).
/// * **Notify / Prompt** → one consolidated notifier message covering both
///   scopes (`Prompt` cannot prompt in the daemon, so it surfaces like `Notify`
///   per the "≤1 surface" rule).
/// * **Manual** → silent.
///
/// Deduped via `state.skills_stale_notified` so the notice fires at most once per
/// distinct staleness signature, not on every check tick.
async fn surface_stale_skills(
    update_cfg: &config::UpdateConfig,
    state: &Arc<Mutex<DaemonState>>,
    notifier: &Arc<Notifier>,
    cfgd_version: &str,
) {
    use crate::upgrade::StandaloneSkillOutcome;

    // Binary is current here (caller gates on `!update_available`), so
    // binary_available is false and rule 3 governs.
    if let StandaloneSkillOutcome::NoticeNeeded(staleness) =
        crate::upgrade::run_standalone_skill_action(update_cfg, false, cfgd_version)
    {
        notify_stale_skills_once(staleness, state, notifier).await;
    }
}

/// Send the consolidated skill-stale notifier message, deduped per distinct
/// staleness signature via `state.skills_stale_notified`. Async like
/// [`notify_update_available`] so the dedup bookkeeping runs under
/// `.lock().await` and is never skipped on lock contention.
async fn notify_stale_skills_once(
    staleness: crate::upgrade::SkillStaleness,
    state: &Arc<Mutex<DaemonState>>,
    notifier: &Arc<Notifier>,
) {
    let signature = format!("user:{},project:{}", staleness.user, staleness.project);
    let already_notified = {
        let mut st = state.lock().await;
        let already = st.skills_stale_notified.as_deref() == Some(signature.as_str());
        st.skills_stale_notified = Some(signature);
        already
    };
    if !already_notified {
        notifier.notify(
            "cfgd: skills are stale",
            &crate::upgrade::consolidated_skill_stale_message(staleness),
        );
    }
}

/// Download, verify, and install an available update under `Auto` policy, then
/// restart the daemon so the new binary takes over. Records the version in
/// `state.update_available` so a failed install still surfaces once.
async fn apply_daemon_update(
    update_cfg: &config::UpdateConfig,
    check: &crate::upgrade::UpdateCheck,
    version_str: &str,
    state: &Arc<Mutex<DaemonState>>,
    notifier: &Arc<Notifier>,
    cfgd_version: &str,
) {
    let Some(release) = check.release.clone() else {
        tracing::warn!("daemon: auto-update release info unavailable — surfacing instead");
        notify_update_available(check, version_str, state, notifier).await;
        return;
    };

    // Clone to cross the spawn_blocking boundary; the shared apply path runs the
    // user-scope skill ride-along gated by this config's effective skills policy.
    let cfg = update_cfg.clone();
    let running_version = cfgd_version.to_string();
    let install = crate::spawn_blocking_with_test_home(move || {
        let asset = crate::upgrade::find_asset_for_platform(&release)?;
        // Shared apply path: install + invalidate cache + ride-along skill
        // refresh + restart a running daemon onto the new binary (one owner of
        // that ordering invariant).
        crate::upgrade::install_release(&release, asset, false, &cfg, &running_version, None)
    })
    .await;

    match install {
        Ok(Ok(applied)) => {
            tracing::debug!(
                version = %version_str,
                daemon_terminated = applied.daemon_terminated,
                "daemon: auto-update installed",
            );
            tracing::info!("daemon: auto-update installed {version_str}");
            let restart_note = if applied.daemon_terminated {
                "; daemon stopped to pick up the new binary."
            } else {
                "."
            };
            notifier.notify(
                "cfgd: updated",
                &format!("Auto-updated to {version_str}{restart_note}"),
            );
        }
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "daemon: auto-update install failed — surfacing instead");
            notify_update_available(check, version_str, state, notifier).await;
        }
        Err(e) => {
            tracing::error!(error = %e, "daemon: auto-update task panicked");
        }
    }
}

// --- Compliance Snapshot Handler ---

/// Whether a freshly collected snapshot repeats the stored one, and so must not
/// be appended.
///
/// The whole reason `compliance history` is a record of changes rather than of
/// ticks. It holds only because the digest on both sides excludes the
/// collection timestamp (see `compliance::snapshot_content_hash`) — while it
/// covered the stored bytes verbatim this was never true, and the daemon
/// appended a row every tick.
pub(super) fn compliance_snapshot_unchanged(latest_hash: Option<&str>, fresh_hash: &str) -> bool {
    latest_hash == Some(fresh_hash)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_compliance_snapshot(
    config_path: &Path,
    profile_override: Option<&crate::config::ProfileOverride>,
    hooks: &dyn DaemonHooks,
    compliance_cfg: &config::ComplianceConfig,
    state_dir_override: Option<&Path>,
    cache_dir_override: Option<&Path>,
    scope: crate::Scope,
    printer: &crate::output::Printer,
) -> Option<crate::compliance::ComplianceSnapshot> {
    tracing::info!("daemon: running compliance snapshot");

    let cfg = match config::load_config(config_path) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(error = %e, "daemon: compliance config load failed");
            return None;
        }
    };

    let config_dir = config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let profiles_dir = config_dir.join("profiles");
    let profile_name = super::daemon_profile(
        "compliance",
        config_path,
        &cfg,
        profile_override,
        state_dir_override,
        scope,
    )?;

    let local_resolved = match config::resolve_profile(&profile_name, &profiles_dir) {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, "daemon: compliance profile resolution failed");
            return None;
        }
    };

    // Compose with sources CACHE-ONLY so the daemon-stored snapshot reflects the
    // same source-composed desired state every other surface does, without
    // touching the network in the compliance tick.
    //
    // FAIL-CLOSED: a real compose error (malformed cached manifest, failed
    // signature) skips this snapshot, since a degraded local-only picture would
    // falsely report source-delivered resources as missing. Mirrors the
    // resolve_profile arm above (error + return). A benign never-synced
    // cache-miss is a warn+skip inside the resolver that returns no Err, so it
    // still snapshots local-only.
    //
    // Report mode: a source that breaks a security constraint is a violation
    // this snapshot records, the way `cfgd compliance` records it, so the
    // machine reporting it is the one the fleet sees out of compliance.
    let printer = printer.at_verbosity(crate::output::Verbosity::Quiet);
    let composed = super::compose_daemon_desired_state(
        &cfg,
        &config_dir,
        &local_resolved,
        &printer,
        scope,
        cache_dir_override,
        crate::composition::ConstraintMode::Report,
    )
    .and_then(|composed| {
        composed.judged(
            &cfg,
            &config_dir,
            hooks,
            state_dir_override,
            scope,
            cache_dir_override,
        )
    });
    let (mut resolved, source_module_roots, constraint_violations) = match composed {
        Ok(composed) => (
            composed.resolved,
            composed.source_module_roots,
            composed.constraint_violations,
        ),
        Err(e) => {
            tracing::error!(
                error = %crate::output::collapse_to_subject_line(&e),
                "compliance: source composition failed — skipping snapshot to avoid recording a degraded desired state"
            );
            return None;
        }
    };

    // A manifest that cannot be read would leave its packages out of the
    // snapshot, which then reports them as undeclared; `cfgd compliance`
    // refuses the same snapshot.
    if let Err(e) = hooks.resolve_manifest_packages(&config_dir, &mut resolved.merged) {
        tracing::error!(
            error = %e,
            "compliance: a package manifest could not be read — skipping snapshot"
        );
        return None;
    }

    let mut registry = hooks.build_registry(&cfg);
    hooks.extend_registry_custom_managers(&mut registry, &resolved.merged.packages);

    // Opened before the snapshot collect (not just before the store write) so
    // `collect_package_checks` can thread the same connection through
    // `PackageContext` instead of a manager opening its own second one.
    let store = match state_dir_override {
        Some(d) => match StateStore::open_in_dir(d) {
            Ok(s) => s,
            Err(e) => {
                tracing::error!(error = %e, "daemon: compliance state store error");
                return None;
            }
        },
        // Startup materializes the scope default, so `None` means that
        // resolution failed; re-derive for the SAME scope rather than the
        // user default, or a system-scope daemon's compliance snapshot would
        // read (and write) the per-user store.
        None => match StateStore::open_default_for(scope) {
            Ok(s) => s,
            Err(e) => {
                tracing::error!(error = %e, "daemon: compliance state store error");
                return None;
            }
        },
    };

    let pkg_cx = PackageContext::new(&printer, &store);

    // Resolve the profile's modules (incl. source-delivered roots) so module
    // files/packages/system appear in the daemon-stored snapshot, matching the CLI
    // compliance surface.
    //
    // FAIL-CLOSED like the composition above: a snapshot taken without the
    // modules would record a machine that declares none of them. The one module
    // left out is the one a constraint violation in this snapshot names.
    let (resolved_modules, _) = match super::resolve_reported_modules(
        &registry,
        &resolved.merged.modules,
        &config_dir,
        &source_module_roots,
        Some(&pkg_cx),
        &printer,
        scope,
        cache_dir_override,
    ) {
        Ok(modules) => modules,
        Err(e) => {
            tracing::error!(
                error = %crate::output::collapse_to_subject_line(&e),
                "compliance: module resolution failed — skipping snapshot"
            );
            return None;
        }
    };

    // Wire a content-aware file manager when this binary provides one. The
    // workstation agent does; absent it (default hook), daemon file checks stay
    // existence + permissions only (honest degradation), while the daemon's own
    // drift action is already content + module aware via the reconcile plan.
    let whole = match crate::reconciler::WholeFiles::of(
        Some(&store),
        &config_dir,
        registry.default_file_strategy,
        &resolved,
        &resolved_modules,
    ) {
        Ok(whole) => whole,
        Err(e) => {
            tracing::error!(error = %e, "compliance: the declared files conflict — skipping snapshot");
            return None;
        }
    };
    match hooks.build_file_manager(&config_dir, &resolved, whole) {
        Ok(fm) => registry.file_manager = fm,
        Err(e) => {
            tracing::warn!(error = %e, "daemon: compliance file manager build failed — file checks degrade to existence + permissions");
        }
    }

    let source_names: Vec<String> = std::iter::once(LOCAL_LAYER.to_string())
        .chain(cfg.spec.sources.iter().map(|s| s.name.clone()))
        .collect();

    let snapshot = match crate::compliance::collect_snapshot(
        &profile_name,
        &resolved.merged,
        &resolved_modules,
        &config_dir,
        &registry,
        &compliance_cfg.scope,
        &source_names,
        &printer,
        &store,
        None,
        &constraint_violations,
    ) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(error = %e, "daemon: compliance snapshot collection failed");
            return None;
        }
    };

    persist_compliance_snapshot(&store, &snapshot, compliance_cfg);
    Some(snapshot)
}

/// Store a collected snapshot when it differs from the newest stored one,
/// export it when configured, and prune rows past the retention.
fn persist_compliance_snapshot(
    store: &StateStore,
    snapshot: &crate::compliance::ComplianceSnapshot,
    compliance_cfg: &config::ComplianceConfig,
) {
    // Hash through the store's own derivation, so this comparison is against
    // the value a CLI-written row holds.
    let hash = match crate::compliance::snapshot_content_hash(snapshot) {
        Ok((_, h)) => h,
        Err(e) => {
            tracing::error!(error = %e, "daemon: compliance snapshot serialization failed");
            return;
        }
    };

    // Only store if state actually changed
    let latest_hash = match store.latest_compliance_hash() {
        Ok(h) => h,
        Err(e) => {
            tracing::warn!(error = %e, "daemon: compliance failed to query latest hash");
            None
        }
    };

    if compliance_snapshot_unchanged(latest_hash.as_deref(), &hash) {
        tracing::debug!("daemon: compliance unchanged, skipping snapshot");
        return;
    }

    // Store the new snapshot
    if let Err(e) = store.store_compliance_snapshot(snapshot) {
        tracing::error!(error = %e, "daemon: compliance failed to store snapshot");
        return;
    }

    tracing::debug!(
        compliant = snapshot.summary.compliant,
        warning = snapshot.summary.warning,
        violation = snapshot.summary.violation,
        "daemon: compliance snapshot stored"
    );
    tracing::info!(
        "daemon: compliance snapshot stored — {}",
        snapshot.summary.counts_line()
    );

    // Export if configured
    match crate::compliance::export_snapshot_to_file(snapshot, &compliance_cfg.export) {
        Ok(file_path) => {
            tracing::info!(
                "daemon: compliance snapshot exported to {}",
                file_path.posix()
            );
        }
        Err(e) => {
            tracing::error!(error = %e, "daemon: compliance failed to export snapshot");
            return;
        }
    }

    // Prune old snapshots based on retention
    if let Ok(retention_dur) = crate::parse_duration_str(&compliance_cfg.retention) {
        let cutoff_secs = crate::unix_secs_now().saturating_sub(retention_dur.as_secs());
        let cutoff_str = crate::unix_secs_to_iso8601(cutoff_secs);
        match store.prune_compliance_snapshots(&cutoff_str) {
            Ok(deleted) if deleted > 0 => {
                tracing::info!(
                    "daemon: pruned {} old compliance {}",
                    deleted,
                    crate::plural_noun(deleted, "snapshot")
                );
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(error = %e, "daemon: compliance failed to prune snapshots");
            }
        }
    }
}
