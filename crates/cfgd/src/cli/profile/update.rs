use super::*;
use crate::cli::module::{lists_module, profiles_using_module};
use cfgd_core::PathDisplayExt;
use cfgd_core::output::{Doc, Role, TitleLabel};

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

    // Add modules — detect remote references and handle accordingly
    let modules_dir = cfgd_core::declared_modules_dir(&config_dir);
    for m in &add_modules {
        if doc.spec.modules.contains(m) {
            continue;
        }
        if modules::is_git_source(m) {
            // Remote git URL — fetch, lock, and add to profile
            // Save profile first with current changes, then delegate to remote add
            crate::cli::helpers::rewrite_user_yaml(&profile_path, &doc)?;
            module::cmd_module_add_remote(run, m, None, args.yes, args.allow_unsigned)?;
            // Reload profile (remote add may have modified it)
            doc = config::load_profile(&profile_path)?;
            changes += 1;
        } else if modules::is_registry_ref(m) {
            crate::cli::helpers::rewrite_user_yaml(&profile_path, &doc)?;
            module::cmd_module_add_from_registry(run, m, args.yes, args.allow_unsigned)?;
            doc = config::load_profile(&profile_path)?;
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
            // The lockfile and the state store hold the module's own name,
            // without the registry a profile may spell it with.
            let module_name = modules::resolve_profile_module_name(m);
            // The lock entry, the recorded files and their backups belong to
            // every profile that lists the module, so the last one to drop it
            // cleans them up.
            let mut others = profiles_using_module(&profiles_dir, module_name)?;
            others.using.retain(|p| p != name);
            others.unreadable.retain(|p| p != name);
            if lists_module(&doc.spec.modules, module_name) {
                others.using.push(name.to_string());
            }
            let kept_for = if !others.using.is_empty() {
                Some(format!("still listed by {}", others.using.join(", ")))
            } else if !others.unreadable.is_empty() {
                Some(format!(
                    "{} cannot be read and may list it",
                    others.unreadable.join(", ")
                ))
            } else {
                None
            };
            if let Some(why) = kept_for {
                printer
                    .status(Role::Ok, "Removed module")
                    .qualifier(m.clone());
                printer.status_simple(
                    Role::Info,
                    format!("Kept the lock entry and recorded state of '{module_name}': {why}"),
                );
                changes += 1;
                continue;
            }
            // Collect module file targets before cleanup for backup restore prompts
            let module_file_targets = collect_module_file_targets(
                module_name,
                &config_dir,
                cli.cache_dir.as_deref(),
                cli.scope(),
            )?;

            // The module's cached tree stays: its deployed links may still
            // point into it, and the next apply's sweep removes it once
            // nothing does.
            let mut lockfile = modules::load_lockfile(&config_dir)?;
            let before_lock = lockfile.modules.len();
            lockfile.modules.retain(|e| e.name != module_name);
            if lockfile.modules.len() < before_lock {
                modules::save_lockfile(&config_dir, &lockfile)?;
                printer.status_simple(
                    Role::Info,
                    format!("Removed '{}' from modules.lock", module_name),
                );
            }
            // Clean module state and deployed files from DB
            if let Ok(state) = open_state_store(cli.state_dir.as_deref(), cli.scope()) {
                // Query file manifest for deployed files
                if let Ok(manifest) = state.module_deployed_files(module_name)
                    && !manifest.is_empty()
                {
                    {
                        let deployed_sec = printer.section(format!(
                            "Module '{}' deployed {}",
                            m,
                            cfgd_core::pluralize(manifest.len(), "file")
                        ));
                        for f in &manifest {
                            deployed_sec.bullet(f.file_path.clone());
                        }
                    }

                    let answer = super::confirm_unless_unattended(
                        args.yes,
                        "Remove deployed files? Backups will be restored where available.",
                        printer,
                    );
                    if answer.is_none() {
                        printer
                            .status(
                                Role::Warn,
                                format!(
                                    "Left {} of '{module_name}' in place",
                                    cfgd_core::pluralize(manifest.len(), "deployed file")
                                ),
                            )
                            .detail(super::NOBODY_TO_ASK);
                    }

                    if answer == Some(true) {
                        let cleanup_sec = printer.section("Rollback");
                        let paths: Vec<&str> =
                            manifest.iter().map(|f| f.file_path.as_str()).collect();
                        restore_or_remove_deployed_files(&paths, &state, &cleanup_sec, printer);
                        if let Err(e) = state.delete_module_files(module_name) {
                            printer.status_simple(
                                Role::Warn,
                                format!("Rollback: failed to clean module files for {}: {}", m, e),
                            );
                        }
                    }
                    // A declined removal leaves the files in place, and their
                    // manifest rows are what keeps the cached tree a link
                    // points into until the link is gone.
                }

                if let Err(e) = state.remove_module_state(module_name) {
                    printer
                        .status(Role::Warn, "Failed to clean module state")
                        .qualifier(cfgd_core::output::collapse_to_subject_line(&e));
                }
            }
            printer
                .status(Role::Ok, "Removed module")
                .qualifier(m.clone());
            changes += 1;

            // Check for .cfgd-backup files at module file targets and offer to restore
            match module_file_targets {
                Ok(targets) => prompt_restore_backups(&targets, args.yes, printer)?,
                Err(e) => {
                    printer
                        .status(
                            Role::Warn,
                            format!(
                                "Module '{m}' cannot be read, so its file backups were not checked"
                            ),
                        )
                        .detail(cfgd_core::output::collapse_to_subject_line(&e));
                }
            }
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

    // Add files
    {
        let files_dir = config_dir.join("profiles").join(name).join("files");
        let copied = copy_files_to_dir(&add_files, &files_dir)?;
        for (basename, deploy_target) in copied {
            let files = doc
                .spec
                .files
                .get_or_insert_with(config::FilesSpec::default);
            let source = format!("profiles/{}/files/{}", name, basename);
            if !files.managed.iter().any(|f| f.source == source) {
                if args.private {
                    add_to_gitignore(&config_dir, &source)?;
                }
                files.managed.push(config::ManagedFileSpec {
                    patch: None,
                    source,
                    target: deploy_target,
                    strategy: None,
                    private: args.private,
                    origin: None,
                    encryption: None,
                    permissions: None,
                });
                printer
                    .status(Role::Ok, "Added file")
                    .qualifier(basename.clone());
                changes += 1;
            }
        }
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
        printer
            .status(Role::Ok, "Set system")
            .qualifier(format!("{key}={value}"));
        changes += 1;
    }

    // Remove system settings
    for key in &remove_system {
        if doc.spec.system.remove(key.as_str()).is_some() {
            printer
                .status(Role::Ok, "Removed system setting")
                .qualifier(key.clone());
            changes += 1;
        } else {
            printer.status_simple(Role::Warn, format!("System setting '{}' not found", key));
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
                })),
        );
        return Ok(());
    }

    crate::cli::helpers::rewrite_user_yaml(&profile_path, &doc)?;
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
            })),
    );

    Ok(())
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
