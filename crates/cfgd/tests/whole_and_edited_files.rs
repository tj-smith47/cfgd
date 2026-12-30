//! A file one part of a config deploys whole and another part writes to, driven
//! through the real binary. A patch of it is refused by every command that reads
//! the config, naming both entries. cfgd's own line in an rc file follows the
//! content in the same run, and nothing is pending after it.

use std::path::{Path, PathBuf};

use cfgd_test_fixtures as common;

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

const PATCH: &str = "strategy: Patch\n      patch:\n        ensure: {patched: true}";

const WHOLE: &str = "whole: cfgd\n";

fn document(kind: &str, name: &str, spec: &str) -> String {
    format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: {kind}\nmetadata:\n  name: {name}\nspec:\n  {spec}"
    )
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

/// A config directory, and a home with a `live` directory in it. In every text
/// given to it `{live}` and `{config}` are those directories.
struct Machine {
    root: tempfile::TempDir,
}

impl Machine {
    fn new(profile: &str, modules: &[(&str, &str)]) -> Self {
        let machine = Self {
            root: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir_all(machine.live()).unwrap();
        write(
            &machine.config().join("cfgd.yaml"),
            &document(
                "Config",
                "t",
                "profile: work\n  daemon:\n    enabled: true\n    reconcile:\n      interval: 1h\n      driftPolicy: Auto\n  compliance:\n    enabled: true\n",
            ),
        );
        machine.profile(profile);
        for (name, spec) in modules {
            write(
                &machine
                    .config()
                    .join("modules")
                    .join(name)
                    .join("module.yaml"),
                &document("Module", name, &machine.filled(spec)),
            );
        }
        machine
    }

    fn profile(&self, spec: &str) {
        write(
            &self.config().join("profiles").join("work.yaml"),
            &document("Profile", "work", &self.filled(spec)),
        );
    }

    fn filled(&self, text: &str) -> String {
        text.replace("{live}", &cfgd_core::to_posix_string(self.live()))
            .replace("{config}", &cfgd_core::to_posix_string(self.config()))
            .replace("{patch}", PATCH)
    }

    fn config(&self) -> PathBuf {
        self.root.path().join("config")
    }

    fn live(&self) -> PathBuf {
        self.root.path().join("live")
    }

    /// The exit code, and what was printed.
    fn cfgd(&self, args: &[&str]) -> (i32, String) {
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
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&printed).into_owned(),
        )
    }

    fn succeeds(&self, args: &[&str]) -> String {
        let (code, printed) = self.cfgd(args);
        assert_eq!(code, 0, "{args:?}: {printed}");
        printed
    }

    /// What each file a test names under the live directory holds.
    fn held(&self) -> Vec<Option<String>> {
        ["app.yaml", "tree/app.yaml", "tree/sub/app.yaml", "ran"]
            .iter()
            .map(|file| self.live().join(file))
            .map(|file| file.exists().then(|| read(&file)))
            .collect()
    }

    /// Every command that reads the config, over all of it and over each of
    /// `modules` alone, stops at `refusal` and leaves the machine as it was.
    fn refuses(&self, modules: &[&str], refusal: &str, case: &str) {
        let refusal = self.filled(refusal);
        let before = self.held();
        let mut runs: Vec<Vec<&str>> = vec![vec!["compliance"]];
        let mut scopes: Vec<Vec<&str>> = vec![vec![]];
        scopes.extend(modules.iter().map(|module| vec!["--module", *module]));
        for scope in scopes {
            for verb in [
                &["plan"][..],
                &["apply", "--yes"],
                &["apply", "--dry-run"],
                &["diff"],
                &["status"],
                &["status", "--scan"],
                &["verify"],
            ] {
                runs.push([verb, &scope].concat());
            }
        }
        for args in runs {
            let (code, printed) = self.cfgd(&args);
            assert!(printed.contains(&refusal), "{case}, {args:?}: {printed}");
            assert_eq!(code, 4, "{case}, {args:?}: {printed}");
            assert_eq!(self.held(), before, "{case}, {args:?}");
        }
    }
}

