use super::*;
use cfgd_core::PathDisplayExt;
use cfgd_core::output::{Doc, Printer, Role, TitleLabel};

pub fn cmd_profile_create(
    cli: &Cli,
    printer: &Printer,
    args: &ProfileCreateArgs,
) -> anyhow::Result<()> {
    let name = &args.name;
    let inherits = &args.inherits;
    let module_list = &args.modules;
    let pkg_list = &args.packages;
    let var_list = &args.env;
    let alias_list = &args.aliases;
    let sys_list = &args.system;
    let files = &args.files;
    let secret_list = &args.secrets;
    let pre_apply = &args.pre_apply;
    let post_apply = &args.post_apply;
    let pre_reconcile = &args.pre_reconcile;
    let post_reconcile = &args.post_reconcile;
    let on_change = &args.on_change;
    let on_drift = &args.on_drift;
    validate_resource_name(name, "Profile", "<NAME>")?;
    printer.heading_title(&TitleLabel::new("Create Profile", name));

    let config_dir = config_dir(cli);
    let pdir = config_dir.join("profiles");
    std::fs::create_dir_all(&pdir)?;

    // Refuse when the name already resolves in either layout form; ambiguity
    // (both forms on disk) fails closed with the typed error.
    match cfgd_core::config::find_profile_path(&pdir, name) {
        Ok(existing) => {
            return Err(crate::cli::cli_error(
                name,
                "already_exists",
                format!("Profile '{}' already exists at {}", name, existing.posix()),
                serde_json::json!({ "path": cfgd_core::to_posix_string(&existing) }),
            ));
        }
        Err(cfgd_core::errors::ConfigError::ProfileNotFound { .. }) => {}
        Err(e) => return Err(cfgd_core::errors::CfgdError::Config(e).into()),
    }
    let profile_path = cfgd_core::config::canonical_profile_path(&pdir, name);

    // Verify inherited profiles exist
    for parent in inherits {
        ensure_parent_profile_exists(&pdir, name, parent)?;
    }

    // Interactive mode if no flags
    let is_interactive = inherits.is_empty()
        && module_list.is_empty()
        && pkg_list.is_empty()
        && var_list.is_empty()
        && alias_list.is_empty()
        && sys_list.is_empty()
        && files.is_empty()
        && secret_list.is_empty()
        && pre_apply.is_empty()
        && post_apply.is_empty()
        && pre_reconcile.is_empty()
        && post_reconcile.is_empty()
        && on_change.is_empty()
        && on_drift.is_empty();

    let (inh, mods, pkgs_parsed, vars, sys) = if is_interactive {
        crate::cli::error::refuse_unattended_value(
            printer,
            name,
            "What the profile holds",
            "at least one of its flags, such as --inherit, --module or --package",
        )?;
        let inh_str = printer.prompt_text("Inherit from (comma-separated, or empty)", "")?;
        let inh: Vec<String> = if inh_str.is_empty() {
            Vec::new()
        } else {
            inh_str.split(',').map(|s| s.trim().to_string()).collect()
        };
        for parent in &inh {
            ensure_parent_profile_exists(&pdir, name, parent)?;
        }

        let mods_str = printer.prompt_text("Modules (comma-separated, or empty)", "")?;
        let mods: Vec<String> = if mods_str.is_empty() {
            Vec::new()
        } else {
            mods_str.split(',').map(|s| s.trim().to_string()).collect()
        };

        (inh, mods, Vec::new(), Vec::new(), Vec::new())
    } else {
        let default_mgr = Platform::current().native_manager().to_string();
        // The new profile declares no `custom[]` of its own, but it INHERITS
        // every one its parents' chains resolve to, so those names are legal
        // prefixes here — resolved through the same chain resolver `profile
        // show` reads, never a second parse. A name a schema path already
        // claims is dropped: the parser resolves those first, so a custom
        // manager spelled `brew` is unreachable through this branch anyway.
        let inherited_custom: Vec<(String, String)> = inherits
            .iter()
            .filter_map(|p| {
                cfgd_core::config::resolve_profile(p, &pdir)
                    .ok()
                    .map(|r| (p.clone(), r))
            })
            .flat_map(|(parent, r)| {
                r.merged
                    .packages
                    .custom
                    .into_iter()
                    .map(move |c| (c.name, parent.clone()))
            })
            .filter(|(m, _)| cfgd_core::config::package_schema_path(m).is_none())
            .collect();
        let custom_managers: Vec<String> =
            inherited_custom.iter().map(|(m, _)| m.clone()).collect();
        let pkgs = pkg_list
            .iter()
            .map(|s| super::parse_package_flag(s, &custom_managers, &default_mgr))
            .collect::<anyhow::Result<Vec<_>>>()?;
        // A custom manager IS the commands under its `custom[]` entry, and this
        // profile declares none. Writing the package here would mean copying the
        // parent's definition, and the child wins the scalar merge — so a later
        // edit to the parent's install command would silently never reach this
        // machine. Name the profile that owns the manager instead.
        for pkg in &pkgs {
            if let Some((mgr, parent)) = inherited_custom
                .iter()
                .find(|(m, _)| Some(m.as_str()) == pkg.manager.as_deref())
            {
                return Err(crate::cli::invalid_argument(
                    "--package",
                    &format!("{mgr}:{}", pkg.name),
                    format!(
                        "'{mgr}' is declared by profile '{parent}'; '{name}' does not declare it. \
                         Add the package there with `cfgd profile update {parent} --package {mgr}:{}`, or declare \
                         {mgr} under spec.packages.custom in this profile",
                        pkg.name
                    ),
                ));
            }
        }
        let vars = var_list.to_vec();
        let sys = sys_list.to_vec();
        (inherits.to_vec(), module_list.to_vec(), pkgs, vars, sys)
    };

    // Warn about modules that don't exist locally (could be remote)
    let modules_dir = cfgd_core::declared_modules_dir(&config_dir);
    for m in &mods {
        if !modules_dir.join(m).join("module.yaml").exists() {
            printer
                .status(Role::Warn, format!("Module '{}' not found locally", m))
                .detail("make sure it exists or is a remote module");
        }
    }

    // Build packages spec
    let mut packages_spec = config::PackagesSpec::default();
    let native = Platform::current().native_manager();
    for pkg in &pkgs_parsed {
        packages::add_package(pkg.slot_or(native), &pkg.name, &mut packages_spec)?;
    }
    let has_packages = !pkgs_parsed.is_empty();

    // Build env
    let mut env_vars = Vec::new();
    for v in &vars {
        env_vars.push(super::env_flag(v)?);
    }

    // Build aliases
    let mut shell_aliases = Vec::new();
    for a in alias_list {
        shell_aliases.push(super::alias_flag(a)?);
    }

    // Build system settings
    let mut system = std::collections::BTreeMap::new();
    for s in &sys {
        let (key, value) = super::system_flag(s)?;
        system.insert(
            key.to_string(),
            serde_yaml::Value::String(value.to_string()),
        );
    }

    let files_dir = config_dir.join("profiles").join(name).join("files");
    let adoptions = plan_file_adoption(name, files, &files_dir)?;
    let is_private = args.private;
    let file_entries: Vec<config::ManagedFileSpec> = adoptions
        .iter()
        .map(|file| config::ManagedFileSpec {
            patch: None,
            source: format!("profiles/{}/files/{}", name, file.basename),
            target: file.target.clone(),
            strategy: None,
            private: is_private,
            origin: None,
            encryption: None,
            permissions: None,
        })
        .collect();
    // Build secrets
    let secrets = secret_list
        .iter()
        .map(|s| parse_secret_spec(s))
        .collect::<anyhow::Result<Vec<_>>>()?;

    // Build scripts
    let has_scripts = !pre_apply.is_empty()
        || !post_apply.is_empty()
        || !pre_reconcile.is_empty()
        || !post_reconcile.is_empty()
        || !on_change.is_empty()
        || !on_drift.is_empty();
    let scripts = if !has_scripts {
        None
    } else {
        Some(config::ScriptSpec {
            pre_apply: pre_apply
                .iter()
                .map(|s| config::ScriptEntry::Simple(s.clone()))
                .collect(),
            post_apply: post_apply
                .iter()
                .map(|s| config::ScriptEntry::Simple(s.clone()))
                .collect(),
            pre_reconcile: pre_reconcile
                .iter()
                .map(|s| config::ScriptEntry::Simple(s.clone()))
                .collect(),
            post_reconcile: post_reconcile
                .iter()
                .map(|s| config::ScriptEntry::Simple(s.clone()))
                .collect(),
            on_change: on_change
                .iter()
                .map(|s| config::ScriptEntry::Simple(s.clone()))
                .collect(),
            on_drift: on_drift
                .iter()
                .map(|s| config::ScriptEntry::Simple(s.clone()))
                .collect(),
        })
    };

    let doc = config::ProfileDocument {
        api_version: cfgd_core::API_VERSION.to_string(),
        kind: "Profile".to_string(),
        metadata: config::ProfileMetadata {
            name: name.to_string(),
        },
        spec: config::ProfileSpec {
            inherits: inh,
            modules: mods,
            env: env_vars,
            env_scope: None,
            aliases: shell_aliases,
            packages: if has_packages {
                Some(packages_spec)
            } else {
                None
            },
            files: if file_entries.is_empty() {
                None
            } else {
                Some(config::FilesSpec {
                    managed: file_entries,
                    permissions: std::collections::HashMap::new(),
                })
            },
            system,
            secrets,
            scripts,
            backups: Vec::new(),
            preferences: config::PreferencesSpec::default(),
        },
    };

    if is_private {
        for file in &adoptions {
            add_to_gitignore(
                &config_dir,
                &format!("profiles/{}/files/{}", name, file.basename),
            )?;
        }
    }
    adopt_files(&adoptions, printer)?;
    cfgd_core::ensure_parent_dir(&profile_path)?;
    crate::cli::helpers::write_scaffold(
        cfgd_core::config::SchemaDocKind::Profile,
        &profile_path,
        &serde_yaml::to_string(&doc)?,
    )?;

    let mut out = Doc::new().status(
        Role::Ok,
        format!(
            "Created at {}",
            cfgd_core::fold_home_in_text(&profile_path.display_posix())
        ),
    );
    // One block, so the two rows share a key column.
    let mut rows = Vec::new();
    if !doc.spec.inherits.is_empty() {
        rows.push(cfgd_core::output::KvPair::new(
            "Inherits",
            doc.spec.inherits.join(", "),
        ));
    }
    // header-row-ok: a profile just scaffolded and never resolved; the verdict
    // row above names the file, nothing has been composed, and the modules are
    // the list this command wrote.
    rows.extend(cfgd_core::output::config_header_rows(
        &cfgd_core::output::ConfigHeader {
            config_path: None,
            sources: &[],
            profile: None,
            profile_reason: None,
            profile_inherits: &[],
            arrow: printer.arrow(),
            modules: &doc
                .spec
                .modules
                .iter()
                .map(|name| cfgd_core::output::HeaderModule {
                    name: name.clone(),
                    platform_skip_reason: None,
                    dep_pulled: false,
                })
                .collect::<Vec<_>>(),
        },
    ));
    out = out.kv_rows(rows);
    out = out
        .hint(crate::cli::success_next_step(
            crate::cli::Mutation::ProfileCreated { name },
        ))
        .with_data(serde_json::json!({
            "name": name,
            "path": cfgd_core::to_posix_string(&profile_path),
            "inherits": doc.spec.inherits,
            "modules": doc.spec.modules,
        }));
    printer.emit(out);

    update_workflow_best_effort(cli, printer);

    Ok(())
}
