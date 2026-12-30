//! What `cfgd module export --as devcontainer` puts in a Feature: which
//! packages, which options, and a script that does what `cfgd apply` would.

// Only Linux runs the emitted script, which installs into a Linux image.
#[cfg(target_os = "linux")]
#[path = "cfgd_binary/search_path.rs"]
mod search_path;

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
    export_from(
        config_with_module(rest, files),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    )
}

/// The configuration [`export`] reads.
fn config_with_module(rest: &str, files: &[(&str, &str)]) -> tempfile::TempDir {
    let config = tempfile::tempdir().unwrap();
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
        std::fs::write(&path, body).unwrap();
        if path.extension().is_some_and(|ext| ext == "sh") {
            cfgd_core::set_file_permissions(&path, 0o755).unwrap();
        }
    }
    config
}

/// Export the module `m` that `config` holds into `out`.
fn export_from(
    config: tempfile::TempDir,
    state: tempfile::TempDir,
    out: tempfile::TempDir,
) -> Feature {
    let cli = common::cli_for(config.path(), state.path());
    let (printer, cap) = Printer::for_test_doc();
    cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
        module::cmd_module_export(
            run,
            "m",
            &cfgd::cli::ExportFormat::Devcontainer,
            Some(out.path().to_str().unwrap()),
        )
    })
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

    /// The export left out this one package and nothing else.
    fn assert_left_out(&self, name: &str, reason: &str) {
        self.assert_rows(&[("package", name, reason)]);
        let line = format!("Left out package '{name}': {reason}");
        assert!(self.human.contains(&line), "{}", self.human);
        assert!(!self.install.contains(name), "{}", self.install);
    }

    /// `leftOut` holds exactly these `(kind, name, reason)` rows, and the
    /// terminal states each of them on one line.
    fn assert_rows(&self, rows: &[(&str, &str, &str)]) {
        let expected: Vec<_> = rows
            .iter()
            .map(|(kind, name, reason)| json!({"kind": kind, "name": name, "reason": reason}))
            .collect();
        assert_eq!(self.payload["leftOut"], json!(expected));
        let said: Vec<&str> = self
            .human
            .lines()
            .filter(|l| l.contains("Left out "))
            .collect();
        assert_eq!(said.len(), rows.len(), "{}", self.human);
        for (line, (_, name, reason)) in said.iter().zip(rows) {
            assert!(line.contains(&format!("'{name}': {reason}")), "{line}");
        }
    }

    /// The directory standing in for `/etc` and the home directory of a run.
    #[cfg(target_os = "linux")]
    fn root(&self) -> std::path::PathBuf {
        self.out.path().join("root")
    }

    /// Put a stand-in for the program `name` where [`Self::run`] finds it first.
    #[cfg(target_os = "linux")]
    fn stand_in(&self, name: &str, body: &str) {
        let bin = self.root().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join(name), format!("#!/bin/sh\n{body}\n")).unwrap();
        cfgd_core::set_file_permissions(&bin.join(name), 0o755).unwrap();
    }

    /// Give the script this host's `dpkg` to order versions with and nothing
    /// else, so no package is installed here. Answers whether the host has one.
    #[cfg(target_os = "linux")]
    fn orders_versions_with_dpkg(&self) -> bool {
        let Some(dpkg) = cfgd_core::command_path("dpkg") else {
            cfgd_core::test_helpers::report_skip("dpkg is not installed");
            return false;
        };
        self.stand_in(
            "dpkg",
            &format!(
                "test \"$1\" = --compare-versions && exec '{}' \"$@\"",
                dpkg.display()
            ),
        );
        true
    }

    /// Run the emitted script with `options` set, every system path it writes
    /// or reads pointed into a temporary directory whose release file names
    /// `distro`.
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
                .replace("/etc/os-release", &format!("{etc}/os-release"))
                .replace("/usr/local/share", &format!("{etc}/share"))
                .replace("/var/lib/apt", &format!("{etc}/apt")),
        )
        .unwrap();
        let _path = cfgd_core::test_helpers::path_env_read_guard();
        std::process::Command::new("sh")
            .arg(&script)
            .env_clear()
            .env(
                search_path::VARIABLE,
                search_path::holding(&[&root.join("bin")]),
            )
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
        let out = std::process::Command::new(cfgd_core::command_path(shell).unwrap())
            .args(["-c", &format!(". \"$0\" && printf %s \"${name}\"")])
            .arg(profile)
            .env_clear()
            .env("PATH", "/image/bin")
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
    .assert_left_out("mas", "the Feature installs only through apt or a script");
}

