use std::path::PathBuf;

use cfgd_core::config::{FileStrategy, ScriptEntry};
use cfgd_core::output::{Printer, Verbosity};
use cfgd_core::providers::{FileAction, PackageAction, SecretAction};
use cfgd_core::reconciler::ActionResult;
use cfgd_core::reconciler::ApplyResult;
use cfgd_core::reconciler::{
    Action, EnvAction, ManagerAction, ModuleAction, ModuleActionKind, Owner, Phase, PhaseName,
    Plan, ScriptAction, ScriptPhase, SystemAction,
};
use cfgd_core::state::{ApplyStatus, StateStore};

use cfgd_core::reconciler::{apply_conflict_policy, is_unmanaged_file, sweep_label};

use super::*;

/// A `Cli` whose config lives in `dir`, so a [`RunContext`] built from it
/// resolves manifests against that directory.
fn test_cli_in(dir: &std::path::Path) -> Cli {
    Cli {
        config: dir.join("cfgd.yaml"),
        config_explicit: false,
        profile_from_env: false,
        theme_from_env: false,
        profile: None,
        verbose: 0,
        quiet: true,
        no_color: true,
        color: crate::cli::ColorWhen::Auto,
        output: crate::cli::OutputFormatArg(cfgd_core::output::OutputFormat::Table),
        list_envelope: false,
        hints: false,
        no_hints: false,
        theme: None,
        mask_env_values: None,
        migration_policy: None,
        update_policy: None,
        jsonpath: None,
        yes: false,
        state_dir: Some(dir.join("test-state")),
        config_dir: None,
        cache_dir: None,
        runtime_dir: None,
        scope_arg: crate::cli::ScopeArg::User,
        command: None,
    }
}

/// A plan built with nothing withheld — the shape every payload test but the
/// decision ones asserts against.
fn no_decisions() -> reconciler::WithheldDecisions {
    reconciler::WithheldDecisions::default()
}

fn file_create(target: &str) -> Action {
    Action::File(FileAction::Create {
        source: PathBuf::from("/src/dotfiles/.zshrc"),
        target: PathBuf::from(target),
        origin: "test".to_string(),
        strategy: FileStrategy::Symlink,
        source_hash: None,
        patch: None,
    })
}

fn file_update(target: &str) -> Action {
    Action::File(FileAction::Update {
        source: PathBuf::from("/src/dotfiles/.zshrc"),
        target: PathBuf::from(target),
        diff: "--- old\n+++ new\n".to_string(),
        origin: "test".to_string(),
        strategy: FileStrategy::Copy,
        source_hash: None,
        patch: None,
    })
}

fn file_delete(target: &str) -> Action {
    Action::File(FileAction::Delete {
        target: PathBuf::from(target),
        origin: "test".to_string(),
    })
}

fn file_chmod(target: &str) -> Action {
    Action::File(FileAction::SetPermissions {
        target: PathBuf::from(target),
        mode: 0o755,
        origin: "test".to_string(),
        chmod_path: None,
    })
}

fn file_skip(target: &str) -> Action {
    Action::File(FileAction::Skip {
        target: PathBuf::from(target),
        reason: "already in sync".to_string(),
        origin: "test".to_string(),
    })
}

fn pkg_install(manager: &str, packages: Vec<&str>) -> Action {
    Action::Package(PackageAction::Install {
        manager: manager.to_string(),
        packages: packages.into_iter().map(|s| s.to_string()).collect(),
        origin: "test".to_string(),
    })
}

fn pkg_uninstall(manager: &str, packages: Vec<&str>) -> Action {
    Action::Package(PackageAction::Uninstall {
        manager: manager.to_string(),
        packages: packages.into_iter().map(|s| s.to_string()).collect(),
        origin: "test".to_string(),
    })
}

fn pkg_skip() -> Action {
    Action::Package(PackageAction::Skip {
        manager: "apt".to_string(),
        reason: "not available".to_string(),
        origin: "test".to_string(),
    })
}

fn secret_decrypt() -> Action {
    Action::Secret(SecretAction::Decrypt {
        source: PathBuf::from("/secrets/foo.enc"),
        target: PathBuf::from("/secrets/foo"),
        backend: "age".to_string(),
        origin: "test".to_string(),
    })
}

fn secret_resolve() -> Action {
    Action::Secret(SecretAction::Resolve {
        provider: "1password".to_string(),
        reference: "op://vault/item".to_string(),
        target: PathBuf::from("/etc/foo"),
        template: None,
        origin: "test".to_string(),
    })
}

fn secret_resolve_env() -> Action {
    Action::Secret(SecretAction::ResolveEnv {
        provider: "vault".to_string(),
        reference: "secret/data/app".to_string(),
        envs: vec!["TOKEN".to_string(), "KEY".to_string()],
        template: None,
        origin: "test".to_string(),
    })
}

fn secret_skip() -> Action {
    Action::Secret(SecretAction::Skip {
        source: "bitwarden".to_string(),
        reason: "unavailable".to_string(),
        origin: "test".to_string(),
    })
}

fn system_set() -> Action {
    Action::System(SystemAction::SetValue {
        configurator: "sysctl".to_string(),
        key: "net.ipv4.ip_forward".to_string(),
        desired: "1".to_string(),
        current: "0".to_string(),
        origin: "test".to_string(),
        module: None,
    })
}

fn system_skip() -> Action {
    Action::System(SystemAction::Skip {
        configurator: "sysctl".to_string(),
        reason: "already set".to_string(),
        origin: "test".to_string(),
        module: None,
        unknown: false,
    })
}

fn script_run() -> Action {
    Action::Script(ScriptAction::Run {
        entry: ScriptEntry::Simple("setup.sh".to_string()),
        phase: ScriptPhase::PreApply,
        origin: "test".to_string(),
    })
}

fn module_install() -> Action {
    Action::Module(ModuleAction {
        module_name: "dev-tools".to_string(),
        kind: ModuleActionKind::InstallPackages { resolved: vec![] },
        origin: None,
    })
}

fn module_run_script() -> Action {
    Action::Module(ModuleAction {
        module_name: "dev-tools".to_string(),
        kind: ModuleActionKind::RunScript {
            script: ScriptEntry::Simple("install.sh".to_string()),
            phase: ScriptPhase::PostApply,
        },
        origin: None,
    })
}

fn module_deploy_files() -> Action {
    Action::Module(ModuleAction {
        module_name: "dotfiles".to_string(),
        kind: ModuleActionKind::DeployFiles {
            files: vec![],
            declared_total: 0,
        },
        origin: None,
    })
}

fn module_skip() -> Action {
    Action::Module(ModuleAction {
        module_name: "optional".to_string(),
        kind: ModuleActionKind::Skip {
            reason: "dependency not met".to_string(),
        },
        origin: None,
    })
}

fn env_write() -> Action {
    Action::Env(EnvAction::WriteEnvFile {
        path: PathBuf::from("/home/user/.cfgd.env"),
        content: "export FOO=bar".to_string(),
        vars: 0,
        aliases: 0,
    })
}

fn env_inject() -> Action {
    Action::Env(EnvAction::InjectSourceLine {
        rc_path: PathBuf::from("/home/user/.zshrc"),
        line: ". ~/.cfgd.env".to_string(),
    })
}

fn make_plan(phases: Vec<(PhaseName, Vec<Action>)>) -> Plan {
    Plan {
        phases: phases
            .into_iter()
            .map(|(name, actions)| Phase::from_actions(name, &Owner::profile("test"), actions))
            .collect(),
        warnings: vec![],
    }
}

/// A phase holding module-owned work, grouped exactly as `Reconciler::plan`
/// would group it — one group per module, in `Owner::sort_key` order.
fn module_phase(name: PhaseName, actions: Vec<Action>) -> Phase {
    Phase::from_actions(name, &Owner::profile("test"), actions)
}

fn make_plan_from_phases(phases: Vec<Phase>) -> Plan {
    Plan {
        phases,
        warnings: vec![],
    }
}

#[test]
fn action_type_str_file_variants() {
    assert_eq!(action_type_str(&file_create("/etc/foo")), "create");
    assert_eq!(action_type_str(&file_update("/etc/foo")), "update");
    assert_eq!(action_type_str(&file_delete("/etc/foo")), "delete");
    assert_eq!(action_type_str(&file_chmod("/etc/foo")), "chmod");
    assert_eq!(action_type_str(&file_skip("/etc/foo")), "skip");
}

#[test]
fn action_type_str_package_variants() {
    assert_eq!(action_type_str(&pkg_install("brew", vec!["rg"])), "install");
    assert_eq!(
        action_type_str(&pkg_uninstall("brew", vec!["rg"])),
        "uninstall"
    );
    assert_eq!(action_type_str(&pkg_skip()), "skip");
}

#[test]
fn action_type_str_manager_variants() {
    assert_eq!(
        action_type_str(&Action::Manager(ManagerAction::RefreshIndex {
            manager: "brew".to_string(),
        })),
        "refresh"
    );
    assert_eq!(
        action_type_str(&Action::Manager(ManagerAction::Provision {
            manager: "brew".to_string(),
            via: "homebrew installer".to_string(),
            declared: None,
            floor: None,
            batched: vec![],
            depends_on: vec![],
        })),
        "provision"
    );
    assert_eq!(
        action_type_str(&Action::Manager(ManagerAction::Prerequisite {
            tool: "xcode-select".to_string(),
            package: "xcode-select".to_string(),
            installer: "xcode-select --install".to_string(),
            required_by: vec!["brew".to_string()],
            depends_on: vec![],
        })),
        "prerequisite"
    );
    assert_eq!(
        action_type_str(&Action::Manager(ManagerAction::Refuse {
            manager: "brew".to_string(),
            reason: "no supported installer for this platform".to_string(),
        })),
        "refuse"
    );
}

#[test]
fn manager_action_output_none_for_non_manager_action() {
    assert!(manager_action_output(&file_create("/etc/foo")).is_none());
}

#[test]
fn manager_action_output_refresh_index_is_present_with_no_via_or_requires() {
    let out = manager_action_output(&Action::Manager(ManagerAction::RefreshIndex {
        manager: "brew".to_string(),
    }))
    .expect("RefreshIndex must carry a manager payload");
    assert_eq!(out.manager, "brew");
    assert_eq!(out.state, "present");
    assert_eq!(out.via, None);
    assert!(out.requires.is_empty());
    assert_eq!(out.reason, None);
}

#[test]
fn manager_action_output_provision_carries_via_and_requires() {
    let out = manager_action_output(&Action::Manager(ManagerAction::Provision {
        manager: "pipx".to_string(),
        via: "pip install pipx".to_string(),
        declared: None,
        floor: None,
        batched: vec![],
        depends_on: vec!["manager:prereq:curl".to_string()],
    }))
    .expect("Provision must carry a manager payload");
    assert_eq!(out.manager, "pipx");
    assert_eq!(out.state, "provisioned");
    assert_eq!(out.via.as_deref(), Some("pip install pipx"));
    assert_eq!(out.requires, vec!["manager:prereq:curl".to_string()]);
    assert_eq!(out.reason, None);
}

#[test]
fn manager_action_output_prerequisite_names_the_tool_and_installer() {
    // manager=tool, via=installer mirrors the human line's subject/actor
    // split ("{installer} install {tool}") — the installer is the "manager"
    // command that runs, but the tool is what this row is about.
    let out = manager_action_output(&Action::Manager(ManagerAction::Prerequisite {
        tool: "curl".to_string(),
        package: "curl".to_string(),
        installer: "apt".to_string(),
        required_by: vec!["brew-cask".to_string(), "pipx".to_string()],
        depends_on: vec!["manager:refresh:apt".to_string()],
    }))
    .expect("Prerequisite must carry a manager payload");
    assert_eq!(out.manager, "curl");
    assert_eq!(out.state, "prerequisite");
    assert_eq!(out.via.as_deref(), Some("apt"));
    assert_eq!(out.requires, vec!["manager:refresh:apt".to_string()]);
    assert_eq!(out.reason, None);
}

#[test]
fn manager_action_output_refuse_extends_spec_with_a_refused_state_and_reason() {
    // The `state` enum is present|provisioned|prerequisite|refused: `Refuse`
    // is a node requiring a payload, so the fourth state carries the reason
    // rather than the row silently disappearing from `-o json`.
    let out = manager_action_output(&Action::Manager(ManagerAction::Refuse {
        manager: "snap".to_string(),
        reason: "no available system manager".to_string(),
    }))
    .expect("Refuse must carry a manager payload");
    assert_eq!(out.manager, "snap");
    assert_eq!(out.state, "refused");
    assert_eq!(out.via, None);
    assert!(out.requires.is_empty());
    assert_eq!(out.reason.as_deref(), Some("no available system manager"));
}

#[test]
fn action_type_str_secret_variants() {
    assert_eq!(action_type_str(&secret_decrypt()), "decrypt");
    assert_eq!(action_type_str(&secret_resolve()), "resolve");
    assert_eq!(action_type_str(&secret_resolve_env()), "resolve-env");
    assert_eq!(action_type_str(&secret_skip()), "skip");
}

#[test]
fn action_targets_file_variants_expose_the_target_path() {
    assert_eq!(action_targets(&file_create("/etc/foo")), vec!["/etc/foo"]);
    assert_eq!(action_targets(&file_update("/etc/foo")), vec!["/etc/foo"]);
    assert_eq!(action_targets(&file_delete("/etc/foo")), vec!["/etc/foo"]);
    assert_eq!(action_targets(&file_chmod("/etc/foo")), vec!["/etc/foo"]);
    assert_eq!(action_targets(&file_skip("/etc/foo")), vec!["/etc/foo"]);
}

#[test]
fn action_targets_env_variants_expose_file_and_rc_paths() {
    assert_eq!(action_targets(&env_write()), vec!["/home/user/.cfgd.env"]);
    assert_eq!(action_targets(&env_inject()), vec!["/home/user/.zshrc"]);
    // RefreshLiveSession writes no file — no target.
    let refresh = Action::Env(EnvAction::RefreshLiveSession {
        vars: vec![("FOO".to_string(), "bar".to_string())],
    });
    assert!(action_targets(&refresh).is_empty());
}

#[test]
fn action_targets_secret_decrypt_and_resolve_expose_target_others_empty() {
    assert_eq!(action_targets(&secret_decrypt()), vec!["/secrets/foo"]);
    assert_eq!(action_targets(&secret_resolve()), vec!["/etc/foo"]);
    // ResolveEnv injects into the env file (no own path) and Skip touch nothing.
    assert!(action_targets(&secret_resolve_env()).is_empty());
    assert!(action_targets(&secret_skip()).is_empty());
}

#[test]
fn action_targets_module_deploy_files_lists_every_file_others_empty() {
    let deploy = Action::Module(ModuleAction {
        module_name: "dotfiles".to_string(),
        kind: ModuleActionKind::DeployFiles {
            declared_total: 2,
            files: vec![
                cfgd_core::modules::ResolvedFile {
                    source: PathBuf::from("/m/.zshrc"),
                    target: PathBuf::from("/home/user/.zshrc"),
                    is_git_source: false,
                    strategy: None,
                    encryption: None,
                    permissions: None,
                    patch: None,
                },
                cfgd_core::modules::ResolvedFile {
                    source: PathBuf::from("/m/.vimrc"),
                    target: PathBuf::from("/home/user/.vimrc"),
                    is_git_source: false,
                    strategy: None,
                    encryption: None,
                    permissions: None,
                    patch: None,
                },
            ],
        },
        origin: None,
    });
    assert_eq!(
        action_targets(&deploy),
        vec!["/home/user/.zshrc", "/home/user/.vimrc"]
    );
    assert!(action_targets(&module_install()).is_empty());
    assert!(action_targets(&module_run_script()).is_empty());
    assert!(action_targets(&module_skip()).is_empty());
}

#[test]
fn action_targets_empty_for_pkg_system_script() {
    assert!(action_targets(&pkg_install("brew", vec!["rg"])).is_empty());
    assert!(action_targets(&system_set()).is_empty());
    assert!(action_targets(&script_run()).is_empty());
}

#[test]
fn action_type_str_system_variants() {
    assert_eq!(action_type_str(&system_set()), "set");
    assert_eq!(action_type_str(&system_skip()), "skip");
}

#[test]
fn action_type_str_script_and_module_variants() {
    assert_eq!(action_type_str(&script_run()), "run");
    assert_eq!(action_type_str(&module_install()), "install");
    assert_eq!(action_type_str(&module_deploy_files()), "deploy");
    assert_eq!(action_type_str(&module_run_script()), "run");
    assert_eq!(action_type_str(&module_skip()), "skip");
}

/// The three env acts are three wire types, and the live-session one does not
/// borrow the package index's verb.
///
/// `refresh` names a package-index refresh in the same vocabulary, so a
/// consumer filtering `type` could not tell "cfgd re-read brew's catalogue"
/// from "cfgd published 3 vars into your session". The write and inject words
/// come from the two verb consts the recorded ids are also read back through,
/// so a wire type and a recorded id cannot spell one act two ways.
#[test]
fn action_type_str_env_variants() {
    assert_eq!(
        action_type_str(&env_write()),
        cfgd_core::reconciler::ENV_VERB_WRITE
    );
    assert_eq!(
        action_type_str(&env_inject()),
        cfgd_core::reconciler::ENV_VERB_INJECT
    );
    let publish = Action::Env(EnvAction::RefreshLiveSession {
        vars: vec![("FOO".to_string(), "bar".to_string())],
    });
    assert_eq!(action_type_str(&publish), "publish");
    assert_ne!(
        action_type_str(&publish),
        action_type_str(&Action::Manager(ManagerAction::RefreshIndex {
            manager: "brew".to_string(),
        })),
        "the live session and a package index are two acts and two types"
    );
}

#[test]
fn action_path_file_create() {
    let path = action_path(&PhaseName::Files, &file_create("/home/user/.zshrc"));
    assert_eq!(path, "files:/home/user/.zshrc");
}

#[test]
fn action_path_package_install() {
    let path = action_path(&PhaseName::Packages, &pkg_install("brew", vec!["rg"]));
    assert_eq!(path, "packages.brew");
}

#[test]
fn action_path_system_set_value() {
    let path = action_path(&PhaseName::System, &system_set());
    assert_eq!(path, "system.sysctl.net.ipv4.ip_forward");
}

#[test]
fn action_path_system_skip() {
    let path = action_path(&PhaseName::System, &system_skip());
    assert_eq!(path, "system.sysctl");
}

#[test]
fn action_path_secret_resolve() {
    let path = action_path(&PhaseName::Secrets, &secret_resolve());
    assert_eq!(path, "secrets.1password.op://vault/item");
}

#[test]
fn action_path_secret_resolve_env() {
    let path = action_path(&PhaseName::Secrets, &secret_resolve_env());
    assert_eq!(path, "secrets.vault.secret/data/app:[TOKEN,KEY]");
}

#[test]
fn action_path_secret_skip() {
    let path = action_path(&PhaseName::Secrets, &secret_skip());
    assert_eq!(path, "secrets.bitwarden");
}

#[test]
fn action_path_script_run() {
    let path = action_path(&PhaseName::PreScripts, &script_run());
    assert_eq!(path, "pre-scripts:setup.sh");
}

#[test]
fn action_path_module() {
    let path = action_path(&PhaseName::Packages, &module_install());
    assert_eq!(
        path, "packages.module:dev-tools",
        "the owner gets its own segment so a module named `brew` cannot collide with the manager"
    );
}

#[test]
fn action_path_env_write() {
    let path = action_path(&PhaseName::Bootstrap, &env_write());
    assert_eq!(path, "bootstrap:/home/user/.cfgd.env");
}

#[test]
fn action_path_env_inject() {
    let path = action_path(&PhaseName::Bootstrap, &env_inject());
    assert_eq!(path, "bootstrap:/home/user/.zshrc");
}

/// `action_path` keys a Prerequisite node on its TOOL (`curl`), not its
/// installer (`brew`), agreeing with `reconciler::action_matches_phase_filter`'s
/// `--phase` matcher — the two independent matchers finding 3 brought back
/// into agreement.
#[test]
fn action_path_manager_prerequisite_keys_on_its_tool_not_its_installer() {
    let prereq = Action::Manager(ManagerAction::Prerequisite {
        tool: "curl".to_string(),
        package: "curl".to_string(),
        installer: "brew".to_string(),
        required_by: vec!["brew".to_string()],
        depends_on: vec![],
    });
    let path = action_path(&PhaseName::Bootstrap, &prereq);
    assert_eq!(
        path, "bootstrap.curl",
        "a prerequisite's path names the tool, not the installer that provisions it"
    );
}

