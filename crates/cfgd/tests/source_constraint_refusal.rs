//! A source whose profile breaks the source's own constraints, met by the
//! commands that take a commit of it: `source add`, `source replace`,
//! `source update` and `sync`.

use cfgd_test_fixtures as common;

mod cfgd_binary;
use cfgd_binary::cfgd_bin;
use cfgd_core::output::Printer;
use cfgd_core::test_helpers::EnvVarGuard;
use serial_test::serial;
use std::path::{Path, PathBuf};

const NO_SOURCES: &str =
    "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: t\nspec:\n  profile: default\n";
const LIMITED: &str = "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: acme\n  version: \"1.0.0\"\nspec:\n  provides:\n    profiles: [default]\n    modules: [tool, scripted]\n  policy:\n    constraints:\n      allowedTargetPaths: [~/.config/acme/]\n";

fn profile(spec: &str) -> String {
    format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n{spec}"
    )
}

const ENV: &str = "  env:\n    - name: EDITOR\n      value: vim\n";
const SCRIPT: &str = "  scripts:\n    preApply: [\"true\"]\n";
const OUTSIDE: &str =
    "  files:\n    managed:\n      - source: files/bashrc\n        target: ~/.bashrc\n";
const MODULE: &str = "  modules: [tool]\n";
const HOOK: &str =
    "  backups:\n    - name: db\n      source: ~/data\n      preBackup: [\"true\"]\n";

struct Machine {
    workspace: tempfile::TempDir,
    config_dir: tempfile::TempDir,
    state_dir: tempfile::TempDir,
}

impl Machine {
    /// A machine whose `cfgd.yaml` is subscribed to `acme`, a source carrying
    /// `spec` in its one profile and a module that writes outside its list.
    fn subscribed(spec: &str) -> Self {
        let (workspace, config_dir, state_dir) = common::local_source_setup("", |workspace| {
            let src = workspace.join("acme-src");
            std::fs::create_dir_all(src.join("files")).unwrap();
            std::fs::write(src.join("files/bashrc"), "x\n").unwrap();
            std::fs::create_dir_all(src.join("modules/tool")).unwrap();
            std::fs::write(
                src.join("modules/tool/module.yaml"),
                "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tool\nspec:\n  files:\n    - source: rc\n      target: ~/.toolrc\n",
            )
            .unwrap();
            std::fs::write(src.join("modules/tool/rc"), "x\n").unwrap();
            std::fs::create_dir_all(src.join("modules/scripted")).unwrap();
            std::fs::write(
                src.join("modules/scripted/module.yaml"),
                "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: scripted\nspec:\n  scripts:\n    postApply: [\"true\"]\n",
            )
            .unwrap();
            (LIMITED.to_string(), profile(spec))
        });
        Self {
            workspace,
            config_dir,
            state_dir,
        }
    }

    /// The same, before anything is subscribed.
    fn unsubscribed(spec: &str) -> Self {
        let machine = Self::subscribed(spec);
        std::fs::write(machine.config(), NO_SOURCES).unwrap();
        machine
    }

    /// Set `knob` under the subscription, which ends the seeded config.
    fn subscribe_with(&self, knob: &str) {
        let config = std::fs::read_to_string(self.config()).unwrap();
        std::fs::write(self.config(), format!("{config}        {knob}\n")).unwrap();
    }

    fn config(&self) -> PathBuf {
        self.config_dir.path().join("cfgd.yaml")
    }

    fn url(&self) -> String {
        cfgd_core::to_file_url(self.workspace.path().join("acme-source.git"))
    }

    fn checkout(&self) -> PathBuf {
        self.state_dir.path().join("cache/sources/acme")
    }

