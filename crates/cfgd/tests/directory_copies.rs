//! What a directory deployed as a copy leaves of the user's own files, through
//! the real binary: re-applying, changing its strategy, removing it, rolling
//! back.

use std::path::{Path, PathBuf};

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

/// A config deploying `tree/` to `<home>/app`, by the profile or by a module.
struct Machine {
    root: tempfile::TempDir,
    by_module: bool,
}

impl Machine {
    fn new(by_module: bool) -> Self {
        let machine = Self {
            root: tempfile::tempdir().unwrap(),
            by_module,
        };
        let owner = machine.owner_dir();
        for dir in [&owner.join("tree/lua"), &machine.config().join("profiles")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::create_dir_all(machine.app().parent().unwrap()).unwrap();
        std::fs::write(owner.join("tree/init"), "init by cfgd").unwrap();
        std::fs::write(owner.join("tree/lua/a"), "a by cfgd").unwrap();
        std::fs::write(
            machine.config().join("cfgd.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: test\nspec:\n  profile: default\n",
        )
        .unwrap();
        machine
    }

    fn config(&self) -> PathBuf {
        self.root.path().join("config")
    }

    fn app(&self) -> PathBuf {
        self.root.path().join("home/app")
    }

    /// Where the entry's `source` is resolved from.
    fn owner_dir(&self) -> PathBuf {
        match self.by_module {
            true => self.config().join("modules/tools"),
            false => self.config(),
        }
    }

    fn declare(&self, entry: &str) {
        self.declare_at("", entry);
    }

    /// Declare `tree<below>` to go to `<home>/app<below>`.
    fn declare_at(&self, below: &str, entry: &str) {
        let target = cfgd_core::to_posix_string(self.app()) + below;
        let profile =
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n";
        let profile = if self.by_module {
            std::fs::write(
                self.owner_dir().join("module.yaml"),
                format!(
                    "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tools\nspec:\n  files:\n    - source: tree{below}\n      target: {target}\n      {entry}\n"
                ),
            )
            .unwrap();
            format!("{profile}  modules: [tools]\n")
        } else {
            format!(
                "{profile}  files:\n    managed:\n      - source: tree{below}\n        target: {target}\n        {entry}\n"
            )
        };
        std::fs::write(self.config().join("profiles/default.yaml"), profile).unwrap();
    }

    fn run(&self, args: &[&str]) -> (i32, String) {
        let out = self.output(args);
        (
            out.status.code().unwrap_or(-1),
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        )
    }

    fn output(&self, args: &[&str]) -> std::process::Output {
        cfgd_bin()
            .expect("cfgd binary")
            .env("HOME", self.root.path().join("home"))
            .env("USERPROFILE", self.root.path().join("home"))
            .arg("--config")
            .arg(self.config().join("cfgd.yaml"))
            .arg("--state-dir")
            .arg(self.root.path().join("state"))
            .arg("--cache-dir")
            .arg(self.root.path().join("cache"))
            .args(args)
            .output()
            .expect("run cfgd")
    }

    fn ok(&self, args: &[&str]) -> String {
        let (code, printed) = self.run(args);
        assert_eq!(code, 0, "{args:?}: {printed}");
        printed
    }

    fn deploy(&self, strategy: &str) -> String {
        self.declare(&format!("strategy: {strategy}"));
        self.ok(&["apply", "--yes"])
    }

    /// Whether `apply` would leave the deployed directory as it is.
    fn assert_converged(&self) {
        let (code, printed) = self.run(&["verify", "--exit-code"]);
        assert_eq!(code, 0, "{printed}");
        let printed = self.ok(&["apply", "--yes"]);
        assert!(printed.contains("Nothing to do"), "{printed}");
    }

    /// The source is what the config repo holds, whatever happens to the target.
    fn assert_source_whole(&self) {
        let tree = self.owner_dir().join("tree");
        assert_eq!(read(&tree.join("init")), "init by cfgd");
        assert_eq!(read(&tree.join("lua/a")), "a by cfgd");
    }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn link(to: impl AsRef<Path>, at: &Path) {
    cfgd_core::create_symlink(to.as_ref(), at).unwrap();
}

/// Windows unlinks a directory link with a call of its own.
fn unlink(at: &Path) {
    assert!(at.is_symlink());
    cfgd_core::reconciler::remove_deployed_entry(at).unwrap();
}

fn gone(path: &Path) -> bool {
    path.symlink_metadata().is_err()
}

fn each_owner(check: impl Fn(Machine)) {
    for by_module in [false, true] {
        println!("deployed by a module: {by_module}");
        check(Machine::new(by_module));
    }
}

#[test]
fn a_copied_directory_becomes_a_link_and_a_copy_again() {
    each_owner(|m| {
        for copied in ["Copy", "Hardlink"] {
            m.deploy(copied);
            assert!(!m.app().is_symlink());
            assert_eq!(read(&m.app().join("lua/a")), "a by cfgd");
            m.assert_converged();

            m.deploy("Symlink");
            assert!(m.app().is_symlink());
            m.assert_converged();
        }
        m.deploy("Copy");
        assert!(!m.app().is_symlink());
        assert_eq!(read(&m.app().join("init")), "init by cfgd");
        m.assert_source_whole();
    });
}

#[test]
fn a_link_is_refused_while_the_directory_holds_the_users_files() {
    each_owner(|m| {
        m.deploy("Copy");
        std::fs::write(m.app().join("lua/mine"), "mine").unwrap();
        m.assert_converged();

        m.declare("strategy: Symlink");
        let (code, printed) = m.run(&["apply", "--yes"]);
        assert_ne!(code, 0, "{printed}");
        assert!(printed.contains("app/lua/mine"), "{printed}");
        assert_eq!(read(&m.app().join("lua/mine")), "mine");
        assert_eq!(read(&m.app().join("init")), "init by cfgd");
    });
}

#[test]
fn a_redeployed_directory_keeps_the_users_files() {
    each_owner(|m| {
        m.deploy("Copy");
        std::fs::write(m.app().join("mine"), "mine").unwrap();
        std::fs::write(m.owner_dir().join("tree/init"), "init again").unwrap();
        m.ok(&["apply", "--yes"]);
        assert_eq!(read(&m.app().join("init")), "init again");
        assert_eq!(read(&m.app().join("mine")), "mine");
    });
}

#[test]
fn a_rollback_puts_back_each_file_an_update_replaced() {
    each_owner(|m| {
        m.deploy("Copy");
        std::fs::write(m.owner_dir().join("tree/init"), "init again").unwrap();
        std::fs::write(m.owner_dir().join("tree/added"), "added").unwrap();
        m.ok(&["apply", "--yes"]);
        assert_eq!(read(&m.app().join("added")), "added");

        m.ok(&["rollback", "1", "--yes"]);
        assert_eq!(read(&m.app().join("init")), "init by cfgd");
        assert_eq!(read(&m.app().join("lua/a")), "a by cfgd");
        assert!(gone(&m.app().join("added")));
    });
}

/// Apply 1 deploys nothing, so rolling back to it takes the later deploys away.
/// A run of one phase takes nothing back, so a file declared before stays.
fn before_any_deploy(m: &Machine) {
    std::fs::write(m.root.path().join("home/other"), "").unwrap();
    std::fs::write(m.config().join("other"), "other").unwrap();
    let target = cfgd_core::to_posix_string(m.root.path().join("home/other"));
    std::fs::write(
        m.config().join("profiles/default.yaml"),
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n  files:\n    managed:\n      - source: other\n        target: {target}\n        strategy: Copy\n"
        ),
    )
    .unwrap();
    m.ok(&["apply", "--yes", "--phase", "files"]);
}

#[test]
fn a_rollback_takes_away_a_directory_an_apply_created() {
    each_owner(|m| {
        before_any_deploy(&m);
        m.deploy("Copy");
        m.ok(&["rollback", "1", "--yes"]);
        assert!(gone(&m.app()));
        m.assert_source_whole();
    });
}

#[test]
fn a_rollback_leaves_and_names_a_file_the_user_added() {
    each_owner(|m| {
        before_any_deploy(&m);
        m.deploy("Copy");
        std::fs::write(m.app().join("lua/mine"), "mine").unwrap();

        let (code, printed) = m.run(&["rollback", "1", "--yes"]);
        assert_eq!(code, 7, "{printed}");
        assert!(printed.contains("app/lua/mine"), "{printed}");
        assert_eq!(read(&m.app().join("lua/mine")), "mine");
        assert!(gone(&m.app().join("lua/a")));
        let log = m.ok(&["log"]);
        assert!(log.to_lowercase().contains("partial"), "{log}");
    });
}

#[test]
fn a_rollback_across_a_strategy_change_never_reaches_the_source() {
    each_owner(|m| {
        before_any_deploy(&m);
        m.deploy("Copy");
        m.deploy("Symlink");
        m.ok(&["rollback", "2", "--yes"]);
        assert!(!m.app().is_symlink());
        assert_eq!(read(&m.app().join("lua/a")), "a by cfgd");

        m.deploy("Symlink");
        m.ok(&["rollback", "1", "--yes"]);
        assert!(gone(&m.app()));
        m.assert_source_whole();
    });
}

#[test]
fn a_rollback_to_the_apply_that_made_the_link_leaves_the_source_alone() {
    each_owner(|m| {
        m.deploy("Copy");
        m.deploy("Symlink");
        let init = m.owner_dir().join("tree/init");
        std::fs::write(&init, "init again").unwrap();
        m.ok(&["rollback", "2", "--yes"]);
        assert_eq!(read(&init), "init again");

        m.deploy("Copy");
        m.ok(&["rollback", "2", "--yes"]);
        assert!(m.app().is_symlink());
        assert_eq!(read(&init), "init again");
        assert_eq!(read(&m.owner_dir().join("tree/lua/a")), "a by cfgd");
    });
}

#[test]
fn a_rollback_to_a_linked_directory_leaves_the_link() {
    each_owner(|m| {
        m.deploy("Symlink");
        m.deploy("Copy");
        m.ok(&["rollback", "1", "--yes"]);
        assert!(m.app().is_symlink());
        m.assert_source_whole();
    });
}

#[test]
fn removing_the_module_takes_back_a_copied_directory() {
    let m = Machine::new(true);
    m.deploy("Copy");
    std::fs::write(m.app().join("mine"), "mine").unwrap();
    let printed = m.ok(&["profile", "update", "default", "--module=-tools", "--yes"]);
    assert!(gone(&m.app().join("init")), "{printed}");
    assert!(gone(&m.app().join("lua")), "{printed}");
    assert_eq!(read(&m.app().join("mine")), "mine");
    assert!(printed.contains("app/mine"), "{printed}");
}

#[test]
fn removing_the_module_takes_back_a_linked_directory_whose_source_is_gone_too() {
    for dangling in [false, true] {
        let m = Machine::new(true);
        m.deploy("Symlink");
        let tree = m.owner_dir().join("tree");
        if dangling {
            std::fs::rename(&tree, m.owner_dir().join("moved")).unwrap();
        }
        let printed = m.ok(&REMOVE);
        assert!(gone(&m.app()), "{printed}");
        assert_eq!(tree.exists(), !dangling, "{printed}");
    }
}

#[test]
fn removing_the_module_puts_back_the_directory_it_took_over() {
    for strategy in ["Copy", "Symlink"] {
        let m = Machine::new(true);
        std::fs::create_dir_all(m.app()).unwrap();
        std::fs::write(m.app().join("init"), "init by me").unwrap();
        std::fs::write(m.app().join("mine"), "mine").unwrap();
        m.declare(&format!("strategy: {strategy}"));
        m.ok(&["apply", "--yes", "--on-conflict", "backup"]);
        assert_eq!(read(&m.app().join("init")), "init by cfgd");

        let printed = m.ok(&["profile", "update", "default", "--module=-tools", "--yes"]);
        assert!(!m.app().is_symlink(), "{printed}");
        assert_eq!(read(&m.app().join("init")), "init by me", "{printed}");
        assert_eq!(read(&m.app().join("mine")), "mine", "{printed}");
        m.assert_source_whole();
    }
}

#[test]
fn encryption_on_a_directory_says_it_needs_a_file() {
    each_owner(|m| {
        for backend in ["sops", "age"] {
            m.declare(
                &format!("strategy: Copy\n        encryption: {{backend: {backend}}}").replace(
                    "\n        ",
                    if m.by_module {
                        "\n      "
                    } else {
                        "\n        "
                    },
                ),
            );
            let (code, printed) = m.run(&["apply", "--yes"]);
            // A module's refused files are a row of the run, which goes on.
            assert_eq!(code != 0, !m.by_module, "{printed}");
            assert!(printed.contains("`encryption` needs a file"), "{printed}");
            assert!(gone(&m.app()));
        }
    });
}

/// The directory above the target is still the link an earlier entry made, so
/// the target and its source are one file.
#[test]
fn a_target_that_is_its_own_source_is_refused_and_nothing_is_deleted() {
    each_owner(|m| {
        for strategy in ["Copy", "Template", "Symlink", "Hardlink"] {
            for below in ["/init", "/lua"] {
                println!("{strategy} of tree{below}");
                m.deploy("Symlink");
                m.declare_at(below, &format!("strategy: {strategy}"));
                let app = cfgd_core::to_posix_string(m.app());
                for args in [&["apply", "--dry-run"][..], &["apply", "--yes"]] {
                    let (code, printed) = m.run(args);
                    // A module's refused files are a row of the run, which goes on.
                    assert_eq!(code != 0, !m.by_module, "{printed}");
                    let flat = printed.split_whitespace().collect::<Vec<_>>().join(" ");
                    assert!(flat.contains("is its own source"), "{printed}");
                    let named = ["~/app", &app].map(|link| format!("the link {link}, "));
                    assert!(named.iter().any(|n| flat.contains(n)), "{printed}");
                    m.assert_source_whole();
                    assert!(m.app().is_symlink());
                }
                let (code, printed) = m.run(&["verify", "--exit-code"]);
                assert_eq!(code, 5, "{printed}");
            }
        }
        unlink(&m.app());
        m.declare_at("/init", "strategy: Copy");
        m.ok(&["apply", "--yes"]);
        assert_eq!(read(&m.app().join("init")), "init by cfgd");
        m.assert_source_whole();
    });
}

#[test]
fn a_link_the_user_made_is_no_way_to_the_source_under_any_conflict_policy() {
    for by_module in [false, true] {
        for strategy in ["Copy", "Template", "Symlink", "Hardlink"] {
            for below in ["/init", "/lua"] {
                for policy in ["overwrite", "backup"] {
                    let m = Machine::new(by_module);
                    let tree = m.owner_dir().join("tree");
                    link(&tree, &m.app());
                    m.declare_at(below, &format!("strategy: {strategy}"));
                    let (_, printed) = m.run(&["apply", "--yes", "--on-conflict", policy]);
                    let case = format!("module {by_module}, {strategy} of {below}, {policy}");
                    assert!(printed.contains("is its own source"), "{case}: {printed}");
                    m.assert_source_whole();
                    assert!(!tree.join("init").is_symlink(), "{case}: {printed}");
                    let kept = std::fs::read_dir(&tree).unwrap().count();
                    assert_eq!(kept, 2, "{case}: {printed}");
                }
            }
        }
    }
}

/// Planning sees no link yet: the entry before this one makes it.
#[test]
fn a_link_made_earlier_in_the_run_is_no_way_to_the_source() {
    each_owner(|m| {
        let indent = if m.by_module { "    " } else { "      " };
        let app = cfgd_core::to_posix_string(m.app());
        m.declare(&format!(
            "strategy: Symlink\n{indent}- source: tree/init\n{indent}  target: {app}/init\n{indent}  strategy: Copy"
        ));
        let (code, printed) = m.run(&["apply", "--yes"]);
        assert_ne!(code, 0, "{printed}");
        assert!(printed.contains("is its own source"), "{printed}");
        m.assert_source_whole();
    });
}

/// A machine whose module `tools` deploys copies of `note` and `plain`.
fn machine_with_copied_files() -> Machine {
    let m = Machine::new(true);
    let home = cfgd_core::to_posix_string(m.root.path().join("home"));
    let files: String = ["note", "plain"]
        .iter()
        .map(|file| {
            std::fs::write(m.owner_dir().join(file), "by cfgd").unwrap();
            format!("    - source: {file}\n      target: {home}/{file}\n      strategy: Copy\n")
        })
        .collect();
    std::fs::write(
        m.owner_dir().join("module.yaml"),
        format!("apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tools\nspec:\n  files:\n{files}"),
    )
    .unwrap();
    m.profile("  modules: [tools]\n");
    m
}

impl Machine {
    fn profile(&self, spec: &str) {
        std::fs::write(
            self.config().join("profiles/default.yaml"),
            format!("apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec:\n{spec}"),
        )
        .unwrap();
    }

    fn home(&self, file: &str) -> PathBuf {
        self.root.path().join("home").join(file)
    }
}

#[test]
fn removing_a_module_leaves_a_file_edited_since_the_apply() {
    let m = machine_with_copied_files();
    std::fs::write(m.home("note"), "mine before").unwrap();
    m.ok(&["apply", "--yes", "--on-conflict", "backup"]);
    let copy = m.home("note.cfgd-backup");
    assert_eq!(read(&copy), "mine before");
    std::fs::write(m.home("note"), "my edit").unwrap();

    let printed = m.ok(&["profile", "update", "default", "--module=-tools", "--yes"]);
    assert_eq!(read(&m.home("note")), "my edit", "{printed}");
    assert_eq!(read(&copy), "mine before", "{printed}");
    assert!(gone(&m.home("plain")), "{printed}");
    assert!(printed.contains("Removed: ~/plain"), "{printed}");
    for row in [
        "~/note — modified since cfgd deployed it",
        "Left backup ~/note.cfgd-backup in place",
    ] {
        assert!(printed.contains(row), "{row}: {printed}");
    }
}

fn state(m: &Machine) -> cfgd_core::state::StateStore {
    cfgd_core::state::StateStore::open(&m.root.path().join("state/state.db")).unwrap()
}

/// The id of the newest apply.
fn last_apply(m: &Machine) -> i64 {
    state(m).last_apply().unwrap().unwrap().id
}

/// Deploy `content` as every file of `tools`.
fn apply_content(m: &Machine, content: &str) -> i64 {
    for file in ["note", "plain"] {
        std::fs::write(m.owner_dir().join(file), content).unwrap();
    }
    m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
    last_apply(m)
}

#[test]
fn what_a_rollback_put_back_is_not_taken_for_the_users_file() {
    for to_the_rollback in [false, true] {
        let m = machine_with_copied_files();
        std::fs::write(m.home("note"), "mine").unwrap();
        let first = apply_content(&m, "v1");
        apply_content(&m, "v2");
        m.ok(&["rollback", &first.to_string(), "--yes"]);
        assert_eq!(read(&m.home("note")), "v1");
        let rollback = last_apply(&m);
        apply_content(&m, "v3");
        if to_the_rollback {
            m.ok(&["rollback", &rollback.to_string(), "--yes"]);
            assert_eq!(read(&m.home("note")), "v1");
        }

        let printed = m.ok(&["profile", "update", "default", "--module=-tools", "--yes"]);
        assert_eq!(read(&m.home("note")), "mine", "{printed}");
        assert!(gone(&m.home("plain")), "{printed}");
    }
}

#[test]
fn a_file_whose_original_is_no_longer_known_is_left_and_named() {
    let m = machine_with_copied_files();
    std::fs::create_dir_all(m.root.path().join("state")).unwrap();
    // An apply that deployed `v1`, its record pruned by an earlier version.
    let note = cfgd_core::to_posix_fs_key(m.home("note"));
    let store = state(&m);
    let id = store
        .record_apply(
            "default",
            "hash",
            cfgd_core::state::ApplyStatus::Success,
            None,
        )
        .unwrap();
    let entry = store
        .journal_begin(id, 0, "files", "file", &note, None)
        .unwrap();
    store.journal_complete(entry, 0, None, None).unwrap();
    drop(store);
    std::fs::write(m.home("note"), "v1").unwrap();
    for content in ["v2", "v1", "v3"] {
        apply_content(&m, content);
    }

    let printed = m.ok(&["profile", "update", "default", "--module=-tools", "--yes"]);
    assert_eq!(read(&m.home("note")), "v3", "{printed}");
    for part in [
        "Left in place: ~/note",
        "~/note holds content cfgd deployed",
    ] {
        assert!(printed.contains(part), "{part}: {printed}");
    }
    assert!(gone(&m.home("plain")), "{printed}");
}

#[test]
fn what_a_rollback_gave_back_of_the_users_is_still_theirs() {
    let m = machine_with_copied_files();
    let module = m.owner_dir().join("module.yaml");
    let both = read(&module);
    let note = both.find("    - source: note").unwrap();
    let plain = both.find("    - source: plain").unwrap();
    // The first apply does not deploy `note`.
    std::fs::write(&module, format!("{}{}", &both[..note], &both[plain..])).unwrap();
    m.ok(&["apply", "--yes"]);
    let first = last_apply(&m);
    std::fs::write(m.home("note"), "mine").unwrap();
    std::fs::write(&module, &both).unwrap();
    m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
    std::fs::write(m.home("note"), "mine too").unwrap();
    m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
    assert_eq!(read(&m.home("note")), "by cfgd");

    m.ok(&["rollback", &first.to_string(), "--yes"]);
    assert_eq!(read(&m.home("note")), "mine");
    m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
    assert_eq!(read(&m.home("note")), "by cfgd");
    let printed = m.ok(&["profile", "update", "default", "--module=-tools", "--yes"]);
    assert_eq!(read(&m.home("note")), "mine", "{printed}");
}

#[test]
fn a_module_removal_that_fails_on_a_file_is_finished_by_the_next_one() {
    let m = machine_with_copied_files();
    m.ok(&["apply", "--yes"]);
    let record = |symlink_target: &str| {
        let store = state(&m);
        let id = store
            .record_apply("t", "t", cfgd_core::state::ApplyStatus::Success, None)
            .unwrap();
        let found = cfgd_core::FileState {
            content: Vec::new(),
            content_hash: String::new(),
            permissions: None,
            is_symlink: true,
            symlink_target: Some(symlink_target.into()),
            oversized: false,
        };
        let key = cfgd_core::to_posix_fs_key(m.home("note"));
        store.store_file_backup(id, &key, &found).unwrap();
    };
    // A link target longer than every system's limit (4096 bytes on Linux, 1024
    // on macOS, 32767 characters on Windows), so putting this one back fails
    // for every user, root included.
    record(&"x".repeat(40_000));
    let lock = lock_tools(&m);
    let remove = REMOVE;

    let (code, printed) = m.run(&remove);
    assert_ne!(code, 0, "{printed}");
    assert!(
        printed.contains("1 file could not be taken back"),
        "{printed}"
    );
    assert_eq!(read(&m.home("note")), "by cfgd", "{printed}");
    assert!(gone(&m.home("plain")), "{printed}");
    let profile = read(&m.config().join("profiles/default.yaml"));
    assert!(!profile.contains("tools"), "{profile}");
    // The next removal finds the copies beside a remote module's targets by it.
    assert!(read(&lock).contains("tools"), "{printed}");

    record("elsewhere");
    let printed = m.ok(&remove);
    let link = std::fs::read_link(m.home("note"));
    assert_eq!(link.unwrap(), Path::new("elsewhere"), "{printed}");
    assert!(!printed.contains("plain"), "{printed}");
    assert!(!read(&lock).contains("tools"), "{printed}");

    let printed = m.ok(&remove);
    assert!(
        printed.contains("'tools' not found in profile"),
        "{printed}"
    );
}

fn lock_tools(m: &Machine) -> PathBuf {
    let lock = m.config().join("modules.lock");
    std::fs::write(
        &lock,
        "modules:\n  - name: tools\n    url: https://example.invalid/x.git@v1\n    pinnedRef: v1\n    commit: deadbeef\n    integrity: sha256:0\n",
    )
    .unwrap();
    lock
}

#[test]
fn a_module_whose_files_all_stay_keeps_its_lock_entry() {
    let m = machine_with_copied_files();
    m.ok(&["apply", "--yes"]);
    let lock = lock_tools(&m);
    m.profile("  inherits: [absent]\n  modules: [tools]\n");
    let (_, printed) = m.run(&REMOVE);
    assert!(
        printed.contains("cannot tell what else declares them"),
        "{printed}"
    );
    assert!(read(&lock).contains("tools"), "{printed}");

    m.profile("  modules: []\n");
    let printed = m.ok(&REMOVE);
    assert!(gone(&m.home("note")), "{printed}");
    assert!(!read(&lock).contains("tools"), "{printed}");
}

#[test]
fn a_copy_that_was_not_put_back_is_by_the_next_removal() {
    let m = Machine::new(true);
    before_any_deploy(&m);
    std::fs::create_dir_all(m.app()).unwrap();
    std::fs::write(m.app().join("init"), "mine").unwrap();
    m.declare("strategy: Copy");
    m.ok(&["apply", "--yes", "--on-conflict", "backup"]);
    let lock = lock_tools(&m);
    std::fs::write(m.app().join("added"), "since").unwrap();

    let printed = m.ok(&REMOVE);
    assert!(
        printed.contains("Left backup ~/app.cfgd-backup in place"),
        "{printed}"
    );
    assert!(read(&lock).contains("tools"), "{printed}");

    std::fs::remove_dir_all(m.app()).unwrap();
    let printed = m.ok(&REMOVE);
    assert_eq!(read(&m.app().join("init")), "mine", "{printed}");
    assert!(gone(&m.home("app.cfgd-backup")), "{printed}");
    assert!(!read(&lock).contains("tools"), "{printed}");
}

/// Nothing can be renamed inside a directory its owner may not write; root may.
#[cfg(unix)]
#[test]
fn a_copy_that_fails_to_go_back_fails_the_removal_as_non_root() {
    if cfgd_core::is_root() {
        return;
    }
    let m = machine_with_copied_files();
    let lock = lock_tools(&m);
    let copy = m.home("note.cfgd-backup");
    std::fs::write(&copy, "mine").unwrap();
    let home = m.root.path().join("home");
    let set_mode = |mode| cfgd_core::set_file_permissions(&home, mode).unwrap();
    set_mode(0o555);

    let out = m.output(&[&["-o", "json"], &REMOVE[..]].concat());
    let (code, printed) = m.run(&REMOVE);
    set_mode(0o755);
    let error: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(1), "{error}");
    assert_eq!(error["error"], "files_not_removed", "{error}");
    let note = cfgd_core::to_posix_fs_key(m.home("note"));
    assert_eq!(error["files"], serde_json::json!([note]), "{error}");
    assert_eq!(code, 1, "{printed}");
    assert!(
        printed.contains("Left backup ~/note.cfgd-backup in place"),
        "{printed}"
    );
    assert_eq!(read(&copy), "mine", "{printed}");
    assert!(read(&lock).contains("tools"), "{printed}");

    let printed = m.ok(&REMOVE);
    assert_eq!(read(&m.home("note")), "mine", "{printed}");
    assert!(gone(&copy), "{printed}");
    assert!(!read(&lock).contains("tools"), "{printed}");
}

#[test]
fn a_locked_module_the_profile_no_longer_lists_can_be_removed() {
    let m = machine_with_copied_files();
    let lock = lock_tools(&m);
    m.profile("  modules: []\n");
    let printed = m.ok(&REMOVE);
    assert!(!read(&lock).contains("tools"), "{printed}");
}

#[test]
fn removing_a_module_leaves_a_file_the_profile_also_declares() {
    let m = machine_with_copied_files();
    m.ok(&["apply", "--yes"]);
    std::fs::write(m.config().join("plain"), "by cfgd").unwrap();
    let target = cfgd_core::to_posix_string(m.home("plain"));
    m.profile(&format!(
        "  modules: [tools]\n  files:\n    managed:\n      - source: plain\n        target: {target}\n        strategy: Copy\n"
    ));

    let remove = [&REMOVE[..], &["-o", "json"]].concat();
    let doc: serde_json::Value = serde_json::from_slice(&m.output(&remove).stdout).unwrap();
    assert_eq!(read(&m.home("plain")), "by cfgd", "{doc}");
    assert!(gone(&m.home("note")), "{doc}");
    assert_eq!(
        doc["keptFiles"],
        serde_json::json!([{
            "path": cfgd_core::to_posix_string(m.home("plain")),
            "reason": "another part of the config declares it",
        }]),
        "{doc}"
    );
}

#[test]
fn removing_a_module_leaves_every_file_when_the_rest_does_not_resolve() {
    let m = machine_with_copied_files();
    std::fs::write(m.home("plain"), "mine before").unwrap();
    m.ok(&["apply", "--yes"]);
    m.profile("  inherits: [absent]\n  modules: [tools]\n");
    std::fs::remove_file(m.home("plain")).unwrap();

    let (_, printed) = m.run(&["profile", "update", "default", "--module=-tools", "--yes"]);
    assert_eq!(read(&m.home("note")), "by cfgd", "{printed}");
    assert!(
        printed.contains("cannot tell what else declares them"),
        "{printed}"
    );
    assert_eq!(read(&m.home("plain")), "mine before", "{printed}");
}

#[test]
fn removing_a_module_takes_a_link_whose_source_changed_since_the_apply() {
    let m = machine_with_copied_files();
    let module = m.owner_dir().join("module.yaml");
    std::fs::write(&module, read(&module).replace("Copy", "Symlink")).unwrap();
    m.ok(&["apply", "--yes"]);
    assert!(m.home("note").is_symlink());
    std::fs::write(m.owner_dir().join("note"), "a newer version").unwrap();

    let printed = m.ok(&["profile", "update", "default", "--module=-tools", "--yes"]);
    assert!(gone(&m.home("note")), "{printed}");
    assert_eq!(read(&m.owner_dir().join("note")), "a newer version");
}

/// Where cfgd keeps what it deploys from, each holding a copy of `init`.
fn dirs_cfgd_reads(m: &Machine) -> Vec<PathBuf> {
    let cache = m.root.path().join("cache");
    let mut dirs = vec![m.owner_dir().join("tree")];
    for dir in ["modules/extra", "sources/extra"] {
        let dir = cache.join(dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("init"), "init by cfgd").unwrap();
        dirs.push(dir);
    }
    dirs
}

fn replace_with_link(at: &Path, to: &Path) {
    std::fs::remove_dir_all(at).unwrap();
    link(to, at);
}

const REMOVE: [&str; 5] = ["profile", "update", "default", "--module=-tools", "--yes"];

#[test]
fn removing_a_module_deletes_nothing_cfgd_deploys_from() {
    for nth in 0..3 {
        let m = Machine::new(true);
        m.declare_at("/init", "strategy: Copy");
        m.ok(&["apply", "--yes"]);
        let dir = &dirs_cfgd_reads(&m)[nth];
        replace_with_link(&m.app(), dir);

        let (code, printed) = m.run(&REMOVE);
        assert_eq!(read(&dir.join("init")), "init by cfgd", "{printed}");
        assert_ne!(code, 0, "{printed}");
        assert!(printed.contains("Replace the link"), "{printed}");

        // Once the link is gone, the removal can be finished.
        unlink(&m.app());
        std::fs::create_dir(m.app()).unwrap();
        std::fs::write(m.app().join("init"), "init by cfgd").unwrap();
        let printed = m.ok(&REMOVE);
        assert!(gone(&m.app().join("init")), "{printed}");
    }
}

#[test]
fn a_rollback_deletes_nothing_cfgd_deploys_from() {
    each_owner(|m| {
        before_any_deploy(&m);
        m.declare_at("/init", "strategy: Copy");
        m.ok(&["apply", "--yes"]);
        for dir in dirs_cfgd_reads(&m) {
            match m.app().is_symlink() {
                true => unlink(&m.app()),
                false => std::fs::remove_dir_all(m.app()).unwrap(),
            }
            link(&dir, &m.app());
            let (code, printed) = m.run(&["rollback", "1", "--yes"]);
            assert_eq!(read(&dir.join("init")), "init by cfgd", "{printed}");
            assert_ne!(code, 0, "{printed}");
            assert!(printed.contains("Replace the link"), "{printed}");
        }
    });
}

#[test]
fn a_file_deployed_through_a_link_into_the_config_directory_is_taken_back() {
    // `config` is a repository that holds the real `app` directory as well.
    let linked = |by_module| {
        let m = Machine::new(by_module);
        let real = m.config().join("dotfiles/app");
        std::fs::create_dir_all(&real).unwrap();
        link(&real, &m.app());
        std::fs::write(real.join("init"), "mine").unwrap();
        before_any_deploy(&m);
        m.declare_at("/init", "strategy: Copy");
        m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
        assert_eq!(read(&real.join("init")), "init by cfgd");
        (m, real)
    };
    for by_module in [false, true] {
        let (m, real) = linked(by_module);
        let printed = m.ok(&["rollback", "1", "--yes"]);
        assert_eq!(read(&real.join("init")), "mine", "{printed}");
        m.assert_source_whole();
    }
    let (m, real) = linked(true);
    let printed = m.ok(&REMOVE);
    assert_eq!(read(&real.join("init")), "mine", "{printed}");
    m.assert_source_whole();
}

#[test]
fn the_original_beside_a_file_is_not_moved_into_a_directory_cfgd_deploys_from() {
    let m = Machine::new(true);
    std::fs::create_dir_all(m.app()).unwrap();
    std::fs::write(m.app().join("init"), "mine").unwrap();
    m.declare_at("/init", "strategy: Copy");
    m.ok(&["apply", "--yes", "--on-conflict", "backup"]);
    let tree = m.owner_dir().join("tree");
    std::fs::write(tree.join("init.cfgd-backup"), "mine").unwrap();
    replace_with_link(&m.app(), &tree);

    let (code, printed) = m.run(&REMOVE);
    assert_eq!(read(&tree.join("init")), "init by cfgd", "{printed}");
    assert_ne!(code, 0, "{printed}");
}

#[test]
fn a_rollback_removes_a_file_a_later_apply_created() {
    each_owner(|m| {
        before_any_deploy(&m);
        for strategy in ["Copy", "Symlink", "Hardlink", "Template"] {
            m.declare_at("/init", &format!("strategy: {strategy}"));
            m.ok(&["apply", "--yes"]);
            assert_eq!(read(&m.app().join("init")), "init by cfgd");
            let printed = m.ok(&["rollback", "1", "--yes"]);
            assert!(gone(&m.app().join("init")), "{strategy}: {printed}");
            m.assert_source_whole();
        }
    });
}

#[test]
fn a_module_removal_refused_for_a_file_of_unknown_origin_keeps_its_record() {
    let m = Machine::new(true);
    m.declare_at("/init", "strategy: Copy");
    m.ok(&["apply", "--yes"]);
    let db = rusqlite::Connection::open(m.root.path().join("state/state.db")).unwrap();
    assert_ne!(db.execute("DELETE FROM delivery_limits", []).unwrap(), 0);
    // Nor of the layer that delivered it, which would tell.
    assert_ne!(db.execute("DELETE FROM managed_resources", []).unwrap(), 0);
    let moved = m.root.path().join("home/moved");
    std::fs::rename(m.app(), &moved).unwrap();
    link(&moved, &m.app());

    for _ in 0..2 {
        let (code, printed) = m.run(&REMOVE);
        assert_ne!(code, 0, "{printed}");
        assert!(printed.contains("no record of what delivered"), "{printed}");
        assert_eq!(read(&moved.join("init")), "init by cfgd", "{printed}");
    }

    unlink(&m.app());
    std::fs::rename(&moved, m.app()).unwrap();
    let printed = m.ok(&REMOVE);
    assert!(gone(&m.app().join("init")), "{printed}");
}

/// The state an earlier version left: the file is recorded for its module, what
/// limits it is not.
#[test]
fn a_module_file_with_no_recorded_limits_goes_with_its_module() {
    let m = Machine::new(true);
    m.declare_at("/init", "strategy: Copy");
    m.ok(&["apply", "--yes"]);
    let db = rusqlite::Connection::open(m.root.path().join("state/state.db")).unwrap();
    assert_ne!(db.execute("DELETE FROM delivery_limits", []).unwrap(), 0);
    let moved = m.home("moved");
    std::fs::rename(m.app(), &moved).unwrap();
    link(&moved, &m.app());

    let printed = m.ok(&REMOVE);
    assert!(gone(&moved.join("init")), "{printed}");
}

#[test]
fn an_original_the_config_deployed_too_is_put_back() {
    let m = machine_with_copied_files();
    let module = m.owner_dir().join("module.yaml");
    let both = read(&module);
    let note = both.find("    - source: note").unwrap();
    let plain = both.find("    - source: plain").unwrap();
    // The module is applied before it has `note`.
    std::fs::write(&module, format!("{}{}", &both[..note], &both[plain..])).unwrap();
    m.ok(&["apply", "--yes"]);
    std::fs::write(&module, &both).unwrap();
    std::fs::write(m.home("note"), "mine").unwrap();
    for content in ["v1", "mine", "v2"] {
        apply_content(&m, content);
    }

    let printed = m.ok(&["profile", "update", "default", "--module=-tools", "--yes"]);
    assert_eq!(read(&m.home("note")), "mine", "{printed}");
    assert!(gone(&m.home("plain")), "{printed}");
}

/// A machine whose profile or module deploys `entry` to `<home>/conf`.
fn machine_with_conf(by_module: bool, entry: &str) -> Machine {
    let m = Machine::new(by_module);
    m.declare_conf(entry);
    m
}

impl Machine {
    fn declare_conf(&self, entry: &str) {
        let target = cfgd_core::to_posix_string(self.home("conf"));
        let entry = format!("- {{target: '{target}', {entry}}}\n");
        if !self.by_module {
            return self.profile(&format!("  files:\n    managed:\n      {entry}"));
        }
        std::fs::write(
            self.owner_dir().join("module.yaml"),
            format!("apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tools\nspec:\n  files:\n    {entry}"),
        )
        .unwrap();
        self.profile("  modules: [tools]\n");
    }
}

const PATCH: &str = "strategy: Patch, patch: {format: Ini, ensure: {from: cfgd}}";

#[test]
fn a_patch_made_through_a_link_is_rolled_back_through_it() {
    for (by_module, original) in [(false, "from = me\n"), (true, "from = me\n"), (true, "")] {
        let m = machine_with_conf(by_module, PATCH);
        let real = m.home("dotfiles/conf");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::write(&real, original).unwrap();
        link("dotfiles/conf", &m.home("conf"));
        before_any_deploy(&m);
        let before = last_apply(&m);
        m.declare_conf(PATCH);
        m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
        let patched = last_apply(&m);
        assert!(read(&real).contains("cfgd"), "{by_module}");

        let printed = m.ok(&["rollback", &before.to_string(), "--yes"]);
        assert!(m.home("conf").is_symlink(), "{by_module}: {printed}");
        assert_eq!(read(&real), original, "{by_module}: {printed}");

        // What the rollback replaced is kept too.
        std::fs::write(&real, "from = later\n").unwrap();
        m.ok(&["rollback", &patched.to_string(), "--yes"]);
        let rolled_back = last_apply(&m);
        assert!(read(&real).contains("cfgd"), "{by_module}");
        let recorded = state(&m).get_apply_backups(rolled_back).unwrap();
        assert!(
            recorded.iter().any(|bk| bk.content == b"from = later\n"),
            "{by_module}"
        );
    }
}

#[test]
fn a_rollback_putting_a_link_back_keeps_what_was_written_behind_it_since() {
    for (by_module, linked) in [(false, false), (false, true), (true, false), (true, true)] {
        let m = machine_with_conf(by_module, PATCH);
        let (conf, real) = (m.home("conf"), m.home("dotfiles/conf"));
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::write(&real, "from = me\n").unwrap();
        link("dotfiles/conf", &conf);
        before_any_deploy(&m);
        let before = last_apply(&m).to_string();
        m.declare_conf(PATCH);
        m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);

        // The user's own file, or a link to another one, where the link was.
        std::fs::remove_file(&conf).unwrap();
        std::fs::write(m.home("another"), "from = other\n").unwrap();
        match linked {
            true => link("another", &conf),
            false => std::fs::write(&conf, "from = other\n").unwrap(),
        }
        std::fs::write(&real, "from = later\n").unwrap();
        let (code, printed) = m.run(&["rollback", &before, "--yes"]);
        assert_eq!(read(&real), "from = later\n", "{printed}");
        assert_eq!(read(&conf), "from = other\n", "{printed}");
        assert_eq!(code, 7, "{printed}");
        assert!(printed.contains("~/dotfiles/conf"), "{printed}");

        // With the link there, what is behind it is recorded and replaced.
        std::fs::remove_file(&conf).unwrap();
        link("dotfiles/conf", &conf);
        m.ok(&["rollback", &before, "--yes"]);
        assert_eq!(read(&real), "from = me\n");
        let recorded = state(&m).get_apply_backups(last_apply(&m)).unwrap();
        assert!(recorded.iter().any(|bk| bk.content == b"from = later\n"));
    }
}

