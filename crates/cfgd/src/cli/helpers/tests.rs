use std::path::PathBuf;

use serial_test::serial;
use tempfile::tempdir;

use super::*;
use cfgd_core::config::MergedProfile;
use cfgd_core::output::{OutputFormat, Printer, Verbosity};
use cfgd_core::test_helpers::EnvVarGuard;

// ---------------------------------------------------------------------------
// Helpers shared across tests
// ---------------------------------------------------------------------------

pub(crate) fn make_cli(config: PathBuf) -> Cli {
    let state_dir = Some(config.with_file_name("test-state"));
    Cli {
        config,
        config_explicit: false,
        profile_from_env: false,
        theme_from_env: false,
        profile: None,
        verbose: 0,
        quiet: true,
        no_color: true,
        color: crate::cli::ColorWhen::Auto,
        output: OutputFormatArg(OutputFormat::Table),
        list_envelope: false,
        hints: false,
        no_hints: false,
        theme: None,
        mask_env_values: None,
        migration_policy: None,
        update_policy: None,
        jsonpath: None,
        yes: false,
        state_dir,
        config_dir: None,
        cache_dir: None,
        runtime_dir: None,
        scope_arg: crate::cli::ScopeArg::User,
        command: None,
    }
}

const CONFIG_YAML: &str = "apiVersion: cfgd.io/v1alpha1\n\
                           kind: Config\n\
                           metadata:\n  name: t\n\
                           spec:\n  profile: default\n";

const PROFILE_YAML: &str = "apiVersion: cfgd.io/v1alpha1\n\
                            kind: Profile\n\
                            metadata:\n  name: default\n\
                            spec: {}\n";

pub(crate) fn quiet_printer() -> Printer {
    Printer::for_test().0
}

// ---------------------------------------------------------------------------
// parse_package_flag
// ---------------------------------------------------------------------------

fn parse(token: &str) -> anyhow::Result<PackageRef> {
    parse_package_flag(token, &[], "apt")
}

#[test]
fn parse_package_flag_bare_name_takes_the_native_manager() {
    let pkg = parse("ripgrep").unwrap();
    assert_eq!(pkg.schema_path, None);
    assert_eq!(pkg.name, "ripgrep");
    assert_eq!(pkg.slot_or("apt"), "apt");
    assert_eq!(pkg.display("apt"), "ripgrep (apt)");
}

#[test]
fn parse_package_flag_manager_prefix_names_its_own_schema_path() {
    let pkg = parse("brew:ripgrep").unwrap();
    assert_eq!(pkg.schema_path.as_deref(), Some("brew"));
    assert_eq!(pkg.slot.as_deref(), Some("brew"));
    assert_eq!(pkg.manager.as_deref(), Some("brew"));
    assert_eq!(pkg.name, "ripgrep");
}

#[test]
fn parse_package_flag_sub_list_prefix_resolves_to_its_write_slot() {
    let taps = parse("brew.taps:charmbracelet/tap").unwrap();
    assert_eq!(taps.schema_path.as_deref(), Some("brew.taps"));
    assert_eq!(taps.slot.as_deref(), Some("brew-tap"));
    assert_eq!(taps.name, "charmbracelet/tap");
    assert_eq!(taps.display("apt"), "charmbracelet/tap (brew.taps)");

    let casks = parse("brew.casks:firefox").unwrap();
    assert_eq!(casks.slot.as_deref(), Some("brew-cask"));
    assert_eq!(casks.manager.as_deref(), Some("brew-cask"));
}

/// Every `--package` prefix the table names carries its own noun into the
/// confirmation line, and a bare name or a custom manager falls back to
/// `package`. Walked over the whole table, so a prefix added later is named
/// correctly by both the add verb and the remove verb or fails here.
#[test]
fn every_package_prefix_names_its_entries_in_the_confirmation_line() {
    for path in cfgd_core::config::PACKAGE_SCHEMA_PATHS {
        let pkg = parse(&format!("{}:thing", path.path)).unwrap();
        assert_eq!(
            pkg.noun(),
            path.noun(),
            "`--package {}:` renamed its entries on the way to the CLI",
            path.path
        );
        assert_eq!(
            pkg.noun_capitalized(),
            format!(
                "{}{}",
                path.noun()[..1].to_ascii_uppercase(),
                &path.noun()[1..]
            ),
        );
    }
    assert_eq!(parse("brew.taps:charmbracelet/tap").unwrap().noun(), "tap");
    assert_eq!(parse("brew.casks:firefox").unwrap().noun(), "cask");
    assert_eq!(parse("ripgrep").unwrap().noun(), "package");
    assert_eq!(
        parse_package_flag("mise:node", &["mise".to_string()], "apt")
            .unwrap()
            .noun(),
        "package",
        "a custom manager has no sub-list of its own"
    );
}

#[test]
fn parse_package_flag_snap_classic_writes_a_slot_no_manager_is_named_for() {
    // `snap.classic` has no registered manager of its own — the `snap` manager
    // installs both lists — so the write slot and the manager differ.
    let pkg = parse("snap.classic:code").unwrap();
    assert_eq!(pkg.schema_path.as_deref(), Some("snap.classic"));
    assert_eq!(pkg.slot.as_deref(), Some("snap-classic"));
    assert_eq!(pkg.manager.as_deref(), Some("snap"));
}

#[test]
fn parse_package_flag_keeps_every_colon_after_the_first() {
    let pkg = parse("apt:libc6:amd64").unwrap();
    assert_eq!(pkg.schema_path.as_deref(), Some("apt"));
    assert_eq!(pkg.name, "libc6:amd64");
}

#[test]
fn parse_package_flag_rejects_an_unknown_prefix_instead_of_taking_it_as_a_name() {
    let err = parse("brew.tap:charmbracelet/tap").unwrap_err().to_string();
    assert!(
        err.contains("unknown package manager 'brew.tap'"),
        "should name the prefix, got: {err}"
    );
    assert!(
        err.contains("brew.taps"),
        "should list the known schema paths, got: {err}"
    );
}

#[test]
fn parse_package_flag_rejects_the_wire_spelling_of_a_virtual_brew_manager() {
    for (token, hint) in [
        ("brew-tap:charmbracelet/tap", "brew.taps:charmbracelet/tap"),
        ("brew-cask:firefox", "brew.casks:firefox"),
    ] {
        let err = parse(token).unwrap_err().to_string();
        assert!(
            err.contains(&format!("use {hint}")),
            "should name the schema spelling, got: {err}"
        );
    }
}

#[test]
fn parse_package_flag_hints_the_native_manager_for_a_colon_carrying_name() {
    let err = parse("libc6:amd64").unwrap_err().to_string();
    assert!(
        err.contains("did you mean apt:libc6:amd64?"),
        "a non-manager-shaped prefix is part of the name, got: {err}"
    );
}

#[test]
fn parse_package_flag_accepts_a_declared_custom_manager() {
    let pkg = parse_package_flag("mytool:widget", &["mytool".to_string()], "apt").unwrap();
    assert_eq!(pkg.schema_path.as_deref(), Some("mytool"));
    assert_eq!(pkg.slot.as_deref(), Some("mytool"));
    assert_eq!(pkg.manager.as_deref(), Some("mytool"));
    assert_eq!(pkg.name, "widget");
}

#[test]
fn parse_package_flag_rejects_an_empty_half() {
    for token in [":ripgrep", "brew:"] {
        let err = parse(token).unwrap_err().to_string();
        assert!(
            err.contains("expected <manager>[.<list>]:<name>"),
            "should state the grammar, got: {err}"
        );
    }
}

// ---------------------------------------------------------------------------
// empty_resolved_profile
// ---------------------------------------------------------------------------

#[test]
fn empty_resolved_profile_contains_only_named_module() {
    let rp = empty_resolved_profile(&["mymod".to_string()], "work");
    assert_eq!(rp.merged.modules, vec!["mymod".to_string()]);
    // All other merged fields are default-empty.
    assert!(rp.merged.env.is_empty());
    assert!(rp.merged.packages.brew.is_none());
}

/// Repeatable `--module a --module b` carries the whole list through, in
/// order — the isolate path unions/replaces on this list directly, so a
/// dropped or reordered name here would silently narrow which modules an
/// isolated run plans.
#[test]
fn empty_resolved_profile_contains_every_named_module_in_order() {
    let rp = empty_resolved_profile(&["a".to_string(), "b".to_string()], "work");
    assert_eq!(rp.merged.modules, vec!["a".to_string(), "b".to_string()]);
}

/// The synthesized layer exists only to carry the profile name: a module-only
/// command's scripts must see the real `CFGD_PROFILE`, never the `"unknown"`
/// fallback `ResolvedProfile::profile_name` reports for a layerless profile.
#[test]
fn empty_resolved_profile_reports_the_requested_profile_name() {
    let rp = empty_resolved_profile(&["mymod".to_string()], "work");
    assert_eq!(rp.profile_name(), "work");
    assert_eq!(rp.layers.len(), 1);
    assert!(rp.layers[0].spec.modules.is_empty());
    assert!(rp.layers[0].spec.env.is_empty());
}

#[test]
fn the_profile_flag_outranks_the_documents_profile() {
    let dir = tempdir().expect("tempdir");
    let cfg_path = dir.path().join("config.yaml");
    std::fs::write(&cfg_path, CONFIG_YAML).expect("write config");
    let cfg = cfgd_core::config::parse_config(CONFIG_YAML, &cfg_path).expect("parse config");
    let mut cli = make_cli(cfg_path.clone());
    cli.profile = Some("laptop".to_string());
    let selection = profile_selection(&cli, &cfg, &cfg_path);
    assert_eq!(selection.name.as_deref(), Some("laptop"));
    assert_eq!(selection.reason, cfgd_core::config::ProfileReason::Flag);
    cli.profile_from_env = true;
    let selection = profile_selection(&cli, &cfg, &cfg_path);
    assert_eq!(selection.reason, cfgd_core::config::ProfileReason::Env);
}

#[test]
fn without_an_override_the_documents_profile_is_selected() {
    let dir = tempdir().expect("tempdir");
    let cfg_path = dir.path().join("config.yaml");
    std::fs::write(&cfg_path, CONFIG_YAML).expect("write config");
    let cfg = cfgd_core::config::parse_config(CONFIG_YAML, &cfg_path).expect("parse config");
    let cli = make_cli(cfg_path.clone());
    let selection = profile_selection(&cli, &cfg, &cfg_path);
    assert_eq!(selection.name.as_deref(), Some("default"));
    assert_eq!(
        selection.reason,
        cfgd_core::config::ProfileReason::SpecProfile
    );
    assert!(selected_profile_row(&selection).is_none());
}

// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// parse_file_spec
// ---------------------------------------------------------------------------

#[test]
fn parse_file_spec_single_path_returns_same_src_and_dst() {
    let (src, dst) = parse_file_spec("/home/user/.bashrc").unwrap();
    assert_eq!(src, PathBuf::from("/home/user/.bashrc"));
    assert_eq!(dst, PathBuf::from("/home/user/.bashrc"));
}