#[test]
fn a_package_denying_apt_is_left_out_by_name() {
    export("spec:\n  packages: [{name: thing, deny: [apt]}]\n", &[])
        .assert_left_out("thing", "it denies apt");
    export(
        "spec:\n  packages: [{name: thing, prefer: [apt, brew], deny: [apt]}]\n",
        &[],
    )
    .assert_left_out("thing", "the Feature installs only through apt or a script");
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

const NOTHING_INSTALLED: &str = "it is limited to macos, so the Feature installs nothing";

#[test]
fn a_module_for_another_platform_exports_a_feature_that_installs_nothing() {
    let f = export(
        "spec:
  platforms: [macos]
  depends: [base]
  packages: [{name: curl}]
  files: [{source: vimrc, target: ~/.vimrc}]
  env: [{name: EDITOR, value: vim}]
  aliases: [{name: ll, command: ls -l}]
  system: {sysctl: {vm.swappiness: '1'}}
  scripts: {postApply: [echo done], onDrift: [echo drifted]}
",
        &[("vimrc", "set nu"), ("../base/module.yaml", BASE)],
    );
    let reason = "the module is limited to macos";
    f.assert_rows(&[
        ("module", "m", NOTHING_INSTALLED),
        ("dependency", "base", reason),
        ("package", "curl", reason),
        ("file", "~/.vimrc", reason),
        ("env", "EDITOR", reason),
        ("alias", "ll", reason),
        ("system", "sysctl", reason),
        ("hook", "postApply: echo done", reason),
        ("hook", "onDrift: echo drifted", reason),
    ]);
    assert_eq!(
        entries(&f.out.path().join("m")),
        ["devcontainer-feature.json", "install.sh"]
    );
    assert_eq!(f.manifest["options"], json!({}));
    assert!(f.manifest.get("installsAfter").is_none());
    assert!(!f.install.contains("echo done"), "{}", f.install);
}

#[test]
fn a_module_for_another_platform_that_declares_nothing_is_itself_named() {
    export("spec: {platforms: [macos]}\n", &[]).assert_rows(&[("module", "m", NOTHING_INSTALLED)]);
}

const BASE: &str =
    "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: base\nspec: {}\n";
const TOOLS: &str =
    "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tools\nspec: {}\n";

#[test]
fn a_dependency_is_named_and_declared_nowhere_in_the_feature() {
    let f = export(
        "spec: {depends: [base, tools]}\n",
        &[
            ("../base/module.yaml", BASE),
            ("../tools/module.yaml", TOOLS),
        ],
    );
    // `dependsOn` would be fetched and run as root by the build, and a relative
    // `installsAfter` fails it outside `.devcontainer/`.
    for key in ["dependsOn", "installsAfter"] {
        assert!(f.manifest.get(key).is_none(), "{key}");
    }
    let reason = |dep: &str| {
        format!(
            "this Feature neither installs nor declares it; export it, add its Feature to the \
             devcontainer, and to have it installed first add \
             `\"installsAfter\": [\"<published id of {dep}>\"]` to this Feature's \
             devcontainer-feature.json"
        )
    };
    f.assert_rows(&[
        ("dependency", "base", &reason("base")),
        ("dependency", "tools", &reason("tools")),
    ]);
}

#[test]
fn a_dependency_the_config_does_not_hold_is_refused_before_anything_is_written() {
    let config = config_with_module(
        "spec: {depends: [base, absent]}\n",
        &[("../base/module.yaml", BASE)],
    );
    let state = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let (printer, _cap) = Printer::for_test_doc();
    let error = cfgd::cli::RunContext::for_test(
        &common::cli_for(config.path(), state.path()),
        &printer,
        |run| {
            module::cmd_module_export(
                run,
                "m",
                &cfgd::cli::ExportFormat::Devcontainer,
                Some(out.path().to_str().unwrap()),
            )
        },
    )
    .unwrap_err()
    .to_string();
    assert_eq!(
        error,
        cfgd_core::errors::ModuleError::MissingDependency {
            module: "m".into(),
            dependency: "absent".into(),
        }
        .to_string()
    );
    assert_eq!(std::fs::read_dir(out.path()).unwrap().count(), 0);
}

#[test]
fn a_floor_that_is_no_version_is_left_out_and_its_package_is_installed() {
    let f = export(
        "spec:
  packages:
    - {name: vim, minVersion: '>=9'}
    - {name: jq, minVersion: '1.2.3.4'}
    - {name: tool, minVersion: '>=1', prefer: [script], script: get-tool}
",
        &[],
    );
    f.assert_rows(&[
        (
            "minVersion",
            "vim",
            "cfgd cannot compare '>=9', so nothing checks it",
        ),
        (
            "minVersion",
            "jq",
            "cfgd cannot compare '1.2.3.4', so nothing checks it",
        ),
    ]);
    let line = "Left out minVersion of package 'vim'";
    assert!(f.human.contains(line), "{}", f.human);
    assert!(f.apt_lines()[0].ends_with(" vim jq"), "{}", f.install);
    assert!(!f.install.contains("cfgd_require"), "{}", f.install);
}

#[test]
fn a_floor_with_an_epoch_is_one_apt_may_not_meet() {
    let f = export(
        "spec:\n  packages: [{name: vim, minVersion: '2:9', prefer: [apt, script], script: get-vim}]\n",
        &[],
    );
    assert!(f.apt_lines().is_empty(), "{}", f.install);
    assert!(f.install.contains("sh -c 'get-vim'\n"), "{}", f.install);
}

#[test]
fn a_hook_an_apply_refuses_is_left_out_with_the_reason() {
    let f = export(
        "spec:
  scripts:
    postApply:
      - {run: run.sh, shell: bash}
      - {run: data.txt}
      - {run: 'data.txt now', shell: pwsh}
      - {run: 'data.txt now', shell: cmd}
      - {run: Get-Date, shell: pwsh}
",
        &[("run.sh", "#!/bin/sh\n"), ("data.txt", "x")],
    );
    let named = "its 'shell' cannot start the script it names, 'data.txt'";
    let mut rows = vec![(
        "hook",
        "postApply: run.sh",
        "it sets 'shell' for the script file 'run.sh', whose first line names its interpreter",
    )];
    // Windows keeps no executable bit to read.
    if cfg!(unix) {
        rows.push((
            "hook",
            "postApply: data.txt",
            "the script it runs, 'data.txt', is not executable",
        ));
    }
    rows.extend([
        ("hook", "postApply: data.txt now", named),
        ("hook", "postApply: data.txt now", named),
    ]);
    f.assert_rows(&rows);
    assert!(f.install.contains("'Get-Date'"), "{}", f.install);
}

#[test]
fn everything_a_build_cannot_do_is_named_with_its_reason() {
    let f = export(
        "spec:
  packages: [{name: tool, prefer: [script], script: ../outside.sh}]
  files:
    - {source: conf.tera, target: ~/a}
    - {source: conf, target: ~/b, strategy: Template}
    - {source: key, target: ~/c, encryption: {mode: Always, backend: age}}
    - {source: local, target: ~/d, private: true}
    - {target: ~/e, strategy: Patch, patch: {ensure: {k: v}}}
    - {source: absent, target: ~/f}
    - {source: conf, target: relative}
    - {source: conf, target: '~'}
    - {source: conf, target: ~/.}
    - {source: conf, target: /.}
    - {source: conf, target: ~/sub/..}
    - {source: conf, target: ~/kept}
  env: [{name: ONLY_MAC, value: x, platforms: [macos]}]
  aliases: [{name: pbc, command: pbcopy, platforms: [macos]}]
  system: {sysctl: {vm.swappiness: '1'}}
  scripts:
    preApply:
      - {run: touch slow, timeout: 5s, idleTimeout: 2s}
    postApply:
      - {run: read answer, interactive: true}
    preReconcile: [echo pre]
    postReconcile: [echo post]
    onDrift: [echo drift]
    onChange: [echo change]
",
        &[
            ("conf.tera", "{{ x }}"),
            ("conf", "plain"),
            ("key", "do not publish"),
            ("local", "of this machine"),
            ("../outside.sh", "exit 0"),
        ],
    );
    let limited = "it is limited to macos";
    let template = "it is a template, and the build renders none";
    let target = "its target is not a file path in the image";
    let hook = "an image build runs only the preApply and postApply hooks";
    f.assert_rows(&[
        (
            "package",
            "tool",
            "the script it runs, '../outside.sh', is outside the module",
        ),
        ("file", "~/a", template),
        ("file", "~/b", template),
        (
            "file",
            "~/c",
            "it is a secret, and the build has no key to open it",
        ),
        ("file", "~/d", "it is private to this machine"),
        (
            "file",
            "~/e",
            "it patches a file in place, which only an apply does",
        ),
        ("file", "~/f", "its source 'absent' does not exist"),
        ("file", "relative", target),
        ("file", "~", target),
        ("file", "~/.", target),
        ("file", "/.", target),
        ("file", "~/sub/..", target),
        ("env", "ONLY_MAC", limited),
        ("alias", "pbc", limited),
        (
            "system",
            "sysctl",
            "an image build has no running system to configure",
        ),
        (
            "timeout",
            "preApply: touch slow",
            "the build does not enforce its timeout of 5s",
        ),
        (
            "timeout",
            "preApply: touch slow",
            "the build does not enforce its idleTimeout of 2s",
        ),
        (
            "hook",
            "postApply: read answer",
            "it is interactive and a build has no terminal",
        ),
        ("hook", "preReconcile: echo pre", hook),
        ("hook", "postReconcile: echo post", hook),
        ("hook", "onDrift: echo drift", hook),
        ("hook", "onChange: echo change", hook),
    ]);
    // A Feature is published, so what must stay here is in none of its files.
    assert_eq!(
        entries(&f.out.path().join("m/cfgd-config/modules/m")),
        ["conf", "conf.tera", "module.yaml"]
    );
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
    - {name: _REMOTE_USER, value: r}
    - {name: _CONTAINER_USER, value: c}
    - {name: _REMOTE_USER_HOME, value: rh}
    - {name: _CONTAINER_USER_HOME, value: ch}
",
        &[],
    );
    let options = f.manifest["options"].as_object().unwrap();
    let expected = [
        ("EDITOR", "EDITOR", "vim"),
        ("http_proxy", "http_proxy", "a"),
        ("HTTP_PROXY_", "HTTP_PROXY", "b"),
        ("__X", "__X", "c"),
        ("_X_", "_X", "d"),
        ("PATH_", "PATH", "/opt/bin:$PATH"),
        ("_REMOTE_USER_", "_REMOTE_USER", "r"),
        ("_CONTAINER_USER_", "_CONTAINER_USER", "c"),
        ("_REMOTE_USER_HOME_", "_REMOTE_USER_HOME", "rh"),
        ("_CONTAINER_USER_HOME_", "_CONTAINER_USER_HOME", "ch"),
    ];
    assert_eq!(options.len(), expected.len(), "{options:?}");
    for (id, name, value) in expected {
        // Devcontainer tooling rewrites a default that holds `$`, a quote or a
        // space, so none is given and the description states the value.
        assert_eq!(options[id]["default"], "", "{id}");
        assert_eq!(
            options[id]["description"],
            format!(
                "Environment variable {name}. Left empty, it takes the module's value: {value}"
            )
        );
    }
}

