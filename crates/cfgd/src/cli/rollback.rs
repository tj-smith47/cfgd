use super::*;

use cfgd_core::output::{Doc, Printer, Role, TitleLabel, condense_script_label};

/// Refuse an apply id the store holds no row for. Typed as
/// `StateError::ApplyNotFound`, so it exits 6 like every other name that is not
/// there and `-o json` says `not_found`.
pub(super) fn require_apply(
    state: &cfgd_core::state::StateStore,
    apply_id: i64,
) -> anyhow::Result<()> {
    if state.get_apply(apply_id)?.is_some() {
        return Ok(());
    }
    Err(apply_not_found(apply_id))
}

fn apply_not_found(apply_id: i64) -> anyhow::Error {
    let e = cfgd_core::errors::CfgdError::State(cfgd_core::errors::StateError::ApplyNotFound {
        apply_id,
    });
    let message = e.to_string();
    crate::cli::cli_error_ctx(
        e.into(),
        apply_id.to_string(),
        "not_found",
        message,
        serde_json::json!({}),
    )
}

/// The run's state store, once it is known to hold apply `apply_id`. With no
/// store yet no apply was recorded, and the refusal creates none.
pub(super) fn open_store_holding(
    apply_id: i64,
    state_dir: Option<&Path>,
    scope: cfgd_core::Scope,
) -> anyhow::Result<cfgd_core::state::StateStore> {
    let state =
        open_existing_state_store(state_dir, scope)?.ok_or_else(|| apply_not_found(apply_id))?;
    require_apply(&state, apply_id)?;
    Ok(state)
}

