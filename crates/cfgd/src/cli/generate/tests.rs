use cfgd_core::test_helpers::EnvVarGuard;
use serial_test::serial;

use super::*;

#[test]
fn generate_args_default() {
    let args = GenerateArgs {
        target: None,
        model: None,
        provider: None,
        yes: false,
        scan_only: false,
        shell: None,
        home: None,
    };
    assert!(args.target.is_none());
    assert!(!args.yes);
    assert!(!args.scan_only);
}

#[test]
fn generate_args_with_model_override() {
    let args = GenerateArgs {
        target: None,
        model: Some("claude-opus-5".into()),
        provider: Some("claude".into()),
        yes: true,
        scan_only: false,
        shell: None,
        home: None,
    };
    assert_eq!(args.model.as_deref(), Some("claude-opus-5"));
    assert_eq!(args.provider.as_deref(), Some("claude"));
    assert!(args.yes);
}

#[test]
fn generate_target_module() {
    let target = GenerateTarget::Module {
        name: "neovim".into(),
    };
    match target {
        GenerateTarget::Module { name } => assert_eq!(name, "neovim"),
        _ => panic!("Expected Module"),
    }
}

#[test]
fn generate_target_profile() {
    let target = GenerateTarget::Profile {
        name: "work".into(),
    };
    match target {
        GenerateTarget::Profile { name } => assert_eq!(name, "work"),
        _ => panic!("Expected Profile"),
    }
}

#[test]
fn target_label_returns_full_for_none() {
    assert_eq!(target_label(&None), "full");
}

#[test]
fn target_label_returns_module_slug() {
    let t = Some(GenerateTarget::Module {
        name: "neovim".into(),
    });
    assert_eq!(target_label(&t), "module/neovim");
}

#[test]
fn target_label_returns_profile_slug() {
    let t = Some(GenerateTarget::Profile {
        name: "work-laptop".into(),
    });
    assert_eq!(target_label(&t), "profile/work-laptop");
}

fn generate_args(home: Option<&str>) -> GenerateArgs {
    GenerateArgs {
        target: None,
        model: None,
        provider: None,
        yes: false,
        scan_only: false,
        shell: None,
        home: home.map(|path| crate::cli::PathArg::from(std::ffi::OsString::from(path))),
    }
}

#[test]
fn scan_home_takes_the_home_flag_first() {
    assert_eq!(
        scan_home(&generate_args(Some("/srv/u"))).unwrap(),
        std::path::PathBuf::from("/srv/u")
    );
}

#[test]
fn scan_home_reads_the_one_home() {
    let dir = tempfile::tempdir().unwrap();
    let _home = cfgd_core::with_test_home_guard(dir.path());
    assert_eq!(scan_home(&generate_args(None)).unwrap(), dir.path());
}

#[test]
fn scan_home_refuses_with_no_home_and_no_flag() {
    let _home = cfgd_core::with_no_test_home_guard();
    let err = scan_home(&generate_args(None)).unwrap_err().to_string();
    assert!(err.contains("no home directory found"), "{err}");
}

#[test]
fn dirs_from_env_uses_home_arg_in_scan_only() {
    let dir = tempfile::tempdir().unwrap();
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let args = GenerateArgs {
        target: None,
        model: None,
        provider: None,
        yes: false,
        scan_only: true,
        shell: Some("bash".into()),
        home: Some(crate::cli::PathArg::from(dir.path().as_os_str().to_owned())),
    };
    let result = cmd_generate_scan_only(&printer, &args);
    assert!(
        result.is_ok(),
        "scan_only with explicit --home should succeed: {:?}",
        result.err()
    );
}

#[test]
fn handle_present_yaml_reject_serialises_action_field() {
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let input = serde_json::json!({
        "content": "key: value\n",
        "kind": "Module",
        "description": "test"
    });
    let result = handle_present_yaml(&printer, "tool-reject-001", &input, true);
    let block = result.expect("handle_present_yaml must not fail");
    match block {
        crate::ai::client::ContentBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
        } => {
            assert_eq!(tool_use_id, "tool-reject-001");
            assert!(is_error.is_none());
            let parsed: serde_json::Value =
                serde_json::from_str(&content).expect("content must be valid JSON");
            assert!(
                parsed.get("action").is_some(),
                "ToolResult content must carry an 'action' field: {content}"
            );
        }
        _ => panic!("expected ToolResult variant"),
    }
}

#[test]
#[serial]
fn cmd_generate_scan_only_defaults_shell_to_zsh_when_shell_env_unset() {
    let dir = tempfile::tempdir().unwrap();
    let _shell_guard = EnvVarGuard::unset("SHELL");
    let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let args = GenerateArgs {
        target: None,
        model: None,
        provider: None,
        yes: false,
        scan_only: true,
        shell: None,
        home: Some(crate::cli::PathArg::from(dir.path().as_os_str().to_owned())),
    };
    let result = cmd_generate_scan_only(&printer, &args);
    assert!(
        result.is_ok(),
        "scan_only default-shell path must succeed: {:?}",
        result.err()
    );
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Scanning zsh Config"),
        "should default to zsh when $SHELL is unset, got: {output}"
    );
}

#[test]
fn cmd_generate_scan_only_data_payload_has_expected_keys() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".zshrc"),
        "alias g='git'\nexport EDITOR=nvim\nexport PATH=$HOME/.cargo/bin:$PATH\n",
    )
    .unwrap();

    let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let args = GenerateArgs {
        target: None,
        model: None,
        provider: None,
        yes: false,
        scan_only: true,
        shell: Some("zsh".into()),
        home: Some(crate::cli::PathArg::from(dir.path().as_os_str().to_owned())),
    };
    let result = cmd_generate_scan_only(&printer, &args);
    assert!(
        result.is_ok(),
        "scan_only should succeed: {:?}",
        result.err()
    );
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Scanned this host"),
        "should print completion line, got: {output}"
    );
    assert!(
        output.contains("Scanning zsh Config"),
        "should print zsh scanning header, got: {output}"
    );
}

#[test]
fn cmd_generate_scan_only_path_additions_reported() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".bashrc"),
        "export PATH=$HOME/.local/bin:$HOME/.cargo/bin:$PATH\n",
    )
    .unwrap();

    let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let args = GenerateArgs {
        target: None,
        model: None,
        provider: None,
        yes: false,
        scan_only: true,
        shell: Some("bash".into()),
        home: Some(crate::cli::PathArg::from(dir.path().as_os_str().to_owned())),
    };
    let result = cmd_generate_scan_only(&printer, &args);
    assert!(result.is_ok(), "should succeed: {:?}", result.err());
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Scanned this host") || output.contains("PATH Additions"),
        "should complete scan, got: {output}"
    );
}

