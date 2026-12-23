use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use super::*;
use cfgd_core::PathDisplayExt;
use cfgd_core::config::{ScriptCommand, ScriptEntry, ScriptShell};
use cfgd_core::errors::{CfgdError, ModuleError};
use cfgd_core::output::{Doc, Printer, Role};
use cfgd_core::platform::{Arch, Distro, Os, Platform, PlatformGated};
use cfgd_core::providers::{BootstrapPlan, PackageContext, PackageManager};

pub fn cmd_module_export(
    cli: &Cli,
    printer: &Printer,
    name: &str,
    format: &super::ExportFormat,
    output_dir: Option<&str>,
) -> anyhow::Result<()> {
    match format {
        super::ExportFormat::Devcontainer => export_devcontainer(cli, printer, name, output_dir),
    }
}

/// The package family a DevContainer feature installs through. A feature runs
/// inside a Debian-based image, and this one name resolves BOTH the per-package
/// alias lookup and the install script, so the export cannot look packages up
/// under one manager and install them with another.
const DEVCONTAINER_MANAGER: &str = "apt";

/// The Feature version of a module that declares none; the format requires one.
const DEFAULT_FEATURE_VERSION: &str = "1.0.0";

/// Where the emitted script keeps the module's own script files, below the
/// Feature directory.
const FEATURE_SCRIPTS_DIR: &str = "module";

/// Variables the emitted script itself runs on. An option landing on one of
/// them would replace it for the whole build: `PATH: /opt/bin:$PATH` arrives as
/// that literal text, after which no command resolves.
// home-env-ok: a name the emitted script reads in the image, read here by nothing.
const BUILD_VARIABLES: [&str; 5] = ["PATH", "HOME", "IFS", "LD_PRELOAD", "LD_LIBRARY_PATH"];

/// Writes one `export NAME="value"` line, with the value quoted the way
/// `cfgd_core::posix_double_quoted` quotes it for `cfgd apply`: a plain `$NAME`
/// or `${NAME}` still expands at login and every other character is literal. It
/// runs in the container because the value is the option the user chose there.
const EXPORT_FUNCTION: &str = r##"cfgd_export() {
  printf 'export %s="' "$1"
  printf '%s' "$2" | LC_ALL=C sed -e 's/[\\"`$]/\\&/g' \
    -e 's/\\\$\([A-Za-z_]\)/$\1/g' \
    -e 's/\\\${\([A-Za-z_][A-Za-z0-9_]*\)}/${\1}/g'
  printf '"\n'
}
"##;

/// The images a Feature is installed into. The architecture and the choice
/// between Debian and Ubuntu are unknown until the build, so a declaration
/// applying to only some of these is decided by the emitted script.
fn feature_targets() -> Vec<Platform> {
    let mut targets = Vec::with_capacity(4);
    for distro in [Distro::Debian, Distro::Ubuntu] {
        for arch in [Arch::X86_64, Arch::Aarch64] {
            targets.push(Platform {
                os: Os::Linux,
                distro: distro.clone(),
                version: String::new(),
                arch,
            });
        }
    }
    targets
}

/// The members of `targets` that `entry` belongs on.
fn applicable_targets<'a>(
    targets: &[&'a Platform],
    entry: &impl PlatformGated,
) -> Vec<&'a Platform> {
    targets
        .iter()
        .copied()
        .filter(|target| entry.applies_to(target))
        .collect()
}

/// `apt` as the image being built has it: present, and unable to state from
/// here which version of a package it offers.
struct FeatureApt;

