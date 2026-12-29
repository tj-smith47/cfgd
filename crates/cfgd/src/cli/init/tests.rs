use super::*;
use cfgd_core::output::{Printer, PromptAnswer, Verbosity};
use cfgd_core::test_helpers::test_printer as quiet_printer;

/// The migration gate held off: these tests are about what init scaffolds
/// and applies, and the gate's own run inside init is exercised against the
/// real binary, where a state root is isolated per test.
fn inert_migration_gate() -> crate::cli::config_schema::GateInvocation<'static> {
    crate::cli::config_schema::GateInvocation {
        policy_override: Some(cfgd_schema::MigrationPolicy::Ignore),
        assume_yes: false,
        is_daemon: false,
        preview: false,
        diagnostic: false,
        state_dir: None,
        scope: cfgd_core::Scope::User,
    }
}

/// Drive `cmd_init` while holding the `PATH` read guard, on a host whose
/// `PATH` resolves `git`.
///
/// `cmd_init` resolves `git` from the process `PATH`, and when it cannot find
/// it, installs it through the first package manager this host has. One test in
/// this file empties `PATH` under the write guard, so a reader that skips the
/// read half sees that window and takes the install route. A host with no `git`
/// at all stops here on the assertion, before `cmd_init` can reach a real
/// manager.
fn cmd_init_guarded(printer: &Printer, args: &InitArgs<'_>) -> anyhow::Result<()> {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    assert!(
        cfgd_core::command_available("git"),
        "init tests need `git` on PATH: without it `cmd_init` would provision git \
         through this host's own package manager"
    );
    // No document: these tests drive init alone, and the answer `main`
    // would record after it is the gate's own subject elsewhere.
    let nowhere = tempfile::tempdir().unwrap();
    let startup = crate::cli::startup::StartupDocument::load(&nowhere.path().join("cfgd.yaml"));
    cmd_init(printer, &startup, args)
}

// `cmd_init` gates on `command_available("git")`; on a miss it tries to install
// git through a host package manager and calls `ExitCode::Error.exit()` when that
// fails, so losing the race against a concurrent test's empty-`PATH` window
// terminates the whole test binary, or installs a package. Only for a
// `cmd_init` call that reaches neither a clone nor workflow regeneration: those
// take the same lock internally and would deadlock beneath this guard.
fn git_resolution_guard() -> cfgd_core::test_helpers::SpawnEnvGuard {
    cfgd_core::test_helpers::path_env_read_guard()
}

// ─────────────────────────────────────────────────────
// ensure_config_file — used by profile switch and tests
// ─────────────────────────────────────────────────────

fn ensure_config_file(
    config_dir: &Path,
    config_path: &Path,
    profile_name: &str,
    from_url: Option<&str>,
    branch: &str,
    theme: Option<&str>,
) -> anyhow::Result<()> {
    if config_path.exists() {
        let contents = std::fs::read_to_string(config_path)?;
        let mut cfg = config::parse_config(&contents, config_path)?;
        if cfg.spec.profile.as_deref() != Some(profile_name) {
            cfg.spec.profile = Some(profile_name.to_string());
            let yaml = serde_yaml::to_string(&cfg)?;
            cfgd_core::atomic_write_str(config_path, &yaml)?;
        }
        return Ok(());
    }

    let name = config_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("my-config");

    let origin_section = if let Some(url) = from_url {
        format!(
            r#"  origin:
    type: Git
    url: {}
    branch: {}
"#,
            url, branch
        )
    } else {
        String::new()
    };

    let theme_value = theme.unwrap_or("default");

    let config_content = format!(
        r#"apiVersion: cfgd.io/v1alpha1
kind: Config
metadata:
  name: {}
spec:
  profile: {}
  theme: {}
  fileStrategy: Symlink
{}"#,
        name, profile_name, theme_value, origin_section
    );

    cfgd_core::atomic_write_str(config_path, &config_content)?;
    Ok(())
}

// ─────────────────────────────────────────────────────
// count_packages — used by profile display
// ─────────────────────────────────────────────────────

fn count_packages(spec: &config::ProfileSpec) -> usize {
    let mut count = 0;
    if let Some(ref pkgs) = spec.packages {
        if let Some(ref brew) = pkgs.brew {
            count += brew.formulae.len() + brew.casks.len();
        }
        if let Some(ref apt) = pkgs.apt {
            count += apt.packages.len();
        }
        if let Some(ref cargo) = pkgs.cargo {
            count += cargo.packages.len();
        }
        if let Some(ref npm) = pkgs.npm {
            count += npm.global.len();
        }
        count += pkgs.pipx.len();
        count += pkgs.dnf.len();
    }
    count
}

#[test]
fn scaffold_creates_structure() {
    let dir = tempfile::tempdir().unwrap();
    let printer = quiet_printer();

    scaffold(dir.path(), Some("test-config"), None, &printer).unwrap();

    assert!(dir.path().join("cfgd.yaml").exists());
    assert!(dir.path().join("profiles").is_dir());
    assert!(dir.path().join("modules").is_dir());
    assert!(!dir.path().join("files").exists());
    assert!(dir.path().join(".gitignore").exists());

    let contents = std::fs::read_to_string(dir.path().join("cfgd.yaml")).unwrap();
    assert_eq!(
        contents.lines().next().unwrap(),
        cfgd_core::config::schema_modeline(
            cfgd_core::config::SchemaDocKind::Config,
            env!("CARGO_PKG_VERSION")
        )
        .trim_end(),
        "scaffolded cfgd.yaml must start with the schema modeline"
    );
    assert!(contents.contains("name: test-config"));

    // Modeline is a YAML comment: the real loader must still accept the file.
    let cfg = config::load_config(&dir.path().join("cfgd.yaml")).unwrap();
    assert_eq!(cfg.metadata.name, "test-config");
}

#[cfg(unix)]
#[test]
fn scaffold_readonly_dir_yields_target_not_writable_with_path_and_hint_as_non_root() {
    use std::os::unix::fs::PermissionsExt;

    // Root bypasses mode bits; the 0o500 dir is writable to uid 0, so the probe
    // (correctly) reports it writable and this case cannot be exercised.
    if cfgd_core::is_root() {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    let printer = quiet_printer();

    let err = scaffold(dir.path(), Some("ro"), None, &printer)
        .expect_err("read-only dir must reject scaffolding");

    // The exit code resolves to the typed TargetNotWritable in the chain.
    let cfgd_err = err
        .downcast_ref::<cfgd_core::errors::CfgdError>()
        .expect("typed CfgdError in chain");
    assert!(matches!(
        cfgd_err,
        cfgd_core::errors::CfgdError::File(cfgd_core::errors::FileError::TargetNotWritable { .. })
    ));

    // The CliErrorMeta carries the path + chmod remediation hint.
    let meta = err
        .downcast_ref::<crate::cli::CliErrorMeta>()
        .expect("CliErrorMeta carrier");
    assert_eq!(meta.error_kind, "target_not_writable");
    assert!(
        meta.message.contains(&dir.path().display().to_string()),
        "message must name the path: {}",
        meta.message
    );
    assert!(
        meta.hints.iter().any(|h| h.text.contains("chmod u+w")),
        "expected a chmod remediation hint, got: {:?}",
        meta.hints
    );

    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn scaffold_with_theme() {
    let dir = tempfile::tempdir().unwrap();
    let printer = quiet_printer();

    scaffold(dir.path(), Some("themed"), Some("minimal"), &printer).unwrap();

    let contents = std::fs::read_to_string(dir.path().join("cfgd.yaml")).unwrap();
    assert!(contents.contains("name: themed"));
    assert!(contents.contains("theme: minimal"));
}

#[test]
fn scaffold_uses_dir_name_as_default() {
    let dir = tempfile::tempdir().unwrap();
    let printer = quiet_printer();

    scaffold(dir.path(), None, None, &printer).unwrap();

    let contents = std::fs::read_to_string(dir.path().join("cfgd.yaml")).unwrap();
    // Should use the tempdir name
    assert!(contents.contains("name:"));
}

#[test]
fn ensure_config_file_creates_new() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("cfgd.yaml");

    ensure_config_file(
        dir.path(),
        &config_path,
        "work",
        Some("https://github.com/test/init-cfg.git"),
        "master",
        None,
    )
    .unwrap();

    assert!(config_path.exists());
    let contents = std::fs::read_to_string(&config_path).unwrap();
    assert!(contents.contains("profile: work"));
    assert!(contents.contains("https://github.com/test/init-cfg.git"));
}

#[test]
fn ensure_config_file_updates_existing() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("cfgd.yaml");

    std::fs::write(
        &config_path,
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec:\n  profile: default\n",
    )
    .unwrap();

    ensure_config_file(dir.path(), &config_path, "work", None, "master", None).unwrap();

    let cfg = config::load_config(&config_path).unwrap();
    assert_eq!(cfg.spec.profile.as_deref(), Some("work"));
}

#[test]
fn ensure_config_file_no_update_if_same_profile() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("cfgd.yaml");

    let original = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec:\n  profile: default\n";
    std::fs::write(&config_path, original).unwrap();

    ensure_config_file(dir.path(), &config_path, "default", None, "master", None).unwrap();

    let contents = std::fs::read_to_string(&config_path).unwrap();
    assert_eq!(contents, original);
}

#[test]
fn ensure_config_file_with_branch_and_theme() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("cfgd.yaml");

    ensure_config_file(
        dir.path(),
        &config_path,
        "work",
        Some("https://github.com/test/cfg.git"),
        "develop",
        Some("minimal"),
    )
    .unwrap();

    let contents = std::fs::read_to_string(&config_path).unwrap();
    assert!(contents.contains("branch: develop"));
    assert!(contents.contains("theme: minimal"));
}

#[test]
fn count_packages_empty() {
    let spec = config::ProfileSpec::default();
    assert_eq!(count_packages(&spec), 0);
}

#[test]
fn count_packages_with_various() {
    let spec = config::ProfileSpec {
        packages: Some(config::PackagesSpec {
            brew: Some(config::BrewSpec {
                formulae: vec!["rg".into(), "fd".into()],
                casks: vec!["firefox".into()],
                ..Default::default()
            }),
            cargo: Some(config::CargoSpec {
                file: None,
                packages: vec!["bat".into()],
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(count_packages(&spec), 4);
}

#[test]
fn profile_switch_via_config_update() {
    let dir = tempfile::tempdir().unwrap();
    let profiles_dir = dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(
        profiles_dir.join("work.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: work\nspec:\n  env: []\n",
    )
    .unwrap();

    let config_path = dir.path().join("cfgd.yaml");
    std::fs::write(
        &config_path,
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec:\n  profile: default\n",
    )
    .unwrap();

    ensure_config_file(dir.path(), &config_path, "work", None, "master", None).unwrap();

    let cfg = config::load_config(&config_path).unwrap();
    assert_eq!(cfg.spec.profile.as_deref(), Some("work"));
}

#[test]
fn regenerate_workflow_empty_repo() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
    std::fs::create_dir_all(dir.path().join("modules")).unwrap();

    let printer = quiet_printer();
    regenerate_workflow(dir.path(), &printer).unwrap();

    // No profiles or modules → no workflow generated
    assert!(
        !dir.path()
            .join(".github/workflows/cfgd-release.yml")
            .exists()
    );
}

#[test]
fn regenerate_workflow_with_profile() {
    let dir = tempfile::tempdir().unwrap();
    let profiles_dir = dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::create_dir_all(dir.path().join("modules")).unwrap();
    std::fs::write(
        profiles_dir.join("base.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec: {}\n",
    )
    .unwrap();

    let printer = quiet_printer();
    regenerate_workflow(dir.path(), &printer).unwrap();

    let workflow = dir.path().join(".github/workflows/cfgd-release.yml");
    assert!(workflow.exists());
    let contents = std::fs::read_to_string(&workflow).unwrap();
    assert!(contents.contains("base"));
}

#[cfg(unix)]
#[test]
fn init_warns_of_a_link_target_the_workflow_cannot_track() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("modules/a")).unwrap();
    std::fs::write(
        dir.path().join("modules/a/module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: a\nspec: {}\n",
    )
    .unwrap();
    std::os::unix::fs::symlink("nowhere", dir.path().join("modules/a/gone")).unwrap();
    let state = tempfile::tempdir().unwrap();
    let (printer, cap) = Printer::for_test_doc();
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: Some(dir.path().to_str().unwrap()),
        from: None,
        branch: None,
        name: Some("linked"),
        apply: false,
        dry_run: false,
        yes: false,
        install_daemon: false,
        theme: None,
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &[],
        cache_dir: None,
        state_dir: Some(state.path()),
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };
    cmd_init_guarded(&printer, &args).unwrap();
    drop(printer);
    let line = "Changes to the target of link 'modules/a/gone' will not tag a release: \
                the target does not exist";
    assert_eq!(cap.human().matches(line).count(), 1, "{}", cap.human());
}

#[test]
fn scaffold_includes_default_theme() {
    let dir = tempfile::tempdir().unwrap();
    let printer = quiet_printer();

    scaffold(dir.path(), Some("test"), None, &printer).unwrap();
    let cfg = config::load_config(&dir.path().join("cfgd.yaml")).unwrap();
    assert_eq!(cfg.spec.theme().unwrap().name, "default");
}

#[test]
fn scaffold_with_custom_theme() {
    let dir = tempfile::tempdir().unwrap();
    let printer = quiet_printer();

    scaffold(dir.path(), Some("test"), Some("minimal"), &printer).unwrap();
    let cfg = config::load_config(&dir.path().join("cfgd.yaml")).unwrap();
    assert_eq!(cfg.spec.theme().unwrap().name, "minimal");
}

#[test]
fn pick_profile_single_profile() {
    let dir = tempfile::tempdir().unwrap();
    let profiles_dir = dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(
        profiles_dir.join("base.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec: {}\n",
    )
    .unwrap();

    let printer = quiet_printer();
    let result = pick_profile(&profiles_dir, &printer).unwrap();
    assert_eq!(result, "base");
}

#[test]
fn pick_profile_divergent_metadata_name_yields_resolvable_stem() {
    let dir = tempfile::tempdir().unwrap();
    let profiles_dir = dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(
        profiles_dir.join("work.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: other\nspec: {}\n",
    )
    .unwrap();

    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let result = pick_profile(&profiles_dir, &printer).unwrap();
    assert_eq!(
        result, "work",
        "picker must yield the stem find_profile_path resolves, not metadata.name"
    );
    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        out.contains("metadata.name 'other'") && out.contains("using 'work'"),
        "picker path must surface the divergence warn; got: {out:?}"
    );
}

#[test]
fn pick_profile_no_profiles_errors() {
    let dir = tempfile::tempdir().unwrap();
    let profiles_dir = dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();

    let printer = quiet_printer();
    let err = pick_profile(&profiles_dir, &printer).unwrap_err();
    assert!(
        err.to_string().contains("No profiles found"),
        "should report no profiles, got: {err}"
    );
}

#[test]
fn pick_profile_multi_lists_options_and_propagates_prompt_error() {
    // Multiple profiles → pick_profile must (a) emit the "Available Profiles"
    // subheader, (b) emit one info line per profile in 1-based numbered form,
    // (c) call prompt_text. With a JSON-format printer, prompt_text Errs in
    // non-interactive tests, so the function returns that Err — confirming
    // that the multi-profile branch wires through to prompt_text.
    let dir = tempfile::tempdir().unwrap();
    let profiles_dir = dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    for stem in ["alpha", "bravo"] {
        std::fs::write(
            profiles_dir.join(format!("{stem}.yaml")),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: {stem}\nspec: {{}}\n"
            ),
        )
        .unwrap();
    }

    // Capture the human surface (section + bullets) on one run, then re-run
    // under structured-format to force prompt_text into its non-interactive
    // refusal — pins both halves of the multi-profile path: the enumerator
    // emits the section, then prompt_text Errs deterministically.
    let (printer, cap) = Printer::for_test_doc();
    let _ = pick_profile(&profiles_dir, &printer);
    drop(printer);
    let captured = cap.human();
    assert!(
        captured.contains("Available Profiles"),
        "section header must fire on multi-profile path: {captured}"
    );
    assert!(
        captured.contains("1. alpha") && captured.contains("2. bravo"),
        "each profile must be enumerated 1-based on its own bullet: {captured}"
    );

    let json_printer = Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json).0;
    let err = pick_profile(&profiles_dir, &json_printer)
        .expect_err("a JSON run has nobody to pick a profile");
    let meta = err
        .downcast_ref::<crate::cli::error::CliErrorMeta>()
        .expect("a typed refusal");
    assert_eq!(meta.error_kind, "missing_argument");
    assert_eq!(meta.extras["hint"], "pass --apply-profile <name>");
    assert_eq!(
        meta.extras["available"],
        serde_json::json!(["alpha", "bravo"])
    );
}

#[test]
fn pick_profile_no_dir_errors() {
    let dir = tempfile::tempdir().unwrap();
    let profiles_dir = dir.path().join("profiles");
    // Don't create the dir

    let printer = quiet_printer();
    let err = pick_profile(&profiles_dir, &printer).unwrap_err();
    assert!(
        err.to_string().contains("No profiles directory"),
        "should report missing dir, got: {err}"
    );
}

#[test]
fn is_clonable_source_detects_urls() {
    assert!(is_clonable_source("https://github.com/user/repo").unwrap());
    assert!(is_clonable_source("http://github.com/user/repo").unwrap());
    assert!(is_clonable_source("git@github.com:user/repo.git").unwrap());
    assert!(is_clonable_source("ssh://git@github.com/user/repo").unwrap());
    assert!(is_clonable_source("git://github.com/user/repo").unwrap());
    assert!(is_clonable_source("/some/local/path.git").unwrap());
}

#[test]
fn is_clonable_source_detects_local_git_repo() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    assert!(is_clonable_source(&dir.path().display().to_string()).unwrap());
}

#[test]
fn is_clonable_source_rejects_plain_paths() {
    assert!(!is_clonable_source("/home/user/config").unwrap());
    assert!(!is_clonable_source("~/my-config").unwrap());
    assert!(!is_clonable_source("./relative/path").unwrap());
    assert!(!is_clonable_source("config").unwrap());
}

// ─── --from resolution — GitHub shorthand vs existing path ─────────────────

#[test]
#[serial_test::serial]
fn is_clonable_source_classifies_file_urls_without_reading_the_env_gate() {
    // `is_git_source` gates `file://` behind CFGD_ALLOW_LOCAL_SOURCES, which any
    // other test in this binary may have set. `--from` must classify the same way
    // either way, or the answer depends on unrelated tests.
    for allow in [Some("1"), None] {
        let _guard = match allow {
            Some(v) => cfgd_core::test_helpers::EnvVarGuard::set(
                cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV,
                v,
            ),
            None => {
                cfgd_core::test_helpers::EnvVarGuard::unset(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV)
            }
        };
        assert!(
            is_clonable_source("file:///srv/git/config").unwrap(),
            "file:// must be clonable with CFGD_ALLOW_LOCAL_SOURCES={allow:?}"
        );
    }
}

#[test]
fn expanded_shorthand_is_a_clonable_source() {
    // The two halves have to agree: a resolved shorthand is what `resolve_from`
    // then hands to `is_clonable_source`, and a URL it refused would be treated
    // as a local path that does not exist.
    assert!(
        is_clonable_source(&cfgd_core::resolve_repo_reference("acme/config").unwrap()).unwrap()
    );
}

#[test]
#[serial_test::serial]
fn resolve_from_keeps_an_existing_relative_config_dir_as_a_path() {
    let dir = tempfile::tempdir().unwrap();
    let _cwd = cfgd_core::test_helpers::CwdGuard::set(dir.path()).expect("cwd guard");
    let nested = dir.path().join("acme").join("config");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(
        nested.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec: {}\n",
    )
    .unwrap();

    let printer = quiet_printer();
    let resolved = resolve_from("acme/config", None, None, &printer)
        .expect("an existing relative config dir resolves to itself");
    assert_eq!(
        resolved,
        Path::new("acme/config"),
        "a relative path that exists must be used as-is, never cloned from GitHub"
    );
}

#[test]
fn resolve_from_local_path_with_config() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec: {}\n",
    )
    .unwrap();

    let printer = quiet_printer();
    let result = resolve_from(&dir.path().display().to_string(), None, None, &printer);
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), dir.path());
}

#[test]
fn resolve_from_local_path_missing_config_errors() {
    let dir = tempfile::tempdir().unwrap();
    // No cfgd.yaml

    let printer = quiet_printer();
    let result = resolve_from(&dir.path().display().to_string(), None, None, &printer);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("No cfgd.yaml"));
}

#[test]
fn resolve_from_nonexistent_path_errors() {
    let dir = tempfile::tempdir().unwrap();
    let nonexistent = dir.path().join("does-not-exist");
    let printer = quiet_printer();
    let result = resolve_from(&nonexistent.display().to_string(), None, None, &printer);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("does not exist"));
}

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn check_prerequisites_returns_true_when_git_available() {
    // Both arms are driven from a probe PATH. Read off the host, the
    // git-is-missing arm — the one that prints the install hint a first-run
    // user actually needs — never executes anywhere cfgd is developed or
    // tested, so nothing would notice it breaking.
    let _path_lock = cfgd_core::test_helpers::path_env_mutation_guard();
    let _dirs = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
    let _paths = cfgd_core::test_helpers::CommandPathMemoTtlGuard::always_expired();
    let _avail = cfgd_core::test_helpers::AvailabilityMemoTtlGuard::always_expired();
    // A manager answers available from its own install prefix as well as from
    // PATH, so the missing-git arm below would otherwise put this host's real
    // package manager to work installing git.
    let _managers = cfgd_core::test_helpers::NoHostManagers::pinned_missing();

    {
        let _probe = cfgd_core::test_helpers::ProbePath::containing(&["git"]);
        let printer = quiet_printer();
        assert!(check_prerequisites(&printer), "git resolves");
    }

    let _empty = cfgd_core::test_helpers::EnvVarGuard::set("PATH", "");
    let printer = quiet_printer();
    assert!(!check_prerequisites(&printer), "no git, no prerequisites");
}

#[test]
fn cmd_init_scaffolds_local_directory() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("my-config");
    std::fs::create_dir_all(&target).unwrap();

    let printer = quiet_printer();
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: Some(target.to_str().unwrap()),
        from: None,
        branch: None,
        name: Some("test-init"),
        apply: false,
        dry_run: false,
        yes: false,
        install_daemon: false,
        theme: None,
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &[],
        cache_dir: None,
        state_dir: None,
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };

    let result = cmd_init_guarded(&printer, &args);
    assert!(result.is_ok(), "cmd_init failed: {:?}", result.err());

    // Verify scaffolded files exist and have expected content
    let cfg = std::fs::read_to_string(target.join("cfgd.yaml")).unwrap();
    assert!(
        cfg.contains("name: test-init"),
        "cfgd.yaml should contain the name"
    );
    assert!(
        cfg.contains("cfgd.io/v1alpha1"),
        "cfgd.yaml should have apiVersion"
    );
    assert!(target.join("profiles").is_dir());
    assert!(target.join("modules").is_dir());
    let gitignore = std::fs::read_to_string(target.join(".gitignore")).unwrap();
    assert!(
        gitignore.contains("!cfgd.yaml"),
        ".gitignore should allow cfgd.yaml"
    );
    assert!(target.join("README.md").exists());

    // Verify git repo was initialized
    assert!(target.join(".git").exists());
}

#[test]
fn cmd_init_skips_if_already_initialized() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("existing");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(
        target.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: existing\nspec: {}\n",
    )
    .unwrap();

    let printer = quiet_printer();
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: Some(target.to_str().unwrap()),
        from: None,
        branch: None,
        name: None,
        apply: false,
        dry_run: false,
        yes: false,
        install_daemon: false,
        theme: None,
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &[],
        cache_dir: None,
        state_dir: None,
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };

    let result = cmd_init_guarded(&printer, &args);
    assert!(result.is_ok());
    // cfgd.yaml should be unchanged (not overwritten)
    let contents = std::fs::read_to_string(target.join("cfgd.yaml")).unwrap();
    assert!(contents.contains("name: existing"));
}

#[test]
fn cmd_init_creates_directory_if_missing() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("new-config");
    assert!(!target.exists());

    let printer = quiet_printer();
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: Some(target.to_str().unwrap()),
        from: None,
        branch: None,
        name: Some("fresh"),
        apply: false,
        dry_run: false,
        yes: false,
        install_daemon: false,
        theme: Some("minimal"),
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &[],
        cache_dir: None,
        state_dir: None,
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };

    let result = cmd_init_guarded(&printer, &args);
    assert!(result.is_ok(), "cmd_init failed: {:?}", result.err());
    assert!(target.exists());
    assert!(target.join("cfgd.yaml").exists());

    let contents = std::fs::read_to_string(target.join("cfgd.yaml")).unwrap();
    assert!(contents.contains("theme: minimal"));
}

#[test]
fn clone_into_local_repo() {
    let dir = tempfile::tempdir().unwrap();

    // Create a source repo with a commit
    let origin = dir.path().join("origin");
    let repo = git2::Repository::init(&origin).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    std::fs::write(
        origin.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec: {}\n",
    )
    .unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new("cfgd.yaml")).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();

    let target = dir.path().join("clone");
    std::fs::create_dir_all(&target).unwrap();

    let (printer, cap) = Printer::for_test_doc();
    clone_into(&target, &origin.display().to_string(), None, &printer).unwrap();

    assert!(target.join(".git").exists(), "should create .git directory");
    let cfg = std::fs::read_to_string(target.join("cfgd.yaml")).unwrap();
    assert!(
        cfg.contains("name: test"),
        "cloned cfgd.yaml should contain the name"
    );

    drop(printer);
    let output = cap.human();
    assert!(output.contains("Cloned"), "should report successful clone");
}

#[test]
fn clone_into_skips_if_already_cloned() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("clone");
    std::fs::create_dir_all(target.join(".git")).unwrap();

    let (printer, cap) = Printer::for_test_doc();
    // Should return Ok without actually cloning
    clone_into(&target, "https://example.com/nonexistent", None, &printer).unwrap();

    drop(printer);
    let output = cap.human();
    assert!(
        output.contains("Skipped clone into"),
        "should report the clone was skipped, got: {output}"
    );
    // A bare `.git` directory is no repository, so neither fact can be read and
    // the row says only what it knows — it never invents the requested URL.
    assert!(
        !output.contains("https://example.com/nonexistent"),
        "the skip arm must not echo the URL it did not clone, got: {output}"
    );
}

#[test]
fn resolve_from_git_source_local_repo() {
    let dir = tempfile::tempdir().unwrap();

    // Create a source repo
    let origin = dir.path().join("origin");
    let repo = git2::Repository::init(&origin).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    std::fs::write(
        origin.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec: {}\n",
    )
    .unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new("cfgd.yaml")).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();

    let target = dir.path().join("target");
    let printer = quiet_printer();
    let result =
        resolve_from(&origin.display().to_string(), Some(&target), None, &printer).unwrap();

    assert_eq!(result, target, "should return the target path");
    let cfg = std::fs::read_to_string(target.join("cfgd.yaml")).unwrap();
    assert!(
        cfg.contains("name: test"),
        "cloned cfgd.yaml should have the source content"
    );
}

#[test]
fn resolve_from_already_initialized_git_source() {
    let dir = tempfile::tempdir().unwrap();

    // Create target with existing cfgd.yaml
    let target = dir.path().join("already-init");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(
        target.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec: {}\n",
    )
    .unwrap();

    let printer = quiet_printer();
    // Using a git URL (https://) triggers the git source path
    let result = resolve_from(
        "https://example.com/repo.git",
        Some(&target),
        None,
        &printer,
    );
    assert!(result.is_ok());
    // Should return the target path without re-cloning
    assert_eq!(result.unwrap(), target);
}

#[test]
fn scaffold_creates_readme_with_name() {
    let dir = tempfile::tempdir().unwrap();
    let printer = quiet_printer();

    scaffold(dir.path(), Some("my-dotfiles"), None, &printer).unwrap();

    let readme = std::fs::read_to_string(dir.path().join("README.md")).unwrap();
    assert!(
        readme.contains("my-dotfiles"),
        "README should contain the config name"
    );
}

#[test]
fn scaffold_creates_gitignore() {
    let dir = tempfile::tempdir().unwrap();
    let printer = quiet_printer();

    scaffold(dir.path(), Some("test"), None, &printer).unwrap();

    let gitignore = std::fs::read_to_string(dir.path().join(".gitignore")).unwrap();
    assert!(gitignore.contains("!cfgd.yaml"));
    assert!(gitignore.contains("!profiles/"));
    assert!(gitignore.contains("!modules/"));
}

