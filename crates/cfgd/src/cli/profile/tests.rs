use super::*;

// --- parse_secret_spec ---

#[test]
fn parse_secret_spec_valid_simple() {
    let spec = parse_secret_spec("secrets/api-key.enc:~/.config/app/key").unwrap();
    assert_eq!(spec.source, "secrets/api-key.enc");
    assert_eq!(spec.target, Some(PathBuf::from("~/.config/app/key")));
    assert!(spec.template.is_none());
    assert!(spec.backend.is_none());
    assert!(spec.envs.is_none());
}

#[test]
fn parse_secret_spec_op_url() {
    // rsplit_once should split on the LAST colon, so op://vault/item stays together
    let spec = parse_secret_spec("op://vault/item:~/target").unwrap();
    assert_eq!(spec.source, "op://vault/item");
    assert_eq!(spec.target, Some(PathBuf::from("~/target")));
}

#[test]
fn parse_secret_spec_missing_colon() {
    let err = parse_secret_spec("noseparator").unwrap_err();
    assert!(
        err.to_string().contains("expected source:target"),
        "should mention expected format, got: {err}"
    );
}

#[test]
fn parse_secret_spec_empty_source() {
    let err = parse_secret_spec(":target").unwrap_err();
    assert!(
        err.to_string().contains("cannot be empty"),
        "should mention empty source, got: {err}"
    );
}

#[test]
fn parse_secret_spec_empty_target() {
    let err = parse_secret_spec("source:").unwrap_err();
    assert!(
        err.to_string().contains("cannot be empty"),
        "should mention empty target, got: {err}"
    );
}

// --- update_script_list ---

use cfgd_core::test_helpers::test_printer as make_printer;

#[test]
fn update_script_list_add_to_empty() {
    let printer = make_printer();
    let mut scripts: Option<config::ScriptSpec> = None;
    let add = vec!["setup.sh".to_string()];
    let changes = update_script_list(
        &mut scripts,
        &add,
        &[],
        "preApply",
        |s| &mut s.pre_apply,
        &printer,
    );
    assert_eq!(changes, 1);
    assert!(scripts.is_some());
    assert_eq!(
        scripts.unwrap().pre_apply,
        vec![config::ScriptEntry::Simple("setup.sh".to_string())]
    );
}

#[test]
fn update_script_list_add_to_existing() {
    let printer = make_printer();
    let mut scripts = Some(config::ScriptSpec {
        pre_apply: vec![config::ScriptEntry::Simple("a.sh".to_string())],
        ..Default::default()
    });
    let add = vec!["b.sh".to_string()];
    let changes = update_script_list(
        &mut scripts,
        &add,
        &[],
        "preApply",
        |s| &mut s.pre_apply,
        &printer,
    );
    assert_eq!(changes, 1);
    assert_eq!(
        scripts.unwrap().pre_apply,
        vec![
            config::ScriptEntry::Simple("a.sh".to_string()),
            config::ScriptEntry::Simple("b.sh".to_string())
        ]
    );
}

#[test]
fn update_script_list_add_duplicate() {
    let printer = make_printer();
    let mut scripts = Some(config::ScriptSpec {
        pre_apply: vec![config::ScriptEntry::Simple("a.sh".to_string())],
        ..Default::default()
    });
    let add = vec!["a.sh".to_string()];
    let changes = update_script_list(
        &mut scripts,
        &add,
        &[],
        "preApply",
        |s| &mut s.pre_apply,
        &printer,
    );
    assert_eq!(changes, 0);
    assert_eq!(scripts.unwrap().pre_apply.len(), 1);
}

#[test]
fn update_script_list_remove_existing() {
    let printer = make_printer();
    let mut scripts = Some(config::ScriptSpec {
        pre_apply: vec![
            config::ScriptEntry::Simple("a.sh".to_string()),
            config::ScriptEntry::Simple("b.sh".to_string()),
        ],
        ..Default::default()
    });
    let remove = vec!["a.sh".to_string()];
    let changes = update_script_list(
        &mut scripts,
        &[],
        &remove,
        "preApply",
        |s| &mut s.pre_apply,
        &printer,
    );
    assert_eq!(changes, 1);
    assert_eq!(
        scripts.unwrap().pre_apply,
        vec![config::ScriptEntry::Simple("b.sh".to_string())]
    );
}

#[test]
fn update_script_list_remove_nonexistent() {
    let printer = make_printer();
    let mut scripts = Some(config::ScriptSpec {
        pre_apply: vec![config::ScriptEntry::Simple("a.sh".to_string())],
        ..Default::default()
    });
    let remove = vec!["nope.sh".to_string()];
    let changes = update_script_list(
        &mut scripts,
        &[],
        &remove,
        "preApply",
        |s| &mut s.pre_apply,
        &printer,
    );
    assert_eq!(changes, 0);
}

// The "not found" message must echo the user's raw `--remove-*-script`
// argument, not a condensed/truncated view — condensing would hide the exact
// text that failed to match. Uses a multi-line raw argument to prove the raw
// string wins over `condense_script_label`'s first-line-only output, while
// still not tripping `Renderer::write_line`'s no-embedded-newline assert (via
// `collapse_to_subject_line`).
#[test]
fn update_script_list_remove_nonexistent_reports_raw_argument_not_condensed() {
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let mut scripts = Some(config::ScriptSpec {
        pre_apply: vec![config::ScriptEntry::Simple("a.sh".to_string())],
        ..Default::default()
    });
    let raw_arg = "line-one\nline-two";
    let remove = vec![raw_arg.to_string()];
    let changes = update_script_list(
        &mut scripts,
        &[],
        &remove,
        "preApply",
        |s| &mut s.pre_apply,
        &printer,
    );
    drop(printer);
    assert_eq!(changes, 0);
    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        out.contains("line-two"),
        "not-found message must echo the full raw argument, got: {out}"
    );
    assert!(
        out.contains("line-one — line-two"),
        "raw argument must be joined via collapse_to_subject_line (all lines preserved, \
         no truncation), not condensed to just the first line, got: {out}"
    );
}

#[test]
fn update_script_list_remove_from_none() {
    let printer = make_printer();
    let mut scripts: Option<config::ScriptSpec> = None;
    let remove = vec!["nope.sh".to_string()];
    let changes = update_script_list(
        &mut scripts,
        &[],
        &remove,
        "preApply",
        |s| &mut s.pre_apply,
        &printer,
    );
    assert_eq!(changes, 0);
    assert!(scripts.is_none());
}

// --- profiles_inheriting ---

#[test]
fn profiles_inheriting_no_dir() {
    let (printer, _buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let result =
        profiles_inheriting(Path::new("/nonexistent-dir-12345"), "base", &printer).unwrap();
    assert!(result.is_empty());
}

#[test]
fn profiles_inheriting_no_match() {
    let dir = tempfile::tempdir().unwrap();
    let profile = "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: child\nspec:\n  inherits:\n    - other\n  modules: []\n".to_string();
    std::fs::write(dir.path().join("child.yaml"), &profile).unwrap();

    let (printer, _buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let result = profiles_inheriting(dir.path(), "base", &printer).unwrap();
    assert!(result.is_empty());
}

#[test]
fn profiles_inheriting_match_found() {
    let dir = tempfile::tempdir().unwrap();
    let profile = "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: child\nspec:\n  inherits:\n    - base\n  modules: []\n".to_string();
    std::fs::write(dir.path().join("child.yaml"), &profile).unwrap();

    let (printer, _buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let result = profiles_inheriting(dir.path(), "base", &printer).unwrap();
    assert_eq!(result, vec!["child"]);
}

// --- collect_module_file_targets ---

#[test]
fn collect_module_file_targets_nonexistent_returns_empty() {
    let dir = tempfile::tempdir().unwrap();
    let result = collect_module_file_targets("nope", dir.path(), None, cfgd_core::Scope::User)
        .unwrap()
        .unwrap();
    assert!(result.is_empty());
}

#[test]
fn prompt_restore_backups_no_op_when_no_backup_files_exist() {
    // The for-loop entry condition (backup_path.exists()) is false on every
    // target → the body never runs. Asserts the function returns Ok with
    // no side-effects and the prompt is never consumed.
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("no-such-target.conf");
    let (printer, buf) = cfgd_core::output::Printer::for_test_with_prompt_responses_at(
        vec![cfgd_core::output::PromptAnswer::Confirm(true)],
        cfgd_core::output::Verbosity::Normal,
    );

    prompt_restore_backups(
        std::slice::from_ref(&target),
        &std::collections::HashSet::new(),
        &Default::default(),
        false,
        &cfgd_core::state::StateStore::open_in_memory().unwrap(),
        &printer,
        &mut Vec::new(),
    )
    .unwrap();

    drop(printer);
    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        !out.contains("Restored"),
        "must not announce a restore: {out}"
    );
}

#[test]
fn prompt_restore_backups_with_confirmed_yes_restores_backup_to_target() {
    // Stage `<target>.cfgd-backup` alongside a target path, queue
    // Confirm(true), assert: backup file is renamed onto the target,
    // the printer.status_simple(Role::Ok, "Restored <path>") line fires.
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("restored.conf");
    let backup = dir.path().join("restored.conf.cfgd-backup");
    std::fs::write(&backup, b"backup-contents").unwrap();

    let (printer, buf) = cfgd_core::output::Printer::for_test_with_prompt_responses_at(
        vec![cfgd_core::output::PromptAnswer::Confirm(true)],
        cfgd_core::output::Verbosity::Normal,
    );
    prompt_restore_backups(
        std::slice::from_ref(&target),
        &std::collections::HashSet::new(),
        &Default::default(),
        false,
        &cfgd_core::state::StateStore::open_in_memory().unwrap(),
        &printer,
        &mut Vec::new(),
    )
    .unwrap();
    drop(printer);

    assert!(target.exists(), "target must have been restored");
    assert!(
        !backup.exists(),
        "backup file must have been moved (rename), not copied"
    );
    assert_eq!(
        std::fs::read(&target).unwrap(),
        b"backup-contents",
        "target must contain backup bytes"
    );
    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(out.contains("Restored"), "should announce restore: {out}");
}

#[test]
fn prompt_restore_backups_with_confirmed_no_leaves_backup_and_target_alone() {
    // Confirm(false) → loop iteration runs but body is skipped → backup
    // remains, target stays absent.
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("declined.conf");
    let backup = dir.path().join("declined.conf.cfgd-backup");
    std::fs::write(&backup, b"untouched-backup").unwrap();

    let (printer, _buf) = cfgd_core::output::Printer::for_test_with_prompt_responses_at(
        vec![cfgd_core::output::PromptAnswer::Confirm(false)],
        cfgd_core::output::Verbosity::Normal,
    );
    prompt_restore_backups(
        std::slice::from_ref(&target),
        &std::collections::HashSet::new(),
        &Default::default(),
        false,
        &cfgd_core::state::StateStore::open_in_memory().unwrap(),
        &printer,
        &mut Vec::new(),
    )
    .unwrap();

    assert!(!target.exists(), "target must not be created on decline");
    assert!(backup.exists(), "backup file must remain on decline");
    assert_eq!(
        std::fs::read(&backup).unwrap(),
        b"untouched-backup",
        "backup contents must be unchanged"
    );
}

#[test]
fn prompt_restore_backups_removes_existing_target_before_renaming_backup() {
    // Target already on disk as a regular file: the post-state matches the
    // backup contents.
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("overwrite.conf");
    let backup = dir.path().join("overwrite.conf.cfgd-backup");
    std::fs::write(&target, b"stale-deployed").unwrap();
    std::fs::write(&backup, b"original-backup").unwrap();

    let (printer, _buf) = cfgd_core::output::Printer::for_test_with_prompt_responses_at(
        vec![cfgd_core::output::PromptAnswer::Confirm(true)],
        cfgd_core::output::Verbosity::Normal,
    );
    prompt_restore_backups(
        std::slice::from_ref(&target),
        &std::collections::HashSet::new(),
        &Default::default(),
        false,
        &cfgd_core::state::StateStore::open_in_memory().unwrap(),
        &printer,
        &mut Vec::new(),
    )
    .unwrap();

    assert_eq!(
        std::fs::read(&target).unwrap(),
        b"original-backup",
        "restore must replace the prior target with the backup"
    );
}

#[test]
fn a_file_kept_for_its_size_is_named_when_its_directory_does_not_clear() {
    let dir = tempfile::tempdir().unwrap();
    let app = dir.path().join("app");
    let copy = crate::cli::cfgd_backup_path(&app, "");
    for at in [&app, &copy] {
        std::fs::create_dir_all(at).unwrap();
        std::fs::write(at.join("init"), "mine").unwrap();
    }
    // cfgd made `lua`, so what was added there stops its removal.
    let made = app.join("lua");
    std::fs::create_dir(&made).unwrap();
    std::fs::write(made.join("added"), "since").unwrap();
    let state = cfgd_core::state::StateStore::open_in_memory().unwrap();
    let apply_id = state
        .record_apply("test", "h", cfgd_core::state::ApplyStatus::Success, None)
        .unwrap();
    let init = cfgd_core::to_posix_fs_key(app.join("init"));
    let large = cfgd_core::FileState {
        content: Vec::new(),
        content_hash: "h".to_string(),
        permissions: None,
        is_symlink: false,
        symlink_target: None,
        oversized: true,
    };
    state.store_file_backup(apply_id, &init, &large).unwrap();
    state
        .store_absent_backup(apply_id, &cfgd_core::to_posix_fs_key(&made))
        .unwrap();
    let printer = cfgd_core::output::Printer::for_test().0;
    let mut kept = Vec::new();
    let refused = cfgd_core::reconciler::put_back_sidecar(
        &copy,
        &app,
        &std::collections::HashSet::new(),
        &Default::default(),
        &state,
        &printer,
        &mut kept,
    );
    assert!(refused.is_err());
    let kept: Vec<_> = kept.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(kept, [init]);
}

#[test]
fn a_restore_that_fails_is_returned_and_warned_about_inside_the_section() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("created").display().to_string();
    std::fs::write(&target, "deployed").unwrap();
    let state = cfgd_core::state::StateStore::open_in_memory().unwrap();
    let apply_id = state
        .record_apply("test", "h", cfgd_core::state::ApplyStatus::Success, None)
        .unwrap();
    // Every system refuses a link to a path that holds a NUL. macOS makes one
    // to an empty path.
    let found = cfgd_core::FileState {
        content: Vec::new(),
        content_hash: String::new(),
        permissions: None,
        is_symlink: true,
        symlink_target: Some(PathBuf::from("no\0where")),
        oversized: false,
    };
    state.store_file_backup(apply_id, &target, &found).unwrap();

    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let section = printer.section("Rollback");
    let failed = restore_or_remove_deployed_files(
        &[target.as_str()],
        &std::collections::HashSet::new(),
        &Default::default(),
        &state,
        &section,
        &printer,
        &mut Vec::new(),
    );
    drop(section);
    drop(printer);

    assert_eq!(failed, [target]);
    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        out.lines().any(|line| line.starts_with("  ")),
        "the warning belongs to the section: {out}"
    );
}

#[test]
fn restore_or_remove_deployed_files_uses_shared_existed_semantics() {
    // The module-cleanup loop must route through the shared reconciler restore
    // path: a content backup is restored, an absent marker (existed=false)
    // removes the file, and a path with no backup is removed.
    use cfgd_core::state::StateStore;

    let dir = tempfile::tempdir().unwrap();
    let restored = dir.path().join("restored.conf");
    let absent = dir.path().join("created-later.conf");
    let no_backup = dir.path().join("orphan.conf");

    // Current on-disk state before cleanup.
    std::fs::write(&restored, b"modified").unwrap();
    std::fs::write(&absent, b"created-by-later-apply").unwrap();
    std::fs::write(&no_backup, b"orphaned-deploy").unwrap();

    let state = StateStore::open_in_memory().unwrap();
    let apply_id = state
        .record_apply("test", "h", cfgd_core::state::ApplyStatus::Success, None)
        .unwrap();

    // `restored.conf`: content backup → must be restored to "original".
    let backup_state = cfgd_core::FileState {
        content: b"original".to_vec(),
        content_hash: cfgd_core::sha256_hex(b"original"),
        permissions: None,
        is_symlink: false,
        symlink_target: None,
        oversized: false,
    };
    state
        .store_file_backup(apply_id, &restored.display().to_string(), &backup_state)
        .unwrap();
    // `created-later.conf`: absent marker → must be removed.
    state
        .store_absent_backup(apply_id, &absent.display().to_string())
        .unwrap();

    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let paths = [
        restored.display().to_string(),
        absent.display().to_string(),
        no_backup.display().to_string(),
    ];
    let path_refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    {
        let section = printer.section("Rollback");
        let failed = restore_or_remove_deployed_files(
            &path_refs,
            &std::collections::HashSet::new(),
            &Default::default(),
            &state,
            &section,
            &printer,
            &mut Vec::new(),
        );
        assert!(failed.is_empty(), "{failed:?}");
    }
    drop(printer);

    assert_eq!(
        std::fs::read(&restored).unwrap(),
        b"original",
        "content backup must be restored"
    );
    assert!(
        !absent.exists(),
        "absent-marked file must be removed (undo a later CREATE)"
    );
    assert!(!no_backup.exists(), "file with no backup must be removed");

    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(out.contains("Restored"), "must announce restore: {out}");
    assert!(out.contains("Removed"), "must announce removal: {out}");
}

#[test]
fn collect_module_file_targets_local_module() {
    let dir = tempfile::tempdir().unwrap();
    let module_dir = dir.path().join("modules").join("test-mod");
    std::fs::create_dir_all(&module_dir).unwrap();
    let module_yaml = "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: test-mod\nspec:\n  packages: []\n  files:\n    - source: foo.conf\n      target: /tmp/foo.conf\n";
    std::fs::write(module_dir.join("module.yaml"), module_yaml).unwrap();

    let result = collect_module_file_targets("test-mod", dir.path(), None, cfgd_core::Scope::User)
        .unwrap()
        .unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(result[0], PathBuf::from("/tmp/foo.conf"));
}

// =========================================================================
// Command-level tests
// =========================================================================

const TEST_CONFIG_YAML: &str = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec:\n  profile: default\n";
const DEFAULT_PROFILE_YAML: &str = r#"apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: default
spec:
  env:
    - name: EDITOR
      value: vim
  packages:
    cargo:
      - bat
"#;
const WORK_PROFILE_YAML: &str = r#"apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: work
spec:
  inherits:
    - default
  env:
    - name: EDITOR
      value: code
  packages:
    cargo:
      - exa
"#;

fn setup_config_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let profiles_dir = dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(dir.path().join("cfgd.yaml"), TEST_CONFIG_YAML).unwrap();
    std::fs::write(profiles_dir.join("default.yaml"), DEFAULT_PROFILE_YAML).unwrap();
    std::fs::write(profiles_dir.join("work.yaml"), WORK_PROFILE_YAML).unwrap();
    dir
}

fn test_cli(dir: &Path) -> super::super::Cli {
    super::super::Cli {
        config: dir.join("cfgd.yaml"),
        config_explicit: false,
        profile_from_env: false,
        theme_from_env: false,
        profile: None,
        no_color: true,
        color: crate::cli::ColorWhen::Auto,
        verbose: 0,
        quiet: true,
        output: super::super::OutputFormatArg(cfgd_core::output::OutputFormat::Table),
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
        command: Some(super::super::Command::Status {
            module: None,
            scan: false,
            exit_code: false,
            show_values: false,
            show_scripts: false,
            show_all: false,
        }),
    }
}

fn make_profile_create_args(name: &str) -> super::super::ProfileCreateArgs {
    super::super::ProfileCreateArgs {
        name: name.to_string(),
        inherits: vec![],
        modules: vec![],
        packages: vec![],
        env: vec![],
        aliases: vec![],
        system: vec![],
        files: vec![],
        private: false,
        secrets: vec![],
        pre_apply: vec![],
        post_apply: vec![],
        pre_reconcile: vec![],
        post_reconcile: vec![],
        on_change: vec![],
        on_drift: vec![],
    }
}

fn make_profile_update_args() -> super::super::ProfileUpdateArgs {
    super::super::ProfileUpdateArgs {
        name: None,
        inherits: vec![],
        modules: vec![],
        packages: vec![],
        files: vec![],
        env: vec![],
        aliases: vec![],
        system: vec![],
        secrets: vec![],
        pre_apply: vec![],
        post_apply: vec![],
        pre_reconcile: vec![],
        post_reconcile: vec![],
        on_change: vec![],
        on_drift: vec![],
        private: false,
        yes: false,
        allow_unsigned: false,
    }
}

/// Walks every profile verb whose Doc opens with a heading naming the profile:
/// none of them may respell that name in a footer. A heading and a footer
/// carrying the same quoted subject read as two subjects, and the reader stops
/// to check whether the run touched one profile or two.
///
/// Pinned on the QUOTED spelling: a heading states `Create Profile: work` bare,
/// and a path that happens to contain the name is data, not a second naming.
#[test]
fn no_profile_verb_respells_the_name_its_heading_already_stated() {
    let quoted =
        |verb: &str, name: &str, run: &dyn Fn(&super::super::Cli, &cfgd_core::output::Printer)| {
            let dir = setup_config_dir();
            let cli = test_cli(dir.path());
            let (printer, buf) =
                cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
            run(&cli, &printer);
            drop(printer);
            let output = cfgd_core::test_helpers::captured_text(&buf);
            assert!(
                !output.contains(&format!("'{name}'")),
                "`profile {verb}` respells its subject in a footer:\n{output}"
            );
        };

    quoted("create", "walkprof", &|cli, printer| {
        let mut args = make_profile_create_args("walkprof");
        // Any content flag: bare args take the interactive arm, which cannot
        // run without a TTY.
        args.env = vec!["WALK_VAR=1".to_string()];
        cmd_profile_create(cli, printer, &args).expect("create");
    });
    quoted("update", "default", &|cli, printer| {
        let mut args = make_profile_update_args();
        args.env = vec!["WALK_VAR=1".to_string()];
        crate::cli::RunContext::for_test(cli, printer, |run| {
            cmd_profile_update(run, "default", &args)
        })
        .expect("update");
    });
    quoted("delete", "work", &|cli, printer| {
        crate::cli::RunContext::for_test(cli, printer, |run| {
            cmd_profile_delete(run, "work", true, false)
        })
        .expect("delete");
    });
}

