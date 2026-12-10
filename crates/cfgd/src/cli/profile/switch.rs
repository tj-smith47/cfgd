use super::*;
use cfgd_core::output::{Doc, Role};

/// `cfgd profile switch <name>`: point this machine at profile `name`.
///
/// Under `spec.hostProfiles` the profile a machine runs comes from its entry,
/// so the switch writes that entry; a machine running no entry is refused,
/// since writing `spec.profile` would change nothing it runs. Without
/// `hostProfiles` the switch writes `spec.profile`.
pub fn cmd_profile_switch(run: &RunContext<'_>, name: &str) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    printer.heading("Switch Profile");

    let config_path = cfgd_core::config::resolve_config_path(&cli.config);
    if !config_path.exists() {
        return Err(no_config_error(printer, &config_path));
    }

    super::require_local_profile(cli, name)?;

    let spec = &run.config()?.spec;
    let (old_profile, entry, mut cfg) = if spec.host_profiles.is_empty() {
        let mut old_profile = String::new();
        let cfg = crate::cli::mutate_config_yaml(&config_path, |raw| {
            let spec = crate::cli::config_cmd::spec_mapping_mut(raw, &config_path)?;
            let previous = spec.insert(
                serde_yaml::Value::String("profile".into()),
                serde_yaml::Value::String(name.to_string()),
            );
            if let Some(previous) = previous.as_ref().and_then(serde_yaml::Value::as_str) {
                old_profile = previous.to_string();
            }
            Ok(())
        })?
        .config;
        (old_profile, None, cfg)
    } else {
        let (selection, _) = crate::cli::host::machine_binding(run, spec);
        let Some((entry, _)) = crate::cli::host::selected_entry(&selection) else {
            return Err(crate::cli::host::host_unbound(
                name,
                "`cfgd profile switch`",
            ));
        };
        let entry = entry.to_string();
        let (previous, cfg) = crate::cli::host::write_host_entry(&config_path, &entry, name)?;
        (previous.unwrap_or_default(), Some(entry), cfg)
    };
    drain_config_deprecations(printer, &mut cfg);

    let data = match &entry {
        Some(entry) => serde_json::json!({ "from": old_profile, "to": name, "entry": entry }),
        None => serde_json::json!({ "from": old_profile, "to": name }),
    };
    let mut status = Doc::new().status_with(
        Role::Ok,
        format!(
            "Switched profile: {} {} {}",
            old_profile,
            printer.arrow(),
            name
        ),
        |f| match &entry {
            Some(entry) => f.detail(format!("hostProfiles entry {entry}")),
            None => f,
        },
    );
    status = status
        .hint(crate::cli::success_next_step(
            crate::cli::Mutation::ProfileSwitched,
        ))
        .with_data(data);
    printer.emit(status);

    Ok(())
}
