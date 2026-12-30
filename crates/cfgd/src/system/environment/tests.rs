use super::*;

use cfgd_core::test_helpers::StandIn;

/// The stand-ins for every tool the configurator spawns, for
/// [`EnvironmentConfigurator::under_root`].
struct SessionTools {
    launchctl: StandIn,
    setx: StandIn,
    reg: StandIn,
}

impl SessionTools {
    fn succeeding() -> Self {
        Self::with(
            StandIn::succeeding("launchctl"),
            StandIn::succeeding("setx"),
        )
    }

    fn with(launchctl: StandIn, setx: StandIn) -> Self {
        Self {
            launchctl,
            setx,
            reg: StandIn::succeeding("reg"),
        }
    }

    fn configurator(&self, root: &Path) -> EnvironmentConfigurator {
        EnvironmentConfigurator::under_root(root, &self.launchctl, &self.setx, &self.reg)
    }
}

#[test]
fn environment_desired_vars_parsing() {
    let yaml: serde_yaml::Value = serde_yaml::from_str(
        r#"
HTTP_PROXY: "http://proxy.example.com:8080"
LANG: "en_US.UTF-8"
MAX_CONNECTIONS: 100
DEBUG: true
"#,
    )
    .unwrap();

    let vars = EnvironmentConfigurator::desired_vars(&yaml);
    assert_eq!(vars.len(), 4);
    assert_eq!(vars["HTTP_PROXY"], "http://proxy.example.com:8080");
    assert_eq!(vars["LANG"], "en_US.UTF-8");
    assert_eq!(vars["MAX_CONNECTIONS"], "100");
    assert_eq!(vars["DEBUG"], "true");
}

#[test]
fn environment_desired_vars_empty_or_wrong_type() {
    for yaml in &[
        serde_yaml::Value::Mapping(serde_yaml::Mapping::new()),
        serde_yaml::Value::String("not a mapping".to_string()),
    ] {
        let vars = EnvironmentConfigurator::desired_vars(yaml);
        assert!(vars.is_empty(), "should be empty for {:?}", yaml);
    }
}

/// What `desired` drifts on in a home whose rc file loads cfgd's file, the line a Mac
/// reports as well when it is missing.
fn drifts_beside_the_loader_line(
    desired: &serde_yaml::Value,
    macos: bool,
) -> Vec<cfgd_core::providers::SystemDrift> {
    let home = tempfile::tempdir().unwrap();
    let _home = cfgd_core::with_test_home_guard(home.path());
    let _host = cfgd_core::reconciler::with_env_host_probe_override_guard(
        cfgd_core::reconciler::EnvHostProbeOverride {
            shell: "/bin/zsh".to_string(),
            fish_present: false,
            bash_profile_exists: false,
            bash_login_exists: false,
            git_bash_present: false,
            zsh_present: true,
            macos,
        },
    );
    let rc = cfgd_core::reconciler::interactive_rc_path(home.path());
    std::fs::write(rc, format!("{MACOS_SYSTEM_ENV_SOURCE_LINE}\n")).unwrap();
    EnvironmentConfigurator::default().diff(desired).unwrap()
}

#[test]
fn environment_diff_detects_missing() {
    // Use a unique env var name that definitely doesn't exist
    let yaml: serde_yaml::Value = serde_yaml::from_str(
        r#"
CFGD_TEST_NONEXISTENT_VAR_12345: "test_value"
"#,
    )
    .unwrap();

    for macos in [cfg!(target_os = "macos"), true] {
        let drifts = drifts_beside_the_loader_line(&yaml, macos);
        assert_eq!(drifts.len(), 1, "macOS: {macos}");
        assert_eq!(drifts[0].key, "CFGD_TEST_NONEXISTENT_VAR_12345");
        assert_eq!(drifts[0].expected, "test_value");
        assert!(drifts[0].actual.is_empty());
    }
}

#[test]
fn windows_reg_query_parsing_typical() {
    // space-run-ok: a fixture reproducing `reg query`'s column-aligned output.
    let output = "\
HKEY_CURRENT_USER\\Environment\n\
\n\
    EDITOR    REG_SZ    code\n\
    GOPATH    REG_SZ    C:\\Users\\user\\go\n\
    Path    REG_EXPAND_SZ    C:\\Users\\user\\.cargo\\bin;%PATH%\n";

    let vars = EnvironmentConfigurator::parse_reg_query_output(output);
    assert_eq!(vars.len(), 3);
    assert_eq!(vars["EDITOR"], "code");
    assert_eq!(vars["GOPATH"], r"C:\Users\user\go");
    assert_eq!(vars["Path"], r"C:\Users\user\.cargo\bin;%PATH%");
}

#[test]
fn windows_reg_query_parsing_empty() {
    let output = "HKEY_CURRENT_USER\\Environment\n\n";
    let vars = EnvironmentConfigurator::parse_reg_query_output(output);
    assert!(vars.is_empty());
}

#[test]
fn windows_reg_query_parsing_blank_input() {
    let vars = EnvironmentConfigurator::parse_reg_query_output("");
    assert!(vars.is_empty());
}

#[test]
fn windows_reg_query_parsing_single_var() {
    // space-run-ok: a fixture reproducing `reg query`'s column-aligned output.
    let output = "HKEY_CURRENT_USER\\Environment\n\
                       \n\
                           JAVA_HOME    REG_SZ    C:\\Program Files\\Java\\jdk-17\n";
    let vars = EnvironmentConfigurator::parse_reg_query_output(output);
    assert_eq!(vars.len(), 1);
    assert_eq!(vars["JAVA_HOME"], r"C:\Program Files\Java\jdk-17");
}

#[test]
fn environment_configurator_available_on_linux() {
    let ec = EnvironmentConfigurator::default();
    assert!(ec.is_available());
}

#[test]
fn parse_reg_query_output_expand_sz_type() {
    // space-run-ok: a fixture reproducing `reg query`'s column-aligned output.
    let output = "HKEY_CURRENT_USER\\Environment\n\
                      \n\
                          Path    REG_EXPAND_SZ    %USERPROFILE%\\bin\n";
    let vars = EnvironmentConfigurator::parse_reg_query_output(output);
    assert_eq!(vars.len(), 1);
    assert_eq!(vars["Path"], r"%USERPROFILE%\bin");
}

#[test]
fn parse_reg_query_output_mixed_types() {
    // space-run-ok: a fixture reproducing `reg query`'s column-aligned output.
    let output = "HKEY_CURRENT_USER\\Environment\n\
                      \n\
                          EDITOR    REG_SZ    vim\n\
                          PATH    REG_EXPAND_SZ    C:\\bin;%PATH%\n\
                          COUNT    REG_DWORD    0x5\n";
    let vars = EnvironmentConfigurator::parse_reg_query_output(output);
    assert_eq!(vars.len(), 3);
    assert_eq!(vars["EDITOR"], "vim");
    assert_eq!(vars["PATH"], r"C:\bin;%PATH%");
    // DWORD is parsed as raw value string, not converted
    assert_eq!(vars["COUNT"], "0x5");
}

#[test]
fn environment_desired_vars_skips_complex_values() {
    let yaml: serde_yaml::Value = serde_yaml::from_str(
        r#"
SIMPLE: "value"
NESTED:
  inner: "should be skipped"
LIST:
  - "also skipped"
"#,
    )
    .unwrap();

    let vars = EnvironmentConfigurator::desired_vars(&yaml);
    assert_eq!(vars.len(), 1);
    assert_eq!(vars["SIMPLE"], "value");
}

#[test]
fn environment_desired_vars_non_string_keys_skipped() {
    let mut mapping = serde_yaml::Mapping::new();
    mapping.insert(
        serde_yaml::Value::Number(42.into()),
        serde_yaml::Value::String("value".into()),
    );
    mapping.insert(
        serde_yaml::Value::String("VALID".into()),
        serde_yaml::Value::String("ok".into()),
    );
    let yaml = serde_yaml::Value::Mapping(mapping);

    let vars = EnvironmentConfigurator::desired_vars(&yaml);
    assert_eq!(vars.len(), 1);
    assert_eq!(vars["VALID"], "ok");
}

#[test]
fn parse_env_file_standard_entries() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("env");
    std::fs::write(&env_path, "LANG=en_US.UTF-8\nPATH=/usr/bin\n").unwrap();

    let vars = EnvironmentConfigurator::parse_env_file(env_path.to_str().unwrap());
    assert_eq!(vars.len(), 2);
    assert_eq!(vars["LANG"], "en_US.UTF-8");
    assert_eq!(vars["PATH"], "/usr/bin");
}

#[test]
fn parse_env_file_quoted_values() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("env");
    std::fs::write(&env_path, "EDITOR=\"vim\"\nSHELL=\"/bin/bash\"\n").unwrap();

    let vars = EnvironmentConfigurator::parse_env_file(env_path.to_str().unwrap());
    assert_eq!(vars["EDITOR"], "vim");
    assert_eq!(vars["SHELL"], "/bin/bash");
}

#[test]
fn parse_env_file_skips_comments_and_blanks() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("env");
    std::fs::write(&env_path, "# comment line\n\n  \nKEY=value\n# another\n").unwrap();

    let vars = EnvironmentConfigurator::parse_env_file(env_path.to_str().unwrap());
    assert_eq!(vars.len(), 1);
    assert_eq!(vars["KEY"], "value");
}

#[test]
fn parse_env_file_nonexistent_returns_empty() {
    let vars = EnvironmentConfigurator::parse_env_file("/nonexistent/path/env");
    assert!(vars.is_empty());
}

#[test]
fn parse_env_file_empty_file() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("env");
    std::fs::write(&env_path, "").unwrap();

    let vars = EnvironmentConfigurator::parse_env_file(env_path.to_str().unwrap());
    assert!(vars.is_empty());
}

#[test]
fn parse_env_file_value_with_equals() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("env");
    std::fs::write(&env_path, "OPTS=--key=value\n").unwrap();

    let vars = EnvironmentConfigurator::parse_env_file(env_path.to_str().unwrap());
    assert_eq!(vars["OPTS"], "--key=value");
}

#[test]
fn parse_export_file_standard_entries() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("env.sh");
    std::fs::write(
        &file_path,
        "#!/bin/sh\nexport FOO=\"bar\"\nexport BAZ='qux'\n",
    )
    .unwrap();

    let vars = EnvironmentConfigurator::parse_export_file(file_path.to_str().unwrap());
    assert_eq!(vars.len(), 2);
    assert_eq!(vars["FOO"], "bar");
    assert_eq!(vars["BAZ"], "qux");
}

