use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use super::export_files::{CARRIED_DIR, FeatureFiles, module_segment, tilde_word};
use super::*;
use cfgd_core::PathDisplayExt;
use cfgd_core::config::{ScriptCommand, ScriptEntry, ScriptShell};
use cfgd_core::errors::{CfgdError, ModuleError};
use cfgd_core::output::{Doc, Role};
use cfgd_core::platform::{Arch, Distro, Os, Platform, PlatformGated};
use cfgd_core::providers::{BootstrapPlan, PackageContext, PackageManager};
use cfgd_core::reconciler::{ScriptPhase, effective_continue_on_error};

pub fn cmd_module_export(
    run: &RunContext<'_>,
    name: &str,
    format: &super::ExportFormat,
    output_dir: Option<&str>,
) -> anyhow::Result<()> {
    match format {
        super::ExportFormat::Devcontainer => export_devcontainer(run, name, output_dir),
    }
}

/// The package family a DevContainer feature installs through. A feature runs
/// inside a Debian-based image, and this one name resolves BOTH the per-package
/// alias lookup and the install script, so the export cannot look packages up
/// under one manager and install them with another.
const DEVCONTAINER_MANAGER: &str = "apt";

/// The Feature version of a module that declares none; the format requires one.
const DEFAULT_FEATURE_VERSION: &str = "1.0.0";

/// Variables the emitted script, and the devcontainer tooling around it, runs
/// on. An option landing on one of them would replace it for the whole build:
/// the tooling assigns every option, an unset one as the empty string, before
/// `install.sh` starts, and an empty `PATH` finds no command.
const BUILD_VARIABLES: [&str; 9] = [
    "PATH",
    // home-env-ok: a name the emitted script reads in the image, read here by nothing.
    "HOME",
    "IFS",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "_REMOTE_USER",
    "_CONTAINER_USER",
    "_REMOTE_USER_HOME",
    "_CONTAINER_USER_HOME",
];

/// Writes one `export NAME="value"` line. A `~` leading the value or following
/// a `:` becomes the home directory, as `cfgd_core::expand_env_value_tilde`
/// makes it, and the value is quoted the way `cfgd_core::posix_double_quoted`
/// quotes it: a plain `$NAME` or `${NAME}` expands where the line is read and
/// every other character is literal. Both run in the container because the
/// home directory and the value the user chose are known only there.
const EXPORT_FUNCTION: &str = r##"cfgd_export() {
  cfgd_rest=$2
  cfgd_value=
  while :; do
    cfgd_part=${cfgd_rest%%:*}
    case "$cfgd_part" in
      '~' | '~/'* | '~\'*) cfgd_part=$cfgd_home${cfgd_part#'~'} ;;
    esac
    cfgd_value=$cfgd_value$cfgd_part
    case "$cfgd_rest" in
      *:*) cfgd_value=$cfgd_value: cfgd_rest=${cfgd_rest#*:} ;;
      *) break ;;
    esac
  done
  printf 'export %s="' "$1"
  printf '%s' "$cfgd_value" | LC_ALL=C sed -e 's/[\\"`$]/\\&/g' \
    -e 's/\\\$\([A-Za-z_]\)/$\1/g' \
    -e 's/\\\${\([A-Za-z_][A-Za-z0-9_]*\)}/${\1}/g'
  printf '"\n'
}
"##;

/// Fails the build when the image's `apt` installed a version below a declared
/// `minVersion`. The floor arrives in the spelling
/// [`dpkg_floor`](crate::packages::versions::dpkg_floor) gives it, which `dpkg`
/// orders as the apply's own check does, and the failure quotes the declaration.
fn require_function() -> String {
    let below = modules::FloorBootstrap::BELOW_DECLARED_FLOOR;
    format!(
        r#"cfgd_require() {{
  cfgd_installed=$(dpkg-query -W -f '${{Version}}' "$1")
  if ! dpkg --compare-versions "$cfgd_installed" ge "$2"; then
    echo "$1 $cfgd_installed is {below} $3" >&2
    exit 1
  fi
}}
"#
    )
}