    fn run(&self, args: &[&str]) -> (Option<i32>, String) {
        let out = self.output(args);
        let printed = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.code(), printed)
    }

    /// The document `args` writes on stdout under `-o json`, from a run that
    /// succeeds.
    fn json(&self, args: &[&str]) -> serde_json::Value {
        let out = self.output(&[args, &["-o", "json"]].concat());
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).expect("one JSON document")
    }

    fn output(&self, args: &[&str]) -> std::process::Output {
        cfgd_bin()
            .expect("cfgd binary")
            .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
            .args(["--migration-policy", "Warn"])
            .arg("--config")
            .arg(self.config())
            .arg("--state-dir")
            .arg(self.state_dir.path())
            .arg("--cache-dir")
            .arg(self.state_dir.path().join("cache"))
            .args(args)
            .output()
            .expect("run cfgd")
    }

    /// Commit `spec` as the source's profile and publish it.
    fn publish(&self, spec: &str) {
        let src = self.workspace.path().join("acme-src");
        std::fs::write(src.join("profiles/default.yaml"), profile(spec)).unwrap();
        self.publish_file("profiles/default.yaml");
    }

    /// Commit the file at `path` of the source's work tree and publish it.
    fn publish_file(&self, path: &str) {
        let src = self.workspace.path().join("acme-src");
        let repo = git2::Repository::open(&src).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new(path)).unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        let head = repo.head().unwrap();
        let parent = head.peel_to_commit().unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "next", &tree, &[&parent])
            .unwrap();
        let branch = head.name().unwrap().to_string();
        repo.find_remote("origin")
            .unwrap()
            .push(&[&format!("{branch}:{branch}")], None)
            .unwrap();
    }
}

fn head(checkout: &Path) -> Option<String> {
    cfgd_core::sources::SourceManager::head_commit(checkout)
}

#[test]
fn source_add_refuses_a_profile_that_breaks_the_sources_constraints() {
    for (spec, named) in [
        (OUTSIDE, "constraints.allowedTargetPaths"),
        (SCRIPT, "not allowed to run scripts"),
        (MODULE, "module 'tool'"),
    ] {
        let machine = Machine::unsubscribed(spec);
        let (code, printed) =
            machine.run(&["source", "add", &machine.url(), "--name", "acme", "--yes"]);
        assert_eq!(code, Some(4), "{printed}");
        assert!(printed.contains(named), "{named}: {printed}");
        assert!(!printed.contains("Failed to preview"), "{printed}");
        assert!(!printed.contains("Subscribed"), "{printed}");
        assert_eq!(
            std::fs::read_to_string(machine.config()).unwrap(),
            NO_SOURCES
        );
        assert!(!machine.config_dir.path().join("sources.lock").exists());
        assert!(!machine.checkout().exists(), "a refused source is cached");
    }
}

/// The constraints hold on a machine with no config to preview conflicts
/// against, and the structured refusal carries the composition error.
#[test]
fn source_add_judges_the_source_without_a_config_too() {
    let machine = Machine::unsubscribed(OUTSIDE);
    std::fs::remove_file(machine.config()).unwrap();
    let url = machine.url();
    let (code, printed) = machine.run(&[
        "source", "add", &url, "--name", "acme", "--yes", "-o", "json",
    ]);
    assert_eq!(code, Some(4), "{printed}");
    assert!(printed.contains("\"error\": \"composition\""), "{printed}");
    assert!(!machine.config().exists());
}

#[test]
fn source_add_takes_a_script_the_subscriber_permits() {
    let machine = Machine::unsubscribed(SCRIPT);
    let url = machine.url();
    let (code, printed) = machine.run(&[
        "source",
        "add",
        &url,
        "--name",
        "acme",
        "--yes",
        "--allow-scripts",
    ]);
    assert_eq!(code, Some(0), "{printed}");
    assert!(
        printed.contains("No conflicts with current config"),
        "{printed}"
    );
    assert!(machine.checkout().join("cfgd-source.yaml").is_file());
}