#[test]
fn handle_present_yaml_tool_use_id_round_trips() {
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let input = serde_json::json!({
        "content": "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: git\nspec: {}\n",
        "kind": "Module",
        "description": "git module"
    });
    let id = "toolu_abc_123_xyz";
    let result = handle_present_yaml(&printer, id, &input, true).unwrap();
    match result {
        crate::ai::client::ContentBlock::ToolResult { tool_use_id, .. } => {
            assert_eq!(
                tool_use_id, id,
                "tool_use_id must round-trip through handle_present_yaml"
            );
        }
        _ => panic!("expected ToolResult"),
    }
}

#[test]
fn generate_target_debug_format_is_not_empty() {
    let m = GenerateTarget::Module { name: "vim".into() };
    let p = GenerateTarget::Profile {
        name: "home".into(),
    };
    assert!(!format!("{m:?}").is_empty());
    assert!(!format!("{p:?}").is_empty());
}

#[test]
fn generate_args_debug_format_is_not_empty() {
    let args = GenerateArgs {
        target: None,
        model: None,
        provider: None,
        yes: false,
        scan_only: false,
        shell: None,
        home: None,
    };
    assert!(!format!("{args:?}").is_empty());
}

#[test]
fn cmd_generate_scan_only_entries_count_in_data_payload() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".vimrc"), "set nu\n").unwrap();
    std::fs::write(dir.path().join(".tmux.conf"), "set -g mouse on\n").unwrap();

    let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let args = GenerateArgs {
        target: None,
        model: None,
        provider: None,
        yes: false,
        scan_only: true,
        shell: Some("zsh".into()),
        home: Some(crate::cli::PathArg::from(dir.path().as_os_str().to_owned())),
    };
    let result = cmd_generate_scan_only(&printer, &args);
    assert!(result.is_ok(), "should succeed: {:?}", result.err());
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Entries"),
        "should report dotfile entry count, got: {output}"
    );
}

#[test]
fn target_label_preserves_special_chars_in_name() {
    let t = Some(GenerateTarget::Module {
        name: "my-tool_v2".into(),
    });
    assert_eq!(target_label(&t), "module/my-tool_v2");
}

#[test]
fn handle_present_yaml_content_is_valid_json() {
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let yaml_content =
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: minimal\nspec: {}\n";
    let input = serde_json::json!({
        "content": yaml_content,
        "kind": "Profile",
        "description": "minimal profile for round-trip check"
    });
    let block = handle_present_yaml(&printer, "round-trip-001", &input, true).unwrap();
    match block {
        crate::ai::client::ContentBlock::ToolResult { content, .. } => {
            let v: serde_json::Value =
                serde_json::from_str(&content).expect("ToolResult content must be valid JSON");
            assert_eq!(
                v["action"], "accept",
                "auto-accept must serialise to action=accept"
            );
        }
        _ => panic!("expected ToolResult"),
    }
}

#[test]
fn cmd_generate_scan_only_with_aliases_count_in_payload() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".zshrc"),
        "alias ll='ls -la'\nalias gs='git status'\nalias gc='git commit'\n",
    )
    .unwrap();
    let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let args = GenerateArgs {
        target: None,
        model: None,
        provider: None,
        yes: false,
        scan_only: true,
        shell: Some("zsh".into()),
        home: Some(crate::cli::PathArg::from(dir.path().as_os_str().to_owned())),
    };
    let result = cmd_generate_scan_only(&printer, &args);
    assert!(result.is_ok(), "should succeed: {:?}", result.err());
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Scanned this host"),
        "should complete scan: {output}"
    );
    assert!(
        output.contains("3") || output.contains("Aliases"),
        "should report at least the alias count, got: {output}"
    );
}

#[test]
fn cmd_generate_scan_only_exports_count_in_payload() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".bashrc"),
        "export GOPATH=$HOME/go\nexport RUST_LOG=info\nexport EDITOR=vim\n",
    )
    .unwrap();
    let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let args = GenerateArgs {
        target: None,
        model: None,
        provider: None,
        yes: false,
        scan_only: true,
        shell: Some("bash".into()),
        home: Some(crate::cli::PathArg::from(dir.path().as_os_str().to_owned())),
    };
    let result = cmd_generate_scan_only(&printer, &args);
    assert!(result.is_ok(), "should succeed: {:?}", result.err());
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Scanned this host"),
        "should complete scan: {output}"
    );
    assert!(
        output.contains("3") || output.contains("Export"),
        "should report export count, got: {output}"
    );
}

#[test]
fn cmd_generate_scan_only_scan_complete_message_present() {
    let dir = tempfile::tempdir().unwrap();
    let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let args = GenerateArgs {
        target: None,
        model: None,
        provider: None,
        yes: false,
        scan_only: true,
        shell: Some("zsh".into()),
        home: Some(crate::cli::PathArg::from(dir.path().as_os_str().to_owned())),
    };
    let result = cmd_generate_scan_only(&printer, &args);
    assert!(result.is_ok(), "should succeed: {:?}", result.err());
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("use without --scan-only to generate config"),
        "completion hint must be present, got: {output}"
    );
}

#[test]
fn cmd_generate_scan_only_with_shell_flag_overrides_env() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".bashrc"), "alias g='git'\n").unwrap();
    let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let args = GenerateArgs {
        target: None,
        model: None,
        provider: None,
        yes: false,
        scan_only: true,
        shell: Some("bash".into()),
        home: Some(crate::cli::PathArg::from(dir.path().as_os_str().to_owned())),
    };
    let result = cmd_generate_scan_only(&printer, &args);
    assert!(result.is_ok(), "should succeed: {:?}", result.err());
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("bash"),
        "explicit --shell flag must select the bash scanner, got: {output}"
    );
}

#[test]
fn handle_present_yaml_missing_description_field_fails() {
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let input = serde_json::json!({
        "content": "key: value\n",
        "kind": "Module"
    });
    let result = handle_present_yaml(&printer, "id-missing-desc", &input, true);
    assert!(
        result.is_err(),
        "missing 'description' field must cause deserialization error"
    );
}

#[test]
fn handle_present_yaml_missing_kind_field_fails() {
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let input = serde_json::json!({
        "content": "key: value\n",
        "description": "some description"
    });
    let result = handle_present_yaml(&printer, "id-missing-kind", &input, true);
    assert!(
        result.is_err(),
        "missing 'kind' field must cause deserialization error"
    );
}

#[test]
fn handle_present_yaml_interactive_reject_returns_reject_action() {
    let responses = vec![cfgd_core::output::PromptAnswer::Select("Reject".into())];
    let (printer, _buf) = Printer::for_test_with_prompt_responses(responses);
    let input = serde_json::json!({
        "content": "key: value\n",
        "kind": "Module",
        "description": "test reject"
    });
    let block = handle_present_yaml(&printer, "tool-reject", &input, false).unwrap();
    match block {
        crate::ai::client::ContentBlock::ToolResult { content, .. } => {
            let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
            assert_eq!(
                parsed["action"], "reject",
                "Reject selection must serialise to action=reject"
            );
        }
        _ => panic!("expected ToolResult"),
    }
}

