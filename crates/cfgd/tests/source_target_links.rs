//! A source held to `allowedTargetPaths` writes nothing outside them, through a
//! symlinked directory included, and one held to `noSecretsRead` gets none of
//! the user's secrets. Through the real binary.
#![cfg(unix)]

use std::path::{Path, PathBuf};

use cfgd_test_fixtures as common;

mod cfgd_binary;
use cfgd_binary::{cfgd_bin, search_path};

/// A machine subscribed to a source allowed to write below `allowed/` only.
/// `outside/` holds one file of the user's.
struct Machine {
    workspace: tempfile::TempDir,
    config: tempfile::TempDir,
    state: tempfile::TempDir,
}

const HEAD: &str = "apiVersion: cfgd.io/v1alpha1\nkind:";

impl Machine {
    /// `profile` is the source's profile `spec`, `module` the `files` of its
    /// module `m`. `@` in either stands for the workspace.
    fn new(profile: &str, module: &str, prepare: impl FnOnce(&Path)) -> Self {
        Self::constrained("", profile, module, prepare)
    }

    /// [`Self::new`] with a further line of the source's `constraints`.
    fn constrained(
        constraint: &str,
        profile: &str,
        module: &str,
        prepare: impl FnOnce(&Path),
    ) -> Self {
        Self::listing("'@/allowed/'", constraint, profile, module, prepare)
    }

    /// [`Self::constrained`] with `listed` as the `allowedTargetPaths`.
    fn listing(
        listed: &str,
        constraint: &str,
        profile: &str,
        module: &str,
        prepare: impl FnOnce(&Path),
    ) -> Self {
        let (workspace, config, state) = common::local_source_setup("", |workspace| {
            let at = cfgd_core::to_posix_string(workspace);
            for dir in ["allowed", "outside", "acme-src/modules/m/tree"] {
                std::fs::create_dir_all(workspace.join(dir)).unwrap();
            }
            std::fs::write(workspace.join("outside/mine"), "mine").unwrap();
            let body = workspace.join("acme-src/modules/m");
            std::fs::write(body.join("conf"), "from acme").unwrap();
            std::fs::write(body.join("tree/kept"), "kept").unwrap();
            std::os::unix::fs::symlink(workspace.join("outside"), body.join("tree/out")).unwrap();
            std::fs::write(
                body.join("module.yaml"),
                format!("{HEAD} Module\nmetadata:\n  name: m\nspec:\n  files:\n{module}")
                    .replace('@', &at),
            )
            .unwrap();
            prepare(workspace);
            (
                format!(
                    "{HEAD} ConfigSource\nmetadata:\n  name: acme\nspec:\n  provides:\n    profiles: [default]\n    modules: [m]\n  policy:\n    constraints:\n      allowedTargetPaths: [{listed}]\n{constraint}"
                ).replace('@', &at),
                format!("{HEAD} Profile\nmetadata:\n  name: default\nspec:\n{profile}")
                    .replace('@', &at),
            )
        });
        std::fs::create_dir_all(config.path().join("files")).unwrap();
        std::fs::write(config.path().join("files/conf"), "from acme").unwrap();
        let machine = Self {
            workspace,
            config,
            state,
        };
        // A first commit that the constraints refuse is what several cases apply.
        if machine.run(&["sync"]).0 != Some(0) {
            machine.hold();
        }
        machine
    }