/// Where the image keeps a module's aliases. A shell passes no alias on to the
/// next one, so the user's own rc files read this one, last, as they read the
/// file an apply writes.
const ALIASES_DIR: &str = "/usr/local/share/cfgd/aliases";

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
    fn version_comparable(&self, version: &str) -> bool {
        crate::packages::versions::distro_comparable(version)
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

/// What kind of declaration a [`LeftOut`] row names.
#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum LeftOutKind {
    Module,
    Dependency,
    Package,
    MinVersion,
    File,
    Env,
    Alias,
    System,
    Hook,
    Timeout,
}

impl LeftOutKind {
    fn noun(self) -> &'static str {
        match self {
            Self::Module => "module",
            Self::Dependency => "dependency",
            Self::Package => "package",
            Self::MinVersion => "minVersion of package",
            Self::File => "file",
            Self::Env => "env variable",
            Self::Alias => "alias",
            Self::System => "system setting",
            Self::Hook => "hook",
            Self::Timeout => "timeout of hook",
        }
    }
}

/// A declaration the Feature does not carry, and why.
#[derive(Debug, serde::Serialize)]
pub(super) struct LeftOut<'a> {
    pub(super) kind: LeftOutKind,
    pub(super) name: Cow<'a, str>,
    pub(super) reason: String,
}

impl<'a> LeftOut<'a> {
    pub(super) fn new(
        kind: LeftOutKind,
        name: impl Into<Cow<'a, str>>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            name: name.into(),
            reason: reason.into(),
        }
    }
}

fn limited_to(subject: &str, platforms: &[String]) -> String {
    format!("{subject} is limited to {}", platforms.join(", "))
}

/// A module limited to other platforms, and everything it declares, each entry
/// left out for that one reason.
fn whole_module_left_out(module: &modules::LoadedModule) -> Vec<LeftOut<'_>> {
    let spec = &module.spec;
    let reason = limited_to("the module", &spec.platforms);
    let hooks = spec.scripts.iter().flat_map(|scripts| {
        let named = |(hook, entries): (&'static str, &'_ [ScriptEntry])| {
            entries
                .iter()
                .map(|entry| hook_name(hook, entry))
                .collect::<Vec<_>>()
        };
        scripts.hooks().into_iter().flat_map(named)
    });
    let borrowed = Cow::Borrowed::<str>;
    let packages = spec.packages.iter().map(|p| borrowed(&p.name));
    let files = spec.files.iter().map(|f| borrowed(&f.target));
    let env = spec.env.iter().map(|e| borrowed(&e.name));
    let aliases = spec.aliases.iter().map(|a| borrowed(&a.name));
    let system = spec.system.keys().map(|key| borrowed(key));
    let nothing = format!(
        "{}, so the Feature installs nothing",
        limited_to("it", &spec.platforms)
    );
    let depends = spec.depends.iter().map(|d| borrowed(d));
    let entries = depends
        .map(|name| (LeftOutKind::Dependency, name))
        .chain(packages.map(|name| (LeftOutKind::Package, name)))
        .chain(files.map(|name| (LeftOutKind::File, name)))
        .chain(env.map(|name| (LeftOutKind::Env, name)))
        .chain(aliases.map(|name| (LeftOutKind::Alias, name)))
        .chain(system.map(|name| (LeftOutKind::System, name)))
        .chain(hooks.map(|name| (LeftOutKind::Hook, Cow::Owned(name))))
        .map(|(kind, name)| LeftOut::new(kind, name, reason.as_str()));
    std::iter::once(LeftOut::new(
        LeftOutKind::Module,
        module.name.as_str(),
        nothing,
    ))
    .chain(entries)
    .collect()
}

/// A package the Feature installs, with the images it applies to.
struct FeaturePackage<'a> {
    targets: Vec<&'a Platform>,
    resolved: modules::ResolvedPackage,
    /// The script that installs it, as the build runs it.
    script: Option<String>,
    /// The declared floor as `dpkg` compares it.
    floor: Option<String>,
}