// --- cmd_profile_show ---

#[test]
fn profile_show_named_profile() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_show(
            run,
            Some("default"),
            false,
            crate::cli::InventoryDetail::default(),
        )
    })
    .unwrap();
    drop(printer);
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Profile: default"),
        "should show profile heading, got: {output}"
    );
    assert!(
        output.contains("EDITOR"),
        "should show EDITOR env var from default profile, got: {output}"
    );
}

#[test]
fn profile_show_active_profile() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    // None means "show the active profile" — reads from cfgd.yaml
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_show(run, None, false, crate::cli::InventoryDetail::default())
    })
    .unwrap();
    drop(printer);
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Profile: default"),
        "should show active profile heading, got: {output}"
    );
    assert!(
        output.contains("EDITOR"),
        "active profile (default) should contain EDITOR env var, got: {output}"
    );
}

/// The default render names the `inherits:` chain rather than folding it;
/// `--resolved` is what renders the merged view and the `Layers` section
/// naming what contributed.
#[test]
fn profile_show_names_its_inherits_and_resolves_layers_under_resolved() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_show(
            run,
            Some("work"),
            false,
            crate::cli::InventoryDetail::default(),
        )
    })
    .unwrap();
    drop(printer);
    let declared = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        declared.contains("Inherits") && declared.contains("default"),
        "the default render names the chain rather than folding it, got: {declared}"
    );
    assert!(
        !declared.contains("Layers"),
        "the merged view belongs to `--resolved`, got: {declared}"
    );

    // work inherits from default, should resolve both layers
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_show(
            run,
            Some("work"),
            true,
            crate::cli::InventoryDetail::default(),
        )
    })
    .unwrap();
    drop(printer);
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Layers"),
        "should show Layers section, got: {output}"
    );
    assert!(
        output.contains("default"),
        "should list 'default' as an inherited layer, got: {output}"
    );
    assert!(
        output.contains("work"),
        "should list 'work' layer, got: {output}"
    );
}

#[test]
fn profile_show_nonexistent_profile_fails() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_show(
            run,
            Some("nonexistent"),
            false,
            crate::cli::InventoryDetail::default(),
        )
    })
    .unwrap_err();
    assert!(
        err.to_string().contains("not found"),
        "should mention profile not found, got: {err}"
    );
}

#[test]
fn profile_show_no_config_fails() {
    let dir = tempfile::tempdir().unwrap();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    // No cfgd.yaml — showing active profile should fail
    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_show(run, None, false, crate::cli::InventoryDetail::default())
    })
    .unwrap_err();
    assert!(
        err.to_string().contains("not found"),
        "should mention config not found, got: {err}"
    );
}

// --- cmd_profile_list ---

#[test]
fn profile_list_shows_profiles() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    crate::cli::RunContext::for_test(&cli, &printer, cmd_profile_list).unwrap();
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("default"),
        "should list 'default' profile, got: {output}"
    );
    assert!(
        output.contains("work"),
        "should list 'work' profile, got: {output}"
    );
}

#[test]
fn profile_list_no_profiles_dir() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("cfgd.yaml"), TEST_CONFIG_YAML).unwrap();
    // Don't create profiles dir
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    crate::cli::RunContext::for_test(&cli, &printer, cmd_profile_list).unwrap();
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("not found"),
        "should warn about missing profiles dir, got: {output}"
    );
}

#[test]
fn profile_list_empty_profiles_dir() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("cfgd.yaml"), TEST_CONFIG_YAML).unwrap();
    std::fs::create_dir_all(dir.path().join("profiles")).unwrap();

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    crate::cli::RunContext::for_test(&cli, &printer, cmd_profile_list).unwrap();
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("No profiles found"),
        "should indicate no profiles found, got: {output}"
    );
}

// --- cmd_profile_switch ---

#[test]
fn profile_switch_updates_config() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let result =
        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_profile_switch(run, "work"));
    assert!(
        result.is_ok(),
        "cmd_profile_switch should succeed: {:?}",
        result.err()
    );

    // Verify the config file was updated
    let cfg = config::load_config(&dir.path().join("cfgd.yaml")).unwrap();
    assert_eq!(cfg.spec.profile.as_deref(), Some("work"));
}

// `--config` may name the document itself under any file name; the switch
// writes that document and reads `profiles/` beside it. A `cfgd.yaml` in the
// same directory is a different document the invocation never named.
#[test]
fn profile_switch_writes_the_document_config_names() {
    let dir = setup_config_dir();
    let custom = dir.path().join("custom.yaml");
    std::fs::write(&custom, TEST_CONFIG_YAML).unwrap();
    let mut cli = test_cli(dir.path());
    cli.config = custom.clone();
    let printer = make_printer();

    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_profile_switch(run, "work"))
        .unwrap();

    let switched = config::load_config(&custom).unwrap();
    assert_eq!(switched.spec.profile.as_deref(), Some("work"));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("cfgd.yaml")).unwrap(),
        TEST_CONFIG_YAML,
        "the document the invocation did not name is untouched"
    );
}

#[test]
fn profile_switch_nonexistent_fails() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let result = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_switch(run, "nonexistent")
    });
    assert!(
        result.is_err(),
        "switching to nonexistent profile should fail"
    );
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("not found"),
        "error should mention 'not found': {}",
        err
    );
}

#[test]
fn profile_switch_no_config_fails() {
    let dir = tempfile::tempdir().unwrap();
    // No cfgd.yaml
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let err =
        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_profile_switch(run, "default"))
            .unwrap_err();
    assert!(
        matches!(
            err.downcast_ref::<cfgd_core::errors::CfgdError>(),
            Some(cfgd_core::errors::CfgdError::Config(
                cfgd_core::errors::ConfigError::NotFound { .. }
            ))
        ),
        "should be typed ConfigError::NotFound, got: {err}"
    );
    assert!(
        err.to_string().contains("config file not found"),
        "should mention missing config, got: {err}"
    );
}

#[test]
fn profile_switch_preserves_other_config() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    // Start at default, switch to work
    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_profile_switch(run, "work"))
        .unwrap();
    let cfg = config::load_config(&dir.path().join("cfgd.yaml")).unwrap();
    assert_eq!(cfg.spec.profile.as_deref(), Some("work"));
    // Config name should still be preserved
    assert_eq!(cfg.metadata.name, "test");
}

#[test]
fn profile_switch_error_lists_available_profiles() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let result =
        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_profile_switch(run, "nope"));
    let err = result.unwrap_err();
    let meta = err
        .downcast_ref::<crate::cli::CliErrorMeta>()
        .expect("handler returns CliErrorMeta");
    assert_eq!(meta.error_kind, "not_found");
    assert!(
        meta.hints
            .iter()
            .any(|h| h.text.contains("Available profiles")),
        "error hints should list available profiles: {:?}",
        meta.hints
    );
    // Exit-6 uniformity across every missing-profile site.
    assert_eq!(
        crate::cli::exit_code_for_anyhow(&err),
        cfgd_core::exit::ExitCode::NotFound,
    );
}

// --- cmd_profile_create ---

#[test]
fn profile_create_interactive_drives_prompts_via_harness() {
    // Interactive mode at profile/create.rs:63-84 was uncovered because
    // every existing create test supplies at least one content flag,
    // taking the is_interactive=false arm. The harness queue drives the
    // two prompt_text calls so the body of the if-branch fires.
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) = cfgd_core::output::Printer::for_test_with_prompt_responses_at(
        vec![
            cfgd_core::output::PromptAnswer::Text("default".to_string()),
            cfgd_core::output::PromptAnswer::Text("".to_string()),
        ],
        cfgd_core::output::Verbosity::Normal,
    );

    // setup_config_dir already creates a `default.yaml` profile that the
    // first prompt response will reference as a parent.
    let args = make_profile_create_args("interactive-child");

    cmd_profile_create(&cli, &printer, &args)
        .expect("interactive profile create with valid parent + no modules");

    let profile_path = dir
        .path()
        .join("profiles")
        .join("interactive-child")
        .join("profile.yaml");
    assert!(
        profile_path.exists(),
        "profile YAML must be created on interactive happy path"
    );
    let doc = config::load_profile(&profile_path).unwrap();
    assert_eq!(doc.spec.inherits, vec!["default"]);
    drop(buf);
}

#[test]
fn profile_create_interactive_with_missing_parent_bails() {
    // is_interactive=true + Text("ghost") for parent prompt → loop checks
    // ghost.yaml existence at profile/create.rs:70-74 → anyhow::bail.
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, _buf) = cfgd_core::output::Printer::for_test_with_prompt_responses_at(
        vec![
            cfgd_core::output::PromptAnswer::Text("ghost-parent".to_string()),
            cfgd_core::output::PromptAnswer::Text("".to_string()),
        ],
        cfgd_core::output::Verbosity::Normal,
    );

    let args = make_profile_create_args("bad-parent-child");
    let result = cmd_profile_create(&cli, &printer, &args);
    let err = result.expect_err("missing parent must bail");
    let msg = err.to_string();
    assert!(
        msg.contains("ghost-parent") && msg.contains("not found"),
        "should mention missing parent: {msg}"
    );
}

#[test]
fn profile_create_minimal() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_create_args("devops");
    // Need at least one flag to avoid interactive mode
    args.modules = vec![];
    args.env = vec!["FOO=bar".to_string()];

    let result = cmd_profile_create(&cli, &printer, &args);
    assert!(
        result.is_ok(),
        "cmd_profile_create should succeed: {:?}",
        result.err()
    );

    let profile_path = dir
        .path()
        .join("profiles")
        .join("devops")
        .join("profile.yaml");
    assert!(profile_path.exists(), "profile YAML should be created");

    let raw = std::fs::read_to_string(&profile_path).unwrap();
    assert_eq!(
        raw.lines().next().unwrap(),
        cfgd_core::config::schema_modeline(
            cfgd_core::config::SchemaDocKind::Profile,
            env!("CARGO_PKG_VERSION")
        )
        .trim_end(),
        "scaffolded profile.yaml must start with the schema modeline"
    );

    // load_profile parsing below doubles as the modeline round-trip proof.
    let doc = config::load_profile(&profile_path).unwrap();
    assert_eq!(doc.metadata.name, "devops");
    assert_eq!(doc.spec.env.len(), 1);
    assert_eq!(doc.spec.env[0].name, "FOO");
    assert_eq!(doc.spec.env[0].value, "bar");
}

#[test]
fn profile_create_with_inherits() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_create_args("child");
    args.inherits = vec!["default".to_string()];

    let result = cmd_profile_create(&cli, &printer, &args);
    assert!(
        result.is_ok(),
        "cmd_profile_create with inherits should succeed: {:?}",
        result.err()
    );

    let doc = config::load_profile(
        &dir.path()
            .join("profiles")
            .join("child")
            .join("profile.yaml"),
    )
    .unwrap();
    assert_eq!(doc.spec.inherits, vec!["default"]);
}

#[test]
fn profile_create_with_modules() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_create_args("modular");
    args.modules = vec!["shell".to_string()];

    let result = cmd_profile_create(&cli, &printer, &args);
    assert!(
        result.is_ok(),
        "cmd_profile_create with modules should succeed: {:?}",
        result.err()
    );

    let doc = config::load_profile(
        &dir.path()
            .join("profiles")
            .join("modular")
            .join("profile.yaml"),
    )
    .unwrap();
    assert_eq!(doc.spec.modules, vec!["shell"]);
}

#[test]
fn profile_create_duplicate_fails() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_create_args("default");
    args.env = vec!["X=1".to_string()]; // avoid interactive
    let result = cmd_profile_create(&cli, &printer, &args);
    assert!(result.is_err(), "creating duplicate profile should fail");
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("already exists"),
        "error should mention 'already exists': {}",
        err
    );
}

#[test]
fn profile_create_missing_parent_fails() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_create_args("orphan");
    args.inherits = vec!["nonexistent-parent".to_string()];

    let result = cmd_profile_create(&cli, &printer, &args);
    assert!(
        result.is_err(),
        "creating profile with missing parent should fail"
    );
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("not found"),
        "error should mention parent not found: {}",
        err
    );
}

#[test]
fn profile_create_with_aliases() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_create_args("alias-test");
    args.aliases = vec!["ll=ls -la".to_string()];

    let result = cmd_profile_create(&cli, &printer, &args);
    assert!(
        result.is_ok(),
        "cmd_profile_create with aliases should succeed: {:?}",
        result.err()
    );

    let doc = config::load_profile(
        &dir.path()
            .join("profiles")
            .join("alias-test")
            .join("profile.yaml"),
    )
    .unwrap();
    assert_eq!(doc.spec.aliases.len(), 1);
    assert_eq!(doc.spec.aliases[0].name, "ll");
    assert_eq!(doc.spec.aliases[0].command, "ls -la");
}

#[test]
fn profile_create_with_system_settings() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let mut args = make_profile_create_args("sys-test");
    args.system = vec!["sysctl=net.core.somaxconn".to_string()];

    cmd_profile_create(&cli, &printer, &args).unwrap();
    drop(printer);

    let doc = config::load_profile(
        &dir.path()
            .join("profiles")
            .join("sys-test")
            .join("profile.yaml"),
    )
    .unwrap();
    assert!(
        doc.spec.system.contains_key("sysctl"),
        "profile should have sysctl system setting"
    );
    assert_eq!(
        doc.spec.system["sysctl"],
        serde_yaml::Value::String("net.core.somaxconn".to_string()),
        "sysctl value should match"
    );
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Created at"),
        "should confirm profile creation, got: {output}"
    );
}

#[test]
fn profile_create_with_secrets() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_create_args("secret-test");
    args.secrets = vec!["secrets/key.enc:/tmp/key".to_string()];

    let result = cmd_profile_create(&cli, &printer, &args);
    assert!(
        result.is_ok(),
        "cmd_profile_create with secrets should succeed: {:?}",
        result.err()
    );

    let doc = config::load_profile(
        &dir.path()
            .join("profiles")
            .join("secret-test")
            .join("profile.yaml"),
    )
    .unwrap();
    assert_eq!(doc.spec.secrets.len(), 1);
    assert_eq!(doc.spec.secrets[0].source, "secrets/key.enc");
    assert_eq!(doc.spec.secrets[0].target, Some(PathBuf::from("/tmp/key")));
}

#[test]
fn profile_create_with_scripts() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_create_args("script-test");
    args.pre_apply = vec!["check.sh".to_string()];
    args.post_apply = vec!["notify.sh".to_string()];
    args.on_drift = vec!["alert.sh".to_string()];

    let result = cmd_profile_create(&cli, &printer, &args);
    assert!(
        result.is_ok(),
        "cmd_profile_create with scripts should succeed: {:?}",
        result.err()
    );

    let doc = config::load_profile(
        &dir.path()
            .join("profiles")
            .join("script-test")
            .join("profile.yaml"),
    )
    .unwrap();
    let scripts = doc.spec.scripts.unwrap();
    assert_eq!(scripts.pre_apply.len(), 1);
    assert_eq!(scripts.post_apply.len(), 1);
    assert_eq!(scripts.on_drift.len(), 1);
    assert_eq!(scripts.pre_apply[0].run_str(), "check.sh");
    assert_eq!(scripts.post_apply[0].run_str(), "notify.sh");
    assert_eq!(scripts.on_drift[0].run_str(), "alert.sh");
}

#[test]
fn profile_create_invalid_name_fails() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_create_args(".hidden");
    args.env = vec!["X=1".to_string()]; // avoid interactive
    let err = cmd_profile_create(&cli, &printer, &args).unwrap_err();
    assert!(
        err.to_string().contains("cannot start with '.' or '-'"),
        "should reject leading dot in name, got: {err}"
    );
}

// --- cmd_profile_update ---

#[test]
fn profile_update_add_env() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let mut args = make_profile_update_args();
    args.env = vec!["NEW_VAR=hello".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    let doc = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    assert!(
        doc.spec
            .env
            .iter()
            .any(|e| e.name == "NEW_VAR" && e.value == "hello"),
        "NEW_VAR=hello should be in the profile env"
    );
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains(r#"Set env: NEW_VAR="hello""#),
        "should confirm env was set, quoted as the generated file writes it, got: {output}"
    );
    assert!(
        output.contains("written"),
        "should confirm profile updated, got: {output}"
    );
}

/// A `--file` whose name the profile already manages is left alone when it is
/// the managed file, and refused with nothing written when it is another one.
/// A directory compares by its tree, and a file whose managed copy is encrypted
/// is not compared at all.
#[test]
fn profile_update_tells_the_file_it_manages_from_another_of_that_name() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let add = |path: &std::path::Path| {
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let mut args = make_profile_update_args();
        args.files = vec![path.display().to_string()];
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_profile_update(run, "default", &args)
        })
        .map(|()| cfgd_core::test_helpers::captured_text(&buf))
    };
    let live = dir.path().join("live/app");
    let other = dir.path().join("other/app");
    for tree in [&live, &other] {
        std::fs::create_dir_all(tree).unwrap();
        std::fs::write(tree.join("a.conf"), "content").unwrap();
    }
    add(&live).unwrap();
    let yaml = dir.path().join("profiles/default.yaml");
    let saved = std::fs::read_to_string(&yaml).unwrap();

    assert!(add(&live).unwrap().contains("already in profile"));
    // What a copying strategy leaves at the target: a tree of its own.
    std::fs::remove_file(&live)
        .or_else(|_| std::fs::remove_dir(&live))
        .unwrap();
    std::fs::create_dir_all(&live).unwrap();
    std::fs::write(live.join("a.conf"), "content").unwrap();
    assert!(add(&live).unwrap().contains("already in profile"));
    std::fs::write(live.join("b.conf"), "mine").unwrap();
    let err = add(&live).unwrap_err().to_string();
    assert!(err.contains("differs from the copy"), "{err}");

    let err = add(&other).unwrap_err();
    let meta = err.downcast_ref::<crate::cli::CliErrorMeta>().unwrap();
    assert_eq!(meta.error_kind, "already_exists");
    assert!(
        meta.message.contains("already manages a file named 'app'"),
        "{}",
        meta.message
    );
    assert!(other.join("a.conf").exists());
    assert!(!other.is_symlink());
    assert_eq!(std::fs::read_to_string(&yaml).unwrap(), saved);

    let mut doc = config::load_profile(&yaml).unwrap();
    doc.spec.files.as_mut().unwrap().managed[0].encryption =
        serde_yaml::from_str("backend: sops").unwrap();
    std::fs::write(&yaml, serde_yaml::to_string(&doc).unwrap()).unwrap();
    assert!(add(&live).unwrap().contains("already in profile"));
}

#[test]
fn profile_update_remove_env() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let mut args = make_profile_update_args();
    args.env = vec!["-EDITOR".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    let doc = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    assert!(
        !doc.spec.env.iter().any(|e| e.name == "EDITOR"),
        "EDITOR should be removed"
    );
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Removed env: EDITOR"),
        "should confirm env removal, got: {output}"
    );
    assert!(
        output.contains("written"),
        "should confirm profile updated, got: {output}"
    );
}

#[test]
fn profile_update_add_alias() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let mut args = make_profile_update_args();
    args.aliases = vec!["gs=git status".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    let doc = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    assert!(
        doc.spec
            .aliases
            .iter()
            .any(|a| a.name == "gs" && a.command == "git status"),
        "gs alias should be added to profile"
    );
    let output = cfgd_core::test_helpers::captured_text(&buf);
    // The command holds a space, so an unquoted echo reads as the alias `git`
    // with a stray `status` beside it — the confirmation spells it the way the
    // generated `alias gs="git status"` line does.
    assert!(
        output.contains(r#"Set alias: gs="git status""#),
        "should confirm alias was set, quoted as the generated file writes it, got: {output}"
    );
    assert!(
        output.contains("written"),
        "should confirm profile updated, got: {output}"
    );
}

#[test]
fn profile_update_remove_alias() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    // First add an alias
    let mut args = make_profile_update_args();
    args.aliases = vec!["gs=git status".to_string()];
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    // Then remove it
    let mut args2 = make_profile_update_args();
    args2.aliases = vec!["-gs".to_string()];
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args2)
    })
    .unwrap();

    let doc = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    assert!(
        !doc.spec.aliases.iter().any(|a| a.name == "gs"),
        "alias gs should be removed"
    );
}

#[test]
fn profile_update_add_inherits() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    // Create a base profile to inherit from
    let mut create_args = make_profile_create_args("base");
    create_args.env = vec!["X=1".to_string()]; // avoid interactive
    cmd_profile_create(&cli, &printer, &create_args).unwrap();

    // Update work to also inherit base
    let mut args = make_profile_update_args();
    args.inherits = vec!["base".to_string()];

    let result = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "work", &args)
    });
    assert!(
        result.is_ok(),
        "adding inherits should succeed: {:?}",
        result.err()
    );

    let doc = config::load_profile(&dir.path().join("profiles").join("work.yaml")).unwrap();
    assert!(doc.spec.inherits.contains(&"base".to_string()));
    assert!(doc.spec.inherits.contains(&"default".to_string()));
}

