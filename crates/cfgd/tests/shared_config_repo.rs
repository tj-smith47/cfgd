//! Two machines on one config repository, driven through the real binary: a
//! bare hub and one clone per machine, each with its own state and daemon.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant};

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

/// Longer than any run needs: a loaded machine reaches the state late, and only
/// a repository that never gets there runs into it.
const SETTLES_WITHIN: Duration = Duration::from_secs(120);

fn try_git(dir: &Path, args: &[&str]) -> std::process::Output {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    cfgd_core::git_cmd_local()
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        // A developer whose own git config signs commits would make every fixture
        // commit one cfgd refuses to rebase.
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = try_git(dir, args);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

/// A config that names neither `fileStrategy` nor `migrationPolicy`.
fn config(sync: &str) -> String {
    format!(
        "apiVersion: cfgd.io/v1alpha1\nkind: Config\nmetadata:\n  name: fleet\nspec:\n  profile: default\n  daemon:\n    enabled: true\n    sync:\n      interval: 1s\n{sync}"
    )
}

const PULL_AND_PUSH: &str = "      autoPull: true\n      autoPush: true\n";
const PUSH_ONLY: &str = "      autoPush: true\n";

struct Hub {
    root: tempfile::TempDir,
}

impl Hub {
    fn holding(config: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let seed = root.path().join("seed");
        std::fs::create_dir_all(seed.join("profiles")).unwrap();
        std::fs::write(seed.join("cfgd.yaml"), config).unwrap();
        std::fs::write(
            seed.join("profiles/default.yaml"),
            "apiVersion: cfgd.io/v1alpha1\nkind: Profile\nmetadata:\n  name: default\nspec: {}\n",
        )
        .unwrap();
        std::fs::write(seed.join("notes"), "one\ntwo\nthree\n").unwrap();
        git(&seed, &["init", "-b", "master"]);
        git(&seed, &["add", "-A"]);
        git(&seed, &["commit", "-m", "seed"]);
        git(root.path(), &["clone", "--bare", "seed", "hub.git"]);
        Self { root }
    }

    fn path(&self) -> PathBuf {
        self.root.path().join("hub.git")
    }

    fn head(&self) -> String {
        git(&self.path(), &["rev-parse", "master"])
    }

    fn show(&self, file: &str) -> String {
        git(&self.path(), &["show", &format!("master:{file}")])
    }

    /// A machine set up from the hub with `cfgd init --from`.
    fn peer(&self, name: &str) -> Peer {
        self.set_up(name, &[])
    }

    fn set_up(&self, name: &str, flags: &[&str]) -> Peer {
        let dir = self.root.path().join(name);
        let peer = Peer {
            repo: dir.join("config"),
            dir,
        };
        std::fs::create_dir_all(&peer.dir).unwrap();
        let url = cfgd_core::to_file_url(self.path());
        let repo = peer.repo.display().to_string();
        let init = ["--yes", "init", "--from", &url, &repo];
        let (code, said) = peer.run(&[&init, flags].concat());
        assert_eq!(code, Some(0), "{said}");
        assert_eq!(peer.git(&["status", "--porcelain"]), "", "{name}: {said}");
        peer.git(&["config", "user.name", name]);
        peer.git(&["config", "user.email", "peer@example.com"]);
        peer
    }
}

struct Peer {
    dir: PathBuf,
    repo: PathBuf,
}

/// A daemon running until it is dropped.
struct Daemon {
    child: Child,
    log: PathBuf,
}

impl Daemon {
    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Peer {
    fn cfgd(&self, args: &[&str]) -> std::process::Command {
        let mut cmd = cfgd_bin().expect("cfgd binary");
        cmd.env("HOME", &self.dir)
            .env(
                cfgd_core::CFGD_DAEMON_IPC_PATH_ENV,
                self.dir.join("cfgd.sock"),
            )
            .env(cfgd_core::CFGD_RUNTIME_DIR_ENV, self.dir.join("runtime"))
            .arg("--config")
            .arg(self.repo.join("cfgd.yaml"))
            .arg("--state-dir")
            .arg(self.dir.join("state"))
            .arg("--cache-dir")
            .arg(self.dir.join("cache"))
            .args(args);
        cmd
    }

    fn run(&self, args: &[&str]) -> (Option<i32>, String) {
        let out = self.cfgd(args).output().expect("run cfgd");
        let said = [out.stdout, out.stderr].concat();
        (
            out.status.code(),
            String::from_utf8_lossy(&said).into_owned(),
        )
    }

    fn daemon(&self) -> Daemon {
        let log = self.dir.join("daemon.log");
        let out = std::fs::File::create(&log).unwrap();
        let child = self
            .cfgd(&["daemon"])
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .spawn()
            .expect("start the daemon");
        Daemon { child, log }
    }

    fn git(&self, args: &[&str]) -> String {
        git(&self.repo, args)
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    fn commit(&self, file: &str, body: &str) {
        self.write(file, body);
        self.git(&["add", file]);
        self.git(&["commit", "-m", file]);
    }

    fn write(&self, file: &str, body: &str) {
        std::fs::write(self.repo.join(file), body).unwrap();
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.repo.join(file)).unwrap()
    }

    fn is_at(&self, hub: &Hub) -> bool {
        self.head() == hub.head() && self.git(&["status", "--porcelain"]).is_empty()
    }
}

fn wait_until(what: &str, daemons: &[&Daemon], reached: impl Fn() -> bool) {
    let deadline = Instant::now() + SETTLES_WITHIN;
    while !reached() {
        let logs: Vec<String> = daemons.iter().map(|d| d.log()).collect();
        assert!(
            Instant::now() < deadline,
            "{what}: {}",
            logs.join("\n---\n")
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Both machines add the same missing fields to the config they share, and one
/// change of their own, while both daemons pull and push.
#[test]
fn two_machines_migrating_one_config_converge_on_the_hub() {
    for sync in [PULL_AND_PUSH, PUSH_ONLY] {
        let hub = Hub::holding(&config(sync));
        let peers = [hub.peer("a"), hub.peer("b")];
        for (peer, line) in peers.iter().zip(["ONE\ntwo\nthree\n", "one\ntwo\nTHREE\n"]) {
            let (code, said) = peer.run(&["config", "migrate", "--write"]);
            assert_eq!(code, Some(0), "{said}");
            peer.write("notes", line);
        }
        assert_eq!(peers[0].read("cfgd.yaml"), peers[1].read("cfgd.yaml"));
        assert_ne!(peers[0].git(&["status", "--porcelain"]), "");

        let daemons = [peers[0].daemon(), peers[1].daemon()];
        let both = [&daemons[0], &daemons[1]];
        wait_until("both changes reach the hub", &both, || {
            hub.show("notes") == "ONE\ntwo\nTHREE"
        });
        assert!(hub.show("cfgd.yaml").contains("migrationPolicy"));
        assert_eq!(
            git(&hub.path(), &["rev-list", "--count", "master"]),
            "3",
            "the seed and one commit per machine"
        );
        if sync == PULL_AND_PUSH {
            wait_until("both machines are at the hub's commit", &both, || {
                peers.iter().all(|peer| peer.is_at(&hub))
            });
        }
    }
}

/// Both machines change one line. The second keeps its version, says which file
/// and what to do on every sync, and commits nothing further until it is done.
#[test]
fn a_true_conflict_leaves_both_machines_as_they_were_and_is_reported_each_sync() {
    for sync in [PULL_AND_PUSH, PUSH_ONLY] {
        let hub = Hub::holding(&config(sync));
        let (a, b) = (hub.peer("a"), hub.peer("b"));
        a.commit("notes", "one\nfrom a\nthree\n");
        a.git(&["push", "origin", "master"]);
        let published = hub.head();
        b.write("notes", "one\nfrom b\nthree\n");

        let daemon = b.daemon();
        let row = "run `git pull --rebase --autostash` in";
        let rows = || {
            let log = daemon.log();
            let rows = log.lines().filter(|l| l.contains(row));
            rows.map(str::to_string).collect::<Vec<_>>()
        };
        wait_until("the conflict is reported", &[&daemon], || {
            !rows().is_empty()
        });
        let held = b.head();
        b.write("other", "written while the conflict stands\n");
        let seen = rows().len();
        wait_until("it is reported again", &[&daemon], || {
            rows().len() >= seen + 3
        });

        for said in rows() {
            assert!(
                said.contains("local commits conflict with the remote: notes"),
                "{said}"
            );
        }
        let log = daemon.log();
        assert!(!log.contains("pull failed"), "{log}");
        assert!(!log.contains("push failed"), "{log}");
        assert_eq!(b.head(), held, "no commit is added while it stands");
        assert_eq!(b.git(&["rev-list", "--count", "HEAD"]), "2");
        assert_eq!(b.git(&["status", "--porcelain"]), "?? other");
        assert_eq!(b.read("notes"), "one\nfrom b\nthree\n");
        assert_eq!(a.read("notes"), "one\nfrom a\nthree\n");
        assert_eq!(hub.head(), published);

        // The step the row names settles it, and the daemon goes on.
        let pull = try_git(&b.repo, &["pull", "--rebase", "--autostash"]);
        assert!(!pull.status.success(), "git stops at the same conflict");
        b.write("notes", "one\nfrom both\nthree\n");
        b.git(&["add", "notes"]);
        b.git(&["-c", "core.editor=true", "rebase", "--continue"]);
        wait_until("the settled commit is pushed", &[&daemon], || {
            hub.show("notes") == "one\nfrom both\nthree" && b.is_at(&hub)
        });
        assert_eq!(hub.show("other"), "written while the conflict stands");
    }
}

/// A commit a failed push left behind is pushed by a later sync that finds
/// nothing to commit.
#[test]
fn a_clean_tree_that_is_ahead_of_the_hub_is_pushed() {
    for sync in [PULL_AND_PUSH, PUSH_ONLY] {
        let hub = Hub::holding(&config(sync));
        let peer = hub.peer("a");
        peer.commit("notes", "mine\n");
        assert_eq!(peer.git(&["status", "--porcelain"]), "");
        assert_ne!(peer.head(), hub.head());

        let daemon = peer.daemon();
        wait_until("the commit is pushed", &[&daemon], || peer.is_at(&hub));
    }
}

/// `init --branch` leaves a clean clone on a branch of its own that follows the
/// remote's, so what is pulled and pushed there is that branch.
#[test]
fn a_clone_on_another_branch_is_clean_and_follows_it() {
    let hub = Hub::holding(&config(""));
    let seed = hub.root.path().join("seed");
    git(&seed, &["checkout", "-b", "dev", "--"]);
    std::fs::write(seed.join("notes"), "on dev\n").unwrap();
    git(&seed, &["commit", "-am", "dev"]);
    let url = cfgd_core::to_file_url(hub.path());
    git(&seed, &["push", &url, "dev"]);

    let peer = hub.set_up("a", &["--branch", "dev"]);
    assert_eq!(peer.git(&["status", "-sb"]), "## dev...origin/dev");
    assert_eq!(peer.head(), git(&seed, &["rev-parse", "dev"]));
    assert_eq!(peer.read("notes"), "on dev\n");

    std::fs::write(seed.join("notes"), "newer\n").unwrap();
    git(&seed, &["commit", "-am", "newer"]);
    git(&seed, &["push", &url, "dev"]);
    let (code, said) = peer.run(&["pull"]);
    assert_eq!(code, Some(0), "{said}");
    assert_eq!(peer.read("notes"), "newer\n", "{said}");
}

/// `pull` and `sync` bring the remote's commits in under local ones, push
/// nothing, and refuse only what cannot be rebased.
#[test]
fn pull_and_sync_rebase_local_commits_and_push_nothing() {
    for verb in ["pull", "sync"] {
        let hub = Hub::holding(&config(""));
        let (a, b) = (hub.peer("a"), hub.peer("b"));
        b.commit("mine", "mine\n");
        let (code, said) = b.run(&[verb]);
        assert_eq!(code, Some(0), "{verb}, ahead: {said}");

        a.commit("notes", "one\nfrom a\nthree\n");
        a.git(&["push", "origin", "master"]);
        let published = hub.head();
        let (code, said) = b.run(&[verb]);
        assert_eq!(code, Some(0), "{verb}, rebasable: {said}");
        assert!(said.contains("Pulled new changes"), "{verb}: {said}");
        assert_eq!(b.git(&["rev-parse", "HEAD^"]), published, "{verb}");
        assert_eq!(b.git(&["log", "-1", "--format=%s"]), "mine", "{verb}");
        assert_eq!(b.read("notes"), "one\nfrom a\nthree\n", "{verb}");
        assert_eq!(b.git(&["status", "--porcelain"]), "", "{verb}");
        assert_eq!(hub.head(), published, "{verb}");

        b.commit("notes", "one\nfrom b\nthree\n");
        a.commit("notes", "one\nfrom a again\nthree\n");
        a.git(&["push", "origin", "master"]);
        let held = b.head();
        let (code, said) = b.run(&[verb]);
        assert_eq!(code, Some(1), "{verb}, conflict: {said}");
        let cause = "local commits conflict with the remote: notes";
        assert!(said.contains(cause), "{verb}: {said}");
        assert!(
            said.contains("git pull --rebase --autostash"),
            "{verb}: {said}"
        );
        assert_eq!(b.head(), held, "{verb}");
        assert_eq!(b.git(&["status", "--porcelain"]), "", "{verb}");
        assert_eq!(b.read("notes"), "one\nfrom b\nthree\n", "{verb}");
    }
}

/// The daemon leaves a merge of the user's as it is, names the pull that
/// settles it as `cfgd pull` does, and pushes the result once it was run.
#[test]
fn a_merge_is_kept_and_pushed_once_the_named_pull_was_run() {
    for sync in [PULL_AND_PUSH, PUSH_ONLY] {
        let hub = Hub::holding(&config(sync));
        let (a, b) = (hub.peer("a"), hub.peer("b"));
        b.git(&["checkout", "-b", "side", "--"]);
        b.commit("side", "side\n");
        b.git(&["checkout", "master", "--"]);
        b.git(&["merge", "--no-ff", "-m", "merge", "side"]);
        let merge = b.head();
        a.commit("notes", "one\nfrom a\nthree\n");
        a.git(&["push", "origin", "master"]);

        let step = "un `git pull --no-rebase --autostash` in";
        let (code, said) = b.run(&["pull"]);
        assert_eq!(code, Some(1), "{said}");
        assert!(said.contains(step), "{said}");

        let daemon = b.daemon();
        wait_until("the merge is reported", &[&daemon], || {
            daemon.log().contains(step)
        });
        assert_eq!(b.head(), merge);
        b.git(&[
            "-c",
            "core.editor=true",
            "pull",
            "--no-rebase",
            "--autostash",
        ]);
        wait_until("the merge is pushed", &[&daemon], || b.is_at(&hub));
        let kept = b.git(&["rev-list", "--merges", "HEAD"]);
        assert!(kept.contains(&merge), "{kept}");
    }
}
