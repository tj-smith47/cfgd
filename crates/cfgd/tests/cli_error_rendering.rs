//! End-to-end proof of the central CLI error sink (`render_cli_error`).
//!
//! These tests drive the REAL `cfgd` binary on failing commands — the only path
//! that traverses `main`'s dispatch and `render_cli_error`. Unit tests call `cmd_*`
//! handlers directly and never reach the sink, which is exactly why the systemic
//! double-print / json-stray-line / json-silent bug survived "completed" + reviews.
//! The invariants pinned here:
//!   - human mode: exactly ONE `✗` failure line on stderr (never two), with the
//!     error text;
//!   - structured mode (`-o json`): stdout is exactly ONE JSON object (parsing the
//!     whole stdout as a single value fails if a second was concatenated), NEVER
//!     silent on failure, and no `✗` human line leaks onto stdout;
//!   - the structured payload carries the expected `error` kind.

mod cfgd_binary;
use cfgd_binary::cfgd_bin;
use cfgd_core::test_helpers::fixture_git;

/// Minimal valid config dir (so a command reaches its own not-found logic rather
/// than failing earlier on missing config).
fn create_valid_config(dir: &std::path::Path) {
    std::fs::create_dir_all(dir.join("profiles")).unwrap();
    std::fs::write(
        dir.join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec:\n  profile: base\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("profiles/base.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec: {}\n",
    )
    .unwrap();
}

fn run(args: &[&str]) -> (String, String, Option<i32>) {
    let out = cfgd_bin().unwrap().args(args).output().unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code(),
    )
}

/// stdout in structured mode must be exactly ONE JSON value — concatenated objects
/// (the duplication signature) make `from_str` fail on trailing input.
fn parse_single_json(stdout: &str) -> serde_json::Value {
    serde_json::from_str(stdout.trim()).unwrap_or_else(|e| {
        panic!(
            "structured failure stdout must be exactly one JSON value (got error {e}): {stdout:?}"
        )
    })
}

#[test]
fn module_show_not_found_human_emits_exactly_one_fail_line() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let cfg = dir.path().join("cfgd.yaml");

    let (stdout, stderr, code) = run(&[
        "module",
        "show",
        "does-not-exist",
        "--config",
        cfg.to_str().unwrap(),
    ]);

    assert_ne!(code, Some(0), "missing module must fail");
    assert_eq!(
        stderr.matches('✗').count(),
        1,
        "exactly one ✗ failure line on stderr — stderr: {stderr:?}"
    );
    assert!(
        stderr.contains("not found"),
        "failure text must say not found — stderr: {stderr:?}"
    );
    assert!(
        !stdout.contains('✗'),
        "no failure line on stdout in human mode — stdout: {stdout:?}"
    );
}

#[test]
fn module_show_not_found_json_emits_one_payload_never_silent() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let cfg = dir.path().join("cfgd.yaml");

    let (stdout, _stderr, code) = run(&[
        "module",
        "show",
        "does-not-exist",
        "--config",
        cfg.to_str().unwrap(),
        "-o",
        "json",
    ]);

    assert_ne!(code, Some(0), "missing module must fail");
    assert!(
        !stdout.trim().is_empty(),
        "structured failure must NOT be silent on stdout"
    );
    assert!(
        !stdout.contains('✗'),
        "no human ✗ line beside the json payload — stdout: {stdout:?}"
    );
    let v = parse_single_json(&stdout);
    assert_eq!(v["error"], "not_found", "payload error kind — got {v}");
    assert_eq!(v["name"], "does-not-exist");
}

#[test]
fn missing_config_human_emits_one_fail_line_and_init_hint() {
    let dir = tempfile::tempdir().unwrap();
    let nonexistent = dir.path().join("nope").join("cfgd.yaml");

    let (stdout, stderr, code) = run(&["status", "--config", nonexistent.to_str().unwrap()]);

    // Exit 3 = NoConfig: cli_error_ctx's exit code survives to the real process
    // exit, end to end, beyond the unit level.
    assert_eq!(code, Some(3), "missing config must exit NoConfig(3)");
    assert_eq!(
        stderr.matches('✗').count(),
        1,
        "exactly one ✗ failure line on stderr — stderr: {stderr:?}"
    );
    assert!(
        stderr.contains("cfgd init"),
        "missing-config failure must surface the `cfgd init` remediation hint — stderr: {stderr:?}"
    );
    assert!(
        !stdout.contains('✗'),
        "stdout clean in human mode: {stdout:?}"
    );
}

#[test]
fn missing_config_json_emits_one_payload_never_silent() {
    let dir = tempfile::tempdir().unwrap();
    let nonexistent = dir.path().join("nope").join("cfgd.yaml");

    let (stdout, _stderr, code) = run(&[
        "status",
        "--config",
        nonexistent.to_str().unwrap(),
        "-o",
        "json",
    ]);

    assert_eq!(code, Some(3), "missing config must exit NoConfig(3)");
    assert!(
        !stdout.trim().is_empty(),
        "structured failure must NOT be silent on stdout"
    );
    let v = parse_single_json(&stdout);
    assert!(
        v.get("error").is_some(),
        "structured failure payload must carry an `error` key — got {v}"
    );
}

/// The same class decision, over the real binary's dispatch: a refusal's
/// remediation survives `CFGD_USAGE_HINTS=false`.
///
/// `usageHints` decides tutorial pointers; the one statement of what would let
/// a refused command run always renders. The child's stderr is read raw — a piped
/// child resolves `ColorChoice::Auto` to no colour, so there is nothing to
/// strip — and the fixture declares a module, because the not-found hint names
/// the modules that DO exist and a config declaring none carries no hint to
/// suppress.
#[test]
fn a_refusal_names_its_fix_end_to_end_with_usage_hints_off() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let module_dir = dir.path().join("modules").join("git");
    std::fs::create_dir_all(&module_dir).unwrap();
    std::fs::write(
        module_dir.join("module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: git\nspec: {}\n",
    )
    .unwrap();

    let out = cfgd_bin()
        .unwrap()
        .env(cfgd_core::CFGD_USAGE_HINTS_ENV, "false")
        .args(["module", "show", "nope", "--config"])
        .arg(dir.path().join("cfgd.yaml"))
        .output()
        .unwrap();

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(6),
        "module show must refuse with NotFound(6), or the hint below is a tutorial `usageHints` may take away — stderr: {stderr:?}"
    );
    assert!(
        stderr.contains("→ "),
        "the refusal's remediation survives the gate: {stderr:?}"
    );
    assert!(
        stderr.contains("Available modules: git"),
        "and it still names the way out: {stderr:?}"
    );
}

/// The `-o json` payload a refusal leaves on stdout, run against a valid
/// config so each command reaches its own refusal past the config read.
fn json_refusal(dir: &std::path::Path, args: &[&str]) -> serde_json::Value {
    create_valid_config(dir);
    json_refusal_against(&dir.join("cfgd.yaml"), args)
}

/// A refused flag value names the flag, repeats the value and, where the
/// accepted words are a closed list, carries that list.
#[test]
fn an_unknown_context_names_its_flag_value_and_the_accepted_words_in_json() {
    let dir = tempfile::tempdir().unwrap();
    let v = json_refusal(dir.path(), &["apply", "--context", "bogus"]);
    assert_eq!(
        v,
        serde_json::json!({
            "error": "invalid_argument",
            "name": "--context",
            "flag": "--context",
            "value": "bogus",
            "valid": ["apply", "reconcile"],
        })
    );
}

/// An unknown `bootstrap.` selector carries the selectors that would have
/// matched, cfgd's own groups and the managers alike.
#[test]
fn an_unknown_bootstrap_selector_names_the_selectors_it_accepts_in_json() {
    let dir = tempfile::tempdir().unwrap();
    let v = json_refusal(dir.path(), &["plan", "--phase", "bootstrap.nope"]);
    assert_eq!(v["error"], "invalid_argument", "{v}");
    assert_eq!(v["flag"], "--phase", "{v}");
    assert_eq!(v["value"], "bootstrap.nope", "{v}");
    let valid: Vec<&str> = v["valid"]
        .as_array()
        .unwrap_or_else(|| panic!("`valid` is a list: {v}"))
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert!(
        valid.contains(&"managers") && valid.contains(&"apt"),
        "`valid` lists cfgd's groups and the managers: {v}"
    );
}

/// `--with-profile` with no `--module` is a flag missing its partner.
#[test]
fn with_profile_without_a_module_is_a_missing_argument_in_json() {
    let dir = tempfile::tempdir().unwrap();
    let v = json_refusal(dir.path(), &["plan", "--with-profile"]);
    assert_eq!(
        v,
        serde_json::json!({
            "error": "missing_argument",
            "name": "--with-profile",
            "flag": "--with-profile",
            "requires": "--module",
        })
    );
}

/// A secret verb handed a file that is not there names the path it looked at.
#[test]
fn a_secret_verb_on_a_missing_file_is_not_found_with_its_path_in_json() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("absent.enc");
    let v = json_refusal(
        dir.path(),
        &["secret", "encrypt", missing.to_str().unwrap()],
    );
    let path = cfgd_core::to_posix_string(&missing);
    assert_eq!(
        v,
        serde_json::json!({ "error": "not_found", "name": &path, "path": &path })
    );
}

/// An unknown `explain` field path names the resource it was read against and
/// the fields available where the path stopped resolving.
#[test]
fn an_unknown_explain_field_path_names_the_fields_where_it_stopped_in_json() {
    let dir = tempfile::tempdir().unwrap();
    let v = json_refusal(dir.path(), &["explain", "profile.spec.packages.nope"]);
    assert_eq!(v["error"], "not_found", "{v}");
    assert_eq!(v["resource"], "profile", "{v}");
    let available: Vec<&str> = v["available"]
        .as_array()
        .unwrap_or_else(|| panic!("`available` is a list: {v}"))
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert!(
        available.contains(&"brew") && !available.contains(&"packages"),
        "`available` lists the children of `spec.packages`, where resolution stopped: {v}"
    );
}

/// A retired `status` switch is a refused flag like any other: it names the
/// switch, carries the value clap read for it and the command that replaces it.
#[test]
fn a_retired_status_switch_names_its_flag_value_and_replacement_in_json() {
    let dir = tempfile::tempdir().unwrap();
    let v = json_refusal(dir.path(), &["status", "--show-all"]);
    assert_eq!(
        v,
        serde_json::json!({
            "error": "invalid_argument",
            "name": "--show-all",
            "flag": "--show-all",
            "value": "true",
            "replacement": "cfgd status -o wide",
        })
    );
}

/// A resource name refused at creation names the argument, repeats the name
/// and says which kind of resource it was for.
#[test]
fn a_refused_resource_name_names_its_argument_and_value_in_json() {
    let dir = tempfile::tempdir().unwrap();
    let v = json_refusal(dir.path(), &["module", "create", "my mod"]);
    assert_eq!(
        v,
        serde_json::json!({
            "error": "invalid_argument",
            "name": "my mod",
            "flag": "<NAME>",
            "value": "my mod",
            "resource": "module",
        })
    );
}

/// A config document whose `spec` is `spec_tail`, beside the default profile.
fn write_config_with_spec(dir: &std::path::Path, spec_tail: &str) -> std::path::PathBuf {
    create_valid_config(dir);
    let config = dir.join("cfgd.yaml");
    std::fs::write(
        &config,
        format!("apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\n{spec_tail}"),
    )
    .unwrap();
    config
}

/// A bare `spec:` is a spec with nothing in it yet, so a verb writing under it
/// creates the sections it writes to, as `config set` does.
#[test]
fn module_registry_add_writes_under_a_bare_spec() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config_with_spec(dir.path(), "spec:\n");
    let out = cfgd_bin()
        .unwrap()
        .args([
            "module",
            "registry",
            "add",
            "https://github.com/example/mods.git",
        ])
        .arg("--config")
        .arg(&config)
        .args(["-o", "json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    let v = parse_single_json(&stdout);
    assert_eq!(v["name"], "example", "{v}");

    let written: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    assert_eq!(
        written["spec"]["modules"]["registries"][0]["url"],
        "https://github.com/example/mods.git"
    );
}

/// A `spec` holding something other than a mapping is refused as a document
/// contradicting its schema, and the refusal says what the document holds.
#[test]
fn a_spec_that_is_not_a_mapping_is_refused_naming_what_it_holds() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config_with_spec(dir.path(), "spec: 3\n");
    let before = std::fs::read_to_string(&config).unwrap();
    let args = [
        "module",
        "registry",
        "add",
        "https://github.com/example/mods.git",
    ];

    let v = json_refusal_against(&config, &args);
    let path = cfgd_core::to_posix_string(&config);
    assert_eq!(
        v,
        serde_json::json!({ "error": "parse_failed", "name": &path, "path": &path })
    );

    let (_, stderr, code) = run(&[&args[..], &["--config", config.to_str().unwrap()]].concat());
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("'spec' holds a scalar where a mapping belongs"),
        "the refusal names what the document holds: {stderr}"
    );
    assert_eq!(std::fs::read_to_string(&config).unwrap(), before);
}

/// A config holding one source, `s`, whose entry ends on `subscription`.
fn write_config_with_source(dir: &std::path::Path, subscription: &str) -> std::path::PathBuf {
    write_config_with_spec(
        dir,
        &format!(
            "spec:\n  sources:\n  - name: s\n    origin:\n      type: Git\n      url: https://example.com/x.git\n{subscription}"
        ),
    )
}

