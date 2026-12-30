//! A file one part of a config deploys whole and another part edits, driven
//! through the real binary: one apply writes the content and then the edit, and
//! nothing is pending after it.

use std::path::{Path, PathBuf};

mod cfgd_binary;
use cfgd::cli::paths::DirSources;
use cfgd::cli::startup::StartupDocument;
use cfgd::cli::{Cli, HermeticParse};
use cfgd_binary::cfgd_bin;
use cfgd_core::output::{OutputFormat, Printer, Verbosity};
use cfgd_core::test_helpers::{EnvVarGuard, ToolShim};

/// A config over one live directory, `{live}` in every text below.
struct Fixture {
    name: &'static str,
    /// The `spec` of the profile.
    profile: &'static str,
    /// The files of each module the profile lists.
    modules: &'static [(&'static str, &'static str)],
    /// The file that is both, under the live directory, and what makes its content.
    file: &'static str,
    source: &'static str,
    /// What the edit leaves in it.
    edit: &'static str,
}

const PATCH: &str = "strategy: Patch\n      patch:\n        ensure: {patched: true}";

const FIXTURES: &[Fixture] = &[
    Fixture {
        name: "a profile's copy and its patch",
        profile: "files:\n    managed:\n    - target: \"{live}/app.yaml\"\n      source: files/app.yaml\n      strategy: Copy\n    - target: \"{live}/app.yaml\"\n      {patch}\n",
        modules: &[],
        file: "app.yaml",
        source: "files/app.yaml",
        edit: "patched: true",
    },
    Fixture {
        name: "a profile's copy and its patch under another spelling",
        profile: "files:\n    managed:\n    - target: \"{live}/app.yaml\"\n      source: files/app.yaml\n      strategy: Copy\n    - target: ~/live/app.yaml\n      {patch}\n",
        modules: &[],
        file: "app.yaml",
        source: "files/app.yaml",
        edit: "patched: true",
    },
    Fixture {
        name: "a profile's patch ahead of its copy",
        profile: "files:\n    managed:\n    - target: \"{live}/app.yaml\"\n      {patch}\n    - target: \"{live}/app.yaml\"\n      source: files/app.yaml\n      strategy: Copy\n",
        modules: &[],
        file: "app.yaml",
        source: "files/app.yaml",
        edit: "patched: true",
    },
    Fixture {
        name: "a module's patch of a profile's copy",
        profile: "modules: [m]\n  files:\n    managed:\n    - target: \"{live}/app.yaml\"\n      source: files/app.yaml\n      strategy: Copy\n",
        modules: &[("m", "- target: \"{live}/app.yaml\"\n      {patch}\n")],
        file: "app.yaml",
        source: "files/app.yaml",
        edit: "patched: true",
    },
    Fixture {
        name: "a module's patch of a profile's template",
        profile: "modules: [m]\n  files:\n    managed:\n    - target: \"{live}/app.yaml\"\n      source: files/app.yaml.tera\n",
        modules: &[("m", "- target: \"{live}/app.yaml\"\n      {patch}\n")],
        file: "app.yaml",
        source: "files/app.yaml.tera",
        edit: "patched: true",
    },
    Fixture {
        name: "a module's patch of a profile's hard link",
        profile: "modules: [m]\n  files:\n    managed:\n    - target: \"{live}/app.yaml\"\n      source: files/app.yaml\n      strategy: Hardlink\n",
        modules: &[("m", "- target: \"{live}/app.yaml\"\n      {patch}\n")],
        file: "app.yaml",
        source: "files/app.yaml",
        edit: "patched: true",
    },
    Fixture {
        name: "a profile's patch of a module's copy",
        profile: "modules: [m]\n  files:\n    managed:\n    - target: \"{live}/app.yaml\"\n      {patch}\n",
        modules: &[(
            "m",
            "- target: \"{live}/app.yaml\"\n      source: files/app.yaml\n      strategy: Copy\n",
        )],
        file: "app.yaml",
        source: "modules/m/files/app.yaml",
        edit: "patched: true",
    },
    Fixture {
        name: "a module's patch of a later module's copy",
        profile: "modules: [a, m]\n",
        modules: &[
            ("a", "- target: \"{live}/app.yaml\"\n      {patch}\n"),
            (
                "m",
                "- target: \"{live}/app.yaml\"\n      source: files/app.yaml\n      strategy: Copy\n",
            ),
        ],
        file: "app.yaml",
        source: "modules/m/files/app.yaml",
        edit: "patched: true",
    },
    Fixture {
        name: "a profile's patch of a file in its copied directory",
        profile: "files:\n    managed:\n    - target: \"{live}/tree\"\n      source: files/tree\n      strategy: Copy\n    - target: \"{live}/tree/app.yaml\"\n      {patch}\n",
        modules: &[],
        file: "tree/app.yaml",
        source: "files/tree/app.yaml",
        edit: "patched: true",
    },
    Fixture {
        name: "a module's patch of a file in its own copied directory",
        profile: "modules: [m]\n",
        modules: &[(
            "m",
            "- target: \"{live}/tree/app.yaml\"\n      {patch}\n    - target: \"{live}/tree\"\n      source: files/tree\n      strategy: Copy\n",
        )],
        file: "tree/app.yaml",
        source: "modules/m/files/tree/app.yaml",
        edit: "patched: true",
    },
    #[cfg(target_os = "linux")]
    Fixture {
        name: "the variables of a profile that copies the rc file",
        profile: "env:\n  - name: DEMO\n    value: one\n  files:\n    managed:\n    - target: \"{live}/.bashrc\"\n      source: files/app.yaml\n      strategy: Copy\n",
        modules: &[],
        file: ".bashrc",
        source: "files/app.yaml",
        edit: ".cfgd.env",
    },
    #[cfg(target_os = "linux")]
    Fixture {
        name: "the variables of a profile whose module copies the rc file",
        profile: "modules: [m]\n  env:\n  - name: DEMO\n    value: one\n",
        modules: &[(
            "m",
            "- target: \"{live}/.bashrc\"\n      source: files/app.yaml\n      strategy: Copy\n",
        )],
        file: ".bashrc",
        source: "modules/m/files/app.yaml",
        edit: ".cfgd.env",
    },
];