/// Resolve every declared package the way `cfgd apply` would inside the image.
fn resolve_feature_packages<'a, 'm>(
    module: &'m modules::LoadedModule,
    targets: &[&'a Platform],
    files: &FeatureFiles,
    left_out: &mut Vec<LeftOut<'m>>,
) -> Vec<FeaturePackage<'a>> {
    let apt = FeatureApt;
    let managers: HashMap<String, &dyn PackageManager> = HashMap::from([(
        DEVCONTAINER_MANAGER.to_string(),
        &apt as &dyn PackageManager,
    )]);
    let mut installed = Vec::with_capacity(module.spec.packages.len());
    for entry in &module.spec.packages {
        let mut leave_out = |kind: LeftOutKind, reason: String| {
            left_out.push(LeftOut::new(kind, entry.name.as_str(), reason))
        };
        let applicable = applicable_targets(targets, entry);
        let Some(target) = applicable.first() else {
            leave_out(LeftOutKind::Package, limited_to("it", &entry.platforms));
            continue;
        };
        match modules::resolve_package(entry, &module.name, target, &managers, None) {
            Ok(Some(modules::PackageResolution::Package(resolved))) => {
                let body = resolved
                    .script
                    .as_deref()
                    .map(|run| files.run_body(run, ScriptShell::Auto).map(Cow::into_owned))
                    .transpose();
                let script = match body {
                    Ok(script) => script,
                    Err(reason) => {
                        leave_out(LeftOutKind::Package, reason);
                        continue;
                    }
                };
                let declared = resolved.min_version.as_deref();
                let declared = declared.filter(|_| resolved.manager == DEVCONTAINER_MANAGER);
                let floor = declared.and_then(crate::packages::versions::dpkg_floor);
                if let Some(declared) = declared.filter(|_| floor.is_none()) {
                    let reason = format!("cfgd cannot compare '{declared}', so nothing checks it");
                    leave_out(LeftOutKind::MinVersion, reason);
                }
                installed.push(FeaturePackage {
                    targets: applicable,
                    resolved: *resolved,
                    script,
                    floor,
                });
            }
            Err(CfgdError::Module(ModuleError::InvalidSpec { message, .. })) => {
                leave_out(LeftOutKind::Package, message)
            }
            Ok(_) | Err(_) => leave_out(LeftOutKind::Package, unavailable_reason(entry)),
        }
    }
    installed
}

/// Why neither `apt` nor a script installs `entry`.
fn unavailable_reason(entry: &config::ModulePackageEntry) -> String {
    let allowed = entry.prefer.iter().any(|m| !entry.deny.contains(m));
    if allowed {
        "the Feature installs only through apt or a script".to_string()
    } else {
        format!("it denies {}", entry.deny.join(", "))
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
fn feature_env<'a, 'm>(
    env: &'m [config::EnvVar],
    targets: &[&'a Platform],
    left_out: &mut Vec<LeftOut<'m>>,
) -> Vec<FeatureEnv<'a>>
where
    'm: 'a,
{
    let mut entries: Vec<FeatureEnv<'a>> = Vec::with_capacity(env.len());
    for ev in env {
        let applicable = applicable_targets(targets, ev);
        if applicable.is_empty() {
            let reason = limited_to("it", &ev.platforms);
            left_out.push(LeftOut::new(LeftOutKind::Env, ev.name.as_str(), reason));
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

/// The entries every process in the container sees, for the manifest's
/// `containerEnv`. The tooling writes each as a Dockerfile `ENV` line ahead of
/// `install.sh`: Docker expands a `$` in one during the build, the line ends at
/// a newline, and it holds in every image, so only a value that reads the same
/// everywhere goes there. A variable the build runs on stays out of it.
fn container_env<'e>(
    env: &'e [FeatureEnv<'_>],
    targets: &[&Platform],
) -> serde_json::Map<String, serde_json::Value> {
    let everywhere = targets.len() == feature_targets().len();
    let fixed = |entry: &&'e FeatureEnv<'_>| {
        everywhere
            && entry.targets.len() == targets.len()
            && !BUILD_VARIABLES.contains(&entry.name)
            && !entry.value.contains(|c: char| c == '$' || c.is_control())
            && !entry.value.split(':').any(names_home)
            && env.iter().filter(|other| other.name == entry.name).count() == 1
    };
    env.iter()
        .filter(fixed)
        .map(|entry| (entry.name.to_string(), entry.value.into()))
        .collect()
}

/// Whether a `:`-separated part of an env value starts at the home directory.
fn names_home(part: &str) -> bool {
    part.strip_prefix('~')
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '\\']))
}

/// The `case` pattern matching `$cfgd_target` in any of `targets`.
fn target_pattern(targets: &[&Platform]) -> String {
    let names: Vec<String> = targets
        .iter()
        .map(|t| format!("{}/{}", t.distro.as_str(), t.arch.as_str()))
        .collect();
    names.join("|")
}

/// Append `body`, wrapped in a test of the image when it does not apply to all
/// of them.
fn push_for_targets(out: &mut String, targets: &[&Platform], body: &str) {
    if targets.len() == feature_targets().len() {
        out.push_str(body);
        return;
    }
    let _ = writeln!(out, "case \"$cfgd_target\" in {})", target_pattern(targets));
    out.push_str(body);
    out.push_str(";;\nesac\n");
}

/// A hook entry as a [`LeftOut`] row names it.
fn hook_name(hook: &str, entry: &ScriptEntry) -> String {
    let label = cfgd_core::output::condense_script_label(entry.run_str());
    format!("{hook}: {label}")
}

/// A hook the build runs.
struct FeatureHook<'m> {
    phase: ScriptPhase,
    command: Cow<'m, ScriptCommand>,
    /// `command.run` as the build runs it.
    body: String,
    continues: bool,
}