impl PackageManager for FeatureApt {
    fn name(&self) -> &str {
        DEVCONTAINER_MANAGER
    }
    fn is_available(&self) -> bool {
        true
    }
    fn bootstrap_plan_given(&self, _delivered: &dyn Fn(&str) -> bool) -> Option<BootstrapPlan> {
        None
    }
    fn bootstrap(&self, _cx: &PackageContext<'_>) -> cfgd_core::errors::Result<()> {
        Err(resolves_only())
    }
    fn installed_packages(
        &self,
        _cx: &PackageContext<'_>,
    ) -> cfgd_core::errors::Result<HashSet<String>> {
        Err(resolves_only())
    }
    fn install(&self, _: &[String], _cx: &PackageContext<'_>) -> cfgd_core::errors::Result<()> {
        Err(resolves_only())
    }
    fn uninstall(&self, _: &[String], _cx: &PackageContext<'_>) -> cfgd_core::errors::Result<()> {
        Err(resolves_only())
    }
    // An error is the answer the version memo does not record, so the host's
    // own `apt` never reads this one back.
    fn available_version(&self, _package: &str) -> cfgd_core::errors::Result<Option<String>> {
        Err(resolves_only())
    }
    fn upgrade_verb(&self) -> Option<&'static str> {
        None
    }
}

fn resolves_only() -> CfgdError {
    CfgdError::Io(std::io::Error::other(
        "apt runs inside the devcontainer, which is not built yet",
    ))
}

/// A package the Feature does not install, and why.
#[derive(Debug, serde::Serialize)]
struct LeftOut<'a> {
    name: &'a str,
    reason: String,
}

/// A package the Feature installs, with the images it applies to.
struct FeaturePackage<'a> {
    targets: Vec<&'a Platform>,
    resolved: modules::ResolvedPackage,
}

/// Resolve every declared package the way `cfgd apply` would inside the image.
fn resolve_feature_packages<'a, 'm>(
    module: &'m modules::LoadedModule,
    targets: &[&'a Platform],
) -> (Vec<FeaturePackage<'a>>, Vec<LeftOut<'m>>) {
    let apt = FeatureApt;
    let managers: HashMap<String, &dyn PackageManager> = HashMap::from([(
        DEVCONTAINER_MANAGER.to_string(),
        &apt as &dyn PackageManager,
    )]);
    let mut installed = Vec::with_capacity(module.spec.packages.len());
    let mut left_out = Vec::new();
    for entry in &module.spec.packages {
        let mut leave_out = |reason: String| {
            left_out.push(LeftOut {
                name: &entry.name,
                reason,
            })
        };
        if targets.is_empty() {
            leave_out(format!(
                "the module is limited to {}",
                module.spec.platforms.join(", ")
            ));
            continue;
        }
        let applicable = applicable_targets(targets, entry);
        let Some(target) = applicable.first() else {
            leave_out(format!("it is limited to {}", entry.platforms.join(", ")));
            continue;
        };
        match modules::resolve_package(entry, &module.name, target, &managers, None) {
            Ok(Some(modules::PackageResolution::Package(resolved))) => {
                installed.push(FeaturePackage {
                    targets: applicable,
                    resolved: *resolved,
                })
            }
            Err(CfgdError::Module(ModuleError::InvalidSpec { message, .. })) => leave_out(message),
            Ok(_) | Err(_) => leave_out(unavailable_reason(entry)),
        }
    }
    (installed, left_out)
}

/// Why neither `apt` nor a script installs `entry`.
fn unavailable_reason(entry: &config::ModulePackageEntry) -> String {
    let allowed: Vec<&str> = entry
        .prefer
        .iter()
        .filter(|manager| !entry.deny.contains(manager))
        .map(String::as_str)
        .collect();
    if allowed.is_empty() {
        format!("it denies {}", entry.deny.join(", "))
    } else {
        format!(
            "a Debian-based devcontainer has no {}",
            allowed.join(" or ")
        )
    }
}

/// One `spec.env` entry as the Feature carries it.
struct FeatureEnv<'a> {
    targets: Vec<&'a Platform>,
    name: &'a str,
    value: &'a str,
    /// The option's id in `devcontainer-feature.json`.
    option: String,
    /// The variable devcontainer tooling hands the option to `install.sh` in.
    variable: String,
}

