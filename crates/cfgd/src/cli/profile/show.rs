use super::*;
use crate::cli::module::list_show::gated_value;
use cfgd_core::PathDisplayExt;
use cfgd_core::config::{
    AptSpec, BackupSpec, BrewSpec, CargoSpec, CustomManagerSpec, EncryptionMode, EncryptionSpec,
    EnvScope, EnvVar, FilesSpec, FlatpakSpec, ManagedFileSpec, MergedProfile, NpmSpec,
    PackagesSpec, PatchSpec, PreferencesSpec, ProfileLayer, ProfileSpec, ResolvedProfile,
    ScheduleOwner, SecretSpec, ShellAlias, SnapSpec,
};
use cfgd_core::output::{Doc, KvPair, Role, doc::SectionBuilder};

/// Build the `cfgd profile show` Doc.
///
/// The default view is the profile's OWN document: the `inherits:` it names
/// and the entries it declares itself, every `platforms:` gate annotated
/// rather than applied. `--resolved` renders what this host folds that chain
/// into — the layers that contributed and the merged inventories.
pub fn build_profile_show_doc(
    resolved: &ResolvedProfile,
    name: &str,
    config_path: &Path,
    sources: &[cfgd_core::reconciler::ComposedSource],
    arrow: &str,
    detail: crate::cli::InventoryDetail<'_>,
    show_resolved: bool,
) -> Doc {
    // header-row-ok: the heading names the profile and the blocks below ARE the
    // module inventory, so this header states the config file and what it
    // subscribes to. The `Layers` section is not that fact: it lists only the
    // sources that CONTRIBUTED a layer, so on a machine that has never synced
    // it names none while `spec.sources[]` names two.
    let own = own_profile_spec(resolved);
    let inherits: Vec<String> = own.map(|s| s.inherits.clone()).unwrap_or_default();
    let mut doc =
        Doc::new()
            .heading_title("Profile", name)
            .kv_rows(cfgd_core::output::config_header_rows(
                &cfgd_core::output::ConfigHeader {
                    config_path: Some(config_path),
                    sources,
                    profile: None,
                    profile_reason: None,
                    profile_inherits: &inherits,
                    modules: &[],
                    arrow,
                },
            ));

    doc = if show_resolved {
        build_profile_show_resolved_sections(doc, resolved, detail)
    } else {
        let mut doc = doc;
        for (block, body) in own
            .map(|own| profile_inventory_blocks(own, detail))
            .unwrap_or_default()
        {
            doc = doc.section(block, body);
        }
        doc
    };

    doc.escaping_control_chars().with_data(serde_json::json!({
        "name": name,
        "resolved": printed_inventory(resolved),
    }))
}

/// The `--resolved` half of `cfgd profile show`: the layers that contributed
/// to this host's fold of the chain, and the merged inventories that fold
/// produced.
fn build_profile_show_resolved_sections(
    doc: Doc,
    resolved: &ResolvedProfile,
    detail: crate::cli::InventoryDetail<'_>,
) -> Doc {
    let mut doc = doc.section("Layers", |s| {
        resolved.layers.iter().fold(s, |s, layer: &ProfileLayer| {
            s.kv(
                &layer.profile_name,
                format!("source={} priority={}", layer.source, layer.priority),
            )
        })
    });

    for (block, body) in profile_inventory_blocks(&merged_spec(&resolved.merged), detail) {
        doc = doc.section(block, body);
    }
    doc
}

/// The merge of a whole chain in the shape one profile declares, so both views
/// render through the same blocks.
fn merged_spec(merged: &MergedProfile) -> ProfileSpec {
    ProfileSpec {
        inherits: Vec::new(),
        modules: merged.modules.clone(),
        env: merged.env.clone(),
        env_scope: (merged.env_scope != EnvScope::default()).then_some(merged.env_scope),
        aliases: merged.aliases.clone(),
        packages: Some(merged.packages.clone()),
        files: Some(merged.files.clone()),
        system: merged.system.clone(),
        secrets: merged.secrets.clone(),
        scripts: Some(merged.scripts.clone()),
        backups: merged.backups.clone(),
        // The merge lists each winner as `CFGD_<DOMAIN>` under `Env`, so a
        // ranking beside it would state a declared fact in a resolved view.
        preferences: PreferencesSpec::default(),
    }
}

