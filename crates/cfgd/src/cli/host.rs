use super::*;
use cfgd_core::config::{
    ConfigSpec, MachineIdentity, ProfileReason, ProfileSelection, select_profile,
};
use cfgd_core::output::{Doc, KvPair, Role, renderer::Table};
use cfgd_core::state::{HostBindingLookup, read_host_binding};

const LIST_HEADING: &str = "Host Profiles";
const SHOW_HEADING: &str = "Host Profile";
const NO_HOST_PROFILES: &str = "No hostProfiles; the profile comes from spec.profile";

/// The entry `spec.hostProfiles` stores under `name`, matched as the selection
/// matches a hostname: ignoring ASCII case. The parser refuses two names equal
/// by case, so at most one entry answers.
fn stored_entry<'s>(spec: &'s ConfigSpec, name: &str) -> Option<(&'s str, &'s str)> {
    spec.host_profiles
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(k, v)| (k.as_str(), v.as_str()))
}

/// The `spec`-relative key a `host` verb addresses `name` by: the stored
/// spelling of the entry it names (see [`stored_entry`]), or the typed one for
/// a name no entry holds yet. A name no entry may carry is refused, worded as
/// the parser words it.
fn host_key(spec: &ConfigSpec, name: &str) -> anyhow::Result<String> {
    if let Err(e) = cfgd_core::config::validate_host_profile_name(name) {
        return Err(crate::cli::cli_error(
            name,
            "invalid_value",
            e.to_string(),
            serde_json::json!({}),
        ));
    }
    let entry = stored_entry(spec, name).map_or(name, |(stored, _)| stored);
    Ok(format!("hostProfiles.{entry}"))
}

/// The entry this machine's own binding row names. A row made on another
/// machine, or one recording an unbind, names none.
fn own_bound_entry(binding: Option<cfgd_core::state::HostBinding>) -> Option<String> {
    binding
        .filter(|b| !b.made_elsewhere(cfgd_core::machine_fingerprint().as_deref()))
        .and_then(|b| b.name)
}

/// This machine's binding for the run's config, and the selection it yields
/// with no `--profile` or `CFGD_PROFILE` in play: what the machine itself is
/// bound to, whatever this one invocation overrides. Reads the store without
/// creating or writing anything; the selection's notes print as alerts.
fn machine_binding(
    run: &RunContext<'_>,
    spec: &ConfigSpec,
) -> (ProfileSelection, HostBindingLookup) {
    let cli = run.cli();
    let db = run_state_db(cli.state_dir.as_deref(), cli.scope());
    let path = run.startup().path();
    // active-profile-ok: the entry every `host` read names is the one this
    // machine is bound to, read from a store opened read-only, creating nothing
    let row = db.map_or(HostBindingLookup::NoRow, |db| read_host_binding(&db, path));
    // active-profile-ok: the hostname and machine ID are the inputs that pick
    // the entry this machine runs
    let machine = MachineIdentity::for_spec(spec);
    // active-profile-ok: the selection over that row names the subject entry
    let selection = select_profile(spec, None, &row, &machine);
    for note in &selection.notes {
        run.printer().alert(note);
    }
    (selection, row)
}

/// The entry `selection` chose, and whether the machine is bound to it.
fn selected_entry(selection: &ProfileSelection) -> Option<(&str, bool)> {
    match &selection.reason {
        ProfileReason::HostProfile { entry, bound } => Some((entry.as_str(), *bound)),
        _ => None,
    }
}

/// Build the `cfgd host list` Doc. Pure; `now` dates the Bound column.
pub fn build_host_list_doc(entries: &[HostListEntry], now: &str) -> Doc {
    let mut doc = Doc::new().heading(LIST_HEADING);
    if entries.is_empty() {
        return doc.status(Role::Info, NO_HOST_PROFILES).with_data(entries);
    }
    let mut t = Table::new(["Entry", "Profile", "Bound"]);
    for e in entries {
        let bound = match (e.bound, e.bound_at.as_deref()) {
            // list-status-ok: the Bound column is this listing's one recorded
            // status column, the age of this machine's binding to the entry
            (true, at) => cfgd_core::humanize_age_cell(at, now),
            (false, _) => cfgd_core::ABSENT.to_string(),
        };
        t = t.row([e.name.clone(), e.profile.clone(), bound]);
    }
    doc = doc.table(t.without_unfillable_columns());
    doc.with_data(entries)
}