#[test]
fn parse_file_spec_src_colon_dst_splits_correctly() {
    let (src, dst) = parse_file_spec("/tmp/a.txt:/etc/a.txt").unwrap();
    assert_eq!(src, PathBuf::from("/tmp/a.txt"));
    assert_eq!(dst, PathBuf::from("/etc/a.txt"));
}

#[test]
fn parse_file_spec_windows_drive_letter_no_split() {
    // C:\foo has a colon at position 1 after an ASCII letter — must NOT split.
    let (src, dst) = parse_file_spec("C:\\foo\\bar").unwrap();
    assert_eq!(src, PathBuf::from("C:\\foo\\bar"));
    assert_eq!(dst, PathBuf::from("C:\\foo\\bar"));
}

#[test]
fn parse_file_spec_windows_drive_as_source_with_target() {
    // "C:\foo:/dest" — second colon is the src:dst separator.
    let (src, dst) = parse_file_spec("C:\\foo:/dest").unwrap();
    assert_eq!(src, PathBuf::from("C:\\foo"));
    assert_eq!(dst, PathBuf::from("/dest"));
}

#[test]
fn parse_file_spec_empty_source_errors() {
    let err = parse_file_spec(":/dst").unwrap_err();
    assert!(
        err.to_string().contains("empty source"),
        "unexpected error: {err}"
    );
}

#[test]
fn parse_file_spec_empty_target_errors() {
    let err = parse_file_spec("/src:").unwrap_err();
    assert!(
        err.to_string().contains("empty target"),
        "unexpected error: {err}"
    );
}

// ---------------------------------------------------------------------------
// validate_resource_name
// ---------------------------------------------------------------------------

#[test]
fn validate_resource_name_accepts_valid_names() {
    for name in &["mymod", "my-mod", "my_mod", "my.mod", "mod123", "m"] {
        validate_resource_name(name, "module", "<NAME>")
            .unwrap_or_else(|e| panic!("rejected valid name '{name}': {e}"));
    }
}

#[test]
fn validate_resource_name_rejects_empty() {
    let err = validate_resource_name("", "module", "<NAME>").unwrap_err();
    assert!(err.to_string().contains("cannot be empty"), "{err}");
}

#[test]
fn validate_resource_name_rejects_leading_dot() {
    let err = validate_resource_name(".hidden", "module", "<NAME>").unwrap_err();
    assert!(
        err.to_string().contains("cannot start with"),
        "unexpected: {err}"
    );
}

#[test]
fn validate_resource_name_rejects_leading_dash() {
    let err = validate_resource_name("-start", "module", "<NAME>").unwrap_err();
    assert!(
        err.to_string().contains("cannot start with"),
        "unexpected: {err}"
    );
}

#[test]
fn validate_resource_name_rejects_invalid_chars() {
    let err = validate_resource_name("my mod", "module", "<NAME>").unwrap_err();
    assert!(
        err.to_string().contains("invalid characters"),
        "unexpected: {err}"
    );
}

#[test]
fn validate_resource_name_rejects_name_too_long() {
    let long = "a".repeat(129);
    let err = validate_resource_name(&long, "module", "<NAME>").unwrap_err();
    assert!(err.to_string().contains("too long"), "unexpected: {err}");
}

// ---------------------------------------------------------------------------
// set_nested_yaml_value
// ---------------------------------------------------------------------------

#[test]
fn set_nested_yaml_value_sets_top_level_key() {
    let mut root = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    set_nested_yaml_value(
        &mut root,
        "name",
        &serde_yaml::Value::String("alice".to_string()),
        std::path::Path::new("cfgd.yaml"),
        "root",
    )
    .unwrap();
    assert_eq!(root["name"], serde_yaml::Value::String("alice".to_string()));
}

#[test]
fn set_nested_yaml_value_creates_intermediate_maps() {
    let mut root = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    set_nested_yaml_value(
        &mut root,
        "a.b.c",
        &serde_yaml::Value::String("deep".to_string()),
        std::path::Path::new("cfgd.yaml"),
        "root",
    )
    .unwrap();
    assert_eq!(
        root["a"]["b"]["c"],
        serde_yaml::Value::String("deep".to_string())
    );
}

#[test]
fn set_nested_yaml_value_overwrites_existing_key() {
    let mut root: serde_yaml::Value = serde_yaml::from_str("key: old").unwrap();
    set_nested_yaml_value(
        &mut root,
        "key",
        &serde_yaml::Value::String("new".to_string()),
        std::path::Path::new("cfgd.yaml"),
        "root",
    )
    .unwrap();
    assert_eq!(root["key"], serde_yaml::Value::String("new".to_string()));
}

#[test]
fn set_nested_yaml_value_two_level_path() {
    let mut root: serde_yaml::Value = serde_yaml::from_str("spec:\n  active: old").unwrap();
    set_nested_yaml_value(
        &mut root,
        "spec.active",
        &serde_yaml::Value::String("new".to_string()),
        std::path::Path::new("cfgd.yaml"),
        "root",
    )
    .unwrap();
    assert_eq!(
        root["spec"]["active"],
        serde_yaml::Value::String("new".to_string())
    );
}

#[test]
fn set_nested_yaml_value_writes_through_a_bare_section() {
    let mut root: serde_yaml::Value = serde_yaml::from_str("a:\n").unwrap();
    set_nested_yaml_value(
        &mut root,
        "a.b",
        &serde_yaml::Value::String("set".to_string()),
        std::path::Path::new("cfgd.yaml"),
        "root",
    )
    .unwrap();
    assert_eq!(root["a"]["b"], serde_yaml::Value::String("set".to_string()));
}

// A write whose parent is not a mapping used to be dropped with no error while
// the caller reported it made; every parent on the way now refuses by name.
#[test]
fn set_nested_yaml_value_refuses_a_parent_of_another_shape_by_name() {
    for (yaml, path, refusal) in [
        (
            "a: 3\n",
            "a.b",
            "'root.a' holds a scalar where a mapping belongs",
        ),
        (
            "a: [1]\n",
            "a.b.c",
            "'root.a' holds a sequence where a mapping belongs",
        ),
        (
            "just text\n",
            "b",
            "'root' holds a scalar where a mapping belongs",
        ),
    ] {
        let mut root: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        let before = root.clone();
        let err = set_nested_yaml_value(
            &mut root,
            path,
            &serde_yaml::Value::Null,
            std::path::Path::new("cfgd.yaml"),
            "root",
        )
        .expect_err(yaml);
        assert_eq!(err.to_string(), refusal, "{yaml}");
        assert_eq!(root, before, "{yaml}: a refused write changes nothing");
    }
}

// ---------------------------------------------------------------------------
// default_device_id
// ---------------------------------------------------------------------------

#[test]
fn default_device_id_returns_non_empty_string() {
    let id = default_device_id();
    assert!(!id.is_empty(), "device id must not be empty");
}

// ---------------------------------------------------------------------------
// config_dir / profiles_dir
// ---------------------------------------------------------------------------

#[test]
fn config_dir_returns_parent_of_config_file() {
    let tmp = tempdir().unwrap();
    let config_path = tmp.path().join("cfgd.yaml");
    let cli = make_cli(config_path.clone());
    assert_eq!(config_dir(&cli), tmp.path());
}

#[test]
fn profiles_dir_is_profiles_subdir_of_config_dir() {
    let tmp = tempdir().unwrap();
    let config_path = tmp.path().join("cfgd.yaml");
    let cli = make_cli(config_path);
    assert_eq!(profiles_dir(&cli), tmp.path().join("profiles"));
}

// ---------------------------------------------------------------------------
// module_cache_dir / effective_config_file
// ---------------------------------------------------------------------------

#[test]
fn module_cache_dir_for_appends_modules_to_override() {
    let over = PathBuf::from("/over/cache");
    // Explicit override wins regardless of scope; use the per-user default.
    let dir = module_cache_dir_for(Some(&over), cfgd_core::Scope::User).unwrap();
    assert_eq!(dir, over.join("modules"));
}

#[test]
fn module_cache_dir_honors_cache_override() {
    let mut cli = make_cli(PathBuf::from("cfgd.yaml"));
    cli.cache_dir = Some(PathBuf::from("/over/cache"));
    let dir = module_cache_dir(&cli).unwrap();
    assert_eq!(dir, PathBuf::from("/over/cache").join("modules"));
}

#[test]
fn effective_config_file_explicit_config_wins_over_dir() {
    let cfg = Path::new("/explicit/my.yaml");
    let dir = PathBuf::from("/some/config-dir");
    let out = effective_config_file(cfg, true, Some(&dir));
    assert_eq!(out, cfg);
}

#[test]
fn effective_config_file_default_config_uses_config_dir() {
    let cfg = Path::new("/default/cfgd.yaml");
    let dir = PathBuf::from("/some/config-dir");
    let out = effective_config_file(cfg, false, Some(&dir));
    assert_eq!(out, dir.join(cfgd_core::config::CONFIG_FILENAME));
}

#[test]
fn effective_config_file_default_config_no_dir_is_unchanged() {
    let cfg = Path::new("/default/cfgd.yaml");
    let out = effective_config_file(cfg, false, None);
    assert_eq!(out, cfg);
}

// ---------------------------------------------------------------------------
// add_to_gitignore
// ---------------------------------------------------------------------------

#[test]
fn add_to_gitignore_creates_file_and_adds_entry() {
    let tmp = tempdir().unwrap();
    add_to_gitignore(tmp.path(), "secrets/").unwrap();
    let contents = std::fs::read_to_string(tmp.path().join(".gitignore")).unwrap();
    assert!(contents.contains("secrets/"), "entry missing: {contents}");
}

#[test]
fn add_to_gitignore_is_idempotent() {
    let tmp = tempdir().unwrap();
    add_to_gitignore(tmp.path(), "secrets/").unwrap();
    add_to_gitignore(tmp.path(), "secrets/").unwrap();
    let contents = std::fs::read_to_string(tmp.path().join(".gitignore")).unwrap();
    let count = contents.lines().filter(|l| l.trim() == "secrets/").count();
    assert_eq!(count, 1, "entry written more than once: {contents}");
}

#[test]
fn add_to_gitignore_appends_to_existing_file() {
    let tmp = tempdir().unwrap();
    let gitignore = tmp.path().join(".gitignore");
    std::fs::write(&gitignore, "target/\n").unwrap();
    add_to_gitignore(tmp.path(), "secrets/").unwrap();
    let contents = std::fs::read_to_string(&gitignore).unwrap();
    assert!(contents.contains("target/"), "original entry lost");
    assert!(contents.contains("secrets/"), "new entry missing");
}

// ---------------------------------------------------------------------------
// sources_providing_profile
// ---------------------------------------------------------------------------

