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
        let config = self.config().join("cfgd.yaml");
        self.run(cfgd_bin().unwrap().args(args).arg("--config").arg(config))
    }

    fn run(&self, command: &mut std::process::Command) -> (i32, String) {
        let out = command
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

/// The strategy a file declares none of is the config's own, on a run of one module
/// too: a directory the config copies by default counts as deployed file by file.
#[test]
fn a_directory_the_config_copies_by_default_holds_no_file_to_patch() {
    let machine = Machine::new(
        "modules: [m]\n  files:\n    managed:\n    - target: \"{live}/tree/app.yaml\"\n      {patch}\n",
        &[(
            "m",
            "files:\n    - target: \"{live}/tree\"\n      source: files/tree\n",
        )],
    );
    write(
        &machine.config().join("modules/m/files/tree/app.yaml"),
        WHOLE,
    );
    let config = machine.config().join("cfgd.yaml");
    write(&config, &(read(&config) + "  fileStrategy: Copy\n"));
    let refusal = format!(
        "{MODULE} deploys {{live}}/tree/app.yaml whole in {{live}}/tree, and {PROFILE} patches it"
    );
    machine.refuses(&["m"], &refusal, "a directory copied by default");
}

/// `init` and `module create` write a config or a module, then apply it. Both refuse
/// the pair before anything is deployed.
#[test]
fn a_verb_that_writes_a_config_and_applies_it_refuses_the_patch_too() {
    let case = &REFUSED[0];
    let machine = case.machine();
    let cfgd_yaml = machine.config().join("cfgd.yaml");
    let (code, printed) = machine.run(
        cfgd_bin()
            .unwrap()
            .args(["init", "--yes", "--apply", "--from"])
            .arg(machine.config())
            .arg("--config")
            .arg(&cfgd_yaml),
    );
    assert!(
        printed.contains(&machine.filled(&case.refusal())),
        "{printed}"
    );
    assert_eq!(code, 4, "{printed}");
    assert!(!machine.live().join("app.yaml").exists());

    let machine = Machine::new(
        "files:\n    managed:\n    - target: \"{live}/app.yaml\"\n      {patch}\n",
        &[],
    );
    let source = machine.root.path().join("app.yaml");
    write(&source, WHOLE);
    let file = format!(
        "{}:{}",
        source.display(),
        machine.live().join("app.yaml").display()
    );
    let (code, printed) =
        machine.cfgd(&["module", "create", "m", "--file", &file, "--apply", "--yes"]);
    let refusal = format!("{MODULE} deploys {{live}}/app.yaml whole, and {PROFILE} patches it");
    assert!(printed.contains(&machine.filled(&refusal)), "{printed}");
    assert_eq!(code, 4, "{printed}");
    assert!(!machine.live().join("app.yaml").exists());
}

/// An entry a source delivers is named with the source and the file in its
/// checkout that declares it.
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
                .env("USERPROFILE", config)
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
mod rc_file {
    use super::*;
    use cfgd::cli::paths::DirSources;
    use cfgd::cli::startup::StartupDocument;
    use cfgd::cli::{Cli, HermeticParse};
    use cfgd_core::output::{OutputFormat, Printer, Verbosity};
    use cfgd_core::test_helpers::{EnvVarGuard, ToolShim, write_probe_tool};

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
            let mut profile = deployed.profile.replace("{env}", ENV);
            // The stand-in for systemctl answers for the session on Linux. The registry
            // and launchd keep what they are told, which no stand-in here does.
            // The key goes first: a profile that ends on a list would take a key added
            // after it as a field of the list's last entry.
            if !cfg!(target_os = "linux") {
                profile.insert_str(0, "envScope: Interactive\n  ");
            }
            let machine = Machine::new(&profile, &modules);
            let source = machine.config().join(deployed.source);
            write(&source, "# whole\n");
            Self {
                machine,
                name: deployed.name,
                source,
                modules: deployed.modules.iter().map(|(name, _)| *name).collect(),
            }
        }

        /// The home, login shell, session manager and tools the runs meet. On Windows
        /// cfgd writes `~/.bashrc` for a machine whose `PATH` holds a `sh`.
        fn enter(&self) -> impl Sized {
            // The links to this host's tools are made from the `PATH` replaced below.
            cfgd_binary::search_path::holding(&[]);
            let tools = self.home().join("tools");
            std::fs::create_dir_all(&tools).unwrap();
            write_probe_tool(&tools, "sh");
            // Made first and dropped last: it holds the lock every write to the
            // environment needs.
            let session = cfgd_core::test_helpers::SessionManagerShims::install();
            (
                cfgd_core::with_test_home_guard(self.home()),
                EnvVarGuard::set("PATH", tools.to_str().unwrap()),
                EnvVarGuard::set("SHELL", "/bin/bash"),
                session,
            )
        }

        fn home(&self) -> &Path {
            self.machine.root.path()
        }

        fn rc(&self) -> PathBuf {
            self.home().join(".bashrc")
        }

        /// The exit code of `args`, and what it printed.
        fn cfgd(&self, args: &[&str]) -> (i32, String) {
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
            let code = ran.map_or_else(
                |error| match error.downcast_ref::<cfgd::cli::error::ReportedExit>() {
                    Some(reported) => reported.0,
                    None => cfgd::cli::exit_code_for_anyhow(&error).into(),
                },
                |()| 0,
            );
            (code, printed)
        }

        fn succeeds(&self, args: &[&str], when: &str) -> String {
            let (code, printed) = self.cfgd(args);
            assert_eq!(code, 0, "{}, {when}, {args:?}: {printed}", self.name);
            printed
        }

        fn planned(&self, args: &[&str]) -> serde_json::Value {
            self.json_in(&self.succeeds(&[&["-o", "json", "plan"], args].concat(), "planning"))
        }

        fn json_in(&self, printed: &str) -> serde_json::Value {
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

    /// The env file and the rc file of the user's own, which no deployed file names.
    #[test]
    #[serial_test::serial]
    fn a_rollback_puts_the_env_file_and_the_users_own_rc_file_back() {
        for linked in [false, true] {
            // A Windows user may not be allowed to make a link.
            if linked && !cfg!(unix) {
                continue;
            }
            let shell = Shell::new(&Deployed {
                name: "variables beside an rc file of the user's own",
                profile: "{env}",
                modules: &[],
                source: "files/rc",
                alone: None,
            });
            let _entered = shell.enter();
            if linked {
                let behind = shell.home().join("dotfiles/bashrc");
                write(&behind, "# mine\n");
                cfgd_core::create_symlink(&behind, &shell.rc()).unwrap();
            } else {
                write(&shell.rc(), "# mine\n");
            }
            shell.succeeds(&["apply", "--yes"], "on a fresh machine");
            let held = [shell.variables(), read(&shell.rc())];
            assert!(held[1].starts_with("# mine\n"), "{held:?}");
            assert!(held[1].contains(".cfgd.env"), "{held:?}");

            shell
                .machine
                .profile("env:\n  - name: LATER\n    value: later\n  envScope: Interactive\n");
            shell.succeeds(&["apply", "--yes"], "after a variable changed");
            assert!(shell.variables().contains("LATER"));
            write(&shell.rc(), "# emptied since\n");

            let printed = shell.succeeds(&["rollback", "1", "--yes"], "rolling back");
            let back = [shell.variables(), read(&shell.rc())];
            assert_eq!(back, held, "linked {linked}: {printed}");
            assert_eq!(shell.rc().is_symlink(), linked);
        }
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

    /// A directory cfgd links holds no file it deploys whole, so a patch of a file in
    /// it is written through the link, on the first run and on every later one.
    #[test]
    #[serial_test::serial]
    fn a_patch_of_a_file_in_a_linked_directory_is_written_through_the_link() {
        const PATCH_OF: [(&str, &str); 2] = [
            (
                "local.json",
                "modules: [nvim]\n  files:\n    managed:\n    - target: ~/.config/nvim/local.json\n      strategy: Patch\n      patch:\n        ensure: {patched: true}\n",
            ),
            (
                "held.json",
                "modules: [nvim]\n  files:\n    managed:\n    - target: ~/.config/nvim/held.json\n      strategy: Patch\n      patch:\n        ensure: {patched: true}\n",
            ),
        ];
        for (patched, profile) in PATCH_OF {
            let shell = Shell::new(&Deployed {
                name: "a module's linked directory and the profile's patch",
                profile,
                modules: &[(
                    "nvim",
                    "files:\n    - target: ~/.config/nvim\n      source: config\n",
                )],
                source: "modules/nvim/config/init.lua",
                alone: None,
            });
            write(&shell.source.with_file_name("held.json"), "{\"kept\": 1}\n");
            let _entered = shell.enter();
            let linked = shell.home().join(".config/nvim");
            for apply in ["first", "second", "third"] {
                let when = format!("{patched}, after the {apply} apply");
                shell.succeeds(&["apply", "--yes"], &when);
                for read_only in [&["plan"][..], &["status"], &["plan", "--module", "nvim"]] {
                    shell.succeeds(read_only, &when);
                }
                shell.tick();
                assert!(read(&linked.join(patched)).contains("patched"), "{when}");
            }
            assert!(linked.is_symlink(), "{patched}");
            assert!(read(&shell.source.with_file_name(patched)).contains("patched"));
            assert_eq!(shell.planned(&[])["totalActions"], 0, "{patched}");
            shell.succeeds(&["diff", "--exit-code"], patched);
        }
    }

    /// The directories of a package manager cfgd installed can be the one reason an rc
    /// file gets the line. Every reader takes them from the store. Homebrew runs on no
    /// Windows machine, so nothing records it there.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn a_line_only_a_recorded_manager_asks_for_is_read_from_the_store_by_every_command() {
        let shell = Shell::new(&Deployed {
            name: "a profile's copy and a recorded manager",
            profile: "packages:\n    brew:\n      formulae: [ripgrep]\n  files:\n    managed:\n    - target: ~/.bashrc\n      source: files/rc\n      strategy: Copy\n",
            modules: &[],
            source: "files/rc",
            alone: None,
        });
        let _entered = shell.enter();
        let _brew = ToolShim::install(cfgd::seams::BREW_BIN_ENV, 0, "", "");
        let state = shell.home().join("state");
        std::fs::create_dir_all(&state).unwrap();
        cfgd_core::state::StateStore::open(&state.join("state.db"))
            .unwrap()
            .record_bootstrapped_path_dirs("brew", &["/opt/brew/bin".to_string()])
            .unwrap();
        for apply in ["first", "second"] {
            shell.succeeds(&["apply", "--yes", "--skip", "packages"], apply);
            let printed = shell.succeeds(&["-o", "json", "compliance"], apply);
            let checks = &shell.json_in(&printed)["snapshot"]["checks"];
            let rc: Vec<&serde_json::Value> = (checks.as_array().unwrap().iter())
                .filter(|check| {
                    check["target"]
                        .as_str()
                        .is_some_and(|t| t.ends_with(".bashrc"))
                })
                .collect();
            assert!(!rc.is_empty(), "{printed}");
            assert!(rc.iter().all(|c| c["status"] == "Compliant"), "{rc:#?}");
        }
        let held = shell.holds("# whole\n", "after both", &[]);
        let config = cfgd_core::to_posix_string(shell.machine.config());
        let printed = shell.succeeds(
            &["init", "--from", &config, "--apply", "--dry-run", "--yes"],
            "over the store",
        );
        assert!(!printed.contains(".bashrc"), "{printed}");
        assert_eq!(read(&shell.rc()), held);
    }

    /// On a Mac the rc file also loads what `spec.system.environment` sets, declared
    /// here by a module the run leaves out.
    #[test]
    #[serial_test::serial]
    fn a_run_of_one_module_keeps_the_line_of_another_modules_system_variables() {
        let shell = Shell::new(&Deployed {
            name: "a module's copy and another module's system variables",
            profile: "modules: [m, sys]\n  {env}",
            modules: &[
                (
                    "m",
                    "files:\n    - target: ~/.bashrc\n      source: files/rc\n      strategy: Copy\n",
                ),
                ("sys", "system:\n    environment:\n      EDITOR: vi\n"),
            ],
            source: "modules/m/files/rc",
            alone: Some("m"),
        });
        let _entered = shell.enter();
        let _mac = cfgd_core::reconciler::with_env_host_probe_override_guard(
            cfgd_core::reconciler::EnvHostProbeOverride {
                shell: "/bin/bash".to_string(),
                fish_present: false,
                bash_profile_exists: false,
                bash_login_exists: false,
                git_bash_present: true,
                zsh_present: false,
                macos: true,
            },
        );
        let loader = cfgd_core::reconciler::MACOS_SYSTEM_ENV_SOURCE_LINE;
        let scope = ["--module", "m"];
        for whole in ["# whole\n", "# changed\n"] {
            write(&shell.source, whole);
            shell.succeeds(&["apply", "--yes", "--module", "m"], whole);
            let held = shell.holds(whole, whole, &[&scope]);
            assert_eq!(held.matches(loader).count(), 1, "{held}");
            let plan = shell.planned(&scope);
            assert_eq!(plan["totalActions"], 0, "{plan:#}");
        }
    }

    /// The files cfgd writes the variables to are written whole, by a run of one
    /// module too.
    const SHARED: Deployed = Deployed {
        name: "variables of a profile, of two modules and of a secret",
        profile: "modules: [n, quiet, m]\n  env:\n  - name: EDITOR\n    value: vi\n  aliases:\n  - name: gs\n    command: git status\n  secrets:\n  - source: \"op://vault/item/field\"\n    envs: [TOKEN]\n",
        modules: &[
            ("m", "{env}"),
            ("n", "env:\n  - name: OTHER\n    value: other\n"),
            (
                "quiet",
                "files:\n    - target: ~/quiet\n      source: files/rc\n      strategy: Copy\n",
            ),
            ("late", "env:\n  - name: LATE\n    value: late\n"),
        ],
        source: "modules/quiet/files/rc",
        alone: None,
    };

    impl Shell {
        /// A `PATH` on which cfgd finds git, and Homebrew as a tool that does nothing.
        /// The `sh` is the host's: git on Windows starts `git-upload-pack` through the
        /// first one on the `PATH`, and the one `enter` plants does not run there.
        fn with_git(&self) -> impl Sized {
            let brew = ToolShim::install(cfgd::seams::BREW_BIN_ENV, 1, "", "");
            let path = cfgd_binary::search_path::holding(&[]);
            (EnvVarGuard::set("PATH", path.to_str().unwrap()), brew)
        }

        fn variables(&self) -> String {
            read(&cfgd_core::reconciler::primary_env_file(self.home()))
        }
    }

    #[test]
    #[serial_test::serial]
    fn a_run_of_one_module_keeps_every_other_owners_variables() {
        let shell = Shell::new(&SHARED);
        let _entered = shell.enter();
        let _op = ToolShim::install(cfgd::seams::OP_BIN_ENV, 0, "s3cr3t \"q\" \\ $x", "");
        shell.succeeds(&["apply", "--yes"], "over all of it");
        let whole = shell.variables();
        for owned in ["EDITOR", "DEMO", "OTHER", "TOKEN", "s3cr3t", "git status"] {
            assert!(whole.contains(owned), "{owned}: {whole}");
        }

        for module in ["m", "n", "quiet"] {
            let plan = shell.planned(&["--module", module]);
            assert_eq!(plan["totalActions"], 0, "{module}: {plan:#}");
            std::fs::remove_file(shell.home().join("quiet")).ok();
            shell.succeeds(&["apply", "--yes", "--module", module], "alone");
            assert_eq!(shell.variables(), whole, "{module}");
            shell.succeeds(&["apply", "--yes"], "over all of it again");
        }
        let module = shell.machine.config().join("modules/m/module.yaml");
        write(&module, &read(&module).replace("value: one", "value: two"));
        let plan = shell.planned(&["--module", "m"]);
        assert_ne!(plan["totalActions"], 0, "{plan:#}");
        assert!(!plan.to_string().contains("s3cr3t"), "{plan:#}");
        shell.succeeds(&["apply", "--yes", "--module", "m"], "with a new value");
        assert!(whole.contains("one"), "{whole}");
        assert_eq!(shell.variables(), whole.replace("one", "two"));

        shell.succeeds(
            &["apply", "--yes", "--module", "late"],
            "outside the profile",
        );
        let held = shell.variables();
        for line in whole.replace("one", "two").lines() {
            assert!(held.contains(line), "{line}: {held}");
        }
        assert!(held.contains("LATE"), "{held}");
    }

    #[test]
    #[serial_test::serial]
    fn a_module_with_no_variables_leaves_the_env_files_alone() {
        let shell = Shell::new(&SHARED);
        let _entered = shell.enter();
        let file = cfgd_core::reconciler::primary_env_file(shell.home());
        shell.succeeds(
            &["apply", "--yes", "--module", "quiet"],
            "before the profile",
        );
        assert!(!file.exists(), "{}", read(&file));
        // A module that loses its only variable still takes it out of the file.
        shell.succeeds(&["apply", "--yes", "--module", "m"], "with a variable");
        assert!(shell.variables().contains("DEMO"));
        let module = shell.machine.config().join("modules/m/module.yaml");
        write(&module, &document("Module", "m", "packages: []\n"));
        shell.succeeds(&["apply", "--yes", "--module", "m"], "without it");
        let held = shell.variables();
        assert!(!held.contains("DEMO") && held.contains("EDITOR"), "{held}");
    }

    #[test]
    #[serial_test::serial]
    fn a_run_of_one_module_keeps_the_variables_of_a_module_it_cannot_read() {
        let shell = Shell::new(&SHARED);
        let _entered = shell.enter();
        let _op = ToolShim::install(cfgd::seams::OP_BIN_ENV, 0, "s3cr3t", "");
        shell.succeeds(&["apply", "--yes"], "over all of it");
        let whole = shell.variables();
        let modules = shell.machine.config().join("modules");
        std::fs::rename(modules.join("n"), shell.home().join("n")).unwrap();
        let module = modules.join("m/module.yaml");
        write(&module, &read(&module).replace("value: one", "value: two"));
        let printed = shell.succeeds(&["apply", "--yes", "--module", "m"], "without n");
        assert!(
            printed.contains("Module 'n' could not be read"),
            "{printed}"
        );
        assert_eq!(shell.variables(), whole);
    }

    #[test]
    #[serial_test::serial]
    fn a_module_with_no_variables_and_no_profile_empties_no_file() {
        let shell = Shell::new(&SHARED);
        let _entered = shell.enter();
        let config = shell.machine.config();
        let cfgd_yaml = config.join("cfgd.yaml");
        write(
            &cfgd_yaml,
            &read(&cfgd_yaml).replace("  profile: work\n", ""),
        );
        shell.succeeds(&["apply", "--yes", "--module", "m"], "with variables");
        let held = shell.variables();
        assert!(held.contains("DEMO"), "{held}");
        shell.succeeds(&["apply", "--yes", "--module", "quiet"], "with none");
        assert_eq!(shell.variables(), held);
    }

    /// The verbs that write a config or a module and then apply modules alone.
    #[test]
    #[serial_test::serial]
    fn a_module_applied_as_it_is_written_keeps_every_other_owners_variables() {
        let shell = Shell::new(&SHARED);
        let _entered = shell.enter();
        let _op = ToolShim::install(cfgd::seams::OP_BIN_ENV, 0, "s3cr3t", "");
        let _git = shell.with_git();
        shell.succeeds(&["apply", "--yes"], "over all of it");
        let whole = shell.variables();
        shell.succeeds(
            &[
                "module", "create", "new", "--env", "NEW=new", "--apply", "--yes",
            ],
            "from module create",
        );
        let created = shell.variables();
        let config = cfgd_core::to_posix_string(shell.machine.config());
        shell.succeeds(
            &["init", "--from", &config, "--apply-module", "late", "--yes"],
            "from init",
        );
        let initialized = shell.variables();
        for line in whole.lines() {
            assert!(created.contains(line), "{line}: {created}");
            assert!(initialized.contains(line), "{line}: {initialized}");
        }
        assert!(created.contains("NEW"), "{created}");
        assert!(initialized.contains("LATE"), "{initialized}");
    }

    /// A variable a source delivers and nobody has answered for stays out of the file
    /// a run of one module writes, as it stays out of a whole run's.
    #[test]
    #[serial_test::serial]
    fn a_run_of_one_module_writes_no_variable_awaiting_a_decision() {
        let (_source, subscribed, _state) = common::local_source_setup("", |_| {
            (
                document(
                    "ConfigSource",
                    "acme",
                    "provides:\n    profiles: [default]\n",
                ),
                document(
                    "Profile",
                    "default",
                    "env:\n  - name: DELIVERED\n    value: acme\n",
                ),
            )
        });
        let shell = Shell::new(&SHARED);
        let _entered = shell.enter();
        let _op = ToolShim::install(cfgd::seams::OP_BIN_ENV, 0, "s3cr3t", "");
        let _git = shell.with_git();
        let _local = EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
        let sources = read(&subscribed.path().join("cfgd.yaml"));
        let sources = &sources[sources.find("  sources:").unwrap()..];
        let cfgd_yaml = shell.machine.config().join("cfgd.yaml");
        let answered = read(&cfgd_yaml) + sources;
        let asked = answered.replace("reconcile:\n", "reconcile:\n      autoApply: true\n");
        assert_ne!(asked, answered);
        write(&cfgd_yaml, &asked);
        shell.succeeds(&["sync"], "with a source");
        for args in [
            &["apply", "--yes", "--module", "m"][..],
            &[
                "module", "create", "new", "--env", "NEW=new", "--apply", "--yes",
            ],
        ] {
            let printed = shell.succeeds(args, "undecided");
            let file = cfgd_core::reconciler::primary_env_file(shell.home());
            // absent-file-ok: a run that withholds the env files writes none.
            let held = std::fs::read_to_string(&file).unwrap_or_default();
            assert!(!held.contains("DELIVERED"), "{args:?}: {held}");
            assert!(printed.contains("DELIVERED"), "{args:?}: {printed}");
        }
        write(&cfgd_yaml, &answered);
        shell.succeeds(
            &["decide", "accept", "--all", "--yes"],
            "answering the source",
        );
        shell.succeeds(&["apply", "--yes", "--module", "m"], "decided");
        let held = shell.variables();
        for owned in ["DELIVERED", "DEMO", "EDITOR", "OTHER"] {
            assert!(held.contains(owned), "{owned}: {held}");
        }

        // `init` reads no source, so it cannot write the variables of one.
        let config = cfgd_core::to_posix_string(shell.machine.config());
        let printed = shell.succeeds(
            &["init", "--from", &config, "--apply-module", "late", "--yes"],
            "beside a source",
        );
        assert!(printed.contains("Source 'acme' did not load"), "{printed}");
        // eol-exact-ok: cfgd wrote this file; no clone checked it out.
        assert_eq!(shell.variables(), held);
    }

    /// Whoever declares it, the last variable to go is taken out of the file by a run
    /// narrowed to part of the config too.
    #[test]
    #[serial_test::serial]
    fn a_narrowed_run_takes_the_last_variable_out_of_the_file() {
        for narrowed in [
            &["--skip", "packages"][..],
            &["--skip-scripts"],
            &["--phase", "bootstrap"],
            &["--only", "bootstrap"],
        ] {
            let shell = Shell::new(&Deployed {
                name: "a profile's one variable",
                profile: "{env}",
                modules: &[],
                source: "files/rc",
                alone: None,
            });
            let _entered = shell.enter();
            shell.succeeds(&["apply", "--yes"], "with the variable");
            assert!(shell.variables().contains("DEMO"));
            shell.machine.profile("modules: []\n");
            let plan = shell.planned(narrowed);
            assert_ne!(plan["totalActions"], 0, "{narrowed:?}: {plan:#}");
            shell.succeeds(&[&["apply", "--yes"], narrowed].concat(), "without it");
            let held = shell.variables();
            assert!(!held.contains("DEMO"), "{narrowed:?}: {held}");
        }
    }

    impl Shell {
        /// Leave the config with no profile selected.
        fn select_no_profile(&self) {
            let config = self.machine.config().join("cfgd.yaml");
            let selected = read(&config);
            let none = selected.replace("  profile: work\n", "");
            assert_ne!(none, selected);
            write(&config, &none);
        }
    }

    /// With no profile selected the file holds the variables of every module that was
    /// applied, in one order, until the module is removed.
    #[test]
    #[serial_test::serial]
    fn with_no_profile_the_file_keeps_every_applied_module_until_it_is_removed() {
        let shell = Shell::new(&SHARED);
        let _entered = shell.enter();
        shell.select_no_profile();
        let alone = |module: &str| {
            shell.succeeds(&["apply", "--yes", "--module", module], module);
            shell.variables()
        };
        assert!(alone("m").contains("DEMO"));
        let both = alone("n");
        assert!(both.contains("DEMO") && both.contains("OTHER"), "{both}");
        assert_eq!(alone("m"), both);
        assert_eq!(alone("quiet"), both);
        let plan = shell.planned(&["--module", "n"]);
        assert_eq!(plan["totalActions"], 0, "{plan:#}");

        // `module delete` refuses a module any profile still lists.
        shell.machine.profile("modules: []\n");
        shell.succeeds(&["module", "delete", "m", "--yes"], "removing m");
        let held = shell.variables();
        assert!(!held.contains("DEMO") && held.contains("OTHER"), "{held}");
        assert_eq!(alone("quiet"), held);
        shell.succeeds(&["module", "delete", "n", "--yes"], "removing n");
        let held = shell.variables();
        assert!(!held.contains("OTHER"), "{held}");
        assert_eq!(alone("quiet"), held);
    }

    /// With no profile selected the module's variables, aliases and `PATH` entries go
    /// with the module, whichever of them it declares and whether or not its directory
    /// is still there. Beside a profile they stay for the next run of all of it.
    #[test]
    #[serial_test::serial]
    fn deleting_a_module_takes_its_entries_out_of_the_env_files() {
        let sep = cfgd_core::PATH_LIST_SEPARATOR;
        let path = format!("env:\n  - name: PATH\n    value: '/opt/demo/bin{sep}$PATH'\n");
        let declared = [
            ("env:\n  - name: DEMO\n    value: one\n", "DEMO"),
            ("aliases:\n  - name: demo\n    command: ls -l\n", "demo"),
            (&*path.leak(), "/opt/demo/bin"),
        ];
        for ((spec, entry), selected, gone) in declared.into_iter().flat_map(|declared| {
            [(false, false), (false, true), (true, false)].map(|(s, g)| (declared, s, g))
        }) {
            let when = format!("{entry}, selected: {selected}, directory gone: {gone}");
            let shell = Shell::new(&Deployed {
                name: "one module's variables",
                profile: "modules: []\n",
                modules: leak_modules(spec),
                source: "modules/m/files/rc",
                alone: Some("m"),
            });
            let _entered = shell.enter();
            if !selected {
                shell.select_no_profile();
            }
            shell.succeeds(&["apply", "--yes", "--module", "m"], &when);
            let whole = shell.variables();
            assert!(whole.contains(entry), "{when}: {whole}");
            if gone {
                std::fs::remove_dir_all(shell.machine.config().join("modules/m")).unwrap();
            }
            let delete = ["-o", "json", "module", "delete", "m", "--yes"];
            let printed = shell.succeeds(&delete, &when);
            assert_eq!(shell.json_in(&printed)["name"], "m", "{when}: {printed}");
            let held = shell.variables();
            assert_eq!(held.contains(entry), selected, "{when}: {held}");
        }
    }

    /// Two modules applied by name set one variable and one alias: the values stay in
    /// the order of the names, and an apply of the module whose values are not in
    /// effect says so once for each.
    #[test]
    #[serial_test::serial]
    fn an_apply_of_an_outranked_module_names_the_module_whose_value_holds() {
        let spec = |value: &str| -> &'static str {
            let both = format!(
                "env:\n  - name: DEMO\n    value: {value}\n  - name: SAME\n    value: same\n  \
                 aliases:\n  - name: list\n    command: {value} -l\n"
            );
            both.leak()
        };
        let modules: &'static [_] = vec![("m", spec("one")), ("n", spec("two"))].leak();
        let shell = Shell::new(&Deployed {
            name: "one variable of two modules",
            profile: "modules: []\n",
            modules,
            source: "modules/m/files/rc",
            alone: None,
        });
        let _entered = shell.enter();
        shell.select_no_profile();
        let warned = |args: &[&str]| {
            let printed = shell.succeeds(args, "of two");
            ["Variable 'DEMO'", "Alias 'list'", "Variable 'SAME'"].map(|entry| {
                let said = format!("{entry} keeps the value module 'n' declares");
                printed.matches(&said).count()
            })
        };
        assert_eq!(warned(&["apply", "--yes", "--module", "m"]), [0, 0, 0]);
        assert_eq!(warned(&["apply", "--yes", "--module", "n"]), [0, 0, 0]);
        let held = shell.variables();
        assert!(held.find("one") < held.find("two"), "{held}");
        assert_eq!(warned(&["apply", "--yes", "--module", "m"]), [1, 1, 0]);
        assert_eq!(shell.variables(), held);
        let module = shell.machine.config().join("modules/m/module.yaml");
        write(&module, &read(&module).replace("one", "other"));
        assert_eq!(warned(&["plan", "--module", "m"]), [1, 1, 0]);
        assert_eq!(warned(&["apply", "--yes", "--module", "m"]), [1, 1, 0]);
        let both = ["apply", "--yes", "--module", "m", "--module", "n"];
        assert_eq!(warned(&both), [1, 1, 0]);

        // A module replaces the values of one it depends on.
        let above = format!("depends: [m]\n  {}", spec("three"));
        let config = shell.machine.config();
        write(
            &config.join("modules/z/module.yaml"),
            &document("Module", "z", &above),
        );
        let printed = shell.succeeds(&["apply", "--yes", "--module", "z"], "above m");
        assert!(!printed.contains("keeps the value"), "{printed}");
    }

    /// A module applied by name beside the selected profile keeps its variables on
    /// every later run of another module.
    #[test]
    #[serial_test::serial]
    fn a_module_applied_beside_the_profile_keeps_its_variables() {
        let shell = Shell::new(&SHARED);
        let _entered = shell.enter();
        shell.succeeds(&["apply", "--yes", "--module", "late"], "late");
        let late = shell.variables();
        assert!(late.contains("LATE") && late.contains("DEMO"), "{late}");
        shell.succeeds(&["apply", "--yes", "--module", "m"], "m");
        assert_eq!(shell.variables(), late);
    }

    /// What a run says of the profile `work` when it does not load.
    const UNREAD: &str = "Profile 'work' could not be read (";

    /// The variables of a profile that does not load are known from the env files
    /// alone, which keep them and take what the run's own modules declare.
    #[test]
    #[serial_test::serial]
    fn a_run_that_cannot_read_the_profile_keeps_every_other_owners_variables() {
        let shell = Shell::new(&SHARED);
        let _entered = shell.enter();
        let _op = ToolShim::install(cfgd::seams::OP_BIN_ENV, 0, "s3cr3t \"q\" \\ $x\nnext", "");
        let _git = shell.with_git();
        shell.succeeds(&["apply", "--yes"], "over all of it");
        shell.succeeds(&["apply", "--yes", "--module", "late"], "late");
        // Written on Linux alone, for the session.
        let session = shell.home().join(".config/environment.d/cfgd.conf");
        let held = || {
            let session = session.exists().then(|| read(&session));
            (shell.variables(), session)
        };
        let (whole, in_session) = held();
        assert_eq!(in_session.is_some(), cfg!(target_os = "linux"));

        shell.machine.profile("modules: 5\n");
        for module in ["m", "late", "quiet"] {
            shell.succeeds(&["apply", "--yes", "--module", module], "unchanged");
            assert_eq!(held(), (whole.clone(), in_session.clone()), "{module}");
            let plan = shell.planned(&["--module", module]);
            assert_eq!(plan["totalActions"], 0, "{module}: {plan:#}");
        }

        let module = shell.machine.config().join("modules/m/module.yaml");
        let declared = read(&module);
        write(&module, &declared.replace("value: one", "value: two"));
        for args in [
            &["plan", "--module", "m"][..],
            &["apply", "--yes", "--module", "m"],
        ] {
            let printed = shell.succeeds(args, "with a new value");
            assert_eq!(printed.matches(UNREAD).count(), 1, "{args:?}: {printed}");
            assert!(printed.contains("invalid type"), "{args:?}: {printed}");
            let left = "entries already in the env files are left as they are until the profile \
                        loads";
            assert!(printed.contains(left), "{args:?}: {printed}");
        }
        let two = |text: &str| text.replace("one", "two");
        assert_ne!(two(&whole), whole);
        assert_eq!(held(), (two(&whole), in_session.as_deref().map(two)));
        let plan = shell.planned(&["--module", "m"]);
        assert_eq!(plan["totalActions"], 0, "{plan:#}");

        // The verbs that write a module or a config and then apply modules alone.
        let config = cfgd_core::to_posix_string(shell.machine.config());
        for args in [
            &[
                "module", "create", "new", "--env", "NEW=new", "--apply", "--yes",
            ][..],
            &["init", "--from", &config, "--apply-module", "new", "--yes"],
        ] {
            let printed = shell.succeeds(args, "with another module");
            assert_eq!(printed.matches(UNREAD).count(), 1, "{args:?}: {printed}");
            let now = shell.variables();
            for line in two(&whole).lines() {
                assert!(now.contains(line), "{args:?}, {line}: {now}");
            }
            assert!(now.contains("NEW"), "{args:?}: {now}");
        }

        // The module's own variable still goes when the module drops it.
        write(&module, &document("Module", "m", "packages: []\n"));
        shell.succeeds(&["apply", "--yes", "--module", "m"], "without its variable");
        let now = shell.variables();
        assert!(!now.contains("DEMO"), "{now}");
        for owned in ["EDITOR", "OTHER", "LATE", "NEW", "TOKEN", "git status"] {
            assert!(now.contains(owned), "{owned}: {now}");
        }
    }

    /// A config file that is there and does not parse ends every command that reads one
    /// module, which changes nothing. With no config file they run as before.
    #[test]
    #[serial_test::serial]
    fn a_run_of_one_module_stops_at_a_config_that_does_not_load() {
        let shell = Shell::new(&SHARED);
        let _entered = shell.enter();
        shell.succeeds(&["apply", "--yes", "--module", "m"], "alone");
        shell.succeeds(&["apply", "--yes", "--module", "quiet"], "alone");
        let held = || (shell.variables(), read(&shell.home().join("quiet")));
        let whole = held();

        let config = shell.machine.config().join("cfgd.yaml");
        write(&config, "spec:\n  profile: 5: 6\n");
        let module = shell.machine.config().join("modules/m/module.yaml");
        write(&module, &read(&module).replace("value: one", "value: two"));
        write(&shell.source, "# changed\n");
        for run in [
            &["plan"][..],
            &["apply", "--yes"],
            &["apply", "--dry-run"],
            &["verify"],
            &["diff"],
            &["status"],
            &["status", "--scan"],
        ] {
            for module in ["m", "quiet", "absent"] {
                let args = [run, &["--module", module]].concat();
                let (code, printed) = shell.cfgd(&args);
                assert_eq!(code, 4, "{args:?}: {printed}");
                let error = "mapping values are not allowed";
                assert!(printed.contains(error), "{args:?}: {printed}");
                assert_eq!(held(), whole, "{args:?}");
            }
        }

        std::fs::remove_file(&config).unwrap();
        for args in [
            &["plan", "--module", "m"][..],
            &["apply", "--yes", "--module", "m"],
        ] {
            shell.succeeds(args, "with no config file");
        }
        assert!(shell.variables().contains("two"));
    }

    /// The files a scope leaves out stay out, and a directory on `PATH` stays on it.
    #[test]
    #[serial_test::serial]
    fn a_run_that_cannot_read_the_profile_keeps_its_scope_and_its_path() {
        let sep = cfgd_core::PATH_LIST_SEPARATOR;
        let path = |dir: &str| format!("env:\n  - name: PATH\n    value: '{dir}{sep}$PATH'\n");
        let leak = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
        let shell = Shell::new(&Deployed {
            name: "a profile's directories and a module's",
            profile: leak(format!(
                "modules: [m]\n  {}{}",
                path("$HOME/mine"),
                // The fixture narrows it on the other systems itself.
                match cfg!(target_os = "linux") {
                    true => "  envScope: Interactive\n",
                    false => "",
                }
            )),
            modules: leak_modules(&path("/opt/m/bin")),
            source: "modules/m/files/rc",
            alone: None,
        });
        let _entered = shell.enter();
        shell.succeeds(&["apply", "--yes"], "over all of it");
        let whole = shell.variables();
        assert!(
            whole.contains("$HOME/mine") && whole.contains("/opt/m/bin"),
            "{whole}"
        );

        shell.machine.profile("modules: 5\n");
        shell.succeeds(&["apply", "--yes", "--module", "m"], "unchanged");
        assert_eq!(shell.variables(), whole);
        let module = shell.machine.config().join("modules/m/module.yaml");
        write(
            &module,
            &read(&module).replace("/opt/m/bin", "/opt/other/bin"),
        );
        shell.succeeds(&["apply", "--yes", "--module", "m"], "with a directory");
        let now = shell.variables();
        for dir in ["$HOME/mine", "/opt/m/bin", "/opt/other/bin"] {
            assert_eq!(now.matches(dir).count(), 1, "{dir}: {now}");
        }
        for file in [".profile", ".config/environment.d/cfgd.conf"] {
            assert!(!shell.home().join(file).exists(), "{file}");
        }
    }

    fn leak_modules(m: &str) -> &'static [(&'static str, &'static str)] {
        Box::leak(vec![("m", &*m.to_string().leak())].into_boxed_slice())
    }

    /// An rc file a module deploys keeps the line that loads the variables of a
    /// profile that does not load, and the one of its macOS system variables.
    #[test]
    #[serial_test::serial]
    fn a_run_that_cannot_read_the_profile_keeps_the_lines_of_a_deployed_rc_file() {
        let shell = Shell::new(&Deployed {
            name: "a module's copy beside a profile's variables",
            profile: "modules: [m]\n  system:\n    environment:\n      EDITOR: vi\n  {env}",
            modules: &[(
                "m",
                "files:\n    - target: ~/.bashrc\n      source: files/rc\n      strategy: Copy\n",
            )],
            source: "modules/m/files/rc",
            alone: Some("m"),
        });
        let _entered = shell.enter();
        let _mac = cfgd_core::reconciler::with_env_host_probe_override_guard(
            cfgd_core::reconciler::EnvHostProbeOverride {
                shell: "/bin/bash".to_string(),
                fish_present: false,
                bash_profile_exists: false,
                bash_login_exists: false,
                git_bash_present: true,
                zsh_present: false,
                macos: true,
            },
        );
        let rc = "[ -f ~/.cfgd.env ] && . ~/.cfgd.env";
        let system = cfgd_core::reconciler::MACOS_SYSTEM_ENV_SOURCE_LINE;
        let scope = ["--module", "m"];
        shell.succeeds(&["apply", "--yes", "--skip", "system"], "over all of it");
        write(&shell.rc(), &format!("# whole\n{rc}\n{system}\n"));
        shell.machine.profile("modules: 5\n");
        assert_eq!(shell.planned(&scope)["totalActions"], 0);
        shell.succeeds(&["verify", "--module", "m"], "unchanged");
        write(&shell.source, "# changed\n");
        shell.succeeds(&["apply", "--yes", "--module", "m"], "changed");
        let now = shell.holds("# changed\n", "changed", &[]);
        for line in [rc, system] {
            assert_eq!(now.matches(line).count(), 1, "{line}: {now}");
        }
        assert_eq!(shell.planned(&scope)["totalActions"], 0);
    }

    /// A file cfgd cannot read back is left as it is, and the run that has variables to
    /// write into it fails.
    #[test]
    #[serial_test::serial]
    fn a_run_that_cannot_read_an_env_file_back_fails_and_leaves_it() {
        for (with_headers, cause) in [
            (true, "is not one cfgd wrote. Remove that line, or"),
            (false, "it has no block headers"),
        ] {
            let shell = Shell::new(&SHARED);
            let _entered = shell.enter();
            let _op = ToolShim::install(cfgd::seams::OP_BIN_ENV, 0, "s3cr3t", "");
            shell.succeeds(&["apply", "--yes"], "over all of it");
            let file = cfgd_core::reconciler::primary_env_file(shell.home());
            let mut held = shell.variables();
            match with_headers {
                true => held.push_str("if true; then\n"),
                false => {
                    let lines = held.lines().filter(|line| !line.starts_with("# "));
                    held = lines.map(|line| format!("{line}\n")).collect();
                }
            }
            write(&file, &held);
            let profile = shell.machine.config().join("profiles/work.yaml");
            let loads = read(&profile);
            shell.machine.profile("modules: 5\n");
            let module = shell.machine.config().join("modules/m/module.yaml");
            write(&module, &read(&module).replace("value: one", "value: two"));

            let planned = shell.succeeds(&["plan", "--module", "m"], cause);
            let (code, printed) = shell.cfgd(&["apply", "--yes", "--module", "m"]);
            assert_eq!(code, 7, "{cause}: {printed}");
            let printed = [planned, printed];
            // A long row wraps.
            let printed = printed.map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "));
            for text in printed {
                for said in [
                    file.file_name().unwrap().to_str().unwrap(),
                    cause,
                    "orrect profile 'work' and run `cfgd apply`",
                ] {
                    assert!(text.contains(said), "{said}: {text}");
                }
            }
            assert_eq!(shell.variables(), held, "{cause}");
            // A module with no variables has nothing to write there.
            shell.succeeds(&["apply", "--yes", "--module", "quiet"], cause);

            write(&profile, &loads);
            shell.succeeds(&["apply", "--yes"], "with a profile that loads");
            let now = shell.variables();
            assert!(now.contains("two") && !now.contains("if true"), "{now}");
        }
    }

    /// Which document declares a directory's two places, and which its patches.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Declares {
        AllInProfile,
        AllInModule,
        PatchesInProfile,
    }
    use Declares::*;

    /// One source directory linked at `~/a` and copied at `~/b`, with `patches`.
    fn at_two_places(patches: &str, declares: Declares) -> Shell {
        const FILES: &str = "- target: ~/a\n      source: files/d\n      strategy: Symlink\n    - target: ~/b\n      source: files/d\n      strategy: Copy\n    ";
        let leak = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
        let of_module = |files: String, profile| Deployed {
            name: "a module's directory at two places",
            profile,
            modules: leak_modules(&files),
            source: "modules/m/files/d/kept.json",
            alone: Some("m"),
        };
        Shell::new(&match declares {
            AllInProfile => Deployed {
                name: "a profile's directory at two places",
                profile: leak(format!("files:\n    managed:\n    {FILES}{patches}")),
                modules: &[],
                source: "files/d/kept.json",
                alone: None,
            },
            AllInModule => of_module(format!("files:\n    {FILES}{patches}"), "modules: [m]\n"),
            PatchesInProfile => of_module(
                format!("files:\n    {FILES}"),
                leak(format!(
                    "modules: [m]\n  files:\n    managed:\n    {patches}"
                )),
            ),
        })
    }

    /// A patch of `target` that ensures `ensure`.
    fn patch_of(target: &str, ensure: &str) -> String {
        format!(
            "- target: {target}\n      strategy: Patch\n      patch:\n        ensure: {{{ensure}}}\n    "
        )
    }

    impl Shell {
        /// Apply, and run every command that compares the files.
        fn applies_and_compares(&self, declares: Declares, when: &str) {
            self.succeeds(&["apply", "--yes"], when);
            if declares == PatchesInProfile {
                // The profile's files come before a module's, so its patch is written
                // through the link on the apply after the one that made the link.
                self.succeeds(&["apply", "--yes"], when);
            }
            let plan = self.planned(&[]);
            assert_eq!(plan["totalActions"], 0, "{when}: {plan:#}");
            self.succeeds(&["status"], when);
            self.succeeds(&["diff", "--exit-code"], when);
            self.succeeds(&["verify", "--exit-code"], when);
            if declares != AllInProfile {
                self.succeeds(&["plan", "--module", "m"], when);
                self.succeeds(&["verify", "--module", "m", "--exit-code"], when);
            }
            self.tick();
        }
    }

    /// A file the source has no version of, made by a patch through the link, is
    /// neither copied nor counted for the refusal: the copy's file has its own patch.
    #[test]
    #[serial_test::serial]
    fn a_patch_through_a_link_makes_no_file_of_the_directorys_copy_whole() {
        let under_copy = [Some("patched: true"), Some("other: true"), None];
        let each = [AllInProfile, AllInModule, PatchesInProfile]
            .map(|declares| under_copy.map(|under_copy| (under_copy, declares)));
        for (under_copy, declares) in each.into_iter().flatten() {
            let own = under_copy.map(|ensure| patch_of("~/b/x.json", ensure));
            let patches = patch_of("~/a/x.json", "patched: true") + &own.unwrap_or_default();
            let shell = at_two_places(&patches, declares);
            let _entered = shell.enter();
            for apply in ["first", "second", "third"] {
                let when = format!("{under_copy:?}, {declares:?}, {apply} apply");
                // Something for the copy to write beside the file it leaves out.
                write(&shell.source, apply);
                shell.applies_and_compares(declares, &when);
                assert_eq!(read(&shell.home().join("b/kept.json")), apply, "{when}");
                let linked = read(&shell.home().join("a/x.json"));
                assert!(linked.contains("patched"), "{when}: {linked}");
                assert!(shell.source.with_file_name("x.json").exists(), "{when}");
                let copied = shell.home().join("b/x.json");
                let held = copied.exists().then(|| json(&copied));
                let own = under_copy.map(|ensure| {
                    let (key, _) = ensure.split_once(':').unwrap();
                    serde_json::json!({ key: true })
                });
                assert_eq!(held, own, "{when}");
            }
        }
    }

    fn json(path: &Path) -> serde_json::Value {
        serde_json::from_str(&read(path)).unwrap()
    }

    /// A file the source holds reaches the copy with the copy's patch in it, on a
    /// machine that applied before the source had it too, and so does every later
    /// change to it.
    #[test]
    #[serial_test::serial]
    fn a_copy_holds_the_sources_own_file_although_a_link_to_it_is_patched() {
        for (own, declares, already_applied) in [
            (true, AllInProfile, false),
            (true, AllInProfile, true),
            (true, AllInModule, false),
            (true, AllInModule, true),
            (true, PatchesInProfile, false),
            (true, PatchesInProfile, true),
            (false, AllInProfile, false),
            (false, AllInModule, true),
        ] {
            let case = format!("own patch: {own}, {declares:?}, old: {already_applied}");
            let mut patches = patch_of("~/a/x.json", "patched: true");
            if own {
                patches += &patch_of("~/b/x.json", "other: true");
                patches += &patch_of("~/b/y.json", "other: true");
            }
            let shell = at_two_places(&patches, declares);
            let _entered = shell.enter();
            if already_applied {
                shell.applies_and_compares(declares, &case);
            }
            let committed = shell.source.with_file_name("x.json");
            for value in ["one", "two"] {
                write(&committed, &format!(r#"{{"committed": "{value}"}}"#));
                for apply in ["first", "second"] {
                    let when = format!("{case}, {value}, {apply} apply");
                    shell.applies_and_compares(declares, &when);
                    let mut wanted = serde_json::json!({"committed": value, "patched": true});
                    assert_eq!(json(&shell.home().join("a/x.json")), wanted, "{when}");
                    if own {
                        wanted["other"] = true.into();
                    }
                    assert_eq!(json(&shell.home().join("b/x.json")), wanted, "{when}");
                }
            }
        }
    }

    /// A check of one module takes the strategy of a file that declares none from the
    /// config, as the check of all of it does.
    #[test]
    #[serial_test::serial]
    fn a_check_of_one_module_reads_the_configured_file_strategy() {
        let shell = Shell::new(&Deployed {
            name: "a module's file with no strategy",
            profile: "modules: [m]\n",
            modules: &[(
                "m",
                "files:\n    - target: ~/conf\n      source: files/rc\n",
            )],
            source: "modules/m/files/rc",
            alone: Some("m"),
        });
        let _entered = shell.enter();
        let config = shell.machine.config().join("cfgd.yaml");
        write(&config, &(read(&config) + "  fileStrategy: Copy\n"));
        shell.succeeds(&["apply", "--yes"], "copying by default");
        assert!(!shell.home().join("conf").is_symlink());
        let checks = [
            &["diff", "--exit-code"][..],
            &["verify", "--exit-code"],
            &["status", "--scan", "--exit-code"],
        ];
        for check in checks {
            for scope in [&[][..], &["--module", "m"]] {
                shell.succeeds(&[check, scope].concat(), "a converged copy");
            }
        }
        // A link to the source holds the same bytes and is not what the config asks for.
        std::fs::remove_file(shell.home().join("conf")).unwrap();
        cfgd_core::create_symlink(&shell.source, &shell.home().join("conf")).unwrap();
        for check in checks {
            for scope in [&[][..], &["--module", "m"]] {
                let (code, printed) = shell.cfgd(&[check, scope].concat());
                assert_ne!(code, 0, "{check:?} {scope:?}: {printed}");
            }
        }
    }

    /// The hash of a source stands for everything it delivers, and a run of modules
    /// alone reads no package, file or setting of its profile.
    #[test]
    #[serial_test::serial]
    fn a_run_of_one_module_keeps_the_recorded_hash_of_a_source() {
        let (_source, subscribed, _state) = common::local_source_setup("", |_| {
            (
                document(
                    "ConfigSource",
                    "acme",
                    "provides:\n    profiles: [default]\n",
                ),
                document(
                    "Profile",
                    "default",
                    "env:\n  - name: DELIVERED\n    value: acme\n",
                ),
            )
        });
        let sources = read(&subscribed.path().join("cfgd.yaml"));
        let sources = &sources[sources.find("  sources:").unwrap()..];
        for whole_first in [true, false] {
            let shell = Shell::new(&Deployed {
                name: "a module beside a source",
                profile: "modules: [m]\n",
                modules: &[("m", "{env}")],
                source: "files/rc",
                alone: Some("m"),
            });
            let _entered = shell.enter();
            let _git = shell.with_git();
            let _local = EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
            let config = shell.machine.config().join("cfgd.yaml");
            let asked = (read(&config) + sources)
                .replace("reconcile:\n", "reconcile:\n      autoApply: true\n");
            assert!(asked.contains("autoApply"));
            write(&config, &asked);
            shell.succeeds(&["sync"], "with a source");
            let recorded = || {
                cfgd_core::state::StateStore::open(&shell.home().join("state/state.db"))
                    .unwrap()
                    .source_config_hash("acme")
                    .unwrap()
                    .map(|hash| hash.config_hash)
            };
            if whole_first {
                shell.succeeds(&["apply", "--yes"], "over all of it");
                assert!(recorded().is_some());
            }
            let before = recorded();
            shell.succeeds(&["apply", "--yes", "--module", "m"], "alone");
            assert_eq!(recorded(), before, "over all of it first: {whole_first}");
        }
    }
}