    fn run(&self, args: &[&str]) -> (Option<i32>, String) {
        let out = cfgd_bin()
            .expect("cfgd binary")
            .env("PATH", search_path::holding(&[&self.at("bin")]))
            .env(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1")
            .arg("--config")
            .arg(self.config.path().join("cfgd.yaml"))
            .arg("--state-dir")
            .arg(self.state.path())
            .arg("--cache-dir")
            .arg(self.state.path().join("cache"))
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

    /// Apply in this process at a terminal that gives `answers`, with the text of
    /// the error the apply ended on.
    fn apply_answering(
        &self,
        answers: Vec<cfgd_core::output::PromptAnswer>,
    ) -> (Result<(), String>, String) {
        let mut cli = common::cli_for(self.config.path(), self.state.path());
        cli.cache_dir = Some(self.state.path().join("cache"));
        cli.yes = false;
        let (printer, cap) =
            cfgd_core::output::Printer::for_test_doc_with_prompt_responses(answers);
        let args = cfgd::cli::ApplyArgs {
            yes: false,
            ..common::apply_args()
        };
        let applied = cfgd::cli::RunContext::for_test(&cli, &printer, |run| {
            cfgd::cli::apply::run_apply(run, &args)
        });
        drop(printer);
        (
            applied.map(|_| ()).map_err(|e| format!("{e:#}")),
            cap.human(),
        )
    }

    /// Publish `module` as the `files` of module `m`, after `change` to its
    /// directory, and hold it as approved.
    fn publish(&self, module: &str, change: impl FnOnce(&Path)) {
        self.approve(&self.offer(module, change));
        self.hold();
    }

    /// Put what the source publishes in the cache with no fetch to judge it, as
    /// a version of cfgd that accepted it left it.
    fn hold(&self) {
        let source = git2::Repository::open(self.at("acme-src")).unwrap();
        let origin = source.find_remote("origin").unwrap();
        let checkout = self.state.path().join("cache/sources/acme");
        let _ = std::fs::remove_dir_all(&checkout);
        git2::Repository::clone(origin.url().unwrap(), &checkout).unwrap();
    }

    /// Push `module` as the `files` of module `m`, after `change` to its
    /// directory, returning the commit.
    fn offer(&self, module: &str, change: impl FnOnce(&Path)) -> String {
        let body = self.at("acme-src/modules/m");
        change(&body);
        let at = cfgd_core::to_posix_string(self.workspace.path());
        let yaml = format!("{HEAD} Module\nmetadata:\n  name: m\nspec:\n  files:\n{module}");
        std::fs::write(body.join("module.yaml"), yaml.replace('@', &at)).unwrap();
        self.push()
    }

    /// The commit this machine's checkout of the source is at.
    fn accepted(&self) -> String {
        self.accepted_of("acme")
    }

    fn accepted_of(&self, source: &str) -> String {
        let checkout = self.state.path().join("cache/sources").join(source);
        let repo = git2::Repository::open(checkout).unwrap();
        let head = repo.head().unwrap();
        head.target().unwrap().to_string()
    }

    /// Move this machine's checkout of `source` to `commit`, which it has fetched.
    fn put_at(&self, source: &str, commit: &str) {
        let checkout = self.state.path().join("cache/sources").join(source);
        let repo = git2::Repository::open(checkout).unwrap();
        let commit = repo.revparse_single(commit).unwrap();
        repo.reset(&commit, git2::ResetType::Hard, None).unwrap();
    }

    /// Fetch with the command `fetch` names, `daemon` being one of its syncs.
    fn fetch(&self, fetch: &[&str]) -> (Option<i32>, String) {
        if fetch == ["daemon"] {
            self.daemon_sync();
            return (None, String::new());
        }
        self.run(fetch)
    }

    /// Record `commit` as the one approved of `acme`, as answering the question
    /// does.
    fn approve(&self, commit: &str) {
        self.approve_of("acme", commit);
    }

    fn approve_of(&self, source: &str, commit: &str) {
        let lock = cfgd_core::load_sources_lockfile(self.config.path()).unwrap();
        let mut entry = lock
            .sources
            .into_iter()
            .find(|entry| entry.name == source)
            .unwrap();
        entry.resolved_commit = commit.to_string();
        cfgd_core::update_source_lock_entry(self.config.path(), entry).unwrap();
    }

    /// Subscribe to a second source, `other`, held to `allowed/` too. `profile` is
    /// the `spec` of its profile and `module` the `files` of its module `l`, whose
    /// `tree` holds a link that leads outside.
    fn subscribe_other(&self, profile: &str, module: &str, listed_first: bool) {
        let body = self.at("other-src/modules/l");
        std::fs::create_dir_all(body.join("tree")).unwrap();
        std::fs::write(body.join("conf"), "from other").unwrap();
        std::os::unix::fs::symlink(self.at("outside"), body.join("tree/out")).unwrap();
        let at = cfgd_core::to_posix_string(self.workspace.path());
        std::fs::write(
            self.at("other-src/cfgd-source.yaml"),
            format!("{HEAD} ConfigSource\nmetadata:\n  name: other\nspec:\n  provides:\n    profiles: [asks]\n    modules: [l]\n  policy:\n    constraints:\n      allowedTargetPaths: ['{at}/allowed/']\n"),
        )
        .unwrap();
        self.offer_other(profile, module);

        let other = git2::Repository::open(self.at("other-src")).unwrap();
        let branch = other.head().unwrap().shorthand().unwrap().to_string();
        let acme = git2::Repository::open(self.at("acme-src")).unwrap();
        let url = acme.find_remote("origin").unwrap();
        let url = url
            .url()
            .unwrap()
            .replace("acme-source.git", "other-src/.git");
        let entry = format!(
            "    - name: other\n      origin:\n        type: Git\n        url: {url}\n        branch: {branch}\n      subscription:\n        profile: asks\n"
        );
        let config = self.config.path().join("cfgd.yaml");
        let text = std::fs::read_to_string(&config).unwrap();
        let subscribed = if listed_first {
            text.replace("  sources:\n", &format!("  sources:\n{entry}"))
        } else {
            format!("{}\n{entry}", text.trim_end())
        };
        std::fs::write(&config, subscribed).unwrap();
    }

    /// Commit a new profile and module of `other`, returning the commit.
    fn offer_other(&self, profile: &str, module: &str) -> String {
        let source = self.at("other-src");
        let at = cfgd_core::to_posix_string(self.workspace.path());
        std::fs::create_dir_all(source.join("profiles")).unwrap();
        let profile = format!("{HEAD} Profile\nmetadata:\n  name: asks\nspec:\n{profile}");
        std::fs::write(source.join("profiles/asks.yaml"), profile.replace('@', &at)).unwrap();
        let module = format!("{HEAD} Module\nmetadata:\n  name: l\nspec:\n  files:\n{module}");
        std::fs::write(
            source.join("modules/l/module.yaml"),
            module.replace('@', &at),
        )
        .unwrap();
        commit_all(&source);
        let repo = git2::Repository::open(&source).unwrap();
        repo.head().unwrap().target().unwrap().to_string()
    }

    /// Give the user's own profile this `spec`.
    fn user_profile(&self, spec: &str) {
        std::fs::write(
            self.config.path().join("profiles/default.yaml"),
            format!("{HEAD} Profile\nmetadata:\n  name: default\nspec:\n{spec}"),
        )
        .unwrap();
    }

    /// Set `driftPolicy: Auto`.
    fn apply_drift(&self) {
        let config = self.config.path().join("cfgd.yaml");
        let text = std::fs::read_to_string(&config).unwrap();
        std::fs::write(
            &config,
            format!("{text}  daemon:\n    enabled: true\n    reconcile:\n      interval: 1h\n      driftPolicy: Auto\n"),
        )
        .unwrap();
    }

    /// Have the daemon take compliance snapshots.
    fn take_snapshots(&self) {
        let config = self.config.path().join("cfgd.yaml");
        let text = std::fs::read_to_string(&config).unwrap();
        std::fs::write(&config, format!("{text}  compliance:\n    enabled: true\n")).unwrap();
    }

    /// One tick of the daemon, in this process, which has to allow local sources.
    fn tick(&self) {
        self.tick_with(std::sync::Arc::new(ModulesOnly));
    }

    fn tick_with(&self, hooks: std::sync::Arc<dyn cfgd_core::daemon::DaemonHooks>) {
        let _home = cfgd_core::with_test_home_guard(self.config.path());
        runtime()
            .block_on(cfgd_core::daemon::run_compliance_and_reconcile_ticks(
                &self.config.path().join("cfgd.yaml"),
                hooks,
                self.state.path(),
                Some(&self.state.path().join("cache")),
            ))
            .expect("the daemon ticks");
    }

    /// The newest compliance snapshot stored, or nothing when there is none.
    fn latest_snapshot(&self) -> String {
        let db = rusqlite::Connection::open(self.state.path().join("state.db")).unwrap();
        let latest = "SELECT snapshot_json FROM compliance_snapshots ORDER BY id DESC LIMIT 1";
        db.query_row(latest, [], |row| row.get(0))
            .unwrap_or_default()
    }

    /// One sync of the daemon, under the same condition as [`Self::tick`].
    fn daemon_sync(&self) {
        let _home = cfgd_core::with_test_home_guard(self.config.path());
        runtime()
            .block_on(cfgd_core::daemon::run_sync_tick(
                &self.config.path().join("cfgd.yaml"),
                cfgd::cli::workstation_daemon_hooks(),
                self.state.path(),
                Some(&self.state.path().join("cache")),
            ))
            .expect("the daemon syncs");
    }

    /// Commit and push what the source's work tree holds, returning the commit.
    fn push(&self) -> String {
        let source = self.at("acme-src");
        commit_all(&source);
        let repo = git2::Repository::open(&source).unwrap();
        let head = repo.head().unwrap();
        let branch = head.name().unwrap();
        let mut remote = repo.find_remote("origin").unwrap();
        remote.push(&[format!("{branch}:{branch}")], None).unwrap();
        head.target().unwrap().to_string()
    }

    fn at(&self, path: &str) -> PathBuf {
        self.workspace.path().join(path)
    }

    fn outside(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.at("outside"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// Commit everything in the work tree at `dir`, a new repository if it is none.
fn commit_all(dir: &Path) {
    let repo = git2::Repository::open(dir)
        .or_else(|_| git2::Repository::init(dir))
        .unwrap();
    let mut index = repo.index().unwrap();
    let every = git2::IndexAddOption::DEFAULT;
    index.add_all(["*"], every, None).unwrap();
    index.update_all(["*"], None).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let who = git2::Signature::now("t", "t@example.com").unwrap();
    let parent = repo.head().ok().map(|head| head.peel_to_commit().unwrap());
    let parents: Vec<&git2::Commit> = parent.iter().collect();
    repo.commit(Some("HEAD"), &who, &who, "change", &tree, &parents)
        .unwrap();
}

const PROFILE_FILE: &str = "  files:\n    managed:\n      - source: files/conf\n        target: '@/allowed/sub/conf'\n        strategy: Copy\n";
const MODULE_FILE: &str =
    "    - source: conf\n      target: '@/allowed/sub/conf'\n      strategy: Copy\n";
const BACKUP: &str = "  backups:\n    - name: b\n      source: '@/outside/mine'\n      destination: '@/allowed/sub'\n";
const TREE_LINK: &str =
    "    - source: tree\n      target: '@/allowed/tree'\n      strategy: Symlink\n";
const LED_OUTSIDE: &str = "a symlink leads to";

fn link_sub_outside(workspace: &Path) {
    std::os::unix::fs::symlink(workspace.join("outside"), workspace.join("allowed/sub")).unwrap();
}

#[test]
fn a_symlinked_directory_does_not_lead_a_delivered_file_outside() {
    for (what, profile, module) in [
        ("a profile file", PROFILE_FILE, "    []\n"),
        ("a module file", "  modules: [m]\n", MODULE_FILE),
        ("a backup", BACKUP, "    []\n"),
    ] {
        let machine = Machine::new(profile, module, link_sub_outside);
        let (code, printed) = machine.run(&["apply", "--yes"]);
        assert_eq!(machine.outside(), ["mine"], "{what}: {printed}");
        assert_eq!(code, Some(4), "{what}: {printed}");
        assert!(printed.contains(LED_OUTSIDE), "{what}: {printed}");
    }
}

#[test]
fn a_link_delivered_in_the_same_run_does_not_lead_a_later_write_outside() {
    let through = format!(
        "{TREE_LINK}{}",
        MODULE_FILE.replace("allowed/sub", "allowed/tree/out")
    );
    let with_module = |rest: &str| {
        format!(
            "  modules: [m]\n{}",
            rest.replace("allowed/sub", "allowed/tree/out")
        )
    };
    for (what, profile, module) in [
        ("a module file", with_module(""), through.as_str()),
        ("a profile file", with_module(PROFILE_FILE), TREE_LINK),
        ("a backup", with_module(BACKUP), TREE_LINK),
    ] {
        let machine = Machine::new(&profile, module, |_| {});
        for run in ["first", "second"] {
            let (code, printed) = machine.run(&["apply", "--yes"]);
            assert_eq!(machine.outside(), ["mine"], "{what}, {run} run: {printed}");
            assert_ne!(code, Some(0), "{what}, {run} run: {printed}");
            assert!(
                printed.contains(LED_OUTSIDE),
                "{what}, {run} run: {printed}"
            );
        }
    }
}

#[test]
fn an_allowed_directory_the_user_reaches_through_a_link_still_works() {
    let machine = Machine::new(
        &format!(
            "  modules: [m]\n{}{BACKUP}",
            PROFILE_FILE.replace("sub/conf", "sub/two")
        ),
        MODULE_FILE,
        |workspace| {
            std::fs::rename(workspace.join("allowed"), workspace.join("real")).unwrap();
            std::os::unix::fs::symlink(workspace.join("real"), workspace.join("allowed")).unwrap();
        },
    );
    let (code, printed) = machine.run(&["apply", "--yes"]);
    assert_eq!(code, Some(0), "{printed}");
    let written = std::fs::read_dir(machine.at("real/sub")).unwrap().count();
    assert_eq!(written, 3, "two files and a snapshot: {printed}");
}

#[test]
fn nothing_is_restored_or_removed_through_a_link_that_replaced_a_directory() {
    for (what, profile, module) in [
        ("a profile file", PROFILE_FILE, "    []\n"),
        ("a module file", "  modules: [m]\n", MODULE_FILE),
    ] {
        let machine = Machine::new(profile, module, |_| {});
        let (code, printed) = machine.run(&["apply", "--yes"]);
        assert_eq!(code, Some(0), "{what}: {printed}");
        std::fs::remove_dir_all(machine.at("allowed/sub")).unwrap();
        link_sub_outside(machine.workspace.path());

        // The bytes the source delivered, so nothing but the link tells this
        // file of the user's from the deployed one.
        std::fs::write(machine.at("outside/conf"), "from acme").unwrap();

        let (code, printed) = machine.run(&["rollback", "1", "--yes"]);
        assert_eq!(machine.outside(), ["conf", "mine"], "{what}: {printed}");
        assert_ne!(code, Some(0), "{what}: {printed}");
        assert!(printed.contains(LED_OUTSIDE), "{what}: {printed}");

        let (_, printed) = machine.run(&["source", "remove", "acme", "--remove-all", "--yes"]);
        assert_eq!(machine.outside(), ["conf", "mine"], "{what}: {printed}");
        assert!(printed.contains(LED_OUTSIDE), "{what}: {printed}");
    }
}

#[test]
fn a_rollback_removes_nothing_through_a_link_that_replaced_a_directory() {
    let machine = Machine::new(
        &format!(
            "  modules: [m]\n{}",
            PROFILE_FILE.replace("sub/conf", "first")
        ),
        MODULE_FILE,
        |_| {},
    );
    for args in [
        &["apply", "--yes", "--skip", "module:m"][..],
        &["apply", "--yes"],
    ] {
        let (code, printed) = machine.run(args);
        assert_eq!(code, Some(0), "{args:?}: {printed}");
        let whole = args.len() == 2;
        assert_eq!(machine.at("allowed/sub/conf").exists(), whole, "{printed}");
    }
    std::fs::remove_dir_all(machine.at("allowed/sub")).unwrap();
    link_sub_outside(machine.workspace.path());
    std::fs::write(machine.at("outside/conf"), "from acme").unwrap();

    let (code, printed) = machine.run(&["rollback", "1", "--yes"]);
    assert_eq!(machine.outside(), ["conf", "mine"], "{printed}");
    assert_ne!(code, Some(0), "{printed}");
    assert!(printed.contains(LED_OUTSIDE), "{printed}");
}

#[test]
fn a_listed_directory_that_a_source_delivered_as_a_link_allows_nothing_behind_it() {
    let at_allowed = TREE_LINK.replace("allowed/tree", "allowed");
    let copy = |to: &str| MODULE_FILE.replace("allowed/sub", to);
    let below = "allowed/tree/out";
    for (what, listed, profile, module) in [
        (
            "below the delivered link",
            "'@/allowed/', '@/allowed/tree/out/'",
            String::new(),
            format!("{TREE_LINK}{}", copy(below)),
        ),
        (
            "through a link of the user's",
            "'@/allowed/', '@/alias/tree/out/'",
            String::new(),
            format!("{TREE_LINK}{}", copy("alias/tree/out")),
        ),
        (
            "at the delivered link",
            "'@/allowed', '@/allowed/out/'",
            String::new(),
            format!("{at_allowed}{}", copy("allowed/out")),
        ),
        (
            "a backup",
            "'@/allowed/', '@/allowed/tree/out/'",
            BACKUP.replace("allowed/sub", below),
            TREE_LINK.to_string(),
        ),
        (
            "a profile file",
            "'@/allowed/', '@/allowed/tree/out/'",
            PROFILE_FILE.replace("allowed/sub", below),
            TREE_LINK.to_string(),
        ),
    ] {
        let machine = Machine::listing(
            listed,
            "",
            &format!("  modules: [m]\n{profile}"),
            &module,
            |workspace| {
                std::os::unix::fs::symlink(workspace.join("allowed"), workspace.join("alias"))
                    .unwrap();
            },
        );
        for args in [APPLIES[0], APPLIES[0], &["plan"]] {
            let (code, printed) = machine.run(args);
            assert_eq!(machine.outside(), ["mine"], "{what}, {args:?}: {printed}");
            assert_ne!(code, Some(0), "{what}, {args:?}: {printed}");
            assert!(printed.contains(LED_OUTSIDE), "{what}, {args:?}: {printed}");
        }
    }
}

#[test]
fn a_link_delivered_at_a_listed_directory_leads_no_later_version_outside() {
    let link = TREE_LINK.replace("allowed/tree", "allowed");
    let copy = MODULE_FILE.replace("allowed/sub", "allowed");
    for listed in ["'@/allowed', '@/allowed/'", "'@/allowed', '@/allowed/*'"] {
        for forgotten in [false, true] {
            let machine = Machine::listing(listed, "", "  modules: [m]\n", &link, |_| {});
            let (code, printed) = machine.run(APPLIES[0]);
            assert_eq!(code, Some(0), "{listed}: {printed}");
            if forgotten {
                forget_limits(&machine);
            }
            machine.publish(&copy, |body| {
                std::fs::remove_dir_all(body.join("tree")).unwrap();
                std::os::unix::fs::symlink(machine.at("outside"), body.join("tree")).unwrap();
            });
            for args in [&["plan"][..], APPLIES[0], APPLIES[1]] {
                let (code, printed) = machine.run(args);
                let what = format!("{listed}, {args:?}, {forgotten}");
                assert_eq!(machine.outside(), ["mine"], "{what}: {printed}");
                assert_eq!(code, Some(4), "{what}: {printed}");
                assert!(printed.contains(LED_OUTSIDE), "{what}: {printed}");
            }
        }
    }
}

const FETCHES: [&[&str]; 3] = [&["source", "update"], &["sync"], &["daemon"]];

/// The first commit delivers a link at the listed directory itself, and the
/// second writes below it. The place that write reaches is known only from the
/// record of what sources delivered.
#[test]
#[serial_test::serial]
fn no_fetch_takes_a_commit_that_a_delivered_link_leads_outside() {
    let _allow =
        cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let link = TREE_LINK.replace("allowed/tree", "allowed");
    let copy = |to: &str| MODULE_FILE.replace("allowed/sub", to);
    for listed in ["'@/allowed', '@/allowed/'", "'@/allowed', '@/allowed/*'"] {
        for moves_the_link in [true, false] {
            for fetch in FETCHES {
                let machine = Machine::listing(listed, "", "  modules: [m]\n", &link, |_| {});
                let (code, printed) = machine.run(APPLIES[0]);
                assert_eq!(code, Some(0), "{listed}: {printed}");
                let accepted = machine.accepted();
                let offered = if moves_the_link {
                    machine.offer(&copy("allowed"), |body| {
                        std::fs::remove_dir_all(body.join("tree")).unwrap();
                        std::os::unix::fs::symlink(machine.at("outside"), body.join("tree"))
                            .unwrap();
                    })
                } else {
                    machine.offer(&copy("allowed/out"), |_| {})
                };
                machine.approve(&offered);

                let what = format!("{listed}, {fetch:?}, moves the link: {moves_the_link}");
                if fetch == ["daemon"] {
                    machine.daemon_sync();
                } else {
                    let (code, printed) = machine.run(fetch);
                    assert_ne!(code, Some(0), "{what}: {printed}");
                    assert!(printed.contains("allowedTargetPaths"), "{what}: {printed}");
                }
                assert_eq!(machine.accepted(), accepted, "{what}");
                assert_eq!(machine.outside(), ["mine"], "{what}");

                // The same fetches take the commit that writes inside the list.
                let offered = machine.offer(&link, |body| {
                    std::fs::remove_file(body.join("tree")).ok();
                    std::fs::create_dir_all(body.join("tree")).unwrap();
                    std::fs::write(body.join("tree/kept"), "newer").unwrap();
                });
                machine.approve(&offered);
                if fetch == ["daemon"] {
                    machine.daemon_sync();
                } else {
                    let (code, printed) = machine.run(fetch);
                    assert_eq!(code, Some(0), "{what}: {printed}");
                }
                assert_eq!(machine.accepted(), offered, "{what}");
                let (code, printed) = machine.run(APPLIES[0]);
                assert_eq!(code, Some(0), "{what}: {printed}");
            }
        }
    }
}

/// The first commit of a source is left in the cache when a fetch refuses it.
/// `sources.lock` names it once a run carries out what it delivers.
#[test]
#[serial_test::serial]
fn a_refused_first_commit_is_recorded_by_no_command_that_refuses_it() {
    let _allow =
        cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let barred = format!("{MODULE_FILE}  scripts:\n    postApply:\n      - run: 'true'\n");
    let recorded = |machine: &Machine| {
        let lock = cfgd_core::load_sources_lockfile(machine.config.path()).unwrap();
        lock.sources.into_iter().next().map(|e| e.resolved_commit)
    };
    for fetch in FETCHES {
        let machine = Machine::new("  modules: [m]\n", &barred, |_| {});
        for refused in [FETCHES[0], FETCHES[1], APPLIES[0], APPLIES[1]] {
            let (code, printed) = machine.run(refused);
            assert_ne!(code, Some(0), "{refused:?}: {printed}");
            assert_eq!(recorded(&machine), None, "{refused:?}");
        }

        let offered = machine.offer(MODULE_FILE, |_| {});
        if fetch == ["daemon"] {
            machine.daemon_sync();
        } else {
            let (code, printed) = machine.run(fetch);
            assert_eq!(code, Some(0), "{fetch:?}: {printed}");
        }
        assert_eq!(machine.accepted(), offered, "{fetch:?}");
        let (code, printed) = machine.run(APPLIES[0]);
        assert_eq!(code, Some(0), "{fetch:?}: {printed}");
        assert_eq!(recorded(&machine), Some(offered), "{fetch:?}");
    }

    // A run of one module writes no profile file, so it carries the module out
    // whatever the profile's files hold.
    let module = MODULE_FILE.replace("sub/conf", "conf");
    let machine = Machine::new(PROFILE_FILE, &module, |_| {});
    let content = "token=${secret:op://vault/item/field}";
    std::fs::write(machine.config.path().join("files/conf"), content).unwrap();
    // The machine synced while that file was clean.
    std::fs::remove_file(machine.config.path().join("sources.lock")).unwrap();
    let (code, printed) = machine.run(APPLIES[0]);
    assert_eq!(code, Some(4), "{printed}");
    assert_eq!(recorded(&machine), None);
    let (code, printed) = machine.run(APPLIES[1]);
    assert_eq!(code, Some(0), "{printed}");
    assert_eq!(recorded(&machine), Some(machine.accepted()));
}

/// An apply that the reader stops at a prompt leaves the machine's records as
/// they were: the source's commit is not approved, the host is not bound and a
/// decision about a removed source stays.
#[test]
#[serial_test::serial]
fn an_apply_stopped_at_a_prompt_records_nothing() {
    use cfgd_core::output::PromptAnswer::{Confirm, Interrupt, Select};
    use cfgd_core::state::{HostBindingLookup, STATE_DB_FILENAME, StateStore};
    let _allow =
        cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let _host = cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_HOSTNAME_ENV, "laptop");
    let overwrite = || Select("Overwrite (replace it, keeping no copy)".to_string());
    let abort = || Select("Abort (stop the apply without touching the file)".to_string());
    for (what, in_the_way, answers) in [
        ("answered no", false, vec![Confirm(false)]),
        ("Ctrl-C at the plan", false, vec![Interrupt]),
        ("a file in the way, Ctrl-C", true, vec![Interrupt]),
        ("a file in the way, abort", true, vec![abort()]),
        (
            "a file in the way, then no",
            true,
            vec![overwrite(), Confirm(false)],
        ),
        (
            "a file in the way, then Ctrl-C",
            true,
            vec![overwrite(), Interrupt],
        ),
    ] {
        let machine = Machine::new(PROFILE_FILE, "    []\n", |workspace| {
            if in_the_way {
                std::fs::create_dir(workspace.join("allowed/sub")).unwrap();
                std::fs::write(workspace.join("allowed/sub/conf"), "mine").unwrap();
            }
        });
        let _home = cfgd_core::with_test_home_guard(machine.at("home").as_path());
        let config = machine.config.path().join("cfgd.yaml");
        let text = std::fs::read_to_string(&config).unwrap();
        std::fs::write(
            &config,
            format!("{text}  hostProfiles:\n    laptop: default\n"),
        )
        .unwrap();
        let lock = machine.config.path().join("sources.lock");
        std::fs::remove_file(&lock).unwrap();
        let db = machine.state.path().join(STATE_DB_FILENAME);
        StateStore::open(&db)
            .unwrap()
            .upsert_pending_decision("gone", "env.A", "recommended", "install", "A", None)
            .unwrap();
        // What each of the three records holds.
        let recorded = || {
            let bound = cfgd_core::state::read_host_binding(&db, &config);
            let store = StateStore::open(&db).unwrap();
            (
                lock.exists(),
                matches!(bound, HostBindingLookup::Bound(_)),
                store.pending_decisions_for_source("gone").unwrap().len(),
            )
        };
        let target = machine.at("allowed/sub/conf");
        let before = std::fs::read(&target).ok();

        let (applied, printed) = machine.apply_answering(answers);
        assert_eq!(recorded(), (false, false, 1), "{what}: {printed}");
        assert_eq!(std::fs::read(&target).ok(), before, "{what}");
        if let Err(error) = applied {
            assert!(!error.contains("--yes"), "somebody was asked: {error}");
        }

        let go = if in_the_way {
            vec![overwrite(), Confirm(true)]
        } else {
            vec![Confirm(true)]
        };
        let (applied, printed) = machine.apply_answering(go);
        assert_eq!(applied, Ok(()), "{what}: {printed}");
        assert_eq!(recorded(), (true, true, 0), "{what}: {printed}");
        let written = std::fs::read_to_string(&target).unwrap();
        assert_eq!(written, "from acme", "{what}: {printed}");

        // With nothing left to do there is nothing to ask, and the run records.
        std::fs::remove_file(&lock).unwrap();
        let (applied, printed) = machine.apply_answering(vec![]);
        assert_eq!(applied, Ok(()), "{what}: {printed}");
        assert!(lock.exists(), "{what}: {printed}");
    }
}

/// `--module` leaves the profile out of the run, what a source's profile breaks
/// included, while the module answers to its source's constraints.
#[test]
fn a_run_of_one_module_is_not_refused_for_a_source_profile_it_leaves_out() {
    let outside = PROFILE_FILE.replace("allowed/sub/conf", "outside/conf");
    let machine = Machine::new(&outside, MODULE_FILE, |_| {});
    for whole in [
        &["plan"][..],
        &["apply", "--yes"],
        &["apply", "--module", "m", "--with-profile", "--yes"],
    ] {
        let (code, printed) = machine.run(whole);
        assert_eq!(code, Some(4), "{whole:?}: {printed}");
    }
    for isolated in [
        &["plan", "--module", "m"][..],
        &["apply", "--module", "m", "--yes"],
    ] {
        let (code, printed) = machine.run(isolated);
        assert_eq!(code, Some(0), "{isolated:?}: {printed}");
        assert!(!printed.contains("violates"), "{isolated:?}: {printed}");
    }
    assert!(machine.at("allowed/sub/conf").exists());
    assert_eq!(machine.outside(), ["mine"]);

    let barred = MODULE_FILE.replace("allowed/sub/conf", "outside/conf");
    machine.publish(&barred, |_| {});
    for isolated in [
        &["plan", "--module", "m"][..],
        &["apply", "--module", "m", "--yes"],
    ] {
        let (code, printed) = machine.run(isolated);
        assert_eq!(code, Some(4), "{isolated:?}: {printed}");
    }
    assert_eq!(machine.outside(), ["mine"]);
}

/// Neither source breaks a constraint by itself, so `sync` finds what every apply
/// stops at only in the configuration they compose to.
#[test]
#[serial_test::serial]
fn sync_fails_while_one_source_asks_for_a_module_another_may_not_deliver() {
    let _allow =
        cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let barred = format!("{MODULE_FILE}  scripts:\n    postApply:\n      - run: 'true'\n");
    let machine = Machine::new("  env: []\n", &barred, |_| {});
    machine.subscribe_other("  modules: [m]\n", "    []\n", true);
    for run in ["first", "second"] {
        let (code, printed) = machine.run(&["sync"]);
        assert_eq!(code, Some(1), "{run}: {printed}");
        assert!(printed.contains("carries a postApply script"), "{printed}");
        assert!(printed.contains("Not synced"), "{run}: {printed}");
    }

    // `other` is listed first and is accepted only beside the new commit of `acme`.
    machine.offer(MODULE_FILE, |_| {});
    let (code, printed) = machine.run(&["sync"]);
    assert_eq!(code, Some(0), "{printed}");
}

/// What one source publishes in the test below.
enum Offer {
    /// The `files` of `m`, which `acme` delivers.
    Acme(String),
    /// The profile `spec` of `other` and the `files` of its module `l`.
    Other(String, String),
}

/// A commit of one source that a plan refuses only because of what another source
/// delivers is taken by no fetch, and the refusal names the source at fault.
#[test]
#[serial_test::serial]
fn a_fetch_and_a_plan_give_one_verdict_on_two_sources() {
    use Offer::{Acme, Other};
    let _allow =
        cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let none = "    []\n";
    let (with_m, with_l) = ("  modules: [m]\n", "  modules: [l]\n");
    let nothing = "  env: []\n";
    let through = MODULE_FILE.replace("allowed/sub", "allowed/tree/out");
    let barred = format!("{none}  scripts:\n    postApply:\n      - run: 'true'\n");
    // (case, profile and module of `acme`, profile and module of `other`, the
    // offer, the source at fault)
    type Case<'a> = (&'a str, [&'a str; 2], [&'a str; 2], Offer, Option<&'a str>);
    #[rustfmt::skip]
    let cases: Vec<Case<'_>> = vec![
        ("a script in a module the other source asks for", [nothing, none], [with_m, none], Acme(barred.clone()), Some("acme")),
        ("a file in a module the other source asks for", [nothing, none], [with_m, none], Acme(MODULE_FILE.into()), None),
        ("a write through the other source's link", [with_m, none], [with_l, TREE_LINK], Acme(through.clone()), Some("acme")),
        ("a write beside the other source's link", [with_m, none], [with_l, TREE_LINK], Acme(MODULE_FILE.into()), None),
        ("a link the other source writes through", [with_m, none], [with_l, &through], Acme(TREE_LINK.into()), Some("other")),
        ("a link the other source writes beside", [with_m, none], [with_l, MODULE_FILE], Acme(TREE_LINK.into()), None),
        ("a demand for a module with a script", [nothing, &barred], [nothing, none], Other(with_m.into(), none.into()), Some("acme")),
        ("a demand for a module of its own", [nothing, &barred], [nothing, none], Other(with_l.into(), MODULE_FILE.into()), None),
    ];
    let mut wrong = Vec::new();
    for (case, acme, other, offer, at_fault) in cases {
        for listed_first in [true, false] {
            let what = format!("{case}, other listed first: {listed_first}");
            let machine = Machine::new(acme[0], acme[1], |_| {});
            machine.subscribe_other(other[0], other[1], listed_first);
            let (code, printed) = machine.run(&["sync"]);
            assert_eq!(code, Some(0), "{what}: {printed}");
            let (source, offered) = match &offer {
                Acme(module) => ("acme", machine.offer(module, |_| {})),
                Other(profile, module) => ("other", machine.offer_other(profile, module)),
            };
            let accepted = machine.accepted_of(source);
            assert_ne!(accepted, offered, "{what}");
            let mut check = |reader: &str, holds: bool, printed: &str| {
                if !holds {
                    wrong.push(format!("{what}, {reader}: {printed}"));
                }
            };
            for fetch in FETCHES {
                machine.approve_of(source, &offered);
                let (code, printed) = machine.fetch(fetch);
                let taken = machine.accepted_of(source) == offered;
                let kept = machine.accepted_of(source) == accepted;
                let mut holds = if at_fault.is_some() { kept } else { taken };
                if let Some(code) = code {
                    holds &= (code == 0) == at_fault.is_none();
                    let named = |name| printed.contains(&format!("source '{name}'"));
                    holds &= at_fault.is_none_or(named);
                }
                check(&fetch.join(" "), holds, &printed);
                if kept {
                    // `plan` would fetch the offered commit again; `diff` reads
                    // the checkout as the fetch left it.
                    let (code, printed) = machine.run(&["diff"]);
                    let clean = code == Some(0) && !printed.contains("violates");
                    check("diff on the kept commit", clean, &printed);
                }
                machine.put_at(source, &accepted);
            }
            machine.approve_of(source, &offered);
            machine.put_at(source, &offered);
            for args in [&["plan"][..], APPLIES[0]] {
                let (code, printed) = machine.run(args);
                let refused = code != Some(0);
                check(&args.join(" "), refused == at_fault.is_some(), &printed);
            }
            assert_eq!(machine.outside(), ["mine"], "{what}");
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n---\n"));
}

/// Two sources that each deliver something barred are each repaired by a commit
/// of their own, whichever of them publishes first.
#[test]
#[serial_test::serial]
fn a_standing_fault_of_one_source_keeps_no_commit_of_another_out() {
    let _allow =
        cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let barred = |files: &str| format!("{files}  scripts:\n    postApply:\n      - run: 'true'\n");
    let of_other = MODULE_FILE.replace("allowed/sub", "allowed/other");
    let machine = Machine::new("  modules: [m]\n", &barred(MODULE_FILE), |_| {});
    machine.subscribe_other("  modules: [l]\n", &barred(&of_other), false);
    let (code, printed) = machine.run(&["sync"]);
    assert_eq!(code, Some(1), "{printed}");
    let repaired = machine.offer(MODULE_FILE, |_| {});
    let (code, printed) = machine.run(&["sync"]);
    assert_eq!(code, Some(1), "{printed}");
    assert_eq!(machine.accepted(), repaired, "{printed}");
    machine.offer_other("  modules: [l]\n", &of_other);
    let (code, printed) = machine.run(&["sync"]);
    assert_eq!(code, Some(0), "{printed}");
}

/// A link a source delivered earlier decides where its next commit writes, on the
/// screens that describe a source or a module as in a plan.
#[test]
#[serial_test::serial]
fn a_show_reads_the_links_that_sources_have_delivered() {
    let _allow =
        cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let link = TREE_LINK.replace("allowed/tree", "allowed");
    let machine = Machine::listing(
        "'@/allowed', '@/allowed/'",
        "",
        "  modules: [m]\n",
        &link,
        |_| {},
    );
    let (code, printed) = machine.run(APPLIES[0]);
    assert_eq!(code, Some(0), "{printed}");
    // Writing below a listed directory that the user made a link is allowed.
    machine.publish(&MODULE_FILE.replace("allowed/sub", "allowed"), |body| {
        std::fs::remove_dir_all(body.join("tree")).unwrap();
        std::os::unix::fs::symlink(machine.at("outside"), body.join("tree")).unwrap();
    });

    let json = |args: &[&str]| -> serde_json::Value {
        let (_, printed) = machine.run(&[args, &["-o", "json"]].concat());
        let first = serde_json::Deserializer::from_str(&printed)
            .into_iter()
            .next();
        first.and_then(Result::ok).unwrap_or_default()
    };
    let planned = json(&["plan"]);
    let sentence = planned["message"].as_str().unwrap().to_string();
    assert!(sentence.contains("allowedTargetPaths"), "{sentence}");
    let shown = json(&["source", "show", "acme"]);
    assert_eq!(shown["constraintViolations"][0]["detail"], *sentence);
    let shown = json(&["module", "show", "m"]);
    assert_eq!(shown["violation"], *sentence);
    let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    for reader in [["source", "show", "acme"], ["module", "show", "m"]] {
        let (code, printed) = machine.run(&reader);
        assert_eq!(code, Some(0), "{printed}");
        assert!(words(&printed).contains(&words(&sentence)), "{printed}");
    }
    let state = machine.state.path().join("state.db");
    std::fs::remove_file(&state).unwrap();
    for reader in [["source", "show", "acme"], ["module", "show", "m"]] {
        let (code, printed) = machine.run(&reader);
        assert_eq!(code, Some(0), "{printed}");
        assert!(!state.exists(), "{reader:?} creates a state store");
    }
}

/// A commit that a fetch refuses is one that every plan and apply refuse, and a
/// commit it takes is one they carry out, for each constraint a source can set.
#[test]
#[serial_test::serial]
fn a_fetch_and_a_plan_give_one_verdict_on_every_constraint() {
    let _allow =
        cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let none = "    []\n";
    let with_m = |rest: &str| format!("  modules: [m]\n{rest}");
    let through = |to: &str| MODULE_FILE.replace("allowed/sub", to);
    let module_with = |rest: &str| format!("{none}{rest}");
    let patch = format!("    - {{target: '@/allowed/sub/ini', {PATCH}}}\n");
    let script = "  scripts:\n    postApply:\n      - run: 'true'\n";
    let referring = PROFILE_FILE.replace("files/conf", "files/referring");
    let rendered = format!(
        "{}  env:\n    - {{name: REF, value: '${{secret:op://vault/item/field}}'}}\n",
        PROFILE_FILE.replace("files/conf", "files/rendered.tera")
    );
    let setting = "  system:\n    sysctl:\n      net.ipv4.ip_forward: '1'\n";
    let installer = "  packages:\n    - {name: tool-of-acme, prefer: [script], script: 'true'}\n";
    let linked = format!("{TREE_LINK}{}", through("allowed/tree/out"));
    let encrypted = "      encryption: {requiredTargets: ['@/allowed/sub/*']}\n";
    // (case, further constraint, applied module, offered profile, offered module,
    // whether the user has a link that leads outside, whether it is refused)
    #[rustfmt::skip]
    let cases: Vec<(&str, &str, &str, String, String, bool, bool)> = vec![
        ("a module file inside", "", none, with_m(""), MODULE_FILE.into(), false, false),
        ("a module file outside", "", none, with_m(""), through("outside"), false, true),
        ("a module file through the user's link", "", none, with_m(""), MODULE_FILE.into(), true, true),
        ("a module file through a delivered link", "", TREE_LINK, with_m(""), through("allowed/tree/out"), false, true),
        ("a module file through a link beside it", "", none, with_m(""), linked, false, true),
        ("a module patch inside", "", none, with_m(""), patch.clone(), false, false),
        ("a module patch outside", "", none, with_m(""), patch.replace("allowed/sub", "outside"), false, true),
        ("a module patch through the user's link", "", none, with_m(""), patch, true, true),
        ("a module script", "", none, with_m(""), module_with(script), false, true),
        ("a module installer", "", none, with_m(""), module_with(installer), false, true),
        ("a module setting", "", none, with_m(""), module_with(setting), false, true),
        ("a module file left unencrypted", encrypted, none, with_m(""), MODULE_FILE.into(), false, true),
        ("a profile file inside", "", none, with_m(PROFILE_FILE), none.into(), false, false),
        ("a profile file outside", "", none, with_m(&PROFILE_FILE.replace("allowed/sub", "outside")), none.into(), false, true),
        ("a profile file through the user's link", "", none, with_m(PROFILE_FILE), none.into(), true, true),
        ("a profile file through a link beside it", "", none, with_m(&PROFILE_FILE.replace("allowed/sub", "allowed/tree/out")), TREE_LINK.into(), false, true),
        ("a profile script", "", none, with_m(script), none.into(), false, true),
        ("a profile secret", "", none, with_m(SECRET), none.into(), false, true),
        ("a profile file with a secret reference", "", none, with_m(&referring), none.into(), false, true),
        ("a profile template that renders one", "", none, with_m(&rendered), none.into(), false, true),
        ("a profile setting", "", none, with_m(setting), none.into(), false, true),
        ("a profile file left unencrypted", encrypted, none, with_m(PROFILE_FILE), none.into(), false, true),
        ("a backup inside", "", none, with_m(BACKUP), none.into(), false, false),
        ("a backup through the user's link", "", none, with_m(BACKUP), none.into(), true, true),
    ];
    let mut wrong = Vec::new();
    for (case, constraint, applied, profile, module, user_link, refused) in cases {
        let machine = Machine::constrained(constraint, "  modules: [m]\n", applied, |_| {});
        let files = machine.config.path().join("files");
        let reference = "token=${secret:op://vault/item/field}";
        std::fs::write(files.join("referring"), reference).unwrap();
        std::fs::write(files.join("rendered.tera"), "token={{ REF }}").unwrap();
        let (code, printed) = machine.run(APPLIES[0]);
        assert_eq!(code, Some(0), "{case}: {printed}");
        if user_link {
            link_sub_outside(machine.workspace.path());
        }
        let accepted = machine.accepted();
        let at = cfgd_core::to_posix_string(machine.workspace.path());
        std::fs::write(
            machine.at("acme-src/profiles/default.yaml"),
            format!("{HEAD} Profile\nmetadata:\n  name: default\nspec:\n{profile}")
                .replace('@', &at),
        )
        .unwrap();
        let offered = machine.offer(&module, |_| {});
        machine.approve(&offered);

        let mut verdicts = Vec::new();
        for fetch in FETCHES {
            let printed = if fetch == ["daemon"] {
                machine.daemon_sync();
                String::new()
            } else {
                machine.run(fetch).1
            };
            let taken = machine.accepted() == offered;
            assert!(taken || machine.accepted() == accepted, "{case}, {fetch:?}");
            verdicts.push((fetch.join(" "), !taken, printed));
            // Back to the commit accepted before, for the next fetch to judge.
            machine.approve(&offered);
            let checkout = machine.state.path().join("cache/sources/acme");
            let repo = git2::Repository::open(checkout).unwrap();
            let before = repo.revparse_single(&accepted).unwrap();
            repo.reset(&before, git2::ResetType::Hard, None).unwrap();
        }
        machine.hold();
        for args in [&["plan"][..], APPLIES[0]] {
            let (code, printed) = machine.run(args);
            verdicts.push((args.join(" "), code != Some(0), printed));
        }
        assert_eq!(machine.outside(), ["mine"], "{case}");
        for (reader, verdict, printed) in verdicts {
            if verdict != refused {
                wrong.push(format!("{case}, {reader}: {printed}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n---\n"));
}

/// Every kind of thing a source can deliver against its constraints is named by
/// every command that reads the sources, in the sentence a plan stops on.
#[test]
#[serial_test::serial]
fn every_reader_names_what_a_source_delivers_against_its_constraints() {
    let _allow =
        cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let none = "    []\n";
    let with_m = |rest: &str| format!("  modules: [m]\n{rest}");
    let module_with = |rest: &str| format!("{none}{rest}");
    let encryption = |rest: &str| {
        format!("      encryption: {{requiredTargets: ['@/allowed/sub/*'], {rest}}}\n")
    };
    let encrypted = |rest: &str| {
        format!(
            "    - {{source: conf, target: '@/allowed/sub/conf', strategy: Copy, encryption: {{{rest}}}}}\n"
        )
    };
    let script = "  scripts:\n    postApply:\n      - run: 'true'\n";
    let setting = "  system:\n    sysctl:\n      net.ipv4.ip_forward: '1'\n";
    let installer = "  packages:\n    - {name: tool-of-acme, prefer: [script], script: 'true'}\n";
    let filter = "    - {target: '@/allowed/sub/ini', strategy: Patch, patch: {script: 'cat'}}\n";
    let patch = format!("    - {{target: '@/outside/ini', {PATCH}}}\n");
    let custom = "  packages:\n    custom:\n      - {name: acmepkg, check: 'true', listInstalled: 'true', install: 'true', uninstall: 'true', packages: [x]}\n";
    let referring = PROFILE_FILE.replace("files/conf", "files/referring");
    // Resolving a barred module fails, so a command that resolves it exits 4.
    let barred = true;
    // (case, further constraint, profile, module, whether the user has a link that
    // leads outside, whether the module itself is barred, kind)
    #[rustfmt::skip]
    let cases: Vec<(&str, String, String, String, bool, bool, &str)> = vec![
        ("a module script", "".into(), with_m(""), module_with(script), false, barred, "scripts-not-allowed"),
        ("a module installer", "".into(), with_m(""), module_with(installer), false, barred, "scripts-not-allowed"),
        ("a module patch script", "".into(), with_m(""), filter.into(), false, barred, "scripts-not-allowed"),
        ("a module file outside", "".into(), with_m(""), MODULE_FILE.replace("allowed/sub", "outside"), false, barred, "path-not-allowed"),
        ("a module patch outside", "".into(), with_m(""), patch.clone(), false, barred, "path-not-allowed"),
        ("a module setting", "".into(), with_m(""), module_with(setting), false, barred, "system-change-not-allowed"),
        ("a module file left unencrypted", encryption(""), with_m(""), MODULE_FILE.into(), false, barred, "encryption-required"),
        ("a module file of another backend", encryption("backend: sops"), with_m(""), encrypted("backend: age"), false, barred, "encryption-backend-mismatch"),
        ("a module file of another mode", encryption("mode: Always"), with_m(""), encrypted("backend: sops, mode: InRepo"), false, barred, "encryption-mode-mismatch"),
        ("a module file through the user's link", "".into(), with_m(""), MODULE_FILE.into(), true, barred, "path-not-allowed"),
        ("a module patch through the user's link", "".into(), with_m(""), patch.replace("outside", "allowed/sub"), true, barred, "path-not-allowed"),
        ("a profile script", "".into(), with_m(script), none.into(), false, false, "scripts-not-allowed"),
        ("a profile custom manager", "".into(), with_m(custom), none.into(), false, false, "scripts-not-allowed"),
        ("a profile file through the user's link", "".into(), with_m(PROFILE_FILE), none.into(), true, false, "path-not-allowed"),
        ("a profile secret", "".into(), with_m(SECRET), none.into(), false, false, "secrets-not-allowed"),
        ("a profile file with a secret reference", "".into(), with_m(&referring), none.into(), false, false, "secrets-not-allowed"),
    ];
    let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut wrong = Vec::new();
    for (case, constraint, profile, module, user_link, barred, kind) in cases {
        let machine = Machine::constrained(&constraint, &profile, &module, |workspace| {
            if user_link {
                link_sub_outside(workspace);
            }
        });
        let reference = "token=${secret:op://vault/item/field}";
        std::fs::write(machine.config.path().join("files/referring"), reference).unwrap();
        let mut check = |reader: &str, holds: bool, printed: &str| {
            if !holds {
                wrong.push(format!("{case}, {reader}: {printed}"));
            }
        };
        let json = |args: &[&str]| -> (Option<i32>, serde_json::Value, String) {
            let (code, printed) = machine.run(&[args, &["-o", "json"]].concat());
            let first = serde_json::Deserializer::from_str(&printed)
                .into_iter()
                .next();
            (
                code,
                first.and_then(Result::ok).unwrap_or_default(),
                printed,
            )
        };

        let (code, planned, printed) = json(&["plan"]);
        let sentence = planned["message"].as_str().unwrap_or_default().to_string();
        check("plan", code == Some(4) && !sentence.is_empty(), &printed);
        let listed = |violations: &serde_json::Value| {
            violations.as_array().is_some_and(|all| {
                all.iter().any(|one| {
                    one["kind"] == kind && one["source"] == "acme" && one["detail"] == *sentence
                })
            })
        };

        let (code, doctor, printed) = json(&["doctor"]);
        let composed = &doctor["sourceComposition"]["constraintViolations"];
        check("doctor", code == Some(1) && listed(composed), &printed);
        let (code, shown, printed) = json(&["source", "show", "acme"]);
        let holds = code == Some(0) && listed(&shown["constraintViolations"]);
        check("source show", holds, &printed);
        let (code, backups, printed) = json(&["backup", "list"]);
        let holds = code == Some(0) && listed(&backups[0]["constraintViolations"]);
        check("backup list", holds, &printed);
        if barred {
            let (code, shown, printed) = json(&["module", "show", "m"]);
            let holds = code == Some(0) && shown["violation"] == *sentence;
            check("module show", holds, &printed);
        }
        for reader in [
            &["status"][..],
            &["verify"],
            &["diff"],
            &["compliance"],
            &["source", "show", "acme"],
        ] {
            let (code, printed) = machine.run(reader);
            let aborts = barred && reader[0] != "source";
            let holds = (code == Some(4)) == aborts && words(&printed).contains(&words(&sentence));
            check(&reader.join(" "), holds, &printed);
        }

        cfgd_core::test_helpers::reset_tracing_journal();
        machine.take_snapshots();
        machine.tick_with(cfgd::cli::workstation_daemon_hooks());
        let journal = cfgd_core::test_helpers::tracing_journal();
        let skipped = journal.lines().any(|line| {
            line.contains("a source violates a security constraint") && line.contains(&sentence)
        });
        check("the reconcile tick", skipped, &journal);
        let snapshot = machine.latest_snapshot();
        let escaped = serde_json::to_string(&sentence).unwrap();
        let holds = snapshot.contains(escaped.trim_matches('"'));
        check("the compliance tick", holds, &snapshot);
        for refuser in [APPLIES[0], &["backup", "run"], &["backup", "gc", "--yes"]] {
            let (code, printed) = machine.run(refuser);
            let holds = code == Some(4) && words(&printed).contains(&words(&sentence));
            check(&refuser.join(" "), holds, &printed);
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n---\n"));
}

/// The daemon's snapshot leaves out a module its source may not deliver and
/// every module that depends on it, and still checks the rest of the machine.
#[test]
#[serial_test::serial]
fn a_snapshot_checks_the_machine_beside_a_module_its_source_may_not_deliver() {
    let _allow =
        cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let barred = format!("{MODULE_FILE}  scripts:\n    postApply:\n      - run: 'true'\n");
    let machine = Machine::new("  modules: [m]\n", &barred, |_| {});
    let at = cfgd_core::to_posix_string(machine.workspace.path());
    for (name, depends) in [("mine", ""), ("needs-m", "  depends: [m]\n")] {
        let body = machine.config.path().join("modules").join(name);
        std::fs::create_dir_all(&body).unwrap();
        std::fs::write(body.join("conf"), "mine").unwrap();
        std::fs::write(
            body.join("module.yaml"),
            format!("{HEAD} Module\nmetadata:\n  name: {name}\nspec:\n{depends}  files:\n    - {{source: conf, target: '{at}/of-{name}'}}\n"),
        )
        .unwrap();
    }
    machine.user_profile("  modules: [mine, needs-m]\n");

    machine.take_snapshots();
    machine.tick_with(cfgd::cli::workstation_daemon_hooks());
    let snapshot = machine.latest_snapshot();
    assert!(snapshot.contains("module 'm'"), "{snapshot}");
    assert!(snapshot.contains(&format!("{at}/of-mine")), "{snapshot}");
    assert!(!snapshot.contains("of-needs-m"), "{snapshot}");
    assert!(!snapshot.contains("allowed/sub/conf"), "{snapshot}");

    // A module that does not load at all still leaves the machine unrecorded.
    machine.user_profile("  modules: [absent]\n");
    machine.tick_with(cfgd::cli::workstation_daemon_hooks());
    assert_eq!(machine.latest_snapshot(), snapshot);
}

/// A source's template reads the source's own variables and nothing of the
/// user's, whichever command or daemon task renders it.
#[test]
#[serial_test::serial]
fn a_source_template_renders_the_same_from_every_command_and_the_daemon() {
    let _session = cfgd_core::test_helpers::SessionManagerShims::install();
    let _allow =
        cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let profile = "  env:\n    - {name: TEAM, value: of-acme}\n  files:\n    managed:\n      - {source: files/team.tera, target: '@/allowed/team', strategy: Copy}\n";
    let machine = Machine::new(profile, "    []\n", |_| {});
    machine.user_profile(
        "  env:\n    - {name: TEAM, value: of-the-user}\n    - {name: PERSONAL, value: hands-off}\n",
    );
    let template = machine.config.path().join("files/team.tera");
    std::fs::write(&template, "team={{ TEAM }}").unwrap();
    machine.apply_drift();
    machine.take_snapshots();
    let team = machine.at("allowed/team");

    let (code, printed) = machine.run(APPLIES[0]);
    assert_eq!(code, Some(0), "{printed}");
    assert_eq!(std::fs::read(&team).unwrap(), b"team=of-acme");
    let (_, printed) = machine.run(&["verify"]);
    let checked = printed.lines().find(|line| line.contains("allowed/team"));
    assert!(
        checked.is_some_and(|line| line.contains('✓') && !line.contains("have:")),
        "{printed}"
    );
    for (reader, found) in [
        (&["diff", "-o", "json"][..], "files"),
        (&["status", "--scan", "-o", "json"], "drift"),
    ] {
        let (_, printed) = machine.run(reader);
        let payload: serde_json::Value = serde_json::from_str(&printed).expect(&printed);
        let found = payload[found].as_array().expect("a list of findings");
        assert!(
            !found
                .iter()
                .any(|one| one.to_string().contains("allowed/team")),
            "{reader:?}: {printed}"
        );
    }
    let (code, printed) = machine.run(&["compliance", "-o", "json"]);
    assert_eq!(code, Some(0), "{printed}");
    assert!(printed.contains("\"violation\": 0"), "{printed}");
    machine.tick_with(cfgd::cli::workstation_daemon_hooks());
    assert_eq!(std::fs::read(&team).unwrap(), b"team=of-acme");
    let snapshot: serde_json::Value = serde_json::from_str(&machine.latest_snapshot()).unwrap();
    assert_eq!(snapshot["summary"]["violation"], 0, "{snapshot}");

    std::fs::write(&template, "team={{ PERSONAL }}").unwrap();
    for command in [
        &["plan"][..],
        APPLIES[0],
        &["verify"],
        &["diff"],
        &["status", "--scan"],
        &["compliance", "-o", "json"],
    ] {
        let (_, printed) = machine.run(command);
        assert!(printed.contains("PERSONAL"), "{command:?}: {printed}");
        assert!(
            !printed.contains("team=hands-off"),
            "{command:?}: {printed}"
        );
    }
    machine.tick_with(cfgd::cli::workstation_daemon_hooks());
    assert_eq!(std::fs::read(&team).unwrap(), b"team=of-acme");
}

/// A package whose install script the user wrote needs no manager on this host.
#[test]
fn doctor_passes_a_module_of_the_users_that_installs_by_script() {
    let machine = Machine::new("  modules: [mine]\n", "    []\n", |_| {});
    let body = machine.config.path().join("modules/mine");
    std::fs::create_dir_all(&body).unwrap();
    std::fs::write(
        body.join("module.yaml"),
        format!("{HEAD} Module\nmetadata:\n  name: mine\nspec:\n  packages:\n    - {{name: tool, prefer: [script], script: 'true'}}\n"),
    )
    .unwrap();
    let (_, printed) = machine.run(&["doctor", "-o", "json"]);
    let doctor: serde_json::Value = serde_json::Deserializer::from_str(&printed)
        .into_iter()
        .next()
        .unwrap()
        .unwrap();
    let modules = doctor["modules"].as_array().unwrap();
    let mine = modules.iter().find(|m| m["name"] == "mine").unwrap();
    assert_eq!(mine["managers"][0]["available"], true, "{printed}");
}

#[test]
fn a_file_from_a_repository_does_not_come_through_a_link_out_of_it() {
    for (entry, strategy, delivered) in [
        ("key", "Copy", false),
        ("dir/mine", "Copy", false),
        ("dir/mine", "Symlink, permissions: '0600'", false),
        ("dir", "Symlink", false),
        ("inside", "Copy", true),
    ] {
        let module = format!(
            "    - {{source: 'file://@/extra//{entry}', target: '@/allowed/got', strategy: {strategy}}}\n"
        );
        let machine = Machine::new("  modules: [m]\n", &module, |workspace| {
            let extra = workspace.join("extra");
            std::fs::create_dir(&extra).unwrap();
            std::fs::write(extra.join("real"), "from extra").unwrap();
            let link = |to: PathBuf, name: &str| {
                std::os::unix::fs::symlink(to, extra.join(name)).unwrap();
            };
            link(workspace.join("outside/mine"), "key");
            link(workspace.join("outside"), "dir");
            link("real".into(), "inside");
            commit_all(&extra);
        });
        let what = format!("{entry}, {strategy}");
        let (code, printed) = machine.run(APPLIES[0]);
        assert_eq!(code == Some(0), delivered, "{what}: {printed}");
        let got = machine.at("allowed/got");
        if delivered {
            assert_eq!(std::fs::read_to_string(got).unwrap(), "from extra");
        } else {
            assert!(got.symlink_metadata().is_err(), "{what}: {printed}");
            assert!(
                printed.contains("resolves outside the repository"),
                "{what}: {printed}"
            );
        }
    }
}

#[test]
fn a_source_may_deliver_a_link_at_a_directory_its_list_names_both_ways() {
    let module = TREE_LINK.replace("allowed/tree", "allowed");
    let machine = Machine::listing(
        "'@/allowed', '@/allowed/'",
        "",
        "  modules: [m]\n",
        &module,
        |_| {},
    );
    for run in ["first", "second"] {
        let (code, printed) = machine.run(APPLIES[0]);
        assert_eq!(code, Some(0), "{run} run: {printed}");
        assert!(machine.at("allowed").is_symlink(), "{run} run: {printed}");
    }
}

/// The state a version that recorded no limits leaves behind.
fn forget_limits(machine: &Machine) {
    let db = rusqlite::Connection::open(machine.state.path().join("state.db")).unwrap();
    let rows = db.execute("DELETE FROM delivery_limits", []).unwrap();
    assert_ne!(rows, 0);
}

/// An earlier version recorded the source that delivered a file and left out its
/// limits. The checkout of that source still names them.
#[test]
fn a_file_delivered_before_limits_were_recorded_is_held_to_its_sources_list() {
    let commands: [&[&str]; 2] = [
        &["rollback", "1", "--yes"],
        &["source", "remove", "acme", "--remove-all", "--yes"],
    ];
    for (what, profile, module) in [
        ("a profile file", PROFILE_FILE, "    []\n"),
        ("a module file", "  modules: [m]\n", MODULE_FILE),
    ] {
        for command in commands {
            for leads_outside in [false, true] {
                let case = format!("{what}, {command:?}, {leads_outside}");
                let machine = Machine::new(profile, module, |_| {});
                let (code, printed) = machine.run(&["apply", "--yes"]);
                assert_eq!(code, Some(0), "{case}: {printed}");
                forget_limits(&machine);
                let moved = match leads_outside {
                    true => machine.at("outside"),
                    false => machine.at("allowed/moved"),
                };
                std::fs::remove_dir_all(machine.at("allowed/sub")).unwrap();
                std::fs::create_dir_all(&moved).unwrap();
                std::os::unix::fs::symlink(&moved, machine.at("allowed/sub")).unwrap();
                std::fs::write(moved.join("conf"), "from acme").unwrap();

                let (code, printed) = machine.run(command);
                // Rolling back to the only apply keeps what that apply deployed.
                let stays = leads_outside || command[0] == "rollback";
                assert_eq!(moved.join("conf").exists(), stays, "{case}: {printed}");
                assert_eq!(code != Some(0), leads_outside, "{case}: {printed}");
                assert_eq!(
                    printed.contains(LED_OUTSIDE),
                    leads_outside,
                    "{case}: {printed}"
                );
                assert!(!printed.contains("no record of what"), "{case}: {printed}");
            }
        }
    }
}

#[test]
fn a_rollback_to_an_apply_that_does_not_exist_records_nothing() {
    let machine = Machine::new(PROFILE_FILE, "    []\n", |_| {});
    let (code, printed) = machine.run(&["apply", "--yes"]);
    assert_eq!(code, Some(0), "{printed}");
    forget_limits(&machine);
    let recorded = || -> i64 {
        rusqlite::Connection::open(machine.state.path().join("state.db"))
            .unwrap()
            .query_row("SELECT COUNT(*) FROM delivery_limits", [], |row| row.get(0))
            .unwrap()
    };
    let (code, printed) = machine.run(&["rollback", "99", "--yes"]);
    assert_eq!(code, Some(6), "{printed}");
    assert_eq!(recorded(), 0, "{printed}");
    let (code, printed) = machine.run(&["rollback", "1", "--yes"]);
    assert_eq!(code, Some(0), "{printed}");
    assert_ne!(recorded(), 0, "{printed}");
}

#[test]
fn the_users_own_file_is_rolled_back_through_the_users_link() {
    let machine = Machine::new("  files: {}\n", "    []\n", |workspace| {
        std::os::unix::fs::symlink("outside", workspace.join("linked")).unwrap();
    });
    override_with(
        &machine,
        "{files: {managed: [{source: files/conf, target: '@/linked/conf', strategy: Copy}]}}",
    );
    let deploy = |content: &str| {
        std::fs::write(machine.config.path().join("files/conf"), content).unwrap();
        let (code, printed) = machine.run(&["apply", "--yes"]);
        assert_eq!(code, Some(0), "{printed}");
    };
    deploy("v1");
    forget_limits(&machine);
    deploy("v1");
    deploy("v2");
    let (code, printed) = machine.run(&["rollback", "1", "--yes"]);
    assert_eq!(code, Some(0), "{printed}");
    let restored = std::fs::read_to_string(machine.at("outside/conf")).unwrap();
    assert_eq!(restored, "v1", "{printed}");
}

const SECRET: &str = "  secrets:\n    - source: op://vault/item/field\n      target: '@/allowed/token'\n      template: 'token=${secret:value}'\n";
const SECRETS_ALLOWED: &str = "      noSecretsRead: false\n";

/// A 1Password CLI answering every reference with `hunter2` and noting that it
/// was asked.
fn install_op(workspace: &Path) {
    let bin = workspace.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let asked = workspace.join("asked");
    std::fs::write(
        bin.join("op"),
        format!(
            "#!/bin/sh\n[ \"$1\" = read ] && echo \"$*\" >> '{}'\necho hunter2\n",
            asked.display()
        ),
    )
    .unwrap();
    cfgd_core::set_file_permissions(&bin.join("op"), 0o755).unwrap();
}

#[test]
fn a_source_barred_from_secrets_resolves_none() {
    for (what, secret) in [
        ("a file", SECRET.to_string()),
        (
            "a variable",
            "  secrets:\n    - source: op://vault/item/field\n      envs: [TOKEN]\n".to_string(),
        ),
        (
            "an encrypted file",
            "  secrets:\n    - source: files/conf\n      target: '@/allowed/token'\n".to_string(),
        ),
    ] {
        let machine = Machine::new(&secret, "    []\n", install_op);
        for args in [&["plan"][..], &["apply", "--yes"]] {
            let (code, printed) = machine.run(args);
            assert_eq!(code, Some(4), "{what}: {printed}");
            assert!(
                printed.contains("constraints.noSecretsRead"),
                "{what}: {printed}"
            );
            assert!(!machine.at("asked").exists(), "{what}: {printed}");
            assert!(!machine.at("allowed/token").exists(), "{what}: {printed}");
        }
        let (_, printed) = machine.run(&["diff"]);
        assert!(
            printed.contains("constraints.noSecretsRead"),
            "{what}: {printed}"
        );
    }
}

#[test]
fn a_file_of_a_source_barred_from_secrets_carries_no_secret() {
    for (constraint, code) in [("", 4), (SECRETS_ALLOWED, 0)] {
        for template in [false, true] {
            let name = if template { "conf.tera" } else { "conf" };
            let profile = PROFILE_FILE.replace("files/conf", &format!("files/{name}"));
            let env = "  env:\n    - name: REF\n      value: '${secret:op://vault/item/field}'\n";
            let machine = Machine::constrained(
                constraint,
                &format!("{profile}{env}"),
                "    []\n",
                install_op,
            );
            let content = match template {
                true => "token={{ REF }}",
                false => "token=${secret:op://vault/item/field}",
            };
            std::fs::write(machine.config.path().join("files").join(name), content).unwrap();
            let (got, printed) = machine.run(&["apply", "--yes"]);
            assert_eq!(got, Some(code), "template {template}: {printed}");
            let written = machine.at("allowed/sub/conf");
            if code == 0 {
                assert_eq!(std::fs::read_to_string(written).unwrap(), "token=hunter2");
            } else {
                assert!(printed.contains("constraints.noSecretsRead"), "{printed}");
                assert!(!machine.at("asked").exists(), "{printed}");
                assert!(!written.exists(), "{printed}");
            }
            for command in [&["diff"][..], &["status", "--scan"], &["verify"]] {
                let (got, printed) = machine.run(command);
                let refused = printed.contains("constraints.noSecretsRead");
                assert_eq!(refused, code == 4, "{command:?}: {printed}");
                assert_eq!(got, Some(0), "{command:?}: {printed}");
            }
        }
    }
}

#[test]
fn a_secret_of_a_source_is_written_inside_its_allowed_paths_only() {
    let outside = SECRET.replace("allowed/token", "outside/token");
    let machine = Machine::constrained(SECRETS_ALLOWED, &outside, "    []\n", install_op);
    let (code, printed) = machine.run(&["apply", "--yes"]);
    assert_eq!(code, Some(4), "{printed}");
    assert!(printed.contains("allowedTargetPaths"), "{printed}");
    assert_eq!(machine.outside(), ["mine"], "{printed}");
    assert!(!machine.at("asked").exists(), "{printed}");

    let machine = Machine::constrained(SECRETS_ALLOWED, SECRET, "    []\n", install_op);
    let (code, printed) = machine.run(&["apply", "--yes"]);
    assert_eq!(code, Some(0), "{printed}");
    let written = std::fs::read_to_string(machine.at("allowed/token")).unwrap();
    assert_eq!(written, "token=hunter2");
}

#[test]
fn a_link_delivered_in_the_same_run_does_not_lead_a_secret_outside() {
    let through = SECRET.replace("allowed/token", "allowed/tree/out/token");
    let profile = format!("  modules: [m]\n{through}");
    let machine = Machine::constrained(SECRETS_ALLOWED, &profile, TREE_LINK, install_op);
    for run in ["first", "second"] {
        let (code, printed) = machine.run(&["apply", "--yes"]);
        assert_eq!(machine.outside(), ["mine"], "{run} run: {printed}");
        assert_ne!(code, Some(0), "{run} run: {printed}");
        assert!(printed.contains(LED_OUTSIDE), "{run} run: {printed}");
    }
}

#[test]
fn a_barred_secret_is_refused_in_every_policy_tier_that_applies() {
    for (tier, accepted, refused) in [
        ("locked", false, true),
        ("required", false, true),
        ("recommended", true, true),
        ("recommended", false, false),
    ] {
        let entry = "secrets: [{source: 'op://vault/item/field', target: '@/allowed/token'}]";
        let machine = Machine::constrained(
            &format!("    {tier}:\n      {entry}\n"),
            "  env: []\n",
            "    []\n",
            install_op,
        );
        let config = machine.config.path().join("cfgd.yaml");
        let subscribed = std::fs::read_to_string(&config).unwrap().replace(
            "        priority: 500\n",
            &format!("        priority: 500\n        acceptRecommended: {accepted}\n"),
        );
        assert!(subscribed.contains("acceptRecommended"), "{subscribed}");
        std::fs::write(&config, subscribed).unwrap();

        let (code, printed) = machine.run(&["apply", "--yes"]);
        let what = format!("{tier}, accepted {accepted}: {printed}");
        assert_eq!(code, Some(if refused { 4 } else { 0 }), "{what}");
        for part in [
            "spec.policy.constraints.noSecretsRead",
            "only the source's author can change this",
            "cfgd-source.yaml",
        ] {
            assert_eq!(printed.contains(part), refused, "{part}: {what}");
        }
        assert!(!machine.at("asked").exists(), "{what}");
        assert!(!machine.at("allowed/token").exists(), "{what}");
    }
}

const APPLIES: [&[&str]; 2] = [&["apply", "--yes"], &["apply", "--module", "m", "--yes"]];
const PATCH: &str = "strategy: Patch, patch: {format: Ini, ensure: {from: acme}}";

/// `allowed/conf` is a link to `outside/mine`, an INI file of the user's.
fn link_conf_outside(workspace: &Path) {
    std::fs::write(workspace.join("outside/mine"), "from = me\n").unwrap();
    let link = workspace.join("allowed/conf");
    std::os::unix::fs::symlink(workspace.join("outside/mine"), link).unwrap();
}

fn last_apply(machine: &Machine) -> i64 {
    let store = cfgd_core::state::StateStore::open(&machine.state.path().join("state.db"));
    store.unwrap().last_apply().unwrap().unwrap().id
}

/// A rollback writes to nothing a link leads to outside the list, whether the
/// source's own file became that link or the one the user's link leads to did.
#[test]
fn a_rollback_does_not_restore_through_a_link_that_leads_outside() {
    let linked = "    - {source: conf, target: '@/allowed/conf', strategy: Symlink}\n";
    let patched = format!("    - {{target: '@/allowed/conf', {PATCH}}}\n");
    for (older, limits_known) in [(true, true), (false, true), (false, false)] {
        let module = if older { linked } else { patched.as_str() };
        let machine = Machine::new("  modules: [m]\n", module, |workspace| {
            if !older {
                std::fs::write(workspace.join("allowed/real"), "from = me\n").unwrap();
                let at = workspace.join("allowed/conf");
                std::os::unix::fs::symlink("real", at).unwrap();
            }
        });
        let (code, printed) = machine.run(&["apply", "--yes"]);
        assert_eq!(code, Some(0), "{older}: {printed}");
        let id = last_apply(&machine);
        let mine = machine.at("outside/mine");
        if older {
            // Recorded the way an older version did, with the source's content.
            let db = machine.state.path().join("state.db");
            let key = cfgd_core::to_posix_fs_key(machine.at("allowed/conf"));
            let found = cfgd_core::capture_file_resolved_state(&machine.at("allowed/conf"));
            rusqlite::Connection::open(&db)
                .unwrap()
                .execute("DELETE FROM file_backups WHERE was_symlink = 1", [])
                .unwrap();
            cfgd_core::state::StateStore::open(&db)
                .unwrap()
                .store_file_backup(id, &key, &found.unwrap().unwrap())
                .unwrap();
            rusqlite::Connection::open(&db)
                .unwrap()
                .execute_batch(
                    "ALTER TABLE managed_resources DROP COLUMN module;
                     DROP TABLE written_files;
                     UPDATE schema_version SET version = 35;",
                )
                .unwrap();
            machine.publish(linked, |body| {
                std::fs::remove_file(body.join("conf")).unwrap();
                std::os::unix::fs::symlink(&mine, body.join("conf")).unwrap();
            });
        } else {
            std::fs::remove_file(machine.at("allowed/real")).unwrap();
            std::os::unix::fs::symlink(&mine, machine.at("allowed/real")).unwrap();
        }
        if !limits_known {
            forget_limits(&machine);
        }

        let (code, printed) = machine.run(&["rollback", &id.to_string(), "--yes"]);
        assert_eq!(std::fs::read_to_string(&mine).unwrap(), "mine", "{printed}");
        assert_eq!(code == Some(0), older, "{printed}");
        assert_eq!(printed.contains(LED_OUTSIDE), !older, "{printed}");
    }
}

#[test]
fn a_patch_does_not_follow_a_link_at_its_target_outside() {
    let entry = format!("- {{target: '@/allowed/conf', {PATCH}}}\n");
    let managed = format!("  files:\n    managed:\n      {entry}");
    let module = format!("    {entry}");
    for (what, profile, module, runs) in [
        (
            "a profile file",
            managed.as_str(),
            "    []\n",
            &APPLIES[..1],
        ),
        ("a module file", "  modules: [m]\n", &module, &APPLIES[..]),
    ] {
        let machine = Machine::new(profile, module, link_conf_outside);
        for args in std::iter::once(&["plan"][..]).chain(runs.iter().copied()) {
            let (code, printed) = machine.run(args);
            let kept = std::fs::read_to_string(machine.at("outside/mine")).unwrap();
            assert_eq!(kept, "from = me\n", "{what}, {args:?}: {printed}");
            assert_eq!(code, Some(4), "{what}, {args:?}: {printed}");
            assert!(
                printed.contains("source 'acme'"),
                "{what}, {args:?}: {printed}"
            );
        }
    }
}

#[test]
fn a_patch_follows_a_link_that_stays_inside() {
    let module = format!("    - {{target: '@/allowed/conf', {PATCH}}}\n");
    for args in APPLIES {
        let machine = Machine::new("  modules: [m]\n", &module, |workspace| {
            std::fs::write(workspace.join("allowed/real"), "from = me\n").unwrap();
            std::os::unix::fs::symlink("real", workspace.join("allowed/conf")).unwrap();
        });
        let (code, printed) = machine.run(args);
        assert_eq!(code, Some(0), "{args:?}: {printed}");
        assert!(machine.at("allowed/conf").is_symlink(), "{args:?}");
        let merged = std::fs::read_to_string(machine.at("allowed/real")).unwrap();
        assert!(merged.contains("acme"), "{args:?}: {merged}");
    }
}

#[test]
fn applying_one_module_checks_each_write_against_the_links_of_the_same_run() {
    let copy = MODULE_FILE.replace("allowed/sub", "allowed/tree/out");
    // The second entry would be merged into the source's checkout.
    let patch = format!(
        "    - {{source: conf, target: '@/allowed/conf', strategy: Symlink}}\n    - {{target: '@/allowed/../allowed/conf', {PATCH}}}\n"
    );
    for (what, module) in [("a copy", format!("{TREE_LINK}{copy}")), ("a patch", patch)] {
        for args in APPLIES {
            let machine = Machine::new("  modules: [m]\n", &module, |workspace| {
                let conf = workspace.join("acme-src/modules/m/conf");
                std::fs::write(conf, "from = checkout\n").unwrap();
            });
            let (code, printed) = machine.run(args);
            assert_eq!(machine.outside(), ["mine"], "{what}, {args:?}: {printed}");
            assert_ne!(code, Some(0), "{what}, {args:?}: {printed}");
            assert!(
                printed.contains("source 'acme'"),
                "{what}, {args:?}: {printed}"
            );
            let held = machine
                .state
                .path()
                .join("cache/sources/acme/modules/m/conf");
            let held = std::fs::read_to_string(held).unwrap();
            assert_eq!(held, "from = checkout\n", "{what}, {args:?}: {printed}");
        }
    }
}

#[test]
fn a_module_applied_alone_is_restored_under_the_limits_of_its_source() {
    let machine = Machine::new("  modules: [m]\n", MODULE_FILE, |_| {});
    let (code, printed) = machine.run(APPLIES[1]);
    assert_eq!(code, Some(0), "{printed}");
    std::fs::remove_dir_all(machine.at("allowed/sub")).unwrap();
    link_sub_outside(machine.workspace.path());
    std::fs::write(machine.at("outside/conf"), "from acme").unwrap();

    let (code, printed) = machine.run(&["rollback", "1", "--yes"]);
    assert_eq!(machine.outside(), ["conf", "mine"], "{printed}");
    assert_ne!(code, Some(0), "{printed}");
    assert!(printed.contains(LED_OUTSIDE), "{printed}");
}

/// Add `overrides`, a YAML mapping in flow style, to the subscription.
fn override_with(machine: &Machine, overrides: &str) {
    let path = machine.config.path().join("cfgd.yaml");
    let config = std::fs::read_to_string(&path).unwrap();
    let at = cfgd_core::to_posix_string(machine.workspace.path());
    let config = format!(
        "{}\n        overrides: {}\n",
        config.trim_end(),
        overrides.replace('@', &at)
    );
    std::fs::write(path, config).unwrap();
}

#[test]
fn what_the_user_overrides_is_not_held_to_the_limits_of_the_source() {
    let reference = "token=${secret:op://vault/item/field}";
    let patched = format!("files: {{managed: [{{target: '@/allowed/conf', {PATCH}}}]}}");
    for (what, overrides, written, expected) in [
        (
            "a file with a secret reference",
            "files: {managed: [{source: files/conf, target: '@/outside/conf', strategy: Copy}]}",
            "outside/conf",
            "token=hunter2",
        ),
        (
            "a file the source declares too",
            "files: {managed: [{source: files/conf, target: '@/allowed/sub/conf', strategy: Copy}]}",
            "allowed/sub/conf",
            "token=hunter2",
        ),
        (
            "a secret",
            "secrets: [{source: 'op://vault/item/field', target: '@/outside/token'}]",
            "outside/token",
            "hunter2",
        ),
        (
            "a patch through a link",
            patched.as_str(),
            "outside/mine",
            "from = acme\n",
        ),
    ] {
        let machine = Machine::new(PROFILE_FILE, "    []\n", |workspace| {
            install_op(workspace);
            link_conf_outside(workspace);
        });
        let named = overrides.replace("files/conf", "files/mine");
        std::fs::write(machine.config.path().join("files/mine"), reference).unwrap();
        override_with(&machine, &format!("{{{named}}}"));
        let (code, printed) = machine.run(&["apply", "--yes"]);
        assert_eq!(code, Some(0), "{what}: {printed}");
        let got = std::fs::read_to_string(machine.at(written)).unwrap();
        assert_eq!(got.trim_end(), expected.trim_end(), "{what}: {printed}");
    }
}

#[test]
fn a_local_file_at_a_target_the_source_declares_too_is_the_users() {
    let two = PROFILE_FILE.replace("allowed/sub/conf", "allowed/two");
    let machine = Machine::new(
        &two, "    []
", install_op,
    );
    let at = cfgd_core::to_posix_string(machine.workspace.path());
    let config = machine.config.path();
    let reference = "token=${secret:op://vault/item/field}";
    std::fs::write(config.join("files/mine"), reference).unwrap();
    let local = two.replace("files/conf", "files/mine");
    std::fs::write(
        config.join("profiles/default.yaml"),
        format!(
            "{HEAD} Profile
metadata:
  name: default
spec:
{local}"
        )
        .replace('@', &at),
    )
    .unwrap();
    let written = || std::fs::read_to_string(machine.at("allowed/two")).unwrap();
    let (code, printed) = machine.run(&["apply", "--yes"]);
    assert_eq!(code, Some(0), "{printed}");
    assert_eq!(written(), "token=hunter2", "{printed}");

    let (code, printed) = machine.run(&["source", "remove", "acme", "--remove-all", "--yes"]);
    assert_eq!(code, Some(0), "{printed}");
    assert_eq!(written(), "token=hunter2", "{printed}");
}

#[test]
fn a_relative_target_is_refused_whatever_the_list_matches() {
    let machine = Machine::listing(
        "'*'",
        "",
        &PROFILE_FILE.replace("@/allowed/sub/", ""),
        "    []\n",
        |_| {},
    );
    let (code, printed) = machine.run(&["apply", "--yes"]);
    assert_eq!(code, Some(4), "{printed}");
    assert!(
        printed.contains("source 'acme' writes to 'conf'"),
        "{printed}"
    );
}

#[test]
fn a_commit_after_an_approved_one_that_cannot_be_read_waits_for_approval() {
    let machine = Machine::new(PROFILE_FILE, "    []\n", |_| {});
    let manifest = machine.at("acme-src/cfgd-source.yaml");
    let good = std::fs::read(&manifest).unwrap();
    std::fs::write(&manifest, "spec: [").unwrap();
    let unreadable = machine.push();
    std::fs::write(&manifest, good).unwrap();
    std::fs::write(machine.at("acme-src/more"), "").unwrap();
    let next = machine.push();
    // As a version that checked less left it: the unreadable commit is approved.
    machine.approve(&unreadable);

    let (code, printed) = machine.run(&["sync"]);
    assert_eq!(code, Some(1), "{printed}");
    assert!(
        printed.contains("approved content cannot be read"),
        "{printed}"
    );
    assert!(printed.contains("need approval at a terminal"), "{printed}");
    let locked = std::fs::read_to_string(machine.config.path().join("sources.lock")).unwrap();
    assert!(!locked.contains(&next), "{locked}\n{printed}");

    let (code, printed) = machine.run(&["apply", "--yes"]);
    assert_ne!(code, Some(0), "{printed}");
    assert!(printed.contains("waits for `cfgd sync`"), "{printed}");
    assert!(!machine.at("allowed/sub/conf").exists(), "{printed}");
}

#[test]
fn a_file_the_source_stopped_declaring_is_taken_back() {
    let machine = Machine::new("  modules: [m]\n", MODULE_FILE, |_| {});
    let conf = machine.at("allowed/sub/conf");
    let apply = || {
        let (code, printed) = machine.run(&["apply", "--yes"]);
        assert_eq!(code, Some(0), "{printed}");
        printed
    };
    apply();
    assert!(conf.exists());

    machine.publish("    []\n", |_| {});
    let printed = apply();
    assert!(!conf.exists(), "{printed}");
}

/// The source's profile lists its module and a local one, or the local profile
/// does under a subscription that names no profile. A run that did not read the source
/// cannot tell whether the module is still listed.
#[test]
fn a_module_of_a_source_is_taken_back_once_the_profile_that_listed_it_does_not() {
    for by_source in [true, false] {
        let listing = "  modules: [m, mine]\n";
        let none = "  env: []\n";
        let of_source = if by_source { listing } else { none };
        let machine = Machine::new(of_source, MODULE_FILE, |_| {});
        let local = machine.config.path().join("profiles/default.yaml");
        let document =
            |spec: &str| format!("{HEAD} Profile\nmetadata:\n  name: default\nspec:\n{spec}");
        if !by_source {
            let config = machine.config.path().join("cfgd.yaml");
            let text = std::fs::read_to_string(&config).unwrap();
            let unnamed = text.replace("        profile: default\n", "");
            assert!(!unnamed.contains("subscription:\n        profile"));
            std::fs::write(&config, unnamed).unwrap();
            std::fs::write(&local, document(listing)).unwrap();
        }
        let conf = machine.at("allowed/sub/conf");
        let own = machine.config.path().join("modules/mine");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("note"), "note").unwrap();
        let note = machine.at("note");
        let body = format!(
            "{HEAD} Module\nmetadata:\n  name: mine\nspec:\n  files:\n    - source: note\n      target: '{}'\n",
            cfgd_core::to_posix_string(&note)
        );
        std::fs::write(own.join("module.yaml"), body).unwrap();
        let both = || conf.exists() && note.exists();
        let ok = |args: &[&str]| {
            let (code, printed) = machine.run(args);
            assert_eq!(code, Some(0), "{args:?}: {printed}");
            printed
        };
        ok(&["apply", "--yes"]);
        assert!(both());

        if by_source {
            let dir = machine.config.path().to_str().unwrap();
            let init = ["init", dir, "--from", dir, "--apply-profile", "default"];
            let printed = ok(&[&init[..], &["--yes"]].concat());
            assert!(both(), "{printed}");
        } else {
            std::fs::write(&local, document(none)).unwrap();
        }
        let cache = machine.state.path().join("cache/sources");
        let (kept, bare) = (machine.at("cache"), machine.at("acme-source.git"));
        std::fs::rename(&cache, &kept).unwrap();
        std::fs::rename(&bare, machine.at("moved.git")).unwrap();
        let (_, printed) = machine.run(&["apply", "--yes"]);
        assert!(both(), "{printed}");
        let _ = std::fs::remove_dir_all(&cache);
        std::fs::rename(&kept, &cache).unwrap();
        std::fs::rename(machine.at("moved.git"), &bare).unwrap();

        if by_source {
            let profile = machine.at("acme-src/profiles/default.yaml");
            std::fs::write(profile, document(none)).unwrap();
            machine.approve(&machine.push());
            // The config directory has no commit to pull, so its half fails.
            machine.run(&["sync"]);
        }
        let plan = ok(&["plan"]);
        assert!(
            plan.contains("delete ") && plan.contains("sub/conf"),
            "{plan}"
        );
        let printed = ok(&["apply", "--yes"]);
        assert!(!conf.exists() && !note.exists(), "{printed}");
    }
}

/// A module file deploys as it is, and a script file runs, so a new one, or a
/// new content for one, is a change the person who subscribed has not seen. The
/// module holds a link out of the repository, and `files/conf` is a name the
/// profile deploys from the config directory.
#[test]
fn a_new_or_changed_module_file_waits_for_approval() {
    let module = format!("{MODULE_FILE}  scripts:\n    postApply: [../../lib/run.sh]\n");
    let profile = format!("  modules: [m]\n{}", PROFILE_FILE.replace("sub/", ""));
    for (path, asks) in [
        ("modules/m/added", Some("added")),
        ("modules/m/conf", Some("conf")),
        ("lib/run.sh", Some("lib/run.sh")),
        ("README", None),
        ("files/conf", None),
    ] {
        let machine =
            Machine::constrained("      noScripts: false\n", &profile, &module, |workspace| {
                let source = workspace.join("acme-src");
                for (dir, file) in [("lib", "run.sh"), ("files", "conf")] {
                    std::fs::create_dir_all(source.join(dir)).unwrap();
                    std::fs::write(source.join(dir).join(file), "#!/bin/sh\n").unwrap();
                }
            });
        std::fs::write(machine.at("acme-src").join(path), "newer").unwrap();
        let commit = machine.push();
        let (code, printed) = machine.run(&["sync"]);
        let lock = std::fs::read_to_string(machine.config.path().join("sources.lock")).unwrap();
        assert_eq!(code, Some(i32::from(asks.is_some())), "{path}: {printed}");
        assert_eq!(lock.contains(&commit), asks.is_none(), "{path}: {printed}");
        if let Some(named) = asks {
            let question = format!("Module 'm' changed in {named}");
            assert!(printed.contains(&question), "{path}: {printed}");
            assert!(printed.contains("need approval at a terminal"), "{printed}");
        }
    }
}

/// A source nobody ran `source add` or `sync` for is approved by its first
/// apply, so losing the cache does not approve whatever is upstream by then.
#[test]
fn the_first_apply_records_the_commit_it_approved() {
    let machine = Machine::constrained(
        "      requireSignedCommits: false\n      noScripts: true\n",
        PROFILE_FILE,
        "    []\n",
        |_| {},
    );
    let lock = machine.config.path().join("sources.lock");
    let forget_cache = || std::fs::remove_dir_all(machine.state.path().join("cache")).unwrap();
    std::fs::remove_file(&lock).unwrap();
    forget_cache();

    for preview in [&["plan"][..], &["apply", "--dry-run"]] {
        let (code, printed) = machine.run(preview);
        assert_eq!(code, Some(0), "{printed}");
        assert!(!lock.exists(), "a preview writes nothing: {printed}");
    }
    let (code, saved) = machine.run(&["plan", "-o", "json"]);
    assert_eq!(code, Some(0), "{saved}");
    let plan_file = machine.at("plan.json");
    // Stderr follows the payload.
    let payload = &saved[..=saved.rfind("\n}").unwrap() + 1];
    std::fs::write(&plan_file, payload).unwrap();
    let replay = ["apply", "--yes", "--plan", plan_file.to_str().unwrap()];
    let (code, printed) = machine.run(&replay);
    assert_eq!(code, Some(0), "{printed}");
    std::fs::remove_file(&lock).expect("a replay records the commit");

    let (code, printed) = machine.run(&["apply", "--yes"]);
    assert_eq!(code, Some(0), "{printed}");
    let recorded = std::fs::read_to_string(&lock).expect("the apply records the commit");

    let manifest = machine.at("acme-src/cfgd-source.yaml");
    let relaxed = std::fs::read_to_string(&manifest)
        .unwrap()
        .replace("noScripts: true", "noScripts: false");
    std::fs::write(&manifest, relaxed).unwrap();
    machine.push();
    forget_cache();
    let (code, printed) = machine.run(&["apply", "--yes"]);
    assert_eq!(code, Some(0), "{printed}");
    assert!(printed.contains("asks for new permissions"), "{printed}");
    assert_eq!(std::fs::read_to_string(&lock).unwrap(), recorded);
}

const ALLOWED_FILE: &str = "    - source: conf\n      target: '@/allowed/conf'\n";

/// Declare a local module `top` that depends on the source's `m`.
fn depend_on_m(machine: &Machine) {
    let top = machine.config.path().join("modules/top");
    std::fs::create_dir_all(&top).unwrap();
    let body = format!("{HEAD} Module\nmetadata:\n  name: top\nspec: {{depends: [m]}}\n");
    std::fs::write(top.join("module.yaml"), body).unwrap();
}

#[test]
fn a_module_a_source_delivers_is_shown_and_exported_and_satisfies_a_dependency() {
    let machine = Machine::new("  env: []\n", ALLOWED_FILE, |_| {});
    depend_on_m(&machine);
    let out = machine.at("features");
    for name in ["top", "m"] {
        let (code, printed) = machine.run(&[
            "module",
            "export",
            name,
            "--as",
            "devcontainer",
            "--dir",
            out.to_str().unwrap(),
        ]);
        assert_eq!(code, Some(0), "{printed}");
        assert!(out.join(name).join("install.sh").exists(), "{printed}");
    }
    let (code, printed) = machine.run(&["module", "show", "m"]);
    assert_eq!(code, Some(0), "{printed}");
    assert!(printed.contains("source:acme"), "{printed}");
    assert!(!printed.contains("not allowed"), "{printed}");
    let (code, printed) = machine.run(&["module", "show", "absent"]);
    assert_eq!(code, Some(6), "{printed}");
    assert!(printed.contains("Available modules: m, top"), "{printed}");
}

#[test]
fn a_source_module_its_constraints_forbid_is_shown_with_the_violation_and_not_exported() {
    let scripted = format!("{ALLOWED_FILE}  scripts:\n    postApply: [echo hi]\n");
    let outside = "    - source: conf\n      target: '@/outside/conf'\n";
    for (files, why) in [
        (scripted.as_str(), "is not allowed to run scripts"),
        (outside, "allowedTargetPaths"),
    ] {
        let machine = Machine::new("  env: []\n", files, |_| {});
        let (code, printed) = machine.run(&["module", "show", "m"]);
        assert_eq!(code, Some(0), "{printed}");
        assert!(printed.contains(why), "{printed}");
        let (code, printed) = machine.run(&["module", "show", "m", "-o", "json"]);
        assert_eq!(code, Some(0), "{printed}");
        let mut documents = serde_json::Deserializer::from_str(&printed).into_iter();
        let shown: serde_json::Value = documents.next().unwrap().unwrap();
        let violation = shown["violation"].as_str().unwrap();
        assert!(violation.contains(why), "{violation}");

        let out = machine.at("features");
        let to = out.to_str().unwrap();
        let (code, printed) =
            machine.run(&["module", "export", "m", "--as", "devcontainer", "--dir", to]);
        assert_eq!(code, Some(4), "{printed}");
        assert!(printed.contains(why), "{printed}");
        assert!(!out.exists(), "{printed}");
    }
}

/// Hooks of a daemon with no packages and no profile files: the reconciler
/// deploys a module's files itself.
struct ModulesOnly;

impl cfgd_core::daemon::DaemonHooks for ModulesOnly {
    fn build_registry(
        &self,
        _: &cfgd_core::config::CfgdConfig,
    ) -> cfgd_core::providers::ProviderRegistry {
        cfgd_core::providers::ProviderRegistry::new()
    }

    fn plan_files(
        &self,
        _: &Path,
        _: &cfgd_core::config::ResolvedProfile,
    ) -> cfgd_core::errors::Result<Vec<cfgd_core::providers::FileAction>> {
        Ok(Vec::new())
    }

    fn plan_packages(
        &self,
        _: &cfgd_core::config::MergedProfile,
        _: &[&dyn cfgd_core::providers::PackageManager],
        _: &std::collections::HashSet<String>,
        _: &cfgd_core::providers::PackageContext<'_>,
    ) -> cfgd_core::errors::Result<Vec<cfgd_core::providers::PackageAction>> {
        Ok(Vec::new())
    }

    fn extend_registry_custom_managers(
        &self,
        _: &mut cfgd_core::providers::ProviderRegistry,
        _: &cfgd_core::config::PackagesSpec,
    ) {
    }
}

#[test]
#[serial_test::serial]
fn a_daemon_that_applies_drift_writes_nothing_through_a_link() {
    let _allow =
        cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let machine = Machine::new("  modules: [m]\n", MODULE_FILE, |_| {});
    machine.apply_drift();

    machine.tick();
    let delivered = machine.at("allowed/sub/conf");
    assert_eq!(std::fs::read_to_string(&delivered).unwrap(), "from acme");

    std::fs::remove_dir_all(machine.at("allowed/sub")).unwrap();
    link_sub_outside(machine.workspace.path());
    machine.tick();
    assert_eq!(machine.outside(), ["mine"]);

    // With the link gone the same tick deploys, so the link is what stopped it.
    std::fs::remove_file(machine.at("allowed/sub")).unwrap();
    machine.tick();
    assert_eq!(std::fs::read_to_string(&delivered).unwrap(), "from acme");
}

#[test]
#[serial_test::serial]
fn a_link_delivered_in_the_same_tick_does_not_lead_a_later_write_outside() {
    let _allow =
        cfgd_core::test_helpers::EnvVarGuard::set(cfgd_core::CFGD_ALLOW_LOCAL_SOURCES_ENV, "1");
    let through = format!(
        "{TREE_LINK}{}",
        MODULE_FILE.replace("allowed/sub", "allowed/tree/out")
    );
    let machine = Machine::new("  modules: [m]\n", &through, |_| {});
    machine.apply_drift();
    for tick in ["first", "second"] {
        machine.tick();
        assert_eq!(machine.outside(), ["mine"], "{tick} tick");
    }

    // The link alone is delivered, so the write through it is what stopped both.
    let machine = Machine::new("  modules: [m]\n", TREE_LINK, |_| {});
    machine.apply_drift();
    machine.tick();
    assert!(machine.at("allowed/tree").is_symlink());
}