#[test]
fn a_value_that_reads_the_same_everywhere_is_set_for_every_process() {
    let f = export(
        r#"spec:
  env:
    - {name: EDITOR, value: vi}
    - {name: EDITOR, value: vim -u "x" \y}
    - {name: EMPTY, value: ''}
    - {name: OTHERS, value: '~other:a~/b'}
    - {name: REFERENCE, value: '$HOME/x'}
    - {name: PRICE, value: 'costs $5'}
    - {name: HOME_BIN, value: '/opt:~/bin'}
    - {name: JUST_HOME, value: '~'}
    - {name: LINES, value: "a\nb"}
    - {name: PATH, value: /opt/bin}
    - {name: DEBIAN, value: x, platforms: [debian]}
    - {name: MIXED, value: all}
    - {name: MIXED, value: one, platforms: [debian]}
"#,
        &[],
    );
    assert_eq!(
        f.manifest["containerEnv"],
        json!({"EDITOR": r#"vim -u "x" \y"#, "EMPTY": "", "OTHERS": "~other:a~/b"})
    );
    // A login shell may start from an empty environment, so it reads them all.
    for name in ["EDITOR", "REFERENCE", "MIXED"] {
        let line = format!("cfgd_export {name} ");
        assert!(f.install.contains(&line), "{}", f.install);
    }
    let limited = export(
        "spec: {platforms: [debian], env: [{name: EDITOR, value: vim}]}\n",
        &[],
    );
    assert_eq!(limited.manifest["containerEnv"], json!({}));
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
        // An option nobody set arrives as its default, the empty string.
        succeeded(&from_default.run("debian", &[("GREETING", "")]));
        if value.is_empty() {
            assert_eq!(from_default.login_value("sh", "GREETING"), "");
            continue;
        }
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
    - {name: TILDES, value: '~/bin:~:a~/b:~other:$HOME/c:~/d'}
    - {name: TILDE_PATH, value: '~/bin:$PATH'}
",
        &[],
    );
    succeeded(&f.run("debian", &[("PATH_", "/opt/bin:$PATH")]));
    assert_eq!(f.login_value("sh", "PATH"), "/opt/bin:/image/bin");
    assert_eq!(f.login_value("sh", "BOTH"), "/home/dev/a:\\/home/dev");
    let home = f.root().join("home");
    let home = home.to_str().unwrap();
    assert_eq!(
        f.login_value("sh", "TILDES"),
        format!("{home}/bin:{home}:a~/b:~other:/home/dev/c:{home}/d")
    );
    assert_eq!(
        f.login_value("sh", "TILDE_PATH"),
        format!("{home}/bin:/opt/bin:/image/bin")
    );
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
        entries(&f.out.path().join("m/cfgd-config/modules/m")),
        ["module.yaml"]
    );
    assert_eq!(f.payload["leftOut"], json!([]));
}