/// The profile's OWN declared spec: the last layer the operator wrote, which
/// is the profile the invocation named. A resolution with no local layer at
/// all (a synthesized one) has no document to show.
pub fn own_profile_spec(resolved: &ResolvedProfile) -> Option<&ProfileSpec> {
    resolved
        .layers
        .iter()
        .rfind(|layer| layer.source == cfgd_core::config::LOCAL_LAYER)
        .map(|layer| &layer.spec)
}

/// Renders one inventory block into the section its caller opened for it.
pub type BlockBody = Box<dyn FnOnce(SectionBuilder) -> SectionBuilder>;

/// A profile's DECLARED inventory as named blocks, aliases leading the shell
/// pair as they do on every surface that names both. A block with nothing in it
/// is left out, so a profile that declares nothing returns none.
///
/// The ONE derivation of those blocks. `cfgd profile show` renders each as a
/// top-level section; `cfgd source show` and `cfgd source add` render the same
/// blocks as subsections under the `profile:<name>` owner of each profile the
/// source provides. Only the section DEPTH differs, so what a subscriber reads
/// before subscribing and what they read afterwards cannot say different
/// things about the same profile.
///
/// Declared means the document's own words: a `platforms:`-gated entry is
/// listed with its annotation on every host, and every env value masks unless
/// the invocation asked to see it. The profiles named under `inherits` are the
/// caller's to state, each surface having its own row for them.
pub fn profile_inventory_blocks(
    spec: &ProfileSpec,
    detail: crate::cli::InventoryDetail<'_>,
) -> Vec<(&'static str, BlockBody)> {
    // No `..`: a field added to `ProfileSpec` fails to compile here until it is
    // shown.
    let ProfileSpec {
        inherits: _,
        modules,
        env,
        env_scope,
        aliases,
        packages,
        files,
        system,
        secrets,
        scripts,
        backups,
        preferences,
    } = spec;

    let mut env: Vec<&EnvVar> = env.iter().collect();
    env.sort_by(|a, b| a.name.cmp(&b.name));
    let mut aliases: Vec<&ShellAlias> = aliases.iter().collect();
    aliases.sort_by(|a, b| a.name.cmp(&b.name));

    let mut blocks: Vec<(&'static str, BlockBody)> = Vec::new();
    if !modules.is_empty() {
        let modules = modules.clone();
        blocks.push((
            "Modules",
            Box::new(move |section| {
                modules
                    .into_iter()
                    .fold(section, |section, name| section.status(Role::Info, name))
            }),
        ));
    }
    blocks.extend(
        [
            (
                "Aliases",
                aliases
                    .into_iter()
                    .map(|al| KvPair::new(&al.name, gated_value(al.command.clone(), al)))
                    .collect(),
            ),
            (
                "Env",
                // An env name holds no space, so the scope row cannot be read
                // as one.
                env_scope
                    .iter()
                    .map(|scope| KvPair::new("Env Scope", scope.as_str()))
                    .chain(env.into_iter().map(|ev| {
                        KvPair::new(&ev.name, gated_value(env_display_value(ev, detail), ev))
                    }))
                    .collect(),
            ),
            ("Preferences", preference_rows(preferences)),
            (
                "Packages",
                packages
                    .iter()
                    .flat_map(package_groups)
                    .map(|group| KvPair::new(group.label, group.values.join(", ")))
                    .collect(),
            ),
            ("Files", files.as_ref().map(file_rows).unwrap_or_default()),
            (
                "System",
                system_settings(system, detail)
                    .into_iter()
                    .map(|(setting, value)| KvPair::new(setting, value))
                    .collect(),
            ),
            (
                "Secrets",
                secrets
                    .iter()
                    .map(|secret| {
                        let (value, notes) = secret_facts(secret);
                        annotated_row(&secret.source, value, &notes)
                    })
                    .collect(),
            ),
        ]
        .into_iter()
        .filter(|(_, rows): &(_, Vec<KvPair>)| !rows.is_empty())
        .map(|(name, rows)| -> (&'static str, BlockBody) {
            (name, Box::new(move |section| section.kv_rows(rows)))
        }),
    );
    let form = detail.scripts;
    if let Some((name, body)) = scripts
        .as_ref()
        .and_then(|scripts| cfgd_core::modules::scripts_block(scripts, form))
    {
        blocks.push((name, Box::new(body)));
    }
    if !backups.is_empty() {
        let backups = backups.clone();
        blocks.push((
            "Backups",
            Box::new(move |section| {
                backups.iter().fold(section, |section, backup| {
                    section.subsection(&backup.name, |sub| {
                        cfgd_core::modules::backup_hook_sections(
                            sub.kv_rows(backup_rows(backup)),
                            backup,
                            form,
                        )
                    })
                })
            }),
        ));
    }
    blocks
}

/// A declared env value as an inventory shows it: masked when the invocation
/// masks that name.
pub(in crate::cli) fn env_display_value(
    ev: &EnvVar,
    detail: crate::cli::InventoryDetail<'_>,
) -> String {
    if detail.masking.masks(&ev.name) {
        crate::cli::module::keys::mask_value(&ev.value)
    } else {
        ev.value.clone()
    }
}

/// Every setting of a `system` block with its value, named
/// `<configurator>.<key>` as a plan names it. A configurator with nothing
/// under it is one entry of its own. The `environment` configurator sets
/// variables, so its values mask as `spec.env` values do.
pub(in crate::cli) fn system_settings(
    system: &std::collections::BTreeMap<String, serde_yaml::Value>,
    detail: crate::cli::InventoryDetail<'_>,
) -> Vec<(String, String)> {
    let mut settings = Vec::new();
    let names = cfgd_core::display_url_names(system.keys().map(String::as_str));
    for (configurator, value) in system {
        let mut value = value.clone();
        cfgd_core::strip_yaml_urls(&mut value);
        let mut declared = Vec::new();
        flatten_settings(names[configurator.as_str()].clone(), &value, &mut declared);
        settings.extend(declared.into_iter().map(|(setting, value)| {
            let masked = setting
                .strip_prefix("environment.")
                .is_some_and(|name| detail.masking.masks(name));
            let value = if masked {
                crate::cli::module::keys::mask_value(&value)
            } else {
                value
            };
            (setting, value)
        }));
    }
    settings
}

/// `payload` as `-o json` prints it: the userinfo of every URL under a `system`
/// block removed, as [`system_settings`] removes it from the rows. Every other
/// block stays as declared, `env` values included.
pub(in crate::cli) fn printed_inventory(payload: impl serde::Serialize) -> serde_json::Value {
    fn strip(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, value) in map {
                    if key == "system" {
                        cfgd_core::strip_json_urls(value);
                    } else {
                        strip(value);
                    }
                }
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let mut json = serde_json::to_value(payload).unwrap_or(serde_json::Value::Null);
    strip(&mut json);
    json
}

/// Push each value nested under `path` as its dotted path and its text. The
/// entries of a list are nested under their own `name` when every one has a
/// name; any other list is one value.
fn flatten_settings(path: String, value: &serde_yaml::Value, out: &mut Vec<(String, String)>) {
    // composed-id-ok: a path the reader sees, stored and matched by nothing. The
    // key is the author's and may repeat its configurator's name.
    let under = |key: &str| format!("{path}.{key}");
    match value {
        serde_yaml::Value::Mapping(map) if !map.is_empty() => {
            for (key, value) in map {
                flatten_settings(under(&setting_text(key)), value, out);
            }
        }
        serde_yaml::Value::Sequence(items) if !items.is_empty() => {
            let named: Option<Vec<(&str, &serde_yaml::Mapping)>> = items
                .iter()
                .map(|item| Some((item.get("name")?.as_str()?, item.as_mapping()?)))
                .collect();
            let Some(named) = named else {
                out.push((path, setting_text(value)));
                return;
            };
            for (name, entry) in named {
                let mut rest = entry.clone();
                rest.shift_remove("name");
                flatten_settings(under(name), &serde_yaml::Value::Mapping(rest), out);
            }
        }
        _ => out.push((path, setting_text(value))),
    }
}

/// Remove the setting [`system_settings`] lists as `listed`, or the block that
/// `listed` names, and every mapping that leaves empty. A name typed as it is
/// declared, credentials included, names the same setting.
pub(super) fn remove_setting(
    system: &mut std::collections::BTreeMap<String, serde_yaml::Value>,
    listed: &str,
) -> bool {
    let keys: Vec<String> = system.keys().cloned().collect();
    named_by(&keys, listed).into_iter().any(|(at, rest)| {
        let key = &keys[at];
        let Some(rest) = rest else {
            return system.remove(key).is_some();
        };
        let Some(value) = system.get_mut(key) else {
            return false;
        };
        let removed = remove_under(value, rest);
        if removed && is_empty_block(value) {
            system.remove(key);
        }
        removed
    })
}

/// [`remove_setting`] below one key.
fn remove_under(value: &mut serde_yaml::Value, listed: &str) -> bool {
    match value {
        // section-write-ok: a remover; an absent block holds no setting to remove
        serde_yaml::Value::Mapping(map) => {
            let declared: Vec<serde_yaml::Value> = map.keys().cloned().collect();
            let keys: Vec<String> = declared.iter().map(setting_text).collect();
            named_by(&keys, listed).into_iter().any(|(at, rest)| {
                let key = &declared[at];
                let Some(rest) = rest else {
                    return map.shift_remove(key).is_some();
                };
                let Some(value) = map.get_mut(key) else {
                    return false;
                };
                let removed = remove_under(value, rest);
                if removed && is_empty_block(value) {
                    map.shift_remove(key);
                }
                removed
            })
        }
        // section-write-ok: a remover; an absent list holds no setting to remove
        serde_yaml::Value::Sequence(items) => {
            let names: Option<Vec<String>> = items
                .iter()
                .map(|item| Some(item.get("name")?.as_str()?.to_string()))
                .collect();
            let Some(names) = names else {
                return false;
            };
            named_by(&names, listed)
                .into_iter()
                .any(|(at, rest)| match rest {
                    Some("name") => false,
                    Some(rest) => remove_under(&mut items[at], rest),
                    None => {
                        items.remove(at);
                        true
                    }
                })
        }
        _ => false,
    }
}

/// Each of `keys` that `listed` names, or opens with, and what follows it.
fn named_by<'a>(keys: &[String], listed: &'a str) -> Vec<(usize, Option<&'a str>)> {
    let shown = cfgd_core::display_url_names(keys.iter().map(String::as_str));
    let mut named: Vec<(usize, Option<&str>)> = Vec::new();
    for (at, key) in keys.iter().enumerate() {
        for name in [key, &shown[key.as_str()]] {
            match listed.strip_prefix(name.as_str()) {
                Some("") => named.push((at, None)),
                Some(rest) => named.extend(rest.strip_prefix('.').map(|rest| (at, Some(rest)))),
                None => {}
            }
        }
    }
    named.sort_by_key(|(_, rest)| rest.map(str::len));
    named
}