/// Build a config subscribing to one source named `test-src`, plus a cache
/// layout rooted at `<tmp>/cache` for that source. Returns (cli, cfg); the
/// caller populates `<tmp>/cache/sources/test-src/profiles` in the form
/// under test.
fn cli_and_cfg_with_source_cache(tmp: &std::path::Path) -> (Cli, CfgdConfig) {
    let config_yaml = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n  sources:\n    - name: test-src\n      origin:\n        type: Git\n        url: https://example.com/config.git\n        branch: master\n";
    let config_path = tmp.join("cfgd.yaml");
    std::fs::write(&config_path, config_yaml).unwrap();
    let cfg = config::load_config(&config_path).unwrap();
    let mut cli = make_cli(config_path);
    cli.cache_dir = Some(tmp.join("cache"));
    (cli, cfg)
}

#[test]
fn sources_providing_profile_sees_legacy_flat_form() {
    let tmp = tempdir().unwrap();
    let (cli, cfg) = cli_and_cfg_with_source_cache(tmp.path());
    let profiles = tmp.path().join("cache/sources/test-src/profiles");
    std::fs::create_dir_all(&profiles).unwrap();
    std::fs::write(profiles.join("team.yaml"), PROFILE_YAML).unwrap();

    assert_eq!(
        sources_providing_profile(&cli, &cfg, "team"),
        vec!["test-src"]
    );
}

#[test]
fn sources_providing_profile_sees_canonical_bundle_form() {
    let tmp = tempdir().unwrap();
    let (cli, cfg) = cli_and_cfg_with_source_cache(tmp.path());
    let bundle = tmp.path().join("cache/sources/test-src/profiles/team");
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(bundle.join("profile.yaml"), PROFILE_YAML).unwrap();

    assert_eq!(
        sources_providing_profile(&cli, &cfg, "team"),
        vec!["test-src"]
    );
}

#[test]
fn sources_providing_profile_ambiguous_name_still_counts() {
    let tmp = tempdir().unwrap();
    let (cli, cfg) = cli_and_cfg_with_source_cache(tmp.path());
    // BOTH forms on disk: an ambiguous layout must still count — the
    // source does deliver the profile, however malformed the cache.
    let profiles = tmp.path().join("cache/sources/test-src/profiles");
    let bundle = profiles.join("team");
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(bundle.join("profile.yaml"), PROFILE_YAML).unwrap();
    std::fs::write(profiles.join("team.yaml"), PROFILE_YAML).unwrap();

    assert_eq!(
        sources_providing_profile(&cli, &cfg, "team"),
        vec!["test-src"]
    );
}

#[test]
fn sources_providing_profile_no_match_returns_empty() {
    let tmp = tempdir().unwrap();
    let (cli, cfg) = cli_and_cfg_with_source_cache(tmp.path());
    let profiles = tmp.path().join("cache/sources/test-src/profiles");
    std::fs::create_dir_all(&profiles).unwrap();
    std::fs::write(profiles.join("other.yaml"), PROFILE_YAML).unwrap();

    assert!(sources_providing_profile(&cli, &cfg, "team").is_empty());
}

// ---------------------------------------------------------------------------
// scan_module_names
// ---------------------------------------------------------------------------

#[test]
fn scan_module_names_empty_dir_returns_empty() {
    let tmp = tempdir().unwrap();
    let (printer, _buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let names = scan_module_names(tmp.path(), &printer).unwrap();
    assert!(names.is_empty());
}

#[test]
fn scan_module_names_finds_modules_with_module_yaml() {
    let tmp = tempdir().unwrap();
    let mod_a = tmp.path().join("alpha");
    let mod_b = tmp.path().join("beta");
    std::fs::create_dir_all(&mod_a).unwrap();
    std::fs::create_dir_all(&mod_b).unwrap();
    std::fs::write(mod_a.join("module.yaml"), "").unwrap();
    std::fs::write(mod_b.join("module.yaml"), "").unwrap();
    // dir without module.yaml must NOT be included
    std::fs::create_dir_all(tmp.path().join("not-a-module")).unwrap();
    let (printer, _buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let names = scan_module_names(tmp.path(), &printer).unwrap();
    assert_eq!(names, vec!["alpha", "beta"]);
}

#[test]
fn scan_module_names_missing_dir_returns_empty() {
    let tmp = tempdir().unwrap();
    let missing = tmp.path().join("does-not-exist");
    let (printer, _buf) =
        cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
    let names = scan_module_names(&missing, &printer).unwrap();
    assert!(names.is_empty());
}

// ---------------------------------------------------------------------------
// copy_files_to_dir
// ---------------------------------------------------------------------------

#[test]
fn copy_files_to_dir_copies_file_and_symlinks_back() {
    let src_dir = tempdir().unwrap();
    let dst_dir = tempdir().unwrap();
    let src_file = src_dir.path().join("dotfile.txt");
    std::fs::write(&src_file, "hello").unwrap();

    let spec = src_file.to_string_lossy().to_string();
    let results = copy_files_to_dir(&[spec], dst_dir.path()).unwrap();

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].0, "dotfile.txt");
    assert!(dst_dir.path().join("dotfile.txt").exists());
    assert!(
        src_file.is_symlink(),
        "source should have been replaced with a symlink"
    );
    let content = std::fs::read_to_string(&src_file).unwrap();
    assert_eq!(content, "hello");
}

#[test]
fn copy_files_to_dir_missing_source_errors() {
    let dst_dir = tempdir().unwrap();
    let err =
        copy_files_to_dir(&["/tmp/cfgd-nonexistent-9999.txt".into()], dst_dir.path()).unwrap_err();
    assert!(
        err.to_string().contains("File not found"),
        "unexpected: {err}"
    );
}

// ---------------------------------------------------------------------------
// open_in_editor — requires EDITOR env var; must be serial
// ---------------------------------------------------------------------------

#[test]
#[serial]
fn open_in_editor_succeeds_when_editor_exits_zero() {
    let tmp = tempdir().unwrap();
    let file = tmp.path().join("edit_me.yaml");
    std::fs::write(&file, "").unwrap();
    let _editor = EnvVarGuard::set("EDITOR", "true");
    let printer = quiet_printer();
    open_in_editor(&file, &printer).unwrap();
    // No panic and no error — that's the contract for a zero-exit editor.
}

#[test]
#[serial]
fn open_in_editor_nonzero_exit_prints_warn_but_does_not_error() {
    let tmp = tempdir().unwrap();
    let file = tmp.path().join("edit_me.yaml");
    std::fs::write(&file, "").unwrap();
    // `false` always exits 1.
    let _editor = EnvVarGuard::set("EDITOR", "false");
    let (printer, buf) = Printer::for_test_at(Verbosity::Normal);
    // Must return Ok even when editor exits non-zero (only warns).
    open_in_editor(&file, &printer).unwrap();
    drop(printer);
    let output = cfgd_core::test_helpers::captured_text(&buf);
    assert!(
        output.contains("non-zero"),
        "expected warn about non-zero exit, got: {output}"
    );
}

// ---------------------------------------------------------------------------
// copy_files_to_dir — directory source path
// ---------------------------------------------------------------------------

#[test]
fn copy_files_to_dir_copies_directory_and_symlinks_back() {
    let src_base = tempdir().unwrap();
    let dst_dir = tempdir().unwrap();

    // Create a source directory with a file inside.
    let src_subdir = src_base.path().join("mydir");
    std::fs::create_dir_all(&src_subdir).unwrap();
    std::fs::write(src_subdir.join("inner.txt"), "inner").unwrap();

    let spec = src_subdir.to_string_lossy().to_string();
    let results = copy_files_to_dir(&[spec], dst_dir.path()).unwrap();

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].0, "mydir");
    assert!(dst_dir.path().join("mydir").is_dir());
    assert!(
        src_subdir.is_symlink(),
        "source dir should be a symlink after copy"
    );
}

/// Every file, directory and link under `dir`, with what each holds.
fn tree_under(dir: &Path) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_symlink() {
            found.push((path, "link".to_string()));
        } else if path.is_dir() {
            found.extend(tree_under(&path));
            found.push((path, "dir".to_string()));
        } else {
            let content = std::fs::read_to_string(&path).unwrap();
            found.push((path, content));
        }
    }
    found.sort();
    found
}

/// The link is what a Windows host without Developer Mode refuses to make.
#[test]
fn a_file_whose_link_cannot_be_made_stays_where_it_was() {
    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let (first, dir) = (home.path().join("first"), home.path().join("dir"));
    let last = home.path().join("last");
    std::fs::write(&first, "one").unwrap();
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("inner"), "two").unwrap();
    std::fs::write(&last, "three").unwrap();
    let before = tree_under(home.path());
    let specs = [&first, &dir, &last].map(|path| path.display().to_string());

    for refused in ["first", "dir", "last"] {
        let files = plan_file_adoption("test", &specs, repo.path()).unwrap();
        let link = |dest: &Path, at: &Path| {
            if dest.ends_with(refused) {
                return Err(std::io::Error::other("no links here"));
            }
            cfgd_core::create_symlink(dest, at)
        };
        let err = adopt_files_with(&files, &link).unwrap_err();
        assert_eq!(tree_under(home.path()), before, "{refused}");
        assert_eq!(tree_under(repo.path()), [], "{refused}");
        let message = err.to_string();
        let source = home.path().join(refused);
        assert!(
            message.contains(&format!("Cannot move '{}'", source.posix()))
                && message.contains("no links here")
                && message.contains("every file is still where it was"),
            "{message}"
        );
        let meta = err
            .downcast_ref::<crate::cli::error::CliErrorMeta>()
            .unwrap();
        assert_eq!(meta.extras["held"], serde_json::json!([]));
    }

    // A link that is gone when its turn comes fails after earlier files gave way.
    for lost in ["first", "dir", "last"] {
        let files = plan_file_adoption("test", &specs, repo.path()).unwrap();
        let link = |dest: &Path, at: &Path| match dest.ends_with(lost) {
            true => Ok(()),
            false => cfgd_core::create_symlink(dest, at),
        };
        let err = adopt_files_with(&files, &link).unwrap_err().to_string();
        let source = home.path().join(lost);
        assert!(
            err.contains(&format!("Cannot move '{}'", source.posix()))
                && err.contains("every file is still where it was"),
            "{err}"
        );
        assert_eq!(tree_under(home.path()), before, "{lost}");
        assert_eq!(tree_under(repo.path()), [], "{lost}");
    }

    // Something else took the place of a file already swapped, so its original
    // cannot go back: the refusal names where it is and keeps the copy.
    let files = plan_file_adoption("test", &specs[..2], repo.path()).unwrap();
    let staged: Vec<_> = files
        .iter()
        .map(|file| stage_adoption(file, &cfgd_core::create_symlink).unwrap())
        .collect();
    swap_for_link(&first, staged[0].as_ref().unwrap().path()).unwrap();
    std::fs::remove_file(&first).unwrap();
    std::fs::create_dir(&first).unwrap();
    std::fs::write(first.join("other"), "theirs").unwrap();
    let err = undo_adoption(&files, staged, 1, 1, anyhow::anyhow!("no links here"));
    let held = &err
        .downcast_ref::<crate::cli::error::CliErrorMeta>()
        .unwrap()
        .extras["held"];
    assert_eq!(held.as_array().unwrap().len(), 1, "{held}");
    assert_eq!(held[0]["file"], cfgd_core::to_posix_string(&first));
    let at = Path::new(held[0]["at"].as_str().unwrap());
    assert_eq!(std::fs::read_to_string(at).unwrap(), "one");
    let message = err.to_string();
    let put_back = format!("move '{}' back to '{}'", at.posix(), first.posix());
    assert!(
        message.contains(&put_back) && !message.contains("still where it was"),
        "{message}"
    );
    // The next run of the command is refused while the copy is there.
    let copy = files[0].dest.posix();
    assert!(
        message.contains(&format!("then delete the copy '{copy}'")),
        "{message}"
    );
    assert_eq!(held[0]["copy"], cfgd_core::to_posix_string(&files[0].dest));
    assert_eq!(std::fs::read_to_string(&files[0].dest).unwrap(), "one");
    assert!(files[1].dest.symlink_metadata().is_err());
    assert_eq!(std::fs::read_to_string(dir.join("inner")).unwrap(), "two");
    std::fs::remove_dir_all(&first).unwrap();
    std::fs::rename(at, &first).unwrap();
    std::fs::remove_dir_all(at.parent().unwrap()).unwrap();
    std::fs::remove_file(&files[0].dest).unwrap();
    assert_eq!(tree_under(home.path()), before);

    let files = plan_file_adoption("test", &specs, repo.path()).unwrap();
    let left = adopt_files_with(&files, &cfgd_core::create_symlink).unwrap();
    assert!(left.is_empty(), "{left:?}");
    assert!(first.is_symlink() && dir.is_symlink() && last.is_symlink());
    assert_eq!(std::fs::read_to_string(dir.join("inner")).unwrap(), "two");
}