#[test]
fn source_replace_with_a_violating_source_leaves_the_old_one() {
    let machine = Machine::subscribed(ENV);
    let (code, printed) = machine.run(&["sync"]);
    assert_eq!(code, Some(0), "{printed}");
    let other = Machine::subscribed(OUTSIDE);
    let config = std::fs::read_to_string(machine.config()).unwrap();
    let lock = machine.config_dir.path().join("sources.lock");
    let locked = std::fs::read_to_string(&lock).unwrap();
    let commit = head(&machine.checkout());
    assert!(commit.is_some());

    let (code, printed) = machine.run(&["source", "replace", "acme", &other.url()]);

    assert_eq!(code, Some(4), "{printed}");
    assert!(
        printed.contains("constraints.allowedTargetPaths"),
        "{printed}"
    );
    assert_eq!(std::fs::read_to_string(machine.config()).unwrap(), config);
    assert_eq!(std::fs::read_to_string(&lock).unwrap(), locked);
    assert_eq!(head(&machine.checkout()), commit);
}

/// A script the old subscription permits is permitted to its replacement.
#[test]
fn source_replace_judges_the_new_source_under_the_kept_subscription() {
    let machine = Machine::subscribed(ENV);
    let config = std::fs::read_to_string(machine.config()).unwrap();
    std::fs::write(
        machine.config(),
        format!("{config}        allowScripts: true\n"),
    )
    .unwrap();
    let other = Machine::subscribed(SCRIPT);
    let (code, printed) = machine.run(&["source", "replace", "acme", &other.url()]);
    assert_eq!(code, Some(0), "{printed}");
    let written = std::fs::read_to_string(machine.config()).unwrap();
    assert!(written.contains("allowScripts: true"), "{written}");
}

/// Update `acme` in this process, answering its permission question with yes.
fn update(machine: &Machine, edits: cfgd::cli::source::SubscriptionEdits) -> (usize, String) {
    let _allow = EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let mut cli = common::cli_for(machine.config_dir.path(), machine.state_dir.path());
    cli.cache_dir = Some(machine.state_dir.path().join("cache"));
    let (printer, cap) = Printer::for_test_doc_with_prompt_responses(vec![
        cfgd_core::output::PromptAnswer::Confirm(true),
    ]);
    let errors = cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
        cfgd::cli::source::run_source_update(run, Some("acme"), edits)
    })
    .unwrap();
    drop(printer);
    (errors, cap.human())
}

#[test]
#[serial]
fn source_update_keeps_the_accepted_commit_when_the_new_one_breaks_a_constraint() {
    for spec in [OUTSIDE, SCRIPT, MODULE] {
        let machine = Machine::subscribed(ENV);
        assert_eq!(update(&machine, Default::default()).0, 0);
        let lock = machine.config_dir.path().join("sources.lock");
        let locked = std::fs::read_to_string(&lock).unwrap();
        let commit = head(&machine.checkout());
        machine.publish(spec);

        let (errors, printed) = update(&machine, Default::default());

        assert_eq!(errors, 1, "{printed}");
        assert!(printed.contains("Not updated"), "{printed}");
        assert_eq!(std::fs::read_to_string(&lock).unwrap(), locked, "{spec}");
        assert_eq!(head(&machine.checkout()), commit, "{spec}");
        let on_disk = machine.checkout().join("profiles/default.yaml");
        assert_eq!(std::fs::read_to_string(on_disk).unwrap(), profile(ENV));
    }
}

/// The knob written by the same command decides what the update may carry.
#[test]
#[serial]
fn source_update_judges_the_source_under_the_knob_it_writes() {
    let machine = Machine::subscribed(ENV);
    assert_eq!(update(&machine, Default::default()).0, 0);
    machine.publish(SCRIPT);
    let permit = cfgd::cli::source::SubscriptionEdits {
        allow_scripts: Some(true),
        ..Default::default()
    };
    let (errors, printed) = update(&machine, permit);
    assert_eq!(errors, 0, "{printed}");
    let on_disk = machine.checkout().join("profiles/default.yaml");
    assert_eq!(std::fs::read_to_string(on_disk).unwrap(), profile(SCRIPT));
}