pub fn cmd_host_list(run: &RunContext<'_>) -> anyhow::Result<()> {
    let printer = run.printer();
    if !run.cli().config.exists() {
        printer.emit(build_host_list_doc(&[], &cfgd_core::utc_now_iso8601()));
        return Ok(());
    }
    let spec = &run.config()?.spec;
    let bound = if spec.host_profiles.is_empty() {
        None
    } else {
        // list-status-ok: the binding fills the Bound column
        let (selection, row) = machine_binding(run, spec);
        match (selected_entry(&selection), row) {
            (Some((entry, true)), HostBindingLookup::Bound(b)) => {
                Some((entry.to_string(), b.bound_at))
            }
            _ => None,
        }
    };
    let entries: Vec<HostListEntry> = spec
        .host_profiles
        .iter()
        .map(|(name, profile)| {
            let at = bound
                .as_ref()
                .filter(|(entry, _)| entry == name)
                .map(|(_, at)| at.clone());
            HostListEntry {
                name: name.clone(),
                profile: profile.clone(),
                bound: at.is_some(),
                bound_at: at,
            }
        })
        .collect();
    printer.emit(build_host_list_doc(&entries, &cfgd_core::utc_now_iso8601()));
    Ok(())
}

/// Build the `cfgd host show` Doc: the entry this machine runs and the profile
/// it declares, plus `resolved` rows when `--resolved` asked for them.
pub fn build_host_show_doc(output: &HostShowOutput, resolved: Vec<KvPair>) -> Doc {
    let mut doc = Doc::new().heading(SHOW_HEADING);
    match (output.entry.as_deref(), output.profile.as_deref()) {
        (Some(entry), Some(profile)) => {
            doc = doc.kv_rows(vec![
                KvPair::new("Entry", entry),
                // header-row-ok: the profile the entry declares, a fact of the
                // entry and not of the run's resolved header
                KvPair::new("Profile", profile),
            ]);
        }
        _ => {
            doc = doc.status(
                Role::Info,
                "No hostProfiles entry applies to this machine; the profile comes from spec.profile",
            );
        }
    }
    if !resolved.is_empty() {
        doc = doc.kv_rows(resolved);
    }
    doc.with_data(output)
}

pub fn cmd_host_show(run: &RunContext<'_>, resolved: bool) -> anyhow::Result<()> {
    let printer = run.printer();
    let spec = &run.config()?.spec;
    if spec.host_profiles.is_empty() {
        let (rows, extra) = if resolved {
            let (rows, extra) = build_host_show_resolved_rows(run, &HostBindingLookup::NoRow)?;
            (rows, Some(extra))
        } else {
            (Vec::new(), None)
        };
        let output = HostShowOutput {
            entry: None,
            profile: None,
            resolved: extra,
        };
        let mut doc = Doc::new()
            .heading(SHOW_HEADING)
            .status(Role::Info, NO_HOST_PROFILES);
        if !rows.is_empty() {
            doc = doc.kv_rows(rows);
        }
        printer.emit(doc.with_data(&output));
        return Ok(());
    }
    // active-profile-ok: the entry shown is the one this machine is bound to
    let (selection, row) = machine_binding(run, spec);
    let entry = selected_entry(&selection).map(|(entry, _)| entry.to_string());
    let profile = entry
        .as_deref()
        .and_then(|e| spec.host_profiles.get(e).cloned());
    let (rows, extra) = if resolved {
        let (rows, extra) = build_host_show_resolved_rows(run, &row)?;
        (rows, Some(extra))
    } else {
        (Vec::new(), None)
    };
    let output = HostShowOutput {
        entry,
        profile,
        resolved: extra,
    };
    printer.emit(build_host_show_doc(&output, rows));
    Ok(())
}

/// The `--resolved` rows of `cfgd host show`: the profile this run uses and
/// why, and the two machine facts the choice was made from.
fn build_host_show_resolved_rows(
    run: &RunContext<'_>,
    row: &HostBindingLookup,
) -> anyhow::Result<(Vec<KvPair>, HostShowResolved)> {
    let selection = run.selection()?;
    let hostname = cfgd_core::short_hostname();
    let machine_id = match row {
        HostBindingLookup::Bound(binding) if binding.name.is_none() => "unbound",
        HostBindingLookup::Bound(binding) => {
            match (
                binding.fingerprint.as_deref(),
                cfgd_core::machine_fingerprint().as_deref(),
            ) {
                (Some(stored), Some(here)) if stored == here => "match",
                (Some(_), Some(_)) => "differs",
                _ => "unknown",
            }
        }
        HostBindingLookup::NoRow | HostBindingLookup::Unreadable(_) => "unbound",
    };
    let extra = HostShowResolved {
        selected_profile: selection.name.clone(),
        reason: selection.reason.to_string(),
        hostname: hostname.clone(),
        machine_id,
    };
    let rows = vec![
        KvPair::new(
            "Selected Profile",
            selection.name.as_deref().unwrap_or(NO_PROFILE_LABEL),
        ),
        KvPair::new("Reason", extra.reason.clone()),
        KvPair::new(
            "Short Hostname",
            hostname.as_deref().unwrap_or(cfgd_core::ABSENT),
        ),
        KvPair::new("Machine ID", machine_id),
    ];
    Ok((rows, extra))
}