#[test]
fn parse_export_file_unquoted_values() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("env.sh");
    std::fs::write(&file_path, "export LANG=en_US.UTF-8\n").unwrap();

    let vars = EnvironmentConfigurator::parse_export_file(file_path.to_str().unwrap());
    assert_eq!(vars["LANG"], "en_US.UTF-8");
}

#[test]
fn parse_export_file_nonexistent_returns_empty() {
    let vars = EnvironmentConfigurator::parse_export_file("/nonexistent/env.sh");
    assert!(vars.is_empty());
}

#[test]
fn parse_export_file_skips_non_export_lines() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("env.sh");
    std::fs::write(
        &file_path,
        "#!/bin/sh\n# comment\nSOMETHING=not_exported\nexport REAL=yes\n",
    )
    .unwrap();

    let vars = EnvironmentConfigurator::parse_export_file(file_path.to_str().unwrap());
    assert_eq!(vars.len(), 1);
    assert_eq!(vars["REAL"], "yes");
}

#[test]
fn parse_reg_query_output_dword_preserved_as_raw() {
    // parse_reg_query_output uses parse_reg_line which returns raw value
    // space-run-ok: a fixture reproducing `reg query`'s column-aligned output.
    let output = "HKEY_CURRENT_USER\\Environment\n\
                      \n\
                          Count    REG_DWORD    0x5\n";
    let vars = EnvironmentConfigurator::parse_reg_query_output(output);
    // The raw DWORD hex value is preserved
    assert_eq!(vars["Count"], "0x5");
}

#[test]
fn environment_current_state_returns_mapping() {
    let ec = EnvironmentConfigurator::default();
    let state = ec.current_state().unwrap();
    assert!(state.is_mapping());
}

#[test]
fn environment_diff_matching_values_no_drift() {
    // This can only reliably be tested by setting an env var that matches
    // On Linux, parse_env_file/parse_export_file are used
    let ec = EnvironmentConfigurator::default();
    let yaml = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    let drifts = ec.diff(&yaml).unwrap();
    assert!(drifts.is_empty());
}

#[test]
fn environment_diff_non_mapping_desired_returns_empty() {
    let ec = EnvironmentConfigurator::default();
    let yaml = serde_yaml::Value::String("not a mapping".into());
    let drifts = ec.diff(&yaml).unwrap();
    assert!(drifts.is_empty());
}

#[test]
fn write_etc_environment_creates_managed_block() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("environment");

    let mut managed = BTreeMap::new();
    managed.insert("EDITOR".to_string(), "vim".to_string());
    managed.insert("LANG".to_string(), "en_US.UTF-8".to_string());

    EnvironmentConfigurator::write_etc_environment_to(&env_path, &managed).unwrap();

    let content = std::fs::read_to_string(&env_path).unwrap();
    assert!(
        content.contains(CFGD_BLOCK_BEGIN),
        "missing block begin marker"
    );
    assert!(content.contains(CFGD_BLOCK_END), "missing block end marker");
    assert!(content.contains("EDITOR=\"vim\"\n"));
    assert!(content.contains("LANG=\"en_US.UTF-8\"\n"));
}

/// The lines around cfgd's block are the administrator's, so what is recorded says
/// which content they came from.
#[test]
fn write_etc_environment_names_the_content_it_kept_lines_of() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("environment");
    let managed = BTreeMap::from([("EDITOR".to_string(), "vim".to_string())]);

    let made = EnvironmentConfigurator::write_etc_environment_to(&path, &managed).unwrap();
    assert_eq!(made.made_from, None, "there was nothing to keep");
    std::fs::write(&path, "THEIRS=1\n").unwrap();
    let made = EnvironmentConfigurator::write_etc_environment_to(&path, &managed).unwrap();

    assert_eq!(made.made_from, Some(cfgd_core::sha256_hex(b"THEIRS=1\n")));
    let on_disk = std::fs::read(&path).unwrap();
    assert_eq!(made.hash, Some(cfgd_core::sha256_hex(&on_disk)));
}

#[test]
fn write_etc_environment_leaves_a_file_it_cannot_read_as_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("environment");
    std::fs::create_dir(&path).unwrap();
    let managed = BTreeMap::from([("EDITOR".to_string(), "vim".to_string())]);

    EnvironmentConfigurator::write_etc_environment_to(&path, &managed).unwrap_err();

    assert!(path.is_dir());
    assert_eq!(std::fs::read_dir(&path).unwrap().count(), 0);
}

/// A write would replace this link, so only the refusal to read it keeps it. No
/// user can read it, root included.
#[cfg(unix)]
#[test]
fn write_etc_environment_leaves_a_link_it_cannot_read_through() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("environment");
    std::os::unix::fs::symlink(&path, &path).unwrap();
    let managed = BTreeMap::from([("EDITOR".to_string(), "vim".to_string())]);
    let unreadable = std::fs::read(&path).unwrap_err();

    let refused = EnvironmentConfigurator::write_etc_environment_to(&path, &managed).unwrap_err();

    let cfgd_core::errors::CfgdError::Io(refused) = refused else {
        panic!("{refused}");
    };
    assert_eq!(refused.raw_os_error(), unreadable.raw_os_error());
    assert_eq!(std::fs::read_link(&path).unwrap(), path);
}

/// The two system files come back as the apply a rollback names left them, which
/// leaves nothing of the setting to review by hand, and an apply that changed neither
/// has nothing to put back.
#[cfg(target_os = "linux")]
#[test]
fn a_rollback_puts_the_system_environment_files_back_as_that_apply_left_them() {
    use cfgd_core::reconciler::{
        Action, Owner, Phase, PhaseName, Plan, ReconcileContext, Reconciler, SystemAction,
    };

    let dir = tempfile::tempdir().unwrap();
    let _home = cfgd_core::with_test_home_guard(dir.path());
    let tools = SessionTools::succeeding();
    let files = {
        let configurator = tools.configurator(dir.path());
        [
            configurator.etc_environment.clone(),
            configurator.profile_d.clone(),
        ]
    };
    for file in &files {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    }
    std::fs::write(&files[0], "THEIRS=1\n").unwrap();
    let mut registry = cfgd_core::providers::ProviderRegistry::new();
    registry.add_system_configurator(Box::new(tools.configurator(dir.path())));
    let state = cfgd_core::test_helpers::test_state();
    let (printer, _cap) = cfgd_core::output::Printer::for_test_doc();
    let reconciler = Reconciler::new(&registry, &state);
    let apply = |value: &str| {
        let mut resolved = cfgd_core::test_helpers::make_empty_resolved();
        resolved.merged.system.insert(
            "environment".to_string(),
            serde_yaml::from_str(&format!("EDITOR: {value}")).unwrap(),
        );
        let set = Action::System(SystemAction::SetValue {
            configurator: "environment".to_string(),
            key: "EDITOR".to_string(),
            desired: value.to_string(),
            current: String::new(),
            origin: "local".to_string(),
            module: None,
        });
        let plan = Plan {
            phases: vec![Phase::from_actions(
                PhaseName::System,
                &Owner::profile("test"),
                vec![set],
            )],
            warnings: vec![],
        };
        let applied = reconciler
            .apply(
                &plan,
                &resolved,
                dir.path(),
                &printer,
                None,
                &[],
                ReconcileContext::Apply,
                false,
                None,
                &cfgd_core::AbortFlag::new(),
            )
            .unwrap();
        assert_eq!(applied.failed(), 0);
        applied.apply_id
    };
    let held = || {
        files
            .each_ref()
            .map(|f| std::fs::read_to_string(f).unwrap())
    };
    let own = cfgd_core::reconciler::DeploySources::default();

    let first = apply("vi");
    let after_first = held();
    assert!(after_first[0].starts_with("THEIRS=1\n"), "{after_first:?}");
    apply("emacs");
    assert_ne!(held(), after_first);
    let rolled_back = reconciler.rollback_apply(first, &own, &printer).unwrap();
    assert_eq!(held(), after_first);
    assert_eq!(rolled_back.non_file_actions, Vec::new());

    let same = apply("vi");
    std::fs::write(&files[0], "edited since\n").unwrap();
    reconciler.rollback_apply(same, &own, &printer).unwrap();
    assert_eq!(held()[0], "edited since\n");

    // A Mac's live session holds the variable as well, and no file puts that back.
    let _mac = cfgd_core::reconciler::with_env_host_probe_override_guard(
        cfgd_core::reconciler::EnvHostProbeOverride {
            shell: "/bin/zsh".to_string(),
            fish_present: false,
            bash_profile_exists: false,
            bash_login_exists: false,
            git_bash_present: false,
            zsh_present: true,
            macos: true,
        },
    );
    apply("nano");
    let rolled_back = reconciler.rollback_apply(same, &own, &printer).unwrap();
    assert_eq!(
        rolled_back.non_file_actions,
        [("system".to_string(), "environment.EDITOR".to_string())]
    );
}

#[test]
fn write_etc_environment_keeps_every_byte_outside_its_block() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("environment");
    let theirs = b"NAME=\xe9\r\nLAST=1".as_slice();
    std::fs::write(&path, theirs).unwrap();
    let managed = BTreeMap::from([("EDITOR".to_string(), "vim".to_string())]);
    let block = format!("\n{CFGD_BLOCK_BEGIN}\nEDITOR=\"vim\"\n{CFGD_BLOCK_END}\n");
    let declared = [theirs, block.as_bytes()].concat();

    for before in [theirs, &declared] {
        let made = EnvironmentConfigurator::write_etc_environment_to(&path, &managed).unwrap();
        assert_eq!(made.made_from, Some(cfgd_core::sha256_hex(before)));
        assert_eq!(std::fs::read(&path).unwrap(), declared);
    }
    let read = EnvironmentConfigurator::parse_env_file(&path);
    assert_eq!(read.get("EDITOR").map(String::as_str), Some("vim"));
}

#[test]
fn only_a_denied_write_suggests_root() {
    let said = |kind: std::io::ErrorKind| {
        let err = cfgd_core::errors::CfgdError::Io(kind.into());
        EnvironmentConfigurator::update_failure(Path::new("/etc/environment"), &err)
    };
    let denied = said(std::io::ErrorKind::PermissionDenied);
    assert!(
        denied.starts_with("Failed to update /etc/environment (may need root): "),
        "{denied}"
    );
    for kind in [
        std::io::ErrorKind::StorageFull,
        std::io::ErrorKind::IsADirectory,
    ] {
        let other = said(kind);
        assert!(
            other.starts_with("Failed to update /etc/environment: "),
            "{other}"
        );
    }
}