/// Sync in this process, answering a permission question with yes. True when
/// the run refused.
fn sync(machine: &Machine) -> (bool, String) {
    let _allow = EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let mut cli = common::cli_for(machine.config_dir.path(), machine.state_dir.path());
    cli.cache_dir = Some(machine.state_dir.path().join("cache"));
    let (printer, cap) = Printer::for_test_doc_with_prompt_responses(vec![
        cfgd_core::output::PromptAnswer::Confirm(true),
    ]);
    let refused = cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
        cfgd::cli::sync::run_sync(run).map(|payload| cfgd::cli::sync::sync_refused(&payload))
    })
    .unwrap();
    drop(printer);
    (refused, cap.human())
}

/// What `cfgd sync` takes, `cfgd apply` runs: a commit its own constraints
/// refuse is left where `source update` leaves it.
#[test]
#[serial]
fn sync_keeps_the_accepted_commit_when_the_new_one_breaks_a_constraint() {
    for spec in [OUTSIDE, SCRIPT, MODULE] {
        let machine = Machine::subscribed(ENV);
        let (refused, printed) = sync(&machine);
        assert!(!refused, "{printed}");
        let lock = machine.config_dir.path().join("sources.lock");
        let locked = std::fs::read_to_string(&lock).unwrap();
        let commit = head(&machine.checkout());
        machine.publish(spec);

        let (refused, printed) = sync(&machine);

        assert!(refused, "{printed}");
        assert!(printed.contains("Not synced"), "{printed}");
        assert_eq!(std::fs::read_to_string(&lock).unwrap(), locked, "{spec}");
        assert_eq!(head(&machine.checkout()), commit, "{spec}");
        let on_disk = machine.checkout().join("profiles/default.yaml");
        assert_eq!(std::fs::read_to_string(on_disk).unwrap(), profile(ENV));
        let (code, printed) = machine.run(&["plan"]);
        assert_eq!(
            code,
            Some(0),
            "the next run uses the accepted commit: {printed}"
        );
    }
}

/// Every knob `source update` turns off is written, and the run that asked for
/// it succeeds and says so, whatever the source carries. The population is the
/// command's own flags.
#[test]
fn every_knob_source_update_turns_off_is_written_and_reported_as_done() {
    let command = <cfgd::cli::Cli as clap::CommandFactory>::command();
    let update = command
        .find_subcommand("source")
        .and_then(|source| source.find_subcommand("update"))
        .expect("source update");
    let halves: Vec<&str> = update
        .get_arguments()
        .filter_map(|arg| arg.get_long())
        .filter_map(|long| long.strip_prefix("no-"))
        .collect();
    assert!(halves.contains(&"allow-scripts"), "{halves:?}");
    for half in halves {
        let mut words = half.split('-');
        let first = words.next().unwrap().to_string();
        let knob = words.fold(first, |key, word| {
            format!("{key}{}{}", word[..1].to_uppercase(), &word[1..])
        });
        for spec in [HOOK, SCRIPT, ENV] {
            let machine = Machine::subscribed(spec);
            machine.subscribe_with("allowScripts: true");
            let (code, printed) = machine.run(&["sync"]);
            assert_eq!(code, Some(0), "{printed}");
            if half != "allow-scripts" {
                machine.subscribe_with(&format!("{knob}: true"));
            }
            let flag = format!("--no-{half}");
            let args = ["source", "update", "acme", &flag];

            let (code, printed) = machine.run(&args);

            assert_eq!(code, Some(0), "{flag}: {printed}");
            for wrong in ["Not updated", "failed to update", "Retry with"] {
                assert!(!printed.contains(wrong), "{flag}: {printed}");
            }
            let written = std::fs::read_to_string(machine.config()).unwrap();
            assert!(written.contains(&format!("{knob}: false")), "{written}");
            let payload = machine.json(&args);
            assert_eq!(payload["subscription"][&knob], false, "{payload}");
            assert_eq!(payload["errors"], 0, "{payload}");
            assert_eq!(payload["sources"][0]["status"], "updated", "{payload}");
        }
    }
}