// Runs the emitted Debian script, as above.
#[cfg(target_os = "linux")]
#[test]
fn a_script_gets_the_variables_and_sibling_files_an_apply_gives_it() {
    let f = export(
        "spec:
  packages:
    - name: tool
      prefer: [script]
      script: 'printf %s \"$CFGD_PHASE\" > ~/package-phase'
  env:
    - {name: GREETING, value: 'hi $WHO'}
    - {name: WHO, value: world}
    - {name: AGAIN, value: '$WHO, ~'}
    - {name: MY_BIN, value: ~/bin}
    - {name: http_proxy, value: low}
  scripts:
    preApply:
      - 'printf %s \"$CFGD_PHASE\" > ~/pre-phase; test ! -e ~/package-phase'
    postApply:
      - run: '. ./lib/common.sh && say'
        workdir: $CFGD_MODULE_DIR
        continueOnError: false
      - scripts/run.sh one 'two words'
",
        &[
            (
                "lib/common.sh",
                "say() { { echo \"$CFGD_MODULE_NAME $CFGD_PHASE $CFGD_CONTEXT $CFGD_PROFILE\"; \
                 echo \"[$GREETING] [$AGAIN] [$MY_BIN] [$http_proxy] [$HTTP_PROXY]\"; \
                 ls \"$CFGD_CONFIG_DIR/modules/m\"; } > \"$HOME/said\"; }",
            ),
            (
                "scripts/run.sh",
                "#!/bin/sh\n. \"$CFGD_MODULE_DIR/lib/common.sh\"\nprintf '%s|' \"$@\" > ~/args\n",
            ),
        ],
    );
    // The image being built has no copy of the module.
    std::fs::remove_dir_all(f._config.path().join("modules")).unwrap();
    // The option for `http_proxy` arrives in another variable's name.
    succeeded(&f.run("debian", &[("HTTP_PROXY", "chosen")]));
    let home = f.root().join("home");
    let read = |name: &str| std::fs::read_to_string(home.join(name)).unwrap();
    assert_eq!(read("pre-phase"), "preApply");
    assert_eq!(read("package-phase"), "postApply");
    assert_eq!(read("args"), "one|two words|");
    let bin = home.join("bin");
    assert_eq!(
        read("said"),
        format!(
            "m postApply apply unknown\n[hi ] [world, ~] [{}] [chosen] []\n\
             lib\nmodule.yaml\nscripts\n",
            bin.to_str().unwrap()
        )
    );
    assert_eq!(f.payload["leftOut"], json!([]));
}

