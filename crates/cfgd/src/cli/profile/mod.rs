use std::path::Path;

use cfgd_core::PathDisplayExt;

use super::*;

// --- Submodule declarations ---

mod backups;
mod create;
mod delete;
mod edit;
pub mod list;
mod migrate;
mod parsers;
pub mod show;
mod switch;
mod update;

#[cfg(test)]
mod tests;

// --- Re-export handlers so cli::mod can dispatch to them ---

pub use create::cmd_profile_create;
pub use delete::cmd_profile_delete;
pub use edit::cmd_profile_edit;
pub use list::cmd_profile_list;
pub use migrate::cmd_profile_migrate;
pub use show::cmd_profile_show;
pub use switch::cmd_profile_switch;
pub use update::cmd_profile_update;
pub(in crate::cli) use update::unlock_withdrawn_modules;

// --- Cross-submodule helpers (private to cli::profile) ---

pub(super) use backups::{
    Unfinished, approved, collect_module_file_targets, prompt_restore_backups,
    restore_or_remove_deployed_files,
};
pub(super) use parsers::{parse_secret_spec, update_script_list};

/// Map a profile-lookup `ConfigError` into the CLI error chain.
/// `ProfileNotFound` carries the typed error so the exit-code downcast at the
/// central sink resolves to `ExitCode::NotFound` (6), uniform with every other
/// named-resource miss; any other error stays a plain `CfgdError::Config`.
pub(in crate::cli) fn profile_lookup_error(
    err: cfgd_core::errors::ConfigError,
    name: &str,
) -> anyhow::Error {
    match err {
        e @ cfgd_core::errors::ConfigError::ProfileNotFound { .. } => crate::cli::cli_error_ctx(
            cfgd_core::errors::CfgdError::Config(e).into(),
            name,
            "not_found",
            format!("Profile '{}' not found", name),
            serde_json::json!({}),
        ),
        e => cfgd_core::errors::CfgdError::Config(e).into(),
    }
}

pub(super) fn profiles_inheriting(
    profiles_dir: &Path,
    name: &str,
    printer: &cfgd_core::output::Printer,
) -> anyhow::Result<Vec<String>> {
    use cfgd_core::output::Role;
    let warn_unparseable = |path: &Path, e: &dyn std::error::Error| {
        printer.status_simple(
            Role::Warn,
            format!(
                "Skipping profile '{}': {}",
                cfgd_core::fold_home_in_text(&path.display_posix()),
                cfgd_core::output::collapse_to_subject_line(e)
            ),
        );
    };
    let mut result = Vec::new();
    for entry in cfgd_core::config::scan_profiles_tolerant(profiles_dir)
        .map_err(cfgd_core::errors::CfgdError::Config)?
    {
        match entry {
            cfgd_core::config::ProfileScanEntry::Found(found) => {
                match config::load_profile(&found.path) {
                    Ok(doc) => {
                        if doc.spec.inherits.contains(&name.to_string()) {
                            result.push(found.name.clone());
                        }
                    }
                    // An unparseable manifest cannot be checked for
                    // inheritance; surface it instead of silently treating it
                    // as a non-inheritor. Not fail-closed: an unrelated broken
                    // profile must never block deletion of this one.
                    Err(e) => warn_unparseable(&found.path, &e),
                }
            }
            // An ambiguous OTHER profile must not block work on this one, but
            // it could still inherit it invisibly — so probe every coexisting
            // manifest form and count the name as an inheritor if any form
            // declares the inheritance.
            cfgd_core::config::ProfileScanEntry::Ambiguous {
                name: ambiguous_name,
                paths,
                ..
            } => {
                let mut inherits = false;
                for p in &paths {
                    match config::load_profile(p) {
                        Ok(doc) => {
                            if doc.spec.inherits.contains(&name.to_string()) {
                                inherits = true;
                            }
                        }
                        Err(e) => warn_unparseable(p, &e),
                    }
                }
                if inherits {
                    result.push(ambiguous_name);
                }
            }
        }
    }
    Ok(result)
}

/// Refuse a profile `name` that does not exist in this config's own
/// `profiles/` directory (either layout form), naming the ones that do.
pub(in crate::cli) fn require_local_profile(cli: &Cli, name: &str) -> anyhow::Result<()> {
    let profiles_dir = config_dir(cli).join("profiles");
    match cfgd_core::config::find_profile_path(&profiles_dir, name) {
        Ok(_) => Ok(()),
        Err(e @ cfgd_core::errors::ConfigError::ProfileNotFound { .. }) => {
            let available = available_profile_names(&profiles_dir);
            let mut hints = Vec::new();
            if !available.is_empty() {
                hints.push(cfgd_core::output::HintCommands::from(format!(
                    "Available profiles: {}",
                    available.join(", ")
                )));
            }
            // Carry the typed `ConfigError::ProfileNotFound` in the chain so the
            // exit-code downcast in `main.rs` resolves to ExitCode::NotFound (6);
            // the attached CliErrorMeta still drives the rich `not_found` payload.
            Err(crate::cli::cli_error_ctx_with_hints(
                cfgd_core::errors::CfgdError::Config(e).into(),
                name,
                "not_found",
                format!("Profile '{}' not found in {}", name, profiles_dir.posix()),
                serde_json::json!({
                    "profilesDir": cfgd_core::to_posix_string(&profiles_dir),
                    "available": available,
                }),
                hints,
            ))
        }
        Err(e) => Err(cfgd_core::errors::CfgdError::Config(e).into()),
    }
}

/// Best-effort sorted profile names for "Available profiles:" hints. Ambiguous
/// or unreadable directories yield an empty list — the hint is supplementary,
/// never a failure path.
pub(super) fn available_profile_names(profiles_dir: &Path) -> Vec<String> {
    cfgd_core::config::scan_profiles(profiles_dir)
        .map(|entries| entries.into_iter().map(|e| e.name).collect())
        .unwrap_or_default()
}

/// Verify an inherited parent profile exists (either layout form). Not-found
/// maps to the stable `parent_not_found` CLI error; ambiguity fails closed.
pub(super) fn ensure_parent_profile_exists(
    profiles_dir: &Path,
    child: &str,
    parent: &str,
) -> anyhow::Result<()> {
    match cfgd_core::config::find_profile_path(profiles_dir, parent) {
        Ok(_) => Ok(()),
        Err(cfgd_core::errors::ConfigError::ProfileNotFound { .. }) => Err(crate::cli::cli_error(
            child,
            "parent_not_found",
            format!("Parent profile '{}' not found", parent),
            serde_json::json!({ "parent": parent }),
        )),
        Err(e) => Err(cfgd_core::errors::CfgdError::Config(e).into()),
    }
}