/// Turning a knob off is done once the config records it, so a fetch that
/// brings nothing in is a warning: the row, the exit code, the payload and the
/// file all say the knob is off and the accepted commit is kept.
#[test]
fn a_knob_turned_off_is_done_whatever_its_fetch_comes_to() {
    const OTHER_ENV: &str = "  env:\n    - name: EDITOR\n      value: nano\n";
    let unreachable = |machine: &Machine| {
        let repo = machine.workspace.path().join("acme-source.git");
        std::fs::rename(&repo, repo.with_extension("gone")).unwrap();
    };
    let unsigned = |machine: &Machine| {
        let manifest = machine.workspace.path().join("acme-src/cfgd-source.yaml");
        std::fs::write(
            manifest,
            format!("{LIMITED}      requireSignedCommits: true\n"),
        )
        .unwrap();
        machine.publish_file("cfgd-source.yaml");
    };
    let asks = |machine: &Machine| machine.publish(OTHER_ENV);
    type Break<'a> = &'a dyn Fn(&Machine);
    let cases: [(&str, Break, &str); 3] = [
        ("unreachable origin", &unreachable, "⚠ Not fetched — "),
        ("refused signature", &unsigned, "⚠ Not fetched — "),
        (
            "permission change with no terminal",
            &asks,
            "⚠ Fetched commit not taken — its permission changes need approval at a terminal",
        ),
    ];
    for (flag, knob, label) in [
        ("--no-allow-scripts", "allowScripts", "Scripts Allowed"),
        (
            "--no-require-signed-commits",
            "requireSignedCommits",
            "Require Signed Commits",
        ),
    ] {
        for (case, breaks, row) in &cases {
            let machine = Machine::subscribed(HOOK);
            machine.subscribe_with("allowScripts: true");
            let (code, printed) = machine.run(&["sync"]);
            assert_eq!(code, Some(0), "{printed}");
            if knob != "allowScripts" {
                machine.subscribe_with(&format!("{knob}: true"));
            }
            let commit = head(&machine.checkout()).expect("an accepted commit");
            let lock = machine.config_dir.path().join("sources.lock");
            let locked = std::fs::read_to_string(&lock).unwrap();
            breaks(&machine);
            let args = ["source", "update", "acme", flag];

            let (code, printed) = machine.run(&args);

            let case = format!("{flag}, {case}: {printed}");
            assert_eq!(code, Some(0), "{case}");
            assert!(printed.contains(&format!("✓ {label} — yes → no")), "{case}");
            assert!(printed.contains(row), "{case}");
            assert!(printed.contains("skipped 1, errored 0"), "{case}");
            for wrong in ["Not updated", "Update failed", "Retry with", "✗"] {
                assert!(!printed.contains(wrong), "`{wrong}` in {case}");
            }
            let barred = printed.contains("⚠ Scripts it may no longer run — a preBackup hook");
            assert_eq!(barred, knob == "allowScripts", "{case}");
            let written = std::fs::read_to_string(machine.config()).unwrap();
            assert!(written.contains(&format!("{knob}: false")), "{case}");
            assert_eq!(head(&machine.checkout()).as_ref(), Some(&commit), "{case}");
            assert_eq!(std::fs::read_to_string(&lock).unwrap(), locked, "{case}");

            let payload = machine.json(&args);
            assert_eq!(payload["subscription"][knob], false, "{payload}");
            assert_eq!(payload["errors"], 0, "{payload}");
            assert_eq!(payload["skipped"], 1, "{payload}");
            let source = &payload["sources"][0];
            assert_eq!(source["status"], "skipped", "{payload}");
            assert_eq!(source["commit"], commit.as_str(), "{payload}");
            let reason = source["reason"].as_str().expect("a reason");
            assert!(printed.contains(reason), "{reason} in {case}");
        }
    }
}