/// A config that patches a file it deploys whole.
struct Refused {
    name: &'static str,
    /// The `spec` of the profile, and of each module.
    profile: &'static str,
    modules: &'static [(&'static str, &'static str)],
    refusal: &'static str,
}

const PROFILE: &str = "profile 'work' ({config}/profiles/work.yaml)";
const MODULE: &str = "module 'm' ({config}/modules/m/module.yaml)";

const REFUSED: &[Refused] = &[
    Refused {
        name: "a profile's copy and its patch",
        profile: "files:\n    managed:\n    - target: \"{live}/app.yaml\"\n      source: files/app.yaml\n      strategy: Copy\n    - target: \"{live}/app.yaml\"\n      {patch}\n",
        modules: &[],
        refusal: "{P} deploys {live}/app.yaml whole, and {P} patches it",
    },
    Refused {
        name: "a profile's patch ahead of its copy, under another spelling",
        profile: "files:\n    managed:\n    - target: ~/live/app.yaml\n      {patch}\n    - target: \"{live}/app.yaml\"\n      source: files/app.yaml\n      strategy: Copy\n",
        modules: &[],
        refusal: "{P} deploys {live}/app.yaml whole, and {P} patches it",
    },
    Refused {
        name: "a module's patch of a profile's template",
        profile: "modules: [m]\n  files:\n    managed:\n    - target: \"{live}/app.yaml\"\n      source: files/app.yaml.tera\n",
        modules: &[(
            "m",
            "files:\n    - target: \"{live}/app.yaml\"\n      {patch}\n",
        )],
        refusal: "{P} deploys {live}/app.yaml whole, and {M} patches it",
    },
    Refused {
        name: "a module's patch of a profile's hard link",
        profile: "modules: [m]\n  files:\n    managed:\n    - target: \"{live}/app.yaml\"\n      source: files/app.yaml\n      strategy: Hardlink\n",
        modules: &[(
            "m",
            "files:\n    - target: \"{live}/app.yaml\"\n      {patch}\n",
        )],
        refusal: "{P} deploys {live}/app.yaml whole, and {M} patches it",
    },
    Refused {
        name: "a module's patch of a file the profile links by default",
        profile: "modules: [m]\n  files:\n    managed:\n    - target: \"{live}/app.yaml\"\n      source: files/app.yaml\n",
        modules: &[(
            "m",
            "files:\n    - target: \"{live}/app.yaml\"\n      {patch}\n",
        )],
        refusal: "{P} deploys {live}/app.yaml whole, and {M} patches it",
    },
    Refused {
        name: "a module's patch of a file the profile decrypts a secret into",
        profile: "modules: [m]\n  secrets:\n  - source: files/app.enc\n    target: \"{live}/app.yaml\"\n",
        modules: &[(
            "m",
            "files:\n    - target: \"{live}/app.yaml\"\n      {patch}\n",
        )],
        refusal: "{P} deploys {live}/app.yaml whole, and {M} patches it",
    },
    Refused {
        name: "a profile's patch of a module's copy",
        profile: "modules: [m]\n  files:\n    managed:\n    - target: \"{live}/app.yaml\"\n      {patch}\n",
        modules: &[(
            "m",
            "files:\n    - target: \"{live}/app.yaml\"\n      source: files/app.yaml\n      strategy: Copy\n",
        )],
        refusal: "{M} deploys {live}/app.yaml whole, and {P} patches it",
    },
    Refused {
        name: "a module's patch of a later module's copy",
        profile: "modules: [a, m]\n",
        modules: &[
            (
                "a",
                "files:\n    - target: \"{live}/app.yaml\"\n      {patch}\n",
            ),
            (
                "m",
                "files:\n    - target: \"{live}/app.yaml\"\n      source: files/app.yaml\n      strategy: Copy\n",
            ),
        ],
        refusal: "{M} deploys {live}/app.yaml whole, and {A} patches it",
    },
    Refused {
        name: "two modules that each patch the file the other copies",
        profile: "modules: [a, m]\n",
        modules: &[
            (
                "a",
                "files:\n    - target: \"{live}/tree/app.yaml\"\n      source: files/app.yaml\n      strategy: Copy\n    - target: \"{live}/app.yaml\"\n      {patch}\n",
            ),
            (
                "m",
                "files:\n    - target: \"{live}/app.yaml\"\n      source: files/app.yaml\n      strategy: Copy\n    - target: \"{live}/tree/app.yaml\"\n      {patch}\n",
            ),
        ],
        refusal: "{M} deploys {live}/app.yaml whole, and {A} patches it",
    },
    Refused {
        name: "a profile's patch of a file in a module's copied directory",
        profile: "modules: [m]\n  files:\n    managed:\n    - target: \"{live}/tree/sub/app.yaml\"\n      {patch}\n",
        modules: &[(
            "m",
            "files:\n    - target: \"{live}/tree\"\n      source: files/tree\n      strategy: Copy\n",
        )],
        refusal: "{M} deploys {live}/tree/sub/app.yaml whole in {live}/tree, and {P} patches it",
    },
    Refused {
        name: "a module's script patch of its own copy",
        profile: "modules: [m]\n",
        modules: &[(
            "m",
            "files:\n    - target: \"{live}/app.yaml\"\n      source: files/app.yaml\n      strategy: Copy\n    - target: ~/live/app.yaml\n      strategy: Patch\n      patch:\n        script: \"echo ran >> '{live}/ran'; cat\"\n",
        )],
        refusal: "{M} deploys {live}/app.yaml whole, and {M} patches it",
    },
    Refused {
        name: "a module's patch of its own copy under one spelling",
        profile: "modules: [m]\n",
        modules: &[(
            "m",
            "files:\n    - target: \"{live}/app.yaml\"\n      source: files/app.yaml\n      strategy: Copy\n    - target: \"{live}/app.yaml\"\n      {patch}\n",
        )],
        refusal: "{M}: config error: invalid config: module file '{live}/app.yaml' is deployed whole and patched",
    },
];

