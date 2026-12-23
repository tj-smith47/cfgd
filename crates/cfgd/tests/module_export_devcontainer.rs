//! What `cfgd module export --as devcontainer` puts in a Feature: which
//! packages, which options, and a script that does what `cfgd apply` would.

use cfgd_test_fixtures as common;

use std::path::Path;

use cfgd::cli::module;
use cfgd_core::output::Printer;
use serde_json::json;

struct Feature {
    /// Held so a test may remove the module after the export.
    _config: tempfile::TempDir,
    _state: tempfile::TempDir,
    out: tempfile::TempDir,
    install: String,
    manifest: serde_json::Value,
    payload: serde_json::Value,
    human: String,
}

/// Export a module named `m`, whose document continues with `rest` after its
/// `metadata.name` line and whose other files are `files`.
fn export(rest: &str, files: &[(&str, &str)]) -> Feature {
    let config = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let module_dir = config.path().join("modules/m");
    std::fs::create_dir_all(&module_dir).unwrap();
    std::fs::write(
        config.path().join("cfgd.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec: {}\n",
    )
    .unwrap();
    std::fs::write(
        module_dir.join("module.yaml"),
        format!("apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: m\n{rest}"),
    )
    .unwrap();
    for (path, body) in files {
        let path = module_dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let cli = common::cli_for(config.path(), state.path());
    let (printer, cap) = Printer::for_test_doc();
    module::cmd_module_export(
        &cli,
        &printer,
        "m",
        &cfgd::cli::ExportFormat::Devcontainer,
        Some(out.path().to_str().unwrap()),
    )
    .unwrap();
    drop(printer);
    let feature = out.path().join("m");
    Feature {
        install: std::fs::read_to_string(feature.join("install.sh")).unwrap(),
        manifest: serde_json::from_str(
            &std::fs::read_to_string(feature.join("devcontainer-feature.json")).unwrap(),
        )
        .unwrap(),
        payload: cap.json().expect("doc captured json"),
        human: cap.human(),
        _config: config,
        _state: state,
        out,
    }
}

impl Feature {
    fn apt_lines(&self) -> Vec<&str> {
        self.install
            .lines()
            .filter(|l| l.contains("apt-get install"))
            .collect()
    }

    fn assert_left_out(&self, name: &str, reason: &str) {
        assert_eq!(
            self.payload["leftOut"],
            json!([{"name": name, "reason": reason}])
        );
        let line = format!("Left out package '{name}': {reason}");
        assert!(self.human.contains(&line), "{}", self.human);
        assert!(!self.install.contains(name), "{}", self.install);
    }

    /// The directory standing in for `/etc` and the home directory of a run.
    #[cfg(target_os = "linux")]
    fn root(&self) -> std::path::PathBuf {
        self.out.path().join("root")
    }

    /// Run the emitted script with `options` set, its two `/etc` paths pointed
    /// into a temporary directory whose release file names `distro`.
    #[cfg(target_os = "linux")]
    fn run(&self, distro: &str, options: &[(&str, &str)]) -> std::process::Output {
        let root = self.root();
        std::fs::create_dir_all(root.join("profile.d")).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::write(root.join("os-release"), format!("ID={distro}\n")).unwrap();
        let script = self.out.path().join("m/install.sh");
        let etc = root.to_str().unwrap();
        std::fs::write(
            &script,
            self.install
                .replace("/etc/profile.d", &format!("{etc}/profile.d"))
                .replace("/etc/os-release", &format!("{etc}/os-release")),
        )
        .unwrap();
        let _path = cfgd_core::test_helpers::path_env_read_guard();
        std::process::Command::new("sh")
            .arg(&script)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root.join("home"))
            .envs(options.iter().copied())
            .output()
            .unwrap()
    }

    /// What `$name` holds in a `shell` that has read the profile script.
    #[cfg(target_os = "linux")]
    fn login_value(&self, shell: &str, name: &str) -> String {
        let profile = self.root().join("profile.d/cfgd-m.sh");
        let _path = cfgd_core::test_helpers::path_env_read_guard();
        let out = std::process::Command::new(shell)
            .args(["-c", &format!(". \"$0\" && printf %s \"${name}\"")])
            .arg(profile)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", "/home/dev")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    }
}

#[cfg(target_os = "linux")]
fn succeeded(out: &std::process::Output) {
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn a_package_is_installed_by_the_manager_it_resolves_to() {
    let f = export(
        "spec:
  packages:
    - name: fd
      prefer: [brew, apt]
      aliases: {apt: fd-find}
    - name: tool
      prefer: [script]
      script: get-the-tool
    - name: unused-script
      script: never-run-this
",
        &[],
    );
    let apt = f.apt_lines();
    assert_eq!(apt.len(), 1, "{}", f.install);
    assert!(apt[0].ends_with(" fd-find unused-script"), "{}", apt[0]);
    assert!(
        f.install.contains("sh -c 'get-the-tool'\n"),
        "{}",
        f.install
    );
    assert!(!f.install.contains("never-run-this"), "{}", f.install);
    assert_eq!(f.payload["leftOut"], json!([]));
}

#[test]
fn a_floor_apt_may_not_meet_yields_to_the_declared_script() {
    let f = export(
        "spec:
  packages:
    - name: neovim
      minVersion: '0.9'
      prefer: [apt, script]
      script: get-neovim
    - name: ripgrep
      minVersion: '13'
",
        &[],
    );
    assert!(f.apt_lines()[0].ends_with(" ripgrep"), "{}", f.install);
    assert!(!f.apt_lines()[0].contains("neovim"), "{}", f.install);
    assert!(f.install.contains("get-neovim"), "{}", f.install);
}

#[test]
fn a_package_only_another_manager_installs_is_left_out_by_name() {
    export(
        "spec:\n  packages: [{name: mas, prefer: [brew, snap]}]\n",
        &[],
    )
    .assert_left_out("mas", "a Debian-based devcontainer has no brew or snap");
}

#[test]
fn a_package_denying_apt_is_left_out_by_name() {
    export("spec:\n  packages: [{name: thing, deny: [apt]}]\n", &[])
        .assert_left_out("thing", "it denies apt");
    export(
        "spec:\n  packages: [{name: thing, prefer: [apt, brew], deny: [apt]}]\n",
        &[],
    )
    .assert_left_out("thing", "a Debian-based devcontainer has no brew");
}

#[test]
fn a_package_denying_apt_falls_back_to_its_script() {
    let f = export(
        "spec:\n  packages: [{name: x, prefer: [apt, script], deny: [apt], script: get-x}]\n",
        &[],
    );
    assert!(f.apt_lines().is_empty(), "{}", f.install);
    assert!(f.install.contains("sh -c 'get-x'\n"), "{}", f.install);
}

#[test]
fn a_package_for_another_platform_is_left_out_by_name() {
    export(
        "spec:\n  packages: [{name: mas, platforms: [macos], aliases: {apt: mas}}]\n",
        &[],
    )
    .assert_left_out("mas", "it is limited to macos");
}

#[test]
fn a_package_preferring_a_script_it_does_not_carry_is_left_out_by_name() {
    let f = export(
        "spec:\n  packages: [{name: thing, prefer: [script]}]\n",
        &[],
    );
    assert_eq!(f.payload["leftOut"][0]["name"], "thing");
    let reason = f.payload["leftOut"][0]["reason"].as_str().unwrap();
    assert!(reason.contains("no 'script' field"), "{reason}");
}

#[test]
fn a_module_for_another_platform_exports_a_feature_that_installs_nothing() {
    let f = export(
        "spec:
  platforms: [macos]
  packages: [{name: curl}]
  env: [{name: EDITOR, value: vim}]
  scripts: {postApply: [echo done]}
",
        &[],
    );
    f.assert_left_out("curl", "the module is limited to macos");
    let line = "Module 'm' is limited to macos, so the Feature installs nothing";
    assert!(f.human.contains(line), "{}", f.human);
    assert_eq!(f.manifest["options"], json!({}));
    assert!(!f.install.contains("echo done"), "{}", f.install);
}

#[test]
fn the_feature_carries_the_modules_version() {
    let declared = export("  version: 4.5.6\nspec: {}\n", &[]);
    assert_eq!(declared.manifest["version"], "4.5.6");
    // The format requires a version, so a module without one still gets one.
    let undeclared = export("spec: {}\n", &[]);
    assert_eq!(undeclared.manifest["version"], "1.0.0");
}

#[test]
fn the_default_description_names_only_what_the_feature_installs() {
    let f = export(
        "spec:\n  packages: [{name: curl}, {name: mas, prefer: [brew]}]\n",
        &[],
    );
    assert_eq!(f.manifest["description"], "cfgd module: curl");
}

#[test]
fn every_env_entry_has_an_option_whose_variable_is_its_own() {
    let f = export(
        "spec:
  env:
    - {name: EDITOR, value: vi}
    - {name: EDITOR, value: vim}
    - {name: http_proxy, value: a}
    - {name: HTTP_PROXY, value: b}
    - {name: __X, value: c}
    - {name: _X, value: d}
    - {name: PATH, value: '/opt/bin:$PATH'}
    - {name: ONLY_MAC, value: e, platforms: [macos]}
",
        &[],
    );
    let options: Vec<(&str, &str)> = f.manifest["options"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(id, option)| (id.as_str(), option["default"].as_str().unwrap()))
        .collect();
    let mut expected = vec![
        ("EDITOR", "vim"),
        ("http_proxy", "a"),
        ("HTTP_PROXY_", "b"),
        ("__X", "c"),
        ("_X_", "d"),
        ("PATH_", "/opt/bin:$PATH"),
    ];
    expected.sort_unstable();
    let mut options_sorted = options;
    options_sorted.sort_unstable();
    assert_eq!(options_sorted, expected);
}

// The emitted script is written for a Debian image: it needs that image's `sh`
// and GNU `sed`, so only a Linux host runs it.
#[cfg(target_os = "linux")]
#[test]
fn install_sh_writes_the_option_value_so_a_login_shell_reads_it_back() {
    let values = [
        "from the module",
        "costs $5 or 5$",
        "back`tick`",
        r"back\slash\",
        "it's",
        r#"say "hi""#,
        "$(id) ${x:-y}",
        "#not a comment",
        " padded ",
        "two\nlines",
        "",
        r#"all: ' " \ ` $ \" \' $( "#,
    ];
    for value in values {
        let quoted = serde_json::to_string(value).unwrap();
        let from_default = export(
            &format!("spec:\n  env: [{{name: GREETING, value: {quoted}}}]\n"),
            &[],
        );
        assert_eq!(
            from_default.manifest["options"]["GREETING"]["default"],
            value
        );
        succeeded(&from_default.run("debian", &[]));
        let chosen = export("spec:\n  env: [{name: GREETING, value: default}]\n", &[]);
        succeeded(&chosen.run("debian", &[("GREETING", value)]));
        for shell in ["sh", "bash"] {
            assert_eq!(from_default.login_value(shell, "GREETING"), value);
            assert_eq!(chosen.login_value(shell, "GREETING"), value);
        }
    }
}

// Runs the emitted Debian script, as above.
#[cfg(target_os = "linux")]
#[test]
fn an_env_value_expands_plain_references_at_login_as_an_apply_does() {
    let f = export(
        "spec:
  env:
    - {name: PATH, value: '/opt/bin:$PATH'}
    - {name: BOTH, value: '${HOME}/a:\\$HOME'}
",
        &[],
    );
    succeeded(&f.run("debian", &[("PATH_", "/opt/bin:$PATH")]));
    assert_eq!(f.login_value("sh", "PATH"), "/opt/bin:/usr/bin:/bin");
    assert_eq!(f.login_value("sh", "BOTH"), "/home/dev/a:\\/home/dev");
}

// Runs the emitted Debian script, as above.
#[cfg(target_os = "linux")]
#[test]
fn a_second_build_replaces_the_profile_script() {
    let f = export("spec:\n  env: [{name: EDITOR, value: vim}]\n", &[]);
    succeeded(&f.run("debian", &[]));
    succeeded(&f.run("debian", &[("EDITOR", "nano")]));
    let written = std::fs::read_to_string(f.root().join("profile.d/cfgd-m.sh")).unwrap();
    assert_eq!(written, "export EDITOR=\"nano\"\n");
}

// Runs the emitted Debian script, as above.
#[cfg(target_os = "linux")]
#[test]
fn a_declaration_for_one_image_takes_effect_in_that_image_only() {
    let f = export(
        "spec:
  packages:
    - {name: d, prefer: [script], script: 'touch d', platforms: [debian]}
    - {name: u, prefer: [script], script: 'touch u', platforms: [ubuntu]}
    - {name: l, prefer: [script], script: 'touch l', platforms: [linux]}
  env:
    - {name: ON, value: debian, platforms: [debian]}
    - {name: ON, value: ubuntu, platforms: [ubuntu]}
",
        &[],
    );
    for (distro, here, elsewhere) in [("debian", "d", "u"), ("ubuntu", "u", "d")] {
        let _ = std::fs::remove_dir_all(f.root());
        succeeded(&f.run(distro, &[]));
        let home = f.root().join("home");
        assert!(home.join(here).exists());
        assert!(!home.join(elsewhere).exists());
        assert!(home.join("l").exists());
        assert_eq!(f.login_value("sh", "ON"), distro);
    }
}

#[test]
fn apt_packages_for_some_images_are_installed_apart_from_the_rest() {
    let f = export(
        "spec:
  packages:
    - {name: everywhere}
    - {name: intel-only, platforms: [x86_64]}
    - {name: intel-too, platforms: [x86_64]}
",
        &[],
    );
    let apt = f.apt_lines();
    assert_eq!(apt.len(), 2, "{}", f.install);
    assert!(apt[0].ends_with(" everywhere"), "{}", apt[0]);
    assert!(apt[1].ends_with(" intel-only intel-too"), "{}", apt[1]);
    let guard = "case \"$cfgd_target\" in debian/x86_64|ubuntu/x86_64)\n";
    assert!(f.install.contains(guard), "{}", f.install);
    assert_eq!(f.install.matches("apt-get update").count(), 1);
}

// Runs the emitted Debian script, as above.
#[cfg(target_os = "linux")]
#[test]
fn a_script_runs_under_its_guards_and_cannot_end_the_build() {
    let f = export(
        "spec:
  packages:
    - {name: leaves, prefer: [script], script: 'exit 0'}
    - {name: there, prefer: [script], script: 'touch there', creates: absent}
    - {name: made, prefer: [script], script: 'touch made', creates: ~/made}
    - {name: twice, prefer: [script], script: 'echo x >> twice', creates: twice}
    - {name: iffy, prefer: [script], script: 'touch iffy', onlyIf: 'false'}
    - {name: held, prefer: [script], script: 'touch held', unless: 'true'}
    - {name: wanted, prefer: [script], script: 'touch wanted', onlyIf: 'true', unless: 'false'}
",
        &[],
    );
    succeeded(&f.run("debian", &[]));
    succeeded(&f.run("debian", &[]));
    let home = f.root().join("home");
    for (name, ran) in [
        ("there", true),
        ("made", true),
        ("iffy", false),
        ("held", false),
        ("wanted", true),
    ] {
        assert_eq!(home.join(name).exists(), ran, "{name}");
    }
    assert_eq!(std::fs::read_to_string(home.join("twice")).unwrap(), "x\n");
}

// Runs the emitted Debian script, as above.
#[cfg(target_os = "linux")]
#[test]
fn a_failing_package_script_fails_the_build() {
    let f = export(
        "spec:\n  packages: [{name: bad, prefer: [script], script: 'exit 7'}]\n",
        &[],
    );
    assert_eq!(f.run("debian", &[]).status.code(), Some(7));
}

// Runs the emitted Debian script, as above.
#[cfg(target_os = "linux")]
#[test]
fn a_post_apply_hook_runs_with_the_shell_and_knobs_it_declares() {
    let f = export(
        "spec:
  scripts:
    postApply:
      - exit 3
      - run: '[[ a == a* ]] && touch bash-ran'
        shell: bash
      - run: touch here
        workdir: ~/sub
        onlyIf: test -d ../sub
      - run: touch asked
        interactive: true
      - run: exit 4
        continueOnError: false
      - touch unreached
",
        &[],
    );
    let home = f.root().join("home");
    std::fs::create_dir_all(home.join("sub")).unwrap();
    let out = f.run("debian", &[]);
    assert_eq!(out.status.code(), Some(4), "{out:?}");
    let said = String::from_utf8(out.stderr).unwrap();
    assert!(said.contains("exit 3 failed, continuing"), "{said}");
    assert!(said.contains("Skipping 'touch asked'"), "{said}");
    assert!(home.join("bash-ran").exists());
    assert!(home.join("sub/here").exists());
    assert!(!home.join("asked").exists());
    assert!(!home.join("unreached").exists());
}

// Runs the emitted Debian script, as above.
#[cfg(target_os = "linux")]
#[test]
fn a_script_file_of_the_module_travels_with_the_feature() {
    let body = "#!/bin/sh\nprintf %s \"$1\" > \"$HOME/said\"\n";
    let f = export(
        "spec:
  packages: [{name: tool, prefer: [script], script: scripts/get.sh hello}]
",
        &[("scripts/get.sh", body)],
    );
    // The image being built has no copy of the module.
    std::fs::remove_dir_all(f._config.path().join("modules")).unwrap();
    succeeded(&f.run("debian", &[]));
    let said = std::fs::read_to_string(f.root().join("home/said")).unwrap();
    assert_eq!(said, "hello");
}

#[test]
fn a_program_outside_the_module_is_not_copied_into_the_feature() {
    let outside = tempfile::tempdir().unwrap();
    let program = outside.path().join("program");
    std::fs::write(&program, "secret").unwrap();
    let command = cfgd_core::to_posix_string(&program);
    let f = export(
        &format!(
            "spec:\n  packages: [{{name: tool, prefer: [script], script: '{command} now'}}]\n"
        ),
        &[],
    );
    assert!(
        f.install.contains(&format!("{command} now")),
        "{}",
        f.install
    );
    assert_eq!(
        entries(&f.out.path().join("m")),
        ["devcontainer-feature.json", "install.sh"]
    );
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}