/// A temp directory is itself reached through a link on macOS and by a short
/// name on Windows, so there every home here has two spellings.
#[test]
fn a_file_under_a_home_reached_through_a_link_is_named_from_the_home() {
    let m = machine_with_conf(false, PATCH);
    let (home, real_home) = (m.home(""), m.root.path().join("volume"));
    std::fs::rename(&home, &real_home).unwrap();
    link(&real_home, &m.root.path().join("home"));
    let (conf, real) = (m.home("conf"), m.home("dotfiles/conf"));
    std::fs::create_dir_all(real.parent().unwrap()).unwrap();
    std::fs::write(&real, "from = me\n").unwrap();
    link("dotfiles/conf", &conf);
    before_any_deploy(&m);
    let before = last_apply(&m).to_string();
    m.declare_conf(PATCH);
    m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
    std::fs::remove_file(&conf).unwrap();
    std::fs::write(&real, "from = later\n").unwrap();

    let (_, printed) = m.run(&["rollback", &before, "--yes"]);
    assert!(
        printed.contains("it was a link to ~/dotfiles/conf"),
        "{printed}"
    );
}

#[test]
fn a_rollback_putting_a_link_back_undoes_the_patch_behind_it() {
    let m = machine_with_conf(false, PATCH);
    let (conf, real) = (m.home("conf"), m.home("dotfiles/conf"));
    std::fs::create_dir_all(real.parent().unwrap()).unwrap();
    std::fs::write(&real, "from = me\n").unwrap();
    link("dotfiles/conf", &conf);
    before_any_deploy(&m);
    let before = last_apply(&m).to_string();
    m.declare_conf(PATCH);
    m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
    std::fs::remove_file(&conf).unwrap();
    std::fs::write(&conf, "mine").unwrap();

    let printed = m.ok(&["rollback", &before, "--yes"]);
    assert!(conf.is_symlink(), "{printed}");
    assert_eq!(read(&real), "from = me\n", "{printed}");
}