fn is_empty_block(value: &serde_yaml::Value) -> bool {
    match value {
        serde_yaml::Value::Mapping(map) => map.is_empty(),
        serde_yaml::Value::Sequence(items) => items.is_empty(),
        _ => false,
    }
}

/// A scalar as its own text, a list or an empty value as compact JSON.
fn setting_text(value: &serde_yaml::Value) -> String {
    match value {
        serde_yaml::Value::String(text) => text.clone(),
        _ => serde_json::to_string(value).unwrap_or_else(|_| format!("{value:?}")),
    }
}

/// A row whose notes, when it has any, follow its value in one annotation.
fn annotated_row(key: &str, value: String, notes: &[String]) -> KvPair {
    if notes.is_empty() {
        KvPair::new(key, value)
    } else {
        KvPair::annotated(key, value, notes.join("; "))
    }
}

/// The managed files of a profile, then the modes it sets on other paths.
fn file_rows(files: &FilesSpec) -> Vec<KvPair> {
    let FilesSpec {
        managed,
        permissions,
    } = files;
    let mut modes: Vec<(&String, &String)> = permissions.iter().collect();
    modes.sort();
    managed
        .iter()
        .map(|file| {
            let target = cfgd_core::fold_home_in_text(&file.target.display_posix());
            // A patched file has no source, so its target leads the row.
            if file.source.is_empty() {
                annotated_row(&target, String::new(), &file_notes(file))
            } else {
                annotated_row(&file.source, target, &file_notes(file))
            }
        })
        .chain(modes.into_iter().map(|(path, mode)| {
            KvPair::new(cfgd_core::fold_home_in_text(path), format!("mode {mode}"))
        }))
        .collect()
}