/// The variable devcontainer tooling passes an option in: the id upper-cased,
/// with a leading run of underscores and digits folded to one underscore. An
/// env name holds no other character the tooling rewrites.
fn option_variable(id: &str) -> String {
    let tail = id.trim_start_matches(|c: char| c == '_' || c.is_ascii_digit());
    let mut variable = String::with_capacity(id.len());
    if tail.len() < id.len() {
        variable.push('_');
    }
    variable.push_str(tail);
    variable.make_ascii_uppercase();
    variable
}

/// The env entries that belong in the image, each with an option of its own.
fn feature_env<'a>(env: &'a [config::EnvVar], targets: &[&'a Platform]) -> Vec<FeatureEnv<'a>> {
    let mut entries: Vec<FeatureEnv<'a>> = Vec::with_capacity(env.len());
    for ev in env {
        let applicable = applicable_targets(targets, ev);
        if applicable.is_empty() {
            continue;
        }
        // The last value declared for a name wins, as it does in an apply.
        if applicable.len() == targets.len() {
            entries.retain(|earlier| earlier.name != ev.name);
        }
        entries.push(FeatureEnv {
            targets: applicable,
            name: &ev.name,
            value: &ev.value,
            option: String::new(),
            variable: String::new(),
        });
    }
    // Two ids may arrive in one variable (`http_proxy` and `HTTP_PROXY`), so
    // each id is lengthened until its variable is its own.
    let mut taken: HashSet<String> = BUILD_VARIABLES.iter().map(|v| v.to_string()).collect();
    for entry in &mut entries {
        let mut option = entry.name.to_string();
        while !taken.insert(option_variable(&option)) {
            option.push('_');
        }
        entry.variable = option_variable(&option);
        entry.option = option;
    }
    entries
}

/// Append `body`, wrapped in a test of the image when it does not apply to all
/// of them.
fn push_for_targets(out: &mut String, targets: &[&Platform], body: &str) {
    if targets.len() == feature_targets().len() {
        out.push_str(body);
        return;
    }
    let pattern: Vec<String> = targets
        .iter()
        .map(|t| format!("{}/{}", t.distro.as_str(), t.arch.as_str()))
        .collect();
    let _ = writeln!(out, "case \"$cfgd_target\" in {})", pattern.join("|"));
    out.push_str(body);
    out.push_str(";;\nesac\n");
}

/// The shell lines that run `command` the way `cfgd apply` runs it: in an
/// interpreter of its own, from the home directory or its `workdir`, and only
/// when its guards say so.
fn script_block(
    command: &ScriptCommand,
    module_dir: &Path,
    feature_dir: &Path,
    label: &str,
    continue_on_error: bool,
) -> anyhow::Result<String> {
    let shell = match command.shell {
        ScriptShell::Auto | ScriptShell::Sh => "sh -c",
        ScriptShell::Bash => "bash -c",
        ScriptShell::Zsh => "zsh -c",
        ScriptShell::Pwsh => "pwsh -NoProfile -Command",
        ScriptShell::Cmd => "cmd.exe /C",
    };
    let run = |body: &str| format!("{shell} {}", cfgd_core::posix_single_quoted(body));
    let mut guards = Vec::new();
    if let Some(path) = &command.creates {
        guards.push(format!("[ ! -e {} ]", home_word(path)));
    }
    if let Some(only_if) = &command.only_if {
        guards.push(run(only_if));
    }
    if let Some(unless) = &command.unless {
        guards.push(format!("! {}", run(unless)));
    }

    let mut out = String::new();
    if let Some(workdir) = &command.workdir {
        let _ = writeln!(out, "(\ncd {}", home_word(workdir));
    }
    if !guards.is_empty() {
        let _ = writeln!(out, "if {}; then", guards.join(" && "));
    }
    let posix_shell = !matches!(command.shell, ScriptShell::Pwsh | ScriptShell::Cmd);
    let body = if posix_shell {
        carry_script_file(&command.run, module_dir, feature_dir)?
    } else {
        Cow::Borrowed(command.run.as_str())
    };
    out.push_str(&run(&body));
    if continue_on_error {
        let failed = cfgd_core::posix_single_quoted(&format!("{label} failed, continuing"));
        let _ = write!(out, " || echo {failed} >&2");
    }
    out.push('\n');
    if !guards.is_empty() {
        out.push_str("fi\n");
    }
    if command.workdir.is_some() {
        out.push_str(")\n");
    }
    Ok(out)
}

/// A declared path as one shell word, with a leading `~` as the home directory
/// of the user the build runs as.
fn home_word(path: &str) -> String {
    match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            cfgd_core::posix_double_quoted(&format!("$HOME{rest}"))
        }
        _ => cfgd_core::posix_double_quoted(path),
    }
}