/// The hooks a build runs, the ones ahead of the packages first.
fn feature_hooks<'m>(
    module: &'m modules::LoadedModule,
    files: &FeatureFiles,
    left_out: &mut Vec<LeftOut<'m>>,
) -> Vec<FeatureHook<'m>> {
    let mut hooks = Vec::new();
    for (hook, entries) in module.spec.scripts.iter().flat_map(|s| s.hooks()) {
        let phase = [ScriptPhase::PreApply, ScriptPhase::PostApply]
            .into_iter()
            .find(|phase| phase.display_name() == hook);
        for entry in entries {
            let mut leave_out = |kind: LeftOutKind, reason: String| {
                left_out.push(LeftOut::new(kind, hook_name(hook, entry), reason))
            };
            let Some(phase) = &phase else {
                let reason = "an image build runs only the preApply and postApply hooks";
                leave_out(LeftOutKind::Hook, reason.to_string());
                continue;
            };
            let command = match entry {
                ScriptEntry::Simple(run) => Cow::Owned(ScriptCommand {
                    run: run.clone(),
                    ..Default::default()
                }),
                ScriptEntry::Full(command) => Cow::Borrowed(command),
            };
            if command.interactive {
                let reason = "it is interactive and a build has no terminal";
                leave_out(LeftOutKind::Hook, reason.to_string());
                continue;
            }
            let body = match files.run_body(&command.run, command.shell) {
                Ok(body) => body.into_owned(),
                Err(reason) => {
                    leave_out(LeftOutKind::Hook, reason);
                    continue;
                }
            };
            for (field, limit) in [
                ("timeout", &command.timeout),
                ("idleTimeout", &command.idle_timeout),
            ] {
                if let Some(limit) = limit {
                    let reason = format!("the build does not enforce its {field} of {limit}");
                    leave_out(LeftOutKind::Timeout, reason);
                }
            }
            hooks.push(FeatureHook {
                phase: phase.clone(),
                command,
                body,
                continues: effective_continue_on_error(entry, phase),
            });
        }
    }
    hooks
}