/// The four `--phase`/`--skip` × `bootstrap.brew`/`bootstrap.curl`
/// combinations for a curl-via-brew prerequisite node: only the TOOL spelling
/// reaches it under either flag, and the installer spelling reaches brew's
/// own provision node instead.
#[test]
fn skip_and_only_patterns_reach_a_prerequisite_by_tool_not_installer() {
    let managers_owner = reconciler::Owner::cfgd(reconciler::MANAGERS_GROUP);
    let prereq = Action::Manager(ManagerAction::Prerequisite {
        tool: "curl".to_string(),
        package: "curl".to_string(),
        installer: "brew".to_string(),
        required_by: vec!["brew".to_string()],
        depends_on: vec![],
    });
    let prereq_path = action_path(&PhaseName::Bootstrap, &prereq);

    assert!(
        pattern_matches_action("bootstrap.curl", &managers_owner, &prereq_path),
        "`bootstrap.curl` (the tool) must reach the prerequisite node"
    );
    assert!(
        !pattern_matches_action("bootstrap.brew", &managers_owner, &prereq_path),
        "`bootstrap.brew` (the installer) must NOT reach the prerequisite node — \
         it names brew's own provision, a different plan node"
    );

    let brew_provision = Action::Manager(ManagerAction::Provision {
        manager: "brew".to_string(),
        via: "curl".to_string(),
        declared: None,
        floor: None,
        batched: vec![],
        depends_on: vec![],
    });
    let provision_path = action_path(&PhaseName::Bootstrap, &brew_provision);

    assert!(
        pattern_matches_action("bootstrap.brew", &managers_owner, &provision_path),
        "`bootstrap.brew` must still reach brew's own provision node"
    );
    assert!(
        !pattern_matches_action("bootstrap.curl", &managers_owner, &provision_path),
        "`bootstrap.curl` must not reach brew's provision node"
    );
}

#[test]
fn pattern_matches_exact() {
    assert!(pattern_matches("files:/etc/foo", "files:/etc/foo"));
}

#[test]
fn pattern_matches_prefix_dot_separator() {
    assert!(pattern_matches("packages", "packages.brew.ripgrep"));
    assert!(pattern_matches("packages.brew", "packages.brew.ripgrep"));
}

#[test]
fn pattern_matches_prefix_colon_separator() {
    assert!(pattern_matches("files", "files:/etc/foo"));
}

#[test]
fn pattern_matches_no_partial_word_match() {
    assert!(!pattern_matches("pack", "packages.brew.ripgrep"));
}

#[test]
fn pattern_matches_no_match_different_phase() {
    assert!(!pattern_matches("secrets", "packages.brew.ripgrep"));
}

#[test]
fn filter_plan_noop_when_empty_filters() {
    let mut plan = make_plan(vec![(
        PhaseName::Files,
        vec![file_create("/etc/foo"), file_update("/etc/bar")],
    )]);
    filter_plan(
        &mut plan,
        &[],
        &[],
        None,
        &Printer::for_test().0,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );
    assert_eq!(plan.phases[0].action_count(), 2);
}

#[test]
fn filter_plan_skip_removes_matching_file_actions() {
    let mut plan = make_plan(vec![
        (
            PhaseName::Files,
            vec![file_create("/etc/foo"), file_update("/etc/bar")],
        ),
        (
            PhaseName::Packages,
            vec![pkg_install("brew", vec!["rg", "fd"])],
        ),
    ]);
    filter_plan(
        &mut plan,
        &["files".to_string()],
        &[],
        None,
        &Printer::for_test().0,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );

    // Every action in the Files phase was skipped, so the phase itself must
    // not survive with zero actions.
    assert!(
        !plan.phases.iter().any(|p| p.name == PhaseName::Files),
        "the Files phase should be dropped entirely once emptied: {:?}",
        plan.phases
    );
    let pkg_phase = plan
        .phases
        .iter()
        .find(|p| p.name == PhaseName::Packages)
        .unwrap();
    assert_eq!(
        pkg_phase.action_count(),
        1,
        "package actions should be untouched"
    );
}

#[test]
fn filter_plan_honours_the_legacy_env_phase_pattern_and_says_it_is_on_the_way_out() {
    let mut plan = make_plan(vec![
        (PhaseName::Bootstrap, vec![env_write(), env_inject()]),
        (PhaseName::Packages, vec![pkg_install("brew", vec!["rg"])]),
    ]);
    let (printer, buf) = Printer::for_test();
    filter_plan(
        &mut plan,
        &["env".to_string()],
        &[],
        None,
        &printer,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );
    printer.flush();
    let out = cfgd_core::test_helpers::captured_text(&buf);

    assert!(
        !plan.phases.iter().any(|p| p.name == PhaseName::Bootstrap),
        "the pre-merge spelling must still select the phase it always selected: {:?}",
        plan.phases
    );
    assert!(
        plan.phases.iter().any(|p| p.name == PhaseName::Packages),
        "and nothing else: {:?}",
        plan.phases
    );
    assert!(
        out.contains("`--skip env` is deprecated") && out.contains("--skip bootstrap"),
        "the notice must name both the spelling and its replacement:\n{out}"
    );
}

#[test]
fn filter_plan_leaves_an_owner_token_opening_with_the_legacy_word_alone() {
    let mut plan = make_plan(vec![(PhaseName::Bootstrap, vec![env_write()])]);
    let (printer, buf) = Printer::for_test();
    filter_plan(
        &mut plan,
        &["cfgd:env".to_string()],
        &[],
        None,
        &printer,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );
    printer.flush();
    let out = cfgd_core::test_helpers::captured_text(&buf);

    assert!(
        plan.phases.is_empty(),
        "the owner token still selects the group it names: {:?}",
        plan.phases
    );
    assert!(
        !out.contains("deprecated"),
        "an owner token is not the phase segment and earns no notice:\n{out}"
    );
}

/// A batched provision — one apt command delivering npm and pipx — plus an
/// install for each, so `prune_to_surviving_consumers` keeps both members.
fn batched_provision_plan() -> cfgd_core::reconciler::Plan {
    make_plan(vec![
        (
            PhaseName::Bootstrap,
            vec![Action::Manager(ManagerAction::Provision {
                manager: "npm".to_string(),
                via: "apt".to_string(),
                declared: None,
                floor: None,
                batched: vec!["pipx".to_string()],
                depends_on: vec![],
            })],
        ),
        (
            PhaseName::Packages,
            vec![
                pkg_install("npm", vec!["prettier"]),
                pkg_install("pipx", vec!["ruff"]),
            ],
        ),
    ])
}

fn provision_lines(plan: &cfgd_core::reconciler::Plan) -> Vec<String> {
    plan.phases
        .iter()
        .flat_map(|phase| phase.actions())
        .filter(|a| matches!(a, Action::Manager(ManagerAction::Provision { .. })))
        .map(|a| cfgd_core::reconciler::format_plan_item(a, "→"))
        .collect()
}

#[test]
fn skipping_one_manager_of_a_batch_leaves_the_others_provisioned() {
    // The whole point of per-member filtering: a batch is a saved command, not
    // a package deal. `--skip bootstrap.npm` must not take pipx with it.
    let mut plan = batched_provision_plan();
    let (printer, _buf) = Printer::for_test();
    filter_plan(
        &mut plan,
        &["bootstrap.npm".to_string()],
        &[],
        None,
        &printer,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );
    assert_eq!(
        provision_lines(&plan),
        vec!["provision pipx via apt"],
        "only the manager the pattern named leaves the batch"
    );
}

#[test]
fn a_phase_selector_naming_one_batch_member_provisions_only_that_manager() {
    // `--phase` is resolved downstream as a predicate over whole actions, so a
    // batch it cannot split would provision npm as well. `filter_plan` is
    // where every selector the user supplied becomes part of the plan.
    let mut plan = batched_provision_plan();
    let (printer, _buf) = Printer::for_test();
    filter_plan(
        &mut plan,
        &[],
        &[],
        Some(&cfgd_core::reconciler::PhaseFilter::Selector(
            PhaseName::Bootstrap,
            "pipx".to_string(),
        )),
        &printer,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );
    assert_eq!(
        provision_lines(&plan),
        vec!["provision pipx via apt"],
        "the selector narrows the batch before the predicate ever sees it"
    );
}

/// The same batch, carrying the two facts that belong to its own manager: the
/// module's declared route to npm, and a floor a confirmation was given for.
fn routed_provision_plan() -> cfgd_core::reconciler::Plan {
    make_plan(vec![
        (
            PhaseName::Bootstrap,
            vec![Action::Manager(ManagerAction::Provision {
                manager: "npm".to_string(),
                via: "apt".to_string(),
                declared: Some(cfgd_core::reconciler::DeclaredProvision {
                    installer: "apt".to_string(),
                    package: "nodejs".to_string(),
                }),
                floor: Some("1.85".to_string()),
                batched: vec!["pipx".to_string()],
                depends_on: vec![],
            })],
        ),
        (
            PhaseName::Packages,
            vec![
                pkg_install("npm", vec!["prettier"]),
                pkg_install("pipx", vec!["ruff"]),
            ],
        ),
    ])
}

fn provision_nodes(plan: &cfgd_core::reconciler::Plan) -> Vec<&ManagerAction> {
    plan.phases
        .iter()
        .flat_map(|phase| phase.actions())
        .filter_map(|a| match a {
            Action::Manager(node @ ManagerAction::Provision { .. }) => Some(node),
            _ => None,
        })
        .collect()
}

/// `declared` and `floor` are the node MANAGER's own: the route the module
/// wrote to that tool, and the floor its confirmation asked for. A filter
/// keeping the manager keeps both, so `--only` cannot quietly turn a declared
/// route into a cascade or drop the check the confirmation earned; a filter
/// dropping it promotes a batched member, which neither fact describes.
#[test]
fn a_filtered_provision_keeps_the_facts_of_its_own_manager_and_lends_them_to_nobody() {
    let (printer, _buf) = Printer::for_test();
    let mut kept = routed_provision_plan();
    filter_plan(
        &mut kept,
        &["bootstrap.pipx".to_string()],
        &[],
        None,
        &printer,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );
    let nodes = provision_nodes(&kept);
    assert!(
        matches!(
            nodes.as_slice(),
            [ManagerAction::Provision { manager, declared, floor, .. }]
                if manager == "npm"
                    && declared.as_ref().is_some_and(|route| route.package == "nodejs")
                    && floor.as_deref() == Some("1.85")
        ),
        "the surviving manager keeps its route and its floor: {nodes:#?}"
    );

    let mut promoted = routed_provision_plan();
    filter_plan(
        &mut promoted,
        &["bootstrap.npm".to_string()],
        &[],
        None,
        &printer,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );
    let nodes = provision_nodes(&promoted);
    assert!(
        matches!(
            nodes.as_slice(),
            [ManagerAction::Provision { manager, declared, floor, .. }]
                if manager == "pipx" && declared.is_none() && floor.is_none()
        ),
        "the promoted member inherits neither: {nodes:#?}"
    );
}

/// The whole chain a floor has to survive: the confirmation is made while the
/// plan is written, and the check runs while it is applied, which for `cfgd
/// apply --plan` are two invocations with a file in between. Dropped on the
/// wire, the replay installs whatever the cascade hands it and settles green
/// over the question the recorded run asked.
#[test]
fn a_floor_survives_the_saved_plan_file_and_still_fails_a_short_delivery() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("cfgd.yaml");
    std::fs::write(
        &config,
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: work\n",
    )
    .unwrap();
    let state = StateStore::open_in_memory().unwrap();
    let plan = make_plan(vec![(
        PhaseName::Bootstrap,
        vec![Action::Manager(ManagerAction::Provision {
            manager: "cargo".to_string(),
            via: "rustup".to_string(),
            declared: None,
            floor: Some("1.85".to_string()),
            batched: vec![],
            depends_on: vec![],
        })],
    )]);

    // The producer's own gate and its own writer: a structured run, no filter,
    // no isolate, nothing withheld.
    let (printer, _buf) = Printer::for_test_doc_with_format(cfgd_core::output::OutputFormat::Json);
    let recorder = cfgd_core::ConfigInputRecorder::start();
    cfgd_core::record_config_input(&config);
    let withheld = reconciler::WithheldDecisions::default();
    use crate::cli::HermeticParse;
    let _home = cfgd_core::with_test_home_guard(tmp.path());
    let cli =
        crate::cli::Cli::try_parse_hermetic(["cfgd", "--config", config.to_str().unwrap(), "plan"])
            .unwrap();
    let saved = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        saved_plan_for(run, &plan, &state, false, &[], &withheld, recorder.finish())
    })
    .unwrap()
    .expect("an unfiltered structured run records its plan");
    let payload = build_plan_output(&plan, "apply", None, &[], &withheld, &[], Some(saved));
    let file = tmp.path().join("plan.json");
    std::fs::write(&file, serde_json::to_string(&payload).unwrap()).unwrap();

    let loaded =
        load_saved_plan(&file, &config, "work", Some(&state)).expect("the file reads back");
    let nodes = provision_nodes(&loaded.plan);
    assert!(
        matches!(
            nodes.as_slice(),
            [ManagerAction::Provision { floor, .. }] if floor.as_deref() == Some("1.85")
        ),
        "the floor came back off the wire: {nodes:#?}"
    );

    let mut registry = ProviderRegistry::new();
    registry.add_package_manager(Box::new(
        cfgd_core::test_helpers::MockPackageManager::new("cargo").reporting_version("1.80.0"),
    ));
    let result = reconciler::Reconciler::new(&registry, &state)
        .apply(
            &loaded.plan,
            &cfgd_core::test_helpers::make_empty_resolved(),
            tmp.path(),
            &cfgd_core::test_helpers::test_printer(),
            None,
            &[],
            reconciler::ReconcileContext::Apply,
            false,
            None,
            &cfgd_core::AbortFlag::new(),
        )
        .expect("the replay runs the file's own actions");
    let error = result.action_results[0].error.clone().unwrap_or_default();
    assert!(
        error.contains("below the declared minVersion 1.85"),
        "the replayed node checks what it found against the recorded floor: {error}"
    );
}

#[test]
fn a_batched_provision_names_every_manager_it_delivers_in_the_json_payload() {
    let out = manager_action_output(&Action::Manager(ManagerAction::Provision {
        manager: "npm".to_string(),
        via: "apt".to_string(),
        declared: None,
        floor: None,
        batched: vec!["pipx".to_string()],
        depends_on: vec![],
    }))
    .expect("a manager action carries a payload");
    assert_eq!(out.manager, "npm");
    assert_eq!(
        out.batched,
        vec!["pipx".to_string()],
        "a consumer reading `manager` alone would think one apt install \
         delivers only npm"
    );
}

#[test]
fn filter_plan_warns_when_a_skipped_provision_strands_the_installs_that_needed_it() {
    let mut plan = make_plan(vec![
        (
            PhaseName::Bootstrap,
            vec![Action::Manager(ManagerAction::Provision {
                manager: "brew".to_string(),
                via: "homebrew installer".to_string(),
                declared: None,
                floor: None,
                batched: vec![],
                depends_on: vec![],
            })],
        ),
        (PhaseName::Packages, vec![pkg_install("brew", vec!["rg"])]),
    ]);
    let (printer, buf) = Printer::for_test();
    filter_plan(
        &mut plan,
        &["bootstrap".to_string()],
        &[],
        None,
        &printer,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );
    printer.flush();
    let out = cfgd_core::test_helpers::captured_text(&buf);

    assert!(
        out.contains("`--skip bootstrap` removes 1 bootstrap")
            && out.contains("--skip packages.brew"),
        "dropping the node that would have installed brew must name the work it strands:\n{out}"
    );
}

#[test]
fn filter_plan_skip_bootstrap_session_removes_only_the_broadcast_and_strands_nothing() {
    // The dotted group-selector grammar (`bootstrap.session`) reaches the
    // cfgd:session owner group by name via `phase_qualified_group_owner_token`
    // — a colon-joined `Action::Env` path never matches this pattern literally,
    // so this pins the alias rather than the fallback literal match. The
    // Packages phase below is load-bearing, not incidental: with no package
    // action consuming brew anywhere in the plan, `prune_to_surviving_consumers`
    // would remove brew's `Provision` node as purposeless regardless of what
    // `--skip` pattern ran, which would make this test pass or fail on a
    // mechanism unrelated to the `.session` selector it actually exercises.
    let mut plan = make_plan(vec![
        (
            PhaseName::Bootstrap,
            vec![
                Action::Manager(ManagerAction::Provision {
                    manager: "brew".to_string(),
                    via: "homebrew installer".to_string(),
                    declared: None,
                    floor: None,
                    batched: vec![],
                    depends_on: vec![],
                }),
                env_write(),
                Action::Env(EnvAction::RefreshLiveSession { vars: Vec::new() }),
            ],
        ),
        (PhaseName::Packages, vec![pkg_install("brew", vec!["rg"])]),
    ]);
    let (printer, buf) = Printer::for_test();
    filter_plan(
        &mut plan,
        &["bootstrap.session".to_string()],
        &[],
        None,
        &printer,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );
    printer.flush();
    let out = cfgd_core::test_helpers::captured_text(&buf);

    let prereq_phase = plan
        .phases
        .iter()
        .find(|p| p.name == PhaseName::Bootstrap)
        .unwrap();
    let remaining: Vec<&Action> = prereq_phase.actions().collect();
    assert_eq!(
        remaining.len(),
        2,
        "only the session broadcast should have been removed: {remaining:?}"
    );
    assert!(
        !remaining
            .iter()
            .any(|a| matches!(a, Action::Env(EnvAction::RefreshLiveSession { .. }))),
        "the session broadcast must be gone: {remaining:?}"
    );
    assert!(
        !out.contains("removes") || !out.contains("bootstrap"),
        "skipping the broadcast half strands no package install, so no alert fires:\n{out}"
    );
}

#[test]
fn filter_plan_skip_bootstrap_shell_removes_only_the_injects_and_keeps_the_writes() {
    // `bootstrap.shell` reaches the cfgd:shell owner group the same way
    // `bootstrap.session` reaches cfgd:session — by group token, not by a
    // literal match on an `Action::Env` path. The two env halves sit in one
    // phase here so the pin can say which one the selector took: the rc-line
    // inject is cfgd:shell's, the env-file write stays cfgd:env's.
    let bootstrap_env = || {
        vec![
            Action::Manager(ManagerAction::Provision {
                manager: "brew".to_string(),
                via: "homebrew installer".to_string(),
                declared: None,
                floor: None,
                batched: vec![],
                depends_on: vec![],
            }),
            env_write(),
            env_inject(),
        ]
    };

    let mut plan = make_plan(vec![
        (PhaseName::Bootstrap, bootstrap_env()),
        (PhaseName::Packages, vec![pkg_install("brew", vec!["rg"])]),
    ]);
    let (printer, _buf) = Printer::for_test();
    filter_plan(
        &mut plan,
        &["bootstrap.shell".to_string()],
        &[],
        None,
        &printer,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );
    let skipped: Vec<&Action> = plan
        .phases
        .iter()
        .find(|p| p.name == PhaseName::Bootstrap)
        .unwrap()
        .actions()
        .collect();
    assert!(
        skipped
            .iter()
            .any(|a| matches!(a, Action::Env(EnvAction::WriteEnvFile { .. }))),
        "the env file write is cfgd:env's, not cfgd:shell's, and must survive: {skipped:?}"
    );
    assert!(
        !skipped
            .iter()
            .any(|a| matches!(a, Action::Env(EnvAction::InjectSourceLine { .. }))),
        "every rc-line inject must be gone: {skipped:?}"
    );

    let mut plan = make_plan(vec![
        (PhaseName::Bootstrap, bootstrap_env()),
        (PhaseName::Packages, vec![pkg_install("brew", vec!["rg"])]),
    ]);
    let (printer, _buf) = Printer::for_test();
    filter_plan(
        &mut plan,
        &[],
        &["bootstrap.shell".to_string()],
        None,
        &printer,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );
    let kept: Vec<&Action> = plan
        .phases
        .iter()
        .find(|p| p.name == PhaseName::Bootstrap)
        .map(|p| p.actions().collect())
        .unwrap_or_default();
    assert!(
        kept.iter()
            .any(|a| matches!(a, Action::Env(EnvAction::InjectSourceLine { .. }))),
        "`--only bootstrap.shell` keeps the injects: {kept:?}"
    );
    assert!(
        !kept
            .iter()
            .any(|a| matches!(a, Action::Env(EnvAction::WriteEnvFile { .. }))),
        "`--only bootstrap.shell` keeps nothing of cfgd:env's: {kept:?}"
    );
}

