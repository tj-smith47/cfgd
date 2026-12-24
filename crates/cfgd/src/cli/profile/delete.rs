use super::*;
use cfgd_core::PathDisplayExt;
use cfgd_core::output::{Doc, Printer, Role, TitleLabel};

/// Pre-mutation snapshot of the profile's payload directory: the dir that
/// owns the payload (canonical `<name>/`, legacy `<name>/files/`) plus
/// whether it holds anything beyond the manifest. `None` when the dir does
/// not exist.
fn payload_dir_state(
    dir: &Path,
    manifest: Option<&Path>,
) -> anyhow::Result<Option<(std::path::PathBuf, bool)>> {
    if !dir.is_dir() {
        return Ok(None);
    }
    let mut has_payload = false;
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if manifest.is_some_and(|m| path == m) {
            continue;
        }
        has_payload = true;
        break;
    }
    Ok(Some((dir.to_path_buf(), has_payload)))
}

/// Remove the payload dir once the manifest is gone: an empty dir goes
/// silently, a payload-bearing dir goes only with the consent gathered up
/// front, otherwise it is kept and noted.
fn cleanup_payload_dir(
    printer: &Printer,
    dir: &Path,
    has_payload: bool,
    remove_payload: bool,
) -> anyhow::Result<()> {
    if !has_payload {
        std::fs::remove_dir(dir)?;
    } else if remove_payload {
        std::fs::remove_dir_all(dir)?;
    } else {
        printer.status_simple(
            Role::Info,
            format!(
                "Kept {}",
                cfgd_core::fold_home_in_text(&dir.display_posix())
            ),
        );
    }
    Ok(())
}

pub fn cmd_profile_delete(
    run: &RunContext<'_>,
    name: &str,
    yes: bool,
    ignore_not_found: bool,
) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    validate_resource_name(name, "Profile", "<NAME>")?;
    printer.heading_title(&TitleLabel::new("Delete Profile", name));

    let pdir = profiles_dir(cli);
    let profile_path = match cfgd_core::config::find_profile_path(&pdir, name) {
        Ok(p) => p,
        Err(cfgd_core::errors::ConfigError::ProfileNotFound { .. }) if ignore_not_found => {
            return crate::cli::emit_not_found_ignored(printer, "profile", name);
        }
        // Typed not-found routing (→ exit 6). The active-profile guard below
        // stays exit 1 — it is a precondition failure, not a not-found.
        Err(e) => return Err(profile_lookup_error(e, name)),
    };
    let is_canonical = profile_path == cfgd_core::config::canonical_profile_path(&pdir, name);

    // Safety: refuse the profile this run selects, and `spec.profile`, which
    // every machine no override or entry selects for runs whatever this run
    // selected.
    let active_conflict = run
        .selection()
        .is_ok_and(|s| s.name.as_deref() == Some(name));
    if active_conflict {
        return Err(crate::cli::cli_error(
            name,
            "active_profile",
            format!(
                "Cannot delete '{}' — it is the active profile. Switch first with: `cfgd profile switch <other>`",
                name
            ),
            serde_json::json!({}),
        ));
    }
    let declared_conflict = run
        .config()
        .is_ok_and(|cfg| cfgd_core::config::declared_profile(&cfg.spec) == Some(name));
    if declared_conflict {
        return Err(crate::cli::cli_error(
            name,
            "declared_profile",
            format!(
                "Cannot delete '{}' — it is spec.profile, the profile a machine runs when no override or hostProfiles entry selects one. Point spec.profile at another first with: `cfgd config set profile <other>`",
                name
            ),
            serde_json::json!({}),
        ));
    }

    // Safety: refuse if a hostProfiles entry runs it, which would leave every
    // machine bound to that entry with a profile that does not exist.
    if let Ok(cfg) = run.config() {
        let entries: Vec<&str> = cfg
            .spec
            .host_profiles
            .iter()
            .filter(|(_, profile)| profile.as_str() == name)
            .map(|(entry, _)| entry.as_str())
            .collect();
        if !entries.is_empty() {
            return Err(crate::cli::cli_error_with_hints(
                name,
                "host_profile_in_use",
                format!(
                    "Cannot delete '{}': spec.hostProfiles runs it for {}",
                    name,
                    entries.join(", ")
                ),
                serde_json::json!({ "entries": entries }),
                vec![cfgd_core::output::HintCommands::unconditional(
                    "Point each entry at another profile with `cfgd host set <name> <profile>` first",
                )],
            ));
        }
    }

    // Safety: refuse if inherited by other profiles
    let inheritors = profiles_inheriting(&pdir, name, printer)?;
    if !inheritors.is_empty() {
        return Err(crate::cli::cli_error(
            name,
            "inherited",
            format!(
                "Cannot delete '{}' — inherited by: {}",
                name,
                inheritors.join(", ")
            ),
            serde_json::json!({ "inheritors": inheritors }),
        ));
    }

    // Snapshot payload state and gather EVERY confirmation before ANY
    // mutation — an abort (Ctrl-C/EOF) at the second prompt must leave the
    // manifest intact, not report a half-finished delete as a failure.
    // `<name>/` belongs to the profile in both layouts: canonical keeps
    // profile.yaml inside it, legacy keeps files/.
    let profile_dir = pdir.join(name);
    let payload = if is_canonical {
        payload_dir_state(&profile_dir, Some(&profile_path))?
    } else {
        // The payload is the same kind of thing in both layouts, so a
        // non-empty legacy files/ dir gets the same prompt gate as a
        // payload-bearing canonical dir; empty/absent stays silent cleanup.
        payload_dir_state(&profile_dir.join("files"), None)?
    };

    if !yes
        && !crate::cli::error::confirm_or_refuse(
            printer,
            &format!("Delete profile '{name}'?"),
            name,
            &format!("Deleting profile '{name}'"),
            "delete it",
        )?
    {
        printer.emit(
            Doc::new()
                .status(Role::Info, "Cancelled")
                .with_data(serde_json::json!({
                    "name": name,
                    "cancelled": true,
                })),
        );
        return Ok(());
    }

    let remove_payload = match &payload {
        Some((dir, true)) => {
            yes || crate::cli::error::confirm_or_refuse(
                printer,
                &format!(
                    "Profile directory '{}' still contains payload files — remove it too?",
                    cfgd_core::fold_home_in_text(&dir.posix().to_string())
                ),
                name,
                &format!("Deleting the files of profile '{name}'"),
                "delete them",
            )?
        }
        _ => false,
    };

    std::fs::remove_file(&profile_path)?;

    if let Some((dir, has_payload)) = payload {
        cleanup_payload_dir(printer, &dir, has_payload, remove_payload)?;
    }
    // Legacy layout only: files/ was handled above, so the now-possibly-empty
    // parent `<name>/` gets a silent cleanup too. The asymmetry is
    // intentional — in the canonical layout the parent IS the payload dir.
    if !is_canonical && profile_dir.is_dir() && std::fs::read_dir(&profile_dir)?.next().is_none() {
        std::fs::remove_dir(&profile_dir)?;
    }

    printer.emit(
        Doc::new()
            .status(Role::Ok, "Deleted")
            .with_data(serde_json::json!({
                "name": name,
                "cancelled": false,
            })),
    );

    update_workflow_best_effort(cli, printer);

    Ok(())
}