/// What a managed file declares beyond its source and target.
pub(in crate::cli) fn file_notes(file: &ManagedFileSpec) -> Vec<String> {
    let ManagedFileSpec {
        source: _,
        target: _,
        strategy,
        private,
        origin: _,
        encryption,
        permissions,
        patch,
    } = file;
    let mut notes = Vec::new();
    if let Some(strategy) = strategy {
        notes.push(strategy.as_str().to_string());
    }
    if *private {
        notes.push("private".to_string());
    }
    if let Some(EncryptionSpec { backend, mode }) = encryption {
        notes.push(match mode {
            EncryptionMode::InRepo => format!("encryption: {backend}"),
            EncryptionMode::Always => format!("encryption: {backend} {}", mode.as_str()),
        });
    }
    if let Some(mode) = permissions {
        notes.push(format!("mode {mode}"));
    }
    if let Some(PatchSpec {
        format,
        ensure,
        script,
        blocked_by: _,
    }) = patch
    {
        if let Some(format) = format {
            notes.push(format!("patch format: {}", format.as_str()));
        }
        if let Some(ensure) = ensure {
            let mut ensured = Vec::new();
            match ensure.as_mapping() {
                Some(map) if !map.is_empty() => {
                    for (key, value) in map {
                        flatten_settings(setting_text(key), value, &mut ensured);
                    }
                }
                _ => notes.push(format!("patch ensure: {}", setting_text(ensure))),
            }
            // One note per key: a value may hold a comma of its own.
            notes.extend(
                ensured
                    .into_iter()
                    .map(|(key, value)| format!("patch ensure: {key}={value}")),
            );
        }
        if let Some(script) = script {
            notes.push(format!(
                "patch script: {}",
                cfgd_core::escape_control_chars(script)
            ));
        }
    }
    notes
}