/// Make the store one that a version with `migrations` of them left.
fn upgrade_from(m: &Machine, migrations: i64) {
    let db = rusqlite::Connection::open(m.root.path().join("state/state.db")).unwrap();
    db.execute_batch("ALTER TABLE managed_resources DROP COLUMN module; DROP TABLE written_files;")
        .unwrap();
    db.execute("UPDATE schema_version SET version = ?1", [migrations])
        .unwrap();
}

#[test]
fn a_patch_through_the_users_link_into_the_config_directory_is_undone() {
    for by_module in [false, true] {
        let m = machine_with_conf(by_module, PATCH);
        before_any_deploy(&m);
        let before = last_apply(&m);
        let real = m.config().join("mine");
        let original = "from = me\n";
        std::fs::write(&real, original).unwrap();
        link(&real, &m.home("conf"));
        m.declare_conf(PATCH);
        let patch = || {
            let printed = m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
            assert!(read(&real).contains("cfgd"), "{by_module}: {printed}");
        };
        patch();

        let printed = m.ok(&["rollback", &before.to_string(), "--yes"]);
        assert!(m.home("conf").is_symlink(), "{by_module}: {printed}");
        assert_eq!(read(&real), original, "{by_module}: {printed}");
        if by_module {
            patch();
            let printed = m.ok(&REMOVE);
            assert_eq!(read(&real), original, "{printed}");
        }
    }
}