/// A program that holds a file open without sharing it keeps the link from
/// taking the file's place, and the file is then where it was.
#[cfg(windows)]
#[test]
fn a_file_another_program_holds_open_is_reported_where_it_is() {
    use std::os::windows::fs::OpenOptionsExt;
    // FILE_SHARE_READ: others may read the file, and not move it.
    const SHARE_READ: u32 = 1;
    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let source = home.path().join("held");
    std::fs::write(&source, "mine").unwrap();
    let before = tree_under(home.path());
    let specs = [source.display().to_string()];
    let files = plan_file_adoption("test", &specs, repo.path()).unwrap();
    let open = std::fs::OpenOptions::new()
        .read(true)
        // no-gc-ok: an adoption copies the file while it is held.
        .share_mode(SHARE_READ)
        .open(&source)
        .unwrap();
    // A plain file stands in for the link, which a host may refuse to make.
    let link = |_: &Path, at: &Path| std::fs::write(at, "link");
    let err = adopt_files_with(&files, &link).unwrap_err().to_string();
    drop(open);
    assert!(err.contains("every file is still where it was"), "{err}");
    assert_eq!(tree_under(home.path()), before);
    assert_eq!(tree_under(repo.path()), []);
}

// ---------------------------------------------------------------------------
// resolve_profile_name
// ---------------------------------------------------------------------------

#[test]
fn resolve_profile_name_returns_explicit_name_without_reading_config() {
    // When an explicit name is provided, it is returned immediately —
    // the config file need not exist.
    let tmp = tempdir().unwrap();
    let cli = make_cli(tmp.path().join("nonexistent.yaml"));
    let name = crate::cli::RunContext::for_test(&cli, &quiet_printer(), |run| {
        resolve_profile_name(run, Some("staging"))
    })
    .unwrap();
    assert_eq!(name, "staging");
}

#[test]
fn resolve_profile_name_errors_when_no_config_and_no_explicit_name() {
    let tmp = tempdir().unwrap();
    let config_path = tmp.path().join("nonexistent.yaml");
    let cli = make_cli(config_path.clone());
    let err = crate::cli::RunContext::for_test(&cli, &quiet_printer(), |run| {
        resolve_profile_name(run, None)
    })
    .unwrap_err();
    let cfgd_err = err
        .downcast_ref::<cfgd_core::errors::CfgdError>()
        .expect("typed CfgdError");
    assert!(
        matches!(
            cfgd_err,
            cfgd_core::errors::CfgdError::Config(cfgd_core::errors::ConfigError::NotFound { .. })
        ),
        "expected ConfigError::NotFound, got: {cfgd_err}"
    );
    assert!(
        err.to_string().contains("config file not found")
            && err.to_string().contains("nonexistent.yaml"),
        "error should name the path: {err}"
    );
}

#[test]
fn resolve_profile_name_returns_cli_profile_override_when_set() {
    let tmp = tempdir().unwrap();
    let config_path = tmp.path().join("cfgd.yaml");
    std::fs::write(&config_path, CONFIG_YAML).unwrap();
    let mut cli = make_cli(config_path);
    cli.profile = Some("override-profile".to_string());
    // No explicit name passed → should fall through to cli.profile.
    let name = crate::cli::RunContext::for_test(&cli, &quiet_printer(), |run| {
        resolve_profile_name(run, None)
    })
    .unwrap();
    assert_eq!(name, "override-profile");
}

// ---------------------------------------------------------------------------
// managers_map
// ---------------------------------------------------------------------------

#[test]
fn managers_map_empty_registry_returns_empty_map() {
    let registry = ProviderRegistry::new();
    let map = registry.manager_map();
    assert!(map.is_empty());
}

#[test]
fn managers_map_keys_match_manager_names() {
    let mut registry = ProviderRegistry::new();
    registry.set_package_managers(packages::all_package_managers());
    let map = registry.manager_map();
    assert!(
        !map.is_empty(),
        "expected managers from all_package_managers"
    );
    // Every key must equal the corresponding manager's own name().
    for (name, mgr) in &map {
        assert_eq!(name, mgr.name(), "key mismatch for manager '{name}'");
    }
}

// ---------------------------------------------------------------------------
// module_state_map
// ---------------------------------------------------------------------------

#[test]
fn module_state_map_empty_store_returns_empty_map() {
    let state = cfgd_core::state::StateStore::open_in_memory().unwrap();
    let map = module_state_map(&state);
    assert!(map.is_empty());
}

// ---------------------------------------------------------------------------
// compose_with_sources — no-sources fast path
// ---------------------------------------------------------------------------

#[test]
fn compose_with_sources_no_sources_returns_local_profile_unchanged() {
    let tmp = tempdir().unwrap();
    let config_path = tmp.path().join("cfgd.yaml");
    std::fs::write(&config_path, CONFIG_YAML).unwrap();
    let profiles_dir = tmp.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("default.yaml"), PROFILE_YAML).unwrap();

    let cli = make_cli(config_path.clone());
    let cfg = config::load_config(&config_path).unwrap();
    let local = empty_resolved_profile(&["my-module".to_string()], "work");
    let printer = quiet_printer();
    let startup = crate::cli::startup::StartupDocument::load(&cli.config);
    let ctx = RunContext::new(&cli, &printer, &startup);

    let result = compose_with_sources(
        &ctx,
        &cfg,
        &local,
        &printer,
        true,
        composition::ConstraintMode::Enforce,
    )
    .unwrap();

    // No sources → resolved must equal the local profile passed in.
    assert_eq!(result.resolved.merged.modules, local.merged.modules);
    assert!(result.conflicts.is_empty());
    assert!(result.resolved.merged.source_env.is_empty());
    assert!(result.source_commits.is_empty());
}

/// Build a minimal local git repo that acts as a cfgd source.
///
/// The source's `<profile_name>.yaml` profile declares a module named
/// `source-module` AND a `cargo` package `source-pkg`, and the source ships a
/// body for `source-module` (in `modules/`, allow-listed via
/// `provides.modules`). This lets composition + module resolution be asserted
/// on a non-empty contribution of BOTH a package and a module from the source.
fn create_local_source_repo(root: &std::path::Path, profile_name: &str) -> PathBuf {
    create_local_source_repo_with_form(root, profile_name, false)
}

/// Like [`create_local_source_repo`], but `canonical` selects the profile
/// manifest layout inside the repo: `profiles/<name>/profile.yaml` (true)
/// vs the legacy flat `profiles/<name>.yaml` (false).
fn create_local_source_repo_with_form(
    root: &std::path::Path,
    profile_name: &str,
    canonical: bool,
) -> PathBuf {
    let repo_dir = root.join("source-repo");
    std::fs::create_dir_all(&repo_dir).unwrap();

    cfgd_core::test_helpers::fixture_repo(&repo_dir);

    let manifest = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: test-src\nspec:\n  provides:\n    profiles:\n      - {profile_name}\n    modules:\n      - source-module\n"
    );
    std::fs::write(repo_dir.join("cfgd-source.yaml"), &manifest).unwrap();

    let profile_yaml = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: {profile_name}\nspec:\n  modules:\n    - source-module\n  packages:\n    cargo:\n      - source-pkg\n"
    );
    let profile_path = if canonical {
        cfgd_core::config::canonical_profile_path(&repo_dir.join("profiles"), profile_name)
    } else {
        repo_dir
            .join("profiles")
            .join(format!("{profile_name}.yaml"))
    };
    std::fs::create_dir_all(profile_path.parent().unwrap()).unwrap();
    std::fs::write(&profile_path, &profile_yaml).unwrap();

    // Source-delivered module body, allow-listed by the manifest above.
    let module_dir = repo_dir.join("modules").join("source-module");
    std::fs::create_dir_all(&module_dir).unwrap();
    std::fs::write(
        module_dir.join("module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: source-module\nspec:\n  packages:\n    - name: module-pkg\n      prefer: [cargo]\n",
    )
    .unwrap();

    cfgd_core::test_helpers::fixture_git(&repo_dir, &["add", "."]);
    cfgd_core::test_helpers::fixture_git(&repo_dir, &["commit", "-m", "init"]);

    repo_dir
}

/// Build a cfgd.yaml that subscribes to a single local source selecting
/// `profile`, plus a local `default.yaml` profile, under `tmp`. Returns the
/// config path. Mirrors the layout the existing source tests build.
pub(crate) fn write_config_with_local_source(
    tmp: &std::path::Path,
    source_repo: &std::path::Path,
    source_profile: &str,
) -> PathBuf {
    let config_yaml = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n  sources:\n    - name: test-src\n      origin:\n        type: Git\n        url: {}\n        branch: master\n      subscription:\n        profile: {}\n",
        cfgd_core::to_posix_string(source_repo),
        source_profile,
    );
    let config_path = tmp.join("cfgd.yaml");
    std::fs::write(&config_path, &config_yaml).unwrap();
    let profiles_dir = tmp.join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("default.yaml"), PROFILE_YAML).unwrap();
    config_path
}