/// Where a secret goes, and what else it declares.
pub(in crate::cli) fn secret_facts(secret: &SecretSpec) -> (String, Vec<String>) {
    let SecretSpec {
        source: _,
        target,
        template,
        backend,
        envs,
    } = secret;
    let mut notes = Vec::new();
    let envs = envs
        .as_ref()
        .map(|envs| format!("envs: {}", envs.join(", ")));
    let value = match (target, envs) {
        (Some(target), envs) => {
            notes.extend(envs);
            cfgd_core::fold_home_in_text(&target.display_posix())
        }
        (None, Some(envs)) => envs,
        (None, None) => "(invalid)".to_string(),
    };
    if let Some(backend) = backend {
        notes.push(format!("backend: {backend}"));
    }
    if let Some(template) = template {
        notes.push(format!(
            "template: {}",
            cfgd_core::escape_control_chars(template)
        ));
    }
    (value, notes)
}

/// What a backup copies, where to, when, and how many it keeps. Its hooks
/// render below these rows.
fn backup_rows(backup: &BackupSpec) -> Vec<KvPair> {
    let BackupSpec {
        name: _,
        source,
        destination,
        name_pattern,
        schedule,
        schedule_owner,
        retention,
        pre_backup: _,
        post_backup: _,
        limits,
    } = backup;
    let mut rows = vec![KvPair::new(
        "Source",
        cfgd_core::fold_home_in_text(&source.display_posix()),
    )];
    if let Some(destination) = destination {
        rows.push(KvPair::new(
            "Destination",
            cfgd_core::fold_home_in_text(&destination.display_posix()),
        ));
    }
    if *name_pattern != cfgd_schema::default_backup_name_pattern() {
        rows.push(KvPair::new("Name Pattern", name_pattern));
    }
    rows.push(KvPair::new(
        "Schedule",
        schedule.as_deref().unwrap_or("every apply"),
    ));
    if *schedule_owner != ScheduleOwner::default() {
        rows.push(KvPair::new("Schedule Owner", schedule_owner.as_str()));
    }
    rows.push(KvPair::new("Retention", retention.to_string()));
    if let Some(cfgd_schema::DeliveryLimits {
        source_name,
        allowed_target_paths,
        no_secrets_read,
    }) = limits
    {
        rows.push(KvPair::scope_valued(
            "Delivered By",
            cfgd_core::output::OwnerLabel::new("source", source_name).plain(),
        ));
        if !allowed_target_paths.is_empty() {
            rows.push(KvPair::new(
                "Allowed Target Paths",
                allowed_target_paths.join(", "),
            ));
        }
        rows.push(KvPair::new(
            "Secrets Read Allowed",
            cfgd_core::yes_no(Some(!no_secrets_read)),
        ));
    }
    rows
}

