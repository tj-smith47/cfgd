use std::collections::BTreeSet;

use super::*;
use crate::cli::module::{ModuleUsers, modules_still_needed};
use crate::cli::source::DeployedFiles;
use cfgd_core::PathDisplayExt;
use cfgd_core::output::{Doc, Role, TitleLabel};
use cfgd_core::reconciler::{KeptFile, Sidecars};

pub fn cmd_profile_update(
    run: &RunContext<'_>,
    name: &str,
    args: &ProfileUpdateArgs,
) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    let (add_inherits, remove_inherits) = cfgd_core::split_add_remove(&args.inherits);
    let (add_modules, remove_modules) = cfgd_core::split_add_remove(&args.modules);
    let (add_packages, remove_packages) = cfgd_core::split_add_remove(&args.packages);
    let (add_files, remove_files) = cfgd_core::split_add_remove(&args.files);
    let (add_env, remove_env) = cfgd_core::split_add_remove(&args.env);
    let (add_aliases, remove_aliases) = cfgd_core::split_add_remove(&args.aliases);
    let (add_system, remove_system) = cfgd_core::split_add_remove(&args.system);
    let (add_secrets, remove_secrets) = cfgd_core::split_add_remove(&args.secrets);
    let (add_pre_apply, remove_pre_apply) = cfgd_core::split_add_remove(&args.pre_apply);
    let (add_post_apply, remove_post_apply) = cfgd_core::split_add_remove(&args.post_apply);
    let (add_pre_reconcile, remove_pre_reconcile) =
        cfgd_core::split_add_remove(&args.pre_reconcile);
    let (add_post_reconcile, remove_post_reconcile) =
        cfgd_core::split_add_remove(&args.post_reconcile);
    let (add_on_change, remove_on_change) = cfgd_core::split_add_remove(&args.on_change);
    let (add_on_drift, remove_on_drift) = cfgd_core::split_add_remove(&args.on_drift);
    validate_resource_name(name, "Profile", "[NAME]")?;
    printer.heading_title(&TitleLabel::new("Update Profile", name));

    let config_dir = config_dir(cli);
    let profiles_dir = config_dir.join("profiles");
    let profile_path = cfgd_core::config::find_profile_path(&profiles_dir, name)
        .map_err(|e| profile_lookup_error(e, name))?;

    let mut doc = config::load_profile(&profile_path)?;
    let mut changes = 0u32;

    // Everything a removal reads is read here, so one that cannot be carried
    // out stops the command with nothing changed.
    let mut listed_after = doc.spec.modules.clone();
    listed_after.extend(add_modules.iter().cloned());
    let removals = ModuleRemovals::plan(run, name, &remove_modules, &listed_after, args.yes)?;

    // Add inherits
    for parent in &add_inherits {
        if doc.spec.inherits.contains(parent) {
            printer.status_simple(Role::Warn, format!("Profile already inherits '{}'", parent));
            continue;
        }
        ensure_parent_profile_exists(&profiles_dir, name, parent)?;
        doc.spec.inherits.push(parent.clone());
        printer
            .status(Role::Ok, "Added inherits")
            .qualifier(parent.clone());
        changes += 1;
    }

    // Remove inherits
    for parent in &remove_inherits {
        let before = doc.spec.inherits.len();
        doc.spec.inherits.retain(|x| x != parent);
        if doc.spec.inherits.len() < before {
            printer
                .status(Role::Ok, "Removed inherits")
                .qualifier(parent.clone());
            changes += 1;
        } else {
            printer.status_simple(
                Role::Warn,
                format!("Inherits '{}' not found in profile", parent),
            );
        }
    }

    // Add modules. One that has to be fetched waits until every other flag is
    // checked and the profile is saved: fetching asks questions and writes the
    // lockfile and the profile itself.
    let mut fetched_modules = Vec::new();
    let modules_dir = cfgd_core::declared_modules_dir(&config_dir);
    for m in &add_modules {
        if doc.spec.modules.contains(m) {
            continue;
        }
        if modules::is_git_source(m) || modules::is_registry_ref(m) {
            fetched_modules.push(m);
            changes += 1;
        } else {
            if !modules_dir.join(m).join("module.yaml").exists() {
                printer
                    .status(Role::Warn, format!("Module '{}' not found locally", m))
                    .detail("make sure it exists or is a remote module");
            }
            doc.spec.modules.push(m.clone());
            printer
                .status(Role::Ok, "Added module")
                .qualifier(m.clone());
            changes += 1;
        }
    }

    // Remove modules
    for m in &remove_modules {
        let before = doc.spec.modules.len();
        doc.spec.modules.retain(|x| x != m);
        if doc.spec.modules.len() < before {
            printer
                .status(Role::Ok, "Removed module")
                .qualifier(m.clone());
            changes += 1;
        } else if removals.takes(m) {
            printer
                .status(Role::Info, "Not in the profile, but not fully removed")
                .qualifier(m.clone());
            changes += 1;
        } else {
            printer.status_simple(Role::Warn, format!("Module '{}' not found in profile", m));
        }
    }

    // Add and remove packages. Both directions take the SAME parser, so a
    // prefix that is legal to add is legal to remove and the two can never
    // disagree about where a name lives.
    let default_mgr = Platform::current().native_manager().to_string();
    let custom_managers: Vec<String> = doc
        .spec
        .packages
        .as_ref()
        .map(|p| p.custom.iter().map(|c| c.name.clone()).collect())
        .unwrap_or_default();
    for pkg_str in &add_packages {
        let pkg = super::parse_package_flag(pkg_str, &custom_managers, &default_mgr)?;
        let pkgs = doc.spec.packages.get_or_insert_with(Default::default);
        packages::add_package(pkg.slot_or(&default_mgr), &pkg.name, pkgs)?;
        printer
            .status(Role::Ok, format!("Added {}", pkg.noun()))
            .qualifier(pkg.display(&default_mgr));
        changes += 1;
    }

    for pkg_str in &remove_packages {
        let pkg = super::parse_package_flag(pkg_str, &custom_managers, &default_mgr)?;
        let pkgs = doc.spec.packages.get_or_insert_with(Default::default);
        if packages::remove_package(pkg.slot_or(&default_mgr), &pkg.name, pkgs)? {
            printer
                .status(Role::Ok, format!("Removed {}", pkg.noun()))
                .qualifier(pkg.display(&default_mgr));
            changes += 1;
        } else {
            // A BARE token searched the native manager alone. When the name
            // sits under another one, silence would report "not there" about a
            // package the file plainly holds — name the token that works.
            let elsewhere = if pkg.schema_path.is_none() {
                super::removal_tokens_for(&pkg.name, pkgs)
            } else {
                Vec::new()
            };
            if !elsewhere.is_empty() {
                return Err(crate::cli::cli_error(
                    &pkg.name,
                    "not_found",
                    format!(
                        "'{}' is not in {default_mgr}, but is declared elsewhere in this \
                         profile; use {}",
                        pkg.name,
                        elsewhere.join(" or ")
                    ),
                    serde_json::json!({ "manager": default_mgr, "use": elsewhere }),
                ));
            }
            printer.status_simple(
                Role::Warn,
                format!(
                    "{} '{}' not found in {}",
                    pkg.noun_capitalized(),
                    pkg.name,
                    pkg.schema_path.as_deref().unwrap_or(&default_mgr)
                ),
            );
        }
    }

    // Add files. One already managed is left as it is, or moved to the target
    // it was given.
    let source_of = |basename: &str| format!("profiles/{name}/files/{basename}");
    let files_dir = config_dir.join("profiles").join(name).join("files");
    let mut new_files = Vec::with_capacity(add_files.len());
    for spec in &add_files {
        let basename = file_spec_basename(spec)?;
        let source = source_of(&basename);
        let managed = doc.spec.files.iter().flat_map(|f| &f.managed);
        let entries: Vec<ManagedName> = managed
            .filter(|f| f.source == source)
            .map(|f| ManagedName {
                target: f.target.clone(),
                opaque: f.encryption.is_some() || f.patch.is_some(),
            })
            .collect();
        if !entries.is_empty() {
            refuse_another_file_of_that_name(name, spec, &files_dir.join(&basename), &entries)?;
            let Some(target) = moved_target(name, spec, &entries)? else {
                printer.status_simple(Role::Info, format!("File '{basename}' already in profile"));
                continue;
            };
            refuse_taken_target(
                name,
                &target,
                doc.spec
                    .files
                    .iter()
                    .flat_map(|f| f.managed.iter().map(|m| m.target.clone())),
            )?;
            let managed = doc.spec.files.iter_mut().flat_map(|f| &mut f.managed);
            for file in managed.filter(|f| f.source == source) {
                file.target = target.clone();
            }
            printer
                .status(Role::Ok, "Updated file target")
                .qualifier(moved_file_label(&basename, printer.arrow(), &target));
            changes += 1;
        } else {
            new_files.push(spec.clone());
        }
    }
    let adoptions = plan_file_adoption(name, &new_files, &files_dir)?;
    for file in &adoptions {
        refuse_taken_target(
            name,
            &file.target,
            doc.spec
                .files
                .iter()
                .flat_map(|f| f.managed.iter().map(|m| m.target.clone())),
        )?;
        doc.spec
            .files
            .get_or_insert_with(config::FilesSpec::default)
            .managed
            .push(config::ManagedFileSpec {
                patch: None,
                source: source_of(&file.basename),
                target: file.target.clone(),
                strategy: None,
                private: args.private,
                origin: None,
                encryption: None,
                permissions: None,
            });
        printer
            .status(Role::Ok, "Added file")
            .qualifier(file.basename.clone());
        changes += 1;
    }

    // Remove files
    for target in &remove_files {
        let expanded =
            cfgd_core::expand_tilde(&PathBuf::from(target), cfgd_core::FILE_TARGET_ROLE)?;
        if let Some(ref mut files) = doc.spec.files {
            let before = files.managed.len();
            let mut removed_source = None;
            let mut kept = Vec::with_capacity(before);
            for f in std::mem::take(&mut files.managed) {
                if cfgd_core::expand_tilde(&f.target, cfgd_core::FILE_TARGET_ROLE)? == expanded {
                    removed_source = Some(f.source.clone());
                } else {
                    kept.push(f);
                }
            }
            files.managed = kept;
            if files.managed.len() < before {
                if let Some(ref source) = removed_source {
                    let source_path = config_dir.join(source);
                    if source_path.exists() {
                        std::fs::remove_file(&source_path)?;
                    }
                }
                printer
                    .status(Role::Ok, "Removed file")
                    .qualifier(target.clone());
                changes += 1;
            } else {
                printer.status_simple(
                    Role::Warn,
                    format!("File '{}' not found in profile", target),
                );
            }
        }
    }

    // Add env vars
    for v in &add_env {
        let ev = super::env_flag(v)?;
        cfgd_core::merge_env(&mut doc.spec.env, std::slice::from_ref(&ev));
        printer
            .status(Role::Ok, "Set env")
            .qualifier(crate::cli::helpers::quoted_assignment(&ev.name, &ev.value));
        changes += 1;
    }

    // Remove env vars
    for key in &remove_env {
        let before = doc.spec.env.len();
        doc.spec.env.retain(|e| e.name != *key);
        if doc.spec.env.len() < before {
            printer
                .status(Role::Ok, "Removed env")
                .qualifier(key.clone());
            changes += 1;
        } else {
            printer.status_simple(Role::Warn, format!("Env var '{}' not found", key));
        }
    }

    // Add aliases
    for a in &add_aliases {
        let alias = super::alias_flag(a)?;
        cfgd_core::merge_aliases(&mut doc.spec.aliases, std::slice::from_ref(&alias));
        printer
            .status(Role::Ok, "Set alias")
            .qualifier(crate::cli::helpers::quoted_assignment(
                &alias.name,
                &alias.command,
            ));
        changes += 1;
    }

    // Remove aliases
    for alias_name in &remove_aliases {
        let before = doc.spec.aliases.len();
        doc.spec.aliases.retain(|a| a.name != *alias_name);
        if doc.spec.aliases.len() < before {
            printer
                .status(Role::Ok, "Removed alias")
                .qualifier(alias_name.clone());
            changes += 1;
        } else {
            printer.status_simple(Role::Warn, format!("Alias '{}' not found", alias_name));
        }
    }

    // Add system settings
    for s in &add_system {
        let (key, value) = super::system_flag(s)?;
        doc.spec.system.insert(
            key.to_string(),
            serde_yaml::Value::String(value.to_string()),
        );
        printer.status(Role::Ok, "Set system").qualifier(format!(
            "{}={}",
            cfgd_core::display_url_value(key),
            cfgd_core::display_url_value(value)
        ));
        changes += 1;
    }

    // Remove system settings
    for key in &remove_system {
        // A listing shows the name of a setting without the credentials in it.
        let declared = match doc.spec.system.contains_key(key.as_str()) {
            true => Some(key.clone()),
            false => cfgd_core::display_url_names(doc.spec.system.keys().map(String::as_str))
                .into_iter()
                .find(|(_, shown)| shown == key)
                .map(|(declared, _)| declared.to_string()),
        };
        if declared.is_some_and(|declared| doc.spec.system.remove(&declared).is_some()) {
            printer
                .status(Role::Ok, "Removed system setting")
                .qualifier(cfgd_core::display_url_value(key));
            changes += 1;
        } else {
            printer.status_simple(
                Role::Warn,
                format!(
                    "System setting '{}' not found",
                    cfgd_core::display_url_value(key)
                ),
            );
        }
    }

    // Add secrets
    for secret_str in &add_secrets {
        let secret = parse_secret_spec(secret_str)?;
        let target = match secret.target.as_ref() {
            Some(t) => cfgd_core::expand_tilde(t, cfgd_core::SECRET_TARGET_ROLE)?,
            // untyped-ok: parse_secret_spec always produces a target, so no input reaches this.
            None => anyhow::bail!("secret parsed without target"),
        };
        let declared_targets = declared_secret_targets(&doc.spec.secrets)?;
        if declared_targets.contains(&Some(target.clone())) {
            printer.status_simple(
                Role::Warn,
                format!(
                    "Secret targeting '{}' already exists",
                    cfgd_core::fold_home_in_text(&target.display_posix())
                ),
            );
            continue;
        }
        printer.status(Role::Ok, "Added secret").qualifier(format!(
            "{} {} {}",
            secret.source,
            printer.arrow(),
            cfgd_core::fold_home_in_text(&target.display_posix())
        ));
        doc.spec.secrets.push(secret);
        changes += 1;
    }

    // Remove secrets
    for target_str in &remove_secrets {
        let target =
            cfgd_core::expand_tilde(&PathBuf::from(target_str), cfgd_core::SECRET_TARGET_ROLE)?;
        let before = doc.spec.secrets.len();
        let declared_targets = declared_secret_targets(&doc.spec.secrets)?;
        let mut declared = declared_targets.into_iter();
        doc.spec
            .secrets
            .retain(|_| declared.next().flatten().as_ref() != Some(&target));
        if doc.spec.secrets.len() < before {
            printer
                .status(Role::Ok, "Removed secret")
                .qualifier(target_str.clone());
            changes += 1;
        } else {
            printer.status_simple(
                Role::Warn,
                format!("Secret targeting '{}' not found", target_str),
            );
        }
    }

    // Add/remove script hooks. The order is the one `ScriptSpec::hooks` reports
    // (pinned by `profile_update_adds_script_hooks_in_the_hook_sets_order`).
    // hook-table-ok: each label is the serde spelling of the field the accessor
    // on the line below it reaches; this screen owns no hook table.
    changes += update_script_list(
        &mut doc.spec.scripts,
        &add_pre_apply,
        &remove_pre_apply,
        "preApply",
        |s| &mut s.pre_apply,
        printer,
    );
    changes += update_script_list(
        &mut doc.spec.scripts,
        &add_post_apply,
        &remove_post_apply,
        "postApply",
        |s| &mut s.post_apply,
        printer,
    );
    changes += update_script_list(
        &mut doc.spec.scripts,
        &add_pre_reconcile,
        &remove_pre_reconcile,
        "preReconcile",
        |s| &mut s.pre_reconcile,
        printer,
    );
    changes += update_script_list(
        &mut doc.spec.scripts,
        &add_post_reconcile,
        &remove_post_reconcile,
        "postReconcile",
        |s| &mut s.post_reconcile,
        printer,
    );
    changes += update_script_list(
        &mut doc.spec.scripts,
        &add_on_drift,
        &remove_on_drift,
        "onDrift",
        |s| &mut s.on_drift,
        printer,
    );
    changes += update_script_list(
        &mut doc.spec.scripts,
        &add_on_change,
        &remove_on_change,
        "onChange",
        |s| &mut s.on_change,
        printer,
    );

    if changes == 0 {
        printer.emit(
            Doc::new()
                .status(Role::Info, "No changes specified")
                .with_data(serde_json::json!({
                    "name": name,
                    "changes": 0,
                    "keptFiles": [],
                })),
        );
        return Ok(());
    }

    if args.private {
        for file in &adoptions {
            add_to_gitignore(&config_dir, &source_of(&file.basename))?;
        }
    }
    adopt_files(&adoptions, printer)?;
    crate::cli::helpers::rewrite_user_yaml(&profile_path, &doc)?;
    for m in &fetched_modules {
        if modules::is_git_source(m) {
            module::cmd_module_add_remote(run, m, None, args.yes, args.allow_unsigned)?;
        } else {
            module::cmd_module_add_from_registry(run, m, args.yes, args.allow_unsigned)?;
        }
    }
    if !fetched_modules.is_empty() {
        doc = config::load_profile(&profile_path)?;
    }
    // After the save, so a flag refused above leaves the records of a module
    // the profile still lists.
    let mut kept = Vec::new();
    let failed = removals.clean_up(run, name, &doc.spec.modules, args.yes, &mut kept)?;
    if !failed.is_empty() {
        let files: Vec<&String> = failed.iter().flat_map(|(_, files)| files).collect();
        let modules: Vec<String> = failed
            .iter()
            .map(|(m, _)| format!("--module=-{m}"))
            .collect();
        return Err(crate::cli::cli_error(
            name,
            "files_not_removed",
            format!(
                "Profile '{name}' is saved, but {} could not be taken back. Fix what is named \
                 above, then run `cfgd profile update {name} {}` again",
                cfgd_core::pluralize(files.len(), "file"),
                modules.join(" ")
            ),
            serde_json::json!({ "files": files }),
        ));
    }
    printer.emit(
        Doc::new()
            .status(
                Role::Ok,
                // The heading above already names the profile; a footer
                // respelling it makes the reader check whether two subjects
                // are in play.
                format!(
                    "{} written",
                    cfgd_core::pluralize(changes as usize, "change")
                ),
            )
            .hint(crate::cli::success_next_step(
                crate::cli::Mutation::ProfileUpdated,
            ))
            .with_data(serde_json::json!({
                "name": name,
                "changes": changes,
                "keptFiles": kept,
            })),
    );

    Ok(())
}

