use super::*;
use crate::cli::output_types::SourceOutcome;
use cfgd_core::output::{Doc, OwnerLabel, Printer, Role};

/// Build the `source update <name>` not-found error. Carries the typed
/// `SourceError::NotFound` in the chain so the exit-code downcast in `main.rs`
/// resolves to ExitCode::NotFound (6); the attached CliErrorMeta drives the
/// stable `{"error":"not_found",...}` payload.
fn source_not_found_error(name: &str) -> anyhow::Error {
    crate::cli::cli_error_ctx(
        cfgd_core::errors::CfgdError::Source(cfgd_core::errors::SourceError::NotFound {
            name: name.to_string(),
        })
        .into(),
        name,
        "not_found",
        format!("Source '{}' not found", name),
        serde_json::json!({}),
    )
}

/// Where one source's rows go.
///
/// A run naming a single source is headed `Update source:team`, the spelling
/// every other single-subject `source` verb uses — so an owner section under
/// that heading would write `source:team` twice, two lines apart. A run over
/// every subscribed source is headed with the plural and needs the owner
/// heading to say which rows belong to which source.
struct SourceRows<'a> {
    printer: &'a Printer,
    section: Option<&'a cfgd_core::output::SectionGuard<'a>>,
}

impl SourceRows<'_> {
    fn status_simple(&self, role: Role, subject: impl Into<String>) {
        match self.section {
            Some(section) => {
                section.status_simple(role, subject);
            }
            None => self.printer.status_simple(role, subject),
        }
    }

    fn status(
        &self,
        role: Role,
        subject: impl Into<String>,
    ) -> cfgd_core::output::status_builder::StatusBuilder<'_> {
        match self.section {
            Some(section) => section.status(role, subject),
            None => self.printer.status(role, subject),
        }
    }

    fn hint(&self, text: impl Into<cfgd_core::output::HintCommands>) {
        match self.section {
            Some(section) => {
                section.hint(text);
            }
            None => self.printer.hint(text),
        }
    }

    fn section(&self, name: impl Into<String>) -> cfgd_core::output::SectionGuard<'_> {
        match self.section {
            Some(section) => section.section(name),
            None => self.printer.section(name),
        }
    }
}

/// The subscription knobs `source update` can set beside its fetch. `None` is
/// "the caller said nothing about this knob", which has to stay distinct from
/// `Some(false)`: a stored `true` must survive an ordinary `cfgd source update`.
#[derive(Default, Clone, Copy)]
pub struct SubscriptionEdits {
    pub require_signed_commits: Option<bool>,
    pub allow_scripts: Option<bool>,
}

impl SubscriptionEdits {
    fn entries(&self) -> Vec<(&'static str, bool)> {
        [
            ("requireSignedCommits", self.require_signed_commits),
            ("allowScripts", self.allow_scripts),
        ]
        .into_iter()
        .filter_map(|(key, value)| value.map(|v| (key, v)))
        .collect()
    }

    /// Whether the edits turn knobs off and nothing else. Such an update is
    /// done once the config records it, whatever its fetch comes to.
    fn only_turn_off(&self) -> bool {
        let asked = self.entries();
        !asked.is_empty() && asked.iter().all(|(_, on)| !on)
    }

    /// The source as this update fetches and composes it: under the script
    /// permission it writes, and without a signature demand it takes away. A
    /// demand it adds waits for the next fetch.
    fn judged(&self, source: &config::SourceSpec, named: bool) -> config::SourceSpec {
        let mut judged = source.clone();
        if named {
            let knobs = &mut judged.subscription;
            knobs.allow_scripts = self.allow_scripts.unwrap_or(knobs.allow_scripts);
            knobs.require_signed_commits &= self.require_signed_commits != Some(false);
        }
        judged
    }
}

