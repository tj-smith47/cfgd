use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use crate::PathDisplayExt;
use crate::config::{LOCAL_LAYER, MergedProfile, ResolvedProfile};
use crate::errors::Result;
use crate::modules::ResolvedModule;
use crate::providers::{
    FileAction, PackageAction, PackageManager, PackageManagerExt, SecretAction,
};

use super::edits::{DeclaredEdits, WholeWrites};
use super::env::EnvPlanOutcome;
use super::env_files::merge_source_line;
use super::restore::content_hash_if_exists;
use super::types::{
    Action, EnvAction, ManagerAction, ModuleAction, ModuleActionKind, Owner, Phase, PhaseName,
    Plan, ReconcileContext, ScriptAction, ScriptPhase, SystemAction,
};

/// Actions tagged with the phase each is routed to.
pub(super) type RoutedActions = Vec<(PhaseName, Action)>;

/// The per-manager sort key `plan_modules` orders a module's package batches
/// by: (availability class, family, source-registering managers first within
/// the family, name), with the registry's resolved manager carried alongside
/// so the elision below never re-walks the registry.
type ManagerOrder<'a> = (
    u8,
    &'a str,
    bool,
    &'a String,
    Option<&'a dyn PackageManager>,
);

/// What a run does to the files one module declares.
enum FileWork {
    None,
    /// Not deployed, for the reason given.
    Refused(String),
    /// Whether each declared file is written, in declaration order.
    Deploy(Vec<bool>),
}

/// The phase a module action belongs to.
///
/// Total, and the ONE answer: every variant returns a phase and nothing panics,
/// so no emit site names a phase of its own. The two refusals used to share a
/// variant whose phase only `plan_modules` could tell apart, which is how a
/// refused file deploy inherited the meta phase's "counted nowhere" treatment.
fn phase_for_module_kind(kind: &ModuleActionKind) -> PhaseName {
    match kind {
        ModuleActionKind::RunScript { phase, .. } => match phase {
            ScriptPhase::PreApply | ScriptPhase::PreReconcile | ScriptPhase::PreBackup => {
                PhaseName::PreScripts
            }
            ScriptPhase::PostApply
            | ScriptPhase::PostReconcile
            | ScriptPhase::OnDrift
            | ScriptPhase::OnChange
            | ScriptPhase::PostBackup => PhaseName::PostScripts,
            // A `patch.script` filter runs inline through `PatchBinding`, never
            // as a planned lifecycle action — but the match must stay total.
            ScriptPhase::Patch => PhaseName::Files,
        },
        ModuleActionKind::InstallPackages { .. } => PhaseName::Packages,
        ModuleActionKind::DeployFiles { .. } => PhaseName::Files,
        // The refusal is FILE work withheld, so it stays attached to the phase
        // that work belongs to; a module the host declined whole names the meta
        // phase rather than the phase of any work it would have done.
        ModuleActionKind::FilesRefused { .. } => PhaseName::Files,
        ModuleActionKind::Skip { .. } => PhaseName::Modules,
    }
}

/// Build a module action tagged with the phase its kind routes to.
fn routed(module: &ResolvedModule, kind: ModuleActionKind) -> (PhaseName, Action) {
    (
        phase_for_module_kind(&kind),
        Action::Module(ModuleAction::with_origin(
            module.name.clone(),
            kind,
            module.origin.clone(),
        )),
    )
}

impl<'a> super::Reconciler<'a> {
    /// Generate a reconciliation plan.
    pub fn plan(
        &self,
        resolved: &ResolvedProfile,
        file_actions: Vec<FileAction>,
        pkg_actions: Vec<PackageAction>,
        module_actions: Vec<ResolvedModule>,
        context: ReconcileContext,
    ) -> Result<Plan> {
        self.plan_observed(
            resolved,
            file_actions,
            pkg_actions,
            module_actions,
            context,
            &mut |_| {},
        )
    }