#[test]
fn filter_plan_skip_bootstrap_managers_strands_every_manager_it_removes() {
    // The group-selector grammar reaches the WHOLE cfgd:managers owner group —
    // every registered manager's node — not one manager at a time, and each
    // BOOTSTRAP (`Provision`) it takes down strands its own consumers. Both
    // managers here are `Provision` (not `RefreshIndex`) deliberately: only a
    // `Provision` node is a bootstrap the machine is telling the user it no
    // longer creates, so only `Provision` removals feed the alert's count —
    // a `RefreshIndex` removal means the manager was already present and
    // needs no warning that it will still be there.
    let mut plan = make_plan(vec![
        (
            PhaseName::Bootstrap,
            vec![
                Action::Manager(ManagerAction::Provision {
                    manager: "brew".to_string(),
                    via: "homebrew installer".to_string(),
                    declared: None,
                    floor: None,
                    batched: vec![],
                    depends_on: vec![],
                }),
                Action::Manager(ManagerAction::Provision {
                    manager: "npm".to_string(),
                    via: "node installer".to_string(),
                    declared: None,
                    floor: None,
                    batched: vec![],
                    depends_on: vec![],
                }),
            ],
        ),
        (
            PhaseName::Packages,
            vec![
                pkg_install("brew", vec!["rg"]),
                pkg_install("npm", vec!["typescript"]),
            ],
        ),
    ]);
    let (printer, buf) = Printer::for_test();
    filter_plan(
        &mut plan,
        &["bootstrap.managers".to_string()],
        &[],
        None,
        &printer,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );
    printer.flush();
    let out = cfgd_core::test_helpers::captured_text(&buf);

    assert!(
        !plan.phases.iter().any(|p| p.name == PhaseName::Bootstrap),
        "both manager nodes should be gone, emptying the phase: {:?}",
        plan.phases
    );
    assert!(
        out.contains("`--skip bootstrap.managers` removes 2 bootstraps")
            && out.contains("--skip packages.brew")
            && out.contains("--skip packages.npm"),
        "the alert must name both stranded managers:\n{out}"
    );
}

#[test]
fn filter_plan_skip_bootstrap_brew_leaves_other_managers_untouched() {
    // The literal manager-name selector already worked with zero new code,
    // because `action_path` for a Manager node was already dot-joined as
    // `<phase>.<manager>` and sub-managers are family-collapsed at plan time.
    // Pinned here as a regression guard for the dotted grammar's manager arm.
    let mut plan = make_plan(vec![
        (
            PhaseName::Bootstrap,
            vec![
                Action::Manager(ManagerAction::Provision {
                    manager: "brew".to_string(),
                    via: "homebrew installer".to_string(),
                    declared: None,
                    floor: None,
                    batched: vec![],
                    depends_on: vec![],
                }),
                Action::Manager(ManagerAction::RefreshIndex {
                    manager: "npm".to_string(),
                }),
            ],
        ),
        (
            PhaseName::Packages,
            vec![
                pkg_install("brew", vec!["rg"]),
                pkg_install("npm", vec!["typescript"]),
            ],
        ),
    ]);
    let (printer, buf) = Printer::for_test();
    filter_plan(
        &mut plan,
        &["bootstrap.brew".to_string()],
        &[],
        None,
        &printer,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );
    printer.flush();
    let out = cfgd_core::test_helpers::captured_text(&buf);

    let prereq_phase = plan
        .phases
        .iter()
        .find(|p| p.name == PhaseName::Bootstrap)
        .unwrap();
    let remaining: Vec<&Action> = prereq_phase.actions().collect();
    assert_eq!(
        remaining.len(),
        1,
        "only brew's node should be removed, npm's must survive: {remaining:?}"
    );
    assert!(
        matches!(
            remaining[0],
            Action::Manager(ManagerAction::RefreshIndex { manager }) if manager == "npm"
        ),
        "the surviving node must be npm's: {remaining:?}"
    );
    assert!(
        out.contains("`--skip bootstrap.brew` removes 1 bootstrap")
            && out.contains("--skip packages.brew")
            && !out.contains("--skip packages.npm"),
        "the alert must name only the manager the pattern actually removed:\n{out}"
    );
}

#[test]
fn filter_plan_skip_last_package_consumer_silently_prunes_its_now_purposeless_manager_node() {
    // Distinct from skipping the MANAGER: skipping the CONSUMERS that were
    // its last reason to run prunes the manager's Provision node too, via
    // `prune_to_surviving_consumers` — but silently, since a refresh with
    // zero surviving consumers is the machine's own bookkeeping, not a
    // stranding the user needs to be told about.
    let mut plan = make_plan(vec![
        (
            PhaseName::Bootstrap,
            vec![Action::Manager(ManagerAction::Provision {
                manager: "brew".to_string(),
                via: "homebrew installer".to_string(),
                declared: None,
                floor: None,
                batched: vec![],
                depends_on: vec![],
            })],
        ),
        (PhaseName::Packages, vec![pkg_install("brew", vec!["rg"])]),
    ]);
    let (printer, buf) = Printer::for_test();
    filter_plan(
        &mut plan,
        &["packages.brew.rg".to_string()],
        &[],
        None,
        &printer,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );
    printer.flush();
    let out = cfgd_core::test_helpers::captured_text(&buf);

    assert!(
        plan.phases.is_empty(),
        "the package was brew's last consumer, so its Provision node is now \
         purposeless and the plan should be empty: {:?}",
        plan.phases
    );
    assert!(
        !out.contains("removes") || !out.contains("bootstrap"),
        "a consumer-side skip prunes its manager silently, never through the \
         stranded-install alert:\n{out}"
    );
}

#[test]
fn filter_plan_only_keeps_matching_actions() {
    let mut plan = make_plan(vec![
        (
            PhaseName::Files,
            vec![file_create("/etc/foo"), file_update("/etc/bar")],
        ),
        (PhaseName::Packages, vec![pkg_install("brew", vec!["rg"])]),
    ]);
    filter_plan(
        &mut plan,
        &[],
        &["packages".to_string()],
        None,
        &Printer::for_test().0,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );

    // Every file action fell outside the --only scope, so the Files phase
    // itself must not survive with zero actions.
    assert!(
        !plan.phases.iter().any(|p| p.name == PhaseName::Files),
        "the Files phase should be dropped entirely once emptied: {:?}",
        plan.phases
    );
    let pkg_phase = plan
        .phases
        .iter()
        .find(|p| p.name == PhaseName::Packages)
        .unwrap();
    assert_eq!(
        pkg_phase.action_count(),
        1,
        "package actions inside --only scope should remain"
    );
}

#[test]
fn filter_plan_only_bootstrap_managers_keeps_every_manager_node() {
    // `--only bootstrap.managers` (the docs' own recovery command for a
    // stranded-install alert) drops every package install — none of them
    // matches the selector — which would leave zero surviving consumers for
    // either manager. Proves the fix for finding 1: `prune_to_surviving_consumers`
    // must NOT run when `only` is non-empty, or the very managers the user
    // asked to keep are deleted for having no consumers left.
    let mut plan = make_plan(vec![
        (
            PhaseName::Bootstrap,
            vec![
                Action::Manager(ManagerAction::Provision {
                    manager: "brew".to_string(),
                    via: "homebrew installer".to_string(),
                    declared: None,
                    floor: None,
                    batched: vec![],
                    depends_on: vec![],
                }),
                Action::Manager(ManagerAction::RefreshIndex {
                    manager: "npm".to_string(),
                }),
            ],
        ),
        (
            PhaseName::Packages,
            vec![
                pkg_install("brew", vec!["rg"]),
                pkg_install("npm", vec!["typescript"]),
            ],
        ),
    ]);
    filter_plan(
        &mut plan,
        &[],
        &["bootstrap.managers".to_string()],
        None,
        &Printer::for_test().0,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );

    let prereq_phase = plan
        .phases
        .iter()
        .find(|p| p.name == PhaseName::Bootstrap)
        .expect("both manager nodes must survive; the Bootstrap phase must not be dropped");
    assert_eq!(
        prereq_phase.action_count(),
        2,
        "both manager nodes must survive `--only bootstrap.managers` even \
         though every package consumer fell out of scope: {:?}",
        prereq_phase.actions().collect::<Vec<_>>()
    );
    assert!(
        !plan.phases.iter().any(|p| p.name == PhaseName::Packages),
        "no package matched the selector, so the Packages phase must be dropped: {:?}",
        plan.phases
    );
}

#[test]
fn filter_plan_only_cfgd_managers_keeps_every_manager_node() {
    // `--only cfgd:managers` is the OWNER-group spelling of the same
    // recovery command `bootstrap.managers` covers, but it reaches the
    // action through `pattern_matches_action`'s first rule (`owner.token()
    // == pattern`) rather than the phase-qualified group alias
    // (`phase_qualified_group_owner_token`) the dotted form uses — a
    // genuinely different code path. Proves finding 1's fix holds for BOTH
    // spellings: `prune_to_surviving_consumers` must not run when `only` is
    // non-empty, whichever grammar named the managers group.
    let mut plan = make_plan(vec![
        (
            PhaseName::Bootstrap,
            vec![
                Action::Manager(ManagerAction::Provision {
                    manager: "brew".to_string(),
                    via: "homebrew installer".to_string(),
                    declared: None,
                    floor: None,
                    batched: vec![],
                    depends_on: vec![],
                }),
                Action::Manager(ManagerAction::RefreshIndex {
                    manager: "npm".to_string(),
                }),
            ],
        ),
        (
            PhaseName::Packages,
            vec![
                pkg_install("brew", vec!["rg"]),
                pkg_install("npm", vec!["typescript"]),
            ],
        ),
    ]);
    filter_plan(
        &mut plan,
        &[],
        &["cfgd:managers".to_string()],
        None,
        &Printer::for_test().0,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );

    let prereq_phase = plan
        .phases
        .iter()
        .find(|p| p.name == PhaseName::Bootstrap)
        .expect("both manager nodes must survive; the Bootstrap phase must not be dropped");
    assert_eq!(
        prereq_phase.action_count(),
        2,
        "both manager nodes must survive `--only cfgd:managers` even \
         though every package consumer fell out of scope: {:?}",
        prereq_phase.actions().collect::<Vec<_>>()
    );
    assert!(
        !plan.phases.iter().any(|p| p.name == PhaseName::Packages),
        "no package matched the selector, so the Packages phase must be dropped: {:?}",
        plan.phases
    );
}

#[test]
fn filter_plan_skip_individual_packages() {
    let mut plan = make_plan(vec![(
        PhaseName::Packages,
        vec![pkg_install("brew", vec!["rg", "fd", "bat"])],
    )]);
    filter_plan(
        &mut plan,
        &["packages.brew.rg".to_string()],
        &[],
        None,
        &Printer::for_test().0,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );

    let phase = &plan.phases[0];
    assert_eq!(phase.action_count(), 1);
    if let Action::Package(PackageAction::Install { packages, .. }) =
        phase.actions().next().expect("one action")
    {
        assert!(
            !packages.contains(&"rg".to_string()),
            "rg should be skipped"
        );
        assert!(packages.contains(&"fd".to_string()), "fd should remain");
        assert!(packages.contains(&"bat".to_string()), "bat should remain");
    } else {
        panic!("expected Install action");
    }
}

#[test]
fn filter_plan_only_specific_packages() {
    let mut plan = make_plan(vec![(
        PhaseName::Packages,
        vec![pkg_install("brew", vec!["rg", "fd", "bat"])],
    )]);
    filter_plan(
        &mut plan,
        &[],
        &["packages.brew.rg".to_string()],
        None,
        &Printer::for_test().0,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );

    let phase = &plan.phases[0];
    assert_eq!(phase.action_count(), 1);
    if let Action::Package(PackageAction::Install { packages, .. }) =
        phase.actions().next().expect("one action")
    {
        assert_eq!(packages, &["rg"], "only rg should remain");
    } else {
        panic!("expected Install action");
    }
}

#[test]
fn filter_plan_skip_removes_entire_manager_with_all_packages_skipped() {
    let mut plan = make_plan(vec![(
        PhaseName::Packages,
        vec![
            pkg_install("brew", vec!["rg"]),
            pkg_install("cargo", vec!["bat"]),
        ],
    )]);
    filter_plan(
        &mut plan,
        &["packages.brew".to_string()],
        &[],
        None,
        &Printer::for_test().0,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );

    let phase = &plan.phases[0];
    assert_eq!(
        phase.action_count(),
        1,
        "brew install should be fully removed"
    );
    if let Action::Package(PackageAction::Install { manager, .. }) =
        phase.actions().next().expect("one action")
    {
        assert_eq!(manager, "cargo");
    } else {
        panic!("expected cargo Install action");
    }
}

#[test]
fn filter_plan_only_specific_manager_keeps_just_that_manager() {
    let mut plan = make_plan(vec![(
        PhaseName::Packages,
        vec![
            pkg_install("brew", vec!["ripgrep"]),
            pkg_install("cargo", vec!["bat"]),
        ],
    )]);
    filter_plan(
        &mut plan,
        &[],
        &["packages.brew".to_string()],
        None,
        &Printer::for_test().0,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );

    let phase = &plan.phases[0];
    assert_eq!(phase.action_count(), 1, "only brew install should remain");
    if let Action::Package(PackageAction::Install { manager, .. }) =
        phase.actions().next().expect("one action")
    {
        assert_eq!(manager, "brew");
    } else {
        panic!("expected brew Install action");
    }
}

#[test]
fn filter_plan_skip_uninstall_individual_packages() {
    let mut plan = make_plan(vec![(
        PhaseName::Packages,
        vec![pkg_uninstall("brew", vec!["old-tool", "keep-me"])],
    )]);
    filter_plan(
        &mut plan,
        &["packages.brew.old-tool".to_string()],
        &[],
        None,
        &Printer::for_test().0,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );

    if let Action::Package(PackageAction::Uninstall { packages, .. }) =
        plan.phases[0].actions().next().expect("one action")
    {
        assert_eq!(packages, &["keep-me".to_string()]);
    } else {
        panic!("expected Uninstall action");
    }
}

#[test]
fn strip_scripts_removes_pre_post_script_phases() {
    let mut plan = make_plan(vec![
        (PhaseName::PreScripts, vec![script_run()]),
        (PhaseName::Files, vec![file_create("/etc/foo")]),
        (PhaseName::PostScripts, vec![script_run()]),
    ]);
    strip_scripts_from_plan(&mut plan);

    assert!(
        plan.phases
            .iter()
            .all(|p| p.name != PhaseName::PreScripts && p.name != PhaseName::PostScripts),
        "pre/post-script phases must be removed"
    );
    assert_eq!(plan.phases.len(), 1, "only the Files phase should remain");
}

#[test]
fn strip_scripts_removes_module_run_script_actions() {
    // Module work is routed by kind, so a module's install, script and file
    // deploys sit in three different phases.
    let mut plan = make_plan_from_phases(vec![
        module_phase(PhaseName::Packages, vec![module_install()]),
        module_phase(PhaseName::PostScripts, vec![module_run_script()]),
        module_phase(PhaseName::Files, vec![module_deploy_files()]),
    ]);
    strip_scripts_from_plan(&mut plan);

    assert!(
        plan.phases.iter().all(|p| p.name != PhaseName::PostScripts),
        "the Post-Scripts phase held only a RunScript action, so it must be \
         dropped entirely, not left as an empty phase"
    );
    assert_eq!(
        plan.phases.len(),
        2,
        "only the Packages and Files phases should remain"
    );
    for phase in &plan.phases {
        assert!(
            phase.actions().all(|a| {
                !matches!(
                    a,
                    Action::Module(ModuleAction {
                        kind: ModuleActionKind::RunScript { .. },
                        ..
                    })
                )
            }),
            "no RunScript actions should remain"
        );
    }
}

// Without the trailing `plan.phases.retain(|p| !p.is_empty())` in
// `strip_scripts_from_plan`, a phase whose every action was a RunScript empties
// out but the `Phase` itself stays in `plan.phases`, so `plan.phases.is_empty()`
// is false and this assertion fails.
#[test]
fn strip_scripts_drops_a_phase_left_entirely_empty() {
    let mut plan = make_plan_from_phases(vec![module_phase(
        PhaseName::PostScripts,
        vec![module_run_script()],
    )]);
    strip_scripts_from_plan(&mut plan);

    assert!(
        plan.phases.is_empty(),
        "a phase whose only action was stripped must not survive empty: {:?}",
        plan.phases
    );
}

// The `filter_plan` side: a `--skip` pattern can exclude every action in one
// phase without touching the same module's work in another. Without the trailing
// `plan.phases.retain(|p| !p.is_empty())` in `filter_plan`, the phase's groups
// empty out but the `Phase` itself stays in `plan.phases`, so
// `plan.phases.is_empty()` is false and this assertion fails.
#[test]
fn filter_plan_drops_a_phase_left_entirely_empty() {
    let module_pkg_install = Action::Module(ModuleAction {
        module_name: "nvim".to_string(),
        kind: ModuleActionKind::InstallPackages { resolved: vec![] },
        origin: None,
    });
    let mut plan = make_plan_from_phases(vec![module_phase(
        PhaseName::Packages,
        vec![module_pkg_install],
    )]);
    filter_plan(
        &mut plan,
        &["modules.nvim".to_string()],
        &[],
        None,
        &Printer::for_test().0,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );

    assert!(
        plan.phases.is_empty(),
        "a phase whose only action was skipped must not survive empty: {:?}",
        plan.phases
    );
}

/// Every operand a list-bearing action holds reaches the `-o json` payload.
///
/// A cut that lived in the builder filling `PlanActionOutput.description`
/// once had `cfgd plan -o json` emit `apt install unzip, ripgrep, +9 more`,
/// nine package names reaching no field at all — `targets` is empty for both
/// package shapes. A CI gate diffing two plans could not see a package added
/// to an eleven-entry segment. The human row names every operand now, but the
/// payload is a separate string built by a separate walk, so every
/// list-bearing shape is serialized here and every name must be findable in
/// it.
#[test]
fn every_operand_a_plan_action_holds_reaches_the_json_payload() {
    let names: Vec<String> = (0..8).map(|i| format!("operand{i}")).collect();
    let name_refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let file = |target: &str| cfgd_core::modules::ResolvedFile {
        source: PathBuf::from("src"),
        target: PathBuf::from(format!("/home/u/{target}")),
        is_git_source: false,
        strategy: None,
        encryption: None,
        permissions: None,
        patch: None,
    };
    // One shape per list-bearing action kind; a new one is added here or the
    // walk below cannot vouch for it.
    let shapes: Vec<(&str, Action)> = vec![
        ("package install", pkg_install("brew", name_refs.clone())),
        (
            "package uninstall",
            pkg_uninstall("brew", name_refs.clone()),
        ),
        (
            "module install",
            module_batch(
                "m",
                names.iter().map(|n| resolved_package("apt", n)).collect(),
            ),
        ),
        (
            "module deploy",
            Action::Module(ModuleAction::local(
                "m".to_string(),
                ModuleActionKind::DeployFiles {
                    files: names.iter().map(|n| file(n)).collect(),
                    declared_total: names.len(),
                },
            )),
        ),
    ];
    for (shape, action) in shapes {
        let plan = one_phase_plan(vec![action]);
        let output = build_plan_output(&plan, "ctx", None, &[], &no_decisions(), &[], None);
        let json = serde_json::to_string(&output).unwrap();
        for name in &names {
            assert!(
                json.contains(name.as_str()),
                "{shape}: operand {name} reaches no field of the payload: {json}"
            );
        }
        assert!(
            !json.contains(" more"),
            "{shape}: the wire carries a display elision marker: {json}"
        );
    }
}