const WHOLE: &str = "whole: cfgd\n";

struct Machine {
    root: tempfile::TempDir,
    fixture: &'static Fixture,
}

impl Machine {
    fn new(fixture: &'static Fixture) -> Self {
        let machine = Self {
            root: tempfile::tempdir().unwrap(),
            fixture,
        };
        let config = machine.config();
        std::fs::create_dir_all(machine.live()).unwrap();
        let header = |kind: &str, name: &str| {
            format!(
                "apiVersion: cfgd.io/v1alpha1\nkind: {kind}\nmetadata:\n  name: {name}\nspec:\n  "
            )
        };
        write(
            &config.join("cfgd.yaml"),
            &format!("{}profile: work\n", header("Config", "t")),
        );
        write(
            &config.join("profiles").join("work.yaml"),
            &format!(
                "{}{}",
                header("Profile", "work"),
                machine.filled(fixture.profile)
            ),
        );
        for (name, files) in fixture.modules {
            write(
                &config.join("modules").join(name).join("module.yaml"),
                &format!(
                    "{}files:\n    {}",
                    header("Module", name),
                    machine.filled(files)
                ),
            );
        }
        write(&config.join(fixture.source), WHOLE);
        machine
    }

    fn filled(&self, text: &str) -> String {
        text.replace("{live}", &cfgd_core::to_posix_string(self.live()))
            .replace("{patch}", PATCH)
    }

    fn config(&self) -> PathBuf {
        self.root.path().join("config")
    }

    /// The home for the rc file, and a directory in it for every other file.
    fn live(&self) -> PathBuf {
        match self.fixture.file {
            ".bashrc" => self.root.path().to_path_buf(),
            _ => self.root.path().join("live"),
        }
    }