#[test]
#[serial]
fn compose_with_sources_with_local_source_merges_source_profile() {
    let tmp = tempdir().unwrap();
    let source_repo = create_local_source_repo(tmp.path(), "team");

    // cfgd.yaml with one local source that selects the "team" profile.
    // The source's team.yaml declares the `source-module` module, which
    // the composition must merge into the resolved profile.
    let config_yaml = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n  sources:\n    - name: test-src\n      origin:\n        type: Git\n        url: {}\n        branch: master\n      subscription:\n        profile: team\n",
        cfgd_core::to_posix_string(&source_repo)
    );
    let config_path = tmp.path().join("cfgd.yaml");
    std::fs::write(&config_path, &config_yaml).unwrap();
    let profiles_dir = tmp.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("default.yaml"), PROFILE_YAML).unwrap();

    let _allow = EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let mut cli = make_cli(config_path.clone());
    cli.state_dir = Some(tmp.path().join("state"));
    cli.cache_dir = Some(tmp.path().join("cache"));

    let cfg = config::load_config(&config_path).unwrap();
    let local = empty_resolved_profile(&["my-module".to_string()], "work");
    let printer = quiet_printer();
    let startup = crate::cli::startup::StartupDocument::load(&cli.config);
    let ctx = RunContext::new(&cli, &printer, &startup);

    let result = compose_with_sources(
        &ctx,
        &cfg,
        &local,
        &printer,
        true,
        composition::ConstraintMode::Enforce,
    )
    .unwrap();

    // Source-commit field must be populated — proves the source was
    // cloned, parsed, and tracked by the composition.
    assert!(
        result.source_commits.contains_key("test-src"),
        "expected source_commits to record 'test-src', got: {:?}",
        result.source_commits
    );
    let commit = &result.source_commits["test-src"];
    assert_eq!(
        commit.len(),
        40,
        "expected 40-char commit SHA, got '{commit}'"
    );

    // Behavior assertion: the source's team.yaml declares `source-module`,
    // so the merged profile must contain it alongside the local
    // `my-module`.
    assert!(
        result
            .resolved
            .merged
            .modules
            .contains(&"source-module".to_string()),
        "merged modules missing source contribution: {:?}",
        result.resolved.merged.modules
    );
}

/// Same end-to-end composition, but the source repo carries its profile in
/// the canonical bundle form (profiles/team/profile.yaml). The clone →
/// subscribe → compose path must resolve it identically to the flat form.
#[test]
#[serial]
fn compose_with_sources_merges_canonical_form_source_profile() {
    let tmp = tempdir().unwrap();
    let source_repo = create_local_source_repo_with_form(tmp.path(), "team", true);

    let config_yaml = format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n  sources:\n    - name: test-src\n      origin:\n        type: Git\n        url: {}\n        branch: master\n      subscription:\n        profile: team\n",
        cfgd_core::to_posix_string(&source_repo)
    );
    let config_path = tmp.path().join("cfgd.yaml");
    std::fs::write(&config_path, &config_yaml).unwrap();
    let profiles_dir = tmp.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("default.yaml"), PROFILE_YAML).unwrap();

    let _allow = EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let mut cli = make_cli(config_path.clone());
    cli.state_dir = Some(tmp.path().join("state"));
    cli.cache_dir = Some(tmp.path().join("cache"));

    let cfg = config::load_config(&config_path).unwrap();
    let local = empty_resolved_profile(&["my-module".to_string()], "work");
    let printer = quiet_printer();
    let startup = crate::cli::startup::StartupDocument::load(&cli.config);
    let ctx = RunContext::new(&cli, &printer, &startup);

    let result = compose_with_sources(
        &ctx,
        &cfg,
        &local,
        &printer,
        true,
        composition::ConstraintMode::Enforce,
    )
    .unwrap();

    assert!(
        result.source_commits.contains_key("test-src"),
        "expected source_commits to record 'test-src', got: {:?}",
        result.source_commits
    );
    assert!(
        result
            .resolved
            .merged
            .modules
            .contains(&"source-module".to_string()),
        "canonical-form source profile not merged: {:?}",
        result.resolved.merged.modules
    );
}

// ---------------------------------------------------------------------------
// resolve_desired_state — the one resolver every command flows through
// ---------------------------------------------------------------------------

/// A consumer subscribed to a source whose profile contributes a PACKAGE and
/// a MODULE: the read path (`refresh = false`) sees both the source package
/// and the source-delivered module body as desired state. This is the
/// coherence fix — before it, read paths resolved the local-only profile with
/// no source roots, so this would be empty.
#[test]
#[serial]
fn resolve_desired_state_read_path_sees_source_package_and_module() {
    let tmp = tempdir().unwrap();
    let source_repo = create_local_source_repo(tmp.path(), "team");
    let config_path = write_config_with_local_source(tmp.path(), &source_repo, "team");

    let _allow = EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let mut cli = make_cli(config_path.clone());
    cli.state_dir = Some(tmp.path().join("state"));
    cli.cache_dir = Some(tmp.path().join("cache"));
    let cfg = config::load_config(&config_path).unwrap();
    let local = empty_resolved_profile(&["my-module".to_string()], "work");
    let printer = quiet_printer();
    let startup = crate::cli::startup::StartupDocument::load(&cli.config);
    let ctx = RunContext::new(&cli, &printer, &startup);

    // Prime the cache with a refresh so the cache-only read path has a cache
    // dir to read (the daemon's sync task plays this role in production).
    compose_with_sources(
        &ctx,
        &cfg,
        &local,
        &printer,
        true,
        composition::ConstraintMode::Enforce,
    )
    .unwrap();

    // Read path: cache-only, no network.
    let desired = resolve_desired_state(
        &ctx,
        &cfg,
        &local,
        &[],
        false,
        &printer,
        false,
        composition::ConstraintMode::Enforce,
        &cfgd_core::modules::refuse_floor_bootstrap,
    )
    .unwrap();

    // The source profile's cargo package must be in the effective desired state.
    let cargo_pkgs: Vec<String> = desired
        .resolved
        .merged
        .packages
        .cargo
        .as_ref()
        .map(|c| c.packages.clone())
        .unwrap_or_default();
    assert!(
        cargo_pkgs.iter().any(|p| p == "source-pkg"),
        "read path missing source package: {cargo_pkgs:?}"
    );

    // The source-delivered module body must resolve (origin tagged to the source).
    let sm = desired
        .modules
        .iter()
        .find(|m| m.name == "source-module")
        .expect("read path must resolve source-delivered module body");
    assert_eq!(
        sm.origin.as_deref(),
        Some("test-src"),
        "source-delivered module must be tagged with its source origin"
    );
}

/// Cache-miss on a read path (source configured but never synced) → warn +
/// skip; the command still succeeds with local-only state.
#[test]
#[serial]
fn resolve_desired_state_read_path_cache_miss_falls_back_to_local() {
    let tmp = tempdir().unwrap();
    let source_repo = create_local_source_repo(tmp.path(), "team");
    let config_path = write_config_with_local_source(tmp.path(), &source_repo, "team");

    let _allow = EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let mut cli = make_cli(config_path.clone());
    // Point the source cache at a fresh, empty dir so the source is "never
    // synced" — no refresh primes it.
    cli.state_dir = Some(tmp.path().join("never-synced-state"));
    cli.cache_dir = Some(tmp.path().join("never-synced-cache"));
    let cfg = config::load_config(&config_path).unwrap();
    // Local profile carries a local package but no modules, so module
    // resolution is trivially empty and the assertion focuses on the
    // cache-miss fallback (source contribution absent, local survives).
    let mut local = ResolvedProfile {
        layers: Vec::new(),
        merged: MergedProfile::default(),
    };
    local.merged.packages.cargo = Some(cfgd_core::config::CargoSpec {
        file: None,
        packages: vec!["local-pkg".to_string()],
    });
    let printer = quiet_printer();
    let startup = crate::cli::startup::StartupDocument::load(&cli.config);
    let ctx = RunContext::new(&cli, &printer, &startup);

    // No prime: cache dir for 'test-src' does not exist.
    let desired = resolve_desired_state(
        &ctx,
        &cfg,
        &local,
        &[],
        false,
        &printer,
        false,
        composition::ConstraintMode::Enforce,
        &cfgd_core::modules::refuse_floor_bootstrap,
    )
    .unwrap();

    // Falls back to local: source package absent, local package survives.
    let cargo_pkgs: Vec<String> = desired
        .resolved
        .merged
        .packages
        .cargo
        .as_ref()
        .map(|c| c.packages.clone())
        .unwrap_or_default();
    assert!(
        !cargo_pkgs.iter().any(|p| p == "source-pkg"),
        "cache-miss must NOT include source package: {cargo_pkgs:?}"
    );
    assert!(
        cargo_pkgs.iter().any(|p| p == "local-pkg"),
        "local package must survive cache-miss fallback: {cargo_pkgs:?}"
    );
    assert!(
        desired.modules.is_empty(),
        "no local modules → empty module set on cache-miss fallback"
    );
}

/// The coherence invariant: apply (`refresh = true`) and a read path
/// (`refresh = false`) compute the SAME effective module set for the same
/// config + primed cache.
#[test]
#[serial]
fn resolve_desired_state_apply_and_read_compute_same_module_set() {
    let tmp = tempdir().unwrap();
    let source_repo = create_local_source_repo(tmp.path(), "team");
    let config_path = write_config_with_local_source(tmp.path(), &source_repo, "team");

    let _allow = EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let mut cli = make_cli(config_path.clone());
    cli.state_dir = Some(tmp.path().join("state"));
    cli.cache_dir = Some(tmp.path().join("cache"));
    let cfg = config::load_config(&config_path).unwrap();
    let local = empty_resolved_profile(&["my-module".to_string()], "work");
    let printer = quiet_printer();
    let startup = crate::cli::startup::StartupDocument::load(&cli.config);
    let ctx = RunContext::new(&cli, &printer, &startup);

    // refresh = true (apply/plan path) primes the cache AND resolves.
    let apply_side = resolve_desired_state(
        &ctx,
        &cfg,
        &local,
        &[],
        false,
        &printer,
        true,
        composition::ConstraintMode::Enforce,
        &cfgd_core::modules::refuse_floor_bootstrap,
    )
    .unwrap();
    // refresh = false (read path) on the now-primed cache.
    let read_side = resolve_desired_state(
        &ctx,
        &cfg,
        &local,
        &[],
        false,
        &printer,
        false,
        composition::ConstraintMode::Enforce,
        &cfgd_core::modules::refuse_floor_bootstrap,
    )
    .unwrap();

    let mut apply_modules: Vec<String> =
        apply_side.modules.iter().map(|m| m.name.clone()).collect();
    let mut read_modules: Vec<String> = read_side.modules.iter().map(|m| m.name.clone()).collect();
    apply_modules.sort();
    read_modules.sort();
    assert_eq!(
        apply_modules, read_modules,
        "apply and read paths must compute an identical effective module set"
    );
    assert!(
        apply_modules.contains(&"source-module".to_string()),
        "expected source-module in the shared effective set: {apply_modules:?}"
    );
}