#[test]
fn scaffold_creates_workflow() {
    let dir = tempfile::tempdir().unwrap();
    let printer = quiet_printer();

    scaffold(dir.path(), Some("test"), None, &printer).unwrap();

    let workflow_path = dir.path().join(".github/workflows/cfgd-release.yml");
    let workflow = std::fs::read_to_string(&workflow_path).unwrap();
    assert!(workflow.contains("cfgd"), "workflow should reference cfgd");
}

#[test]
fn cmd_init_with_from_local_path() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(
        source.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: source\nspec: {}\n",
    )
    .unwrap();

    let (printer, cap) = Printer::for_test_doc();
    let source_str = source.display().to_string();
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: None,
        from: Some(&source_str),
        branch: None,
        name: None,
        apply: false,
        dry_run: false,
        yes: false,
        install_daemon: false,
        theme: None,
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &[],
        cache_dir: None,
        state_dir: None,
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };

    cmd_init_guarded(&printer, &args).unwrap();

    drop(printer);
    let output = cap.human();
    assert!(
        output.contains("Initialize") || output.contains("Initialized"),
        "should show init header, got: {output}"
    );
}

#[test]
#[serial_test::serial]
fn cmd_init_apply_module_prices_the_package_it_installs() {
    // `cfgd init --apply-module` plans, so its install action is rendered AND
    // persisted with the version its manager quoted — the same string the
    // module's packages_hash folds. Planning over unpriced modules stores a
    // hash over empty versions that the next `cfgd apply` then rewrites for a
    // module nobody changed. No snapshot binary covers this command.
    let _pm_guard =
        crate::cli::registry::PackageManagerFactoryGuard::hermetic_native_quoting_versions();
    let dir = tempfile::tempdir().unwrap();
    let _home = cfgd_core::with_test_home_guard(dir.path());
    let target = dir.path().join("config");
    let module_dir = target.join("modules").join("priced-init-mod");
    std::fs::create_dir_all(&module_dir).unwrap();
    // A package name no other test shares: the version memo is keyed by
    // (manager, package) for the whole process.
    std::fs::write(
        module_dir.join("module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: priced-init-mod\nspec:\n  packages:\n    - name: qp4-init-tool\n",
    )
    .unwrap();

    let state_dir = dir.path().join("state");
    let cache_dir = dir.path().join("cache");
    let (printer, cap) = Printer::for_test_at(Verbosity::Normal);
    let target_str = target.display().to_string();
    let modules = ["priced-init-mod".to_string()];
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: Some(&target_str),
        from: None,
        branch: None,
        name: Some("priced-init"),
        apply: false,
        dry_run: false,
        yes: true,
        install_daemon: false,
        theme: None,
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &modules,
        cache_dir: Some(&cache_dir),
        state_dir: Some(&state_dir),
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };

    cmd_init_guarded(&printer, &args).expect("init with a module apply must succeed");
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&cap);
    assert!(
        output.contains(&format!("({})", crate::cli::registry::FAKE_NATIVE_VERSION)),
        "the install action must carry the version its manager quoted: {output}"
    );
}

/// `cfgd init --apply-module` over a bare `- name: <tool>` that another
/// available manager already holds plans NO install and still reports the
/// machine converged: the resolver reads the run's own package context, so
/// init's `Success` and the next `cfgd apply`'s plan are one picture. Before
/// this, init resolved the entry to the platform default (which held nothing),
/// reported Success over a plan it never priced, and the on-camera apply that
/// followed installed the tool through apt for 79s and re-ran every postApply
/// hook.
#[test]
#[serial_test::serial]
fn cmd_init_apply_module_leaves_a_tool_another_manager_holds_alone() {
    let _pm_guard =
        crate::cli::registry::PackageManagerFactoryGuard::hermetic_native_beside_a_brew_holding_a_tool();
    let dir = tempfile::tempdir().unwrap();
    let _home = cfgd_core::with_test_home_guard(dir.path());
    let target = dir.path().join("config");
    let module_dir = target.join("modules").join("held-init-mod");
    std::fs::create_dir_all(&module_dir).unwrap();
    std::fs::write(
        module_dir.join("module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: held-init-mod\nspec:\n  packages:\n    - name: __HELD__\n"
            .replace("__HELD__", crate::cli::registry::HELD_BY_BREW),
    )
    .unwrap();

    let state_dir = dir.path().join("state");
    let cache_dir = dir.path().join("cache");
    let (printer, cap) = Printer::for_test_at(Verbosity::Normal);
    let target_str = target.display().to_string();
    let modules = ["held-init-mod".to_string()];
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: Some(&target_str),
        from: None,
        branch: None,
        name: Some("held-init"),
        apply: false,
        dry_run: false,
        yes: true,
        install_daemon: false,
        theme: None,
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &modules,
        cache_dir: Some(&cache_dir),
        state_dir: Some(&state_dir),
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };

    cmd_init_guarded(&printer, &args).expect("init with a module apply must succeed");
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&cap);
    assert!(
        !output.contains(&format!("install {}", crate::cli::registry::HELD_BY_BREW)),
        "a tool brew already holds is not installed through the native manager: {output}"
    );
    assert!(
        output.contains("Initialized"),
        "init still reports the machine initialized: {output}"
    );
}

#[test]
#[serial_test::serial]
fn cmd_init_apply_profile_with_a_module_prices_the_package_it_installs() {
    // The sibling of the test above: naming a profile alongside the module
    // takes `cfgd init`'s OTHER apply path, which builds its own resolved
    // modules and plans over them. Both paths render and persist the same
    // description, so both fill — one covered path would leave the other free
    // to drift.
    let _pm_guard =
        crate::cli::registry::PackageManagerFactoryGuard::hermetic_native_quoting_versions();
    let dir = tempfile::tempdir().unwrap();
    let _home = cfgd_core::with_test_home_guard(dir.path());
    let target = dir.path().join("config");
    let module_dir = target.join("modules").join("priced-profile-mod");
    std::fs::create_dir_all(&module_dir).unwrap();
    std::fs::write(
        module_dir.join("module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: priced-profile-mod\nspec:\n  packages:\n    - name: qp4-profile-tool\n",
    )
    .unwrap();
    std::fs::create_dir_all(target.join("profiles")).unwrap();
    std::fs::write(
        target.join("profiles").join("default.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules:\n    - priced-profile-mod\n",
    )
    .unwrap();

    let state_dir = dir.path().join("state");
    let cache_dir = dir.path().join("cache");
    let (printer, cap) = Printer::for_test_at(Verbosity::Normal);
    let target_str = target.display().to_string();
    let modules = ["priced-profile-mod".to_string()];
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: Some(&target_str),
        from: None,
        branch: None,
        name: Some("priced-profile-init"),
        apply: false,
        dry_run: false,
        yes: true,
        install_daemon: false,
        theme: None,
        apply_profile: Some("default"),
        host_profile: None,
        daemon_profile: None,
        apply_modules: &modules,
        cache_dir: Some(&cache_dir),
        state_dir: Some(&state_dir),
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };

    cmd_init_guarded(&printer, &args).expect("init with a profile apply must succeed");
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&cap);
    assert!(
        output.contains(&format!("({})", crate::cli::registry::FAKE_NATIVE_VERSION)),
        "the install action must carry the version its manager quoted: {output}"
    );
}

/// `init --apply-module <bogus>` (module-only path, no `--apply-profile`)
/// must be the SAME typed `not_found` error `cfgd apply --module <bogus>`
/// resolves to (exit 6), not a bare `anyhow::bail!` string (exit 1) — the two
/// are documented siblings and must never diverge on what a missing name
/// reports.
#[test]
fn cmd_init_apply_module_only_unknown_module_is_a_typed_not_found_error() {
    let dir = tempfile::tempdir().unwrap();
    let _home = cfgd_core::with_test_home_guard(dir.path());
    let target = dir.path().join("config");
    std::fs::create_dir_all(target.join("modules")).unwrap();

    let state_dir = dir.path().join("state");
    let cache_dir = dir.path().join("cache");
    let (printer, _cap) = Printer::for_test_at(Verbosity::Normal);
    let target_str = target.display().to_string();
    let modules = ["no-such-module".to_string()];
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: Some(&target_str),
        from: None,
        branch: None,
        name: Some("bogus-module-init"),
        apply: false,
        dry_run: false,
        yes: true,
        install_daemon: false,
        theme: None,
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &modules,
        cache_dir: Some(&cache_dir),
        state_dir: Some(&state_dir),
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };

    let err = cmd_init_guarded(&printer, &args).unwrap_err();
    let meta = err
        .downcast_ref::<crate::cli::CliErrorMeta>()
        .expect("an unknown --apply-module name must carry the typed not_found CliErrorMeta");
    assert_eq!(meta.error_kind, "not_found");
    assert_eq!(meta.name, "no-such-module");
    assert_eq!(
        cfgd_core::exit::exit_code_for_error(
            err.downcast_ref::<cfgd_core::errors::CfgdError>()
                .expect("the typed ModuleError::NotFound survives the CliErrorMeta wrap")
        ),
        cfgd_core::exit::ExitCode::NotFound,
        "must be exit 6, the same as `cfgd apply --module <bogus>`"
    );
}

/// The profile+`--apply-module` path's sibling of the test above: an unknown
/// `--apply-module` name must fail the same typed way whether or not
/// `--apply-profile` is also given.
#[test]
fn cmd_init_apply_profile_with_unknown_module_is_a_typed_not_found_error() {
    let dir = tempfile::tempdir().unwrap();
    let _home = cfgd_core::with_test_home_guard(dir.path());
    let target = dir.path().join("config");
    std::fs::create_dir_all(target.join("modules")).unwrap();
    std::fs::create_dir_all(target.join("profiles")).unwrap();
    std::fs::write(
        target.join("profiles").join("default.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec: {}\n",
    )
    .unwrap();

    let state_dir = dir.path().join("state");
    let cache_dir = dir.path().join("cache");
    let (printer, _cap) = Printer::for_test_at(Verbosity::Normal);
    let target_str = target.display().to_string();
    let modules = ["no-such-module".to_string()];
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: Some(&target_str),
        from: None,
        branch: None,
        name: Some("bogus-module-profile-init"),
        apply: false,
        dry_run: false,
        yes: true,
        install_daemon: false,
        theme: None,
        apply_profile: Some("default"),
        host_profile: None,
        daemon_profile: None,
        apply_modules: &modules,
        cache_dir: Some(&cache_dir),
        state_dir: Some(&state_dir),
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };

    let err = cmd_init_guarded(&printer, &args).unwrap_err();
    let meta = err
        .downcast_ref::<crate::cli::CliErrorMeta>()
        .expect("an unknown --apply-module name must carry the typed not_found CliErrorMeta");
    assert_eq!(meta.error_kind, "not_found");
    assert_eq!(meta.name, "no-such-module");
}

#[test]
fn ensure_config_file_creates_without_origin() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("cfgd.yaml");

    ensure_config_file(dir.path(), &config_path, "default", None, "master", None).unwrap();

    let contents = std::fs::read_to_string(&config_path).unwrap();
    assert!(contents.contains("profile: default"));
    // No origin section when from_url is None
    assert!(!contents.contains("origin:"));
}

#[test]
fn count_packages_npm_and_pipx() {
    let spec = config::ProfileSpec {
        packages: Some(config::PackagesSpec {
            npm: Some(config::NpmSpec {
                global: vec!["prettier".into(), "eslint".into()],
                ..Default::default()
            }),
            pipx: vec!["black".into()],
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(count_packages(&spec), 3);
}

#[test]
fn count_packages_dnf() {
    let spec = config::ProfileSpec {
        packages: Some(config::PackagesSpec {
            dnf: vec!["vim".into(), "tmux".into()],
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(count_packages(&spec), 2);
}

// ─── cmd_init — scaffold to new directory ──────────────────

#[test]
fn cmd_init_scaffold_to_new_dir() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("new-config");

    let (printer, cap) = Printer::for_test_doc();
    let target_str = target.display().to_string();
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: Some(&target_str),
        from: None,
        branch: None,
        name: Some("my-machine"),
        apply: false,
        dry_run: false,
        yes: false,
        install_daemon: false,
        theme: None,
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &[],
        cache_dir: None,
        state_dir: None,
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };

    cmd_init_guarded(&printer, &args).unwrap();

    // Verify scaffolded structure
    assert!(target.join("cfgd.yaml").exists(), "should create cfgd.yaml");
    assert!(target.join("profiles").exists(), "should create profiles/");
    assert!(target.join("modules").exists(), "should create modules/");
    assert!(
        target.join(".gitignore").exists(),
        "should create .gitignore"
    );

    let config = std::fs::read_to_string(target.join("cfgd.yaml")).unwrap();
    assert!(
        config.contains("my-machine"),
        "config should contain the name, got: {config}"
    );

    drop(printer);
    let output = cap.human();
    assert!(
        output.contains("Initialized"),
        "should show init success, got: {output}"
    );
}

#[test]
fn cmd_init_already_initialized() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("existing");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(
        target.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: existing\nspec: {}\n",
    )
    .unwrap();

    let (printer, cap) = Printer::for_test_doc();
    let target_str = target.display().to_string();
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: Some(&target_str),
        from: None,
        branch: None,
        name: None,
        apply: false,
        dry_run: false,
        yes: false,
        install_daemon: false,
        theme: None,
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &[],
        cache_dir: None,
        state_dir: None,
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };

    cmd_init_guarded(&printer, &args).unwrap();

    drop(printer);
    let output = cap.human();
    assert!(
        output.contains("Already initialized"),
        "should report already initialized, got: {output}"
    );
}

#[test]
fn cmd_init_with_theme() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("themed");

    let printer = quiet_printer();
    let target_str = target.display().to_string();
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: Some(&target_str),
        from: None,
        branch: None,
        name: None,
        apply: false,
        dry_run: false,
        yes: false,
        install_daemon: false,
        theme: Some("nord"),
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &[],
        cache_dir: None,
        state_dir: None,
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };

    cmd_init_guarded(&printer, &args).unwrap();

    let config = std::fs::read_to_string(target.join("cfgd.yaml")).unwrap();
    assert!(
        config.contains("nord"),
        "config should contain the theme, got: {config}"
    );
}

// ─── resolve_from — local path variants ────────────────────

#[test]
fn resolve_from_local_path_valid() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec: {}\n",
    )
    .unwrap();

    let printer = quiet_printer();
    let result = resolve_from(&dir.path().display().to_string(), None, None, &printer).unwrap();
    assert_eq!(result, dir.path());
}

/// A plain `--from` directory carrying `cfgd.toml` is a config repository
/// the same as one carrying `cfgd.yaml`.
#[test]
fn resolve_from_local_path_holding_cfgd_toml_is_a_config_repo() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("cfgd.toml"),
        "apiVersion = \"cfgd.io/v1alpha1\"\nkind = \"Config\"\n\n[metadata]\nname = \"test\"\n\n[spec]\n",
    )
    .unwrap();

    let printer = quiet_printer();
    let result = resolve_from(&dir.path().display().to_string(), None, None, &printer).unwrap();
    assert_eq!(result, dir.path());
}

/// Which document a `--from` run reads once the source is in place: a plain
/// directory's own, a clone's under either default name, and a `--config`
/// naming another file kept as written.
#[test]
fn a_from_run_reads_the_document_its_source_put_in_place() {
    let dest = tempfile::tempdir().unwrap();
    std::fs::write(dest.path().join("cfgd.toml"), "").unwrap();
    let toml = dest.path().join("cfgd.toml");
    let named_yaml = dest.path().join("cfgd.yaml");
    let custom = dest.path().join("custom.yaml");
    let plain = dest.path().display().to_string();
    let clone = "https://example.invalid/you/config.git";

    assert_eq!(
        super::source::from_run_config(&plain, &named_yaml, dest.path()).unwrap(),
        toml
    );
    assert_eq!(
        super::source::from_run_config(clone, &named_yaml, dest.path()).unwrap(),
        toml
    );
    assert_eq!(
        super::source::from_run_config(clone, &custom, dest.path()).unwrap(),
        custom
    );
}

#[test]
fn resolve_from_local_path_no_config_fails() {
    let dir = tempfile::tempdir().unwrap();
    let printer = quiet_printer();

    let err = resolve_from(&dir.path().display().to_string(), None, None, &printer).unwrap_err();
    assert!(
        err.to_string().contains("No cfgd.yaml"),
        "should report missing cfgd.yaml, got: {err}"
    );
}

#[test]
fn resolve_from_nonexistent_path_fails() {
    let printer = quiet_printer();
    let err = resolve_from("/nonexistent/path/xyz", None, None, &printer).unwrap_err();
    assert!(
        err.to_string().contains("does not exist"),
        "should report path does not exist, got: {err}"
    );
}

// ─── is_clonable_source — comprehensive coverage ────────────────

#[test]
fn is_clonable_source_https() {
    assert!(is_clonable_source("https://github.com/user/repo").unwrap());
    assert!(is_clonable_source("https://github.com/user/repo.git").unwrap());
}

#[test]
fn is_clonable_source_ssh() {
    assert!(is_clonable_source("ssh://git@github.com/user/repo").unwrap());
    assert!(is_clonable_source("git@github.com:user/repo.git").unwrap());
}

#[test]
fn is_clonable_source_git_protocol() {
    assert!(is_clonable_source("git://github.com/user/repo").unwrap());
}

#[test]
fn is_clonable_source_dot_git_suffix() {
    assert!(is_clonable_source("anything.git").unwrap());
}

#[test]
fn is_clonable_source_local_plain_dir_not_git() {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        !is_clonable_source(&dir.path().display().to_string()).unwrap(),
        "plain directory without .git should not be a git source"
    );
}

#[test]
fn is_clonable_source_local_git_repo() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".git")).unwrap();
    assert!(
        is_clonable_source(&dir.path().display().to_string()).unwrap(),
        "directory with .git should be a git source"
    );
}

// ─── scaffold — content verification ───────────────────────

#[test]
fn scaffold_gitignore_content() {
    let dir = tempfile::tempdir().unwrap();
    let printer = quiet_printer();

    scaffold(dir.path(), Some("test"), None, &printer).unwrap();

    let gitignore = std::fs::read_to_string(dir.path().join(".gitignore")).unwrap();
    assert!(
        gitignore.contains("!profiles/**"),
        "should unignore profiles"
    );
    assert!(gitignore.contains("!modules/**"), "should unignore modules");
    assert!(gitignore.contains("!.github/"), "should unignore .github");
}

#[test]
fn scaffold_config_content() {
    let dir = tempfile::tempdir().unwrap();
    let printer = quiet_printer();

    scaffold(dir.path(), Some("my-dots"), Some("catppuccin"), &printer).unwrap();

    let config = std::fs::read_to_string(dir.path().join("cfgd.yaml")).unwrap();
    assert!(config.contains("my-dots"), "should use custom name");
    assert!(config.contains("catppuccin"), "should use custom theme");
    assert!(
        config.contains("Symlink"),
        "should set default file strategy"
    );
}

#[test]
fn scaffold_uses_dir_name_when_no_name() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("cool-dotfiles");
    std::fs::create_dir_all(&target).unwrap();
    let printer = quiet_printer();

    scaffold(&target, None, None, &printer).unwrap();

    let config = std::fs::read_to_string(target.join("cfgd.yaml")).unwrap();
    assert!(
        config.contains("cool-dotfiles"),
        "should use directory name, got: {config}"
    );
}

// ─── pick_profile — edge cases ─────────────────────────────

#[test]
fn pick_profile_single_profile_auto_selects() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path()).unwrap();
    std::fs::write(
        dir.path().join("default.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec: {}\n",
    )
    .unwrap();

    let (printer, cap) = Printer::for_test_doc();
    let result = pick_profile(dir.path(), &printer).unwrap();
    assert_eq!(result, "default");

    drop(printer);
    let output = cap.human();
    assert!(
        output.contains("Using only available profile: default"),
        "should auto-select single profile, got: {output}"
    );
}

#[test]
fn pick_profile_no_dir_fails() {
    let dir = tempfile::tempdir().unwrap();
    let nonexistent = dir.path().join("nope");
    let printer = quiet_printer();

    let err = pick_profile(&nonexistent, &printer).unwrap_err();
    assert!(
        err.to_string().contains("No profiles directory"),
        "should report no profiles dir, got: {err}"
    );
}

#[test]
fn pick_profile_empty_dir_fails() {
    let dir = tempfile::tempdir().unwrap();
    let printer = quiet_printer();

    let err = pick_profile(dir.path(), &printer).unwrap_err();
    assert!(
        err.to_string().contains("No profiles found"),
        "should report no profiles, got: {err}"
    );
}

// ─── regenerate_workflow ────────────────────────────────────

#[test]
fn regenerate_workflow_skips_empty() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
    std::fs::create_dir_all(dir.path().join("modules")).unwrap();
    let printer = quiet_printer();

    regenerate_workflow(dir.path(), &printer).unwrap();

    // No workflow should be generated for empty project
    assert!(
        !dir.path()
            .join(".github/workflows/cfgd-release.yml")
            .exists(),
        "should not create workflow for empty project"
    );
}

#[test]
fn regenerate_workflow_creates_for_content() {
    let dir = tempfile::tempdir().unwrap();
    let profiles_dir = dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(
        profiles_dir.join("default.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec: {}\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("modules")).unwrap();

    let printer = quiet_printer();
    regenerate_workflow(dir.path(), &printer).unwrap();

    let workflow_path = dir.path().join(".github/workflows/cfgd-release.yml");
    assert!(workflow_path.exists(), "should create workflow");
    let content = std::fs::read_to_string(&workflow_path).unwrap();
    assert!(content.contains("cfgd"), "workflow should reference cfgd");
}

// ─── ensure_config_file — branch and origin ────────────────

#[test]
fn ensure_config_file_with_origin() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("cfgd.yaml");

    ensure_config_file(
        dir.path(),
        &config_path,
        "work",
        Some("https://github.com/team/config"),
        "main",
        None,
    )
    .unwrap();

    let contents = std::fs::read_to_string(&config_path).unwrap();
    assert!(contents.contains("profile: work"), "should set profile");
    assert!(
        contents.contains("origin:"),
        "should have origin section for git URL"
    );
    assert!(
        contents.contains("https://github.com/team/config"),
        "should contain the URL"
    );
    assert!(
        contents.contains("branch: main"),
        "should contain the branch"
    );
}

#[test]
fn ensure_config_file_with_theme() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("cfgd.yaml");

    ensure_config_file(
        dir.path(),
        &config_path,
        "default",
        None,
        "master",
        Some("dracula"),
    )
    .unwrap();

    let contents = std::fs::read_to_string(&config_path).unwrap();
    assert!(
        contents.contains("dracula"),
        "should use custom theme, got: {contents}"
    );
}

// ─── count_packages — additional cases ─────────────────────

#[test]
fn count_packages_no_packages_spec() {
    let spec = config::ProfileSpec {
        packages: None,
        ..Default::default()
    };
    assert_eq!(count_packages(&spec), 0);
}

