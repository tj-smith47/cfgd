//! The state store is readable by its owner alone, and a run that cannot make
//! it so, or cannot read another user's, says which store and why. Through the
//! real binary.

#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, chown, symlink};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

mod cfgd_binary;
use cfgd_binary::cfgd_bin;
use cfgd_core::test_helpers::{let_every_user_read, only_its_owner_reads};

const HEAD: &str = "apiVersion: cfgd.io/v1alpha1\nkind:";

/// A user with no files on this machine.
#[cfg(unix)]
const SOMEONE_ELSE: u32 = 65534;

struct Machine {
    root: tempfile::TempDir,
}

impl Machine {
    /// A machine bound by its hostname to the profile `work`, whose hook after an
    /// apply lists the store's files while the store is open.
    fn new() -> Self {
        let machine = Self {
            root: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir_all(machine.config_dir().join("profiles")).unwrap();
        std::fs::write(
            machine.config_dir().join("cfgd.yaml"),
            format!(
                "{HEAD} Config\nmetadata:\n  name: t\nspec:\n  profile: base\n  hostProfiles:\n    cfgd-test-host: base\n    chosen: work\n"
            ),
        )
        .unwrap();
        for (name, spec) in [
            ("base", "spec: {}\n".to_string()),
            (
                "work",
                format!(
                    "spec:\n  scripts:\n    postApply:\n      - {} {}* > {}\n",
                    // Each lists who may read the files it names.
                    if cfg!(windows) { "icacls" } else { "ls -ln" },
                    machine.db().display(), // native-ok: `icacls` takes the native spelling
                    machine.listing().display()  // native-ok: `cmd` redirects to it
                ),
            ),
        ] {
            std::fs::write(
                machine
                    .config_dir()
                    .join("profiles")
                    .join(format!("{name}.yaml")),
                format!("{HEAD} Profile\nmetadata:\n  name: {name}\n{spec}"),
            )
            .unwrap();
        }
        machine
    }

    fn config_dir(&self) -> PathBuf {
        self.root.path().join("config")
    }

    fn state_dir(&self) -> PathBuf {
        self.root.path().join("state")
    }

    fn db(&self) -> PathBuf {
        self.state_dir().join("state.db")
    }

    fn listing(&self) -> PathBuf {
        self.root.path().join("listing")
    }

    /// `cfgd <args>` on this machine, under the umask most systems start with.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = cfgd_bin().unwrap();
        command
            .args(args)
            .arg("--config")
            .arg(self.config_dir().join("cfgd.yaml"))
            .arg("--state-dir")
            .arg(self.state_dir());
        // SAFETY: umask(2) is async-signal-safe and touches no memory.
        #[cfg(unix)]
        unsafe {
            command.pre_exec(|| {
                libc::umask(0o022);
                Ok(())
            });
        }
        command
    }