impl Refused {
    fn machine(&self) -> Machine {
        let machine = Machine::new(self.profile, self.modules);
        for from in [
            machine.config(),
            machine.config().join("modules/a"),
            machine.config().join("modules/m"),
        ] {
            for file in ["app.yaml", "app.yaml.tera", "app.enc", "tree/sub/app.yaml"] {
                write(&from.join("files").join(file), WHOLE);
            }
        }
        machine
    }

    fn refusal(&self) -> String {
        let module = "module 'a' ({config}/modules/a/module.yaml)";
        let named = self.refusal.replace("{P}", PROFILE);
        let named = named.replace("{M}", MODULE).replace("{A}", module);
        named + ": keep only the patch, or put its keys in the whole file"
    }
}

#[test]
fn a_patch_of_a_file_the_config_deploys_whole_is_refused_by_every_command() {
    let mut failed = Vec::new();
    for case in REFUSED {
        let checked = std::panic::catch_unwind(|| {
            let machine = case.machine();
            let modules: Vec<&str> = case.modules.iter().map(|(name, _)| *name).collect();
            machine.refuses(&modules, &case.refusal(), case.name);

            // A file of the user's is left as it is, one that does not parse too.
            write(&machine.live().join("app.yaml"), "mine: [\n");
            write(&machine.live().join("tree/sub/app.yaml"), "mine: [\n");
            machine.refuses(&modules, &case.refusal(), case.name);
        });
        if checked.is_err() {
            failed.push(case.name);
        }
    }
    assert!(failed.is_empty(), "the panics above say why: {failed:#?}");
}