/// No-sources regression: with no sources configured, `resolve_desired_state`
/// collapses to resolving the local profile's own modules with empty source
/// maps — identical to the old per-command path.
#[test]
#[serial]
fn resolve_desired_state_no_sources_resolves_local_only() {
    let tmp = tempdir().unwrap();
    let config_path = tmp.path().join("cfgd.yaml");
    std::fs::write(&config_path, CONFIG_YAML).unwrap();
    let profiles_dir = tmp.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("default.yaml"), PROFILE_YAML).unwrap();

    let cli = make_cli(config_path.clone());
    let cfg = config::load_config(&config_path).unwrap();
    // Local profile declares no modules → empty module set, empty source maps.
    let local = ResolvedProfile {
        layers: Vec::new(),
        merged: MergedProfile::default(),
    };
    let printer = quiet_printer();
    let startup = crate::cli::startup::StartupDocument::load(&cli.config);
    let ctx = RunContext::new(&cli, &printer, &startup);

    let desired = resolve_desired_state(
        &ctx,
        &cfg,
        &local,
        &[],
        false,
        &printer,
        false,
        composition::ConstraintMode::Enforce,
        &cfgd_core::modules::refuse_floor_bootstrap,
    )
    .unwrap();
    assert!(desired.modules.is_empty());
    assert!(desired.resolved.merged.source_env.is_empty());
    assert!(desired.source_commits.is_empty());
    assert_eq!(
        desired.resolved.merged.modules, local.merged.modules,
        "no-sources resolved must equal the local profile"
    );
}

/// The core module-isolation proof: `--module` without `--with-profile`
/// zeroes EVERY profile-owned contribution, not just packages/files. Builds a
/// local profile with content in every `MergedProfile` field — env, aliases,
/// packages, files, system, secrets, scripts, backups — resolves it under
/// `module_filter = ["standalone"]`, `with_profile = false`, and asserts every
/// one of those fields comes back empty/default on the far side while
/// `modules` carries exactly the requested name. The backups an isolated apply
/// takes are the ones the selected profile declares, and the profile on disk
/// here declares none, so the caller's own never flow through.
#[test]
#[serial]
fn resolve_desired_state_module_only_isolates_every_profile_owned_field() {
    let test_home = tempfile::tempdir().unwrap();
    let _test_home = cfgd_core::with_test_home_guard(test_home.path());
    let tmp = tempdir().unwrap();
    let config_path = tmp.path().join("cfgd.yaml");
    std::fs::write(&config_path, CONFIG_YAML).unwrap();
    let profiles_dir = tmp.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("default.yaml"), PROFILE_YAML).unwrap();

    let module_dir = tmp.path().join("modules").join("standalone");
    std::fs::create_dir_all(&module_dir).unwrap();
    std::fs::write(
        module_dir.join("module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: standalone\nspec: {}\n",
    )
    .unwrap();

    let cli = make_cli(config_path.clone());
    let cfg = config::load_config(&config_path).unwrap();

    let mut system = config::SystemSettings::new();
    system.insert(
        "hostname".to_string(),
        serde_yaml::Value::String("rich-host".to_string()),
    );

    let rich = ResolvedProfile {
        layers: Vec::new(),
        merged: MergedProfile {
            source_dirs: Default::default(),
            left_out: None,
            target_limits: Default::default(),
            source_env: Default::default(),
            skipped_sources: Vec::new(),
            loaded_sources: Vec::new(),
            modules: vec!["profile-only-module".to_string()],
            env: vec![config::EnvVar {
                name: "RICH_VAR".to_string(),
                value: "1".to_string(),
                platforms: vec![],
            }],
            env_scope: config::EnvScope::Login,
            aliases: vec![config::ShellAlias {
                name: "gs".to_string(),
                command: "git status".to_string(),
                platforms: vec![],
            }],
            packages: config::PackagesSpec {
                pipx: vec!["some-tool".to_string()],
                ..Default::default()
            },
            files: config::FilesSpec {
                managed: vec![],
                permissions: std::collections::HashMap::from([(
                    "/etc/rich".to_string(),
                    "0644".to_string(),
                )]),
            },
            system,
            secrets: vec![config::SecretSpec {
                source: "op://vault/item".to_string(),
                target: None,
                template: None,
                backend: None,
                envs: None,
            }],
            scripts: config::ScriptSpec {
                pre_apply: vec![config::ScriptEntry::Simple("echo pre".to_string())],
                ..Default::default()
            },
            backups: vec![config::BackupSpec {
                name: "daily".to_string(),
                source: PathBuf::from("/data"),
                destination: None,
                name_pattern: "{filename}.{timestamp}".to_string(),
                schedule: None,
                schedule_owner: Default::default(),
                retention: 10,
                pre_backup: vec![],
                post_backup: vec![],
                limits: None,
            }],
            entry_owners: Default::default(),
            layer_sources: Default::default(),
        },
    };

    let printer = quiet_printer();
    let startup = crate::cli::startup::StartupDocument::load(&cli.config);
    let ctx = RunContext::new(&cli, &printer, &startup);
    let desired = resolve_desired_state(
        &ctx,
        &cfg,
        &rich,
        &["standalone".to_string()],
        false,
        &printer,
        false,
        composition::ConstraintMode::Enforce,
        &cfgd_core::modules::refuse_floor_bootstrap,
    )
    .unwrap();

    let m = &desired.resolved.merged;
    assert_eq!(
        m.modules,
        vec!["standalone".to_string()],
        "isolate replaces the module list with exactly the requested name(s)"
    );
    assert!(
        m.env.is_empty(),
        "env must be zeroed under isolation, got: {:?}",
        m.env
    );
    assert_eq!(
        m.env_scope,
        config::EnvScope::default(),
        "env_scope must reset to its default under isolation"
    );
    assert!(
        m.aliases.is_empty(),
        "aliases must be zeroed under isolation, got: {:?}",
        m.aliases
    );
    assert!(
        m.packages.pipx.is_empty(),
        "packages must be zeroed under isolation (module's own resolved packages are tracked separately on DesiredState::modules)"
    );
    assert!(
        m.files.managed.is_empty() && m.files.permissions.is_empty(),
        "files must be zeroed under isolation"
    );
    assert!(
        m.system.is_empty(),
        "system must be zeroed under isolation, got: {:?}",
        m.system
    );
    assert!(
        m.secrets.is_empty(),
        "secrets must be zeroed under isolation, got: {:?}",
        m.secrets
    );
    assert!(
        m.scripts.pre_apply.is_empty(),
        "scripts must be zeroed under isolation, got: {:?}",
        m.scripts.pre_apply
    );
    assert!(
        m.backups.is_empty(),
        "the selected profile declares no backup, got: {:?}",
        m.backups
    );
}

/// The sibling proof for `--with-profile`: the named module is UNIONED into
/// the real profile's module list, and every other field of the composed
/// profile survives untouched — the opposite of isolation.
#[test]
#[serial]
fn resolve_desired_state_with_profile_unions_module_and_keeps_every_profile_owned_field() {
    let test_home = tempfile::tempdir().unwrap();
    let _test_home = cfgd_core::with_test_home_guard(test_home.path());
    let tmp = tempdir().unwrap();
    let config_path = tmp.path().join("cfgd.yaml");
    std::fs::write(&config_path, CONFIG_YAML).unwrap();
    let profiles_dir = tmp.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("default.yaml"), PROFILE_YAML).unwrap();

    for name in ["standalone", "profile-only-module"] {
        let module_dir = tmp.path().join("modules").join(name);
        std::fs::create_dir_all(&module_dir).unwrap();
        std::fs::write(
            module_dir.join("module.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: {name}\nspec: {{}}\n"
            ),
        )
        .unwrap();
    }

    let cli = make_cli(config_path.clone());
    let cfg = config::load_config(&config_path).unwrap();

    let rich = ResolvedProfile {
        layers: Vec::new(),
        merged: MergedProfile {
            modules: vec!["profile-only-module".to_string()],
            env: vec![config::EnvVar {
                name: "RICH_VAR".to_string(),
                value: "1".to_string(),
                platforms: vec![],
            }],
            ..Default::default()
        },
    };

    let printer = quiet_printer();
    let startup = crate::cli::startup::StartupDocument::load(&cli.config);
    let ctx = RunContext::new(&cli, &printer, &startup);
    let desired = resolve_desired_state(
        &ctx,
        &cfg,
        &rich,
        &["standalone".to_string()],
        true,
        &printer,
        false,
        composition::ConstraintMode::Enforce,
        &cfgd_core::modules::refuse_floor_bootstrap,
    )
    .unwrap();

    let m = &desired.resolved.merged;
    assert_eq!(
        m.modules,
        vec!["profile-only-module".to_string(), "standalone".to_string()],
        "--with-profile unions the requested module onto the end of the profile's own list"
    );
    assert_eq!(
        m.env,
        vec![config::EnvVar {
            name: "RICH_VAR".to_string(),
            value: "1".to_string(),
            platforms: vec![],
        }],
        "--with-profile must not zero any profile-owned field"
    );
}