pub fn cmd_rollback(
    printer: &Printer,
    apply_id: i64,
    yes: bool,
    own: &cfgd_core::reconciler::DeploySources,
    state_dir: Option<&Path>,
    scope: cfgd_core::Scope,
) -> anyhow::Result<()> {
    let state = open_store_holding(apply_id, state_dir, scope)?;

    let target_backups = state.get_apply_backups(apply_id)?;
    let after_backups = state.file_backups_after_apply(apply_id)?;
    let after_entries = state.journal_entries_after_apply(apply_id)?;

    let mut file_paths = std::collections::HashSet::new();
    for bk in &target_backups {
        file_paths.insert(bk.file_path.clone());
    }
    for bk in &after_backups {
        file_paths.insert(bk.file_path.clone());
    }
    let file_count = file_paths.len();
    let non_file_actions: Vec<String> = after_entries
        .iter()
        .filter(|e| !e.is_undone_by(&file_paths))
        .map(|e| e.resource_id.clone())
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    let non_file_count = non_file_actions.len();

    printer.heading_title(&TitleLabel::new("Rollback", format!("#{apply_id}")));
    let mut kv_pairs: Vec<(String, String)> = vec![(
        "File backups to restore".to_string(),
        file_count.to_string(),
    )];
    if non_file_count > 0 {
        kv_pairs.push(("Non-File Actions".to_string(), non_file_count.to_string()));
    }
    printer.kv_block(kv_pairs);

    if file_count == 0 && non_file_count == 0 {
        printer.emit(
            Doc::new()
                .status(
                    Role::Info,
                    "No subsequent changes to roll back — system is already at this apply",
                )
                .with_data(&RollbackOutput {
                    apply_id,
                    files_restored: 0,
                    files_removed: 0,
                    files_failed: 0,
                    non_file_actions: Vec::new(),
                }),
        );
        return Ok(());
    }

    if !yes
        && !crate::cli::error::confirm_or_refuse(
            printer,
            "Roll back to this apply?",
            &apply_id.to_string(),
            &format!("A rollback to apply {apply_id}"),
            "roll back",
        )?
    {
        printer.emit(
            Doc::new()
                .status(Role::Info, "Aborted")
                .with_data(&RollbackOutput {
                    apply_id,
                    files_restored: 0,
                    files_removed: 0,
                    files_failed: 0,
                    non_file_actions: Vec::new(),
                }),
        );
        return Ok(());
    }

    let registry = ProviderRegistry::new();
    // recorded-scope-ok: a rollback restores a recorded file set and writes no
    // `applies` row of its own
    // whole-picture-ok: a rollback restores a recorded file set and records or
    // retires no managed-resource row
    let reconciler = Reconciler::new(&registry, &state);
    // A rollback restores a file set, so it reports under the phase name file
    // work carries everywhere else in cfgd.
    let result = {
        let rb_sec =
            printer.section_phase(&cfgd_core::reconciler::PhaseName::Files.section_label());
        // `restore_recorded_file` warns through a bare `&Printer`; without
        // inheritance its warnings would land at column 0, outside the phase
        // whose files they are about.
        let _inherit = printer.depth_inheritance();
        let r = reconciler.rollback_apply(apply_id, own, printer)?;
        let processed = r.files_restored + r.files_removed;
        let (role, msg) = if processed == 0 {
            (Role::Info, "No files affected".to_string())
        } else {
            (
                Role::Ok,
                format!("{} processed", cfgd_core::pluralize(processed, "file")),
            )
        };
        rb_sec.status_simple(role, msg);
        if r.files_restored > 0 {
            rb_sec.status_simple(
                Role::Ok,
                format!(
                    "{} restored from backup",
                    cfgd_core::pluralize(r.files_restored, "file")
                ),
            );
        }
        if r.files_removed > 0 {
            rb_sec.status_simple(
                Role::Ok,
                format!(
                    "{} newly created {} removed",
                    r.files_removed,
                    cfgd_core::plural_noun(r.files_removed, "file")
                ),
            );
        }
        r
    };

    if !result.non_file_actions.is_empty() {
        printer.status_simple(
            Role::Warn,
            format!(
                "{} {} manual review",
                cfgd_core::pluralize(result.non_file_actions.len(), "non-file action"),
                cfgd_core::agreeing_verb(result.non_file_actions.len(), "require")
            ),
        );
        let nf_sec = printer.section("Actions");
        for (action_type, resource_id) in &result.non_file_actions {
            // A "script" resource_id is the raw journal-recorded run_str
            // body — condense only for this row, never the payload below.
            if action_type == "script" {
                nf_sec.kv(action_type, condense_script_label(resource_id));
            } else {
                nf_sec.kv(action_type, resource_id);
            }
        }
    }

    printer.emit(build_rollback_doc(&RollbackOutput {
        apply_id,
        files_restored: result.files_restored,
        files_removed: result.files_removed,
        files_failed: result.files_failed,
        non_file_actions: result
            .non_file_actions
            .iter()
            .map(|(_, rid)| rid.clone())
            .collect(),
    }));

    if result.files_failed > 0 {
        return Err(crate::cli::reported_exit(
            cfgd_core::exit::ExitCode::ApplyFailed,
        ));
    }
    Ok(())
}

/// Sole place the Rollback final Role/subject is decided. Inline emits at
/// every callsite would fork the rule; route through this helper instead.
pub fn build_rollback_doc(output: &RollbackOutput) -> Doc {
    if output.files_failed > 0 {
        return Doc::new()
            .status(
                // no-next-step: the rows above name each path and what is in the way
                Role::Fail,
                format!(
                    "{} not rolled back",
                    cfgd_core::pluralize(output.files_failed, "path")
                ),
            )
            .with_data(output);
    }
    if output.files_restored == 0 && output.files_removed == 0 {
        return Doc::new()
            .status(Role::Info, "No files were changed during rollback")
            .with_data(output);
    }
    // A rollback is the one mutation that moves the MACHINE away from the
    // declared config, so it closes on the command that reads the divergence
    // it just created — never on the apply, which would undo it.
    Doc::new()
        .status(Role::Ok, "Rolled back")
        .hint(crate::cli::success_next_step(
            crate::cli::Mutation::RolledBack,
        ))
        .with_data(output)
}