/// A tool this plan's own provision delivers is named ONCE on the wire.
///
/// The elision that keeps `brew install …, node, pipx` off the `Packages` row
/// is asserted at its producer in `cfgd-core`, over the same
/// `reconciler::format_plan_item` this builder fills
/// `PlanActionOutput.description` from. That is a producer-side proof of a
/// payload-side promise: a CI gate diffing two `cfgd plan -o json` runs reads
/// the payload, and nothing would fail if the builder stopped reading that
/// producer. So the real plan is built through the reconciler here and
/// serialized, and the delivered package must appear exactly once across every
/// `description` and `targets` the payload carries.
#[test]
fn a_tool_this_plan_provisions_is_named_once_in_the_json_payload() {
    let mut registry = ProviderRegistry::new();
    registry.add_package_manager(Box::new(cfgd_core::test_helpers::MockPackageManager::new(
        "alt",
    )));
    registry.add_package_manager(Box::new(cfgd_core::test_helpers::MockPackageManager::new(
        "sys",
    )));
    registry.add_package_manager(Box::new(
        cfgd_core::test_helpers::MockPackageManager::new("tool")
            .without_index()
            .unavailable()
            .bootstrappable_via("sys"),
    ));

    let mut module = cfgd_core::test_helpers::make_resolved_module("tools");
    module.packages = vec![
        resolved_package_declared("alt", "tool", "tool-alias"),
        resolved_package("tool", "widget"),
    ];

    let state = cfgd_core::test_helpers::test_state();
    let reconciler = reconciler::Reconciler::new(&registry, &state);
    let plan = reconciler
        .plan(
            &cfgd_core::test_helpers::make_empty_resolved(),
            Vec::new(),
            Vec::new(),
            vec![module],
            reconciler::ReconcileContext::Apply,
        )
        .expect("plan");

    let output = build_plan_output(&plan, "ctx", None, &[], &no_decisions(), &[], None);
    let json = serde_json::to_string(&output).expect("serialize");
    assert_eq!(
        json.matches("tool-alias").count(),
        1,
        "the package the provision delivers is named once on the wire: {json}"
    );
    assert!(
        json.contains("provision tool via alt (tool-alias)"),
        "and the one naming is the provision the module's route settled: {json}"
    );
    assert!(
        json.contains("widget"),
        "an entry no provision delivers still reaches the payload: {json}"
    );
}

#[test]
fn build_plan_output_counts_actions_and_sets_context() {
    let plan = make_plan(vec![
        (
            PhaseName::Files,
            vec![file_create("/etc/foo"), file_update("/etc/bar")],
        ),
        (PhaseName::Packages, vec![pkg_install("brew", vec!["rg"])]),
    ]);
    let output = build_plan_output(&plan, "my-machine", None, &[], &no_decisions(), &[], None);

    assert_eq!(output.context, "my-machine");
    assert_eq!(output.total_actions, 3);
    assert_eq!(output.phases.len(), 2);
    let files_phase = output.phases.iter().find(|p| p.phase == "Files").unwrap();
    let files_actions = phase_actions(files_phase);
    assert_eq!(files_actions.len(), 2);
    assert!(
        files_actions.iter().any(|a| a.action_type == "create"),
        "expected create action type"
    );
    assert!(
        files_actions.iter().any(|a| a.action_type == "update"),
        "expected update action type"
    );
}

/// Every action a phase holds, flattened across its owner groups — for the
/// assertions that are about the action set rather than about the grouping.
fn phase_actions(phase: &PlanPhaseOutput) -> Vec<&PlanActionOutput> {
    phase.groups.iter().flat_map(|g| g.actions()).collect()
}

/// [`phase_actions`] on the serialized wire form.
fn json_phase_actions(json: &serde_json::Value, phase: usize) -> Vec<&serde_json::Value> {
    json["phases"][phase]["groups"]
        .as_array()
        .expect("groups is an array")
        .iter()
        .flat_map(|g| g["actions"].as_array().expect("actions is an array"))
        .collect()
}

#[test]
fn build_plan_output_phase_filter_excludes_other_phases() {
    let plan = make_plan(vec![
        (PhaseName::Files, vec![file_create("/etc/foo")]),
        (PhaseName::Packages, vec![pkg_install("brew", vec!["rg"])]),
    ]);
    let output = build_plan_output(
        &plan,
        "ctx",
        Some(&PhaseFilter::Phase(PhaseName::Files)),
        &[],
        &no_decisions(),
        &[],
        None,
    );

    assert_eq!(output.phases.len(), 1);
    assert_eq!(output.phases[0].phase, "Files");
    assert_eq!(output.total_actions, 1);
}

#[test]
fn build_plan_output_names_the_kind_phase_and_carries_the_module_as_an_owner() {
    let plan = make_plan_from_phases(vec![module_phase(
        PhaseName::PostScripts,
        vec![module_run_script()],
    )]);
    let output = build_plan_output(&plan, "ctx", None, &[], &no_decisions(), &[], None);

    assert_eq!(output.phases.len(), 1);
    assert_eq!(output.phases[0].phase, "Post-Scripts");

    let json = serde_json::to_value(&output).unwrap();
    let phase = &json["phases"][0];
    assert!(
        phase.get("module").is_none() && phase.get("section").is_none(),
        "a phase is no longer scoped to one module: {phase}"
    );
    // The module identity the removed `module` key used to carry now rides on
    // the group that owns the action, where it also names the action's owner.
    assert_eq!(
        phase["groups"][0]["owner"],
        serde_json::json!({"kind": "module", "name": "dev-tools"}),
        "the module owns its group: {phase}"
    );
    assert_eq!(
        phase["groups"][0]["token"],
        serde_json::json!("module:dev-tools")
    );
}

#[test]
fn build_plan_output_orders_groups_profile_first() {
    // The payload's group order IS `Owner::sort_key`'s, so a consumer that
    // renders the payload reproduces the tree's ordering. The actions are
    // handed to the phase module-first to prove the order is the comparator's
    // rather than insertion order's.
    let plan = make_plan_from_phases(vec![Phase::from_actions(
        PhaseName::Packages,
        &Owner::profile("work"),
        vec![
            module_install(),
            Action::Manager(ManagerAction::Provision {
                manager: "brew".to_string(),
                via: "homebrew installer".to_string(),
                declared: None,
                floor: None,
                batched: vec![],
                depends_on: vec![],
            }),
            pkg_install("apt", vec!["sl"]),
        ],
    )]);
    let output = build_plan_output(&plan, "ctx", None, &[], &no_decisions(), &[], None);

    assert_eq!(
        output.phases[0]
            .groups
            .iter()
            .map(|g| g.token())
            .collect::<Vec<_>>(),
        vec!["profile:work", "cfgd:managers", "module:dev-tools"],
    );
    for group in &output.phases[0].groups {
        assert_eq!(
            group.token(),
            group.owner().token(),
            "token must be the group owner's own rendering"
        );
    }
}

#[test]
fn no_bootstrap_means_no_managers_group_in_the_payload() {
    // The `cfgd:managers` group exists only where a bootstrap does: a plan of
    // ordinary installs leaves the payload with the profile's group alone, so
    // a consumer never sees an empty manager group to special-case.
    let plan = make_plan(vec![(
        PhaseName::Packages,
        vec![pkg_install("apt", vec!["sl"])],
    )]);
    let output = build_plan_output(&plan, "ctx", None, &[], &no_decisions(), &[], None);

    assert_eq!(
        output.phases[0]
            .groups
            .iter()
            .map(|g| g.token())
            .collect::<Vec<_>>(),
        vec!["profile:test"],
    );
    let json = serde_json::to_value(&output).unwrap();
    assert!(
        !json.to_string().contains("cfgd:managers"),
        "no bootstrap planned, so no managers group anywhere in the payload: {json}"
    );
}

#[test]
fn build_plan_output_manager_action_carries_the_structured_manager_payload() {
    // `phases[]` gains a `managers` phase object with one group,
    // `cfgd:managers`, whose actions carry `{manager, state, via, requires}`.
    let plan = make_plan(vec![(
        PhaseName::Bootstrap,
        vec![
            Action::Manager(ManagerAction::RefreshIndex {
                manager: "brew".to_string(),
            }),
            Action::Manager(ManagerAction::Provision {
                manager: "pipx".to_string(),
                via: "pip install pipx".to_string(),
                declared: None,
                floor: None,
                batched: vec![],
                depends_on: vec!["manager:prereq:curl".to_string()],
            }),
            Action::Manager(ManagerAction::Refuse {
                manager: "snap".to_string(),
                reason: "no available system manager".to_string(),
            }),
        ],
    )]);
    let output = build_plan_output(&plan, "ctx", None, &[], &no_decisions(), &[], None);
    let json = serde_json::to_value(&output).unwrap();
    let groups = json["phases"][0]["groups"].as_array().expect("groups");
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["token"], serde_json::json!("cfgd:managers"));
    let actions = groups[0]["actions"].as_array().expect("actions");
    assert_eq!(actions.len(), 3);

    let refresh = &actions[0];
    assert_eq!(refresh["manager"]["manager"], serde_json::json!("brew"));
    assert_eq!(refresh["manager"]["state"], serde_json::json!("present"));
    assert!(
        refresh["manager"].get("via").is_none(),
        "refresh carries no via: {refresh}"
    );
    assert!(
        refresh["manager"].get("requires").is_none(),
        "refresh depends on nothing, so requires is omitted: {refresh}"
    );

    let provision = &actions[1];
    assert_eq!(provision["manager"]["manager"], serde_json::json!("pipx"));
    assert_eq!(
        provision["manager"]["state"],
        serde_json::json!("provisioned")
    );
    assert_eq!(
        provision["manager"]["via"],
        serde_json::json!("pip install pipx")
    );
    assert_eq!(
        provision["manager"]["requires"],
        serde_json::json!(["manager:prereq:curl"]),
        "requires resolves against a sibling row's description one-to-one"
    );

    let refuse = &actions[2];
    assert_eq!(refuse["manager"]["manager"], serde_json::json!("snap"));
    assert_eq!(refuse["manager"]["state"], serde_json::json!("refused"));
    assert_eq!(
        refuse["manager"]["reason"],
        serde_json::json!("no available system manager")
    );

    // A non-manager row never carries the key at all.
    let other = build_plan_output(
        &make_plan(vec![(PhaseName::Files, vec![file_create("/etc/foo")])]),
        "ctx",
        None,
        &[],
        &no_decisions(),
        &[],
        None,
    );
    let other_json = serde_json::to_value(&other).unwrap();
    assert!(
        other_json["phases"][0]["groups"][0]["actions"][0]
            .get("manager")
            .is_none(),
        "a file action must not carry the manager key: {other_json}"
    );
}

#[test]
fn build_plan_output_non_module_phase_omits_module_and_section_keys() {
    let plan = make_plan(vec![(PhaseName::Files, vec![file_create("/etc/foo")])]);
    let output = build_plan_output(&plan, "ctx", None, &[], &no_decisions(), &[], None);

    // `skip_serializing_if` back-compat guarantee: a non-module phase's wire
    // form carries no `module`/`section` keys at all, not `null` values.
    let json = serde_json::to_value(&output).unwrap();
    let phase = &json["phases"][0];
    assert!(
        phase.get("module").is_none(),
        "non-module phase must omit the module key entirely: {phase}"
    );
    assert!(
        phase.get("section").is_none(),
        "non-module phase must omit the section key entirely: {phase}"
    );
}

fn module_install_from_source(source: &str) -> Action {
    Action::Module(ModuleAction::with_origin(
        "dev-tools",
        ModuleActionKind::InstallPackages { resolved: vec![] },
        Some(source.to_string()),
    ))
}

#[test]
fn build_plan_output_carries_source_module_origin() {
    // A source-delivered module exposes its origin in the structured payload;
    // a co-planned local module omits origin (serde skips None on the wire).
    let plan = make_plan(vec![(
        PhaseName::Modules,
        vec![module_install_from_source("acme"), module_install()],
    )]);
    let output = build_plan_output(&plan, "ctx", None, &[], &no_decisions(), &[], None);

    let actions = phase_actions(&output.phases[0]);
    let sourced = actions
        .iter()
        .find(|a| a.description.contains(" <- acme"))
        .expect("source-delivered module action present");
    assert_eq!(sourced.origin.as_deref(), Some("acme"));

    let local = actions
        .iter()
        .find(|a| !a.description.contains(" <- "))
        .expect("local module action present");
    assert_eq!(local.origin, None, "local module must omit origin");

    // The wire form omits origin for the local action and includes it for
    // the source-delivered one (serde camelCase + skip_serializing_if=None).
    let json = serde_json::to_value(&output).unwrap();
    let acts = json_phase_actions(&json, 0);
    assert!(
        acts.iter()
            .any(|a| a["origin"] == serde_json::json!("acme")),
        "expected origin: \"acme\" in json: {json}"
    );
    assert!(
        acts.iter().any(|a| a.get("origin").is_none()),
        "expected a local action with no origin key in json: {json}"
    );
}

#[test]
fn build_plan_output_local_only_omits_all_origins() {
    // Regression: a plan of only local modules emits no origin keys at all.
    let plan = make_plan(vec![(
        PhaseName::Modules,
        vec![module_install(), module_deploy_files()],
    )]);
    let output = build_plan_output(&plan, "ctx", None, &[], &no_decisions(), &[], None);
    for phase in &output.phases {
        for action in phase_actions(phase) {
            assert_eq!(action.origin, None, "local plan must carry no origin");
            assert!(
                !action.description.contains(" <- "),
                "local plan must carry no provenance suffix"
            );
        }
    }
    let json = serde_json::to_value(&output).unwrap();
    let acts = json_phase_actions(&json, 0);
    assert!(
        acts.iter().all(|a| a.get("origin").is_none()),
        "no origin key expected in local-only json: {json}"
    );
}

#[test]
fn build_plan_output_empty_plan_has_zero_actions() {
    let plan = make_plan(vec![]);
    let output = build_plan_output(&plan, "ctx", None, &[], &no_decisions(), &[], None);

    assert_eq!(output.total_actions, 0);
    assert!(output.phases.is_empty());
}

/// A `-o json` plan payload is the SAME BYTES whatever theme rendered it:
/// `build_plan_output` carries no `arrow` parameter, so a themed printer has
/// no seam to reach the wire through. Proven through the real
/// `display_plan_preview` path `cmd_plan` itself calls (header included), not
/// the isolated builder alone, over a fixture whose action's description does
/// carry an arrow (`system_set`'s `0 → 1`).
#[test]
fn the_plan_json_payload_is_the_same_bytes_under_a_preset_that_overrides_the_arrow() {
    let plan = make_plan(vec![(PhaseName::System, vec![system_set()])]);
    let scope = ScopeReport::capture(&plan, false);
    let decisions = no_decisions();
    let render = |theme: cfgd_core::output::Theme| {
        let (printer, buf) = Printer::for_test_with_theme_and_format(
            theme,
            cfgd_core::output::OutputFormat::Json,
            false,
        );
        let ctx = reconciler::RunContext {
            title: reconciler::RunTitle::Plan,
            config_path: None,
            profile: None,
            profile_reason: None,
            sources: &[],
            modules: &[],
            profile_inherits: &[],
            trigger: None,
            subject: None,
            unit_source: None,
        };
        let run = reconciler::ApplyRun::new(ctx, &plan);
        let args = PlanPreviewArgs {
            context: "ctx",
            preview: crate::cli::PreviewScope::unscoped(),
            phase_filter: None,
            dry_run_fm: None,
            scope: &scope,
            pending_backups: &[],
            withheld: &decisions,
            saved_plan: None,
        };
        display_plan_preview(&run, &plan, &printer, args);
        drop(printer);
        cfgd_core::test_helpers::captured_text(&buf)
    };

    let default_json = render(cfgd_core::output::Theme::default());
    let minimal_json =
        render(cfgd_core::output::Theme::preset("minimal").expect("minimal is a preset"));

    assert!(
        default_json.contains('→'),
        "fixture must exercise the arrow-bearing description field: {default_json}"
    );
    assert_eq!(
        default_json, minimal_json,
        "a -o json plan payload must be byte-identical whatever theme rendered it"
    );
}

/// `applies.plan_hash` is a digest of the ACTIONS, so recording the graph in the
/// payload envelope cannot move it: a plan read back out of `savedPlan.plan`
/// hashes to what the same plan hashed before it was written. A replay that
/// hashed differently would record an apply nothing can be matched against.
///
/// The hash equality alone covers the ENVELOPE and nothing else. Both operands
/// run through the same serde impl, so a symmetric change — a rename, a
/// `skip_serializing`, a new field — moves both and the digests still agree.
/// What guards field coverage is
/// `every_optional_field_of_the_plan_format_deserializes_from_its_absence` and
/// the `// plan-skip-ok:` marker rule it reads. The `Debug` equality below is
/// the asymmetric half available here: `Debug` does not go through serde, so a
/// field dropped from the wire reads back as its default and fails there while
/// the digests still match.
///
/// That equality holds over THIS fixture's plan, which reaches no hatched
/// field: a `// plan-skip-ok:` skip is a blessed shape, so one added to a type
/// this fixture carries is a reason to move the fixture off that type. The
/// failure then says nothing about the plan format.
#[test]
fn a_saved_plan_hashes_to_what_it_hashed_before_the_payload_carried_it() {
    let plan = make_plan(vec![(PhaseName::System, vec![system_set()])]);
    let before = plan.to_hash_string().expect("the fixture plan hashes");
    let saved = SavedPlan {
        plan: serde_json::to_value(&plan).expect("a plan serializes"),
        config_inputs: cfgd_core::ConfigInputs::default(),
        serial: 7,
        store_id: "00000000-0000-4000-8000-000000000000".to_string(),
        profile: "work".to_string(),
    };
    let output = build_plan_output(&plan, "ctx", None, &[], &no_decisions(), &[], Some(saved));
    let json = serde_json::to_value(&output).expect("the payload serializes");
    assert_eq!(json["savedPlan"]["serial"], serde_json::json!(7));
    let replayed: Plan = serde_json::from_value(json["savedPlan"]["plan"].clone())
        .expect("the recorded plan reads back as the reconciler's own plan");
    assert_eq!(
        replayed.to_hash_string().expect("the replayed plan hashes"),
        before,
        "the payload envelope adds nothing the plan hash is taken over"
    );
    assert_eq!(
        format!("{replayed:?}"),
        format!("{plan:?}"),
        "this fixture's plan carries no `plan-skip-ok` field, so every field of \
         it survives the round trip"
    );
}

/// A payload with no approval contract omits the key outright, so every
/// existing consumer reads the same bytes it always did.
#[test]
fn a_plan_output_with_no_saved_plan_omits_the_key() {
    let plan = make_plan(vec![(PhaseName::System, vec![system_set()])]);
    let output = build_plan_output(&plan, "ctx", None, &[], &no_decisions(), &[], None);
    let json = serde_json::to_value(&output).expect("the payload serializes");
    assert!(
        json.get("savedPlan").is_none(),
        "an unrecorded contract is absent (no null key): {json}"
    );
}

// `build_plan_output`'s `PlanActionOutput.description` is the
// `-o json` plan payload — it must preserve a multi-line inline script's
// run_str body byte-identical, never condensed. Condensing belongs solely to
// the human render site (`ApplyRun::preview`).
#[test]
fn build_plan_output_script_action_json_preserves_raw_multiline_body() {
    let raw_body = "echo line-one\necho line-two\necho line-three";
    let action = Action::Script(ScriptAction::Run {
        entry: ScriptEntry::Simple(raw_body.to_string()),
        phase: ScriptPhase::PreApply,
        origin: "test".to_string(),
    });
    let plan = make_plan(vec![(PhaseName::PreScripts, vec![action])]);
    let output = build_plan_output(&plan, "ctx", None, &[], &no_decisions(), &[], None);

    let desc = &output.phases[0].groups[0].actions()[0].description;
    assert!(
        desc.contains(raw_body),
        "PlanActionOutput.description must preserve the raw multi-line body byte-identical, got: {desc}"
    );
}