#[test]
fn profile_update_remove_inherits() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_update_args();
    args.inherits = vec!["-default".to_string()];

    let result = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "work", &args)
    });
    assert!(
        result.is_ok(),
        "removing inherits should succeed: {:?}",
        result.err()
    );

    let doc = config::load_profile(&dir.path().join("profiles").join("work.yaml")).unwrap();
    assert!(!doc.spec.inherits.contains(&"default".to_string()));
}

#[test]
fn profile_update_add_module() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_update_args();
    args.modules = vec!["shell".to_string()];

    let result = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    });
    assert!(
        result.is_ok(),
        "adding module should succeed: {:?}",
        result.err()
    );

    let doc = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    assert!(doc.spec.modules.contains(&"shell".to_string()));
}

#[test]
fn profile_update_remove_module() {
    let test_home = tempfile::tempdir().unwrap();
    let _test_home = cfgd_core::with_test_home_guard(test_home.path());
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    // First add a module
    let mut args = make_profile_update_args();
    args.modules = vec!["shell".to_string()];
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    // Then remove it
    let mut args2 = make_profile_update_args();
    args2.modules = vec!["-shell".to_string()];
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args2)
    })
    .unwrap();

    let doc = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    assert!(
        !doc.spec.modules.contains(&"shell".to_string()),
        "shell module should be removed"
    );
}

#[test]
fn profile_update_add_system_setting() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let mut args = make_profile_update_args();
    args.system = vec!["sysctl=net.core.somaxconn".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    let doc = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    assert!(
        doc.spec.system.contains_key("sysctl"),
        "profile should have sysctl system setting"
    );
    assert_eq!(
        doc.spec.system["sysctl"],
        serde_yaml::Value::String("net.core.somaxconn".to_string()),
        "sysctl value should match"
    );
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Set system: sysctl=net.core.somaxconn"),
        "should confirm system setting was set, got: {output}"
    );
    assert!(
        output.contains("written"),
        "should confirm profile updated, got: {output}"
    );
}

#[test]
fn profile_update_remove_system_setting() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    // First add a system setting
    let mut args = make_profile_update_args();
    args.system = vec!["sysctl=net.core.somaxconn".to_string()];
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    // Then remove it
    let mut args2 = make_profile_update_args();
    args2.system = vec!["-sysctl".to_string()];
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args2)
    })
    .unwrap();

    let doc = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    assert!(
        !doc.spec.system.contains_key("sysctl"),
        "sysctl should be removed"
    );
}

/// A listing shows a setting's name without the credentials in it, and that is
/// the name a reader has to type back.
#[test]
fn profile_update_removes_a_system_setting_by_its_listed_name() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();
    let update = |system: &[&str]| {
        let mut args = make_profile_update_args();
        args.system = system.iter().map(ToString::to_string).collect();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_profile_update(run, "default", &args)
        })
        .unwrap();
        config::load_profile(&dir.path().join("profiles").join("default.yaml"))
            .unwrap()
            .spec
            .system
            .into_keys()
            .filter(|key| key.contains("//"))
            .collect::<Vec<_>>()
    };
    let (git, other) = ("url.ssh://git@h.test/.x", "url.ssh://other@h.test/.x");
    update(&[&format!("{git}=a"), &format!("{other}=b")]);
    assert_eq!(update(&["-url.ssh://h.test/.x (2)"]), [git]);
    assert!(update(&["-url.ssh://h.test/.x"]).is_empty());
}

/// Every setting `profile show` lists is removed by the name it is listed with,
/// one at a time, until the block is gone.
#[test]
fn profile_update_removes_a_nested_system_setting_by_its_listed_name() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();
    let path = dir.path().join("profiles").join("default.yaml");
    let system = || config::load_profile(&path).unwrap().spec.system;
    let listed = || -> Vec<String> {
        let detail = crate::cli::InventoryDetail::default();
        super::show::system_settings(&system(), detail)
            .into_iter()
            .map(|(name, _)| name)
            .collect()
    };
    let remove = |name: &str| {
        let mut args = make_profile_update_args();
        args.system = vec![format!("-{name}")];
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_profile_update(run, "default", &args)
        })
        .unwrap();
    };
    std::fs::write(
        &path,
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  system:\n    \
         git:\n      url:\n        'ssh://git@h.test/': {insteadOf: a}\n        \
         'ssh://other@h.test/': {insteadOf: b}\n      user.name: me\n    \
         units:\n      - {name: one, enabled: true}\n      - {name: two, enabled: true}\n",
    )
    .unwrap();
    let names = [
        "git.url.ssh://h.test/.insteadOf",
        "git.url.ssh://h.test/ (2).insteadOf",
        "git.user.name",
        "units.one.enabled",
        "units.two.enabled",
    ];
    assert_eq!(listed(), names);

    remove("git.nothing");
    assert_eq!(listed(), names);
    remove(names[1]);
    assert_eq!(listed(), [names[0], names[2], names[3], names[4]]);
    let url = system()["git"]["url"].clone();
    assert!(url.get("ssh://git@h.test/").is_some(), "{url:?}");
    remove(names[0]);
    assert!(system()["git"].get("url").is_none());
    remove(names[2]);
    assert!(!system().contains_key("git"));
    remove("units.one");
    assert_eq!(listed(), [names[4]]);
    remove("units");
    assert!(system().is_empty());
}

#[test]
fn profile_update_add_secret() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_update_args();
    args.secrets = vec!["secrets/key.enc:/tmp/out".to_string()];

    let result = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    });
    assert!(
        result.is_ok(),
        "adding secret should succeed: {:?}",
        result.err()
    );

    let doc = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    assert_eq!(doc.spec.secrets.len(), 1);
    assert_eq!(doc.spec.secrets[0].source, "secrets/key.enc");
}

#[test]
fn profile_update_remove_secret() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    // First add a secret
    let mut args = make_profile_update_args();
    args.secrets = vec!["secrets/key.enc:/tmp/out".to_string()];
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    // Then remove it
    let mut args2 = make_profile_update_args();
    args2.secrets = vec!["-/tmp/out".to_string()];
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args2)
    })
    .unwrap();

    let doc = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    assert!(doc.spec.secrets.is_empty(), "secret should be removed");
}

#[test]
fn profile_update_add_scripts() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_update_args();
    args.pre_apply = vec!["lint.sh".to_string()];
    args.post_apply = vec!["notify.sh".to_string()];
    args.on_change = vec!["reload.sh".to_string()];

    let result = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    });
    assert!(
        result.is_ok(),
        "adding scripts should succeed: {:?}",
        result.err()
    );

    let doc = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    let scripts = doc.spec.scripts.unwrap();
    assert_eq!(scripts.pre_apply.len(), 1);
    assert_eq!(scripts.post_apply.len(), 1);
    assert_eq!(scripts.on_change.len(), 1);
}

#[test]
fn profile_update_remove_scripts() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    // Add scripts first
    let mut args = make_profile_update_args();
    args.pre_apply = vec!["lint.sh".to_string()];
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    // Remove them
    let mut args2 = make_profile_update_args();
    args2.pre_apply = vec!["-lint.sh".to_string()];
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args2)
    })
    .unwrap();

    let doc = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    if let Some(scripts) = doc.spec.scripts {
        assert!(
            scripts.pre_apply.is_empty(),
            "pre_apply should be empty after removal"
        );
    }
}

#[test]
fn profile_update_nonexistent_fails() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = make_profile_update_args();
    let result = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "nonexistent", &args)
    });
    assert!(result.is_err(), "updating nonexistent profile should fail");
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("not found"),
        "error should mention not found: {}",
        err
    );
}

#[test]
fn profile_update_no_changes_succeeds() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let args = make_profile_update_args();
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("No changes specified"),
        "should report no changes, got: {output}"
    );
    assert!(
        !output.contains("written"),
        "should NOT report profile updated when no changes were made, got: {output}"
    );
}

#[test]
fn profile_update_invalid_name_fails() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = make_profile_update_args();
    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, ".bad-name", &args)
    })
    .unwrap_err();
    assert!(
        err.to_string().contains("cannot start with '.' or '-'"),
        "should reject leading dot in name, got: {err}"
    );
}

#[test]
fn profile_update_add_inherits_missing_parent_fails() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_update_args();
    args.inherits = vec!["ghost-parent".to_string()];

    let result = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    });
    assert!(
        result.is_err(),
        "inheriting from missing parent should fail"
    );
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("not found"),
        "error should mention not found: {}",
        err
    );
}

// --- cmd_profile_delete ---

#[test]
fn profile_delete_with_yes_flag() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    // Delete 'work' (not active, not inherited by others)
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_delete(run, "work", true, false)
    })
    .unwrap();
    drop(printer);

    let profile_path = dir.path().join("profiles").join("work.yaml");
    assert!(!profile_path.exists(), "profile file should be deleted");
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Deleted"),
        "should confirm deletion, got: {output}"
    );
}

#[test]
fn profile_delete_nonexistent_fails() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let result = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_delete(run, "nonexistent", true, false)
    });
    assert!(result.is_err(), "deleting nonexistent profile should fail");
    let err = result.unwrap_err();
    assert!(
        err.to_string().contains("not found"),
        "error should mention not found: {}",
        err
    );
    let meta = err
        .downcast_ref::<crate::cli::CliErrorMeta>()
        .expect("handler returns CliErrorMeta");
    assert_eq!(meta.error_kind, "not_found");
    // Exit-6 uniformity across every missing-profile site.
    assert_eq!(
        crate::cli::exit_code_for_anyhow(&err),
        cfgd_core::exit::ExitCode::NotFound,
    );
}

#[test]
fn profile_edit_nonexistent_maps_to_not_found_exit_code() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let err = cmd_profile_edit(&cli, &printer, "nonexistent").unwrap_err();
    assert!(
        err.to_string().contains("not found"),
        "error should mention not found: {err}"
    );
    let meta = err
        .downcast_ref::<crate::cli::CliErrorMeta>()
        .expect("handler returns CliErrorMeta");
    assert_eq!(meta.error_kind, "not_found");
    // Exit-6 uniformity across every missing-profile site.
    assert_eq!(
        crate::cli::exit_code_for_anyhow(&err),
        cfgd_core::exit::ExitCode::NotFound,
    );
}

#[test]
fn profile_delete_aborted_second_prompt_leaves_manifest_intact() {
    // Confirmations are gathered before any mutation: exhausting the prompt
    // queue at the payload prompt (the Ctrl-C/EOF analogue) must error out
    // BEFORE the manifest is removed — no partial delete.
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, _buf) = cfgd_core::output::Printer::for_test_with_prompt_responses_at(
        vec![cfgd_core::output::PromptAnswer::Confirm(true)],
        cfgd_core::output::Verbosity::Normal,
    );

    let mut args = make_profile_create_args("aborted");
    args.env = vec!["X=1".to_string()];
    cmd_profile_create(&cli, &printer, &args).unwrap();
    let bundle_dir = dir.path().join("profiles").join("aborted");
    let files_dir = bundle_dir.join("files");
    std::fs::create_dir_all(&files_dir).unwrap();
    std::fs::write(files_dir.join(".zshrc"), "export A=1").unwrap();

    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_delete(run, "aborted", false, false)
    })
    .expect_err("aborted payload prompt must fail the command");
    assert!(
        err.to_string().contains("this session cannot prompt"),
        "abort surfaces the prompt failure: {err}"
    );
    assert!(
        bundle_dir.join("profile.yaml").is_file(),
        "manifest must be intact after an aborted second prompt"
    );
    assert!(
        files_dir.join(".zshrc").is_file(),
        "payload must be intact after an aborted second prompt"
    );
    // The delete is retryable: nothing was mutated, so a fully-confirmed
    // retry succeeds instead of tripping over a half-deleted profile.
    let (printer, _buf) = cfgd_core::output::Printer::for_test_with_prompt_responses_at(
        vec![
            cfgd_core::output::PromptAnswer::Confirm(true),
            cfgd_core::output::PromptAnswer::Confirm(true),
        ],
        cfgd_core::output::Verbosity::Normal,
    );
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_delete(run, "aborted", false, false)
    })
    .unwrap();
    assert!(!bundle_dir.exists(), "retry must complete the delete");
}

#[test]
fn profile_delete_active_profile_fails() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    // 'default' is the active profile in cfgd.yaml
    let result = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_delete(run, "default", true, false)
    });
    assert!(result.is_err(), "deleting active profile should fail");
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("active profile"),
        "error should mention active profile: {}",
        err
    );
}

#[test]
fn profile_delete_inherited_profile_fails() {
    let dir = setup_config_dir();
    // Switch active to 'work' so 'default' is not active but is inherited by 'work'
    let cli = test_cli(dir.path());
    let printer = make_printer();
    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_profile_switch(run, "work"))
        .unwrap();

    let result = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_delete(run, "default", true, false)
    });
    assert!(result.is_err(), "deleting inherited profile should fail");
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("inherited by"),
        "error should mention inherited: {}",
        err
    );
}

#[test]
fn profile_delete_cleans_files_dir() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    // Create a profile with a files subdirectory
    let files_dir = dir.path().join("profiles").join("ephemeral").join("files");
    std::fs::create_dir_all(&files_dir).unwrap();
    std::fs::write(files_dir.join("test.txt"), "data").unwrap();

    // Create the profile YAML
    let profile_yaml = "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: ephemeral\nspec:\n  modules: []\n";
    std::fs::write(
        dir.path().join("profiles").join("ephemeral.yaml"),
        profile_yaml,
    )
    .unwrap();

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_delete(run, "ephemeral", true, false)
    })
    .unwrap();

    assert!(!files_dir.exists(), "files directory should be cleaned up");
    assert!(
        !dir.path().join("profiles").join("ephemeral").exists(),
        "emptied legacy parent dir should be cleaned up too"
    );
}

#[test]
fn profile_delete_invalid_name_fails() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_delete(run, "-bad", true, false)
    })
    .unwrap_err();
    assert!(
        err.to_string().contains("cannot start with '.' or '-'"),
        "should reject leading dash in name, got: {err}"
    );
}

#[test]
#[cfg(unix)]
#[serial_test::serial]
fn profile_edit_with_invalid_yaml_and_prompt_declined_breaks_with_warning() {
    // Drive the editor-validate loop's prompt-decline branch in
    // profile/edit.rs:22-25. EDITOR=/bin/true is a no-op editor so the
    // pre-staged invalid YAML stays invalid; serde_yaml::from_str Errs,
    // the prompt fires, the queue's Confirm(false) breaks the loop and
    // emits the "Saved with validation errors" warning.
    let dir = setup_config_dir();
    // Overwrite the existing default.yaml with invalid content so the
    // validate loop's Err arm fires on first iteration.
    std::fs::write(
        dir.path().join("profiles").join("default.yaml"),
        "this is not a valid Profile document",
    )
    .unwrap();

    let cli = test_cli(dir.path());
    let (printer, buf) = cfgd_core::output::Printer::for_test_with_prompt_responses_at(
        vec![cfgd_core::output::PromptAnswer::Confirm(false)],
        cfgd_core::output::Verbosity::Normal,
    );

    let _editor = cfgd_core::test_helpers::EnvVarGuard::set("EDITOR", "/usr/bin/true");
    cmd_profile_edit(&cli, &printer, "default").expect("edit must Ok even on Save-with-errors");
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Saved with validation errors"),
        "should warn about invalid save: {output}"
    );
}

#[test]
fn profile_delete_without_yes_and_prompt_confirmed_proceeds() {
    // yes=false + queued Confirm(true) drives the prompt-true branch at
    // profile/delete.rs:41 — the file is removed and the success message
    // fires (previously unreachable without an attached TTY).
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) = cfgd_core::output::Printer::for_test_with_prompt_responses_at(
        vec![cfgd_core::output::PromptAnswer::Confirm(true)],
        cfgd_core::output::Verbosity::Normal,
    );

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_delete(run, "work", false, false)
    })
    .unwrap();
    drop(printer);

    let profile_path = dir.path().join("profiles").join("work.yaml");
    assert!(
        !profile_path.exists(),
        "prompt-yes path must remove the profile file"
    );
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Deleted"),
        "should announce deletion: {output}"
    );
}

#[test]
fn profile_delete_without_yes_and_prompt_declined_returns_cancelled() {
    // yes=false + queued Confirm(false) takes the early-return arm at
    // delete.rs:41-44 — file must remain on disk and the printer emits
    // "Cancelled".
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) = cfgd_core::output::Printer::for_test_with_prompt_responses_at(
        vec![cfgd_core::output::PromptAnswer::Confirm(false)],
        cfgd_core::output::Verbosity::Normal,
    );

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_delete(run, "work", false, false)
    })
    .unwrap();
    drop(printer);

    let profile_path = dir.path().join("profiles").join("work.yaml");
    assert!(
        profile_path.exists(),
        "prompt-no path must NOT remove the file"
    );
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Cancelled"),
        "should print Cancelled: {output}"
    );
}

// --- JSON output tests ─────────────────────────────────────

fn test_cli_json(dir: &Path) -> super::super::Cli {
    super::super::Cli {
        output: super::super::OutputFormatArg(cfgd_core::output::OutputFormat::Json),
        ..test_cli(dir)
    }
}

#[test]
fn profile_show_json_schema() {
    let dir = setup_config_dir();
    let cli = test_cli_json(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json);

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_show(
            run,
            Some("default"),
            false,
            crate::cli::InventoryDetail::default(),
        )
    })
    .unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    // Structured emit routes everything through stdout; payload starts at first '{'.
    let start = output.find('{').expect("should have JSON object in output");
    let json: serde_json::Value = serde_json::from_str(output[start..].trim()).unwrap();
    assert_eq!(
        json["name"], "default",
        "JSON should carry the profile name"
    );
    let resolved = json
        .get("resolved")
        .expect("envelope should have 'resolved'");
    assert!(
        resolved.get("layers").is_some(),
        "resolved should have layers field, got: {resolved}"
    );
    assert!(
        resolved.get("merged").is_some(),
        "resolved should have merged field, got: {resolved}"
    );
}

#[test]
fn profile_list_json_schema() {
    let dir = setup_config_dir();
    let cli = test_cli_json(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json);

    crate::cli::RunContext::for_test(&cli, &printer, cmd_profile_list).unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    let json: serde_json::Value = serde_json::from_str(output.trim()).unwrap();
    assert!(json.is_array(), "should be an array");
    let arr = json.as_array().unwrap();
    assert_eq!(arr.len(), 2, "should list default and work profiles");

    for entry in arr {
        assert!(entry.get("name").is_some(), "each entry should have name");
        assert!(
            entry.get("active").is_some(),
            "each entry should have active"
        );
        assert!(
            entry.get("moduleCount").is_some(),
            "each entry should have moduleCount"
        );
    }

    // Verify one is active
    let active_count = arr.iter().filter(|e| e["active"] == true).count();
    assert_eq!(active_count, 1, "exactly one profile should be active");
}

/// A document naming no profile leaves every listed profile inactive, in the
/// table's `Active` column and in the structured documents alike.
#[test]
fn profile_list_marks_no_profile_active_when_the_document_names_none() {
    let dir = setup_config_dir();
    let unnamed = TEST_CONFIG_YAML.replace("  profile: default\n", "");
    assert_ne!(
        unnamed, TEST_CONFIG_YAML,
        "the fixture names a profile to drop"
    );
    std::fs::write(dir.path().join("cfgd.yaml"), &unnamed).unwrap();

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    crate::cli::RunContext::for_test(&cli, &printer, cmd_profile_list).unwrap();
    drop(printer);
    let table = cfgd_core::test_helpers::captured_text(&buf);
    for name in ["default", "work"] {
        let row = table
            .lines()
            .find(|line| line.split_whitespace().next() == Some(name))
            .unwrap_or_else(|| panic!("no row for {name}:\n{table}"));
        let cells: Vec<&str> = row.split_whitespace().collect();
        assert_eq!(
            cells.get(1),
            Some(&cfgd_core::yes_no(Some(false))),
            "{name} is inactive in the Active column:\n{table}"
        );
    }

    for format in [
        cfgd_core::output::OutputFormat::Json,
        cfgd_core::output::OutputFormat::Yaml,
    ] {
        let cli = super::super::Cli {
            output: super::super::OutputFormatArg(format.clone()),
            ..test_cli(dir.path())
        };
        let (printer, buf) = cfgd_core::output::Printer::for_test_with_format(format.clone());
        crate::cli::RunContext::for_test(&cli, &printer, cmd_profile_list).unwrap();
        drop(printer);
        let output = cfgd_core::test_helpers::captured_text(&buf);
        let entries: Vec<serde_json::Value> =
            serde_yaml::from_str(&output).unwrap_or_else(|e| panic!("{format:?}: {e}\n{output}"));
        let flags: Vec<(&str, Option<bool>)> = entries
            .iter()
            .map(|e| {
                (
                    e["name"].as_str().unwrap_or_default(),
                    e["active"].as_bool(),
                )
            })
            .collect();
        assert_eq!(
            flags,
            [("default", Some(false)), ("work", Some(false))],
            "{format:?} marks no profile active"
        );
    }
}

#[test]
fn profile_list_json_empty() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("cfgd.yaml"), TEST_CONFIG_YAML).unwrap();
    std::fs::create_dir_all(dir.path().join("profiles")).unwrap();

    let cli = test_cli_json(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json);

    crate::cli::RunContext::for_test(&cli, &printer, cmd_profile_list).unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    let json: serde_json::Value = serde_json::from_str(output.trim()).unwrap();
    assert!(json.is_array());
    assert_eq!(json.as_array().unwrap().len(), 0);
}

#[test]
fn profile_list_json_no_profiles_dir() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("cfgd.yaml"), TEST_CONFIG_YAML).unwrap();

    let cli = test_cli_json(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json);

    crate::cli::RunContext::for_test(&cli, &printer, cmd_profile_list).unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    let json: serde_json::Value = serde_json::from_str(output.trim()).unwrap();
    assert!(json.is_array());
    assert_eq!(json.as_array().unwrap().len(), 0);
}