/// Like [`create_local_source_repo`], but the delivered `source-module`
/// carries a `preApply` script instead of a package — a body
/// `load_source_modules` gates on the source's `subscription.allowScripts`
/// opt-in (default `false`, unset here). Used to prove: a `--module` naming a
/// module blocked this way must surface `ModuleError::ScriptsNotAllowed`, not
/// the swallowed "not found" the deleted `Err(e) if module_filter.is_some()
/// => Vec::new()` arm produced.
pub(crate) fn create_local_source_repo_with_blocked_script(root: &std::path::Path) -> PathBuf {
    let repo_dir = root.join("source-repo");
    std::fs::create_dir_all(&repo_dir).unwrap();

    cfgd_core::test_helpers::fixture_repo(&repo_dir);

    std::fs::write(
        repo_dir.join("cfgd-source.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: test-src\nspec:\n  provides:\n    modules:\n      - source-module\n",
    )
    .unwrap();

    let module_dir = repo_dir.join("modules").join("source-module");
    std::fs::create_dir_all(&module_dir).unwrap();
    std::fs::write(
        module_dir.join("module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: source-module\nspec:\n  scripts:\n    preApply:\n      - run: \"echo hi\"\n",
    )
    .unwrap();

    cfgd_core::test_helpers::fixture_git(&repo_dir, &["add", "."]);
    cfgd_core::test_helpers::fixture_git(&repo_dir, &["commit", "-m", "init"]);

    repo_dir
}

/// `--module source-module` against a source that never opted into
/// `subscription.allowScripts` must surface `ModuleError::ScriptsNotAllowed`
/// — the real reason resolution failed — rather than the generic "not found"
/// the deleted swallow arm (`Err(e) if module_filter.is_some() =>
/// Vec::new()`) used to produce for EVERY resolution error alike. This is the
/// scenario a fail-without-fix probe reproduces against a copied tree with
/// that arm reintroduced: RED (silently reports zero modules, no error)
/// without the fix, GREEN (typed `ScriptsNotAllowed`) with it.
#[test]
#[serial]
fn resolve_desired_state_module_blocked_by_scripts_not_allowed_surfaces_the_real_error() {
    let tmp = tempdir().unwrap();
    let source_repo = create_local_source_repo_with_blocked_script(tmp.path());
    let config_path = write_config_with_local_source(tmp.path(), &source_repo, "default");
    // `write_config_with_local_source` subscribes to a profile (`default`)
    // the source repo does not carry — irrelevant here, since this test
    // resolves `source-module` directly via `--module`, never through the
    // profile's own module list.

    let _allow = EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let mut cli = make_cli(config_path.clone());
    cli.state_dir = Some(tmp.path().join("state"));
    cli.cache_dir = Some(tmp.path().join("cache"));

    let cfg = config::load_config(&config_path).unwrap();
    let local = ResolvedProfile {
        layers: Vec::new(),
        merged: MergedProfile::default(),
    };
    let printer = quiet_printer();
    let startup = crate::cli::startup::StartupDocument::load(&cli.config);
    let ctx = RunContext::new(&cli, &printer, &startup);

    let result = resolve_desired_state(
        &ctx,
        &cfg,
        &local,
        &["source-module".to_string()],
        false,
        &printer,
        true,
        composition::ConstraintMode::Enforce,
        &cfgd_core::modules::refuse_floor_bootstrap,
    );
    let err = match result {
        Ok(_) => panic!("expected ScriptsNotAllowed, got Ok"),
        Err(e) => e,
    };

    let cfgd_err = err
        .downcast_ref::<cfgd_core::errors::CfgdError>()
        .unwrap_or_else(|| panic!("expected a typed CfgdError, got: {err}"));
    assert!(
        matches!(
            cfgd_err,
            cfgd_core::errors::CfgdError::Module(
                cfgd_core::errors::ModuleError::ScriptsNotAllowed { .. }
            )
        ),
        "expected ScriptsNotAllowed, got: {cfgd_err}"
    );
}

/// A registry build constructs every package manager and every configurator
/// this host supports. A resolution that walks no modules needs none of them,
/// so the cell it hands back must still be empty — and a caller that does ask
/// must still get a working registry out of it.
#[test]
#[serial]
fn a_module_free_resolution_builds_no_registry_until_one_is_asked_for() {
    let test_home = tempfile::tempdir().unwrap();
    let _test_home = cfgd_core::with_test_home_guard(test_home.path());
    let tmp = tempdir().unwrap();
    let config_path = tmp.path().join("cfgd.yaml");
    std::fs::write(&config_path, CONFIG_YAML).unwrap();
    let profiles_dir = tmp.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("default.yaml"), PROFILE_YAML).unwrap();

    let cli = make_cli(config_path.clone());
    let cfg = config::load_config(&config_path).unwrap();
    let printer = quiet_printer();
    let startup = crate::cli::startup::StartupDocument::load(&cli.config);
    let ctx = RunContext::new(&cli, &printer, &startup);

    let no_modules = ResolvedProfile {
        layers: Vec::new(),
        merged: MergedProfile::default(),
    };
    let mut desired = resolve_desired_state(
        &ctx,
        &cfg,
        &no_modules,
        &[],
        false,
        &printer,
        false,
        composition::ConstraintMode::Report,
        &cfgd_core::modules::refuse_floor_bootstrap,
    )
    .unwrap();
    assert!(
        !desired.registry_built(),
        "a resolution that walks no modules must build no registry"
    );
    assert!(
        !desired.take_registry(&cfg).package_managers().is_empty(),
        "the caller that does ask must still get a populated registry"
    );

    // The same resolution over a profile that names a module has to map its
    // packages onto managers, so that one really does build the registry.
    let module_dir = tmp.path().join("modules").join("my-module");
    std::fs::create_dir_all(&module_dir).unwrap();
    std::fs::write(
        module_dir.join("module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: my-module\nspec:\n  packages:\n    - name: module-pkg\n      prefer: [cargo]\n",
    )
    .unwrap();
    let with_module = empty_resolved_profile(&["my-module".to_string()], "work");
    let desired = resolve_desired_state(
        &ctx,
        &cfg,
        &with_module,
        &[],
        false,
        &printer,
        false,
        composition::ConstraintMode::Report,
        &cfgd_core::modules::refuse_floor_bootstrap,
    )
    .unwrap();
    assert!(
        desired.registry_built(),
        "a resolution that walks modules must build the registry it maps with"
    );
}

// ---------------------------------------------------------------------------
// sign_and_attest
// ---------------------------------------------------------------------------

#[test]
fn sign_and_attest_no_op_returns_both_false_without_cosign() {
    // Neither flag set: the function must not touch cosign at all and must
    // report nothing signed or attested. No shim is installed, so any
    // cosign shell-out would fail — proving the no-op path is taken.
    let printer = quiet_printer();
    let outcome = sign_and_attest(
        &printer,
        "localhost:5000/x:v1",
        &["sha256:dead"],
        None,
        false,
        false,
    )
    .expect("no-op sign/attest must succeed");
    assert!(!outcome.signed, "signed must be false when sign=false");
    assert!(
        !outcome.attested,
        "attested must be false when attest=false"
    );
}

#[test]
#[serial]
fn sign_and_attest_attest_without_git_warns_and_records_unknown_source() {
    // Attesting from a directory with no git remote/HEAD must emit the
    // "source as unknown" warning and still complete the attestation.
    let shim = cfgd_core::test_helpers::CosignTestShim::builder()
        .with_argv_logging(false)
        .with_exit(0)
        .install();
    let dir = tempdir().expect("tempdir");
    let _cwd = cfgd_core::test_helpers::CwdGuard::set(dir.path()).expect("cwd guard");

    // Normal verbosity: the Warn role is suppressed under Quiet.
    let (printer, cap) = Printer::for_test_at(Verbosity::Normal);
    let outcome = sign_and_attest(
        &printer,
        "localhost:5000/x:v1",
        &["sha256:dead"],
        None,
        false,
        true,
    )
    .expect("attest must succeed under the cosign shim");
    drop(printer);
    drop(shim);

    assert!(!outcome.signed, "signed must be false when sign=false");
    assert!(
        outcome.attested,
        "attested must be true after a successful attach"
    );
    let out = cap.lock().expect("capture lock");
    assert!(
        out.contains("record source as"),
        "no-git attestation must warn about unknown provenance source, got: {out}"
    );
}

#[test]
#[serial]
fn sign_and_attest_sign_failure_maps_to_sign_failed_meta() {
    // A non-zero cosign exit on the sign step must surface as a
    // CliErrorMeta with error_kind "sign_failed".
    let shim = cfgd_core::test_helpers::CosignTestShim::builder()
        .with_argv_logging(false)
        .with_exit(1)
        .install();
    let printer = quiet_printer();
    let err = sign_and_attest(
        &printer,
        "localhost:5000/x:v1",
        &["sha256:dead"],
        None,
        true,
        false,
    )
    .expect_err("failing cosign sign must return Err");
    drop(shim);

    let meta = err
        .downcast_ref::<crate::cli::CliErrorMeta>()
        .expect("sign failure returns CliErrorMeta");
    assert_eq!(
        meta.error_kind, "sign_failed",
        "cosign sign failure must map to sign_failed: {meta:?}"
    );
    assert_eq!(
        meta.extras["digest"], "sha256:dead",
        "the payload names the digest whose subject cosign refused: {meta:?}"
    );
}

#[test]
#[serial]
fn sign_and_attest_attest_failure_maps_to_attest_failed_meta() {
    // Provenance generation succeeds, but a non-zero cosign exit on the
    // attach step must surface as error_kind "attest_failed".
    let shim = cfgd_core::test_helpers::CosignTestShim::builder()
        .with_argv_logging(false)
        .with_exit(1)
        .install();
    let dir = tempdir().expect("tempdir");
    let _cwd = cfgd_core::test_helpers::CwdGuard::set(dir.path()).expect("cwd guard");

    let printer = quiet_printer();
    let err = sign_and_attest(
        &printer,
        "localhost:5000/x:v1",
        &["sha256:dead"],
        None,
        false,
        true,
    )
    .expect_err("failing cosign attest must return Err");
    drop(shim);

    let meta = err
        .downcast_ref::<crate::cli::CliErrorMeta>()
        .expect("attest failure returns CliErrorMeta");
    assert_eq!(
        meta.error_kind, "attest_failed",
        "cosign attach failure must map to attest_failed: {meta:?}"
    );
    assert_eq!(
        meta.extras["digest"], "sha256:dead",
        "the payload names the digest whose subject cosign refused: {meta:?}"
    );
}

/// Run `sign_and_attest` over two digests under a cosign that refuses only the
/// second, answering the error.
fn sign_and_attest_refusing_the_second_digest(sign: bool, attest: bool) -> anyhow::Error {
    let _shim = cfgd_core::test_helpers::ToolShim::install_failing_on(
        cfgd_core::COSIGN_BIN_ENV,
        "@sha256:bbb",
        "simulated refusal",
    );
    let dir = tempdir().expect("tempdir");
    let _cwd = cfgd_core::test_helpers::CwdGuard::set(dir.path()).expect("cwd guard");
    let printer = quiet_printer();
    sign_and_attest(
        &printer,
        "localhost:5000/x:v1",
        &["sha256:aaa", "sha256:bbb"],
        None,
        sign,
        attest,
    )
    .expect_err("a refusal of the second digest must return Err")
}

#[test]
#[serial]
fn sign_and_attest_sign_failure_names_the_digest_cosign_refused() {
    let err = sign_and_attest_refusing_the_second_digest(true, false);
    let meta = err
        .downcast_ref::<crate::cli::CliErrorMeta>()
        .expect("sign failure returns CliErrorMeta");
    assert_eq!(meta.error_kind, "sign_failed", "{meta:?}");
    assert_eq!(meta.extras["digest"], "sha256:bbb", "{meta:?}");
}

#[test]
#[serial]
fn sign_and_attest_attest_failure_names_the_digest_cosign_refused() {
    let err = sign_and_attest_refusing_the_second_digest(false, true);
    let meta = err
        .downcast_ref::<crate::cli::CliErrorMeta>()
        .expect("attest failure returns CliErrorMeta");
    assert_eq!(meta.error_kind, "attest_failed", "{meta:?}");
    assert_eq!(meta.extras["digest"], "sha256:bbb", "{meta:?}");
}

// ---------------------------------------------------------------------------
// display_and_persist_conflicts
// ---------------------------------------------------------------------------

#[test]
#[serial]
fn display_and_persist_conflicts_routes_roles_and_persists() {
    use std::collections::HashMap;

    let tmp = tempdir().expect("tempdir");
    let mut cli = make_cli(tmp.path().join("cfgd.yaml"));
    cli.state_dir = Some(tmp.path().join("state"));

    let result = composition::CompositionResult {
        resolved: ResolvedProfile {
            layers: Vec::new(),
            merged: MergedProfile::default(),
        },
        conflicts: vec![
            composition::ConflictResolution {
                resource_id: "pkg.ripgrep".to_string(),
                resolution_type: composition::ResolutionType::Locked,
                winning_source: "base".to_string(),
                details: "locked by base".to_string(),
            },
            composition::ConflictResolution {
                resource_id: "pkg.fd".to_string(),
                resolution_type: composition::ResolutionType::Override,
                winning_source: "team".to_string(),
                details: "overridden by team".to_string(),
            },
            composition::ConflictResolution {
                resource_id: "pkg.bat".to_string(),
                resolution_type: composition::ResolutionType::Default,
                winning_source: "base".to_string(),
                details: "silent default".to_string(),
            },
        ],
        source_commits: HashMap::new(),
        source_module_roots: Vec::new(),
        constraint_violations: Vec::new(),
    };

    let (printer, cap) = Printer::for_test_at(Verbosity::Normal);
    let startup = crate::cli::startup::StartupDocument::load(&cli.config);
    let ctx = RunContext::new(&cli, &printer, &startup);
    display_and_persist_conflicts(&ctx, &result, &printer);
    drop(printer);

    let out = cap.lock().expect("capture lock");
    assert!(
        out.contains("Source Conflicts"),
        "conflicts must render under their section: {out}"
    );
    // Locked routes to a Warn line, Override to an Info line; both details
    // must surface. The Default resolution is intentionally silent.
    assert!(
        out.contains("locked by base"),
        "Locked conflict detail must render: {out}"
    );
    assert!(
        out.contains("overridden by team"),
        "Override conflict detail must render: {out}"
    );
    assert!(
        !out.contains("silent default"),
        "Default resolution must NOT render a line: {out}"
    );

    // Persistence ran against a real state store (temp state_dir); reopening
    // it must succeed, proving the open_state_store branch was exercised.
    assert!(
        open_state_store(cli.state_dir.as_deref(), cli.scope()).is_ok(),
        "state store must be openable after persistence"
    );
}

#[test]
#[serial]
fn display_and_persist_conflicts_rewords_the_arrow_on_the_primary_apply_surface() {
    use std::collections::HashMap;

    let tmp = tempdir().expect("tempdir");
    let mut cli = make_cli(tmp.path().join("cfgd.yaml"));
    cli.state_dir = Some(tmp.path().join("state"));

    let result = composition::CompositionResult {
        resolved: ResolvedProfile {
            layers: Vec::new(),
            merged: MergedProfile::default(),
        },
        conflicts: vec![composition::ConflictResolution {
            resource_id: "package:apt:curl".to_string(),
            resolution_type: composition::ResolutionType::Locked,
            winning_source: "acme-baseline".to_string(),
            details: "LOCKED curl <- acme-baseline".to_string(),
        }],
        source_commits: HashMap::new(),
        source_module_roots: Vec::new(),
        constraint_violations: Vec::new(),
    };

    let (printer, cap) = Printer::for_test_at(Verbosity::Normal);
    let startup = crate::cli::startup::StartupDocument::load(&cli.config);
    let ctx = RunContext::new(&cli, &printer, &startup);
    display_and_persist_conflicts(&ctx, &result, &printer);
    drop(printer);

    let out = cap.lock().expect("capture lock");
    // Same event, same producer as source add's preview — the two must not
    // disagree about which vocabulary reaches the terminal.
    assert!(
        out.contains("LOCKED curl from acme-baseline"),
        "apply's Source Conflicts section must reword the arrow: {out}"
    );
    assert!(
        !out.contains("<-"),
        "a raw ASCII arrow must never reach the terminal: {out}"
    );
}

#[test]
fn the_desired_state_registers_each_custom_manager_exactly_once() {
    let tmp = tempdir().unwrap();
    let config_path = tmp.path().join("cfgd.yaml");
    std::fs::write(&config_path, CONFIG_YAML).unwrap();
    let profiles_dir = tmp.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    std::fs::write(profiles_dir.join("default.yaml"), PROFILE_YAML).unwrap();

    let cli = make_cli(config_path.clone());
    let cfg = config::load_config(&config_path).unwrap();
    let printer = quiet_printer();
    let startup = crate::cli::startup::StartupDocument::load(&cli.config);
    let ctx = RunContext::new(&cli, &printer, &startup);

    let mut local = empty_resolved_profile(&["my-module".to_string()], "work");
    local.merged.modules.clear();
    local.merged.packages.custom = vec![cfgd_core::config::CustomManagerSpec {
        name: "mise".to_string(),
        check: "mise --version".to_string(),
        list_installed: "mise ls".to_string(),
        install: "mise use -g {package}".to_string(),
        uninstall: "mise rm -g {package}".to_string(),
        update: None,
        packages: vec!["node".to_string()],
    }];

    let mut desired = resolve_desired_state(
        &ctx,
        &cfg,
        &local,
        &[],
        false,
        &printer,
        false,
        composition::ConstraintMode::Report,
        &cfgd_core::modules::refuse_floor_bootstrap,
    )
    .unwrap();

    // The registry the resolution hands back is the one the caller applies with.
    // Registered twice, `package_managers()` answers with two managers of the
    // same name, and every surface that folds over them — availability, the
    // stranded-install warning, the concurrency lane keyed on the name — sees
    // a manager that does not exist.
    let mise = desired
        .take_registry(&cfg)
        .package_managers()
        .iter()
        .filter(|m| m.name() == "mise")
        .count();
    assert_eq!(mise, 1);
}

// Every user-owned document a command rewrites through `rewrite_user_yaml`
// — the machine config, a profile, a module — comes back holding only what
// its author declared. A serde round-trip of the typed struct otherwise writes
// `daemon: null`, `origin: []`, `packages: null`, `system: {}`, … for every
// section the file never had, and a `daemon: null` was what `cfgd config set
// daemon.reconcile.autoApply` refused to traverse after `cfgd init --from`.
// Parsing each document from its minimal YAML (rather than building the struct
// by hand) is what makes this walk the population: a field added to any of
// these specs later defaults into the round-trip and is checked here without
// anyone naming it.
#[test]
fn rewriting_a_user_document_writes_no_absent_sections() {
    let dir = tempdir().unwrap();
    let cases: [(&str, &str); 3] = [
        (
            "cfgd.yaml",
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: probe\nspec:\n  profile: base\n",
        ),
        (
            "base.yaml",
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec:\n  modules:\n    - nvim\n",
        ),
        (
            "module.yaml",
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: nvim\nspec:\n  packages:\n    - name: neovim\n",
        ),
    ];
    for (file, source) in cases {
        let path = dir.path().join(file);
        std::fs::write(&path, source).unwrap();
        match file {
            "cfgd.yaml" => {
                let doc: CfgdConfig = serde_yaml::from_str(source).unwrap();
                rewrite_user_yaml(&path, &doc).unwrap();
            }
            "base.yaml" => {
                let doc: cfgd_core::config::ProfileDocument = serde_yaml::from_str(source).unwrap();
                rewrite_user_yaml(&path, &doc).unwrap();
            }
            _ => {
                let doc: cfgd_core::config::ModuleDocument = serde_yaml::from_str(source).unwrap();
                rewrite_user_yaml(&path, &doc).unwrap();
            }
        }
        let written = std::fs::read_to_string(&path).unwrap();
        for litter in [": null", ": []", ": {}", "fileStrategy: Symlink"] {
            assert!(
                !written.contains(litter),
                "{file}: rewrite wrote {litter:?} for a section the author never declared:\n{written}"
            );
        }
        // Symmetric round-trip: what was written parses back as the same document
        // kind, so pruning dropped nothing a reader needs.
        let reparsed: serde_yaml::Value = serde_yaml::from_str(&written).unwrap();
        let original: serde_yaml::Value = serde_yaml::from_str(source).unwrap();
        assert_eq!(
            reparsed, original,
            "{file}: rewrite changed the document's content"
        );
    }
}

// A default scalar is dropped only when the author never declared it: a config
// that wrote `fileStrategy: Symlink` out on purpose keeps it, and the same
// struct still carries the key in a `-o json` payload, which is what a
// per-field `skip_serializing_if` got wrong.
#[test]
fn a_declared_default_scalar_is_kept_and_the_payload_always_carries_it() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("cfgd.yaml");
    let source = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: probe\nspec:\n  profile: base\n  fileStrategy: Symlink\n";
    std::fs::write(&path, source).unwrap();
    let doc: CfgdConfig = serde_yaml::from_str(source).unwrap();
    rewrite_user_yaml(&path, &doc).unwrap();
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(
        written.contains("fileStrategy: Symlink"),
        "a declared default was dropped from the user's file:\n{written}"
    );

    let payload = serde_json::to_value(&doc).unwrap();
    assert_eq!(
        payload["spec"]["fileStrategy"],
        serde_json::json!("Symlink"),
        "the serialized payload must name the effective strategy even when it is the default"
    );
}

// Every undeclared default is dropped, however many the struct carries: the
// prune judges each candidate against the same document, so dropping one does
// not make the next one look load-bearing.
#[test]
fn every_undeclared_default_scalar_is_dropped_not_only_the_first() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("cfgd.yaml");
    let source = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: probe\nspec:\n  profile: base\n";
    std::fs::write(&path, source).unwrap();
    let doc: CfgdConfig = serde_yaml::from_str(source).unwrap();
    rewrite_user_yaml(&path, &doc).unwrap();
    let written = std::fs::read_to_string(&path).unwrap();
    for litter in ["fileStrategy: Symlink", "migrationPolicy: Prompt"] {
        assert!(
            !written.contains(litter),
            "rewrite kept the undeclared default {litter:?}:\n{written}"
        );
    }
}