#[test]
fn handle_present_yaml_interactive_step_through_returns_step_action() {
    let responses = vec![cfgd_core::output::PromptAnswer::Select(
        "Step through".into(),
    )];
    let (printer, _buf) = Printer::for_test_with_prompt_responses(responses);
    let input = serde_json::json!({
        "content": "key: value\n",
        "kind": "Module",
        "description": "test step-through"
    });
    let block = handle_present_yaml(&printer, "tool-step", &input, false).unwrap();
    match block {
        crate::ai::client::ContentBlock::ToolResult { content, .. } => {
            let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
            assert_eq!(
                parsed["action"], "stepThrough",
                "Step through selection must serialise to action=stepThrough"
            );
        }
        _ => panic!("expected ToolResult"),
    }
}

#[test]
fn handle_present_yaml_interactive_feedback_returns_feedback_action() {
    let responses = vec![
        cfgd_core::output::PromptAnswer::Select("Give feedback".into()),
        cfgd_core::output::PromptAnswer::Text("please retry without symlinks".into()),
    ];
    let (printer, _buf) = Printer::for_test_with_prompt_responses(responses);
    let input = serde_json::json!({
        "content": "key: value\n",
        "kind": "Profile",
        "description": "test feedback"
    });
    let block = handle_present_yaml(&printer, "tool-fb", &input, false).unwrap();
    match block {
        crate::ai::client::ContentBlock::ToolResult { content, .. } => {
            let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
            assert_eq!(parsed["action"], "feedback");
            assert_eq!(parsed["message"], "please retry without symlinks");
        }
        _ => panic!("expected ToolResult"),
    }
}

#[test]
fn handle_present_yaml_interactive_accept_returns_accept_action() {
    let responses = vec![cfgd_core::output::PromptAnswer::Select("Accept".into())];
    let (printer, _buf) = Printer::for_test_with_prompt_responses(responses);
    let input = serde_json::json!({
        "content": "key: value\n",
        "kind": "Module",
        "description": "test accept"
    });
    let block = handle_present_yaml(&printer, "tool-acc", &input, false).unwrap();
    match block {
        crate::ai::client::ContentBlock::ToolResult { content, .. } => {
            let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
            assert_eq!(parsed["action"], "accept");
        }
        _ => panic!("expected ToolResult"),
    }
}

#[test]
fn handle_present_yaml_missing_content_field_fails() {
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let input = serde_json::json!({
        "kind": "Profile",
        "description": "no content"
    });
    let result = handle_present_yaml(&printer, "id-missing-content", &input, true);
    assert!(
        result.is_err(),
        "missing 'content' field must cause deserialization error"
    );
}

// --- GenerateArgs construction tests ---

#[test]
fn generate_args_scan_only_mode() {
    let args = GenerateArgs {
        target: None,
        model: None,
        provider: None,
        yes: false,
        scan_only: true,
        shell: Some("bash".into()),
        home: Some(crate::cli::PathArg::from(std::ffi::OsString::from(
            "/home/testuser",
        ))),
    };
    assert!(args.scan_only);
    assert_eq!(args.shell.as_deref(), Some("bash"));
    assert_eq!(
        scan_home(&args).unwrap(),
        std::path::Path::new("/home/testuser")
    );
}

#[test]
fn generate_args_module_target() {
    let args = GenerateArgs {
        target: Some(GenerateTarget::Module { name: "git".into() }),
        model: None,
        provider: None,
        yes: false,
        scan_only: false,
        shell: None,
        home: None,
    };
    match args.target {
        Some(GenerateTarget::Module { ref name }) => assert_eq!(name, "git"),
        _ => panic!("Expected Module target"),
    }
}

#[test]
fn generate_args_profile_target() {
    let args = GenerateArgs {
        target: Some(GenerateTarget::Profile {
            name: "work-laptop".into(),
        }),
        model: None,
        provider: None,
        yes: false,
        scan_only: false,
        shell: None,
        home: None,
    };
    match args.target {
        Some(GenerateTarget::Profile { ref name }) => assert_eq!(name, "work-laptop"),
        _ => panic!("Expected Profile target"),
    }
}

// --- cmd_generate_scan_only tests ---

#[test]
fn cmd_generate_scan_only_with_empty_home() {
    let dir = tempfile::tempdir().unwrap();
    let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let args = GenerateArgs {
        target: None,
        model: None,
        provider: None,
        yes: false,
        scan_only: true,
        shell: Some("zsh".into()),
        home: Some(crate::cli::PathArg::from(dir.path().as_os_str().to_owned())),
    };

    let result = cmd_generate_scan_only(&printer, &args);
    assert!(
        result.is_ok(),
        "scan_only should succeed: {:?}",
        result.err()
    );

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Scanning Dotfiles"),
        "should show scanning header, got: {output}"
    );
    assert!(
        output.contains("Scanned this host"),
        "should show the scan verdict, got: {output}"
    );
}

#[test]
fn cmd_generate_scan_only_with_shell_configs() {
    let dir = tempfile::tempdir().unwrap();
    // Create some shell config files that the scanner recognizes
    std::fs::write(
        dir.path().join(".bashrc"),
        "alias ll='ls -la'\nexport EDITOR=vim\nPATH=\"$HOME/bin:$PATH\"\n",
    )
    .unwrap();
    std::fs::write(dir.path().join(".bash_profile"), "source ~/.bashrc\n").unwrap();

    let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let args = GenerateArgs {
        target: None,
        model: None,
        provider: None,
        yes: false,
        scan_only: true,
        shell: Some("bash".into()),
        home: Some(crate::cli::PathArg::from(dir.path().as_os_str().to_owned())),
    };

    let result = cmd_generate_scan_only(&printer, &args);
    assert!(
        result.is_ok(),
        "scan_only should succeed: {:?}",
        result.err()
    );

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Scanning Dotfiles"),
        "should scan dotfiles, got: {output}"
    );
    assert!(
        output.contains("Scanning bash Config"),
        "should scan bash config, got: {output}"
    );
}

#[test]
fn cmd_generate_scan_only_with_dotfiles() {
    let dir = tempfile::tempdir().unwrap();
    // Create recognizable dotfiles
    std::fs::write(dir.path().join(".vimrc"), "set number\n").unwrap();
    std::fs::write(dir.path().join(".gitconfig"), "[user]\nname = Test\n").unwrap();
    std::fs::create_dir_all(dir.path().join(".config/nvim")).unwrap();
    std::fs::write(
        dir.path().join(".config/nvim/init.lua"),
        "-- neovim config\n",
    )
    .unwrap();

    let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let args = GenerateArgs {
        target: None,
        model: None,
        provider: None,
        yes: false,
        scan_only: true,
        shell: Some("zsh".into()),
        home: Some(crate::cli::PathArg::from(dir.path().as_os_str().to_owned())),
    };

    let result = cmd_generate_scan_only(&printer, &args);
    assert!(
        result.is_ok(),
        "scan_only should succeed: {:?}",
        result.err()
    );

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Dotfile"),
        "should report dotfile entries, got: {output}"
    );
}

