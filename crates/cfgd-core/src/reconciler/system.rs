use crate::config::MergedProfile;
use crate::errors::Result;
use crate::modules::ResolvedModule;
use crate::output::Printer;
use crate::providers::{NoteSink, SystemConfigurator, SystemContext};

use super::types::SystemAction;

impl<'a> super::Reconciler<'a> {
    /// Run `configurator` and record each file it wrote, those of a run that
    /// failed later included. That run's own error is the one returned.
    fn configure(
        &self,
        configurator: &dyn SystemConfigurator,
        desired: &serde_yaml::Value,
        cx: &SystemContext<'_>,
    ) -> Result<()> {
        let applied = configurator.apply(desired, cx);
        let written = cx.take_written();
        if written.is_empty() {
            return applied;
        }
        let recorded = self.record_all_written(&written, true);
        if applied.is_err()
            && let Err(e) = &recorded
        {
            // tracing-ok: the run fails for the other reason; the next backup copies the files
            tracing::warn!("failed to record what {} wrote: {}", configurator.name(), e);
        }
        applied.and(recorded)
    }

    pub(super) fn apply_system_action(
        &self,
        action: &SystemAction,
        profile: &MergedProfile,
        modules: &[ResolvedModule],
        printer: &Printer,
        notes: &NoteSink,
    ) -> Result<String> {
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
                    let cx = SystemContext::with_notes(printer, notes);
                    for sc in self.registry.available_system_configurators() {
                        if sc.name() == configurator {
                            self.configure(sc, desired_value, &cx)?;
                            return Ok(format!(
                                "system:{} ({} {} {})",
                                super::system_resource_key(configurator, key),
                                current,
                                printer.arrow(),
                                desired
                            ));
                        }
                    }
                }
                Ok(format!(
                    "system:{}",
                    super::system_resource_key(configurator, key)
                ))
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
                        return Ok(format!("system:{configurator} (skipped)"));
                    }
                    return Err(crate::errors::SystemError::ConfiguratorUnavailable {
                        configurator: configurator.clone(),
                        tool: tool.clone(),
                    }
                    .into());
                };
                let (system, _) = crate::effective::effective_system_map(profile, modules);
                let Some(desired) = system.get(configurator.as_str()) else {
                    return Ok(format!("system:{}", configurator));
                };
                let cx = SystemContext::with_notes(printer, notes);
                self.configure(sc.as_ref(), desired, &cx)?;
                Ok(format!("system:{}", configurator))
            }
            SystemAction::Skip { configurator, .. } => {
                Ok(format!("system:{} (skipped)", configurator))
            }
        }
    }
}