/// `run`, with a script file it names inside the module copied into the Feature
/// and named there. The image has no copy of the module.
fn carry_script_file<'a>(
    run: &'a str,
    module_dir: &Path,
    feature_dir: &Path,
) -> anyhow::Result<Cow<'a, str>> {
    let token = run.find(char::is_whitespace).map_or(run, |end| &run[..end]);
    for command in [run, token] {
        let file = module_dir.join(command);
        if !file.is_file() {
            continue;
        }
        // A program outside the module (`/usr/bin/env`) is the image's own.
        let Ok(resolved) = cfgd_core::validate_path_within(&file, module_dir) else {
            break;
        };
        let root = module_dir.canonicalize()?;
        let relative = resolved.strip_prefix(&root)?;
        let copy = feature_dir.join(FEATURE_SCRIPTS_DIR).join(relative);
        if let Some(parent) = copy.parent() {
            std::fs::create_dir_all(parent)?;
        }
        cfgd_core::atomic_write(&copy, &std::fs::read(&resolved)?)?;
        cfgd_core::set_file_permissions_nofollow(&copy, 0o755)?;
        // absolute-path-ok: a path relative to the module, written into the emitted script
        let carried = format!("{FEATURE_SCRIPTS_DIR}/{}", relative.posix());
        return Ok(Cow::Owned(format!(
            "\"$cfgd_feature_dir\"/{}{}",
            cfgd_core::posix_single_quoted(&carried),
            &run[command.len()..]
        )));
    }
    Ok(Cow::Borrowed(run))
}