    fn file(&self) -> PathBuf {
        self.live().join(self.fixture.file)
    }

    /// Whether `args` succeeded, and what it printed.
    ///
    /// A binary the tests build resolves no real home for the shell surface, so a
    /// fixture over the rc file runs in this process, whose home the caller sets.
    fn cfgd(&self, args: &[&str]) -> (bool, String) {
        if self.fixture.file == ".bashrc" {
            return self.in_process(args);
        }
        let out = cfgd_bin()
            .unwrap()
            .args(args)
            .arg("--config")
            .arg(self.config().join("cfgd.yaml"))
            .env("HOME", self.root.path())
            .env("USERPROFILE", self.root.path())
            .output()
            .expect("run cfgd");
        let printed = [out.stdout, out.stderr].concat();
        (
            out.status.success(),
            String::from_utf8_lossy(&printed).into_owned(),
        )
    }

    fn in_process(&self, args: &[&str]) -> (bool, String) {
        let config = cfgd_core::to_posix_string(self.config().join("cfgd.yaml"));
        let state = cfgd_core::to_posix_string(self.root.path().join("state"));
        let cache = cfgd_core::to_posix_string(self.root.path().join("cache"));
        let whole = [
            &["cfgd", "--config", &config, "--state-dir", &state],
            &["--cache-dir", &cache][..],
            args,
        ]
        .concat();
        let cli = Cli::try_parse_hermetic(whole).unwrap();
        let (printer, printed) = match args.contains(&"json") {
            true => Printer::for_test_with_format(OutputFormat::Json),
            false => Printer::for_test_at(Verbosity::Normal),
        };
        let startup = StartupDocument::load(&cli.config);
        let ran = cfgd::cli::execute(&cli, &printer, &DirSources::all_default(), &startup);
        let mut printed = printed.lock().unwrap().clone();
        if let Err(error) = &ran {
            printed.push_str(&format!("{error:?}"));
        }
        (ran.is_ok(), printed)
    }

    /// The home, login shell and session manager the in-process runs meet.
    fn enter(&self) -> impl Sized {
        (
            ToolShim::install(cfgd_core::SYSTEMCTL_BIN_ENV, 0, "", ""),
            EnvVarGuard::set("SHELL", "/bin/bash"),
            cfgd_core::with_test_home_guard(self.root.path()),
        )
    }

    fn planned(&self, args: &[&str]) -> serde_json::Value {
        let out = self.cfgd(&[&["-o", "json", "plan"], args].concat());
        assert!(out.0, "{}", out.1);
        let from = out.1.find('{').unwrap();
        serde_json::Deserializer::from_str(&out.1[from..])
            .into_iter()
            .next()
            .unwrap()
            .unwrap()
    }