    /// [`super::Reconciler::plan`], reporting each phase to `observe` as that phase's
    /// contents are computed.
    ///
    /// The seam exists so a command can narrate a plan while it is being built
    /// instead of standing silent until the whole tree is ready. `observe` fires
    /// at real computation boundaries, in COMPUTATION order rather than render
    /// order — the two differ because the phases are not independent: no bucket
    /// is final until module work has been routed into it, `Bootstrap` is
    /// planned from the package work that survived dedup, and the caller hands
    /// `file_actions` in already computed. Two phases therefore never fire.
    /// `Files` fires for the conflict sweep that hashes every declared source,
    /// which is the only file work this function does; `PostScripts` fires not
    /// at all, because profile post-scripts are computed in the same pass as
    /// pre-scripts and a module's own are computed under `Modules`.
    ///
    /// Observation changes nothing about the plan: the `Plan` this returns is
    /// the one [`super::Reconciler::plan`] returns for the same inputs.
    pub fn plan_observed(
        &self,
        resolved: &ResolvedProfile,
        mut file_actions: Vec<FileAction>,
        pkg_actions: Vec<PackageAction>,
        module_actions: Vec<ResolvedModule>,
        context: ReconcileContext,
        observe: &mut dyn FnMut(PhaseName),
    ) -> Result<Plan> {
        if self.home.is_none()
            && let Some(refusal) = super::unresolved_home_refusal(
                Some(self.state),
                &resolved.merged,
                context,
                module_actions.iter().map(super::ModuleHomeUse::from),
                Some(self.registry),
            )
        {
            return Err(refusal.into());
        }

        // Conflict detection: check for multiple sources targeting the same path
        observe(PhaseName::Files);
        Self::detect_file_conflicts(&file_actions, &module_actions)?;

        // A module file declaring a source that does not exist is a broken
        // declaration, refused while the plan is read — the moment the
        // profile file path refuses it — so a fresh home cannot settle
        // "unchanged" over files that were never written. `Patch` entries
        // need no source, and an absent `private` source already resolved
        // to nothing.
        for module in &module_actions {
            // A platform-gated module plans a single Skip and deploys
            // nothing, so its declarations are not judged on this host.
            if module.platform_skip_reason.is_some() {
                continue;
            }
            for file in &module.files {
                if file.patch.is_none() && !file.source.exists() {
                    return Err(crate::errors::FileError::SourceNotFound {
                        path: file.source.clone(),
                    }
                    .into());
                }
            }
        }

        self.check_delivered_places(&resolved.merged, &module_actions)?;

        // Ahead of the writes, one of which may need the path a removed entry held.
        let withdrawals = self.plan_withdrawals(resolved, &module_actions, &file_actions)?;
        file_actions.splice(0..0, withdrawals);

        // The profile is the document the user edited, so every action derived
        // from the merged profile is owned by its leaf profile name.
        let profile = Owner::profile(resolved.profile_name());

        observe(PhaseName::PreScripts);
        let (mut pre_script_actions, mut post_script_actions) =
            self.plan_scripts(&resolved.merged, context);

        // Module work is attributed to the phase whose KIND it is, so a
        // module's packages sit beside the profile's in `Packages` rather than
        // in a bucket of their own. Packages are grouped with system/native
        // managers first, then bootstrappable managers, so build deps are
        // installed before packages that need them.
        observe(PhaseName::Modules);
        let edits = DeclaredEdits::of(
            Some(self.state),
            self.config_dir.as_deref(),
            resolved,
            &module_actions,
        )?;
        let (mut module_routed, env_gated_hooks) = self.plan_modules(
            &module_actions,
            resolved.profile_name(),
            context,
            &file_actions,
            &edits,
        )?;
        let mut whole_writes = WholeWrites::of_file_actions(&file_actions);
        for (_, action) in &module_routed {
            if let Action::Module(ModuleAction {
                kind: ModuleActionKind::DeployFiles { files, .. },
                ..
            }) = action
            {
                whole_writes.add_module_files(files);
            }
        }
        Self::plan_lost_patches(resolved, &whole_writes, &edits, &mut file_actions)?;

        // Cross-scope package dedup: a (manager, resolved_name) declared in both a
        // module and the profile (or in two modules) installs once. Module installs
        // win because module-owned package work is dispatched first (Rule P's
        // tier 0) and a module's postApply may need the package present; among
        // modules the earlier one wins (module-order walk).
        observe(PhaseName::Packages);
        let claimed = Self::dedup_module_packages(&mut module_routed);

        // Profile-level packages are applied after module packages so module
        // deps are available — an execution-order property held by
        // `Phase::dispatch_order`, not by the phase list. Profile entries
        // already claimed by a module install are dropped here so the package
        // installs only once.
        let profile_packages = self.keep_module_packages(
            Self::filter_profile_packages(pkg_actions, &claimed),
            &module_actions,
        );

        // Bootstrap: the managers that create binaries, then the env file
        // that publishes where they live, then the live-session broadcast. It
        // is planned from the package work that SURVIVED dedup and filtering,
        // because a manager whose every install was claimed elsewhere has no
        // consumer left in this run and must not mint a node — a converged
        // host plans nothing, which is what keeps a daemon tick from running
        // `apt update` on every interval.
        observe(PhaseName::Bootstrap);
        // Read once, from the resolution that already applied every `prefer`
        // and `aliases` the module wrote, and BEFORE the elision below drops
        // the entries those routes were minted from.
        let declared_routes = super::managers::declared_manager_routes(&module_routed);
        // The `System` and `Secrets` phases are planned further down but run
        // after this one, so the tools they need are collected here and
        // installed as prerequisites of the same run.
        let deferred_tools = self.deferred_tools(&resolved.merged, &module_actions);
        // A manager this host HOLDS, below the floor its module declared or at a
        // version nothing could read. Judged in this grammar too, and only
        // built where one of the two folds below has something to judge: the map
        // allocates a key per registered manager, and the overwhelmingly common
        // plan carries neither a confirmed floor nor a held one.
        let unmet_held = || {
            module_actions
                .iter()
                .filter(|m| m.platform_skip_reason.is_none())
                .flat_map(|m| m.held_managers.iter())
                .filter(|h| !h.judgment.met())
        };
        let floor_managers = if module_actions
            .iter()
            .any(|m| !m.floor_bootstraps.is_empty())
            || unmet_held().next().is_some()
        {
            self.registry.manager_map()
        } else {
            HashMap::new()
        };
        // A floor no available manager met, confirmed at resolution time: the
        // manager itself joins the run's membership, and `plan_managers` mints
        // its own cascade node. The module's entry resolved to no package at
        // all, so nothing here has to be elided afterwards. Two modules may
        // ask for one manager, and the run can only deliver one copy of it, so
        // the higher floor is what the node carries: it satisfies both, where
        // the lower one leaves the stricter module quietly short.
        let mut floor_routes: BTreeMap<String, String> = BTreeMap::new();
        for route in module_actions
            .iter()
            .flat_map(|m| m.floor_bootstraps.iter())
        {
            // The same dedup the effective set makes when two modules floor one
            // package, so a floor cannot survive here and lose there: judged in
            // the grammar of the manager being provisioned, since that is whose
            // versions both floors are written in.
            let kept = crate::effective::stricter_floor(
                &floor_routes.remove(&route.package),
                &Some(route.floor.clone()),
                floor_managers.get(&route.package).copied(),
            );
            if let Some(kept) = kept {
                floor_routes.insert(route.package.clone(), kept);
            }
        }
        // The same fold over the managers already ON this host, whose floor no
        // bootstrap can raise. One node per manager, because two modules
        // flooring one copy of a toolchain are one fact about the machine, and
        // the node judges the binary again at execution; a version read while
        // the plan was being built is not trusted.
        let held_floors =
            super::types::fold_held_floors(unmet_held(), |name| floor_managers.get(name).copied());
        let floor_wanted: Vec<String> = floor_routes.keys().cloned().collect();
        let mut manager_actions = super::managers::plan_managers_with_routes(
            self.registry,
            &profile_packages,
            &module_routed,
            &declared_routes,
            &floor_routes,
            &floor_wanted,
            &deferred_tools,
        );
        // A tool this plan's own cascade provisions as a MANAGER is already
        // the run's statement about that tool; a bare module entry naming it
        // under the platform default is a second, weaker one and would land a
        // second copy through a manager that never delivered the first. Judged
        // by the one elision predicate, with the plan's provisions in the
        // slot the apply fills from what actually landed. Dropping an entry
        // can retire a manager's last consumer, so the nodes are planned
        // again over what survived.
        if let Some(relied_on) = self.elide_provisioned_tools(&mut module_routed, &manager_actions)
        {
            manager_actions = super::managers::plan_managers_with_routes(
                self.registry,
                &profile_packages,
                &module_routed,
                &declared_routes,
                &floor_routes,
                &[relied_on, floor_wanted].concat(),
                &deferred_tools,
            );
        }

        // Appended after the elision rebuild: these nodes install nothing, so
        // no consumer of theirs can be dropped and no rebuild can retire them.
        manager_actions.extend(held_floors.into_iter().map(|(manager, fold)| {
            Action::Manager(ManagerAction::HeldFloor {
                manager,
                floor: fold.floor,
                declared: fold.declared,
            })
        }));

        // The env file publishes where a manager's binaries live, so it has to
        // know about a manager this very run is about to provision, not only
        // the ones past runs already recorded — otherwise a script sourcing
        // the freshly-written env file right after `cfgd apply` still can't
        // find a binary the same run just installed.
        let path_dirs = super::managers::fold_provision_path_dirs(
            self.registry,
            &manager_actions,
            super::env::recorded_manager_path_dirs(self.state, &resolved.merged, &module_actions),
        );
        let env_plan = self.plan_env(
            super::LayeredEnv::of(resolved, &module_actions),
            resolved.merged.env_scope,
            &[], // Secret envs are not yet resolved at plan time; they are
            // injected during the apply phase after ResolveEnv actions run.
            &path_dirs,
            &super::env::recorded_managed_env_files(self.state),
        )?;

        // The env-gated hooks deferred by `plan_modules`: a module's hooks
        // revive off the env surface only when its OWN env/alias entries
        // moved between the deployed primary env file and the content this
        // plan writes — another layer rewriting the shared surface is that
        // layer's work, not this module's, so its hooks stay dropped. No
        // planned primary rewrite means no declared entry moved (every entry
        // renders into that file), so nothing revives; an unanswerable
        // baseline fails OPEN and revives. Safe to fold in this late —
        // `dedup_module_packages` and `plan_managers` above read only
        // `InstallPackages` actions, and hooks are none.
        let EnvPlanOutcome {
            actions: mut env_actions,
            warnings,
            primary_write,
            source_lines,
        } = env_plan;
        // The line of an rc file this run writes whole goes in after that write, so
        // it leaves the phase that comes before the files, and one in place now is
        // planned again where the new content lacks it.
        let mut rc_edits = Vec::new();
        for (rc_path, line) in source_lines {
            if !whole_writes.cover(&rc_path) {
                continue;
            }
            let planned = env_actions.iter().position(|action| {
                matches!(action, Action::Env(EnvAction::InjectSourceLine { rc_path: at, .. })
                    if *at == rc_path)
            });
            if let Some(at) = planned {
                rc_edits.push(env_actions.remove(at));
            } else if whole_writes.undo(&rc_path, |whole| {
                Some(merge_source_line(whole, &line).unwrap_or_else(|| whole.to_string()))
            }) {
                rc_edits.push(Action::Env(EnvAction::InjectSourceLine { rc_path, line }));
            }
        }
        for (module_name, hooks) in env_gated_hooks {
            let revive = match primary_write.as_ref() {
                None => false,
                Some(w) => match module_actions.iter().find(|m| m.name == module_name) {
                    None => true,
                    Some(m) => w.module_env_moved(&m.env, &m.aliases)?,
                },
            };
            if revive {
                module_routed.extend(hooks);
            }
        }

        let mut package_actions = profile_packages
            .into_iter()
            .map(Action::Package)
            .collect::<Vec<_>>();

        observe(PhaseName::System);
        let mut system_actions = self.plan_system(&resolved.merged, &module_actions)?;
        observe(PhaseName::Secrets);
        let mut secret_actions = self.plan_secrets(&resolved.merged)?;

        // The bucket order IS `PhaseName::EXECUTION_ORDER`, by construction: a
        // plan FILE is read back against that const, and a debug-only check is
        // stripped from the release binary that writes the files. The match is
        // exhaustive, so a phase added to the enum fails to compile here and
        // never reaches a reader in an order it does not expect. Each arm takes
        // its actions once, the phases being distinct.
        let mut buckets: Vec<(PhaseName, Vec<Action>)> = PhaseName::EXECUTION_ORDER
            .into_iter()
            .map(|name| {
                let actions = match name {
                    // `Modules` holds only platform-gated skips (the meta
                    // phase) and is first so a "not for this host" answer
                    // precedes every step.
                    PhaseName::Modules => Vec::new(),
                    PhaseName::PreScripts => std::mem::take(&mut pre_script_actions),
                    // One phase, three cfgd-owned groups in
                    // producer-before-consumer order: `cfgd:managers` creates
                    // the binaries, `cfgd:env` publishes where they live,
                    // `cfgd:session` broadcasts. `Owner::sort_key` orders the
                    // groups; the concatenation order here is irrelevant.
                    PhaseName::Bootstrap => std::mem::take(&mut manager_actions)
                        .into_iter()
                        .chain(std::mem::take(&mut env_actions))
                        .collect(),
                    PhaseName::Packages => std::mem::take(&mut package_actions),
                    // `Files` precedes `System` so a file is materialised
                    // before anything that consumes it: a unit file deployed
                    // through `files:` has to exist before `systemctl enable`
                    // names it.
                    PhaseName::Files => std::mem::take(&mut file_actions)
                        .into_iter()
                        .map(Action::File)
                        .chain(std::mem::take(&mut rc_edits))
                        .collect(),
                    PhaseName::System => std::mem::take(&mut system_actions),
                    PhaseName::Secrets => std::mem::take(&mut secret_actions),
                    PhaseName::PostScripts => std::mem::take(&mut post_script_actions),
                };
                (name, actions)
            })
            .collect();

        for (phase_name, action) in module_routed {
            if let Some((_, bucket)) = buckets.iter_mut().find(|(n, _)| *n == phase_name) {
                bucket.push(action);
            }
        }

        let mut phases: Vec<Phase> = buckets
            .into_iter()
            .map(|(name, actions)| Phase::from_actions(name, &profile, actions))
            .collect();

        // A phase with no actions is not a step the run will take — it is an
        // artifact of every phase being constructed unconditionally. Applying a
        // module with no profile (`init --apply-module`) resolves an empty
        // profile, so files/packages/system materialized as empty phases that
        // rendered "(nothing to do)" beside phases doing real work. Drop them
        // here, at the source, so display, `-o json`, and apply all agree.
        phases.retain(|p| !p.is_empty());

        Ok(Plan { phases, warnings })
    }