/// One row per declared domain, its ranking in the order the author wrote it.
fn preference_rows(prefs: &PreferencesSpec) -> Vec<KvPair> {
    // No `..`: a domain added to `PreferencesSpec` fails to compile here until
    // `profile show` lists it.
    let PreferencesSpec { clipboard } = prefs;
    [("clipboard", clipboard)]
        .into_iter()
        .filter(|(_, ranked)| !ranked.is_empty())
        .map(|(domain, ranked)| KvPair::new(domain, ranked.join(", ")))
        .collect()
}

/// What a `PackagesSpec` declares under one of its paths.
pub(in crate::cli) struct PackageGroup {
    /// What names the whole list (`brew formulae`).
    pub label: String,
    /// What names one entry of it (`brew formula`).
    pub entry: String,
    pub values: Vec<String>,
}

/// Every non-empty part of a `PackagesSpec`, in one order for the profile
/// inventory and the policy tiers. A custom manager's commands are parts of
/// their own, because they run on the machine.
// name-row-ok: every label here is the `spec.packages` path the user wrote, so it
// stays in the config's own spelling; Title Case would make a key no
// cfgd.yaml contains
pub(in crate::cli) fn package_groups(pkgs: &PackagesSpec) -> Vec<PackageGroup> {
    // No `..` in this function: a manager or a field added to one of these
    // types fails to compile here until it is shown.
    let PackagesSpec {
        brew,
        apt,
        cargo,
        npm,
        pipx,
        dnf,
        apk,
        pacman,
        zypper,
        yum,
        pkg,
        snap,
        flatpak,
        nix,
        go,
        winget,
        chocolatey,
        scoop,
        custom,
    } = pkgs;
    let mut groups = Vec::new();
    let mut add = |label: &str, entry: &str, values: &[String]| {
        if !values.is_empty() {
            groups.push(PackageGroup {
                label: label.to_string(),
                entry: entry.to_string(),
                values: values.to_vec(),
            });
        }
    };
    if let Some(BrewSpec {
        file,
        taps,
        formulae,
        casks,
    }) = brew
    {
        add("brew file", "brew file", file.as_slice());
        add("brew taps", "brew tap", taps);
        add("brew formulae", "brew formula", formulae);
        add("brew casks", "brew cask", casks);
    }
    if let Some(AptSpec { file, packages }) = apt {
        add("apt file", "apt file", file.as_slice());
        add("apt", "apt", packages);
    }
    if let Some(CargoSpec { file, packages }) = cargo {
        add("cargo file", "cargo file", file.as_slice());
        add("cargo", "cargo", packages);
    }
    if let Some(NpmSpec { file, global }) = npm {
        add("npm file", "npm file", file.as_slice());
        add("npm", "npm", global);
    }
    for (manager, list) in [
        ("pipx", pipx),
        ("dnf", dnf),
        ("apk", apk),
        ("pacman", pacman),
        ("zypper", zypper),
        ("yum", yum),
        ("pkg", pkg),
        ("nix", nix),
        ("go", go),
        ("winget", winget),
        ("chocolatey", chocolatey),
        ("scoop", scoop),
    ] {
        add(manager, manager, list);
    }
    if let Some(SnapSpec { packages, classic }) = snap {
        add("snap", "snap", packages);
        add("snap classic", "snap classic", classic);
    }
    if let Some(FlatpakSpec { packages, remote }) = flatpak {
        add("flatpak", "flatpak", packages);
        add("flatpak remote", "flatpak remote", remote.as_slice());
    }
    for CustomManagerSpec {
        name,
        check,
        list_installed,
        install,
        uninstall,
        update,
        packages,
    } in custom
    {
        let manager = format!("custom {name}");
        add(&manager, &manager, packages);
        for (field, command) in [
            ("check", Some(check)),
            ("listInstalled", Some(list_installed)),
            ("install", Some(install)),
            ("uninstall", Some(uninstall)),
            ("update", update.as_ref()),
        ] {
            let command = command.map(|c| cfgd_core::escape_control_chars(c));
            let label = format!("{manager} {field}");
            add(&label, &label, command.as_slice());
        }
    }
    groups
}