/// One module a removal takes off a profile.
struct ModuleRemoval {
    /// The module's own name, without the registry a profile may spell it with:
    /// what the lockfile and the state store hold.
    name: String,
    /// The targets its document declares, whose `.cfgd-backup` copies are
    /// offered back.
    targets: cfgd_core::errors::Result<Vec<PathBuf>>,
    /// The files the state store records as deployed from it.
    deployed: Vec<String>,
}

/// The modules one update removes, read before it changes anything.
struct ModuleRemovals {
    modules: Vec<ModuleRemoval>,
    state: Option<cfgd_core::state::StateStore>,
}

impl ModuleRemovals {
    /// Read what removing `named` from `profile` needs; `listed` holds the
    /// modules the profile lists before the removal. One it does not list is
    /// taken too while files of it are recorded, `modules.lock` holds it or a copy
    /// waits to be put back, any of which an earlier removal left.
    /// Refused when a removal would ask something with nobody to answer.
    fn plan(
        run: &RunContext<'_>,
        profile: &str,
        named: &[String],
        listed: &[String],
        yes: bool,
    ) -> anyhow::Result<Self> {
        let mut planned = Self {
            modules: Vec::new(),
            state: None,
        };
        if named.is_empty() {
            return Ok(planned);
        }
        let cli = run.cli();
        // With no store yet the questions below are asked of an empty one in
        // memory, and `clean_up` opens the real one: a flag refused in between
        // leaves none behind.
        let state = match open_existing_state_store(cli.state_dir.as_deref(), cli.scope())? {
            Some(state) => state,
            None => cfgd_core::state::StateStore::open_in_memory()?,
        };
        let config_dir = config_dir(cli);
        let targets_of = |name: &str| {
            collect_module_file_targets(name, &config_dir, cli.cache_dir.as_deref(), cli.scope())
        };
        let locked = modules::load_lockfile(&config_dir)?.modules;
        let mut dropped = Vec::new();
        for module in named {
            let own_name = modules::resolve_profile_module_name(module);
            if listed.contains(module)
                || !state.module_deployed_files(own_name)?.is_empty()
                || locked.iter().any(|entry| entry.name == own_name)
                || match targets_of(own_name)? {
                    Ok(targets) => displaced_of(&state, &targets)?.is_some(),
                    Err(_) => false,
                }
            {
                dropped.push(module);
            }
        }
        if dropped.is_empty() {
            return Ok(planned);
        }
        crate::cli::helpers::record_unknown_origins(run, &state)?;
        let names: BTreeSet<&str> = dropped
            .iter()
            .map(|m| modules::resolve_profile_module_name(m))
            .collect();
        let after: Vec<String> = listed
            .iter()
            .filter(|m| !dropped.contains(m))
            .cloned()
            .collect();
        let needed = modules_still_needed(&ModuleUsers::of(run)?, &names, Some((profile, &after)))?;
        for name in names {
            planned.modules.push(ModuleRemoval {
                name: name.to_string(),
                targets: targets_of(name)?,
                deployed: state
                    .module_deployed_files(name)?
                    .into_iter()
                    .map(|row| row.file_path)
                    .collect(),
            });
        }
        if !yes && !run.printer().can_prompt() {
            for module in &planned.modules {
                if !needed.contains_key(&module.name) && module.asks(&state)? {
                    return Err(crate::cli::error::needs_confirmation(
                        profile,
                        "Removing the files a module deployed",
                        "remove them",
                    ));
                }
            }
        }
        planned.state = Some(state);
        Ok(planned)
    }