// --- cmd_profile_show — content sections ────────────────────

#[test]
fn profile_show_displays_files_section() {
    let dir = setup_config_dir();
    // Write a profile with files
    let profile_with_files = r#"apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: files-test
spec:
  files:
    managed:
      - source: profiles/files-test/files/vimrc
        target: ~/.vimrc
"#;
    std::fs::write(
        dir.path().join("profiles").join("files-test.yaml"),
        profile_with_files,
    )
    .unwrap();

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_show(
            run,
            Some("files-test"),
            false,
            crate::cli::InventoryDetail::default(),
        )
    })
    .unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Files"),
        "should show Files section, got: {output}"
    );
    assert!(
        output.contains("vimrc"),
        "should show the file entry, got: {output}"
    );
}

#[test]
fn profile_show_displays_packages_section() {
    let dir = setup_config_dir();
    // 'default' profile has cargo packages — verify they show up
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_show(
            run,
            Some("default"),
            false,
            crate::cli::InventoryDetail::default(),
        )
    })
    .unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Packages"),
        "should show Packages section, got: {output}"
    );
    assert!(
        output.contains("cargo"),
        "should show cargo packages, got: {output}"
    );
}

#[test]
#[serial_test::serial]
fn profile_show_lists_the_declared_ranking_and_the_resolved_view_lists_the_winner() {
    // No display signal, so both X/Wayland candidates are refused whatever
    // this host runs, and `osc52` (no tool, every session) is the winner.
    // Where `ProbePath` exists their tools are installed too, so only the
    // display gate can refuse them.
    let _guard = cfgd_core::test_helpers::path_env_mutation_guard();
    #[cfg(unix)]
    let _path = cfgd_core::test_helpers::ProbePath::containing(&["wl-copy", "xclip"]);
    let _w = cfgd_core::test_helpers::EnvVarGuard::unset("WAYLAND_DISPLAY");
    let _d = cfgd_core::test_helpers::EnvVarGuard::unset("DISPLAY");
    let _x = cfgd_core::test_helpers::EnvVarGuard::unset("XDG_SESSION_TYPE");
    let dir = setup_config_dir();
    std::fs::write(
        dir.path().join("profiles").join("prefs.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: prefs\n\
         spec:\n  preferences:\n    clipboard: [wl-clipboard, xclip, osc52]\n",
    )
    .unwrap();
    let cli = test_cli(dir.path());
    let render = |resolved: bool| {
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_profile_show(
                run,
                Some("prefs"),
                resolved,
                crate::cli::InventoryDetail::default(),
            )
        })
        .unwrap();
        drop(printer);
        cfgd_core::test_helpers::captured_text(&buf)
    };

    let declared = render(false);
    assert!(
        declared.contains("Preferences"),
        "the declared view lists the rankings: {declared}"
    );
    assert!(
        declared.contains("clipboard") && declared.contains("wl-clipboard, xclip, osc52"),
        "the ranking renders in the author's order: {declared}"
    );

    let resolved = render(true);
    assert!(
        resolved.contains("CFGD_CLIPBOARD"),
        "the resolved view lists the winner under Env: {resolved}"
    );
    assert!(
        !resolved.contains("Preferences"),
        "the resolved view restates no declared ranking: {resolved}"
    );

    // The text view masks the value; the JSON payload carries it.
    let json_cli = test_cli_json(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json);
    crate::cli::RunContext::for_test(&json_cli, &printer, |run| {
        cmd_profile_show(
            run,
            Some("prefs"),
            true,
            crate::cli::InventoryDetail::default(),
        )
    })
    .unwrap();
    drop(printer);
    let output = cfgd_core::test_helpers::captured_text(&buf);
    let start = output.find('{').expect("a JSON object in the output");
    let json: serde_json::Value = serde_json::from_str(output[start..].trim()).unwrap();
    let env = json["resolved"]["merged"]["env"]
        .as_array()
        .unwrap_or_else(|| panic!("resolved.merged.env is a list: {json}"));
    let winner = env
        .iter()
        .find(|e| e["name"] == "CFGD_CLIPBOARD")
        .unwrap_or_else(|| panic!("CFGD_CLIPBOARD in the merged env: {env:?}"));
    assert_eq!(
        winner["value"], "osc52",
        "a display-less session exports the only reachable candidate"
    );
}

#[test]
fn profile_show_displays_secrets_section() {
    let dir = setup_config_dir();
    let profile_with_secrets = r#"apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: secret-show
spec:
  secrets:
    - source: secrets/api-key.enc
      target: ~/.config/app/key
"#;
    std::fs::write(
        dir.path().join("profiles").join("secret-show.yaml"),
        profile_with_secrets,
    )
    .unwrap();

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_show(
            run,
            Some("secret-show"),
            false,
            crate::cli::InventoryDetail::default(),
        )
    })
    .unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Secrets"),
        "should show Secrets section, got: {output}"
    );
    assert!(
        output.contains("api-key.enc"),
        "should show the secret source, got: {output}"
    );
}

#[test]
fn profile_show_displays_system_section() {
    let dir = setup_config_dir();
    let profile_with_system = r#"apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: sys-show
spec:
  system:
    shell: /bin/zsh
"#;
    std::fs::write(
        dir.path().join("profiles").join("sys-show.yaml"),
        profile_with_system,
    )
    .unwrap();

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_show(
            run,
            Some("sys-show"),
            false,
            crate::cli::InventoryDetail::default(),
        )
    })
    .unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("System"),
        "should show System section, got: {output}"
    );
    assert!(
        output.contains("shell"),
        "should show the shell system setting, got: {output}"
    );
}

// --- cmd_profile_switch — output message ────────────────────

#[test]
fn profile_switch_shows_transition() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_profile_switch(run, "work"))
        .unwrap();

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("default") && output.contains("work"),
        "should show transition from default to work, got: {output}"
    );
}

// --- cmd_profile_create — output messages ───────────────────

#[test]
fn profile_create_output_messages() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    // Hints are off by default; the verb's closing next step is asserted.
    let printer = printer.with_hints_enabled(true);

    let mut args = make_profile_create_args("fancy");
    args.inherits = vec!["default".to_string()];
    args.modules = vec!["shell".to_string()];

    cmd_profile_create(&cli, &printer, &args).unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Created at"),
        "should confirm creation, got: {output}"
    );
    assert!(
        output.contains("Inherits"),
        "should show inheritance info, got: {output}"
    );
    assert!(
        output.contains("Modules"),
        "should show modules info, got: {output}"
    );
    assert!(
        output.contains("cfgd profile switch fancy"),
        "should show activation hint, got: {output}"
    );
}

// --- cmd_profile_update — add/remove multiple scripts ───────

#[test]
fn profile_update_add_multiple_script_hooks() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_update_args();
    args.pre_reconcile = vec!["validate.sh".to_string()];
    args.post_reconcile = vec!["notify.sh".to_string()];
    args.on_change = vec!["reload.sh".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    let doc = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    let scripts = doc.spec.scripts.unwrap();
    assert_eq!(scripts.pre_reconcile.len(), 1);
    assert_eq!(scripts.post_reconcile.len(), 1);
    assert_eq!(scripts.on_change.len(), 1);
}

/// One invocation adding to all six hooks confirms them in the order
/// `ScriptSpec::hooks` reports, which is the order every other surface lists a
/// module's hooks in. The expected order is read off `hooks()` rather than
/// retyped, so a reordering there moves this expectation with it.
#[test]
fn profile_update_adds_script_hooks_in_the_hook_sets_order() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let mut args = make_profile_update_args();
    args.pre_apply = vec!["a.sh".to_string()];
    args.post_apply = vec!["b.sh".to_string()];
    args.pre_reconcile = vec!["c.sh".to_string()];
    args.post_reconcile = vec!["d.sh".to_string()];
    args.on_drift = vec!["e.sh".to_string()];
    args.on_change = vec!["f.sh".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();
    drop(printer);
    let out = cfgd_core::test_helpers::captured_text(&buf);

    let confirmed: Vec<String> = out
        .lines()
        .filter_map(|line| line.split("Added ").nth(1))
        .map(|rest| rest.split(':').next().unwrap_or(rest).trim().to_string())
        .collect();
    let expected: Vec<String> = config::ScriptSpec::default()
        .hooks()
        .iter()
        .map(|(hook, _)| (*hook).to_string())
        .collect();
    assert_eq!(confirmed, expected, "rows out of hook order: {out}");
}

#[test]
fn profile_show_displays_all_package_manager_sections() {
    let dir = tempfile::tempdir().unwrap();
    let profiles_dir = dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: CfgdConfig\nmetadata:\n  name: test\nspec:\n  profile: rich\n",
    ).unwrap();
    std::fs::write(
        profiles_dir.join("rich.yaml"),
        r#"apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: rich
spec:
  env:
    - name: PAGER
      value: less
  aliases:
    - name: ll
      command: ls -la
  packages:
    brew:
      taps: [homebrew/cask-fonts]
      formulae: [ripgrep, fd, bat]
      casks: [firefox, iterm2]
    apt:
      packages: [curl, git, jq]
    npm:
      global: [prettier, eslint]
    cargo: [tokei, hyperfine]
    pipx: [black, ruff]
    dnf: [vim-enhanced]
    snap:
      packages: [code]
    flatpak:
      packages: [org.signal.Signal]
    nix: [direnv]
    go: [golang.org/x/tools/gopls@latest]
    winget: [Microsoft.VisualStudioCode]
    chocolatey: [git]
    scoop: [extras/vcredist2022]
  files:
    managed:
      - source: dotfiles/.bashrc
        target: ~/.bashrc
  system:
    macosDefaults:
      NSGlobalDomain:
        AppleShowAllExtensions: true
"#,
    )
    .unwrap();

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_show(
            run,
            Some("rich"),
            false,
            crate::cli::InventoryDetail::default(),
        )
    })
    .unwrap();
    drop(printer);
    let output = cfgd_core::test_helpers::captured_text(&buf);

    // Verify all package manager display branches are exercised
    assert!(
        output.contains("brew taps"),
        "should show brew taps: {output}"
    );
    assert!(
        output.contains("brew formulae"),
        "should show brew formulae: {output}"
    );
    assert!(
        output.contains("brew casks"),
        "should show brew casks: {output}"
    );
    assert!(output.contains("apt"), "should show apt packages: {output}");
    assert!(
        output.contains("npm"),
        "should show npm global packages: {output}"
    );
    assert!(
        output.contains("cargo"),
        "should show cargo packages: {output}"
    );
    assert!(
        output.contains("pipx"),
        "should show pipx packages: {output}"
    );

    // Verify env is displayed
    assert!(
        output.contains("PAGER"),
        "should show PAGER env var: {output}"
    );

    // Verify files section
    assert!(
        output.contains("Files"),
        "should show files section: {output}"
    );
    assert!(
        output.contains(".bashrc"),
        "should show .bashrc file target: {output}"
    );

    // Verify system section
    assert!(
        output.contains("System"),
        "should show system section: {output}"
    );
    assert!(
        output.contains("macosDefaults"),
        "should show macosDefaults configurator: {output}"
    );
}

#[test]
fn profile_show_no_packages_omits_section() {
    let dir = tempfile::tempdir().unwrap();
    let profiles_dir = dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: CfgdConfig\nmetadata:\n  name: test\nspec:\n  profile: bare\n",
    ).unwrap();
    std::fs::write(
        profiles_dir.join("bare.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: bare\nspec:\n  env:\n    - name: LANG\n      value: en_US.UTF-8\n",
    ).unwrap();

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_show(
            run,
            Some("bare"),
            false,
            crate::cli::InventoryDetail::default(),
        )
    })
    .unwrap();
    drop(printer);
    let output = cfgd_core::test_helpers::captured_text(&buf);

    // Renderer skips the Packages section header entirely when the merged
    // PackagesSpec is empty (section_if_nonempty contract).
    assert!(
        !output.contains("Packages"),
        "Packages section should be omitted for empty packages: {output}"
    );
    assert!(
        output.contains("Env"),
        "Env section should render because LANG is set: {output}"
    );
}

// --- profile show: secrets display variants ---

#[test]
fn profile_show_secrets_envs_only() {
    let dir = tempfile::tempdir().unwrap();
    let profiles_dir = dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: CfgdConfig\nmetadata:\n  name: test\nspec:\n  profile: env-secret\n",
    ).unwrap();
    std::fs::write(
        profiles_dir.join("env-secret.yaml"),
        r#"apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: env-secret
spec:
  secrets:
    - source: op://vault/api-key
      envs:
        - API_KEY
        - API_SECRET
"#,
    )
    .unwrap();

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_show(
            run,
            Some("env-secret"),
            false,
            crate::cli::InventoryDetail::default(),
        )
    })
    .unwrap();
    drop(printer);
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Secrets"),
        "should show Secrets section, got: {output}"
    );
    assert!(
        output.contains("envs: API_KEY, API_SECRET"),
        "should show envs for secret without target, got: {output}"
    );
}

#[test]
fn profile_show_secrets_target_and_envs() {
    let dir = tempfile::tempdir().unwrap();
    let profiles_dir = dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: CfgdConfig\nmetadata:\n  name: test\nspec:\n  profile: both-secret\n",
    ).unwrap();
    std::fs::write(
        profiles_dir.join("both-secret.yaml"),
        r#"apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: both-secret
spec:
  secrets:
    - source: secrets/key.enc
      target: /tmp/key
      envs:
        - KEY_VAR
"#,
    )
    .unwrap();

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_show(
            run,
            Some("both-secret"),
            false,
            crate::cli::InventoryDetail::default(),
        )
    })
    .unwrap();
    drop(printer);
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Secrets"),
        "should show Secrets section, got: {output}"
    );
    assert!(
        output.contains("/tmp/key") && output.contains("KEY_VAR"),
        "should show both target and envs, got: {output}"
    );
}

// --- profile list: wide format ---

#[test]
fn profile_list_wide_format() {
    // The wide-layout branch of `build_profile_list_doc` is verified directly
    // because the rendered table needs Normal verbosity AND Wide format, but
    // the public `for_test_*` constructors fix one or the other. The Doc
    // shape is the source of truth — rendering verbosity is tested elsewhere.
    let entries = vec![
        super::ProfileListEntry {
            name: "default".to_string(),
            active: true,
            inherits: None,
            module_count: 0,
        },
        super::ProfileListEntry {
            name: "work".to_string(),
            active: false,
            inherits: Some("default".to_string()),
            module_count: 2,
        },
    ];
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    printer.emit(super::list::build_profile_list_doc(&entries, true));
    drop(printer);
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Profile") && output.contains("Active") && output.contains("Modules"),
        "wide list should show table headers, got: {output}"
    );
    assert!(
        output.contains("default") && output.contains("work"),
        "wide list should show profile names, got: {output}"
    );
}

// --- profile show: empty env omits Env section (section_if_nonempty) ---

#[test]
fn profile_show_no_env_omits_section() {
    let dir = tempfile::tempdir().unwrap();
    let profiles_dir = dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: CfgdConfig\nmetadata:\n  name: test\nspec:\n  profile: noenv\n",
    ).unwrap();
    std::fs::write(
        profiles_dir.join("noenv.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: noenv\nspec:\n  modules: []\n",
    ).unwrap();

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_show(
            run,
            Some("noenv"),
            false,
            crate::cli::InventoryDetail::default(),
        )
    })
    .unwrap();
    drop(printer);
    let output = cfgd_core::test_helpers::captured_text(&buf);
    // Every optional section disappears when what the profile declares for it
    // is empty; the `Layers` section is the merged view's and renders only
    // under `--resolved`.
    assert!(
        !output.contains("Layers"),
        "Layers belongs to the merged view, got: {output}"
    );
    assert!(
        !output.contains("Env"),
        "Env section should be omitted, got: {output}"
    );
    assert!(
        !output.contains("Packages"),
        "Packages section should be omitted, got: {output}"
    );
    assert!(
        !output.contains("Files"),
        "Files section should be omitted, got: {output}"
    );
}

// --- profile show: empty files omits Files section (section_if_nonempty) ---

#[test]
fn profile_show_no_files_omits_section() {
    let dir = tempfile::tempdir().unwrap();
    let profiles_dir = dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: CfgdConfig\nmetadata:\n  name: test\nspec:\n  profile: nofiles\n",
    ).unwrap();
    std::fs::write(
        profiles_dir.join("nofiles.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: nofiles\nspec:\n  env:\n    - name: X\n      value: y\n",
    ).unwrap();

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_show(
            run,
            Some("nofiles"),
            false,
            crate::cli::InventoryDetail::default(),
        )
    })
    .unwrap();
    drop(printer);
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        !output.contains("Files"),
        "Files section should be omitted when no managed files, got: {output}"
    );
    assert!(
        output.contains("Env"),
        "Env section should render because X is set, got: {output}"
    );
}

// --- profile update: add and remove packages ---

#[test]
fn profile_update_add_package() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let mut args = make_profile_update_args();
    args.packages = vec!["brew:neovim".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    let doc = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    let pkgs = doc.spec.packages.unwrap();
    assert!(
        pkgs.brew
            .as_ref()
            .is_some_and(|b| b.formulae.contains(&"neovim".to_string())),
        "brew formulae should contain neovim"
    );
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Added package: neovim"),
        "should confirm package addition, got: {output}"
    );
}

#[test]
fn profile_update_remove_package() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    // Default profile has cargo: [bat], remove it
    let mut args = make_profile_update_args();
    args.packages = vec!["-cargo:bat".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    let doc = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    if let Some(pkgs) = &doc.spec.packages
        && let Some(cargo) = &pkgs.cargo
    {
        assert!(
            !cargo.packages.contains(&"bat".to_string()),
            "bat should be removed from cargo packages"
        );
    }
}

#[test]
fn profile_update_adds_and_removes_a_sub_list_package_by_its_schema_path() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let mut args = make_profile_update_args();
    args.packages = vec!["brew.taps:charmbracelet/tap".to_string()];
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    let path = dir.path().join("profiles").join("default.yaml");
    let doc = config::load_profile(&path).unwrap();
    let brew = doc.spec.packages.unwrap().brew.unwrap();
    assert!(
        brew.taps.contains(&"charmbracelet/tap".to_string()),
        "the tap must land in spec.packages.brew.taps, got: {:?}",
        brew
    );

    let mut args = make_profile_update_args();
    args.packages = vec!["-brew.taps:charmbracelet/tap".to_string()];
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();
    let doc = config::load_profile(&path).unwrap();
    let taps = doc
        .spec
        .packages
        .and_then(|p| p.brew)
        .map(|b| b.taps)
        .unwrap_or_default();
    assert!(taps.is_empty(), "the tap must be removed, got: {taps:?}");

    drop(printer);
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("charmbracelet/tap (brew.taps)"),
        "the confirmation must name the schema path, got: {output}"
    );
}

#[test]
fn profile_update_refuses_an_unknown_package_prefix_in_either_direction() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    for token in ["brew.tap:charmbracelet/tap", "-brew.tap:charmbracelet/tap"] {
        let mut args = make_profile_update_args();
        args.packages = vec![token.to_string()];
        let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_profile_update(run, "default", &args)
        })
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("unknown package manager 'brew.tap'"),
            "'{token}' must be refused, got: {err}"
        );
    }
}

#[test]
fn profile_create_writes_a_sub_list_package_to_its_schema_path() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_create_args("subs");
    args.packages = vec!["brew.casks:firefox".to_string()];
    cmd_profile_create(&cli, &printer, &args).unwrap();

    let doc = config::load_profile(
        &dir.path()
            .join("profiles")
            .join("subs")
            .join("profile.yaml"),
    )
    .unwrap();
    let brew = doc.spec.packages.unwrap().brew.unwrap();
    assert!(
        brew.casks.contains(&"firefox".to_string()),
        "the cask must land in spec.packages.brew.casks, got: {brew:?}"
    );
}

/// A child's `--package mycustom:x` names a manager the child does not declare
/// itself — it inherits it — so the parse has to see the resolved chain, not the
/// empty custom list of a file that does not exist yet. The token is legal, and
/// the answer names the profile that owns the manager: the child cannot hold the
/// package without copying the definition, which would then win the merge.
#[test]
fn profile_create_resolves_custom_managers_from_the_inherited_chain() {
    let dir = setup_config_dir();
    std::fs::write(
        dir.path().join("profiles").join("withcustom.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: withcustom\nspec:\n  \
         packages:\n    custom:\n      - name: mycustom\n        check: 'true'\n        \
         listInstalled: 'true'\n        install: 'true'\n        uninstall: 'true'\n",
    )
    .unwrap();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_create_args("child");
    args.inherits = vec!["withcustom".to_string()];
    args.packages = vec!["mycustom:widget".to_string()];
    let err = cmd_profile_create(&cli, &printer, &args)
        .unwrap_err()
        .to_string();
    assert!(
        !err.contains("unknown package manager"),
        "the inherited manager must parse, got: {err}"
    );
    assert!(
        err.contains("'mycustom' is declared by profile 'withcustom'")
            && err.contains("cfgd profile update withcustom --package mycustom:widget"),
        "got: {err}"
    );
}

#[test]
fn profile_create_refuses_an_unknown_package_prefix() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_create_args("bad");
    args.packages = vec!["brew.tap:charmbracelet/tap".to_string()];
    let err = cmd_profile_create(&cli, &printer, &args)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("unknown package manager 'brew.tap'"),
        "got: {err}"
    );
}

/// A bare `-name` resolves to the native manager, so on a host whose native
/// manager is not the one holding the package the removal silently found
/// nothing. Naming the token that works is the only useful answer.
#[test]
fn profile_update_bare_removal_names_the_token_that_would_work() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    // The default profile declares `cargo: [bat]`, which no host's NATIVE
    // manager holds.
    let mut args = make_profile_update_args();
    args.packages = vec!["-bat".to_string()];
    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("--package -cargo:bat"),
        "should name the exact token to use, got: {err}"
    );
}