/// The shell lines that run `body` under the knobs of `command` the way
/// `cfgd apply` runs it: in an interpreter of its own, with the module's
/// variables, from the home directory or its `workdir`, and only when its guards
/// say so. Everything that can fail is inside the one subshell, so a hook that
/// continues past an error also continues past a missing `workdir` or guard
/// interpreter.
fn script_block(
    command: &ScriptCommand,
    body: &str,
    phase: &ScriptPhase,
    label: &str,
    continues: bool,
) -> String {
    let (interpreter, flag) = match command.shell {
        ScriptShell::Auto | ScriptShell::Sh => ("sh", "-c"),
        ScriptShell::Bash => ("bash", "-c"),
        ScriptShell::Zsh => ("zsh", "-c"),
        ScriptShell::Pwsh => ("pwsh", "-NoProfile -Command"),
        ScriptShell::Cmd => ("cmd.exe", "/C"),
    };
    let run = |body: &str| {
        let body = cfgd_core::posix_single_quoted(body);
        format!("{interpreter} {flag} {body}")
    };

    let mut out = format!(
        "(\neval \"$cfgd_env\"\nexport {}={}\n",
        cfgd_core::CFGD_PHASE_ENV,
        phase.display_name()
    );
    // `set -e` has no effect inside the left side of `||`, so each line that
    // can fail ends the subshell itself.
    let workdir = match &command.workdir {
        Some(workdir) => match workdir.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                format!("\"$cfgd_home\"{}", cfgd_core::posix_double_quoted(rest))
            }
            _ => cfgd_core::posix_double_quoted(workdir),
        },
        None => "\"$cfgd_home\"".to_string(),
    };
    let _ = writeln!(out, "cd {workdir} || exit");
    if let Some(path) = &command.creates {
        let _ = writeln!(out, "[ ! -e {} ] || exit 0", tilde_word(path));
    }
    let guarded = command.only_if.is_some() || command.unless.is_some();
    if guarded && interpreter != "sh" {
        // A guard that cannot start is an error; the shell alone would read its
        // exit status as the guard's own answer.
        let _ = writeln!(
            out,
            "command -v {interpreter} > /dev/null || \
             {{ echo '{interpreter} is not installed' >&2; exit 127; }}"
        );
    }
    if let Some(only_if) = &command.only_if {
        let _ = writeln!(out, "{} || exit 0", run(only_if));
    }
    if let Some(unless) = &command.unless {
        let _ = writeln!(out, "if {}; then exit 0; fi", run(unless));
    }
    let _ = write!(out, "{}\n)", run(body));
    if continues {
        let failed = cfgd_core::posix_single_quoted(&format!("{label} failed, continuing"));
        let _ = write!(out, " || echo {failed} >&2");
    }
    out.push('\n');
    out
}