// A non-default scalar the author never declared is real content (a
// `profile switch` writing the new profile name) and is never pruned.
#[test]
fn an_undeclared_non_default_scalar_is_written() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("cfgd.yaml");
    let source = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: probe\nspec:\n  profile: base\n";
    std::fs::write(&path, source).unwrap();
    let mut doc: CfgdConfig = serde_yaml::from_str(source).unwrap();
    doc.spec.file_strategy = cfgd_core::config::FileStrategy::Copy;
    rewrite_user_yaml(&path, &doc).unwrap();
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(
        written.contains("fileStrategy: Copy"),
        "an undeclared non-default value was pruned:\n{written}"
    );
}

// The one shape the prune must never touch: a sequence ELEMENT is data even
// when it is empty or null, and the document's top-level keys stay whatever
// the type serialized.
#[test]
fn prune_absent_sections_keeps_sequence_elements_and_top_level_keys() {
    let mut tree: serde_yaml::Value = serde_yaml::from_str(
        "spec:\n  files:\n    - source: a\n      mode: null\n    - {}\n  empty: []\nmeta: null\n",
    )
    .unwrap();
    prune_absent_sections(&mut tree, 0);
    let expected: serde_yaml::Value =
        serde_yaml::from_str("spec:\n  files:\n    - source: a\n    - {}\nmeta: null\n").unwrap();
    assert_eq!(tree, expected);
}