    fn cfgd(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn apply(&self) -> Output {
        self.cfgd(&["apply", "--yes", "--profile", "work"])
    }
}

fn said(out: &Output) -> String {
    format!(
        "exit {:?}\n{}\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    let found = std::fs::symlink_metadata(path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
    found.permissions().mode() & 0o7777
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// How many times `out` warns that others may read the store at `db`.
fn warnings(out: &Output, db: &Path) -> usize {
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    // The text wraps at the terminal's width, wherever that falls.
    let one_line = stderr.split_whitespace().collect::<Vec<_>>().join(" ");
    let named = cfgd_core::to_posix_string(db);
    one_line
        .matches(&format!("Other users may be able to read {named}"))
        .count()
}

#[test]
fn a_new_store_is_private_while_it_is_open_and_after() {
    let machine = Machine::new();
    // What is made in the directory lets every user in unless cfgd says no.
    std::fs::create_dir(machine.state_dir()).unwrap();
    let_every_user_read(&machine.state_dir());

    let out = machine.apply();

    assert!(out.status.success(), "{}", said(&out));
    let listing = std::fs::read_to_string(machine.listing()).unwrap();
    for name in ["state.db", "state.db-wal", "state.db-shm"] {
        let row = listing
            .lines()
            .find(|row| row.split_whitespace().any(|word| word.ends_with(name)))
            .unwrap_or_else(|| panic!("{name} is not in {listing}"));
        assert!(cfg!(windows) || row.starts_with("-rw-------"), "{row}");
    }
    // An inherited entry is marked `(I)`.
    for open in [r"BUILTIN\Users", "(I)"] {
        assert!(!listing.contains(open), "{listing}");
    }
    assert!(only_its_owner_reads(&machine.db()));
    assert_eq!(warnings(&out, &machine.db()), 0, "{}", said(&out));
}

#[test]
fn a_store_others_can_read_is_private_after_the_next_run() {
    let machine = Machine::new();
    assert!(machine.apply().status.success());
    let_every_user_read(&machine.db());

    let out = machine.cfgd(&["log"]);

    assert!(out.status.success(), "{}", said(&out));
    assert!(only_its_owner_reads(&machine.db()), "{}", said(&out));
    assert_eq!(warnings(&out, &machine.db()), 0, "{}", said(&out));
}

#[cfg(unix)]
#[test]
fn a_link_beside_the_store_keeps_the_mode_of_the_file_it_leads_to() {
    for planted in ["state.db-wal", "state.db-shm"] {
        let machine = Machine::new();
        assert!(machine.apply().status.success());
        let elsewhere = machine.root.path().join("elsewhere");
        std::fs::write(&elsewhere, "").unwrap();
        set_mode(&elsewhere, 0o644);
        symlink(&elsewhere, machine.state_dir().join(planted)).unwrap();

        let out = machine.cfgd(&["log"]);

        assert_eq!(mode(&elsewhere), 0o644, "{planted}: {}", said(&out));
        assert_eq!(
            warnings(&out, &machine.db()),
            1,
            "{planted}: {}",
            said(&out)
        );
        assert!(
            said(&out).contains("symbolic link"),
            "{planted}: {}",
            said(&out)
        );
    }
}

/// A second name for the file could be another user's way to have an elevated
/// run change a file of theirs, so its mode is left alone.
#[test]
fn a_store_that_cannot_be_restricted_is_named_once_by_every_command() {
    let machine = Machine::new();
    assert!(machine.apply().status.success());
    let_every_user_read(&machine.db());
    std::fs::hard_link(machine.db(), machine.root.path().join("second")).unwrap();

    for args in [
        &["log"][..],
        &["status"],
        &["-o", "json", "status"],
        &["apply", "--yes"],
    ] {
        let out = machine.cfgd(args);
        assert!(out.status.success(), "{args:?}: {}", said(&out));
        assert_eq!(warnings(&out, &machine.db()), 1, "{args:?}: {}", said(&out));
        assert!(
            !only_its_owner_reads(&machine.db()),
            "{args:?}: {}",
            said(&out)
        );
    }
}

/// Only an elevated run can become another user.
#[cfg(unix)]
#[test]
fn another_users_store_is_named_and_never_taken_for_an_empty_one_as_root() {
    if !cfgd_core::is_root() {
        return;
    }
    let machine = Machine::new();
    assert!(machine.apply().status.success());
    let bound = machine.cfgd(&["host", "bind", "chosen"]);
    assert!(bound.status.success(), "{}", said(&bound));
    set_mode(machine.root.path(), 0o755);
    let home = machine.root.path().join("home");
    std::fs::create_dir(&home).unwrap();
    chown(&home, Some(SOMEONE_ELSE), Some(SOMEONE_ELSE)).unwrap();

    for (state_dir_mode, reason) in [
        (0o755, "belongs to root, and this user cannot read it"),
        (0o700, "Permission denied"),
    ] {
        set_mode(&machine.state_dir(), state_dir_mode);
        let mut command = machine.command(&["-o", "json", "host", "show", "--resolved"]);
        command.uid(SOMEONE_ELSE).current_dir(&home);
        for (name, _) in cfgd_binary::isolated_env::ISOLATED_ENV {
            command.env(name, &home);
        }
        let out = command.output().unwrap();

        assert!(out.status.success(), "{}", said(&out));
        let shown: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(shown["machineId"], "unknown", "{}", said(&out));
        let one_line = said(&out).split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(one_line.contains(reason), "{one_line}");
        assert!(
            one_line.contains("the host binding was not consulted"),
            "{one_line}"
        );
    }
}

/// Moving the store out of the pre-split data directory leaves it private too.
#[test]
fn a_store_moved_from_the_old_data_directory_is_private() {
    let old = tempfile::tempdir().unwrap();
    let new = tempfile::tempdir().unwrap();
    let_every_user_read(new.path());
    // The log of a database that cannot be folded is carried over beside it.
    for name in ["state.db", "state.db-wal", "state.db-shm"] {
        std::fs::write(old.path().join(name), "not a database").unwrap();
        let_every_user_read(&old.path().join(name));
    }

    assert!(cfgd_core::state::migrate_state_db(old.path(), new.path()).unwrap());

    for name in ["state.db", "state.db-wal", "state.db-shm"] {
        assert!(only_its_owner_reads(&new.path().join(name)), "{name}");
    }
}