/// The function that prints the module's env as `export` lines, and the call
/// that keeps them for the scripts and the profile file.
fn env_lines(env: &[FeatureEnv<'_>]) -> String {
    let mut out = String::from("cfgd_env=\n");
    if env.is_empty() {
        return out;
    }
    out.push_str(EXPORT_FUNCTION);
    out.push_str("cfgd_env_lines() {\n");
    for entry in env {
        // The module's value is held here and never passes through the tooling,
        // which writes an option into a file it then sources, unquoted.
        let variable = &entry.variable;
        let _ = writeln!(
            out,
            "[ -n \"${{{variable}-}}\" ] || {variable}={}",
            cfgd_core::posix_single_quoted(entry.value)
        );
        let line = format!("cfgd_export {} \"${variable}\"\n", entry.name);
        push_for_targets(&mut out, &entry.targets, &line);
    }
    out.push_str("}\ncfgd_env=$(cfgd_env_lines)\n");
    // An option's variable is not the module's: a script must not see the
    // choice made for `http_proxy` as `HTTP_PROXY`.
    let variables: Vec<&str> = env.iter().map(|e| e.variable.as_str()).collect();
    let _ = writeln!(out, "unset {}", variables.join(" "));
    out
}

/// The lines that install the apt packages and check their declared floors.
fn apt_lines(packages: &[FeaturePackage<'_>]) -> anyhow::Result<String> {
    // Packages for the same images share one install command.
    let mut apt: Vec<(&[&Platform], Vec<String>, String)> = Vec::new();
    for pkg in packages {
        if pkg.resolved.manager != DEVCONTAINER_MANAGER {
            continue;
        }
        let name = &pkg.resolved.resolved_name;
        let group = apt.iter().position(|(targets, ..)| {
            targets.len() == pkg.targets.len()
                && targets
                    .iter()
                    .zip(&pkg.targets)
                    .all(|(a, b)| std::ptr::eq(*a, *b))
        });
        let index = group.unwrap_or_else(|| {
            apt.push((&pkg.targets, Vec::new(), String::new()));
            apt.len() - 1
        });
        let (_, names, floors) = &mut apt[index];
        if let (Some(floor), Some(declared)) = (&pkg.floor, &pkg.resolved.min_version) {
            // `apt` takes a version or release after the name; `dpkg` does not.
            let package = name.split(['=', '/']).next().unwrap_or(name);
            let _ = writeln!(
                floors,
                "cfgd_require {} {} {}",
                cfgd_core::posix_single_quoted(package),
                cfgd_core::posix_single_quoted(floor),
                cfgd_core::posix_single_quoted(declared)
            );
        }
        names.push(name.clone());
    }
    let mut out = String::new();
    if apt.iter().any(|(_, _, floors)| !floors.is_empty()) {
        out.push_str(&require_function());
    }
    for (i, (targets, names, floors)) in apt.iter().enumerate() {
        // Composed from the family's own `install_cmd` / `update_cmd`, so the
        // export and `cfgd apply` install the same way from one `module.yaml`.
        let script = crate::packages::manager_install_script(DEVCONTAINER_MANAGER, names)
            .ok_or_else(|| {
                // long-line-ok: a hatch is read off its own line, so it cannot wrap
                // untyped-ok: the devcontainer manager is a registered family with an install command, so no input reaches this.
                anyhow::anyhow!("no install command declared for manager '{DEVCONTAINER_MANAGER}'")
            })?;
        if let Some(update) = script.update.filter(|_| i == 0) {
            out.push_str(&update);
            out.push('\n');
        }
        let body = format!("{}\n{floors}", script.install);
        push_for_targets(&mut out, targets, &body);
    }
    if !apt.is_empty() {
        out.push_str("rm -rf /var/lib/apt/lists/*\n\n");
    }
    Ok(out)
}

/// The lines that write the module's aliases and have interactive shells read
/// them.
fn alias_lines<'m>(
    module: &'m modules::LoadedModule,
    targets: &[&Platform],
    left_out: &mut Vec<LeftOut<'m>>,
) -> String {
    let mut lines = String::new();
    for alias in &module.spec.aliases {
        let applicable = applicable_targets(targets, alias);
        if applicable.is_empty() {
            let reason = limited_to("it", &alias.platforms);
            left_out.push(LeftOut::new(
                LeftOutKind::Alias,
                alias.name.as_str(),
                reason,
            ));
            continue;
        }
        let line = format!(
            "alias {}={}",
            alias.name,
            cfgd_core::posix_double_quoted(&alias.command)
        );
        let line = format!("printf '%s\\n' {}\n", cfgd_core::posix_single_quoted(&line));
        push_for_targets(&mut lines, &applicable, &line);
    }
    if lines.is_empty() {
        return lines;
    }
    let file = cfgd_core::posix_single_quoted(&format!("{ALIASES_DIR}/{}.sh", module.name));
    let source = cfgd_core::posix_single_quoted(&format!(". {file}"));
    format!(
        "mkdir -p {ALIASES_DIR}\n{{\n{lines}}} > {file}\n\
         for cfgd_shell in bash zsh; do\n  \
         cfgd_rc=$cfgd_home/.${{cfgd_shell}}rc\n  \
         if command -v \"$cfgd_shell\" > /dev/null && \
         ! grep -qxF {source} \"$cfgd_rc\" 2> /dev/null; then\n    \
         printf '\\n%s\\n' {source} >> \"$cfgd_rc\"\n  fi\ndone\n\n"
    )
}

/// Compose the Feature's `install.sh`, in the order an apply runs: `preApply`
/// hooks, packages, env, aliases and files, `postApply` hooks.
fn install_script(
    module: &modules::LoadedModule,
    targets: &[&Platform],
    packages: &[FeaturePackage<'_>],
    env: &[FeatureEnv<'_>],
    aliases: &str,
    files: &FeatureFiles,
    hooks: &[FeatureHook<'_>],
) -> anyhow::Result<String> {
    let mut before = String::new();
    let mut after = String::new();
    for hook in hooks {
        let out = match hook.phase {
            ScriptPhase::PreApply => &mut before,
            _ => &mut after,
        };
        // The raw script body may hold several lines, and a comment is one.
        let label = cfgd_core::output::condense_script_label(&hook.command.run);
        let _ = writeln!(out, "# {}: {label}", hook.phase.display_name());
        out.push_str(&script_block(
            &hook.command,
            &hook.body,
            &hook.phase,
            &label,
            hook.continues,
        ));
        out.push('\n');
    }

    let mut body = before;
    body.push_str(&apt_lines(packages)?);
    for pkg in packages {
        let Some(run) = &pkg.script else {
            continue;
        };
        let command = ScriptCommand {
            only_if: pkg.resolved.only_if.clone(),
            unless: pkg.resolved.unless.clone(),
            creates: pkg.resolved.creates.clone(),
            ..Default::default()
        };
        let name = &pkg.resolved.canonical_name;
        let _ = writeln!(body, "# Install {name} via script");
        let block = script_block(&command, run, &ScriptPhase::PostApply, name, false);
        push_for_targets(&mut body, &pkg.targets, &block);
        body.push('\n');
    }
    if !env.is_empty() {
        let profile = format!("/etc/profile.d/cfgd-{}.sh", module.name);
        let profile = cfgd_core::posix_single_quoted(&profile);
        let _ = writeln!(body, "printf '%s\\n' \"$cfgd_env\" > {profile}\n");
    }
    body.push_str(aliases);
    body.push_str(&files.install_lines());
    body.push_str(&after);

    // The build runs as root, and what it left in the home belongs to the user
    // whose home it is, as after an apply.
    let writes_home = files.installs_any() || !aliases.is_empty() || !hooks.is_empty();
    if writes_home || packages.iter().any(|p| p.script.is_some()) {
        body.push_str(
            "if [ -n \"${_REMOTE_USER-}\" ] && [ \"$_REMOTE_USER\" != root ] \\\n  \
             && [ -d \"$cfgd_home\" ] && [ \"$cfgd_home\" != / ]; then\n  \
             chown -RhP \"$_REMOTE_USER:\" \"$cfgd_home\"\nfi\n",
        );
    }

    let banner = format!("Installing cfgd module: {}", module.name);
    let mut out = format!(
        "#!/bin/sh\nset -e\n\necho {}\n\n",
        cfgd_core::posix_single_quoted(&banner)
    );
    if body.is_empty() {
        return Ok(out);
    }
    let env = env_lines(env);
    let everywhere = targets.len() == feature_targets().len();
    if !everywhere || body.contains("$cfgd_target") || env.contains("$cfgd_target") {
        out.push_str("cfgd_target=\"$(. /etc/os-release && printf '%s' \"$ID\")/$(uname -m)\"\n");
    }
    if !everywhere {
        let reason = limited_to("the module", &module.spec.platforms);
        let _ = writeln!(
            out,
            "case \"$cfgd_target\" in\n  {}) ;;\n  *)\n    echo {}\n    exit 0\n    ;;\nesac",
            target_pattern(targets),
            cfgd_core::posix_single_quoted(&format!("Nothing to install: {reason}")),
        );
    }
    // A build runs as root; the module's `~` is the home of the user the
    // devcontainer is for.
    out.push_str("cfgd_home=${_REMOTE_USER_HOME:-$HOME}\n");
    let _ = writeln!(
        out,
        "export HOME=\"$cfgd_home\"\n\
         {config_dir}=$(cd \"$(dirname \"$0\")\" && pwd)/{CARRIED_DIR}\n\
         {module_dir}=\"${config_dir}\"/{segment}\n\
         export {config_dir} {module_dir} {module_name}={name} {profile}={unknown} {context}=apply",
        config_dir = cfgd_core::CFGD_CONFIG_DIR_ENV,
        module_dir = cfgd_core::CFGD_MODULE_DIR_ENV,
        segment = cfgd_core::posix_single_quoted(&module_segment(&module.name)),
        module_name = cfgd_core::CFGD_MODULE_NAME_ENV,
        name = cfgd_core::posix_single_quoted(&module.name),
        profile = cfgd_core::CFGD_PROFILE_ENV,
        unknown = config::UNKNOWN_PROFILE,
        context = cfgd_core::CFGD_CONTEXT_ENV,
    );
    out.push_str(&env);
    out.push('\n');
    out.push_str(&body);
    Ok(out)
}

pub(super) fn export_devcontainer(
    run: &RunContext<'_>,
    name: &str,
    output_dir: Option<&str>,
) -> anyhow::Result<()> {
    let (cli, printer) = (run.cli(), run.printer());
    let config_dir = config_dir(cli);
    let cache_base = module_cache_dir(cli)?;
    let own = modules::DeclaredModules::open(&config_dir, Some(&cache_base), &[])?;
    let mut loaded = own.load(name, printer)?;

    // The sources are read only for a name the config itself does not declare.
    let foreign_dependency = |module: &modules::LoadedModule| {
        let mut depends = module.spec.depends.iter();
        depends.any(|dependency| !own.contains(dependency))
    };
    let source_roots = if loaded.as_ref().is_none_or(foreign_dependency) {
        subscribed_module_roots(run)?
    } else {
        Vec::new()
    };
    let declared = modules::DeclaredModules::open(&config_dir, Some(&cache_base), &source_roots)?;
    if loaded.is_none() {
        loaded = declared.load(name, printer)?;
    }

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

    modules::refuse_barred_module(module, &source_roots)?;

    for dependency in &module.spec.depends {
        // A local or locked dependency is not loaded, which could clone it.
        if !own.contains(dependency) && declared.load(dependency, printer)?.is_none() {
            return Err(CfgdError::Module(ModuleError::MissingDependency {
                module: name.to_string(),
                dependency: dependency.clone(),
            })
            .into());
        }
    }

    let out = PathBuf::from(output_dir.unwrap_or("."));
    let feature_dir = out.join(name);
    // Either way the export would remove or overwrite the module it reads.
    let over_module = cfgd_core::names_the_same_path(&feature_dir, &module.dir)
        || cfgd_core::validate_path_within(&module.dir, &feature_dir.join(CARRIED_DIR)).is_ok();
    if over_module {
        return Err(crate::cli::invalid_argument(
            "--dir",
            &cfgd_core::to_posix_string(&out),
            format!(
                "the Feature would be written over the module it is made from; \
                 give --dir a directory outside '{}'",
                // absolute-path-ok: a refusal names the directory as the filesystem does
                module.dir.parent().unwrap_or(&module.dir).posix()
            ),
        ));
    }
    std::fs::create_dir_all(&feature_dir)?;

    let all_targets = feature_targets();
    let targets = applicable_targets(&all_targets.iter().collect::<Vec<_>>(), &module.spec);
    let mut left_out = Vec::new();
    let (packages, env);
    let install_content = if targets.is_empty() {
        left_out = whole_module_left_out(module);
        FeatureFiles::clear(&feature_dir)?;
        (packages, env) = (Vec::new(), Vec::new());
        install_script(module, &[], &[], &[], "", &FeatureFiles::default(), &[])?
    } else {
        left_out.extend(module.spec.depends.iter().map(|dep| {
            // An id relative to this Feature fails the whole build wherever the
            // devcontainer file sits outside `.devcontainer/`, and the id it is
            // published under is the publisher's to know.
            let reason = format!(
                "this Feature neither installs nor declares it; export it, add its Feature to \
                 the devcontainer, and to have it installed first add \
                 `\"installsAfter\": [\"<published id of {dep}>\"]` to this Feature's \
                 devcontainer-feature.json"
            );
            LeftOut::new(LeftOutKind::Dependency, dep.as_str(), reason)
        }));
        let mut file_rows = Vec::new();
        let files =
            FeatureFiles::carry(module, &feature_dir, &cache_base, printer, &mut file_rows)?;
        packages = resolve_feature_packages(module, &targets, &files, &mut left_out);
        left_out.append(&mut file_rows);
        env = feature_env(&module.spec.env, &targets, &mut left_out);
        let aliases = alias_lines(module, &targets, &mut left_out);
        left_out.extend(module.spec.system.keys().map(|key| {
            let reason = "an image build has no running system to configure";
            LeftOut::new(LeftOutKind::System, key.as_str(), reason)
        }));
        let hooks = feature_hooks(module, &files, &mut left_out);
        install_script(module, &targets, &packages, &env, &aliases, &files, &hooks)?
    };

    let install_path = feature_dir.join("install.sh");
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
                // Every tool that passes a default on quotes it its own way, so
                // the value stays in `install.sh` and is only described here.
                "default": "",
                "description": format!(
                    "Environment variable {}. Left empty, it takes the module's value: {}",
                    ev.name, ev.value
                )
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
        "containerEnv": container_env(&env, &targets),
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
    for row in &left_out {
        doc = doc.status(
            Role::Warn,
            format!(
                "Left out {} '{}': {}",
                row.kind.noun(),
                cfgd_core::fold_home_in_text(&row.name),
                row.reason
            ),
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