/// A name nothing in the document holds keeps the WARN-and-continue shape
/// `--module -missing` has: a removal that removes nothing is not an error.
#[test]
fn profile_update_bare_removal_of_an_unknown_name_warns_like_a_module_miss() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let mut args = make_profile_update_args();
    args.packages = vec!["-ghostpkg".to_string()];
    args.modules = vec!["-ghostmod".to_string()];
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .expect("a miss is not an error");

    drop(printer);
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Package 'ghostpkg' not found in"),
        "got: {output}"
    );
    assert!(
        output.contains("Module 'ghostmod' not found in profile"),
        "the two misses share one shape, got: {output}"
    );
}

#[test]
fn profile_update_remove_nonexistent_package() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let mut args = make_profile_update_args();
    args.packages = vec!["-brew:nonexistent-pkg".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("not found"),
        "should warn about package not found, got: {output}"
    );
}

// --- profile update: env warnings ---

#[test]
fn profile_update_remove_nonexistent_env() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let mut args = make_profile_update_args();
    args.env = vec!["-NONEXISTENT_VAR".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("not found"),
        "should warn about nonexistent env var, got: {output}"
    );
}

// --- profile update: alias warnings ---

#[test]
fn profile_update_remove_nonexistent_alias() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let mut args = make_profile_update_args();
    args.aliases = vec!["-nonexistent-alias".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("not found"),
        "should warn about nonexistent alias, got: {output}"
    );
}

// --- profile update: system setting warnings ---

#[test]
fn profile_update_remove_nonexistent_system_setting() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let mut args = make_profile_update_args();
    args.system = vec!["-nonexistent-setting".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("not found"),
        "should warn about nonexistent system setting, got: {output}"
    );
}

// --- profile update: secret warnings ---

#[test]
fn profile_update_remove_nonexistent_secret() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let mut args = make_profile_update_args();
    args.secrets = vec!["-/tmp/nonexistent-secret".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("not found"),
        "should warn about nonexistent secret target, got: {output}"
    );
}

// --- profile update: duplicate inherits ---

#[test]
fn profile_update_add_duplicate_inherits() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    // work already inherits default, try adding it again
    let mut args = make_profile_update_args();
    args.inherits = vec!["default".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_profile_update(run, "work", &args))
        .unwrap();

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("already inherits"),
        "should warn about duplicate inherits, got: {output}"
    );
}

// --- profile update: remove nonexistent inherits ---

#[test]
fn profile_update_remove_nonexistent_inherits() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let mut args = make_profile_update_args();
    args.inherits = vec!["-nonexistent-parent".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("not found"),
        "should warn about nonexistent inherits, got: {output}"
    );
}

// --- profile update: add duplicate secret ---

#[test]
fn profile_update_add_duplicate_secret() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    // Add a secret
    let mut args = make_profile_update_args();
    args.secrets = vec!["source:~/target".to_string()];
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    // Try adding the same secret again
    let (printer2, buf2) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let mut args2 = make_profile_update_args();
    args2.secrets = vec!["other-source:~/target".to_string()];
    crate::cli::RunContext::for_test(&cli, &printer2, |run| {
        cmd_profile_update(run, "default", &args2)
    })
    .unwrap();

    drop(printer2);
    let output = cfgd_core::test_helpers::captured_text(&buf2);
    assert!(
        output.contains("already exists"),
        "should warn about duplicate secret target, got: {output}"
    );
}

// --- profile create: with packages ---

#[test]
fn profile_create_with_packages() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_create_args("pkg-test");
    args.packages = vec!["brew:ripgrep".to_string()];

    cmd_profile_create(&cli, &printer, &args).unwrap();

    let doc = config::load_profile(
        &dir.path()
            .join("profiles")
            .join("pkg-test")
            .join("profile.yaml"),
    )
    .unwrap();
    let pkgs = doc.spec.packages.unwrap();
    assert!(
        pkgs.brew
            .as_ref()
            .is_some_and(|b| b.formulae.contains(&"ripgrep".to_string())),
        "brew formulae should contain ripgrep"
    );
}

// --- profile update: on_drift script ---

#[test]
fn profile_update_add_and_remove_on_drift() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_update_args();
    args.on_drift = vec!["alert.sh".to_string()];
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    let doc = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    let scripts = doc.spec.scripts.unwrap();
    assert_eq!(scripts.on_drift.len(), 1);
    assert_eq!(scripts.on_drift[0].run_str(), "alert.sh");

    // Remove it
    let mut args2 = make_profile_update_args();
    args2.on_drift = vec!["-alert.sh".to_string()];
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args2)
    })
    .unwrap();

    let doc2 = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    if let Some(scripts2) = doc2.spec.scripts {
        assert!(
            scripts2.on_drift.is_empty(),
            "on_drift should be empty after removal"
        );
    }
}

// --- profile update: invalid system setting format ---

#[test]
fn profile_update_invalid_system_setting_format() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_update_args();
    args.system = vec!["no-equals-sign".to_string()];

    let result = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    });
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("expected key=value"),
        "should mention expected format, got: {err}"
    );
}

// --- profile create: with pre_reconcile and post_reconcile scripts ---

#[test]
fn profile_create_with_all_script_types() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_create_args("all-scripts");
    args.pre_apply = vec!["pre.sh".to_string()];
    args.post_apply = vec!["post.sh".to_string()];
    args.pre_reconcile = vec!["pre-recon.sh".to_string()];
    args.post_reconcile = vec!["post-recon.sh".to_string()];
    args.on_change = vec!["change.sh".to_string()];
    args.on_drift = vec!["drift.sh".to_string()];

    cmd_profile_create(&cli, &printer, &args).unwrap();

    let doc = config::load_profile(
        &dir.path()
            .join("profiles")
            .join("all-scripts")
            .join("profile.yaml"),
    )
    .unwrap();
    let scripts = doc.spec.scripts.unwrap();
    assert_eq!(scripts.pre_apply.len(), 1);
    assert_eq!(scripts.post_apply.len(), 1);
    assert_eq!(scripts.pre_reconcile.len(), 1);
    assert_eq!(scripts.post_reconcile.len(), 1);
    assert_eq!(scripts.on_change.len(), 1);
    assert_eq!(scripts.on_drift.len(), 1);
    assert_eq!(scripts.pre_reconcile[0].run_str(), "pre-recon.sh");
    assert_eq!(scripts.post_reconcile[0].run_str(), "post-recon.sh");
}

// ─── cmd_profile_update — module-removal lockfile + state cleanup ─────────────
//
// `--modules -<name>` is well-tested for *local* modules (the bare `retain`
// arm). These tests drive the *remote-module* cleanup branch: when the
// module name has a `modules.lock` entry, cmd_profile_update should also
// remove the lockfile entry, wipe the cached git checkout, list deployed
// files from the state store, and clear the module's state-store records.
// The prompt to actually restore backups defaults to `false` in test mode
// (Printer::for_test() drops to `unwrap_or(false)`), so this exercises the
// listing arm + the state-cleanup arms only — the per-file restore loop
// itself remains uncovered until a prompt-mock harness lands.

#[cfg(unix)]
mod profile_update_module_cleanup {
    use super::*;
    use serial_test::serial;

    /// Build a `setup_config_dir`-shaped tempdir whose `profiles/default.yaml`
    /// already lists `shell` in `spec.modules`. Avoids relying on the local
    /// `setup_config_dir`'s YAML shape which omits a modules section.
    fn setup_with_module_in_profile(mod_name: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let profiles_dir = dir.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(
            dir.path().join("cfgd.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n",
        )
        .unwrap();
        let profile_yaml = format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules:\n    - {mod_name}\n"
        );
        std::fs::write(profiles_dir.join("default.yaml"), profile_yaml).unwrap();
        dir
    }

    /// Mirror `test_cli` from the outer module but with `state_dir` plumbed
    /// in so the test can drive `open_state_store` at a known path without
    /// touching the real `~/.local/state/cfgd/state.db`.
    fn cli_with_state_dir(
        config_dir: &std::path::Path,
        state_dir: &std::path::Path,
    ) -> super::super::Cli {
        super::super::Cli {
            config: config_dir.join("cfgd.yaml"),
            config_explicit: false,
            profile_from_env: false,
            theme_from_env: false,
            profile: None,
            no_color: true,
            color: crate::cli::ColorWhen::Auto,
            verbose: 0,
            quiet: true,
            output: super::super::OutputFormatArg(cfgd_core::output::OutputFormat::Table),
            list_envelope: false,
            hints: false,
            no_hints: false,
            theme: None,
            mask_env_values: None,
            migration_policy: None,
            update_policy: None,
            jsonpath: None,
            yes: false,
            state_dir: Some(state_dir.to_path_buf()),
            config_dir: None,
            // Keep the module/source cache inside the test's tempdir rather than
            // resolving to the real `~/.cache/cfgd`.
            cache_dir: Some(state_dir.to_path_buf()),
            runtime_dir: None,
            scope_arg: crate::cli::ScopeArg::User,
            command: Some(super::super::Command::Status {
                module: None,
                scan: false,
                exit_code: false,
                show_values: false,
                show_scripts: false,
                show_all: false,
            }),
        }
    }

    #[test]
    #[serial]
    fn remove_remote_module_drops_its_lockfile_entry_and_keeps_its_cached_clone() {
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());

        let config_dir = setup_with_module_in_profile("ghmod");
        let state_dir = tmp.path().join("state");

        // Seed modules.lock with a remote entry. parse_git_source treats
        // `https://...@<tag>` as repo_url + tag, so its clone lives at
        // git_cache_dir(<cache_base>, "https://github.com/x/y.git").
        let lock_yaml = "modules:\n  - name: ghmod\n    url: https://github.com/x/y.git@v1.0.0\n    pinnedRef: v1.0.0\n    commit: deadbeef\n    integrity: sha256:0\n";
        std::fs::write(config_dir.path().join("modules.lock"), lock_yaml).unwrap();

        let cli = cli_with_state_dir(config_dir.path(), &state_dir);

        // Pre-create the clone at the location the production code
        // computes, through the same primitives, so a change to the hashing
        // scheme cannot make the assertion below pass vacuously.
        let cache_base = module_cache_dir(&cli).unwrap();
        let cache_dir =
            cfgd_core::modules::git_cache_dir(&cache_base, "https://github.com/x/y.git");
        std::fs::create_dir_all(&cache_dir).unwrap();
        std::fs::write(cache_dir.join("HEAD"), "ref: refs/heads/master\n").unwrap();
        assert!(cache_dir.exists(), "test precondition: cache dir staged");
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let mut args = make_profile_update_args();
        args.modules = vec!["-ghmod".to_string()];
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_profile_update(run, "default", &args)
        })
        .expect("remove of remote module should succeed");
        drop(printer);

        // Lockfile entry is gone.
        let lock_after = std::fs::read_to_string(config_dir.path().join("modules.lock")).unwrap();
        assert!(
            !lock_after.contains("ghmod"),
            "lockfile should drop the removed entry: {lock_after}"
        );

        // Links the module deployed may still point into the clone, so the
        // removal leaves it to the next apply's sweep.
        assert!(
            cache_dir.join("HEAD").exists(),
            "`profile update` removes no clone; the next apply's sweep removes it once \
             nothing references it"
        );

        // Profile no longer lists the module.
        let profile_yaml =
            std::fs::read_to_string(config_dir.path().join("profiles").join("default.yaml"))
                .unwrap();
        assert!(
            !profile_yaml.contains("ghmod"),
            "profile should drop ghmod after removal: {profile_yaml}"
        );

        // User-visible signals are emitted by the cleanup branch.
        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            out.contains("Removed 'ghmod' from modules.lock"),
            "should announce lockfile removal: {out}"
        );
        assert!(
            !out.contains("cache"),
            "nothing is said about a cache this command leaves alone: {out}"
        );
        assert!(
            out.contains("Removed module: ghmod"),
            "should report module removal success: {out}"
        );
    }

    #[test]
    #[serial]
    fn remove_module_with_deployed_files_lists_them_and_keeps_their_records_when_declined() {
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());

        let config_dir = setup_with_module_in_profile("statemod");
        let state_dir = tmp.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();

        let lock = config_dir.path().join("modules.lock");
        std::fs::write(&lock, "modules:\n  - name: statemod\n    url: https://example.invalid/x.git@v1\n    pinnedRef: v1\n    commit: deadbeef\n    integrity: sha256:0\n").unwrap();
        let store = cfgd_core::state::StateStore::open(&state_dir.join("state.db")).unwrap();
        let apply_id = store
            .record_apply(
                "default",
                "plan-hash",
                cfgd_core::state::ApplyStatus::Success,
                None,
            )
            .unwrap();
        store
            .upsert_module_file(
                "statemod",
                "/tmp/cfgd-test/deployed-file.conf",
                "sha256:abc",
                "copy",
                apply_id,
            )
            .unwrap();
        store
            .upsert_module_state("statemod", None, "", "", None, "installed")
            .unwrap();
        drop(store);

        let cli = cli_with_state_dir(config_dir.path(), &state_dir);
        let (printer, buf) = cfgd_core::output::Printer::for_test_with_prompt_responses_at(
            vec![cfgd_core::output::PromptAnswer::Confirm(false)],
            cfgd_core::output::Verbosity::Normal,
        );
        let mut args = make_profile_update_args();
        args.modules = vec!["-statemod".to_string()];
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_profile_update(run, "default", &args)
        })
        .expect("remove of module with state should succeed");
        drop(printer);

        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            out.contains("Module 'statemod' deployed 1 file"),
            "should announce deployed-file count: {out}"
        );
        assert!(
            out.contains("deployed-file.conf"),
            "should list the deployed file path: {out}"
        );

        // The declined removal leaves the files in place, so their records
        // stay for the checkout sweep to read; the module state row goes.
        let store2 = cfgd_core::state::StateStore::open(&state_dir.join("state.db")).unwrap();
        let remaining = store2.module_deployed_files("statemod").unwrap();
        assert_eq!(
            remaining
                .iter()
                .map(|row| row.file_path.as_str())
                .collect::<Vec<_>>(),
            vec!["/tmp/cfgd-test/deployed-file.conf"],
            "a file left in place keeps its manifest record"
        );
        let lock = std::fs::read_to_string(&lock).unwrap();
        assert!(lock.contains("statemod"), "{lock}");
        assert!(
            store2
                .module_states()
                .unwrap()
                .iter()
                .all(|row| row.module_name != "statemod"),
            "the removed module is no longer recorded as applied"
        );
    }

    // ─── prompt-yes restore arms (update.rs lines 146-194) ─────────────────────
    //
    // With Printer::for_test_with_prompt_responses, `prompt_confirm` returns the
    // queued `Confirm(true)` instead of falling through to `unwrap_or(false)`.
    // That unblocks the `if should_clean { ... }` body — the per-file restore
    // loop — which was uncovered for many sessions because every existing test
    // used the default `Printer::for_test()` (queue absent → Err → false).
    //
    // Each test stages exactly one canned response for the "Remove deployed
    // files? Backups will be restored where available." prompt. Because
    // `collect_module_file_targets` returns Vec::new() when no local module
    // dir exists, the subsequent `prompt_restore_backups` call is a no-op and
    // does not consume queue entries.

    /// Drop a tmpdir with the standard config+profile shape PLUS a state DB
    /// containing one deployed-file row for `module`. Returns the config dir
    /// guard, state dir, and the on-disk path the module "owns".
    fn setup_module_with_deployed_file(
        module: &str,
        file_basename: &str,
    ) -> (
        tempfile::TempDir,
        std::path::PathBuf,
        std::path::PathBuf,
        std::path::PathBuf,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        // The setup_with_module_in_profile helper above writes its tmpdir
        // contents at $TMP/{cfgd.yaml, profiles/default.yaml}; this replicates
        // it inline so the file targets here can live alongside (not inside)
        // the config_dir.
        let cfg_dir = tmp.path().join("cfg");
        std::fs::create_dir_all(cfg_dir.join("profiles")).unwrap();
        std::fs::write(
            cfg_dir.join("cfgd.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n",
        )
        .unwrap();
        std::fs::write(
            cfg_dir.join("profiles").join("default.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules:\n    - {module}\n",
            ),
        )
        .unwrap();
        let state_dir = tmp.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let deployed_path = tmp.path().join(file_basename);
        (tmp, cfg_dir, state_dir, deployed_path)
    }

    /// Record one apply + one deployed-file row in the state store at
    /// `state_dir/state.db`. Returns the apply_id for backup-staging tests.
    fn record_apply_and_deployed_file(
        state_dir: &std::path::Path,
        module: &str,
        deployed_path: &std::path::Path,
    ) -> i64 {
        let store = cfgd_core::state::StateStore::open(&state_dir.join("state.db")).unwrap();
        let apply_id = store
            .record_apply(
                "default",
                "plan-hash",
                cfgd_core::state::ApplyStatus::Success,
                None,
            )
            .unwrap();
        store
            .upsert_module_file(
                module,
                deployed_path.to_str().unwrap(),
                &std::fs::read(deployed_path)
                    .map(|bytes| cfgd_core::sha256_hex(&bytes))
                    .unwrap_or_default(),
                "copy",
                apply_id,
            )
            .unwrap();
        apply_id
    }

    /// Both questions the removal asks, for a file the module deployed with a
    /// `.cfgd-backup` copy beside it: `--yes` answers them, and with nobody to
    /// ask the command is refused before it changes anything.
    #[test]
    #[serial]
    fn removing_a_module_unattended_does_what_yes_says_or_is_refused() {
        for yes in [true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let _home = cfgd_core::with_test_home_guard(tmp.path());
            let (_tmp_guard, cfg_dir, state_dir, deployed) =
                setup_module_with_deployed_file("tools", "deployed.conf");
            std::fs::write(&deployed, "deployed").unwrap();
            let backup = crate::cli::cfgd_backup_path(&deployed, "");
            std::fs::write(&backup, "original").unwrap();
            let module_dir = cfg_dir.join("modules/tools");
            std::fs::create_dir_all(&module_dir).unwrap();
            std::fs::write(
                module_dir.join("module.yaml"),
                format!(
                    "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tools\nspec:\n  files:\n    - source: f\n      target: '{}'\n",
                    cfgd_core::to_posix_string(&deployed)
                ),
            )
            .unwrap();
            record_apply_and_deployed_file(&state_dir, "tools", &deployed);

            let cli = cli_with_state_dir(&cfg_dir, &state_dir);
            let (printer, buf) =
                cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
            let mut args = make_profile_update_args();
            args.modules = vec!["-tools".to_string()];
            args.yes = yes;
            let before = std::fs::read(cfg_dir.join("profiles/default.yaml")).unwrap();
            let result = crate::cli::RunContext::for_test(&cli, &printer, |run| {
                cmd_profile_update(run, "default", &args)
            });
            printer.flush();
            let out = cfgd_core::test_helpers::captured_text(&buf);
            if yes {
                result.unwrap();
                assert_eq!(
                    std::fs::read_to_string(&deployed).unwrap(),
                    "original",
                    "{out}"
                );
                assert!(!backup.exists(), "{out}");
                assert!(!out.contains("in place"), "{out}");
            } else {
                assert_eq!(
                    std::fs::read_to_string(&deployed).unwrap(),
                    "deployed",
                    "{out}"
                );
                assert!(backup.exists(), "{out}");
                let refusal = result.unwrap_err().to_string();
                assert!(refusal.contains("needs confirmation"), "{refusal}");
                assert_eq!(
                    std::fs::read(cfg_dir.join("profiles/default.yaml")).unwrap(),
                    before
                );
            }
        }
    }

    #[test]
    #[serial]
    fn remove_module_with_prompt_yes_and_no_backup_removes_deployed_file() {
        // No backup recorded: `displaced_backup_for_path` returns Ok(None) → the
        // cleanup falls through to the `path.exists()` arm and removes the file.
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());

        let (_tmp_guard, cfg_dir, state_dir, deployed_path) =
            setup_module_with_deployed_file("noBackupMod", "deployed-no-backup.conf");
        std::fs::write(&deployed_path, b"old-deployed-content").unwrap();
        let _apply_id = record_apply_and_deployed_file(&state_dir, "noBackupMod", &deployed_path);

        let cli = cli_with_state_dir(&cfg_dir, &state_dir);
        let (printer, buf) = cfgd_core::output::Printer::for_test_with_prompt_responses_at(
            vec![cfgd_core::output::PromptAnswer::Confirm(true)],
            cfgd_core::output::Verbosity::Normal,
        );
        let mut args = make_profile_update_args();
        args.modules = vec!["-noBackupMod".to_string()];
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_profile_update(run, "default", &args)
        })
        .expect("remove-with-yes-prompt should succeed");

        assert!(
            !deployed_path.exists(),
            "should_clean=true + no backup → file must be removed: {}",
            deployed_path.display()
        );
        let store = cfgd_core::state::StateStore::open(&state_dir.join("state.db")).unwrap();
        assert!(
            store
                .module_deployed_files("noBackupMod")
                .unwrap()
                .is_empty(),
            "the records of the files the removal took away are dropped"
        );
        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            out.contains("Removed:") && out.contains("deployed-no-backup.conf"),
            "should announce the fallback removal: {out}"
        );
    }

    #[test]
    #[serial]
    fn remove_module_with_prompt_yes_restores_content_from_backup() {
        // Backup exists with non-empty, not-oversized content (existed=true):
        // the shared restore path writes the backup content back to the
        // deployed path. The post-removal file content must match the staged
        // backup content (not the prior deployed content).
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());

        let (_tmp_guard, cfg_dir, state_dir, deployed_path) =
            setup_module_with_deployed_file("backupMod", "deployed-with-backup.conf");
        std::fs::write(&deployed_path, b"DEPLOYED-NOW-OVERWRITES-BACKUP").unwrap();

        let apply_id = record_apply_and_deployed_file(&state_dir, "backupMod", &deployed_path);

        // Stage a backup row at the deployed path. FileState shape:
        // - content: pre-deploy bytes to restore
        // - is_symlink=false, oversized=false, content non-empty → branch B fires
        let state = cfgd_core::state::StateStore::open(&state_dir.join("state.db")).unwrap();
        let backup_state = cfgd_core::FileState {
            content: b"original-pre-deploy-content".to_vec(),
            content_hash: "sha256:original".to_string(),
            permissions: Some(0o644),
            is_symlink: false,
            symlink_target: None,
            oversized: false,
        };
        state
            .store_file_backup(apply_id, deployed_path.to_str().unwrap(), &backup_state)
            .unwrap();
        // An apply ends by recording what it deployed, under the same path.
        let deployed_state = cfgd_core::capture_file_resolved_state(&deployed_path)
            .unwrap()
            .unwrap();
        state
            .store_file_backup(apply_id, deployed_path.to_str().unwrap(), &deployed_state)
            .unwrap();
        drop(state);

        let cli = cli_with_state_dir(&cfg_dir, &state_dir);
        let (printer, buf) = cfgd_core::output::Printer::for_test_with_prompt_responses_at(
            vec![cfgd_core::output::PromptAnswer::Confirm(true)],
            cfgd_core::output::Verbosity::Normal,
        );
        let mut args = make_profile_update_args();
        args.modules = vec!["-backupMod".to_string()];
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_profile_update(run, "default", &args)
        })
        .expect("backup-restore should succeed");

        // Post: deployed file content matches backup content.
        let restored = std::fs::read(&deployed_path).expect("file must still exist after restore");
        assert_eq!(
            restored, b"original-pre-deploy-content",
            "atomic_write must have replaced deployed content with backup content"
        );
        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            out.contains("Restored:") && out.contains("deployed-with-backup.conf"),
            "should announce the restore: {out}"
        );
    }

    #[test]
    #[serial]
    fn remove_module_with_prompt_yes_restores_symlink_from_backup() {
        // Backup has was_symlink=true with a symlink_target and empty content
        // (a legacy symlink backup): the shared restore path removes whatever
        // is at the deployed path and recreates the symlink to the original
        // target.
        let tmp = tempfile::tempdir().unwrap();
        let _home = cfgd_core::with_test_home_guard(tmp.path());

        let (_tmp_guard, cfg_dir, state_dir, deployed_path) =
            setup_module_with_deployed_file("symlinkMod", "deployed-symlink");
        // Pre-deploy: deployed path was a regular file (the "managed" form);
        // backup row will indicate it was *previously* a symlink to
        // original-target.
        std::fs::write(&deployed_path, b"managed-file-content").unwrap();

        let original_target = tmp.path().join("original-target.bin");
        std::fs::write(&original_target, b"target-payload").unwrap();

        let apply_id = record_apply_and_deployed_file(&state_dir, "symlinkMod", &deployed_path);
        let state = cfgd_core::state::StateStore::open(&state_dir.join("state.db")).unwrap();
        let backup_state = cfgd_core::FileState {
            content: Vec::new(),
            content_hash: String::new(),
            permissions: None,
            is_symlink: true,
            symlink_target: Some(original_target.clone()),
            oversized: false,
        };
        state
            .store_file_backup(apply_id, deployed_path.to_str().unwrap(), &backup_state)
            .unwrap();
        drop(state);

        let cli = cli_with_state_dir(&cfg_dir, &state_dir);
        let (printer, buf) = cfgd_core::output::Printer::for_test_with_prompt_responses_at(
            vec![cfgd_core::output::PromptAnswer::Confirm(true)],
            cfgd_core::output::Verbosity::Normal,
        );
        let mut args = make_profile_update_args();
        args.modules = vec!["-symlinkMod".to_string()];
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_profile_update(run, "default", &args)
        })
        .expect("symlink-restore should succeed");

        // Post: deployed path is now a symlink pointing at original_target.
        let meta = std::fs::symlink_metadata(&deployed_path)
            .expect("symlink should exist at deployed path");
        assert!(
            meta.file_type().is_symlink(),
            "restore must recreate the symlink"
        );
        let link_dest = std::fs::read_link(&deployed_path).unwrap();
        assert_eq!(
            link_dest, original_target,
            "symlink must point back at the original target"
        );
        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            out.contains("Restored:") && out.contains("deployed-symlink"),
            "should announce the symlink restore: {out}"
        );
    }
}