/// A fetch that fails under a knob turned on, or under no knob, is the failure
/// of what was asked, and the payload says why.
#[test]
fn a_failed_fetch_under_any_other_update_exits_1_with_its_reason() {
    for flags in [&[][..], &["--require-signed-commits"]] {
        let machine = Machine::subscribed(ENV);
        assert_eq!(machine.run(&["sync"]).0, Some(0));
        let repo = machine.workspace.path().join("acme-source.git");
        std::fs::rename(&repo, repo.with_extension("gone")).unwrap();
        let args = [&["source", "update", "acme"], flags].concat();

        let (code, printed) = machine.run(&args);

        assert_eq!(code, Some(1), "{printed}");
        assert!(printed.contains("✗ Update failed — "), "{printed}");
        let written = std::fs::read_to_string(machine.config()).unwrap();
        assert_eq!(
            written.contains("requireSignedCommits: true"),
            !flags.is_empty(),
            "{written}"
        );
        let out = machine.output(&[&args[..], &["-o", "json"]].concat());
        assert_eq!(out.status.code(), Some(1));
        let payload: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(payload["sources"][0]["status"], "error", "{payload}");
        assert!(payload["sources"][0]["reason"].is_string(), "{payload}");
    }
}

/// The sample the docs show for a demand turned on is what the command prints.
#[test]
fn the_documented_signature_demand_sample_is_what_the_command_prints() {
    let machine = Machine::subscribed(ENV);
    assert_eq!(machine.run(&["sync"]).0, Some(0));
    let args = ["source", "update", "acme", "--require-signed-commits"];
    let (code, printed) = machine.run(&[&args[..], &["--hints"]].concat());
    assert_eq!(code, Some(0), "{printed}");
    let docs = include_str!("../../../docs/cli-reference.md");
    let command = format!("$ cfgd {}\n", args.join(" "));
    let sample = docs.split(&command).nth(1).expect("a sample in the docs");
    let sample = sample.split("\n```").next().unwrap();
    assert!(printed.contains(sample), "{sample}\n\n{printed}");
}

/// A checkout nothing can be read from says so: silence would read as a source
/// that carries no scripts.
#[test]
fn a_revocation_says_when_the_scripts_could_not_be_listed() {
    let machine = Machine::subscribed(HOOK);
    machine.subscribe_with("allowScripts: true");
    let repo = machine.workspace.path().join("acme-source.git");
    std::fs::rename(&repo, repo.with_extension("gone")).unwrap();
    let args = ["source", "update", "acme", "--no-allow-scripts"];

    let (code, printed) = machine.run(&args);

    assert_eq!(code, Some(0), "{printed}");
    assert!(
        printed.contains("⚠ Could not list the scripts it carries — "),
        "{printed}"
    );
    let payload = machine.json(&args);
    assert_eq!(payload["barredScripts"], serde_json::Value::Null);
    assert!(payload.as_object().unwrap().contains_key("barredScripts"));
}

/// Taking the permission away names what the source may no longer run, and the
/// way on from a config the next apply would stop at.
#[test]
fn source_update_names_the_scripts_a_revocation_bars() {
    for (spec, named) in [
        (HOOK, "a preBackup hook on backup 'db'"),
        (SCRIPT, "a preApply script"),
    ] {
        let machine = Machine::subscribed(spec);
        machine.subscribe_with("allowScripts: true");
        assert_eq!(machine.run(&["sync"]).0, Some(0));

        let args = ["source", "update", "acme", "--no-allow-scripts"];
        let (_, printed) = machine.run(&args);

        assert!(
            printed.contains(&format!("⚠ Scripts it may no longer run — {named}")),
            "{printed}"
        );
        let command = format!("$ cfgd {}\n", args.join(" "));
        let docs = include_str!("../../../docs/cli-reference.md");
        let sample = docs.split(&command).nth(1).expect("a sample in the docs");
        let sample = sample.split("\n```").next().unwrap();
        let sample = sample.replace("a preBackup hook on backup 'db'", named);
        assert!(printed.contains(&sample), "{sample}\n\n{printed}");
        let payload = machine.json(&args);
        assert_eq!(payload["barredScripts"], serde_json::json!([named]));
    }
}