/// A machine that ran the copy meets the refusal when the patch is added, and each
/// of the two ways out the message names ends it.
#[test]
fn a_patch_added_to_a_deployed_file_is_refused_until_one_of_the_two_entries_goes() {
    let copy = "files:\n    - target: \"{live}/app.yaml\"\n      source: files/app.yaml\n      strategy: Copy\n";
    let patch =
        "modules: [m]\n  files:\n    managed:\n    - target: \"{live}/app.yaml\"\n      {patch}\n";
    let machine = Machine::new("modules: [m]\n", &[("m", copy)]);
    let source = machine.config().join("modules/m/files/app.yaml");
    let app = machine.live().join("app.yaml");
    write(&source, WHOLE);
    machine.succeeds(&["apply", "--yes"]);
    assert_eq!(read(&app), WHOLE);

    machine.profile(patch);
    let refusal = REFUSED[6].refusal();
    machine.refuses(&["m"], &refusal, "a patch added later");
    std::fs::write(&app, "whole: [\n").unwrap();
    machine.refuses(&["m"], &refusal, "after an edit by hand");

    let settled = |held: &str| {
        machine.succeeds(&["apply", "--yes"]);
        assert_eq!(read(&app), held);
        for check in ["diff", "verify"] {
            machine.succeeds(&[check, "--exit-code"]);
        }
    };
    // Its keys go in the whole file.
    machine.profile("modules: [m]\n");
    write(&source, "whole: cfgd\npatched: true\n");
    settled("whole: cfgd\npatched: true\n");

    // Only the patch stays.
    machine.profile(&patch.replace("modules: [m]\n  ", ""));
    std::fs::write(&app, "mine: yes\n").unwrap();
    settled("mine: yes\npatched: true\n");
}

/// Two owners that patch one file of the user's both do, and a patch of a file the
/// user put in a copied directory is no patch of a deployed file.
#[test]
fn a_patch_of_a_file_cfgd_does_not_deploy_whole_is_made() {
    let machine = Machine::new(
        "modules: [m]\n  files:\n    managed:\n    - target: \"{live}/app.yaml\"\n      {patch}\n    - target: \"{live}/tree\"\n      source: files/tree\n      strategy: Copy\n    - target: \"{live}/tree/own.yaml\"\n      {patch}\n",
        &[(
            "m",
            "files:\n    - target: \"{live}/app.yaml\"\n      strategy: Patch\n      patch:\n        ensure: {also: true}\n",
        )],
    );
    write(&machine.config().join("files/tree/app.yaml"), WHOLE);
    write(&machine.live().join("app.yaml"), "mine: yes\n");
    write(&machine.live().join("tree/own.yaml"), "mine: yes\n");
    machine.succeeds(&["apply", "--yes"]);
    let app = read(&machine.live().join("app.yaml"));
    assert!(
        app.contains("mine: yes") && app.contains("patched: true") && app.contains("also: true"),
        "{app}"
    );
    assert_eq!(
        read(&machine.live().join("tree/own.yaml")),
        "mine: yes\npatched: true\n"
    );
    machine.succeeds(&["diff", "--exit-code"]);
}