    /// One apply, after which the file holds the content and the edit, and no
    /// command finds anything to do or anything that drifted.
    fn applies_once(&self, whole: &str, when: &str) {
        let name = self.fixture.name;
        let out = self.cfgd(&["apply", "--yes"]);
        assert!(out.0, "{name}, {when}: {}", out.1);
        let held = read(&self.file());
        assert!(
            held.contains(whole.trim_end()) && held.contains(self.fixture.edit),
            "{name}, {when}: {held}\n{}",
            out.1
        );
        let plan = self.planned(&[]);
        assert_eq!(plan["totalActions"], 0, "{name}, {when}: {plan:#}");
        for check in ["diff", "status", "verify", "compliance"] {
            let args = match check {
                "compliance" => vec!["-o", "json", check],
                "status" => vec![check, "--scan", "--exit-code"],
                _ => vec![check, "--exit-code"],
            };
            let out = self.cfgd(&args);
            assert!(
                out.0 && !out.1.contains("Violation"),
                "{name}, {when}, {check}: {}",
                out.1
            );
        }
        let out = self.cfgd(&["apply", "--yes"]);
        assert!(
            out.1.contains(cfgd_core::reconciler::MSG_NOTHING_TO_DO),
            "{name}, {when}: {}",
            out.1
        );
        assert_eq!(read(&self.file()), held, "{name}, {when}");
    }
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[test]
#[serial_test::serial]
fn one_apply_writes_a_file_whole_and_then_edits_it_and_leaves_nothing_to_do() {
    let mut failed = Vec::new();
    for fixture in FIXTURES {
        let checked = std::panic::catch_unwind(|| {
            let machine = Machine::new(fixture);
            let _shell = machine.enter();
            machine.applies_once(WHOLE, "on a fresh machine");

            std::fs::write(machine.file(), "by: hand\n").unwrap();
            machine.applies_once(WHOLE, "after an edit by hand");
            assert!(!read(&machine.file()).contains("by: hand"));

            write(&machine.config().join(fixture.source), "whole: changed\n");
            machine.applies_once("whole: changed\n", "after the source changed");
        });
        if checked.is_err() {
            failed.push(fixture.name);
        }
    }
    assert!(failed.is_empty(), "the panics above say why: {failed:#?}");
}

/// The diff of a whole write shows the content with the edit in it, since that is
/// what the apply leaves.
#[test]
fn a_preview_of_a_whole_write_keeps_the_edit_out_of_what_it_takes_away() {
    let machine = Machine::new(&FIXTURES[3]);
    machine.applies_once(WHOLE, "on a fresh machine");
    write(
        &machine.config().join(machine.fixture.source),
        "whole: changed\n",
    );
    let out = machine.cfgd(&["plan"]);
    let text = out.1;
    assert!(
        text.contains("+whole: changed") || text.contains("+ whole: changed"),
        "{text}"
    );
    assert!(
        !text.contains("-patched") && !text.contains("- patched"),
        "{text}"
    );
}

/// The line of an rc file cfgd also deploys is planned among the files, and the
/// selectors of the shell group still pick it.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn the_shell_selectors_pick_the_line_of_an_rc_file_the_profile_deploys() {
    let fixture = FIXTURES.iter().find(|f| f.file == ".bashrc").unwrap();
    let machine = Machine::new(fixture);
    let _shell = machine.enter();
    let planned = |args: &[&str]| {
        let plan = machine.planned(args).to_string();
        (plan.contains("inject"), plan.contains("\"create\""))
    };
    assert_eq!(planned(&[]), (true, true));
    assert_eq!(planned(&["--skip", "bootstrap.shell"]), (false, true));
    assert!(planned(&["--only", "bootstrap.shell"]).0);
    assert!(planned(&["--phase", "bootstrap.shell"]).0);
    assert!(planned(&["--phase", "bootstrap"]).0);
    assert_eq!(planned(&["--phase", "files"]), (true, true));
}

/// A run of one module leaves the profile out, and still finds a file the profile
/// and the module share as the last full apply left it.
#[test]
fn a_run_of_the_module_alone_leaves_a_shared_file_as_it_is() {
    for fixture in FIXTURES {
        let [("m", files)] = fixture.modules else {
            continue;
        };
        if fixture.file == ".bashrc" {
            continue;
        }
        let machine = Machine::new(fixture);
        machine.applies_once(WHOLE, "on a fresh machine");
        let held = read(&machine.file());
        let plan = machine.planned(&["--module", "m"]);
        assert_eq!(plan["totalActions"], 0, "{}: {plan:#}", fixture.name);
        let mut runs = vec![vec!["apply", "--module", "m", "--yes"]];
        if files.contains("{patch}") {
            runs.push(vec!["diff", "--module", "m", "--exit-code"]);
            runs.push(vec!["verify", "--module", "m", "--exit-code"]);
            runs.push(vec!["status", "--module", "m", "--scan", "--exit-code"]);
        }
        for args in runs {
            let out = machine.cfgd(&args);
            assert!(out.0, "{}, {args:?}: {}", fixture.name, out.1);
        }
        assert_eq!(read(&machine.file()), held, "{}", fixture.name);
    }
}
