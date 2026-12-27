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
const LIMITED: &str = "apiVersion: cfgd.io/v1alpha1\nkind: ConfigSource\nmetadata:\n  name: acme\n  version: \"1.0.0\"\nspec:\n  provides:\n    profiles: [default]\n    modules: [tool]\n  policy:\n    constraints:\n      allowedTargetPaths: [~/.config/acme/]\n";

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
        let out = cfgd_bin()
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
            .expect("run cfgd");
        let printed = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.code(), printed)
    }

    /// Commit `spec` as the source's profile and publish it.
    fn publish(&self, spec: &str) {
        let src = self.workspace.path().join("acme-src");
        std::fs::write(src.join("profiles/default.yaml"), profile(spec)).unwrap();
        let repo = git2::Repository::open(&src).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("profiles/default.yaml")).unwrap();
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