// Runs the emitted Debian script, as above.
#[cfg(target_os = "linux")]
#[test]
fn what_stops_a_hook_before_its_body_continues_or_fails_as_the_hook_says() {
    for (knobs, why) in [
        ("workdir: ~/absent", "absent"),
        ("shell: pwsh, onlyIf: 'true'", "pwsh is not installed"),
        ("shell: pwsh, unless: 'true'", "pwsh is not installed"),
        ("shell: pwsh", "pwsh"),
    ] {
        for (hook, default_continues) in [("postApply", true), ("preApply", false)] {
            for (knob, continues) in [
                ("", default_continues),
                (", continueOnError: true", true),
                (", continueOnError: false", false),
            ] {
                let f = export(
                    &format!(
                        "spec:\n  scripts:\n    {hook}:\n      \
                         - {{run: touch ran, {knobs}{knob}}}\n      - touch next\n"
                    ),
                    &[],
                );
                let out = f.run("debian", &[]);
                let case = format!("{hook} {knobs}{knob}: {out:?}");
                let said = String::from_utf8_lossy(&out.stderr);
                assert!(said.contains(why), "{case}");
                assert_eq!(out.status.success(), continues, "{case}");
                let home = f.root().join("home");
                assert_eq!(home.join("next").exists(), continues, "{case}");
                assert!(!home.join("ran").exists(), "{case}");
            }
        }
    }
}