#[test]
fn a_patch_over_a_dangling_link_is_rolled_back_to_the_link() {
    for by_module in [false, true] {
        let m = machine_with_conf(by_module, PATCH);
        link("nowhere", &m.home("conf"));
        before_any_deploy(&m);
        let before = last_apply(&m);
        m.declare_conf(PATCH);
        m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
        assert!(!m.home("conf").is_symlink(), "{by_module}");

        let printed = m.ok(&["rollback", &before.to_string(), "--yes"]);
        let link = std::fs::read_link(m.home("conf")).expect(&printed);
        assert_eq!(link, Path::new("nowhere"), "{by_module}");
    }
}

#[test]
fn a_rollback_to_a_linked_file_leaves_the_content_of_the_source() {
    for (by_module, older) in [(false, false), (true, false), (true, true)] {
        let m = machine_with_conf(by_module, "source: conf, strategy: Symlink");
        let source = m.owner_dir().join("conf");
        std::fs::write(&source, "v1").unwrap();
        m.ok(&["apply", "--yes"]);
        let linked = last_apply(&m);
        if older {
            record_as_older(&m, linked);
        }
        m.declare_conf("source: conf, strategy: Copy");
        m.ok(&["apply", "--yes"]);
        std::fs::write(&source, "v2").unwrap();

        let printed = m.ok(&["rollback", &linked.to_string(), "--yes"]);
        assert!(m.home("conf").is_symlink(), "{by_module}: {printed}");
        assert_eq!(read(&source), "v2", "{by_module}: {printed}");
        assert_eq!(
            printed.contains("links to as it is"),
            older,
            "{by_module}: {printed}"
        );
    }
}

/// Record the link apply `id` deployed at `<home>/conf` as an older version did,
/// with the content of the file it leads to.
fn record_as_older(m: &Machine, id: i64) {
    let key = cfgd_core::to_posix_fs_key(m.home("conf"));
    let found = cfgd_core::capture_file_resolved_state(&m.home("conf"));
    rusqlite::Connection::open(m.root.path().join("state/state.db"))
        .unwrap()
        .execute("DELETE FROM file_backups WHERE was_symlink = 1", [])
        .unwrap();
    state(m)
        .store_file_backup(id, &key, &found.unwrap().unwrap())
        .unwrap();
    upgrade_from(m, 35);
}

#[test]
fn undoing_a_rollback_leaves_the_content_of_the_source() {
    for (by_module, older) in [(false, true), (true, true), (false, false), (true, false)] {
        let m = machine_with_conf(by_module, PATCH);
        let source = m.owner_dir().join("conf");
        if older {
            m.declare_conf("source: conf, strategy: Symlink");
            std::fs::write(&source, "v1").unwrap();
            m.ok(&["apply", "--yes"]);
            record_as_older(&m, last_apply(&m));
        } else {
            // Patched through a link of the user's, which a later apply replaced.
            std::fs::write(m.home("mine"), "from = me\n").unwrap();
            link("mine", &m.home("conf"));
            m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
        }
        let first = last_apply(&m);
        if older {
            before_any_deploy(&m);
        } else {
            m.declare_conf("source: conf, strategy: Symlink");
            std::fs::write(&source, "v1").unwrap();
            m.ok(&["apply", "--yes"]);
            assert_eq!(read(&m.home("conf")), "v1");
        }
        let second = last_apply(&m);

        m.ok(&["rollback", &first.to_string(), "--yes"]);
        std::fs::write(&source, "v2").unwrap();
        let printed = m.ok(&["rollback", &second.to_string(), "--yes"]);
        assert_eq!(read(&source), "v2", "{by_module} {older}: {printed}");
        assert_eq!(read(&m.home("conf")), "v2", "{by_module} {older}");
    }
}

#[test]
fn a_patch_an_older_version_made_through_the_users_link_is_undone() {
    for by_module in [false, true] {
        let m = machine_with_conf(by_module, PATCH);
        let real = m.config().join("mine");
        std::fs::write(&real, "from = me\n").unwrap();
        link(&real, &m.home("conf"));
        m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
        let patched = last_apply(&m);
        // The older version recorded the link alone ahead of the write, and the
        // link with the content after it.
        rusqlite::Connection::open(m.root.path().join("state/state.db"))
            .unwrap()
            .execute_batch(
                "DELETE FROM delivery_limits;
                 UPDATE file_backups SET content = x'', content_hash = ''
                  WHERE id = (SELECT MIN(id) FROM file_backups WHERE was_symlink = 1);",
            )
            .unwrap();
        upgrade_from(&m, 35);
        std::fs::write(&real, "from = later\n").unwrap();

        let printed = m.ok(&["rollback", &patched.to_string(), "--yes"]);
        assert!(m.home("conf").is_symlink(), "{by_module}: {printed}");
        assert!(read(&real).contains("cfgd"), "{by_module}: {printed}");
    }
}

#[test]
fn a_patch_an_older_version_made_is_undone_after_a_module_took_the_file_over() {
    let mut m = machine_with_conf(false, PATCH);
    let real = m.config().join("mine");
    std::fs::write(&real, "from = me\n").unwrap();
    link(&real, &m.home("conf"));
    m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
    let patched = last_apply(&m);
    rusqlite::Connection::open(m.root.path().join("state/state.db"))
        .unwrap()
        .execute_batch(
            "UPDATE file_backups SET content = x'', content_hash = ''
              WHERE id = (SELECT MIN(id) FROM file_backups WHERE was_symlink = 1);",
        )
        .unwrap();
    m.by_module = true;
    std::fs::create_dir_all(m.owner_dir()).unwrap();
    m.declare_conf(PATCH);
    m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
    let moved = rusqlite::Connection::open(m.root.path().join("state/state.db")).unwrap();
    assert_ne!(
        moved
            .execute("UPDATE module_file_manifest SET strategy = 'Copy'", [])
            .unwrap(),
        0
    );
    upgrade_from(&m, 35);
    std::fs::write(&real, "from = later\n").unwrap();

    let printed = m.ok(&["rollback", &patched.to_string(), "--yes"]);
    assert!(read(&real).contains("cfgd"), "{printed}");
}

#[cfg(unix)]
#[test]
fn a_copy_replaces_a_link_to_a_file_with_the_same_content() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &Path| path.metadata().unwrap().permissions().mode() & 0o777;
    for (by_module, linked_mode) in [(false, 0o644), (false, 0o640), (true, 0o644)] {
        let m = machine_with_conf(
            by_module,
            "source: conf, strategy: Copy, permissions: '640'",
        );
        std::fs::write(m.owner_dir().join("conf"), "same").unwrap();
        let other = m.home("other");
        std::fs::write(&other, "same").unwrap();
        std::fs::set_permissions(&other, PermissionsExt::from_mode(linked_mode)).unwrap();
        link(&other, &m.home("conf"));

        let printed = m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
        assert!(!m.home("conf").is_symlink(), "{by_module}: {printed}");
        assert_eq!(read(&m.home("conf")), "same");
        assert_eq!(mode(&m.home("conf")), 0o640, "{by_module}: {printed}");
        assert_eq!(mode(&other), linked_mode, "{by_module}: {printed}");
        m.assert_converged();

        std::fs::remove_file(m.home("conf")).unwrap();
        link(&other, &m.home("conf"));
        let (code, printed) = m.run(&["verify", "--exit-code"]);
        assert_ne!(code, 0, "{by_module}: {printed}");
        if !by_module {
            assert!(printed.contains("linked to another file"), "{printed}");
        }
        m.ok(&["apply", "--yes"]);
        assert!(!m.home("conf").is_symlink(), "{by_module}");
        m.assert_converged();
    }
}

#[test]
fn a_rollback_that_cannot_record_its_result_is_not_left_in_progress() {
    let m = machine_with_conf(false, "source: conf, strategy: Copy");
    let source = m.owner_dir().join("conf");
    std::fs::write(&source, "v1").unwrap();
    m.ok(&["apply", "--yes"]);
    let first = last_apply(&m);
    std::fs::write(&source, "v2").unwrap();
    m.ok(&["apply", "--yes"]);
    let db = rusqlite::Connection::open(m.root.path().join("state/state.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER full BEFORE INSERT ON file_backups
         WHEN EXISTS (SELECT 1 FROM file_backups
                      WHERE apply_id = NEW.apply_id AND file_path = NEW.file_path)
         BEGIN SELECT RAISE(ABORT, 'disk full'); END",
    )
    .unwrap();

    let (code, printed) = m.run(&["rollback", &first.to_string(), "--yes"]);
    assert_ne!(code, 0, "{printed}");
    assert_eq!(read(&m.home("conf")), "v1");
    let status = state(&m).last_apply().unwrap().unwrap().status;
    assert_eq!(status, cfgd_core::state::ApplyStatus::Partial, "{printed}");
}

#[test]
fn a_directory_whose_file_cannot_be_recorded_is_not_replaced_by_a_link() {
    let big = |byte: u8| vec![byte; 11 * 1024 * 1024];
    each_owner(|m| {
        std::fs::write(m.owner_dir().join("tree/big"), big(b'c')).unwrap();
        m.deploy("Copy");
        // One the source still holds loses nothing.
        m.deploy("Symlink");
        assert!(m.app().is_symlink());

        m.deploy("Copy");
        std::fs::write(m.app().join("big"), big(b'm')).unwrap();
        m.declare("strategy: Symlink");
        let (code, printed) = m.run(&["apply", "--yes"]);
        assert_ne!(code, 0, "{printed}");
        assert!(printed.contains("cannot be recorded"), "{printed}");
        assert!(!m.app().is_symlink(), "{printed}");
        assert_eq!(std::fs::read(m.app().join("big")).unwrap(), big(b'm'));
        assert_eq!(read(&m.app().join("lua/a")), "a by cfgd");
    });
}

#[test]
fn a_directory_whose_records_cannot_be_stored_is_not_copied_over() {
    each_owner(|m| {
        before_any_deploy(&m);
        std::fs::create_dir_all(m.app()).unwrap();
        std::fs::write(m.app().join("lua"), "mine").unwrap();
        let db = rusqlite::Connection::open(m.root.path().join("state/state.db")).unwrap();
        db.execute_batch(
            "CREATE TRIGGER full BEFORE INSERT ON file_backups
             BEGIN SELECT RAISE(ABORT, 'disk full'); END",
        )
        .unwrap();
        m.declare("strategy: Copy");
        let (code, printed) = m.run(&["apply", "--yes", "--on-conflict", "overwrite"]);
        assert_eq!(code, 7, "{printed}");
        assert!(printed.contains("disk full"), "{printed}");
        assert_eq!(read(&m.app().join("lua")), "mine", "{printed}");
        assert!(gone(&m.app().join("init")), "{printed}");
    });
}

#[test]
fn a_file_too_large_to_record_is_not_copied_over() {
    let mine = vec![b'm'; 11 * 1024 * 1024];
    each_owner(|m| {
        before_any_deploy(&m);
        std::fs::create_dir_all(m.app()).unwrap();
        std::fs::write(m.app().join("init"), &mine).unwrap();
        m.declare("strategy: Copy");
        let (code, printed) = m.run(&["apply", "--yes", "--on-conflict", "overwrite"]);
        assert_ne!(code, 0, "{printed}");
        let refusal = "app/init cannot be recorded for a rollback (it is over 10 MB)";
        assert!(printed.contains(refusal), "{printed}");
        assert_eq!(std::fs::read(m.app().join("init")).unwrap(), mine);
        assert!(gone(&m.app().join("lua")), "{printed}");

        std::fs::rename(m.app().join("init"), m.home("elsewhere")).unwrap();
        m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
        assert_eq!(read(&m.app().join("init")), "init by cfgd");

        // One the source holds as well loses nothing to the copy.
        std::fs::write(m.owner_dir().join("tree/init"), &mine).unwrap();
        std::fs::rename(m.home("elsewhere"), m.app().join("init")).unwrap();
        std::fs::write(m.app().join("lua/a"), "edited").unwrap();
        m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
        assert_eq!(read(&m.app().join("lua/a")), "a by cfgd");
    });
}

#[test]
fn an_original_too_large_to_record_is_named_when_its_directory_goes() {
    for json in [false, true] {
        let m = Machine::new(true);
        before_any_deploy(&m);
        std::fs::create_dir_all(m.app()).unwrap();
        std::fs::write(m.app().join("init"), vec![b'm'; 11 * 1024 * 1024]).unwrap();
        m.declare("strategy: Copy");
        m.ok(&["apply", "--yes", "--on-conflict", "backup"]);
        std::fs::remove_dir_all(m.home("app.cfgd-backup")).unwrap();

        if json {
            let out = m.output(&[&REMOVE[..], &["-o", "json"]].concat());
            let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(
                doc["keptFiles"],
                serde_json::json!([{
                    "path": cfgd_core::to_posix_string(m.app().join("init")),
                    "reason": "the file it replaced was too large to record",
                }]),
                "{doc}"
            );
        } else {
            let (_, printed) = m.run(&REMOVE);
            let row = "app/init in place: the file it replaced was too large to record";
            assert!(printed.contains(row), "{printed}");
        }
        assert!(gone(&m.app().join("lua")));
    }
}

#[test]
fn a_file_added_since_keeps_a_directory_and_the_copy_beside_it() {
    let m = Machine::new(true);
    before_any_deploy(&m);
    std::fs::create_dir_all(m.app()).unwrap();
    std::fs::write(m.app().join("init"), "mine").unwrap();
    m.declare("strategy: Copy");
    m.ok(&["apply", "--yes", "--on-conflict", "backup"]);
    std::fs::write(m.app().join("added"), "since").unwrap();

    let (_, printed) = m.run(&REMOVE);
    assert_eq!(read(&m.app().join("init")), "mine", "{printed}");
    assert_eq!(read(&m.app().join("added")), "since", "{printed}");
    assert_eq!(read(&m.home("app.cfgd-backup/init")), "mine", "{printed}");
}

#[test]
fn an_original_too_large_to_record_comes_back_from_the_copy_beside_its_directory() {
    let mine = vec![b'm'; 11 * 1024 * 1024];
    let m = Machine::new(true);
    before_any_deploy(&m);
    std::fs::create_dir_all(m.app()).unwrap();
    std::fs::write(m.app().join("init"), &mine).unwrap();
    std::fs::write(m.app().join("notes"), "my notes").unwrap();
    m.declare("strategy: Copy");
    m.ok(&["apply", "--yes", "--on-conflict", "backup"]);
    assert_eq!(read(&m.app().join("init")), "init by cfgd");

    let out = m.output(&[&REMOVE[..], &["-o", "json"]].concat());
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["keptFiles"], serde_json::json!([]), "{doc}");
    assert_eq!(std::fs::read(m.app().join("init")).unwrap(), mine);
    assert_eq!(read(&m.app().join("notes")), "my notes");
    assert!(gone(&m.app().join("lua")));
    assert!(gone(&m.home("app.cfgd-backup")));
}