#[test]
fn write_etc_environment_preserves_existing_non_managed_lines() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("environment");
    // Pre-existing content that should be preserved
    std::fs::write(&env_path, "PATH=/usr/bin\nHOME=/root\n").unwrap();

    let mut managed = BTreeMap::new();
    managed.insert("EDITOR".to_string(), "vim".to_string());

    EnvironmentConfigurator::write_etc_environment_to(&env_path, &managed).unwrap();

    let content = std::fs::read_to_string(&env_path).unwrap();
    assert!(content.contains("PATH=/usr/bin"), "existing PATH preserved");
    assert!(content.contains("HOME=/root"), "existing HOME preserved");
    assert!(content.contains("EDITOR=\"vim\""), "managed var added");
}

#[test]
fn write_etc_environment_replaces_existing_managed_block() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("environment");
    // Pre-existing file with an old cfgd block
    std::fs::write(
        &env_path,
        format!(
            "PATH=/usr/bin\n{}\nOLD_VAR=old\n{}\n",
            CFGD_BLOCK_BEGIN, CFGD_BLOCK_END
        ),
    )
    .unwrap();

    let mut managed = BTreeMap::new();
    managed.insert("NEW_VAR".to_string(), "new".to_string());

    EnvironmentConfigurator::write_etc_environment_to(&env_path, &managed).unwrap();

    let content = std::fs::read_to_string(&env_path).unwrap();
    assert!(
        !content.contains("OLD_VAR"),
        "old managed var should be replaced"
    );
    assert!(content.contains("NEW_VAR=\"new\""), "new managed var added");
    assert!(content.contains("PATH=/usr/bin"), "non-managed preserved");
    // Only one block begin/end pair
    assert_eq!(
        content.matches(CFGD_BLOCK_BEGIN).count(),
        1,
        "should have exactly one begin marker"
    );
}

#[test]
fn write_etc_environment_removes_managed_keys_outside_block() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("environment");
    // EDITOR exists outside the block — should be removed when managed
    std::fs::write(&env_path, "EDITOR=nano\nPATH=/usr/bin\n").unwrap();

    let mut managed = BTreeMap::new();
    managed.insert("EDITOR".to_string(), "vim".to_string());

    EnvironmentConfigurator::write_etc_environment_to(&env_path, &managed).unwrap();

    let content = std::fs::read_to_string(&env_path).unwrap();
    assert!(
        !content.contains("EDITOR=nano"),
        "old EDITOR outside block should be removed"
    );
    assert!(
        content.contains("EDITOR=\"vim\""),
        "managed EDITOR in block"
    );
    assert!(content.contains("PATH=/usr/bin"), "unmanaged preserved");
}

#[test]
fn write_etc_environment_quotes_values_with_special_chars() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("environment");

    let mut managed = BTreeMap::new();
    managed.insert("OPTS".to_string(), "has spaces".to_string());
    managed.insert("EXPAND".to_string(), "$HOME/bin".to_string());
    managed.insert("SIMPLE".to_string(), "noquotes".to_string());

    EnvironmentConfigurator::write_etc_environment_to(&env_path, &managed).unwrap();

    let content = std::fs::read_to_string(&env_path).unwrap();
    assert!(
        content.contains("OPTS=\"has spaces\""),
        "space-containing value should be quoted, got: {}",
        content
    );
    assert!(
        content.contains("EXPAND=\"$HOME/bin\""),
        "dollar-containing value should be quoted"
    );
    assert!(
        content.contains("SIMPLE=\"noquotes\"\n"),
        "every value is quoted"
    );
}

#[test]
fn write_etc_environment_empty_managed_removes_block() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("environment");
    std::fs::write(
        &env_path,
        format!(
            "PATH=/usr/bin\n{}\nVAR=val\n{}\n",
            CFGD_BLOCK_BEGIN, CFGD_BLOCK_END
        ),
    )
    .unwrap();

    let managed = BTreeMap::new();
    EnvironmentConfigurator::write_etc_environment_to(&env_path, &managed).unwrap();

    let content = std::fs::read_to_string(&env_path).unwrap();
    assert!(
        !content.contains(CFGD_BLOCK_BEGIN),
        "empty managed should remove block"
    );
    assert!(content.contains("PATH=/usr/bin"), "non-managed preserved");
}

#[test]
fn write_etc_environment_keeps_backslashes_and_quotes_unescaped_for_pam() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("environment");

    let mut managed = BTreeMap::new();
    managed.insert(
        "TRICKY".to_string(),
        r#"has "quotes" and \ slashes"#.to_string(),
    );

    EnvironmentConfigurator::write_etc_environment_to(&env_path, &managed).unwrap();

    let content = std::fs::read_to_string(&env_path).unwrap();
    assert!(
        content.contains(r#"TRICKY="has "quotes" and \ slashes""#),
        "pam_env has no escape, so an added backslash joins the value: {content}"
    );
}

/// Both Linux files hand back what was declared, so a value with quotes in it
/// is not reported as drift after every apply.
#[test]
fn quoted_values_read_back_from_both_linux_files_as_declared() {
    let dir = tempfile::tempdir().unwrap();
    let managed: BTreeMap<String, String> = [
        ("A", "it's"),
        ("B", r#""all" quoted"#),
        ("C", r"back\slash\"),
        ("D", "'single'"),
        ("E", "$HOME `id`"),
        ("F", ""),
    ]
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .into();

    let env_path = dir.path().join("environment");
    EnvironmentConfigurator::write_etc_environment_to(&env_path, &managed).unwrap();
    assert_eq!(EnvironmentConfigurator::parse_env_file(&env_path), managed);

    // The shell file also carries what `/etc/environment` cannot hold.
    let mut shell = managed.clone();
    shell.extend(
        [
            ("G", "one\ntwo"),
            ("H", "it's\nexport A=\"x\"\n\n  indented  "),
            ("I", "\n"),
            ("J", " padded # kept "),
            ("K", "quote at a line end'\nnext"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string())),
    );
    let profile_path = dir.path().join("cfgd-env.sh");
    EnvironmentConfigurator::write_profile_d_to(&profile_path, &shell).unwrap();
    assert_eq!(
        EnvironmentConfigurator::parse_export_file(&profile_path),
        shell
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_value_pam_would_cut_short_is_left_out_of_etc_environment_and_named() {
    use cfgd_core::output::Verbosity;
    let sandbox = ApplySandbox::new();
    let etc_dir = sandbox.root.path().join("etc");
    std::fs::create_dir_all(&etc_dir).unwrap();
    let desired: serde_yaml::Value =
        serde_yaml::from_str("TOKEN: a#b\nLINES: \"one\\nINJECTED=1\"\nFINE: ok\n").unwrap();
    let (printer, buf) = cfgd_core::output::Printer::for_test_at(Verbosity::Normal);

    sandbox
        .configurator()
        .apply(
            &desired,
            &cfgd_core::providers::SystemContext::new(&printer),
        )
        .unwrap();

    let etc = std::fs::read_to_string(etc_dir.join("environment")).unwrap();
    assert!(etc.contains("FINE=\"ok\"\n"), "{etc}");
    assert!(!etc.contains("TOKEN") && !etc.contains("INJECTED"), "{etc}");
    let profile = std::fs::read_to_string(etc_dir.join("profile.d/cfgd-env.sh")).unwrap();
    assert!(profile.contains("export TOKEN=\"a#b\"\n"), "{profile}");
    let shown = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        shown.contains("TOKEN left out of") && shown.contains("LINES left out of"),
        "{shown}"
    );
}

#[test]
fn write_profile_d_creates_shell_exports() {
    let dir = tempfile::tempdir().unwrap();
    let profile_path = dir.path().join("cfgd-env.sh");

    let mut managed = BTreeMap::new();
    managed.insert("EDITOR".to_string(), "vim".to_string());
    managed.insert("LANG".to_string(), "en_US.UTF-8".to_string());

    EnvironmentConfigurator::write_profile_d_to(&profile_path, &managed).unwrap();

    let content = std::fs::read_to_string(&profile_path).unwrap();
    assert!(content.starts_with("#!/bin/sh\n"), "missing shebang");
    assert!(
        content.contains("# Managed by cfgd"),
        "missing header comment"
    );
    // shell_escape_value always quotes values
    assert!(
        content.contains("export EDITOR=") && content.contains("vim"),
        "missing EDITOR export, got: {}",
        content
    );
    assert!(
        content.contains("export LANG=") && content.contains("en_US.UTF-8"),
        "missing LANG export, got: {}",
        content
    );
}

#[test]
fn write_profile_d_shell_escapes_values() {
    let dir = tempfile::tempdir().unwrap();
    let profile_path = dir.path().join("cfgd-env.sh");

    let mut managed = BTreeMap::new();
    managed.insert("OPTS".to_string(), "has spaces and $vars".to_string());

    EnvironmentConfigurator::write_profile_d_to(&profile_path, &managed).unwrap();

    let content = std::fs::read_to_string(&profile_path).unwrap();
    // shell_escape_value should single-quote values with metacharacters
    assert!(
        content.contains("export OPTS='has spaces and $vars'"),
        "value with metacharacters should be shell-escaped, got: {}",
        content
    );
}

#[test]
fn write_profile_d_creates_parent_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let profile_path = dir.path().join("deep").join("nested").join("cfgd-env.sh");

    let mut managed = BTreeMap::new();
    managed.insert("KEY".to_string(), "val".to_string());

    EnvironmentConfigurator::write_profile_d_to(&profile_path, &managed).unwrap();
    assert!(profile_path.exists());
}

#[test]
fn write_profile_d_empty_managed_removes_file() {
    let dir = tempfile::tempdir().unwrap();
    let profile_path = dir.path().join("cfgd-env.sh");
    std::fs::write(&profile_path, "old content").unwrap();

    let managed = BTreeMap::new();
    EnvironmentConfigurator::write_profile_d_to(&profile_path, &managed).unwrap();
    assert!(
        !profile_path.exists(),
        "empty managed should remove the file"
    );
}

#[test]
fn parse_reg_query_output_multiple_types_preserved() {
    // space-run-ok: a fixture reproducing `reg query`'s column-aligned output.
    let output = "\
HKEY_CURRENT_USER\\Environment\n\
\n\
    Editor    REG_SZ    vim\n\
    NumProcs    REG_DWORD    0x4\n\
    ExpandPath    REG_EXPAND_SZ    %HOME%\\bin\n";

    let vars = EnvironmentConfigurator::parse_reg_query_output(output);
    assert_eq!(vars.len(), 3);
    assert_eq!(vars["Editor"], "vim");
    // parse_reg_query_output preserves raw DWORD hex
    assert_eq!(vars["NumProcs"], "0x4");
    assert_eq!(vars["ExpandPath"], "%HOME%\\bin");
}

#[test]
fn parse_env_file_lines_without_equals_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("env");
    std::fs::write(&env_path, "VALID=yes\nNO_EQUALS_HERE\nALSO_VALID=true\n").unwrap();

    let vars = EnvironmentConfigurator::parse_env_file(env_path.to_str().unwrap());
    assert_eq!(vars.len(), 2);
    assert_eq!(vars["VALID"], "yes");
    assert_eq!(vars["ALSO_VALID"], "true");
}

#[test]
fn parse_env_file_whitespace_around_key_and_value() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("env");
    std::fs::write(&env_path, "  KEY  =  value  \n").unwrap();

    let vars = EnvironmentConfigurator::parse_env_file(env_path.to_str().unwrap());
    assert_eq!(vars["KEY"], "value");
}