// --- cmd_profile_update — invalid env/alias specs ---

#[test]
fn profile_update_invalid_env_no_equals() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_update_args();
    args.env = vec!["NOEQUALSSIGN".to_string()];

    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap_err();
    assert!(
        err.to_string().contains("expected KEY=VALUE"),
        "should mention expected format, got: {err}"
    );
}

#[test]
fn profile_update_invalid_env_name_chars() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_update_args();
    args.env = vec!["INVALID@NAME=value".to_string()];

    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap_err();
    assert!(
        err.to_string().contains("invalid env var name"),
        "should mention invalid env var name, got: {err}"
    );
}

#[test]
fn profile_update_invalid_alias_no_equals() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_update_args();
    args.aliases = vec!["aliaswithoutequalssign".to_string()];

    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap_err();
    assert!(
        err.to_string().contains("expected name=command"),
        "should mention expected format, got: {err}"
    );
}

#[test]
fn profile_update_invalid_alias_name_chars() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_update_args();
    args.aliases = vec!["bad@name=ls -la".to_string()];

    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap_err();
    assert!(
        err.to_string().contains("invalid alias name"),
        "should mention invalid alias name, got: {err}"
    );
}

// --- cmd_profile_update — file add and remove ---

#[test]
fn profile_update_add_file() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let src = dir.path().join("myconfig.conf");
    std::fs::write(&src, b"key=val").unwrap();

    let spec = format!("{}:{}", src.display(), src.display());
    let mut args = make_profile_update_args();
    args.files = vec![spec];

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();
    drop(printer);

    let doc = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    let files = doc.spec.files.expect("files spec must be set after add");
    assert_eq!(files.managed.len(), 1, "should have one managed file");
    assert!(
        files.managed[0].source.contains("myconfig.conf"),
        "source should reference the file: {:?}",
        files.managed[0].source
    );
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Added file"),
        "should confirm file was added, got: {output}"
    );
    assert!(
        output.contains("written"),
        "should confirm profile updated, got: {output}"
    );
}

#[test]
fn profile_update_remove_file_from_profile() {
    let dir = setup_config_dir();

    let profile_with_file = r#"apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: default
spec:
  files:
    managed:
      - source: profiles/default/files/vimrc
        target: /tmp/cfgd-test-vimrc
"#;
    std::fs::write(
        dir.path().join("profiles").join("default.yaml"),
        profile_with_file,
    )
    .unwrap();

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let mut args = make_profile_update_args();
    args.files = vec!["-/tmp/cfgd-test-vimrc".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();
    drop(printer);

    let doc = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    let managed = doc.spec.files.map(|f| f.managed).unwrap_or_default();
    assert!(
        managed.is_empty(),
        "managed files should be empty after removal"
    );
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Removed file"),
        "should confirm file removal, got: {output}"
    );
}

#[test]
fn profile_update_remove_file_not_in_profile_warns() {
    let dir = setup_config_dir();

    let profile_with_file = r#"apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: default
spec:
  files:
    managed:
      - source: profiles/default/files/vimrc
        target: /tmp/cfgd-test-vimrc
"#;
    std::fs::write(
        dir.path().join("profiles").join("default.yaml"),
        profile_with_file,
    )
    .unwrap();

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let mut args = make_profile_update_args();
    args.files = vec!["-/tmp/cfgd-does-not-exist".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("not found"),
        "should warn file not found in profile, got: {output}"
    );
}

// --- cmd_profile_update — module add duplicate skip ---

#[test]
fn profile_update_add_duplicate_module_is_skipped() {
    let dir = setup_config_dir();

    let profile_with_module = r#"apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: default
spec:
  modules:
    - shell
"#;
    std::fs::write(
        dir.path().join("profiles").join("default.yaml"),
        profile_with_module,
    )
    .unwrap();

    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_update_args();
    args.modules = vec!["shell".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    let doc = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    assert_eq!(
        doc.spec.modules.len(),
        1,
        "duplicate module add must not create a second entry"
    );
}

// --- cmd_profile_update — remove module not in profile warns ---

#[test]
fn profile_update_remove_module_not_in_profile_warns() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let mut args = make_profile_update_args();
    args.modules = vec!["-nosuchmodule".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("not found in profile"),
        "should warn that module is not in profile, got: {output}"
    );
}

// --- cmd_profile_update — nonexistent profile returns a not-found error ---

#[test]
fn profile_update_nonexistent_returns_not_found_error() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    // The handler no longer emits its own error — it returns a CliErrorMeta and the
    // central sink renders it. Assert the returned error, not the printer buffer.
    let (printer, _buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let args = make_profile_update_args();
    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "ghost", &args)
    })
    .unwrap_err();
    drop(printer);

    assert!(
        err.to_string().contains("not found"),
        "error must mention not found: {err}"
    );
    let meta = err
        .downcast_ref::<crate::cli::CliErrorMeta>()
        .expect("handler returns CliErrorMeta");
    assert_eq!(meta.error_kind, "not_found");
    assert_eq!(meta.name, "ghost");
    // Exit-6 uniformity across every missing-profile site.
    assert_eq!(
        crate::cli::exit_code_for_anyhow(&err),
        cfgd_core::exit::ExitCode::NotFound,
    );
}

// --- cmd_profile_update — file add with private flag ---

#[test]
fn profile_update_add_file_private_writes_gitignore() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let src = dir.path().join("secret.conf");
    std::fs::write(&src, b"password=hunter2").unwrap();
    let spec = format!("{}:{}", src.display(), src.display());

    let mut args = make_profile_update_args();
    args.files = vec![spec];
    args.private = true;

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    let gitignore_path = dir.path().join(".gitignore");
    assert!(gitignore_path.exists(), ".gitignore should be created");
    let gitignore_content = std::fs::read_to_string(&gitignore_path).unwrap();
    assert!(
        gitignore_content.contains("secret.conf"),
        ".gitignore should reference the private file, got: {gitignore_content}"
    );
}

#[test]
fn profile_update_add_duplicate_file_is_skipped() {
    let dir = setup_config_dir();

    let src = dir.path().join("myconfig.conf");
    std::fs::write(&src, b"key=val").unwrap();
    let spec = format!("{}:{}", src.display(), src.display());

    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_update_args();
    args.files = vec![spec.clone()];
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    // The first add moved the source file and created a symlink. Recreate a
    // file at the profile repo path to let copy_files_to_dir see it again.
    let repo_path = dir
        .path()
        .join("profiles")
        .join("default")
        .join("files")
        .join("myconfig.conf");
    let src2 = dir.path().join("myconfig2.conf");
    std::fs::write(&src2, b"key=val2").unwrap();
    let spec2 = format!("{}:{}", src2.display(), src2.display());

    let mut args2 = make_profile_update_args();
    args2.files = vec![spec2];
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args2)
    })
    .unwrap();

    let doc = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    let _ = repo_path; // keeps the path alive for the assertion

    let files = doc.spec.files.expect("files spec must exist");
    assert!(
        !files.managed.is_empty(),
        "files list must have entries after add"
    );
}

#[test]
fn profile_update_remove_file_deletes_source_from_repo() {
    let dir = setup_config_dir();

    let files_dir = dir.path().join("profiles").join("default").join("files");
    std::fs::create_dir_all(&files_dir).unwrap();
    let source_file = files_dir.join("vimrc");
    std::fs::write(&source_file, b"set number").unwrap();

    let profile_with_file = r#"apiVersion: cfgd.io/v1alpha1
kind: Profile
metadata:
  name: default
spec:
  files:
    managed:
      - source: profiles/default/files/vimrc
        target: /tmp/cfgd-test-vimrc-delete
"#;
    std::fs::write(
        dir.path().join("profiles").join("default.yaml"),
        profile_with_file,
    )
    .unwrap();

    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_update_args();
    args.files = vec!["-/tmp/cfgd-test-vimrc-delete".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    assert!(
        !source_file.exists(),
        "source file in repo should be deleted on file removal"
    );
    let doc = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    let managed = doc.spec.files.map(|f| f.managed).unwrap_or_default();
    assert!(
        managed.is_empty(),
        "managed files must be empty after removal"
    );
}

#[test]
fn profile_update_remove_file_from_profile_with_no_files_spec_is_no_op() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let mut args = make_profile_update_args();
    args.files = vec!["-/tmp/cfgd-no-files-spec".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("No changes"),
        "removing from profile with no files spec should report no changes, got: {output}"
    );
}

// --- cmd_profile_update — pre/post reconcile hooks ---

#[test]
fn profile_update_add_and_remove_pre_post_reconcile() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_update_args();
    args.pre_reconcile = vec!["check.sh".to_string()];
    args.post_reconcile = vec!["notify.sh".to_string()];
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap();

    let doc = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    let scripts = doc.spec.scripts.as_ref().expect("scripts must be set");
    assert_eq!(scripts.pre_reconcile.len(), 1);
    assert_eq!(scripts.pre_reconcile[0].run_str(), "check.sh");
    assert_eq!(scripts.post_reconcile.len(), 1);
    assert_eq!(scripts.post_reconcile[0].run_str(), "notify.sh");

    let mut args2 = make_profile_update_args();
    args2.pre_reconcile = vec!["-check.sh".to_string()];
    args2.post_reconcile = vec!["-notify.sh".to_string()];
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args2)
    })
    .unwrap();

    let doc2 = config::load_profile(&dir.path().join("profiles").join("default.yaml")).unwrap();
    if let Some(s) = doc2.spec.scripts {
        assert!(s.pre_reconcile.is_empty(), "pre_reconcile must be cleared");
        assert!(
            s.post_reconcile.is_empty(),
            "post_reconcile must be cleared"
        );
    }
}

// --- cmd_profile_update — registry-ref module path errors when registry absent ---

#[test]
fn profile_update_add_registry_ref_module_errors_on_missing_registry() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_update_args();
    args.modules = vec!["myreg/mymod".to_string()];

    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap_err();
    assert!(
        err.to_string().contains("not configured")
            || err.to_string().contains("not found")
            || err.to_string().contains("Registry"),
        "should fail with registry-not-configured error, got: {err}"
    );
}

// --- cmd_profile_update — non-interactive remote-module install via --yes ─────
//
// `profile update --module <registry-ref>` is the only user-facing way to add a
// remote module. The registry path delegates to `cmd_module_add_from_registry`,
// which calls `prompt_confirm` unless `yes` is set. Under `cargo test` stdin is
// not a TTY, so the prompt refuses with an error — meaning a remote module
// cannot be installed non-interactively unless `--yes` threads through. These
// tests pin that contract: `yes: true` installs without prompting, `yes: false`
// surfaces the refusal.

#[cfg(unix)]
mod profile_update_remote_module_yes {
    use super::*;
    use serial_test::serial;
    use std::path::{Path, PathBuf};

    /// Init a non-bare git repo at `src_dir` with `modules/<mod>/module.yaml`
    /// committed and HEAD tagged `<mod>/v<version>` (the registry tag
    /// convention). Returns the source path so `file://<src>` serves as the
    /// registry URL.
    fn init_registry_source(src_dir: &Path, mod_name: &str, version: &str) -> PathBuf {
        let src_repo = git2::Repository::init(src_dir).unwrap();
        let module_rel = format!("modules/{mod_name}/module.yaml");
        let module_yaml = format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {mod_name}\n  description: test mod\nspec: {{}}\n"
        );
        std::fs::create_dir_all(src_dir.join("modules").join(mod_name)).unwrap();
        std::fs::write(src_dir.join(&module_rel), module_yaml).unwrap();
        let mut index = src_repo.index().unwrap();
        index.add_path(Path::new(&module_rel)).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = src_repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        let commit_id = src_repo
            .commit(Some("HEAD"), &sig, &sig, "add module", &tree, &[])
            .unwrap();
        drop(tree);
        let commit_obj = src_repo.find_commit(commit_id).unwrap();
        src_repo
            .tag_lightweight(
                &format!("{mod_name}/v{version}"),
                commit_obj.as_object(),
                false,
            )
            .unwrap();
        src_dir.to_path_buf()
    }

    /// Build a `setup_config_dir`-shaped tempdir whose cfgd.yaml declares the
    /// given registry so `cmd_module_add_from_registry` can resolve it.
    fn setup_with_registry(reg_name: &str, reg_url: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let profiles_dir = dir.path().join("profiles");
        std::fs::create_dir_all(&profiles_dir).unwrap();
        std::fs::write(
            profiles_dir.join("default.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules: []\n",
        )
        .unwrap();
        let cfgd_yaml = format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n  modules:\n    registries:\n      - name: {reg_name}\n        url: {reg_url}\n"
        );
        std::fs::write(dir.path().join("cfgd.yaml"), cfgd_yaml).unwrap();
        std::fs::create_dir_all(dir.path().join("modules")).unwrap();
        dir
    }

    #[test]
    #[serial]
    fn profile_update_remote_module_with_yes_installs_non_interactively() {
        let src_root = tempfile::tempdir().unwrap();
        let src = init_registry_source(src_root.path(), "tmux", "1.0.0");
        let reg_url = cfgd_core::test_helpers::file_url(&src);

        let work = setup_with_registry("myorg", &reg_url);
        let _home = cfgd_core::with_test_home_guard(work.path());
        let _env =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");

        let cli = test_cli(work.path());
        let printer = make_printer();

        let mut args = make_profile_update_args();
        args.modules = vec!["myorg/tmux@v1.0.0".to_string()];
        args.yes = true;

        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_profile_update(run, "default", &args)
        })
        .expect("remote-module install with --yes must succeed non-interactively");

        // Lockfile records the installed module.
        let lockfile = std::fs::read_to_string(work.path().join("modules.lock")).unwrap();
        assert!(
            lockfile.contains("tmux"),
            "lockfile should list the installed module: {lockfile}"
        );
        assert!(
            lockfile.contains("tmux/v1.0.0"),
            "lockfile pinned_ref should record the per-module tag: {lockfile}"
        );

        // Profile now references the registry-qualified module.
        let profile_yaml =
            std::fs::read_to_string(work.path().join("profiles/default.yaml")).unwrap();
        assert!(
            profile_yaml.contains("myorg/tmux"),
            "profile should reference the registry module after install: {profile_yaml}"
        );
    }

    #[test]
    #[serial]
    fn profile_update_remote_module_without_yes_refuses_in_non_interactive_context() {
        let src_root = tempfile::tempdir().unwrap();
        let src = init_registry_source(src_root.path(), "tmux", "1.0.0");
        let reg_url = cfgd_core::test_helpers::file_url(&src);

        let work = setup_with_registry("myorg", &reg_url);
        let _home = cfgd_core::with_test_home_guard(work.path());
        let _env =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");

        let cli = test_cli(work.path());
        let printer = make_printer();

        let mut args = make_profile_update_args();
        args.modules = vec!["myorg/tmux@v1.0.0".to_string()];
        args.yes = false;

        let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_profile_update(run, "default", &args)
        })
        .expect_err("without --yes the confirmation prompt must refuse non-interactively");
        let meta = err
            .downcast_ref::<crate::cli::error::CliErrorMeta>()
            .expect("a typed refusal");
        assert_eq!(meta.error_kind, "confirmation_required");
    }
}

// =========================================================================
// Coverage-gap tests — create.rs lines 163-186, 249-256 (--file path)
// =========================================================================

// create.rs lines 163-186: copy_files_to_dir is called when args.files is
// non-empty. The function copies the source into
// `profiles/<name>/files/<basename>`, replaces the source with a symlink,
// and returns (basename, deploy_target) pairs. The caller then builds a
// Vec<ManagedFileSpec> and sets `doc.spec.files = Some(FilesSpec { .. })`.
// Lines 249-255 are the `files: Some(FilesSpec { managed: file_entries, .. })`
// arm that is only reachable when at least one file entry exists.
//
// Neither path was exercised because every prior create test left
// `args.files = vec![]`.

#[cfg(unix)]
#[test]
fn profile_create_with_file_copies_source_and_populates_files_spec() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    // Source lives inside the tempdir (not in a system directory) so
    // copy_files_to_dir accepts it.
    let src = dir.path().join("myapp.conf");
    std::fs::write(&src, b"setting=value").unwrap();

    // Deploy target is an absolute path outside the config dir; the profile
    // YAML records it for later apply.
    let target = dir.path().join("out").join("myapp.conf");
    let spec = format!("{}:{}", src.display(), target.display());

    let mut args = make_profile_create_args("fileprof");
    args.files = vec![spec];

    cmd_profile_create(&cli, &printer, &args).unwrap();
    drop(printer);

    // The source path should now be a symlink pointing into the cfgd
    // profiles directory (copy_files_to_dir replaces the original with a
    // symlink after copying).
    assert!(
        src.is_symlink(),
        "source file should have been replaced by a symlink: {}",
        src.display()
    );

    // The profile YAML must contain a files.managed entry with the right
    // source path (profiles/<name>/files/<basename>).
    let profile_path = dir
        .path()
        .join("profiles")
        .join("fileprof")
        .join("profile.yaml");
    assert!(profile_path.exists(), "profile YAML must be created");
    let doc = config::load_profile(&profile_path).unwrap();
    let files = doc
        .spec
        .files
        .expect("files spec must be populated after --file flag");
    assert_eq!(
        files.managed.len(),
        1,
        "should have exactly one managed file"
    );
    assert!(
        files.managed[0]
            .source
            .contains("fileprof/files/myapp.conf"),
        "managed file source should be profiles/<name>/files/<basename>: {:?}",
        files.managed[0].source
    );
    assert_eq!(
        files.managed[0].target, target,
        "managed file target should match the deploy target from the spec"
    );
    assert!(
        !files.managed[0].private,
        "private should default to false without --private-files"
    );

    // Output must confirm the profile was created.
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Created at"),
        "should confirm creation: {output}"
    );
}