/// Compose the Feature's `install.sh`.
fn install_script(
    module: &modules::LoadedModule,
    targets: &[&Platform],
    packages: &[FeaturePackage<'_>],
    env: &[FeatureEnv<'_>],
    feature_dir: &Path,
) -> anyhow::Result<String> {
    let mut body = String::new();

    // Packages for the same images share one install command.
    let mut apt: Vec<(&[&Platform], Vec<String>)> = Vec::new();
    for pkg in packages {
        if pkg.resolved.manager != DEVCONTAINER_MANAGER {
            continue;
        }
        let name = pkg.resolved.resolved_name.clone();
        let same = apt.iter_mut().find(|(targets, _)| {
            targets.len() == pkg.targets.len()
                && targets
                    .iter()
                    .zip(&pkg.targets)
                    .all(|(a, b)| std::ptr::eq(*a, *b))
        });
        match same {
            Some((_, names)) => names.push(name),
            None => apt.push((&pkg.targets, vec![name])),
        }
    }
    for (i, (targets, names)) in apt.iter().enumerate() {
        // Composed from the family's own `install_cmd` / `update_cmd`, never
        // written out here: an export that resolves a different package set
        // than `cfgd apply` does from the same `module.yaml` is exactly the
        // divergence this command exists to prevent.
        let script = crate::packages::manager_install_script(DEVCONTAINER_MANAGER, names)
            .ok_or_else(|| {
                // long-line-ok: a hatch is read off its own line, so it cannot wrap
                // untyped-ok: the devcontainer manager is a registered family with an install command, so no input reaches this.
                anyhow::anyhow!("no install command declared for manager '{DEVCONTAINER_MANAGER}'")
            })?;
        if let Some(update) = script.update.filter(|_| i == 0) {
            body.push_str(&update);
            body.push('\n');
        }
        push_for_targets(&mut body, targets, &format!("{}\n", script.install));
    }
    if !apt.is_empty() {
        body.push_str("rm -rf /var/lib/apt/lists/*\n\n");
    }

    if !env.is_empty() {
        body.push_str(EXPORT_FUNCTION);
        for entry in env {
            let variable = &entry.variable;
            let _ = writeln!(
                body,
                "[ -n \"${{{variable}+set}}\" ] || {variable}={}",
                cfgd_core::posix_single_quoted(entry.value)
            );
        }
        body.push_str("{\n");
        for entry in env {
            let line = format!("cfgd_export {} \"${}\"\n", entry.name, entry.variable);
            push_for_targets(&mut body, &entry.targets, &line);
        }
        let profile = format!("/etc/profile.d/cfgd-{}.sh", module.name);
        let _ = writeln!(body, "}} > {}\n", cfgd_core::posix_single_quoted(&profile));
    }

    let mut scripts = String::new();
    for pkg in packages {
        let Some(run) = &pkg.resolved.script else {
            continue;
        };
        let command = ScriptCommand {
            run: run.clone(),
            only_if: pkg.resolved.only_if.clone(),
            unless: pkg.resolved.unless.clone(),
            creates: pkg.resolved.creates.clone(),
            ..Default::default()
        };
        let name = &pkg.resolved.canonical_name;
        let _ = writeln!(scripts, "# Install {name} via script");
        let block = script_block(&command, &module.dir, feature_dir, name, false)?;
        push_for_targets(&mut scripts, &pkg.targets, &block);
        scripts.push('\n');
    }
    let hooks = module.spec.scripts.iter().flat_map(|s| &s.post_apply);
    for hook in hooks.filter(|_| !targets.is_empty()) {
        // `run_str()` returns the raw script body: a multi-line one written
        // after `# ` would comment out its first line only.
        let label = cfgd_core::output::condense_script_label(hook.run_str());
        let _ = writeln!(scripts, "# Post-apply: {label}");
        let command = match hook {
            ScriptEntry::Simple(run) => Cow::Owned(ScriptCommand {
                run: run.clone(),
                ..Default::default()
            }),
            ScriptEntry::Full(command) => Cow::Borrowed(command),
        };
        let block = if command.interactive {
            let skipped =
                format!("Skipping '{label}': it is interactive and a build has no terminal");
            format!("echo {} >&2\n", cfgd_core::posix_single_quoted(&skipped))
        } else {
            let continues = command.continue_on_error.unwrap_or(true);
            script_block(&command, &module.dir, feature_dir, &label, continues)?
        };
        push_for_targets(&mut scripts, targets, &block);
        scripts.push('\n');
    }

    let banner = format!("Installing cfgd module: {}", module.name);
    let mut out = format!(
        "#!/bin/sh\nset -e\n\necho {}\n\n",
        cfgd_core::posix_single_quoted(&banner)
    );
    if body.contains("$cfgd_target") || scripts.contains("$cfgd_target") {
        out.push_str("cfgd_target=\"$(. /etc/os-release && printf '%s' \"$ID\")/$(uname -m)\"\n\n");
    }
    out.push_str(&body);
    if !scripts.is_empty() {
        if scripts.contains("$cfgd_feature_dir") {
            out.push_str(
                "cfgd_feature_dir=$(cd \"$(dirname \"$0\")\" && pwd)\nexport cfgd_feature_dir\n",
            );
        }
        out.push_str("cd \"$HOME\"\n\n");
        out.push_str(&scripts);
    }
    Ok(out)
}

pub(super) fn export_devcontainer(
    cli: &Cli,
    printer: &Printer,
    name: &str,
    output_dir: Option<&str>,
) -> anyhow::Result<()> {
    let config_dir = config_dir(cli);
    let cache_base = module_cache_dir(cli)?;
    let loaded =
        modules::DeclaredModules::open(&config_dir, Some(&cache_base), &[])?.load(name, printer)?;

    let module = match &loaded {
        Some(m) => m,
        None => {
            // Carry the typed ModuleError::NotFound so the exit-code downcast
            // resolves to ExitCode::NotFound (6), uniform with other misses.
            return Err(crate::cli::cli_error_ctx(
                cfgd_core::errors::CfgdError::Module(cfgd_core::errors::ModuleError::NotFound {
                    name: name.to_string(),
                })
                .into(),
                name,
                "not_found",
                format!("Module '{}' not found", name),
                serde_json::json!({}),
            ));
        }
    };

    let out = PathBuf::from(output_dir.unwrap_or("."));
    let feature_dir = out.join(name);
    std::fs::create_dir_all(&feature_dir)?;

    let all_targets = feature_targets();
    let targets = applicable_targets(&all_targets.iter().collect::<Vec<_>>(), &module.spec);
    let (packages, left_out) = resolve_feature_packages(module, &targets);
    let env = feature_env(&module.spec.env, &targets);

    let install_path = feature_dir.join("install.sh");
    let install_content = install_script(module, &targets, &packages, &env, &feature_dir)?;
    cfgd_core::atomic_write_str(&install_path, &install_content)?;
    // No-follow: the export directory is wherever the caller pointed it, so an
    // elevated export must not hand `0o755` to a link standing where the script
    // was just written.
    cfgd_core::set_file_permissions_nofollow(&install_path, 0o755)?;

    // Build devcontainer-feature.json
    let mut options = serde_json::Map::new();
    for ev in &env {
        options.insert(
            ev.option.clone(),
            serde_json::json!({
                "type": "string",
                "default": ev.value,
                "description": format!("Environment variable: {}", ev.name)
            }),
        );
    }

    // Try to get description from module.yaml metadata
    let description = load_module_document(&config_dir, name)
        .ok()
        .and_then(|(doc, _)| doc.metadata.description)
        .unwrap_or_else(|| {
            format!(
                "cfgd module: {}",
                packages
                    .iter()
                    .map(|p| p.resolved.canonical_name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        });

    let feature = serde_json::json!({
        "id": name,
        "version": module.version.as_deref().unwrap_or(DEFAULT_FEATURE_VERSION),
        "name": name,
        "description": description,
        "options": options,
        "installsAfter": module.spec.depends.iter()
            .map(|d| format!("ghcr.io/cfgd-org/features/{}", d))
            .collect::<Vec<_>>(),
    });

    let feature_json = serde_json::to_string_pretty(&feature)?;
    let feature_path = feature_dir.join("devcontainer-feature.json");
    cfgd_core::atomic_write_str(&feature_path, &feature_json)?;

    // absolute-path-ok: an `-o json` field below, and the bullet folds its own copy
    let install_path_str = install_path.display_posix();
    // absolute-path-ok: an `-o json` field below, and the bullet folds its own copy
    let feature_path_str = feature_path.display_posix();
    let out_sec = printer.section(format!(
        "Exported module '{}' as DevContainer Feature to {}",
        name,
        cfgd_core::fold_home_in_text(&feature_dir.display_posix())
    ));
    out_sec.bullet(cfgd_core::fold_home_in_text(&install_path_str));
    out_sec.bullet(cfgd_core::fold_home_in_text(&feature_path_str));
    drop(out_sec);

    let mut doc = Doc::new();
    if targets.is_empty() {
        doc = doc.status(
            Role::Warn,
            format!(
                "Module '{}' is limited to {}, so the Feature installs nothing",
                name,
                module.spec.platforms.join(", ")
            ),
        );
    }
    for package in &left_out {
        doc = doc.status(
            Role::Warn,
            format!("Left out package '{}': {}", package.name, package.reason),
        );
    }
    printer.emit(
        doc.status(
            Role::Ok,
            format!("Exported module '{}' as DevContainer Feature", name),
        )
        .with_data(serde_json::json!({
            "name": name,
            "format": "devcontainer",
            "outputDir": cfgd_core::to_posix_string(&feature_dir),
            "installScript": install_path_str,
            "featureJson": feature_path_str,
            "leftOut": left_out,
        })),
    );

    Ok(())
}