const BIG: usize = 11 * 1024 * 1024;

const REFUSED_BIG: &str = "it cannot be recorded for a rollback (it is over 10 MB)";

#[test]
fn a_single_file_too_large_to_record_is_not_replaced() {
    for by_module in [false, true] {
        for entry in [
            "source: conf, strategy: Copy",
            "source: conf, strategy: Symlink",
            PATCH,
        ] {
            let m = machine_with_conf(by_module, entry);
            std::fs::write(m.owner_dir().join("conf"), "by cfgd").unwrap();
            let mut mine = b"from = me\n".to_vec();
            mine.resize(BIG, b'\n');
            std::fs::write(m.home("conf"), &mine).unwrap();

            let (code, printed) = m.run(&["apply", "--yes", "--on-conflict", "overwrite"]);
            assert_eq!(code, 7, "{by_module} {entry}: {printed}");
            assert!(printed.contains("home/conf stays as it is"), "{printed}");
            assert!(printed.contains(REFUSED_BIG), "{printed}");
            assert!(!m.home("conf").is_symlink(), "{printed}");
            assert!(std::fs::read(m.home("conf")).unwrap() == mine, "{printed}");

            std::fs::rename(m.home("conf"), m.home("elsewhere")).unwrap();
            m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
            assert!(read(&m.home("conf")).contains("cfgd"));
        }
    }
}

#[test]
fn a_rollback_fails_over_an_original_too_large_to_record_until_it_is_back() {
    let m = machine_with_copied_files();
    before_any_deploy(&m);
    std::fs::write(m.home("note"), vec![b'm'; BIG]).unwrap();
    m.profile("  modules: [tools]\n");
    m.ok(&["apply", "--yes", "--on-conflict", "backup"]);

    let (code, printed) = m.run(&["rollback", "1", "--yes"]);
    assert_eq!(code, 7, "{printed}");
    let row = "note in place: the file it replaced was too large to record";
    assert!(printed.contains(row), "{printed}");
    assert!(printed.contains("1 path not rolled back"), "{printed}");
    assert_eq!(read(&m.home("note")), "by cfgd");
    assert!(gone(&m.home("plain")), "{printed}");

    std::fs::rename(m.home("note.cfgd-backup"), m.home("note")).unwrap();
    m.ok(&["rollback", "1", "--yes"]);
}

#[test]
fn a_rollback_does_not_replace_a_file_too_large_to_record() {
    let m = machine_with_copied_files();
    before_any_deploy(&m);
    std::fs::write(m.home("plain"), "my plain").unwrap();
    m.profile("  modules: [tools]\n");
    m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
    let mine = vec![b'm'; BIG];
    std::fs::write(m.home("note"), &mine).unwrap();
    std::fs::write(m.home("plain"), &mine).unwrap();

    let (code, printed) = m.run(&["rollback", "1", "--yes"]);
    assert_eq!(code, 7, "{printed}");
    assert!(printed.contains(REFUSED_BIG), "{printed}");
    assert!(printed.contains("2 paths not rolled back"), "{printed}");
    assert!(std::fs::read(m.home("note")).unwrap() == mine, "{printed}");
    assert!(std::fs::read(m.home("plain")).unwrap() == mine, "{printed}");

    std::fs::remove_file(m.home("note")).unwrap();
    std::fs::remove_file(m.home("plain")).unwrap();
    m.ok(&["rollback", "1", "--yes"]);
    assert_eq!(read(&m.home("plain")), "my plain");
}

#[test]
fn a_link_put_back_without_its_large_content_is_not_said_to_be_left() {
    for remove in [false, true] {
        let m = machine_with_copied_files();
        before_any_deploy(&m);
        std::fs::write(m.home("mine"), vec![b'm'; BIG]).unwrap();
        link("mine", &m.home("note"));
        m.profile("  modules: [tools]\n");
        m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
        // An older version recorded the link with the hash of what it led to.
        rusqlite::Connection::open(m.root.path().join("state/state.db"))
            .unwrap()
            .execute(
                "UPDATE file_backups SET oversized = 1, content_hash = 'large'
                  WHERE was_symlink = 1",
                [],
            )
            .unwrap();

        let args: &[&str] = if remove {
            &REMOVE
        } else {
            &["rollback", "1", "--yes"]
        };
        let (code, printed) = m.run(args);
        assert_eq!(code, if remove { 0 } else { 7 }, "{printed}");
        assert!(m.home("note").is_symlink(), "{printed}");
        assert!(!printed.contains("note in place"), "{printed}");
        assert!(!printed.contains("Left in place"), "{printed}");
        assert!(printed.contains("too large to record"), "{printed}");
    }
}

#[test]
fn a_large_file_cfgd_deployed_is_updated_and_removed_as_any_other() {
    each_owner(|m| {
        let source = m.owner_dir().join("tree/init");
        std::fs::write(&source, vec![b'a'; BIG]).unwrap();
        m.deploy("Copy");
        std::fs::write(m.owner_dir().join("tree/lua/a"), "changed").unwrap();
        m.ok(&["apply", "--yes"]);
        // The large file is as the first apply left it.
        m.ok(&["rollback", "1", "--yes"]);
        assert_eq!(read(&m.app().join("lua/a")), "a by cfgd");

        std::fs::write(&source, vec![b'b'; BIG]).unwrap();
        m.ok(&["apply", "--yes"]);
        assert_eq!(
            std::fs::read(m.app().join("init")).unwrap(),
            vec![b'b'; BIG]
        );
        if m.by_module {
            let printed = m.ok(&REMOVE);
            assert!(gone(&m.app()), "{printed}");
        }
    });
}

#[test]
fn a_large_single_file_cfgd_deployed_goes_with_its_module() {
    let m = machine_with_copied_files();
    std::fs::write(m.owner_dir().join("note"), vec![b'a'; BIG]).unwrap();
    m.ok(&["apply", "--yes"]);
    let printed = m.ok(&REMOVE);
    assert!(gone(&m.home("note")), "{printed}");
}

/// Leave the store holding what 0.13.1 recorded of a file over 10 MB: no hash in
/// a backup, and none for a file of the profile.
fn record_large_as_0_13_1(m: &Machine) {
    let db = rusqlite::Connection::open(m.root.path().join("state/state.db")).unwrap();
    db.execute(
        "UPDATE file_backups SET content_hash = '' WHERE oversized = 1",
        [],
    )
    .unwrap();
    db.execute("UPDATE managed_resources SET last_hash = NULL", [])
        .unwrap();
}

#[test]
fn a_large_single_file_cfgd_deployed_is_updated() {
    for by_module in [false, true] {
        for older in [false, true] {
            // Deployed small first, deployed large, or found as the source has it.
            for first in ["small", "large", "converged"] {
                let case = format!("{by_module} {older} {first}");
                let m = machine_with_conf(by_module, "source: conf, strategy: Copy");
                let source = m.owner_dir().join("conf");
                if first == "small" {
                    std::fs::write(&source, "small").unwrap();
                    m.ok(&["apply", "--yes"]);
                }
                std::fs::write(&source, vec![b'a'; BIG]).unwrap();
                if first == "converged" {
                    std::fs::write(m.home("conf"), vec![b'a'; BIG]).unwrap();
                }
                m.ok(&["apply", "--yes"]);
                if older {
                    record_large_as_0_13_1(&m);
                }

                std::fs::write(&source, vec![b'b'; BIG]).unwrap();
                let printed = m.ok(&["apply", "--yes"]);
                assert!(
                    std::fs::read(m.home("conf")).unwrap() == vec![b'b'; BIG],
                    "{case}: {printed}"
                );
                // A file nothing says cfgd left there may hold an edit.
                let copy = m.home("conf.cfgd-backup");
                let unrecorded = !by_module && (older || first == "converged");
                assert_eq!(!gone(&copy), unrecorded, "{case}: {printed}");
                if unrecorded {
                    assert!(std::fs::read(&copy).unwrap() == vec![b'a'; BIG], "{case}");
                    assert!(printed.contains("backed up to"), "{case}: {printed}");
                    std::fs::remove_file(&copy).unwrap();
                }

                // What this version wrote it knows again.
                std::fs::write(&source, "small again").unwrap();
                let printed = m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
                assert_eq!(read(&m.home("conf")), "small again", "{case}: {printed}");
                assert!(gone(&copy), "{case}: {printed}");
            }
        }
    }
}

#[test]
fn a_large_file_edited_since_the_deploy_is_not_replaced() {
    for by_module in [false, true] {
        let m = machine_with_conf(by_module, "source: conf, strategy: Copy");
        std::fs::write(m.owner_dir().join("conf"), vec![b'a'; BIG]).unwrap();
        m.ok(&["apply", "--yes"]);
        std::fs::write(m.home("conf"), vec![b'm'; BIG]).unwrap();
        let (code, printed) = m.run(&["apply", "--yes", "--on-conflict", "overwrite"]);
        assert_eq!(code, 7, "{printed}");
        assert!(printed.contains(REFUSED_BIG), "{printed}");
        assert!(std::fs::read(m.home("conf")).unwrap() == vec![b'm'; BIG]);
    }
}

#[test]
fn a_directory_holding_a_large_file_an_older_version_copied_is_updated() {
    each_owner(|m| {
        let source = m.owner_dir().join("tree/init");
        std::fs::write(&source, vec![b'a'; BIG]).unwrap();
        m.deploy("Copy");
        rusqlite::Connection::open(m.root.path().join("state/state.db"))
            .unwrap()
            .execute("DELETE FROM file_backups", [])
            .unwrap();
        record_large_as_0_13_1(&m);

        // The large file is the one the source holds, so nothing is copied aside.
        std::fs::write(m.owner_dir().join("tree/lua/a"), "changed").unwrap();
        m.ok(&["apply", "--yes"]);
        assert!(gone(&m.home("app.cfgd-backup")));
        record_large_as_0_13_1(&m);

        std::fs::write(&source, vec![b'b'; BIG]).unwrap();
        let printed = m.ok(&["apply", "--yes"]);
        assert!(std::fs::read(m.app().join("init")).unwrap() == vec![b'b'; BIG]);
        let copy = m.home("app.cfgd-backup/init");
        assert!(std::fs::read(copy).expect(&printed) == vec![b'a'; BIG]);
    });
}

#[test]
fn a_module_refused_partway_names_what_it_wrote_first() {
    let m = machine_with_copied_files();
    std::fs::write(m.home("plain"), vec![b'm'; BIG]).unwrap();
    let args = ["apply", "--yes", "--on-conflict", "overwrite"];
    let (code, printed) = m.run(&args);
    assert_eq!(code, 7, "{printed}");
    assert_eq!(read(&m.home("note")), "by cfgd");
    let row = printed.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(row.contains("already written: "), "{printed}");
    assert!(row.contains("home/note"), "{printed}");

    // `note` holds what it should, so the second run wrote nothing.
    let (code, printed) = m.run(&args);
    assert_eq!(code, 7, "{printed}");
    assert!(!printed.contains("already written"), "{printed}");
}

const EDITED_BIG: &str = "it cannot be recorded for a rollback (it is over 10 MB); \
     cfgd edits this file in place, so make it readable and 10 MB or smaller, then run the \
     command again";