    /// Whether the module a profile spells `listed_as` is one of these.
    fn takes(&self, listed_as: &str) -> bool {
        let name = modules::resolve_profile_module_name(listed_as);
        self.modules.iter().any(|m| m.name == name)
    }

    /// Remove, once approved, the deployed files of each module nothing needs any
    /// more, then its recorded state and its lock entry. `listed` is what
    /// `profile` lists now.
    ///
    /// Returns each module with the files a delete or a restore failed on; those
    /// that stay on purpose are added to `kept`.
    fn clean_up(
        self,
        run: &RunContext<'_>,
        profile: &str,
        listed: &[String],
        yes: bool,
        kept: &mut Vec<KeptFile>,
    ) -> anyhow::Result<Vec<(String, Vec<String>)>> {
        let Some(state) = self.state else {
            return Ok(Vec::new());
        };
        let cli = run.cli();
        let state = match state.db_path() {
            Some(_) => state,
            None => open_state_store(cli.state_dir.as_deref(), cli.scope())?,
        };
        let printer = run.printer();
        let config_dir = config_dir(cli);
        let names: BTreeSet<&str> = self.modules.iter().map(|m| m.name.as_str()).collect();
        // Read again because a remote module added above may depend on one of
        // these.
        let needed = modules_still_needed(&ModuleUsers::of(run)?, &names, Some((profile, listed)))?;
        let (staying, going): (Vec<_>, Vec<_>) = self
            .modules
            .into_iter()
            .partition(|m| needed.contains_key(&m.name));
        for module in staying {
            let why = &needed[&module.name];
            kept.extend(module.deployed.iter().map(|path| KeptFile::new(path, why)));
            printer.status_simple(
                Role::Info,
                format!(
                    "Kept the lock entry, recorded state and deployed files of '{}': {}",
                    module.name, why
                ),
            );
        }

        // Each module's cached tree stays: its deployed links may still point
        // into it, and the next apply's sweep removes it once nothing does.
        let mut failed = Vec::new();
        // Read before the first file goes, so an unreadable one stops the
        // command with every file in place.
        let mut lockfile = modules::load_lockfile(&config_dir)?;
        for module in &going {
            let left = module.clean_up(run, &state, yes, kept)?;
            // The copies beside the targets of a remote module are found through
            // its entry, so the entry stays for the removal that finishes this one.
            let entry_stays = left.copy_waits
                || !left.failed.is_empty()
                || !state.module_deployed_files(&module.name)?.is_empty();
            if !left.failed.is_empty() {
                failed.push((module.name.clone(), left.failed));
            }
            if entry_stays {
                continue;
            }
            let entries = lockfile.modules.len();
            lockfile.modules.retain(|e| e.name != module.name);
            if lockfile.modules.len() < entries {
                modules::save_lockfile(&config_dir, &lockfile)?;
                printer.status_simple(
                    Role::Info,
                    format!("Removed '{}' from modules.lock", module.name),
                );
            }
        }
        Ok(failed)
    }
}