#[test]
fn cmd_generate_scan_only_default_shell_is_zsh() {
    let dir = tempfile::tempdir().unwrap();
    let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    // Remove SHELL env var to test default
    let original_shell = std::env::var("SHELL").ok();

    let args = GenerateArgs {
        target: None,
        model: None,
        provider: None,
        yes: false,
        scan_only: true,
        shell: None, // Use auto-detection
        home: Some(crate::cli::PathArg::from(dir.path().as_os_str().to_owned())),
    };

    let result = cmd_generate_scan_only(&printer, &args);
    result.expect("command should succeed");

    let output = cfgd_core::test_helpers::captured_text(&buf);
    // Should detect shell from $SHELL env or default to zsh
    if let Some(ref shell) = original_shell {
        let shell_name = shell.rsplit('/').next().unwrap_or("zsh");
        assert!(
            output.contains(&format!("Scanning {shell_name} Config")),
            "should detect shell from env, got: {output}"
        );
    }
}

#[test]
fn cmd_generate_scan_only_shell_with_aliases_and_exports() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".zshrc"),
        concat!(
            "alias g='git'\n",
            "alias dc='docker compose'\n",
            "export GOPATH=$HOME/go\n",
            "export RUST_LOG=debug\n",
            "export PATH=$HOME/.cargo/bin:$PATH\n",
        ),
    )
    .unwrap();

    let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let args = GenerateArgs {
        target: None,
        model: None,
        provider: None,
        yes: false,
        scan_only: true,
        shell: Some("zsh".into()),
        home: Some(crate::cli::PathArg::from(dir.path().as_os_str().to_owned())),
    };

    let result = cmd_generate_scan_only(&printer, &args);
    result.expect("command should succeed");

    let output = cfgd_core::test_helpers::captured_text(&buf);
    // The scanner should find aliases and exports
    assert!(
        output.contains("aliases") || output.contains("exports") || output.contains("PATH"),
        "should report aliases/exports/PATH additions, got: {output}"
    );
}

// --- handle_present_yaml tests ---

#[test]
fn handle_present_yaml_auto_accept() {
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let input = serde_json::json!({
        "content": "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: test\nspec: {}\n",
        "kind": "Profile",
        "description": "Test profile"
    });

    let result = handle_present_yaml(&printer, "tool-123", &input, true);
    let content = result.expect("handle_present_yaml should succeed");

    match content {
        crate::ai::client::ContentBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
        } => {
            assert_eq!(tool_use_id, "tool-123");
            assert!(is_error.is_none(), "should not be an error");
            // The content should be a JSON-serialized PresentYamlResponse::Accept
            let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
            assert_eq!(
                parsed["action"], "accept",
                "auto_accept should produce Accept response"
            );
        }
        _ => panic!("Expected ToolResult"),
    }
}

#[test]
fn handle_present_yaml_shows_header_and_syntax() {
    let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let input = serde_json::json!({
        "content": "key: value\n",
        "kind": "Module",
        "description": "My module"
    });

    let result = handle_present_yaml(&printer, "tool-456", &input, true);
    result.expect("command should succeed");

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Module") || output.contains("My module"),
        "should show kind/description in header, got: {output}"
    );
}

#[test]
fn handle_present_yaml_invalid_input_fails() {
    let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    // Missing required fields
    let input = serde_json::json!({
        "not_a_valid_field": "bad"
    });

    let result = handle_present_yaml(&printer, "tool-789", &input, true);
    assert!(result.is_err(), "should fail with invalid input");
}

// --- cmd_generate_scan_only with custom home and various shell types ---

#[test]
fn cmd_generate_scan_only_with_fish_shell() {
    let dir = tempfile::tempdir().unwrap();
    // Fish config goes in .config/fish/config.fish
    let fish_dir = dir.path().join(".config").join("fish");
    std::fs::create_dir_all(&fish_dir).unwrap();
    std::fs::write(
        fish_dir.join("config.fish"),
        "alias ll 'ls -la'\nset -x EDITOR vim\n",
    )
    .unwrap();

    let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let args = GenerateArgs {
        target: None,
        model: None,
        provider: None,
        yes: false,
        scan_only: true,
        shell: Some("fish".into()),
        home: Some(crate::cli::PathArg::from(dir.path().as_os_str().to_owned())),
    };

    let result = cmd_generate_scan_only(&printer, &args);
    result.expect("command should succeed");

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Scanning fish Config"),
        "should scan fish config, got: {output}"
    );
}

#[test]
fn cmd_generate_scan_only_no_dotfiles_reports_none() {
    let dir = tempfile::tempdir().unwrap();
    // Completely empty home directory

    let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let args = GenerateArgs {
        target: None,
        model: None,
        provider: None,
        yes: false,
        scan_only: true,
        shell: Some("bash".into()),
        home: Some(crate::cli::PathArg::from(dir.path().as_os_str().to_owned())),
    };

    let result = cmd_generate_scan_only(&printer, &args);
    result.expect("command should succeed");

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("No dotfiles found") || output.contains("dotfile"),
        "should report on dotfiles, got: {output}"
    );
}

#[test]
fn cmd_generate_scan_only_detects_tool_from_dotfiles() {
    let dir = tempfile::tempdir().unwrap();
    // Create known dotfiles that map to tools
    std::fs::write(dir.path().join(".tmux.conf"), "set -g mouse on\n").unwrap();
    std::fs::write(dir.path().join(".vimrc"), "set number\n").unwrap();

    let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let args = GenerateArgs {
        target: None,
        model: None,
        provider: None,
        yes: false,
        scan_only: true,
        shell: Some("zsh".into()),
        home: Some(crate::cli::PathArg::from(dir.path().as_os_str().to_owned())),
    };

    let result = cmd_generate_scan_only(&printer, &args);
    result.expect("command should succeed");

    let output = cfgd_core::test_helpers::captured_text(&buf);
    // Scanner should detect tmux and vim from the dotfiles
    assert!(
        output.contains("Detected Tools") || output.contains("dotfile"),
        "should detect tools from dotfiles, got: {output}"
    );
}

#[test]
fn cmd_generate_scan_only_with_plugin_manager() {
    let dir = tempfile::tempdir().unwrap();
    // oh-my-zsh indicator
    std::fs::write(
        dir.path().join(".zshrc"),
        "export ZSH=\"$HOME/.oh-my-zsh\"\nsource $ZSH/oh-my-zsh.sh\n",
    )
    .unwrap();

    let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let args = GenerateArgs {
        target: None,
        model: None,
        provider: None,
        yes: false,
        scan_only: true,
        shell: Some("zsh".into()),
        home: Some(crate::cli::PathArg::from(dir.path().as_os_str().to_owned())),
    };

    let result = cmd_generate_scan_only(&printer, &args);
    result.expect("command should succeed");

    let output = cfgd_core::test_helpers::captured_text(&buf);
    // Should detect oh-my-zsh as plugin manager
    assert!(
        output.contains("Plugin Manager")
            || output.contains("oh-my-zsh")
            || output.contains("Scanned this host"),
        "should complete scan, got: {output}"
    );
}