#[test]
fn parse_env_file_empty_value() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("env");
    std::fs::write(&env_path, "EMPTY=\n").unwrap();

    let vars = EnvironmentConfigurator::parse_env_file(env_path.to_str().unwrap());
    assert_eq!(vars["EMPTY"], "");
}

#[test]
fn parse_env_file_only_comments() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("env");
    std::fs::write(&env_path, "# comment 1\n# comment 2\n").unwrap();

    let vars = EnvironmentConfigurator::parse_env_file(env_path.to_str().unwrap());
    assert!(vars.is_empty());
}

#[test]
fn parse_export_file_empty_file() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("env.sh");
    std::fs::write(&file_path, "").unwrap();

    let vars = EnvironmentConfigurator::parse_export_file(file_path.to_str().unwrap());
    assert!(vars.is_empty());
}

#[test]
fn parse_export_file_mixed_quote_styles() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("env.sh");
    std::fs::write(
        &file_path,
        "export DOUBLE=\"double_val\"\nexport SINGLE='single_val'\nexport NONE=bare_val\n",
    )
    .unwrap();

    let vars = EnvironmentConfigurator::parse_export_file(file_path.to_str().unwrap());
    assert_eq!(vars.len(), 3);
    assert_eq!(vars["DOUBLE"], "double_val");
    assert_eq!(vars["SINGLE"], "single_val");
    assert_eq!(vars["NONE"], "bare_val");
}

#[test]
fn parse_export_file_value_with_equals_sign() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("env.sh");
    std::fs::write(&file_path, "export OPTS=\"--key=value\"\n").unwrap();

    let vars = EnvironmentConfigurator::parse_export_file(file_path.to_str().unwrap());
    assert_eq!(vars["OPTS"], "--key=value");
}

#[test]
fn parse_export_file_ignores_comments_and_blank_lines() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("env.sh");
    std::fs::write(
        &file_path,
        "#!/bin/sh\n# a comment\n\nexport REAL=\"yes\"\n\n# tail\n",
    )
    .unwrap();

    let vars = EnvironmentConfigurator::parse_export_file(file_path.to_str().unwrap());
    assert_eq!(vars.len(), 1);
    assert_eq!(vars["REAL"], "yes");
}

#[test]
fn desired_vars_null_values_skipped() {
    let yaml: serde_yaml::Value = serde_yaml::from_str(
        r#"
VALID: "value"
NULL_KEY: null
"#,
    )
    .unwrap();

    let vars = EnvironmentConfigurator::desired_vars(&yaml);
    assert_eq!(vars.len(), 1);
    assert_eq!(vars["VALID"], "value");
    assert!(
        !vars.contains_key("NULL_KEY"),
        "null values should be skipped"
    );
}

#[test]
fn desired_vars_bool_converted_to_string() {
    let yaml: serde_yaml::Value = serde_yaml::from_str(
        r#"
FLAG_TRUE: true
FLAG_FALSE: false
"#,
    )
    .unwrap();

    let vars = EnvironmentConfigurator::desired_vars(&yaml);
    assert_eq!(vars["FLAG_TRUE"], "true");
    assert_eq!(vars["FLAG_FALSE"], "false");
}

#[test]
fn desired_vars_number_types() {
    let yaml: serde_yaml::Value = serde_yaml::from_str(
        r#"
INT_VAR: 42
FLOAT_VAR: 3.14
NEGATIVE: -10
"#,
    )
    .unwrap();

    let vars = EnvironmentConfigurator::desired_vars(&yaml);
    assert_eq!(vars["INT_VAR"], "42");
    assert!(vars["FLOAT_VAR"].starts_with("3.14"));
    assert_eq!(vars["NEGATIVE"], "-10");
}

#[test]
fn desired_vars_sequence_and_mapping_skipped() {
    let yaml: serde_yaml::Value = serde_yaml::from_str(
        r#"
GOOD: "ok"
LIST_VAL:
  - "item1"
MAP_VAL:
  nested: "inner"
"#,
    )
    .unwrap();

    let vars = EnvironmentConfigurator::desired_vars(&yaml);
    assert_eq!(vars.len(), 1);
    assert_eq!(vars["GOOD"], "ok");
}

#[test]
fn desired_vars_preserves_insertion_order_via_btreemap() {
    let yaml: serde_yaml::Value = serde_yaml::from_str(
        r#"
ZEBRA: "z"
ALPHA: "a"
MIDDLE: "m"
"#,
    )
    .unwrap();

    let vars = EnvironmentConfigurator::desired_vars(&yaml);
    let keys: Vec<&String> = vars.keys().collect();
    // BTreeMap sorts lexicographically
    assert_eq!(keys, vec!["ALPHA", "MIDDLE", "ZEBRA"]);
}

#[test]
fn write_etc_environment_creates_new_file() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("new_environment");
    assert!(!env_path.exists());

    let mut managed = BTreeMap::new();
    managed.insert("NEW_VAR".to_string(), "new_value".to_string());

    EnvironmentConfigurator::write_etc_environment_to(&env_path, &managed).unwrap();

    let content = std::fs::read_to_string(&env_path).unwrap();
    assert!(content.contains(CFGD_BLOCK_BEGIN));
    assert!(content.contains("NEW_VAR=\"new_value\"\n"));
    assert!(content.contains(CFGD_BLOCK_END));
}

#[test]
fn write_etc_environment_empty_managed_on_new_file() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("new_environment");

    let managed = BTreeMap::new();
    EnvironmentConfigurator::write_etc_environment_to(&env_path, &managed).unwrap();

    let content = std::fs::read_to_string(&env_path).unwrap();
    // No block markers for empty managed set
    assert!(!content.contains(CFGD_BLOCK_BEGIN));
    // File should be empty or just a newline
    assert!(content.trim().is_empty());
}

#[test]
fn environment_apply_empty_desired_is_noop() {
    let sys_root = tempfile::tempdir().unwrap();
    let tools = SessionTools::succeeding();
    let (printer, _doc) = cfgd_core::output::Printer::for_test_doc();
    let ec = tools.configurator(sys_root.path());
    let yaml = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    // Should return Ok(()) without writing anything
    ec.apply(&yaml, &cfgd_core::providers::SystemContext::new(&printer))
        .unwrap();
}

#[test]
fn environment_apply_non_mapping_is_noop() {
    let sys_root = tempfile::tempdir().unwrap();
    let tools = SessionTools::succeeding();
    let (printer, _doc) = cfgd_core::output::Printer::for_test_doc();
    let ec = tools.configurator(sys_root.path());
    let yaml = serde_yaml::Value::String("not a mapping".into());
    ec.apply(&yaml, &cfgd_core::providers::SystemContext::new(&printer))
        .unwrap();
}

#[test]
fn write_etc_environment_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("environment");

    let mut managed = BTreeMap::new();
    managed.insert("FOO".to_string(), "bar".to_string());
    managed.insert("BAZ".to_string(), "qux".to_string());

    EnvironmentConfigurator::write_etc_environment_to(&env_path, &managed).unwrap();
    let content1 = std::fs::read_to_string(&env_path).unwrap();

    // Write again with same vars — should produce identical output
    EnvironmentConfigurator::write_etc_environment_to(&env_path, &managed).unwrap();
    let content2 = std::fs::read_to_string(&env_path).unwrap();

    assert_eq!(content1, content2, "writing same vars should be idempotent");
}

#[test]
fn write_profile_d_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("env.sh");

    let mut managed = BTreeMap::new();
    managed.insert("A".to_string(), "1".to_string());

    EnvironmentConfigurator::write_profile_d_to(&path, &managed).unwrap();
    let content1 = std::fs::read_to_string(&path).unwrap();

    EnvironmentConfigurator::write_profile_d_to(&path, &managed).unwrap();
    let content2 = std::fs::read_to_string(&path).unwrap();

    assert_eq!(content1, content2);
}

#[cfg(not(target_os = "windows"))]
#[test]
fn environment_windows_current_vars_empty_on_non_windows() {
    let vars = EnvironmentConfigurator::default().windows_current_vars();
    assert!(vars.is_empty());
}