/// Write the asked-for subscription knobs into `cfgd.yaml` and report back what
/// the tree actually holds afterwards.
///
/// The block is created when it is absent or `null` — every
/// `SubscriptionSpec` field is `#[serde(default)]` and the rewrite path prunes
/// an empty mapping, so a source legitimately carries no `subscription:` key at
/// all, and a hand-written `subscription:` with no children parses to `null`.
/// Any other shape is refused naming what the entry holds, since overwriting it
/// would discard whatever the author put there.
///
/// The return value is READ BACK out of the tree that is about to be written,
/// never echoed from `asked`: the success line and the `-o json` payload may
/// only report a demand the file really records.
fn write_subscription_knobs(
    config_path: &Path,
    name: &str,
    asked: &[(&'static str, bool)],
) -> anyhow::Result<Vec<(&'static str, bool)>> {
    let mut written = Vec::new();
    with_source_config(config_path, name, |source_entry| {
        let subscription = subscription_mapping_mut(source_entry, config_path, name)?;
        for (k, v) in asked {
            subscription.insert(
                serde_yaml::Value::String((*k).into()),
                serde_yaml::Value::Bool(*v),
            );
        }
        written = asked
            .iter()
            .filter_map(|(k, _)| {
                subscription
                    .get(serde_yaml::Value::String((*k).into()))
                    .and_then(serde_yaml::Value::as_bool)
                    .map(|landed| (*k, landed))
            })
            .collect();
        Ok(())
    })?;
    Ok(written)
}

pub fn cmd_source_update(
    run: &RunContext<'_>,
    name: Option<&str>,
    edits: SubscriptionEdits,
) -> anyhow::Result<()> {
    let error_count = run_source_update(run, name, edits)?;

    // A scripted consumer must be able to detect that a source failed to
    // update from the exit code alone. `run_source_update` already emitted the
    // summary Doc, so the nonzero exit renders no second error line
    // (mirroring cmd_status's --exit-code path).
    if error_count > 0 {
        return Err(crate::cli::reported_exit(cfgd_core::exit::ExitCode::Error));
    }

    Ok(())
}

/// Core of `source update`: fetches each configured source, emits the summary
/// Doc, and returns the number of sources that failed to update.
pub fn run_source_update(
    run: &RunContext<'_>,
    name: Option<&str>,
    edits: SubscriptionEdits,
) -> anyhow::Result<usize> {
    let cli = run.cli();
    let printer = run.printer();
    let config_path = cli.config.clone();
    let cfg = run.config()?;

    if cfg.spec.sources.is_empty() {
        // A specific source was requested but the config has no sources: that is
        // a NotFound, not a success. Only the update-ALL form (name == None) is
        // an informational no-op here, and both arms leave through this block
        // having fetched nothing.
        // heading-first-ok: an early return with no source to fetch, so this
        // path has no wait of its own for a title to land with — the title
        // heads the line below it instead
        match name {
            Some(name) => {
                printer.heading_owner_prefixed("Update", &OwnerLabel::new("source", name))
            }
            None => printer.heading("Update Sources"),
        }
        if let Some(name) = name {
            return Err(source_not_found_error(name));
        }
        printer.emit(
            Doc::new()
                .status(Role::Info, "No sources configured")
                .with_data(serde_json::json!({ "sources": [] })),
        );
        return Ok(0);
    }

    let cache_dir = source_cache_dir(cli)?;
    let mut mgr = SourceManager::new(&cache_dir);
    mgr.set_allow_unsigned(cfg.spec.security_effective().allow_unsigned);
    mgr.set_config_dir(run.config_dir());
    let state = open_state_store(cli.state_dir.as_deref(), cli.scope())?;

    let sources_to_update: Vec<&config::SourceSpec> = if let Some(name) = name {
        cfg.spec.sources.iter().filter(|s| s.name == name).collect()
    } else {
        cfg.spec.sources.iter().collect()
    };

    if sources_to_update.is_empty()
        && let Some(name) = name
    {
        // heading-first-ok: a name matching no configured source fetches
        // nothing, so the title has no wait of its own to land with
        printer.heading_owner_prefixed("Update", &OwnerLabel::new("source", name));
        return Err(source_not_found_error(name));
    }

    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct UpdateEntry {
        name: String,
        status: SourceOutcome,
        commit: Option<String>,
        perm_changes: usize,
        /// Why the fetched commit was not taken.
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    }
    let mut entries: Vec<UpdateEntry> = Vec::new();
    let mut knob_changes = serde_json::Map::new();
    let solo = sources_to_update.len() == 1 && name.is_some();

    // Every fetch runs BEFORE anything is painted: the fetches are this
    // verb's wait, and the title lands with their results rather than over a
    // bar. Each bar retires silently on both arms — the rows below word every outcome.
    // The Quiet sink `cli/sync.rs` fetches through: the bar owns the wait's
    // surface, so the lib's own clone transcript does not land above the title
    // this run has not printed yet.
    let silent_printer = printer.at_verbosity(cfgd_core::output::Verbosity::Quiet);
    let mut loads = Vec::with_capacity(sources_to_update.len());
    let judged: Vec<config::SourceSpec> = sources_to_update
        .iter()
        .map(|source| edits.judged(source, name.is_some()))
        .collect();
    for source in &judged {
        let head_before = SourceManager::head_commit(&cache_dir.join(&source.name));
        let load = printer.narrate_silent(format!("Fetching source:{}", source.name), |_| {
            mgr.load_source(source, &silent_printer)
        });
        loads.push((head_before, load));
    }

    // The run's title, and the same split every other single-subject `source`
    // verb keeps between the named form and the plural one.
    match name {
        Some(name) => printer.heading_owner_prefixed("Update", &OwnerLabel::new("source", name)),
        None => printer.heading("Update Sources"),
    }

    let local = super::helpers::local_profile(run);
    let mut barred_scripts: Vec<String> = Vec::new();
    let mut scripts_unlisted = false;
    // What a fetch that brings nothing in comes to. The reader who only turned
    // a knob off got what they asked for, so there it is a warning.
    let turning_off = name.is_some() && edits.only_turn_off();
    let (missed, missed_role, not_taken) = if turning_off {
        (
            SourceOutcome::Skipped,
            Role::Warn,
            "Fetched commit not taken",
        )
    } else {
        (SourceOutcome::Error, Role::Fail, "Not updated")
    };
    for ((source, judged), (head_before, load)) in sources_to_update.iter().zip(&judged).zip(loads)
    {
        // Whether the fetch landed, held back until the knob rows below have
        // had their say: a bare `√ Updated` beside a row that names the knob it
        // changed is a word the reader already read. A fetch-only run has no
        // knob row, and there the bare row IS the outcome.
        let mut fetch_updated = false;
        let mut knob_rows = 0usize;
        // Whether the checkout was moved after the manager read it.
        let mut reload_kept = false;
        // ONE owner section per source per run: the fetch outcome and the knob
        // rows both belong to it, and opening a second heading for the same
        // source made one run report `source:team` twice. `_or_collapse` so a
        // source that says nothing at all leaves no empty heading behind.
        let owner_sec = (!solo)
            .then(|| printer.section_owner_or_collapse(&OwnerLabel::new("source", &source.name)));
        let source_sec = SourceRows {
            printer,
            section: owner_sec.as_ref(),
        };
        match load {
            Ok(()) => {
                let perm_changes = mgr
                    .pending_approval(&source.name)
                    .map(|pending| pending.changes.clone())
                    .unwrap_or_default();
                // What the cache holds until the change is approved.
                let kept_commit = mgr.get(&source.name).and_then(|c| c.last_commit.clone());
                let before = super::helpers::BeforeLoad::read(
                    &mgr,
                    &source.name,
                    head_before,
                    config_dir(cli),
                );
                {
                    // The per-source owner group above binds across both the
                    // prompt and the success emit so the canonical
                    // accept-confirm-then-success line nests under the same
                    // heading as the prompt context bullets. Every line inside
                    // names its outcome only — the group heading says whose.
                    if !perm_changes.is_empty() {
                        let perm_sec = source_sec.section("Permission Changes");
                        for change in &perm_changes {
                            // Shown rather than stripped, the module review
                            // screen's policy: the confirm below approves
                            // exactly the text on this row.
                            perm_sec.status_simple(
                                Role::Warn,
                                cfgd_core::escape_control_chars(&change.description),
                            );
                        }
                    }

                    let proceed = if !perm_changes.is_empty() {
                        match printer.prompt_confirm("Accept permission changes?") {
                            Ok(true) => match mgr.approve_pending(judged, &silent_printer) {
                                Ok(()) => true,
                                Err(e) => {
                                    let reason = super::source_failure_detail(&e);
                                    source_sec.status(missed_role, not_taken).detail(&reason);
                                    entries.push(UpdateEntry {
                                        name: source.name.clone(),
                                        status: missed,
                                        commit: kept_commit.clone(),
                                        perm_changes: perm_changes.len(),
                                        reason: Some(reason),
                                    });
                                    false
                                }
                            },
                            Ok(false) => {
                                source_sec.status_simple(
                                    Role::Info,
                                    "Skipped (permission changes rejected)",
                                );
                                entries.push(UpdateEntry {
                                    name: source.name.clone(),
                                    status: SourceOutcome::Skipped,
                                    commit: kept_commit.clone(),
                                    perm_changes: perm_changes.len(),
                                    reason: Some("permission changes rejected".to_string()),
                                });
                                false
                            }
                            Err(_) if !printer.can_prompt() => {
                                source_sec
                                    .status(missed_role, not_taken)
                                    .detail(super::PERMISSIONS_NEED_A_TERMINAL);
                                entries.push(UpdateEntry {
                                    name: source.name.clone(),
                                    status: missed,
                                    commit: kept_commit.clone(),
                                    perm_changes: perm_changes.len(),
                                    reason: Some(super::PERMISSIONS_NEED_A_TERMINAL.to_string()),
                                });
                                false
                            }
                            Err(e) => return Err(e.into()),
                        }
                    } else {
                        true
                    };

                    let mut refused = proceed
                        .then(|| {
                            super::helpers::compose_subscription(run, &mgr, judged, local.as_ref())
                                .err()
                        })
                        .flatten();
                    // Refused only because this command takes the permission
                    // away: the reader asked for that, so it is no failure.
                    let mut left_behind = false;
                    if refused.is_some() && name.is_some() && edits.allow_scripts == Some(false) {
                        let mut permitted = judged.clone();
                        permitted.subscription.allow_scripts = true;
                        if super::helpers::compose_subscription(
                            run,
                            &mgr,
                            &permitted,
                            local.as_ref(),
                        )
                        .is_ok()
                        {
                            refused = None;
                            let fetched =
                                mgr.get(&source.name).and_then(|c| c.last_commit.as_ref());
                            left_behind =
                                before.commit.is_some() && before.commit.as_ref() != fetched;
                        }
                    }
                    if left_behind {
                        let carried =
                            super::helpers::scripts_carried(run, &mgr, judged, local.as_ref())
                                .map_or_else(|_| "scripts".to_string(), |names| names.join(", "));
                        let reason = format!("it carries {carried}, which this source may not run");
                        source_sec
                            .status(Role::Warn, "Fetched commit not taken")
                            .detail(&reason);
                        for warning in before.restore(&mgr, &silent_printer) {
                            source_sec.status_simple(Role::Warn, warning);
                        }
                        // Read again, so the scripts named below are the kept
                        // commit's. A checkout that cannot be read names none.
                        reload_kept = true;
                        entries.push(UpdateEntry {
                            name: source.name.clone(),
                            status: SourceOutcome::Skipped,
                            commit: before.commit.clone(),
                            perm_changes: perm_changes.len(),
                            reason: Some(reason),
                        });
                    }
                    if let Some(e) = &refused {
                        let reason = super::source_failure_detail(e);
                        source_sec.status(missed_role, not_taken).detail(&reason);
                        if !turning_off {
                            source_sec.hint(super::source_failure_next_step(e, &source.name));
                        }
                        for warning in before.restore(&mgr, &silent_printer) {
                            source_sec.status_simple(Role::Warn, warning);
                        }
                        reload_kept = true;
                        state.update_config_source_status(&source.name, "error")?;
                        entries.push(UpdateEntry {
                            name: source.name.clone(),
                            status: missed,
                            commit: before.commit,
                            perm_changes: perm_changes.len(),
                            reason: Some(reason),
                        });
                    }

                    if proceed
                        && refused.is_none()
                        && !left_behind
                        && let Some(cached) = mgr.get(&source.name)
                    {
                        state.upsert_config_source(&cfgd_core::state::ConfigSourceUpsert {
                            name: &source.name,
                            origin_url: &source.origin.url,
                            origin_branch: &source.origin.branch,
                            last_commit: cached.last_commit.as_deref(),
                            source_version: cached.manifest.metadata.version.as_deref(),
                            pinned_version: source.sync.pin_version.as_deref(),
                            last_commit_signed: cached.head_signed,
                        })?;

                        // Keep the sources lockfile in sync with the updated commit SHA.
                        if let Some(ref commit) = cached.last_commit {
                            let lock_entry = cfgd_core::config::SourceLockEntry {
                                name: source.name.clone(),
                                url: source.origin.url.clone(),
                                pin_version: source.sync.pin_version.clone(),
                                resolved_ref: cached.resolved_ref.clone(),
                                resolved_commit: commit.clone(),
                                locked_at: cfgd_core::utc_now_iso8601(),
                            };
                            let cfg_dir = config_dir(cli);
                            if let Err(e) =
                                cfgd_core::update_source_lock_entry(&cfg_dir, lock_entry)
                            {
                                source_sec.status_simple(
                                    Role::Warn,
                                    super::sources_lock_update_warning(&e),
                                );
                            }
                        }

                        fetch_updated = true;
                        entries.push(UpdateEntry {
                            name: source.name.clone(),
                            status: SourceOutcome::Updated,
                            commit: cached.last_commit.clone(),
                            perm_changes: perm_changes.len(),
                            reason: None,
                        });
                    }
                }
            }
            Err(e) => {
                // Under the owner heading, the same shape sync settles on: the
                // row says what failed, the heading says whose it is, and the
                // cause is stated once.
                let reason = super::source_failure_detail(&e);
                let mut commit = None;
                if turning_off {
                    // A failed load leaves the checkout on the accepted commit.
                    commit = SourceManager::head_commit(&cache_dir.join(&source.name));
                    source_sec
                        .status(missed_role, "Not fetched")
                        .detail(&reason);
                } else {
                    source_sec
                        .status(missed_role, "Update failed")
                        .detail(&reason);
                    source_sec.hint(super::source_failure_next_step(&e, &source.name));
                }
                state.update_config_source_status(&source.name, "error")?;
                entries.push(UpdateEntry {
                    name: source.name.clone(),
                    status: missed,
                    commit,
                    perm_changes: 0,
                    reason: Some(reason),
                });
            }
        }

        // Applied AFTER the fetch, never before: `--require-signed-commits`
        // records a demand on every FUTURE fetch of this source. Enforcing it
        // against the very invocation that sets it would fail the command that
        // only ever asked to write a config value, and hide the refusal under
        // an update error instead of the sync that meets the demand.
        let asked = edits.entries();
        if name.is_some() && !asked.is_empty() {
            let before = (
                source.subscription.require_signed_commits,
                source.subscription.allow_scripts,
            );
            let written = write_subscription_knobs(&config_path, &source.name, &asked)?;
            for (key, value) in &written {
                let old = match *key {
                    "requireSignedCommits" => before.0,
                    _ => before.1,
                };
                source_sec
                    .status(Role::Ok, super::subscription_knob_label(key))
                    .detail(format!(
                        "{} {} {}",
                        cfgd_core::yes_no(Some(old)),
                        printer.arrow(),
                        cfgd_core::yes_no(Some(*value))
                    ));
                knob_rows += 1;
                knob_changes.insert((*key).to_string(), serde_json::Value::Bool(*value));
            }
        }

        if name.is_some() && edits.allow_scripts == Some(false) {
            let read = if reload_kept || mgr.get(&source.name).is_none() {
                mgr.load_source_cached(judged, &silent_printer)
            } else {
                Ok(())
            };
            let listed = read
                .and_then(|()| super::helpers::scripts_carried(run, &mgr, judged, local.as_ref()));
            let carried = match listed {
                Ok(carried) => carried,
                Err(e) => {
                    source_sec
                        .status(Role::Warn, "Could not list the scripts it carries")
                        .detail(super::source_failure_detail(&e));
                    scripts_unlisted = true;
                    Vec::new()
                }
            };
            let own_permission = mgr
                .get(&source.name)
                .is_some_and(|c| !c.manifest.spec.policy.constraints.no_scripts);
            if own_permission && !carried.is_empty() {
                source_sec
                    .status(Role::Warn, "Scripts still run")
                    .detail(format!(
                        "its own constraints.noScripts: false permits {}",
                        carried.join(", ")
                    ));
            } else if !carried.is_empty() {
                source_sec
                    .status(Role::Warn, "Scripts it may no longer run")
                    .detail(carried.join(", "));
                source_sec.hint(super::scripts_barred_next_step(&source.name));
                barred_scripts = carried;
            }
        }

        if fetch_updated && knob_rows == 0 {
            source_sec.status_simple(Role::Ok, "Updated");
        }
    }

    let updated_count = entries
        .iter()
        .filter(|e| e.status == SourceOutcome::Updated)
        .count();
    let error_count = entries.iter().filter(|e| e.status.refused()).count();
    let skipped_count = entries.iter().filter(|e| e.status.declined()).count();
    let (role, summary) = match (updated_count, error_count, skipped_count) {
        (0, e, _) if e > 0 => (
            Role::Fail,
            format!("{} failed to update", cfgd_core::pluralize(e, "source")),
        ),
        (_, 0, 0) => (
            Role::Ok,
            format!("Updated {}", cfgd_core::pluralize(updated_count, "source")),
        ),
        _ => (
            Role::Warn,
            format!(
                "Updated {}, skipped {}, errored {}",
                updated_count, skipped_count, error_count
            ),
        ),
    };

    let trust_changed = knob_changes.contains_key("requireSignedCommits");
    let knobs_written = !knob_changes.is_empty();
    let mut payload = serde_json::json!({
        "sources": entries,
        "updated": updated_count,
        "skipped": skipped_count,
        "errors": error_count,
    });
    // Additive, and only when this invocation actually edited a knob: an
    // invocation that named none is byte-identical to what it emitted before
    // the flags existed.
    if !knob_changes.is_empty()
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert(
            "subscription".to_string(),
            serde_json::Value::Object(knob_changes),
        );
    }

    let stopped = scripts_unlisted || !barred_scripts.is_empty();
    if stopped && let Some(obj) = payload.as_object_mut() {
        let named = if scripts_unlisted {
            serde_json::Value::Null
        } else {
            barred_scripts.into()
        };
        obj.insert("barredScripts".to_string(), named);
    }

    let mut doc = Doc::new().status(role, summary);
    // A clean run that changed something closes on what to do about it; a run
    // that changed nothing, or whose failures already hint per source, does
    // not invite an apply of nothing, nor one a barred script would stop.
    if role == Role::Ok && !stopped && (updated_count > 0 || knobs_written) {
        doc = doc.hint(super::success_next_step(super::Mutation::SourceUpdated {
            trust_changed,
        }));
    }
    printer.emit(doc.with_data(&payload));

    Ok(error_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::HermeticParse;

    /// The source entry's `subscription:` value is substituted per case, so one
    /// seed covers every shape the block can arrive in.
    fn seed_config(dir: &Path, subscription: &str) -> std::path::PathBuf {
        let path = dir.join("cfgd.yaml");
        std::fs::write(
            &path,
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n  sources:\n    - name: acme\n      origin:\n        type: Git\n        url: https://example.com/acme/dev.git\n        branch: main\n{subscription}"
            ),
        )
        .expect("write seed config");
        path
    }

    /// Read a knob back out of the file on disk — never out of the value that
    /// was asked for.
    fn knob_on_disk(path: &Path, key: &str) -> Option<bool> {
        let raw: serde_yaml::Value =
            serde_yaml::from_str(&std::fs::read_to_string(path).expect("read config"))
                .expect("parse config");
        raw.get("spec")?
            .get("sources")?
            .get(0)?
            .get("subscription")?
            .get(key)?
            .as_bool()
    }

    /// Every shape the `subscription:` block can take a knob in: absent
    /// entirely (the rewrite path prunes an empty mapping), `null` written
    /// either way, and an existing mapping. Each must write AND read the value
    /// back.
    #[test]
    fn every_subscription_block_shape_is_written_and_read_back() {
        for (case, block) in [
            ("absent", ""),
            ("bare", "      subscription:\n"),
            ("null", "      subscription: null\n"),
            (
                "mapping",
                "      subscription:\n        requireSignedCommits: false\n",
            ),
        ] {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = seed_config(dir.path(), block);

            let written =
                write_subscription_knobs(&path, "acme", &[("requireSignedCommits", true)])
                    .unwrap_or_else(|e| panic!("{case}: write failed: {e}"));

            assert_eq!(
                written,
                vec![("requireSignedCommits", true)],
                "{case}: the reported write must be what the tree holds"
            );
            assert_eq!(
                knob_on_disk(&path, "requireSignedCommits"),
                Some(true),
                "{case}: the file must record the knob"
            );
        }
    }

    /// A block holding anything but a mapping is the author's, and a knob
    /// written over it would discard it, so the write is refused naming what
    /// the entry holds and the file is left as it was.
    #[test]
    fn a_subscription_block_of_another_shape_is_refused_and_left_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = seed_config(dir.path(), "      subscription: yes-please\n");
        let before = std::fs::read_to_string(&path).expect("read config");

        let err = write_subscription_knobs(&path, "acme", &[("requireSignedCommits", true)])
            .expect_err("a scalar block takes no knob");

        assert_eq!(
            err.to_string(),
            "'sources[acme].subscription' holds a scalar where a mapping belongs"
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("read config"),
            before,
            "a refused write leaves the file as it was"
        );
    }

    /// A knob the invocation never named is not touched, and one it did name
    /// lands beside it rather than replacing the block.
    #[test]
    fn an_unasked_knob_survives_a_write_of_its_sibling() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = seed_config(
            dir.path(),
            "      subscription:\n        allowScripts: true\n",
        );

        let written = write_subscription_knobs(&path, "acme", &[("requireSignedCommits", true)])
            .expect("write knobs");

        assert_eq!(written, vec![("requireSignedCommits", true)]);
        assert_eq!(knob_on_disk(&path, "allowScripts"), Some(true));
    }

    /// The parsed flags, through the same `paired_flag` mapping the dispatcher
    /// uses, so a rewired flag fails here rather than in a golden.
    fn edits_from_argv(argv: &[&str]) -> SubscriptionEdits {
        let cli = Cli::try_parse_hermetic(argv).expect("parse argv");
        match cli.command {
            Some(crate::cli::Command::Source {
                command:
                    crate::cli::SourceCommand::Update {
                        require_signed_commits,
                        no_require_signed_commits,
                        allow_scripts,
                        no_allow_scripts,
                        ..
                    },
            }) => SubscriptionEdits {
                require_signed_commits: crate::cli::paired_flag(
                    require_signed_commits,
                    no_require_signed_commits,
                ),
                allow_scripts: crate::cli::paired_flag(allow_scripts, no_allow_scripts),
            },
            _ => panic!("expected argv to parse as `source update`: {argv:?}"),
        }
    }

    /// Both halves of both toggle pairs, end to end: the flag as typed decides
    /// the boolean the file records.
    #[test]
    fn each_toggle_flag_writes_its_own_value() {
        for (flag, key, expected) in [
            ("--require-signed-commits", "requireSignedCommits", true),
            ("--no-require-signed-commits", "requireSignedCommits", false),
            ("--allow-scripts", "allowScripts", true),
            ("--no-allow-scripts", "allowScripts", false),
        ] {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = seed_config(dir.path(), "");
            let edits = edits_from_argv(&["cfgd", "source", "update", "acme", flag]);

            let written = write_subscription_knobs(&path, "acme", &edits.entries())
                .unwrap_or_else(|e| panic!("{flag}: write failed: {e}"));

            assert_eq!(written, vec![(key, expected)], "{flag}: reported write");
            assert_eq!(knob_on_disk(&path, key), Some(expected), "{flag}: on disk");
        }
    }

    /// An invocation naming no toggle writes nothing at all, so an ordinary
    /// `cfgd source update` cannot clear a stored demand.
    #[test]
    fn an_invocation_naming_no_toggle_asks_for_no_write() {
        let edits = edits_from_argv(&["cfgd", "source", "update", "acme"]);
        assert!(edits.entries().is_empty());
    }

    /// A pair's two halves are mutually exclusive, and every toggle needs the
    /// source it edits.
    #[test]
    fn contradictory_and_nameless_toggles_are_refused() {
        for argv in [
            vec![
                "cfgd",
                "source",
                "update",
                "acme",
                "--require-signed-commits",
                "--no-require-signed-commits",
            ],
            vec![
                "cfgd",
                "source",
                "update",
                "acme",
                "--allow-scripts",
                "--no-allow-scripts",
            ],
            vec!["cfgd", "source", "update", "--require-signed-commits"],
            vec!["cfgd", "source", "update", "--no-require-signed-commits"],
            vec!["cfgd", "source", "update", "--allow-scripts"],
            vec!["cfgd", "source", "update", "--no-allow-scripts"],
        ] {
            assert!(
                Cli::try_parse_hermetic(&argv).is_err(),
                "must be refused: {argv:?}"
            );
        }
    }
}