/// Drop the `modules.lock` entry of each of `names`, modules an apply withdrew,
/// unless another profile, a source or a module still needs it, or a file the
/// module displaced has not been put back. Returns the names whose entry went.
///
/// # Errors
///
/// What else needs them cannot be listed, or the lockfile cannot be read or
/// written.
pub(in crate::cli) fn unlock_withdrawn_modules(
    users: &ModuleUsers<'_>,
    printer: &cfgd_core::output::Printer,
    state: &cfgd_core::state::StateStore,
    names: &[String],
) -> anyhow::Result<Vec<String>> {
    let config_dir = users.config_dir;
    let names: BTreeSet<&str> = names.iter().map(String::as_str).collect();
    let mut kept = modules_still_needed(users, &names, None)?;
    let mut lockfile = modules::load_lockfile(config_dir)?;
    let mut unlocked = Vec::new();
    for name in names {
        if !kept.contains_key(name)
            && let Ok(targets) =
                collect_module_file_targets(name, config_dir, users.cache_dir, users.scope)?
            && let Some(target) = displaced_of(state, &targets)?
        {
            let target = cfgd_core::fold_home_in_text(&cfgd_core::to_posix_string(target));
            kept.insert(
                name.to_string(),
                format!("what was at {target} before it has not been put back"),
            );
        }
        if let Some(why) = kept.get(name) {
            printer.status_simple(Role::Info, format!("Kept '{name}' in modules.lock: {why}"));
            continue;
        }
        lockfile.modules.retain(|entry| entry.name != name);
        modules::save_lockfile(config_dir, &lockfile)?;
        printer.status_simple(Role::Info, format!("Removed '{name}' from modules.lock"));
        unlocked.push(name.to_string());
    }
    Ok(unlocked)
}