/// A commit that arrives with scripts in the very update that takes the
/// permission away is left where every refused commit is, and the revocation
/// still succeeds.
#[test]
#[serial]
fn a_revocation_leaves_a_new_commit_that_carries_scripts() {
    let machine = Machine::subscribed(ENV);
    machine.subscribe_with("allowScripts: true");
    assert_eq!(machine.run(&["sync"]).0, Some(0));
    let commit = head(&machine.checkout());
    let lock = machine.config_dir.path().join("sources.lock");
    let locked = std::fs::read_to_string(&lock).unwrap();
    machine.publish(HOOK);
    let revoke = cfgd::cli::source::SubscriptionEdits {
        allow_scripts: Some(false),
        ..Default::default()
    };

    let (errors, printed) = update(&machine, revoke);

    assert_eq!(errors, 0, "{printed}");
    assert!(
        printed.contains(
            "⚠ Fetched commit not taken — it carries a preBackup hook on backup 'db', \
             which this source may not run"
        ),
        "{printed}"
    );
    assert!(printed.contains("Scripts Allowed — yes"), "{printed}");
    assert!(!printed.contains("Scripts it may no longer"), "{printed}");
    assert!(printed.contains("skipped 1, errored 0"), "{printed}");
    assert_eq!(head(&machine.checkout()), commit);
    assert_eq!(std::fs::read_to_string(&lock).unwrap(), locked);
    let (code, printed) = machine.run(&["plan"]);
    assert_eq!(code, Some(0), "{printed}");
}

/// The source's own manifest can permit its scripts, and then the subscriber's
/// knob takes nothing away.
#[test]
fn a_revocation_the_source_itself_overrides_says_the_scripts_still_run() {
    let machine = Machine::subscribed(HOOK);
    let manifest = machine.workspace.path().join("acme-src/cfgd-source.yaml");
    std::fs::write(&manifest, format!("{LIMITED}      noScripts: false\n")).unwrap();
    machine.publish_file("cfgd-source.yaml");
    machine.subscribe_with("allowScripts: true");
    assert_eq!(machine.run(&["sync"]).0, Some(0));

    let (code, printed) = machine.run(&["source", "update", "acme", "--no-allow-scripts"]);

    assert_eq!(code, Some(0), "{printed}");
    assert!(
        printed.contains("⚠ Scripts still run — its own constraints.noScripts: false permits"),
        "{printed}"
    );
}

/// What a source can carry that needs the script permission.
const NEEDS_SCRIPTS: [&str; 5] = [
    SCRIPT,
    HOOK,
    "  modules: [scripted]\n",
    "  packages:\n    custom:\n      - { name: acmepkg, check: \"true\", listInstalled: \"true\", install: \"true\", uninstall: \"true\", packages: [] }\n",
    "  files:\n    managed:\n      - target: ~/.config/acme/app.ini\n        strategy: Patch\n        patch: { script: cat }\n",
];
/// What only the source's author can change.
const NEEDS_THE_AUTHOR: [&str; 4] = [
    OUTSIDE,
    MODULE,
    "  secrets:\n    - source: secrets/token\n      target: ~/.config/acme/token\n",
    "  system:\n    sysctl:\n      vm.swappiness: \"10\"\n",
];