/// A key written twice under `spec.aliases` loads, and stops only the edit that
/// has to write the document back. That refusal is typed and exits 4 too.
#[test]
fn an_edit_of_a_config_naming_a_key_twice_is_refused_as_a_config_failure_in_json() {
    for (verb, kind) in [
        (&["source", "remove", "s", "--keep-all"][..], "config"),
        (&["source", "update", "s", "--allow-scripts"], "config"),
        (&["source", "priority", "s", "7"], "config"),
        (
            &["source", "override", "s", "set", "env.EDITOR", "vim"],
            "config",
        ),
        (&["config", "set", "fileStrategy", "Copy"], "parse_failed"),
        (&["config", "unset", "fileStrategy"], "parse_failed"),
        (&["config", "get", "fileStrategy"], "parse_failed"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let config =
            write_config_with_source(dir.path(), "  aliases:\n    up: apply\n    up: plan\n");
        let document = std::fs::read_to_string(&config).unwrap();

        let out = cfgd_bin()
            .unwrap()
            .args(verb)
            .arg("--config")
            .arg(&config)
            .args(["-o", "json"])
            .output()
            .unwrap();

        let v = parse_single_json(&String::from_utf8_lossy(&out.stdout));
        assert_eq!(v["error"], kind, "{verb:?}: {v}");
        assert_eq!(out.status.code(), Some(4), "{verb:?}: {v}");
        assert_eq!(std::fs::read_to_string(&config).unwrap(), document);
    }
}

#[test]
fn a_config_that_is_not_text_is_the_config_domain_for_a_read_and_an_edit() {
    for verb in [
        &["config", "get", "profile"][..],
        &["source", "priority", "s", "7"],
    ] {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("cfgd.yaml");
        std::fs::write(&config, b"spec: \xff\n").unwrap();

        let v = json_refusal_against(&config, verb);

        assert_eq!(v["error"], "config", "{verb:?}: {v}");
    }
}

/// `cfgd source priority` against `config`, as its `-o json` payload and exit.
fn source_priority_json(
    config: &std::path::Path,
    args: &[&str],
) -> (serde_json::Value, Option<i32>) {
    let out = cfgd_bin()
        .unwrap()
        .args(["source", "priority"])
        .args(args)
        .arg("--config")
        .arg(config)
        .args(["-o", "json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    (parse_single_json(&stdout), out.status.code())
}

/// A source whose `subscription` is absent, bare or `null` holds the default
/// block, so a new priority is written into it, and the file it leaves loads
/// and reports that priority. A bare block used to be rewritten as `null` with
/// the priority dropped, and every later command refused the file.
#[test]
fn source_priority_writes_into_an_absent_or_bare_subscription_and_the_file_still_loads() {
    for (case, block) in [
        ("absent", ""),
        ("bare", "    subscription:\n"),
        ("null", "    subscription: null\n"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let config = write_config_with_source(dir.path(), block);

        let (v, code) = source_priority_json(&config, &["s", "7"]);
        assert_eq!(code, Some(0), "{case}: {v}");
        assert_eq!(
            v,
            serde_json::json!({ "name": "s", "priority": 7, "previousPriority": 500 }),
            "{case}"
        );

        let written: serde_yaml::Value =
            serde_yaml::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        assert_eq!(
            written["spec"]["sources"][0]["subscription"]["priority"], 7,
            "{case}: the file records the priority: {written:?}"
        );

        let (v, code) = source_priority_json(&config, &["s"]);
        assert_eq!(code, Some(0), "{case}: the written file loads: {v}");
        assert_eq!(
            v,
            serde_json::json!({ "name": "s", "priority": 7 }),
            "{case}"
        );
    }
}

/// A source whose `sync` block is written `null` loads with the default block,
/// as a bare `sync:` beside it does, so `source list` reports the source.
#[test]
fn a_source_whose_sync_block_is_null_loads_and_lists() {
    for (case, block) in [("bare", "    sync:\n"), ("null", "    sync: null\n")] {
        let dir = tempfile::tempdir().unwrap();
        let config = write_config_with_source(dir.path(), block);
        let out = cfgd_bin()
            .unwrap()
            .args(["source", "list", "--config"])
            .arg(&config)
            .args(["-o", "json"])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{case}: {stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let v = parse_single_json(&stdout);
        assert_eq!(v[0]["name"], "s", "{case}: {v}");
        assert_eq!(v[0]["priority"], 500, "{case}: {v}");
    }
}

/// A config whose `spec.aliases` is written bare or `null` loads, so a
/// command reading it runs.
#[test]
fn a_config_whose_aliases_are_null_loads_and_lists() {
    for (case, block) in [("bare", "  aliases:\n"), ("null", "  aliases: null\n")] {
        let dir = tempfile::tempdir().unwrap();
        let config = write_config_with_source(dir.path(), block);
        let out = cfgd_bin()
            .unwrap()
            .args(["source", "list", "--config"])
            .arg(&config)
            .args(["-o", "json"])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{case}: {stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            parse_single_json(&stdout)[0]["name"],
            "s",
            "{case}: {stdout}"
        );
    }
}

/// An out-of-range priority given to `source priority` is refused as the
/// `[VALUE]` positional its `--help` prints, the argument the invocation
/// actually carried.
#[test]
fn an_out_of_range_source_priority_names_its_positional_in_json() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config_with_source(dir.path(), "");
    let before = std::fs::read_to_string(&config).unwrap();

    let (v, code) = source_priority_json(&config, &["s", "4294967295"]);
    assert_eq!(code, Some(1), "{v}");
    assert_eq!(
        v,
        serde_json::json!({
            "error": "invalid_argument",
            "name": "[VALUE]",
            "flag": "[VALUE]",
            "value": "4294967295",
        })
    );
    assert_eq!(std::fs::read_to_string(&config).unwrap(), before);
}

/// The `-o json` payload a refusal leaves on stdout, run against `config` as
/// it stands.
fn json_refusal_against(config: &std::path::Path, args: &[&str]) -> serde_json::Value {
    let out = cfgd_bin()
        .unwrap()
        .args(args)
        .arg("--config")
        .arg(config)
        .args(["-o", "json"])
        .output()
        .unwrap();
    assert_ne!(out.status.code(), Some(0), "{args:?} must refuse");
    parse_single_json(&String::from_utf8_lossy(&out.stdout))
}

/// A secret verb whose backend cannot run names the file it was asked about
/// and why the backend cannot run.
#[test]
fn a_secret_verb_whose_backend_is_not_installed_is_backend_unavailable_in_json() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config_with_spec(dir.path(), "spec:\n  secrets:\n    backend: sops\n");
    let target = dir.path().join("present.yaml");
    std::fs::write(&target, "k: v\n").unwrap();
    // A PATH holding no executables, handed to the child alone, so sops is
    // missing whatever the host has installed.
    let no_tools = tempfile::tempdir().unwrap();

    let out = cfgd_bin()
        .unwrap()
        .env("PATH", no_tools.path())
        .args(["secret", "encrypt"])
        .arg(&target)
        .arg("--config")
        .arg(&config)
        .args(["-o", "json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let path = cfgd_core::to_posix_string(&target);
    assert_eq!(
        parse_single_json(&String::from_utf8_lossy(&out.stdout)),
        serde_json::json!({
            "error": "backend_unavailable",
            "name": &path,
            "path": &path,
            "detail": "sops: not installed",
        })
    );
}

/// A config that cannot be parsed reaches `-o json` as the `config` domain,
/// ahead of any question about the file or the backend.
#[test]
fn a_secret_verb_over_an_unparseable_config_is_the_config_domain_in_json() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config_with_spec(dir.path(), "spec: [\n");
    let target = dir.path().join("present.yaml");
    std::fs::write(&target, "k: v\n").unwrap();

    let v = json_refusal_against(&config, &["secret", "encrypt", target.to_str().unwrap()]);
    assert_eq!(v["error"], "config", "{v}");
}

/// `cfgd` with no home directory to resolve, so a `~` in the config path
/// stays a literal `~`.
fn run_homeless(args: &[&str]) -> (String, String, Option<i32>) {
    let out = cfgd_bin()
        .unwrap()
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .env_remove("XDG_CONFIG_HOME")
        .args(args)
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code(),
    )
}

fn home_unresolved() -> String {
    format!(
        "cannot resolve home directory ({} unset) to locate config at",
        cfgd_core::HOME_ENV_VARS
    )
}

/// A `--config` under `~` with no home set is refused as an unset home,
/// naming the path as written, under table and json output alike.
#[test]
fn a_tilde_config_with_no_home_reports_the_unset_home() {
    let (_, stderr, code) = run_homeless(&["status", "--config", "~/cfgd.yaml"]);
    assert_eq!(
        code,
        Some(3),
        "an unresolvable home exits NoConfig(3): {stderr}"
    );
    assert!(
        stderr.contains(&format!("{} ~/cfgd.yaml", home_unresolved())),
        "stderr: {stderr:?}"
    );

    let (stdout, _, code) = run_homeless(&["status", "--config", "~/cfgd.yaml", "-o", "json"]);
    assert_eq!(
        code,
        Some(3),
        "an unresolvable home exits NoConfig(3): {stdout}"
    );
    let v = parse_single_json(&stdout);
    assert_eq!(v["error"], "config", "payload: {v}");
    assert!(
        v["message"]
            .as_str()
            .is_some_and(|m| m.contains(&format!("{} ~/cfgd.yaml", home_unresolved()))),
        "payload: {v}"
    );
}

/// A `~` no shell expanded names the home directory in a subcommand's path
/// arguments too: the run is the one the expanded path gives, and with no home
/// it is refused naming what the path is for.
#[test]
fn a_quoted_tilde_in_a_subcommand_path_names_the_home_directory() {
    const MODULE: &str =
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tools\nspec: {}\n";
    // The arguments, `@` where `~` goes; what the refusal calls the path.
    let rows: &[(&[&str], &str)] = &[
        (
            &["apply", "--dry-run", "--plan", "@/plan.json"],
            "plan file",
        ),
        (&["secret", "encrypt", "@/secret.yaml"], "secret file"),
        (&["secret", "decrypt", "@/secret.yaml"], "secret file"),
        (&["secret", "edit", "@/secret.yaml"], "secret file"),
        (&["module", "validate", "@/tools/module.yaml"], "document"),
        (&["module", "build", "@/tools"], "module directory"),
        (
            &["module", "push", "@/tools", "--artifact", "127.0.0.1:1/x:1"],
            "module directory",
        ),
        (
            &["module", "keys", "list", "--dir", "@/keys"],
            "key directory",
        ),
        (
            &["generate", "--scan-only", "--shell", "bash", "--home", "@/"],
            "home directory to scan",
        ),
        (
            &["config", "show", "-o", "template-file=@/show.tera"],
            "template file",
        ),
    ];
    for (args, role) in rows {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("cfg");
        std::fs::create_dir_all(&config).unwrap();
        create_valid_config(&config);
        let run = |expand: bool, homeless: bool| {
            for (file, body) in [
                ("tools/module.yaml", MODULE),
                ("keys/cosign.key", "key"),
                ("secret.yaml", "a: 1\n"),
                ("plan.json", "{}"),
                ("show.tera", "shown by the template"),
                (".bashrc", "alias ll='ls -l'\n"),
            ] {
                let path = home.path().join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, body).unwrap();
            }
            let mut cmd = cfgd_bin().unwrap();
            for var in ["HOME", "USERPROFILE"] {
                match homeless {
                    true => cmd.env_remove(var),
                    false => cmd.env(var, home.path()),
                };
            }
            // No tool on it, so nothing here signs, builds or opens an editor.
            let out = cmd
                .env("PATH", home.path())
                .env_remove("XDG_CONFIG_HOME")
                .current_dir(&config)
                .arg("--config")
                .arg(config.join("cfgd.yaml"))
                .arg("--state-dir")
                .arg(home.path().join("state"))
                .arg("--cache-dir")
                .arg(home.path().join("cache"))
                .args(args.iter().map(|arg| match arg.split_once('@') {
                    Some((before, below)) if expand => {
                        let _home = cfgd_core::with_test_home_guard(home.path());
                        let path = std::path::PathBuf::from(format!("~{below}"));
                        let path = cfgd_core::expand_tilde(&path, role).unwrap();
                        format!("{before}{}", path.display())
                    }
                    _ => arg.replace('@', "~"),
                }))
                .output()
                .unwrap();
            (
                out.status.code(),
                String::from_utf8_lossy(&out.stdout).into_owned(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
            )
        };
        let expanded = run(true, false);
        assert_eq!(run(false, false), expanded, "{args:?}");

        let (code, _, stderr) = run(false, true);
        assert_eq!(code, Some(3), "{args:?}: {stderr}");
        assert!(
            stderr.contains("no home directory found") && stderr.contains(role),
            "{args:?}: {stderr}"
        );
    }
}

/// The kubectl plugin has an entry point of its own, and refuses the template
/// file with the same error and exit code.
#[cfg(unix)]
#[test]
fn a_template_file_under_a_missing_home_is_a_config_error_in_the_plugin_too() {
    use std::os::unix::process::CommandExt;
    let out = cfgd_bin()
        .unwrap()
        .arg0("kubectl-cfgd")
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .args(["-o", "template-file=~/show.tera", "version"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(3), "{stderr}");
    assert!(
        stderr.contains("no home directory found") && stderr.contains("template file"),
        "{stderr}"
    );
}

/// The verbs that check for the config file before reading it (one caller
/// of each family besides the `config` verbs) report a `~` path with no home
/// set the way `status` does: the unset home, under table
/// and json output alike.
#[test]
fn every_config_verb_reports_a_tilde_config_with_no_home_as_the_unset_home() {
    let verbs: [&[&str]; 8] = [
        &["config", "show"],
        &["config", "get", "profile"],
        &["config", "set", "profile", "work"],
        &["config", "unset", "theme.name"],
        &["config", "edit"],
        &["config", "migrate"],
        &["profile", "switch", "work"],
        &["module", "registry", "remove", "community"],
    ];
    for verb in verbs {
        let mut args = verb.to_vec();
        args.extend(["--config", "~/cfgd.yaml"]);
        let (_, stderr, code) = run_homeless(&args);
        assert_eq!(code, Some(3), "{verb:?}: exits NoConfig(3): {stderr}");
        assert!(
            stderr.contains(&format!("{} ~/cfgd.yaml", home_unresolved())),
            "{verb:?}: {stderr:?}"
        );

        args.extend(["-o", "json"]);
        let (stdout, _, code) = run_homeless(&args);
        assert_eq!(code, Some(3), "{verb:?}: exits NoConfig(3): {stdout}");
        let v = parse_single_json(&stdout);
        assert_eq!(v["error"], "config", "{verb:?}: {v}");
        assert!(
            v["message"]
                .as_str()
                .is_some_and(|m| m.contains(&format!("{} ~/cfgd.yaml", home_unresolved()))),
            "{verb:?}: {v}"
        );
    }
}

/// `doctor` reports a `~` config path with no home set as the unset home on
/// its config-file row, and never as a path that does not exist.
#[test]
fn doctor_reports_a_tilde_config_with_no_home_as_the_unset_home() {
    let (_, stderr, _) = run_homeless(&["doctor", "--config", "~/cfgd.yaml"]);
    let row = stderr
        .lines()
        .find(|line| line.contains("Config file"))
        .unwrap_or_else(|| panic!("no config-file row: {stderr}"));
    assert!(
        row.contains(&format!("{} ~/cfgd.yaml", home_unresolved())),
        "{row:?}"
    );

    let (stdout, _, _) = run_homeless(&["doctor", "--config", "~/cfgd.yaml", "-o", "json"]);
    let v = parse_single_json(&stdout);
    assert_eq!(v["config"]["valid"], false, "{v}");
    assert!(
        v["config"]["error"]
            .as_str()
            .is_some_and(|e| e.contains(&format!("{} ~/cfgd.yaml", home_unresolved()))),
        "{v}"
    );
}

/// `doctor` with no home set and no `--config` fails its config check on the
/// unset home and exits 1: every verb reading the config fails there, so a
/// passing verdict would let `cfgd doctor && cfgd apply` reach a broken apply.
/// An `XDG_CONFIG_HOME` or systemd's `CONFIGURATION_DIRECTORY` places the
/// default path without a home, so there the missing config is the
/// fresh-machine warning and the verdict passes. Those two arms pass only
/// because `cfgd_bin()` points `CFGD_STATE_DIR` and `CFGD_CACHE_DIR` at the
/// test's own directory: the verdict also needs the state store and the cache,
/// which with no home resolve nowhere else
/// (`doctor_and_apply_both_refuse_a_state_store_with_no_home`). Every OS takes
/// its default config root from the same home, Windows included.
#[test]
fn doctor_with_no_home_fails_the_default_config_check_on_the_unset_home() {
    let config_row = |stderr: &str| {
        stderr
            .lines()
            .find(|line| line.contains("Config file"))
            .unwrap_or_else(|| panic!("no config-file row: {stderr}"))
            .to_string()
    };
    let (_, stderr, code) = run_homeless(&["doctor"]);
    let row = config_row(&stderr);
    assert!(row.contains(&home_unresolved()), "{row:?}");
    assert_eq!(code, Some(1), "{stderr}");

    let xdg = tempfile::tempdir().unwrap();
    let out = cfgd_bin()
        .unwrap()
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .env("XDG_CONFIG_HOME", xdg.path())
        .arg("doctor")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    let row = config_row(&stderr);
    assert!(row.contains("not found; run `cfgd init`"), "{row:?}");
    assert!(!row.contains(&home_unresolved()), "{row:?}");
    assert_eq!(out.status.code(), Some(0), "{stderr}");

    let systemd = tempfile::tempdir().unwrap();
    let out = cfgd_bin()
        .unwrap()
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .env_remove("XDG_CONFIG_HOME")
        .env("CONFIGURATION_DIRECTORY", systemd.path())
        .arg("doctor")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    let row = config_row(&stderr);
    assert!(row.contains("not found; run `cfgd init`"), "{row:?}");
    assert!(!row.contains(&home_unresolved()), "{row:?}");
    assert_eq!(out.status.code(), Some(0), "{stderr}");
}

/// A machine with no home, no `CFGD_STATE_DIR` and no `XDG_STATE_HOME`
/// has nowhere to keep its state store, so `apply` refuses before it does
/// anything. `doctor` opens the same store, so it fails its verdict there too,
/// on a Fail row naming why and on `stateStore` in its `-o json` payload: a
/// passing doctor would let `cfgd doctor && cfgd apply` reach that refusal.
/// The config itself resolves through `XDG_CONFIG_HOME`, so the store is the
/// only thing wrong.
#[test]
fn doctor_and_apply_both_refuse_a_state_store_with_no_home() {
    let xdg = tempfile::tempdir().unwrap();
    create_valid_config(&xdg.path().join("cfgd"));
    let homeless = |args: &[&str]| {
        cfgd_bin()
            .unwrap()
            .env_remove("HOME")
            .env_remove("USERPROFILE")
            .env_remove(cfgd_core::CFGD_STATE_DIR_ENV)
            .env_remove("XDG_STATE_HOME")
            .env("XDG_CONFIG_HOME", xdg.path())
            .args(args)
            .output()
            .unwrap()
    };

    let out = homeless(&["doctor"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let row = stderr
        .lines()
        .find(|line| line.contains("State store"))
        .unwrap_or_else(|| panic!("no state-store row: {stderr}"));
    assert!(
        row.contains("✗ State store: unavailable") && row.contains("no home directory found"),
        "{row:?}"
    );
    assert_eq!(out.status.code(), Some(1), "{stderr}");

    let out = homeless(&["doctor", "-o", "json"]);
    let v = parse_single_json(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(v["stateStore"]["accessible"], false, "{v}");
    assert!(
        v["stateStore"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("no home directory found")),
        "{v}"
    );
    assert_eq!(out.status.code(), Some(1), "{v}");

    let out = homeless(&["apply", "--yes"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("no home directory found"), "{stderr}");
    assert_eq!(out.status.code(), Some(3), "{stderr}");
}

/// With no home, an absolute `XDG_STATE_HOME` places the state store and an
/// absolute `XDG_CACHE_HOME` the cache, the way an absolute `XDG_CONFIG_HOME`
/// places the config, so `doctor` passes without creating the store, `apply`
/// runs and creates it at `$XDG_STATE_HOME/cfgd/state.db`, and a second
/// `doctor` opens that store. `CFGD_CACHE_DIR` is removed because it outranks
/// `XDG_CACHE_HOME` and `cfgd_bin()` sets it.
#[test]
fn doctor_and_apply_both_place_the_state_store_under_xdg_state_home_with_no_home() {
    let xdg = tempfile::tempdir().unwrap();
    let config_home = xdg.path().join("config");
    let state_home = xdg.path().join("state");
    let cache_home = xdg.path().join("cache");
    create_valid_config(&config_home.join("cfgd"));
    let homeless = |args: &[&str]| {
        cfgd_bin()
            .unwrap()
            .env_remove("HOME")
            .env_remove("USERPROFILE")
            .env_remove(cfgd_core::CFGD_STATE_DIR_ENV)
            .env_remove(cfgd_core::CFGD_CACHE_DIR_ENV)
            .env("XDG_CONFIG_HOME", &config_home)
            .env("XDG_STATE_HOME", &state_home)
            .env("XDG_CACHE_HOME", &cache_home)
            .args(args)
            .output()
            .unwrap()
    };

    let db = state_home.join("cfgd").join("state.db");
    let out = homeless(&["doctor"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("✓ State store: not created yet"),
        "{stderr}"
    );
    assert!(stderr.contains("✓ Cache directory: accessible"), "{stderr}");
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(!db.exists(), "doctor created {}", db.display());

    let out = homeless(&["apply", "--yes"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(db.is_file(), "no state store at {}: {stderr}", db.display());

    let out = homeless(&["doctor"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("✓ State store: accessible"), "{stderr}");
    assert_eq!(out.status.code(), Some(0), "{stderr}");
}

/// With no home and no `XDG_CONFIG_HOME` there is no default config directory,
/// so a `--config` naming an absolute file is not the machine's own config and
/// nothing about it needs the home. `apply` and `plan` of an empty profile both
/// run, and `doctor` gives the same verdict, with the state store and cache
/// placed by `XDG_STATE_HOME` and `XDG_CACHE_HOME`.
#[test]
fn an_explicit_config_with_no_home_and_no_default_config_dir_runs() {
    let xdg = tempfile::tempdir().unwrap();
    let config_dir = xdg.path().join("elsewhere");
    create_valid_config(&config_dir);
    let config = config_dir.join("cfgd.yaml");
    let homeless = |args: &[&str]| {
        cfgd_bin()
            .unwrap()
            .env_remove("HOME")
            .env_remove("USERPROFILE")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove(cfgd_core::CFGD_STATE_DIR_ENV)
            .env_remove(cfgd_core::CFGD_CACHE_DIR_ENV)
            .env("XDG_STATE_HOME", xdg.path().join("state"))
            .env("XDG_CACHE_HOME", xdg.path().join("cache"))
            .arg("--config")
            .arg(&config)
            .args(args)
            .output()
            .unwrap()
    };
    for verb in [&["doctor"][..], &["plan"][..], &["apply", "--yes"][..]] {
        let out = homeless(verb);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{verb:?}: {stderr}");
    }
}

/// With no home, an absolute `XDG_STATE_HOME` and no `XDG_CACHE_HOME`, the
/// state store has a place and the module cache has none. `doctor` fails its
/// verdict on the Cache row without creating the store, and `apply` and `plan`
/// refuse before opening it, so no run leaves a `state.db` behind for a later
/// one to find.
#[test]
fn doctor_apply_and_plan_refuse_a_cache_with_no_home_before_creating_state() {
    let xdg = tempfile::tempdir().unwrap();
    let config_home = xdg.path().join("config");
    let state_home = xdg.path().join("state");
    create_valid_config(&config_home.join("cfgd"));
    let homeless = |args: &[&str]| {
        cfgd_bin()
            .unwrap()
            .env_remove("HOME")
            .env_remove("USERPROFILE")
            .env_remove(cfgd_core::CFGD_STATE_DIR_ENV)
            .env_remove(cfgd_core::CFGD_CACHE_DIR_ENV)
            .env_remove("XDG_CACHE_HOME")
            .env("XDG_CONFIG_HOME", &config_home)
            .env("XDG_STATE_HOME", &state_home)
            .args(args)
            .output()
            .unwrap()
    };
    let refusal = "cannot locate the per-user cache directory: no home directory found";

    let db = state_home.join("cfgd").join("state.db");
    let out = homeless(&["doctor"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let row = stderr
        .lines()
        .find(|line| line.contains("Cache directory"))
        .unwrap_or_else(|| panic!("no cache row: {stderr}"));
    assert!(row.contains("✗ Cache directory: unavailable"), "{row:?}");
    assert!(stderr.contains(refusal), "{stderr}");
    assert_eq!(out.status.code(), Some(1), "{stderr}");

    let out = homeless(&["doctor", "-o", "json"]);
    let v = parse_single_json(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(v["cacheDir"]["accessible"], false, "{v}");
    assert!(
        v["cacheDir"]["message"]
            .as_str()
            .is_some_and(|m| m.contains(refusal)),
        "{v}"
    );
    assert_eq!(out.status.code(), Some(1), "{v}");
    assert!(
        !db.exists(),
        "doctor left a state store at {}",
        db.display()
    );

    for verb in [&["apply", "--yes"][..], &["plan"][..]] {
        let out = homeless(verb);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_ne!(out.status.code(), Some(0), "{verb:?}: {stderr}");
        assert!(stderr.contains(refusal), "{verb:?}: {stderr}");
        assert!(
            !db.exists(),
            "{verb:?}: the refusal left a state store at {}",
            db.display()
        );
    }
}

/// `doctor` is a diagnostic: on a machine no `apply` has run on, the state
/// store row passes as not created yet (the first `apply` creates it), and the
/// run leaves no `state.db` behind, under table and json output alike.
#[test]
fn doctor_on_a_fresh_home_reports_the_store_not_created_and_creates_none() {
    let root = tempfile::tempdir().unwrap();
    let state_dir = root.path().join("state");
    let doctor = |args: &[&str]| {
        cfgd_bin()
            .unwrap()
            .env(cfgd_core::CFGD_STATE_DIR_ENV, &state_dir)
            .args(args)
            .output()
            .unwrap()
    };
    let db = state_dir.join("state.db");

    let out = doctor(&["doctor"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let row = stderr
        .lines()
        .find(|line| line.contains("State store"))
        .unwrap_or_else(|| panic!("no state store row: {stderr}"));
    assert!(row.contains("✓ State store: not created yet"), "{row:?}");
    assert!(row.contains("`cfgd apply` creates it"), "{row:?}");
    assert!(!db.exists(), "doctor created {}: {stderr}", db.display());

    let out = doctor(&["doctor", "-o", "json"]);
    let v = parse_single_json(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(v["stateStore"]["accessible"], true, "{v}");
    assert_eq!(v["stateStore"]["created"], false, "{v}");
    assert!(!db.exists(), "doctor -o json created {}", db.display());
}

/// Every file under the directory `cfgd_bin()` roots the command's home, XDG
/// and `CFGD_*` directories in, relative to it.
fn files_under_isolated_root(
    cmd: &std::process::Command,
) -> std::collections::BTreeSet<std::path::PathBuf> {
    let root = home_of(cmd).parent().unwrap().to_path_buf();
    let mut found = std::collections::BTreeSet::new();
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("cannot list {}: {e}", dir.display()));
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                found.insert(path.strip_prefix(&root).unwrap().to_path_buf());
            }
        }
    }
    found
}

/// `doctor` on a home no `cfgd` has run under writes no file anywhere under the
/// home, XDG or `CFGD_*` directories the run resolves: no state store, no
/// update check timestamp and no cache entry. The update check is left on,
/// with every opt-out variable the host may export removed, and pointed at a
/// port nothing listens on, since a failed check records its timestamp too.
#[test]
fn doctor_on_a_fresh_home_writes_no_file_anywhere() {
    let probe = cfgd_bin().unwrap();
    create_valid_config(&home_of(&probe).join(".config").join("cfgd"));
    let root = home_of(&probe).parent().unwrap().to_path_buf();
    let cases = [&["doctor"][..], &["doctor", "-o", "json"][..]];
    // Each case gets a state directory of its own, since every spawn in one
    // test shares the isolated one. They sit under the walked root, so a
    // store either case creates still shows.
    for case in 0..cases.len() {
        std::fs::create_dir_all(root.join(format!("state-{case}"))).unwrap();
    }
    let before = files_under_isolated_root(&probe);

    for (case, args) in cases.into_iter().enumerate() {
        let mut cmd = cfgd_bin().unwrap();
        cmd.env(
            cfgd_core::CFGD_STATE_DIR_ENV,
            root.join(format!("state-{case}")),
        );
        for var in cfgd_core::upgrade::OPTOUT_VARS {
            cmd.env_remove(var);
        }
        cmd.env(cfgd_core::CFGD_GITHUB_API_BASE_ENV, "http://127.0.0.1:1");
        let out = cmd.args(args).output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        let after = files_under_isolated_root(&cmd);
        let written: Vec<_> = after.difference(&before).collect();
        assert!(written.is_empty(), "{args:?} wrote {written:?}: {stderr}");
    }
}

/// A store whose `-wal` and `-shm` sidecars are gone (a clean close removes
/// both) is opened by `doctor` without bringing either back.
#[test]
fn doctor_opens_a_closed_wal_store_without_recreating_its_sidecars() {
    let mut apply = cfgd_bin().unwrap();
    create_valid_config(&home_of(&apply).join(".config").join("cfgd"));
    let out = apply.args(["apply", "--yes"]).output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let state_dir = env_path(&apply, cfgd_core::CFGD_STATE_DIR_ENV);
    let db = state_dir.join("state.db");
    assert!(db.is_file(), "apply created no store at {}", db.display());
    let sidecars = [
        state_dir.join("state.db-wal"),
        state_dir.join("state.db-shm"),
    ];
    for sidecar in &sidecars {
        let _ = std::fs::remove_file(sidecar);
    }

    let out = cfgd_bin().unwrap().arg("doctor").output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("✓ State store: accessible"), "{stderr}");
    for sidecar in &sidecars {
        assert!(
            !sidecar.exists(),
            "doctor recreated {}: {stderr}",
            sidecar.display()
        );
    }
}

/// The state directory's three store files and its mtime, which moves with
/// any file created or removed in it.
type StoreSnapshot = ([Option<Vec<u8>>; 3], std::time::SystemTime);

fn store_snapshot(state_dir: &std::path::Path) -> StoreSnapshot {
    (
        ["state.db", "state.db-wal", "state.db-shm"].map(|f| read_store_file(&state_dir.join(f))),
        std::fs::metadata(state_dir).unwrap().modified().unwrap(),
    )
}

/// The bytes of the store file at `path`, or `None` when there is none.
///
/// On Unix a child process reads it. Closing a descriptor drops every POSIX
/// lock its process holds on the file, so a read here would drop the lock a
/// store held open by this process keeps on its `-shm`, and the next
/// connection, finding no other holder, would rebuild that file.
fn read_store_file(path: &std::path::Path) -> Option<Vec<u8>> {
    if !path.exists() {
        return None;
    }
    #[cfg(unix)]
    {
        let _path = cfgd_core::test_helpers::path_env_read_guard();
        let out = std::process::Command::new("cat")
            .arg(path)
            .output()
            .unwrap();
        assert!(out.status.success(), "cat {}", path.display());
        Some(out.stdout)
    }
    #[cfg(not(unix))]
    {
        Some(std::fs::read(path).unwrap())
    }
}

/// `doctor` against a config behind the schema reports the fields it lacks
/// and writes nothing, under every policy a run can bring: `--yes`,
/// `CFGD_YES`, `--migration-policy update`, and a prompt with no terminal to
/// ask on. The config keeps its bytes; no store is created; an existing store
/// an older cfgd left keeps its bytes, its sidecars and its schema version,
/// open or closed.
#[test]
fn doctor_against_a_behind_config_writes_neither_the_config_nor_the_store() {
    let runs: [(&str, &[&str], bool); 4] = [
        ("--yes", &["--yes", "doctor"], false),
        (cfgd_core::CFGD_YES_ENV, &["doctor"], true),
        ("update", &["--migration-policy", "update", "doctor"], false),
        ("prompt", &["doctor"], false),
    ];
    for store in ["none", "closed", "open"] {
        for (name, args, yes_env) in runs {
            let case = format!("{name} over store {store}");
            let mut cmd = cfgd_bin().unwrap();
            let config_dir = home_of(&cmd).join(".config").join("cfgd");
            create_valid_config(&config_dir);
            let config = config_dir.join("cfgd.yaml");
            let document = std::fs::read(&config).unwrap();
            // Each case gets a state directory of its own, since every spawn
            // in one test shares the isolated one.
            let state = tempfile::tempdir().unwrap();
            let db = state.path().join("state.db");
            let held = (store != "none").then(|| schema_27_store(&db));
            let held = held.filter(|_| store == "open");
            let before = store_snapshot(state.path());

            cmd.env(cfgd_core::CFGD_STATE_DIR_ENV, state.path())
                .arg("--config")
                .arg(&config)
                .args(args);
            if yes_env {
                cmd.env(cfgd_core::CFGD_YES_ENV, "1");
            }
            let out = cmd.output().unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains("This config does not declare 2 fields this build reads"),
                "{case}: {stderr}"
            );
            assert_eq!(
                std::fs::read(&config).unwrap(),
                document,
                "{case}: {stderr}"
            );
            let after = store_snapshot(state.path());
            // The files alone: doctor probes the directory for write access,
            // which moves its mtime and leaves nothing behind.
            assert!(
                before.0 == after.0,
                "{case}: doctor changed the store: {stderr}"
            );
            drop(held);
            if store != "none" {
                assert_eq!(schema_version_of(&db), 27, "{case}");
            }
        }
    }
}

/// A store copied with its `-wal` file and without its `-shm` file cannot be
/// read without creating the `-shm`. With no home, `apply` refuses naming the
/// store, `doctor` reports it unavailable, and neither creates the file.
#[test]
fn a_wal_store_missing_its_shm_is_refused_with_no_home_and_left_without_one() {
    for args in [&["apply", "--yes"][..], &["doctor"]] {
        let live = tempfile::tempdir().unwrap();
        let writer = cfgd_core::state::StateStore::open(&live.path().join("state.db")).unwrap();
        writer
            .record_bootstrapped_path_dirs("brew", &["/opt/brew/bin".to_string()])
            .unwrap();
        // Each case gets a state directory of its own, since every spawn in
        // one test shares the isolated one.
        let state = tempfile::tempdir().unwrap();
        for name in ["state.db", "state.db-wal"] {
            // Read and written, since a copy of a file another handle holds
            // open for writing is a sharing violation on Windows.
            let bytes = std::fs::read(live.path().join(name)).unwrap();
            std::fs::write(state.path().join(name), bytes).unwrap();
        }
        drop(writer);
        let before = store_snapshot(state.path());

        let mut cmd = cfgd_bin().unwrap();
        let config_dir = home_of(&cmd).join(".config").join("cfgd");
        create_valid_config(&config_dir);
        let out = cmd
            .env_remove("HOME")
            .env_remove("USERPROFILE")
            .env(cfgd_core::CFGD_STATE_DIR_ENV, state.path())
            .arg("--config")
            .arg(config_dir.join("cfgd.yaml"))
            .args(args)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_ne!(out.status.code(), Some(0), "{args:?}: {stderr}");
        if args[0] == "apply" {
            assert!(
                stderr.contains("state.db without writing to it"),
                "{args:?}: {stderr}"
            );
        } else {
            assert!(
                stderr.contains("State store: unavailable"),
                "{args:?}: {stderr}"
            );
        }
        let after = store_snapshot(state.path());
        assert!(before.0 == after.0, "{args:?}: the run changed the store");
        // `doctor` probes the directory for write access, which moves its
        // mtime and leaves nothing behind, so only `apply` is held to it.
        if args[0] == "apply" {
            assert_eq!(
                before.1, after.1,
                "{args:?}: the run created a file: {stderr}"
            );
        }
    }
}

/// Run `cmd` on a pseudo-terminal, which is its controlling terminal and its
/// stdin, stdout and stderr, typing `answer` once `prompt` appears in what
/// it writes. Returns the exit code and everything it wrote.
#[cfg(unix)]
fn run_on_a_terminal(
    mut cmd: std::process::Command,
    prompt: &str,
    answer: &[u8],
) -> (Option<i32>, String) {
    use std::io::{Read, Write};
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::sync::{Arc, Mutex};

    let (mut master, mut slave) = (0, 0);
    // SAFETY: openpty writes two new descriptors into the integers it is
    // handed; the null pointers ask for no name and the default settings.
    let opened = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            // `*mut` coerces to the `*const` Linux declares and is what macOS
            // declares, so one spelling compiles on both.
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(opened, 0, "openpty: {}", std::io::Error::last_os_error());
    // A child another test spawns meanwhile would otherwise inherit the
    // terminal end and hold it open, and the reader below would wait for that
    // child too.
    for fd in [master, slave] {
        // SAFETY: fcntl on a descriptor this function owns.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    // SAFETY: both descriptors were just opened and nothing else owns them.
    let (mut master, slave) = unsafe {
        (
            std::fs::File::from_raw_fd(master),
            OwnedFd::from_raw_fd(slave),
        )
    };
    cmd.stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(slave);
    // SAFETY: setsid and ioctl are async-signal-safe, and the closure touches
    // nothing but the child's own session and descriptor 0.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().unwrap();
    // The parent's copies of the terminal end close here, so the reader sees
    // the end of output once the child exits.
    drop(cmd);

    let written = Arc::new(Mutex::new(Vec::new()));
    let reader = {
        let written = Arc::clone(&written);
        let mut master = master.try_clone().unwrap();
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            while let Ok(n @ 1..) = master.read(&mut chunk) {
                written.lock().unwrap().extend_from_slice(&chunk[..n]);
            }
        })
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let text = String::from_utf8_lossy(&written.lock().unwrap()).into_owned();
        if text.contains(prompt) {
            // The prompt is drawn as it starts reading keys; the pause lets
            // it finish that before the answer arrives.
            std::thread::sleep(std::time::Duration::from_millis(200));
            master.write_all(answer).unwrap();
            break;
        }
        if std::time::Instant::now() > deadline || child.try_wait().unwrap().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let status = child.wait().unwrap();
    reader.join().unwrap();
    let text = String::from_utf8_lossy(&written.lock().unwrap()).into_owned();
    (status.code(), text)
}

/// With no home, a run whose desired state writes under `~/` refuses. Asked
/// the migration prompt on a terminal first and answered no, it still
/// records nothing: no store is created, and an existing one keeps its
/// bytes, its sidecars and its schema version, because a run refused for
/// want of the home drops the answer it was given.
#[cfg(unix)]
#[test]
fn a_homeless_run_answering_the_migration_prompt_and_refused_records_nothing() {
    for store in ["none", "older closed", "current open"] {
        let mut cmd = cfgd_bin().unwrap();
        let config_dir = home_of(&cmd).join(".config").join("cfgd");
        create_valid_config(&config_dir);
        std::fs::write(
            config_dir.join("profiles/base.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec:\n  env:\n    - name: EDITOR\n      value: vim\n",
        )
        .unwrap();
        let config = config_dir.join("cfgd.yaml");
        let document = std::fs::read(&config).unwrap();
        // Each case gets a state directory of its own, since every spawn in
        // one test shares the isolated one.
        let state = tempfile::tempdir().unwrap();
        let db = state.path().join("state.db");
        let held = match store {
            "older closed" => {
                drop(schema_27_store(&db));
                None
            }
            "current open" => Some(cfgd_core::state::StateStore::open(&db).unwrap()),
            _ => None,
        };
        let version = (store != "none").then(|| schema_version_of(&db));
        let before = store_snapshot(state.path());

        cmd.env_remove("HOME")
            .env_remove("USERPROFILE")
            .env(cfgd_core::CFGD_STATE_DIR_ENV, state.path())
            .arg("--config")
            .arg(&config)
            .arg("apply");
        let (code, text) = run_on_a_terminal(cmd, MIGRATION_PROMPT, b"n\r");
        assert!(text.contains(MIGRATION_PROMPT), "{store}: {text}");
        assert_eq!(code, Some(3), "{store}: {text}");
        assert!(
            text.contains("cannot write the managed env file"),
            "{store}: {text}"
        );
        assert_eq!(std::fs::read(&config).unwrap(), document, "{store}: {text}");
        let after = store_snapshot(state.path());
        assert!(
            before.0 == after.0,
            "{store}: the refused run changed the store"
        );
        assert_eq!(before.1, after.1, "{store}: the refused run created a file");
        drop(held);
        if store == "none" {
            assert!(!db.exists(), "{store}: the refused run left a store");
        } else {
            assert_eq!(Some(schema_version_of(&db)), version, "{store}");
        }
    }
}

/// The question the migration gate asks of a config behind by the two fields
/// [`create_valid_config`] leaves out.
#[cfg(unix)]
const MIGRATION_PROMPT: &str = "Add 2 fields this build reads";

/// Run `args` with no home against `config` and the state root `state` on a
/// terminal, answering no if the migration prompt is asked.
#[cfg(unix)]
fn run_homeless_on_a_terminal(
    config: &std::path::Path,
    state: &std::path::Path,
    args: &[&str],
) -> (Option<i32>, String) {
    let mut cmd = cfgd_bin().unwrap();
    cmd.env_remove("HOME")
        .env_remove("USERPROFILE")
        .env(cfgd_core::CFGD_STATE_DIR_ENV, state)
        .arg("--config")
        .arg(config)
        .args(args);
    run_on_a_terminal(cmd, MIGRATION_PROMPT, b"n\r")
}

/// With no home, a verb that succeeds without the run's own store handle
/// (`log` opens the store itself) records the answer it was given: the next
/// run is not asked again.
#[cfg(unix)]
#[test]
fn a_homeless_run_that_succeeds_records_its_migration_answer() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let config = dir.path().join("cfgd.yaml");
    let state = tempfile::tempdir().unwrap();

    let (code, text) = run_homeless_on_a_terminal(&config, state.path(), &["log"]);
    assert!(text.contains(MIGRATION_PROMPT), "{text}");
    assert_eq!(code, Some(0), "{text}");

    let (code, text) = run_homeless_on_a_terminal(&config, state.path(), &["log"]);
    assert_eq!(code, Some(0), "{text}");
    assert!(
        !text.contains(MIGRATION_PROMPT),
        "the recorded answer was not read: {text}"
    );
}

/// With no home, a verb refused for want of it records nothing: no store is
/// created, and the next run is asked again. `status`, `diff` and `verify`
/// all need the home for their env check, whatever the profile declares.
#[cfg(unix)]
#[test]
fn a_homeless_run_refused_for_the_home_records_no_migration_answer() {
    for verb in ["status", "diff", "verify"] {
        let dir = tempfile::tempdir().unwrap();
        create_valid_config(dir.path());
        let config = dir.path().join("cfgd.yaml");
        let state = tempfile::tempdir().unwrap();

        let (code, text) = run_homeless_on_a_terminal(&config, state.path(), &[verb]);
        assert!(text.contains(MIGRATION_PROMPT), "{verb}: {text}");
        assert_eq!(code, Some(3), "{verb}: {text}");
        assert!(text.contains("no home directory found"), "{verb}: {text}");
        assert!(
            !state.path().join("state.db").exists(),
            "{verb}: the refused run left a store: {text}"
        );

        let (code, text) = run_homeless_on_a_terminal(&config, state.path(), &["log"]);
        assert_eq!(code, Some(0), "{verb}: {text}");
        assert!(
            text.contains(MIGRATION_PROMPT),
            "{verb}: the refused run's answer was recorded: {text}"
        );
    }
}

/// With no home, an `apply` that fails for a reason other than the home (a
/// profile that does not exist, refused before the store opens and with no
/// source conflict to record) still records the answer it was given.
#[cfg(unix)]
#[test]
fn a_homeless_apply_failing_for_another_reason_records_its_migration_answer() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    std::fs::remove_file(dir.path().join("profiles/base.yaml")).unwrap();
    let config = dir.path().join("cfgd.yaml");
    let state = tempfile::tempdir().unwrap();

    let (code, text) = run_homeless_on_a_terminal(&config, state.path(), &["apply"]);
    assert!(text.contains(MIGRATION_PROMPT), "{text}");
    assert_eq!(code, Some(6), "exits NotFound(6): {text}");
    assert!(text.contains("profile not found: base"), "{text}");

    let (code, text) = run_homeless_on_a_terminal(&config, state.path(), &["log"]);
    assert_eq!(code, Some(0), "{text}");
    assert!(
        !text.contains(MIGRATION_PROMPT),
        "the recorded answer was not read: {text}"
    );
}

/// With no home, `cfgd init` over a directory already holding a config asks
/// the migration question of that config and records the answer: the next
/// run over it is not asked again.
#[cfg(unix)]
#[test]
fn a_homeless_init_over_an_existing_config_records_its_migration_answer() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let config = dir.path().join("cfgd.yaml");
    let state = tempfile::tempdir().unwrap();
    let target = dir.path().to_str().unwrap();

    let (code, text) = run_homeless_on_a_terminal(&config, state.path(), &["init", target]);
    assert!(text.contains("Already initialized"), "{text}");
    assert!(text.contains(MIGRATION_PROMPT), "{text}");
    assert_eq!(code, Some(0), "{text}");

    let (code, text) = run_homeless_on_a_terminal(&config, state.path(), &["log"]);
    assert_eq!(code, Some(0), "{text}");
    assert!(
        !text.contains(MIGRATION_PROMPT),
        "the recorded answer was not read: {text}"
    );
}

/// With no home, a verb that reports its own failure and exits nonzero (a
/// `pull` whose origin does not exist) still records the answer it was given:
/// the exit passes through the one recording before the process ends.
#[cfg(unix)]
#[test]
fn a_homeless_pull_that_fails_records_its_migration_answer() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    fixture_git(dir.path(), &["init", "-q"]);
    fixture_git(
        dir.path(),
        &["remote", "add", "origin", "/nonexistent/repo.git"],
    );
    let config = dir.path().join("cfgd.yaml");
    let state = tempfile::tempdir().unwrap();

    let (code, text) = run_homeless_on_a_terminal(&config, state.path(), &["pull"]);
    assert!(text.contains(MIGRATION_PROMPT), "{text}");
    assert_eq!(code, Some(1), "{text}");

    let (code, text) = run_homeless_on_a_terminal(&config, state.path(), &["log"]);
    assert_eq!(code, Some(0), "{text}");
    assert!(
        !text.contains(MIGRATION_PROMPT),
        "the recorded answer was not read: {text}"
    );
}

/// With no home, and the config, state store and cache all placed by `XDG_*`,
/// a desired state that writes under `~/` (an env var, a `~/` file target, a
/// module's env var or file) has nowhere to put it. `doctor` fails its Home
/// row and verdict, and `apply` refuses naming what needs the home before it
/// opens the state store, writing nothing under the working directory (where a
/// literal `~` would otherwise land), no `state.db` and no cache.
#[test]
fn doctor_and_apply_refuse_home_work_with_no_home_and_write_nothing_under_the_cwd() {
    let cases = [
        (
            "profile file",
            "spec:\n  files:\n    managed:\n      - source: files/gitconfig\n        target: ~/.gitconfig\n",
            "for the file target",
        ),
        (
            "profile env",
            "spec:\n  env:\n    - name: EDITOR\n      value: vim\n",
            "cannot write the managed env file",
        ),
        (
            "module env",
            "spec:\n  modules: [tools]\n",
            "cannot write the managed env file",
        ),
        (
            "module file",
            "spec:\n  modules: [dots]\n",
            "for the file target",
        ),
    ];
    for (case, profile_spec, refusal) in cases {
        let xdg = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let config_dir = xdg.path().join("config").join("cfgd");
        create_valid_config(&config_dir);
        std::fs::write(
            config_dir.join("profiles/base.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\n{profile_spec}"
            ),
        )
        .unwrap();
        std::fs::create_dir_all(config_dir.join("files")).unwrap();
        std::fs::write(config_dir.join("files/gitconfig"), "[user]\n").unwrap();
        std::fs::create_dir_all(config_dir.join("modules/tools")).unwrap();
        std::fs::write(
            config_dir.join("modules/tools/module.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tools\nspec:\n  env:\n    - name: EDITOR\n      value: vim\n",
        )
        .unwrap();
        std::fs::create_dir_all(config_dir.join("modules/dots")).unwrap();
        std::fs::write(config_dir.join("modules/dots/init.lua"), "-- init\n").unwrap();
        std::fs::write(
            config_dir.join("modules/dots/module.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: dots\nspec:\n  files:\n    - source: init.lua\n      target: ~/.config/nvim/init.lua\n",
        )
        .unwrap();
        let homeless = |args: &[&str]| {
            cfgd_bin()
                .unwrap()
                .current_dir(cwd.path())
                .env_remove("HOME")
                .env_remove("USERPROFILE")
                .env_remove(cfgd_core::CFGD_STATE_DIR_ENV)
                .env_remove(cfgd_core::CFGD_CACHE_DIR_ENV)
                .env("XDG_CONFIG_HOME", xdg.path().join("config"))
                .env("XDG_STATE_HOME", xdg.path().join("state"))
                .env("XDG_CACHE_HOME", xdg.path().join("cache"))
                .args(args)
                .output()
                .unwrap()
        };

        let out = homeless(&["apply", "--yes"]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let created: Vec<_> = std::fs::read_dir(cwd.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(
            created.is_empty(),
            "{case}: apply created {created:?} under the working directory: {stderr}"
        );
        assert_ne!(out.status.code(), Some(0), "{case}: {stderr}");
        assert!(stderr.contains(refusal), "{case}: {stderr}");
        let db = xdg.path().join("state").join("cfgd").join("state.db");
        assert!(
            !db.exists(),
            "{case}: the refusal left a state store at {}",
            db.display()
        );
        let cache = xdg.path().join("cache");
        assert!(
            !cache.exists(),
            "{case}: the refusal wrote under {}",
            cache.display()
        );

        let out = homeless(&["doctor"]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let row = stderr
            .lines()
            .find(|line| line.contains("Home directory"))
            .unwrap_or_else(|| panic!("{case}: no home row: {stderr}"));
        assert!(row.contains("✗ Home directory: unset"), "{case}: {row:?}");
        assert!(stderr.contains(refusal), "{case}: {stderr}");
        assert_eq!(out.status.code(), Some(1), "{case}: {stderr}");

        let out = homeless(&["doctor", "-o", "json"]);
        let v = parse_single_json(&String::from_utf8_lossy(&out.stdout));
        assert_eq!(v["home"]["resolved"], false, "{case}: {v}");
        assert!(
            v["home"]["refusal"]
                .as_str()
                .is_some_and(|m| m.contains(refusal)),
            "{case}: {v}"
        );
    }
}

/// A source's profile declaring an env var is home work the local config never
/// spells. With the source already in the cache, `doctor` composes it the way
/// `apply` does, so with no home its Home row and verdict fail naming the env
/// file, and `apply` refuses the same way.
#[test]
fn doctor_refuses_home_work_a_cached_source_delivers_with_no_home() {
    let (_workspace, config_dir, _state) = cfgd_test_fixtures::local_source_setup("", |_| {
        (
            "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: acme\n  version: \"1.0.0\"\nspec:\n  provides:\n    profiles:\n      - default\n".to_string(),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  env:\n    - name: ACME_EDITOR\n      value: vim\n".to_string(),
        )
    });
    let config = config_dir.path().join("cfgd.yaml");
    let cmd = |homeless: bool| {
        let mut cmd = cfgd_bin().unwrap();
        if homeless {
            cmd.env_remove("HOME").env_remove("USERPROFILE");
        }
        cmd.env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
            .arg("--config")
            .arg(&config);
        cmd
    };
    let out = cmd(false).arg("sync").output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let refusal = "cannot write the managed env file";
    let out = cmd(true).arg("doctor").output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    let row = stderr
        .lines()
        .find(|line| line.contains("Home directory"))
        .unwrap_or_else(|| panic!("no home row: {stderr}"));
    assert!(row.contains("✗ Home directory: unset"), "{row:?}");
    assert!(stderr.contains(refusal), "{stderr}");
    assert_eq!(out.status.code(), Some(1), "{stderr}");

    let out = cmd(true).args(["apply", "--yes"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_ne!(out.status.code(), Some(0), "{stderr}");
    assert!(stderr.contains(refusal), "{stderr}");
}

/// `doctor` judges the profile `apply` runs, which a cached source layers into:
/// the module that source delivers is declared, and one nothing delivers is not.
#[test]
fn doctor_finds_the_module_a_cached_source_delivers() {
    let (_workspace, config_dir, _state) = cfgd_test_fixtures::local_source_setup(
        "",
        |workspace| {
            let module = workspace.join("acme-src/modules/tools");
            std::fs::create_dir_all(&module).unwrap();
            std::fs::write(
            module.join("module.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tools\nspec:\n  env:\n    - name: TOOLS\n      value: \"1\"\n",
        )
        .unwrap();
            (
            "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: acme\n  version: \"1.0.0\"\nspec:\n  provides:\n    profiles:\n      - default\n    modules:\n      - tools\n".to_string(),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules:\n    - tools\n".to_string(),
        )
        },
    );
    let config = config_dir.path().join("cfgd.yaml");
    let run = |args: &[&str]| {
        cfgd_bin()
            .unwrap()
            .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
            .arg("--config")
            .arg(&config)
            .args(args)
            .output()
            .unwrap()
    };
    let out = run(&["sync"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let doctor = || {
        let out = run(&["doctor", "-o", "json"]);
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        report["modules"].clone()
    };
    let modules = doctor();
    assert_eq!(modules.as_array().map(Vec::len), Some(1), "{modules}");
    assert_eq!(modules[0]["name"], "tools");
    assert_eq!(modules[0]["valid"], true, "{modules}");

    let profile = config_dir.path().join("profiles/default.yaml");
    let body = std::fs::read_to_string(&profile).unwrap();
    std::fs::write(
        &profile,
        body.replace("spec: {}", "spec:\n  modules:\n    - ghost"),
    )
    .unwrap();
    let modules = doctor();
    let ghost = modules
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "ghost")
        .unwrap_or_else(|| panic!("no ghost row: {modules}"));
    assert_eq!(ghost["valid"], false, "{modules}");

    // A required source the cache has never held stops the composition.
    let body = std::fs::read_to_string(&config).unwrap();
    std::fs::write(
        &config,
        format!(
            "{body}    - name: baseline\n      origin:\n        type: Git\n        url: https://example.invalid/baseline.git\n      sync:\n        required: true\n"
        ),
    )
    .unwrap();
    let out = run(&["doctor"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let row = stderr
        .lines()
        .find(|line| line.contains("Source composition failed"))
        .unwrap_or_else(|| panic!("no composition row: {stderr}"));
    assert!(row.contains("✗"), "{row:?}");
    assert!(row.contains("baseline"), "{row:?}");
    assert!(
        stderr.contains("the report covers the local profile alone"),
        "{stderr}"
    );
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    let out = run(&["doctor", "-o", "json"]);
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let error = report["sourceComposition"]["error"].as_str().unwrap();
    assert!(error.contains("baseline"), "{error}");
    assert_eq!(out.status.code(), Some(1));
}

/// What a cached source delivers is judged like a local declaration: its
/// packages mark their manager declared, and something its own constraints
/// forbid fails the verdict with the sentence `apply` stops on.
#[test]
fn doctor_judges_a_cached_sources_packages_and_constraints() {
    let (_workspace, config_dir, _state) = cfgd_test_fixtures::local_source_setup("", |_| {
        (
            "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: acme\n  version: \"1.0.0\"\nspec:\n  provides:\n    profiles:\n      - default\n  policy:\n    constraints:\n      noScripts: true\n".to_string(),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  packages:\n    pipx:\n      - httpie\n  scripts:\n    postApply:\n      - run: echo hi\n".to_string(),
        )
    });
    let config = config_dir.path().join("cfgd.yaml");
    let run = |args: &[&str]| {
        cfgd_bin()
            .unwrap()
            .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
            .arg("--config")
            .arg(&config)
            .args(args)
            .output()
            .unwrap()
    };
    // The refused commit is the only one the cache has, so doctor reads it.
    let out = run(&["sync"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("Not synced"), "{stderr}");

    let out = run(&["doctor", "-o", "json"]);
    assert_eq!(out.status.code(), Some(1));
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let pipx = report["packageManagers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "pipx")
        .unwrap();
    assert_eq!(pipx["declared"], true, "{pipx}");
    let violations = &report["sourceComposition"]["constraintViolations"];
    assert_eq!(violations.as_array().map(Vec::len), Some(1), "{violations}");
    assert_eq!(violations[0]["source"], "acme");
    assert_eq!(violations[0]["kind"], "scripts-not-allowed");
    let detail = violations[0]["detail"].as_str().unwrap();

    let out = run(&["doctor"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let row = stderr
        .lines()
        .find(|line| line.contains("Source 'acme' violates its constraints"))
        .unwrap_or_else(|| panic!("no violation row: {stderr}"));
    assert!(row.contains("✗"), "{row:?}");

    let out = run(&["apply", "--yes"]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(detail), "{detail}\n{stderr}");
}

/// A source the cache has never held is fetched by `apply` and `plan`
/// themselves, so the `~/` file its profile declares is known only once the
/// fetch is done. With no home, each resolves first and judges that file
/// before it opens the state store: the run refuses and no `state.db` is left
/// behind.
#[test]
fn a_homeless_run_refuses_home_work_a_source_it_fetches_delivers_and_writes_no_store() {
    for verb in [&["apply", "--yes"][..], &["plan"]] {
        let (_workspace, config_dir, state) = cfgd_test_fixtures::local_source_setup("", |_| {
            (
                "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: acme\n  version: \"1.0.0\"\nspec:\n  provides:\n    profiles:\n      - default\n".to_string(),
                "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  files:\n    managed:\n      - source: acmerc\n        target: ~/.acmerc\n".to_string(),
            )
        });
        let mut cmd = cfgd_bin().unwrap();
        // Each arm gets a state and a cache directory of its own, since every
        // spawn in one test shares the isolated ones: the plan arm has to
        // fetch a source no earlier arm left in the cache.
        cmd.env_remove("HOME")
            .env_remove("USERPROFILE")
            .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
            .env(cfgd_core::CFGD_STATE_DIR_ENV, state.path().join("state"))
            .env(cfgd_core::CFGD_CACHE_DIR_ENV, state.path().join("cache"))
            .arg("--config")
            .arg(config_dir.path().join("cfgd.yaml"))
            .args(verb)
            .args(["-o", "json"]);
        let state_dir = env_path(&cmd, cfgd_core::CFGD_STATE_DIR_ENV);
        let cache_dir = env_path(&cmd, cfgd_core::CFGD_CACHE_DIR_ENV);
        assert!(!cache_dir.exists(), "{verb:?}: the cache is not fresh");
        let out = cmd.output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(3), "{verb:?}: {stderr}");
        let v = parse_single_json(&String::from_utf8_lossy(&out.stdout));
        assert_eq!(v["error"], "config", "{verb:?}: {v}");
        assert!(
            v["message"]
                .as_str()
                .is_some_and(|m| m.contains("~/.acmerc")),
            "{verb:?}: {v}"
        );
        let db = state_dir.join("state.db");
        assert!(!db.exists(), "{verb:?} left {}", db.display());
        let sources = cache_dir.join("sources");
        let mut cached = Vec::new();
        collect_files(&cache_dir, &mut cached);
        assert!(
            cached.contains(&sources.join("acme").join("cfgd-source.yaml")),
            "{verb:?} fetched no checkout: {cached:?}"
        );
        let stray: Vec<_> = cached.iter().filter(|f| !f.starts_with(&sources)).collect();
        assert!(
            stray.is_empty(),
            "{verb:?} wrote beside its fetch: {stray:?}"
        );
    }
}

/// Every file under `dir`, recursively; a directory that cannot be read
/// fails the test naming it.
fn collect_files(dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
    let entries = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_files(&path, found);
        } else {
            found.push(path);
        }
    }
}

/// A homeless run that fails for a reason other than the missing home, here a
/// module the profile names and nothing provides, still records the source
/// conflict its composition found, the way a run with a home records it while
/// it composes. One the resolution refuses for want of a home, here a module's
/// `~/` file target, writes no store.
#[test]
fn a_homeless_run_that_fails_after_composing_records_the_source_conflict() {
    for (module, failure, records) in [
        ("nowhere", "module not found: nowhere", true),
        ("dots", "for the file target", false),
    ] {
        let (_workspace, config_dir, state) = cfgd_test_fixtures::local_source_setup(
            "",
            |workspace| {
                let target = cfgd_core::to_posix_string(workspace.join("out").join("acmerc"));
                (
                    format!(
                        "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: acme\n  version: \"1.0.0\"\nspec:\n  provides:\n    profiles:\n      - default\n  policy:\n    locked:\n      files:\n        - source: acmerc\n          target: {target}\n"
                    ),
                    format!(
                        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules: [{module}]\n"
                    ),
                )
            },
        );
        let config_dir = config_dir.path();
        std::fs::write(config_dir.join("acmerc"), "level = high\n").unwrap();
        std::fs::create_dir_all(config_dir.join("modules/dots")).unwrap();
        std::fs::write(config_dir.join("modules/dots/init.lua"), "-- init\n").unwrap();
        std::fs::write(
            config_dir.join("modules/dots/module.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: dots\nspec:\n  files:\n    - source: init.lua\n      target: ~/.config/nvim/init.lua\n",
        )
        .unwrap();
        let mut plan = cfgd_bin().unwrap();
        plan.env_remove("HOME")
            .env_remove("USERPROFILE")
            .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
            // Each case gets a state directory of its own, since every spawn in
            // one test shares the isolated one.
            .env(cfgd_core::CFGD_STATE_DIR_ENV, state.path())
            .arg("--config")
            .arg(config_dir.join("cfgd.yaml"))
            .arg("plan");
        let db = env_path(&plan, cfgd_core::CFGD_STATE_DIR_ENV).join("state.db");
        if records {
            // `plan` creates no store, so it records into one that exists.
            drop(cfgd_core::state::StateStore::open(&db).unwrap());
        }
        let out = plan.output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_ne!(out.status.code(), Some(0), "{module}: {stderr}");
        assert!(stderr.contains(failure), "{module}: {stderr}");
        if records {
            let store = cfgd_core::state::StateStore::open_read_only(&db)
                .unwrap_or_else(|e| panic!("no store recorded the conflict ({e}): {stderr}"));
            assert_eq!(store.source_conflict_count().unwrap(), 1, "{stderr}");
        } else {
            assert!(
                !db.exists(),
                "{module}: the refusal left {}: {stderr}",
                db.display()
            );
        }
    }
}

/// A state store as cfgd 0.11 left it at `db`: schema version 27, before
/// the migration-answer table (migration 28), the tracking rows' `kind` and
/// `manager` columns (29), the store's identity (30), the rows' `module` column
/// (42) and the table of written files (43 to 45), with one manager `PATH`
/// entry recorded. Built from a current store by undoing those migrations
/// through rusqlite, so a writable open replays them and moves the version. The
/// connection comes back open, holding the `-wal` and `-shm` sidecars until the
/// caller drops it.
fn schema_27_store(db: &std::path::Path) -> rusqlite::Connection {
    drop(cfgd_core::state::StateStore::open(db).unwrap());
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.execute_batch(
        "DROP TABLE config_migrations;
         DROP TABLE store_identity;
         DROP TABLE written_files;
         ALTER TABLE managed_resources DROP COLUMN kind;
         ALTER TABLE managed_resources DROP COLUMN manager;
         ALTER TABLE managed_resources DROP COLUMN module;
         UPDATE schema_version SET version = 27;
         INSERT INTO bootstrapped_managers (manager, path_dirs, bootstrapped_at)
         VALUES ('brew', '[\"/opt/brew/bin\"]', '2026-01-01T00:00:00Z');",
    )
    .unwrap();
    // A read after the last write leaves a reader's mark in the `-shm` at the
    // log's end, where the next reader looks for one, so that reader finds it
    // and writes no mark of its own.
    conn.query_row("SELECT count(*) FROM schema_version", [], |_| Ok(()))
        .unwrap();
    conn
}

/// The `schema_version` row of the store at `db`, read without a cfgd open.
fn schema_version_of(db: &std::path::Path) -> i64 {
    rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap()
        .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
        .unwrap()
}

/// A store an older cfgd left behind records a manager `PATH` entry, which
/// lives in the managed env file. With no home, `apply` and `plan` read that
/// record without opening the store for writing and refuse naming the env
/// file, leaving the store's bytes, its `-wal` and `-shm` sidecars and its
/// schema version as they were, whether those sidecars are open or closed.
/// The store is behind the schema, so a writable open would migrate it.
#[test]
fn a_homeless_run_over_a_recorded_path_entry_refuses_and_leaves_the_store_as_it_was() {
    for sidecars_open in [false, true] {
        for verb in [&["apply", "--yes"][..], &["plan"]] {
            let case = format!("{verb:?} with sidecars open: {sidecars_open}");
            let mut cmd = cfgd_bin().unwrap();
            let config_dir = home_of(&cmd).join(".config").join("cfgd");
            create_valid_config(&config_dir);
            // Each case gets a state directory of its own, since every spawn
            // in one test shares the isolated one.
            let state = tempfile::tempdir().unwrap();
            let state_dir = state.path().to_path_buf();
            cmd.env(cfgd_core::CFGD_STATE_DIR_ENV, &state_dir);
            let store = schema_27_store(&state_dir.join("state.db"));
            let held = sidecars_open.then_some(store);
            let files = ["state.db", "state.db-wal", "state.db-shm"];
            // The directory's mtime moves with any file created or removed in it,
            // so a `-wal` a writable open makes and a clean close removes again
            // still shows.
            let snapshot = || {
                (
                    files.map(|f| read_store_file(&state_dir.join(f))),
                    std::fs::metadata(&state_dir).unwrap().modified().unwrap(),
                )
            };
            let before = snapshot();
            assert_eq!(
                before.0[1].is_some(),
                sidecars_open,
                "{case}: the fixture's -wal"
            );

            cmd.env_remove("HOME")
                .env_remove("USERPROFILE")
                .arg("--config")
                .arg(config_dir.join("cfgd.yaml"))
                .args(verb);
            let out = cmd.output().unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(3), "{case}: {stderr}");
            assert!(
                stderr.contains("cannot write the managed env file"),
                "{case}: {stderr}"
            );
            let after = snapshot();
            for ((file, before), after) in files.iter().zip(&before.0).zip(&after.0) {
                assert!(before == after, "{case}: the refused run changed {file}");
            }
            assert_eq!(
                before.1, after.1,
                "{case}: the refused run created or removed a file beside the store"
            );
            drop(held);
            assert_eq!(
                schema_version_of(&state_dir.join("state.db")),
                27,
                "{case}: the refused run migrated the store"
            );
        }
    }
}

/// With no home, `plan` composes a source it fetches before its state store
/// opens; the conflict that composition finds is recorded once the store opens,
/// the way a run with a home records it.
#[test]
fn a_homeless_plan_records_the_source_conflict_it_composed_before_its_store_opened() {
    let (_workspace, config_dir, _state) = cfgd_test_fixtures::local_source_setup(
        "",
        |workspace| {
            let target = cfgd_core::to_posix_string(workspace.join("out").join("acmerc"));
            (
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: acme\n  version: \"1.0.0\"\nspec:\n  provides:\n    profiles:\n      - default\n  policy:\n    locked:\n      files:\n        - source: acmerc\n          target: {target}\n"
            ),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec: {}\n".to_string(),
        )
        },
    );
    std::fs::write(config_dir.path().join("acmerc"), "level = high\n").unwrap();
    let mut plan = cfgd_bin().unwrap();
    plan.env_remove("HOME")
        .env_remove("USERPROFILE")
        .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
        .arg("--config")
        .arg(config_dir.path().join("cfgd.yaml"))
        .arg("plan");
    let state_dir = env_path(&plan, cfgd_core::CFGD_STATE_DIR_ENV);
    // `plan` creates no store, so it records into one that exists.
    std::fs::create_dir_all(&state_dir).unwrap();
    drop(cfgd_core::state::StateStore::open(&state_dir.join("state.db")).unwrap());
    let out = plan.output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(stderr.contains("Source Conflicts"), "{stderr}");
    let store = cfgd_core::state::StateStore::open_read_only(&state_dir.join("state.db")).unwrap();
    assert_eq!(store.source_conflict_count().unwrap(), 1, "{stderr}");
}

/// `apply --plan` with no home reads the saved plan's store without opening it
/// for writing, and leaves the store's files as they were in every case:
///
/// - over the store the plan was derived against, which records a manager
///   `PATH` entry, the replay refuses naming the managed env file;
/// - with no store on disk there is nothing to check the plan against, and the
///   replay refuses for the missing home without creating one;
/// - over a store an older cfgd wrote, which carries no identity, the plan is
///   stale, as it is for a run with a home once the migration mints a new one.
#[test]
fn a_homeless_replay_reads_its_store_without_opening_it_for_writing() {
    for case in ["derived", "no store", "older store"] {
        let mut with_home = cfgd_bin().unwrap();
        let config = home_of(&with_home).join(".config").join("cfgd");
        create_valid_config(&config);
        let config = config.join("cfgd.yaml");
        // Each case gets a state directory of its own, since every spawn in
        // one test shares the isolated one.
        let state = tempfile::tempdir().unwrap();
        let state_dir = state.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        with_home.env(cfgd_core::CFGD_STATE_DIR_ENV, &state_dir);
        cfgd_core::state::StateStore::open(&state_dir.join("state.db"))
            .unwrap()
            .record_bootstrapped_path_dirs("brew", &["/opt/brew/bin".to_string()])
            .unwrap();
        let out = with_home
            .arg("--config")
            .arg(&config)
            .args(["plan", "-o", "json"])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{case}: {stderr}");
        let plan_file = state.path().join("plan.json");
        std::fs::write(&plan_file, &out.stdout).unwrap();
        let files = ["state.db", "state.db-wal", "state.db-shm"];
        if case != "derived" {
            for file in files {
                let _ = std::fs::remove_file(state_dir.join(file));
            }
        }
        if case == "older store" {
            drop(schema_27_store(&state_dir.join("state.db")));
        }
        // The directory's mtime moves with any file created or removed in it.
        let snapshot = || {
            (
                files.map(|f| read_store_file(&state_dir.join(f))),
                std::fs::metadata(&state_dir).unwrap().modified().unwrap(),
            )
        };
        let before = snapshot();

        let replay = |format: &str| {
            cfgd_bin()
                .unwrap()
                .env_remove("HOME")
                .env_remove("USERPROFILE")
                .env(cfgd_core::CFGD_STATE_DIR_ENV, &state_dir)
                .arg("--config")
                .arg(&config)
                .args(["apply", "--yes", "-o", format, "--plan"])
                .arg(&plan_file)
                .output()
                .unwrap()
        };
        let out = replay("json");
        let stderr = String::from_utf8_lossy(&out.stderr);
        let v = parse_single_json(&String::from_utf8_lossy(&out.stdout));
        assert_ne!(out.status.code(), Some(0), "{case}: {stderr}");
        // A refusal of the plan file carries its sentence in the human
        // rendering alone.
        let human = replay("table");
        let human = String::from_utf8_lossy(&human.stderr);
        match case {
            "derived" => assert!(
                v["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("cannot write the managed env file")),
                "{v}"
            ),
            "no store" => {
                assert_eq!(v["error"], "home_unresolved", "{v}");
                assert_eq!(v["name"], "plan", "{v}");
                assert!(v["file"].is_string(), "{v}");
                assert!(
                    human.contains("there is no state store to check it against")
                        && human.contains("no home directory found"),
                    "{human}"
                );
            }
            _ => {
                assert_eq!(v["error"], "stale", "{v}");
                assert!(v["storeId"].is_null(), "{v}");
                assert!(v["recordedStoreId"].is_string(), "{v}");
                assert!(human.contains("written by an older cfgd"), "{human}");
            }
        }
        let after = snapshot();
        for ((file, before), after) in files.iter().zip(&before.0).zip(&after.0) {
            assert!(before == after, "{case}: the replay changed {file}");
        }
        assert_eq!(
            before.1, after.1,
            "{case}: the replay created or removed a file beside the store"
        );
        if case == "older store" {
            assert_eq!(schema_version_of(&state_dir.join("state.db")), 27, "{case}");
        }
    }
}

/// With no home an age key declared under `~/` has nowhere to resolve. A
/// profile decrypting a secret needs that key, so `doctor` fails the age key row
/// and its verdict and `apply` refuses before opening the state store; with no
/// secret declared the same row only warns and the run passes.
#[test]
fn a_homeless_run_names_the_age_key_it_cannot_locate() {
    for (case, profile_spec) in [
        (
            "decrypting",
            "spec:\n  secrets:\n    - source: secrets/token.enc\n      target: TARGET\n",
        ),
        ("no secrets", "spec: {}\n"),
    ] {
        let decrypts = case == "decrypting";
        let xdg = tempfile::tempdir().unwrap();
        let config_dir = xdg.path().join("config").join("cfgd");
        create_valid_config(&config_dir);
        std::fs::write(
            config_dir.join("cfgd.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec:\n  profile: base\n  secrets:\n    sops:\n      ageKey: ~/.age/key.txt\n",
        )
        .unwrap();
        let target = cfgd_core::to_posix_string(xdg.path().join("token"));
        std::fs::write(
            config_dir.join("profiles/base.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\n{}",
                profile_spec.replace("TARGET", &target)
            ),
        )
        .unwrap();
        std::fs::create_dir_all(config_dir.join("secrets")).unwrap();
        std::fs::write(config_dir.join("secrets/token.enc"), "sops: {}\n").unwrap();
        let homeless = |args: &[&str]| {
            cfgd_bin()
                .unwrap()
                .env_remove("HOME")
                .env_remove("USERPROFILE")
                .env_remove(cfgd_core::CFGD_STATE_DIR_ENV)
                .env_remove(cfgd_core::CFGD_CACHE_DIR_ENV)
                .env("XDG_CONFIG_HOME", xdg.path().join("config"))
                .env("XDG_STATE_HOME", xdg.path().join("state"))
                .env("XDG_CACHE_HOME", xdg.path().join("cache"))
                .args(args)
                .output()
                .unwrap()
        };
        let refusal = "for the age key: no home directory found";

        let out = homeless(&["doctor"]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let row = stderr
            .lines()
            .find(|line| line.contains("age key"))
            .unwrap_or_else(|| panic!("{case}: no age key row: {stderr}"));
        let glyph = if decrypts {
            "✗ age key"
        } else {
            "⚠ age key"
        };
        assert!(row.contains(glyph), "{case}: {row:?}");
        assert!(stderr.contains(refusal), "{case}: {stderr}");
        assert_eq!(
            out.status.code(),
            Some(if decrypts { 1 } else { 0 }),
            "{case}: {stderr}"
        );

        let out = homeless(&["doctor", "-o", "json"]);
        let v = parse_single_json(&String::from_utf8_lossy(&out.stdout));
        assert!(
            v["secrets"]["ageKeyError"]
                .as_str()
                .is_some_and(|m| m.contains(refusal)),
            "{case}: {v}"
        );

        if decrypts {
            let out = homeless(&["apply", "--yes"]);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_ne!(out.status.code(), Some(0), "{case}: {stderr}");
            assert!(stderr.contains(refusal), "{case}: {stderr}");
            let db = xdg.path().join("state").join("cfgd").join("state.db");
            assert!(!db.exists(), "{case}: the refusal left {}", db.display());
        }
    }
}

/// Each directory cfgd keeps for itself, left at its default or named under `~`
/// by its flag or its variable, is refused with no home by the same config
/// error, exiting `3`. Nothing is created: used as written, `~/s` would name
/// `./~/s` under the working directory.
#[test]
fn every_directory_of_cfgds_own_is_refused_the_same_way_with_no_home() {
    let unset = format!(
        "no home directory found ({} unset); set {}",
        cfgd_core::HOME_ENV_VARS,
        cfgd_core::HOME_ENV_VAR
    );
    let dir = tempfile::tempdir().unwrap();
    let config = write_config_with_spec(dir.path(), "spec:\n  profile: default\n");
    std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
    std::fs::write(
        dir.path().join("profiles/default.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules: [plain]\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("modules/plain")).unwrap();
    std::fs::write(
        dir.path().join("modules/plain/module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: plain\nspec: {}\n",
    )
    .unwrap();
    let own = [
        cfgd_core::CFGD_CONFIG_DIR_ENV,
        cfgd_core::CFGD_STATE_DIR_ENV,
        cfgd_core::CFGD_CACHE_DIR_ENV,
        cfgd_core::CFGD_RUNTIME_DIR_ENV,
        cfgd_core::CFGD_DAEMON_IPC_PATH_ENV,
    ];
    let [config_env, state, cache, runtime, socket] = own;
    let tilde = |role: &str| format!("cannot expand ~/s for the {role}: {unset}");
    let document = format!("{} ~/s/cfgd.yaml", home_unresolved());
    let own_root = |role: &str| format!("cannot locate the per-user {role} directory: {unset}");
    type Row<'a> = (Option<&'a str>, Option<&'a str>, &'a [&'a str], String);
    let rows: [Row<'_>; 11] = [
        (Some("--config-dir"), None, &["status"], document.clone()),
        (None, Some(config_env), &["status"], document.clone()),
        (None, None, &["log"], own_root("state")),
        (
            Some("--state-dir"),
            None,
            &["log"],
            tilde("state directory"),
        ),
        (None, Some(state), &["log"], tilde("state directory")),
        (None, None, &["plan"], own_root("cache")),
        (
            Some("--cache-dir"),
            None,
            &["plan"],
            tilde("cache directory"),
        ),
        (None, Some(cache), &["plan"], tilde("cache directory")),
        (
            Some("--runtime-dir"),
            None,
            &["daemon"],
            tilde("runtime directory"),
        ),
        (None, Some(runtime), &["daemon"], tilde("runtime directory")),
        (None, Some(socket), &["daemon"], tilde("daemon socket")),
    ];
    for (flag, env, verb, refusal) in rows {
        let case = format!("{flag:?} {env:?} {verb:?}");
        // The socket of a daemon on Windows is a pipe, which no directory places.
        if cfg!(windows) && refusal.contains("runtime directory") {
            continue;
        }
        let cwd = tempfile::tempdir().unwrap();
        let mut cmd = cfgd_bin().unwrap();
        cmd.current_dir(cwd.path());
        for var in ["HOME", "USERPROFILE", "XDG_CONFIG_HOME", "XDG_STATE_HOME"]
            .into_iter()
            .chain(["XDG_CACHE_HOME", "XDG_RUNTIME_DIR"])
            .chain(own)
        {
            cmd.env_remove(var);
        }
        if refusal != document {
            cmd.arg("--config").arg(&config);
        }
        // Every directory but the one in question has a place.
        if !refusal.contains("state directory") {
            cmd.env(state, dir.path().join("state"));
        }
        if !refusal.contains("cache directory") {
            cmd.env(cache, dir.path().join("cache"));
        }
        if let Some(env) = env {
            cmd.env(env, "~/s");
        }
        cmd.args(flag.into_iter().flat_map(|flag| [flag, "~/s"]))
            .args(verb);
        let out = assert_cmd::Command::from_std(cmd)
            .timeout(std::time::Duration::from_secs(60))
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(&refusal), "{case}: {stderr:?}");
        assert!(!stderr.contains("state error:"), "{case}: {stderr:?}");
        assert!(!stderr.contains("cfgd init"), "{case}: {stderr:?}");
        assert_eq!(out.status.code(), Some(3), "{case}: {stderr}");
        assert_eq!(std::fs::read_dir(cwd.path()).unwrap().count(), 0, "{case}");
    }
}

/// `cmd` with no home, no per-user root and no directory of cfgd's own placed.
fn with_no_place_of_its_own(mut cmd: std::process::Command) -> std::process::Command {
    for var in [
        "HOME",
        "USERPROFILE",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "XDG_RUNTIME_DIR",
        cfgd_core::CFGD_CONFIG_DIR_ENV,
        cfgd_core::CFGD_STATE_DIR_ENV,
        cfgd_core::CFGD_CACHE_DIR_ENV,
        cfgd_core::CFGD_RUNTIME_DIR_ENV,
    ] {
        cmd.env_remove(var);
    }
    cmd
}

/// A daemon that has a source to sync keeps its checkout in the cache directory.
/// With no home to place one it refuses, and makes no checkout directory next to
/// the config.
#[test]
fn a_daemon_with_a_source_and_no_home_is_refused_for_its_cache_directory() {
    let dir = tempfile::tempdir().unwrap();
    let config = write_config_with_spec(
        dir.path(),
        "spec:\n  sources:\n  - name: s\n    origin:\n      type: Git\n      url: file:///nonexistent/cfgd-source\n",
    );
    let before = std::fs::read_dir(dir.path()).unwrap().count();
    let elsewhere = tempfile::tempdir().unwrap();
    let mut cmd = with_no_place_of_its_own(cfgd_bin().unwrap());
    cmd.current_dir(dir.path())
        .env(
            cfgd_core::CFGD_STATE_DIR_ENV,
            elsewhere.path().join("state"),
        )
        .env(
            cfgd_core::CFGD_RUNTIME_DIR_ENV,
            elsewhere.path().join("runtime"),
        )
        .env(
            cfgd_core::CFGD_DAEMON_IPC_PATH_ENV,
            elsewhere.path().join("cfgd.sock"),
        )
        .arg("--config")
        .arg(&config)
        .arg("daemon");
    let out = assert_cmd::Command::from_std(cmd)
        .timeout(std::time::Duration::from_secs(20))
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("cannot locate the per-user cache directory"),
        "{stderr}"
    );
    assert_eq!(out.status.code(), Some(3), "{stderr}");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), before);
}

/// The lock of a skill written into a project is kept in the runtime directory.
/// With no home to place one the install names the unset home, and does not
/// report another install as running.
#[test]
fn a_project_skill_with_no_home_names_the_unset_home() {
    let project = tempfile::tempdir().unwrap();
    let mut cmd = with_no_place_of_its_own(cfgd_bin().unwrap());
    cmd.current_dir(project.path())
        .args(["skill", "install", "module", "--force"])
        .args(["--provider", "codex"]);
    let out = cmd.output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("no home directory found"), "{stderr}");
    assert!(!stderr.contains("another cfgd install"), "{stderr}");
    assert_eq!(out.status.code(), Some(3), "{stderr}");
}

/// A skill verb asked for the user's own skills has nowhere to look with no
/// home, and is refused with the unset home.
#[test]
fn every_user_scope_skill_verb_with_no_home_is_refused() {
    for args in [
        &["skill", "install", "module"][..],
        &["skill", "list"],
        &["skill", "remove", "module", "--yes"],
        &["skill", "update", "module"],
        &["skill", "update", "--all"],
    ] {
        let cwd = tempfile::tempdir().unwrap();
        let mut cmd = with_no_place_of_its_own(cfgd_bin().unwrap());
        cmd.current_dir(cwd.path()).args(args).arg("--global");
        let out = cmd.output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("no home directory found"),
            "{args:?}: {stderr}"
        );
        assert_eq!(out.status.code(), Some(3), "{args:?}: {stderr}");
    }
}

/// The default config location with no home set. Every OS, Windows included,
/// derives it from the one home, so the run reports the unset home.
#[test]
fn the_default_config_with_no_home_names_what_is_missing() {
    let expected = home_unresolved();
    for format in ["table", "json"] {
        let (stdout, stderr, code) = run_homeless(&["status", "-o", format]);
        assert_eq!(code, Some(3), "{format}: exits NoConfig(3): {stderr}");
        let reported = if format == "json" {
            let v = parse_single_json(&stdout);
            v["message"].as_str().unwrap_or_default().to_string()
        } else {
            stderr
        };
        assert!(reported.contains(&expected), "{format}: {reported:?}");
        assert!(
            !reported.contains("/~/") && !reported.contains("\\~\\"),
            "{format}: a `~` joined under another directory: {reported:?}"
        );
    }
}

/// The home directory a command built by `cfgd_bin()` hands the binary.
fn home_of(cmd: &std::process::Command) -> std::path::PathBuf {
    env_path(cmd, "HOME")
}

/// The directory `cmd` sets `var` to, which the constructor always sets.
fn env_path(cmd: &std::process::Command, var: &str) -> std::path::PathBuf {
    cmd.get_envs()
        .find_map(|(name, value)| (name == var).then_some(value).flatten())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| panic!("the constructor sets {var}"))
}

/// A `--config` under `~` with a home set names the file under that home, so
/// the refusal points at it and never claims the home is unset.
#[test]
fn a_tilde_config_with_a_home_set_reports_the_missing_file() {
    for format in ["table", "json"] {
        let mut cmd = cfgd_bin().unwrap();
        let expected = format!(
            "config error: config file not found: {}",
            cfgd_core::absolutize_path(&home_of(&cmd).join("cfgd.yaml")).display()
        );
        let out = cmd
            .args(["status", "--config", "~/cfgd.yaml", "-o", format])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(3), "{format}: {stderr}");
        let reported = if format == "json" {
            let v = parse_single_json(&String::from_utf8_lossy(&out.stdout));
            v["message"].as_str().unwrap_or_default().to_string()
        } else {
            stderr.lines().next().unwrap_or_default().to_string()
        };
        assert!(reported.ends_with(&expected), "{format}: {reported:?}");
        assert!(
            !reported.contains(&home_unresolved()),
            "{format}: {reported:?}"
        );
    }
}

/// A config under the home directory loads through a `~` spelling of its
/// path, given as `--config` or as `CFGD_CONFIG`, as an environment file
/// passes it with no shell to expand it.
#[test]
fn a_tilde_config_under_the_home_loads_from_the_flag_and_the_env() {
    let probe = cfgd_bin().unwrap();
    write_config_with_spec(&home_of(&probe), "spec:\n  profile: tilde-home\n");
    let mut by_flag = cfgd_bin().unwrap();
    by_flag.args(["config", "get", "profile", "--config", "~/cfgd.yaml"]);
    let mut by_env = cfgd_bin().unwrap();
    by_env
        .env(cfgd_core::CFGD_CONFIG_ENV, "~/cfgd.yaml")
        .args(["config", "get", "profile"]);
    for (spelling, mut cmd) in [("--config", by_flag), (cfgd_core::CFGD_CONFIG_ENV, by_env)] {
        let out = cmd.output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{spelling}: {stderr}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "tilde-home",
            "{spelling}: {stderr}"
        );
    }
}

/// Every directory flag, its `CFGD_*` env form and `CFGD_DAEMON_IPC_PATH`
/// take a leading `~` as the home directory: an environment file or a quoted
/// argument passes it with no shell to expand it. `cfgd paths` reports what
/// the run resolved.
#[test]
fn every_directory_flag_and_env_expands_a_leading_tilde() {
    const CASES: [(Option<&str>, &str, &str, &str); 5] = [
        (
            Some("--config-dir"),
            cfgd_core::CFGD_CONFIG_DIR_ENV,
            "config",
            "dir",
        ),
        (
            Some("--state-dir"),
            cfgd_core::CFGD_STATE_DIR_ENV,
            "state",
            "dir",
        ),
        (
            Some("--cache-dir"),
            cfgd_core::CFGD_CACHE_DIR_ENV,
            "cache",
            "dir",
        ),
        (
            Some("--runtime-dir"),
            cfgd_core::CFGD_RUNTIME_DIR_ENV,
            "runtime",
            "dir",
        ),
        (
            None,
            cfgd_core::CFGD_DAEMON_IPC_PATH_ENV,
            "runtime",
            "socket",
        ),
    ];
    for (flag, env, section, field) in CASES {
        for spelling in flag.into_iter().chain([env]) {
            let mut cmd = cfgd_bin().unwrap();
            let expected = cfgd_core::to_posix_string(home_of(&cmd).join("tilde-dir"));
            if spelling == env {
                cmd.env(env, "~/tilde-dir");
            } else {
                cmd.args([spelling, "~/tilde-dir"]);
            }
            let out = cmd.args(["paths", "-o", "json"]).output().unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{spelling}: {stderr}");
            let v = parse_single_json(&String::from_utf8_lossy(&out.stdout));
            assert_eq!(
                v[section][field].as_str(),
                Some(expected.as_str()),
                "{spelling}: {v}"
            );
        }
    }
}

/// The verbs the homeless store population leaves out, each with the reason
/// the fixture cannot drive it. A row named here with no reason, or a name no
/// longer in the clap tree, fails the pin.
const HOMELESS_STORE_SKIPS: &[(&str, &str)] = &[
    (
        "daemon",
        "runs the daemon until signalled, so no exit is observed",
    ),
    ("daemon run", "runs until signalled, so no exit is observed"),
    (
        "daemon install",
        "installs a service on the host running the tests",
    ),
    (
        "daemon uninstall",
        "removes a service from the host running the tests",
    ),
    ("checkin", "needs a running device gateway"),
    ("enroll", "needs a running device gateway"),
    (
        "upgrade",
        "asks GitHub for the latest release over the network",
    ),
    ("module push", "pushes to an OCI registry over the network"),
    ("module pull", "pulls from an OCI registry over the network"),
    ("generate module", "asks an AI provider over the network"),
    ("generate profile", "asks an AI provider over the network"),
];

/// The arguments a row runs with, past its path: a value for every argument
/// clap requires, naming what the fixture declares where a verb takes a name.
const HOMELESS_STORE_ARGS: &[(&str, &[&str])] = &[
    ("secret encrypt", &["secret.yaml"]),
    ("secret decrypt", &["secret.yaml"]),
    ("secret edit", &["secret.yaml"]),
    ("profile switch", &["default"]),
    ("profile create", &["extra"]),
    ("profile edit", &["default"]),
    ("profile delete", &["default"]),
    ("profile validate", &["profiles/default.yaml"]),
    ("module show", &["tools"]),
    (
        "module create",
        &["extra", "--env", "A=b", "--alias", "ll=ls"],
    ),
    ("module update", &["tools"]),
    ("module edit", &["tools"]),
    ("module delete", &["tools"]),
    ("module upgrade", &["tools"]),
    ("module search", &["tools"]),
    (
        "module registry add",
        &["https://example.invalid/registry.git"],
    ),
    ("module registry remove", &["registry"]),
    ("module registry rename", &["registry", "renamed"]),
    ("module export", &["--as", "devcontainer", "tools"]),
    ("module build", &["modules/tools"]),
    ("module validate", &["modules/tools/module.yaml"]),
    ("source add", &["https://example.invalid/source.git"]),
    ("source show", &["acme"]),
    ("source remove", &["acme"]),
    ("source override", &["acme", "reject", "packages.brew"]),
    ("source priority", &["acme", "100"]),
    (
        "source replace",
        &["acme", "https://example.invalid/source.git"],
    ),
    ("source validate", &["."]),
    ("backup run", &["notes"]),
    ("backup restore", &["notes"]),
    ("backup gc", &["notes"]),
    ("backup rollback", &["notes"]),
    ("machineconfig validate", &["cfgd.yaml"]),
    ("configpolicy validate", &["cfgd.yaml"]),
    ("clusterconfigpolicy validate", &["cfgd.yaml"]),
    ("skill install", &["claude"]),
    ("skill remove", &["claude"]),
    ("config get", &["profile"]),
    ("config set", &["profile", "default"]),
    ("config unset", &["theme.name"]),
    ("alias set", &["hi", "status"]),
    ("alias show", &["hi"]),
    ("alias delete", &["hi"]),
    ("host set", &["laptop", "default"]),
    ("host delete", &["laptop"]),
    ("host bind", &["laptop"]),
    ("completion", &["bash"]),
    ("rollback", &["1"]),
    ("compliance diff", &["1", "2"]),
    ("image pack", &["modules/tools", "artifact.tar"]),
    ("decide", &["accept", "x"]),
];

/// Every command path clap can run: each leaf, and each command with
/// subcommands that runs bare too (`cfgd compliance`).
fn runnable_paths(cmd: &clap::Command, path: &[String], out: &mut Vec<Vec<String>>) {
    let subs: Vec<&clap::Command> = cmd
        .get_subcommands()
        .filter(|sub| sub.get_name() != "help")
        .collect();
    if !path.is_empty() && (subs.is_empty() || !cmd.is_subcommand_required_set()) {
        out.push(path.to_vec());
    }
    for sub in subs {
        let mut next = path.to_vec();
        next.push(sub.get_name().to_string());
        runnable_paths(sub, &next, out);
    }
}

/// The command at `path` under `root`.
fn command_at<'c>(root: &'c clap::Command, path: &[String]) -> &'c clap::Command {
    path.iter().fold(root, |cmd, name| {
        cmd.find_subcommand(name)
            .unwrap_or_else(|| panic!("no subcommand {name} in {path:?}"))
    })
}

/// A config that declares `~/` work in every slot a verb reads: in the
/// profile a file target, an env var, an alias and a secret target; a backup
/// destination and a backup source; a module with an env var and an alias,
/// and one with a file target; a compliance watch path; and a source whose profile targets a
/// file under the home. Returns the workspace (owning the source's bare repo),
/// the config dir and a root for the state and cache directories.
fn homeless_population_fixture() -> (tempfile::TempDir, tempfile::TempDir, tempfile::TempDir) {
    let (workspace, config_dir, root) = cfgd_test_fixtures::local_source_setup("", |_| {
        (
            "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: acme\n  version: \"1.0.0\"\nspec:\n  provides:\n    profiles:\n      - default\n".to_string(),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  files:\n    managed:\n      - source: acmerc\n        target: ~/.acmerc\n".to_string(),
        )
    });
    let dir = config_dir.path();
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("notes.txt"), "notes\n").unwrap();
    std::fs::create_dir_all(dir.join("files")).unwrap();
    std::fs::write(dir.join("files/gitconfig"), "[user]\n").unwrap();
    std::fs::write(dir.join("files/token"), "token\n").unwrap();
    std::fs::write(
        dir.join("profiles/default.yaml"),
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules: [tools]\n  env:\n    - name: EDITOR\n      value: vim\n  aliases:\n    - name: gs\n      command: git status\n  files:\n    managed:\n      - source: files/gitconfig\n        target: ~/.gitconfig\n  secrets:\n    - source: files/token\n      target: ~/.token\n  backups:\n    - name: notes\n      source: {}\n      destination: ~/bk\n    - name: dotfiles\n      source: ~/dotfiles\n      destination: {}\n",
            cfgd_core::to_posix_string(&data),
            cfgd_core::to_posix_string(dir.join("bk"))
        ),
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("modules/tools")).unwrap();
    std::fs::write(
        dir.join("modules/tools/module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tools\nspec:\n  env:\n    - name: PAGER\n      value: less\n  aliases:\n    - name: ll\n      command: ls -l\n",
    )
    .unwrap();
    // Kept out of the profile: resolving a module expands its file targets,
    // so a profile naming it would be refused at resolution and never reach
    // the home check that follows it.
    std::fs::create_dir_all(dir.join("modules/dots")).unwrap();
    std::fs::write(
        dir.join("modules/dots/module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: dots\nspec:\n  files:\n    - source: dotsrc\n      target: ~/.dotsrc\n",
    )
    .unwrap();
    std::fs::write(dir.join("modules/dots/dotsrc"), "dots\n").unwrap();
    let mut config = std::fs::read_to_string(dir.join("cfgd.yaml")).unwrap();
    config.push_str(
        "  compliance:\n    enabled: true\n    scope:\n      watchPaths:\n        - ~/watched\n",
    );
    std::fs::write(dir.join("cfgd.yaml"), config).unwrap();
    (workspace, config_dir, root)
}

/// Stands in a row's arguments for the fixture's config directory, which each
/// run creates afresh.
const HOMELESS_CONFIG_DIR: &str = "{config-dir}";

/// The fixture value an apply flag that takes one is given, by the noun its
/// long name ends in: the module and the profile the fixture declares.
const HOMELESS_APPLY_VALUES: &[(&str, &str)] = &[("module", "tools"), ("profile", "default")];

/// What one homeless run of a row left: whether it was refused for the home,
/// its exit code, the state store before and after it, and the bytes of the
/// fixture's managed file ([`LONE_MANAGED_TARGET`]) before and after it.
struct HomelessRun {
    refused: bool,
    code: Option<i32>,
    before: [Option<Vec<u8>>; 3],
    after: [Option<Vec<u8>>; 3],
    managed: [Option<Vec<u8>>; 2],
    output: String,
}

/// The file every [`lone_slot_fixture`] manages at an absolute target under
/// its config dir, holding [`LONE_MANAGED_BYTES`] until an action rewrites it.
const LONE_MANAGED_TARGET: &str = "managed/.rc";

/// What [`LONE_MANAGED_TARGET`] holds before a run, which differs from the
/// source the profile deploys there.
const LONE_MANAGED_BYTES: &str = "precious\n";

/// A fixture for [`run_homeless_row`]: the workspace it keeps alive, the
/// config dir and a root for the state and cache directories.
type HomelessFixture = fn() -> (tempfile::TempDir, tempfile::TempDir, tempfile::TempDir);

/// A config whose only `~/` work is `slot`, written into the profile's spec
/// or, for a top-level `spec` key, into `cfgd.yaml`, beside a module `plain`
/// that declares no home work at all. The profile also manages
/// [`LONE_MANAGED_TARGET`] at an absolute path, so an action that ran shows
/// in its bytes; a `profile_slot` opening with a `- source:` list item joins
/// that `files.managed` list.
fn lone_slot_fixture(
    profile_slot: &str,
    config_slot: &str,
) -> (tempfile::TempDir, tempfile::TempDir, tempfile::TempDir) {
    let workspace = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let dir = config_dir.path();
    std::fs::create_dir_all(dir.join("profiles")).unwrap();
    std::fs::create_dir_all(dir.join("files")).unwrap();
    std::fs::write(dir.join("files/token"), "token\n").unwrap();
    std::fs::write(dir.join("files/rc"), "deployed\n").unwrap();
    let managed = dir.join(LONE_MANAGED_TARGET);
    std::fs::create_dir_all(managed.parent().unwrap()).unwrap();
    std::fs::write(&managed, LONE_MANAGED_BYTES).unwrap();
    std::fs::write(
        dir.join("cfgd.yaml"),
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: lone\nspec:\n  profile: default\n{config_slot}"
        ),
    )
    .unwrap();
    let posix_dir = cfgd_core::to_posix_string(dir);
    let slot = profile_slot.replace("{dir}", &posix_dir);
    std::fs::write(
        dir.join("profiles/default.yaml"),
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules: [plain]\n  files:\n    managed:\n      - source: files/rc\n        target: {posix_dir}/{LONE_MANAGED_TARGET}\n{slot}"
        ),
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("modules/plain")).unwrap();
    std::fs::write(
        dir.join("modules/plain/module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: plain\nspec: {}\n",
    )
    .unwrap();
    (workspace, config_dir, root)
}

/// The rows of the lone-slot population pin: a fixture whose only `~/` work
/// is one slot of [`HOME_REFUSAL_SLOTS`], named by that slot, with the verb
/// that must refuse it. A slot asked under more than one hook names the hook
/// in parentheses after it. `no slot` declares nothing under `~/`.
///
/// [`HOME_REFUSAL_SLOTS`]: cfgd_core::reconciler::HOME_REFUSAL_SLOTS
const LONE_SLOTS: &[(&str, &str, HomelessFixture)] = &[
    ("file target", "apply", || {
        lone_slot_fixture("      - source: files/rc\n        target: ~/.rc\n", "")
    }),
    ("secret target", "apply", || {
        lone_slot_fixture(
            "  secrets:\n    - source: files/token\n      target: ~/.token\n",
            "",
        )
    }),
    ("backup source", "apply", || {
        lone_slot_fixture(
            "  backups:\n    - name: dotfiles\n      source: ~/dotfiles\n      destination: {dir}/bk\n",
            "",
        )
    }),
    ("backup destination", "apply", || {
        lone_slot_fixture(
            "  backups:\n    - name: dotfiles\n      source: {dir}/files\n      destination: ~/bk\n",
            "",
        )
    }),
    ("script workdir (postApply)", "apply", || {
        lone_slot_fixture(
            "  scripts:\n    postApply:\n      - run: \"true\"\n        workdir: ~/x\n",
            "",
        )
    }),
    ("script workdir (preApply)", "apply", || {
        lone_slot_fixture(
            "  scripts:\n    preApply:\n      - run: \"true\"\n        workdir: ~/x\n",
            "",
        )
    }),
    ("creates guard", "apply", || {
        lone_slot_fixture(
            "  scripts:\n    postApply:\n      - run: \"true\"\n        creates: ~/x\n",
            "",
        )
    }),
    ("env var", "apply", || {
        lone_slot_fixture("  env:\n    - name: TOOLS\n      value: ~/bin\n", "")
    }),
    ("age key", "apply", || {
        lone_slot_fixture(
            "  secrets:\n    - source: files/token\n      target: {dir}/out/token\n",
            "  secrets:\n    backend: sops\n    sops:\n      ageKey: ~/age-key.txt\n",
        )
    }),
    ("SSH key", "apply", || {
        lone_slot_fixture("  system:\n    sshKeys:\n      - name: k\n", "")
    }),
    ("systemd unit file", "apply", || {
        lone_slot_fixture(
            "  system:\n    systemdUnits:\n      - name: x.service\n        unitFile: ~/x.service\n",
            "",
        )
    }),
    ("KDE config file", "apply", || {
        lone_slot_fixture(
            "  system:\n    kdeConfig:\n      ~/kdeglobals:\n        General:\n          Name: v\n",
            "",
        )
    }),
    ("launch agent", "apply", || {
        lone_slot_fixture(
            "  system:\n    launchAgents:\n      - name: com.example.agent\n        program: /bin/true\n",
            "",
        )
    }),
    ("compliance watch path", "compliance", || {
        lone_slot_fixture(
            "",
            "  compliance:\n    enabled: true\n    scope:\n      watchPaths:\n        - ~/watched\n",
        )
    }),
    ("compliance export directory", "compliance export", || {
        lone_slot_fixture(
            "",
            "  compliance:\n    enabled: true\n    export:\n      path: ~/out\n",
        )
    }),
    ("no slot", "", || lone_slot_fixture("", "")),
];

/// Whether this host runs the configurator a [`LONE_SLOTS`] row declares, so
/// its refusal is asked: `systemdUnits` needs `systemctl`, and `launchAgents`
/// runs on macOS alone.
fn host_asks(slot: &str) -> bool {
    match slot {
        "systemd unit file" => cfgd_core::systemctl_available(),
        "launch agent" => cfg!(target_os = "macos"),
        _ => true,
    }
}

/// Run `args` with no home over a fresh `fixture`, with a closed store
/// already in the state dir when `with_store` is set.
fn run_homeless_row(fixture: HomelessFixture, args: &[String], with_store: bool) -> HomelessRun {
    let (_workspace, config_dir, root) = fixture();
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    if with_store {
        drop(cfgd_core::state::StateStore::open(&state.join("state.db")).unwrap());
    }
    let before = store_snapshot(&state).0;
    let managed = config_dir.path().join(LONE_MANAGED_TARGET);
    let managed_before = std::fs::read(&managed).ok();
    let mut cmd = cfgd_bin().unwrap();
    cmd.current_dir(config_dir.path())
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
        .env(cfgd_core::CFGD_STATE_DIR_ENV, &state)
        .env(cfgd_core::CFGD_CACHE_DIR_ENV, root.path().join("cache"))
        .env("EDITOR", "true")
        .env("VISUAL", "true")
        .stdin(std::process::Stdio::null())
        .arg("--config")
        .arg(config_dir.path().join("cfgd.yaml"))
        .args(["--yes", "-o", "json"])
        .args(args.iter().map(|arg| {
            arg.replace(
                HOMELESS_CONFIG_DIR,
                &cfgd_core::to_posix_string(config_dir.path()),
            )
        }));
    let out = assert_cmd::Command::from_std(cmd)
        .timeout(std::time::Duration::from_secs(120))
        .output()
        .unwrap();
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // The run's own verdict names the home: the `-o json` error envelope on
    // stdout, or a failure line on stderr. A payload that reports a home
    // failure as one leg of a run that did its other work (`sync`'s
    // `configResolutionError`) is no refusal.
    let names_home = |text: &str| {
        text.contains("no home directory found")
            || text.contains("cannot resolve home directory")
            || text.contains("home_unresolved")
    };
    let envelope = serde_json::from_slice::<serde_json::Value>(&out.stdout)
        .ok()
        .filter(|v| v.get("error").is_some())
        .map(|v| v.to_string());
    let refused = out.status.code().is_some_and(|code| code != 0)
        && (envelope.as_deref().is_some_and(names_home)
            || names_home(&String::from_utf8_lossy(&out.stderr)));
    HomelessRun {
        refused,
        code: out.status.code(),
        before,
        after: store_snapshot(&state).0,
        managed: [managed_before, std::fs::read(&managed).ok()],
        output,
    }
}

/// The refused runs of `results` that end any other way than a config error
/// exiting `3`, whichever path wanted the home.
fn misreported_refusals(results: &[(String, bool, HomelessRun)]) -> Vec<String> {
    results
        .iter()
        .filter(|(_, _, run)| run.refused)
        .filter(|(_, _, run)| run.code != Some(3) || run.output.contains("state error:"))
        .map(|(row, _, run)| format!("{row}: exit {:?}: {}", run.code, run.output))
        .collect()
}

/// A run refused for want of a home leaves the state store as it found it:
/// no `state.db` where there was none, and the bytes of one that existed
/// unchanged. The rows are every command path clap can run, plus the flag
/// variants that reach a store by another road (`--module`, `--scan`, a named
/// backup listing), each run once over no store and once over an existing
/// one, under one fixture declaring `~/` work in every slot a verb reads. A
/// new verb joins the population by being compiled; one the fixture cannot
/// drive is named in [`HOMELESS_STORE_SKIPS`] with its reason.
#[test]
fn every_verb_refused_for_no_home_leaves_the_state_store_as_it_found_it() {
    use clap::CommandFactory;
    let root = cfgd::Cli::command();
    let mut paths = Vec::new();
    runnable_paths(&root, &[], &mut paths);
    let names: Vec<String> = paths.iter().map(|p| p.join(" ")).collect();

    for (name, reason) in HOMELESS_STORE_SKIPS {
        assert!(
            !reason.trim().is_empty(),
            "{name}: a skip carries its reason"
        );
        assert!(
            names.contains(&name.to_string()),
            "{name}: the skip names a path the clap tree has no longer"
        );
    }
    for (name, _) in HOMELESS_STORE_ARGS {
        assert!(
            names.contains(&name.to_string()),
            "{name}: arguments for a path not in the clap tree"
        );
    }
    let skipped = |name: &str| HOMELESS_STORE_SKIPS.iter().any(|(n, _)| *n == name);
    let args_of = |name: &str| {
        HOMELESS_STORE_ARGS
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, args)| *args)
    };

    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut unrunnable = Vec::new();
    for (path, name) in paths.iter().zip(&names) {
        if skipped(name) {
            continue;
        }
        let needs_args = command_at(&root, path)
            .get_arguments()
            .any(|arg| arg.is_required_set());
        let extra = args_of(name);
        if needs_args && extra.is_none() {
            unrunnable.push(name.clone());
            continue;
        }
        let mut row = path.clone();
        row.extend(extra.unwrap_or_default().iter().map(|a| a.to_string()));
        rows.push(row);
    }
    assert!(
        unrunnable.is_empty(),
        "give these rows their required arguments in HOMELESS_STORE_ARGS, or a reason in \
         HOMELESS_STORE_SKIPS:\n{}",
        unrunnable.join("\n")
    );
    // A path scoped to one module reaches its store by another road, so every
    // path clap gives a `--module` runs scoped to each fixture module too, with
    // `--scan` where it takes one.
    let mut scoped = 0;
    for (path, name) in paths.iter().zip(&names) {
        let cmd = command_at(&root, path);
        let takes = |long: &str| cmd.get_arguments().any(|arg| arg.get_long() == Some(long));
        if skipped(name) || !takes("module") {
            continue;
        }
        for module in ["tools", "dots"] {
            let mut row = path.clone();
            row.extend(["--module".to_string(), module.to_string()]);
            if takes("scan") {
                let mut scan = row.clone();
                scan.push("--scan".to_string());
                rows.push(scan);
            }
            rows.push(row);
        }
        scoped += 1;
    }
    assert!(scoped >= 3, "only {scoped} paths take `--module`");
    // A flag that switches a verb into applying what it built (`--apply`,
    // `--apply-module`, `--apply-profile`) opens the store by the road the
    // plan takes, so every such flag clap gives runs as a row of its own. A
    // path that also takes `--from` reads the fixture's config through it.
    let mut apply_rows: Vec<String> = Vec::new();
    for (path, name) in paths.iter().zip(&names) {
        let cmd = command_at(&root, path);
        if skipped(name) {
            continue;
        }
        let mut base = path.clone();
        base.extend(
            args_of(name)
                .unwrap_or_default()
                .iter()
                .map(|a| a.to_string()),
        );
        if cmd
            .get_arguments()
            .any(|arg| arg.get_long() == Some("from"))
        {
            base.extend(["--from".to_string(), HOMELESS_CONFIG_DIR.to_string()]);
        }
        for arg in cmd.get_arguments() {
            let Some(long) = arg.get_long().filter(|long| long.starts_with("apply")) else {
                continue;
            };
            let mut row = base.clone();
            row.push(format!("--{long}"));
            if arg.get_action().takes_values() {
                let value = HOMELESS_APPLY_VALUES
                    .iter()
                    .find(|(noun, _)| long.ends_with(noun))
                    .map(|(_, value)| *value)
                    .unwrap_or_else(|| {
                        panic!("{name} --{long}: give it a fixture value in HOMELESS_APPLY_VALUES")
                    });
                row.push(value.to_string());
            }
            apply_rows.push(row.join(" "));
            rows.push(row);
        }
    }
    assert!(
        apply_rows.len() >= 4,
        "only {} apply rows: {apply_rows:?}",
        apply_rows.len()
    );
    for variant in [
        &["backup", "list", "notes"][..],
        &["backup", "list", "notes", "--snapshots"],
        &["backup", "run"],
        &["backup", "gc"],
        &["backup", "rollback"],
    ] {
        let path: Vec<String> = variant
            .iter()
            .take_while(|a| !a.starts_with('-') && *a != &"tools" && *a != &"notes")
            .map(|a| a.to_string())
            .collect();
        assert!(
            names.contains(&path.join(" ")),
            "{variant:?}: not in the clap tree"
        );
        rows.push(variant.iter().map(|a| a.to_string()).collect());
    }

    for bare in ["compliance", "compliance export"] {
        assert!(
            rows.iter().any(|row| row.join(" ") == bare),
            "`{bare}` is not a row"
        );
    }

    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
    let chunk = rows.len().div_ceil(threads);
    let results: Vec<(String, bool, HomelessRun)> = std::thread::scope(|scope| {
        rows.chunks(chunk)
            .map(|rows| {
                scope.spawn(move || {
                    let mut done = Vec::new();
                    for row in rows {
                        for with_store in [false, true] {
                            done.push((
                                row.join(" "),
                                with_store,
                                run_homeless_row(homeless_population_fixture, row, with_store),
                            ));
                        }
                    }
                    done
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .flat_map(|handle| handle.join().unwrap())
            .collect()
    });

    let misreported = misreported_refusals(&results);
    assert!(misreported.is_empty(), "{}", misreported.join("\n"));
    let refusals = results.iter().filter(|(_, _, run)| run.refused).count();
    // Every apply row plans over `~/` work, so one that is not refused never
    // reached its apply path and proves nothing about it.
    let unreached: Vec<String> = results
        .iter()
        .filter(|(row, _, run)| apply_rows.contains(row) && !run.refused)
        .map(|(row, with_store, run)| {
            let tail: String = run
                .output
                .lines()
                .rev()
                .take(4)
                .collect::<Vec<_>>()
                .join(" | ");
            format!("{row} (store: {with_store}): {tail}")
        })
        .collect();
    assert!(
        unreached.is_empty(),
        "these apply rows were not refused for the home:\n{}",
        unreached.join("\n")
    );
    assert!(
        refusals >= 20,
        "only {refusals} runs were refused for the home, so the fixture reaches no home work"
    );
    let changed: Vec<String> = results
        .iter()
        .filter(|(_, _, run)| run.refused && run.before != run.after)
        .map(|(row, with_store, run)| {
            let store = if *with_store {
                "existing store"
            } else {
                "no store"
            };
            let tail: String = run
                .output
                .lines()
                .rev()
                .take(4)
                .collect::<Vec<_>>()
                .join(" | ");
            format!("{row} ({store}): {tail}")
        })
        .collect();
    assert!(
        changed.is_empty(),
        "a run refused for the home changed the state store:\n{}",
        changed.join("\n")
    );
}

/// A run refused for want of a home leaves the state store as it found it
/// and runs no action when the refusal comes from ONE `~/` slot, so each
/// slot's own road to the store is exercised where no other slot refuses
/// first. Each fixture in [`LONE_SLOTS`] runs every verb that reads it, over
/// no store and over an existing one, and the verb each row names is asserted
/// refused, so the pin cannot pass by never reaching the slot. The rows are
/// the slots of [`HOME_REFUSAL_SLOTS`], which the `expand_tilde` walk derives
/// from every production expansion, so a new slot fails here until it has a
/// row.
///
/// [`HOME_REFUSAL_SLOTS`]: cfgd_core::reconciler::HOME_REFUSAL_SLOTS
#[test]
fn every_lone_home_slot_refusal_leaves_the_state_store_as_it_found_it() {
    use cfgd_core::reconciler::HomeQuestioner;
    const VERBS: &[&[&str]] = &[
        &["apply"],
        &["plan"],
        &["diff"],
        &["status", "--scan"],
        &["verify"],
        &["compliance"],
        &["compliance", "export"],
        &["backup", "run"],
        &["diff", "--module", "plain"],
        &["status", "--module", "plain", "--scan"],
    ];
    // The module verbs fold the env file's `PATH` line against the home on
    // every chain, so every row refuses them.
    const MODULE_VERBS: &[&str] = &["diff --module plain", "status --module plain --scan"];
    let slot_of = |name: &str| name.split(" (").next().unwrap_or(name).to_string();
    let mut questioner_of = std::collections::BTreeMap::new();
    for (role, slot, questioner) in cfgd_core::reconciler::HOME_REFUSAL_SLOTS {
        let first = *questioner_of.entry(slot.to_string()).or_insert(*questioner);
        assert_eq!(
            first, *questioner,
            "every role filling the slot `{slot}` is asked by one questioner (`{role}`)"
        );
    }
    let rows: std::collections::BTreeSet<String> = LONE_SLOTS
        .iter()
        .map(|(name, _, _)| slot_of(name))
        .filter(|slot| slot != "no slot")
        .collect();
    assert_eq!(
        rows,
        questioner_of.keys().cloned().collect(),
        "LONE_SLOTS holds a row for exactly the slots HOME_REFUSAL_SLOTS names"
    );
    // Each row's verbs are its questioner's: `unresolved_home_refusal` is
    // asked by `apply` and `plan` alike, the compliance check by the
    // `compliance` verb that reads the slot.
    let mut must_refuse = Vec::new();
    for (name, verb, _) in LONE_SLOTS {
        let Some(questioner) = questioner_of.get(&slot_of(name)) else {
            continue;
        };
        let own: Vec<&str> = match questioner {
            HomeQuestioner::UnresolvedHomeRefusal => vec!["apply", "plan"],
            HomeQuestioner::Compliance => vec![*verb],
        };
        assert!(
            own.contains(verb)
                && (*questioner != HomeQuestioner::Compliance || verb.starts_with("compliance")),
            "the `{name}` row names `{verb}`, a verb its questioner {questioner:?} does not ask"
        );
        if host_asks(&slot_of(name)) {
            must_refuse.extend(
                own.into_iter()
                    .chain(MODULE_VERBS.iter().copied())
                    .map(|verb| format!("{name}: {verb}")),
            );
        }
    }
    let jobs: Vec<(&str, HomelessFixture, Vec<String>)> = LONE_SLOTS
        .iter()
        .flat_map(|(slot, _, fixture)| {
            VERBS.iter().map(move |verb| {
                (
                    *slot,
                    *fixture,
                    verb.iter().map(|a| a.to_string()).collect(),
                )
            })
        })
        .collect();
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
    let chunk = jobs.len().div_ceil(threads);
    let results: Vec<(String, bool, HomelessRun)> = std::thread::scope(|scope| {
        jobs.chunks(chunk)
            .map(|jobs| {
                scope.spawn(move || {
                    let mut done = Vec::new();
                    for (slot, fixture, row) in jobs {
                        for with_store in [false, true] {
                            done.push((
                                format!("{slot}: {}", row.join(" ")),
                                with_store,
                                run_homeless_row(*fixture, row, with_store),
                            ));
                        }
                    }
                    done
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .flat_map(|handle| handle.join().unwrap())
            .collect()
    });
    let misreported = misreported_refusals(&results);
    assert!(misreported.is_empty(), "{}", misreported.join("\n"));
    let describe = |row: &str, with_store: bool, run: &HomelessRun| {
        let tail: String = run
            .output
            .lines()
            .rev()
            .take(4)
            .collect::<Vec<_>>()
            .join(" | ");
        format!("{row} (existing store: {with_store}): {tail}")
    };
    // A row that must refuse is judged on all three facts whether or not its
    // output names the home: an action that failed at run time for the home
    // names it too, and only an untouched store and managed file tell that
    // run apart from a refusal before any action ran.
    let mut failures = Vec::new();
    for (row, with_store, run) in &results {
        let must = must_refuse.contains(row);
        if must && !run.refused {
            failures.push(format!(
                "never reached the slot it exists for: {}",
                describe(row, *with_store, run)
            ));
        }
        if !(must || run.refused) {
            continue;
        }
        if run.before != run.after {
            failures.push(format!(
                "changed the state store: {}",
                describe(row, *with_store, run)
            ));
        }
        if run.managed[0].as_deref() != Some(LONE_MANAGED_BYTES.as_bytes())
            || run.managed[0] != run.managed[1]
        {
            failures.push(format!(
                "ran an action, rewriting {LONE_MANAGED_TARGET}: {}",
                describe(row, *with_store, run)
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "a homeless run over one slot did not refuse before any action ran:\n{}",
        failures.join("\n")
    );
}

/// A command that would ask for values says which arguments supply them, and leaves
/// nothing half made.
#[test]
fn a_create_with_no_values_and_nobody_to_ask_names_the_arguments() {
    let dir = tempfile::tempdir().unwrap();
    for (args, argument, made) in [
        (
            ["module", "create", "m"].as_slice(),
            "--package",
            "modules/m",
        ),
        (&["profile", "create", "p"], "--inherit", "profiles/p.yaml"),
        (&["source", "create"], "[NAME]", "cfgd-source.yaml"),
    ] {
        let v = json_refusal(dir.path(), args);
        assert_eq!(v["error"], "missing_argument", "{args:?}: {v}");
        assert!(
            v["hint"].as_str().is_some_and(|h| h.contains(argument)),
            "{args:?}: {v}"
        );
        assert!(!dir.path().join(made).exists(), "{args:?}");
    }
}

/// `source add` cannot choose between two profiles, so it names them, where the
/// one to subscribe to is given, and subscribes to nothing.
#[test]
fn source_add_with_two_profiles_and_nobody_to_ask_names_them() {
    let (workspace, config_dir, state) = cfgd_test_fixtures::local_source_setup("", |workspace| {
        let profiles = workspace.join("acme-src/profiles");
        std::fs::create_dir_all(&profiles).unwrap();
        let named = |name: &str| {
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: {name}\nspec: {{}}\n"
            )
        };
        std::fs::write(profiles.join("laptop.yaml"), named("laptop")).unwrap();
        (
            "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: acme\nspec:\n  provides:\n    profiles: [default, laptop]\n".to_string(),
            named("default"),
        )
    });
    let config = config_dir.path().join("cfgd.yaml");
    std::fs::write(
        &config,
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec:\n  profile: default\n",
    )
    .unwrap();
    let url = cfgd_core::test_helpers::file_url(&workspace.path().join("acme-source.git"));
    let add = |more: &[&str]| {
        cfgd_bin()
            .unwrap()
            .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
            .arg("--config")
            .arg(&config)
            .arg("--state-dir")
            .arg(state.path())
            .arg("--cache-dir")
            .arg(state.path().join("cache"))
            .args(["source", "add", &url, "--yes"])
            .args(more)
            .output()
            .unwrap()
    };

    let out = add(&["-o", "json"]);
    let v = parse_single_json(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(v["error"], "missing_argument", "{v}");
    assert_eq!(
        v["available"],
        serde_json::json!(["default", "laptop"]),
        "{v}"
    );
    let out = add(&[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("choose from: default, laptop"), "{stderr}");
    assert!(stderr.contains("--source-profile <name>"), "{stderr}");
    let written = std::fs::read_to_string(&config).unwrap();
    assert!(!written.contains("sources:"), "{written}");

    let out = add(&["--source-profile", "laptop", "-o", "json"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    let v = parse_single_json(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(v["name"], "acme-source", "{v}");
}

/// `init --apply` finds two profiles and nobody to pick one after the
/// configuration is in place, so the same command with `--apply-profile`
/// carries on from there.
#[test]
fn init_refused_for_want_of_a_profile_finishes_once_one_is_named() {
    let from = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(from.path().join("profiles")).unwrap();
    std::fs::create_dir_all(from.path().join("files")).unwrap();
    std::fs::write(from.path().join("files/note"), "from work").unwrap();
    let home = tempfile::tempdir().unwrap();
    let note = home.path().join("note");
    std::fs::write(
        from.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec: {}\n",
    )
    .unwrap();
    for (name, spec) in [
        ("home", " {}".to_string()),
        (
            "work",
            format!(
                "\n  files:\n    managed:\n      - source: files/note\n        target: '{}'\n        strategy: Copy",
                cfgd_core::to_posix_string(&note)
            ),
        ),
    ] {
        std::fs::write(
            from.path().join(format!("profiles/{name}.yaml")),
            format!("apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: {name}\nspec:{spec}\n"),
        )
        .unwrap();
    }
    for args in [
        &["init", "-q"][..],
        &["add", "-A"],
        &["commit", "-q", "-m", "one"],
    ] {
        fixture_git(from.path(), args);
    }
    let work = tempfile::tempdir().unwrap();
    let target = work.path().join("config");
    let init = |more: &[&str]| {
        cfgd_bin()
            .unwrap()
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .arg("--state-dir")
            .arg(work.path().join("state"))
            .arg("init")
            .arg(&target)
            .arg("--from")
            .arg(from.path())
            .args(["--apply", "--yes"])
            .args(more)
            .output()
            .unwrap()
    };

    let out = init(&[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("choose from: home, work"), "{stderr}");
    assert!(stderr.contains("--apply-profile <name>"), "{stderr}");
    assert!(target.join("cfgd.yaml").exists(), "{stderr}");
    assert!(!note.exists(), "{stderr}");

    let out = init(&["--apply-profile", "work"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert_eq!(
        cfgd_core::normalize_line_endings(&std::fs::read_to_string(&note).unwrap()),
        "from work",
        "{stderr}"
    );
}

/// A checkout on no branch has nothing to move, so both commands that pull it say
/// how to get on one, and fail.
#[test]
fn a_pull_of_a_detached_checkout_names_the_branch_switch_and_fails() {
    let root = tempfile::tempdir().unwrap();
    let (upstream, config) = (root.path().join("upstream"), root.path().join("config"));
    let git = fixture_git;
    std::fs::create_dir(&upstream).unwrap();
    create_valid_config(&upstream);
    git(&upstream, &["init", "-q"]);
    git(&upstream, &["add", "-A"]);
    git(&upstream, &["commit", "-q", "-m", "one"]);
    let (from, to) = (upstream.to_str().unwrap(), config.to_str().unwrap());
    git(root.path(), &["clone", "-q", from, to]);
    std::fs::write(upstream.join("note"), "newer").unwrap();
    git(&upstream, &["add", "-A"]);
    git(&upstream, &["commit", "-q", "-m", "two"]);
    git(&config, &["checkout", "-q", "--detach", "HEAD", "--"]);

    for verb in ["pull", "sync"] {
        let run = || {
            cfgd_bin()
                .unwrap()
                .arg("--config")
                .arg(config.join("cfgd.yaml"))
                .arg("--state-dir")
                .arg(root.path().join("state"))
                .arg(verb)
                .output()
                .unwrap()
        };
        let out = run();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{verb}: {stderr}");
        assert!(stderr.contains("HEAD is detached"), "{verb}: {stderr}");
        assert!(stderr.contains("git switch <branch>"), "{verb}: {stderr}");
        assert!(stderr.contains(&format!("cfgd {verb}")), "{verb}: {stderr}");
        assert!(!config.join("note").exists(), "{verb}: {stderr}");
    }
    git(&config, &["switch", "-q", "-"]);
    let out = cfgd_bin()
        .unwrap()
        .arg("--config")
        .arg(config.join("cfgd.yaml"))
        .arg("pull")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(config.join("note").exists(), "{stderr}");
}

/// An edit that leaves the file invalid cannot be offered again when nobody is
/// there to answer, so the refusal names the file and leaves it as saved.
#[cfg(unix)]
#[test]
fn an_edit_saved_with_errors_and_nobody_to_ask_names_the_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let editor = dir.path().join("break-it.sh");
    std::fs::write(&editor, "#!/bin/sh\nprintf 'kind: [' > \"$1\"\n").unwrap();
    std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755)).unwrap();
    for (args, file) in [
        (["profile", "edit", "p"].as_slice(), "profiles/p.yaml"),
        (&["module", "edit", "m"], "modules/m/module.yaml"),
        (&["source", "edit"], "cfgd-source.yaml"),
        (&["config", "edit"], "cfgd.yaml"),
    ] {
        create_valid_config(dir.path());
        let path = dir.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        if !path.exists() {
            std::fs::write(&path, "kind: Any\n").unwrap();
        }
        let out = cfgd_bin()
            .unwrap()
            .current_dir(dir.path())
            .env("EDITOR", &editor)
            .env_remove("VISUAL")
            .args(args)
            .arg("--config")
            .arg(dir.path().join("cfgd.yaml"))
            .args(["-o", "json"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        let v = parse_single_json(&String::from_utf8_lossy(&out.stdout));
        assert_eq!(v["error"], "edit_failed", "{args:?}: {v}");
        let named = v["path"].as_str().unwrap_or_default();
        assert!(named.ends_with(file), "{args:?}: {v}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "kind: [");
    }
}

/// Ctrl-C at a question a module's removal asks stops the command there: the
/// files stay with their records, and the same command run again finishes.
#[cfg(unix)]
#[test]
fn an_interrupted_removal_question_stops_the_command_and_a_second_run_finishes() {
    for (prompt, applied) in [("Remove deployed files?", true), ("Restore backup", false)] {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("cfg");
        create_valid_config(&dir);
        std::fs::write(
            dir.join("profiles/base.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec:\n  modules:\n    - note\n",
        )
        .unwrap();
        let module = dir.join("modules/note");
        std::fs::create_dir_all(&module).unwrap();
        std::fs::write(module.join("note"), "the module's\n").unwrap();
        std::fs::write(
            module.join("module.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: note\nspec:\n  files:\n    - source: note\n      target: ~/note\n",
        )
        .unwrap();
        let state = home.path().join("state");
        let run = |args: &[&str]| {
            let mut cmd = cfgd_bin().unwrap();
            cmd.env("HOME", home.path())
                .env(cfgd_core::CFGD_STATE_DIR_ENV, &state)
                .args(["--migration-policy", "ignore", "--config"])
                .arg(dir.join("cfgd.yaml"))
                .args(args);
            cmd
        };
        let (target, copy) = (
            home.path().join("note"),
            home.path().join("note.cfgd-backup"),
        );
        if applied {
            let out = run(&["apply", "--yes"]).output().unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(target.exists(), "the apply deployed the file");
        } else {
            std::fs::write(&copy, "the user's\n").unwrap();
        }
        let removal = ["profile", "update", "base", "--module", "-note"];

        let (code, text) = run_on_a_terminal(run(&removal), prompt, b"\x03");

        assert!(text.contains(prompt), "{prompt}: never asked: {text}");
        assert_eq!(code, Some(1), "{prompt}: {text}");
        assert!(!text.contains("not approved"), "{prompt}: {text}");
        assert_eq!(
            (target.exists(), copy.exists()),
            (applied, !applied),
            "{prompt}: {text}"
        );

        let out = run(&removal).arg("--yes").output().unwrap();
        let printed = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{prompt}: {printed}");
        assert_eq!(
            (target.exists(), copy.exists()),
            (!applied, false),
            "{prompt}: {printed}"
        );
    }
}

/// Run `cmd` on a terminal and press Ctrl-C at `prompt`, which ends it with
/// exit 1. Returns everything it wrote.
#[cfg(unix)]
fn interrupt_at(cmd: std::process::Command, prompt: &str) -> String {
    let (code, text) = run_on_a_terminal(cmd, prompt, b"\x03");
    assert!(text.contains(prompt), "`{prompt}` was never asked: {text}");
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("interrupted by the user"), "{text}");
    text
}

/// Ctrl-C at the migration question ends the command before its verb runs. It
/// is recorded as no answer, so the next run asks again.
#[cfg(unix)]
#[test]
fn an_interrupted_migration_question_stops_the_command_and_is_asked_again() {
    for has_home in [true, false] {
        for store in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            create_valid_config(dir.path());
            let config = dir.path().join("cfgd.yaml");
            let document = std::fs::read(&config).unwrap();
            let state = tempfile::tempdir().unwrap();
            let db = state.path().join("state.db");
            if store {
                drop(cfgd_core::state::StateStore::open(&db).unwrap());
            }
            for run in 1..=2 {
                let mut cmd = cfgd_bin().unwrap();
                if !has_home {
                    cmd.env_remove("HOME").env_remove("USERPROFILE");
                }
                cmd.env(cfgd_core::CFGD_STATE_DIR_ENV, state.path())
                    .arg("--config")
                    .arg(&config)
                    .arg("log");
                let text = interrupt_at(cmd, MIGRATION_PROMPT);
                let case = format!("home {has_home}, store {store}, run {run}: {text}");
                assert!(!text.contains("Apply History"), "{case}");
                assert_eq!(std::fs::read(&config).unwrap(), document, "{case}");
                assert_eq!(db.exists(), store, "{case}");
            }
        }
    }
}

/// Ctrl-C at the question `cfgd init` asks about a config it found.
#[cfg(unix)]
#[test]
fn an_interrupted_migration_question_stops_init() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let mut cmd = cfgd_bin().unwrap();
    cmd.arg("init").arg(dir.path());
    interrupt_at(cmd, MIGRATION_PROMPT);
}

/// Ctrl-C at an apply's own question is an error, where a no exits 0.
#[cfg(unix)]
#[test]
fn an_interrupted_apply_question_exits_1_and_applies_nothing() {
    for (answer, exit) in [(&b"\x03"[..], 1), (b"n\r", 0)] {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("cfg");
        create_valid_config(&dir);
        std::fs::write(dir.join("note"), "the profile's\n").unwrap();
        std::fs::write(
            dir.join("profiles/base.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec:\n  files:\n    managed:\n      - source: note\n        target: ~/note\n",
        )
        .unwrap();
        let mut cmd = cfgd_bin().unwrap();
        cmd.env("HOME", home.path())
            .args(["--migration-policy", "ignore", "--config"])
            .arg(dir.join("cfgd.yaml"))
            .arg("apply");
        let (code, text) = run_on_a_terminal(cmd, "Apply these changes?", answer);
        assert!(text.contains("Apply these changes?"), "{text}");
        assert_eq!(code, Some(exit), "{text}");
        assert_eq!(text.contains("Aborted"), exit == 0, "{text}");
        assert!(!home.path().join("note").exists(), "{text}");
    }
}

/// Ctrl-C at the update question ends the command before its verb runs, and the
/// check counts as not made, so the next command asks again.
#[cfg(unix)]
#[test]
fn an_interrupted_update_question_stops_the_command_and_is_asked_again() {
    let mut releases = mockito::Server::new();
    releases
        .mock("GET", mockito::Matcher::Any)
        .with_body(r#"[{"tag_name": "v99.0.0", "assets": []}]"#)
        .create();
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    for _ in 1..=2 {
        let mut cmd = cfgd_bin().unwrap();
        cmd.env_remove(cfgd_core::CFGD_NO_UPDATE_CHECK_ENV)
            .env(cfgd_core::CFGD_GITHUB_API_BASE_ENV, releases.url())
            .args(["--migration-policy", "ignore", "--update-policy", "prompt"])
            .arg("--config")
            .arg(dir.path().join("cfgd.yaml"))
            .arg("log");
        let text = interrupt_at(cmd, "Install now?");
        assert!(!text.contains("Apply History"), "{text}");
        assert!(!text.contains("cfgd upgrade"), "{text}");
    }
}

/// Ctrl-C at a source's permission question ends the command, and the next run
/// asks again.
#[cfg(unix)]
#[test]
fn an_interrupted_permission_question_stops_the_command_and_is_asked_again() {
    for verb in [&["sync"][..], &["source", "update"]] {
        let (_workspace, config_dir, state_dir, _branch) =
            cfgd_test_fixtures::permission_change_source_setup();
        for _ in 1..=2 {
            let mut cmd = cfgd_bin().unwrap();
            cmd.env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
                .env(cfgd_core::CFGD_STATE_DIR_ENV, state_dir.path())
                .env(cfgd_core::CFGD_CACHE_DIR_ENV, state_dir.path())
                .args(["--migration-policy", "ignore", "--config"])
                .arg(config_dir.path().join("cfgd.yaml"))
                .args(verb);
            let text = interrupt_at(cmd, "Accept permission changes?");
            assert!(!text.contains("prompt cancelled"), "{verb:?}: {text}");
        }
        assert!(
            !config_dir.path().join("sources.lock").exists(),
            "{verb:?}: nothing was approved"
        );
    }
}

/// Ctrl-C at the question about installing a manager another way ends the
/// command as interrupted. A no is what reads as declined.
#[cfg(unix)]
#[test]
fn an_interrupted_provision_question_is_not_reported_as_declined() {
    for (answer, says, never) in [
        (&b"\x03"[..], "interrupted by the user", "was declined"),
        (b"n\r", "was declined", "interrupted by the user"),
    ] {
        for verb in ["plan", "apply"] {
            let dir = tempfile::tempdir().unwrap();
            create_valid_config(dir.path());
            std::fs::write(
                dir.path().join("profiles/base.yaml"),
                "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: base\nspec:\n  modules: [rust]\n",
            )
            .unwrap();
            let module = dir.path().join("modules/rust");
            std::fs::create_dir_all(&module).unwrap();
            std::fs::write(
                module.join("module.yaml"),
                "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: rust\nspec:\n  packages:\n    - name: cargo\n      minVersion: \"1.85\"\n      prefer: [brew]\n",
            )
            .unwrap();
            let brew = dir.path().join("brew");
            std::fs::write(
                &brew,
                "#!/bin/sh\ncase \"$1\" in\n  info) echo '{\"formulae\":[{\"versions\":{\"stable\":\"1.75.0\"}}]}' ;;\n  --version) echo 'Homebrew 4.0.0' ;;\nesac\n",
            )
            .unwrap();
            cfgd_core::set_file_permissions(&brew, 0o755).unwrap();
            let mut cmd = cfgd_bin().unwrap();
            cmd.env(cfgd::seams::BREW_BIN_ENV, &brew)
                .args(["--migration-policy", "ignore", "--config"])
                .arg(dir.path().join("cfgd.yaml"))
                .arg(verb);
            let (code, text) = run_on_a_terminal(cmd, "Provision cargo via", answer);
            assert_eq!(code, Some(1), "{verb}: {text}");
            assert!(text.contains(says), "{verb}: {text}");
            assert!(!text.contains(never), "{verb}: {text}");
        }
    }
}

/// With no home, a default config directory left as `~/.config/cfgd` would put
/// the age key in a directory named `~` under the working directory.
#[test]
fn secret_init_with_no_home_writes_nothing_under_the_working_directory() {
    let dir = tempfile::tempdir().unwrap();
    create_valid_config(dir.path());
    let cwd = tempfile::tempdir().unwrap();
    let default = {
        let _home = cfgd_core::with_no_test_home_guard();
        let _xdg = cfgd_core::with_test_dir_env("XDG_CONFIG_HOME", None);
        let _unit = cfgd_core::with_test_dir_env("CONFIGURATION_DIRECTORY", None);
        cfgd_core::default_config_dir_spelling(cfgd_core::Scope::User)
    };
    let out = cfgd_bin()
        .unwrap()
        .current_dir(cwd.path())
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("CONFIGURATION_DIRECTORY")
        .arg("--config")
        .arg(dir.path().join("cfgd.yaml"))
        .args(["secret", "init"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    let refusal = cfgd_core::errors::ConfigError::PathHomeUnresolved {
        role: "config directory",
        path: default,
    };
    assert!(stderr.contains(&refusal.to_string()), "{stderr}");
    assert_eq!(std::fs::read_dir(cwd.path()).unwrap().count(), 0);
}

/// Ctrl-C at the question about a legacy `~/.config/cfgd` moves and pins
/// nothing, and the next run asks again.
#[cfg(unix)]
#[test]
#[cfg_attr(
    not(target_os = "macos"),
    ignore = "only macOS moves its config directory"
)]
fn an_interrupted_config_move_question_stops_the_command_and_is_asked_again() {
    let home = tempfile::tempdir().unwrap();
    let legacy = home.path().join(".config/cfgd");
    create_valid_config(&legacy);
    for _ in 1..=2 {
        let mut cmd = cfgd_bin().unwrap();
        cmd.env("HOME", home.path())
            .env_remove("XDG_CONFIG_HOME")
            .args(["--migration-policy", "ignore", "log"]);
        let text = interrupt_at(cmd, "Move it to");
        assert!(!text.contains("Apply History"), "{text}");
        assert!(legacy.join("cfgd.yaml").exists(), "{text}");
        assert!(
            !home
                .path()
                .join("Library/Application Support/cfgd/cfgd.yaml")
                .exists()
        );
    }
}

/// The commands whose `--module` edits the list of modules a profile document
/// names, each with why these tests of the commands that act on one module
/// leave it out.
const MODULE_LIST_EDITORS: &[(&str, &str)] = &[
    ("profile create", "writes a profile and reads no config"),
    (
        "profile update",
        "saves the profile document it names, whatever the module it adds then needs",
    ),
];

/// The commands that act on the module `--module` names and run on with no
/// config file: what they do needs only the module's own directory. Each with
/// the flag of its own, if any, that asks for a config again.
const RUNS_WITH_NO_CONFIG: &[(&str, Option<&str>)] = &[
    ("apply", Some("--with-profile")),
    ("plan", Some("--with-profile")),
    ("status", None),
];

/// Every file and directory under `dir`, each file with its bytes.
fn everything_under(dir: &std::path::Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let bytes = if path.is_dir() {
            found.extend(everything_under(&path));
            Vec::new()
        } else {
            std::fs::read(&path).unwrap()
        };
        found.push((path, bytes));
    }
    found.sort();
    found
}

/// One run of a command that acts on the module `--module` names.
struct ModuleRun {
    path: String,
    flag: Option<String>,
    /// What was run, how it ended and what it said, for a failure message.
    shown: String,
    code: Option<i32>,
    /// Whether the home or the config directory holds anything else than before.
    wrote: bool,
}

/// Run every command that takes `--module`, [`MODULE_LIST_EDITORS`] aside,
/// against a config directory holding `config` as its `cfgd.yaml`, or no such
/// file. Each runs bare and with each on/off flag of its own, because `--scan`
/// or `--dry-run` takes another road.
fn run_every_module_verb(config: Option<&str>) -> Vec<ModuleRun> {
    use clap::CommandFactory;
    let cli = cfgd::Cli::command();
    let mut paths = Vec::new();
    runnable_paths(&cli, &[], &mut paths);
    let takes_module = |path: &&Vec<String>| {
        command_at(&cli, path)
            .get_arguments()
            .any(|arg| arg.get_long() == Some("module"))
    };
    let (editors, verbs): (Vec<_>, Vec<_>) = paths.iter().filter(takes_module).partition(|path| {
        MODULE_LIST_EDITORS
            .iter()
            .any(|(name, _)| *name == path.join(" "))
    });
    assert_eq!(
        editors.len(),
        MODULE_LIST_EDITORS.len(),
        "a command listed as an editor takes no `--module`"
    );
    assert!(verbs.len() >= 5, "found only {verbs:?}");

    let mut runs = Vec::new();
    for path in verbs {
        let flags = command_at(&cli, path)
            .get_arguments()
            // A hidden flag is a retired one, which only says what replaced it.
            .filter(|arg| matches!(arg.get_action(), clap::ArgAction::SetTrue))
            .filter(|arg| !arg.is_hide_set())
            .filter_map(|arg| arg.get_long())
            .map(|long| Some(format!("--{long}")));
        for flag in std::iter::once(None).chain(flags) {
            let root = tempfile::tempdir().unwrap();
            let config_dir = root.path().join("config");
            std::fs::create_dir(root.path().join("home")).unwrap();
            let module = config_dir.join("modules/m");
            std::fs::create_dir_all(&module).unwrap();
            std::fs::write(
                module.join("module.yaml"),
                "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: m\nspec: {}\n",
            )
            .unwrap();
            if let Some(text) = config {
                std::fs::write(config_dir.join("cfgd.yaml"), text).unwrap();
            }
            let mut command = cfgd_bin().unwrap();
            for (var, place) in cfgd_binary::isolated_env::ISOLATED_ENV {
                command.env(var, root.path().join(place));
            }
            command
                .args(path)
                .args(["--module", "m"])
                .args(&flag)
                .args(["--yes", "--config"])
                .arg(config_dir.join("cfgd.yaml"))
                .stdin(std::process::Stdio::null());
            let before = everything_under(root.path());

            let out = command.output().unwrap();

            let after = everything_under(root.path());
            let left: Vec<_> = after.iter().map(|(path, _)| path).collect();
            runs.push(ModuleRun {
                path: path.join(" "),
                flag: flag.clone(),
                shown: format!(
                    "{path:?} {flag:?}: exit {:?}, left {left:?}\n{}",
                    out.status.code(),
                    String::from_utf8_lossy(&out.stderr)
                ),
                code: out.status.code(),
                wrote: before != after,
            });
        }
    }
    runs
}

/// A config that does not parse ends every command that acts on one module with
/// exit code 4 and nothing written to the home or beside the config.
#[test]
fn every_verb_given_a_module_stops_on_a_config_that_does_not_parse_and_writes_nothing() {
    let wrong: Vec<String> = run_every_module_verb(Some("spec: [unclosed\n"))
        .into_iter()
        .filter(|run| run.code != Some(4) || run.wrote)
        .map(|run| run.shown)
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// With no config file a command that acts on one module either runs on
/// ([`RUNS_WITH_NO_CONFIG`]) or fails having written nothing.
#[test]
fn every_verb_given_a_module_and_no_config_file_runs_on_or_writes_nothing() {
    let runs = run_every_module_verb(None);
    let wrong: Vec<&str> = runs
        .iter()
        .filter(|run| {
            let runs_on = RUNS_WITH_NO_CONFIG.iter().any(|(name, asks)| {
                run.path == *name && (run.flag.is_none() || run.flag.as_deref() != *asks)
            });
            if runs_on {
                run.code != Some(0)
            } else {
                run.code != Some(3) || run.wrote
            }
        })
        .map(|run| run.shown.as_str())
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    for (name, asks) in RUNS_WITH_NO_CONFIG {
        let ran = |flag: Option<&str>| {
            runs.iter()
                .any(|run| run.path == *name && run.flag.as_deref() == flag)
        };
        assert!(ran(None) && ran(*asks), "{name} {asks:?}");
    }
}

/// A command refused over its own arguments or a subject that does not exist.
struct RefusedRow {
    args: &'static [&'static str],
    /// What the row changes in the fixture's config directory.
    prepare: fn(&std::path::Path),
    /// The `-o json` error kind, `None` for a report that names the missing
    /// subject and exits 0.
    kind: Option<&'static str>,
    code: i32,
}

/// Stands in a row's arguments for the fixture's config directory.
const REFUSED_CONFIG_DIR: &str = "{config-dir}";

const REFUSED_WITH_NO_STORE: &[RefusedRow] = &[
    RefusedRow {
        args: &["apply", "--module", "nope"],
        prepare: |_| {},
        kind: Some("module"),
        code: 6,
    },
    RefusedRow {
        args: &["apply", "--plan", "{config-dir}/absent.json"],
        prepare: |_| {},
        kind: Some("not_found"),
        code: 1,
    },
    RefusedRow {
        args: &["apply", "--plan", "{config-dir}/plan.json"],
        prepare: leave_a_stale_plan,
        kind: Some("stale"),
        code: 1,
    },
    RefusedRow {
        args: &["apply", "--phase", "bootstrap.nope"],
        prepare: |_| {},
        kind: Some("invalid_argument"),
        code: 1,
    },
    RefusedRow {
        args: &["rollback", "99"],
        prepare: |_| {},
        kind: Some("not_found"),
        code: 6,
    },
    RefusedRow {
        args: &["log", "--show-output", "99"],
        prepare: |_| {},
        kind: Some("not_found"),
        code: 6,
    },
    RefusedRow {
        args: &["compliance", "history", "--since", "bogus"],
        prepare: |_| {},
        kind: Some("invalid_argument"),
        code: 1,
    },
    RefusedRow {
        args: &["compliance", "diff", "98", "99"],
        prepare: |_| {},
        kind: Some("not_found"),
        code: 1,
    },
    RefusedRow {
        args: &["source", "update", "nope"],
        prepare: subscribe_to_an_absent_repository,
        kind: Some("not_found"),
        code: 6,
    },
    RefusedRow {
        args: &[
            "source",
            "replace",
            "acme",
            "file:///cfgd-no-such-repository",
        ],
        prepare: |dir| {
            subscribe_to_an_absent_repository(dir);
            // Where the fetch stages its clone.
            std::fs::create_dir_all(dir.parent().unwrap().join("home/.cache/cfgd/sources"))
                .unwrap();
        },
        kind: Some("load_failed"),
        code: 1,
    },
    RefusedRow {
        args: &["decide", "accept", "--all"],
        prepare: break_the_config,
        kind: Some("config"),
        code: 4,
    },
    RefusedRow {
        args: &["decide", "reject", "--source", "acme"],
        prepare: break_the_config,
        kind: Some("config"),
        code: 4,
    },
    RefusedRow {
        args: &["decide", "accept", "packages.brew.jq"],
        prepare: break_the_config,
        kind: Some("config"),
        code: 4,
    },
    RefusedRow {
        args: &["module", "delete", "m"],
        prepare: |dir| {
            std::fs::write(
                dir.join("modules.lock"),
                "modules:\n  - name: m\n    url: https://example.invalid/m.git\n    pinnedRef: v1\n    commit: abc\n    integrity: sha256:abc\n",
            )
            .unwrap();
            std::fs::remove_dir_all(dir.join("modules/m")).unwrap();
        },
        kind: Some("in_use"),
        code: 1,
    },
    RefusedRow {
        args: &["module", "delete", "broken"],
        prepare: |dir| {
            std::fs::create_dir(dir.join("modules/broken")).unwrap();
            std::fs::write(dir.join("modules/broken/module.yaml"), "spec: [unclosed\n").unwrap();
        },
        kind: Some("module_unreadable"),
        code: 4,
    },
    RefusedRow {
        args: &[
            "profile",
            "update",
            "default",
            "--module=-m",
            "--inherit",
            "nope",
        ],
        prepare: |_| {},
        kind: Some("parent_not_found"),
        code: 1,
    },
    RefusedRow {
        args: &["backup", "run", "nope"],
        prepare: |_| {},
        kind: Some("not_found"),
        code: 6,
    },
    RefusedRow {
        args: &["backup", "restore", "nope"],
        prepare: |_| {},
        kind: Some("not_found"),
        code: 6,
    },
    RefusedRow {
        args: &["backup", "rollback", "nope"],
        prepare: |_| {},
        kind: Some("not_found"),
        code: 6,
    },
    RefusedRow {
        args: &["backup", "gc", "nope"],
        prepare: |_| {},
        kind: Some("not_found"),
        code: 6,
    },
    RefusedRow {
        args: &["backup", "restore", "notes"],
        prepare: |_| {},
        kind: Some("no_snapshots"),
        code: 6,
    },
    RefusedRow {
        args: &["backup", "rollback", "notes"],
        prepare: |_| {},
        kind: Some("no_rollback_copy"),
        code: 6,
    },
    RefusedRow {
        args: &["diff", "--module", "nope"],
        prepare: |_| {},
        kind: None,
        code: 0,
    },
    RefusedRow {
        args: &["verify", "--module", "nope"],
        prepare: |_| {},
        kind: None,
        code: 0,
    },
    RefusedRow {
        args: &["decide", "accept", "packages.brew.nope"],
        prepare: |_| {},
        kind: None,
        code: 0,
    },
    RefusedRow {
        args: &["decide", "reject", "packages.brew.nope"],
        prepare: |_| {},
        kind: None,
        code: 0,
    },
    RefusedRow {
        args: &["decide", "accept", "--all"],
        prepare: |_| {},
        kind: None,
        code: 0,
    },
    RefusedRow {
        args: &["decide", "reject", "--source", "nope"],
        prepare: |_| {},
        kind: None,
        code: 0,
    },
    RefusedRow {
        args: &[
            "init",
            "--from",
            "{config-dir}",
            "--apply-profile",
            "work",
            "--apply-module",
            "nope",
        ],
        prepare: add_a_work_profile,
        kind: Some("not_found"),
        code: 6,
    },
    RefusedRow {
        args: &[
            "init",
            "--from",
            "{config-dir}",
            "--apply",
            "--apply-module",
            "nope",
        ],
        prepare: |_| {},
        kind: Some("not_found"),
        code: 6,
    },
    RefusedRow {
        args: &[
            "init",
            "--from",
            "{config-dir}",
            "--apply-profile",
            "work",
            "--apply-module",
            "m",
        ],
        prepare: |dir| {
            add_a_work_profile(dir);
            depend_on_an_absent_module(dir);
        },
        kind: Some("module"),
        code: 1,
    },
    RefusedRow {
        args: &["init", "--from", "{config-dir}", "--apply-module", "m"],
        prepare: depend_on_an_absent_module,
        kind: Some("module"),
        code: 1,
    },
    RefusedRow {
        args: &["backup", "list", "nope"],
        prepare: |_| {},
        kind: Some("not_found"),
        code: 6,
    },
    RefusedRow {
        args: &["host", "bind", "nope"],
        prepare: declare_a_host_profile,
        kind: Some("not_found"),
        code: 6,
    },
    RefusedRow {
        args: &["source", "remove", "nope"],
        prepare: |_| {},
        kind: Some("not_found"),
        code: 6,
    },
    RefusedRow {
        args: &["status", "--module", "nope"],
        prepare: |_| {},
        kind: None,
        code: 0,
    },
    RefusedRow {
        args: &["module", "show", "nope", "--resolved"],
        prepare: |_| {},
        kind: Some("not_found"),
        code: 6,
    },
    RefusedRow {
        args: &["module", "delete", "nope"],
        prepare: |_| {},
        kind: Some("not_found"),
        code: 6,
    },
    RefusedRow {
        args: &["host", "unbind"],
        prepare: |_| {},
        kind: Some("no_host_profiles"),
        code: 1,
    },
    RefusedRow {
        args: &["diff", "--profile", "nope"],
        prepare: |_| {},
        kind: Some("config"),
        code: 6,
    },
    RefusedRow {
        args: &["status", "--profile", "nope"],
        prepare: |_| {},
        kind: Some("config"),
        code: 6,
    },
    RefusedRow {
        args: &[
            "checkin",
            "--server-url",
            "http://127.0.0.1:1",
            "--profile",
            "nope",
        ],
        prepare: |_| {},
        kind: Some("config"),
        code: 6,
    },
];

/// Make the fixture's module depend on one the config does not declare.
fn depend_on_an_absent_module(dir: &std::path::Path) {
    std::fs::write(
        dir.join("modules/m/module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: m\nspec:\n  depends: [absent]\n",
    )
    .unwrap();
}

/// A second profile, so naming it in the config changes the config.
fn add_a_work_profile(dir: &std::path::Path) {
    std::fs::write(
        dir.join("profiles/work.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: work\nspec: {}\n",
    )
    .unwrap();
}

fn declare_a_host_profile(dir: &std::path::Path) {
    let path = dir.join("cfgd.yaml");
    let mut config = std::fs::read_to_string(&path).unwrap();
    config.push_str("  hostProfiles:\n    laptop: default\n");
    std::fs::write(path, config).unwrap();
}

/// Subscribe the fixture to a source whose repository does not exist.
fn subscribe_to_an_absent_repository(dir: &std::path::Path) {
    let path = dir.join("cfgd.yaml");
    let mut config = std::fs::read_to_string(&path).unwrap();
    config.push_str(
        "  sources:\n    - name: acme\n      origin:\n        type: Git\n        url: file:///cfgd-no-such-origin\n      subscription:\n        profile: default\n",
    );
    std::fs::write(path, config).unwrap();
}

fn break_the_config(dir: &std::path::Path) {
    std::fs::write(dir.join("cfgd.yaml"), "spec: [unclosed\n").unwrap();
}

/// Save a plan of the fixture as `plan.json`, then change the profile it read.
fn leave_a_stale_plan(dir: &std::path::Path) {
    let out = refused_command(dir)
        .args(["plan", "-o", "json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    std::fs::write(dir.join("plan.json"), &out.stdout).unwrap();
    let profile = dir.join("profiles/default.yaml");
    let mut text = std::fs::read_to_string(&profile).unwrap();
    text.push_str("  env:\n    - name: EDITOR\n      value: vim\n");
    std::fs::write(profile, text).unwrap();
}

/// `cfgd` over the config directory `dir`, with its home and state directory
/// beside it.
fn refused_command(dir: &std::path::Path) -> std::process::Command {
    let root = dir.parent().unwrap();
    let mut command = cfgd_bin().unwrap();
    for (var, place) in cfgd_binary::isolated_env::ISOLATED_ENV {
        command.env(var, root.join(place));
    }
    command
        .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
        .args(["--yes", "--config"])
        .arg(dir.join("cfgd.yaml"));
    command
}

/// A command refused over its own arguments, or asked about a subject that does
/// not exist, creates no state store on a machine that has none, and writes
/// nothing else to the home or beside the config.
#[test]
fn a_command_refused_over_its_arguments_creates_no_state_store() {
    let mut wrong = Vec::new();
    for row in REFUSED_WITH_NO_STORE {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("config");
        std::fs::create_dir(root.path().join("home")).unwrap();
        std::fs::create_dir_all(dir.join("modules/m")).unwrap();
        std::fs::create_dir(dir.join("profiles")).unwrap();
        std::fs::write(
            dir.join("cfgd.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n  fileStrategy: Symlink\n  migrationPolicy: Prompt\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("modules/m/module.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: m\nspec: {}\n",
        )
        .unwrap();
        std::fs::write(dir.join("notes.txt"), "notes\n").unwrap();
        std::fs::write(
            dir.join("profiles/default.yaml"),
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  modules: [m]\n  backups:\n    - name: notes\n      source: {}\n",
                cfgd_core::to_posix_string(dir.join("notes.txt"))
            ),
        )
        .unwrap();
        (row.prepare)(&dir);
        let before = everything_under(root.path());

        let args = row
            .args
            .iter()
            .map(|arg| arg.replace(REFUSED_CONFIG_DIR, &cfgd_core::to_posix_string(&dir)));
        let out = refused_command(&dir)
            .args(args)
            .args(["-o", "json"])
            .output()
            .unwrap();

        let stdout = String::from_utf8_lossy(&out.stdout);
        let payload: serde_json::Value =
            serde_json::from_str(stdout.trim()).unwrap_or(serde_json::Value::Null);
        let new: Vec<_> = everything_under(root.path())
            .into_iter()
            .filter(|found| !before.contains(found))
            .map(|(path, _)| path)
            .collect();
        if payload.is_null()
            || payload["error"].as_str() != row.kind
            || out.status.code() != Some(row.code)
            || !new.is_empty()
        {
            wrong.push(format!(
                "{:?}: exit {:?}, new {new:?}\n{stdout}{}",
                row.args,
                out.status.code(),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// `cfgd init --from <dir> --apply-profile work` over a config directory made
/// here: the document `config`, and the profiles `default` and `work`, the
/// second with the spec `work`.
fn init_that_applies_work(
    dir: &std::path::Path,
    config: &str,
    work: &str,
) -> std::process::Command {
    std::fs::create_dir_all(dir.join("profiles")).unwrap();
    std::fs::write(dir.join("cfgd.yaml"), config).unwrap();
    for (name, spec) in [("default", "{}"), ("work", work)] {
        std::fs::write(
            dir.join(format!("profiles/{name}.yaml")),
            format!("apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: {name}\nspec: {spec}\n"),
        )
        .unwrap();
    }
    let mut command = refused_command(dir);
    command
        .args(["init", "--from"])
        .arg(dir)
        .args(["--apply-profile", "work"]);
    command
}

/// A config that names the profile `default` and declares every field the
/// migration gate asks about.
const NAMES_DEFAULT: &str = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n  fileStrategy: Symlink\n  migrationPolicy: Prompt\n";

/// The files and directories under `root` that `before` does not hold as they
/// are now.
fn changed_since(
    before: &[(std::path::PathBuf, Vec<u8>)],
    root: &std::path::Path,
) -> Vec<std::path::PathBuf> {
    everything_under(root)
        .into_iter()
        .filter(|found| !before.contains(found))
        .map(|(path, _)| path)
        .collect()
}

/// The store refuses to open for a profile that writes under a home there is
/// none of, and the config still names the profile it named before.
#[test]
fn an_init_refused_for_want_of_a_home_leaves_the_config_as_it_was() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("config");
    let work = "\n  env:\n    - name: EDITOR\n      value: vim";
    let mut init = init_that_applies_work(&dir, NAMES_DEFAULT, work);
    let before = everything_under(root.path());

    let out = init
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .output()
        .unwrap();

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(3), "{stderr}");
    assert!(stderr.contains("no home directory found"), "{stderr}");
    let changed = changed_since(&before, root.path());
    assert!(changed.is_empty(), "{changed:?}");
}

/// The directory the document is rewritten in is asked about before the store
/// opens.
#[cfg(unix)]
#[test]
fn an_init_refused_an_unwritable_config_creates_no_state_store_as_non_root() {
    if cfgd_core::is_root() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("config");
    let mut init = init_that_applies_work(&dir, NAMES_DEFAULT, "{}");
    let set_mode = |mode| {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    set_mode(0o500);
    let before = everything_under(root.path());

    let out = init.output().unwrap();

    let changed = changed_since(&before, root.path());
    set_mode(0o700);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(stderr.contains("not writable"), "{stderr}");
    assert!(
        !changed.iter().any(|path| path.ends_with("state.db")),
        "{changed:?}"
    );
}

/// The profile the command line names is what gives a config with no `spec` one,
/// and the flat output keys move as the document is written, so neither is
/// refused or warned about on the way.
#[test]
fn an_init_applies_the_profile_it_adds_to_the_config() {
    let head = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\n";
    for (config, theme) in [
        (
            format!("{NAMES_DEFAULT}  theme: dracula\n"),
            Some("dracula"),
        ),
        (head.to_string(), None),
    ] {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("home")).unwrap();
        let dir = root.path().join("config");
        let target = root.path().join("hello.txt");
        let work = format!(
            "\n  files:\n    managed:\n      - source: files/hello.txt\n        target: {}\n        strategy: Copy",
            cfgd_core::to_posix_string(&target)
        );
        let mut init = init_that_applies_work(&dir, &config, &work);
        std::fs::create_dir(dir.join("files")).unwrap();
        std::fs::write(dir.join("files/hello.txt"), "hello\n").unwrap();

        let out = init.output().unwrap();

        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{config}{stderr}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "hello\n");
        assert!(!stderr.contains("moved to spec.output"), "{stderr}");
        let written: serde_yaml::Value =
            serde_yaml::from_str(&std::fs::read_to_string(dir.join("cfgd.yaml")).unwrap()).unwrap();
        assert_eq!(written["spec"]["profile"], "work", "{written:?}");
        let named = &written["spec"]["output"]["theme"];
        assert_eq!(
            named.as_str().or(named["name"].as_str()),
            theme,
            "{written:?}"
        );
    }
}

/// The preview plans against the document as the run would write it, and leaves
/// the one on disk alone.
#[test]
fn an_init_preview_takes_every_config_the_run_takes_and_writes_nothing() {
    let head = "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\n";
    for config in [
        head.to_string(),
        format!("{NAMES_DEFAULT}  theme: dracula\n"),
    ] {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("home")).unwrap();
        let dir = root.path().join("config");
        let mut init = init_that_applies_work(&dir, &config, "{}");
        let before = everything_under(root.path());

        let out = init.arg("--dry-run").output().unwrap();

        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{config}{stderr}");
        let profile = stderr
            .lines()
            .find_map(|line| line.trim().strip_prefix("Profile "))
            .map(str::trim);
        assert_eq!(profile, Some("work (--apply-profile)"), "{stderr}");
        assert!(!stderr.contains("moved to spec.output"), "{stderr}");
        let changed = changed_since(&before, root.path());
        assert!(changed.is_empty(), "{changed:?}");
    }
}

/// Why a function that opens the state store leaves none behind for a refused
/// command.
enum OpensStore {
    /// Rows of [`REFUSED_WITH_NO_STORE`] that run it.
    Rows(&'static [&'static [&'static str]]),
    /// What makes a row unnecessary.
    Because(&'static str),
}

/// Every production function under `src/cli` that opens the run's state store,
/// creating it where there is none.
const STORE_OPENERS: &[(&str, OpensStore)] = &[
    (
        "checkin.rs cmd_checkin",
        OpensStore::Rows(&[&[
            "checkin",
            "--server-url",
            "http://127.0.0.1:1",
            "--profile",
            "nope",
        ]]),
    ),
    (
        "compliance.rs cmd_compliance_history",
        OpensStore::Rows(&[&["compliance", "history", "--since", "bogus"]]),
    ),
    (
        "compliance.rs collect_and_store_compliance_snapshot",
        OpensStore::Because(
            "the hold it takes first keeps the store closed until the checks have run",
        ),
    ),
    (
        "config_schema.rs open_store",
        OpensStore::Because(
            "it keeps the answer a person gave to the migration question, whatever the command goes on to do",
        ),
    ),
    (
        "daemon.rs configured_source_catalog",
        OpensStore::Because(
            "`daemon status` names no subject, and a config that does not load returns before the open",
        ),
    ),
    (
        "diff.rs cmd_diff",
        OpensStore::Rows(&[&["diff", "--profile", "nope"]]),
    ),
    (
        "host.rs cmd_host_bind",
        OpensStore::Rows(&[&["host", "bind", "nope"]]),
    ),
    (
        "host.rs cmd_host_unbind",
        OpensStore::Rows(&[&["host", "unbind"]]),
    ),
    (
        "init/cmd_init.rs cmd_init",
        OpensStore::Rows(&[
            &[
                "init",
                "--from",
                "{config-dir}",
                "--apply-profile",
                "work",
                "--apply-module",
                "nope",
            ],
            &[
                "init",
                "--from",
                "{config-dir}",
                "--apply",
                "--apply-module",
                "nope",
            ],
            &[
                "init",
                "--from",
                "{config-dir}",
                "--apply-profile",
                "work",
                "--apply-module",
                "m",
            ],
            &["init", "--from", "{config-dir}", "--apply-module", "m"],
        ]),
    ),
    (
        "init/cmd_init.rs persist_init_binding",
        OpensStore::Because(
            "`init_host_selection` has refused an unknown entry before it is called",
        ),
    ),
    (
        "log.rs cmd_log",
        OpensStore::Rows(&[&["log", "--show-output", "99"]]),
    ),
    (
        "module/crud.rs cmd_module_delete",
        OpensStore::Rows(&[
            &["module", "delete", "nope"],
            &["module", "delete", "broken"],
        ]),
    ),
    (
        "module/crud.rs delete_module_records",
        OpensStore::Rows(&[&["module", "delete", "nope"]]),
    ),
    (
        "module/crud.rs take_out_of_env_files",
        OpensStore::Because("it runs once the module has been deleted"),
    ),
    (
        "module/list_show.rs cmd_module_list",
        OpensStore::Because(
            "`module list` names no subject, and a config that does not load returns before the open",
        ),
    ),
    (
        "profile/update.rs ModuleRemovals::clean_up",
        OpensStore::Because("it runs once the updated profile has been written"),
    ),
    (
        "registry.rs open_existing_state_store",
        OpensStore::Because("it opens only a `state.db` that exists"),
    ),
    (
        "registry.rs open_state_store",
        OpensStore::Because("each function that calls it is listed here"),
    ),
    (
        "run_context.rs ::refused",
        OpensStore::Because("it opens only a `state.db` that exists"),
    ),
    (
        "run_context.rs ::release",
        OpensStore::Rows(&[
            &["diff", "--module", "nope"],
            &["backup", "run", "nope"],
            &["decide", "accept", "packages.brew.nope"],
        ]),
    ),
    (
        "run_context.rs DetachedStoreHold::new",
        OpensStore::Because("it opens only a `state.db` that exists"),
    ),
    (
        "run_context.rs DetachedStoreHold::open_for",
        OpensStore::Because("each function that builds the hold it opens is listed here"),
    ),
    (
        "run_context.rs RunContext::package_context",
        OpensStore::Rows(&[
            &["verify", "--module", "nope"],
            &["module", "show", "nope", "--resolved"],
        ]),
    ),
    (
        "run_context.rs RunContext::record_source_conflicts",
        OpensStore::Because(
            "it keeps the conflicts in memory while a hold is on, and has a composed profile otherwise",
        ),
    ),
    (
        "run_context.rs RunContext::recorded_state",
        OpensStore::Because("it opens nothing while a hold is on"),
    ),
    (
        "run_context.rs RunContext::state",
        OpensStore::Because("each function that calls it is listed here"),
    ),
    (
        "run_context.rs RunContext::state_opt",
        OpensStore::Because("each function that calls it is listed here"),
    ),
    (
        "run_context.rs open_detached",
        OpensStore::Because(
            "it is the open behind `RunContext::state` and `DetachedStoreHold`, whose callers are listed here",
        ),
    ),
    (
        "source/add.rs replace_with_prepared",
        OpensStore::Because("it runs once the new source has been fetched and approved"),
    ),
    (
        "source/add.rs subscribe_prepared",
        OpensStore::Because("it runs once the source has been fetched and approved"),
    ),
    (
        "source/list.rs cmd_source_list",
        OpensStore::Because(
            "`source list` names no subject, and a config that does not load returns before the open",
        ),
    ),
    (
        "source/remove.rs cmd_source_remove",
        OpensStore::Rows(&[&["source", "remove", "nope"]]),
    ),
    (
        "source/update.rs run_source_update",
        OpensStore::Rows(&[&["source", "update", "nope"]]),
    ),
    (
        "status.rs cmd_status",
        OpensStore::Rows(&[&["status", "--profile", "nope"]]),
    ),
    (
        "sync.rs run_sync",
        OpensStore::Because(
            "`sync` names no subject, and it opens the store to record the sources it fetches",
        ),
    ),
];

/// A production function that calls `open_state_store`, `open_detached`,
/// `StateStore::open` or `open_in_dir`, `RunContext::state` or `state_opt`, or
/// builds a `DetachedStoreHold`, can leave a `state.db` behind
/// for a command that is then refused, so each one names the rows of
/// [`REFUSED_WITH_NO_STORE`] that run it, or why it needs none.
#[test]
fn every_function_that_opens_the_store_has_a_refusal_row_or_a_reason() {
    let declared =
        cfgd_core::test_helpers::workspace_declarations(cfgd_core::test_helpers::WORKSPACE_CRATES);
    let cli = cfgd_core::test_helpers::workspace_root().join("crates/cfgd/src/cli");
    let mut found = std::collections::BTreeSet::new();
    for (at, (name, owner, _)) in declared.rows.iter().enumerate() {
        let Ok(file) = declared.sites[at].1.strip_prefix(&cli) else {
            continue;
        };
        let code: String = declared.code_of(at).split_whitespace().collect();
        let opens = [
            "open_state_store(",
            "open_detached(",
            "StateStore::open(",
            "StateStore::open_in_dir(",
            "RunContext::state",
            ".state()",
            ".state_opt()",
            "DetachedStoreHold::new(",
        ]
        .iter()
        .any(|call| code.contains(call));
        if opens {
            let owner = owner.as_ref().map(|o| format!("{o}::")).unwrap_or_default();
            found.insert(format!(
                "{} {owner}{name}",
                cfgd_core::to_posix_string(file)
            ));
        }
    }
    let listed: std::collections::BTreeSet<String> = STORE_OPENERS
        .iter()
        .map(|(function, _)| function.to_string())
        .collect();
    assert_eq!(
        found, listed,
        "left: the functions that open the store; right: STORE_OPENERS"
    );
    assert_eq!(
        listed.len(),
        STORE_OPENERS.len(),
        "a function is listed twice"
    );
    for (function, why) in STORE_OPENERS {
        match why {
            OpensStore::Rows(rows) => {
                assert!(!rows.is_empty(), "{function} names no row");
                for args in *rows {
                    assert!(
                        REFUSED_WITH_NO_STORE.iter().any(|row| row.args == *args),
                        "{function} names a row the table does not hold: {args:?}"
                    );
                }
            }
            OpensStore::Because(reason) => {
                assert!(!reason.trim().is_empty(), "{function} gives no reason");
            }
        }
    }
}