pub fn cmd_host_set(run: &RunContext<'_>, name: &str, profile: &str) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    if !cli.config.exists() {
        return Err(no_config_error(printer, &cli.config));
    }
    let key = host_key(&run.config()?.spec, name)?;
    crate::cli::profile::require_local_profile(cli, profile)?;
    config_cmd::config_set_as(cli, printer, &key, profile, config_cmd::Asked::host(name))?;
    printer.hint(success_next_step(Mutation::HostSet));
    Ok(())
}

pub fn cmd_host_delete(run: &RunContext<'_>, name: &str) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    if !cli.config.exists() {
        return Err(no_config_error(printer, &cli.config));
    }
    let spec = &run.config()?.spec;
    let key = host_key(spec, name)?;
    if let Some((stored, _)) = stored_entry(spec, name) {
        let (selection, _) = machine_binding(run, spec);
        if selected_entry(&selection) == Some((stored, true)) {
            return Err(crate::cli::cli_error_with_hints(
                name,
                "host_bound",
                format!("this machine is bound to hostProfiles entry '{stored}'"),
                serde_json::json!({ "entry": stored }),
                vec![HintCommands::unconditional(
                    "Unbind it first with `cfgd host unbind`, then delete the entry",
                )],
            ));
        }
    }
    config_cmd::config_unset_as(cli, printer, &key, config_cmd::Asked::host(name))?;
    printer.hint(success_next_step(Mutation::HostDeleted));
    Ok(())
}

/// The refusal `host bind` and `host unbind` meet on a config declaring no
/// `spec.hostProfiles`.
fn no_host_profiles(verb: &str) -> anyhow::Error {
    crate::cli::cli_error(
        verb,
        "no_host_profiles",
        format!(
            "the config declares no spec.hostProfiles, so there is nothing to {verb}; the \
             profile comes from spec.profile"
        ),
        serde_json::json!({}),
    )
}

pub fn cmd_host_bind(run: &RunContext<'_>, name: &str) -> anyhow::Result<()> {
    let printer = run.printer();
    let spec = &run.config()?.spec;
    if spec.host_profiles.is_empty() {
        return Err(no_host_profiles("bind"));
    }
    let Some((entry, profile)) = stored_entry(spec, name) else {
        let available: Vec<&str> = spec.host_profiles.keys().map(String::as_str).collect();
        // The typed cause is what exits 6, as a missing alias or profile does.
        return Err(crate::cli::cli_error_ctx_with_hints(
            cfgd_core::errors::CfgdError::Config(cfgd_core::errors::ConfigError::KeyNotFound {
                key: format!("hostProfiles.{name}"),
                undeclared: None,
            })
            .into(),
            name,
            "not_found",
            format!("host entry '{name}' not found"),
            serde_json::json!({ "available": available }),
            vec![HintCommands::unconditional(format!(
                "Entries: {}",
                available.join(", ")
            ))],
        ));
    };
    let path = run.startup().path();
    let state = run.state()?;
    let previous = own_bound_entry(state.host_binding(path)?);
    state.set_host_binding(
        path,
        Some(entry),
        cfgd_core::machine_fingerprint().as_deref(),
    )?;
    printer.emit(
        Doc::new()
            .status(
                Role::Ok,
                format!("Bound this machine to hostProfiles entry {entry} (profile {profile})"),
            )
            .hint(success_next_step(Mutation::HostBound))
            .with_data(serde_json::json!({
                "entry": entry,
                "profile": profile,
                "previous": previous,
            })),
    );
    Ok(())
}

pub fn cmd_host_unbind(run: &RunContext<'_>) -> anyhow::Result<()> {
    let printer = run.printer();
    let spec = &run.config()?.spec;
    if spec.host_profiles.is_empty() {
        return Err(no_host_profiles("unbind"));
    }
    let path = run.startup().path();
    let state = run.state()?;
    let previous = own_bound_entry(state.host_binding(path)?);
    state.set_host_binding(path, None, cfgd_core::machine_fingerprint().as_deref())?;
    let subject = match previous.as_deref() {
        Some(entry) => format!("Unbound this machine from hostProfiles entry {entry}"),
        None => "Unbound this machine from hostProfiles".to_string(),
    };
    printer.emit(
        Doc::new()
            .status(Role::Ok, subject)
            .hint(success_next_step(Mutation::HostUnbound))
            .with_data(serde_json::json!({ "previous": previous })),
    );
    Ok(())
}
