use super::*;
use cfgd_core::output::{Doc, Printer, Role};

pub fn cmd_profile_edit(cli: &Cli, printer: &Printer, name: &str) -> anyhow::Result<()> {
    validate_resource_name(name, "Profile", "<NAME>")?;
    let profile_path = cfgd_core::config::find_profile_path(&profiles_dir(cli), name)
        .map_err(|e| profile_lookup_error(e, name))?;

    open_in_editor(&profile_path, printer)?;

    let mut errors: Vec<String> = Vec::new();
    let valid = loop {
        let contents = std::fs::read_to_string(&profile_path)?;
        match serde_yaml::from_str::<config::ProfileDocument>(&contents) {
            Ok(_) => {
                errors.clear();
                break true;
            }
            Err(e) => {
                let msg = e.to_string();
                printer.status_simple(
                    // no-next-step: the prompt below IS the next step
                    Role::Fail,
                    format!("Profile '{}' has errors: {}", name, msg),
                );
                errors.push(msg);
                if !crate::cli::error::reopen_or_refuse(printer, name, &profile_path)? {
                    break false;
                }
                open_in_editor(&profile_path, printer)?;
            }
        }
    };

    let doc = if valid {
        Doc::new()
            // verdict-row-ok: a validation verdict on what cfgd found
            .status(Role::Ok, format!("Profile '{}' is valid", name))
            .hint(crate::cli::success_next_step(
                crate::cli::Mutation::ProfileUpdated,
            ))
            .with_data(serde_json::json!({
                "name": name,
                "valid": true,
                "errors": Vec::<String>::new(),
            }))
    } else {
        Doc::new()
            .status(Role::Warn, "Saved with validation errors")
            .with_data(serde_json::json!({
                "name": name,
                "valid": false,
                "errors": errors,
            }))
    };
    printer.emit(doc);

    Ok(())
}