// Runs the emitted Debian script, as above.
#[cfg(target_os = "linux")]
#[test]
fn declared_files_are_installed_in_the_remote_users_home() {
    use std::os::unix::fs::PermissionsExt;

    let f = export(
        "spec:
  files:
    - {source: vimrc, target: ~/.vimrc}
    - {source: ssh, target: ~/.ssh/conf.d, permissions: '700'}
    - {source: 'it''s', target: '~/$odd name'}
  aliases:
    - {name: ll, command: 'ls -l $HOME'}
    - {name: deb, command: 'echo debian', platforms: [debian]}
    - {name: ubu, command: 'echo ubuntu', platforms: [ubuntu]}
  scripts:
    postApply: ['cat ~/.vimrc > ~/seen']
",
        &[
            ("vimrc", "set nu"),
            ("ssh/a", "a"),
            ("ssh/deep/b", "b"),
            ("it's", "odd"),
        ],
    );
    let dev = f.root().join("dev");
    std::fs::create_dir_all(&dev).unwrap();
    std::fs::write(dev.join(".vimrc"), "the image's own").unwrap();
    f.stand_in("chown", "echo \"$@\" >> \"$HOME/chowned\"");
    let user = [
        ("_REMOTE_USER", "dev"),
        ("_REMOTE_USER_HOME", dev.to_str().unwrap()),
    ];
    // A devcontainer build makes every file of a Feature executable.
    let script = f.out.path().join("m/cfgd-config/modules/m/vimrc");
    cfgd_core::set_file_permissions(&script, 0o755).unwrap();
    succeeded(&f.run("debian", &user));
    succeeded(&f.run("debian", &user));

    let read = |name: &str| std::fs::read_to_string(dev.join(name)).unwrap();
    let mode = |name: &str| dev.join(name).metadata().unwrap().permissions().mode() & 0o777;
    assert_eq!(read(".vimrc"), "set nu");
    assert_eq!(mode(".vimrc") & 0o111, 0);
    assert_eq!(read(".vimrc.cfgd-backup"), "the image's own");
    assert_eq!(read(".ssh/conf.d/a"), "a");
    assert_eq!(read(".ssh/conf.d/deep/b"), "b");
    assert_eq!(mode(".ssh/conf.d"), 0o700);
    assert_eq!(read("$odd name"), "odd");
    assert_eq!(read("seen"), "set nu");
    assert_eq!(
        read("chowned"),
        format!("-RhP dev: {0}\n-RhP dev: {0}\n", dev.to_str().unwrap())
    );
    assert!(!f.root().join("home/.vimrc").exists());

    // Read by an interactive shell, and named once however often it is built.
    assert_eq!(read(".bashrc").matches("aliases/m.sh").count(), 1);
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    let out = std::process::Command::new("bash")
        .args(["-ic", "alias ll deb; alias ubu"])
        .env_clear()
        .env(search_path::VARIABLE, search_path::holding(&[]))
        .env("HOME", &dev)
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!(
            "alias ll='ls -l {}'\nalias deb='echo debian'\n",
            dev.to_str().unwrap()
        )
    );
}