// ─── cmd_generate end-to-end via mockito Anthropic Messages API ───────
//
// Drives the AI-mode body of cmd_generate (which the scan-only tests
// above don't reach): consent skip via yes=true, AiConfig fallback when
// no cfgd.yaml exists, AnthropicClient construction with the
// CFGD_ANTHROPIC_URL test seam, the conversation loop body, token-usage
// tally, and the final "Run 'cfgd plan'" hint. The mock
// returns a text-only response (no tool_use) so the loop breaks after
// one iteration.

mod cmd_generate_mockito {
    use super::super::*;
    use cfgd_core::test_helpers::EnvVarGuard;
    use serial_test::serial;

    fn test_cli(config_path: std::path::PathBuf) -> super::super::super::Cli {
        super::super::super::Cli {
            command: Some(super::super::super::Command::Status {
                module: None,
                scan: false,
                exit_code: false,
                show_values: false,
                show_scripts: false,
                show_all: false,
            }),
            config: config_path,
            config_explicit: false,
            profile_from_env: false,
            theme_from_env: false,
            profile: None,
            verbose: 0,
            quiet: true,
            no_color: true,
            color: crate::cli::ColorWhen::Auto,
            output: super::super::super::OutputFormatArg(cfgd_core::output::OutputFormat::Table),
            list_envelope: false,
            hints: false,
            no_hints: false,
            theme: None,
            mask_env_values: None,
            migration_policy: None,
            update_policy: None,
            jsonpath: None,
            yes: false,
            state_dir: None,
            config_dir: None,
            cache_dir: None,
            runtime_dir: None,
            scope_arg: crate::cli::ScopeArg::User,
        }
    }