#[test]
fn count_packages_brew_formulae_and_casks() {
    let spec = config::ProfileSpec {
        packages: Some(config::PackagesSpec {
            brew: Some(config::BrewSpec {
                file: None,
                taps: vec![],
                formulae: vec!["curl".into(), "vim".into()],
                casks: vec!["firefox".into()],
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(count_packages(&spec), 3);
}

#[test]
fn count_packages_apt_and_cargo() {
    let spec = config::ProfileSpec {
        packages: Some(config::PackagesSpec {
            apt: Some(config::AptSpec {
                packages: vec!["build-essential".into()],
                ..Default::default()
            }),
            cargo: Some(config::CargoSpec {
                file: None,
                packages: vec!["ripgrep".into(), "fd-find".into()],
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(count_packages(&spec), 3);
}

// ─── is_clonable_source — additional edge cases ────────────────────

#[test]
fn is_clonable_source_http_url() {
    assert!(is_clonable_source("http://internal.host/repo").unwrap());
}

#[test]
fn is_clonable_source_empty_string() {
    assert!(!is_clonable_source("").unwrap());
}

#[test]
fn is_clonable_source_relative_path_not_git() {
    assert!(!is_clonable_source("relative/path").unwrap());
}

#[test]
fn is_clonable_source_dot_git_middle_not_matched_as_suffix() {
    // Only .git at the END matters
    assert!(!is_clonable_source("something.github").unwrap());
}

#[test]
fn is_clonable_source_bare_name_not_git() {
    assert!(!is_clonable_source("myconfig").unwrap());
}

#[test]
fn is_clonable_source_file_ending_in_dot_git() {
    assert!(is_clonable_source("file:///path/to/repo.git").unwrap());
}

// ─── resolve_from — additional cases ──────────────────────────

#[test]
fn resolve_from_local_path_returns_canonicalized_path() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec: {}\n",
    )
    .unwrap();

    let printer = quiet_printer();
    let result = resolve_from(&dir.path().display().to_string(), None, None, &printer).unwrap();
    // The result should be a valid path containing cfgd.yaml
    assert!(result.join("cfgd.yaml").exists());
}

#[test]
fn resolve_from_git_source_with_target_creates_dir() {
    let dir = tempfile::tempdir().unwrap();

    // Create a source repo
    let origin = dir.path().join("origin");
    let repo = git2::Repository::init(&origin).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    std::fs::write(
        origin.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec: {}\n",
    )
    .unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new("cfgd.yaml")).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();

    let target = dir.path().join("new-target");
    assert!(!target.exists());

    let printer = quiet_printer();
    let result =
        resolve_from(&origin.display().to_string(), Some(&target), None, &printer).unwrap();

    assert_eq!(result, target);
    assert!(target.join("cfgd.yaml").exists());
}

// ─── scaffold — idempotency and content ───────────────────────

#[test]
fn scaffold_config_has_api_version() {
    let dir = tempfile::tempdir().unwrap();
    let printer = quiet_printer();
    scaffold(dir.path(), Some("my-cfg"), None, &printer).unwrap();

    let config = std::fs::read_to_string(dir.path().join("cfgd.yaml")).unwrap();
    assert!(
        config.contains("apiVersion: cfgd.io/v1alpha1"),
        "config should have apiVersion"
    );
    assert!(
        config.contains("kind: Config"),
        "config should have kind: Config"
    );
    assert!(
        config.contains("fileStrategy: Symlink"),
        "config should set default file strategy"
    );
}

/// The config init scaffolds is aligned to the build that scaffolded it: the
/// migration gate init runs over it finds nothing to ask, so a new user is
/// never asked to add fields to a file cfgd wrote a moment ago.
#[test]
fn scaffold_config_declares_every_field_this_build_reads() {
    for theme in [None, Some("dracula")] {
        let dir = tempfile::tempdir().unwrap();
        let printer = quiet_printer();
        scaffold(dir.path(), Some("my-cfg"), theme, &printer).unwrap();

        let path = dir.path().join("cfgd.yaml");
        let on_disk = std::fs::read_to_string(&path).unwrap();
        let cfg = cfgd_core::config::parse_config(&on_disk, &path).unwrap();
        let pending = crate::cli::config_schema::pending_alignment(&cfg, &on_disk, &path);
        assert!(
            pending.keys.is_empty(),
            "theme {theme:?}: the scaffold leaves {:?} for the gate to ask about",
            pending.keys
        );
    }
}

#[test]
fn scaffold_readme_contains_structure_docs() {
    let dir = tempfile::tempdir().unwrap();
    let printer = quiet_printer();
    scaffold(dir.path(), Some("documented"), None, &printer).unwrap();

    let readme = std::fs::read_to_string(dir.path().join("README.md")).unwrap();
    assert!(
        readme.contains("profiles/"),
        "README should mention profiles"
    );
    assert!(readme.contains("modules/"), "README should mention modules");
    assert!(
        readme.contains("cfgd.yaml"),
        "README should mention cfgd.yaml"
    );
    assert!(
        readme.contains("documented"),
        "README should contain the config name"
    );
}

// ─── cmd_init — flag combinations ─────────────────────────────

#[test]
fn cmd_init_with_name_overrides_dir_name() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("generic-dir");

    let printer = quiet_printer();
    let target_str = target.display().to_string();
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: Some(&target_str),
        from: None,
        branch: None,
        name: Some("my-awesome-config"),
        apply: false,
        dry_run: false,
        yes: false,
        install_daemon: false,
        theme: None,
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &[],
        cache_dir: None,
        state_dir: None,
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };

    cmd_init_guarded(&printer, &args).unwrap();

    let config = std::fs::read_to_string(target.join("cfgd.yaml")).unwrap();
    assert!(
        config.contains("my-awesome-config"),
        "config should use the explicit name, not the dir name, got: {config}"
    );
}

#[test]
fn cmd_init_creates_git_repo() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("git-init-test");

    let printer = quiet_printer();
    let target_str = target.display().to_string();
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: Some(&target_str),
        from: None,
        branch: None,
        name: Some("test"),
        apply: false,
        dry_run: false,
        yes: false,
        install_daemon: false,
        theme: None,
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &[],
        cache_dir: None,
        state_dir: None,
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };

    cmd_init_guarded(&printer, &args).unwrap();

    assert!(
        target.join(".git").exists(),
        "cmd_init should create a .git directory"
    );
    // Verify it's a valid git repo
    let repo = git2::Repository::open(&target);
    assert!(repo.is_ok(), "should be a valid git repository");
}

#[test]
fn cmd_init_with_theme_and_name_together() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("combo-test");

    let printer = quiet_printer();
    let target_str = target.display().to_string();
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: Some(&target_str),
        from: None,
        branch: None,
        name: Some("my-workstation"),
        apply: false,
        dry_run: false,
        yes: false,
        install_daemon: false,
        theme: Some("catppuccin"),
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &[],
        cache_dir: None,
        state_dir: None,
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };

    cmd_init_guarded(&printer, &args).unwrap();

    let config = std::fs::read_to_string(target.join("cfgd.yaml")).unwrap();
    assert!(
        config.contains("my-workstation"),
        "config should have the name"
    );
    assert!(
        config.contains("catppuccin"),
        "config should have the theme"
    );
}

// ─── apply_plan — dry run and empty plan ─────────────────────

#[test]
fn apply_plan_empty_plan_reports_nothing_to_do() {
    let dir = tempfile::tempdir().unwrap();
    let (printer, cap) = Printer::for_test_doc();

    let registry = super::build_registry_with_config(None);
    // Isolate the state store under the tempdir so parallel tests don't
    // contend on the shared default state database (SQLite lock contention
    // manifests as 'database is locked' on slower filesystems, e.g. macOS).
    let store = super::open_state_store(Some(dir.path()), cfgd_core::Scope::User).unwrap();
    let reconciler = cfgd_core::reconciler::Reconciler::new(&registry, &store);
    let resolved = config::ResolvedProfile {
        layers: Vec::new(),
        merged: config::MergedProfile::default(),
    };

    let mut plan = cfgd_core::reconciler::Plan {
        phases: Vec::new(),
        warnings: Vec::new(),
    };
    let result = apply_plan(
        &mut plan,
        reconciler,
        &resolved,
        &[],
        dir.path(),
        ApplyPlanOpts {
            document: &config::config_document_in(dir.path()),
            cache_dir: None,
            declared_sources: &[],
            sources: &[],
            dry_run: false,
            yes: false,
            state_dir: None,
            scope: cfgd_core::Scope::User,
            profile: None,
            profile_reason: None,
            state: &store,
            on_conflict: crate::cli::OnConflict::Ask,
            default_strategy: cfgd_core::config::FileStrategy::Symlink,
            module_cache: dir.path(),
            registries: &[],
        },
        &printer,
    );
    assert!(result.is_ok());

    drop(printer);
    let output = cap.human();
    // The exact shared string, not a substring of one spelling: `init --apply`
    // and `apply` must render one verdict, so a reworded copy here is a bug.
    assert!(
        output.contains(cfgd_core::reconciler::MSG_NOTHING_TO_DO),
        "should report the shared nothing-to-do verdict for an empty plan, got: {output}"
    );
}

/// `cfgd init --apply` sweeps the module cache only when the config it
/// scaffolded owns this machine's state store, as `cfgd apply` does. A config
/// in another directory with no `--state-dir` does not list what the machine's
/// own config reads, so a stale registry clone and a pinned tree another
/// config's lock names both stay; with `--state-dir` the same run removes them.
/// A dry run removes nothing even when its config owns the store.
#[test]
fn init_apply_sweeps_the_module_cache_only_for_a_config_that_owns_the_store() {
    for (owns, dry_run) in [(false, false), (true, false), (true, true)] {
        let swept = owns && !dry_run;
        let dir = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let (registry_clone, pinned_tree) =
            cfgd_core::test_helpers::plant_unread_module_trees(cache.path());
        let (printer, _cap) = Printer::for_test_doc();
        let registry = super::build_registry_with_config(None);
        let store = super::open_state_store(Some(dir.path()), cfgd_core::Scope::User).unwrap();
        let reconciler = cfgd_core::reconciler::Reconciler::new(&registry, &store);
        let resolved = config::ResolvedProfile {
            layers: Vec::new(),
            merged: config::MergedProfile::default(),
        };
        let mut plan = cfgd_core::reconciler::Plan {
            phases: Vec::new(),
            warnings: Vec::new(),
        };
        apply_plan(
            &mut plan,
            reconciler,
            &resolved,
            &[],
            dir.path(),
            ApplyPlanOpts {
                document: &config::config_document_in(dir.path()),
                cache_dir: None,
                declared_sources: &[],
                sources: &[],
                dry_run,
                yes: true,
                state_dir: owns.then_some(dir.path()),
                scope: cfgd_core::Scope::User,
                profile: None,
                profile_reason: None,
                state: &store,
                on_conflict: crate::cli::OnConflict::Ask,
                default_strategy: cfgd_core::config::FileStrategy::Symlink,
                module_cache: cache.path(),
                registries: &[],
            },
            &printer,
        )
        .unwrap();
        assert_eq!(
            registry_clone.exists(),
            !swept,
            "owns the store: {owns}, dry run: {dry_run}; the stale registry clone"
        );
        assert_eq!(
            pinned_tree.exists(),
            !swept,
            "owns the store: {owns}, dry run: {dry_run}; the pinned tree nothing here reads"
        );
    }
}

// ─── ensure_dir_writable — nonexistent path early return ─────

#[test]
fn ensure_dir_writable_nonexistent_path_returns_ok() {
    // A path that does not yet exist is treated as writable-by-creation: the
    // caller (create_dir_all) governs whether it can actually be made, not this
    // probe.  The early-return at line ~553 must fire and return Ok without
    // touching the filesystem.
    let dir = tempfile::tempdir().unwrap();
    let absent = dir.path().join("does-not-exist");
    assert!(
        !absent.exists(),
        "precondition: path must not exist before the call"
    );
    let result = ensure_dir_writable(&absent);
    assert!(
        result.is_ok(),
        "nonexistent path must yield Ok (early return): {result:?}"
    );
    assert!(
        !absent.exists(),
        "ensure_dir_writable must not create the missing path"
    );
}

// ─── check_prerequisites — git availability ──────────────────

#[cfg(unix)]
#[test]
#[serial_test::serial]
fn check_prerequisites_with_test_printer() {
    let _path_lock = cfgd_core::test_helpers::path_env_mutation_guard();
    let _dirs = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
    // The memos outlive the empty-PATH window they were filled outside of, so
    // a sibling's probe would answer "brew is available" here and cfgd would
    // spawn it.
    let _paths = cfgd_core::test_helpers::CommandPathMemoTtlGuard::always_expired();
    let _avail = cfgd_core::test_helpers::AvailabilityMemoTtlGuard::always_expired();
    // A manager answers available from its own install prefix as well as from
    // PATH, so an emptied PATH alone would still leave one for cfgd to spawn.
    let _managers = cfgd_core::test_helpers::NoHostManagers::pinned_missing();

    {
        let _probe = cfgd_core::test_helpers::ProbePath::containing(&["git"]);
        let (printer, cap) = Printer::for_test_doc();
        let result = check_prerequisites(&printer);
        drop(printer);
        assert!(result, "should return true when git available");
        assert!(
            !cap.human().contains("not installed"),
            "should not show error when git is available"
        );
    }

    let _empty = cfgd_core::test_helpers::EnvVarGuard::set("PATH", "");
    let (printer, cap) = Printer::for_test_doc();
    let result = check_prerequisites(&printer);
    drop(printer);
    let output = cap.human();
    assert!(!result, "should return false when git unavailable");
    assert!(
        output.contains("Git is not installed"),
        "should show error when git is missing, got: {output}"
    );
    assert!(
        output.contains("apt"),
        "with no manager to install git the refusal names the ones that would have: \
         {output}"
    );
}

/// git missing at `cfgd init` is a machine cfgd can repair, so it installs it
/// rather than ending on an install hint the reader has to carry out.
///
/// `init` names no other tool: its whole prerequisite is the git it clones and
/// commits with.
#[cfg(unix)]
#[test]
#[serial_test::serial]
fn check_prerequisites_installs_git_through_the_tool_table() {
    let _path_lock = cfgd_core::test_helpers::path_env_mutation_guard();
    let _dirs = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
    let _paths = cfgd_core::test_helpers::CommandPathMemoTtlGuard::always_expired();
    let _avail = cfgd_core::test_helpers::AvailabilityMemoTtlGuard::always_expired();
    // Every other manager is pinned missing first, so the shim below is the
    // only thing on this host `provision_tool` can reach.
    let _managers = cfgd_core::test_helpers::NoHostManagers::pinned_missing();
    let shim = cfgd_core::test_helpers::ToolShim::install(crate::seams::BREW_BIN_ENV, 0, "", "");
    let _empty = cfgd_core::test_helpers::EnvVarGuard::set("PATH", "");

    let (printer, cap) = Printer::for_test_doc();
    let result = check_prerequisites(&printer);
    drop(printer);

    let argv = shim.argv_log();
    assert!(
        argv.lines().any(|l| l == "install git"),
        "brew is the one manager this host can reach, and the table names `git` as its \
         package: {argv}"
    );
    let output = cap.human();
    assert!(
        !result,
        "the shimmed install lands no binary, so the probe after it still fails: {output}"
    );
    assert!(
        output.contains("still not on PATH after brew installed git"),
        "and the refusal says the install ran and did not land it: {output}"
    );
}

// ─── ensure_config_file — edge cases ─────────────────────────

#[test]
fn ensure_config_file_preserves_other_fields_on_profile_update() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("cfgd.yaml");

    // Write a config with extra fields
    let original = r#"apiVersion: cfgd.io/v1alpha1
kind: Config
metadata:
  name: my-config
spec:
  profile: old-profile
  fileStrategy: Symlink
"#;
    std::fs::write(&config_path, original).unwrap();

    ensure_config_file(
        dir.path(),
        &config_path,
        "new-profile",
        None,
        "master",
        None,
    )
    .unwrap();

    let cfg = config::load_config(&config_path).unwrap();
    assert_eq!(
        cfg.spec.profile.as_deref(),
        Some("new-profile"),
        "profile should be updated"
    );
    assert_eq!(cfg.metadata.name, "my-config", "name should be preserved");
}

// ─── regenerate_workflow — with modules ──────────────────────

#[test]
fn regenerate_workflow_with_modules_and_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let profiles_dir = dir.path().join("profiles");
    let modules_dir = dir.path().join("modules");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::create_dir_all(&modules_dir).unwrap();

    // Create a profile
    std::fs::write(
        profiles_dir.join("work.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: work\nspec: {}\n",
    )
    .unwrap();

    // Create a module directory
    let mod_dir = modules_dir.join("git");
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(
        mod_dir.join("module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: git\nspec: {}\n",
    )
    .unwrap();

    let printer = quiet_printer();
    regenerate_workflow(dir.path(), &printer).unwrap();

    let workflow_path = dir.path().join(".github/workflows/cfgd-release.yml");
    assert!(workflow_path.exists(), "should create workflow");
    let content = std::fs::read_to_string(&workflow_path).unwrap();
    assert!(
        content.contains("work") || content.contains("git"),
        "workflow should reference profiles or modules, got: {content}"
    );
}

// ─── count_packages — all managers at once ───────────────────

#[test]
fn count_packages_all_managers_combined() {
    let spec = config::ProfileSpec {
        packages: Some(config::PackagesSpec {
            brew: Some(config::BrewSpec {
                formulae: vec!["git".into()],
                casks: vec!["iterm2".into()],
                ..Default::default()
            }),
            apt: Some(config::AptSpec {
                packages: vec!["vim".into()],
                ..Default::default()
            }),
            cargo: Some(config::CargoSpec {
                file: None,
                packages: vec!["bat".into()],
            }),
            npm: Some(config::NpmSpec {
                global: vec!["prettier".into()],
                ..Default::default()
            }),
            pipx: vec!["black".into()],
            dnf: vec!["tmux".into()],
            ..Default::default()
        }),
        ..Default::default()
    };
    // brew: 1 formula + 1 cask = 2, apt: 1, cargo: 1, npm: 1, pipx: 1, dnf: 1 = 7
    assert_eq!(count_packages(&spec), 7);
}

// ─── cmd_init — from local path ──────────────────────────────

#[test]
fn cmd_init_from_local_path_uses_source_dir() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("local-source");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(
        source.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: local\nspec: {}\n",
    )
    .unwrap();
    // Create profiles/modules so workflow step doesn't fail
    std::fs::create_dir_all(source.join("profiles")).unwrap();
    std::fs::create_dir_all(source.join("modules")).unwrap();

    let (printer, cap) = Printer::for_test_doc();
    let source_str = source.display().to_string();
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: None,
        from: Some(&source_str),
        branch: None,
        name: None,
        apply: false,
        dry_run: false,
        yes: false,
        install_daemon: false,
        theme: None,
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &[],
        cache_dir: None,
        state_dir: None,
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };

    cmd_init_guarded(&printer, &args).unwrap();

    drop(printer);
    let output = cap.human();
    // The init should succeed and reference the source path
    assert!(
        output.contains("Initialize")
            || output.contains("Initialized")
            || output.contains("Already"),
        "should show init output, got: {output}"
    );
}

// --- clone_into tests ---

/// A clone over the network is made with a depth and holds the default branch
/// alone, so any other branch is fetched into it and stays followed.
#[test]
fn a_branch_a_shallow_clone_does_not_hold_is_fetched() {
    let bare = cfgd_core::test_helpers::BareGitRepo::builder()
        .commit("first", &[("cfgd.yaml", "default\n")])
        .branch("dev", &[("cfgd.yaml", "dev\n")])
        .build();
    let tmp = tempfile::tempdir().unwrap();
    let clone = tmp.path().join("clone");
    let git = |args: &[&str]| cfgd_core::test_helpers::fixture_git(tmp.path(), args);
    let at = clone.display().to_string();
    git(&["clone", "--depth=1", &bare.url(), &at]);
    let held = git(&["-C", &at, "branch", "--remotes"]);
    assert!(!held.contains("origin/dev"), "{held}");

    super::source::check_out_branch(&clone, &bare.url(), Some("dev")).unwrap();
    assert_eq!(git(&["-C", &at, "status", "-sb"]), "## dev...origin/dev");
    let config = std::fs::read_to_string(clone.join("cfgd.yaml")).unwrap();
    assert_eq!(config.trim_end(), "dev");
    let followed = git(&["-C", &at, "config", "--get-all", "remote.origin.fetch"]);
    assert!(followed.contains("refs/heads/dev"), "{followed}");

    let err = super::source::check_out_branch(&clone, &bare.url(), Some("nope")).unwrap_err();
    assert!(err.to_string().contains("'nope' not found"), "{err}");
    let kind = |err: &anyhow::Error| {
        err.downcast_ref::<crate::cli::error::CliErrorMeta>()
            .map(|meta| meta.error_kind.clone())
    };
    assert_eq!(kind(&err).as_deref(), Some("not_found"), "{err}");

    // Nothing says whether a remote that does not answer holds the branch.
    let url = bare.url();
    drop(bare);
    let err = super::source::check_out_branch(&clone, &url, Some("other")).unwrap_err();
    assert_eq!(kind(&err).as_deref(), Some("clone_failed"), "{err}");
    let said = err.to_string();
    assert!(
        said.contains("Failed to fetch branch 'other': ") && !said.contains("not found in remote"),
        "{said}"
    );
}

#[test]
fn clone_into_skips_existing_git_dir() {
    let dir = tempfile::tempdir().unwrap();

    // Create a repo to serve as the target that already has .git
    let target = dir.path().join("already-cloned");
    git2::Repository::init(&target).unwrap();

    let (printer, cap) = Printer::for_test_doc();
    clone_into(&target, "https://example.com/repo.git", None, &printer).unwrap();

    drop(printer);
    let output = cap.human();
    assert!(
        output.contains("Skipped clone into"),
        "should report the clone was skipped, got: {output}"
    );
}

/// The surface that MINTS the checkout every later surface reports on names
/// which origin it is, and at which revision — on the arm that creates it AND
/// on the arms that find one already there. `Cloned to <dir>` named only the
/// directory cfgd itself had chosen, so the one row about where the machine's
/// config comes from carried no fact the reader could not have predicted; and
/// its sibling `Repository already exists at <dir>, skipping clone` reported on
/// a directory that may hold an entirely different remote without ever saying
/// which.
#[test]
fn every_checkout_creating_verb_names_its_source_and_revision() {
    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("origin");
    let repo = git2::Repository::init(&origin).unwrap();
    std::fs::write(
        origin.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1
",
    )
    .unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new("cfgd.yaml")).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let sig = git2::Signature::now("t", "t@example.com").unwrap();
    let head = repo
        .commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap()
        .to_string();
    let short = cfgd_core::short_commit(&head).to_string();
    let url = origin.display().to_string();

    let target = dir.path().join("clone");
    let (printer, cap) = Printer::for_test_doc();
    clone_into(&target, &url, None, &printer).unwrap();
    drop(printer);
    let created = cap.human();
    assert!(
        created.contains(&url) && created.contains(&short),
        "the creating row names its origin and its revision, got: {created}"
    );

    // The same checkout, found rather than made: the facts come off the
    // repository that is really there, not off the argument.
    let (printer, cap) = Printer::for_test_doc();
    clone_into(
        &target,
        "https://example.com/some-other-repo.git",
        None,
        &printer,
    )
    .unwrap();
    drop(printer);
    let found = cap.human();
    assert!(
        found.contains(&url) && found.contains(&short),
        "the found row names the checkout's own origin and revision, got: {found}"
    );
    assert!(
        !found.contains("some-other-repo"),
        "the found row must not echo the URL it did not clone, got: {found}"
    );

    // And the third arm, which declines even to look at `--from`.
    let (printer, cap) = Printer::for_test_doc();
    super::source::resolve_from(&url, Some(&target), None, &printer).unwrap();
    drop(printer);
    let initialized = cap.human();
    assert!(
        initialized.contains("Already initialized at") && initialized.contains(&short),
        "an already-initialized directory names the revision it holds, got: {initialized}"
    );
}

// --- sign_with_ssh tests ---

#[test]
#[serial_test::serial]
fn sign_with_ssh_bails_when_ssh_keygen_unavailable() {
    // Route the ssh-keygen seam at a nonexistent path so the availability
    // check fails deterministically on every OS — including Windows, where a
    // real `ssh-keygen -Y sign` blocks on a console passphrase prompt no
    // amount of stdin redirection can defeat. Mirrors the CFGD_COSIGN_BIN
    // "/nonexistent" idiom used across the module tests.
    let _g = cfgd_core::test_helpers::EnvVarGuard::set(
        cfgd_core::CFGD_SSH_KEYGEN_BIN_ENV,
        "/nonexistent/ssh-keygen",
    );
    let result = sign_with_ssh("test-nonce", "/nonexistent/key");
    assert!(result.is_err(), "must error when ssh-keygen is unavailable");
}

#[test]
#[cfg(unix)]
fn sign_with_ssh_fails_on_invalid_key_when_keygen_present() {
    // On Unix a real `ssh-keygen -Y sign` against a missing key errors fast
    // (no console-prompt block), so this exercises the real binary's failure.
    // Skipped on Windows, where the console prompt would hang — that path is
    // covered by the seam-based unavailable test above.
    if !cfgd_core::command_available("ssh-keygen") {
        cfgd_core::test_helpers::report_skip("ssh-keygen is not installed");
        return;
    }
    let result = sign_with_ssh("test-nonce", "/nonexistent/key");
    assert!(result.is_err(), "should fail with nonexistent key file");
}

#[test]
#[serial_test::serial]
#[cfg(unix)]
fn sign_with_ssh_does_not_hang_when_key_prompts_on_stdin() {
    // Regression: `ssh-keygen -Y sign` prompts on stdin for the passphrase of
    // an encrypted/missing private key. When stdin was inherited, a headless
    // enroll (no tty) hung forever on that prompt. The fix closes the child's
    // stdin so the prompt hits EOF. A fake `ssh-keygen` that blocks reading
    // stdin (`cat`) stands in for the prompt: with stdin closed it returns at
    // EOF; without the fix it would block until the test timed out.
    let tmp = tempfile::tempdir().unwrap();
    let fake = tmp.path().join("ssh-keygen");
    std::fs::write(&fake, b"#!/bin/sh\ncat > /dev/null\nexit 1\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    // The stand-in reads stdin to standing still, so it is reached through the
    // seam rather than through `PATH`: the signing call runs on a worker
    // thread, and the `PATH` window is exclusive to the thread that opened it.
    let _seam = cfgd_core::test_helpers::EnvVarGuard::set(
        cfgd_core::CFGD_SSH_KEYGEN_BIN_ENV,
        fake.to_str().expect("shim path must be valid UTF-8"),
    );

    // Run the signing call on a worker thread and assert it returns promptly.
    // If stdin were inherited, `cat` would block and the recv would time out —
    // turning the production hang into a deterministic test failure here.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = sign_with_ssh("nonce", "/nonexistent/id_ed25519");
        let _ = tx.send(result.is_err());
    });
    match rx.recv_timeout(std::time::Duration::from_secs(15)) {
        Ok(is_err) => assert!(is_err, "signing against a fake key must return an error"),
        Err(_) => panic!("sign_with_ssh hung on an interactive stdin prompt — stdin not closed"),
    }
}

// --- sign_with_gpg tests ---

#[test]
#[serial_test::serial]
fn sign_with_gpg_requires_gpg() {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    if !cfgd_core::command_available("gpg") {
        let result = sign_with_gpg("test-nonce", "DEADBEEF");
        assert!(result.is_err());
        return;
    }
    // Isolate in a throwaway GNUPGHOME: gpg auto-starts a gpg-agent daemon for
    // whichever home it touches, and an agent bound to the user's real keyring
    // would outlive the test (nextest flags it LEAK on machines where no agent
    // was already running).
    let tmp = tempfile::tempdir().unwrap();
    let gnupghome = tmp.path().join("gnupghome");
    std::fs::create_dir_all(&gnupghome).unwrap();
    cfgd_core::set_file_permissions(&gnupghome, 0o700).unwrap();
    let home_str = gnupghome.to_str().unwrap();
    let _gnupg_guard = cfgd_core::test_helpers::EnvVarGuard::set("GNUPGHOME", home_str);

    // If gpg is available but key ID is invalid, it should fail
    let result = sign_with_gpg("test-nonce", "NONEXISTENT_KEY_ID_XXXXXXXX");
    assert!(result.is_err(), "should fail with nonexistent GPG key");

    let _ = std::process::Command::new("gpgconf")
        .args(["--homedir", home_str, "--kill", "all"])
        .status();
}

#[test]
#[serial_test::serial]
#[cfg(unix)]
fn sign_with_gpg_signs_with_a_key_in_the_users_keyring() {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    // sign_with_gpg must sign against the user's real GnuPG keyring (GNUPGHOME),
    // where the secret key actually lives. The historical bug redirected gpg to a
    // fresh empty --homedir that never held the key, so every signature failed with
    // "no secret key". Point GNUPGHOME at a throwaway keyring holding an unprotected
    // key, then assert a real armored signature comes back. Never touches the real
    // ~/.gnupg.
    if !cfgd_core::command_available("gpg") {
        cfgd_core::test_helpers::report_skip("gpg is not installed");
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let gnupghome = tmp.path().join("gnupghome");
    std::fs::create_dir_all(&gnupghome).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gnupghome, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let home_str = gnupghome.to_str().unwrap();
    let _gnupg_guard = cfgd_core::test_helpers::EnvVarGuard::set("GNUPGHOME", home_str);

    // Generate an unprotected signing key directly in the throwaway keyring.
    let keygen = std::process::Command::new("gpg")
        .args([
            "--batch",
            "--pinentry-mode",
            "loopback",
            "--passphrase",
            "",
            "--quick-generate-key",
            "cfgd-enroll-test <test@cfgd.invalid>",
            "ed25519",
            "sign",
            "0",
        ])
        .output()
        .expect("gpg key generation must spawn");
    assert!(
        keygen.status.success(),
        "gpg key generation failed: {}",
        String::from_utf8_lossy(&keygen.stderr)
    );

    let signature = sign_with_gpg("enroll-challenge-nonce", "test@cfgd.invalid")
        .expect("signing must succeed with the key present in GNUPGHOME");
    assert!(
        signature.contains("BEGIN PGP SIGNATURE"),
        "expected an armored PGP signature, got: {signature}"
    );

    // Shut down the gpg-agent bound to the throwaway keyring so the test leaves no
    // background process behind (gpg auto-starts one in the isolated GNUPGHOME).
    let _ = std::process::Command::new("gpgconf")
        .args(["--homedir", home_str, "--kill", "all"])
        .status();
}

// --- detect_ssh_key tests ---

#[test]
fn detect_ssh_key_returns_option() {
    let printer = quiet_printer();
    // This will either find a key or return None — both are valid
    let result = detect_ssh_key(&printer).unwrap();
    // Just verify it doesn't panic and returns a valid type
    if let Some(ref path) = result {
        assert!(!path.is_empty(), "returned path should be non-empty");
    }
}

#[test]
#[serial_test::serial]
#[cfg(unix)]
fn detect_ssh_key_ssh_agent_path_returns_disk_key_when_agent_has_identities() {
    // Cover lines 321-331: ssh-add is present, exits 0, first stdout line does
    // NOT contain "no identities", and a disk key exists → the agent-path
    // returns it. Uses a fake `ssh-add` script and a fake HOME with a key.
    let tmp = tempfile::tempdir().unwrap();
    let home_dir = tmp.path().join("home");
    let ssh_dir = home_dir.join(".ssh");
    std::fs::create_dir_all(&ssh_dir).unwrap();
    std::fs::write(ssh_dir.join("id_ed25519.pub"), b"ssh-ed25519 AAAA fake-key").unwrap();
    let _home_guard = cfgd_core::with_test_home_guard(&home_dir);

    // `ssh-add` is spawned by bare name with no seam, so the stand-in goes at
    // the front of `PATH` through the helper that brackets that window.
    let (_shim_dir, _shim) = cfgd_core::test_helpers::install_named_path_shim(
        "ssh-add",
        0,
        "256 SHA256:fakekey alice@host (ED25519)",
        "",
    );

    let (printer, cap) = Printer::for_test_doc();
    let result = detect_ssh_key(&printer).unwrap();
    drop(printer);
    let human = cap.human();

    assert!(
        result.is_some(),
        "detect_ssh_key must return Some when agent has identities and disk key exists: {human}"
    );
    let key_path = result.unwrap();
    assert!(
        key_path.contains("id_ed25519"),
        "returned key path must contain the expected key name: {key_path}"
    );
    assert!(
        human.contains("agent") || human.contains("id_ed25519"),
        "output must reference SSH agent or key path: {human}"
    );
}

// --- default_device_id ---

#[test]
fn default_device_id_is_nonempty() {
    let id = default_device_id();
    assert!(!id.is_empty(), "device ID should not be empty");
}

#[test]
fn default_device_id_is_deterministic() {
    let id1 = default_device_id();
    let id2 = default_device_id();
    assert_eq!(id1, id2, "device ID should be deterministic");
}

// --- apply_plan unmanaged-file conflicts ---

#[test]
fn init_apply_copies_an_unmanaged_target_aside_before_writing_it() {
    // The first apply on a machine is where the user's own files are: `init`
    // reaches the same conflict pass `cfgd apply` does, rather than writing
    // over a stranger with no copy kept.
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.conf");
    let target = dir.path().join("app.conf");
    std::fs::write(&source, "from the config repo\n").unwrap();
    std::fs::write(&target, "years of hand edits\n").unwrap();

    let (printer, _cap) = Printer::for_test_doc();
    let registry = super::build_registry_with_config(None);
    let store = super::open_state_store(Some(dir.path()), cfgd_core::Scope::User).unwrap();
    let reconciler = cfgd_core::reconciler::Reconciler::new(&registry, &store);
    let resolved = config::ResolvedProfile {
        layers: Vec::new(),
        merged: config::MergedProfile::default(),
    };

    let mut plan = cfgd_core::reconciler::Plan {
        phases: vec![cfgd_core::reconciler::Phase::from_actions(
            cfgd_core::reconciler::PhaseName::Files,
            &cfgd_core::reconciler::Owner::profile("test"),
            vec![cfgd_core::reconciler::Action::File(
                cfgd_core::providers::FileAction::Update {
                    source,
                    target: target.clone(),
                    diff: "--- old\n+++ new\n".to_string(),
                    origin: "test".to_string(),
                    strategy: cfgd_core::config::FileStrategy::Copy,
                    source_hash: None,
                    patch: None,
                },
            )],
        )],
        warnings: Vec::new(),
    };

    apply_plan(
        &mut plan,
        reconciler,
        &resolved,
        &[],
        dir.path(),
        ApplyPlanOpts {
            document: &config::config_document_in(dir.path()),
            cache_dir: None,
            declared_sources: &[],
            sources: &[],
            dry_run: false,
            yes: true,
            state_dir: Some(dir.path()),
            scope: cfgd_core::Scope::User,
            profile: None,
            profile_reason: None,
            state: &store,
            on_conflict: crate::cli::OnConflict::Ask,
            default_strategy: cfgd_core::config::FileStrategy::Symlink,
            module_cache: dir.path(),
            registries: &[],
        },
        &printer,
    )
    .unwrap();

    assert_eq!(
        std::fs::read_to_string(dir.path().join("app.conf.cfgd-backup")).unwrap(),
        "years of hand edits\n",
        "`init --apply --yes` must preserve a file it did not write"
    );
}

#[test]
fn init_dry_run_never_copies_anything_aside() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.conf");
    let target = dir.path().join("app.conf");
    std::fs::write(&source, "from the config repo\n").unwrap();
    std::fs::write(&target, "years of hand edits\n").unwrap();

    let (printer, _cap) = Printer::for_test_doc();
    let registry = super::build_registry_with_config(None);
    let store = super::open_state_store(Some(dir.path()), cfgd_core::Scope::User).unwrap();
    let reconciler = cfgd_core::reconciler::Reconciler::new(&registry, &store);
    let resolved = config::ResolvedProfile {
        layers: Vec::new(),
        merged: config::MergedProfile::default(),
    };

    let mut plan = cfgd_core::reconciler::Plan {
        phases: vec![cfgd_core::reconciler::Phase::from_actions(
            cfgd_core::reconciler::PhaseName::Files,
            &cfgd_core::reconciler::Owner::profile("test"),
            vec![cfgd_core::reconciler::Action::File(
                cfgd_core::providers::FileAction::Update {
                    source,
                    target,
                    diff: "--- old\n+++ new\n".to_string(),
                    origin: "test".to_string(),
                    strategy: cfgd_core::config::FileStrategy::Copy,
                    source_hash: None,
                    patch: None,
                },
            )],
        )],
        warnings: Vec::new(),
    };

    apply_plan(
        &mut plan,
        reconciler,
        &resolved,
        &[],
        dir.path(),
        ApplyPlanOpts {
            document: &config::config_document_in(dir.path()),
            cache_dir: None,
            declared_sources: &[],
            sources: &[],
            dry_run: true,
            yes: true,
            state_dir: Some(dir.path()),
            scope: cfgd_core::Scope::User,
            profile: None,
            profile_reason: None,
            state: &store,
            on_conflict: crate::cli::OnConflict::Ask,
            default_strategy: cfgd_core::config::FileStrategy::Symlink,
            module_cache: dir.path(),
            registries: &[],
        },
        &printer,
    )
    .unwrap();

    assert!(
        !dir.path().join("app.conf.cfgd-backup").exists(),
        "a preview writes nothing, so it has nothing to preserve"
    );
}