// Mirrors the phase-script case above but for a MODULE script:
// `format_module_action_body`'s `ModuleActionKind::RunScript` arm used to
// condense the body inline, truncating it in the `-o json` plan payload too
// (it shares the same `format_plan_items` -> `build_plan_output` zip).
#[test]
fn build_plan_output_module_script_action_json_preserves_raw_multiline_body() {
    let raw_body = "echo module-line-one\necho module-line-two\necho module-line-three";
    let action = Action::Module(ModuleAction {
        module_name: "dev-tools".to_string(),
        kind: ModuleActionKind::RunScript {
            script: ScriptEntry::Simple(raw_body.to_string()),
            phase: ScriptPhase::PostApply,
        },
        origin: None,
    });
    let plan = make_plan(vec![(PhaseName::Modules, vec![action])]);
    let output = build_plan_output(&plan, "ctx", None, &[], &no_decisions(), &[], None);

    let desc = &output.phases[0].groups[0].actions()[0].description;
    assert!(
        desc.contains(raw_body),
        "PlanActionOutput.description must preserve a MODULE script's raw multi-line body byte-identical, got: {desc}"
    );
}

#[test]
fn render_plan_tree_populated_plan_shows_phase_header() {
    let plan = make_plan(vec![(
        PhaseName::Files,
        vec![file_create("/etc/foo"), file_update("/etc/bar")],
    )]);
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    reconciler::render_plan_tree(&plan, None, &printer);

    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        out.contains("Files"),
        "expected phase header in output, got: {out}"
    );
}

// `render_plan_tree` must condense a multi-line inline
// script's `format_plan_items` line before handing it to `bullet()` — the
// raw string returned by `format_plan_items` embeds `\n`, which would trip
// `Renderer::write_line`'s no-embedded-newline assert.
#[test]
fn render_plan_tree_condenses_multiline_script_bullet() {
    let raw_body = "echo line-one\necho line-two\necho line-three";
    let action = Action::Script(ScriptAction::Run {
        entry: ScriptEntry::Simple(raw_body.to_string()),
        phase: ScriptPhase::PreApply,
        origin: "test".to_string(),
    });
    let plan = make_plan(vec![(PhaseName::PreScripts, vec![action])]);
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    reconciler::render_plan_tree(&plan, None, &printer);

    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        !out.contains("line-three"),
        "human bullet must condense away subsequent lines, got: {out}"
    );
    assert!(
        out.contains("line-one"),
        "condensed bullet should reference the first line, got: {out}"
    );
}

#[test]
fn render_plan_tree_unknown_system_key_renders_warn() {
    // A typo'd system key (no configurator registered) must surface as a
    // real warning (⚠) at plan time, not a neutral bullet.
    let unknown = Action::System(SystemAction::Skip {
        configurator: "gti".to_string(),
        reason: "no configurator registered for 'gti'".to_string(),
        origin: "local".to_string(),
        module: None,
        unknown: true,
    });
    let plan = make_plan(vec![(PhaseName::System, vec![unknown])]);
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    reconciler::render_plan_tree(&plan, None, &printer);

    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        out.contains('\u{26A0}'),
        "unknown system key must warn (⚠) at plan time, got: {out}"
    );
    assert!(
        out.contains("unknown system key 'gti'"),
        "warning must name the typo'd key, got: {out}"
    );
}

#[test]
fn render_plan_tree_unavailable_system_key_renders_neutral() {
    // A registered-but-unavailable configurator is expected; the plan
    // preview must render it neutrally, never as a warning.
    let plan = make_plan(vec![(PhaseName::System, vec![system_skip()])]);
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    reconciler::render_plan_tree(&plan, None, &printer);

    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        !out.contains('\u{26A0}'),
        "expected platform skip must not warn (⚠), got: {out}"
    );
    assert!(
        out.contains("skip sysctl"),
        "neutral skip should still show the skip line, got: {out}"
    );
}

#[test]
fn is_unmanaged_file_missing_path_returns_false() {
    let state = StateStore::open_in_memory().unwrap();
    let config_dir = PathBuf::from("/config");
    let module_cache = PathBuf::from("/module-cache");
    let result = is_unmanaged_file(
        &PathBuf::from("/nonexistent/path/that/does/not/exist/abc123"),
        &config_dir,
        &module_cache,
        &state,
    );
    assert!(!result, "missing file should not be considered unmanaged");
}

#[test]
fn is_unmanaged_file_managed_path_returns_false() {
    let tmp = tempfile::tempdir().unwrap();
    let file_path = tmp.path().join("foo");
    std::fs::write(&file_path, "content").unwrap();

    let state = StateStore::open_in_memory().unwrap();
    // The production id is minted posix-folded (`reconciler::format`), and
    // `is_unmanaged_file` folds its lookup to match — a `display()` id would
    // never be found on Windows.
    state
        .upsert_managed_resource(
            "file",
            &cfgd_core::to_posix_string(&file_path),
            "file",
            None,
            "test",
            None,
            None,
        )
        .unwrap();

    let config_dir = PathBuf::from("/config");
    let module_cache = PathBuf::from("/module-cache");
    let result = is_unmanaged_file(&file_path, &config_dir, &module_cache, &state);
    assert!(
        !result,
        "state-tracked file should not be considered unmanaged"
    );
}

/// The Backup policy RESERVES the target rather than copying it: the sidecar
/// is written by the file action itself, inside the Files phase, so the disk
/// is untouched while the plan is still being decided.
#[test]
fn apply_conflict_policy_backup_reserves_the_target_without_touching_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("target.txt");
    std::fs::write(&file, "content").unwrap();

    let mut action = file_create(file.to_str().unwrap());
    let mut backups = std::collections::HashSet::new();
    apply_conflict_policy(ResolvedConflict::Backup, &file, &mut action, &mut backups).unwrap();

    assert!(
        backups.contains(&file),
        "Backup policy must reserve the target for the apply-time copy"
    );
    assert!(
        !tmp.path().join("target.txt.cfgd-backup").exists(),
        "planning must not write the sidecar"
    );
    assert!(file.exists(), "the target must survive planning");
}

#[test]
fn apply_conflict_policy_skip_converts_action_to_skip() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("target.txt");
    std::fs::write(&file, "content").unwrap();

    let mut action = file_create(file.to_str().unwrap());
    let mut backups = std::collections::HashSet::new();
    apply_conflict_policy(ResolvedConflict::Skip, &file, &mut action, &mut backups).unwrap();

    assert!(
        matches!(action, Action::File(FileAction::Skip { .. })),
        "action should be converted to Skip after Skip policy"
    );
    assert!(
        !tmp.path().join("target.txt.cfgd-backup").exists(),
        "Skip writes no sidecar"
    );
    assert!(backups.is_empty(), "Skip writes no sidecar");
}

#[test]
fn apply_conflict_policy_overwrite_leaves_action_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("target.txt");
    std::fs::write(&file, "content").unwrap();

    let mut action = file_create(file.to_str().unwrap());
    let mut backups = std::collections::HashSet::new();
    apply_conflict_policy(
        ResolvedConflict::Overwrite,
        &file,
        &mut action,
        &mut backups,
    )
    .unwrap();

    assert!(
        matches!(action, Action::File(FileAction::Create { .. })),
        "action should remain Create after Overwrite policy"
    );
    assert!(
        !tmp.path().join("target.txt.cfgd-backup").exists(),
        "Overwrite keeps no copy"
    );
    assert!(backups.is_empty(), "Overwrite keeps no copy");
}

#[test]
fn apply_conflict_policy_fail_aborts_and_touches_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("target.txt");
    std::fs::write(&file, "content").unwrap();

    let mut action = file_create(file.to_str().unwrap());
    let mut backups = std::collections::HashSet::new();
    let err = apply_conflict_policy(ResolvedConflict::Fail, &file, &mut action, &mut backups)
        .unwrap_err();

    assert!(
        err.to_string().contains("--on-conflict fail"),
        "the abort names the policy that caused it, got: {err}"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "content");
    assert!(!tmp.path().join("target.txt.cfgd-backup").exists());
}

#[test]
fn yes_resolves_ask_to_backup_and_leaves_an_explicit_policy_alone() {
    assert_eq!(
        resolve_conflict_policy(OnConflict::Ask, true),
        Some(ResolvedConflict::Backup),
        "--yes must mean 'do not stop to ask', never 'discard my file'"
    );
    assert_eq!(
        resolve_conflict_policy(OnConflict::Ask, false),
        None,
        "without --yes the question is still asked, per target"
    );
    for (policy, resolved) in [
        (OnConflict::Backup, ResolvedConflict::Backup),
        (OnConflict::Overwrite, ResolvedConflict::Overwrite),
        (OnConflict::Skip, ResolvedConflict::Skip),
        (OnConflict::Fail, ResolvedConflict::Fail),
    ] {
        assert_eq!(
            resolve_conflict_policy(policy, true),
            Some(resolved),
            "an explicit policy passes through --yes untouched"
        );
    }
}

#[test]
fn every_prompt_option_maps_to_a_settled_policy() {
    let options = conflict_prompt_options();
    assert_eq!(
        options.len(),
        PROMPT_POLICIES.len(),
        "an option with no policy beside it selects the fallback silently"
    );
    // The interactive vocabulary is the flag's vocabulary: no outcome may be
    // reachable only by re-running with `--on-conflict`.
    for policy in [
        ResolvedConflict::Backup,
        ResolvedConflict::Overwrite,
        ResolvedConflict::Skip,
        ResolvedConflict::Fail,
    ] {
        assert!(
            PROMPT_POLICIES.contains(&policy),
            "{policy:?} is offered by the flag but not by the prompt"
        );
    }
}

#[test]
fn an_unanswerable_prompt_reserves_the_file_instead_of_overwriting_it() {
    // No seeded answer and `interactive_stdin: false`, so `prompt_select`
    // fails — the shape a `--dry-run`-less apply piped into a script hits.
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("zshrc");
    std::fs::write(&target, "hand written").unwrap();

    let state = StateStore::open_in_memory().unwrap();
    let (printer, _) = Printer::for_test_at(Verbosity::Normal);
    let mut plan = one_phase_plan(vec![copy_update(&target)]);

    let backups = handle_unmanaged_file_targets(
        &mut plan,
        tmp.path(),
        tmp.path(),
        &state,
        &printer,
        false,
        OnConflict::Ask,
        &cfgd_core::effective::FileStrategies::with_default(FileStrategy::Symlink),
    )
    .unwrap();

    assert!(
        backups.contains(&target),
        "a prompt nobody can answer must still reserve the file"
    );
}

// --- unmanaged-file prompt: Patch adopts in place ---

fn patch_update(target: &Path) -> Action {
    Action::File(FileAction::Update {
        source: PathBuf::new(),
        target: target.to_path_buf(),
        diff: "--- old\n+++ new\n".to_string(),
        origin: "test".to_string(),
        strategy: FileStrategy::Patch,
        source_hash: None,
        patch: Some(cfgd_core::config::PatchSpec {
            format: Some(cfgd_core::config::PatchFormat::Json),
            ensure: Some(serde_yaml::from_str("telemetry: false").unwrap()),
            script: None,
            blocked_by: None,
        }),
    })
}

fn copy_update(target: &Path) -> Action {
    Action::File(FileAction::Update {
        source: PathBuf::from("/src/dotfiles/.zshrc"),
        target: target.to_path_buf(),
        diff: "--- old\n+++ new\n".to_string(),
        origin: "test".to_string(),
        strategy: FileStrategy::Copy,
        source_hash: None,
        patch: None,
    })
}

fn one_phase_plan(actions: Vec<Action>) -> Plan {
    make_plan(vec![(PhaseName::Files, actions)])
}

#[test]
fn unmanaged_prompt_never_backs_up_a_patch_target() {
    // A `Patch` target is unmanaged by definition on the first apply. Renaming
    // it away would make the merge read empty content and write only the
    // ensured keys — destroying the content the strategy exists to preserve.
    let tmp = tempfile::tempdir().unwrap();
    let patch_target = tmp.path().join("settings.json");
    let copy_target = tmp.path().join("zshrc");
    std::fs::write(&patch_target, "{\n  \"runtimeToken\": \"keep-me\"\n}\n").unwrap();
    std::fs::write(&copy_target, "old").unwrap();

    let state = StateStore::open_in_memory().unwrap();
    let (printer, _cap) =
        Printer::for_test_doc_with_prompt_responses(vec![cfgd_core::output::PromptAnswer::Select(
            "Backup (copy to <target>.cfgd-backup, then overwrite)".into(),
        )]);
    let mut plan = one_phase_plan(vec![patch_update(&patch_target), copy_update(&copy_target)]);

    let backups = handle_unmanaged_file_targets(
        &mut plan,
        tmp.path(),
        tmp.path(),
        &state,
        &printer,
        false,
        OnConflict::Ask,
        &cfgd_core::effective::FileStrategies::with_default(FileStrategy::Symlink),
    )
    .unwrap();

    assert!(
        patch_target.exists(),
        "a Patch target must stay in place for the merge to read"
    );
    assert_eq!(
        std::fs::read_to_string(&patch_target).unwrap(),
        "{\n  \"runtimeToken\": \"keep-me\"\n}\n",
        "a Patch target must not be touched by the unmanaged-file prompt"
    );
    assert!(
        !tmp.path().join("settings.json.cfgd-backup").exists(),
        "no sidecar should be created for a Patch target"
    );
    // The single queued answer went to the non-Patch action, proving the
    // Patch one never prompted.
    assert!(
        backups.contains(&copy_target) && !backups.contains(&patch_target),
        "a Copy target still honours the Backup choice, a Patch target never does"
    );
}

#[test]
fn a_managed_target_is_recognised_by_the_id_the_reconciler_actually_mints() {
    // Ground truth, not a hand-written key: the id comes from the producer.
    // The two spellings agree on POSIX and diverge on Windows, where a lookup
    // keyed on native separators reports every managed file as unmanaged — so
    // `--yes` (which now means backup) mints a sidecar for cfgd's OWN files on
    // every apply, forever.
    let tmp = tempfile::tempdir().unwrap();
    let config_dir = tmp.path().join("config");
    let module_cache = tmp.path().join("cache");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(&module_cache).unwrap();
    let target = tmp.path().join("zshrc");
    std::fs::write(&target, "written by cfgd").unwrap();

    let state = StateStore::open_in_memory().unwrap();
    assert!(
        is_unmanaged_file(&target, &config_dir, &module_cache, &state),
        "control: with no row at all the target is unmanaged"
    );

    let desc = cfgd_core::reconciler::format_action_description(&copy_update(&target));
    let id = desc
        .strip_prefix("file:update:")
        .expect("a file Update description carries the file:update: prefix");
    state
        .upsert_managed_resource("file", id, "file", None, "local", None, None)
        .unwrap();

    assert!(
        !is_unmanaged_file(&target, &config_dir, &module_cache, &state),
        "a target whose managed id the reconciler minted must be recognised as managed"
    );
}

#[test]
fn a_module_file_inheriting_the_global_copy_strategy_is_not_re_adopted() {
    // The file declares no strategy of its own; the config's `fileStrategy:
    // copy` decides what gets written. Judged on the per-file field, the target
    // is treated as un-comparable and copied aside and rewritten every apply.
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("src.conf");
    let target = tmp.path().join("live.conf");
    std::fs::write(&source, "identical\n").unwrap();
    std::fs::write(&target, "identical\n").unwrap();

    let mut file = module_copy_file(&source, &target);
    file.strategy = None;

    let state = StateStore::open_in_memory().unwrap();
    let (printer, _buf) = Printer::for_test_at(Verbosity::Normal);
    let mut plan = module_deploy_plan(vec![file]);

    let backups = handle_unmanaged_file_targets(
        &mut plan,
        tmp.path(),
        tmp.path(),
        &state,
        &printer,
        true,
        OnConflict::Ask,
        &cfgd_core::effective::FileStrategies::with_default(FileStrategy::Copy),
    )
    .unwrap();

    assert!(
        backups.is_empty(),
        "a converged target is not a conflict, got: {backups:?}"
    );
    assert!(
        !tmp.path().join("live.conf.cfgd-backup").exists(),
        "a converged target must not be copied aside"
    );
    assert_eq!(
        deployed_files(&plan),
        vec![target],
        "the file stays in the deployment"
    );
}

fn set_permissions(target: &Path, mode: u32) -> Action {
    Action::File(FileAction::SetPermissions {
        target: target.to_path_buf(),
        mode,
        origin: "test".to_string(),
        chmod_path: None,
    })
}

#[test]
fn skip_drops_the_chmod_planned_beside_the_write_it_skipped() {
    // Planning pairs every write with a sibling `SetPermissions`. Left behind,
    // `--on-conflict skip` still changes the mode of the file it undertook to
    // leave untouched.
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("zshrc");
    std::fs::write(&target, "hand written").unwrap();
    cfgd_core::set_file_permissions(&target, 0o600).ok();

    let state = StateStore::open_in_memory().unwrap();
    let (printer, _) = Printer::for_test_at(Verbosity::Normal);
    let mut plan = one_phase_plan(vec![copy_update(&target), set_permissions(&target, 0o644)]);

    handle_unmanaged_file_targets(
        &mut plan,
        tmp.path(),
        tmp.path(),
        &state,
        &printer,
        true,
        OnConflict::Skip,
        &cfgd_core::effective::FileStrategies::with_default(FileStrategy::Symlink),
    )
    .unwrap();

    let remaining: Vec<_> = plan
        .phases
        .iter()
        .flat_map(|p| p.owned_actions())
        .map(|(_, a)| a)
        .collect();
    assert!(
        !remaining
            .iter()
            .any(|a| matches!(a, Action::File(FileAction::SetPermissions { .. }))),
        "the chmod planned beside a skipped write must go with it, got: {remaining:?}"
    );
    assert!(
        remaining
            .iter()
            .any(|a| matches!(a, Action::File(FileAction::Skip { .. }))),
        "the write itself is still reported as skipped"
    );
}

#[test]
fn a_skipped_module_file_reports_the_same_reason_the_profile_arm_does() {
    // A dropped module file leaves no action behind to render, so a silent
    // removal is a file the user is never told was left alone.
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("src.conf");
    let target = tmp.path().join("live.conf");
    std::fs::write(&source, "from module\n").unwrap();
    std::fs::write(&target, "hand written\n").unwrap();

    let state = StateStore::open_in_memory().unwrap();
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    let mut plan = module_deploy_plan(vec![module_copy_file(&source, &target)]);

    handle_unmanaged_file_targets(
        &mut plan,
        tmp.path(),
        tmp.path(),
        &state,
        &printer,
        true,
        OnConflict::Skip,
        &cfgd_core::effective::FileStrategies::with_default(FileStrategy::Symlink),
    )
    .unwrap();

    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        out.contains("target exists as unmanaged file"),
        "the module arm must say what the profile arm's Skip action says, got: {out}"
    );
    assert!(
        out.contains("live.conf"),
        "the report names the file it left alone, got: {out}"
    );
    assert!(
        deployed_files(&plan).is_empty(),
        "the file is dropped from the deployment"
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "hand written\n");
}

#[test]
fn a_skipped_module_file_leaves_the_declared_set_with_it() {
    // The survivor must not render `1 already deployed` — that shape claims the
    // skipped sibling CONVERGED when it was refused over an unmanaged target.
    let tmp = tempfile::tempdir().unwrap();
    let kept_source = tmp.path().join("kept-src.conf");
    let kept_target = tmp.path().join("kept.conf");
    std::fs::write(&kept_source, "from module\n").unwrap();
    let skipped_source = tmp.path().join("skipped-src.conf");
    let skipped_target = tmp.path().join("skipped.conf");
    std::fs::write(&skipped_source, "from module\n").unwrap();
    std::fs::write(&skipped_target, "hand written\n").unwrap();

    let state = StateStore::open_in_memory().unwrap();
    let (printer, _) = Printer::for_test_at(Verbosity::Normal);
    let mut plan = module_deploy_plan(vec![
        module_copy_file(&kept_source, &kept_target),
        module_copy_file(&skipped_source, &skipped_target),
    ]);

    handle_unmanaged_file_targets(
        &mut plan,
        tmp.path(),
        tmp.path(),
        &state,
        &printer,
        true,
        OnConflict::Skip,
        &cfgd_core::effective::FileStrategies::with_default(FileStrategy::Symlink),
    )
    .unwrap();

    assert_eq!(deployed_files(&plan), vec![kept_target]);
    let survives_with_total =
        plan.phases
            .iter()
            .flat_map(|p| p.owned_actions())
            .find_map(|(_, a)| match a {
                Action::Module(ma) => match &ma.kind {
                    ModuleActionKind::DeployFiles { declared_total, .. } => Some(*declared_total),
                    _ => None,
                },
                _ => None,
            });
    assert_eq!(
        survives_with_total,
        Some(1),
        "the skipped file leaves the declared set with it"
    );
}