/// The first of `targets` where nothing stands and the copy of what cfgd last
/// replaced there waits beside it.
fn displaced_of<'t>(
    state: &cfgd_core::state::StateStore,
    targets: &'t [PathBuf],
) -> cfgd_core::errors::Result<Option<&'t PathBuf>> {
    for target in targets {
        if target.symlink_metadata().is_err() && Sidecars::of(state, target)?.original.is_some() {
            return Ok(Some(target));
        }
    }
    Ok(None)
}

impl ModuleRemoval {
    /// Whether taking the module off asks about a deployed file or a copy beside
    /// one.
    fn asks(&self, state: &cfgd_core::state::StateStore) -> cfgd_core::errors::Result<bool> {
        if !self.deployed.is_empty() {
            return Ok(true);
        }
        for target in self.targets.iter().flatten() {
            if Sidecars::of(state, target)?.original.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn clean_up(
        &self,
        run: &RunContext<'_>,
        state: &cfgd_core::state::StateStore,
        yes: bool,
        kept: &mut Vec<KeptFile>,
    ) -> anyhow::Result<Unfinished> {
        let printer = run.printer();
        let name = &self.name;
        let own = crate::cli::helpers::deploy_sources(run);
        let judged = match self.deployed.is_empty() {
            true => Ok(DeployedFiles::default()),
            false => DeployedFiles::judge_module(run, state, name),
        };
        match &judged {
            Ok(files) => {
                let failed = self.clear_deployed(files, &own, state, yes, printer, kept)?;
                if !failed.is_empty() {
                    return Ok(Unfinished {
                        failed,
                        copy_waits: false,
                    });
                }
            }
            Err(e) => {
                let why = cfgd_core::output::collapse_to_subject_line(format!(
                    "cannot tell what else declares them: {e:#}"
                ));
                kept.extend(self.deployed.iter().map(|path| KeptFile::new(path, &why)));
                printer
                    .status(
                        Role::Warn,
                        format!(
                            "Left {} of '{name}' in place",
                            cfgd_core::pluralize(self.deployed.len(), "deployed file")
                        ),
                    )
                    .detail(why);
            }
        }

        if let Err(e) = state.remove_module_state(name) {
            printer
                .status(Role::Warn, "Failed to clean module state")
                .qualifier(cfgd_core::output::collapse_to_subject_line(&e));
        }

        let targets = match &self.targets {
            Ok(targets) => targets,
            Err(e) => {
                printer
                    .status(
                        Role::Warn,
                        format!(
                            "Module '{name}' cannot be read, so its file backups were not checked"
                        ),
                    )
                    .detail(cfgd_core::output::collapse_to_subject_line(e));
                return Ok(Unfinished::default());
            }
        };
        // Moving a copy back replaces what is at the target, so it is offered
        // only where that is nothing or cfgd's own deployment.
        let (offered, left): (Vec<PathBuf>, Vec<PathBuf>) =
            targets.iter().cloned().partition(|target| {
                let key = cfgd_core::to_posix_fs_key(target);
                target.symlink_metadata().is_err()
                    || judged.as_ref().is_ok_and(|files| !files.leaves(&key))
                        && self.deployed.contains(&key)
            });
        // Unjudged, only the absent targets are offered, and nothing is there to spare.
        let none = std::collections::HashSet::new();
        let spared = judged.as_ref().map_or(&none, DeployedFiles::spared);
        let unfinished = prompt_restore_backups(&offered, spared, &own, yes, state, printer, kept)?;
        for target in left {
            let copy = crate::cli::cfgd_backup_path(&target, "");
            if copy.exists() {
                printer
                    .status(
                        Role::Warn,
                        format!(
                            "Left backup {} in place",
                            cfgd_core::fold_home_in_text(&cfgd_core::to_posix_string(&copy))
                        ),
                    )
                    .detail("the file it would replace stays");
            }
        }
        Ok(unfinished)
    }

    /// Name the files that stay, and once approved delete the others or put back
    /// what each one replaced. Each file's record goes right after the file, so
    /// a removal that stops half-way is finished by running it again.
    ///
    /// Returns the files a delete or a restore failed on; those that stay on
    /// purpose are added to `kept`.
    fn clear_deployed(
        &self,
        files: &DeployedFiles,
        own: &cfgd_core::reconciler::DeploySources,
        state: &cfgd_core::state::StateStore,
        yes: bool,
        printer: &cfgd_core::output::Printer,
        kept: &mut Vec<KeptFile>,
    ) -> anyhow::Result<Vec<String>> {
        if self.deployed.is_empty() {
            return Ok(Vec::new());
        }
        let name = &self.name;
        let going: Vec<&str> = self
            .deployed
            .iter()
            .map(String::as_str)
            .filter(|path| !files.leaves(path))
            .collect();
        {
            let deployed_sec = printer.section(format!(
                "Module '{name}' deployed {}",
                cfgd_core::pluralize(self.deployed.len(), "file")
            ));
            for path in &going {
                deployed_sec.bullet(cfgd_core::fold_home_in_text(path));
            }
            files.report_left(&deployed_sec, kept);
        }

        if !going.is_empty() {
            // A declined removal leaves the files in place, and their manifest
            // rows are what keeps the cached tree a link points into until the
            // link is gone.
            if !super::approved(
                yes,
                "Remove deployed files? Backups will be restored where available.",
                printer,
            )? {
                kept.extend(
                    going
                        .iter()
                        .map(|path| KeptFile::new(*path, "its removal was not approved")),
                );
                return Ok(Vec::new());
            }
            let cleanup_sec = printer.section("Rollback");
            let mut failed = Vec::new();
            for path in going {
                let left = restore_or_remove_deployed_files(
                    &[path],
                    files.spared(),
                    own,
                    state,
                    &cleanup_sec,
                    printer,
                    kept,
                );
                if left.is_empty() {
                    state.forget_deployed_file(path)?;
                }
                failed.extend(left);
            }
            if !failed.is_empty() {
                return Ok(failed);
            }
        }
        state.delete_module_files(name)?;
        Ok(Vec::new())
    }
}

fn declared_secret_targets(
    secrets: &[config::SecretSpec],
) -> cfgd_core::errors::Result<Vec<Option<PathBuf>>> {
    secrets
        .iter()
        .map(|s| {
            s.target
                .as_ref()
                .map(|t| cfgd_core::expand_tilde(t, cfgd_core::SECRET_TARGET_ROLE))
                .transpose()
        })
        .collect()
}