/// An entry a source delivers is named with the source and the file in its
/// checkout that declares it.
#[cfg(unix)]
#[test]
fn an_entry_a_source_delivers_is_named_with_the_file_that_declares_it() {
    let patch = |live: &str| format!("- target: \"{live}\"\n      {PATCH}\n");
    let copy = |live: &str| {
        format!("- target: \"{live}\"\n      source: files/app.yaml\n      strategy: Copy\n")
    };
    for (delivered, declares) in [
        ("profile", "source 'acme' (@/profiles/default.yaml)"),
        ("locked", "source 'acme' (@/cfgd-source.yaml)"),
        ("module", "module 'tools' (@/modules/tools/module.yaml)"),
    ] {
        let mut live = PathBuf::new();
        let (_source, config, state) = common::local_source_setup("", |workspace| {
            live = workspace.join("app.yaml");
            let copy = copy(&cfgd_core::to_posix_string(&live));
            let module = workspace.join("acme-src/modules/tools");
            write(&module.join("files/app.yaml"), WHOLE);
            write(&workspace.join("acme-src/files/app.yaml"), WHOLE);
            let files = |here: &str| if here == delivered { copy.as_str() } else { "" };
            write(
                &module.join("module.yaml"),
                &document(
                    "Module",
                    "tools",
                    &format!("files:\n    {}", files("module")),
                ),
            );
            let locked = match delivered {
                "locked" => format!(
                    "  policy:\n    locked:\n      files:\n      {}",
                    copy.replace("\n ", "\n   ")
                ),
                _ => String::new(),
            };
            (
                document(
                    "ConfigSource",
                    "acme",
                    "provides:\n    profiles: [default]\n    modules: [tools]\n",
                ) + &locked,
                document(
                    "Profile",
                    "default",
                    &format!(
                        "modules: [tools]\n  files:\n    managed:\n    {}",
                        files("profile")
                    ),
                ),
            )
        });
        let config = config.path();
        write(&config.join("files/app.yaml"), WHOLE);
        write(
            &config.join("profiles/default.yaml"),
            &document("Profile", "default", "modules: [own]\n"),
        );
        write(
            &config.join("modules/own/module.yaml"),
            &document(
                "Module",
                "own",
                &format!("files:\n    {}", patch(&cfgd_core::to_posix_string(&live))),
            ),
        );
        let cache = state.path().join("cache");
        let run = |args: &[&str]| {
            let out = cfgd_bin()
                .unwrap()
                .env("HOME", config)
                .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
                .arg("--config")
                .arg(config.join("cfgd.yaml"))
                .arg("--state-dir")
                .arg(state.path())
                .arg("--cache-dir")
                .arg(&cache)
                .args(args)
                .output()
                .unwrap();
            let printed = [out.stdout, out.stderr].concat();
            (
                out.status.code(),
                String::from_utf8_lossy(&printed).into_owned(),
            )
        };
        let synced = run(&["sync"]);
        assert_eq!(synced.0, Some(0), "{delivered}: {}", synced.1);
        let checkout = cfgd_core::to_posix_string(cache.join("sources/acme"));
        let refusal = format!(
            "{} deploys {} whole, and module 'own' ({}) patches it: ",
            declares.replace('@', &checkout),
            cfgd_core::to_posix_string(&live),
            cfgd_core::to_posix_string(config.join("modules/own/module.yaml")),
        );
        for args in [
            &["plan"][..],
            &["apply", "--yes"],
            &["status"],
            &["plan", "--module", "own"],
            &["verify", "--module", "own"],
        ] {
            let (code, printed) = run(args);
            assert!(
                printed.contains(&refusal),
                "{delivered}, {args:?}: {printed}"
            );
            assert_eq!(code, Some(4), "{delivered}, {args:?}: {printed}");
        }
        assert!(!live.exists(), "{delivered}");
    }
}

/// cfgd's line in an rc file the config deploys whole. A binary the tests build
/// resolves no real home for the shell, so these run in this process, whose home
/// each test sets.
#[cfg(target_os = "linux")]
mod rc_file {
    use super::*;
    use cfgd::cli::paths::DirSources;
    use cfgd::cli::startup::StartupDocument;
    use cfgd::cli::{Cli, HermeticParse};
    use cfgd_core::output::{OutputFormat, Printer, Verbosity};
    use cfgd_core::test_helpers::{EnvVarGuard, ToolShim};

    const ENV: &str = "env:\n  - name: DEMO\n    value: one\n";

    struct Deployed {
        name: &'static str,
        profile: &'static str,
        modules: &'static [(&'static str, &'static str)],
        source: &'static str,
        /// The module a run of its own is made of, when it deploys the file.
        alone: Option<&'static str>,
    }

