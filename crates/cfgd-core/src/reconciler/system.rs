use std::path::PathBuf;

use crate::config::MergedProfile;
use crate::errors::Result;
use crate::modules::ResolvedModule;
use crate::output::Printer;
use crate::providers::{NoteSink, SystemConfigurator, SystemContext};

use super::types::SystemAction;

impl<'a> super::Reconciler<'a> {
    /// Run `configurator` and record each file it wrote, those of a run that
    /// failed later included. That run's own error is the one returned. Answers the
    /// files it changed, as the journal stores them, when it changes nothing else.
    fn configure(
        &self,
        apply_id: i64,
        configurator: &dyn SystemConfigurator,
        desired: &serde_yaml::Value,
        cx: &SystemContext<'_>,
    ) -> Result<Option<String>> {
        let recorded_ahead = self.record_environment_files(apply_id, configurator, desired)?;
        let applied = configurator.apply(desired, cx);
        self.forget_unwritten(apply_id, &recorded_ahead)?;
        let written = cx.take_written();
        let recorded = match written.is_empty() {
            true => Ok(()),
            false => self.record_all_written(&written),
        };
        if applied.is_err()
            && let Err(e) = &recorded
        {
            // tracing-ok: the run fails for the other reason; the next backup copies the files
            tracing::warn!("failed to record what {} wrote: {}", configurator.name(), e);
        }
        applied.and(recorded)?;
        if !configurator.changes_environment_files_alone() {
            return Ok(None);
        }
        let mut changed = Vec::new();
        for path in configurator.environment_files(desired)? {
            let key = crate::to_posix_fs_key(&path);
            if self.state.get_file_backup(apply_id, &key)?.is_some() {
                changed.push(key);
            }
        }
        Ok(serde_json::to_string(&changed).ok())
    }

    /// Record what stands in each file `configurator` sets environment variables
    /// in, so a rollback can put it back. Answers the paths this call recorded.
    fn record_environment_files(
        &self,
        apply_id: i64,
        configurator: &dyn SystemConfigurator,
        desired: &serde_yaml::Value,
    ) -> Result<Vec<PathBuf>> {
        let mut recorded = Vec::new();
        for path in configurator.environment_files(desired)? {
            let key = crate::to_posix_fs_key(&path);
            if self.state.get_file_backup(apply_id, &key)?.is_none() {
                // The configurator says itself what it could not read.
                self.record_found(apply_id, &path, true, None, true)?;
                recorded.push(path.clone());
            }
            self.env_paths.borrow_mut().insert(path);
        }
        Ok(recorded)
    }

    /// Drop the record of each of `paths` that holds what it held before: a
    /// rollback restores only the files the run wrote.
    fn forget_unwritten(&self, apply_id: i64, paths: &[PathBuf]) -> Result<()> {
        for path in paths {
            let key = crate::to_posix_fs_key(path);
            let before = self.state.get_file_backup(apply_id, &key)?;
            let now = super::tree::found_at(path, true).ok().flatten();
            let unwritten = match (&before, &now) {
                (Some(before), Some(now)) => {
                    before.existed
                        && before.content_hash == now.content_hash
                        && before.permissions == now.permissions
                        && before.was_symlink == now.is_symlink
                }
                (Some(before), None) => !before.existed,
                (None, _) => false,
            };
            if unwritten {
                self.state.forget_file_backup(apply_id, &key)?;
            }
        }
        Ok(())
    }

    pub(super) fn apply_system_action(
        &self,
        apply_id: i64,
        action: &SystemAction,
        profile: &MergedProfile,
        modules: &[ResolvedModule],
        printer: &Printer,
        notes: &NoteSink,
    ) -> Result<(String, Option<String>)> {
        match action {
            SystemAction::SetValue {
                configurator,
                key,
                desired,
                current,
                ..
            } => {
                // Resolve the desired value from the EFFECTIVE system map (profile ⊕
                // modules), the same source plan_system uses. Reading profile.system
                // alone would miss a module-contributed configurator key — the action
                // plans but the apply silently no-ops (the original module-vs-profile
                // coherence gap this branch closes).
                let (system, _) = crate::effective::effective_system_map(profile, modules);
                if let Some(desired_value) = system.get(configurator.as_str()) {
                    // The caller settles this action's one `system:<name>.<key>`
                    // line and drains the sink under it, so the configurator's
                    // narration renders attached to the work it describes.
                    let cx = SystemContext::with_notes(printer, notes).applying(desired_value);
                    for sc in self.registry.available_system_configurators() {
                        if sc.name() == configurator {
                            let changed = self.configure(apply_id, sc, desired_value, &cx)?;
                            let description = format!(
                                "system:{} ({} {} {})",
                                super::system_resource_key(configurator, key),
                                current,
                                printer.arrow(),
                                desired
                            );
                            return Ok((description, changed));
                        }
                    }
                }
                let id = super::system_resource_key(configurator, key);
                Ok((format!("system:{id}"), None))
            }
            SystemAction::ConfigureAfterInstall {
                configurator,
                tool,
                prerequisite_withheld,
                ..
            } => {
                // Re-probed rather than trusted: the plan was read before this
                // run's own Bootstrap phase installed the tool, and the
                // availability sweep the registry ran then is stale by exactly
                // that install.
                let Some(sc) = self
                    .registry
                    .system_configurators()
                    .iter()
                    .find(|sc| sc.name() == configurator && sc.is_available())
                else {
                    // A run whose scope left the install out never tried, so it
                    // reports what the plan already said rather than a failure
                    // it did not observe. The row is priced as withheld either
                    // way, off the same mark this reads.
                    if *prerequisite_withheld {
                        return Ok((format!("system:{configurator} (skipped)"), None));
                    }
                    return Err(crate::errors::SystemError::ConfiguratorUnavailable {
                        configurator: configurator.clone(),
                        tool: tool.clone(),
                    }
                    .into());
                };
                let (system, _) = crate::effective::effective_system_map(profile, modules);
                let Some(desired) = system.get(configurator.as_str()) else {
                    return Ok((format!("system:{configurator}"), None));
                };
                let cx = SystemContext::with_notes(printer, notes).applying(desired);
                let changed = self.configure(apply_id, sc.as_ref(), desired, &cx)?;
                Ok((format!("system:{configurator}"), changed))
            }
            SystemAction::Skip { configurator, .. } => {
                Ok((format!("system:{configurator} (skipped)"), None))
            }
        }
    }
}