#[test]
fn an_interrupted_prompt_aborts_while_an_unreachable_one_backs_up() {
    // Ctrl-C and "nobody to ask" are not the same event: resolving the first
    // like the second carries out, file by file, the work the user interrupted
    // to prevent.
    let target = Path::new("/tmp/does-not-need-to-exist");

    let err = settle_prompt_failure(inquire::InquireError::OperationInterrupted, target)
        .expect_err("an interrupted prompt must abort the run");
    assert!(
        err.to_string().contains("interrupted"),
        "the abort says why, got: {err}"
    );
    settle_prompt_failure(inquire::InquireError::OperationCanceled, target)
        .expect_err("a cancelled prompt must abort the run");

    assert_eq!(
        settle_prompt_failure(inquire::InquireError::NotTTY, target).unwrap(),
        ResolvedConflict::Backup,
        "a prompt that could not be reached lands where --yes lands"
    );
}

#[test]
fn the_prompts_abort_answer_stops_the_run_without_touching_the_file() {
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("zshrc");
    std::fs::write(&target, "hand written").unwrap();

    let state = StateStore::open_in_memory().unwrap();
    let (printer, _cap) =
        Printer::for_test_doc_with_prompt_responses(vec![cfgd_core::output::PromptAnswer::Select(
            "Abort (stop the apply without touching the file)".into(),
        )]);
    let mut plan = one_phase_plan(vec![copy_update(&target)]);

    let err = handle_unmanaged_file_targets(
        &mut plan,
        tmp.path(),
        tmp.path(),
        &state,
        &printer,
        false,
        OnConflict::Ask,
        &cfgd_core::effective::FileStrategies::with_default(FileStrategy::Symlink),
    )
    .unwrap_err()
    .to_string();

    assert!(
        err.contains("--on-conflict fail"),
        "the interactive abort is the same abort the flag gives, got: {err}"
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "hand written");
    assert!(!tmp.path().join("zshrc.cfgd-backup").exists());
}

// --- Shell environment reminder ---

fn env_apply_result(descriptions: &[&str]) -> ApplyResult {
    ApplyResult {
        action_results: descriptions
            .iter()
            .map(|d| ActionResult {
                installed_packages: Vec::new(),
                origin: None,
                manager: None,
                after_plan: None,
                phase: "env".to_string(),
                description: (*d).to_string(),
                success: true,
                error: None,
                changed: !d.ends_with(":skipped"),
                skipped: d.ends_with(":skipped"),
                not_attempted: None,
                installed: None,
                versions: Default::default(),
                drift_rows: Vec::new(),
            })
            .collect(),
        status: ApplyStatus::Success,
        apply_id: 0,
        aborted: None,
        planned_total: descriptions.len(),
        caveats: Vec::new(),
    }
}

#[test]
fn shell_env_reminder_silent_when_all_env_actions_skipped() {
    let result = env_apply_result(&[
        "env:write:/home/u/.cfgd.env:skipped",
        "env:inject:/home/u/.bashrc:skipped",
        "env:session:refresh:skipped",
    ]);
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    print_caveats(&result, &printer);

    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        out.is_empty(),
        "an apply that changed no env surface must not nag: {out}"
    );
}

#[test]
fn unmanaged_prompt_skips_patch_module_files() {
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("hosts");
    std::fs::write(&target, "127.0.0.1 localhost\n").unwrap();

    let state = StateStore::open_in_memory().unwrap();
    let (printer, _cap) =
        Printer::for_test_doc_with_prompt_responses(vec![cfgd_core::output::PromptAnswer::Select(
            "Backup (copy to <target>.cfgd-backup, then overwrite)".into(),
        )]);
    let file = cfgd_core::modules::ResolvedFile {
        source: PathBuf::new(),
        target: target.clone(),
        is_git_source: false,
        strategy: Some(FileStrategy::Patch),
        permissions: None,
        encryption: None,
        patch: Some(cfgd_core::config::PatchSpec {
            format: Some(cfgd_core::config::PatchFormat::Ini),
            ensure: Some(serde_yaml::from_str("core:\n  editor: vim").unwrap()),
            script: None,
            blocked_by: None,
        }),
    };
    let mut plan = one_phase_plan(vec![Action::Module(ModuleAction::local(
        "mymod".to_string(),
        ModuleActionKind::DeployFiles {
            files: vec![file],
            declared_total: 1,
        },
    ))]);

    handle_unmanaged_file_targets(
        &mut plan,
        tmp.path(),
        tmp.path(),
        &state,
        &printer,
        false,
        OnConflict::Ask,
        &cfgd_core::effective::FileStrategies::with_default(FileStrategy::Symlink),
    )
    .unwrap();

    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "127.0.0.1 localhost\n",
        "a module-deployed Patch target must not be renamed away"
    );
    assert!(
        !tmp.path().join("hosts.cfgd-backup").exists(),
        "no sidecar should be created for a module Patch target"
    );
}

// --- unmanaged-file conflicts: hash short-circuit + `--on-conflict` ---

fn module_copy_file(source: &Path, target: &Path) -> cfgd_core::modules::ResolvedFile {
    cfgd_core::modules::ResolvedFile {
        source: source.to_path_buf(),
        target: target.to_path_buf(),
        is_git_source: false,
        strategy: Some(FileStrategy::Copy),
        permissions: None,
        encryption: None,
        patch: None,
    }
}

fn module_deploy_plan(files: Vec<cfgd_core::modules::ResolvedFile>) -> Plan {
    let declared_total = files.len();
    one_phase_plan(vec![Action::Module(ModuleAction::local(
        "mymod".to_string(),
        ModuleActionKind::DeployFiles {
            files,
            declared_total,
        },
    ))])
}

fn deployed_files(plan: &Plan) -> Vec<PathBuf> {
    plan.phases
        .iter()
        .flat_map(|p| p.owned_actions())
        .filter_map(|(_, a)| match a {
            Action::Module(ma) => match &ma.kind {
                ModuleActionKind::DeployFiles { files, .. } => Some(files),
                _ => None,
            },
            _ => None,
        })
        .flat_map(|files| files.iter().map(|f| f.target.clone()))
        .collect()
}

/// A module records ONE aggregate `module` resource row plus a per-file
/// `module_file_manifest` row, so a module-deployed target is invisible to a
/// classification that only asks about `file` rows: a user replacing the
/// deployed symlink with a regular file had their own file read as a
/// stranger's and copied aside on the next apply.
#[test]
fn a_module_deployed_target_is_never_a_strangers_file() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("src.conf");
    let target = tmp.path().join("live.conf");
    std::fs::write(&source, "from the module\n").unwrap();
    std::fs::write(&target, "edited in place\n").unwrap();

    let state = StateStore::open_in_memory().unwrap();
    let apply_id = state
        .record_apply("test", "h", ApplyStatus::Success, None)
        .unwrap();
    state
        .upsert_module_file(
            "mymod",
            &cfgd_core::to_posix_fs_key(&target),
            "deadbeef",
            "Symlink",
            apply_id,
        )
        .unwrap();

    let (printer, _buf) = Printer::for_test_at(Verbosity::Normal);
    let mut plan = module_deploy_plan(vec![module_copy_file(&source, &target)]);

    let backups = handle_unmanaged_file_targets(
        &mut plan,
        tmp.path(),
        tmp.path(),
        &state,
        &printer,
        true,
        OnConflict::Backup,
        &cfgd_core::effective::FileStrategies::with_default(FileStrategy::Symlink),
    )
    .unwrap();

    assert!(
        backups.is_empty(),
        "cfgd's own module file must not be reserved as an adoption, got: {backups:?}"
    );
    assert_eq!(
        deployed_files(&plan),
        vec![target.clone()],
        "the file stays in the deployment"
    );
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "edited in place\n",
        "and nothing on disk moved"
    );
}

#[test]
fn a_module_target_already_holding_the_desired_bytes_is_never_backed_up() {
    // Re-adopting content that is already there must not mint a sidecar copy
    // of bytes the module source already holds.
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("src.conf");
    let target = tmp.path().join("live.conf");
    std::fs::write(&source, "identical\n").unwrap();
    std::fs::write(&target, "identical\n").unwrap();

    let state = StateStore::open_in_memory().unwrap();
    let (printer, _buf) = Printer::for_test_at(Verbosity::Normal);
    let mut plan = module_deploy_plan(vec![module_copy_file(&source, &target)]);

    let backups = handle_unmanaged_file_targets(
        &mut plan,
        tmp.path(),
        tmp.path(),
        &state,
        &printer,
        true,
        OnConflict::Ask,
        // The strategy the sweep acts on is the RESOLVED one, which production
        // reads out of `effective_file_strategies` — the same `Copy` this
        // fixture's entry declares. Only a whole-content strategy has a desired
        // hash to compare, so a link default here would answer "not converged"
        // about a file that is.
        &cfgd_core::effective::FileStrategies::with_default(FileStrategy::Copy),
    )
    .unwrap();

    assert!(
        backups.is_empty(),
        "a converged target must not be reserved for adoption, got: {backups:?}"
    );
    assert!(
        !tmp.path().join("live.conf.cfgd-backup").exists(),
        "a converged target is not a conflict and needs no sidecar"
    );
}

/// The sidecar itself is written by the file action inside the Files phase;
/// what `--yes` decides here is that the target is RESERVED for it.
#[test]
fn a_module_target_holding_different_bytes_is_reserved_under_yes() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("src.conf");
    let target = tmp.path().join("live.conf");
    std::fs::write(&source, "from the module\n").unwrap();
    std::fs::write(&target, "hand written\n").unwrap();

    let state = StateStore::open_in_memory().unwrap();
    let (printer, _) = Printer::for_test_at(Verbosity::Normal);
    let mut plan = module_deploy_plan(vec![module_copy_file(&source, &target)]);

    let backups = handle_unmanaged_file_targets(
        &mut plan,
        tmp.path(),
        tmp.path(),
        &state,
        &printer,
        true,
        OnConflict::Ask,
        &cfgd_core::effective::FileStrategies::with_default(FileStrategy::Symlink),
    )
    .unwrap();

    assert!(
        backups.contains(&target),
        "--yes must reserve the file it is about to replace"
    );
    assert!(
        !tmp.path().join("live.conf.cfgd-backup").exists(),
        "planning writes no sidecar; the file action does"
    );
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "hand written\n",
        "the target survives until the deployment's own write replaces it"
    );
    assert_eq!(
        deployed_files(&plan),
        vec![target],
        "backup leaves the deployment in the plan"
    );
}

#[test]
fn on_conflict_overwrite_keeps_no_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("src.conf");
    let target = tmp.path().join("live.conf");
    std::fs::write(&source, "from the module\n").unwrap();
    std::fs::write(&target, "hand written\n").unwrap();

    let state = StateStore::open_in_memory().unwrap();
    let (printer, _) = Printer::for_test_at(Verbosity::Normal);
    let mut plan = module_deploy_plan(vec![module_copy_file(&source, &target)]);

    handle_unmanaged_file_targets(
        &mut plan,
        tmp.path(),
        tmp.path(),
        &state,
        &printer,
        true,
        OnConflict::Overwrite,
        &cfgd_core::effective::FileStrategies::with_default(FileStrategy::Symlink),
    )
    .unwrap();

    assert!(
        !tmp.path().join("live.conf.cfgd-backup").exists(),
        "overwrite keeps no copy"
    );
    assert_eq!(
        deployed_files(&plan),
        vec![target],
        "overwrite leaves the deployment in the plan"
    );
}

#[test]
fn on_conflict_skip_drops_the_file_from_the_deployment() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("src.conf");
    let target = tmp.path().join("live.conf");
    std::fs::write(&source, "from the module\n").unwrap();
    std::fs::write(&target, "hand written\n").unwrap();

    let state = StateStore::open_in_memory().unwrap();
    let (printer, _) = Printer::for_test_at(Verbosity::Normal);
    let mut plan = module_deploy_plan(vec![module_copy_file(&source, &target)]);

    handle_unmanaged_file_targets(
        &mut plan,
        tmp.path(),
        tmp.path(),
        &state,
        &printer,
        true,
        OnConflict::Skip,
        &cfgd_core::effective::FileStrategies::with_default(FileStrategy::Symlink),
    )
    .unwrap();

    assert!(
        deployed_files(&plan).is_empty(),
        "skip removes the file from the deployment"
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "hand written\n");
    assert!(!tmp.path().join("live.conf.cfgd-backup").exists());
}

#[test]
fn on_conflict_fail_aborts_naming_the_module_and_the_file() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("src.conf");
    let target = tmp.path().join("live.conf");
    std::fs::write(&source, "from the module\n").unwrap();
    std::fs::write(&target, "hand written\n").unwrap();

    let state = StateStore::open_in_memory().unwrap();
    let (printer, _) = Printer::for_test_at(Verbosity::Normal);
    let mut plan = module_deploy_plan(vec![module_copy_file(&source, &target)]);

    let err = handle_unmanaged_file_targets(
        &mut plan,
        tmp.path(),
        tmp.path(),
        &state,
        &printer,
        true,
        OnConflict::Fail,
        &cfgd_core::effective::FileStrategies::with_default(FileStrategy::Symlink),
    )
    .unwrap_err()
    .to_string();

    assert!(err.contains("mymod"), "the abort names the module: {err}");
    assert!(err.contains("live.conf"), "the abort names the file: {err}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "hand written\n");
    assert!(!tmp.path().join("live.conf.cfgd-backup").exists());
}

#[test]
fn a_profile_target_already_holding_the_planned_content_is_left_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("zshrc");
    std::fs::write(&target, "export EDITOR=vim\n").unwrap();

    let state = StateStore::open_in_memory().unwrap();
    let (printer, _buf) = Printer::for_test_at(Verbosity::Normal);
    let mut action = copy_update(&target);
    if let Action::File(FileAction::Update {
        ref mut source_hash,
        ..
    }) = action
    {
        *source_hash = Some(cfgd_core::sha256_hex(b"export EDITOR=vim\n"));
    }
    let mut plan = one_phase_plan(vec![action]);

    let backups = handle_unmanaged_file_targets(
        &mut plan,
        tmp.path(),
        tmp.path(),
        &state,
        &printer,
        true,
        OnConflict::Backup,
        &cfgd_core::effective::FileStrategies::with_default(FileStrategy::Symlink),
    )
    .unwrap();

    assert!(
        backups.is_empty(),
        "a converged profile target is not a conflict, got: {backups:?}"
    );
    assert!(
        !tmp.path().join("zshrc.cfgd-backup").exists(),
        "a converged profile target must not be copied aside"
    );
    assert!(
        matches!(
            plan.phases[0].owned_actions().next().map(|(_, a)| a),
            Some(Action::File(FileAction::Update { .. })),
        ),
        "and its write is left exactly as planned"
    );
}

#[test]
fn a_reserved_target_is_still_the_users_file_until_the_write_runs() {
    // Reservation happens while the plan is being decided and the process dies
    // before the Files phase runs: nothing below writes the target, so what the
    // assertions read IS the post-crash filesystem.
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("src.conf");
    let target = tmp.path().join("live.conf");
    std::fs::write(&source, "from the module\n").unwrap();
    std::fs::write(&target, "years of hand edits\n").unwrap();

    let state = StateStore::open_in_memory().unwrap();
    let (printer, _) = Printer::for_test_at(Verbosity::Normal);
    let mut plan = module_deploy_plan(vec![module_copy_file(&source, &target)]);

    let backups = handle_unmanaged_file_targets(
        &mut plan,
        tmp.path(),
        tmp.path(),
        &state,
        &printer,
        true,
        OnConflict::Backup,
        &cfgd_core::effective::FileStrategies::with_default(FileStrategy::Symlink),
    )
    .unwrap();

    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "years of hand edits\n",
        "the user's file must still be at the path they know it by"
    );
    assert!(
        backups.contains(&target),
        "and it is reserved, so the write that replaces it copies it aside first"
    );
}

#[test]
#[serial_test::serial]
fn shell_env_reminder_names_the_written_env_file() {
    let _msystem = cfgd_core::test_helpers::EnvVarGuard::unset("MSYSTEM");
    let _shell = cfgd_core::test_helpers::EnvVarGuard::unset("SHELL");
    let tmp = tempfile::tempdir().unwrap();
    let (out, home) = cfgd_core::with_test_home(tmp.path(), || {
        let home = cfgd_core::to_posix_string(
            cfgd_core::expand_tilde(std::path::Path::new("~"), "test").unwrap(),
        );
        let result = env_apply_result(&[
            format!("env:write:{home}/.cfgd.env").as_str(),
            "env:inject:/home/u/.bashrc:skipped",
        ]);
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        print_caveats(&result, &printer);
        let out = cfgd_core::test_helpers::captured_text(&buf);
        (out, home)
    });

    assert!(
        !home.is_empty() && home != "~",
        "the test home must resolve to a real sandbox path, got: {home}"
    );
    // The reminder names the file this apply wrote, so it is a note row under
    // the owner that wrote it — inside the report's own `Caveats` section,
    // where no `usageHints` decision can reach it.
    assert!(
        out.contains("Caveats"),
        "an instruction renders inside the report's caveats, got: {out}"
    );
    assert!(
        out.contains("cfgd:env"),
        "and under the owner that wrote the file it names, got: {out}"
    );
    assert!(
        out.contains("Run `source ~/.cfgd.env`"),
        "expected a retypeable source command, got: {out}"
    );
    assert!(
        out.contains(", or open a new shell"),
        "expected the new-shell alternative, got: {out}"
    );
}

#[test]
#[serial_test::serial]
fn shell_env_reminder_picks_the_env_file_by_shell_not_by_emission_order() {
    // The env engine emits the PowerShell file BEFORE the Git Bash one, so a
    // first-match-wins pick would name `.cfgd-env.ps1` here. The shell is pinned
    // rather than inherited: the pick reads ambient MSYSTEM/SHELL, so on Windows
    // the same property holds or fails purely on how the runner was launched —
    // Git Bash in CI, `cmd /c` on a bare console.
    let _msys = cfgd_core::test_helpers::EnvVarGuard::set("MSYSTEM", "MINGW64");
    let tmp = tempfile::tempdir().unwrap();
    let out = cfgd_core::with_test_home(tmp.path(), || {
        let result = env_apply_result(&[
            "env:write:/home/u/.cfgd-env.ps1",
            "env:write:/home/u/.cfgd.env",
        ]);
        let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
        print_caveats(&result, &printer);
        cfgd_core::test_helpers::captured_text(&buf)
    });

    assert!(
        out.contains("Run `source /home/u/.cfgd.env`"),
        "expected the shell-matching file, got: {out}"
    );
    assert!(
        !out.contains(".cfgd-env.ps1"),
        "must not name a file this shell cannot source: {out}"
    );
}

#[test]
fn preferred_env_file_follows_the_running_shell_on_windows() {
    let cases: [(bool, Option<&str>, Option<&str>, &str); 7] = [
        // POSIX hosts have exactly one env file, whatever `SHELL` says.
        (false, None, Some("/bin/bash"), ".cfgd.env"),
        (false, None, None, ".cfgd.env"),
        // Windows with no POSIX-shell marker: PowerShell is the shell in use.
        (true, None, None, ".cfgd-env.ps1"),
        (true, Some(""), Some("cmd.exe"), ".cfgd-env.ps1"),
        // MSYSTEM is exported by every MSYS2 / Git Bash shell.
        (true, Some("MINGW64"), None, ".cfgd.env"),
        (true, Some("CLANG64"), Some("powershell.exe"), ".cfgd.env"),
        // A POSIX shell reached some other way still reads SHELL.
        (
            true,
            None,
            Some(r"C:\Program Files\Git\usr\bin\bash.exe"),
            ".cfgd.env",
        ),
    ];
    for (windows, msystem, shell, want) in cases {
        let got = preferred_env_file(windows, msystem, shell);
        assert_eq!(
            got, want,
            "windows={windows} msystem={msystem:?} shell={shell:?}"
        );
    }
}