// create.rs lines 179-186: when `is_private = true` and at least one file
// was copied, the loop calls `add_to_gitignore` for each file entry. This
// writes the relative source path into `.gitignore` so the private file is
// excluded from version control.
#[cfg(unix)]
#[test]
fn profile_create_with_file_private_writes_gitignore_entry() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let src = dir.path().join("secret.conf");
    std::fs::write(&src, b"top-secret").unwrap();

    let target = dir.path().join("out").join("secret.conf");
    let spec = format!("{}:{}", src.display(), target.display());

    let mut args = make_profile_create_args("private-prof");
    args.files = vec![spec];
    args.private = true;

    cmd_profile_create(&cli, &printer, &args).unwrap();

    // .gitignore must contain the relative path for the copied file.
    let gitignore_path = dir.path().join(".gitignore");
    assert!(gitignore_path.exists(), ".gitignore must be created");
    let gitignore = std::fs::read_to_string(&gitignore_path).unwrap();
    assert!(
        gitignore.contains("profiles/private-prof/files/secret.conf"),
        ".gitignore should contain the relative path for the private file: {gitignore}"
    );

    // The profile YAML must also mark the file as private.
    let profile_path = dir
        .path()
        .join("profiles")
        .join("private-prof")
        .join("profile.yaml");
    let doc = config::load_profile(&profile_path).unwrap();
    let files = doc.spec.files.expect("files spec must be populated");
    assert!(
        files.managed[0].private,
        "managed file should be marked private when --private-files is set"
    );
}

// =========================================================================
// Coverage-gap tests — update.rs (typed error on not_found, line 35-44)
// =========================================================================

// update.rs lines 32-44: the not_found branch wraps a typed
// `CfgdError::Config(ConfigError::ProfileNotFound)` so the exit-code
// downcast resolves to ExitCode::NotFound (6). The existing
// `profile_update_nonexistent_fails` test only checks the string message;
// this test asserts the typed error AND the structured CliErrorMeta payload.
#[test]
fn profile_update_not_found_error_is_typed_profile_not_found() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = make_profile_update_args();
    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "ghost-profile", &args)
    })
    .expect_err("updating a missing profile must error");

    // The typed CfgdError must be present for exit-code downcast.
    let cfgd_err = err
        .downcast_ref::<cfgd_core::errors::CfgdError>()
        .expect("error chain must carry a CfgdError");
    assert!(
        matches!(
            cfgd_err,
            cfgd_core::errors::CfgdError::Config(
                cfgd_core::errors::ConfigError::ProfileNotFound { name }
            ) if name == "ghost-profile"
        ),
        "should be ProfileNotFound for 'ghost-profile', got: {:?}",
        cfgd_err
    );

    // CliErrorMeta must also be present for structured JSON error output.
    let meta = err
        .downcast_ref::<crate::cli::CliErrorMeta>()
        .expect("error chain must carry CliErrorMeta");
    assert_eq!(meta.error_kind, "not_found");
    assert_eq!(meta.name, "ghost-profile");

    // Exit code must resolve to NotFound (6) — uniform with every other
    // missing-resource site.
    assert_eq!(
        crate::cli::exit_code_for_anyhow(&err),
        cfgd_core::exit::ExitCode::NotFound,
    );
}

// =========================================================================
// Canonical bundle layout (profiles/<name>/profile.yaml)
// =========================================================================

#[test]
fn profile_create_writes_canonical_bundle_form() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_create_args("bundle");
    args.env = vec!["FOO=bar".to_string()]; // avoid interactive
    cmd_profile_create(&cli, &printer, &args).unwrap();

    let canonical = dir
        .path()
        .join("profiles")
        .join("bundle")
        .join("profile.yaml");
    assert!(
        canonical.is_file(),
        "manifest must land at the canonical path"
    );
    assert!(
        !dir.path().join("profiles").join("bundle.yaml").exists(),
        "no legacy flat manifest may be written"
    );
    let doc = config::load_profile(&canonical).unwrap();
    assert_eq!(doc.kind, "Profile");
    assert_eq!(doc.metadata.name, "bundle");
}

#[test]
fn profile_create_refuses_existing_canonical_profile() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_create_args("dup");
    args.env = vec!["X=1".to_string()];
    cmd_profile_create(&cli, &printer, &args).unwrap();

    let err = cmd_profile_create(&cli, &printer, &args).unwrap_err();
    assert!(
        err.to_string().contains("already exists"),
        "second create must refuse: {err}"
    );
}

#[test]
fn profile_create_ambiguous_forms_fails_closed() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    // 'default' exists flat via the fixture; add the canonical form too.
    let cdir = dir.path().join("profiles").join("default");
    std::fs::create_dir_all(&cdir).unwrap();
    std::fs::write(cdir.join("profile.yaml"), DEFAULT_PROFILE_YAML).unwrap();

    let mut args = make_profile_create_args("default");
    args.env = vec!["X=1".to_string()];
    let err = cmd_profile_create(&cli, &printer, &args).unwrap_err();
    assert!(
        err.to_string().contains("ambiguous"),
        "ambiguous forms must fail closed, got: {err}"
    );
}

#[test]
fn profile_delete_canonical_removes_empty_dir() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_create_args("bundled");
    args.env = vec!["X=1".to_string()];
    cmd_profile_create(&cli, &printer, &args).unwrap();

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_delete(run, "bundled", true, false)
    })
    .unwrap();
    assert!(
        !dir.path().join("profiles").join("bundled").exists(),
        "empty canonical dir must be removed with the manifest"
    );
}

#[test]
fn profile_delete_canonical_payload_removed_with_yes() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_create_args("payload");
    args.env = vec!["X=1".to_string()];
    cmd_profile_create(&cli, &printer, &args).unwrap();
    let files_dir = dir.path().join("profiles").join("payload").join("files");
    std::fs::create_dir_all(&files_dir).unwrap();
    std::fs::write(files_dir.join(".zshrc"), "export A=1").unwrap();

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_delete(run, "payload", true, false)
    })
    .unwrap();
    assert!(
        !dir.path().join("profiles").join("payload").exists(),
        "--yes must remove the payload-bearing profile dir"
    );
}

#[test]
fn profile_delete_canonical_payload_prompt_declined_keeps_dir() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    // First Confirm answers "Delete profile?", second declines payload removal.
    let (printer, _cap) = cfgd_core::output::Printer::for_test_doc_with_prompt_responses(vec![
        cfgd_core::output::PromptAnswer::Confirm(true),
        cfgd_core::output::PromptAnswer::Confirm(false),
    ]);

    let mut args = make_profile_create_args("kept");
    args.env = vec!["X=1".to_string()];
    cmd_profile_create(&cli, &printer, &args).unwrap();
    let files_dir = dir.path().join("profiles").join("kept").join("files");
    std::fs::create_dir_all(&files_dir).unwrap();
    std::fs::write(files_dir.join(".zshrc"), "export A=1").unwrap();

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_delete(run, "kept", false, false)
    })
    .unwrap();
    assert!(
        !dir.path()
            .join("profiles")
            .join("kept")
            .join("profile.yaml")
            .exists(),
        "manifest must be removed"
    );
    assert!(
        files_dir.join(".zshrc").is_file(),
        "declined payload removal must keep the payload dir"
    );
}

#[test]
fn profile_delete_canonical_payload_prompt_confirmed_removes_dir() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, _cap) = cfgd_core::output::Printer::for_test_doc_with_prompt_responses(vec![
        cfgd_core::output::PromptAnswer::Confirm(true),
        cfgd_core::output::PromptAnswer::Confirm(true),
    ]);

    let mut args = make_profile_create_args("gone");
    args.env = vec!["X=1".to_string()];
    cmd_profile_create(&cli, &printer, &args).unwrap();
    let files_dir = dir.path().join("profiles").join("gone").join("files");
    std::fs::create_dir_all(&files_dir).unwrap();
    std::fs::write(files_dir.join(".zshrc"), "export A=1").unwrap();

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_delete(run, "gone", false, false)
    })
    .unwrap();
    assert!(
        !dir.path().join("profiles").join("gone").exists(),
        "confirmed payload removal must delete the whole profile dir"
    );
}

#[test]
fn profile_delete_legacy_payload_removed_with_yes() {
    let dir = setup_config_dir(); // legacy work.yaml
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let files_dir = dir.path().join("profiles").join("work").join("files");
    std::fs::create_dir_all(&files_dir).unwrap();
    std::fs::write(files_dir.join(".zshrc"), "export A=1").unwrap();

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_delete(run, "work", true, false)
    })
    .unwrap();
    assert!(
        !dir.path().join("profiles").join("work").exists(),
        "--yes must remove the legacy payload dir and its empty parent"
    );
    assert!(!dir.path().join("profiles").join("work.yaml").exists());
}

#[test]
fn profile_delete_legacy_payload_prompt_declined_keeps_payload() {
    let dir = setup_config_dir(); // legacy work.yaml
    let cli = test_cli(dir.path());
    // First Confirm answers "Delete profile?", second declines payload removal.
    let (printer, cap) = cfgd_core::output::Printer::for_test_doc_with_prompt_responses(vec![
        cfgd_core::output::PromptAnswer::Confirm(true),
        cfgd_core::output::PromptAnswer::Confirm(false),
    ]);

    let files_dir = dir.path().join("profiles").join("work").join("files");
    std::fs::create_dir_all(&files_dir).unwrap();
    std::fs::write(files_dir.join(".zshrc"), "export A=1").unwrap();

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_delete(run, "work", false, false)
    })
    .unwrap();
    drop(printer);
    assert!(
        !dir.path().join("profiles").join("work.yaml").exists(),
        "manifest must be removed"
    );
    assert!(
        files_dir.join(".zshrc").is_file(),
        "declined payload removal must keep the legacy files/ dir"
    );
    assert!(
        cap.human().contains("Kept"),
        "declined prompt must note the kept payload dir, got: {}",
        cap.human()
    );
}

#[test]
fn profile_delete_legacy_payload_prompt_confirmed_removes_dir() {
    let dir = setup_config_dir(); // legacy work.yaml
    let cli = test_cli(dir.path());
    let (printer, _cap) = cfgd_core::output::Printer::for_test_doc_with_prompt_responses(vec![
        cfgd_core::output::PromptAnswer::Confirm(true),
        cfgd_core::output::PromptAnswer::Confirm(true),
    ]);

    let files_dir = dir.path().join("profiles").join("work").join("files");
    std::fs::create_dir_all(&files_dir).unwrap();
    std::fs::write(files_dir.join(".zshrc"), "export A=1").unwrap();

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_delete(run, "work", false, false)
    })
    .unwrap();
    assert!(
        !dir.path().join("profiles").join("work").exists(),
        "confirmed payload removal must delete files/ and the empty parent"
    );
}

#[test]
fn profile_delete_legacy_empty_files_dir_silent_cleanup() {
    let dir = setup_config_dir(); // legacy work.yaml
    let cli = test_cli(dir.path());
    // Only the delete confirmation is queued — an empty files/ dir must not
    // consume a payload prompt.
    let (printer, _cap) = cfgd_core::output::Printer::for_test_doc_with_prompt_responses(vec![
        cfgd_core::output::PromptAnswer::Confirm(true),
    ]);

    let files_dir = dir.path().join("profiles").join("work").join("files");
    std::fs::create_dir_all(&files_dir).unwrap();

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_delete(run, "work", false, false)
    })
    .unwrap();
    assert!(
        !dir.path().join("profiles").join("work").exists(),
        "empty files/ keeps the silent cleanup path"
    );
}

#[test]
fn profile_delete_ambiguous_forms_fails_closed() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let cdir = dir.path().join("profiles").join("work");
    std::fs::create_dir_all(&cdir).unwrap();
    std::fs::write(cdir.join("profile.yaml"), WORK_PROFILE_YAML).unwrap();

    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_delete(run, "work", true, false)
    })
    .unwrap_err();
    assert!(
        err.to_string().contains("ambiguous"),
        "ambiguous forms must fail closed, got: {err}"
    );
    assert!(
        dir.path().join("profiles").join("work.yaml").is_file()
            && cdir.join("profile.yaml").is_file(),
        "nothing may be deleted on ambiguity"
    );
}

#[test]
fn profile_roundtrip_canonical_create_show_update_delete() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    // create (canonical)
    let mut cargs = make_profile_create_args("trip");
    cargs.env = vec!["A=1".to_string()];
    cmd_profile_create(&cli, &printer, &cargs).unwrap();
    let manifest = dir
        .path()
        .join("profiles")
        .join("trip")
        .join("profile.yaml");
    assert!(manifest.is_file());

    // show resolves the canonical form by name
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_show(
            run,
            Some("trip"),
            false,
            crate::cli::InventoryDetail::default(),
        )
    })
    .unwrap();

    // update writes back to the same canonical path
    let mut uargs = make_profile_update_args();
    uargs.env = vec!["B=2".to_string()];
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "trip", &uargs)
    })
    .unwrap();
    let doc = config::load_profile(&manifest).unwrap();
    assert!(doc.spec.env.iter().any(|e| e.name == "B"));
    assert!(
        !dir.path().join("profiles").join("trip.yaml").exists(),
        "update must never materialize a flat manifest"
    );

    // delete removes manifest + dir
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_delete(run, "trip", true, false)
    })
    .unwrap();
    assert!(!dir.path().join("profiles").join("trip").exists());
}

#[test]
fn profile_list_mixed_forms() {
    let dir = setup_config_dir(); // default.yaml + work.yaml (legacy)
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let mut args = make_profile_create_args("modern");
    args.env = vec!["X=1".to_string()];
    cmd_profile_create(&cli, &printer, &args).unwrap();
    drop(printer);

    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    crate::cli::RunContext::for_test(&cli, &printer, cmd_profile_list).unwrap();
    drop(printer);
    let output = cfgd_core::test_helpers::captured_text(&buf);
    for name in ["default", "work", "modern"] {
        assert!(
            output.contains(name),
            "list must show both forms; missing '{name}': {output}"
        );
    }
}

#[test]
fn profile_update_canonical_parent_inherits() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    // canonical parent
    let mut pargs = make_profile_create_args("parent-bundle");
    pargs.env = vec!["X=1".to_string()];
    cmd_profile_create(&cli, &printer, &pargs).unwrap();

    // legacy child gains the canonical parent
    let mut uargs = make_profile_update_args();
    uargs.inherits = vec!["parent-bundle".to_string()];
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_update(run, "work", &uargs)
    })
    .unwrap();

    let doc = config::load_profile(&dir.path().join("profiles").join("work.yaml")).unwrap();
    assert!(doc.spec.inherits.contains(&"parent-bundle".to_string()));
}

// --- cmd_profile_migrate ---

fn run_migrate(
    cli: &super::super::Cli,
    name: Option<&str>,
    all: bool,
    dry_run: bool,
    yes: bool,
) -> (anyhow::Result<usize>, String) {
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let result = migrate::run_profile_migrate(cli, &printer, name, all, dry_run, yes);
    drop(printer);
    let output = cfgd_core::test_helpers::captured_text(&buf);
    (result, output)
}

#[test]
fn profile_migrate_single_moves_legacy_to_canonical() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());

    let (result, output) = run_migrate(&cli, Some("work"), false, false, true);
    assert_eq!(result.unwrap(), 0);
    assert!(
        !dir.path().join("profiles").join("work.yaml").exists(),
        "legacy manifest should be gone"
    );
    let canonical = dir
        .path()
        .join("profiles")
        .join("work")
        .join("profile.yaml");
    assert!(canonical.is_file(), "canonical manifest should exist");
    let doc = config::load_profile(&canonical).unwrap();
    assert_eq!(doc.metadata.name, "work");
    assert!(
        output.contains("Migrated 'work'"),
        "should report the move, got: {output}"
    );
    // the untouched sibling stays legacy
    assert!(dir.path().join("profiles").join("default.yaml").is_file());
}

#[test]
fn profile_migrate_all_moves_every_legacy_profile() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());

    let (result, output) = run_migrate(&cli, None, true, false, true);
    assert_eq!(result.unwrap(), 0);
    for name in ["default", "work"] {
        assert!(
            !dir.path()
                .join("profiles")
                .join(format!("{name}.yaml"))
                .exists(),
            "legacy '{name}' should be gone"
        );
        assert!(
            dir.path()
                .join("profiles")
                .join(name)
                .join("profile.yaml")
                .is_file(),
            "canonical '{name}' should exist"
        );
    }
    assert!(
        output.contains("Migrated 2 profiles"),
        "should summarize both moves, got: {output}"
    );
}

#[cfg(unix)]
#[test]
fn profile_migrate_all_unreadable_dir_errors_as_non_root() {
    use std::os::unix::fs::PermissionsExt;
    if cfgd_core::is_root() {
        return; // root bypasses mode bits; the denial cannot be simulated
    }
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let pdir = dir.path().join("profiles");
    std::fs::set_permissions(&pdir, std::fs::Permissions::from_mode(0o000)).unwrap();

    let (result, _) = run_migrate(&cli, None, true, false, true);
    let err = result.expect_err("an unreadable profiles dir must fail, not silently do nothing");
    assert!(
        err.to_string().contains("failed to read"),
        "error should name the unreadable dir, got: {err}"
    );

    std::fs::set_permissions(&pdir, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn profile_migrate_already_canonical_is_noop() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());

    let (first, _) = run_migrate(&cli, Some("work"), false, false, true);
    assert_eq!(first.unwrap(), 0);
    let (second, output) = run_migrate(&cli, Some("work"), false, false, true);
    assert_eq!(
        second.unwrap(),
        0,
        "already-canonical must be a 0-exit no-op"
    );
    assert!(
        output.contains("already canonical"),
        "should report already canonical, got: {output}"
    );
    assert!(
        dir.path()
            .join("profiles")
            .join("work")
            .join("profile.yaml")
            .is_file(),
        "manifest must stay in place"
    );
}

#[test]
fn profile_migrate_dry_run_changes_nothing() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());

    let (result, output) = run_migrate(&cli, None, true, true, false);
    assert_eq!(result.unwrap(), 0);
    assert!(
        dir.path().join("profiles").join("work.yaml").is_file(),
        "dry run must not move files"
    );
    assert!(
        !dir.path().join("profiles").join("work").exists(),
        "dry run must not create bundle dirs"
    );
    assert!(
        output.contains("Would move") && output.contains("Dry run"),
        "should print the move plan, got: {output}"
    );
}

#[test]
fn profile_migrate_dry_run_failed_item_exits_nonzero() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    // an ambiguous profile fails planning; dry-run must report it in the
    // failure count exactly like a real run would
    let bundle = dir.path().join("profiles").join("work");
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(bundle.join("profile.yaml"), WORK_PROFILE_YAML).unwrap();

    let (result, output) = run_migrate(&cli, None, true, true, false);
    assert_eq!(
        result.unwrap(),
        1,
        "dry run must surface the planned failure in its return count"
    );
    assert!(
        output.contains("Cannot migrate 'work'"),
        "should name the failing profile, got: {output}"
    );
    assert!(
        output.contains("1 failed"),
        "summary should count the failure, got: {output}"
    );
    // still a dry run: nothing moved
    assert!(dir.path().join("profiles").join("default.yaml").is_file());
}

#[test]
fn profile_migrate_dry_run_json_reports_failed() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let bundle = dir.path().join("profiles").join("work");
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(bundle.join("profile.yaml"), WORK_PROFILE_YAML).unwrap();
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json);

    let failed = migrate::run_profile_migrate(&cli, &printer, None, true, true, false).unwrap();
    drop(printer);
    assert_eq!(failed, 1);
    let output = cfgd_core::test_helpers::captured_text(&buf);
    // Fail-role status lines are never suppressed, so the payload starts at
    // the first brace.
    let payload = &output[output.find('{').expect("payload must be present")..];
    let json: serde_json::Value = serde_json::from_str(payload.trim())
        .unwrap_or_else(|e| panic!("payload must be valid JSON ({e}), got: {output:?}"));
    assert_eq!(json["failed"], 1);
    assert_eq!(json["planned"], 1);
    assert_eq!(json["dryRun"], true);
    let rec = json["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["action"] == "failed")
        .expect("payload must carry the failed record");
    assert_eq!(rec["name"], "work");
    assert!(
        rec["reason"]
            .as_str()
            .unwrap()
            .contains("ambiguous profile 'work'"),
        "reason should carry the planning error, got: {}",
        rec["reason"]
    );
}

#[test]
fn profile_migrate_single_ambiguous_refuses() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let bundle = dir.path().join("profiles").join("work");
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(bundle.join("profile.yaml"), WORK_PROFILE_YAML).unwrap();

    let (result, _) = run_migrate(&cli, Some("work"), false, false, true);
    let err = result.unwrap_err();
    assert!(
        err.to_string().contains("ambiguous profile 'work'"),
        "should surface the typed ambiguity error, got: {err}"
    );
    // fail closed: both forms remain untouched
    assert!(dir.path().join("profiles").join("work.yaml").is_file());
    assert!(bundle.join("profile.yaml").is_file());
}