    /// Check for file target conflicts across profile files and module files.
    /// Two sources targeting the same path with identical content is allowed;
    /// different content is an error. A patch edits what the others put there.
    pub(super) fn detect_file_conflicts(
        file_actions: &[FileAction],
        modules: &[ResolvedModule],
    ) -> Result<()> {
        // Map of target path → (source description, content hash)
        let mut targets: HashMap<PathBuf, (String, Option<String>)> = HashMap::new();

        // Collect from profile file actions
        for action in file_actions {
            let (source, target) = match action {
                FileAction::Create {
                    source,
                    target,
                    patch: None,
                    ..
                }
                | FileAction::Update {
                    source,
                    target,
                    patch: None,
                    ..
                } => (source, target),
                _ => continue,
            };
            let hash = content_hash_if_exists(source);
            let label = format!("profile:{}", source.posix());
            if let Some((existing_label, existing_hash)) = targets.get(target) {
                if hash != *existing_hash {
                    return Err(crate::errors::FileError::Conflict {
                        target: target.clone(),
                        source_a: existing_label.clone(),
                        source_b: label,
                    }
                    .into());
                }
            } else {
                targets.insert(target.clone(), (label, hash));
            }
        }

        // Collect from module file deploy actions
        for module in modules {
            for file in module.files.iter().filter(|file| file.patch.is_none()) {
                let target = file.target.clone();
                let hash = content_hash_if_exists(&file.source);
                let label = format!("module:{}", module.name);
                if let Some((existing_label, existing_hash)) = targets.get(&target) {
                    if hash != *existing_hash {
                        return Err(crate::errors::FileError::Conflict {
                            target,
                            source_a: existing_label.clone(),
                            source_b: label,
                        }
                        .into());
                    }
                } else {
                    targets.insert(target, (label, hash));
                }
            }
        }

        Ok(())
    }

    /// The tools a consumer outside the manager graph needs on this machine,
    /// each paired with the token naming that consumer.
    ///
    /// A system configurator and a secret backend are both "unavailable" for a
    /// reason a package manager can fix, and both run in a phase the plan
    /// reaches after `Bootstrap`. Naming them here is what lets one
    /// `cfgd apply` install `gsettings` and then set the settings that
    /// configurator owns, instead of reporting a skip a second run would have
    /// to clear.
    pub(super) fn deferred_tools(
        &self,
        profile: &MergedProfile,
        modules: &[ResolvedModule],
    ) -> Vec<(String, String)> {
        let mut tools: Vec<(String, String)> =
            crate::effective::effective_system_map(profile, modules)
                .0
                .keys()
                .filter_map(|key| {
                    self.configurator_tool_to_install(key)
                        .map(|tool| (tool.to_string(), format!("system:{key}")))
                })
                .collect();

        // Only for a secret the backend would actually decrypt: a profile whose
        // every secret is a provider reference gives sops nothing to do, and
        // installing it would be a package nothing in the run consumes.
        if profile.secrets.iter().any(|s| {
            s.target.is_some() && crate::providers::parse_secret_reference(&s.source).is_none()
        }) && let Some((tool, consumer)) = self.secret_backend_tool()
        {
            tools.push((tool.to_string(), consumer));
        }
        for secret in &profile.secrets {
            if let Some((provider, _)) = crate::providers::parse_secret_reference(&secret.source)
                && let Some((tool, consumer)) = self.secret_provider_tool(provider)
            {
                tools.push((tool.to_string(), consumer));
            }
        }
        tools.sort();
        tools.dedup();
        tools
    }