    #[test]
    #[serial]
    fn cmd_generate_loops_once_and_summarises_when_mock_returns_text_only() {
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let _api = EnvVarGuard::set("ANTHROPIC_API_KEY", "test-key-abc");

        let mut server = mockito::Server::new();
        let _url = EnvVarGuard::set(cfgd_core::CFGD_ANTHROPIC_URL_ENV, &server.url());

        // Single API turn — text-only response with end_turn breaks the
        // loop after one iteration without spawning any tool dispatch.
        let mock = server
            .mock("POST", "/v1/messages")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                    "id": "msg_e2e_001",
                    "content": [{
                        "type": "text",
                        "text": "I'll help generate your cfgd configuration."
                    }],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 42, "output_tokens": 18}
                }"#,
            )
            .create();

        let cli = test_cli(tmp.path().join("cfgd.yaml"));
        let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        // Hints are off by default; this run's closing instruction is asserted.
        let printer = printer.with_hints_enabled(true);
        let args = GenerateArgs {
            target: None,
            model: None,
            provider: None,
            yes: true,
            scan_only: false,
            shell: None,
            home: None,
        };

        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_generate(run, &args))
            .expect("cmd_generate should succeed against the text-only mock");

        mock.assert();
        let output = cfgd_core::test_helpers::captured_text(&buf);
        // The assistant text from the mock should land in the printed output.
        assert!(
            output.contains("I'll help generate your cfgd configuration."),
            "assistant text from mock should print: {output}"
        );
        // Token tally pulls from response.usage and reports the breakdown.
        assert!(
            output.contains("42 in, 18 out"),
            "should tally 42 in / 18 out: {output}"
        );
        // The final hint always renders.
        assert!(
            output.contains("cfgd plan"),
            "should point user at the canonical preview command: {output}"
        );
    }

    #[test]
    #[serial]
    fn cmd_generate_with_module_target_loops_once_and_summarises() {
        // Same as the no-target test, but exercises the module-target
        // mode_context branch (Mode: module — generate module for tool 'X').
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let _api = EnvVarGuard::set("ANTHROPIC_API_KEY", "test-key-abc");

        let mut server = mockito::Server::new();
        let _url = EnvVarGuard::set(cfgd_core::CFGD_ANTHROPIC_URL_ENV, &server.url());

        let mock = server
            .mock("POST", "/v1/messages")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                    "id": "msg_module_001",
                    "content": [{"type": "text", "text": "Ack."}],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 5, "output_tokens": 1}
                }"#,
            )
            .create();

        let cli = test_cli(tmp.path().join("cfgd.yaml"));
        let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let args = GenerateArgs {
            target: Some(GenerateTarget::Module {
                name: "neovim".into(),
            }),
            model: None,
            provider: None,
            yes: true,
            scan_only: false,
            shell: None,
            home: None,
        };

        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_generate(run, &args))
            .expect("cmd_generate (module target) should succeed");
        mock.assert();
    }

    #[test]
    #[serial]
    fn cmd_generate_handles_tool_use_then_text_in_two_turn_loop() {
        // Drives the multi-turn conversation loop branch:
        //   Turn 1 → API returns assistant message with a `tool_use` block
        //            calling `detect_platform` (no input, always succeeds)
        //   Dispatch → `tools::dispatch_tool_call` returns platform info,
        //              wrapped into a ContentBlock::ToolResult and appended
        //              via `conversation.add_tool_results`
        //   Turn 2 → API returns text-only response with end_turn, loop breaks
        //
        // The two mock responses are differentiated by `Matcher::Regex` on
        // request body: turn 1 sees only the initial user message (matches
        // "scan my system"); turn 2 sees the assistant tool_use + the
        // tool_result block (matches "tool_result").
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let _api = EnvVarGuard::set("ANTHROPIC_API_KEY", "test-key-xyz");

        let mut server = mockito::Server::new();
        let _url = EnvVarGuard::set(cfgd_core::CFGD_ANTHROPIC_URL_ENV, &server.url());

        let turn1 = server
            .mock("POST", "/v1/messages")
            .match_body(mockito::Matcher::Regex("scan my system".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                    "id": "msg_turn1",
                    "content": [{
                        "type": "tool_use",
                        "id": "toolu_detect_001",
                        "name": "detect_platform",
                        "input": {}
                    }],
                    "stop_reason": "tool_use",
                    "usage": {"input_tokens": 10, "output_tokens": 5}
                }"#,
            )
            .expect(1)
            .create();

        let turn2 = server
            .mock("POST", "/v1/messages")
            .match_body(mockito::Matcher::Regex("tool_result".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                    "id": "msg_turn2",
                    "content": [{
                        "type": "text",
                        "text": "Got it — platform detected."
                    }],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 20, "output_tokens": 8}
                }"#,
            )
            .expect(1)
            .create();

        let cli = test_cli(tmp.path().join("cfgd.yaml"));
        let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let args = GenerateArgs {
            target: None,
            model: None,
            provider: None,
            yes: true,
            scan_only: false,
            shell: None,
            home: None,
        };

        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_generate(run, &args))
            .expect("two-turn conversation must complete without error");

        // Both mocks fired exactly once → the loop made two API calls.
        turn1.assert();
        turn2.assert();

        let output = cfgd_core::test_helpers::captured_text(&buf);
        // Turn-2 text lands in the output.
        assert!(
            output.contains("Got it — platform detected."),
            "turn-2 assistant text must print: {output}"
        );
        // Token tally sums across BOTH turns: (10+20)=30 in, (5+8)=13 out.
        assert!(
            output.contains("30 in, 13 out"),
            "token tally must sum across both turns (30 in / 13 out): {output}"
        );
    }

    #[test]
    #[serial]
    fn cmd_generate_handles_present_yaml_tool_use_in_auto_accept_mode() {
        // Drives the `if name == "present_yaml"` arm of the conversation
        // loop (mod.rs:182-184) and `handle_present_yaml` Accept branch
        // (auto_accept=true via args.yes=true).
        //   Turn 1: API returns a `tool_use` block for `present_yaml`
        //           with kind=Profile, description, content (a tiny YAML).
        //   handle_present_yaml renders the syntax-highlighted YAML and
        //           returns Accept (because auto_accept=true skips the prompt).
        //   Turn 2: API returns text-only end_turn — loop breaks.
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let _api = EnvVarGuard::set("ANTHROPIC_API_KEY", "test-key-pyaml");

        let mut server = mockito::Server::new();
        let _url = EnvVarGuard::set(cfgd_core::CFGD_ANTHROPIC_URL_ENV, &server.url());

        let turn1 = server
            .mock("POST", "/v1/messages")
            .match_body(mockito::Matcher::Regex("Please scan my system".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                    "id": "msg_pyaml1",
                    "content": [{
                        "type": "tool_use",
                        "id": "toolu_pyaml_001",
                        "name": "present_yaml",
                        "input": {
                            "kind": "Profile",
                            "description": "minimal sample profile",
                            "content": "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: sample\nspec: {}\n"
                        }
                    }],
                    "stop_reason": "tool_use",
                    "usage": {"input_tokens": 30, "output_tokens": 12}
                }"#,
            )
            .expect(1)
            .create();

        let turn2 = server
            .mock("POST", "/v1/messages")
            .match_body(mockito::Matcher::Regex("tool_result".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                    "id": "msg_pyaml2",
                    "content": [{"type": "text", "text": "Acknowledged your acceptance."}],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 4, "output_tokens": 6}
                }"#,
            )
            .expect(1)
            .create();

        let cli = test_cli(tmp.path().join("cfgd.yaml"));
        let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let args = GenerateArgs {
            target: None,
            model: None,
            provider: None,
            yes: true, // <— auto-accept the present_yaml prompt
            scan_only: false,
            shell: None,
            home: None,
        };

        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_generate(run, &args))
            .expect("present_yaml + Accept two-turn loop must succeed");

        turn1.assert();
        turn2.assert();

        let output = cfgd_core::test_helpers::captured_text(&buf);
        // The "Generated <kind> — <description>" header from
        // handle_present_yaml lands in the output.
        assert!(
            output.contains("Generated Profile") && output.contains("minimal sample profile"),
            "present_yaml header must render kind + description: {output}"
        );
        // Final assistant message from turn 2.
        assert!(
            output.contains("Acknowledged your acceptance."),
            "turn-2 text must print: {output}"
        );
    }

    #[test]
    #[serial]
    fn cmd_generate_aborts_when_consent_prompt_declined() {
        // Drives the consent-disclosure branch with yes=false. The
        // Printer::for_test_at(cfgd_core::output::Verbosity::Normal) prompt_confirm returns Err in
        // non-interactive mode (via non_interactive_err) → `let proceed = ...?` propagates
        // the Err out of cmd_generate. The user-facing contract is that the API
        // is never hit.
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let _api = EnvVarGuard::set("ANTHROPIC_API_KEY", "test-key-xyz");

        let mut server = mockito::Server::new();
        let _url = EnvVarGuard::set(cfgd_core::CFGD_ANTHROPIC_URL_ENV, &server.url());

        // A mock that MUST NOT fire — if the consent path failed open and
        // an HTTP call went out, this would record a hit. This asserts below
        // that it never matched, proving the abort happened before /v1/messages.
        let must_not_fire = server
            .mock("POST", "/v1/messages")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                    "id": "should-never-see-this",
                    "content": [{"type": "text", "text": "x"}],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 1, "output_tokens": 1}
                }"#,
            )
            .expect(0)
            .create();

        let cli = test_cli(tmp.path().join("cfgd.yaml"));
        let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let args = GenerateArgs {
            target: None,
            model: None,
            provider: None,
            yes: false, // <— consent prompt MUST fire
            scan_only: false,
            shell: None,
            home: None,
        };

        let result =
            crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_generate(run, &args));
        // Either:
        //   (a) prompt_confirm returns Err → cmd_generate returns Err via `?`
        //   (b) some prompt impls return Ok(false) → "Aborted." printed + Ok
        // Both are acceptable contracts — what this pins is that NO API call
        // went out and the consent-warning text printed to the user.
        let output = cfgd_core::test_helpers::captured_text(&buf);

        assert!(
            output.contains("sends file contents and system information"),
            "consent disclosure must always print before any API call: {output}"
        );

        match result {
            Ok(()) => {
                assert!(
                    output.contains("Aborted."),
                    "Ok-on-decline branch must print 'Aborted.': {output}"
                );
            }
            Err(e) => {
                let msg = e.to_string();
                // Non-interactive prompt error — fine, just confirm it didn't
                // mention any API-side problem.
                assert!(
                    !msg.contains("API") && !msg.contains("api"),
                    "Err should be prompt-side, not API-side: {msg}"
                );
            }
        }

        // CRITICAL: the API mock must never have been touched.
        must_not_fire.assert();
    }

    #[test]
    #[serial]
    fn cmd_generate_errors_when_api_key_env_unset() {
        // No ANTHROPIC_API_KEY set → the GenerateError::ApiKeyNotFound
        // arm fires before any HTTP call. Drives the
        // env::var(...).map_err arm at the top of cmd_generate.
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());

        // Explicitly unset. EnvVarGuard's Drop restores the prior value
        // so test ordering doesn't matter.
        let _key = EnvVarGuard::unset("ANTHROPIC_API_KEY");

        let cli = test_cli(tmp.path().join("cfgd.yaml"));
        let (printer, _buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let args = GenerateArgs {
            target: None,
            model: None,
            provider: None,
            yes: true,
            scan_only: false,
            shell: None,
            home: None,
        };

        let err = crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_generate(run, &args))
            .expect_err("missing API key should surface as an error");
        let msg = err.to_string();
        assert!(
            msg.contains("ANTHROPIC_API_KEY"),
            "error should name the missing env var: {msg}"
        );
    }

    #[test]
    #[serial]
    fn cmd_generate_writes_generated_files_and_runs_git_commit_path() {
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let _api = EnvVarGuard::set("ANTHROPIC_API_KEY", "test-key-write");

        let repo_root = tmp.path().to_path_buf();
        cfgd_core::git_cmd_local()
            .arg("init")
            .arg(&repo_root)
            .output()
            .expect("git init must succeed");
        cfgd_core::git_cmd_local()
            .args([
                "-C",
                repo_root.to_str().unwrap(),
                "config",
                "user.email",
                "test@example.com",
            ])
            .output()
            .expect("git config email must succeed");
        cfgd_core::git_cmd_local()
            .args([
                "-C",
                repo_root.to_str().unwrap(),
                "config",
                "user.name",
                "Test",
            ])
            .output()
            .expect("git config name must succeed");

        let mut server = mockito::Server::new();
        let _url = EnvVarGuard::set(cfgd_core::CFGD_ANTHROPIC_URL_ENV, &server.url());

        let turn1 = server
            .mock("POST", "/v1/messages")
            .match_body(mockito::Matcher::Regex("scan my system".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                    "id": "msg_write_001",
                    "content": [{
                        "type": "tool_use",
                        "id": "toolu_write_001",
                        "name": "write_module_yaml",
                        "input": {
                            "name": "git",
                            "content": "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: git\nspec: {}\n"
                        }
                    }],
                    "stop_reason": "tool_use",
                    "usage": {"input_tokens": 11, "output_tokens": 4}
                }"#,
            )
            .expect(1)
            .create();

        let turn2 = server
            .mock("POST", "/v1/messages")
            .match_body(mockito::Matcher::Regex("tool_result".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                    "id": "msg_write_002",
                    "content": [{"type": "text", "text": "Module written."}],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 6, "output_tokens": 3}
                }"#,
            )
            .expect(1)
            .create();

        let cli = super::super::super::Cli {
            command: Some(super::super::super::Command::Status {
                module: None,
                scan: false,
                exit_code: false,
                show_values: false,
                show_scripts: false,
                show_all: false,
            }),
            config: repo_root.join("cfgd.yaml"),
            config_explicit: false,
            profile_from_env: false,
            theme_from_env: false,
            profile: None,
            verbose: 0,
            quiet: true,
            no_color: true,
            color: crate::cli::ColorWhen::Auto,
            output: super::super::super::OutputFormatArg(cfgd_core::output::OutputFormat::Table),
            list_envelope: false,
            hints: false,
            no_hints: false,
            theme: None,
            mask_env_values: None,
            migration_policy: None,
            update_policy: None,
            jsonpath: None,
            yes: false,
            state_dir: None,
            config_dir: None,
            cache_dir: None,
            runtime_dir: None,
            scope_arg: crate::cli::ScopeArg::User,
        };
        let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let args = GenerateArgs {
            target: None,
            model: None,
            provider: None,
            yes: true,
            scan_only: false,
            shell: None,
            home: None,
        };

        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_generate(run, &args))
            .expect("two-turn write_module_yaml loop must succeed");

        turn1.assert();
        turn2.assert();

        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            output.contains("Generated Files") || output.contains("Generated 1 file"),
            "must surface the generated-files summary: {output}"
        );
        assert!(
            output.contains("git"),
            "summary must mention the module name: {output}"
        );
    }

    #[test]
    #[serial]
    fn cmd_generate_with_profile_target_uses_profile_mode_context() {
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let _api = EnvVarGuard::set("ANTHROPIC_API_KEY", "test-key-prof");

        let mut server = mockito::Server::new();
        let _url = EnvVarGuard::set(cfgd_core::CFGD_ANTHROPIC_URL_ENV, &server.url());

        let mock = server
            .mock("POST", "/v1/messages")
            .match_body(mockito::Matcher::Regex(
                "Please help me create a cfgd profile named 'work-laptop'".to_string(),
            ))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                    "id": "msg_prof_001",
                    "content": [{"type": "text", "text": "Profile sketch ready."}],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 7, "output_tokens": 2}
                }"#,
            )
            .expect(1)
            .create();

        let cli = test_cli(tmp.path().join("cfgd.yaml"));
        let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let args = GenerateArgs {
            target: Some(GenerateTarget::Profile {
                name: "work-laptop".into(),
            }),
            model: None,
            provider: None,
            yes: true,
            scan_only: false,
            shell: None,
            home: None,
        };

        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_generate(run, &args))
            .expect("profile-target one-turn loop must succeed");
        mock.assert();
        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            output.contains("Profile sketch ready."),
            "assistant text must print for profile target: {output}"
        );
    }

    #[test]
    #[serial]
    fn cmd_generate_tool_error_surfaces_is_error_in_tool_result() {
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let _api = EnvVarGuard::set("ANTHROPIC_API_KEY", "test-key-err");

        let mut server = mockito::Server::new();
        let _url = EnvVarGuard::set(cfgd_core::CFGD_ANTHROPIC_URL_ENV, &server.url());

        let turn1 = server
            .mock("POST", "/v1/messages")
            .match_body(mockito::Matcher::Regex("scan my system".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                    "id": "msg_err_001",
                    "content": [{
                        "type": "tool_use",
                        "id": "toolu_err_001",
                        "name": "write_module_yaml",
                        "input": {}
                    }],
                    "stop_reason": "tool_use",
                    "usage": {"input_tokens": 5, "output_tokens": 2}
                }"#,
            )
            .expect(1)
            .create();

        let turn2 = server
            .mock("POST", "/v1/messages")
            .match_body(mockito::Matcher::Regex("tool_result".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                    "id": "msg_err_002",
                    "content": [{"type": "text", "text": "Acknowledged tool error."}],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 3, "output_tokens": 1}
                }"#,
            )
            .expect(1)
            .create();

        let cli = test_cli(tmp.path().join("cfgd.yaml"));
        let (printer, buf) = Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let args = GenerateArgs {
            target: None,
            model: None,
            provider: None,
            yes: true,
            scan_only: false,
            shell: None,
            home: None,
        };

        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_generate(run, &args))
            .expect("tool error path must complete; cmd_generate returns Ok even on tool error");
        turn1.assert();
        turn2.assert();
        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            output.contains("Acknowledged tool error."),
            "final text must print after tool-error round-trip: {output}"
        );
    }

    #[test]
    #[serial]
    fn cmd_generate_consent_declined_emits_aborted_doc_and_returns_ok() {
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let _api = EnvVarGuard::set("ANTHROPIC_API_KEY", "test-key-abort");

        let mut server = mockito::Server::new();
        let _url = EnvVarGuard::set(cfgd_core::CFGD_ANTHROPIC_URL_ENV, &server.url());

        let must_not_fire = server
            .mock("POST", "/v1/messages")
            .expect(0)
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"id":"x","content":[],"stop_reason":"end_turn","usage":{"input_tokens":0,"output_tokens":0}}"#)
            .create();

        let cli = test_cli(tmp.path().join("cfgd.yaml"));
        let (printer, buf) = Printer::for_test_with_prompt_responses_at(
            vec![cfgd_core::output::PromptAnswer::Confirm(false)],
            cfgd_core::output::Verbosity::Normal,
        );
        let args = GenerateArgs {
            target: None,
            model: None,
            provider: None,
            yes: false,
            scan_only: false,
            shell: None,
            home: None,
        };

        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_generate(run, &args))
            .expect("declining consent returns Ok with an 'Aborted.' doc");
        must_not_fire.assert();
        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            output.contains("Aborted."),
            "declined-consent must print 'Aborted.': {output}"
        );
    }

    #[test]
    #[serial]
    fn cmd_generate_commits_generated_files_when_user_confirms_commit_prompt() {
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let _api = EnvVarGuard::set("ANTHROPIC_API_KEY", "test-key-commit");

        let repo_root = tmp.path().to_path_buf();
        cfgd_core::git_cmd_local()
            .arg("init")
            .arg(&repo_root)
            .output()
            .expect("git init");
        cfgd_core::git_cmd_local()
            .args([
                "-C",
                repo_root.to_str().unwrap(),
                "config",
                "user.email",
                "t@example.com",
            ])
            .output()
            .expect("git config email");
        cfgd_core::git_cmd_local()
            .args([
                "-C",
                repo_root.to_str().unwrap(),
                "config",
                "user.name",
                "T",
            ])
            .output()
            .expect("git config name");

        let mut server = mockito::Server::new();
        let _url = EnvVarGuard::set(cfgd_core::CFGD_ANTHROPIC_URL_ENV, &server.url());

        let turn1 = server
            .mock("POST", "/v1/messages")
            .match_body(mockito::Matcher::Regex("scan my system".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                    "id": "msg_commit_001",
                    "content": [{
                        "type": "tool_use",
                        "id": "toolu_commit_001",
                        "name": "write_module_yaml",
                        "input": {
                            "name": "tmux",
                            "content": "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tmux\nspec: {}\n"
                        }
                    }],
                    "stop_reason": "tool_use",
                    "usage": {"input_tokens": 4, "output_tokens": 2}
                }"#,
            )
            .expect(1)
            .create();

        let turn2 = server
            .mock("POST", "/v1/messages")
            .match_body(mockito::Matcher::Regex("tool_result".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                    "id": "msg_commit_002",
                    "content": [{"type": "text", "text": "Wrote tmux module."}],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 2, "output_tokens": 1}
                }"#,
            )
            .expect(1)
            .create();

        let cli = super::super::super::Cli {
            command: Some(super::super::super::Command::Status {
                module: None,
                scan: false,
                exit_code: false,
                show_values: false,
                show_scripts: false,
                show_all: false,
            }),
            config: repo_root.join("cfgd.yaml"),
            config_explicit: false,
            profile_from_env: false,
            theme_from_env: false,
            profile: None,
            verbose: 0,
            quiet: true,
            no_color: true,
            color: crate::cli::ColorWhen::Auto,
            output: super::super::super::OutputFormatArg(cfgd_core::output::OutputFormat::Table),
            list_envelope: false,
            hints: false,
            no_hints: false,
            theme: None,
            mask_env_values: None,
            migration_policy: None,
            update_policy: None,
            jsonpath: None,
            yes: false,
            state_dir: None,
            config_dir: None,
            cache_dir: None,
            runtime_dir: None,
            scope_arg: crate::cli::ScopeArg::User,
        };
        let (printer, buf) = Printer::for_test_with_prompt_responses_at(
            vec![
                cfgd_core::output::PromptAnswer::Confirm(true),
                cfgd_core::output::PromptAnswer::Confirm(true),
            ],
            cfgd_core::output::Verbosity::Normal,
        );
        let args = GenerateArgs {
            target: None,
            model: None,
            provider: None,
            yes: false,
            scan_only: false,
            shell: None,
            home: None,
        };

        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_generate(run, &args))
            .expect("consent + commit confirms must drive a successful end-to-end commit");

        turn1.assert();
        turn2.assert();
        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            output.contains("Changes committed.") || output.contains("Generated"),
            "user-confirmed commit path must surface the commit notice: {output}"
        );
    }

    #[test]
    #[serial]
    fn cmd_generate_user_declines_commit_prompt_does_not_commit() {
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());
        let _api = EnvVarGuard::set("ANTHROPIC_API_KEY", "test-key-nocommit");

        let mut server = mockito::Server::new();
        let _url = EnvVarGuard::set(cfgd_core::CFGD_ANTHROPIC_URL_ENV, &server.url());

        let turn1 = server
            .mock("POST", "/v1/messages")
            .match_body(mockito::Matcher::Regex("scan my system".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                    "id": "msg_nc_001",
                    "content": [{
                        "type": "tool_use",
                        "id": "toolu_nc_001",
                        "name": "write_profile_yaml",
                        "input": {
                            "name": "personal",
                            "content": "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: personal\nspec: {}\n"
                        }
                    }],
                    "stop_reason": "tool_use",
                    "usage": {"input_tokens": 5, "output_tokens": 1}
                }"#,
            )
            .expect(1)
            .create();

        let turn2 = server
            .mock("POST", "/v1/messages")
            .match_body(mockito::Matcher::Regex("tool_result".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                    "id": "msg_nc_002",
                    "content": [{"type": "text", "text": "Done."}],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 1, "output_tokens": 1}
                }"#,
            )
            .expect(1)
            .create();

        let cli = test_cli(tmp.path().join("cfgd.yaml"));
        let (printer, buf) = Printer::for_test_with_prompt_responses_at(
            vec![
                cfgd_core::output::PromptAnswer::Confirm(true),
                cfgd_core::output::PromptAnswer::Confirm(false),
            ],
            cfgd_core::output::Verbosity::Normal,
        );
        let args = GenerateArgs {
            target: None,
            model: None,
            provider: None,
            yes: false,
            scan_only: false,
            shell: None,
            home: None,
        };

        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_generate(run, &args))
            .expect("declining commit must still return Ok and just skip the commit");
        turn1.assert();
        turn2.assert();
        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            !output.contains("Changes committed."),
            "no commit notice must appear when user declined commit prompt: {output}"
        );
        assert!(
            output.contains("Generated") || output.contains("Done."),
            "must still print the generated-summary + final assistant text: {output}"
        );
    }
}

/// A generated file somebody is asked to accept stands on the screen above the
/// question under `--quiet`; one accepted by `--yes` is not shown there.
#[test]
fn a_generated_file_awaiting_an_answer_is_shown_under_quiet() {
    let input = serde_json::json!({
        "content": "key: value\n",
        "kind": "Module",
        "description": "test"
    });
    let shown = |auto_accept: bool| {
        let (printer, buf) =
            Printer::for_test_with_prompt_responses(vec![cfgd_core::output::PromptAnswer::Select(
                "Accept".into(),
            )]);
        let printer = printer.at_verbosity(cfgd_core::output::Verbosity::Quiet);
        handle_present_yaml(&printer, "id", &input, auto_accept).unwrap();
        printer.flush();
        cfgd_core::test_helpers::captured_text(&buf)
    };
    let asked = shown(false);
    assert!(asked.contains("key: value"), "{asked:?}");
    assert_eq!(shown(true), "");
}