// --- apply_plan prompt-declined branch (yes=false, the person says no) ---

#[test]
fn apply_plan_prompt_declined_branch_prints_skipped_and_returns_ok() {
    // A declined apply was answered: it reports "Skipped", succeeds, and
    // touches neither the reconciler nor the state store's apply lock.
    let dir = tempfile::tempdir().unwrap();
    let (printer, cap) =
        Printer::for_test_doc_with_prompt_responses(vec![PromptAnswer::Confirm(false)]);

    let registry = super::build_registry_with_config(None);
    let store = super::open_state_store(Some(dir.path()), cfgd_core::Scope::User).unwrap();
    let reconciler = cfgd_core::reconciler::Reconciler::new(&registry, &store);
    let resolved = config::ResolvedProfile {
        layers: Vec::new(),
        merged: config::MergedProfile::default(),
    };

    let mut plan = cfgd_core::reconciler::Plan {
        phases: vec![cfgd_core::reconciler::Phase::from_actions(
            cfgd_core::reconciler::PhaseName::Packages,
            &cfgd_core::reconciler::Owner::profile("test"),
            vec![cfgd_core::reconciler::Action::Package(
                cfgd_core::providers::PackageAction::Install {
                    manager: "brew".to_string(),
                    packages: vec!["test-pkg".to_string()],
                    origin: "test".to_string(),
                },
            )],
        )],
        warnings: Vec::new(),
    };

    let result = apply_plan(
        &mut plan,
        reconciler,
        &resolved,
        &[],
        dir.path(),
        ApplyPlanOpts {
            document: &config::config_document_in(dir.path()),
            cache_dir: None,
            declared_sources: &[],
            sources: &[],
            dry_run: false,
            yes: false,
            state_dir: None,
            scope: cfgd_core::Scope::User,
            profile: None,
            profile_reason: None,
            state: &store,
            on_conflict: crate::cli::OnConflict::Ask,
            default_strategy: cfgd_core::config::FileStrategy::Symlink,
            module_cache: dir.path(),
            registries: &[],
        },
        &printer,
    );
    assert!(result.is_ok(), "declined prompt should still return Ok");

    drop(printer);
    let output = cap.human();
    assert!(
        output.contains("Skipped"),
        "expected 'Skipped' message on declined prompt, got: {output}"
    );
    assert!(
        output.contains("cfgd apply"),
        "expected hint to run 'cfgd apply' later, got: {output}"
    );
}

// --- apply_plan with prompt confirmed (yes-branch via harness) ---

#[test]
#[serial_test::serial]
fn apply_plan_with_prompt_confirmed_proceeds_to_apply_path() {
    // yes=false + queued Confirm(true) drives past the prompt at
    // cmd_init.rs:345-353 into the state-dir + apply-lock + reconciler.apply
    // path. With an empty registry the apply runs a no-op flow (no package
    // managers registered → no manager spawn), but the code path that's
    // covered is the post-prompt sequence: default_state_dir, acquire_apply_lock,
    // reconciler.apply, render_apply_result. This asserts the apply lock was
    // observed (no "Skipped" output) and that apply completed without panic.
    let dir = tempfile::tempdir().unwrap();
    let _home = cfgd_core::with_test_home_guard(dir.path());
    let (printer, buf) =
        Printer::for_test_with_prompt_responses(vec![cfgd_core::output::PromptAnswer::Confirm(
            true,
        )]);

    let registry = super::build_registry_with_config(None);
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&state_dir).unwrap();
    let store = super::open_state_store(Some(&state_dir), cfgd_core::Scope::User).unwrap();
    let reconciler = cfgd_core::reconciler::Reconciler::new(&registry, &store);
    let resolved = config::ResolvedProfile {
        layers: Vec::new(),
        merged: config::MergedProfile::default(),
    };

    // Build a plan whose only "action" is a no-op manager that doesn't exist
    // in the registry. The reconciler will surface a planning issue but apply
    // will short-circuit gracefully — what matters is the post-prompt branches
    // executing, not the final outcome.
    let mut plan = cfgd_core::reconciler::Plan {
        phases: vec![cfgd_core::reconciler::Phase::from_actions(
            cfgd_core::reconciler::PhaseName::PreScripts,
            &cfgd_core::reconciler::Owner::profile("test"),
            vec![],
        )],
        warnings: Vec::new(),
    };

    let result = apply_plan(
        &mut plan,
        reconciler,
        &resolved,
        &[],
        dir.path(),
        ApplyPlanOpts {
            document: &config::config_document_in(dir.path()),
            cache_dir: None,
            declared_sources: &[],
            sources: &[],
            dry_run: false,
            yes: false,
            state_dir: None,
            scope: cfgd_core::Scope::User,
            profile: None,
            profile_reason: None,
            state: &store,
            on_conflict: crate::cli::OnConflict::Ask,
            default_strategy: cfgd_core::config::FileStrategy::Symlink,
            module_cache: dir.path(),
            registries: &[],
        },
        &printer,
    );
    assert!(
        result.is_ok(),
        "confirmed prompt + empty-actions plan must succeed: {:?}",
        result.err()
    );
    drop(printer);
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        !output.contains("Skipped"),
        "Skipped must NOT fire when prompt is confirmed: {output}"
    );
}

// --- apply_plan hands the apply the modules it planned ---

#[test]
#[serial_test::serial]
fn apply_plan_records_module_state_for_the_modules_it_was_handed() {
    // `cfgd init --apply-module` resolved its modules for planning and then gave
    // the apply an empty slice, so nothing past the plan ever saw them: no
    // module row was written, and the post-phase env regeneration could not
    // notice a package manager the same run had bootstrapped — which is why the
    // demo's `nvim` stayed unreachable after a green apply. The recorded module
    // row is the cheapest proof the slice arrives.
    let dir = tempfile::tempdir().unwrap();
    let _home = cfgd_core::with_test_home_guard(dir.path());
    let (printer, _cap) = Printer::for_test_doc();

    let registry = super::build_registry_with_config(None);
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&state_dir).unwrap();
    let store = super::open_state_store(Some(&state_dir), cfgd_core::Scope::User).unwrap();
    let reconciler = cfgd_core::reconciler::Reconciler::new(&registry, &store);
    let resolved = config::ResolvedProfile {
        layers: Vec::new(),
        merged: config::MergedProfile::default(),
    };

    let module = cfgd_core::modules::ResolvedModule {
        held_managers: Vec::new(),
        floor_bootstraps: Vec::new(),
        dep_pulled: false,
        name: "demo".to_string(),
        packages: Vec::new(),
        files: Vec::new(),
        env: Vec::new(),
        aliases: Vec::new(),
        system: std::collections::BTreeMap::new(),
        pre_apply_scripts: Vec::new(),
        post_apply_scripts: Vec::new(),
        pre_reconcile_scripts: Vec::new(),
        post_reconcile_scripts: Vec::new(),
        on_change_scripts: Vec::new(),
        on_drift_scripts: Vec::new(),
        depends: Vec::new(),
        dir: dir.path().to_path_buf(),
        platform_skip_reason: None,
        origin: None,
        limits: None,
    };

    // A manager no registry can supply: the action is recorded as failed and
    // skipped, so the apply is a real run that touches nothing on this host.
    let mut plan = cfgd_core::reconciler::Plan {
        phases: vec![cfgd_core::reconciler::Phase::from_actions(
            cfgd_core::reconciler::PhaseName::Packages,
            &cfgd_core::reconciler::Owner::profile("test"),
            vec![cfgd_core::reconciler::Action::Package(
                cfgd_core::providers::PackageAction::Install {
                    manager: "no-such-package-manager".to_string(),
                    packages: vec!["test-pkg".to_string()],
                    origin: "test".to_string(),
                },
            )],
        )],
        warnings: Vec::new(),
    };

    let result = apply_plan(
        &mut plan,
        reconciler,
        &resolved,
        std::slice::from_ref(&module),
        dir.path(),
        ApplyPlanOpts {
            document: &config::config_document_in(dir.path()),
            cache_dir: None,
            declared_sources: &[],
            sources: &[],
            dry_run: false,
            yes: true,
            state_dir: Some(&state_dir),
            scope: cfgd_core::Scope::User,
            profile: None,
            profile_reason: None,
            state: &store,
            on_conflict: crate::cli::OnConflict::Ask,
            default_strategy: cfgd_core::config::FileStrategy::Symlink,
            module_cache: dir.path(),
            registries: &[],
        },
        &printer,
    );
    assert!(result.is_ok(), "apply must succeed: {:?}", result.err());

    let recorded = store.module_state_by_name("demo").unwrap();
    assert!(
        recorded.is_some(),
        "the apply must record state for the module it was handed"
    );
}

// --- apply_plan with prompt declined (no-branch via harness) ---

#[test]
#[serial_test::serial]
fn apply_plan_with_prompt_declined_emits_skipped_and_returns_early() {
    // yes=false + queued Confirm(false) drives the prompt-declined arm at
    // cmd_init.rs:349-352. The "Skipped — run 'cfgd apply' to apply later"
    // info line fires and apply_plan returns Ok before reaching the apply
    // lock + reconciler.apply chain. Pins the no-branch alongside the
    // existing yes-branch test.
    let dir = tempfile::tempdir().unwrap();
    let _home = cfgd_core::with_test_home_guard(dir.path());
    let (printer, buf) = Printer::for_test_with_prompt_responses_at(
        vec![cfgd_core::output::PromptAnswer::Confirm(false)],
        Verbosity::Normal,
    );

    let registry = super::build_registry_with_config(None);
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&state_dir).unwrap();
    let store = super::open_state_store(Some(&state_dir), cfgd_core::Scope::User).unwrap();
    let reconciler = cfgd_core::reconciler::Reconciler::new(&registry, &store);
    let resolved = config::ResolvedProfile {
        layers: Vec::new(),
        merged: config::MergedProfile::default(),
    };

    // Plan must have at least one action so total > 0 and the prompt fires.
    // A FileAction::Skip is enough — the prompt-declined arm short-circuits
    // before apply runs so the action's body is never executed.
    let mut plan = cfgd_core::reconciler::Plan {
        phases: vec![cfgd_core::reconciler::Phase::from_actions(
            cfgd_core::reconciler::PhaseName::Files,
            &cfgd_core::reconciler::Owner::profile("test"),
            vec![cfgd_core::reconciler::Action::File(
                cfgd_core::providers::FileAction::Skip {
                    target: dir.path().join("noop"),
                    reason: "synthetic prompt-declined coverage".to_string(),
                    origin: "test".to_string(),
                },
            )],
        )],
        warnings: Vec::new(),
    };

    let result = apply_plan(
        &mut plan,
        reconciler,
        &resolved,
        &[],
        dir.path(),
        ApplyPlanOpts {
            document: &config::config_document_in(dir.path()),
            cache_dir: None,
            declared_sources: &[],
            sources: &[],
            dry_run: false,
            yes: false,
            state_dir: None,
            scope: cfgd_core::Scope::User,
            profile: None,
            profile_reason: None,
            state: &store,
            on_conflict: crate::cli::OnConflict::Ask,
            default_strategy: cfgd_core::config::FileStrategy::Symlink,
            module_cache: dir.path(),
            registries: &[],
        },
        &printer,
    );
    assert!(
        result.is_ok(),
        "declined prompt must still return Ok: {:?}",
        result.err()
    );
    drop(printer);
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Skipped"),
        "Skipped notice must fire when prompt is declined: {output}"
    );
}

// --- apply_plan with dry_run ---

#[test]
fn apply_plan_dry_run_skips_apply() {
    let dir = tempfile::tempdir().unwrap();
    let (printer, cap) = Printer::for_test_doc();

    let registry = super::build_registry_with_config(None);
    // Isolate the state store under the tempdir so parallel tests don't
    // contend on the shared default state database.
    let store = super::open_state_store(Some(dir.path()), cfgd_core::Scope::User).unwrap();
    let reconciler = cfgd_core::reconciler::Reconciler::new(&registry, &store);
    let resolved = config::ResolvedProfile {
        layers: Vec::new(),
        merged: config::MergedProfile::default(),
    };

    // Create a plan with at least one action so dry_run actually has something to skip
    let mut plan = cfgd_core::reconciler::Plan {
        phases: vec![cfgd_core::reconciler::Phase::from_actions(
            cfgd_core::reconciler::PhaseName::Packages,
            &cfgd_core::reconciler::Owner::profile("test"),
            vec![cfgd_core::reconciler::Action::Package(
                cfgd_core::providers::PackageAction::Install {
                    manager: "brew".to_string(),
                    packages: vec!["test-pkg".to_string()],
                    origin: "test".to_string(),
                },
            )],
        )],
        warnings: Vec::new(),
    };

    let result = apply_plan(
        &mut plan,
        reconciler,
        &resolved,
        &[],
        dir.path(),
        ApplyPlanOpts {
            document: &config::config_document_in(dir.path()),
            cache_dir: None,
            declared_sources: &[],
            sources: &[],
            dry_run: true,
            yes: false,
            state_dir: None,
            scope: cfgd_core::Scope::User,
            profile: None,
            profile_reason: None,
            state: &store,
            on_conflict: crate::cli::OnConflict::Ask,
            default_strategy: cfgd_core::config::FileStrategy::Symlink,
            module_cache: dir.path(),
            registries: &[],
        },
        &printer,
    );
    assert!(result.is_ok());

    drop(printer);
    let output = cap.human();
    // Dry run shows the plan but does not apply
    assert!(
        output.contains("action") || output.contains("planned"),
        "should show planned actions, got: {output}"
    );
}

// --- cmd_init with --from pointing to git repo + custom target ---

#[test]
fn cmd_init_from_git_source_with_explicit_target() {
    let dir = tempfile::tempdir().unwrap();

    // Create a source git repo
    let origin = dir.path().join("origin");
    let repo = git2::Repository::init(&origin).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    std::fs::write(
        origin.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: origin-cfg\nspec: {}\n",
    )
    .unwrap();
    std::fs::create_dir_all(origin.join("profiles")).unwrap();
    std::fs::create_dir_all(origin.join("modules")).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new("cfgd.yaml")).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();

    let target = dir.path().join("my-target");
    let printer = quiet_printer();
    let origin_str = origin.display().to_string();
    let target_str = target.display().to_string();
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: Some(&target_str),
        from: Some(&origin_str),
        branch: None,
        name: None,
        apply: false,
        dry_run: false,
        yes: false,
        install_daemon: false,
        theme: None,
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &[],
        cache_dir: None,
        state_dir: None,
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };

    let result = cmd_init_guarded(&printer, &args);
    assert!(
        result.is_ok(),
        "cmd_init with --from git should succeed: {:?}",
        result.err()
    );
    assert!(
        target.join("cfgd.yaml").exists(),
        "should clone to target dir"
    );
}

/// `init` is the BODY-wait shape of `output-module.md`'s two-shape rule: the
/// frame reports the wait it opened, so the title commits FIRST.
///
/// The clone paints its live window beneath the last committed line, so a
/// title deferred until the clone returns is written after the output it
/// introduces.
#[test]
fn init_heading_commits_before_the_clone_window_paints() {
    // The clone runs inside a live output window, which paints beneath the
    // last committed line. A heading still deferred to its first status is
    // therefore written AFTER the clone output it introduces: the reader
    // watches the clone spin under no heading, and "Initialize cfgd" appears
    // only once the work is already done. The live-bars capture records every
    // paint in order, so the assertion is on what the terminal showed first.
    let dir = tempfile::tempdir().unwrap();

    let origin = dir.path().join("origin");
    let repo = git2::Repository::init(&origin).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    std::fs::write(
        origin.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: origin-cfg\nspec: {}\n",
    )
    .unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new("cfgd.yaml")).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();

    let target = dir.path().join("my-target");
    let (printer, buf) = Printer::for_test_with_live_bars();
    let origin_str = origin.display().to_string();
    let target_str = target.display().to_string();
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: Some(&target_str),
        from: Some(&origin_str),
        branch: None,
        name: None,
        apply: false,
        dry_run: false,
        yes: false,
        install_daemon: false,
        theme: None,
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &[],
        cache_dir: None,
        state_dir: None,
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };

    let result = cmd_init_guarded(&printer, &args);
    assert!(
        result.is_ok(),
        "cmd_init with --from git should succeed: {:?}",
        result.err()
    );

    let text = cfgd_core::test_helpers::captured_text(&buf);
    let heading = text
        .find("Initialize cfgd")
        .expect("the section heading must render");
    let clone = text
        .find("Cloning")
        .expect("the clone window must paint its label");
    assert!(
        heading < clone,
        "the heading must be on screen before the clone window paints, got:\n{text}"
    );
}

#[test]
fn cmd_init_from_git_leaves_an_already_initialized_target_intact() {
    // Nesting-free: an already-initialized target skips the clone, and `--from`
    // skips workflow regeneration.
    let _path = git_resolution_guard();

    // `--from` skips step 3's already-initialized early return so that
    // `--apply-module` still reaches the apply step. That left step 4 free to
    // clone over a populated config dir: git refused, and the failed attempt's
    // cleanup deleted the user's cfgd.yaml, profiles/, and files/.
    let dir = tempfile::tempdir().unwrap();

    let origin = dir.path().join("origin");
    let repo = git2::Repository::init(&origin).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    std::fs::write(
        origin.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: origin-cfg\nspec: {}\n",
    )
    .unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new("cfgd.yaml")).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();

    // The victim: a config dir that is already initialized and NOT a git repo,
    // exactly the shape a `cfgd init` scaffold leaves before its first commit.
    let target = dir.path().join("existing");
    std::fs::create_dir_all(target.join("profiles")).unwrap();
    let mine = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: mine\nspec: {}\n";
    std::fs::write(target.join("cfgd.yaml"), mine).unwrap();
    std::fs::write(target.join("profiles").join("base.yaml"), "# mine\n").unwrap();

    let printer = quiet_printer();
    let origin_str = origin.display().to_string();
    let target_str = target.display().to_string();
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: Some(&target_str),
        from: Some(&origin_str),
        branch: None,
        name: None,
        apply: false,
        dry_run: false,
        yes: false,
        install_daemon: false,
        theme: None,
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &[],
        cache_dir: None,
        state_dir: None,
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };

    let result = cmd_init_guarded(&printer, &args);
    assert!(
        result.is_ok(),
        "init against an already-initialized target must succeed as a no-op: {:?}",
        result.err()
    );
    assert_eq!(
        std::fs::read_to_string(target.join("cfgd.yaml")).unwrap(),
        mine,
        "the user's cfgd.yaml must be neither cloned over nor re-scaffolded"
    );
    assert_eq!(
        std::fs::read_to_string(target.join("profiles").join("base.yaml")).unwrap(),
        "# mine\n",
        "profiles/ must survive the refused clone"
    );
}

#[test]
fn cmd_init_from_plain_path_does_not_rescaffold_over_the_config_it_points_at() {
    // Nesting-free: a plain `--from` never clones, and `--from` skips workflow
    // regeneration.
    let _path = git_resolution_guard();

    // A non-git `--from` resolves to the directory itself as the config dir.
    // With step 3's early return skipped, the scaffold branch used to overwrite
    // that very cfgd.yaml with a fresh template.
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("plain-config");
    std::fs::create_dir_all(&source).unwrap();
    let mine =
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: hand-written\nspec: {}\n";
    std::fs::write(source.join("cfgd.yaml"), mine).unwrap();

    let printer = quiet_printer();
    let source_str = source.display().to_string();
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: None,
        from: Some(&source_str),
        branch: None,
        name: None,
        apply: false,
        dry_run: false,
        yes: false,
        install_daemon: false,
        theme: None,
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &[],
        cache_dir: None,
        state_dir: None,
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };

    let result = cmd_init_guarded(&printer, &args);
    assert!(
        result.is_ok(),
        "init --from <plain path> must succeed: {:?}",
        result.err()
    );
    assert_eq!(
        std::fs::read_to_string(source.join("cfgd.yaml")).unwrap(),
        mine,
        "the hand-written config must survive byte-for-byte"
    );
}

// --- cmd_init with --from git and --theme ---

#[test]
fn cmd_init_from_git_with_theme_override() {
    let dir = tempfile::tempdir().unwrap();

    // Create origin repo
    let origin = dir.path().join("origin");
    let repo = git2::Repository::init(&origin).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    std::fs::write(
        origin.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: themed-cfg\nspec:\n  theme:\n    name: default\n",
    )
    .unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new("cfgd.yaml")).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();

    let target = dir.path().join("themed-target");
    let printer = quiet_printer();
    let origin_str = origin.display().to_string();
    let target_str = target.display().to_string();
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: Some(&target_str),
        from: Some(&origin_str),
        branch: None,
        name: None,
        apply: false,
        dry_run: false,
        yes: false,
        install_daemon: false,
        theme: Some("dracula"),
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &[],
        cache_dir: None,
        state_dir: None,
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };

    let result = cmd_init_guarded(&printer, &args);
    assert!(
        result.is_ok(),
        "cmd_init with theme override should succeed: {:?}",
        result.err()
    );

    let config = std::fs::read_to_string(target.join("cfgd.yaml")).unwrap();
    assert!(
        config.contains("dracula"),
        "theme should be overridden to dracula, got: {config}"
    );
}

// --- cmd_init with --from git: ALL clone-path overrides apply together ---

#[test]
fn cmd_init_from_git_applies_name_and_theme_overrides_together() {
    let dir = tempfile::tempdir().unwrap();

    // Origin repo whose cfgd.yaml carries BOTH a source-repo name and a theme,
    // so the test proves every override is funneled through, not just one.
    let origin = dir.path().join("origin");
    let repo = git2::Repository::init(&origin).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    std::fs::write(
        origin.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: upstream-cfg\nspec:\n  theme:\n    name: default\n",
    )
    .unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new("cfgd.yaml")).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();

    let target = dir.path().join("named-target");
    let printer = quiet_printer();
    let origin_str = origin.display().to_string();
    let target_str = target.display().to_string();
    let args = InitArgs {
        migration_gate: inert_migration_gate(),
        on_conflict: crate::cli::OnConflict::Ask,
        path: Some(&target_str),
        from: Some(&origin_str),
        branch: None,
        name: Some("acme"),
        apply: false,
        dry_run: false,
        yes: false,
        install_daemon: false,
        theme: Some("dracula"),
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &[],
        cache_dir: None,
        state_dir: None,
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };

    let result = cmd_init_guarded(&printer, &args);
    assert!(
        result.is_ok(),
        "cmd_init with name + theme overrides should succeed: {:?}",
        result.err()
    );

    let cfg = config::load_config(&target.join("cfgd.yaml")).unwrap();
    assert_eq!(
        cfg.metadata.name, "acme",
        "metadata.name should be overridden to the --name value"
    );
    assert_eq!(
        cfg.spec.theme().map(|t| t.name.as_str()),
        Some("dracula"),
        "spec.output.theme.name should be overridden to the --theme value"
    );
}

// --- generate_release_workflow_yaml ---

#[test]
fn generate_release_workflow_yaml_empty_inputs() {
    let yaml = generate_release_workflow_yaml(&[], &[], &Default::default(), "master").unwrap();
    assert!(!yaml.is_empty(), "should produce non-empty YAML");
    assert!(yaml.contains("cfgd"), "should reference cfgd");
}

#[test]
fn generate_release_workflow_yaml_with_modules() {
    let yaml = generate_release_workflow_yaml(
        &["git".to_string(), "tmux".to_string()],
        &[],
        &Default::default(),
        "master",
    )
    .unwrap();
    assert!(
        yaml.contains("git") || yaml.contains("tmux"),
        "should reference module names"
    );
}

#[test]
fn generate_release_workflow_yaml_with_profiles() {
    let yaml = generate_release_workflow_yaml(
        &[],
        &["work".to_string(), "home".to_string()],
        &Default::default(),
        "master",
    )
    .unwrap();
    assert!(
        yaml.contains("work") || yaml.contains("home"),
        "should reference profile names"
    );
}

#[test]
fn generate_release_workflow_yaml_with_both() {
    let yaml = generate_release_workflow_yaml(
        &["neovim".to_string()],
        &["base".to_string()],
        &Default::default(),
        "master",
    )
    .unwrap();
    assert!(!yaml.is_empty());
}

// --- scan_profile_names / scan_module_names ---

