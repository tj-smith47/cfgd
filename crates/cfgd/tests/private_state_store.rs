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

/// How many times `out` warns that others may read the store or directory `path`.
fn warnings(out: &Output, path: &Path) -> usize {
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    // The text wraps at the terminal's width, wherever that falls.
    let one_line = stderr.split_whitespace().collect::<Vec<_>>().join(" ");
    let named = cfgd_core::to_posix_string(path);
    one_line
        .split(&format!("Other users may be able to read {named}"))
        .skip(1)
        // The store's path begins with its directory's.
        .filter(|rest| !rest.starts_with('/'))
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

/// `cfgd <args>` on `machine`, run by [`SOMEONE_ELSE`] from their own home.
#[cfg(unix)]
fn as_someone_else(machine: &Machine, args: &[&str]) -> Command {
    let home = machine.root.path().join("home");
    if !home.exists() {
        std::fs::create_dir(&home).unwrap();
        chown(&home, Some(SOMEONE_ELSE), Some(SOMEONE_ELSE)).unwrap();
    }
    let mut command = machine.command(args);
    command.uid(SOMEONE_ELSE).current_dir(&home);
    for (name, _) in cfgd_binary::isolated_env::ISOLATED_ENV {
        command.env(name, &home);
    }
    command
}

/// A machine whose store root owns, and what cfgd says of that store to another
/// user while its directory has each mode.
#[cfg(unix)]
fn machine_of_root() -> (Machine, [(u32, String); 2]) {
    let machine = Machine::new();
    assert!(machine.apply().status.success());
    set_mode(machine.root.path(), 0o755);
    let store = cfgd_core::to_posix_string(machine.db());
    let dir = cfgd_core::to_posix_string(machine.state_dir());
    let reasons = [
        (
            0o755,
            format!("the state store {store} belongs to root, and this user cannot read it"),
        ),
        (
            0o700,
            format!("the state directory {dir} belongs to root, and this user cannot open it"),
        ),
    ];
    (machine, reasons)
}

/// Only an elevated run can become another user.
#[cfg(unix)]
#[test]
fn another_users_store_is_named_and_never_taken_for_an_empty_one_as_root() {
    if !cfgd_core::is_root() {
        return;
    }
    let (machine, reasons) = machine_of_root();
    let bound = machine.cfgd(&["host", "bind", "chosen"]);
    assert!(bound.status.success(), "{}", said(&bound));

    for (state_dir_mode, reason) in reasons {
        set_mode(&machine.state_dir(), state_dir_mode);
        let mut command = as_someone_else(&machine, &["-o", "json", "host", "show", "--resolved"]);
        let out = command.output().unwrap();

        assert!(out.status.success(), "{}", said(&out));
        let shown: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(shown["machineId"], "unknown", "{}", said(&out));
        let one_line = said(&out).split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(one_line.contains(&reason), "{one_line}");
        assert!(
            one_line.contains("the host binding was not consulted"),
            "{one_line}"
        );
    }
}

/// A verb that needs the store ends on whose it is, whichever way it opens it:
/// for writing, for a preview, for a lookup, or read-only with no home.
#[cfg(unix)]
#[test]
fn a_command_refused_another_users_store_says_whose_it_is_as_root() {
    if !cfgd_core::is_root() {
        return;
    }
    let (machine, reasons) = machine_of_root();

    for (state_dir_mode, reason) in reasons {
        set_mode(&machine.state_dir(), state_dir_mode);
        for (args, has_home) in [
            (&["log"][..], true),
            (&["apply", "--yes"], true),
            (&["apply", "--dry-run"], true),
            (&["source", "remove", "team", "--yes"], true),
            (&["apply", "--yes"], false),
        ] {
            let mut command = as_someone_else(&machine, &[&["-o", "json"], args].concat());
            if !has_home {
                command.env_remove("HOME");
            }
            let out = command.output().unwrap();

            let context = format!("{state_dir_mode:o} {args:?} {has_home}: {}", said(&out));
            assert_eq!(out.status.code(), Some(1), "{context}");
            let refused: serde_json::Value =
                serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {context}"));
            assert_eq!(refused["error"], "state", "{context}");
            assert_eq!(
                refused["message"],
                format!("state error: {reason}"),
                "{context}"
            );
        }

        let doctor = as_someone_else(&machine, &["-o", "json", "doctor"])
            .output()
            .unwrap();
        let shown: serde_json::Value = serde_json::from_slice(&doctor.stdout).unwrap();
        let store = &shown["stateStore"];
        assert_eq!(store["accessible"], false, "{}", said(&doctor));
        assert!(
            store["message"].as_str().unwrap().contains(&reason),
            "{}",
            said(&doctor)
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

#[cfg(unix)]
#[test]
fn a_state_directory_cfgd_makes_is_private_under_any_umask() {
    for umask in [0o022, 0o000] {
        let machine = Machine::new();
        let mut command = machine.command(&["log"]);
        // SAFETY: umask(2) is async-signal-safe and touches no memory.
        unsafe {
            command.pre_exec(move || {
                libc::umask(umask);
                Ok(())
            });
        }

        let out = command.output().unwrap();

        assert!(out.status.success(), "{umask:o}: {}", said(&out));
        assert!(machine.db().is_file(), "{umask:o}: {}", said(&out));
        assert_eq!(mode(&machine.state_dir()), 0o700, "{umask:o}");
    }
}

/// The lock and the documents cfgd keeps beside the store can be there first.
#[test]
fn whatever_makes_the_state_directory_makes_it_private() {
    use cfgd_core::server_client::{DeviceCredential, save_credential};
    use cfgd_core::state::{create_state_dir, migrate_state_db, save_pending_server_config};
    type Maker = fn(&Path);
    let makers: [(&str, Maker); 6] = [
        ("itself", |dir| create_state_dir(dir).unwrap()),
        ("the apply lock", |dir| {
            drop(cfgd_core::acquire_apply_lock(dir).unwrap());
        }),
        ("a backup's lock", |dir| {
            drop(cfgd_core::acquire_backup_lock(dir, "notes").unwrap());
        }),
        ("a pending config", |_| {
            save_pending_server_config(&serde_json::json!({})).unwrap();
        }),
        ("a credential", |_| {
            save_credential(&DeviceCredential {
                server_url: "https://gateway.example".into(),
                device_id: "d".into(),
                api_key: "k".into(),
                username: "u".into(),
                team: None,
                enrolled_at: cfgd_core::utc_now_iso8601(),
            })
            .unwrap();
        }),
        ("a store that moved", |dir| {
            let old = tempfile::tempdir().unwrap();
            std::fs::write(old.path().join("state.db"), "not a database").unwrap();
            assert!(migrate_state_db(old.path(), dir).unwrap());
        }),
    ];
    for (maker, make) in makers {
        let root = tempfile::tempdir().unwrap();
        let parent = root.path().join("parent");
        let dir = parent.join("state");
        let _dir = cfgd_core::with_test_dir_env(cfgd_core::CFGD_STATE_DIR_ENV, dir.to_str());

        make(&dir);

        assert!(only_its_owner_reads(&dir), "{maker}");
        #[cfg(unix)]
        {
            let usual = root.path().join("usual");
            std::fs::create_dir(&usual).unwrap();
            assert_eq!(mode(&parent), mode(&usual), "{maker}: the parent");
        }
    }
}

#[test]
fn a_state_directory_others_can_list_is_private_after_the_next_run() {
    let machine = Machine::new();
    assert!(machine.apply().status.success());
    // Every name cfgd gives what it keeps there.
    for name in ["locks", "backups", "compliance"] {
        std::fs::create_dir_all(machine.state_dir().join(name)).unwrap();
    }
    for name in [
        "apply.lock",
        "device-credential.json",
        "macos-config-pinned",
        "pending-server-config.json",
        "skill-dirs.json",
    ] {
        let path = machine.state_dir().join(name);
        if !path.exists() {
            std::fs::write(path, "").unwrap();
        }
    }
    let_every_user_read(&machine.state_dir());
    assert!(!only_its_owner_reads(&machine.state_dir()));

    let out = machine.cfgd(&["-o", "json", "log"]);

    assert!(out.status.success(), "{}", said(&out));
    assert!(only_its_owner_reads(&machine.state_dir()), "{}", said(&out));
    assert_eq!(warnings(&out, &machine.db()), 0, "{}", said(&out));
    assert_eq!(warnings(&out, &machine.state_dir()), 0, "{}", said(&out));
    let runs: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(runs.to_string().contains("work"), "{runs}");
}

/// `--state-dir` can name a directory that is somebody's for another reason.
#[test]
fn a_state_directory_holding_other_files_keeps_its_permissions() {
    let machine = Machine::new();
    std::fs::create_dir(machine.state_dir()).unwrap();
    std::fs::write(machine.state_dir().join("notes.txt"), "mine").unwrap();
    let_every_user_read(&machine.state_dir());

    let out = machine.apply();

    assert!(out.status.success(), "{}", said(&out));
    assert!(!only_its_owner_reads(&machine.state_dir()));
    assert!(only_its_owner_reads(&machine.db()));
    assert_eq!(warnings(&out, &machine.db()), 0, "{}", said(&out));
    assert_eq!(warnings(&out, &machine.state_dir()), 1, "{}", said(&out));
    let one_line = said(&out).split_whitespace().collect::<Vec<_>>().join(" ");
    let why = "state: its permissions are left as they are because it holds notes.txt";
    assert!(one_line.contains(why), "{one_line}");
    assert!(!one_line.contains("no hash of a secret"), "{one_line}");
}

/// Nobody can open it, so there is nothing to say of it.
#[cfg(unix)]
#[test]
fn a_private_state_directory_holding_other_files_is_not_named() {
    let machine = Machine::new();
    std::fs::create_dir(machine.state_dir()).unwrap();
    std::fs::write(machine.state_dir().join("notes.txt"), "mine").unwrap();
    set_mode(&machine.state_dir(), 0o700);

    let out = machine.cfgd(&["log"]);

    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(warnings(&out, &machine.state_dir()), 0, "{}", said(&out));
}

/// Whoever can swap the store for a file of their own reads what is written next.
#[cfg(unix)]
#[test]
fn a_state_directory_others_can_write_in_is_named_with_what_cfgd_withholds() {
    let machine = Machine::new();
    std::fs::create_dir(machine.state_dir()).unwrap();
    std::fs::write(machine.state_dir().join("notes.txt"), "mine").unwrap();
    set_mode(&machine.state_dir(), 0o777);

    let out = machine.cfgd(&["log"]);

    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(mode(&machine.state_dir()), 0o777);
    assert_eq!(warnings(&out, &machine.db()), 0, "{}", said(&out));
    assert_eq!(warnings(&out, &machine.state_dir()), 1, "{}", said(&out));
    let one_line = said(&out).split_whitespace().collect::<Vec<_>>().join(" ");
    let result =
        "state and put files of their own in it, so cfgd records no hash of a secret there: ";
    assert!(one_line.contains(result), "{one_line}");
}

/// Such as `/tmp`, which every user is meant to share.
#[cfg(unix)]
#[test]
fn a_sticky_state_directory_keeps_its_mode() {
    let machine = Machine::new();
    std::fs::create_dir(machine.state_dir()).unwrap();
    set_mode(&machine.state_dir(), 0o1777);

    let out = machine.cfgd(&["log"]);

    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(mode(&machine.state_dir()), 0o1777);
    assert_eq!(warnings(&out, &machine.db()), 0, "{}", said(&out));
    assert_eq!(warnings(&out, &machine.state_dir()), 1, "{}", said(&out));
    let one_line = said(&out).split_whitespace().collect::<Vec<_>>().join(" ");
    let why = "state and put files of their own in it, so cfgd records no hash of a secret there: \
               its permissions are left as they are because its sticky bit";
    assert!(one_line.contains(why), "{one_line}");
}

#[cfg(unix)]
#[test]
fn a_linked_state_directory_is_named_and_the_one_it_leads_to_keeps_its_mode() {
    let machine = Machine::new();
    let elsewhere = machine.root.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    set_mode(&elsewhere, 0o755);
    symlink(&elsewhere, machine.state_dir()).unwrap();

    let out = machine.cfgd(&["log"]);

    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(mode(&elsewhere), 0o755, "{}", said(&out));
    assert_eq!(warnings(&out, &machine.db()), 0, "{}", said(&out));
    assert_eq!(warnings(&out, &machine.state_dir()), 1, "{}", said(&out));
    let one_line = said(&out).split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(one_line.contains("state is a symbolic link"), "{one_line}");
}

/// Only an elevated run can write to another user's directory.
#[cfg(unix)]
#[test]
fn another_users_state_directory_is_named_and_keeps_its_mode_as_root() {
    if !cfgd_core::is_root() {
        return;
    }
    // Its owner can replace the store, whatever the mode says of everyone else.
    for (found, holds_notes) in [(0o755, false), (0o755, true), (0o700, false)] {
        let machine = Machine::new();
        std::fs::create_dir(machine.state_dir()).unwrap();
        if holds_notes {
            std::fs::write(machine.state_dir().join("notes.txt"), "mine").unwrap();
        }
        set_mode(&machine.state_dir(), found);
        chown(machine.state_dir(), Some(SOMEONE_ELSE), Some(SOMEONE_ELSE)).unwrap();

        let out = machine.cfgd(&["log"]);

        assert!(out.status.success(), "{}", said(&out));
        assert_eq!(mode(&machine.state_dir()), found, "{}", said(&out));
        assert_eq!(warnings(&out, &machine.db()), 0, "{}", said(&out));
        assert_eq!(warnings(&out, &machine.state_dir()), 1, "{}", said(&out));
        let one_line = said(&out).split_whitespace().collect::<Vec<_>>().join(" ");
        let result = "state and put files of their own in it, so cfgd records no hash of a \
                      secret there: state belongs to";
        assert!(one_line.contains(result), "{one_line}");
    }
}

/// Its mode keeps every other user out, and its owner still reads what is
/// written to it.
#[cfg(unix)]
#[test]
fn a_log_another_user_left_beside_the_store_is_named_as_root() {
    if !cfgd_core::is_root() {
        return;
    }
    let machine = Machine::new();
    assert!(machine.apply().status.success());
    let log = machine.state_dir().join("state.db-wal");
    std::fs::write(&log, "").unwrap();
    set_mode(&log, 0o600);
    chown(&log, Some(SOMEONE_ELSE), Some(SOMEONE_ELSE)).unwrap();

    let out = machine.cfgd(&["log"]);

    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(warnings(&out, &machine.db()), 1, "{}", said(&out));
    let one_line = said(&out).split_whitespace().collect::<Vec<_>>().join(" ");
    let why = "so cfgd records no hash of a secret there: state.db-wal belongs to";
    assert!(one_line.contains(why), "{one_line}");
}

/// The link is in a private directory, and the database it leads to is not.
#[cfg(unix)]
#[test]
fn a_linked_store_in_a_directory_others_can_write_in_is_named_with_that_directory() {
    let machine = Machine::new();
    let elsewhere = machine.root.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    assert!(machine.apply().status.success());
    let real = elsewhere.join("real.db");
    std::fs::rename(machine.db(), &real).unwrap();
    symlink(&real, machine.db()).unwrap();
    set_mode(&elsewhere, 0o777);
    // What the warning names is the directory with every link resolved.
    let elsewhere = elsewhere.canonicalize().unwrap();

    let out = machine.cfgd(&["log"]);

    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(mode(&elsewhere), 0o777, "{}", said(&out));
    assert_eq!(warnings(&out, &machine.db()), 0, "{}", said(&out));
    assert_eq!(warnings(&out, &elsewhere), 1, "{}", said(&out));
    let one_line = said(&out).split_whitespace().collect::<Vec<_>>().join(" ");
    let result =
        "elsewhere and put files of their own in it, so cfgd records no hash of a secret there: ";
    assert!(one_line.contains(result), "{one_line}");
    assert!(
        one_line.contains("is a link to real.db in it"),
        "{one_line}"
    );
}

/// The directory is private, and the user it belongs to is not this one.
#[cfg(unix)]
#[test]
fn a_linked_store_in_another_users_directory_is_named_with_whose_it_is_as_root() {
    if !cfgd_core::is_root() {
        return;
    }
    let machine = Machine::new();
    let elsewhere = machine.root.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    assert!(machine.apply().status.success());
    let real = elsewhere.join("real.db");
    std::fs::rename(machine.db(), &real).unwrap();
    symlink(&real, machine.db()).unwrap();
    set_mode(&elsewhere, 0o700);
    chown(&elsewhere, Some(SOMEONE_ELSE), Some(SOMEONE_ELSE)).unwrap();
    let elsewhere = elsewhere.canonicalize().unwrap();

    let out = machine.cfgd(&["log"]);

    assert!(out.status.success(), "{}", said(&out));
    assert_eq!(warnings(&out, &elsewhere), 1, "{}", said(&out));
    let one_line = said(&out).split_whitespace().collect::<Vec<_>>().join(" ");
    let why = "is a link to real.db in it, and elsewhere belongs to";
    assert!(one_line.contains(why), "{one_line}");
}

/// The default directory is cfgd's whatever is in it.
#[test]
fn the_default_state_directory_is_private_with_other_files_in_it() {
    let home = tempfile::tempdir().unwrap();
    let _home = cfgd_core::with_test_home_guard(home.path());
    let _dir = cfgd_core::with_test_dir_env(cfgd_core::CFGD_STATE_DIR_ENV, None);
    let _systemd = cfgd_core::with_test_dir_env("STATE_DIRECTORY", None);
    let dir = cfgd_core::state::default_state_dir().unwrap();
    assert!(dir.starts_with(home.path()), "{dir:?}");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("notes.txt"), "mine").unwrap();
    let_every_user_read(&dir);

    drop(cfgd_core::state::StateStore::open_in_dir(&dir).unwrap());

    assert!(only_its_owner_reads(&dir));
}
