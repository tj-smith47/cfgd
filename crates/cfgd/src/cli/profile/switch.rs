use super::*;
use cfgd_core::output::{Doc, Printer, Role};

pub fn cmd_profile_switch(cli: &Cli, name: &str, printer: &Printer) -> anyhow::Result<()> {
    printer.heading("Switch Profile");

    let config_path = cfgd_core::config::resolve_config_path(&cli.config);
    if !config_path.exists() {
        return Err(no_config_error(printer, &config_path));
    }

    super::require_local_profile(cli, name)?;

    let mut old_profile = String::new();
    let mut cfg = crate::cli::mutate_config_yaml(&config_path, |raw| {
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
    drain_config_deprecations(printer, &mut cfg);

    let doc = Doc::new()
        .status(
            Role::Ok,
            format!(
                "Switched profile: {} {} {}",
                old_profile,
                printer.arrow(),
                name
            ),
        )
        .hint(crate::cli::success_next_step(
            crate::cli::Mutation::ProfileSwitched,
        ))
        .with_data(serde_json::json!({
            "from": old_profile,
            "to": name,
        }));
    printer.emit(doc);

    Ok(())
}