    const DEPLOYED: &[Deployed] = &[
        Deployed {
            name: "a profile's copy and its variables",
            profile: "{env}  files:\n    managed:\n    - target: ~/.bashrc\n      source: files/rc\n      strategy: Copy\n",
            modules: &[],
            source: "files/rc",
            alone: None,
        },
        Deployed {
            name: "a profile's template and a module's variables",
            profile: "modules: [m]\n  files:\n    managed:\n    - target: ~/.bashrc\n      source: files/rc.tera\n",
            modules: &[("m", "{env}")],
            source: "files/rc.tera",
            alone: None,
        },
        Deployed {
            name: "a module's copy and the profile's variables",
            profile: "modules: [m]\n  {env}",
            modules: &[(
                "m",
                "files:\n    - target: ~/.bashrc\n      source: files/rc\n      strategy: Copy\n",
            )],
            source: "modules/m/files/rc",
            alone: Some("m"),
        },
        Deployed {
            name: "a module's template and another module's variables",
            profile: "modules: [a, m]\n",
            modules: &[
                ("a", "{env}"),
                (
                    "m",
                    "files:\n    - target: ~/.bashrc\n      source: files/rc.tera\n      strategy: Template\n",
                ),
            ],
            source: "modules/m/files/rc.tera",
            alone: Some("m"),
        },
        Deployed {
            name: "a module's hard link and the profile's variables",
            profile: "modules: [m]\n  {env}",
            modules: &[(
                "m",
                "files:\n    - target: ~/.bashrc\n      source: files/rc\n      strategy: Hardlink\n",
            )],
            source: "modules/m/files/rc",
            alone: Some("m"),
        },
    ];

    struct Shell {
        machine: Machine,
        name: &'static str,
        source: PathBuf,
        modules: Vec<&'static str>,
    }

    impl Shell {
        fn new(deployed: &Deployed) -> Self {
            let modules: Vec<(&str, String)> = (deployed.modules.iter())
                .map(|(name, spec)| (*name, spec.replace("{env}", ENV)))
                .collect();
            let modules: Vec<(&str, &str)> =
                modules.iter().map(|(n, s)| (*n, s.as_str())).collect();
            let machine = Machine::new(&deployed.profile.replace("{env}", ENV), &modules);
            let source = machine.config().join(deployed.source);
            write(&source, "# whole\n");
            Self {
                machine,
                name: deployed.name,
                source,
                modules: deployed.modules.iter().map(|(name, _)| *name).collect(),
            }
        }

        /// The home, login shell and session manager the runs meet.
        fn enter(&self) -> impl Sized {
            (
                ToolShim::install(cfgd_core::SYSTEMCTL_BIN_ENV, 0, "", ""),
                EnvVarGuard::set("SHELL", "/bin/bash"),
                cfgd_core::with_test_home_guard(self.home()),
            )
        }

        fn home(&self) -> &Path {
            self.machine.root.path()
        }

        fn rc(&self) -> PathBuf {
            self.home().join(".bashrc")
        }