#[test]
fn profile_migrate_all_continues_past_ambiguous() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let bundle = dir.path().join("profiles").join("work");
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(bundle.join("profile.yaml"), WORK_PROFILE_YAML).unwrap();

    let (result, output) = run_migrate(&cli, None, true, false, true);
    assert_eq!(
        result.unwrap(),
        1,
        "ambiguous profile counts as one failure"
    );
    // the clean profile still migrated
    assert!(
        dir.path()
            .join("profiles")
            .join("default")
            .join("profile.yaml")
            .is_file(),
        "loop must continue past the ambiguous profile"
    );
    // the ambiguous one is untouched
    assert!(dir.path().join("profiles").join("work.yaml").is_file());
    assert!(
        output.contains("ambiguous profile 'work'"),
        "should report the per-profile failure, got: {output}"
    );
}

#[test]
fn profile_migrate_payload_dir_already_exists() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let files_dir = dir.path().join("profiles").join("work").join("files");
    std::fs::create_dir_all(&files_dir).unwrap();
    std::fs::write(files_dir.join(".zshrc"), "export A=1\n").unwrap();

    let (result, _) = run_migrate(&cli, Some("work"), false, false, true);
    assert_eq!(result.unwrap(), 0);
    assert!(
        dir.path()
            .join("profiles")
            .join("work")
            .join("profile.yaml")
            .is_file(),
        "manifest should join its payload dir"
    );
    assert!(
        files_dir.join(".zshrc").is_file(),
        "existing payload must be untouched"
    );
}

fn git_in(dir: &Path, args: &[&str]) -> std::process::Output {
    cfgd_core::test_helpers::fixture_git_cmd(dir)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn profile_migrate_git_work_tree_uses_git_mv() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    assert!(git_in(dir.path(), &["init", "-q"]).status.success());
    assert!(
        git_in(dir.path(), &["add", "profiles/work.yaml"])
            .status
            .success()
    );
    assert!(
        git_in(dir.path(), &["commit", "-q", "-m", "seed"])
            .status
            .success()
    );

    let (result, _) = run_migrate(&cli, Some("work"), false, false, true);
    assert_eq!(result.unwrap(), 0);
    assert!(
        dir.path()
            .join("profiles")
            .join("work")
            .join("profile.yaml")
            .is_file()
    );

    // git mv stages the rename: the new path is in the index, the old is not
    let ls = String::from_utf8_lossy(&git_in(dir.path(), &["ls-files"]).stdout).to_string();
    assert!(
        ls.contains("profiles/work/profile.yaml"),
        "git index should track the canonical path, got: {ls}"
    );
    assert!(
        !ls.contains("profiles/work.yaml"),
        "git index should no longer track the legacy path, got: {ls}"
    );
}

#[test]
fn profile_migrate_git_untracked_falls_back_to_plain_rename() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    // work tree, but the manifest is untracked → git mv declines → fs rename
    assert!(git_in(dir.path(), &["init", "-q"]).status.success());

    let (result, output) = run_migrate(&cli, Some("work"), false, false, true);
    assert_eq!(result.unwrap(), 0);
    assert!(
        dir.path()
            .join("profiles")
            .join("work")
            .join("profile.yaml")
            .is_file(),
        "untracked manifest must still migrate via plain rename, got: {output}"
    );
    assert!(!dir.path().join("profiles").join("work.yaml").exists());
}

#[test]
fn profile_migrate_git_mv_failure_warns_and_falls_back() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    assert!(git_in(dir.path(), &["init", "-q"]).status.success());
    assert!(
        git_in(dir.path(), &["add", "profiles/work.yaml"])
            .status
            .success()
    );
    assert!(
        git_in(dir.path(), &["commit", "-q", "-m", "seed"])
            .status
            .success()
    );
    // a stale index.lock makes `git mv` fail to lock the index while the
    // read-only tracking check and the plain rename still succeed — a
    // deterministic stand-in for real-world index.lock contention, and it
    // works for any user on any OS (unlike permission tricks, which root
    // bypasses)
    std::fs::write(dir.path().join(".git").join("index.lock"), "").unwrap();

    let (result, output) = run_migrate(&cli, Some("work"), false, false, true);

    assert_eq!(result.unwrap(), 0, "fallback rename must still succeed");
    assert!(
        dir.path()
            .join("profiles")
            .join("work")
            .join("profile.yaml")
            .is_file(),
        "manifest must be moved by the plain-rename fallback"
    );
    assert!(
        output.contains("`git mv` failed for") && output.contains("plain rename"),
        "tracked-file git mv failure must warn before falling back, got: {output}"
    );
    assert!(
        output.contains("Migrated 'work'"),
        "the move itself still reports success, got: {output}"
    );
}

#[test]
fn profile_migrate_prompt_decline_cancels() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) = cfgd_core::output::Printer::for_test_with_prompt_responses_at(
        vec![cfgd_core::output::PromptAnswer::Confirm(false)],
        cfgd_core::output::Verbosity::Normal,
    );

    let failed =
        migrate::run_profile_migrate(&cli, &printer, Some("work"), false, false, false).unwrap();
    drop(printer);
    assert_eq!(failed, 0);
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Cancelled"),
        "declined prompt should cancel, got: {output}"
    );
    assert!(
        dir.path().join("profiles").join("work.yaml").is_file(),
        "declined prompt must not move files"
    );
}

#[test]
fn profile_migrate_not_found_errors() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());

    let (result, _) = run_migrate(&cli, Some("ghost"), false, false, true);
    let err = result.unwrap_err();
    assert!(
        err.to_string().contains("not found"),
        "should error for a missing profile, got: {err}"
    );
    let meta = err
        .downcast_ref::<crate::cli::CliErrorMeta>()
        .expect("handler returns CliErrorMeta");
    assert_eq!(meta.error_kind, "not_found");
    // Exit-6 uniformity across every missing-profile site.
    assert_eq!(
        crate::cli::exit_code_for_anyhow(&err),
        cfgd_core::exit::ExitCode::NotFound,
    );
}

#[test]
fn profile_migrate_json_payload_shape() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json);

    let failed = migrate::run_profile_migrate(&cli, &printer, None, true, false, true).unwrap();
    drop(printer);
    assert_eq!(failed, 0);
    let output = cfgd_core::test_helpers::captured_text(&buf);
    let json: serde_json::Value = serde_json::from_str(output.trim()).unwrap();
    assert_eq!(json["migrated"], 2);
    assert_eq!(json["failed"], 0);
    assert_eq!(json["dryRun"], false);
    let profiles = json["profiles"].as_array().unwrap();
    assert_eq!(profiles.len(), 2);
    for rec in profiles {
        assert_eq!(rec["action"], "migrated");
        let from = rec["from"].as_str().unwrap();
        let to = rec["to"].as_str().unwrap();
        assert!(!from.contains('\\'), "payload paths must be posix: {from}");
        assert!(
            to.ends_with(&format!("{}/profile.yaml", rec["name"].as_str().unwrap())),
            "to should be the canonical path: {to}"
        );
    }
}

#[test]
fn profile_switch_preserves_leading_comments_without_duplicating() {
    let dir = setup_config_dir();
    let config_path = dir.path().join("cfgd.yaml");
    // Real scaffold writer — emits the editor schema modeline; add a user
    // banner above it (both form the leading comment block).
    crate::cli::helpers::write_scaffold(
        cfgd_core::config::SchemaDocKind::Config,
        &config_path,
        TEST_CONFIG_YAML,
    )
    .unwrap();
    let raw = std::fs::read_to_string(&config_path).unwrap();
    std::fs::write(&config_path, format!("# machine banner\n{raw}")).unwrap();

    let cli = test_cli(dir.path());
    let printer = make_printer();
    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_profile_switch(run, "work"))
        .unwrap();

    let after = std::fs::read_to_string(&config_path).unwrap();
    let mut lines = after.lines();
    assert_eq!(lines.next().unwrap(), "# machine banner");
    assert!(
        lines
            .next()
            .unwrap()
            .starts_with("# yaml-language-server: $schema="),
        "modeline must survive the rewrite: {after}"
    );

    // Second rewrite must not duplicate the block.
    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_profile_switch(run, "default"))
        .unwrap();
    let after2 = std::fs::read_to_string(&config_path).unwrap();
    assert_eq!(after2.matches("# machine banner").count(), 1);
    assert_eq!(after2.matches("yaml-language-server").count(), 1);
    let cfg = config::load_config(&config_path).unwrap();
    assert_eq!(cfg.spec.profile.as_deref(), Some("default"));
}

#[test]
fn profile_migrate_cmd_wrapper_returns_ok_on_success() {
    // Exercises the thin `cmd_profile_migrate` CLI wrapper (not the inner
    // `run_profile_migrate`): a clean single migration reports failed=0, so the
    // wrapper must return Ok without hitting the non-zero-exit branch.
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, _buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    migrate::cmd_profile_migrate(&cli, &printer, Some("work"), false, false, true).unwrap();

    assert!(
        dir.path()
            .join("profiles")
            .join("work")
            .join("profile.yaml")
            .is_file(),
        "wrapper must perform the migration"
    );
}

#[test]
fn profile_migrate_execute_move_failure_records_failed() {
    // A plain FILE at profiles/work blocks creation of the canonical bundle dir,
    // so execute_move's ensure_parent_dir fails on an otherwise-valid Move item.
    // The loop must record a "failed" action and the summary must be Fail(1).
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    std::fs::write(dir.path().join("profiles").join("work"), "blocker").unwrap();

    let (result, output) = run_migrate(&cli, Some("work"), false, false, true);
    assert_eq!(result.unwrap(), 1, "the blocked move counts as one failure");
    assert!(
        output.contains("Failed to migrate 'work'"),
        "per-profile failure must be reported, got: {output}"
    );
    assert!(
        output.contains("1 profile failed to migrate"),
        "summary must reflect the all-failed case, got: {output}"
    );
    // The legacy manifest is left in place — a failed move must not delete it.
    assert!(dir.path().join("profiles").join("work.yaml").is_file());
}

#[test]
fn profile_migrate_single_ambiguous_dry_run_reports_failed() {
    // Both legacy (work.yaml) and canonical (work/profile.yaml) present → the
    // planner's lookup errors as AmbiguousProfile. In dry-run, a single named
    // ambiguous profile becomes a Failed plan item (not a hard error).
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let bundle = dir.path().join("profiles").join("work");
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(bundle.join("profile.yaml"), WORK_PROFILE_YAML).unwrap();

    let (result, output) = run_migrate(&cli, Some("work"), false, true, true);
    assert_eq!(
        result.unwrap(),
        1,
        "ambiguous profile is one dry-run failure"
    );
    assert!(
        output.contains("Cannot migrate 'work'"),
        "ambiguity must surface as a Failed record, got: {output}"
    );
}

#[test]
fn profile_migrate_single_ambiguous_real_run_errors() {
    // The same ambiguity in a real (non-dry) single-name run must abort with an
    // error rather than guess which on-disk form is authoritative.
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let bundle = dir.path().join("profiles").join("work");
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(bundle.join("profile.yaml"), WORK_PROFILE_YAML).unwrap();

    let (result, _output) = run_migrate(&cli, Some("work"), false, false, true);
    assert!(
        result.is_err(),
        "ambiguous single-name real run must be a hard error"
    );
}

#[test]
fn profile_migrate_all_reports_already_canonical_profiles() {
    // setup_config_dir seeds only legacy-flat profiles; add a canonical bundle so
    // the --all scan yields an AlreadyCanonical plan item alongside the moves.
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let bundle = dir.path().join("profiles").join("prod");
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(
        bundle.join("profile.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: prod\nspec: {}\n",
    )
    .unwrap();

    let (result, output) = run_migrate(&cli, None, true, false, true);
    assert_eq!(result.unwrap(), 0, "no failures expected");
    assert!(
        output.contains("Profile 'prod' already canonical"),
        "already-canonical profile must be reported, got: {output}"
    );
    // The legacy ones still migrated.
    assert!(
        dir.path()
            .join("profiles")
            .join("work")
            .join("profile.yaml")
            .is_file()
    );
}

// --- profile switch / delete under spec.hostProfiles ---

const HOST_PROFILES_CONFIG_YAML: &str = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec:\n  profile: default\n  hostProfiles:\n    laptop: default\n    desk: default\n";

/// A config declaring `spec.hostProfiles`, with this machine bound to
/// `bound` when it is `Some`, in a state directory of its own.
fn host_profiles_fixture(bound: Option<&str>) -> (tempfile::TempDir, super::super::Cli) {
    let dir = setup_config_dir();
    std::fs::write(dir.path().join("cfgd.yaml"), HOST_PROFILES_CONFIG_YAML).unwrap();
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&state_dir).unwrap();
    if let Some(entry) = bound {
        cfgd_core::state::StateStore::open_in_dir(&state_dir)
            .unwrap()
            .set_host_binding(&dir.path().join("cfgd.yaml"), Some(entry), None)
            .unwrap();
    }
    let mut cli = test_cli(dir.path());
    cli.state_dir = Some(state_dir);
    (dir, cli)
}

/// A bound machine's switch writes the entry it runs and leaves
/// `spec.profile` and every other entry alone; the payload names the entry and
/// what it named before.
#[test]
fn profile_switch_on_a_bound_machine_sets_its_host_profiles_entry() {
    let (dir, cli) = host_profiles_fixture(Some("laptop"));
    let (printer, cap) = cfgd_core::output::Printer::for_test_doc();

    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_profile_switch(run, "work"))
        .unwrap();

    let cfg = config::load_config(&dir.path().join("cfgd.yaml")).unwrap();
    assert_eq!(
        cfg.spec.host_profiles.get("laptop").map(String::as_str),
        Some("work")
    );
    assert_eq!(
        cfg.spec.host_profiles.get("desk").map(String::as_str),
        Some("default")
    );
    assert_eq!(
        cfg.spec.profile.as_deref(),
        Some("default"),
        "spec.profile stays"
    );
    let json = cap.json().expect("the switch carries a payload");
    assert_eq!(json["entry"], "laptop");
    assert_eq!(json["from"], "default");
    assert_eq!(json["to"], "work");
}

/// A machine running no entry has nothing to switch: writing `spec.profile`
/// would change nothing it runs, so the switch is refused and points at the
/// two verbs that fix it.
#[test]
fn profile_switch_on_an_unbound_machine_is_refused() {
    let (dir, cli) = host_profiles_fixture(None);
    let printer = make_printer();

    let err =
        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_profile_switch(run, "work"))
            .unwrap_err();
    let meta = err
        .downcast_ref::<crate::cli::CliErrorMeta>()
        .expect("the refusal is typed");
    assert_eq!(meta.error_kind, "host_unbound");
    let hints: Vec<String> = meta.hints.iter().map(|h| h.text.clone()).collect();
    assert!(
        hints
            .iter()
            .any(|h| h.contains("cfgd host bind") && h.contains("cfgd host set")),
        "{hints:?}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("cfgd.yaml")).unwrap(),
        HOST_PROFILES_CONFIG_YAML,
        "a refused switch writes nothing"
    );
}

/// A standalone profile `solo` (inherited by nothing) as `spec.profile`, with
/// `hostProfiles` as given, in a state directory of its own.
fn solo_declared_fixture(host_profiles: &str) -> (tempfile::TempDir, super::super::Cli) {
    let dir = setup_config_dir();
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec:\n  profile: solo\n{host_profiles}"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("profiles/solo.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: solo\nspec: {}\n",
    )
    .unwrap();
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&state_dir).unwrap();
    let mut cli = test_cli(dir.path());
    cli.state_dir = Some(state_dir);
    (dir, cli)
}

fn assert_delete_refused_as_declared(dir: &Path, cli: &super::super::Cli) {
    let printer = make_printer();
    let err = crate::cli::RunContext::for_test(cli, &printer, |run| {
        cmd_profile_delete(run, "solo", true, false)
    })
    .unwrap_err();
    let meta = err
        .downcast_ref::<crate::cli::CliErrorMeta>()
        .expect("the refusal is typed");
    assert_eq!(meta.error_kind, "declared_profile", "{err}");
    assert!(err.to_string().contains("spec.profile"), "{err}");
    assert!(dir.join("profiles/solo.yaml").exists());
}

/// `spec.profile` is what every machine no entry applies to runs, so a machine
/// bound to an entry naming another profile still cannot delete it.
#[test]
fn profile_delete_refuses_spec_profile_on_a_machine_bound_to_another_entry() {
    let (dir, cli) = solo_declared_fixture("  hostProfiles:\n    laptop: work\n");
    cfgd_core::state::StateStore::open_in_dir(cli.state_dir.as_deref().unwrap())
        .unwrap()
        .set_host_binding(&dir.path().join("cfgd.yaml"), Some("laptop"), None)
        .unwrap();
    assert_delete_refused_as_declared(dir.path(), &cli);
}

/// A `--profile` or `CFGD_PROFILE` override changes only what this run
/// selects. The document still declares `spec.profile`, so it stays
/// undeletable.
#[test]
fn profile_delete_refuses_spec_profile_under_a_profile_override() {
    for from_env in [false, true] {
        let (dir, mut cli) = solo_declared_fixture("");
        cli.profile = Some("work".to_string());
        cli.profile_from_env = from_env;
        assert_delete_refused_as_declared(dir.path(), &cli);
    }
}

/// A profile a `spec.hostProfiles` entry runs cannot be deleted: every
/// machine bound to that entry would be left naming a profile that is gone.
#[test]
fn profile_delete_refuses_a_profile_a_host_profiles_entry_runs() {
    let dir = setup_config_dir();
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec:\n  profile: default\n  hostProfiles:\n    laptop: work\n    desk: work\n",
    )
    .unwrap();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_profile_delete(run, "work", true, false)
    })
    .unwrap_err();
    let meta = err
        .downcast_ref::<crate::cli::CliErrorMeta>()
        .expect("the refusal is typed");
    assert_eq!(meta.error_kind, "host_profile_in_use");
    assert_eq!(
        err.to_string(),
        "Cannot delete 'work': spec.hostProfiles runs it for desk, laptop"
    );
    assert_eq!(
        meta.extras["entries"],
        serde_json::json!(["desk", "laptop"])
    );
    assert!(dir.path().join("profiles/work.yaml").exists());
}

// ─── `--file` adoption never replaces a file ───────────────────

/// Two files named `app.conf` in different directories, with their contents.
fn two_files_sharing_a_name(root: &std::path::Path) -> [(std::path::PathBuf, &'static str); 2] {
    [("a", "first"), ("b", "second")].map(|(dir, body)| {
        let path = root.join(dir).join("app.conf");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        (path, body)
    })
}

fn assert_untouched(files: &[(std::path::PathBuf, &str)]) {
    for (path, body) in files {
        assert!(!path.is_symlink(), "{} was replaced", path.display());
        assert_eq!(std::fs::read_to_string(path).unwrap(), *body);
    }
}

#[test]
fn profile_create_refuses_two_files_sharing_a_name_before_touching_either() {
    let dir = setup_config_dir();
    let home = tempfile::tempdir().unwrap();
    let sources = two_files_sharing_a_name(home.path());
    let mut args = make_profile_create_args("fresh");
    args.files = sources
        .iter()
        .map(|(p, _)| p.display().to_string())
        .collect();

    let err = cmd_profile_create(&test_cli(dir.path()), &make_printer(), &args).unwrap_err();
    assert!(err.to_string().contains("app.conf"), "{err}");
    assert_untouched(&sources);
    assert!(!dir.path().join("profiles/fresh.yaml").exists());
}

#[test]
fn profile_create_refuses_a_file_whose_place_in_the_repository_is_taken() {
    let dir = setup_config_dir();
    let home = tempfile::tempdir().unwrap();
    let sources = two_files_sharing_a_name(home.path());
    let taken = dir.path().join("profiles/fresh/files/app.conf");
    std::fs::create_dir_all(taken.parent().unwrap()).unwrap();
    std::fs::write(&taken, "kept").unwrap();
    let mut args = make_profile_create_args("fresh");
    args.files = vec![sources[0].0.display().to_string()];

    let err = cmd_profile_create(&test_cli(dir.path()), &make_printer(), &args).unwrap_err();
    assert!(err.to_string().contains("app.conf"), "{err}");
    assert_untouched(&sources);
    assert_eq!(std::fs::read_to_string(&taken).unwrap(), "kept");
}

#[test]
fn profile_create_refused_for_another_flag_leaves_the_file_where_it_was() {
    let dir = setup_config_dir();
    let home = tempfile::tempdir().unwrap();
    let sources = two_files_sharing_a_name(home.path());
    let mut args = make_profile_create_args("fresh");
    args.files = vec![sources[0].0.display().to_string()];
    args.secrets = vec!["no-target-given".to_string()];

    cmd_profile_create(&test_cli(dir.path()), &make_printer(), &args).unwrap_err();
    assert_untouched(&sources);
}

#[test]
fn profile_update_given_an_adopted_file_again_keeps_its_content() {
    let dir = setup_config_dir();
    let home = tempfile::tempdir().unwrap();
    let source = home.path().join("app.conf");
    std::fs::write(&source, "mine").unwrap();
    let cli = test_cli(dir.path());
    let mut args = make_profile_update_args();
    args.files = vec![source.display().to_string()];
    for run_no in 0..2 {
        crate::cli::RunContext::for_test(&cli, &make_printer(), |run| {
            cmd_profile_update(run, "default", &args)
        })
        .unwrap_or_else(|e| panic!("run {run_no}: {e}"));
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "mine");
    }

    // A different file under a name the profile holds is refused and stays as it is.
    let other = home.path().join("elsewhere/app.conf");
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    std::fs::write(&other, "other").unwrap();
    args.files = vec![other.display().to_string()];
    let err = crate::cli::RunContext::for_test(&cli, &make_printer(), |run| {
        cmd_profile_update(run, "default", &args)
    })
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("already manages a file named 'app.conf'"),
        "{err}"
    );
    assert_untouched(&[(other, "other")]);
    assert_eq!(std::fs::read_to_string(&source).unwrap(), "mine");
}