// Runs the emitted Debian script, as above.
#[cfg(target_os = "linux")]
#[test]
fn a_file_the_image_holds_is_kept_beside_each_one_that_displaces_it() {
    let f = export(
        "spec:
  files:
    - {source: conf, target: ~/conf/}
    - {source: conf, target: ~/tree/./leaf}
    - {source: conf, target: ~/same}
",
        &[("conf", "the module's")],
    );
    let home = f.root().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("same"), "the module's").unwrap();
    f.stand_in("date", "echo 20260102T030405Z");
    let read = |name: &str| std::fs::read_to_string(home.join(name)).unwrap();
    for held in ["first", "second", "third"] {
        std::fs::write(home.join("conf"), held).unwrap();
        succeeded(&f.run("debian", &[]));
        assert_eq!(read("conf"), "the module's");
    }
    // One more build finds the module's own file there and keeps no copy of it.
    succeeded(&f.run("debian", &[]));
    assert_eq!(
        entries(&home),
        [
            "conf",
            "conf.cfgd-backup",
            "conf.cfgd-backup.20260102T030405Z",
            "conf.cfgd-backup.20260102T030405Z-1",
            "same",
            "tree"
        ]
    );
    assert_eq!(read("conf.cfgd-backup"), "first");
    assert_eq!(read("conf.cfgd-backup.20260102T030405Z"), "second");
    assert_eq!(read("conf.cfgd-backup.20260102T030405Z-1"), "third");
    assert_eq!(entries(&home.join("tree")), ["leaf"]);
}

// Runs the emitted Debian script, as above, with the host's own `dpkg`.
#[cfg(target_os = "linux")]
#[test]
fn a_floor_is_met_by_every_version_an_apply_accepts() {
    for (installed, declared, meets) in [
        ("2.3-1ubuntu1", "v2.3", true),
        ("9.0-1", "v2.3", true),
        ("1.6-2.1", "1.6.0", true),
        ("2.1.3-1", "2.1.3-2", true),
        ("9.1.0-1", ">=9", true),
        ("1.5.9-1", "1.6.0", false),
        ("2.2-1", "v2.3", false),
    ] {
        let f = export(
            &format!("spec:\n  packages: [{{name: vim, minVersion: '{declared}'}}]\n"),
            &[],
        );
        f.stand_in("apt-get", "exit 0");
        f.stand_in("dpkg-query", &format!("printf %s '{installed}'"));
        // Only a Debian-family host has it.
        if !f.orders_versions_with_dpkg() {
            return;
        }
        let out = f.run("debian", &[]);
        assert_eq!(out.status.success(), meets, "{installed}: {out:?}");
        let said = String::from_utf8(out.stderr).unwrap();
        let line = format!("vim {installed} is below the declared minVersion {declared}\n");
        assert_eq!(said.contains(&line), !meets, "{said}");
    }
}

// Runs the emitted Debian script, as above.
#[cfg(target_os = "linux")]
#[test]
fn an_apt_package_below_its_declared_floor_fails_the_build_by_name() {
    let f = export(
        "spec:
  packages:
    - {name: neovim, minVersion: '0.9'}
    - {name: curl}
",
        &[],
    );
    f.stand_in("apt-get", "exit 0");
    if !f.orders_versions_with_dpkg() {
        return;
    }
    for (installed, meets) in [
        ("0.7.2-7", false),
        ("0.9.0-1", true),
        ("0.10.1-1", true),
        ("1:0.1-1", true),
    ] {
        f.stand_in(
            "dpkg-query",
            &format!("test \"$4\" = neovim && printf %s '{installed}'"),
        );
        let out = f.run("debian", &[]);
        assert_eq!(out.status.success(), meets, "{installed}: {out:?}");
        let said = String::from_utf8(out.stderr).unwrap();
        let line = format!("neovim {installed} is below the declared minVersion 0.9");
        assert_eq!(said.contains(&line), !meets, "{said}");
    }
}

// Runs the emitted Debian script, as above.
#[cfg(target_os = "linux")]
#[test]
fn a_module_for_one_distribution_does_nothing_in_the_other() {
    let f = export(
        "spec:
  platforms: [ubuntu]
  env: [{name: EDITOR, value: vim}]
  files: [{source: conf, target: ~/conf}]
  scripts: {postApply: [touch ran]}
",
        &[("conf", "x")],
    );
    succeeded(&f.run("debian", &[]));
    assert_eq!(entries(&f.root().join("home")), [""; 0]);
    assert_eq!(entries(&f.root().join("profile.d")), [""; 0]);
    succeeded(&f.run("ubuntu", &[]));
    assert_eq!(entries(&f.root().join("home")), ["conf", "ran"]);
}