        /// Whether `args` succeeded, and what it printed.
        fn cfgd(&self, args: &[&str]) -> (bool, String) {
            let config = cfgd_core::to_posix_string(self.machine.config().join("cfgd.yaml"));
            let state = cfgd_core::to_posix_string(self.home().join("state"));
            let cache = cfgd_core::to_posix_string(self.home().join("cache"));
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

        fn succeeds(&self, args: &[&str], when: &str) -> String {
            let (ok, printed) = self.cfgd(args);
            assert!(ok, "{}, {when}, {args:?}: {printed}", self.name);
            printed
        }

        fn planned(&self, args: &[&str]) -> serde_json::Value {
            let printed = self.succeeds(&[&["-o", "json", "plan"], args].concat(), "planning");
            let from = printed.find('{').unwrap();
            serde_json::Deserializer::from_str(&printed[from..])
                .into_iter()
                .next()
                .unwrap()
                .unwrap()
        }

        /// One tick of the daemon, which repairs what drifted.
        fn tick(&self) {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(cfgd_core::daemon::run_compliance_and_reconcile_ticks(
                    &self.machine.config().join("cfgd.yaml"),
                    cfgd::cli::workstation_daemon_hooks(),
                    &self.home().join("state"),
                    Some(&self.home().join("cache")),
                ))
                .expect("the daemon ticks");
        }

        /// The file holds `whole` and cfgd's line, and no check, over the config or
        /// over one module of it, finds anything that drifted.
        fn holds(&self, whole: &str, when: &str, scopes: &[&[&str]]) -> String {
            let held = read(&self.rc());
            assert!(
                held.starts_with(whole) && held.matches(". ~/.cfgd.env").count() == 1,
                "{}, {when}: {held}",
                self.name
            );
            for scope in scopes {
                for check in [
                    &["diff", "--exit-code"][..],
                    &["verify", "--exit-code"],
                    &["status", "--scan", "--exit-code"],
                ] {
                    self.succeeds(&[check, scope].concat(), when);
                }
            }
            held
        }

        /// [`Self::holds`], and no command has anything to do.
        fn settled(&self, whole: &str, when: &str) {
            let name = self.name;
            let modules: Vec<[&str; 2]> = (self.modules.iter())
                .map(|module| ["--module", *module])
                .collect();
            let mut scopes: Vec<&[&str]> = vec![&[]];
            scopes.extend(modules.iter().map(|scope| &scope[..]));
            let held = self.holds(whole, when, &scopes);
            let plan = self.planned(&[]);
            assert_eq!(plan["totalActions"], 0, "{name}, {when}: {plan:#}");
            let printed = self.succeeds(&["apply", "--yes"], when);
            assert!(
                printed.contains(cfgd_core::reconciler::MSG_NOTHING_TO_DO),
                "{name}, {when}: {printed}"
            );
            let printed = self.succeeds(&["-o", "json", "compliance"], when);
            assert!(!printed.contains("Violation"), "{name}, {when}: {printed}");
            self.tick();
            assert_eq!(read(&self.rc()), held, "{name}, {when}");
        }
    }

    /// Run `check` over every fixture and report all that failed.
    fn each(check: impl Fn(&Deployed) + std::panic::RefUnwindSafe) {
        let mut failed = Vec::new();
        for deployed in DEPLOYED {
            if std::panic::catch_unwind(|| check(deployed)).is_err() {
                failed.push(deployed.name);
            }
        }
        assert!(failed.is_empty(), "the panics above say why: {failed:#?}");
    }

    #[test]
    #[serial_test::serial]
    fn one_apply_writes_the_file_and_the_line_and_leaves_nothing_to_do() {
        each(|deployed| {
            let shell = Shell::new(deployed);
            let _entered = shell.enter();
            shell.succeeds(&["apply", "--yes"], "on a fresh machine");
            shell.settled("# whole\n", "on a fresh machine");

            write(&shell.source, "# changed\n");
            shell.succeeds(&["apply", "--yes"], "after the source changed");
            shell.settled("# changed\n", "after the source changed");

            std::fs::write(shell.rc(), "# by hand\n").unwrap();
            shell.succeeds(&["apply", "--yes"], "after an edit by hand");
            shell.settled("# changed\n", "after an edit by hand");

            std::fs::write(shell.rc(), "# by hand\n").unwrap();
            shell.tick();
            shell.settled("# changed\n", "after a tick of the daemon");
        });
    }

    /// A run of the module that deploys the file adds the line in the same run,
    /// whoever declares the variables.
    #[test]
    #[serial_test::serial]
    fn a_run_of_one_module_adds_the_line_again() {
        each(|deployed| {
            let Some(module) = deployed.alone else {
                return;
            };
            let shell = Shell::new(deployed);
            let _entered = shell.enter();
            shell.succeeds(&["apply", "--yes"], "on a fresh machine");

            write(&shell.source, "# changed\n");
            shell.succeeds(&["apply", "--yes", "--module", module], "one module");
            let scope = ["--module", module];
            let held = shell.holds("# changed\n", "after a run of one module", &[&scope]);
            let plan = shell.planned(&[]).to_string();
            assert!(!plan.contains(".bashrc"), "{}: {plan}", shell.name);
            shell.succeeds(&["apply", "--yes"], "the whole config after one module");
            assert_eq!(read(&shell.rc()), held, "{}", shell.name);
            shell.settled("# changed\n", "after the whole config");
        });
    }