#[test]
fn write_etc_environment_keeps_double_quotes_in_value() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("environment");

    let mut managed = BTreeMap::new();
    managed.insert("QUOTED".to_string(), r#"say "hello""#.to_string());

    EnvironmentConfigurator::write_etc_environment_to(&env_path, &managed).unwrap();

    let content = std::fs::read_to_string(&env_path).unwrap();
    assert!(
        content.contains(r#"QUOTED="say "hello"""#),
        "pam_env has no escape for a quote, got: {content}"
    );
}

#[test]
fn macos_env_sh_path_is_under_default_config_dir() {
    let dir = tempfile::tempdir().unwrap();
    let _g = cfgd_core::with_test_home_guard(dir.path());
    let p = EnvironmentConfigurator::macos_env_sh_path().unwrap();
    assert_eq!(p, dir.path().join(".config").join("cfgd").join("env.sh"));
}

#[test]
fn macos_plist_path_is_system_launchdaemon() {
    // System scope requires a LaunchDaemon in /Library/LaunchDaemons (root launchd, system
    // domain), not a per-user ~/Library/LaunchAgents plist that would reach only one user.
    let p = EnvironmentConfigurator::default().macos_plist_path();
    assert_eq!(
        p,
        std::path::Path::new("/Library/LaunchDaemons/com.cfgd.environment.plist")
    );
}

#[test]
fn macos_write_env_sh_creates_file_with_managed_block() {
    let dir = tempfile::tempdir().unwrap();
    let _g = cfgd_core::with_test_home_guard(dir.path());

    let mut managed = BTreeMap::new();
    managed.insert("FOO".to_string(), "bar".to_string());
    managed.insert("LANG".to_string(), "en_US.UTF-8".to_string());

    EnvironmentConfigurator::macos_write_env_sh(&managed).unwrap();

    let env_sh = dir.path().join(".config/cfgd/env.sh");
    let content = std::fs::read_to_string(&env_sh).unwrap();
    assert!(content.starts_with("#!/bin/sh\n"), "got: {content}");
    assert!(content.contains("Managed by cfgd"));
    assert!(content.contains("Source this from your shell rc"));
    // shell_escape_value always wraps the value in quotes (`"..."`).
    assert!(content.contains(r#"export FOO="bar""#), "got: {content}");
    assert!(
        content.contains(r#"export LANG="en_US.UTF-8""#),
        "got: {content}"
    );
}

#[test]
fn a_multi_line_value_reads_back_from_env_sh_as_declared() {
    let dir = tempfile::tempdir().unwrap();
    let _g = cfgd_core::with_test_home_guard(dir.path());
    let managed: BTreeMap<String, String> = [("A", "one\ntwo"), ("B", "it's\n$HOME"), ("C", "x")]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .into();
    EnvironmentConfigurator::macos_write_env_sh(&managed).unwrap();
    assert_eq!(
        EnvironmentConfigurator::macos_current_vars().unwrap(),
        managed
    );
}

#[test]
fn macos_write_env_sh_empty_managed_removes_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let _g = cfgd_core::with_test_home_guard(dir.path());
    let env_sh = dir.path().join(".config/cfgd/env.sh");
    std::fs::create_dir_all(env_sh.parent().unwrap()).unwrap();
    std::fs::write(&env_sh, "stale\n").unwrap();
    assert!(env_sh.exists());

    EnvironmentConfigurator::macos_write_env_sh(&BTreeMap::new()).unwrap();
    assert!(!env_sh.exists(), "empty managed should have removed env.sh");
}

#[test]
fn macos_write_env_sh_empty_managed_when_file_missing_is_ok() {
    let dir = tempfile::tempdir().unwrap();
    let _g = cfgd_core::with_test_home_guard(dir.path());
    EnvironmentConfigurator::macos_write_env_sh(&BTreeMap::new()).unwrap();
    let env_sh = dir.path().join(".config/cfgd/env.sh");
    assert!(!env_sh.exists());
}

#[test]
fn macos_write_env_sh_creates_parent_dir() {
    let dir = tempfile::tempdir().unwrap();
    let _g = cfgd_core::with_test_home_guard(dir.path());
    // Parent .config/cfgd does not exist yet
    assert!(!dir.path().join(".config").exists());

    let mut managed = BTreeMap::new();
    managed.insert("X".to_string(), "1".to_string());
    EnvironmentConfigurator::macos_write_env_sh(&managed).unwrap();

    assert!(dir.path().join(".config/cfgd/env.sh").exists());
}

#[test]
fn macos_current_vars_roundtrips_through_env_sh() {
    let dir = tempfile::tempdir().unwrap();
    let _g = cfgd_core::with_test_home_guard(dir.path());

    let mut managed = BTreeMap::new();
    managed.insert("FOO".to_string(), "bar".to_string());
    managed.insert("LANG".to_string(), "C".to_string());
    EnvironmentConfigurator::macos_write_env_sh(&managed).unwrap();

    let read_back = EnvironmentConfigurator::macos_current_vars().unwrap();
    assert_eq!(read_back.get("FOO").map(String::as_str), Some("bar"));
    assert_eq!(read_back.get("LANG").map(String::as_str), Some("C"));
}

#[test]
fn macos_current_vars_empty_when_file_missing() {
    let dir = tempfile::tempdir().unwrap();
    let _g = cfgd_core::with_test_home_guard(dir.path());
    let vars = EnvironmentConfigurator::macos_current_vars().unwrap();
    assert!(vars.is_empty());
}

#[test]
fn macos_write_launchd_plist_writes_well_formed_xml() {
    let dir = tempfile::tempdir().unwrap();

    let mut managed = BTreeMap::new();
    managed.insert(
        "HTTP_PROXY".to_string(),
        "http://proxy.corp:8080".to_string(),
    );

    // Target a temp path, never the real /Library/LaunchDaemons (system, root-only).
    let plist = dir.path().join("com.cfgd.environment.plist");
    SessionTools::succeeding()
        .configurator(dir.path())
        .write_launchd_plist_to(&plist, &managed)
        .unwrap();

    let content = std::fs::read_to_string(&plist).unwrap();
    assert!(content.starts_with(r#"<?xml version="1.0" encoding="UTF-8"?>"#));
    assert!(content.contains("<key>Label</key>"));
    assert!(content.contains("<string>com.cfgd.environment</string>"));
    assert!(content.contains("<key>RunAtLoad</key>"));
    assert!(content.contains("<string>/bin/sh</string>"));
    assert!(
        content.contains("/bin/launchctl setenv HTTP_PROXY &quot;http://proxy.corp:8080&quot;")
    );
    assert!(!content.contains("<key>EnvironmentVariables</key>"));
    assert!(content.trim_end().ends_with("</plist>"));
}

#[test]
fn macos_write_launchd_plist_xml_escapes_special_chars() {
    let dir = tempfile::tempdir().unwrap();

    let mut managed = BTreeMap::new();
    managed.insert("TRICKY".to_string(), r#"<value & "quoted">"#.to_string());
    let plist = dir.path().join("com.cfgd.environment.plist");
    SessionTools::succeeding()
        .configurator(dir.path())
        .write_launchd_plist_to(&plist, &managed)
        .unwrap();

    let content = std::fs::read_to_string(&plist).unwrap();
    // xml_escape encodes <, >, &, "
    assert!(
        content.contains("&lt;value &amp; &quot;quoted&quot;&gt;"),
        "expected escaped value, got: {content}"
    );
    // Raw special chars must NOT appear in the value section
    assert!(!content.contains(r#"<value & "quoted">"#));
}

#[test]
fn macos_write_launchd_plist_empty_managed_removes_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let plist = dir.path().join("com.cfgd.environment.plist");
    std::fs::write(&plist, "stale plist").unwrap();
    assert!(plist.exists());

    // Empty managed unloads the plist through the `launchctl` stand-in, then
    // removes it.
    let tools = SessionTools::succeeding();
    tools
        .configurator(dir.path())
        .write_launchd_plist_to(&plist, &BTreeMap::new())
        .unwrap();
    assert!(!plist.exists());
    assert!(
        tools.launchctl.argv_log().contains("unload"),
        "the unload went to the stand-in: {}",
        tools.launchctl.argv_log()
    );
}

#[test]
fn macos_write_launchd_plist_creates_parent_dir() {
    let dir = tempfile::tempdir().unwrap();
    let plist = dir.path().join("LaunchDaemons/com.cfgd.environment.plist");
    assert!(!plist.parent().unwrap().exists());

    let mut managed = BTreeMap::new();
    managed.insert("X".to_string(), "y".to_string());
    SessionTools::succeeding()
        .configurator(dir.path())
        .write_launchd_plist_to(&plist, &managed)
        .unwrap();

    assert!(plist.exists());
}

#[cfg(not(target_os = "macos"))]
#[test]
fn macos_launchctl_setenv_warns_through_printer_when_launchctl_unavailable() {
    use cfgd_core::output::Verbosity;
    let root = tempfile::tempdir().unwrap();
    // The stand-in is gone by the time the configurator spawns it.
    let ec = SessionTools::succeeding().configurator(root.path());
    let (printer, buf) = cfgd_core::output::Printer::for_test_at(Verbosity::Normal);

    let mut managed = BTreeMap::new();
    managed.insert("TEST_VAR".to_string(), "test_value".to_string());

    ec.macos_launchctl_setenv(
        &managed,
        &cfgd_core::providers::SystemContext::new(&printer),
    );

    let captured = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        captured.contains("launchctl setenv"),
        "printer should capture launchctl failure message, got: {captured}"
    );
}

#[test]
fn macos_launchctl_setenv_no_output_when_empty_managed() {
    use cfgd_core::output::Verbosity;
    let root = tempfile::tempdir().unwrap();
    let tools = SessionTools::succeeding();
    let (printer, buf) = cfgd_core::output::Printer::for_test_at(Verbosity::Normal);

    tools.configurator(root.path()).macos_launchctl_setenv(
        &BTreeMap::new(),
        &cfgd_core::providers::SystemContext::new(&printer),
    );

    let captured = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        captured.is_empty(),
        "no printer output expected for empty managed, got: {captured}"
    );
}

#[cfg(not(target_os = "windows"))]
#[test]
fn windows_set_var_warns_through_printer_when_setx_unavailable() {
    use cfgd_core::output::Verbosity;
    let root = tempfile::tempdir().unwrap();
    // The stand-in is gone by the time the configurator spawns it.
    let ec = SessionTools::succeeding().configurator(root.path());
    let (printer, buf) = cfgd_core::output::Printer::for_test_at(Verbosity::Normal);

    ec.windows_set_var(
        "MY_VAR",
        "my_value",
        &cfgd_core::providers::SystemContext::new(&printer),
    );

    let captured = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        captured.contains("setx MY_VAR"),
        "printer should capture setx failure message, got: {captured}"
    );
}

/// Everything an apply can reach on any OS, held inside temp directories:
/// the system files under a root, the macOS `env.sh` and its rc line under a
/// test home that reads no ambient `XDG_CONFIG_HOME`, and every tool the
/// configurator spawns on a stand-in.
struct ApplySandbox {
    root: tempfile::TempDir,
    _home_dir: tempfile::TempDir,
    _home: cfgd_core::TestHomeGuard,
    _xdg: cfgd_core::DirEnvGuard,
    tools: SessionTools,
}

impl ApplySandbox {
    fn new() -> Self {
        let home_dir = tempfile::tempdir().unwrap();
        Self {
            root: tempfile::tempdir().unwrap(),
            _home: cfgd_core::with_test_home_guard(home_dir.path()),
            _home_dir: home_dir,
            _xdg: cfgd_core::with_test_dir_env("XDG_CONFIG_HOME", None),
            tools: SessionTools::succeeding(),
        }
    }

    fn configurator(&self) -> EnvironmentConfigurator {
        self.tools.configurator(self.root.path())
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn apply_warns_when_a_system_env_file_cannot_be_written() {
    use cfgd_core::output::Verbosity;
    let sandbox = ApplySandbox::new();
    // A file where `etc` should be fails both writes at any uid.
    std::fs::write(sandbox.root.path().join("etc"), "").unwrap();
    let (printer, buf) = cfgd_core::output::Printer::for_test_at(Verbosity::Normal);

    let yaml: serde_yaml::Value = serde_yaml::from_str("TEST_ENV_VAR: \"test_value\"\n").unwrap();
    sandbox
        .configurator()
        .apply(&yaml, &cfgd_core::providers::SystemContext::new(&printer))
        .expect("a file that cannot be written is a warning, not a failed apply");

    let captured = cfgd_core::test_helpers::captured_text(&buf);
    assert_managing_count(&captured, 1);
    for target in ["etc/environment", "etc/profile.d/cfgd-env.sh"] {
        assert!(
            captured.contains("Failed to update") && captured.contains(target),
            "expected a warning naming {target}: {captured}"
        );
    }
}

/// Assert the managed-variable narration for exactly `count` variables,
/// singular or plural as `count` requires.
///
/// Matched against the WHOLE line rather than with `contains`: the singular
/// spelling is a prefix of the plural one, so a substring check for
/// `"Managing 1 environment variable"` is satisfied by the buggy
/// `"…variables"` too and pins nothing.
fn assert_managing_count(captured: &str, count: usize) {
    let plural = if count == 1 { "" } else { "s" };
    let expected = format!("Managing {count} environment variable{plural}");
    let plain = cfgd_core::output::strip_ansi(captured);
    let found = plain
        .lines()
        .find(|line| line.contains("environment variable"))
        .unwrap_or_else(|| panic!("no managed-variable count line, got: {plain}"));
    assert!(
        found.trim_start().ends_with(&expected),
        "expected the count line to end {expected:?}, got: {found:?}"
    );
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn apply_linux_writes_etc_environment_and_profile_d_under_its_root() {
    use cfgd_core::output::Verbosity;
    let sandbox = ApplySandbox::new();
    let (printer, buf) = cfgd_core::output::Printer::for_test_at(Verbosity::Normal);

    let yaml: serde_yaml::Value = serde_yaml::from_str(r#"FOO: "bar""#).unwrap();
    sandbox
        .configurator()
        .apply(&yaml, &cfgd_core::providers::SystemContext::new(&printer))
        .expect("apply should succeed on Linux for a single managed var");

    let etc_env = sandbox.root.path().join("etc/environment");
    let env_content = std::fs::read_to_string(&etc_env).unwrap();
    assert!(env_content.contains("FOO=\"bar\""), "got: {env_content}");
    assert!(env_content.contains(CFGD_BLOCK_BEGIN));

    let profile_d = sandbox.root.path().join("etc/profile.d/cfgd-env.sh");
    let profile_content = std::fs::read_to_string(&profile_d).unwrap();
    assert!(
        profile_content.contains("export FOO=") && profile_content.contains("bar"),
        "got: {profile_content}"
    );

    let captured = cfgd_core::test_helpers::captured_text(&buf);
    assert_managing_count(&captured, 1);
}

#[test]
fn apply_pluralizes_the_managed_variable_count() {
    use cfgd_core::output::Verbosity;
    let sandbox = ApplySandbox::new();
    let (printer, buf) = cfgd_core::output::Printer::for_test_at(Verbosity::Normal);

    let yaml: serde_yaml::Value =
        serde_yaml::from_str("FIRST: \"a\"\nSECOND: \"b\"\nTHIRD: \"c\"\n").unwrap();

    sandbox
        .configurator()
        .apply(&yaml, &cfgd_core::providers::SystemContext::new(&printer))
        .expect("apply should succeed for several managed vars");

    let captured = cfgd_core::test_helpers::captured_text(&buf);
    assert_managing_count(&captured, 3);
}

#[test]
fn diff_no_drift_when_desired_is_empty() {
    let ec = EnvironmentConfigurator::default();
    let yaml = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    let drifts = ec.diff(&yaml).unwrap();
    assert!(drifts.is_empty(), "empty desired produces no drifts");
}

#[test]
fn diff_reports_changed_value() {
    let yaml: serde_yaml::Value = serde_yaml::from_str(
        r#"
CFGD_NONEXISTENT_DRIFT_TEST_VAR: "expected_value"
"#,
    )
    .unwrap();

    for macos in [cfg!(target_os = "macos"), true] {
        let drifts = drifts_beside_the_loader_line(&yaml, macos);
        assert_eq!(drifts.len(), 1, "macOS: {macos}");
        let d = &drifts[0];
        assert_eq!(d.key, "CFGD_NONEXISTENT_DRIFT_TEST_VAR");
        assert_eq!(d.expected, "expected_value");
        assert!(d.actual.is_empty(), "absent var should have empty actual");
    }
}

#[test]
fn current_state_returns_yaml_mapping() {
    let ec = EnvironmentConfigurator::default();
    let state = ec.current_state().unwrap();
    assert!(
        state.is_mapping(),
        "current_state must return a YAML mapping"
    );
    let mapping = state.as_mapping().unwrap();
    for (k, v) in mapping {
        assert!(k.is_string(), "all keys must be strings");
        assert!(v.is_string(), "all values must be strings");
    }
}

#[test]
fn is_available_returns_true_on_unix() {
    let ec = EnvironmentConfigurator::default();
    assert!(ec.is_available(), "should be available on unix");
}

#[test]
fn macos_write_env_sh_overwrites_existing_content() {
    let dir = tempfile::tempdir().unwrap();
    let _g = cfgd_core::with_test_home_guard(dir.path());

    let env_sh = dir.path().join(".config/cfgd/env.sh");

    let mut first = BTreeMap::new();
    first.insert("OLD_VAR".to_string(), "old_value".to_string());
    EnvironmentConfigurator::macos_write_env_sh(&first).unwrap();
    let initial = std::fs::read_to_string(&env_sh).unwrap();
    assert!(
        initial.contains("OLD_VAR"),
        "first write should have OLD_VAR"
    );

    let mut second = BTreeMap::new();
    second.insert("NEW_VAR".to_string(), "new_value".to_string());
    EnvironmentConfigurator::macos_write_env_sh(&second).unwrap();
    let updated = std::fs::read_to_string(&env_sh).unwrap();
    assert!(
        !updated.contains("OLD_VAR"),
        "second write should not contain OLD_VAR"
    );
    assert!(
        updated.contains("NEW_VAR"),
        "second write should have NEW_VAR"
    );
}

#[cfg(unix)]
#[test]
fn macos_launchctl_setenv_ok_success_path_with_fake_binary() {
    use cfgd_core::output::Verbosity;

    let root = tempfile::tempdir().unwrap();
    let tools = SessionTools::succeeding();

    let (printer, buf) = cfgd_core::output::Printer::for_test_at(Verbosity::Normal);
    let mut managed = BTreeMap::new();
    managed.insert("FOO".to_string(), "bar".to_string());

    tools.configurator(root.path()).macos_launchctl_setenv(
        &managed,
        &cfgd_core::providers::SystemContext::new(&printer),
    );

    let captured = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        captured.is_empty(),
        "successful launchctl should produce no printer output, got: {captured}"
    );
    assert!(
        tools.launchctl.argv_log().contains("setenv FOO bar"),
        "the pair went to the stand-in: {}",
        tools.launchctl.argv_log()
    );
}

#[cfg(unix)]
#[test]
fn macos_launchctl_setenv_ok_failure_path_with_fake_binary() {
    use cfgd_core::output::Verbosity;

    let root = tempfile::tempdir().unwrap();
    let tools = SessionTools::with(
        StandIn::new(
            "launchctl",
            &[cfgd_core::test_helpers::ShimArm::always(
                "",
                "operation not permitted",
                1,
            )],
        ),
        StandIn::succeeding("setx"),
    );

    let (printer, buf) = cfgd_core::output::Printer::for_test_at(Verbosity::Normal);
    let mut managed = BTreeMap::new();
    managed.insert("BAR".to_string(), "baz".to_string());

    tools.configurator(root.path()).macos_launchctl_setenv(
        &managed,
        &cfgd_core::providers::SystemContext::new(&printer),
    );

    let captured = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        captured.contains("launchctl setenv BAR"),
        "failed launchctl should print warning, got: {captured}"
    );
}

#[cfg(unix)]
#[test]
fn windows_set_var_ok_success_path_with_fake_binary() {
    use cfgd_core::output::Verbosity;

    let root = tempfile::tempdir().unwrap();
    let tools = SessionTools::succeeding();

    let (printer, buf) = cfgd_core::output::Printer::for_test_at(Verbosity::Normal);

    tools.configurator(root.path()).windows_set_var(
        "MY_KEY",
        "my_val",
        &cfgd_core::providers::SystemContext::new(&printer),
    );

    let captured = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        captured.is_empty(),
        "successful setx should produce no printer output, got: {captured}"
    );
    assert!(
        tools.setx.argv_log().contains("MY_KEY my_val"),
        "the pair went to the stand-in: {}",
        tools.setx.argv_log()
    );
}

#[cfg(unix)]
#[test]
fn windows_set_var_ok_failure_path_with_fake_binary() {
    use cfgd_core::output::Verbosity;

    let root = tempfile::tempdir().unwrap();
    let tools = SessionTools::with(
        StandIn::succeeding("launchctl"),
        StandIn::new(
            "setx",
            &[cfgd_core::test_helpers::ShimArm::always(
                "ERROR: Invalid syntax",
                "",
                1,
            )],
        ),
    );

    let (printer, buf) = cfgd_core::output::Printer::for_test_at(Verbosity::Normal);

    tools.configurator(root.path()).windows_set_var(
        "BAD_VAR",
        "val",
        &cfgd_core::providers::SystemContext::new(&printer),
    );

    let captured = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        captured.contains("setx BAD_VAR"),
        "failed setx should print warning, got: {captured}"
    );
}

#[test]
fn diff_detects_drift_when_current_has_different_value() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("environment");

    let mut current_managed = BTreeMap::new();
    current_managed.insert("CFGD_DIFF_TEST_KEY".to_string(), "old_val".to_string());
    EnvironmentConfigurator::write_etc_environment_to(&env_path, &current_managed).unwrap();

    let vars = EnvironmentConfigurator::parse_env_file(env_path.to_str().unwrap());
    assert_eq!(
        vars.get("CFGD_DIFF_TEST_KEY").map(String::as_str),
        Some("old_val")
    );

    let desired: serde_yaml::Value =
        serde_yaml::from_str("CFGD_DIFF_TEST_KEY: \"new_val\"").unwrap();
    let desired_vars = EnvironmentConfigurator::desired_vars(&desired);
    let current_vars = vars;
    let mut drifts = Vec::new();
    for (key, desired_value) in &desired_vars {
        match current_vars.get(key) {
            Some(current_value) if current_value == desired_value => {}
            Some(current_value) => {
                drifts.push(cfgd_core::providers::SystemDrift {
                    key: key.clone(),
                    expected: desired_value.clone(),
                    actual: current_value.clone(),
                });
            }
            None => {
                drifts.push(cfgd_core::providers::SystemDrift {
                    key: key.clone(),
                    expected: desired_value.clone(),
                    actual: String::new(),
                });
            }
        }
    }
    assert_eq!(drifts.len(), 1);
    let d = &drifts[0];
    assert_eq!(d.key, "CFGD_DIFF_TEST_KEY");
    assert_eq!(d.expected, "new_val");
    assert_eq!(d.actual, "old_val");
}

#[test]
fn diff_no_drift_when_value_matches_current() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("environment");

    let mut current_managed = BTreeMap::new();
    current_managed.insert("CFGD_MATCH_TEST_KEY".to_string(), "exact_val".to_string());
    EnvironmentConfigurator::write_etc_environment_to(&env_path, &current_managed).unwrap();

    let current_vars = EnvironmentConfigurator::parse_env_file(env_path.to_str().unwrap());
    assert_eq!(
        current_vars.get("CFGD_MATCH_TEST_KEY").map(String::as_str),
        Some("exact_val")
    );

    let desired_vars = current_managed;
    let mut drifts = Vec::new();
    for (key, desired_value) in &desired_vars {
        match current_vars.get(key) {
            Some(current_value) if current_value == desired_value => {}
            Some(current_value) => {
                drifts.push(cfgd_core::providers::SystemDrift {
                    key: key.clone(),
                    expected: desired_value.clone(),
                    actual: current_value.clone(),
                });
            }
            None => {
                drifts.push(cfgd_core::providers::SystemDrift {
                    key: key.clone(),
                    expected: desired_value.clone(),
                    actual: String::new(),
                });
            }
        }
    }
    assert!(drifts.is_empty(), "matching value should produce no drift");
}

// ---- Additional coverage: write_etc_environment_to edge cases ----

#[test]
fn write_etc_environment_preserves_multiple_non_managed_vars() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("environment");
    std::fs::write(
        &env_path,
        "PATH=/usr/bin\nHOME=/root\nSHELL=/bin/bash\nLANG=C\n",
    )
    .unwrap();

    let mut managed = BTreeMap::new();
    managed.insert("EDITOR".to_string(), "vim".to_string());

    EnvironmentConfigurator::write_etc_environment_to(&env_path, &managed).unwrap();

    let content = std::fs::read_to_string(&env_path).unwrap();
    assert!(content.contains("PATH=/usr/bin"), "PATH preserved");
    assert!(content.contains("HOME=/root"), "HOME preserved");
    assert!(content.contains("SHELL=/bin/bash"), "SHELL preserved");
    assert!(content.contains("LANG=C"), "LANG preserved");
    assert!(content.contains("EDITOR=\"vim\""), "managed var present");
}

#[test]
fn write_etc_environment_handles_value_with_all_special_chars() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("environment");

    let mut managed = BTreeMap::new();
    managed.insert(
        "COMPLEX".to_string(),
        "path with spaces and $HOME and \\ and \"quotes\"".to_string(),
    );

    EnvironmentConfigurator::write_etc_environment_to(&env_path, &managed).unwrap();

    let content = std::fs::read_to_string(&env_path).unwrap();
    assert!(
        content.contains("COMPLEX=\"path with spaces and $HOME and \\ and \"quotes\"\"\n"),
        "{content}"
    );
}