/// Neither `MSYSTEM` nor `SHELL` is inherited: they are what
/// `preferred_env_file` reads, so a run under Git Bash and a run under
/// PowerShell would assert about two different commands. Unset, the choice is
/// the platform's alone — a POSIX host sources `~/.cfgd.env`, a Windows host
/// dot-sources `~/.cfgd-env.ps1` — and which file that is stays pinned by
/// `preferred_env_file_follows_the_running_shell_on_windows` above.
#[test]
#[serial_test::serial]
fn shell_env_reminder_fires_for_source_line_injection_alone() {
    let _msystem = cfgd_core::test_helpers::EnvVarGuard::unset("MSYSTEM");
    let _shell = cfgd_core::test_helpers::EnvVarGuard::unset("SHELL");
    let result = env_apply_result(&[
        "env:write:/home/u/.cfgd.env:skipped",
        "env:inject:/home/u/.bashrc",
    ]);
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    print_caveats(&result, &printer);

    let want = if cfg!(windows) {
        "Run `. ~/.cfgd-env.ps1`"
    } else {
        "Run `source ~/.cfgd.env`"
    };
    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        out.contains(want),
        "an rc file that only just learned to source the env file still leaves \
         the running shell stale: {out}"
    );
    assert!(
        out.contains("Caveats"),
        "an instruction renders inside the report's caveats, got: {out}"
    );
}

#[test]
fn shell_env_reminder_absent_under_structured_output() {
    let result = env_apply_result(&["env:write:/home/u/.cfgd.env"]);
    let (printer, buf) = Printer::for_test_at(Verbosity::Quiet);
    print_caveats(&result, &printer);

    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        out.is_empty(),
        "structured output auto-quiets; the reminder must not corrupt it: {out}"
    );
}

// --- script-package gate, owner grammar, and stranded installs ---

fn resolved_package(manager: &str, name: &str) -> cfgd_core::modules::ResolvedPackage {
    cfgd_core::modules::ResolvedPackage {
        canonical_name: name.to_string(),
        resolved_name: name.to_string(),
        manager: manager.to_string(),
        manager_declared: false,
        version: None,
        script: None,
        creates: None,
        only_if: None,
        unless: None,
        min_version: None,
    }
}

/// [`resolved_package`] whose manager the module's AUTHOR named — the `prefer`
/// chain's installer and the `aliases` name it installs under, which is what
/// mints a `DeclaredProvision` route.
fn resolved_package_declared(
    manager: &str,
    canonical: &str,
    resolved: &str,
) -> cfgd_core::modules::ResolvedPackage {
    cfgd_core::modules::ResolvedPackage {
        resolved_name: resolved.to_string(),
        manager_declared: true,
        ..resolved_package(manager, canonical)
    }
}

fn module_batch(module: &str, resolved: Vec<cfgd_core::modules::ResolvedPackage>) -> Action {
    Action::Module(ModuleAction {
        module_name: module.to_string(),
        kind: ModuleActionKind::InstallPackages { resolved },
        origin: None,
    })
}