// Creates links, which a Windows host may refuse an unprivileged user.
#[cfg(unix)]
#[test]
fn a_link_in_the_module_is_followed_inside_it_and_named_when_it_leaves() {
    let build = || {
        let config = tempfile::tempdir().unwrap();
        let module = config.path().join("modules/m");
        std::fs::create_dir_all(module.join("dir")).unwrap();
        std::fs::create_dir_all(module.join(".git")).unwrap();
        std::fs::write(
            config.path().join("cfgd.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec: {}\n",
        )
        .unwrap();
        std::fs::write(
            module.join("module.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: m\nspec:\n  \
             files:\n    - {source: key, target: ~/key, \
             encryption: {mode: Always, backend: age}}\n",
        )
        .unwrap();
        std::fs::write(module.join("dir/file"), "kept").unwrap();
        std::fs::write(module.join("key"), "do not publish").unwrap();
        std::fs::write(config.path().join("host"), "of this host").unwrap();
        for (target, link) in [
            ("dir/file", "to-file"),
            ("dir", "to-dir"),
            ("key", "to-key"),
            ("../../host", "to-host"),
        ] {
            cfgd_core::create_symlink(Path::new(target), &module.join(link)).unwrap();
        }
        config
    };
    let temp = || tempfile::tempdir().unwrap();
    let f = export_from(build(), temp(), temp());
    let copy = f.out.path().join("m/cfgd-config/modules/m");
    assert_eq!(entries(&copy), ["dir", "module.yaml", "to-dir", "to-file"]);
    assert_eq!(
        std::fs::read_to_string(copy.join("to-file")).unwrap(),
        "kept"
    );
    assert_eq!(
        std::fs::read_to_string(copy.join("to-dir/file")).unwrap(),
        "kept"
    );
    f.assert_rows(&[
        (
            "file",
            "to-host",
            "the file it links to is outside the module",
        ),
        (
            "file",
            "to-key",
            "the file it links to is private or secret",
        ),
        (
            "file",
            "~/key",
            "it is a secret, and the build has no key to open it",
        ),
    ]);
}

// Runs the emitted Debian script, as above.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn a_file_kept_in_a_git_repository_is_fetched_into_the_feature() {
    let _local =
        cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let repo = cfgd_core::test_helpers::BareGitRepo::builder()
        .commit("add", &[("nvim/init.lua", "x"), ("vimrc", "y")])
        .build();
    let url = repo.url();
    let url = url.trim_end_matches('/');
    let f = export(
        &format!(
            "spec:\n  files:\n    - {{source: {url}, target: ~/all}}\n    \
             - {{source: '{url}//nvim', target: ~/.config/nvim}}\n    \
             - {{source: '{url}//absent', target: ~/absent}}\n"
        ),
        &[],
    );
    let reason = format!("its source '{url}//absent' does not exist");
    f.assert_rows(&[("file", "~/absent", &reason)]);
    succeeded(&f.run("debian", &[]));
    let home = f.root().join("home");
    assert_eq!(entries(&home.join("all")), ["nvim", "vimrc"]);
    assert_eq!(entries(&home.join(".config/nvim")), ["init.lua"]);
}

#[test]
fn a_second_export_drops_the_files_the_module_no_longer_has() {
    let f = export("spec: {}\n", &[("old", "x")]);
    let copy = f.out.path().join("m/cfgd-config/modules/m");
    assert_eq!(entries(&copy), ["module.yaml", "old"]);
    std::fs::remove_file(f._config.path().join("modules/m/old")).unwrap();
    let f = export_from(f._config, f._state, f.out);
    assert_eq!(
        entries(&f.out.path().join("m/cfgd-config/modules/m")),
        ["module.yaml"]
    );
}

#[test]
fn an_export_over_the_module_itself_is_refused_and_one_inside_it_skips_its_own_output() {
    let f = export("spec: {}\n", &[("kept", "x")]);
    let modules = f._config.path().join("modules");
    let run = |dir: &Path| {
        let cli = common::cli_for(f._config.path(), f._state.path());
        let (printer, _cap) = Printer::for_test_doc();
        cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
            module::cmd_module_export(
                run,
                "m",
                &cfgd::cli::ExportFormat::Devcontainer,
                Some(dir.to_str().unwrap()),
            )
        })
    };
    let refused = run(&modules).unwrap_err().to_string();
    assert!(refused.contains("written over the module"), "{refused}");
    assert_eq!(entries(&modules.join("m")), ["kept", "module.yaml"]);

    run(&modules.join("m/out")).unwrap();
    let copy = modules.join("m/out/m/cfgd-config/modules/m");
    assert_eq!(entries(&copy), ["kept", "module.yaml", "out"]);
    assert_eq!(entries(&copy.join("out")), [""; 0]);
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}