#[test]
fn write_profile_d_empty_managed_nonexistent_file_is_noop() {
    let dir = tempfile::tempdir().unwrap();
    let profile_path = dir.path().join("nonexistent_dir").join("cfgd-env.sh");

    let managed = BTreeMap::new();
    EnvironmentConfigurator::write_profile_d_to(&profile_path, &managed).unwrap();
    assert!(
        !profile_path.exists(),
        "empty managed should not create file"
    );
}

#[test]
fn write_profile_d_multiple_vars_all_exported() {
    let dir = tempfile::tempdir().unwrap();
    let profile_path = dir.path().join("cfgd-env.sh");

    let mut managed = BTreeMap::new();
    managed.insert("A_VAR".to_string(), "alpha".to_string());
    managed.insert("B_VAR".to_string(), "beta".to_string());
    managed.insert("C_VAR".to_string(), "gamma".to_string());

    EnvironmentConfigurator::write_profile_d_to(&profile_path, &managed).unwrap();

    let content = std::fs::read_to_string(&profile_path).unwrap();
    assert!(content.contains("export A_VAR="));
    assert!(content.contains("export B_VAR="));
    assert!(content.contains("export C_VAR="));
    // BTreeMap ordering means A < B < C
    let a_pos = content.find("A_VAR").unwrap();
    let b_pos = content.find("B_VAR").unwrap();
    let c_pos = content.find("C_VAR").unwrap();
    assert!(
        a_pos < b_pos && b_pos < c_pos,
        "vars should be in sorted order"
    );
}