/// A plan file carries neither `manager_declared` nor `min_version` — both are
/// `#[serde(skip)]`, because serializing either would move every stored
/// `plan_hash` — so a replay reads them back `false` and `None`. The resolution
/// that filled them runs again on that path, and this is what puts them back:
/// without it `Reconciler::package_survives_elision` reads a module's declared
/// floor as "no floor" and elides an outdated copy as converged.
#[test]
fn a_plan_read_off_the_wire_takes_its_declared_manager_and_floor_from_the_modules() {
    let off_the_wire = resolved_package("brew", "neovim");
    assert!(
        !off_the_wire.manager_declared && off_the_wire.min_version.is_none(),
        "the premise: a package read back off a plan file states neither"
    );
    let mut plan = make_plan(vec![(
        PhaseName::Packages,
        vec![module_batch("editor", vec![off_the_wire])],
    )]);

    let mut module = cfgd_core::test_helpers::make_resolved_module("editor");
    module.packages = vec![cfgd_core::modules::ResolvedPackage {
        manager_declared: true,
        min_version: Some("0.11".to_string()),
        ..resolved_package("brew", "neovim")
    }];

    super::restore_module_planner_inputs(
        &mut plan,
        std::slice::from_ref(&module),
        std::path::Path::new("plan.json"),
    )
    .unwrap();

    let restored: Vec<_> = plan.phases[0]
        .actions()
        .filter_map(|a| match a {
            Action::Module(m) => match &m.kind {
                ModuleActionKind::InstallPackages { resolved } => Some(resolved),
                _ => None,
            },
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(restored.len(), 1);
    assert!(restored[0].manager_declared, "the author named the manager");
    assert_eq!(restored[0].min_version.as_deref(), Some("0.11"));
}

/// What a refusal puts on the wire, rendered through the CLI's own error sink.
///
/// `restore_module_planner_inputs` runs after the file has already been read
/// and accepted, so its two refusals are reachable only from here, and their
/// kinds still have to be the ones a script reads.
fn refusal_payload(err: &anyhow::Error) -> serde_json::Value {
    let (printer, cap) = Printer::for_test_doc_with_format(cfgd_core::output::OutputFormat::Json);
    let _ = crate::cli::error::render_cli_error(&printer, err);
    drop(printer);
    cap.json().expect("an error doc carries a payload")
}

/// The two facts the restore puts back are the MODULE's to state, and
/// `modules::resolve_package` picks a manager by what this host holds, so a
/// package installed between the plan and the replay moves the
/// `(manager, canonical_name)` key while every recorded config input still
/// stats identical. Passing the entry through would hand
/// `package_survives_elision` a floor of `None` and elide an outdated copy as
/// converged, so the file is refused instead.
#[test]
fn a_plan_naming_a_package_the_modules_no_longer_route_the_same_way_is_refused() {
    let mut plan = make_plan(vec![(
        PhaseName::Packages,
        vec![module_batch(
            "editor",
            vec![resolved_package("brew", "neovim")],
        )],
    )]);

    let mut module = cfgd_core::test_helpers::make_resolved_module("editor");
    module.packages = vec![resolved_package("cargo", "neovim")];

    let refusal = super::restore_module_planner_inputs(
        &mut plan,
        std::slice::from_ref(&module),
        std::path::Path::new("plan.json"),
    )
    .unwrap_err();
    let payload = refusal_payload(&refusal);
    assert_eq!(payload["error"], "host_moved", "{payload}");
    assert_eq!(payload["module"], "editor", "{payload}");
    assert_eq!(payload["manager"], "brew", "{payload}");
    assert_eq!(payload["package"], "neovim", "{payload}");
    let err = refusal.to_string();
    assert!(
        err.contains("plan.json does not describe this host"),
        "the refusal names the file: {err}"
    );
    assert!(
        err.contains("brew:neovim") && err.contains("module editor"),
        "the refusal names the package and its module: {err}"
    );
    assert!(err.contains("`cfgd plan -o json`"), "{err}");
}

/// The keys [`super::is_plan_payload`] asks for are ones `cfgd plan -o json`
/// cannot omit, read off the real serialization: a key gaining a
/// `skip_serializing_if` would make a plan cfgd wrote fail the question and
/// earn a stranger's sentence.
#[test]
fn is_plan_payload_reads_keys_the_plan_output_always_serializes() {
    // Every optional slot empty, which is the payload most likely to drop a
    // key.
    let bare = PlanOutput {
        context: "apply".to_string(),
        phases: vec![],
        total_actions: 0,
        sources: vec![],
        warnings: vec![],
        pending_backups: vec![],
        pending_decisions: vec![],
        rejected_decisions: vec![],
        saved_plan: None,
    };
    let body = serde_json::to_string(&bare).unwrap();
    let doc: serde_json::Value = serde_json::from_str(&body).unwrap();
    let mut keys: Vec<_> = doc
        .as_object()
        .expect("a plan payload is an object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["context", "phases", "totalActions"],
        "these are the keys no filter suppresses, and the ones the question may read"
    );
    assert!(
        super::is_plan_payload(&body),
        "the emptiest plan output is still recognised as one: {body}"
    );
    assert!(
        !super::is_plan_payload(r#"{"context":"apply"}"#),
        "a document carrying only the third key is not a plan output"
    );
    assert!(
        !super::is_plan_payload("[1, 2]"),
        "a JSON array is no plan output"
    );
}

/// The same refusal one level up: the file plans packages for a module this
/// run's resolution no longer produces at all, so nothing can state the two
/// facts for it.
#[test]
fn a_plan_naming_a_module_this_run_no_longer_resolves_is_refused() {
    let mut plan = make_plan(vec![(
        PhaseName::Packages,
        vec![module_batch(
            "editor",
            vec![resolved_package("brew", "neovim")],
        )],
    )]);

    let refusal = super::restore_module_planner_inputs(
        &mut plan,
        &[cfgd_core::test_helpers::make_resolved_module("shell")],
        std::path::Path::new("plan.json"),
    )
    .unwrap_err();
    let payload = refusal_payload(&refusal);
    assert_eq!(payload["error"], "host_moved", "{payload}");
    assert_eq!(payload["module"], "editor", "{payload}");
    let err = refusal.to_string();
    assert!(
        err.contains("plan.json does not describe this host"),
        "the refusal names the file: {err}"
    );
    assert!(
        err.contains("module editor"),
        "the refusal names the module: {err}"
    );
    assert!(err.contains("`cfgd plan -o json`"), "{err}");
}

fn module_named(module: &str) -> Action {
    module_batch(module, vec![resolved_package("brew", "neovim")])
}

/// A package manager that is present on the host, for the arm of the
/// stranded-install warning that must stay silent.
struct AvailableManager(&'static str);

impl cfgd_core::providers::PackageManager for AvailableManager {
    fn name(&self) -> &str {
        self.0
    }
    fn upgrade_verb(&self) -> Option<&'static str> {
        Some("upgrade")
    }
    fn is_available(&self) -> bool {
        true
    }
    fn bootstrap_plan_given(
        &self,
        _delivered: &dyn Fn(&str) -> bool,
    ) -> Option<cfgd_core::providers::BootstrapPlan> {
        None
    }
    fn bootstrap(
        &self,
        _cx: &cfgd_core::providers::PackageContext<'_>,
    ) -> cfgd_core::errors::Result<()> {
        Ok(())
    }
    fn installed_packages(
        &self,
        _cx: &cfgd_core::providers::PackageContext<'_>,
    ) -> cfgd_core::errors::Result<std::collections::HashSet<String>> {
        Ok(std::collections::HashSet::new())
    }
    fn install(
        &self,
        _packages: &[String],
        _cx: &cfgd_core::providers::PackageContext<'_>,
    ) -> cfgd_core::errors::Result<()> {
        Ok(())
    }
    fn uninstall(
        &self,
        _packages: &[String],
        _cx: &cfgd_core::providers::PackageContext<'_>,
    ) -> cfgd_core::errors::Result<()> {
        Ok(())
    }
    fn has_index(&self) -> bool {
        true
    }

    fn refresh_index(
        &self,
        _cx: &cfgd_core::providers::PackageContext<'_>,
    ) -> cfgd_core::errors::Result<()> {
        Ok(())
    }
    fn available_version(&self, _package: &str) -> cfgd_core::errors::Result<Option<String>> {
        Ok(None)
    }
}

/// The plan the stranded-install warning is derived from: one Bootstrap
/// provision plus two Packages installs that need the manager it would have
/// provided, one of them through a sub-manager that has no provision of its
/// own.
fn brew_provision_plan() -> Plan {
    make_plan(vec![
        (
            PhaseName::Bootstrap,
            vec![Action::Manager(ManagerAction::Provision {
                manager: "brew".to_string(),
                via: "homebrew installer".to_string(),
                declared: None,
                floor: None,
                batched: vec![],
                depends_on: vec![],
            })],
        ),
        (
            PhaseName::Packages,
            vec![
                pkg_install("brew", vec!["ripgrep"]),
                pkg_install("brew-tap", vec!["homebrew/cask"]),
            ],
        ),
    ])
}

#[test]
fn mixed_manager_batch_with_trailing_script_is_stripped() {
    // One action, one rendered line, and no shape in the plan model that could
    // execute half of it — so a batch holding any script entry goes whole.
    let mut plan = make_plan(vec![(
        PhaseName::Packages,
        vec![module_batch(
            "nvim",
            vec![
                resolved_package("brew", "neovim"),
                resolved_package("script", "tree-sitter"),
            ],
        )],
    )]);
    strip_scripts_from_plan(&mut plan);

    assert!(
        plan.phases.is_empty(),
        "the batch's script entry must strip the whole action: {:?}",
        plan.phases
    );
}

#[test]
fn skip_scripts_strips_module_and_profile_script_packages_alike() {
    // The gate classifies by action shape, so re-routing a module's install
    // into `Packages` beside the profile's cannot resurrect either.
    let mut plan = make_plan(vec![(
        PhaseName::Packages,
        vec![
            module_batch("nvim", vec![resolved_package("script", "tree-sitter")]),
            pkg_install("script", vec!["custom-tool"]),
            pkg_install("brew", vec!["ripgrep"]),
        ],
    )]);
    strip_scripts_from_plan(&mut plan);

    assert_eq!(
        plan.phases.iter().map(Phase::action_count).sum::<usize>(),
        1,
        "only the brew install survives: {:?}",
        plan.phases
    );
}

#[test]
fn action_path_folds_a_windows_path_to_posix() {
    let action = file_create(r"C:\Users\u\.gitconfig");
    assert_eq!(
        action_path(&PhaseName::Files, &action),
        "files:C:/Users/u/.gitconfig",
        "a pattern authored on one OS must select the same action on the other"
    );
}

#[test]
fn action_path_module_carries_its_owner_segment_in_every_phase() {
    assert_eq!(
        action_path(&PhaseName::Files, &module_deploy_files()),
        "files.module:dotfiles"
    );
    assert_eq!(
        action_path(&PhaseName::PostScripts, &module_run_script()),
        "post-scripts.module:dev-tools"
    );
}

#[test]
fn skip_owner_pattern_selects_one_module_across_every_phase() {
    let mut plan = make_plan(vec![
        (
            PhaseName::Packages,
            vec![module_named("nvim"), pkg_install("brew", vec!["ripgrep"])],
        ),
        (PhaseName::Files, vec![module_deploy_files()]),
    ]);
    filter_plan(
        &mut plan,
        &["module:nvim".to_string()],
        &[],
        None,
        &Printer::for_test().0,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );

    let owners: Vec<String> = plan
        .phases
        .iter()
        .flat_map(|p| p.groups().iter().map(|g| g.owner.token()))
        .collect();
    assert_eq!(
        owners,
        vec!["profile:test", "module:dotfiles"],
        "only the named module is dropped, and it is dropped in every phase"
    );
}

#[test]
fn skip_owner_pattern_selects_the_profile() {
    let mut plan = make_plan(vec![(
        PhaseName::Packages,
        vec![module_named("nvim"), pkg_install("brew", vec!["ripgrep"])],
    )]);
    filter_plan(
        &mut plan,
        &["profile:test".to_string()],
        &[],
        None,
        &Printer::for_test().0,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );

    let owners: Vec<String> = plan
        .phases
        .iter()
        .flat_map(|p| p.groups().iter().map(|g| g.owner.token()))
        .collect();
    assert_eq!(owners, vec!["module:nvim"]);
}

#[test]
fn legacy_modules_pattern_still_skips_and_says_so() {
    let mut plan = make_plan(vec![(
        PhaseName::Packages,
        vec![module_named("nvim"), pkg_install("brew", vec!["ripgrep"])],
    )]);
    let (printer, buf) = Printer::for_test();
    filter_plan(
        &mut plan,
        &["modules.nvim".to_string()],
        &[],
        None,
        &printer,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );
    printer.flush();
    let out = cfgd_core::test_helpers::captured_text(&buf);

    let owners: Vec<String> = plan
        .phases
        .iter()
        .flat_map(|p| p.groups().iter().map(|g| g.owner.token()))
        .collect();
    assert_eq!(owners, vec!["profile:test"], "the pattern still works");
    assert!(
        out.contains("deprecated") && out.contains("module:nvim"),
        "the run must name the replacement spelling, got: {out}"
    );
}

#[test]
fn only_packages_brew_does_not_match_a_module_named_brew() {
    let mut plan = make_plan(vec![(
        PhaseName::Packages,
        vec![module_named("brew"), pkg_install("brew", vec!["ripgrep"])],
    )]);
    filter_plan(
        &mut plan,
        &[],
        &["packages.brew".to_string()],
        None,
        &Printer::for_test().0,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );

    let owners: Vec<String> = plan
        .phases
        .iter()
        .flat_map(|p| p.groups().iter().map(|g| g.owner.token()))
        .collect();
    assert_eq!(
        owners,
        vec!["profile:test"],
        "the manager segment and the owner segment are different namespaces"
    );
}

#[test]
fn only_packages_module_brew_selects_the_module_not_the_manager() {
    let mut plan = make_plan(vec![(
        PhaseName::Packages,
        vec![module_named("brew"), pkg_install("brew", vec!["ripgrep"])],
    )]);
    filter_plan(
        &mut plan,
        &[],
        &["packages.module:brew".to_string()],
        None,
        &Printer::for_test().0,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );

    let owners: Vec<String> = plan
        .phases
        .iter()
        .flat_map(|p| p.groups().iter().map(|g| g.owner.token()))
        .collect();
    assert_eq!(owners, vec!["module:brew"]);
}

#[test]
fn skip_cfgd_managers_warns_once_about_stranded_installs() {
    let mut plan = brew_provision_plan();
    let (printer, buf) = Printer::for_test();
    filter_plan(
        &mut plan,
        &["cfgd:managers".to_string()],
        &[],
        None,
        &printer,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );
    printer.flush();
    let out = cfgd_core::test_helpers::captured_text(&buf);

    assert!(
        !plan
            .phases
            .iter()
            .flat_map(|p| p.actions())
            .any(|a| matches!(a, Action::Manager(ManagerAction::Provision { .. }))),
        "the provision node is gone, which is what strands the installs"
    );
    assert_eq!(
        out.matches("removes 1 bootstrap").count(),
        1,
        "one warning per run, not one per stranded manager: {out}"
    );
    assert!(out.contains("--skip packages.brew"), "got: {out}");
    assert!(out.contains("--skip packages.brew-tap"), "got: {out}");
    assert!(
        out.contains("`--skip cfgd:managers`"),
        "the warning names the pattern responsible: {out}"
    );
}

#[test]
fn skip_packages_brew_leaves_the_sub_manager_it_does_not_cover_untouched() {
    // `pattern_matches`' segment boundary means `packages.brew` never covers
    // `packages.brew-tap`, so the tap install survives its parent's removal —
    // and the pattern can never reach the shared provision node at all, since
    // that node lives in `Bootstrap`, not `Packages`. Nothing is stranded:
    // the manager stays provisioned and brew-tap applies normally.
    let mut plan = brew_provision_plan();
    let (printer, buf) = Printer::for_test();
    filter_plan(
        &mut plan,
        &["packages.brew".to_string()],
        &[],
        None,
        &printer,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );
    printer.flush();
    let out = cfgd_core::test_helpers::captured_text(&buf);

    assert!(
        plan.phases
            .iter()
            .flat_map(|p| p.actions())
            .any(|a| matches!(
                a,
                Action::Package(PackageAction::Install { manager, .. }) if manager == "brew-tap"
            )),
        "brew-tap's install survives its parent's removal: {:?}",
        plan.phases
    );
    assert!(
        !plan
            .phases
            .iter()
            .flat_map(|p| p.actions())
            .any(|a| matches!(a, Action::Package(PackageAction::Install { manager, .. }) if manager == "brew")),
        "brew's own install went with the pattern: {:?}",
        plan.phases
    );
    assert!(
        out.is_empty(),
        "the provision node lives in Bootstrap, untouched by a \
         `packages.*` pattern, so nothing is stranded: {out}"
    );
}

#[test]
fn stranded_warning_counts_actions_not_distinct_managers() {
    // Two installs behind ONE stranded manager. The user is told how much work
    // will silently not apply, so the count is over actions; the `--skip` flags
    // stay per manager because that is what a flag can address.
    let mut plan = make_plan(vec![(
        PhaseName::Packages,
        vec![
            Action::Manager(ManagerAction::Provision {
                manager: "brew".to_string(),
                via: "homebrew installer".to_string(),
                declared: None,
                floor: None,
                batched: vec![],
                depends_on: vec![],
            }),
            pkg_install("brew", vec!["ripgrep"]),
            pkg_install("brew", vec!["fd"]),
        ],
    )]);
    let (printer, buf) = Printer::for_test();
    filter_plan(
        &mut plan,
        &["cfgd:managers".to_string()],
        &[],
        None,
        &printer,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );
    printer.flush();
    let out = cfgd_core::test_helpers::captured_text(&buf);

    assert!(
        out.contains("2 package actions"),
        "both installs are stranded even though one manager is: {out}"
    );
    assert_eq!(
        out.matches("--skip packages.brew").count(),
        1,
        "the flag list stays deduplicated by manager: {out}"
    );
}

#[test]
fn no_stranded_warning_when_every_manager_is_available() {
    let mut plan = brew_provision_plan();
    let mut registry = ProviderRegistry::new();
    registry.add_package_manager(Box::new(AvailableManager("brew")));
    registry.add_package_manager(Box::new(AvailableManager("brew-tap")));
    let (printer, buf) = Printer::for_test();
    filter_plan(
        &mut plan,
        &["cfgd:managers".to_string()],
        &[],
        None,
        &printer,
        &registry,
        &std::collections::HashSet::new(),
    );
    printer.flush();
    let out = cfgd_core::test_helpers::captured_text(&buf);

    assert!(
        !out.contains("still name") && !out.contains("still names"),
        "a bootstrap dropped for a manager that is already installed strands nothing: {out}"
    );
}

#[test]
fn platform_skip_survives_in_the_plan_payload() {
    // The human tree renders a platform-gated skip as a header annotation and
    // opens no `Phase: Modules` block. That is a DISPLAY decision: the machine
    // payload keeps the phase, the action and its reason verbatim, because a
    // consumer diffing plans across hosts is exactly who needs to see that a
    // module was gated out on this one.
    let skip = Action::Module(ModuleAction {
        module_name: "wsl-tools".to_string(),
        kind: ModuleActionKind::Skip {
            reason: "platform not matched (requires: windows)".to_string(),
        },
        origin: None,
    });
    let plan = make_plan(vec![
        (PhaseName::Modules, vec![skip]),
        (PhaseName::Packages, vec![pkg_install("brew", vec!["rg"])]),
    ]);
    let output = build_plan_output(&plan, "ctx", None, &[], &no_decisions(), &[], None);

    assert_eq!(
        output.total_actions, 1,
        "the skip is stated by the header's Modules clause and counted nowhere"
    );
    let modules = output
        .phases
        .iter()
        .find(|p| p.phase == "Modules")
        .expect("the Modules phase survives in the payload");
    let modules_actions = phase_actions(modules);
    assert_eq!(modules_actions.len(), 1);
    assert_eq!(modules_actions[0].action_type, "skip");
    assert_eq!(
        modules_actions[0].description, "skip: platform not matched (requires: windows)",
        "the reason is the action's own string, byte-for-byte"
    );

    let modules_phase = plan
        .phases
        .iter()
        .find(|p| p.name == PhaseName::Modules)
        .expect("the Modules phase");
    assert_eq!(
        modules_phase
            .groups()
            .iter()
            .map(|g| g.owner.token())
            .collect::<Vec<_>>(),
        vec!["module:wsl-tools".to_string()],
        "the skip keeps its module owner group"
    );
}

/// The payload's `total_actions` is the plan's own count, so `cfgd plan`'s
/// footer, `-o json` and the apply header cannot print three numbers for one
/// plan. Fails on the next hand-rolled sum over the rendered rows, which prices
/// in a row [`Action::pre_skip_reason`] has already answered for.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
#[serial_test::serial]
fn the_payload_total_matches_the_plans_own_count_over_a_pre_skipped_action() {
    let _seam = cfgd_core::test_helpers::EnvVarGuard::set(
        cfgd_core::SYSTEMCTL_BIN_ENV,
        "/no/such/systemctl",
    );

    let plan = make_plan(vec![(
        PhaseName::Bootstrap,
        vec![
            Action::Env(EnvAction::RefreshLiveSession {
                vars: vec![("EDITOR".to_string(), "nvim".to_string())],
            }),
            pkg_install("brew", vec!["rg"]),
        ],
    )]);
    let output = build_plan_output(&plan, "ctx", None, &[], &no_decisions(), &[], None);

    assert_eq!(
        output.total_actions,
        plan.total_actions(),
        "the payload prices what the apply will attempt, not what the tree draws"
    );
    assert_eq!(output.total_actions, 1);
    assert_eq!(
        output.phases.iter().flat_map(|p| phase_actions(p)).count(),
        2,
        "the pre-skipped row is still listed — it is only uncounted"
    );
}

/// `--phase` is a predicate the payload is built through, not a prune of the
/// plan, so the total belongs to the scope the payload LISTED. Fails on a
/// footer wired to the whole plan's count, which would promise a `--phase
/// files` run the packages it never showed.
#[test]
fn a_phase_scoped_payload_prices_only_the_scope_it_listed() {
    let plan = make_plan(vec![
        (PhaseName::Packages, vec![pkg_install("brew", vec!["rg"])]),
        (PhaseName::Files, vec![file_create("/etc/foo")]),
    ]);
    let filter = reconciler::PhaseFilter::Phase(PhaseName::Files);
    let output = build_plan_output(&plan, "ctx", Some(&filter), &[], &no_decisions(), &[], None);

    assert_eq!(plan.total_actions(), 2, "the plan itself holds both phases");
    assert_eq!(output.total_actions, 1);
    assert_eq!(
        output
            .phases
            .iter()
            .map(|p| p.phase.as_str())
            .collect::<Vec<_>>(),
        vec!["Files"],
        "only the scoped phase is listed, so only it is priced"
    );
}

/// A resolved profile whose one local layer declares `spec` as YAML.
fn local_resolved(spec_yaml: &str) -> cfgd_core::config::ResolvedProfile {
    use cfgd_core::config::{LOCAL_LAYER, LayerPolicy, ProfileLayer, ProfileSpec, merge_layers};
    let spec: ProfileSpec = serde_yaml::from_str(spec_yaml).expect("profile spec parses");
    let layers = vec![ProfileLayer {
        source: LOCAL_LAYER.to_string(),
        profile_name: "p".to_string(),
        priority: cfgd_core::config::LOCAL_LAYER_PRIORITY,
        policy: LayerPolicy::Local,
        spec,
    }];
    let merged = merge_layers(&layers);
    cfgd_core::config::ResolvedProfile { layers, merged }
}

/// A config subscribed to one source named `acme`.
fn config_subscribed_to_acme() -> cfgd_core::config::CfgdConfig {
    serde_yaml::from_str(
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: p\n  \
         sources:\n    - name: acme\n      origin:\n        type: Git\n        url: https://example.test/acme.git\n",
    )
    .expect("config parses")
}

#[test]
fn a_decision_never_withholds_a_package_the_operator_declares_in_a_manifest_file() {
    // `brew.file: Brewfile` is a declaration like any other — it just resolves
    // later, into the merged package set rather than into a layer. A guard
    // reading only the layers leaves that entire declaration style unprotected:
    // a source's decision over the same package name withholds the operator's
    // own install from every plan.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("Brewfile"), "brew \"ripgrep\"\n").unwrap();

    let store = cfgd_core::test_helpers::test_state();
    store
        .upsert_pending_decision(
            "acme",
            "packages.brew.ripgrep",
            "recommended",
            "install",
            "recommended ripgrep (from acme)",
            None,
        )
        .unwrap();

    let cli = test_cli_in(dir.path());
    let printer = Printer::for_test().0;
    let startup = crate::cli::startup::StartupDocument::load(&cli.config);
    let ctx = RunContext::new(&cli, &printer, &startup);
    let (withheld, _review) = withheld_for_run(
        &ctx,
        &store,
        &config_subscribed_to_acme(),
        DesiredOwnership {
            resolved: &local_resolved("packages:\n  brew:\n    file: Brewfile\n"),
            entry_owners: &cfgd_core::config::EntryOwners::default(),
        },
        true,
        DecisionWrites::ReadOnly,
        &reconciler::ActualPackages::default(),
    )
    .expect("the decision gate reads a healthy store");

    assert!(
        withheld.is_empty(),
        "the operator's manifest-declared package outranks a source's decision \
         over the same name, got {withheld:?}"
    );
}

#[test]
fn a_run_that_could_not_read_its_config_still_withholds_every_row() {
    // The fail-closed half: with no authoritative subscription list, a row must
    // keep withholding rather than be released by a fabricated empty list.
    let dir = tempfile::tempdir().unwrap();
    let store = cfgd_core::test_helpers::test_state();
    store
        .upsert_pending_decision(
            "acme",
            "packages.brew.ripgrep",
            "recommended",
            "install",
            "recommended ripgrep (from acme)",
            None,
        )
        .unwrap();

    let cli = test_cli_in(dir.path());
    let printer = Printer::for_test().0;
    let startup = crate::cli::startup::StartupDocument::load(&cli.config);
    let ctx = RunContext::new(&cli, &printer, &startup);
    let (withheld, _review) = withheld_for_run(
        &ctx,
        &store,
        &cfgd_core::config::minimal_config(),
        DesiredOwnership {
            resolved: &local_resolved("{}\n"),
            entry_owners: &cfgd_core::config::EntryOwners::default(),
        },
        false,
        DecisionWrites::ReadOnly,
        &reconciler::ActualPackages::default(),
    )
    .expect("the decision gate reads a healthy store");

    assert_eq!(
        withheld.pending.len(),
        1,
        "an unparsed config is not evidence that the source was dropped"
    );
}

// -----------------------------------------------------------------------
// TokenHits — per-token --skip/--only match accounting
// -----------------------------------------------------------------------

#[test]
fn token_hits_seeds_every_supplied_token_at_zero_in_first_seen_order() {
    let hits = TokenHits::new(&[
        "files".to_string(),
        "packages.brew".to_string(),
        "files".to_string(),
    ]);
    // A duplicate token collapses to one accounting slot, and every slot
    // starts at zero — nothing is recorded until `record` is called.
    assert_eq!(
        hits.misses(),
        vec!["files", "packages.brew"],
        "every never-recorded token is a miss, deduped, in first-seen order"
    );
}

#[test]
fn token_hits_record_only_advances_the_named_token() {
    let mut hits = TokenHits::new(&["files".to_string(), "packages.brew".to_string()]);
    hits.record("files");
    hits.record("files");
    // Recording a token this instance was never seeded with must not panic
    // and must not fabricate a new tracked entry.
    hits.record("packages.npm");
    assert_eq!(
        hits.misses(),
        vec!["packages.brew"],
        "a recorded token drops out of misses; an unseeded record is a no-op"
    );
}

#[test]
fn token_hits_misses_empty_once_every_token_is_recorded() {
    let mut hits = TokenHits::new(&["files".to_string()]);
    hits.record("files");
    assert!(hits.misses().is_empty());
}

// -----------------------------------------------------------------------
// module_known_but_unresolved — the --module hint gate for a `module:<name>`
// zero-match token
// -----------------------------------------------------------------------

#[test]
fn module_known_but_unresolved_true_for_a_locally_declared_module() {
    let dir = tempfile::tempdir().unwrap();
    let module_dir = dir.path().join("modules").join("nvm");
    std::fs::create_dir_all(&module_dir).unwrap();
    std::fs::write(
        module_dir.join("module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: nvm\nspec: {}\n",
    )
    .unwrap();

    let known = known_module_names(dir.path());
    assert!(
        module_known_but_unresolved(&known, "nvm"),
        "a module declared under modules/ is known, even though it is not part of the active profile"
    );
    assert!(
        !module_known_but_unresolved(&known, "no-such-module"),
        "a name naming nothing on disk or in the lockfile is not known"
    );
}

#[test]
fn an_invalid_module_is_known_and_hides_no_other() {
    let dir = tempfile::tempdir().unwrap();
    for (name, body) in [
        (
            "nvm",
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: nvm\nspec: {}\n",
        ),
        ("broken", "kind: Module\n"),
    ] {
        let module_dir = dir.path().join("modules").join(name);
        std::fs::create_dir_all(&module_dir).unwrap();
        std::fs::write(module_dir.join("module.yaml"), body).unwrap();
    }
    assert_eq!(
        known_module_names(dir.path()),
        HashSet::from(["nvm".to_string(), "broken".to_string()])
    );
}

#[test]
fn known_module_names_is_empty_when_config_dir_has_no_modules_at_all() {
    assert!(known_module_names(Path::new("/nonexistent-config")).is_empty());
}

// -----------------------------------------------------------------------
// filter_plan zero-match token accounting — the warning every
// `--skip`/`--only` token that matched nothing pushes into `Plan.warnings`,
// and the `bool` return `apply.rs`/`plan.rs` fold into
// `ScopeReport.filter_miss`.
// -----------------------------------------------------------------------

#[test]
fn filter_plan_zero_match_skip_token_alerts_and_reports_a_miss() {
    let mut plan = make_plan(vec![(PhaseName::Files, vec![file_create("/etc/foo")])]);
    let (printer, _buf) = Printer::for_test();
    let missed = filter_plan(
        &mut plan,
        &["no-such-owner".to_string()],
        &[],
        None,
        &printer,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );

    assert!(
        missed,
        "a token that matched zero actions must report a miss"
    );
    assert!(
        plan.warnings
            .iter()
            .any(|w| w.contains("`--skip no-such-owner` matched no actions in this plan")),
        "expected the zero-match warning naming the token verbatim, got:\n{:?}",
        plan.warnings
    );
    assert!(
        plan.warnings
            .iter()
            .any(|w| w.contains("owners present: profile:test")),
        "expected the owner-token hint naming what the plan actually held, got:\n{:?}",
        plan.warnings
    );
    // The file action itself never matched "no-such-owner", so it survives.
    assert_eq!(plan.phases[0].action_count(), 1);
}

#[test]
fn filter_plan_zero_match_only_token_naming_a_known_unresolved_module_hints_the_module_flag() {
    let dir = tempfile::tempdir().unwrap();
    let module_dir = dir.path().join("modules").join("nvm");
    std::fs::create_dir_all(&module_dir).unwrap();
    std::fs::write(
        module_dir.join("module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: nvm\nspec: {}\n",
    )
    .unwrap();

    let mut plan = make_plan(vec![(PhaseName::Files, vec![file_create("/etc/foo")])]);
    let (printer, _buf) = Printer::for_test();
    let known_modules = known_module_names(dir.path());
    let missed = filter_plan(
        &mut plan,
        &[],
        &["module:nvm".to_string()],
        None,
        &printer,
        &ProviderRegistry::new(),
        &known_modules,
    );

    assert!(missed);
    assert!(
        plan.warnings
            .iter()
            .any(|w| w.contains("`--only module:nvm` matched no actions in this plan")),
        "got:\n{:?}",
        plan.warnings
    );
    assert!(
        plan.warnings
            .iter()
            .any(|w| w.contains("to resolve a module outside the profile: --module nvm")),
        "a token naming a module cfgd already knows about (just not part of this run's graph) \
         must hint the way to bring it in, not the generic owner-token list, got:\n{:?}",
        plan.warnings
    );
    assert!(
        !plan.warnings.iter().any(|w| w.contains("owners present:")),
        "the module-specific hint replaces the generic one, got:\n{:?}",
        plan.warnings
    );
}

#[test]
fn filter_plan_a_token_that_matches_something_alerts_for_nothing() {
    let mut plan = make_plan(vec![(
        PhaseName::Files,
        vec![file_create("/etc/foo"), file_update("/etc/bar")],
    )]);
    let (printer, _buf) = Printer::for_test();
    let missed = filter_plan(
        &mut plan,
        &["files".to_string()],
        &[],
        None,
        &printer,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );

    assert!(!missed, "a token that matched every action is not a miss");
    assert!(
        !plan
            .warnings
            .iter()
            .any(|w| w.contains("matched no actions in this plan")),
        "a fully-matching token must not push the zero-match warning, got:\n{:?}",
        plan.warnings
    );
}

#[test]
fn filter_plan_zero_match_token_escapes_embedded_control_chars() {
    // A `--skip`/`--only` token is untrusted terminal input echoed verbatim
    // into a warning that lands on the terminal (via `ApplyRun::header`'s
    // `printer.alert`); an unescaped `\r` here would repaint or erase the
    // very line describing it.
    let mut plan = make_plan(vec![(PhaseName::Files, vec![file_create("/etc/foo")])]);
    let (printer, _buf) = Printer::for_test();
    let evil_token = "no-such-owner\r\x1b[2K";
    let missed = filter_plan(
        &mut plan,
        &[evil_token.to_string()],
        &[],
        None,
        &printer,
        &ProviderRegistry::new(),
        &std::collections::HashSet::new(),
    );

    assert!(missed);
    assert!(
        plan.warnings
            .iter()
            .any(|w| !w.contains('\r') && !w.contains('\x1b')),
        "the raw control bytes must not reach the warning text, got:\n{:?}",
        plan.warnings
    );
    assert!(
        plan.warnings
            .iter()
            .any(|w| w.contains(r"\x0d") && w.contains(r"\x1b")),
        "the control bytes must be rendered as visible \\xNN escapes, got:\n{:?}",
        plan.warnings
    );
}

/// A settled policy answers every conflict itself, so the sweep is seconds of
/// silent hashing between the plan and the Apply header. It renames the
/// Planning bar per owner, so the wait names what is being read.
#[test]
fn a_settled_conflict_sweep_narrates_the_owner_it_is_reading() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("src.conf");
    let target = tmp.path().join("live.conf");
    std::fs::write(&source, "from the module\n").unwrap();
    std::fs::write(&target, "hand written\n").unwrap();

    let state = StateStore::open_in_memory().unwrap();
    let (printer, drawn) = Printer::for_test_with_live_bars();
    let mut plan = module_deploy_plan(vec![module_copy_file(&source, &target)]);

    handle_unmanaged_file_targets(
        &mut plan,
        tmp.path(),
        tmp.path(),
        &state,
        &printer,
        true,
        OnConflict::Backup,
        &cfgd_core::effective::FileStrategies::with_default(FileStrategy::Symlink),
    )
    .unwrap();
    drop(printer);

    let out = cfgd_core::test_helpers::captured_text(&drawn);
    let label = sweep_label(&cfgd_core::reconciler::Owner::module("mymod"));
    assert!(
        out.contains(&label),
        "the planning bar must name the owner it is reading ({label}), got: {out}"
    );
}

/// An unsettled policy prompts per file, which is its own live indicator: an
/// animated bar cannot share the terminal with `inquire`.
#[test]
fn an_unsettled_conflict_sweep_opens_no_bar() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("src.conf");
    let target = tmp.path().join("live.conf");
    std::fs::write(&source, "from the module\n").unwrap();
    std::fs::write(&target, "hand written\n").unwrap();

    let state = StateStore::open_in_memory().unwrap();
    let (printer, drawn) = Printer::for_test_with_live_bars();
    let mut plan = module_deploy_plan(vec![module_copy_file(&source, &target)]);

    // No seeded answer: the prompt fails and the sweep falls back to Backup.
    handle_unmanaged_file_targets(
        &mut plan,
        tmp.path(),
        tmp.path(),
        &state,
        &printer,
        false,
        OnConflict::Ask,
        &cfgd_core::effective::FileStrategies::with_default(FileStrategy::Symlink),
    )
    .unwrap();
    drop(printer);

    let out = cfgd_core::test_helpers::captured_text(&drawn);
    let label = sweep_label(&cfgd_core::reconciler::Owner::module("mymod"));
    assert!(
        !out.contains(&label),
        "a prompting sweep must not animate a bar under the prompt ({label}), got: {out}"
    );
}