    /// The file the user had is copied aside once, as it was, and is put back when the
    /// config deploys it no more.
    #[test]
    #[serial_test::serial]
    fn the_file_the_user_had_is_copied_once_and_put_back() {
        each(|deployed| {
            let shell = Shell::new(deployed);
            let _entered = shell.enter();
            std::fs::write(shell.rc(), "# mine\n").unwrap();
            shell.succeeds(&["apply", "--yes"], "over a file of the user's");
            shell.settled("# whole\n", "over a file of the user's");
            let copies: Vec<String> = std::fs::read_dir(shell.home())
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| {
                    let name = path.file_name().unwrap().to_string_lossy();
                    name.starts_with(".bashrc.cfgd-backup")
                })
                .map(|path| read(&path))
                .collect();
            assert_eq!(copies, ["# mine\n"], "{}", shell.name);

            shell.machine.profile("modules: []\n");
            let printed = shell.succeeds(&["apply", "--yes"], "deploying it no more");
            assert_eq!(read(&shell.rc()), "# mine\n", "{}: {printed}", shell.name);
        });
    }

    /// Rolling back to an apply puts back what that apply left: its content and the
    /// line.
    #[test]
    #[serial_test::serial]
    fn a_rollback_puts_back_the_content_and_the_line() {
        each(|deployed| {
            let shell = Shell::new(deployed);
            let _entered = shell.enter();
            shell.succeeds(&["apply", "--yes"], "on a fresh machine");
            let held = read(&shell.rc());
            write(&shell.source, "# changed\n");
            shell.succeeds(&["apply", "--yes"], "after the source changed");
            assert_ne!(read(&shell.rc()), held, "{}", shell.name);

            let printed = shell.succeeds(&["rollback", "1", "--yes"], "rolling back");
            assert_eq!(read(&shell.rc()), held, "{}: {printed}", shell.name);
            shell.succeeds(&["apply", "--yes"], "after the rollback");
            shell.settled("# changed\n", "after the rollback");
        });
    }

    /// The diff of a whole write shows the content with the line in it, since that
    /// is what the apply leaves.
    #[test]
    #[serial_test::serial]
    fn a_preview_of_a_whole_write_keeps_the_line_out_of_what_it_takes_away() {
        each(|deployed| {
            let shell = Shell::new(deployed);
            let _entered = shell.enter();
            shell.succeeds(&["apply", "--yes"], "on a fresh machine");
            write(&shell.source, "# changed\n");
            for verb in ["plan", "diff"] {
                let printed = shell.succeeds(&[verb], "after the source changed");
                assert!(
                    verb == "plan" || printed.contains("# changed"),
                    "{}: {printed}",
                    shell.name
                );
                let taken =
                    |line: &str| line.trim_start().starts_with('-') && line.contains(".cfgd.env");
                assert!(!printed.lines().any(taken), "{}: {printed}", shell.name);
            }
        });
    }

    /// The line of a linked rc file goes through the link into its source: the first
    /// apply leaves the link, the second adds the line, and then nothing is left.
    #[test]
    #[serial_test::serial]
    fn the_line_of_a_symlinked_rc_file_is_added_to_its_source() {
        let shell = Shell::new(&Deployed {
            name: "a module's symlink and the profile's variables",
            profile: "modules: [m]\n  {env}",
            modules: &[(
                "m",
                "files:\n    - target: ~/.bashrc\n      source: files/rc\n      strategy: Symlink\n",
            )],
            source: "modules/m/files/rc",
            alone: Some("m"),
        });
        let _entered = shell.enter();
        shell.succeeds(&["apply", "--yes"], "first");
        assert_eq!(read(&shell.source), "# whole\n");
        shell.succeeds(&["apply", "--yes"], "second");
        assert!(shell.rc().is_symlink());
        assert!(read(&shell.source).contains(".cfgd.env"));
        shell.settled("# whole\n", "after the second apply");
        assert!(shell.rc().is_symlink());
    }
}