pub fn cmd_profile_show(
    run: &RunContext<'_>,
    name: Option<&str>,
    resolved_view: bool,
    detail: crate::cli::InventoryDetail<'_>,
) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    let declared;
    let named;
    let (profile_name, resolved): (String, &ResolvedProfile) = match name {
        Some(n) => {
            let cfg = run.config()?;
            declared = cfgd_core::reconciler::ComposedSource::from_declared(&cfg.spec.sources);
            let dir = profiles_dir(cli);
            // resolve_profile already returns a typed ProfileNotFound (→ exit 6);
            // wrap the missing case with a `not_found` CliErrorMeta so structured
            // consumers get the stable `{"error":"not_found",...}` payload instead
            // of the generic synthesized fallback. The typed error stays in the
            // chain, so the exit code is unaffected.
            let resolved = config::resolve_profile(n, &dir).map_err(|e| {
                if matches!(
                    &e,
                    cfgd_core::errors::CfgdError::Config(
                        cfgd_core::errors::ConfigError::ProfileNotFound { .. }
                    )
                ) {
                    let available = super::available_profile_names(&dir);
                    let mut hints = Vec::new();
                    if !available.is_empty() {
                        hints.push(cfgd_core::output::HintCommands::from(format!(
                            "Available profiles: {}",
                            available.join(", ")
                        )));
                    }
                    crate::cli::cli_error_ctx_with_hints(
                        e.into(),
                        n,
                        "not_found",
                        format!("Profile '{}' not found", n),
                        serde_json::json!({ "available": available }),
                        hints,
                    )
                } else {
                    e.into()
                }
            })?;
            named = resolved;
            (n.to_string(), &named)
        }
        None => {
            // active-profile-ok: with no name given, the profile shown is the
            // one this run uses; what renders is that profile's own document.
            let (cfg, active, resolved) = run.config_and_profile()?;
            declared = cfgd_core::reconciler::ComposedSource::from_declared(&cfg.spec.sources);
            (active.to_string(), resolved)
        }
    };

    // The names `MaskEnvValues::Secrets` masks by come off the chain this
    // command already resolved, so no surface of it has to guess which values
    // a declared secret exports.
    let secret_envs = resolved.secret_env_names();
    let detail = detail.with_secret_envs(&secret_envs);

    printer.emit(build_profile_show_doc(
        resolved,
        &profile_name,
        &cli.config,
        &declared,
        printer.arrow(),
        detail,
        resolved_view,
    ));
    Ok(())
}