fn on_one_line(printed: &str) -> String {
    printed.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn a_file_too_large_to_edit_is_patched_once_it_is_made_smaller() {
    for by_module in [false, true] {
        let m = machine_with_conf(by_module, PATCH);
        let mut mine = b"from = me\n".to_vec();
        mine.resize(BIG, b'\n');
        std::fs::write(m.home("conf"), &mine).unwrap();
        for policy in ["overwrite", "backup"] {
            let (code, printed) = m.run(&["apply", "--yes", "--on-conflict", policy]);
            assert_eq!(code, 7, "{by_module} {policy}: {printed}");
            assert!(on_one_line(&printed).contains(EDITED_BIG), "{printed}");
            assert!(!printed.contains("move it elsewhere"), "{printed}");
        }

        std::fs::write(m.home("conf"), "from = me\nkept = yes\n").unwrap();
        m.ok(&["apply", "--yes"]);
        let conf = read(&m.home("conf"));
        assert!(conf.contains("cfgd") && conf.contains("kept"), "{conf}");
    }
}

/// A machine whose config no longer declares the file 0.13.1 patched through a
/// link of the user's, and the apply before that patch.
fn patched_by_0_13_1_and_dropped(by_module: bool) -> (Machine, String) {
    let m = machine_with_conf(by_module, PATCH);
    let real = m.home("dotfiles/conf");
    std::fs::create_dir_all(real.parent().unwrap()).unwrap();
    std::fs::write(&real, "from = me\n").unwrap();
    link("dotfiles/conf", &m.home("conf"));
    before_any_deploy(&m);
    let before = last_apply(&m).to_string();
    m.declare_conf(PATCH);
    m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
    assert!(read(&real).contains("cfgd"));
    match by_module {
        // The module stays, declaring another file.
        true => {
            std::fs::write(m.owner_dir().join("other"), "other").unwrap();
            let other = cfgd_core::to_posix_string(m.home("module-other"));
            std::fs::write(
                m.owner_dir().join("module.yaml"),
                format!("apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tools\nspec:\n  files:\n    - {{source: other, target: '{other}', strategy: Copy}}\n"),
            )
            .unwrap();
            m.ok(&["apply", "--yes", "--phase", "files"]);
        }
        false => before_any_deploy(&m),
    }
    rusqlite::Connection::open(m.root.path().join("state/state.db"))
        .unwrap()
        .execute_batch(
            "DELETE FROM delivery_limits;
             DELETE FROM module_file_manifest WHERE file_path LIKE '%/conf';",
        )
        .unwrap();
    upgrade_from(&m, 35);
    (m, before)
}

#[test]
fn a_file_dropped_before_the_upgrade_is_rolled_back_where_no_source_was_ever_added() {
    for by_module in [false, true] {
        let (m, before) = patched_by_0_13_1_and_dropped(by_module);
        let printed = m.ok(&["rollback", &before, "--yes"]);
        assert!(m.home("conf").is_symlink(), "{by_module}: {printed}");
        let real = read(&m.home("dotfiles/conf"));
        assert_eq!(real, "from = me\n", "{by_module}: {printed}");
    }
}

#[test]
fn a_file_dropped_before_the_upgrade_stays_where_a_source_may_have_written_it() {
    for trace in [
        "INSERT INTO config_sources (name, origin_url) VALUES ('acme', 'u')",
        "INSERT INTO config_sources (name, origin_url) VALUES ('acme', 'u');
         DELETE FROM config_sources",
        "INSERT INTO source_config_hashes VALUES ('acme', 'h', 'now')",
        "INSERT INTO managed_resources (resource_type, resource_id, source)
         VALUES ('package', 'brew/jq', 'acme')",
    ] {
        let (m, before) = patched_by_0_13_1_and_dropped(true);
        rusqlite::Connection::open(m.root.path().join("state/state.db"))
            .unwrap()
            .execute_batch(trace)
            .unwrap();
        let (code, printed) = m.run(&["rollback", &before, "--yes"]);
        assert_eq!(code, 7, "{trace}: {printed}");
        let row = on_one_line(&printed);
        assert!(row.contains("no record of what wrote through it"), "{row}");
        assert!(read(&m.home("dotfiles/conf")).contains("cfgd"), "{trace}");
    }
}

#[test]
fn a_removal_putting_a_link_back_keeps_what_was_written_behind_it_since() {
    let m = machine_with_conf(true, PATCH);
    let (conf, real) = (m.home("conf"), m.home("dotfiles/conf"));
    std::fs::create_dir_all(real.parent().unwrap()).unwrap();
    std::fs::write(&real, "from = me\n").unwrap();
    link("dotfiles/conf", &conf);
    m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
    // The link gone, the content cfgd wrote stands in its place.
    let deployed = read(&real);
    std::fs::remove_file(&conf).unwrap();
    std::fs::write(&conf, &deployed).unwrap();
    std::fs::write(&real, "from = later\n").unwrap();

    let (code, printed) = m.run(&REMOVE);
    assert_eq!(read(&real), "from = later\n", "{printed}");
    assert_eq!(read(&conf), deployed, "{printed}");
    assert_ne!(code, 0, "{printed}");
    let row = on_one_line(&printed);
    assert!(row.contains("content cfgd has no record of"), "{row}");
    assert!(row.contains("~/dotfiles/conf"), "{row}");

    // What the refusal names: the link made again.
    std::fs::remove_file(&conf).unwrap();
    link("dotfiles/conf", &conf);
    let printed = m.ok(&REMOVE);
    assert!(conf.is_symlink(), "{printed}");
    assert_eq!(read(&real), "from = later\n", "{printed}");
}

/// What `cfgd status` and the plan say of files taken out of `files:`.
impl Machine {
    /// Declare each `(name, strategy)` as a file of its own going to
    /// `<home>/<name>`, by the profile or by the module, and nothing else.
    fn declare_files(&self, entries: &[(&str, &str)]) {
        let home = cfgd_core::to_posix_string(self.root.path().join("home"));
        let pad = if self.by_module { "" } else { "  " };
        let list: String = entries
            .iter()
            .map(|(name, strategy)| {
                let source = self.owner_dir().join(name);
                if !source.exists() {
                    std::fs::write(source, format!("{name} by cfgd")).unwrap();
                }
                format!(
                    "{pad}    - source: {name}\n{pad}      target: {home}/{name}\n{pad}      strategy: {strategy}\n"
                )
            })
            .collect();
        if self.by_module {
            let files = if list.is_empty() {
                "  files: []\n".to_string()
            } else {
                format!("  files:\n{list}")
            };
            std::fs::write(
                self.owner_dir().join("module.yaml"),
                format!("apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tools\nspec:\n{files}"),
            )
            .unwrap();
            self.profile("  modules: [tools]\n");
        } else if list.is_empty() {
            self.profile("  files:\n    managed: []\n");
        } else {
            self.profile(&format!("  files:\n    managed:\n{list}"));
        }
    }

    /// The paths cfgd still has a record of having deployed.
    fn recorded(&self) -> Vec<String> {
        let store = state(self);
        let rows = store.managed_resources().unwrap().into_iter();
        let mut paths: Vec<String> = rows
            .filter(|row| row.resource_type == "file")
            .map(|row| row.resource_id)
            .chain((store.module_file_manifest().unwrap().into_iter()).map(|file| file.file_path))
            .collect();
        paths.sort();
        paths
    }

    fn assert_forgotten(&self, name: &str) {
        let path = cfgd_core::to_posix_fs_key(self.home(name));
        let recorded = self.recorded();
        assert!(!recorded.contains(&path), "{recorded:?}");
        let status = self.ok(&["status"]);
        assert!(!status.contains(&format!("~/{name}")), "{status}");
    }
}

#[test]
fn an_entry_taken_out_of_the_config_takes_its_file_back() {
    each_owner(|m| {
        for strategy in ["Copy", "Symlink", "Hardlink", "Template"] {
            println!("{strategy}");
            m.declare_files(&[("note", strategy), ("plain", "Copy")]);
            m.ok(&["apply", "--yes"]);
            assert_eq!(read(&m.home("note")), "note by cfgd");

            m.declare_files(&[("plain", "Copy")]);
            let plan = m.ok(&["plan"]);
            assert!(plan.contains("delete ~/note"), "{plan}");
            assert!(!gone(&m.home("note")));
            // A run that sees part of the config takes nothing back.
            for scoped in [&["--phase", "files"][..], &["--skip", "packages"]] {
                let plan = m.ok(&[&["plan"], scoped].concat());
                assert!(!plan.contains("delete"), "{plan}");
                m.ok(&[&["apply", "--yes"], scoped].concat());
                assert!(!gone(&m.home("note")), "{scoped:?}");
            }

            let printed = m.ok(&["apply", "--yes"]);
            assert!(printed.contains("delete ~/note"), "{printed}");
            assert!(gone(&m.home("note")), "{printed}");
            assert_eq!(read(&m.home("plain")), "plain by cfgd");
            assert_eq!(read(&m.owner_dir().join("note")), "note by cfgd");
            m.assert_forgotten("note");
            m.assert_converged();
        }
        if m.by_module {
            m.declare_files(&[("note", "Copy"), ("plain", "Copy")]);
            m.ok(&["apply", "--yes"]);
            assert!(m.ok(&["status"]).contains("(2 files)"));
            m.declare_files(&[("plain", "Copy")]);
            m.ok(&["apply", "--yes"]);
            let status = m.ok(&["status"]);
            assert!(status.contains("(1 file)"), "{status}");
        }
        m.declare_files(&[]);
        m.ok(&["apply", "--yes"]);
        assert!(gone(&m.home("plain")));
        m.assert_forgotten("plain");
        m.assert_converged();
    });
}

#[test]
fn a_saved_plan_takes_back_what_it_listed() {
    each_owner(|m| {
        m.declare_files(&[("note", "Copy")]);
        m.ok(&["apply", "--yes"]);
        m.declare_files(&[]);
        let out = m.output(&["plan", "-o", "json"]);
        let plan = m.root.path().join("plan.json");
        std::fs::write(&plan, out.stdout).unwrap();
        m.ok(&["apply", "--yes", "--plan", plan.to_str().unwrap()]);
        assert!(gone(&m.home("note")));
        m.assert_forgotten("note");
    });
}

/// The source of a file usually goes with its entry.
#[test]
fn an_entry_taken_out_with_its_source_takes_its_file_back() {
    each_owner(|m| {
        for strategy in ["Copy", "Symlink", "Hardlink"] {
            m.declare_files(&[("note", strategy)]);
            m.ok(&["apply", "--yes"]);
            m.declare_files(&[]);
            std::fs::remove_file(m.owner_dir().join("note")).unwrap();
            m.ok(&["apply", "--yes"]);
            assert!(gone(&m.home("note")), "{strategy}");
            m.assert_forgotten("note");
        }
    });
}

#[test]
fn a_file_that_is_already_gone_leaves_no_record_behind() {
    each_owner(|m| {
        m.declare_files(&[("note", "Copy"), ("plain", "Copy")]);
        m.ok(&["apply", "--yes"]);
        std::fs::remove_file(m.home("note")).unwrap();
        m.declare_files(&[("plain", "Copy")]);
        let plan = m.ok(&["plan"]);
        assert!(!plan.contains("delete"), "{plan}");
        m.ok(&["apply", "--yes"]);
        m.assert_forgotten("note");
    });
}

/// A `private` source is absent on some machines, and its entry stays declared.
#[test]
fn a_private_file_without_its_source_is_not_taken_back() {
    each_owner(|m| {
        let home = cfgd_core::to_posix_string(m.home("note"));
        let entry = format!("- {{source: note, target: '{home}', strategy: Copy, private: true}}");
        std::fs::write(m.owner_dir().join("note"), "note by cfgd").unwrap();
        if m.by_module {
            std::fs::write(
                m.owner_dir().join("module.yaml"),
                format!("apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tools\nspec:\n  files:\n    {entry}\n"),
            )
            .unwrap();
            m.profile("  modules: [tools]\n");
        } else {
            m.profile(&format!("  files:\n    managed:\n      {entry}\n"));
        }
        m.ok(&["apply", "--yes"]);
        std::fs::remove_file(m.owner_dir().join("note")).unwrap();
        let printed = m.ok(&["apply", "--yes"]);
        assert!(!printed.contains("delete"), "{printed}");
        assert_eq!(read(&m.home("note")), "note by cfgd");
        assert!(!m.recorded().is_empty());
    });
}

/// An earlier version kept no record of what delivered a file, and a directory
/// the user made where cfgd had a link is theirs.
#[test]
fn what_cfgd_cannot_tell_is_its_own_is_kept_and_named() {
    each_owner(|m| {
        for users_dir in [false, true] {
            m.declare_files(&[("note", "Symlink")]);
            m.ok(&["apply", "--yes"]);
            m.declare_files(&[]);
            if users_dir {
                std::fs::remove_file(m.home("note")).unwrap();
                std::fs::create_dir(m.home("note")).unwrap();
                std::fs::write(m.home("note/mine"), "mine").unwrap();
            } else {
                rusqlite::Connection::open(m.root.path().join("state/state.db"))
                    .unwrap()
                    .execute("DELETE FROM delivery_limits", [])
                    .unwrap();
            }
            let printed = m.ok(&["apply", "--yes"]);
            assert!(printed.contains("~/note: cfgd has no record"), "{printed}");
            assert!(!gone(&m.home("note")));
            if users_dir {
                assert_eq!(read(&m.home("note/mine")), "mine");
                std::fs::remove_dir_all(m.home("note")).unwrap();
            } else {
                std::fs::remove_file(m.home("note")).unwrap();
            }
            m.assert_converged();
            m.assert_forgotten("note");
        }
    });
}

/// The module writes its other file in a run that takes nothing back, which
/// must not cost the record of the entry that is gone.
#[test]
fn a_run_of_one_module_keeps_the_record_of_an_entry_taken_out() {
    let m = Machine::new(true);
    m.declare_files(&[("note", "Copy"), ("plain", "Copy")]);
    m.ok(&["apply", "--yes"]);
    m.declare_files(&[("plain", "Copy")]);
    std::fs::write(m.owner_dir().join("plain"), "plain again").unwrap();
    m.ok(&["apply", "--yes", "--module", "tools"]);
    assert_eq!(read(&m.home("plain")), "plain again");
    assert_eq!(read(&m.home("note")), "note by cfgd");

    m.ok(&["apply", "--yes"]);
    assert!(gone(&m.home("note")));
    m.assert_forgotten("note");
}

#[test]
fn a_directory_taken_out_of_the_config_leaves_the_users_files() {
    each_owner(|m| {
        for (strategy, users) in [("Copy", true), ("Copy", false), ("Symlink", false)] {
            m.declare(&format!("strategy: {strategy}"));
            m.ok(&["apply", "--yes"]);
            if users {
                std::fs::write(m.app().join("lua/mine"), "mine").unwrap();
                std::fs::write(m.app().join("init"), "my edit").unwrap();
            }
            m.declare_files(&[]);
            let plan = m.ok(&["plan"]);
            assert!(plan.contains("delete ~/app"), "{plan}");
            let printed = m.ok(&["apply", "--yes"]);
            m.assert_source_whole();
            m.assert_forgotten("app");
            m.assert_converged();
            if !users {
                assert!(gone(&m.app()), "{printed}");
                continue;
            }
            assert!(gone(&m.app().join("lua/a")), "{printed}");
            assert_eq!(read(&m.app().join("lua/mine")), "mine", "{printed}");
            assert_eq!(read(&m.app().join("init")), "my edit", "{printed}");
            for named in ["~/app/lua/mine", "~/app/init"] {
                assert!(printed.contains(named), "{named}: {printed}");
            }
            assert!(plan.contains("~/app/init"), "{plan}");
            std::fs::remove_dir_all(m.app()).unwrap();
        }
    });
}

#[test]
fn a_file_edited_since_its_entry_was_taken_out_is_kept_and_named_once() {
    each_owner(|m| {
        std::fs::write(m.home("note"), "mine before").unwrap();
        m.declare_files(&[("note", "Copy")]);
        m.ok(&["apply", "--yes", "--on-conflict", "backup"]);
        std::fs::write(m.home("note"), "my edit").unwrap();

        m.declare_files(&[]);
        let named = "~/note: modified since cfgd deployed it";
        let plan = m.ok(&["plan"]);
        assert!(plan.contains(named), "{plan}");
        let printed = m.ok(&["apply", "--yes"]);
        assert!(printed.contains(named), "{printed}");
        assert_eq!(read(&m.home("note")), "my edit");
        assert_eq!(read(&m.home("note.cfgd-backup")), "mine before");
        m.assert_forgotten("note");
        m.assert_converged();
    });
}

#[test]
fn an_entry_taken_out_of_the_config_gives_back_what_it_replaced() {
    each_owner(|m| {
        for policy in ["backup", "overwrite"] {
            std::fs::write(m.home("note"), "mine").unwrap();
            m.declare_files(&[("note", "Copy")]);
            m.ok(&["apply", "--yes", "--on-conflict", policy]);
            assert_eq!(read(&m.home("note")), "note by cfgd");
            assert_eq!(gone(&m.home("note.cfgd-backup")), policy == "overwrite");

            m.declare_files(&[]);
            let printed = m.ok(&["apply", "--yes"]);
            assert_eq!(read(&m.home("note")), "mine", "{policy}: {printed}");
            assert!(gone(&m.home("note.cfgd-backup")), "{policy}: {printed}");
            m.assert_forgotten("note");
            m.assert_converged();
        }
    });
}

/// `preApply` runs once the plan is made.
#[cfg(unix)]
#[test]
fn what_replaced_a_file_after_the_plan_stays() {
    each_owner(|m| {
        for (replace, now) in [("printf mine > {}", "mine"), ("ln -sf absent {}", "absent")] {
            m.declare_files(&[("note", "Copy")]);
            m.ok(&["apply", "--yes", "--on-conflict", "overwrite"]);
            m.declare_files(&[]);
            let profile = m.config().join("profiles/default.yaml");
            let run = replace.replace("{}", &m.home("note").display().to_string());
            let spec = format!("{}  scripts:\n    preApply: [\"{run}\"]\n", read(&profile));
            std::fs::write(&profile, spec).unwrap();

            let (code, printed) = m.run(&["apply", "--yes"]);
            assert_eq!(code, 7, "{replace}: {printed}");
            assert!(
                printed.contains("after the plan was made, so it stays"),
                "{replace}: {printed}"
            );
            match m.home("note").is_symlink() {
                true => assert_eq!(std::fs::read_link(m.home("note")).unwrap(), Path::new(now)),
                false => assert_eq!(read(&m.home("note")), now, "{replace}: {printed}"),
            }
            std::fs::remove_file(m.home("note")).unwrap();
        }
    });
}

#[test]
fn an_original_that_cannot_go_back_is_named_with_every_file_that_stays() {
    each_owner(|m| {
        before_any_deploy(&m);
        std::fs::create_dir_all(m.app()).unwrap();
        std::fs::write(m.app().join("init"), vec![b'm'; BIG]).unwrap();
        m.declare("strategy: Copy");
        m.ok(&["apply", "--yes", "--on-conflict", "backup"]);
        std::fs::write(m.app().join("extra"), "mine").unwrap();
        m.declare_files(&[]);

        let printed = m.ok(&["apply", "--yes"]);
        for part in [
            "the original at ~/app.cfgd-backup was not put back: ~/app holds files",
            "left ~/app/init: the file it replaced was too large to record",
        ] {
            assert!(printed.contains(part), "{part}: {printed}");
        }
        assert_eq!(read(&m.app().join("extra")), "mine");
        assert!(!gone(&m.home("app.cfgd-backup")));
    });
}

/// The first copy beside a target is of the file cfgd replaced first, and a later
/// one may have replaced another.
#[test]
fn an_entry_declared_again_gives_back_what_it_replaced_last() {
    for (by_module, by_command) in [(false, false), (true, false), (true, true)] {
        for policy in ["backup", "overwrite"] {
            for last in [Some("my edit"), Some("mine before"), None] {
                let case = format!("{by_module} {by_command} {policy} {last:?}");
                println!("{case}");
                let m = Machine::new(by_module);
                std::fs::write(m.home("note"), "mine before").unwrap();
                m.declare_files(&[("note", "Copy")]);
                m.ok(&["apply", "--yes", "--on-conflict", "backup"]);
                std::fs::write(m.home("note"), "my edit").unwrap();
                m.declare_files(&[]);
                m.ok(&["apply", "--yes"]);
                assert_eq!(read(&m.home("note")), "my edit", "{case}");
                match last {
                    Some(last) => std::fs::write(m.home("note"), last).unwrap(),
                    None => std::fs::remove_file(m.home("note")).unwrap(),
                }

                m.declare_files(&[("note", "Copy")]);
                m.ok(&["apply", "--yes", "--on-conflict", policy]);
                assert_eq!(read(&m.home("note")), "note by cfgd", "{case}");
                let printed = if by_command {
                    m.ok(&REMOVE)
                } else {
                    m.declare_files(&[]);
                    m.ok(&["apply", "--yes"])
                };
                match last {
                    Some(last) => assert_eq!(read(&m.home("note")), last, "{case}: {printed}"),
                    None => assert!(gone(&m.home("note")), "{case}: {printed}"),
                }
                let copy = m.home("note.cfgd-backup");
                let named = printed.lines().any(|line| {
                    line.contains("~/note.cfgd-backup")
                        && line.contains("does not hold what cfgd last replaced there")
                });
                if last == Some("mine before") {
                    assert!(gone(&copy) && !named, "{case}: {printed}");
                } else {
                    assert_eq!(read(&copy), "mine before", "{case}: {printed}");
                    assert!(named, "{case}: {printed}");
                }
                m.assert_converged();
            }
        }
    }
}

#[test]
fn a_directory_declared_again_gives_back_the_files_it_replaced_last() {
    each_owner(|m| {
        for policy in ["backup", "overwrite"] {
            println!("{policy}");
            std::fs::create_dir_all(m.app()).unwrap();
            std::fs::write(m.app().join("init"), "mine before").unwrap();
            std::fs::write(m.app().join("mine"), "mine").unwrap();
            m.declare("strategy: Symlink");
            m.ok(&["apply", "--yes", "--on-conflict", "backup"]);
            assert!(m.app().is_symlink());
            unlink(&m.app());
            std::fs::create_dir(m.app()).unwrap();
            std::fs::write(m.app().join("init"), "my edit").unwrap();
            m.declare_files(&[]);
            m.ok(&["apply", "--yes"]);
            assert_eq!(read(&m.app().join("init")), "my edit");

            m.declare("strategy: Symlink");
            m.ok(&["apply", "--yes", "--on-conflict", policy]);
            assert!(m.app().is_symlink());
            m.declare_files(&[]);
            let printed = m.ok(&["apply", "--yes"]);
            assert_eq!(read(&m.app().join("init")), "my edit", "{printed}");
            let copy = m.root.path().join("home/app.cfgd-backup");
            assert_eq!(read(&copy.join("init")), "mine before", "{printed}");
            assert!(printed.contains("left ~/app.cfgd-backup: "), "{printed}");
            m.assert_source_whole();
            m.assert_converged();
            for dir in [m.app(), copy] {
                std::fs::remove_dir_all(dir).unwrap();
            }
        }
    });
    // The second apply replaced nothing, so nothing comes back.
    each_owner(|m| {
        std::fs::create_dir_all(m.app()).unwrap();
        std::fs::write(m.app().join("init"), "mine before").unwrap();
        m.declare("strategy: Symlink");
        m.ok(&["apply", "--yes", "--on-conflict", "backup"]);
        unlink(&m.app());
        m.declare_files(&[]);
        m.ok(&["apply", "--yes"]);
        assert!(gone(&m.app()));

        m.declare("strategy: Symlink");
        m.ok(&["apply", "--yes"]);
        assert!(m.app().is_symlink());
        m.declare_files(&[]);
        let printed = m.ok(&["apply", "--yes"]);
        assert!(gone(&m.app()), "{printed}");
        let copy = m.root.path().join("home/app.cfgd-backup");
        assert_eq!(read(&copy.join("init")), "mine before", "{printed}");
        assert!(printed.contains("left ~/app.cfgd-backup: "), "{printed}");
        m.assert_source_whole();
        m.assert_converged();
    });
}

/// Turning the copy into a link takes a directory of cfgd's own away.
#[test]
fn a_link_replaced_by_a_copied_directory_comes_back_after_a_strategy_change() {
    each_owner(|m| {
        for policy in ["backup", "overwrite"] {
            println!("{policy}");
            let theirs = m.root.path().join("home/theirs");
            std::fs::create_dir_all(&theirs).unwrap();
            link("theirs", &m.app());
            m.declare("strategy: Copy");
            m.ok(&["apply", "--yes", "--on-conflict", policy]);
            assert!(!m.app().is_symlink());
            m.deploy("Symlink");
            m.declare_files(&[]);
            let printed = m.ok(&["apply", "--yes"]);
            let leads_to = std::fs::read_link(m.app()).unwrap_or_else(|e| panic!("{e}: {printed}"));
            assert_eq!(leads_to, Path::new("theirs"), "{printed}");
            m.assert_source_whole();
            m.assert_converged();
            unlink(&m.app());
        }
    });
}

#[test]
fn a_rollback_undoes_the_removal_of_an_entry_taken_out() {
    each_owner(|m| {
        for dir in [false, true] {
            match dir {
                true => m.declare("strategy: Copy"),
                false => m.declare_files(&[("note", "Copy")]),
            }
            m.ok(&["apply", "--yes"]);
            let deployed = last_apply(&m).to_string();
            m.declare_files(&[]);
            m.ok(&["apply", "--yes"]);
            assert!(gone(&m.home("note")) && gone(&m.app()));

            m.ok(&["rollback", &deployed, "--yes"]);
            match dir {
                true => assert_eq!(read(&m.app().join("lua/a")), "a by cfgd"),
                false => assert_eq!(read(&m.home("note")), "note by cfgd"),
            }
            // Nothing declares it and cfgd took it back once already.
            m.assert_converged();
            match dir {
                true => std::fs::remove_dir_all(m.app()).unwrap(),
                false => std::fs::remove_file(m.home("note")).unwrap(),
            }
        }
    });
}

#[test]
fn a_file_another_part_of_the_config_took_over_is_not_taken_back() {
    let m = Machine::new(true);
    m.declare_files(&[("note", "Copy")]);
    m.ok(&["apply", "--yes"]);
    std::fs::write(m.config().join("note"), "note by cfgd").unwrap();
    let home = cfgd_core::to_posix_string(m.home("note"));
    m.declare_files(&[]);
    m.profile(&format!(
        "  modules: [tools]\n  files:\n    managed:\n      - source: note\n        target: {home}\n        strategy: Copy\n"
    ));
    let printed = m.ok(&["apply", "--yes"]);
    assert!(!printed.contains("delete"), "{printed}");
    assert_eq!(read(&m.home("note")), "note by cfgd");
    m.assert_converged();
}

#[test]
fn a_module_taken_off_the_list_by_hand_takes_its_files_back() {
    let m = Machine::new(true);
    std::fs::write(m.home("note"), "mine").unwrap();
    m.declare_files(&[("note", "Copy"), ("plain", "Copy"), ("edited", "Copy")]);
    m.ok(&["apply", "--yes", "--on-conflict", "backup"]);
    std::fs::write(m.home("edited"), "my edit").unwrap();

    m.profile("  modules: []\n");
    let plan = m.ok(&["plan"]);
    for row in [
        "delete ~/note",
        "delete ~/plain",
        "~/edited: modified since",
    ] {
        assert!(plan.contains(row), "{row}: {plan}");
    }
    m.ok(&["apply", "--yes", "--phase", "files"]);
    assert_eq!(read(&m.home("plain")), "plain by cfgd");

    let printed = m.ok(&["apply", "--yes"]);
    assert_eq!(read(&m.home("note")), "mine", "{printed}");
    assert!(gone(&m.home("plain")), "{printed}");
    assert_eq!(read(&m.home("edited")), "my edit", "{printed}");
    assert!(printed.contains("~/edited: modified since"), "{printed}");
    for name in ["note", "plain", "edited"] {
        m.assert_forgotten(name);
    }
    let store = state(&m);
    assert!(store.module_state_by_name("tools").unwrap().is_none());
    let rows = store.managed_resources().unwrap();
    assert!(!rows.iter().any(|row| row.resource_type == "module"));
    m.assert_converged();
}

/// The entry goes with the last file, once nothing else needs the module. One no
/// apply ever put here is another machine's, or waits to be listed.
#[test]
fn a_module_taken_off_the_list_by_hand_gives_up_its_lock_entry() {
    let withdrawn = |before: Option<&str>, others: &dyn Fn(&Machine)| {
        let m = Machine::new(true);
        if let Some(before) = before {
            std::fs::write(m.home("note"), before).unwrap();
        }
        m.declare_files(&[("note", "Copy")]);
        m.ok(&["apply", "--yes"]);
        m.profile("  modules: []\n");
        let lock = lock_tools(&m);
        let added = read(&lock)
            + &read(&lock)
                .replace("tools", "added")
                .replace("modules:\n", "");
        std::fs::write(&lock, added).unwrap();
        // An unreadable module may depend on anything, so give this one a document.
        std::fs::create_dir_all(m.config().join("modules/added")).unwrap();
        std::fs::write(
            m.config().join("modules/added/module.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: added\nspec: {}\n",
        )
        .unwrap();
        others(&m);
        let printed = m.ok(&["apply", "--yes"]);
        println!("{printed}");
        assert!(gone(&m.home("note")), "{printed}");
        assert!(read(&lock).contains("added"), "{printed}");
        let store = state(&m);
        assert!(store.module_state_by_name("tools").unwrap().is_none());
        m.assert_converged();
        (m, lock, printed)
    };

    let (_m, lock, printed) = withdrawn(None, &|_| {});
    assert!(
        printed.contains("Removed 'tools' from modules.lock"),
        "{printed}"
    );
    assert!(!read(&lock).contains("tools"), "{printed}");

    let (_m, lock, printed) = withdrawn(None, &|m| {
        std::fs::write(
            m.config().join("profiles/work.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: work\nspec:\n  modules: [tools]\n",
        )
        .unwrap();
    });
    assert!(
        printed.contains("Kept 'tools' in modules.lock: still listed by work"),
        "{printed}"
    );
    assert!(read(&lock).contains("tools"), "{printed}");

    // A removal finds the copy through the entry.
    let (m, lock, printed) = withdrawn(Some("mine before"), &|m| {
        std::fs::remove_file(m.home("note")).unwrap();
    });
    assert!(printed.contains("has not been put back"), "{printed}");
    assert!(read(&lock).contains("tools"), "{printed}");
    let printed = m.ok(&REMOVE);
    assert_eq!(read(&m.home("note")), "mine before", "{printed}");
    assert!(!read(&lock).contains("tools"), "{printed}");
}

/// A profile that lists `tools` for another machine of the same config.
fn list_tools_for_work(m: &Machine, listed: bool) {
    let modules = if listed { "[tools]" } else { "[]" };
    std::fs::write(
        m.config().join("profiles/work.yaml"),
        format!(
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: work\nspec:\n  modules: {modules}\n"
        ),
    )
    .unwrap();
}

/// The verbs that apply the whole config, each run twice while the entry is kept
/// so the second run changes nothing on the machine.
#[test]
fn a_lock_entry_kept_for_a_reason_goes_once_the_reason_ends() {
    const KEPT: &str = "Kept 'tools' in modules.lock: still listed by work";
    const REMOVED: &str = "Removed 'tools' from modules.lock";
    for init in [false, true] {
        let m = Machine::new(true);
        let config = m.config().to_string_lossy().into_owned();
        let apply = || match init {
            true => m.ok(&["init", &config, "--from", &config, "--apply", "--yes"]),
            false => m.ok(&["apply", "--yes"]),
        };
        m.declare_files(&[("note", "Copy")]);
        m.ok(&["apply", "--yes"]);
        m.profile("  modules: []\n");
        let lock = lock_tools(&m);
        list_tools_for_work(&m, true);

        for _ in 0..2 {
            let printed = apply();
            assert!(gone(&m.home("note")), "init {init}: {printed}");
            assert_eq!(printed.matches(KEPT).count(), 1, "init {init}: {printed}");
            assert!(read(&lock).contains("tools"), "init {init}: {printed}");
        }
        // The module is off this machine, whatever holds its entry.
        let store = state(&m);
        assert!(store.module_state_by_name("tools").unwrap().is_none());

        list_tools_for_work(&m, false);
        let printed = apply();
        assert_eq!(
            printed.matches(REMOVED).count(),
            1,
            "init {init}: {printed}"
        );
        assert!(!read(&lock).contains("tools"), "init {init}: {printed}");
        let printed = apply();
        assert!(!printed.contains("modules.lock"), "init {init}: {printed}");
    }
}

#[test]
fn a_lock_entry_goes_once_the_copy_it_waited_for_is_put_back() {
    let m = Machine::new(true);
    std::fs::write(m.home("note"), "mine before").unwrap();
    m.declare_files(&[("note", "Copy")]);
    m.ok(&["apply", "--yes"]);
    m.profile("  modules: []\n");
    let lock = lock_tools(&m);
    std::fs::remove_file(m.home("note")).unwrap();

    let printed = m.ok(&["apply", "--yes"]);
    assert!(printed.contains("has not been put back"), "{printed}");
    assert!(read(&lock).contains("tools"), "{printed}");

    std::fs::rename(m.home("note.cfgd-backup"), m.home("note")).unwrap();
    let printed = m.ok(&["apply", "--yes"]);
    assert!(
        printed.contains("Removed 'tools' from modules.lock"),
        "{printed}"
    );
    assert!(!read(&lock).contains("tools"), "{printed}");
    assert_eq!(read(&m.home("note")), "mine before");
}

/// The entry an apply keeps for another profile takes nothing from a module the
/// user has since put on this machine with `--module`.
#[test]
fn a_module_applied_on_its_own_while_its_entry_is_kept_keeps_its_files() {
    let m = Machine::new(true);
    m.declare_files(&[("note", "Copy")]);
    m.ok(&["apply", "--yes"]);
    m.profile("  modules: []\n");
    list_tools_for_work(&m, true);
    let lock = lock_tools(&m);
    m.ok(&["apply", "--yes"]);
    assert!(gone(&m.home("note")));

    // The module is a local one; its entry stands in for a remote module's.
    let entry = read(&lock);
    std::fs::remove_file(&lock).unwrap();
    m.ok(&["apply", "--yes", "--module", "tools"]);
    std::fs::write(&lock, entry).unwrap();
    list_tools_for_work(&m, false);
    let printed = m.ok(&["apply", "--yes"]);
    assert_eq!(read(&m.home("note")), "note by cfgd", "{printed}");
    assert!(read(&lock).contains("tools"), "{printed}");
}

/// `--module` puts a module on the machine that no profile lists.
#[test]
fn a_module_applied_on_its_own_keeps_its_files() {
    let m = Machine::new(true);
    m.declare_files(&[("note", "Copy")]);
    m.profile("  modules: []\n");
    m.ok(&["apply", "--yes", "--module", "tools"]);
    let plan = m.ok(&["plan"]);
    assert!(!plan.contains("delete"), "{plan}");
    m.ok(&["apply", "--yes"]);
    assert_eq!(read(&m.home("note")), "note by cfgd");

    // Listed since, and taken off again.
    m.profile("  modules: [tools]\n");
    m.ok(&["apply", "--yes"]);
    m.ok(&["apply", "--yes", "--module", "tools"]);
    m.profile("  modules: []\n");
    m.ok(&["apply", "--yes"]);
    assert!(gone(&m.home("note")));
    m.assert_forgotten("note");
}

/// A module only another module needed goes with it.
#[test]
fn a_dependency_nothing_needs_any_more_takes_its_files_back() {
    let m = Machine::new(true);
    m.declare_files(&[("note", "Copy")]);
    let user = m.config().join("modules/user");
    std::fs::create_dir_all(&user).unwrap();
    std::fs::write(
        user.join("module.yaml"),
        "apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: user\nspec:\n  depends: [tools]\n",
    )
    .unwrap();
    m.profile("  modules: [user]\n");
    m.ok(&["apply", "--yes"]);
    assert_eq!(read(&m.home("note")), "note by cfgd");
    m.assert_converged();
    m.profile("  modules: []\n");
    m.ok(&["apply", "--yes"]);
    assert!(gone(&m.home("note")));
}

/// A patch is undone while the file is as cfgd left it, and a file edited since
/// is kept, whoever declared it.
#[test]
fn a_patch_taken_out_of_the_config_is_undone() {
    let original = "from = me\nother = 1\n";
    for by_module in [false, true] {
        for (before, linked, edited, policy) in [
            (Some(original), false, false, "overwrite"),
            (Some(original), false, false, "backup"),
            (Some(original), false, true, "overwrite"),
            (Some(original), true, false, "overwrite"),
            (Some(original), true, false, "backup"),
            (Some(original), true, true, "overwrite"),
            (None, false, false, "overwrite"),
        ] {
            let case = format!("module {by_module}, linked {linked}, edited {edited}, {policy}");
            let m = Machine::new(by_module);
            let conf = m.home("conf");
            if linked {
                std::fs::write(m.home("real"), "").unwrap();
                link("real", &conf);
            }
            if let Some(before) = before {
                std::fs::write(&conf, before).unwrap();
            }
            m.declare_conf(PATCH);
            m.ok(&["apply", "--yes", "--on-conflict", policy]);
            let patched = read(&conf);
            assert!(patched.contains("cfgd"), "{case}: {patched}");
            let mine = format!("{patched}mine = 2\n");
            if edited {
                std::fs::write(&conf, &mine).unwrap();
                m.ok(&["apply", "--yes"]);
            }

            m.declare_files(&[]);
            let plan = m.ok(&["plan"]);
            let row = match edited {
                true => "~/conf: modified since cfgd deployed it",
                false => "delete ~/conf",
            };
            assert!(plan.contains(row), "{case}: {plan}");
            let printed = m.ok(&["apply", "--yes"]);
            match (edited, before) {
                (true, _) => assert_eq!(read(&conf), mine, "{case}: {printed}"),
                (_, Some(before)) => assert_eq!(read(&conf), before, "{case}: {printed}"),
                (_, None) => assert!(gone(&conf), "{case}: {printed}"),
            }
            assert_eq!(conf.is_symlink(), linked, "{case}: {printed}");
            m.assert_forgotten("conf");
            m.assert_converged();
        }
    }
}

/// The profile deployed `held`, and in its place a module now deploys `next`.
#[test]
fn a_module_file_takes_the_place_of_a_removed_profile_entry_in_one_apply() {
    for (held, strategy, next) in [
        ("app", "Copy", "app"),
        ("app", "Copy", "app/x"),
        ("app", "Symlink", "app/x"),
        ("app/x", "Copy", "app"),
    ] {
        let shown = format!("{held} ({strategy}), then {next}");
        println!("{shown}");
        let m = Machine::new(true);
        std::fs::write(m.config().join("held"), "by the profile").unwrap();
        std::fs::write(m.owner_dir().join("next"), "by the module").unwrap();
        let home = cfgd_core::to_posix_string(m.root.path().join("home"));
        m.profile(&format!(
            "  files:\n    managed:\n      - {{source: held, target: '{home}/{held}', strategy: {strategy}}}\n"
        ));
        m.ok(&["apply", "--yes"]);
        assert_eq!(read(&m.home(held)), "by the profile", "{shown}");

        std::fs::write(
            m.owner_dir().join("module.yaml"),
            format!("apiVersion: cfgd.io/v1alpha1\nkind: Module\nmetadata:\n  name: tools\nspec:\n  files:\n    - {{source: next, target: '{home}/{next}', strategy: Copy}}\n"),
        )
        .unwrap();
        m.profile("  modules: [tools]\n");
        let (code, plan) = m.run(&["plan"]);
        println!("{plan}");
        let (applied, printed) = m.run(&["apply", "--yes", "--on-conflict", "overwrite"]);
        println!("{printed}");
        assert_eq!((code, applied), (0, 0), "{shown}");
        if held != next {
            assert!(plan.contains(&format!("delete ~/{held}")), "{shown}");
        }
        assert_eq!(read(&m.home(next)), "by the module", "{shown}");
        m.assert_converged();
    }
}

/// Said on every apply while the file is there, and not once it is gone.
#[test]
fn a_file_with_no_delivery_record_is_named_until_it_is_gone() {
    each_owner(|m| {
        m.declare_files(&[("note", "Copy"), ("plain", "Copy")]);
        m.ok(&["apply", "--yes"]);
        m.declare_files(&[("plain", "Copy")]);
        rusqlite::Connection::open(m.root.path().join("state/state.db"))
            .unwrap()
            .execute(
                "DELETE FROM delivery_limits WHERE file_path LIKE '%/note'",
                [],
            )
            .unwrap();
        let named = "~/note: cfgd has no record of the content it deployed";
        for run in 0..3 {
            for args in [&["plan"][..], &["apply", "--yes"]] {
                let printed = m.ok(args);
                println!("{printed}");
                assert!(printed.contains(named), "{run} {args:?}: {printed}");
            }
            assert_eq!(read(&m.home("note")), "note by cfgd");
        }
        std::fs::remove_file(m.home("note")).unwrap();
        m.assert_converged();
        m.assert_forgotten("note");
    });
}

#[test]
fn init_run_again_takes_back_what_left_the_profile() {
    each_owner(|m| {
        let config = m.config();
        let init = |extra: &[&str]| {
            let args = [
                "init",
                config.to_str().unwrap(),
                "--from",
                config.to_str().unwrap(),
                "--apply-profile",
                "default",
                "--yes",
            ];
            m.ok(&[&args, extra].concat())
        };
        m.declare_files(&[("note", "Copy"), ("plain", "Copy")]);
        init(&[]);
        assert_eq!(read(&m.home("note")), "note by cfgd");
        m.declare_files(&[("plain", "Copy")]);
        let preview = init(&["--dry-run"]);
        assert!(preview.contains("delete ~/note"), "{preview}");
        let printed = init(&[]);
        assert!(gone(&m.home("note")), "{printed}");
        assert_eq!(read(&m.home("plain")), "plain by cfgd");
        m.profile("  modules: []\n");
        init(&[]);
        assert!(gone(&m.home("plain")));
        m.assert_forgotten("plain");
    });
}