// ---- Additional coverage: parse_env_file edge cases ----

#[test]
fn parse_env_file_multiple_equals_in_value() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("env");
    std::fs::write(&env_path, "OPTS=--key=val --other=thing\n").unwrap();

    let vars = EnvironmentConfigurator::parse_env_file(env_path.to_str().unwrap());
    assert_eq!(vars["OPTS"], "--key=val --other=thing");
}

#[test]
fn parse_env_file_inline_quotes_preserved() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("env");
    std::fs::write(&env_path, "MSG=\"hello world\"\n").unwrap();

    let vars = EnvironmentConfigurator::parse_env_file(env_path.to_str().unwrap());
    assert_eq!(
        vars["MSG"], "hello world",
        "outer quotes should be stripped"
    );
}

// ---- Additional coverage: parse_export_file edge cases ----

#[test]
fn parse_export_file_whitespace_around_export() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("env.sh");
    std::fs::write(&file_path, "  export INDENT=\"yes\"  \n").unwrap();

    let vars = EnvironmentConfigurator::parse_export_file(file_path.to_str().unwrap());
    assert_eq!(vars["INDENT"], "yes");
}

#[test]
fn parse_export_file_value_with_spaces_unquoted() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("env.sh");
    std::fs::write(&file_path, "export SPACED=has spaces here\n").unwrap();

    let vars = EnvironmentConfigurator::parse_export_file(file_path.to_str().unwrap());
    assert_eq!(vars["SPACED"], "has spaces here");
}

#[test]
fn parse_export_file_export_without_equals_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("env.sh");
    std::fs::write(&file_path, "export NOEQUALS\nexport VALID=yes\n").unwrap();

    let vars = EnvironmentConfigurator::parse_export_file(file_path.to_str().unwrap());
    assert_eq!(vars.len(), 1);
    assert_eq!(vars["VALID"], "yes");
}

// ---- Additional coverage: desired_vars with edge-case YAML ----

#[test]
fn desired_vars_empty_string_value_preserved() {
    let yaml: serde_yaml::Value = serde_yaml::from_str(
        r#"
EMPTY_VAL: ""
"#,
    )
    .unwrap();

    let vars = EnvironmentConfigurator::desired_vars(&yaml);
    assert_eq!(vars["EMPTY_VAL"], "");
}

#[test]
fn desired_vars_large_number_values() {
    let yaml: serde_yaml::Value = serde_yaml::from_str(
        r#"
BIG_INT: 999999999
PORT: 8080
"#,
    )
    .unwrap();

    let vars = EnvironmentConfigurator::desired_vars(&yaml);
    assert_eq!(vars["BIG_INT"], "999999999");
    assert_eq!(vars["PORT"], "8080");
}

#[test]
fn write_etc_environment_block_markers_on_separate_lines() {
    let dir = tempfile::tempdir().unwrap();
    let env_path = dir.path().join("environment");

    let mut managed = BTreeMap::new();
    managed.insert("KEY".to_string(), "val".to_string());

    EnvironmentConfigurator::write_etc_environment_to(&env_path, &managed).unwrap();

    let content = std::fs::read_to_string(&env_path).unwrap();
    let lines: Vec<&str> = content.lines().collect();
    let begin_idx = lines
        .iter()
        .position(|l| l.contains(CFGD_BLOCK_BEGIN))
        .unwrap();
    let end_idx = lines
        .iter()
        .position(|l| l.contains(CFGD_BLOCK_END))
        .unwrap();
    assert!(
        end_idx > begin_idx,
        "END marker must come after BEGIN marker"
    );
    assert_eq!(
        end_idx - begin_idx,
        2,
        "one var should produce exactly one line between markers"
    );
}

#[test]
fn environment_name_returns_environment() {
    let ec = EnvironmentConfigurator::default();
    assert_eq!(ec.name(), "environment");
}