#[test]
fn scan_profile_names_filters_yaml_only() {
    let dir = tempfile::tempdir().unwrap();
    let profiles = dir.path().join("profiles");
    std::fs::create_dir_all(&profiles).unwrap();
    std::fs::write(
        profiles.join("work.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: work\nspec: {}\n",
    )
    .unwrap();
    std::fs::write(profiles.join("notes.txt"), "not a profile\n").unwrap();
    std::fs::write(
        profiles.join("home.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: home\nspec: {}\n",
    )
    .unwrap();

    let (printer, _buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let names = scan_profile_names(&profiles, &printer).unwrap();
    assert!(names.contains(&"work".to_string()));
    assert!(names.contains(&"home".to_string()));
    assert!(!names.contains(&"notes".to_string()));
}

#[test]
fn scan_module_names_finds_dirs_with_module_yaml() {
    let dir = tempfile::tempdir().unwrap();
    let modules = dir.path().join("modules");
    std::fs::create_dir_all(modules.join("git")).unwrap();
    std::fs::write(modules.join("git").join("module.yaml"), "spec: {}\n").unwrap();
    std::fs::create_dir_all(modules.join("empty")).unwrap();
    // empty module dir without module.yaml

    let (printer, _buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let names = scan_module_names(&modules, &printer).unwrap();
    assert!(names.contains(&"git".to_string()));
    // "empty" should not appear since it has no module.yaml
}

// --- should_run_apply ---

#[test]
fn should_run_apply_explicit_apply_flag_triggers() {
    assert!(super::should_run_apply(true, None, &[]));
}

#[test]
fn should_run_apply_apply_profile_triggers() {
    assert!(super::should_run_apply(false, Some("dev"), &[]));
}

#[test]
fn should_run_apply_apply_modules_triggers() {
    assert!(super::should_run_apply(
        false,
        None,
        &["neovim".to_string()]
    ));
}

#[test]
fn should_run_apply_returns_false_when_no_apply_signals() {
    // None of --apply / --apply-profile / --apply-module passed.
    assert!(!super::should_run_apply(false, None, &[]));
}

#[test]
fn should_run_apply_combinations_still_trigger() {
    // Any combination of the three signals must trigger; do not require
    // exclusivity (the cmd_init body uses the same OR rule).
    assert!(super::should_run_apply(
        true,
        Some("dev"),
        &["m".to_string()]
    ));
    assert!(super::should_run_apply(true, None, &["m".to_string()]));
    assert!(super::should_run_apply(
        false,
        Some("dev"),
        &["m".to_string()]
    ));
}

// --- is_module_only_apply ---

#[test]
fn is_module_only_apply_true_when_modules_only() {
    // Modules supplied + no profile → module-only mode.
    assert!(super::is_module_only_apply(
        None,
        &["neovim".to_string(), "tmux".to_string()],
    ));
}

#[test]
fn is_module_only_apply_false_when_profile_present() {
    // Even with modules, presence of --apply-profile drops us into the
    // regular profile-based path so the profile's modules merge with
    // the user's --apply-module additions.
    assert!(!super::is_module_only_apply(
        Some("dev"),
        &["neovim".to_string()]
    ));
}

#[test]
fn is_module_only_apply_false_when_no_modules() {
    // No modules → never module-only, regardless of profile presence.
    assert!(!super::is_module_only_apply(None, &[]));
    assert!(!super::is_module_only_apply(Some("dev"), &[]));
}

// --- first_existing_ssh_key ---

#[test]
fn first_existing_ssh_key_returns_pub_over_private() {
    // When both `id_ed25519` and `id_ed25519.pub` exist, the .pub wins
    // (the public key is what the enrollment payload sends).
    let ssh_dir = tempfile::tempdir().unwrap();
    std::fs::write(ssh_dir.path().join("id_ed25519"), b"private").unwrap();
    std::fs::write(ssh_dir.path().join("id_ed25519.pub"), b"public").unwrap();
    let found = super::first_existing_ssh_key(ssh_dir.path()).unwrap();
    assert_eq!(found.file_name().unwrap(), "id_ed25519.pub");
}

#[test]
fn first_existing_ssh_key_falls_back_to_private_when_no_pub() {
    // Only the private key present — fall back to it (the caller still
    // gets a usable signing path even without a discoverable .pub).
    let ssh_dir = tempfile::tempdir().unwrap();
    std::fs::write(ssh_dir.path().join("id_ed25519"), b"private").unwrap();
    let found = super::first_existing_ssh_key(ssh_dir.path()).unwrap();
    assert_eq!(found.file_name().unwrap(), "id_ed25519");
}

#[test]
fn first_existing_ssh_key_priority_ed25519_over_rsa_over_ecdsa() {
    // All three present → ed25519 wins (modern + smallest key).
    let ssh_dir = tempfile::tempdir().unwrap();
    for key in &["id_ed25519", "id_rsa", "id_ecdsa"] {
        std::fs::write(ssh_dir.path().join(format!("{key}.pub")), b"k").unwrap();
    }
    let found = super::first_existing_ssh_key(ssh_dir.path()).unwrap();
    assert_eq!(found.file_name().unwrap(), "id_ed25519.pub");
}

#[test]
fn first_existing_ssh_key_picks_rsa_when_ed25519_missing() {
    let ssh_dir = tempfile::tempdir().unwrap();
    std::fs::write(ssh_dir.path().join("id_rsa.pub"), b"k").unwrap();
    std::fs::write(ssh_dir.path().join("id_ecdsa.pub"), b"k").unwrap();
    let found = super::first_existing_ssh_key(ssh_dir.path()).unwrap();
    assert_eq!(found.file_name().unwrap(), "id_rsa.pub");
}

#[test]
fn first_existing_ssh_key_picks_ecdsa_when_only_option() {
    let ssh_dir = tempfile::tempdir().unwrap();
    std::fs::write(ssh_dir.path().join("id_ecdsa.pub"), b"k").unwrap();
    let found = super::first_existing_ssh_key(ssh_dir.path()).unwrap();
    assert_eq!(found.file_name().unwrap(), "id_ecdsa.pub");
}

#[test]
fn first_existing_ssh_key_returns_none_for_empty_dir() {
    let ssh_dir = tempfile::tempdir().unwrap();
    assert!(super::first_existing_ssh_key(ssh_dir.path()).is_none());
}

#[test]
fn first_existing_ssh_key_ignores_unrecognized_key_names() {
    // Files like `id_dsa` (legacy) or `github_actions` are not in the
    // priority list and must be skipped — only the canonical names match.
    let ssh_dir = tempfile::tempdir().unwrap();
    std::fs::write(ssh_dir.path().join("id_dsa"), b"k").unwrap();
    std::fs::write(ssh_dir.path().join("github_actions.pub"), b"k").unwrap();
    assert!(super::first_existing_ssh_key(ssh_dir.path()).is_none());
}

#[test]
fn first_existing_ssh_key_returns_none_when_dir_does_not_exist() {
    // No tempdir — pass a path that doesn't exist. Function must not panic.
    let found = super::first_existing_ssh_key(std::path::Path::new("/nonexistent/ssh/dir/12345"));
    assert!(found.is_none());
}

// ============================================================================
// build_device_credential — fields propagated from EnrollResponse → DeviceCredential
// ============================================================================

fn make_enroll_response(
    username: &str,
    team: Option<&str>,
    api_key: &str,
) -> cfgd_core::server_client::EnrollResponse {
    cfgd_core::server_client::EnrollResponse {
        status: "ok".to_string(),
        device_id: "ignored-resp-device-id".to_string(),
        api_key: api_key.to_string(),
        username: username.to_string(),
        team: team.map(|t| t.to_string()),
        desired_config: None,
    }
}

#[test]
fn build_device_credential_propagates_api_key_and_username_from_response() {
    let resp = make_enroll_response("alice", Some("ops"), "secret-key-XYZ");
    let cred = super::build_device_credential("https://srv.example", "dev-1", &resp);
    assert_eq!(cred.server_url, "https://srv.example");
    assert_eq!(cred.device_id, "dev-1");
    assert_eq!(cred.api_key, "secret-key-XYZ");
    assert_eq!(cred.username, "alice");
    assert_eq!(cred.team.as_deref(), Some("ops"));
}

#[test]
fn build_device_credential_uses_caller_device_id_not_response_device_id() {
    // The server is allowed to echo back a device_id in EnrollResponse but
    // the persisted credential MUST use the caller-supplied device_id (the
    // one cfgd computed locally and sent in the request). Anything else
    // would let a server re-bind clients to arbitrary IDs after enroll.
    let resp = make_enroll_response("u", None, "k");
    let cred = super::build_device_credential("https://s", "caller-id", &resp);
    assert_eq!(cred.device_id, "caller-id");
    assert_ne!(cred.device_id, "ignored-resp-device-id");
}

#[test]
fn build_device_credential_no_team_propagates_as_none() {
    let resp = make_enroll_response("u", None, "k");
    let cred = super::build_device_credential("https://s", "d", &resp);
    assert!(cred.team.is_none());
}

#[test]
fn build_device_credential_enrolled_at_is_iso_8601_with_z_suffix() {
    // ISO-8601 UTC timestamps are what every other cfgd surface emits
    // (state store, drift events, gateway logs). The credential must
    // match so operators can correlate by string comparison.
    let resp = make_enroll_response("u", None, "k");
    let cred = super::build_device_credential("https://s", "d", &resp);
    assert!(
        cred.enrolled_at.ends_with('Z'),
        "expected ISO-8601 Z suffix, got: {}",
        cred.enrolled_at
    );
    // Cheap shape check: YYYY-MM-DDTHH:MM:SS minimum is 19 chars before Z.
    assert!(
        cred.enrolled_at.len() >= 20,
        "expected ≥20 chars (YYYY-MM-DDTHH:MM:SSZ), got: {}",
        cred.enrolled_at
    );
}

// ============================================================================
// next_steps_lines — the first-run banner
// ============================================================================

#[test]
fn next_steps_lines_starts_with_checkin_then_apply() {
    let lines = super::next_steps_lines();
    assert_eq!(lines.len(), 4, "exactly four next-step suggestions");
    assert!(
        lines[0].0.contains("cfgd checkin"),
        "first line: {}",
        lines[0].0
    );
    assert!(lines[1].0.contains("cfgd plan"), "second: {}", lines[1].0);
    assert!(lines[2].0.contains("cfgd apply"), "third: {}", lines[2].0);
    assert!(
        lines[3].0.contains("daemon install"),
        "fourth: {}",
        lines[3].0
    );
}

#[test]
fn next_steps_lines_are_bare_commands_not_pre_indented() {
    // The "Next Steps" Doc section renders each pair through a
    // `command_list`, which supplies its own indent and column alignment.
    // The command half must NOT carry leading whitespace or hand-rolled
    // padding of its own.
    for (command, _description) in super::next_steps_lines() {
        assert!(
            !command.starts_with(' ') && !command.starts_with('\t'),
            "command must be bare, got: {command:?}"
        );
        assert!(
            command.starts_with("cfgd "),
            "command must start with the cfgd verb, got: {command:?}"
        );
    }
}

// ===========================================================================
// cmd_enroll mockito chain — drives the token/key-based enrollment paths
// through a real HTTP server so the orchestration in `cli/init/enroll.rs` is
// covered without requiring a live gateway.
// ===========================================================================

mod enroll_mockito {
    use crate::cli::init::enroll::cmd_enroll;
    use cfgd_core::output::Printer;
    use cfgd_core::test_helpers::with_test_env_var;
    use serial_test::serial;

    fn enroll_response_json() -> String {
        serde_json::json!({
            "status": "ok",
            "deviceId": "dev-abc-123",
            "apiKey": "key-xyz-789",
            "username": "alice",
            "team": "platform"
        })
        .to_string()
    }

    #[test]
    fn cmd_enroll_token_path_succeeds_against_mock() {
        let tmp = tempfile::tempdir().unwrap();
        {
            let _dir_env = cfgd_core::with_test_dir_env(
                cfgd_core::CFGD_STATE_DIR_ENV,
                Some(tmp.path().to_str().unwrap()),
            );
            let mut server = mockito::Server::new();
            let m = server
                .mock("POST", "/api/v1/enroll")
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(enroll_response_json())
                .create();

            let (printer, cap) = Printer::for_test_doc();
            let url = server.url();
            let result = cmd_enroll(
                &printer,
                &url,
                Some("bootstrap-token-xyz"),
                None,
                None,
                Some("alice"),
            );
            assert!(result.is_ok(), "cmd_enroll should succeed: {result:?}");
            m.assert();

            // Credential file should have been written under the tempdir.
            let cred_path = tmp.path().join("device-credential.json");
            assert!(
                cred_path.exists(),
                "credential file should be at {}",
                cred_path.display()
            );
            let cred: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&cred_path).unwrap()).unwrap();
            assert_eq!(cred["apiKey"], "key-xyz-789");
            assert_eq!(cred["username"], "alice");

            // Printer output should announce success and emit the Next
            // Steps section heading.
            drop(printer);
            let captured = cap.human();
            assert!(
                captured.contains("Enrolled as user 'alice'"),
                "expected success message in: {captured}"
            );
            assert!(
                captured.contains("Next Steps"),
                "expected next-steps header in: {captured}"
            );
        };
    }

    #[test]
    fn cmd_enroll_token_path_fails_on_server_error() {
        let tmp = tempfile::tempdir().unwrap();
        {
            let _dir_env = cfgd_core::with_test_dir_env(
                cfgd_core::CFGD_STATE_DIR_ENV,
                Some(tmp.path().to_str().unwrap()),
            );
            let mut server = mockito::Server::new();
            // 400 is a non-retryable client error — request_error path.
            let _m = server
                .mock("POST", "/api/v1/enroll")
                .with_status(400)
                .with_body(r#"{"error":"invalid token"}"#)
                .create();

            let printer = super::quiet_printer();
            let url = server.url();
            let result = cmd_enroll(&printer, &url, Some("bad-token"), None, None, Some("alice"));
            assert!(result.is_err());
            // No credential written on failure.
            assert!(!tmp.path().join("device-credential.json").exists());
        };
    }

    #[test]
    fn cmd_enroll_key_based_rejects_server_with_token_method() {
        let tmp = tempfile::tempdir().unwrap();
        {
            let _dir_env = cfgd_core::with_test_dir_env(
                cfgd_core::CFGD_STATE_DIR_ENV,
                Some(tmp.path().to_str().unwrap()),
            );
            let mut server = mockito::Server::new();
            // Server says it only supports token enrollment.
            let _m = server
                .mock("GET", "/api/v1/enroll/info")
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(r#"{"method":"token"}"#)
                .create();

            let printer = super::quiet_printer();
            let url = server.url();
            // No --token but key-based attempted: should error with a
            // pointer to the token form.
            let result = cmd_enroll(&printer, &url, None, None, None, Some("alice"));
            let err = result.unwrap_err().to_string();
            assert!(
                err.contains("bootstrap token enrollment") || err.contains("--token"),
                "expected token-required error, got: {err}"
            );
        };
    }

    #[test]
    fn cmd_enroll_names_the_server_without_the_credentials_in_its_url() {
        let tmp = tempfile::tempdir().unwrap();
        let _dir_env = cfgd_core::with_test_dir_env(
            cfgd_core::CFGD_STATE_DIR_ENV,
            Some(tmp.path().to_str().unwrap()),
        );
        let mut server = mockito::Server::new();
        let _m = server
            .mock("GET", "/api/v1/enroll/info")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"method":"token"}"#)
            .create();
        let url = server.url().replacen("://", "://deploy:s3cr3t@", 1);

        let (printer, buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let err = cmd_enroll(&printer, &url, None, None, None, Some("alice")).unwrap_err();
        drop(printer);

        let human = cfgd_core::test_helpers::captured_text(&buf);
        assert!(human.contains(&server.url()), "{human}");
        assert!(!human.contains("s3cr3t"), "{human}");
        let extras = &err
            .downcast_ref::<crate::cli::error::CliErrorMeta>()
            .expect("the refusal carries a payload")
            .extras;
        assert_eq!(extras["serverUrl"], serde_json::json!(server.url()));
    }

    #[test]
    fn cmd_enroll_key_based_bails_when_no_ssh_key_found() {
        // Server says key-based enrollment; no --ssh-key / --gpg-key flags
        // provided; HOME redirected to a tempdir with no `.ssh` directory so
        // detect_ssh_key cannot find anything. Drives the second arm of the
        // key-detection block: cmd_enroll must bail with the help text that
        // names the SSH and GPG flag forms.
        let tmp = tempfile::tempdir().unwrap();
        let home_dir = tempfile::tempdir().unwrap();
        let _home_guard = cfgd_core::with_test_home_guard(home_dir.path());

        {
            let _dir_env = cfgd_core::with_test_dir_env(
                cfgd_core::CFGD_STATE_DIR_ENV,
                Some(tmp.path().to_str().unwrap()),
            );
            let mut server = mockito::Server::new();
            let _m = server
                .mock("GET", "/api/v1/enroll/info")
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(r#"{"method":"key"}"#)
                .create();

            let printer = super::quiet_printer();
            let url = server.url();
            let result = cmd_enroll(&printer, &url, None, None, None, Some("alice"));
            let err = result.unwrap_err().to_string();
            assert!(
                err.contains("no signing key found"),
                "expected no-SSH-key bail, got: {err}"
            );
            // The message states what happened; the hint is the ONE place the
            // re-run naming a key appears, so neither restates the other.
            let hint = super::enroll::enroll_error_hint("no_key").expect("`no_key` carries a hint");
            assert!(
                hint.commands
                    .iter()
                    .any(|c| c.contains("--ssh-key") && c.contains("--gpg-key")),
                "expected the hint to name both key flags, got: {hint:?}"
            );
        };
    }

    #[test]
    fn cmd_enroll_key_based_propagates_enroll_info_endpoint_failure() {
        // The /enroll/info pre-check returns 500. cmd_enroll's first
        // network call should surface as an anyhow error mentioning the
        // failed query — pins the early-fail contract before any key
        // detection / challenge plumbing runs.
        let tmp = tempfile::tempdir().unwrap();
        {
            let _dir_env = cfgd_core::with_test_dir_env(
                cfgd_core::CFGD_STATE_DIR_ENV,
                Some(tmp.path().to_str().unwrap()),
            );
            let mut server = mockito::Server::new();
            let _m = server
                .mock("GET", "/api/v1/enroll/info")
                .with_status(500)
                .with_body("internal error")
                .create();

            let printer = super::quiet_printer();
            let url = server.url();
            let result = cmd_enroll(&printer, &url, None, None, None, Some("alice"));
            let err = result.unwrap_err().to_string();
            assert!(
                err.contains("enrollment info") || err.contains("500"),
                "expected enroll_info failure surfaced, got: {err}"
            );
            // No credential written when the pre-check fails.
            assert!(!tmp.path().join("device-credential.json").exists());
        };
    }

    #[test]
    fn cmd_enroll_token_path_streaming_to_buffered_bridge_invariant() {
        // Bridge anchor under real cmd_enroll data — the existing
        // `tests/enroll_snapshots.rs` snapshots exercise
        // `build_enroll_final_doc` in isolation and therefore miss the
        // streaming portion (kvs + heading + status_simple lines) that
        // `cmd_enroll` emits before the trailing buffered Doc. This test
        // drives the full token-enrollment orchestration through a mock
        // server, captures both streaming and buffered output on the same
        // Printer, asserts the one-blank-line bridge invariant
        // programmatically, and snapshots the combined output for
        // regression coverage.
        let tmp = tempfile::tempdir().unwrap();
        {
            let _dir_env = cfgd_core::with_test_dir_env(
                cfgd_core::CFGD_STATE_DIR_ENV,
                Some(tmp.path().to_str().unwrap()),
            );
            let mut server = mockito::Server::new();
            let m = server
                .mock("POST", "/api/v1/enroll")
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(enroll_response_json())
                .create();

            let (printer, cap) = Printer::for_test_doc();
            let url = server.url();
            let result = cmd_enroll(
                &printer,
                &url,
                Some("bootstrap-token-xyz"),
                None,
                None,
                Some("alice"),
            );
            assert!(result.is_ok(), "cmd_enroll should succeed: {result:?}");
            m.assert();
            drop(printer);

            let captured = strip_ansi(&cap.human());

            // Sanity: streaming portion present before the buffered Doc.
            assert!(
                captured.contains("Token Enrollment"),
                "missing streaming heading in:\n{captured}"
            );
            assert!(
                captured.contains("Enrolled as user 'alice'"),
                "missing streaming status line in:\n{captured}"
            );
            assert!(
                captured.contains("Next Steps"),
                "missing buffered section header in:\n{captured}"
            );
            assert!(
                captured.find("Token Enrollment").unwrap() < captured.find("Next Steps").unwrap(),
                "streaming surface must precede buffered surface in:\n{captured}"
            );

            // Bridge invariant: exactly one blank line between the last
            // streaming line and the first buffered line. Two newlines in
            // a row = one blank line; three or more = more than one.
            assert!(
                captured.contains("\n\n"),
                "expected at least one blank line in:\n{captured}"
            );
            assert!(
                !captured.contains("\n\n\n"),
                "expected at most one blank line gap in:\n{captured}"
            );

            // Normalize the mockito-allocated server URL (a 127.0.0.1
            // address with a random port) so the golden survives across
            // runs / hosts. Route the credential-save path through
            // `normalize_for_snapshot` so it posixifies on Windows before
            // substituting (production now emits forward-slash paths on
            // every OS via `to_posix_string`).
            let cred_path = tmp.path().join("device-credential.json");
            let normalized =
                cfgd_core::normalize_for_snapshot(&captured, &[(&cred_path, "<CRED_PATH>")]);
            let normalized = normalized.replace(&url, "<SERVER_URL>");
            // Normalize the host-dependent device-id (default_device_id
            // returns the running machine's hostname).
            let device_id = cfgd_core::hostname_string();
            let normalized = normalized.replace(&device_id, "<DEVICE_ID>");

            let snap_path =
                std::path::Path::new("tests/output_snapshots/enroll/cmd_token_flow.txt");
            if std::env::var("INSTA_UPDATE").as_deref() == Ok("always") || !snap_path.exists() {
                std::fs::create_dir_all(snap_path.parent().unwrap()).unwrap();
                std::fs::write(snap_path, &normalized).unwrap();
            } else {
                let expected = std::fs::read_to_string(snap_path).unwrap();
                // CRLF→LF: windows captures `\r\n`; committed snapshot is LF.
                let actual_norm = normalized.replace("\r\n", "\n");
                let expected_norm = expected.replace("\r\n", "\n");
                pretty_assertions::assert_eq!(
                    actual_norm,
                    expected_norm,
                    "snapshot mismatch: enroll/cmd_token_flow.txt"
                );
            }
        };
    }

    /// ANSI-stripping helper local to this module — mirrors the one in
    /// `tests/init_snapshots.rs`; both are tiny and isolated to keep the
    /// snapshot pipeline self-contained per test file.
    fn strip_ansi(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\u{1b}' && chars.peek() == Some(&'[') {
                chars.next();
                for inner in chars.by_ref() {
                    if inner == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn cmd_enroll_token_path_persists_desired_config_when_present() {
        let tmp = tempfile::tempdir().unwrap();
        {
            let _dir_env = cfgd_core::with_test_dir_env(
                cfgd_core::CFGD_STATE_DIR_ENV,
                Some(tmp.path().to_str().unwrap()),
            );
            let mut server = mockito::Server::new();
            // EnrollResponse with desiredConfig populated → exercises the
            // save_pending_server_config branch in finish_enrollment.
            let body = serde_json::json!({
                "status": "ok",
                "deviceId": "dev-abc-123",
                "apiKey": "key-xyz-789",
                "username": "alice",
                "team": null,
                "desiredConfig": {
                    "apiVersion": "cfgd.io/v1alpha1",
                    "kind": "Cfgd",
                    "metadata": {"name": "from-server"},
                    "spec": {}
                }
            })
            .to_string();
            let m = server
                .mock("POST", "/api/v1/enroll")
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(body)
                .create();

            let (printer, cap) = Printer::for_test_doc();
            let url = server.url();
            let result = cmd_enroll(&printer, &url, Some("token"), None, None, Some("alice"));
            assert!(result.is_ok(), "cmd_enroll should succeed: {result:?}");
            m.assert();
            drop(printer);
            let captured = cap.human();
            assert!(
                captured.contains("Server pushed desired config"),
                "expected desired-config notice in: {captured}"
            );
        };
    }

    #[test]
    fn build_enroll_error_method_mismatch_carries_kind_and_hint() {
        // Pure constructor — no HTTP, no state dir. The returned error carries the
        // kind as error_kind, merges extras, and attaches the per-kind hint.
        use crate::cli::CliErrorMeta;
        use crate::cli::init::enroll::build_enroll_error;

        let err = build_enroll_error(
            "https://example.com",
            "method_mismatch",
            "server uses token enrollment",
            serde_json::json!({"serverUrl": "https://example.com", "serverMethod": "token"}),
        );
        let meta = err
            .downcast_ref::<CliErrorMeta>()
            .expect("build_enroll_error returns CliErrorMeta");
        assert_eq!(meta.error_kind, "method_mismatch");
        assert_eq!(meta.name, "https://example.com");
        assert_eq!(meta.extras["serverMethod"], "token");
        assert!(
            meta.hints
                .iter()
                .any(|h| h.text.contains("bootstrap token")),
            "method_mismatch hint must reference bootstrap token: {:?}",
            meta.hints
        );
    }

    #[test]
    fn build_enroll_error_no_key_carries_kind_and_hint() {
        use crate::cli::CliErrorMeta;
        use crate::cli::init::enroll::build_enroll_error;

        let err = build_enroll_error(
            "device-1",
            "no_key",
            "no SSH key found",
            serde_json::json!({"checked": ["ssh-agent"]}),
        );
        let meta = err
            .downcast_ref::<CliErrorMeta>()
            .expect("build_enroll_error returns CliErrorMeta");
        assert_eq!(meta.error_kind, "no_key");
        assert_eq!(meta.extras["checked"], serde_json::json!(["ssh-agent"]));
        assert!(
            meta.hints.iter().any(|h| h
                .commands
                .iter()
                .any(|c| c.contains("--ssh-key") && c.contains("--gpg-key"))),
            "no_key hint must name both flag forms: {:?}",
            meta.hints
        );
    }

    #[test]
    fn build_enroll_error_signing_failed_carries_kind_and_hint() {
        use crate::cli::CliErrorMeta;
        use crate::cli::init::enroll::build_enroll_error;

        let err = build_enroll_error(
            "/bad/key",
            "signing_failed",
            "signing failed",
            serde_json::json!({"keyType": "ssh", "keyRef": "/bad/key"}),
        );
        let meta = err
            .downcast_ref::<CliErrorMeta>()
            .expect("build_enroll_error returns CliErrorMeta");
        assert_eq!(meta.error_kind, "signing_failed");
        assert_eq!(meta.extras["keyType"], "ssh");
        assert!(
            meta.hints
                .iter()
                .any(|h| h.text.contains("signing key") || h.text.contains("signing tool")),
            "signing_failed hint must advise on tool/key accessibility: {:?}",
            meta.hints
        );
    }

    #[test]
    fn build_enroll_error_unknown_kind_carries_no_hint() {
        use crate::cli::CliErrorMeta;
        use crate::cli::init::enroll::build_enroll_error;

        let err = build_enroll_error("x", "some_other_error", "boom", serde_json::json!({}));
        let meta = err
            .downcast_ref::<CliErrorMeta>()
            .expect("build_enroll_error returns CliErrorMeta");
        assert_eq!(meta.error_kind, "some_other_error");
        assert!(
            meta.hints.is_empty(),
            "an unknown kind must carry no hint: {:?}",
            meta.hints
        );
    }

    #[test]
    fn cmd_enroll_token_path_emits_warning_when_credential_save_fails() {
        // If the state dir is a file (not a directory), save_credential cannot
        // create the parent directory → the Err arm at lines 220-226 fires.
        // cmd_enroll must still return Ok (save failure is non-fatal — it warns
        // and continues) and the printer must carry the failure message.
        let tmp = tempfile::tempdir().unwrap();
        let blocker = tmp.path().join("blocker");
        std::fs::write(&blocker, "I am a file, not a dir").unwrap();
        {
            let _dir_env = cfgd_core::with_test_dir_env(
                cfgd_core::CFGD_STATE_DIR_ENV,
                Some(blocker.to_str().unwrap()),
            );
            let mut server = mockito::Server::new();
            let _m = server
                .mock("POST", "/api/v1/enroll")
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(
                    serde_json::json!({
                        "status": "ok",
                        "deviceId": "dev-fail-cred",
                        "apiKey": "key-fail-cred",
                        "username": "charlie",
                    })
                    .to_string(),
                )
                .create();

            let (printer, cap) = Printer::for_test_doc();
            let url = server.url();
            let result = cmd_enroll(&printer, &url, Some("tok"), None, None, Some("charlie"));
            drop(printer);
            let human = cap.human();

            assert!(
                result.is_ok(),
                "credential-save failure must not fail cmd_enroll: {result:?}"
            );
            assert!(
                human.contains("Failed to save credential")
                    && human.contains("run `cfgd enroll` again"),
                "save-failure warning must appear in output: {human}"
            );
        };
    }

    #[test]
    #[cfg(unix)]
    fn cmd_enroll_token_path_logs_warn_when_pending_config_save_fails() {
        // Drive the `save_pending_server_config` Err branch at lines 238-239.
        // Strategy: state dir is valid + writable so save_credential succeeds,
        // but `pending-server-config.json` already exists as a DIRECTORY so
        // atomic_write_str (temp+rename) cannot write to that path → Err →
        // tracing::warn fires and cmd_enroll still returns Ok.
        let tmp = tempfile::tempdir().unwrap();
        let blocker = tmp.path().join("pending-server-config.json");
        std::fs::create_dir_all(&blocker).unwrap();

        {
            let _dir_env = cfgd_core::with_test_dir_env(
                cfgd_core::CFGD_STATE_DIR_ENV,
                Some(tmp.path().to_str().unwrap()),
            );
            let mut server = mockito::Server::new();
            let _m = server
                .mock("POST", "/api/v1/enroll")
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(
                    serde_json::json!({
                        "status": "ok",
                        "deviceId": "dev-pdcfg",
                        "apiKey": "key-pdcfg",
                        "username": "dave",
                        "desiredConfig": {"apiVersion": "cfgd.io/v1alpha1", "kind": "Cfgd"}
                    })
                    .to_string(),
                )
                .create();

            let printer = super::quiet_printer();
            let url = server.url();
            let result = cmd_enroll(&printer, &url, Some("tok"), None, None, Some("dave"));
            assert!(
                result.is_ok(),
                "pending-config save failure must not fail cmd_enroll: {result:?}"
            );
            assert!(
                tmp.path().join("device-credential.json").exists(),
                "credential must still be written even when pending-config save fails"
            );
        };
    }

    #[test]
    fn build_enroll_final_doc_carries_all_output_fields() {
        use crate::cli::init::enroll::{EnrollOutput, build_enroll_final_doc};

        let output = EnrollOutput {
            server_url: "https://cfgd.example.com".to_string(),
            device_id: "test-device-123".to_string(),
            username: "bob".to_string(),
            team: Some("infrastructure".to_string()),
        };

        let (printer, cap) = Printer::for_test_doc();
        printer.emit(build_enroll_final_doc(&output));
        drop(printer);

        let json = cap.json().expect("emit must produce JSON payload");
        assert_eq!(
            json["serverUrl"], "https://cfgd.example.com",
            "serverUrl must be present: {json}"
        );
        assert_eq!(
            json["deviceId"], "test-device-123",
            "deviceId must be present: {json}"
        );
        assert_eq!(json["username"], "bob", "username must be present: {json}");
        assert_eq!(
            json["team"], "infrastructure",
            "team must be present when Some: {json}"
        );

        let human = cap.human();
        assert!(
            human.contains("Next Steps"),
            "final doc must include Next Steps section: {human}"
        );
    }

    #[test]
    fn build_enroll_final_doc_omits_team_when_none() {
        use crate::cli::init::enroll::{EnrollOutput, build_enroll_final_doc};

        let output = EnrollOutput {
            server_url: "https://srv.example".to_string(),
            device_id: "d1".to_string(),
            username: "carol".to_string(),
            team: None,
        };

        let (printer, cap) = Printer::for_test_doc();
        printer.emit(build_enroll_final_doc(&output));
        drop(printer);

        let json = cap.json().expect("emit must produce JSON payload");
        assert!(
            json.get("team").is_none() || json["team"].is_null(),
            "team must be absent when None: {json}"
        );
    }

    #[test]
    fn cmd_enroll_connection_refused_returns_err() {
        // Port 1 is never listening — every connection attempt fails
        // immediately. cmd_enroll must propagate the network error as Err.
        let tmp = tempfile::tempdir().unwrap();
        {
            let _dir_env = cfgd_core::with_test_dir_env(
                cfgd_core::CFGD_STATE_DIR_ENV,
                Some(tmp.path().to_str().unwrap()),
            );
            let printer = super::quiet_printer();
            let result = cmd_enroll(
                &printer,
                "http://127.0.0.1:1",
                Some("any-token"),
                None,
                None,
                Some("alice"),
            );
            assert!(
                result.is_err(),
                "connection-refused must surface as Err, got Ok"
            );
            assert!(
                !tmp.path().join("device-credential.json").exists(),
                "no credential must be written on connection failure"
            );
        };
    }

    #[test]
    fn cmd_enroll_token_path_gateway_500_returns_err() {
        // 500 triggers the retry loop then surfaces an error; no credential written.
        let tmp = tempfile::tempdir().unwrap();
        {
            let _dir_env = cfgd_core::with_test_dir_env(
                cfgd_core::CFGD_STATE_DIR_ENV,
                Some(tmp.path().to_str().unwrap()),
            );
            let mut server = mockito::Server::new();
            let _m = server
                .mock("POST", "/api/v1/enroll")
                .with_status(500)
                .with_body("internal server error")
                .expect_at_least(2)
                .create();

            let printer = super::quiet_printer();
            let url = server.url();
            let result = cmd_enroll(&printer, &url, Some("tok"), None, None, Some("alice"));
            assert!(
                result.is_err(),
                "gateway 500 must surface as Err, got: {result:?}"
            );
            assert!(
                !tmp.path().join("device-credential.json").exists(),
                "no credential must be written after 500 response"
            );
        };
    }

    #[test]
    #[serial]
    fn cmd_enroll_key_based_with_ssh_key_flag_reaches_signing_step() {
        // --ssh-key supplied → method_mismatch path skipped, key auto-detection
        // skipped, code reaches sign_with_ssh. With an invalid key path,
        // sign_with_ssh Errs and the signing_failed error Doc is emitted.
        // This pins the `key_type=Ssh` / explicit-ssh-key arm.
        // Route ssh-keygen at a nonexistent binary so signing fails fast and
        // deterministically on every OS (a real Windows ssh-keygen would block
        // on a console passphrase prompt).
        let _kg = cfgd_core::test_helpers::EnvVarGuard::set(
            cfgd_core::CFGD_SSH_KEYGEN_BIN_ENV,
            "/nonexistent/ssh-keygen",
        );
        let tmp = tempfile::tempdir().unwrap();
        {
            let _dir_env = cfgd_core::with_test_dir_env(
                cfgd_core::CFGD_STATE_DIR_ENV,
                Some(tmp.path().to_str().unwrap()),
            );
            let mut server = mockito::Server::new();
            let _info = server
                .mock("GET", "/api/v1/enroll/info")
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(r#"{"method":"key"}"#)
                .create();
            let _challenge = server
                .mock("POST", "/api/v1/enroll/challenge")
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(
                    r#"{"challengeId":"ch-1","nonce":"sign-this","expiresAt":"2099-01-01T00:00:00Z"}"#,
                )
                .create();

            let (printer, _cap) = Printer::for_test_doc();
            let url = server.url();
            let result = cmd_enroll(
                &printer,
                &url,
                None,
                Some("/nonexistent/fake.pub"),
                None,
                Some("alice"),
            );

            let err = result.expect_err("sign_with_ssh on a nonexistent key must fail");
            let meta = err
                .downcast_ref::<crate::cli::CliErrorMeta>()
                .expect("signing failure returns CliErrorMeta");
            assert_eq!(
                meta.error_kind, "signing_failed",
                "signing failure must carry the signing_failed kind: {meta:?}"
            );
            assert_eq!(
                meta.extras["keyType"], "ssh",
                "extras must record the SSH key type: {:?}",
                meta.extras
            );
        };
    }

    #[test]
    #[serial]
    fn cmd_enroll_key_based_with_gpg_key_flag_reaches_signing_step() {
        // --gpg-key supplied → KeyType::Gpg arm exercised. sign_with_gpg with
        // a bogus key ID either Errs (gpg not installed) or Errs (key not
        // found) — either way sign_with_gpg returns Err and signing_failed Doc fires.
        // Route gpg at a nonexistent binary so the signing failure is
        // deterministic regardless of whether the host has gpg installed.
        let _gpg = cfgd_core::test_helpers::EnvVarGuard::set(
            crate::seams::GPG_BIN_ENV,
            "/nonexistent/gpg",
        );
        let tmp = tempfile::tempdir().unwrap();
        {
            let _dir_env = cfgd_core::with_test_dir_env(
                cfgd_core::CFGD_STATE_DIR_ENV,
                Some(tmp.path().to_str().unwrap()),
            );
            let mut server = mockito::Server::new();
            let _info = server
                .mock("GET", "/api/v1/enroll/info")
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(r#"{"method":"key"}"#)
                .create();
            let _challenge = server
                .mock("POST", "/api/v1/enroll/challenge")
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(
                    r#"{"challengeId":"ch-2","nonce":"gpg-nonce","expiresAt":"2099-01-01T00:00:00Z"}"#,
                )
                .create();

            let (printer, _cap) = Printer::for_test_doc();
            let url = server.url();
            let result = cmd_enroll(
                &printer,
                &url,
                None,
                None,
                Some("DEADBEEFNONEXISTENTKEYID"),
                Some("alice"),
            );

            let err = result.expect_err("sign_with_gpg on a nonexistent key must fail");
            let meta = err
                .downcast_ref::<crate::cli::CliErrorMeta>()
                .expect("signing failure returns CliErrorMeta");
            assert_eq!(
                meta.error_kind, "signing_failed",
                "signing failure must carry the signing_failed kind: {meta:?}"
            );
            assert_eq!(
                meta.extras["keyType"], "gpg",
                "extras must record the GPG key type: {:?}",
                meta.extras
            );
        };
    }

    #[test]
    #[serial]
    fn cmd_enroll_token_path_derives_username_from_user_env() {
        // When username=None, cmd_enroll reads $USER. Verify the credential
        // is written and the enrollment response username (not the env value)
        // is what gets stored in the credential.
        let tmp = tempfile::tempdir().unwrap();
        {
            let _dir_env = cfgd_core::with_test_dir_env(
                cfgd_core::CFGD_STATE_DIR_ENV,
                Some(tmp.path().to_str().unwrap()),
            );
            with_test_env_var("USER", Some("env-driven-user"), || {
                let mut server = mockito::Server::new();
                let _m = server
                    .mock("POST", "/api/v1/enroll")
                    .with_status(200)
                    .with_header("content-type", "application/json")
                    .with_body(
                        serde_json::json!({
                            "status": "ok",
                            "deviceId": "dev-env",
                            "apiKey": "key-env",
                            "username": "server-side-user",
                        })
                        .to_string(),
                    )
                    .create();

                let printer = super::quiet_printer();
                let url = server.url();
                let result = cmd_enroll(&printer, &url, Some("tok"), None, None, None);
                assert!(
                    result.is_ok(),
                    "username-from-env enrollment must succeed: {result:?}"
                );
                let cred_path = tmp.path().join("device-credential.json");
                let cred: serde_json::Value =
                    serde_json::from_str(&std::fs::read_to_string(&cred_path).unwrap()).unwrap();
                assert_eq!(
                    cred["username"], "server-side-user",
                    "credential must store server-returned username: {cred}"
                );
            });
        };
    }

    #[test]
    fn cmd_enroll_token_path_no_team_in_response_omits_team_from_credential() {
        // EnrollResponse with team=null → finish_enrollment's `if let Some(ref team)`
        // arm is skipped; credential is written without a team field.
        let tmp = tempfile::tempdir().unwrap();
        {
            let _dir_env = cfgd_core::with_test_dir_env(
                cfgd_core::CFGD_STATE_DIR_ENV,
                Some(tmp.path().to_str().unwrap()),
            );
            let mut server = mockito::Server::new();
            let _m = server
                .mock("POST", "/api/v1/enroll")
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(
                    serde_json::json!({
                        "status": "ok",
                        "deviceId": "dev-noteam",
                        "apiKey": "key-noteam",
                        "username": "solo",
                    })
                    .to_string(),
                )
                .create();

            let printer = super::quiet_printer();
            let url = server.url();
            let result = cmd_enroll(&printer, &url, Some("tok"), None, None, Some("solo"));
            assert!(
                result.is_ok(),
                "no-team enrollment must succeed: {result:?}"
            );
            let cred: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(tmp.path().join("device-credential.json")).unwrap(),
            )
            .unwrap();
            assert!(
                cred.get("team").is_none() || cred["team"].is_null(),
                "credential team field must be absent/null when response has no team: {cred}"
            );
        };
    }

    #[test]
    #[serial]
    fn cmd_enroll_key_based_auto_detects_ssh_key_in_home() {
        // When neither --ssh-key nor --gpg-key is provided and detect_ssh_key
        // finds a key in $HOME/.ssh, the `Some(path)` arm is taken. With a fake
        // key file, sign_with_ssh fails → cmd_enroll returns the signing_failed
        // CliErrorMeta carrier. This pins the auto-detect branch alongside the
        // explicit-flag tests. The "Using SSH key: <path>" info line is still
        // emitted by detect_ssh_key, so the human surface names the key.
        let tmp = tempfile::tempdir().unwrap();
        let ssh_dir = tmp.path().join(".ssh");
        std::fs::create_dir_all(&ssh_dir).unwrap();
        std::fs::write(ssh_dir.join("id_ed25519.pub"), b"ssh-ed25519 AAAA fake-key").unwrap();
        let _home_guard = cfgd_core::with_test_home_guard(tmp.path());
        // detect_ssh_key still finds and names the .pub; only the signing step is
        // routed at a nonexistent ssh-keygen so it fails fast on every OS.
        let _kg = cfgd_core::test_helpers::EnvVarGuard::set(
            cfgd_core::CFGD_SSH_KEYGEN_BIN_ENV,
            "/nonexistent/ssh-keygen",
        );

        {
            let _dir_env = cfgd_core::with_test_dir_env(
                cfgd_core::CFGD_STATE_DIR_ENV,
                Some(tmp.path().to_str().unwrap()),
            );
            let mut server = mockito::Server::new();
            let _info = server
                .mock("GET", "/api/v1/enroll/info")
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(r#"{"method":"key"}"#)
                .create();
            let _challenge = server
                .mock("POST", "/api/v1/enroll/challenge")
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(
                    r#"{"challengeId":"auto-ch","nonce":"auto-nonce","expiresAt":"2099-01-01T00:00:00Z"}"#,
                )
                .create();

            let (printer, cap) = Printer::for_test_doc();
            let url = server.url();
            let result = cmd_enroll(&printer, &url, None, None, None, Some("alice"));
            drop(printer);
            let human = cap.human();

            let err = result.expect_err("sign_with_ssh on a fake key must fail");
            assert_eq!(
                err.downcast_ref::<crate::cli::CliErrorMeta>()
                    .expect("signing failure returns CliErrorMeta")
                    .error_kind,
                "signing_failed",
                "auto-detect signing failure must carry the signing_failed kind"
            );
            assert!(
                human.contains("id_ed25519") || human.contains("SSH"),
                "auto-detect info line must reference the discovered key: {human}"
            );
        };
    }
}

// ─── cmd_init --from <url> against local bare repo ──────────────────────────
//
// These tests drive `cmd_init` with `args.from = Some(<file:// URL>)` to
// exercise the clone-from-URL orchestration path. The `cli/init/source.rs`
// `is_clonable_source` predicate matches any value ending in `.git`, so a bare
// repo at `<tmp>/upstream.git` works without an env var gate.

#[cfg(unix)]
mod cmd_init_from_local_bare {
    use super::*;
    use std::path::{Path, PathBuf};

    /// Initialise a bare upstream + a working source repo, commit a populated
    /// cfgd config tree (cfgd.yaml + profiles/default.yaml), and push the
    /// branch to the bare. Returns the bare path that ends in `.git` — so
    /// `is_clonable_source` treats `file://<bare>` as a clonable git source.
    fn make_bare_config_repo(tmp_root: &Path) -> PathBuf {
        let bare = tmp_root.join("upstream.git");
        let _bare_repo = git2::Repository::init_bare(&bare).unwrap();

        let src = tmp_root.join("src");
        let src_repo = git2::Repository::init(&src).unwrap();
        std::fs::write(
            src.join("cfgd.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: cloned-cfg\nspec:\n  profile: default\n",
        )
        .unwrap();
        std::fs::create_dir_all(src.join("profiles")).unwrap();
        std::fs::write(
            src.join("profiles").join("default.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec: {}\n",
        )
        .unwrap();
        let mut index = src_repo.index().unwrap();
        index.add_path(Path::new("cfgd.yaml")).unwrap();
        index.add_path(Path::new("profiles/default.yaml")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = src_repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        src_repo
            .commit(Some("HEAD"), &sig, &sig, "initial", &tree, &[])
            .unwrap();
        drop(tree);
        let bare_url = cfgd_core::test_helpers::file_url(&bare);
        let mut remote = src_repo.remote("origin", &bare_url).unwrap();
        let branch = src_repo
            .head()
            .unwrap()
            .shorthand()
            .unwrap_or("master")
            .to_string();
        remote
            .push(&[&format!("refs/heads/{branch}:refs/heads/{branch}")], None)
            .unwrap();
        bare
    }

    /// Initialise a bare repo + a working source that has NO cfgd.yaml — the
    /// clone succeeds, but later orchestration (e.g. `--apply`) cannot find a
    /// config. Returns the bare path so `file://<bare>` is clonable.
    fn make_bare_empty_repo(tmp_root: &Path) -> PathBuf {
        let bare = tmp_root.join("empty.git");
        let _bare_repo = git2::Repository::init_bare(&bare).unwrap();
        let src = tmp_root.join("empty-src");
        let src_repo = git2::Repository::init(&src).unwrap();
        std::fs::write(src.join("README.md"), "no cfgd here").unwrap();
        let mut index = src_repo.index().unwrap();
        index.add_path(Path::new("README.md")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = src_repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        src_repo
            .commit(Some("HEAD"), &sig, &sig, "initial", &tree, &[])
            .unwrap();
        drop(tree);
        let bare_url = cfgd_core::test_helpers::file_url(&bare);
        let mut remote = src_repo.remote("origin", &bare_url).unwrap();
        let branch = src_repo
            .head()
            .unwrap()
            .shorthand()
            .unwrap_or("master")
            .to_string();
        remote
            .push(&[&format!("refs/heads/{branch}:refs/heads/{branch}")], None)
            .unwrap();
        bare
    }

    #[test]
    fn cmd_init_from_url_clones_into_target_and_skips_workflow_generation() {
        let tmp = tempfile::tempdir().unwrap();
        let bare = make_bare_config_repo(tmp.path());
        let target = tmp.path().join("dst");
        let url = cfgd_core::test_helpers::file_url(&bare);

        let printer = quiet_printer();
        let args = InitArgs {
            migration_gate: inert_migration_gate(),
            on_conflict: crate::cli::OnConflict::Ask,
            path: Some(target.to_str().unwrap()),
            from: Some(&url),
            branch: None,
            name: None,
            apply: false,
            dry_run: false,
            yes: false,
            install_daemon: false,
            theme: None,
            apply_profile: None,
            host_profile: None,
            daemon_profile: None,
            apply_modules: &[],
            cache_dir: None,
            state_dir: None,
            runtime_dir: None,
            scope: cfgd_core::Scope::User,
        };
        cmd_init_guarded(&printer, &args).expect("cmd_init --from should succeed");

        // The cloned cfgd.yaml lands at the target.
        let cfg_yaml = std::fs::read_to_string(target.join("cfgd.yaml")).unwrap();
        assert!(
            cfg_yaml.contains("cloned-cfg"),
            "cloned cfgd.yaml should preserve the upstream `name` field: {cfg_yaml}"
        );
        // The profile from the source is preserved.
        assert!(
            target.join("profiles").join("default.yaml").is_file(),
            "profile dir should have been cloned"
        );
        // `regenerate_workflow` runs only for scaffolded repos; with --from
        // present, the .github/workflows directory must NOT be auto-written.
        assert!(
            !target.join(".github").join("workflows").exists(),
            "workflow generation must be skipped for cloned repos"
        );
    }

    #[test]
    fn cmd_init_from_url_with_theme_injects_theme_into_cloned_config() {
        let tmp = tempfile::tempdir().unwrap();
        let bare = make_bare_config_repo(tmp.path());
        let target = tmp.path().join("dst");
        let url = cfgd_core::test_helpers::file_url(&bare);

        let printer = quiet_printer();
        let args = InitArgs {
            migration_gate: inert_migration_gate(),
            on_conflict: crate::cli::OnConflict::Ask,
            path: Some(target.to_str().unwrap()),
            from: Some(&url),
            branch: None,
            name: None,
            apply: false,
            dry_run: false,
            yes: false,
            install_daemon: false,
            theme: Some("solarized-dark"),
            apply_profile: None,
            host_profile: None,
            daemon_profile: None,
            apply_modules: &[],
            cache_dir: None,
            state_dir: None,
            runtime_dir: None,
            scope: cfgd_core::Scope::User,
        };
        cmd_init_guarded(&printer, &args).expect("cmd_init --from --theme should succeed");

        let cfg_yaml = std::fs::read_to_string(target.join("cfgd.yaml")).unwrap();
        assert!(
            cfg_yaml.contains("solarized-dark"),
            "cloned cfgd.yaml should have been rewritten with the theme: {cfg_yaml}"
        );
    }

    #[test]
    fn cmd_init_from_url_handles_repo_without_cfgd_yaml() {
        // Repo clones successfully but contains no cfgd.yaml — the function
        // should still return Ok (theme injection is gated on cfgd.yaml
        // existing). This exercises the `config_path.exists()` false-arm.
        let tmp = tempfile::tempdir().unwrap();
        let bare = make_bare_empty_repo(tmp.path());
        let target = tmp.path().join("empty-dst");
        let url = cfgd_core::test_helpers::file_url(&bare);

        let printer = quiet_printer();
        let args = InitArgs {
            migration_gate: inert_migration_gate(),
            on_conflict: crate::cli::OnConflict::Ask,
            path: Some(target.to_str().unwrap()),
            from: Some(&url),
            branch: None,
            name: None,
            apply: false,
            dry_run: false,
            yes: false,
            install_daemon: false,
            theme: Some("dark"),
            apply_profile: None,
            host_profile: None,
            daemon_profile: None,
            apply_modules: &[],
            cache_dir: None,
            state_dir: None,
            runtime_dir: None,
            scope: cfgd_core::Scope::User,
        };
        cmd_init_guarded(&printer, &args).expect("clone of empty repo should still return Ok");

        // README.md from the source is present.
        assert!(target.join("README.md").is_file());
        // No cfgd.yaml in source → none in target. Theme injection skipped.
        assert!(!target.join("cfgd.yaml").exists());
    }
}

// ─── cmd_init --apply orchestration ──────────────────────────────────────────
//
// Cover the apply branch of cmd_init that scaffolds and immediately applies
// the resulting plan. `CFGD_STATE_DIR` redirects the state store away from
// `~/.local/state/cfgd/`; `with_test_home_guard` keeps the module-cache lookup
// off real disk.

#[cfg(unix)]
mod cmd_init_apply_orchestration {
    use super::*;
    use serial_test::serial;

    /// Resolve the state directory to `dir` on this thread for the duration
    /// of a closure.
    fn with_state_dir<F: FnOnce()>(dir: &std::path::Path, f: F) {
        let _state_dir = cfgd_core::with_test_dir_env(cfgd_core::CFGD_STATE_DIR_ENV, dir.to_str());
        f();
    }

    #[test]
    fn cmd_init_with_apply_on_freshly_scaffolded_dir_bails_when_no_profile_exists() {
        // Fresh scaffold creates cfgd.yaml without an active profile and no
        // profile files in profiles/. With --apply set, cmd_init delegates to
        // pick_profile which bails — a real orchestration-state contract:
        // scaffold + apply only works after at least one profile is created.
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let target = tmp.path().join("config");
        std::fs::create_dir_all(&target).unwrap();
        let state_dir = tmp.path().join("state");

        let printer = quiet_printer();
        with_state_dir(&state_dir, || {
            let args = InitArgs {
                migration_gate: inert_migration_gate(),
                on_conflict: crate::cli::OnConflict::Ask,
                path: Some(target.to_str().unwrap()),
                from: None,
                branch: None,
                name: Some("apply-test"),
                apply: true,
                dry_run: false,
                yes: true,
                install_daemon: false,
                theme: None,
                apply_profile: None,
                host_profile: None,
                daemon_profile: None,
                apply_modules: &[],
                cache_dir: None,
                state_dir: None,
                runtime_dir: None,
                scope: cfgd_core::Scope::User,
            };
            let err = cmd_init_guarded(&printer, &args)
                .expect_err("scaffold+apply without profile should surface pick_profile bail");
            let msg = err.to_string();
            assert!(
                msg.contains("No profiles found"),
                "error should explain why apply cannot proceed: {msg}"
            );
        });

        // Scaffold still landed before the apply bail.
        assert!(target.join("cfgd.yaml").exists());
        assert!(target.join("profiles").is_dir());
    }

    #[test]
    fn cmd_init_with_apply_module_unknown_name_bails() {
        // --apply-module on a name that doesn't resolve to a local or remote
        // module triggers the validation bail before reconciler.plan().
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let target = tmp.path().join("config");
        std::fs::create_dir_all(&target).unwrap();
        let state_dir = tmp.path().join("state");

        let printer = quiet_printer();
        with_state_dir(&state_dir, || {
            let modules = vec!["ghost-module".to_string()];
            let args = InitArgs {
                migration_gate: inert_migration_gate(),
                on_conflict: crate::cli::OnConflict::Ask,
                path: Some(target.to_str().unwrap()),
                from: None,
                branch: None,
                name: Some("apply-modules-test"),
                apply: false,
                dry_run: false,
                yes: true,
                install_daemon: false,
                theme: None,
                apply_profile: None,
                host_profile: None,
                daemon_profile: None,
                apply_modules: &modules,
                cache_dir: None,
                state_dir: None,
                runtime_dir: None,
                scope: cfgd_core::Scope::User,
            };
            let err = cmd_init_guarded(&printer, &args)
                .expect_err("--apply-module on unknown module should bail");
            let msg = err.to_string();
            assert!(
                msg.contains("ghost-module") && msg.contains("not found"),
                "error should explain that ghost-module isn't found: {msg}"
            );
            // Same typed error, exit 6, that `cfgd apply --module ghost-module`
            // resolves to — an unknown `--apply-module` name is not a distinct
            // failure mode from `apply --module`'s.
            assert_eq!(
                cfgd_core::exit::exit_code_for_error(
                    err.downcast_ref::<cfgd_core::errors::CfgdError>()
                        .expect("the typed ModuleError::NotFound survives the CliErrorMeta wrap")
                ),
                cfgd_core::exit::ExitCode::NotFound
            );
        });
    }

    #[test]
    fn cmd_init_with_apply_profile_unknown_name_maps_to_not_found_exit_code() {
        // --apply-profile pointing at a profile that doesn't exist on disk
        // surfaces a clear error from the profile-validation arm.
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let target = tmp.path().join("config");
        std::fs::create_dir_all(&target).unwrap();
        let state_dir = tmp.path().join("state");

        let printer = quiet_printer();
        with_state_dir(&state_dir, || {
            let args = InitArgs {
                migration_gate: inert_migration_gate(),
                on_conflict: crate::cli::OnConflict::Ask,
                path: Some(target.to_str().unwrap()),
                from: None,
                branch: None,
                name: Some("apply-profile-test"),
                apply: false,
                dry_run: false,
                yes: true,
                install_daemon: false,
                theme: None,
                apply_profile: Some("missing-profile"),
                host_profile: None,
                daemon_profile: None,
                apply_modules: &[],
                cache_dir: None,
                state_dir: None,
                runtime_dir: None,
                scope: cfgd_core::Scope::User,
            };
            let err = cmd_init_guarded(&printer, &args)
                .expect_err("--apply-profile on missing profile should bail");
            let msg = err.to_string();
            assert!(
                msg.contains("missing-profile") && msg.contains("not found"),
                "error should reference missing-profile: {msg}"
            );
            // Typed routing: exit-6 uniformity with every other
            // missing-profile site (was anyhow::bail! → exit 1).
            assert_eq!(
                crate::cli::exit_code_for_anyhow(&err),
                cfgd_core::exit::ExitCode::NotFound,
            );
        });
    }

    /// Stage a working source repo + bare remote at `<tmp>/upstream.git` whose
    /// committed tree has `cfgd.yaml` + `profiles/default.yaml` (empty profile,
    /// no inherits / packages / modules). Mirror of the helper inside the
    /// sibling `cmd_init_from_local_bare` module — duplicated locally because
    /// Rust visibility forbids sharing a sibling-private helper across two
    /// `#[cfg(unix)] mod` blocks without exposing it crate-wide. `extra_spec`
    /// is appended to `spec:` verbatim, for a caller needing a declared field
    /// the empty config carries none of.
    fn make_bare_config_repo_with_default(
        tmp_root: &std::path::Path,
        extra_spec: &str,
    ) -> std::path::PathBuf {
        make_bare_repo_holding(
            tmp_root,
            &[
                (
                    "cfgd.yaml",
                    &format!(
                        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: cloned-cfg\nspec:\n  profile: default\n{extra_spec}"
                    ),
                ),
                ("profiles/default.yaml", DEFAULT_PROFILE),
            ],
        )
    }

    const DEFAULT_PROFILE: &str =
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec: {}\n";

    /// A bare repository whose one commit holds `files`, each a path relative
    /// to the repository root and its contents.
    fn make_bare_repo_holding(
        tmp_root: &std::path::Path,
        files: &[(&str, &str)],
    ) -> std::path::PathBuf {
        let bare = tmp_root.join("upstream.git");
        let _bare_repo = git2::Repository::init_bare(&bare).unwrap();

        let src = tmp_root.join("src");
        let src_repo = git2::Repository::init(&src).unwrap();
        let mut index = src_repo.index().unwrap();
        for (path, contents) in files {
            let file = src.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, contents).unwrap();
            index.add_path(std::path::Path::new(path)).unwrap();
        }
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = src_repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        src_repo
            .commit(Some("HEAD"), &sig, &sig, "initial", &tree, &[])
            .unwrap();
        drop(tree);
        let bare_url = cfgd_core::test_helpers::file_url(&bare);
        let mut remote = src_repo.remote("origin", &bare_url).unwrap();
        let branch = src_repo
            .head()
            .unwrap()
            .shorthand()
            .unwrap_or("master")
            .to_string();
        remote
            .push(&[&format!("refs/heads/{branch}:refs/heads/{branch}")], None)
            .unwrap();
        bare
    }

    #[test]
    fn cmd_init_from_url_with_apply_drives_profile_branch_via_dry_run() {
        // `--from <bare> --apply --dry-run` exercises the profile-based apply
        // arm end-to-end:
        //   clone → resolve_profile → build_registry → reconciler.plan() →
        //   apply_plan(dry_run=true) → "Nothing to do" early return.
        // The cloned profile is empty, so plan.total_actions() == 0, hitting
        // the apply_plan zero-action branch.
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let bare = make_bare_config_repo_with_default(tmp.path(), "");
        let target = tmp.path().join("dst");
        let state_dir = tmp.path().join("state");
        let url = cfgd_core::test_helpers::file_url(&bare);

        let (printer, cap) = Printer::for_test_doc();
        with_state_dir(&state_dir, || {
            let args = InitArgs {
                migration_gate: inert_migration_gate(),
                on_conflict: crate::cli::OnConflict::Ask,
                path: Some(target.to_str().unwrap()),
                from: Some(&url),
                branch: None,
                name: None,
                apply: true,
                dry_run: true,
                yes: true,
                install_daemon: false,
                theme: None,
                apply_profile: None,
                host_profile: None,
                daemon_profile: None,
                apply_modules: &[],
                cache_dir: None,
                state_dir: None,
                runtime_dir: None,
                scope: cfgd_core::Scope::User,
            };
            cmd_init_guarded(&printer, &args).expect("--from + --apply --dry-run should succeed");
        });

        drop(printer);
        let out = cfgd_core::output::strip_ansi(&cap.human());
        // The run header's `Profile` row is what names the branch now that
        // both arms render the one skeleton: the module-only arm resolves no
        // profile and omits the row entirely.
        assert!(
            out.contains("Profile  default"),
            "should enter the profile-based apply branch: {out}"
        );
        // Empty profile -> 0 planned actions -> the apply_plan no-op success.
        assert!(
            out.contains("Nothing to do") || out.contains("already configured"),
            "0-action plan should reach the 'Nothing to do' early return: {out}"
        );
    }

    /// `cfgd init --apply-profile` is the fourth surface that reports on a run
    /// under a resolved profile, and its header comes from the same builder as
    /// `status` / `diff` / `sync`. It cannot join the class pin's shared
    /// fixture: `cmd_init` returns early on a directory that already holds a
    /// `cfgd.yaml` unless `--from` names a checkout, so the only way to reach
    /// its apply arm is to clone one. The source it declares is unreachable on
    /// purpose — the row is read off `spec.sources[]`, never off what a fetch
    /// put in the cache.
    #[test]
    fn cmd_init_apply_profile_names_the_sources_its_config_declares() {
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let bare = make_bare_config_repo_with_default(
            tmp.path(),
            "  sources:\n    - name: team\n      origin:\n        type: Git\n        url: https://example.invalid/team.git\n        branch: main\n      subscription:\n        profile: shared\n",
        );
        let target = tmp.path().join("dst");
        let state_dir = tmp.path().join("state");
        let url = cfgd_core::test_helpers::file_url(&bare);

        let (printer, cap) = Printer::for_test_doc();
        with_state_dir(&state_dir, || {
            let args = InitArgs {
                migration_gate: inert_migration_gate(),
                on_conflict: crate::cli::OnConflict::Ask,
                path: Some(target.to_str().unwrap()),
                from: Some(&url),
                branch: None,
                name: None,
                apply: true,
                dry_run: true,
                yes: true,
                install_daemon: false,
                theme: None,
                apply_profile: Some("default"),
                host_profile: None,
                daemon_profile: None,
                apply_modules: &[],
                cache_dir: None,
                state_dir: None,
                runtime_dir: None,
                scope: cfgd_core::Scope::User,
            };
            cmd_init_guarded(&printer, &args).expect("--from + --apply-profile should succeed");
        });

        drop(printer);
        let out = cfgd_core::output::strip_ansi(&cap.human());
        let sources_at = out
            .find("Sources  team (profile shared)")
            .unwrap_or_else(|| panic!("init's header must name the declared source: {out}"));
        let profile_at = out
            .find("Profile  default")
            .unwrap_or_else(|| panic!("init's header must name the profile: {out}"));
        assert!(
            sources_at < profile_at,
            "the header reads outward in: what composed the config before what it resolved to: {out}"
        );
    }

    #[test]
    fn cmd_init_from_url_with_apply_profile_flag_persists_profile_to_cfgd_yaml() {
        // `--apply-profile default` on a cloned repo should:
        //   1. validate profiles/default.yaml exists
        //   2. write spec.profile=default into cfgd.yaml (even though the
        //      clone already has it — exercises the mutate-on-set arm)
        //   3. run the profile-based apply (an empty profile → zero-action exit)
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let bare = make_bare_config_repo_with_default(tmp.path(), "");
        let target = tmp.path().join("dst");
        let state_dir = tmp.path().join("state");
        let url = cfgd_core::test_helpers::file_url(&bare);

        let (printer, cap) = Printer::for_test_doc();
        with_state_dir(&state_dir, || {
            let args = InitArgs {
                migration_gate: inert_migration_gate(),
                on_conflict: crate::cli::OnConflict::Ask,
                path: Some(target.to_str().unwrap()),
                from: Some(&url),
                branch: None,
                name: None,
                apply: false,
                dry_run: false,
                yes: true,
                install_daemon: false,
                theme: None,
                apply_profile: Some("default"),
                host_profile: None,
                daemon_profile: None,
                apply_modules: &[],
                cache_dir: None,
                state_dir: None,
                runtime_dir: None,
                scope: cfgd_core::Scope::User,
            };
            cmd_init_guarded(&printer, &args)
                .expect("--apply-profile default should drive apply branch");
        });

        drop(printer);
        // "Set active profile" and its qualifier ("default") render in
        // separate theme slots; strip SGR before matching content.
        let out = cfgd_core::output::strip_ansi(&cap.human());
        assert!(
            out.contains("Set active profile: default"),
            "validated --apply-profile branch should announce profile selection: {out}"
        );
        let cfg_yaml = std::fs::read_to_string(target.join("cfgd.yaml")).unwrap();
        assert!(
            cfg_yaml.contains("profile: default"),
            "spec.profile should be persisted to cfgd.yaml: {cfg_yaml}"
        );
    }

    #[test]
    #[serial_test::serial]
    fn cmd_init_from_url_with_apply_deploys_files_as_the_config_says() {
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let bare = make_bare_repo_holding(
            tmp.path(),
            &[
                (
                    "cfgd.yaml",
                    "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: cloned-cfg\nspec:\n  profile: default\n  fileStrategy: Copy\n",
                ),
                (
                    "profiles/default.yaml",
                    "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  files:\n    managed:\n      - source: files/app.conf\n        target: ~/app.conf\n      - source: files/token.conf\n        target: ~/token.conf\n",
                ),
                ("files/app.conf", "plain\n"),
                (
                    "files/token.conf",
                    "token=${secret:1password://Vault/Item/Field}\n",
                ),
            ],
        );
        let target = tmp.path().join("dst");
        let state_dir = tmp.path().join("state");
        let url = cfgd_core::test_helpers::file_url(&bare);
        let _op =
            cfgd_core::test_helpers::ToolShim::install(crate::seams::OP_BIN_ENV, 0, "s3cr3t", "");

        let (printer, _cap) = Printer::for_test_doc();
        with_state_dir(&state_dir, || {
            let mut args = host_init_args(target.to_str().unwrap(), &url, None, None, true, false);
            args.apply = true;
            cmd_init_guarded(&printer, &args).expect("init --from --apply");
        });
        drop(printer);

        let plain = tmp.path().join("app.conf");
        assert!(
            !plain.symlink_metadata().unwrap().file_type().is_symlink(),
            "spec.fileStrategy: Copy deploys a regular file"
        );
        assert_eq!(std::fs::read_to_string(&plain).unwrap(), "plain\n");
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("token.conf")).unwrap(),
            "token=s3cr3t\n",
            "a secret reference in a deployed file is resolved"
        );
    }

    const WORK_PROFILE: &str =
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: work\nspec: {}\n";

    /// A repository whose config runs `work` through `spec.profile` and
    /// declares two `spec.hostProfiles` entries, neither matching a test
    /// build's hostname (a test build reads none).
    fn make_host_profiles_repo(tmp_root: &std::path::Path) -> std::path::PathBuf {
        make_bare_repo_holding(
            tmp_root,
            &[
                (
                    "cfgd.yaml",
                    "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: cloned-cfg\nspec:\n  profile: work\n  hostProfiles:\n    laptop: work\n    desk: default\n",
                ),
                ("profiles/default.yaml", DEFAULT_PROFILE),
                ("profiles/work.yaml", WORK_PROFILE),
            ],
        )
    }

    fn host_init_args<'a>(
        target: &'a str,
        url: &'a str,
        host_profile: Option<&'a str>,
        apply_profile: Option<&'a str>,
        yes: bool,
        dry_run: bool,
    ) -> InitArgs<'a> {
        InitArgs {
            migration_gate: inert_migration_gate(),
            on_conflict: crate::cli::OnConflict::Ask,
            path: Some(target),
            from: Some(url),
            branch: None,
            name: None,
            apply: false,
            dry_run,
            yes,
            install_daemon: false,
            theme: None,
            apply_profile,
            host_profile,
            daemon_profile: None,
            apply_modules: &[],
            cache_dir: None,
            state_dir: None,
            runtime_dir: None,
            scope: cfgd_core::Scope::User,
        }
    }

    fn recorded_entry(state_dir: &std::path::Path, config: &std::path::Path) -> Option<String> {
        match cfgd_core::state::read_host_binding(&state_dir.join("state.db"), config) {
            cfgd_core::state::HostBindingLookup::Bound(b) => b.name,
            _ => None,
        }
    }

    /// `--host-profile` binds this machine to the entry it names, on the
    /// run's own state store, and says so.
    #[test]
    fn init_host_profile_binds_the_named_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let bare = make_host_profiles_repo(tmp.path());
        let target = tmp.path().join("dst");
        let state_dir = tmp.path().join("state");
        let url = cfgd_core::test_helpers::file_url(&bare);

        let (printer, cap) = Printer::for_test_doc();
        with_state_dir(&state_dir, || {
            let args = host_init_args(
                target.to_str().unwrap(),
                &url,
                Some("LAPTOP"),
                None,
                true,
                false,
            );
            cmd_init_guarded(&printer, &args).expect("--host-profile laptop binds");
        });
        drop(printer);
        let out = cfgd_core::output::strip_ansi(&cap.human());
        assert!(
            out.contains("Bound this machine to hostProfiles entry laptop (profile work)"),
            "{out}"
        );
        assert_eq!(
            recorded_entry(&state_dir, &target.join("cfgd.yaml")).as_deref(),
            Some("laptop"),
            "the entry is matched case-insensitively and stored in the document's spelling"
        );
        let json = cap.json().expect("init emits its payload");
        assert_eq!(json["hostProfile"], "laptop", "{json}");
    }

    /// A name no entry answers to is refused with the entries there are, and
    /// the refusal leaves no `state.db` behind.
    #[test]
    fn init_host_profile_refuses_an_unknown_entry_and_writes_no_state() {
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let bare = make_host_profiles_repo(tmp.path());
        let target = tmp.path().join("dst");
        let state_dir = tmp.path().join("state");
        let url = cfgd_core::test_helpers::file_url(&bare);

        let (printer, _cap) = Printer::for_test_doc();
        let err = {
            let mut result = None;
            with_state_dir(&state_dir, || {
                let args = host_init_args(
                    target.to_str().unwrap(),
                    &url,
                    Some("server"),
                    Some("default"),
                    true,
                    false,
                );
                result = Some(cmd_init_guarded(&printer, &args));
            });
            result.unwrap().expect_err("an unknown entry is refused")
        };
        let meta = err
            .downcast_ref::<crate::cli::CliErrorMeta>()
            .expect("the refusal is typed");
        assert_eq!(meta.error_kind, "not_found");
        assert!(err.to_string().contains("server"), "{err}");
        assert!(
            !state_dir.join("state.db").exists(),
            "a refused run writes no state.db"
        );
    }

    /// With no `--host-profile` and no entry matching, a reader who can be
    /// asked picks the entry.
    #[test]
    fn init_without_a_match_asks_which_entry_when_it_can_prompt() {
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let bare = make_host_profiles_repo(tmp.path());
        let target = tmp.path().join("dst");
        let state_dir = tmp.path().join("state");
        let url = cfgd_core::test_helpers::file_url(&bare);

        let (printer, _cap) = Printer::for_test_doc_with_prompt_responses(vec![
            cfgd_core::output::PromptAnswer::Select("desk".into()),
        ]);
        with_state_dir(&state_dir, || {
            let args = host_init_args(target.to_str().unwrap(), &url, None, None, false, false);
            cmd_init_guarded(&printer, &args).expect("the picked entry binds");
        });
        assert_eq!(
            recorded_entry(&state_dir, &target.join("cfgd.yaml")).as_deref(),
            Some("desk")
        );
    }

    /// With nobody to ask (`--yes`, or no terminal), init binds nothing and
    /// says how to.
    #[test]
    fn init_without_a_match_notes_how_to_bind_when_it_cannot_prompt() {
        for (yes, answers) in [
            (
                true,
                vec![cfgd_core::output::PromptAnswer::Select("desk".into())],
            ),
            (false, Vec::new()),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let _home = cfgd_core::with_test_home_guard(tmp.path());
            let bare = make_host_profiles_repo(tmp.path());
            let target = tmp.path().join("dst");
            let state_dir = tmp.path().join("state");
            let url = cfgd_core::test_helpers::file_url(&bare);

            let (printer, cap) = Printer::for_test_doc_with_prompt_responses(answers);
            with_state_dir(&state_dir, || {
                let args = host_init_args(target.to_str().unwrap(), &url, None, None, yes, false);
                cmd_init_guarded(&printer, &args).expect("init succeeds unbound");
            });
            drop(printer);
            let out = cfgd_core::output::strip_ansi(&cap.human());
            assert!(
                out.contains("no spec.hostProfiles entry matches this machine's hostname")
                    && out.contains("cfgd host bind <entry>"),
                "yes={yes}: {out}"
            );
            assert_eq!(
                recorded_entry(&state_dir, &target.join("cfgd.yaml")),
                None,
                "yes={yes}"
            );
        }
    }

    /// `--apply-profile` under `spec.hostProfiles` sets the entry this machine
    /// is bound to, leaves `spec.profile` alone, and the run's header says
    /// which entry chose the profile.
    #[test]
    fn init_apply_profile_under_host_profiles_sets_the_bound_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let bare = make_host_profiles_repo(tmp.path());
        let target = tmp.path().join("dst");
        let state_dir = tmp.path().join("state");
        let url = cfgd_core::test_helpers::file_url(&bare);

        let (printer, cap) = Printer::for_test_doc();
        with_state_dir(&state_dir, || {
            let args = host_init_args(
                target.to_str().unwrap(),
                &url,
                Some("laptop"),
                Some("default"),
                true,
                false,
            );
            cmd_init_guarded(&printer, &args).expect("binds, then sets the entry");
        });
        drop(printer);
        let out = cfgd_core::output::strip_ansi(&cap.human());
        assert!(
            out.contains("Set hostProfiles entry laptop: default"),
            "{out}"
        );
        assert!(
            out.contains("Profile  default (hostProfiles: laptop)"),
            "the header names the entry that chose the profile: {out}"
        );
        let cfg = cfgd_core::config::load_config(&target.join("cfgd.yaml")).unwrap();
        assert_eq!(
            cfg.spec.host_profiles.get("laptop").map(String::as_str),
            Some("default")
        );
        assert_eq!(
            cfg.spec.profile.as_deref(),
            Some("work"),
            "spec.profile stays"
        );
        assert_eq!(
            recorded_entry(&state_dir, &target.join("cfgd.yaml")).as_deref(),
            Some("laptop")
        );
    }

    /// A preview uses the named entry in memory and records nothing.
    #[test]
    fn init_host_profile_under_dry_run_records_no_binding() {
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let bare = make_host_profiles_repo(tmp.path());
        let target = tmp.path().join("dst");
        let state_dir = tmp.path().join("state");
        let url = cfgd_core::test_helpers::file_url(&bare);

        let (printer, cap) = Printer::for_test_doc();
        with_state_dir(&state_dir, || {
            let mut args = host_init_args(
                target.to_str().unwrap(),
                &url,
                Some("desk"),
                None,
                true,
                true,
            );
            args.apply = true;
            cmd_init_guarded(&printer, &args).expect("a preview succeeds");
        });
        drop(printer);
        let out = cfgd_core::output::strip_ansi(&cap.human());
        assert!(
            out.contains("Profile  default (hostProfiles: desk)"),
            "{out}"
        );
        assert!(!out.contains("Bound this machine"), "{out}");
        assert_eq!(recorded_entry(&state_dir, &target.join("cfgd.yaml")), None);
    }

    /// `--apply-profile` under `spec.hostProfiles` on a machine running no
    /// entry has nothing to set, and is refused.
    #[test]
    fn init_apply_profile_on_an_unbound_machine_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let bare = make_host_profiles_repo(tmp.path());
        let target = tmp.path().join("dst");
        let state_dir = tmp.path().join("state");
        let url = cfgd_core::test_helpers::file_url(&bare);

        let (printer, _cap) = Printer::for_test_doc();
        let mut result = None;
        with_state_dir(&state_dir, || {
            let args = host_init_args(
                target.to_str().unwrap(),
                &url,
                None,
                Some("default"),
                true,
                false,
            );
            result = Some(cmd_init_guarded(&printer, &args));
        });
        let err = result.unwrap().expect_err("no entry to set");
        let meta = err
            .downcast_ref::<crate::cli::CliErrorMeta>()
            .expect("the refusal is typed");
        assert_eq!(meta.error_kind, "host_unbound");
        assert!(!state_dir.join("state.db").exists());
    }

    /// A cloned repository carrying `cfgd.toml` takes every flag that writes
    /// the config document into that file: `--name`, `--theme` and
    /// `--apply-profile` land in the TOML document, and no `cfgd.yaml` appears
    /// beside it.
    #[test]
    fn cmd_init_from_a_repo_carrying_cfgd_toml_writes_every_override_into_it() {
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let bare = make_bare_repo_holding(
            tmp.path(),
            &[
                (
                    "cfgd.toml",
                    "apiVersion = \"cfgd.io/v1alpha1\"\nkind = \"Config\"\n\n[metadata]\nname = \"cloned-cfg\"\n\n[spec]\nfileStrategy = \"Symlink\"\n",
                ),
                ("profiles/default.yaml", DEFAULT_PROFILE),
            ],
        );
        let target = tmp.path().join("dst");
        let state_dir = tmp.path().join("state");
        let url = cfgd_core::test_helpers::file_url(&bare);

        let (printer, cap) = Printer::for_test_doc();
        with_state_dir(&state_dir, || {
            let args = InitArgs {
                migration_gate: inert_migration_gate(),
                on_conflict: crate::cli::OnConflict::Ask,
                path: Some(target.to_str().unwrap()),
                from: Some(&url),
                branch: None,
                name: Some("acme"),
                apply: false,
                dry_run: false,
                yes: true,
                install_daemon: false,
                theme: Some("dracula"),
                apply_profile: Some("default"),
                host_profile: None,
                daemon_profile: None,
                apply_modules: &[],
                cache_dir: None,
                state_dir: None,
                runtime_dir: None,
                scope: cfgd_core::Scope::User,
            };
            cmd_init_guarded(&printer, &args).expect("init over a TOML document succeeds");
        });
        drop(printer);

        let out = cfgd_core::output::strip_ansi(&cap.human());
        assert!(
            out.contains("Set active profile: default"),
            "the profile is set on the TOML document: {out}"
        );
        assert!(
            !target.join("cfgd.yaml").exists(),
            "no cfgd.yaml is written beside the cloned cfgd.toml"
        );
        let document = target.join("cfgd.toml");
        let cfg = config::load_config(&document).unwrap();
        assert_eq!(cfg.metadata.name, "acme");
        assert_eq!(cfg.spec.theme().map(|t| t.name.as_str()), Some("dracula"));
        assert_eq!(cfg.spec.profile.as_deref(), Some("default"));
    }

    /// A `--from` clone under a `--config` naming an existing directory lands in
    /// that directory, and the run reads the document the repository brought.
    #[test]
    #[serial]
    fn a_from_clone_under_a_config_directory_reads_that_directorys_document() {
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let bare = make_bare_repo_holding(
            tmp.path(),
            &[
                (
                    "cfgd.toml",
                    "apiVersion = \"cfgd.io/v1alpha1\"\nkind = \"Config\"\n\n[metadata]\nname = \"cloned-cfg\"\n",
                ),
                ("profiles/default.yaml", DEFAULT_PROFILE),
            ],
        );
        let config_dir = tmp.path().join("dst");
        std::fs::create_dir(&config_dir).unwrap();
        let url = cfgd_core::test_helpers::file_url(&bare);

        let target = super::super::source::from_destination(&config_dir).unwrap();
        assert_eq!(target.as_deref(), Some(config_dir.as_path()));
        let dest = resolve_from(&url, target.as_deref(), None, &quiet_printer())
            .expect("the clone lands in the named directory");
        assert_eq!(dest, config_dir);
        assert_eq!(
            super::super::source::from_run_config(&url, &config_dir, &dest).unwrap(),
            config_dir.join("cfgd.toml")
        );
    }

    /// `init --apply-profile --dry-run` plans against the named profile and
    /// leaves a cloned `cfgd.yaml` byte for byte as the clone put it: no
    /// profile, no `--name` / `--theme` override, and no field the migration
    /// gate would add under `--yes`.
    #[test]
    fn cmd_init_apply_profile_dry_run_leaves_a_cfgd_yaml_unchanged() {
        dry_run_apply_profile_leaves_document_unchanged(
            "cfgd.yaml",
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: cloned-cfg\nspec:\n  profile: default\n",
        );
    }

    /// The same preview over a cloned `cfgd.toml`.
    #[test]
    fn cmd_init_apply_profile_dry_run_leaves_a_cfgd_toml_unchanged() {
        dry_run_apply_profile_leaves_document_unchanged(
            "cfgd.toml",
            "apiVersion = \"cfgd.io/v1alpha1\"\nkind = \"Config\"\n\n[metadata]\nname = \"cloned-cfg\"\n\n[spec]\nprofile = \"default\"\n",
        );
    }

    fn dry_run_apply_profile_leaves_document_unchanged(document: &str, contents: &str) {
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let other = DEFAULT_PROFILE.replace("name: default", "name: other");
        let bare = make_bare_repo_holding(
            tmp.path(),
            &[
                (document, contents),
                ("profiles/default.yaml", DEFAULT_PROFILE),
                ("profiles/other.yaml", &other),
            ],
        );
        let target = tmp.path().join("dst");
        let state_dir = tmp.path().join("state");
        let url = cfgd_core::test_helpers::file_url(&bare);

        // The gate as `cfgd --yes init --dry-run` parses to: no override, the
        // policy the document defaults to, and `--yes` taking its prompt, so
        // only the preview the parse derives keeps the document unwritten.
        use crate::cli::HermeticParse;
        let cli = crate::cli::Cli::try_parse_hermetic([
            "cfgd",
            "--yes",
            "--state-dir",
            state_dir.to_str().unwrap(),
            "init",
            "--dry-run",
        ])
        .expect("the fixture argv parses");
        let gate = crate::cli::config_schema::GateInvocation::of(&cli, false);
        assert!(gate.preview, "`init --dry-run` parses to a preview");
        let (printer, cap) = Printer::for_test_doc();
        with_state_dir(&state_dir, || {
            let args = InitArgs {
                migration_gate: gate,
                on_conflict: crate::cli::OnConflict::Ask,
                path: Some(target.to_str().unwrap()),
                from: Some(&url),
                branch: None,
                name: Some("acme"),
                apply: false,
                dry_run: true,
                yes: true,
                install_daemon: false,
                theme: Some("dracula"),
                apply_profile: Some("other"),
                host_profile: None,
                daemon_profile: None,
                apply_modules: &[],
                cache_dir: None,
                state_dir: None,
                runtime_dir: None,
                scope: cfgd_core::Scope::User,
            };
            cmd_init_guarded(&printer, &args).expect("a dry-run init previews the profile");
        });
        drop(printer);

        let out = cfgd_core::output::strip_ansi(&cap.human());
        assert!(
            !target.exists(),
            "{document}: a preview puts no clone at the destination"
        );
        assert!(
            out.lines().any(|l| l.split_whitespace().collect::<Vec<_>>()
                == ["Profile", "other", "(--apply-profile)"]),
            "{document}: the preview plans against the named profile, and names the flag that chose it: {out}"
        );
        assert!(
            out.contains("this build reads"),
            "{document}: the gate reports the fields it would add: {out}"
        );
        assert!(
            !out.contains("Set active profile"),
            "{document}: a preview announces no profile write: {out}"
        );
    }

    /// `--apply-profile` on a clone that carries no config document refuses
    /// with the typed missing-config error, which exits as a named thing not
    /// found.
    #[test]
    fn cmd_init_apply_profile_on_a_clone_without_a_document_is_a_typed_refusal() {
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let bare =
            make_bare_repo_holding(tmp.path(), &[("profiles/default.yaml", DEFAULT_PROFILE)]);
        let target = tmp.path().join("dst");
        let state_dir = tmp.path().join("state");
        let url = cfgd_core::test_helpers::file_url(&bare);

        let printer = quiet_printer();
        let mut outcome = None;
        with_state_dir(&state_dir, || {
            let args = InitArgs {
                migration_gate: inert_migration_gate(),
                on_conflict: crate::cli::OnConflict::Ask,
                path: Some(target.to_str().unwrap()),
                from: Some(&url),
                branch: None,
                name: None,
                apply: false,
                dry_run: true,
                yes: true,
                install_daemon: false,
                theme: None,
                apply_profile: Some("default"),
                host_profile: None,
                daemon_profile: None,
                apply_modules: &[],
                cache_dir: None,
                state_dir: None,
                runtime_dir: None,
                scope: cfgd_core::Scope::User,
            };
            outcome = Some(cmd_init_guarded(&printer, &args));
        });
        let err = outcome
            .unwrap()
            .expect_err("no document to set the profile on");
        let typed = err
            .downcast_ref::<cfgd_core::errors::CfgdError>()
            .expect("the refusal carries a CfgdError");
        assert!(
            matches!(
                typed,
                cfgd_core::errors::CfgdError::Config(
                    cfgd_core::errors::ConfigError::NotFound { .. }
                )
            ),
            "expected ConfigError::NotFound, got: {typed}"
        );
    }

    #[test]
    fn cmd_init_with_apply_module_drives_module_only_branch_via_dry_run() {
        // Build a bare repo where the cloned tree carries a local module —
        // `modules/sample/module.yaml`. Then call cmd_init --from <url>
        // --apply-module sample --dry-run. This exercises the module-only
        // arm of cmd_init's apply orchestration (lines 107-159): loads
        // all modules, validates the requested name, builds an empty
        // ResolvedProfile, resolves modules, calls reconciler.plan with
        // ReconcileContext::Apply, and apply_plan bails at "Nothing to do"
        // because the sample module declares no packages or files.
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());

        // Build the bare repo with cfgd.yaml + modules/sample/module.yaml.
        let bare = tmp.path().join("upstream.git");
        let _ = git2::Repository::init_bare(&bare).unwrap();
        let src = tmp.path().join("src");
        let src_repo = git2::Repository::init(&src).unwrap();
        std::fs::write(
            src.join("cfgd.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: with-module\nspec:\n  theme: default\n",
        )
        .unwrap();
        std::fs::create_dir_all(src.join("modules").join("sample")).unwrap();
        std::fs::write(
            src.join("modules").join("sample").join("module.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: sample\nspec: {}\n",
        )
        .unwrap();
        let mut index = src_repo.index().unwrap();
        index.add_path(std::path::Path::new("cfgd.yaml")).unwrap();
        index
            .add_path(std::path::Path::new("modules/sample/module.yaml"))
            .unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = src_repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        src_repo
            .commit(Some("HEAD"), &sig, &sig, "initial", &tree, &[])
            .unwrap();
        drop(tree);
        let url = cfgd_core::test_helpers::file_url(&bare);
        let mut remote = src_repo.remote("origin", &url).unwrap();
        let branch = src_repo
            .head()
            .unwrap()
            .shorthand()
            .unwrap_or("master")
            .to_string();
        remote
            .push(&[&format!("refs/heads/{branch}:refs/heads/{branch}")], None)
            .unwrap();

        let target = tmp.path().join("dst");
        let state_dir = tmp.path().join("state");
        let modules = vec!["sample".to_string()];
        let (printer, cap) = Printer::for_test_doc();
        with_state_dir(&state_dir, || {
            let args = InitArgs {
                migration_gate: inert_migration_gate(),
                on_conflict: crate::cli::OnConflict::Ask,
                path: Some(target.to_str().unwrap()),
                from: Some(&url),
                branch: None,
                name: None,
                apply: false,
                dry_run: true,
                yes: true,
                install_daemon: false,
                theme: None,
                apply_profile: None,
                host_profile: None,
                daemon_profile: None,
                apply_modules: &modules,
                cache_dir: None,
                state_dir: None,
                runtime_dir: None,
                scope: cfgd_core::Scope::User,
            };
            cmd_init_guarded(&printer, &args).expect("--apply-module drives module-only branch");
        });

        drop(printer);
        let out = cfgd_core::output::strip_ansi(&cap.human());
        // Module-only: the header names the module and carries no `Profile`
        // row, because this arm resolves no profile at all.
        assert!(
            out.contains("Modules  sample"),
            "module-only arm should name the module in the run header: {out}"
        );
        assert!(
            !out.contains("Profile  "),
            "module-only arm must render no Profile row: {out}"
        );
        // Sample module declares no packages/files → 0 actions → "Nothing to do".
        assert!(
            out.contains("Nothing to do") || out.contains("already configured"),
            "0-action module plan should hit the apply_plan no-op early return: {out}"
        );
    }

    #[test]
    fn cmd_init_from_url_pick_profile_uses_only_available_when_spec_profile_blank() {
        // Clone a config without `spec.profile`, then drive apply with
        // dry_run=true. pick_profile sees a single profile (`default.yaml`)
        // and selects it non-interactively — exercises the `names.len() == 1`
        // happy-path of pick_profile.
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());

        // Build a bare repo whose cfgd.yaml has NO spec.profile.
        let bare = tmp.path().join("upstream.git");
        let _b = git2::Repository::init_bare(&bare).unwrap();
        let src = tmp.path().join("src");
        let src_repo = git2::Repository::init(&src).unwrap();
        std::fs::write(
            src.join("cfgd.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: profileless\nspec:\n  theme: default\n",
        )
        .unwrap();
        std::fs::create_dir_all(src.join("profiles")).unwrap();
        std::fs::write(
            src.join("profiles").join("only.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: only\nspec: {}\n",
        )
        .unwrap();
        let mut index = src_repo.index().unwrap();
        index.add_path(std::path::Path::new("cfgd.yaml")).unwrap();
        index
            .add_path(std::path::Path::new("profiles/only.yaml"))
            .unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = src_repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        src_repo
            .commit(Some("HEAD"), &sig, &sig, "initial", &tree, &[])
            .unwrap();
        drop(tree);
        let url = cfgd_core::test_helpers::file_url(&bare);
        let mut remote = src_repo.remote("origin", &url).unwrap();
        let branch = src_repo
            .head()
            .unwrap()
            .shorthand()
            .unwrap_or("master")
            .to_string();
        remote
            .push(&[&format!("refs/heads/{branch}:refs/heads/{branch}")], None)
            .unwrap();

        let target = tmp.path().join("dst");
        let state_dir = tmp.path().join("state");
        let (printer, cap) = Printer::for_test_doc();
        with_state_dir(&state_dir, || {
            let args = InitArgs {
                migration_gate: inert_migration_gate(),
                on_conflict: crate::cli::OnConflict::Ask,
                path: Some(target.to_str().unwrap()),
                from: Some(&url),
                branch: None,
                name: None,
                apply: true,
                dry_run: true,
                yes: true,
                install_daemon: false,
                theme: None,
                apply_profile: None,
                host_profile: None,
                daemon_profile: None,
                apply_modules: &[],
                cache_dir: None,
                state_dir: None,
                runtime_dir: None,
                scope: cfgd_core::Scope::User,
            };
            cmd_init_guarded(&printer, &args).expect("pick_profile should select the sole profile");
        });

        drop(printer);
        let out = cap.human();
        assert!(
            out.contains("Using only available profile: only"),
            "pick_profile single-profile fast path should be exercised: {out}"
        );
    }

    /// Same shape as `make_bare_config_repo_with_default`, but the cloned tree
    /// also carries `modules/<mod>/module.yaml` so a `--apply-module <mod>`
    /// invocation can pull it into the profile-based plan.
    fn make_bare_config_repo_with_default_and_module(
        tmp_root: &std::path::Path,
        mod_name: &str,
    ) -> std::path::PathBuf {
        let bare = tmp_root.join("upstream.git");
        let _bare_repo = git2::Repository::init_bare(&bare).unwrap();

        let src = tmp_root.join("src");
        let src_repo = git2::Repository::init(&src).unwrap();
        std::fs::write(
            src.join("cfgd.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: cloned-cfg\nspec:\n  profile: default\n",
        )
        .unwrap();
        std::fs::create_dir_all(src.join("profiles")).unwrap();
        std::fs::write(
            src.join("profiles").join("default.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec: {}\n",
        )
        .unwrap();
        std::fs::create_dir_all(src.join("modules").join(mod_name)).unwrap();
        let module_rel = format!("modules/{mod_name}/module.yaml");
        let module_yaml = format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {mod_name}\nspec: {{}}\n"
        );
        std::fs::write(src.join(&module_rel), module_yaml).unwrap();
        let mut index = src_repo.index().unwrap();
        index.add_path(std::path::Path::new("cfgd.yaml")).unwrap();
        index
            .add_path(std::path::Path::new("profiles/default.yaml"))
            .unwrap();
        index.add_path(std::path::Path::new(&module_rel)).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = src_repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        src_repo
            .commit(Some("HEAD"), &sig, &sig, "initial", &tree, &[])
            .unwrap();
        drop(tree);
        let bare_url = cfgd_core::test_helpers::file_url(&bare);
        let mut remote = src_repo.remote("origin", &bare_url).unwrap();
        let branch = src_repo
            .head()
            .unwrap()
            .shorthand()
            .unwrap_or("master")
            .to_string();
        remote
            .push(&[&format!("refs/heads/{branch}:refs/heads/{branch}")], None)
            .unwrap();
        bare
    }

    #[test]
    fn cmd_init_combined_apply_profile_and_apply_module_merges_module_into_profile_plan() {
        // `--apply-profile default --apply-module extra` drives the
        // profile-based branch (validate the profile, plan against it) AND
        // the apply-modules merge (extend module_names with names passed in
        // --apply-module that the profile doesn't already list). With
        // dry_run=true, the reconciler plan bails at "Nothing to do" since
        // the module declares nothing — what this pins is the *control
        // flow*: profile validated + module name carried through into the
        // plan, with the preview writing no profile into the document.
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let bare = make_bare_config_repo_with_default_and_module(tmp.path(), "extra");
        let target = tmp.path().join("dst");
        let state_dir = tmp.path().join("state");
        let url = cfgd_core::test_helpers::file_url(&bare);

        let (printer, cap) = Printer::for_test_doc();
        let modules = vec!["extra".to_string()];
        with_state_dir(&state_dir, || {
            let args = InitArgs {
                migration_gate: inert_migration_gate(),
                on_conflict: crate::cli::OnConflict::Ask,
                path: Some(target.to_str().unwrap()),
                from: Some(&url),
                branch: None,
                name: None,
                apply: false,
                dry_run: true,
                yes: true,
                install_daemon: false,
                theme: None,
                apply_profile: Some("default"),
                host_profile: None,
                daemon_profile: None,
                apply_modules: &modules,
                cache_dir: None,
                state_dir: None,
                runtime_dir: None,
                scope: cfgd_core::Scope::User,
            };
            cmd_init_guarded(&printer, &args)
                .expect("--apply-profile + --apply-module should walk the combined arm");
        });

        drop(printer);
        let out = cfgd_core::output::strip_ansi(&cap.human());
        // A preview writes no profile into the document.
        assert!(
            !out.contains("Set active profile"),
            "a preview announces no profile write: {out}"
        );
        // The run header carries both: the profile arm's `Profile` row and the
        // module the flag merged into it.
        assert!(
            out.contains("Profile  default") && out.contains("Modules  extra"),
            "combined arm should drive the profile-based apply branch, not module-only: {out}"
        );
        // Profile + module both reach the reconciler — empty module + empty
        // profile yield 0 actions → apply_plan's no-op path.
        assert!(
            out.contains("Nothing to do") || out.contains("already configured"),
            "0-action combined plan should hit the apply_plan no-op early return: {out}"
        );
    }

    #[test]
    fn cmd_init_combined_apply_profile_and_unknown_apply_module_bails_in_profile_branch() {
        // Profile-based apply branch (apply_profile=Some) with an
        // --apply-module that doesn't exist on disk. The combined arm
        // resolves the profile first (writes spec.profile), then validates
        // every name in args.apply_modules against load_all_modules and
        // bails at lines 207-211. This pins the "validate before plan"
        // contract on the profile-based path (mirror of the module-only
        // bail test).
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let bare = make_bare_config_repo_with_default(tmp.path(), "");
        let target = tmp.path().join("dst");
        let state_dir = tmp.path().join("state");
        let url = cfgd_core::test_helpers::file_url(&bare);

        let printer = quiet_printer();
        let modules = vec!["ghost-extra".to_string()];
        with_state_dir(&state_dir, || {
            let args = InitArgs {
                migration_gate: inert_migration_gate(),
                on_conflict: crate::cli::OnConflict::Ask,
                path: Some(target.to_str().unwrap()),
                from: Some(&url),
                branch: None,
                name: None,
                apply: false,
                dry_run: true,
                yes: true,
                install_daemon: false,
                theme: None,
                apply_profile: Some("default"),
                host_profile: None,
                daemon_profile: None,
                apply_modules: &modules,
                cache_dir: None,
                state_dir: None,
                runtime_dir: None,
                scope: cfgd_core::Scope::User,
            };
            let err = cmd_init_guarded(&printer, &args).expect_err(
                "profile-based apply with unknown --apply-module should bail before plan",
            );
            let msg = err.to_string();
            assert!(
                msg.contains("ghost-extra") && msg.contains("not found"),
                "error should name the missing module: {msg}"
            );
            assert_eq!(
                cfgd_core::exit::exit_code_for_error(
                    err.downcast_ref::<cfgd_core::errors::CfgdError>()
                        .expect("the typed ModuleError::NotFound survives the CliErrorMeta wrap")
                ),
                cfgd_core::exit::ExitCode::NotFound,
                "must be exit 6, the same as the module-only branch and as `apply --module`"
            );
        });
    }

    // Drives the install_daemon=true branch at cmd_init.rs:258-282. The
    // user systemd service install at install_systemd_service writes to
    // `$HOME/.config/systemd/user/cfgd.service`, so with HOME pointing at a
    // tempdir via with_test_home_guard, the install succeeds and the
    // "Installed daemon service" success line fires. Pins the happy path.
    #[test]
    #[serial]
    #[cfg(target_os = "linux")]
    fn cmd_init_with_install_daemon_writes_user_unit_file() {
        let tmp = tempfile::tempdir().unwrap();
        let home = cfgd_core::with_test_home_guard(tmp.path());
        let _xdg = cfgd_core::with_test_dir_env("XDG_CONFIG_HOME", None);
        #[cfg(unix)]
        let _manager =
            cfgd_core::test_helpers::SystemdUserManagerShim::loading_from_the_home(tmp.path());
        let target = tmp.path().join("install-daemon-cfg");
        std::fs::create_dir_all(&target).unwrap();

        let (printer, cap) = Printer::for_test_doc();
        let args = InitArgs {
            migration_gate: inert_migration_gate(),
            on_conflict: crate::cli::OnConflict::Ask,
            path: Some(target.to_str().unwrap()),
            from: None,
            branch: None,
            name: Some("install-daemon-test"),
            apply: false,
            dry_run: false,
            yes: false,
            install_daemon: true,
            theme: None,
            apply_profile: None,
            host_profile: None,
            daemon_profile: None,
            apply_modules: &[],
            cache_dir: None,
            state_dir: None,
            runtime_dir: None,
            scope: cfgd_core::Scope::User,
        };
        cmd_init_guarded(&printer, &args).expect("cmd_init with install_daemon must succeed");

        drop(printer);
        let captured = cap.human();
        let unit = tmp.path().join(".config/systemd/user/cfgd.service");
        if unit.exists() {
            assert!(
                captured.contains("Installed daemon service"),
                "success line should fire when systemd-user install succeeds: {captured}"
            );
            let content = std::fs::read_to_string(&unit).unwrap();
            assert!(
                content.contains("[Service]") && content.contains("ExecStart="),
                "generated systemd unit should be a valid [Service] file: {content}"
            );
            // The scaffolded config names `spec.profile`, and the unit still
            // carries no `--profile`: the daemon reads the selection off the
            // config on every tick, as `cfgd daemon install` leaves it.
            assert!(
                !content.contains("--profile"),
                "no --profile is baked in when the reader gave none: {content}"
            );
        } else {
            // Some hosts reject XDG-style user-service writes (rare but
            // possible). The warning arm at lines 271-274 must have fired
            // instead. Either way, the install_daemon block was exercised.
            assert!(
                captured.contains("Failed to install daemon"),
                "warning fallback must fire when install fails: {captured}"
            );
        }
        drop(home);
    }

    /// A `--profile` the reader gave is baked into the installed unit, as
    /// `cfgd daemon install --profile` bakes it.
    #[test]
    #[serial]
    #[cfg(target_os = "linux")]
    fn cmd_init_with_install_daemon_bakes_in_the_readers_own_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let home = cfgd_core::with_test_home_guard(tmp.path());
        let _xdg = cfgd_core::with_test_dir_env("XDG_CONFIG_HOME", None);
        let _manager =
            cfgd_core::test_helpers::SystemdUserManagerShim::loading_from_the_home(tmp.path());
        let target = tmp.path().join("install-daemon-cfg");
        std::fs::create_dir_all(&target).unwrap();

        let (printer, _cap) = Printer::for_test_doc();
        let args = InitArgs {
            migration_gate: inert_migration_gate(),
            on_conflict: crate::cli::OnConflict::Ask,
            path: Some(target.to_str().unwrap()),
            from: None,
            branch: None,
            name: Some("install-daemon-test"),
            apply: false,
            dry_run: false,
            yes: false,
            install_daemon: true,
            theme: None,
            apply_profile: None,
            host_profile: None,
            daemon_profile: Some("work"),
            apply_modules: &[],
            cache_dir: None,
            state_dir: None,
            runtime_dir: None,
            scope: cfgd_core::Scope::User,
        };
        cmd_init_guarded(&printer, &args).expect("cmd_init with install_daemon must succeed");
        let unit = tmp.path().join(".config/systemd/user/cfgd.service");
        let content = std::fs::read_to_string(&unit).expect("the unit is written");
        assert!(content.contains("--profile work"), "{content}");
        drop(home);
    }

    // macOS equivalent of cmd_init_with_install_daemon_writes_user_unit_file.
    // install_launchd_service writes to $HOME/Library/LaunchAgents/com.cfgd.daemon.plist.
    #[test]
    #[serial]
    #[cfg(target_os = "macos")]
    fn cmd_init_with_install_daemon_writes_user_launchd_plist() {
        let tmp = tempfile::tempdir().unwrap();
        let home = cfgd_core::with_test_home_guard(tmp.path());
        let target = tmp.path().join("install-daemon-cfg");
        std::fs::create_dir_all(&target).unwrap();

        let (printer, cap) = Printer::for_test_doc();
        let args = InitArgs {
            migration_gate: inert_migration_gate(),
            on_conflict: crate::cli::OnConflict::Ask,
            path: Some(target.to_str().unwrap()),
            from: None,
            branch: None,
            name: Some("install-daemon-test"),
            apply: false,
            dry_run: false,
            yes: false,
            install_daemon: true,
            theme: None,
            apply_profile: None,
            host_profile: None,
            daemon_profile: None,
            apply_modules: &[],
            cache_dir: None,
            state_dir: None,
            runtime_dir: None,
            scope: cfgd_core::Scope::User,
        };
        cmd_init_guarded(&printer, &args).expect("cmd_init with install_daemon must succeed");

        drop(printer);
        let captured = cap.human();
        let plist = tmp
            .path()
            .join("Library/LaunchAgents/com.cfgd.daemon.plist");
        if plist.exists() {
            assert!(
                captured.contains("Installed daemon service"),
                "success line should fire when launchd install succeeds: {captured}"
            );
            let content = std::fs::read_to_string(&plist).unwrap();
            assert!(
                content.contains("com.cfgd.daemon") && content.contains("ProgramArguments"),
                "generated plist should be a valid launchd plist: {content}"
            );
            assert!(
                !content.contains("--profile"),
                "no --profile is baked in when the reader gave none: {content}"
            );
        } else {
            assert!(
                captured.contains("Failed to install daemon"),
                "warning fallback must fire when install fails: {captured}"
            );
        }
        drop(home);
    }
}

/// Every row `init` prints about a config checkout spells its revision the one
/// way. Three of the four already read `checkout_detail`; the clone row built
/// its own detail and put a bare `27d1d2046c0a` in the slot every other detail
/// of the run fills with a named unit — and it is the only one of the four a
/// first-run user ever sees, so the bare spelling is the one in the GIF.
#[test]
fn every_checkout_row_spells_its_revision_through_the_one_derivation() {
    assert_eq!(
        super::source::commit_detail("27d1d2046c0a"),
        "at 27d1d2046c0a",
        "`short_commit` owns the FORM; this owns the spelling"
    );
    assert!(
        super::source::checkout_detail(std::path::Path::new("/nonexistent")).is_none(),
        "a directory that is no checkout renders no revision at all"
    );

    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/cli/init");
    let mut offenders: Vec<String> = Vec::new();
    for entry in std::fs::read_dir(&dir).expect("the init tree is readable") {
        let path = entry.expect("readable entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs")
            || cfgd_core::test_helpers::is_test_source(&path)
        {
            continue;
        }
        let body = cfgd_core::test_helpers::production_slice_of(&path);
        let lines: Vec<&str> = body.lines().collect();
        for (n, line) in lines.iter().enumerate() {
            if !line.contains("checkout_facts(") || line.contains("fn checkout_facts(") {
                continue;
            }
            // The one derivation is allowed to read the raw pair; anything else
            // holding it must hand the revision to `commit_detail`.
            let enclosing = lines[..n]
                .iter()
                .rev()
                .find_map(|l| {
                    cfgd_core::test_helpers::opens_function(l)
                        .then(|| cfgd_core::test_helpers::declared_fn_name(l))
                        .flatten()
                })
                .unwrap_or_default();
            if enclosing.starts_with("checkout_detail") {
                continue;
            }
            let window = lines[n..(n + 4).min(lines.len())].join(" ");
            if window.contains("commit_detail(") {
                continue;
            }
            offenders.push(format!("{}:{}: {}", path.display(), n + 1, line.trim()));
        }
    }
    assert!(
        offenders.is_empty(),
        "a row naming a checkout takes its revision spelling from \
         `commit_detail`, never a bare hash:\n{}",
        offenders.join("\n")
    );
}

/// `init --apply` records the same hashless rows `apply` does, and `apply`
/// settles them before it returns; `init` did not, so the daemon's first tick
/// on a freshly bootstrapped machine backfilled them and reported the backfill
/// as deployed files having changed upstream. One seam for every verb that applies.
#[test]
#[cfg(unix)]
fn init_apply_settles_the_hash_of_every_link_deployed_row_before_it_returns() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("modules/nvim/files/init.lua");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, "require('config')\n").unwrap();
    let target = dir.path().join("home/.config/nvim/init.lua");

    let (printer, _cap) = Printer::for_test_doc();
    let registry = super::build_registry_with_config(None);
    let store = super::open_state_store(Some(dir.path()), cfgd_core::Scope::User).unwrap();
    let reconciler = cfgd_core::reconciler::Reconciler::new(&registry, &store);
    let resolved = config::ResolvedProfile {
        layers: Vec::new(),
        merged: config::MergedProfile::default(),
    };
    let mut module = cfgd_core::test_helpers::make_resolved_module("nvim");
    module.packages.clear();
    module.files = vec![cfgd_core::modules::ResolvedFile {
        source,
        target: target.clone(),
        is_git_source: false,
        strategy: Some(cfgd_core::config::FileStrategy::Symlink),
        encryption: None,
        permissions: None,
        patch: None,
    }];
    let modules = vec![module];
    let mut plan = reconciler
        .plan(
            &resolved,
            Vec::new(),
            Vec::new(),
            modules.clone(),
            cfgd_core::reconciler::ReconcileContext::Apply,
        )
        .unwrap();
    assert!(!plan.is_empty(), "the module's link is work to do");

    apply_plan(
        &mut plan,
        reconciler,
        &resolved,
        &modules,
        dir.path(),
        ApplyPlanOpts {
            document: &config::config_document_in(dir.path()),
            cache_dir: None,
            declared_sources: &[],
            sources: &[],
            dry_run: false,
            yes: true,
            state_dir: Some(dir.path()),
            scope: cfgd_core::Scope::User,
            profile: None,
            profile_reason: None,
            state: &store,
            on_conflict: crate::cli::OnConflict::Ask,
            default_strategy: cfgd_core::config::FileStrategy::Symlink,
            module_cache: dir.path(),
            registries: &[],
        },
        &printer,
    )
    .unwrap();
    assert!(target.is_symlink(), "the apply deployed the link");

    let rows = store.managed_resources().unwrap();
    let module_row = rows
        .iter()
        .find(|r| r.resource_type == "module" || r.resource_id.contains("nvim"))
        .unwrap_or_else(|| panic!("the apply recorded the module's files row: {rows:?}"));
    assert!(
        module_row.last_hash.is_some(),
        "init --apply must settle the row's hash before it returns, so the daemon's \
         first tick has nothing to backfill: {module_row:?}"
    );
}

/// With no home, the answer a reader gives init's migration prompt is handed
/// to the run's own document, where `cli::finish_run` records it once `execute` returns.
/// Kept on init's private copy, it would be dropped with that copy.
#[test]
#[serial_test::serial]
fn a_homeless_answer_to_inits_migration_prompt_moves_to_the_runs_document() {
    use cfgd_core::output::PromptAnswer;
    let _home = cfgd_core::with_no_test_home_guard();
    // init's git prerequisite check provisions git through a host package
    // manager when `git` does not resolve; this keeps that from running one.
    let _managers = cfgd_core::test_helpers::NoHostManagers::pinned_missing();
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    std::fs::create_dir_all(&source).unwrap();
    let behind = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: source\nspec:\n  fileStrategy: Symlink\n";
    std::fs::write(source.join("cfgd.yaml"), behind).unwrap();
    let gate = crate::cli::config_schema::GateInvocation {
        policy_override: None,
        assume_yes: false,
        is_daemon: false,
        preview: false,
        diagnostic: false,
        state_dir: Some(state.path()),
        scope: cfgd_core::Scope::User,
    };
    let (printer, _said) = Printer::for_test_with_prompt_responses_at(
        vec![PromptAnswer::Confirm(false)],
        Verbosity::Normal,
    );
    let source_str = source.display().to_string();
    let args = InitArgs {
        migration_gate: gate,
        on_conflict: crate::cli::OnConflict::Ask,
        path: None,
        from: Some(&source_str),
        branch: None,
        name: None,
        apply: false,
        dry_run: false,
        yes: false,
        install_daemon: false,
        theme: None,
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &[],
        cache_dir: None,
        state_dir: Some(state.path()),
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };
    let run_document = crate::cli::startup::StartupDocument::load(&dir.path().join("cfgd.yaml"));
    {
        let _path = cfgd_core::test_helpers::path_env_read_guard();
        cmd_init(&printer, &run_document, &args).unwrap();
    }
    assert_eq!(
        printer.prompt_confirm("still queued?").ok(),
        None,
        "init asked, and was answered no"
    );
    assert!(
        run_document.take_migration_answer().is_some(),
        "the answer waits on the run's document"
    );
    assert!(
        !state
            .path()
            .join(cfgd_core::state::STATE_DB_FILENAME)
            .exists(),
        "nothing was recorded while init ran"
    );
}

/// The answer a reader gives init's migration prompt is the answer the next
/// command reads: init records it against the config it wrote, and a gate
/// reaching the same file by the directory `--config` names finds it and
/// asks nothing.
#[test]
fn an_answer_given_to_inits_migration_prompt_is_the_one_the_next_command_reads() {
    use cfgd_core::output::PromptAnswer;
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    std::fs::create_dir_all(&source).unwrap();
    let behind = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: source\nspec:\n  fileStrategy: Symlink\n";
    std::fs::write(source.join("cfgd.yaml"), behind).unwrap();
    let gate = crate::cli::config_schema::GateInvocation {
        policy_override: None,
        assume_yes: false,
        is_daemon: false,
        preview: false,
        diagnostic: false,
        state_dir: Some(state.path()),
        scope: cfgd_core::Scope::User,
    };

    let (printer, _said) = Printer::for_test_with_prompt_responses_at(
        vec![PromptAnswer::Confirm(false)],
        Verbosity::Normal,
    );
    let source_str = source.display().to_string();
    let args = InitArgs {
        migration_gate: gate,
        on_conflict: crate::cli::OnConflict::Ask,
        path: None,
        from: Some(&source_str),
        branch: None,
        name: None,
        apply: false,
        dry_run: false,
        yes: false,
        install_daemon: false,
        theme: None,
        apply_profile: None,
        host_profile: None,
        daemon_profile: None,
        apply_modules: &[],
        cache_dir: None,
        state_dir: Some(state.path()),
        runtime_dir: None,
        scope: cfgd_core::Scope::User,
    };
    cmd_init_guarded(&printer, &args).unwrap();
    assert_eq!(
        printer.prompt_confirm("still queued?").ok(),
        None,
        "init asked, and was answered no"
    );
    assert_eq!(
        std::fs::read_to_string(source.join("cfgd.yaml")).unwrap(),
        behind,
        "a no writes nothing"
    );

    let (again, _said_again) = Printer::for_test_with_prompt_responses_at(
        vec![PromptAnswer::Confirm(true)],
        Verbosity::Normal,
    );
    let next = cfgd_core::config::resolve_config_path(&source.join("."));
    crate::cli::config_schema::gate_on_load(
        &again,
        &gate,
        &crate::cli::startup::StartupDocument::load(&next),
    )
    .unwrap();
    assert_eq!(
        again.prompt_confirm("still queued?").ok(),
        Some(true),
        "the next command read init's answer and asked nothing"
    );
    assert_eq!(
        std::fs::read_to_string(source.join("cfgd.yaml")).unwrap(),
        behind,
        "the file is as init left it"
    );
}