    /// The tool a registered-but-unavailable configurator needs, when this run
    /// can actually install it.
    ///
    /// `None` for a configurator that is available, for a key nothing
    /// registers, for one whose unavailability no package can fix (it declares
    /// no tool) and for one whose tool no registered manager packages — each of
    /// which keeps the skip row the planner already writes.
    pub(super) fn configurator_tool_to_install(&self, key: &str) -> Option<&'static str> {
        let sc = self
            .registry
            .system_configurators()
            .iter()
            .find(|c| c.name() == key)?;
        if sc.is_available() {
            return None;
        }
        let tool = sc.required_tool()?;
        super::managers::registry_tool_route(self.registry, tool).map(|_| tool)
    }

    /// The same answer for the secret backend, with the token a prerequisite
    /// node names it by.
    fn secret_backend_tool(&self) -> Option<(&'static str, String)> {
        let backend = self.registry.secret_backend.as_ref()?;
        if backend.is_available() {
            return None;
        }
        let tool = backend.required_tool()?;
        super::managers::registry_tool_route(self.registry, tool)
            .map(|_| (tool, format!("secret:{}", backend.name())))
    }

    /// The same answer for one secret provider.
    fn secret_provider_tool(&self, provider: &str) -> Option<(&'static str, String)> {
        let p = self
            .registry
            .secret_providers
            .iter()
            .find(|p| p.name() == provider)?;
        if p.is_available() {
            return None;
        }
        let tool = p.required_tool()?;
        super::managers::registry_tool_route(self.registry, tool)
            .map(|_| (tool, format!("secret:{provider}")))
    }

    /// Why a declared secret's provider or backend is out of reach, naming the
    /// managers that would have installed its tool.
    fn secret_tool_unobtainable(&self, tool: Option<&'static str>) -> String {
        match tool {
            Some(tool) => format!(" — {}", crate::providers::tool_unobtainable_reason(tool)),
            None => String::new(),
        }
    }

    pub(super) fn plan_system(
        &self,
        profile: &MergedProfile,
        modules: &[ResolvedModule],
    ) -> Result<Vec<Action>> {
        let (system, layer_sources) = crate::effective::effective_system_map(profile, modules);
        let declared_by = |id: &str| {
            let claim = layer_sources.system_owner(id);
            let layer = claim.map(|c| c.layer.as_str()).filter(|l| !l.is_empty());
            (
                layer.unwrap_or(LOCAL_LAYER).to_string(),
                claim.and_then(|c| c.module.clone()),
            )
        };

        let mut actions = Vec::new();

        // One sweep for both loops below: the second asks which keys no
        // available configurator claims, which is the same population.
        let available = self.registry.available_system_configurators();

        for configurator in &available {
            if let Some(desired) = system.get(configurator.name()) {
                let drifts = configurator.diff(desired)?;
                for drift in drifts {
                    crate::reconciler::debug_assert_system_key_undoubled(
                        configurator.name(),
                        &drift.key,
                    );
                    let rid = super::format::system_resource_key(configurator.name(), &drift.key);
                    let (origin, module) = declared_by(&rid);
                    actions.push(Action::System(SystemAction::SetValue {
                        configurator: configurator.name().to_string(),
                        key: drift.key,
                        desired: drift.expected,
                        current: drift.actual,
                        origin,
                        module,
                    }));
                }
            }
        }

        // Surface system keys that won't be applied, distinguishing "this host
        // can't run it" from "cfgd has no such configurator" — a registered-but-
        // unavailable configurator (e.g. systemdUnits where systemctl is absent)
        // must not masquerade as "not registered".
        for key in system.keys() {
            if available.iter().any(|c| c.name() == key) {
                continue;
            }
            // Unavailable only because its tool is missing, and this run can
            // install it: the `Bootstrap` phase ahead of us schedules the
            // install, so the settings are configured in this run rather than
            // skipped until the next one. The desired set is read at execute
            // time, `diff` being unrunnable while the tool is absent.
            let (origin, module) = declared_by(key);
            if let Some(tool) = self.configurator_tool_to_install(key) {
                actions.push(Action::System(SystemAction::ConfigureAfterInstall {
                    configurator: key.clone(),
                    tool: tool.to_string(),
                    origin,
                    module,
                    prerequisite_withheld: false,
                }));
                continue;
            }
            let registered = self
                .registry
                .system_configurators()
                .iter()
                .any(|c| c.name() == key);
            let reason = if registered {
                let tool = self
                    .registry
                    .system_configurators()
                    .iter()
                    .find(|c| c.name() == key)
                    .and_then(|c| c.required_tool());
                format!(
                    "'{}' is not available on this host{}",
                    key,
                    self.secret_tool_unobtainable(tool)
                )
            } else {
                format!("no configurator registered for '{}'", key)
            };
            actions.push(Action::System(SystemAction::Skip {
                configurator: key.clone(),
                reason,
                origin,
                module,
                unknown: !registered,
            }));
        }

        Ok(actions)
    }

    pub(super) fn plan_secrets(&self, profile: &MergedProfile) -> Result<Vec<Action>> {
        let mut actions = Vec::new();

        // "Will this run be able to decrypt", not "can it right now": a
        // backend whose tool the `Bootstrap` phase is installing is usable by
        // the time `Secrets` runs, and planning the skip instead would leave
        // the file undecrypted for a run that has everything it needs.
        let backend_tool = self.secret_backend_tool();
        let has_backend = self
            .registry
            .secret_backend
            .as_ref()
            .map(|b| b.is_available())
            .unwrap_or(false)
            || backend_tool.is_some();

        for secret in &profile.secrets {
            let has_envs = secret.envs.as_ref().is_some_and(|e| !e.is_empty());
            // One declaration, one layer: the merge deduplicates a secret by
            // `source`, so every action this entry mints records under the same
            // layer whichever arm below builds it.
            let origin = profile
                .layer_sources
                .recording_layer("secret", &secret.source, LOCAL_LAYER)
                .to_string();

            // Check if it's a provider reference
            if let Some((provider_name, reference)) =
                crate::providers::parse_secret_reference(&secret.source)
            {
                let available = self
                    .registry
                    .secret_providers
                    .iter()
                    .any(|p| p.name() == provider_name && p.is_available())
                    || self.secret_provider_tool(provider_name).is_some();

                if available {
                    // File-targeting action when a target path is set
                    if let Some(ref target) = secret.target {
                        actions.push(Action::Secret(SecretAction::Resolve {
                            provider: provider_name.to_string(),
                            reference: reference.to_string(),
                            target: crate::expand_tilde(target, crate::SECRET_TARGET_ROLE)?,
                            template: secret.template.clone(),
                            origin: origin.clone(),
                        }));
                    }

                    // Env injection action when envs are specified
                    if has_envs {
                        actions.push(Action::Secret(SecretAction::ResolveEnv {
                            provider: provider_name.to_string(),
                            reference: reference.to_string(),
                            envs: secret.envs.clone().unwrap_or_default(),
                            template: secret.template.clone(),
                            origin: origin.clone(),
                        }));
                    }

                    // If neither target nor envs, skip (shouldn't happen due to validation)
                    if secret.target.is_none() && !has_envs {
                        actions.push(Action::Secret(SecretAction::Skip {
                            source: secret.source.clone(),
                            reason: "no target or envs specified".to_string(),
                            origin: origin.clone(),
                        }));
                    }
                } else {
                    let tool = self
                        .registry
                        .secret_providers
                        .iter()
                        .find(|p| p.name() == provider_name)
                        .and_then(|p| p.required_tool());
                    actions.push(Action::Secret(SecretAction::Skip {
                        source: secret.source.clone(),
                        reason: format!(
                            "provider '{}' not available{}",
                            provider_name,
                            self.secret_tool_unobtainable(tool)
                        ),
                        origin: origin.clone(),
                    }));
                }
            } else if secret.target.is_some() && has_backend {
                // SOPS/age encrypted file — only for file targets
                let backend_name = secret
                    .backend
                    .as_deref()
                    .or_else(|| self.registry.secret_backend.as_ref().map(|b| b.name()))
                    .unwrap_or("sops")
                    .to_string();

                // Resolved the way `apply_secret_action` resolves it, so the
                // stamped file is the one the decrypt will read.
                let source = std::path::Path::new(&secret.source);
                match self.config_dir.as_deref() {
                    Some(dir) => {
                        if let Ok(path) = crate::resolve_relative_path(source, dir) {
                            crate::record_config_input(&path);
                        }
                    }
                    None if source.is_absolute() => crate::record_config_input(source),
                    None => {}
                }

                actions.push(Action::Secret(SecretAction::Decrypt {
                    source: PathBuf::from(&secret.source),
                    target: secret
                        .target
                        .as_deref()
                        .map(|t| crate::expand_tilde(t, crate::SECRET_TARGET_ROLE))
                        .transpose()?
                        .unwrap_or_default(),
                    backend: backend_name,
                    origin: origin.clone(),
                }));

                if has_envs {
                    actions.push(Action::Secret(SecretAction::Skip {
                        source: secret.source.clone(),
                        reason: "env injection requires a secret provider reference; SOPS file targets cannot inject env vars".to_string(),
                        origin: origin.clone(),
                    }));
                }
            } else if secret.target.is_none() && has_envs && !has_backend {
                // Env-only secret without a provider reference — SOPS can't resolve
                // individual values for env injection
                actions.push(Action::Secret(SecretAction::Skip {
                    source: secret.source.clone(),
                    reason: "env injection requires a secret provider reference (e.g. 1password://, vault://)".to_string(),
                    origin: origin.clone(),
                }));
            } else if !has_backend {
                let tool = self
                    .registry
                    .secret_backend
                    .as_ref()
                    .and_then(|b| b.required_tool());
                actions.push(Action::Secret(SecretAction::Skip {
                    source: secret.source.clone(),
                    reason: format!(
                        "no secret backend available{}",
                        self.secret_tool_unobtainable(tool)
                    ),
                    origin: origin.clone(),
                }));
            }
        }

        Ok(actions)
    }

    fn plan_scripts(
        &self,
        profile: &MergedProfile,
        context: ReconcileContext,
    ) -> (Vec<Action>, Vec<Action>) {
        let scripts = &profile.scripts;
        let (pre_entries, pre_phase, post_entries, post_phase) = match context {
            ReconcileContext::Apply => (
                &scripts.pre_apply,
                ScriptPhase::PreApply,
                &scripts.post_apply,
                ScriptPhase::PostApply,
            ),
            ReconcileContext::Reconcile => (
                &scripts.pre_reconcile,
                ScriptPhase::PreReconcile,
                &scripts.post_reconcile,
                ScriptPhase::PostReconcile,
            ),
        };

        // The action's own id is its `run` string, which is also the key the
        // merge claimed the declaring layer under.
        let layer_of = |entry: &crate::config::ScriptEntry| {
            profile
                .layer_sources
                .recording_layer("script", entry.run_str(), LOCAL_LAYER)
                .to_string()
        };

        // Execution resolves a `run` path against the config dir; with none
        // wired, nothing here names a file this derivation could stamp.
        if let Some(dir) = self.config_dir.as_deref() {
            for entry in pre_entries.iter().chain(post_entries) {
                super::scripts::record_script_input(entry.run_str(), dir);
            }
        }

        let pre_actions = pre_entries
            .iter()
            .map(|entry| {
                Action::Script(ScriptAction::Run {
                    entry: entry.clone(),
                    phase: pre_phase.clone(),
                    origin: layer_of(entry),
                })
            })
            .collect();

        let post_actions = post_entries
            .iter()
            .map(|entry| {
                Action::Script(ScriptAction::Run {
                    entry: entry.clone(),
                    phase: post_phase.clone(),
                    origin: layer_of(entry),
                })
            })
            .collect();

        (pre_actions, post_actions)
    }

    /// Returns the module-routed actions plus the lifecycle hooks whose "does
    /// this module have work" question only the env plan can answer: a module
    /// whose packages and files all converged but which declares env/aliases
    /// has work exactly when its OWN env/alias contribution moves, and that
    /// surface is planned later, as a unit, by `plan_env`. The deferred hooks
    /// are grouped under the declaring module's name so the caller can revive
    /// each module's hooks per [`super::env::PrimaryEnvWrite::module_env_moved`]
    /// instead of reviving all of them whenever any env action was planned.
    ///
    /// `file_actions` are the profile's, whose whole writes take a module's edits
    /// away with those of the modules.
    pub(super) fn plan_modules(
        &self,
        modules: &[ResolvedModule],
        profile_name: &str,
        context: ReconcileContext,
        file_actions: &[FileAction],
        edits: &DeclaredEdits,
    ) -> Result<(RoutedActions, Vec<(String, RoutedActions)>)> {
        let mut actions = Vec::new();
        let mut env_gated_hooks = Vec::new();
        let file_work =
            self.plan_module_files(modules, profile_name, context, file_actions, edits)?;

        for (module, file_work) in modules.iter().zip(file_work) {
            // Platform-gated module: surface a single visible Skip and emit no
            // other actions. A Skip action reports changed=false and does not
            // fire onChange, so no apply-side handling is needed. It is the
            // whole module that is gated off this host, so it names the meta
            // phase rather than the phase of any work it would have done.
            if let Some(reason) = &module.platform_skip_reason {
                actions.push(routed(
                    module,
                    ModuleActionKind::Skip {
                        reason: reason.clone(),
                    },
                ));
                continue;
            }

            // Select pre/post scripts based on context
            let (pre_scripts, pre_phase, post_scripts, post_phase) = match context {
                ReconcileContext::Apply => (
                    &module.pre_apply_scripts,
                    ScriptPhase::PreApply,
                    &module.post_apply_scripts,
                    ScriptPhase::PostApply,
                ),
                ReconcileContext::Reconcile => (
                    &module.pre_reconcile_scripts,
                    ScriptPhase::PreReconcile,
                    &module.post_reconcile_scripts,
                    ScriptPhase::PostReconcile,
                ),
            };

            // The module's own body, buffered so the lifecycle hooks can be
            // gated on whether any of it survived elision: hooks exist to
            // bracket work, and a converged module performs none.
            let mut body: Vec<(PhaseName, Action)> = Vec::new();
            let mut work = 0usize;

            // Packages: group by manager for efficient batch install
            let mut by_manager: HashMap<String, Vec<crate::modules::ResolvedPackage>> =
                HashMap::new();
            for pkg in &module.packages {
                by_manager
                    .entry(pkg.manager.clone())
                    .or_default()
                    .push(pkg.clone());
            }

            // Sort managers: system/native managers first (apt, dnf, pacman, etc.),
            // then bootstrappable managers (brew, snap). This ensures build dependencies
            // are installed before packages that might need them.
            // The sort is the offer order, not the guarantee: what actually keeps
            // a bootstrappable manager's action from overlapping an available
            // one's is the dispatcher's serial gate around any action whose
            // manager is not currently available.
            // The class is computed once PER MANAGER, ahead of the sort, rather
            // than inside the comparator: `is_available()` is a PATH probe, and
            // a comparator runs it O(n log n) times per module.
            // The resolved manager travels WITH its class: the elision below
            // needs the very `&dyn PackageManager` this lookup already found,
            // and re-`find`ing it there walked the registry a second time per
            // manager per module.
            let mut manager_order: Vec<ManagerOrder<'_>> = by_manager
                .keys()
                .map(|mgr| {
                    let found = self
                        .registry
                        .package_managers()
                        .iter()
                        .find(|m| m.name() == mgr.as_str());
                    let class = match found {
                        Some(m) if m.is_available() => 0, // available (native) first
                        // Bootstrappable second — a manager with a plan to provision it.
                        Some(m) if m.can_bootstrap() => 1,
                        _ => 2, // unknown last
                    };
                    // A source-registering manager's installs go ahead of
                    // its OWN family: a formula may only exist in the tap
                    // being added by this very run. The family bound is
                    // the point — a tap has nothing to say about another
                    // family's packages, so it does not jump those.
                    let sources_last = !found.is_some_and(|m| m.registers_family_sources());
                    (
                        class,
                        crate::manager_family(mgr),
                        sources_last,
                        mgr,
                        found.map(|m| m.as_ref()),
                    )
                })
                .collect();
            // `(class, family, sources, name)`, not `class` alone: a key that
            // ties on `class` would otherwise fall back to
            // `HashMap::keys()`'s arbitrary, per-process order. Two managers
            // in the same class (`cargo` and `npm`, both `0`) would then emit
            // their `InstallPackages` actions in a different relative order on
            // every run — the plan tree's bullet order, the `-o json` payload
            // order, the journal `action_index`, and the phase's execution
            // offer order all read from this `Vec`.
            manager_order
                .sort_by(|a, b| (a.0, a.1, a.2, a.3.as_str()).cmp(&(b.0, b.1, b.2, b.3.as_str())));

            for (class, _, _, mgr_name, mgr) in manager_order {
                let mut resolved = by_manager[mgr_name].clone();
                // Only an AVAILABLE manager (class 0) can be asked what it
                // holds; a bootstrappable or unknown one is planned in full,
                // exactly as the profile-level planner does for the same case.
                if class == 0
                    && let Some(mgr) = mgr
                {
                    self.retain_uninstalled(mgr, &mut resolved);
                }
                // Nothing left to install is nothing to plan: the module has
                // already converged under this manager, and emitting the action
                // anyway is what made every plan re-list the whole declared set
                // and every apply re-shell to the manager for it.
                if resolved.is_empty() {
                    continue;
                }
                work += 1;
                body.push(routed(
                    module,
                    ModuleActionKind::InstallPackages { resolved },
                ));
            }

            match file_work {
                FileWork::None => {}
                FileWork::Refused(reason) => {
                    body.push(routed(module, ModuleActionKind::FilesRefused { reason }));
                }
                FileWork::Deploy(wanted) => {
                    let files = self.deployed_files(module, &wanted);
                    if !files.is_empty() {
                        work += 1;
                        body.push(routed(
                            module,
                            ModuleActionKind::DeployFiles {
                                files,
                                declared_total: module.files.len(),
                            },
                        ));
                    }
                }
            }

            // Lifecycle hooks bracket the module's work, so they are planned
            // only when some of it survived elision. A module that DECLARES
            // packages or files and planned none of them is converged, and a
            // converged module runs no hooks and renders nothing — the same
            // rule the render states as "nothing to do". A module declaring
            // no packages and no files keeps its scripts: they are the whole
            // of its content, and there is nothing for it to converge against.
            //
            // Declared env/aliases are a work surface too, but one this
            // planner cannot diff: the env surface is generated as a unit by
            // `plan_env`, later. A module that declares packages or files AND
            // env, all of whose diffable work converged, routes its hooks
            // through `env_gated_hooks` — revived when the module's OWN
            // env/alias entries move between the deployed primary env file
            // and the planned content, dropped when they hold (another
            // layer's change to the shared surface is that layer's work).
            // An unanswerable comparison fails OPEN and revives.
            //
            // "Declares no work" deliberately reads packages/files ALONE, not
            // env: a module with scripts and env but no packages or files
            // keeps its hooks unconditionally, because the scripts are the
            // whole of its content — env-gating it would make the module
            // inert on every run whose env surface happened to converge.
            let declares_work = !module.packages.is_empty() || !module.files.is_empty();
            let declares_env = !module.env.is_empty() || !module.aliases.is_empty();
            let hooks_now = work > 0 || !declares_work;
            let hooks_env_gated = !hooks_now && declares_env;
            let route_hooks = |scripts: &[crate::config::ScriptEntry], phase: &ScriptPhase| {
                scripts
                    .iter()
                    .map(|script| {
                        // Execution resolves a hook's `run` against its module's directory.
                        super::scripts::record_script_input(script.run_str(), &module.dir);
                        routed(
                            module,
                            ModuleActionKind::RunScript {
                                script: script.clone(),
                                phase: phase.clone(),
                            },
                        )
                    })
                    .collect::<Vec<_>>()
            };
            let mut gated: RoutedActions = Vec::new();
            if hooks_now {
                actions.extend(route_hooks(pre_scripts, &pre_phase));
            } else if hooks_env_gated {
                gated.extend(route_hooks(pre_scripts, &pre_phase));
            }
            actions.append(&mut body);
            if hooks_now {
                actions.extend(route_hooks(post_scripts, &post_phase));
            } else if hooks_env_gated {
                gated.extend(route_hooks(post_scripts, &post_phase));
            }
            if !gated.is_empty() {
                env_gated_hooks.push((module.name.clone(), gated));
            }
        }

        Ok((actions, env_gated_hooks))
    }

    /// What each of `modules` does to its files, in their order: the diff of every
    /// declared file against its target, plus the patches a whole write of this run
    /// takes away from a file that holds them now.
    fn plan_module_files(
        &self,
        modules: &[ResolvedModule],
        profile_name: &str,
        context: ReconcileContext,
        file_actions: &[FileAction],
        edits: &DeclaredEdits,
    ) -> Result<Vec<FileWork>> {
        let mut planned = modules
            .iter()
            .map(|module| {
                if module.platform_skip_reason.is_some() || module.files.is_empty() {
                    Ok(FileWork::None)
                } else if let Some(reason) = self.files_refusal(module) {
                    Ok(FileWork::Refused(reason))
                } else {
                    self.unconverged_files(module, profile_name, context, edits)
                        .map(FileWork::Deploy)
                }
            })
            .collect::<Result<Vec<_>>>()?;
        let mut writes = WholeWrites::of_file_actions(file_actions);
        for (module, work) in modules.iter().zip(&planned) {
            if let FileWork::Deploy(wanted) = work {
                let files = module.files.iter().zip(wanted);
                writes.add_module_files(files.filter(|(_, wanted)| **wanted).map(|(f, _)| f));
            }
        }
        for (module, work) in modules.iter().zip(&mut planned) {
            if let FileWork::Deploy(wanted) = work {
                for (file, wanted) in module.files.iter().zip(wanted) {
                    *wanted = *wanted
                        || file.patch.is_some()
                            && writes.undo(&file.target, |whole| edits.over(&file.target, whole));
                }
            }
        }
        Ok(planned)
    }

    /// Why the files of `module` cannot be deployed, `None` when they can.
    fn files_refusal(&self, module: &ResolvedModule) -> Option<String> {
        use crate::config::{EncryptionMode, FileStrategy};
        for file in &module.files {
            let strategy = file.strategy.unwrap_or(self.registry.default_file_strategy);
            if strategy != FileStrategy::Patch
                && let Err(e) =
                    super::tree::refuse_target_that_is_source(&file.source, &file.target)
            {
                return Some(e.to_string());
            }
            let Some(enc) = &file.encryption else {
                continue;
            };
            let source = file.source.posix(); // absolute-path-ok: `-o json` carries this reason whole; the row rendering it folds the home
            if enc.mode == EncryptionMode::Always
                && matches!(strategy, FileStrategy::Symlink | FileStrategy::Hardlink)
            {
                return Some(format!(
                    "encryption mode Always incompatible with {strategy:?} for {source}"
                ));
            }
            if !file.source.exists() {
                continue;
            }
            match crate::is_file_encrypted(&file.source, &enc.backend) {
                Ok(true) => {}
                Ok(false) => {
                    let backend = &enc.backend;
                    return Some(format!(
                        "file {source} requires encryption \
                         (backend: {backend}) but is not encrypted"
                    ));
                }
                Err(e) => return Some(format!("encryption check failed for {source}: {e}")),
            }
        }
        None
    }

    /// Which of the module's files a run would really write, one answer per
    /// declared file: the file counterpart of `retain_uninstalled`. With none the
    /// whole deploy is elided, which is what lets a settled machine read "nothing
    /// to do".
    ///
    /// A converged file is left out only when the manifest already OWNS its row:
    /// `cfgd status <module>` and `profile remove-module` read
    /// `module_file_manifest`, and its only writer is the DeployFiles apply arm, so
    /// a target that matched its source before cfgd ever deployed it would never be
    /// recorded. A state-read failure leaves nothing out: re-recording a converged
    /// file is harmless, an unrecorded owned file is not.
    fn unconverged_files(
        &self,
        module: &ResolvedModule,
        profile_name: &str,
        context: ReconcileContext,
        edits: &DeclaredEdits,
    ) -> Result<Vec<bool>> {
        let recorded: HashSet<String> = self
            .state
            .module_deployed_files(&module.name)
            .map(|rows| rows.into_iter().map(|r| r.file_path).collect())
            .unwrap_or_default();
        let strategy_of = |file: &crate::modules::ResolvedFile| {
            file.strategy.unwrap_or(self.registry.default_file_strategy)
        };
        // A `Patch` entry's convergence is a function of the live target plus the
        // patch script's environment, which only a caller holding the config dir can
        // complete. Built once per module, and only when a Patch entry exists to ask
        // about: the binding snapshots the script env eagerly.
        let patches = module
            .files
            .iter()
            .any(|f| strategy_of(f) == crate::config::FileStrategy::Patch);
        let binding = self
            .config_dir
            .as_deref()
            .filter(|_| patches)
            .map(|dir| super::patch::PatchBinding::module(dir, profile_name, context, module))
            .transpose()?;
        Ok(module
            .files
            .iter()
            .map(|file| {
                !(recorded.contains(&crate::to_posix_fs_key(&file.target))
                    && super::modules::planned_file_converged(
                        file,
                        &file.target,
                        strategy_of(file),
                        binding.as_ref(),
                        edits,
                    ))
            })
            .collect())
    }

    /// The `wanted` files of `module` as its deploy carries them, a patch after the
    /// module's own whole write of the same file.
    ///
    /// The configured default is settled INTO each entry: the executor, the manifest
    /// and the plan tree's child rows all read the action, and a reader resolving a
    /// strategy-less entry for itself is how the tree once said `symlink` for a file
    /// a `fileStrategy: Copy` run copied.
    fn deployed_files(
        &self,
        module: &ResolvedModule,
        wanted: &[bool],
    ) -> Vec<crate::modules::ResolvedFile> {
        let mut files: Vec<_> = module
            .files
            .iter()
            .zip(wanted)
            .filter(|(_, wanted)| **wanted)
            .map(|(file, _)| {
                let mut file = file.clone();
                file.strategy = Some(file.strategy.unwrap_or(self.registry.default_file_strategy));
                file
            })
            .collect();
        let mut writes = WholeWrites::default();
        writes.add_module_files(&files);
        if (files.iter()).any(|file| file.patch.is_some() && writes.cover(&file.target)) {
            files.sort_by_key(|file| file.patch.is_some());
        }
        files
    }

    /// Plan again every patch of the profile that a whole write of this run takes
    /// away from a file that holds it now.
    fn plan_lost_patches(
        resolved: &ResolvedProfile,
        writes: &WholeWrites,
        edits: &DeclaredEdits,
        file_actions: &mut Vec<FileAction>,
    ) -> Result<()> {
        let planned: HashSet<PathBuf> = file_actions
            .iter()
            .filter_map(|action| match action {
                FileAction::Create { target, patch, .. }
                | FileAction::Update { target, patch, .. } => {
                    patch.is_some().then(|| target.clone())
                }
                FileAction::Skip { target, .. } => Some(target.clone()),
                FileAction::Delete { .. } | FileAction::SetPermissions { .. } => None,
            })
            .collect();
        for file in &resolved.merged.files.managed {
            let Some(patch) = &file.patch else {
                continue;
            };
            let target = crate::expand_tilde(&file.target, crate::FILE_TARGET_ROLE)?;
            if !planned.contains(&target)
                && writes.undo(&target, |whole| edits.over(&target, whole))
            {
                file_actions.push(FileAction::Update {
                    source: PathBuf::new(),
                    target,
                    diff: String::new(),
                    origin: file
                        .origin
                        .clone()
                        .unwrap_or_else(|| LOCAL_LAYER.to_string()),
                    strategy: crate::config::FileStrategy::Patch,
                    source_hash: None,
                    patch: Some(patch.clone()),
                });
            }
        }
        Ok(())
    }

    /// Drop the entries `mgr` already reports installed, leaving the ones a
    /// run would really install.
    ///
    /// A no-op when the caller wired no installed-state reader, and fail-OPEN on
    /// a manager that cannot be queried: a machine cfgd could not observe is one
    /// whose packages must still be planned, never one whose work is silently
    /// dropped. Entries are compared through
    /// [`crate::providers::PackageManager::package_identity`] — the identity
    /// space the profile planner diffs in, and the space
    /// [`crate::providers::InstalledPackages`] folds its listing into — so a
    /// case-insensitive manager or a `go`-style install-vs-listed name split
    /// agrees across both halves of the run.
    ///
    /// A declared `minVersion` is a SECOND question the name comparison cannot
    /// answer. Resolution checked the floor against what the manager currently
    /// OFFERS, never against what the machine holds, so a host carrying an
    /// older copy is installed-by-name and short of the floor at once. Such an
    /// entry is KEPT — but only that one: an entry whose floor or whose
    /// reported version cannot be READ is a check the verify pass could not
    /// run, not work an apply could settle, so the fail-open of the
    /// unreadable-manager arm stops at the manager.
    fn retain_uninstalled(
        &self,
        mgr: &dyn PackageManager,
        packages: &mut Vec<crate::modules::ResolvedPackage>,
    ) {
        let Some(cx) = self.installed else {
            return;
        };
        match cx.installed_for(mgr) {
            Ok(installed) => {
                let provisioned = self.provisioned.borrow();
                packages.retain(|pkg| {
                    Self::package_survives_elision(mgr, &installed, pkg, &provisioned)
                });
            }
            Err(e) => {
                // The apply-side twin's reasoning, on the plan side: a warn
                // here lands at column 0 inside `cfgd plan`'s own tree and
                // restates the row the planner is composing.
                tracing::debug!(
                    manager = mgr.name(),
                    error = %e,
                    "cannot read installed packages; planning the module's declared set in full"
                );
            }
        }
    }

    /// Drop every module entry a `ManagerAction::Provision` in
    /// `manager_actions` already delivers, emptying and removing the install
    /// actions that held nothing else. `Some` when anything was dropped,
    /// naming both ends of every route the elision relied on: the mediator
    /// the pair was installed through AND the managers of the node that
    /// delivered it — the membership a re-plan must keep, see
    /// [`super::managers::plan_managers_with_routes`]. Naming only the
    /// mediator left the delivering node free to retire on the second pass
    /// when the elision also took ITS last consumer, so the dropped package
    /// was delivered by nothing again and the mediator was provisioned for
    /// nobody.
    ///
    /// Two shapes, because a provision delivers a tool under two different
    /// names. An undeclared entry naming the provisioned MANAGER's own
    /// canonical tool is the plan-time reading of
    /// [`Self::package_survives_elision`]'s provisioned arm, over an EMPTY
    /// listing so only that arm can speak: the installed arm already ran in
    /// `Self::plan_modules`. An entry naming a PACKAGE the provision installs
    /// — the module's own route (`provision pipx via brew` IS the entry's
    /// `brew install pipx`) or the cascade's mediated package (`provision npm
    /// via brew` IS a `brew install node`) — is judged by
    /// [`Self::delivered_by_this_run`] over
    /// [`super::managers::provision_delivered_packages`], the same pair the
    /// apply records at a provision's settle. `manager_declared` does not
    /// enter it: the provision row above already names the package and
    /// installs it through the entry's own installer, so a `Packages` row
    /// naming it again promises an install the run never performs and left the
    /// hero's `brew install …` naming the `node` and `pipx` the two rows above
    /// it had landed.
    ///
    /// That second shape is asked of BOTH of the entry's names. A declared
    /// route carries the module's own alias (`route.package` IS the entry's
    /// `resolved_name`), while a cascade delivers the MANAGER's literal
    /// (`mediated_packages("brew") == ["node"]`), which an entry writing
    /// `aliases: {brew: nodejs}` does not spell — so the canonical name the
    /// alias resolves to is asked too, and the aliased entry is elided like
    /// the plain one instead of returning the hero's two-rows-one-tool shape.
    fn elide_provisioned_tools(
        &self,
        module_routed: &mut Vec<(PhaseName, Action)>,
        manager_actions: &[Action],
    ) -> Option<Vec<String>> {
        // Both ends of one provision's route: what the node delivers, and the
        // managers it delivers them AS.
        struct Route {
            managers: Vec<String>,
            packages: Vec<(String, String)>,
        }
        let mut provisions: Vec<String> = Vec::new();
        let mut delivered: Vec<Route> = Vec::new();
        for action in manager_actions {
            let Action::Manager(node @ super::ManagerAction::Provision { manager, .. }) = action
            else {
                continue;
            };
            provisions.push(manager.clone());
            let pairs = super::managers::provision_delivered_packages(self.registry, node);
            if !pairs.is_empty() {
                let managers = node
                    .provisioned_managers()
                    .iter()
                    .map(|m| (*m).to_string())
                    .collect();
                delivered.push(Route {
                    managers,
                    packages: pairs,
                });
            }
        }
        if provisions.is_empty() {
            return None;
        }
        let none = crate::providers::InstalledPackages::default();
        let mut dropped = false;
        let mut relied_on: Vec<String> = Vec::new();
        module_routed.retain_mut(|(_, action)| {
            let Action::Module(ModuleAction {
                kind: ModuleActionKind::InstallPackages { resolved },
                ..
            }) = action
            else {
                return true;
            };
            let before = resolved.len();
            resolved.retain(|pkg| {
                let deliverer = delivered.iter().find_map(|route| {
                    let pairs = &route.packages;
                    Self::delivering_installer(pairs, &pkg.manager, &pkg.resolved_name)
                        .or_else(|| {
                            Self::delivering_installer(pairs, &pkg.manager, &pkg.canonical_name)
                        })
                        .map(|installer| (installer, &route.managers))
                });
                if let Some((installer, managers)) = deliverer {
                    for name in
                        std::iter::once(installer).chain(managers.iter().map(String::as_str))
                    {
                        if !relied_on.iter().any(|m| m == name) {
                            relied_on.push(name.to_string());
                        }
                    }
                    return false;
                }
                self.registry
                    .package_managers()
                    .iter()
                    .find(|m| m.name() == pkg.manager)
                    .is_none_or(|mgr| {
                        Self::package_survives_elision(mgr.as_ref(), &none, pkg, &provisions)
                    })
            });
            dropped |= resolved.len() != before;
            !resolved.is_empty()
        });
        dropped.then_some(relied_on)
    }

    /// Whether `pkg` survives the installed-state elision: not installed under
    /// `mgr`'s identity fold, or installed short of its declared `minVersion`
    /// floor, and not the canonical tool a manager node of THIS run already
    /// delivered (`provisioned`, see [`Self::provisioned`]). The ONE predicate
    /// [`Self::retain_uninstalled`], [`Self::fill_planned_versions`] and the
    /// execute-time re-read in `PackageExec::install_module_packages` all
    /// read, so a package can never be planned-but-unpriced,
    /// priced-but-elided, or installed by the `Packages` phase after the
    /// `Bootstrap` phase already landed it.
    ///
    /// The provisioned arm is the in-run twin of the resolver's own rule
    /// (`modules::resolve_package`): a bare entry is satisfied by whichever
    /// available manager already holds the tool, but a tool the run's own
    /// cascade delivers lands AFTER resolution read the listings, and its
    /// entry then still stands as a default-manager install of the same
    /// toolchain. Keyed on the canonical name's FAMILY, the unit a lane and
    /// every other exclusion check agree on. An entry whose author NAMED the
    /// manager is never elided this way: a declared route provisions through
    /// that very manager (`declared_manager_routes`), so its own listing
    /// reports the tool and the installed arm applies.
    ///
    /// An installed entry is retained for its floor on exactly one answer from
    /// [`crate::reconciler::package_version_floor`] — `Below` — so the plan and
    /// the verify pass read ONE predicate. Every other answer that comparator
    /// gives is a check that could not run: a floor the manager cannot parse,
    /// a listing that states no version (`apk`, `pacman` and `zypper` name
    /// packages without one), a reported version its own comparator cannot
    /// judge (`HEAD-a1b2c3d`, a cask's `latest`). Retaining on those re-planned
    /// an install on every run of a machine that already held the package, and
    /// no apply could ever settle it; the report belongs to the verify pass.
    /// An `Unreadable` verdict elides the package too: a comparator that could
    /// not run must not drive an install, and the check error is what the run
    /// reports.
    pub(super) fn package_survives_elision(
        mgr: &dyn PackageManager,
        installed: &crate::providers::InstalledPackages,
        pkg: &crate::modules::ResolvedPackage,
        provisioned: &[String],
    ) -> bool {
        if !pkg.manager_declared
            && provisioned
                .iter()
                .any(|m| crate::manager_family(m) == crate::manager_family(&pkg.canonical_name))
        {
            return false;
        }
        let identity = mgr.package_identity(&pkg.resolved_name);
        if !installed.contains(&identity) {
            return true;
        }
        matches!(
            crate::reconciler::package_version_floor(
                mgr,
                installed,
                &pkg.resolved_name,
                pkg.min_version.as_deref(),
            ),
            crate::reconciler::VersionFloor::Below { .. }
        )
    }

    /// Whether `package`, installed through `manager`, is one THIS run's own
    /// provisions put on the machine: the pair is in
    /// [`Self::provisioned_packages`], judged by the installer's FAMILY (the
    /// unit a lane and every exclusion check agree on) and the package name.
    /// The one predicate both install executors word their shortfall by, so
    /// `already installed` is reserved for state the run did not create.
    pub(super) fn delivered_by_this_run(
        provisioned_packages: &[(String, String)],
        manager: &str,
        package: &str,
    ) -> bool {
        Self::delivering_installer(provisioned_packages, manager, package).is_some()
    }

    /// WHICH of `provisioned_packages` delivered it, for a caller that has to
    /// name the mediator rather than only know there was one.
    /// [`Self::delivered_by_this_run`] is the `is_some()` view, so the family
    /// fold is written once.
    pub(super) fn delivering_installer<'p>(
        provisioned_packages: &'p [(String, String)],
        manager: &str,
        package: &str,
    ) -> Option<&'p str> {
        provisioned_packages
            .iter()
            .find(|(installer, name)| {
                crate::manager_family(installer) == crate::manager_family(manager)
                    && name == package
            })
            .map(|(installer, _)| installer.as_str())
    }

    /// Price the packages this run's plan will actually surface, and no others.
    ///
    /// The survivor-gated form of [`crate::modules::fill_available_versions`],
    /// and what every planning path calls in its place: a package the manager
    /// already reports installed is elided by `Self::plan_modules`, so it
    /// renders no description, persists no string, and its version query buys
    /// nothing — pricing a converged machine's whole declared set per
    /// invocation was a multi-second silent wait before every plan and apply.
    /// A package that DOES survive is priced through the same memoized query,
    /// so a planned `InstallPackages` renders and persists strings
    /// byte-identical to the unconditional fill's, and the module's recorded
    /// packages hash is unchanged for planned work.
    ///
    /// Elision is judged through `Self::package_survives_elision` against
    /// the same enumeration `Self::retain_uninstalled` reads. On the success
    /// path both cost one memoized listing per manager; this pass additionally
    /// holds a FAILED read for its whole run, since the memo caches successes
    /// only. It fails OPEN everywhere the planner does: no
    /// installed-state reader wired, or a manager that cannot be queried,
    /// prices the declared set in full exactly as the planner plans it in
    /// full. `cfgd doctor` and `cfgd module show` render a version per
    /// DECLARED package without planning and keep the unconditional fill.
    pub fn fill_planned_versions(
        &self,
        modules: &mut [ResolvedModule],
        managers: &HashMap<String, &dyn PackageManager>,
    ) {
        // One installed listing per manager, a FAILED read held too:
        // `installed_for` memoizes successes only, so retrying per package
        // turns one unreadable manager into one failing subprocess per
        // declared package.
        let mut listings: HashMap<String, Option<Arc<crate::providers::InstalledPackages>>> =
            HashMap::new();
        for module in modules.iter_mut() {
            for pkg in module.packages.iter_mut() {
                let Some(mgr) = crate::modules::priceable_manager(pkg, managers) else {
                    continue;
                };
                if let Some(cx) = self.installed {
                    let listing = listings
                        .entry(mgr.name().to_string())
                        .or_insert_with(|| cx.installed_for(mgr).ok());
                    if let Some(installed) = listing
                        && !Self::package_survives_elision(
                            mgr,
                            installed,
                            pkg,
                            &self.provisioned.borrow(),
                        )
                    {
                        continue;
                    }
                }
                crate::modules::price_package(pkg, mgr);
            }
        }
    }

    /// Dedupe module `InstallPackages` actions in place, keeping the first-seen
    /// `(manager, resolved_name)` across every module action, and return the
    /// [`crate::config::PackageClaim`] recording the keys that were kept.
    ///
    /// Emptied `InstallPackages` actions are dropped so no empty install is
    /// emitted. The claiming rules (earlier-module-wins, `script` exemption) live
    /// in [`crate::config::PackageClaim::claim_module`].
    pub(super) fn dedup_module_packages(
        module_actions: &mut Vec<(PhaseName, Action)>,
    ) -> crate::config::PackageClaim {
        let mut claim = crate::config::PackageClaim::new();
        module_actions.retain_mut(|(_, action)| {
            let Action::Module(ModuleAction {
                kind: ModuleActionKind::InstallPackages { resolved },
                ..
            }) = action
            else {
                return true;
            };
            resolved.retain(|rp| claim.claim_module(&rp.manager, &rp.resolved_name));
            !resolved.is_empty()
        });
        claim
    }

    /// Take out of every `Uninstall` the packages a module of this plan declares.
    ///
    /// The package planner sees the profile alone, so a tracked package that moved
    /// from the profile into a module reads there as one nothing wants. Compared
    /// by identity, which is what an `Uninstall` carries.
    fn keep_module_packages(
        &self,
        mut pkg_actions: Vec<PackageAction>,
        modules: &[ResolvedModule],
    ) -> Vec<PackageAction> {
        pkg_actions.retain_mut(|action| {
            let PackageAction::Uninstall {
                manager, packages, ..
            } = action
            else {
                return true;
            };
            let Some(owner) = self
                .registry
                .package_managers()
                .iter()
                .find(|m| m.name() == manager.as_str())
            else {
                return true;
            };
            let wanted = || {
                modules
                    .iter()
                    .filter(|module| module.platform_skip_reason.is_none())
            };
            let declared: HashSet<String> = wanted()
                .flat_map(|module| &module.packages)
                .filter(|package| package.manager == *manager)
                .map(|package| package.resolved_name.as_str())
                .chain(wanted().flat_map(ResolvedModule::packages_without_a_manager))
                .map(|name| owner.package_identity(name))
                .collect();
            packages.retain(|package| !declared.contains(package));
            !packages.is_empty()
        });
        pkg_actions
    }

    /// Drop profile `Install` entries whose `(manager, name)` was already claimed
    /// by a module install, dropping the whole `Install` when it empties.
    ///
    /// Module installs win over profile duplicates: module-owned package work is
    /// dispatched ahead of profile-owned (Rule P's tier 0), and a module's own
    /// postApply scripts may depend on the package being present, so the
    /// module's install must be the one that runs.
    /// All non-`Install` variants pass through untouched.
    pub(super) fn filter_profile_packages(
        pkg_actions: Vec<PackageAction>,
        claim: &crate::config::PackageClaim,
    ) -> Vec<PackageAction> {
        pkg_actions
            .into_iter()
            .filter_map(|action| match action {
                PackageAction::Install {
                    manager,
                    packages,
                    origin,
                } => {
                    let kept: Vec<String> = packages
                        .into_iter()
                        .filter(|name| !claim.is_claimed(&manager, name))
                        .collect();
                    if kept.is_empty() {
                        None
                    } else {
                        Some(PackageAction::Install {
                            manager,
                            packages: kept,
                            origin,
                        })
                    }
                }
                other => Some(other),
            })
            .collect()
    }
}