/// No subscription exists before `source add` finishes, so its refusals name no
/// field of one and no command that edits one, and the flag they name works.
#[test]
fn a_refused_source_add_advises_only_what_works_before_a_subscription_exists() {
    for spec in NEEDS_SCRIPTS.into_iter().chain(NEEDS_THE_AUTHOR) {
        let machine = Machine::unsubscribed(spec);
        let url = machine.url();
        let args = ["source", "add", &url, "--name", "acme", "--yes"];
        let (code, printed) = machine.run(&args);
        assert_eq!(code, Some(4), "{spec}: {printed}");
        for wrong in ["subscription.", "source update"] {
            assert!(!printed.contains(wrong), "{spec}: {printed}");
        }
        let scripts = NEEDS_SCRIPTS.contains(&spec);
        assert_eq!(printed.contains("--allow-scripts"), scripts, "{printed}");
        let (_, json) = machine.run(&[&args[..], &["-o", "json"]].concat());
        assert!(json.contains("\"message\""), "{json}");
        assert_eq!(json.contains("--allow-scripts"), scripts, "{json}");
        if scripts {
            assert!(printed.contains("not allowed to run scripts"), "{printed}");
            let (code, printed) = machine.run(&[&args[..], &["--allow-scripts"]].concat());
            assert_eq!(code, Some(0), "{spec}: {printed}");
        }
    }
}

/// On a source already subscribed, every refusal for a script names the command
/// that permits it and the field that command writes, and the command works.
#[test]
fn a_refused_script_of_a_subscribed_source_advises_the_command_that_permits_it() {
    const COMMAND: &str = "`cfgd source update acme --allow-scripts`";
    for spec in NEEDS_SCRIPTS {
        let machine = Machine::subscribed(spec);
        let other = Machine::subscribed(spec);
        let replace = ["source", "replace", "acme", &other.url()];
        for args in [&["source", "update", "acme"][..], &["sync"], &replace] {
            let (code, printed) = machine.run(args);
            assert_ne!(code, Some(0), "{args:?}: {printed}");
            for named in [COMMAND, "subscription.allowScripts: true"] {
                assert!(printed.contains(named), "{args:?}: {printed}");
            }
            assert!(!printed.contains("Retry with"), "{args:?}: {printed}");
            if args[1..] != replace[1..] {
                assert!(
                    printed.contains(&format!("→ Allow its scripts with {COMMAND}")),
                    "{args:?}: {printed}"
                );
            }
        }
        let (code, printed) = machine.run(&["source", "update", "acme", "--allow-scripts"]);
        assert_eq!(code, Some(0), "{spec}: {printed}");
        let (code, printed) = machine.run(&replace);
        assert_eq!(code, Some(0), "{spec}: {printed}");
    }
}

/// The screen a subscription is approved from shows a backup and the whole of
/// its hooks, when the backup is all the profile declares and when the profile
/// only inherits the one that declares it.
#[test]
fn source_add_shows_a_backup_and_its_hooks_before_subscribing() {
    const BACKUP: &str = "  backups:\n    - name: db\n      source: /srv/data\n      preBackup:\n        - |\n          echo first\n          echo second\n";
    for inherited in [false, true] {
        let machine = Machine::unsubscribed(BACKUP);
        if inherited {
            let base = machine.workspace.path().join("acme-src/profiles/base.yaml");
            let named = profile(BACKUP).replace("name: default", "name: base");
            std::fs::write(base, named).unwrap();
            machine.publish_file("profiles/base.yaml");
            machine.publish("  inherits: [base]\n");
        }
        let url = machine.url();
        let (code, printed) = machine.run(&[
            "source",
            "add",
            &url,
            "--name",
            "acme",
            "--yes",
            "--allow-scripts",
        ]);
        assert_eq!(code, Some(0), "{printed}");
        for shown in [
            "Backups",
            "db",
            "/srv/data",
            "preBackup",
            "echo first",
            "echo second",
        ] {
            assert!(printed.contains(shown), "`{shown}` in: {printed}");
        }
        assert!(!printed.contains("(none)"), "{printed}");
        assert_eq!(printed.contains("profile:base"), inherited, "{printed}");
    }
}