/// Every system-scope environment file this configurator writes must be
/// readable by the unprivileged sessions that source it, not only by the root
/// process that wrote it.
///
/// The static half of this class is
/// `every_privileged_writer_says_whether_a_non_root_reader_opens_its_file`,
/// which walks the producers; this is the behavioural half, over every writer
/// that takes its path as a parameter. It also pins the WIDEN rather than a
/// set: `/etc/environment` keeps lines cfgd never wrote, so its mode is the
/// administrator's and an absolute `0o644` would drop a `0o664` file's
/// group-write bit on every apply.
#[cfg(unix)]
#[test]
fn every_system_scope_env_file_is_readable_by_the_sessions_that_source_it() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let mut managed = BTreeMap::new();
    managed.insert("EDITOR".to_string(), "vim".to_string());

    let etc_environment = dir.path().join("environment");
    EnvironmentConfigurator::write_etc_environment_to(&etc_environment, &managed).unwrap();
    let profile_d = dir.path().join("profile.d").join("cfgd-env.sh");
    EnvironmentConfigurator::write_profile_d_to(&profile_d, &managed).unwrap();
    let plist = dir.path().join("com.cfgd.environment.plist");
    SessionTools::succeeding()
        .configurator(dir.path())
        .write_launchd_plist_to(&plist, &managed)
        .unwrap();

    for path in [&etc_environment, &profile_d, &plist] {
        let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode,
            0o644,
            "{} must be world-readable, got {mode:o}",
            path.display()
        );
    }

    // A mode the administrator set on a file cfgd only partly owns survives the
    // widen: 0o664 keeps its group-write bit and gains nothing but read bits.
    cfgd_core::set_file_permissions(&etc_environment, 0o664).unwrap();
    managed.insert("LANG".to_string(), "en_US.UTF-8".to_string());
    EnvironmentConfigurator::write_etc_environment_to(&etc_environment, &managed).unwrap();
    let mode = std::fs::metadata(&etc_environment)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        mode, 0o664,
        "the widen must preserve the administrator's own mode, got {mode:o}"
    );
}

/// cfgd writes `~/.config/cfgd/env.sh` on macOS, so cfgd writes the rc line
/// that loads it — and that line has to survive beside the env engine's own
/// loader in the same file, because the two writers share one rc.
///
/// Both claims are checked off the engine's own target list rather than a
/// hand-spelled path: the surface is planted from `managed_env_files` and
/// `managed_env_source_lines`, and the check that judges it is
/// `env_verify_results`. A second injection appending a duplicate, or an
/// injection rewriting the file in a way that loses the engine's line, both
/// show up as a standing `env-rc` row here.
#[test]
fn a_converged_macos_env_surface_carries_the_loader_line_and_stands_on_no_env_rc_row() {
    let home = tempfile::tempdir().unwrap();
    let _home = cfgd_core::with_test_home_guard(home.path());
    // The probe is the one seam that decides which rc file this writes, and it
    // reads `$SHELL`: pinned to zsh, the pin drives the file a macOS login
    // shell reads wherever the suite runs, instead of the box's own.
    let _probe = cfgd_core::reconciler::with_env_host_probe_override_guard(
        cfgd_core::reconciler::EnvHostProbeOverride {
            shell: "/bin/zsh".to_string(),
            fish_present: false,
            bash_profile_exists: false,
            bash_login_exists: false,
            git_bash_present: false,
            zsh_present: true,
            macos: cfg!(target_os = "macos"),
        },
    );

    let env = vec![cfgd_core::config::EnvVar {
        name: "EDITOR".to_string(),
        value: "nvim".to_string(),
        platforms: Vec::new(),
    }];
    let layered = cfgd_core::reconciler::LayeredEnv::from_parts(
        &cfgd_core::reconciler::Owner::profile("mac").token(),
        &env,
        &[],
        &[],
    );
    let merged = cfgd_core::reconciler::MergedEnvItems::new(&layered, &[]).unwrap();
    let scope = cfgd_core::config::EnvScope::default();
    let write = |path: &std::path::Path, body: String| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    };
    cfgd_core::test_helpers::plant_managed_env_files(&merged, home.path(), scope);
    for (rc_path, line) in merged.managed_env_source_lines(home.path(), scope).unwrap() {
        write(&rc_path, format!("{line}\n"));
    }

    let printer = cfgd_core::test_helpers::test_printer();
    let cx = cfgd_core::providers::SystemContext::new(&printer);
    let rc = cfgd_core::reconciler::interactive_rc_path(home.path());
    // On Windows the engine keeps no zsh file, so the one here is the user's.
    if !rc.exists() {
        write(&rc, "# theirs\n".to_string());
    }
    let before = std::fs::read(&rc).unwrap();
    EnvironmentConfigurator::macos_inject_rc_source_line(&cx).unwrap();
    EnvironmentConfigurator::macos_inject_rc_source_line(&cx).unwrap();
    let written = cx.take_written();
    assert_eq!(written.len(), 1, "{written:?}");
    assert_eq!(written[0].made_from, Some(cfgd_core::sha256_hex(&before)));

    let body = std::fs::read_to_string(&rc).unwrap();
    assert_eq!(
        body.matches(cfgd_core::reconciler::MACOS_SYSTEM_ENV_SOURCE_LINE)
            .count(),
        1,
        "the loader line lands once and a second run appends no duplicate:\n{body}"
    );

    let results = cfgd_core::reconciler::env_verify_results(
        &cfgd_core::reconciler::LayeredEnv::from_parts(
            &cfgd_core::reconciler::Owner::profile("mac").token(),
            &env,
            &[],
            &[],
        ),
        scope,
        &[],
    )
    .unwrap();
    let rc_rows: Vec<&cfgd_core::reconciler::VerifyResult> = results
        .iter()
        .filter(|r| r.resource_type == cfgd_core::reconciler::ENV_RC_RESOURCE_TYPE)
        .collect();
    assert!(
        !rc_rows.is_empty(),
        "the check judged no rc target at all, so it proved nothing about the surface"
    );
    let standing: Vec<&str> = rc_rows
        .iter()
        .filter(|r| !r.matches)
        .map(|r| r.resource_id.as_str())
        .collect();
    assert!(
        standing.is_empty(),
        "a converged surface carrying the macOS loader line stands on no env-rc row:\n{}",
        standing.join("\n")
    );
}

/// An rc file the config deploys whole, on a Mac whose config also sets system
/// variables, holds both of cfgd's lines after one apply. A line taken out is the
/// one thing the next apply puts back.
// The files are the ones a Unix host has: the drive-letter paths and PowerShell
// profile of a Windows host are never met there.
#[cfg(unix)]
#[test]
fn a_whole_rc_file_keeps_the_loader_line_and_a_missing_one_is_drift() {
    use cfgd_core::reconciler::{Plan, ReconcileContext, Reconciler, WholeFiles};

    let dir = tempfile::tempdir().unwrap();
    let _home = cfgd_core::with_test_home_guard(dir.path());
    let _xdg = cfgd_core::with_test_dir_env("XDG_CONFIG_HOME", None);
    let _probe = cfgd_core::reconciler::with_env_host_probe_override_guard(
        cfgd_core::reconciler::EnvHostProbeOverride {
            shell: "/bin/zsh".to_string(),
            fish_present: false,
            bash_profile_exists: false,
            bash_login_exists: false,
            git_bash_present: false,
            zsh_present: true,
            macos: true,
        },
    );
    let tools = SessionTools::succeeding();
    std::fs::create_dir_all(tools.configurator(dir.path()).launch_daemons_dir).unwrap();
    let config_dir = dir.path().join("config");
    let source = config_dir.join("rc");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(&source, "# whole\n").unwrap();

    let mut resolved = cfgd_core::test_helpers::make_empty_resolved();
    resolved.layers[0].spec = serde_yaml::from_str(
        "envScope: Interactive\nenv: [{name: DEMO, value: one}]\nsystem: {environment: {EDITOR: vi}}\n\
         files: {managed: [{source: rc, target: ~/.zshrc, strategy: Copy}]}\n",
    )
    .unwrap();
    resolved.merged = cfgd_core::config::merge_layers(&resolved.layers);

    let state = cfgd_core::test_helpers::test_state();
    let (printer, _cap) = cfgd_core::output::Printer::for_test_doc();
    let strategy = cfgd_core::config::FileStrategy::Symlink;
    let lines = || WholeFiles::of(Some(&state), &config_dir, strategy, &resolved, &[]).unwrap();
    let run = |apply: bool| -> Plan {
        let whole = lines();
        let mut files =
            crate::files::CfgdFileManager::new(&config_dir, &resolved, strategy).unwrap();
        files.set_whole_files(whole);
        let planned = files.plan(&resolved.merged).unwrap();
        let mut registry = cfgd_core::providers::ProviderRegistry::new();
        registry.add_system_configurator(Box::new(tools.configurator(dir.path())));
        registry.file_manager = Some(Box::new(files));
        let reconciler = Reconciler::new(&registry, &state);
        let context = ReconcileContext::Apply;
        let plan = reconciler
            .plan(&resolved, planned, vec![], vec![], context)
            .unwrap();
        if apply {
            let applied = reconciler
                .apply(
                    &plan,
                    &resolved,
                    &config_dir,
                    &printer,
                    None,
                    &[],
                    context,
                    false,
                    None,
                    &cfgd_core::AbortFlag::new(),
                )
                .unwrap();
            assert_eq!(applied.failed(), 0, "{:?}", applied.action_results);
        }
        plan
    };
    let rc = dir.path().join(".zshrc");
    let held = || std::fs::read_to_string(&rc).unwrap();
    let settled = |whole: &str| {
        let body = held();
        assert!(body.starts_with(whole), "{body}");
        for line in [MACOS_SYSTEM_ENV_SOURCE_LINE, ". ~/.cfgd.env"] {
            assert_eq!(body.matches(line).count(), 1, "{line}: {body}");
        }
        let plan = run(false);
        assert_eq!(plan.total_actions(), 0, "{plan:?}");
        assert_eq!(lines().with_line(&rc, whole), body, "what a preview shows");
    };

    run(true);
    settled("# whole\n");
    std::fs::write(&source, "# changed\n").unwrap();
    run(true);
    settled("# changed\n");

    let without: String = held()
        .split_inclusive('\n')
        .filter(|line| !line.contains(MACOS_SYSTEM_ENV_SOURCE_LINE))
        .collect();
    std::fs::write(&rc, without).unwrap();
    let desired = &resolved.merged.system["environment"];
    let drifts = tools.configurator(dir.path()).diff(desired).unwrap();
    let keys: Vec<&str> = drifts.iter().map(|drift| drift.key.as_str()).collect();
    assert_eq!(keys, [cfgd_core::to_posix_string(&rc)]);
    assert_eq!(run(true).total_actions(), 1);
    settled("# changed\n");
}
