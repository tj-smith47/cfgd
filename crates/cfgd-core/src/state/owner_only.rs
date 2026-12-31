//! Keeping every other user out of the state store's files and directory, and
//! saying so when that fails.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use super::StateStore;
use crate::PathDisplayExt;
use crate::errors::{Result, StateError};

/// The stores and state directories other users may be able to read, and the
/// stores whose owner may not be told a secret's hash, each with the warning
/// about it until [`take_exposed_stores`] hands that out.
static EXPOSED: Mutex<BTreeMap<PathBuf, Option<String>>> = Mutex::new(BTreeMap::new());

/// The state directories cfgd restricted, found another user's log in, and could
/// not give their mode back: that mode no longer says who could write in them.
static DISTRUSTED: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// Whether `dir` is in [`DISTRUSTED`].
fn is_distrusted(dir: &Path) -> bool {
    let distrusted = DISTRUSTED.lock().unwrap_or_else(PoisonError::into_inner);
    distrusted.contains(dir)
}

/// Remember `warning` about the store or directory at `path`, unless one is
/// known already.
fn expose(path: &Path, warning: String) {
    let mut exposed = EXPOSED.lock().unwrap_or_else(PoisonError::into_inner);
    exposed.entry(path.to_path_buf()).or_insert(Some(warning));
}

/// The warning about each store or state directory other users may be able to
/// read, and each store whose owner may not be told a secret's hash, once per
/// path and process. A command prints them when it ends; the daemon logs them.
pub fn take_exposed_stores() -> Vec<String> {
    let mut exposed = EXPOSED.lock().unwrap_or_else(PoisonError::into_inner);
    exposed.values_mut().filter_map(Option::take).collect()
}

/// Whether a state store stands at `db`. A path that cannot be looked at is an
/// error: the store behind it may hold what the caller would report missing.
///
/// # Errors
///
/// [`StateError::DirectoryOfAnotherUser`] when the store's directory is another
/// user's and this one cannot enter it, [`StateError::StoreOfAnotherUser`] when
/// the system answers for the store itself, and [`StateError::FilesystemIo`]
/// when anything else on the way refuses this user.
pub fn store_exists(db: &Path) -> Result<bool> {
    match db.try_exists() {
        Err(e) if e.kind() != std::io::ErrorKind::NotADirectory => {
            let refused = StateError::FilesystemIo {
                path: db.to_path_buf(),
                source: e,
            };
            Err(name_the_owner(db, refused.into()))
        }
        found => Ok(found.unwrap_or(false)),
    }
}

/// `bytes` in a file only its owner can read, in `path`'s directory and under
/// another name until the caller gives it `path`'s.
pub(super) fn private_file(path: &Path, bytes: &[u8]) -> std::io::Result<tempfile::TempPath> {
    use std::io::Write;
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    // A filesystem that keeps no access lists still gets its store: opening it
    // reports that other users can read it.
    #[cfg(windows)]
    let _ = restrict_file(file.path(), None);
    file.write_all(bytes)?;
    Ok(file.into_temp_path())
}

/// Create the state directory `dir`, open to its owner alone, when it is not
/// there yet. Its parents get the usual permissions. A directory that is there
/// already is left as it is: opening the store in it restricts it, unless it holds
/// what cfgd did not make, or, when root opens it, a log made while others could
/// write in it.
///
/// # Errors
///
/// Those of [`std::fs::create_dir_all`].
pub fn create_state_dir(dir: &Path) -> std::io::Result<()> {
    if let Some(parent) = dir.parent() {
        // The last call below reports a parent that could not be made.
        let _ = std::fs::create_dir_all(parent);
    }
    #[cfg(unix)]
    let made = {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(dir)
    };
    #[cfg(windows)]
    let made = std::fs::create_dir(dir);
    if made.is_ok() {
        // One that keeps no access list is reported when the store is opened.
        #[cfg(windows)]
        let _ = restrict_file(dir, None);
        return Ok(());
    }
    std::fs::create_dir_all(dir)
}

/// Refuse the state directory `dir` when this user cannot write in it, saying
/// whose the store or the directory is when another user's keeps this one out.
///
/// # Errors
///
/// [`StateError::DirectoryOfAnotherUser`], [`StateError::StoreOfAnotherUser`],
/// or [`StateError::DirectoryNotWritable`] when neither is the reason.
pub fn check_dir_writable(dir: &Path) -> Result<()> {
    if let crate::DirWritable::NotWritable = crate::probe_dir_writable(dir) {
        let refused = StateError::DirectoryNotWritable {
            path: dir.to_path_buf(),
        };
        return Err(name_the_owner(
            &dir.join(super::STATE_DB_FILENAME),
            refused.into(),
        ));
    }
    Ok(())
}

/// The names cfgd gives what it keeps in its state directory.
const STATE_DIR_ENTRIES: &[&str] = &[
    super::STATE_DB_FILENAME,
    super::PENDING_CONFIG_FILENAME,
    super::MACOS_CONFIG_PINNED_SENTINEL,
    crate::APPLY_LOCK_FILENAME,
    crate::LOCKS_SUBDIR,
    crate::backup::DEFAULT_DESTINATION_SUBDIR,
    crate::config::DEFAULT_COMPLIANCE_SUBDIR,
    crate::providers::skill::CREATED_DIRS_FILENAME,
    crate::server_client::DEVICE_CREDENTIAL_FILENAME,
];

/// The suffixes SQLite gives the files it keeps beside a database.
const LOG_SUFFIXES: [&str; 3] = ["-journal", "-wal", "-shm"];

/// Whether cfgd made the entry `name` of a state directory: one of its files,
/// or one it is still writing and will rename or delete.
fn is_cfgds_entry(name: &str) -> bool {
    STATE_DIR_ENTRIES.contains(&name)
        || name
            .strip_prefix(super::STATE_DB_FILENAME)
            .is_some_and(|suffix| LOG_SUFFIXES.contains(&suffix))
        || [".tmp", crate::WRITE_PROBE_PREFIX]
            .iter()
            .any(|prefix| name.starts_with(prefix))
}

/// Why cfgd leaves the permissions of the directory `dir` as they are, or `None`
/// for one that is cfgd's to restrict: a default state directory, or one that
/// `--state-dir` or `CFGD_STATE_DIR` names and that holds nothing but cfgd's own
/// files. One that cannot be listed may hold more, and a sticky one is shared by
/// every user on purpose.
fn left_as_found(dir: &Path) -> Option<String> {
    use crate::Scope::{System, User};
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if std::fs::metadata(dir).is_ok_and(|found| found.mode() & STICKY != 0) {
            return Some("its sticky bit shares it with every user".to_string());
        }
    }
    let is_default = [User, System].iter().any(|scope| {
        // home-optional-ok: with no home there is no per-user directory to compare
        super::scope_state_dir(*scope).is_ok_and(|default| default == dir)
    });
    if is_default {
        return None;
    }
    let listed: std::io::Result<Vec<_>> = std::fs::read_dir(dir)
        .and_then(|entries| entries.map(|entry| Ok(entry?.file_name())).collect());
    match listed {
        Err(e) => Some(format!("it cannot be listed: {e}")),
        Ok(names) => names
            .iter()
            .filter(|name| !name.to_str().is_some_and(is_cfgds_entry))
            .min()
            .map(|name| format!("it holds {}", named(Path::new(name)))),
    }
}

/// Restrict the directory the store at `db` is in when it is cfgd's, and answer
/// which directory other users may still be able to open, and why. `logs` are the
/// log files SQLite keeps in it for the store.
fn open_dir_of<'a>(db: &'a Path, logs: &[PathBuf]) -> Option<(&'a Path, String)> {
    let dir = db.parent().filter(|dir| !dir.as_os_str().is_empty())?;
    let holds_log = || logs.iter().any(|log| log.symlink_metadata().is_ok());
    let open = match left_as_found(dir) {
        None => restrict_dir(dir, db, &holds_log),
        Some(why) if lets_others_in(dir) => Some(format!(
            "its permissions are left as they are because {why}"
        )),
        Some(_) => None,
    };
    let stranger = stranger_among([owner_of(dir)], db).map(|owner| belongs_to(dir, &owner));
    let open = if cfg!(unix) {
        // A Unix mode keeps everyone out but the user who owns the directory.
        stranger.or(open)
    } else {
        open.map(|why| stranger.unwrap_or(why))
    };
    Some((dir, open?))
}

/// Restrict cfgd's directory `dir`, which holds the store at `db`, or say why it
/// is left. `holds_log` looks for a log of the store in it.
///
/// A directory other users can write in keeps its mode while it holds one when
/// root opens it. SQLite run by root gives a log to the database's owner, and the
/// user who made it can still hold it open, so the directory's mode is all that
/// tells the next open whose it may be. The last connection to close deletes the
/// log, and the open after that restricts the directory. Run by anyone else SQLite
/// leaves a log to the user who made it, and it is refused as theirs.
///
/// The look that decides comes after the mode is restricted, when nobody else can
/// add a file, and a log it finds gives the directory its mode back. The look
/// before it spares a directory that already holds one: another process would
/// otherwise find it private for a moment and trust the log.
#[cfg(unix)]
pub(super) fn restrict_dir(dir: &Path, db: &Path, holds_log: &dyn Fn() -> bool) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    if !crate::is_root() || !lets_others_replace(dir, db) {
        return restrict_file(dir, None).err();
    }
    const HELD: &str = "holds a log made while others could write in it";
    let left = format!("its permissions are left as they are because it {HELD}");
    if holds_log() {
        return Some(left);
    }
    let found = std::fs::symlink_metadata(dir);
    let refused = restrict_file(dir, None).err();
    if refused.is_some() || !holds_log() {
        return refused;
    }
    match found.and_then(|found| crate::set_mode_nofollow_unopened(dir, found.mode() & 0o7777)) {
        Ok(()) => Some(left),
        Err(e) => {
            let mut distrusted = DISTRUSTED.lock().unwrap_or_else(PoisonError::into_inner);
            distrusted.insert(dir.to_path_buf());
            Some(format!("it {HELD}, and its mode cannot be put back: {e}"))
        }
    }
}

/// The Windows arm: SQLite changes no owner there, so a log another user made is
/// refused as theirs on every open.
#[cfg(windows)]
fn restrict_dir(dir: &Path, _db: &Path, _holds_log: &dyn Fn() -> bool) -> Option<String> {
    restrict_file(dir, None).err()
}

/// The mode bit that keeps the entries of a directory everyone writes in to
/// their owners.
#[cfg(unix)]
const STICKY: u32 = 0o1000;

/// Whether another user can enter or list the directory `dir`. One that cannot
/// be looked at may let them.
#[cfg(unix)]
fn lets_others_in(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(dir).map_or(true, |found| found.mode() & 0o055 != 0)
}

#[cfg(windows)]
fn lets_others_in(dir: &Path) -> bool {
    let access = resolved(dir).and_then(|real| crate::file_access(&real));
    access.map_or(true, |access| {
        !is_private_dir(&access.allowed, &access.owner)
    })
}

/// Whether another user can put a file of their own in the directory `dir`, which
/// holds the store at `db`: in place of the database, or as a log SQLite has yet
/// to make. They can read what is written to that one. The files themselves are
/// private, so a directory that only lets others enter or list it gives none of
/// their content away.
///
/// The directory's owner can always do so, whatever its mode, and is another user
/// unless it is this one, root or the store's owner. So can the group or everyone
/// when the mode lets them both write in the directory and enter it. A sticky
/// directory keeps them from the files that are there and lets them add a log.
#[cfg(unix)]
fn lets_others_replace(dir: &Path, db: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(dir).map_or(true, |found| {
        stranger_among([Some(found.uid())], db).is_some()
            || [0o030, 0o003]
                .iter()
                .any(|both| found.mode() & both == *both)
    })
}

/// The Windows arm, which asks the access list who can add and delete files.
#[cfg(windows)]
fn lets_others_replace(dir: &Path, _db: &Path) -> bool {
    let access = resolved(dir).and_then(|real| crate::file_access(&real));
    let (Ok(user), Ok(mut access)) = (crate::process_user(), access) else {
        return true;
    };
    access.replacers.push(access.owner);
    !lets_in_nobody_else(&access.replacers, &user, &user)
}

/// Whether a directory `owner` owns, whose access list lets `allowed` in, is open
/// to no one but the account `user` this process runs as, `LocalSystem` and
/// Administrators. An owner can always change the list, so it is one of those
/// too. Every account is a security identifier string.
///
/// Windows gives a directory an elevated run made to the Administrators group,
/// with the entries of the directory it is in. In a user's own folders those
/// name the user, whose later runs are not elevated.
#[cfg(any(windows, test))]
fn lets_in_nobody_else(allowed: &[String], owner: &str, user: &str) -> bool {
    let private_to = [user, crate::SYSTEM_SID, crate::ADMINISTRATORS_SID];
    private_to.contains(&owner) && allowed.iter().all(|sid| private_to.contains(&sid.as_str()))
}

/// [`lets_in_nobody_else`] for a directory and the account this process runs as.
#[cfg(windows)]
fn is_private_dir(allowed: &[String], owner: &str) -> bool {
    crate::process_user().is_ok_and(|user| lets_in_nobody_else(allowed, owner, &user))
}

/// Create the store at `db` readable by its owner alone when there is none, and
/// restrict the one there is, before SQLite opens it. Answers what
/// [`restrict_files`] does.
///
/// A store or directory that stays readable is remembered for [`take_exposed_stores`].
pub(super) fn restrict(db: &Path) -> Result<bool> {
    use std::io::ErrorKind;
    let missing = std::fs::symlink_metadata(db).is_err_and(|e| e.kind() == ErrorKind::NotFound);
    if missing {
        // Another process creating the same store may be the one that names it.
        // unrecorded-write-ok: cfgd's own state store, created empty
        let created = private_file(db, b"").and_then(|file| match crate::persist_new(file, db) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => Err(e),
            _ => Ok(()),
        });
        created.map_err(|source| StateError::FilesystemIo {
            path: db.to_path_buf(),
            source,
        })?;
    }
    Ok(restrict_files(db))
}

/// Restrict the store at `db`, the log files beside it and the directory they
/// are in. Answers whether other users are known to be kept from reading those
/// files, and from putting others in their place.
///
/// SQLite gives a log file the database file's mode on Unix. On Windows it takes
/// the directory's access list, so an open calls this again once SQLite has made
/// the logs: they then stay until the last connection to the store closes, and
/// SQLite makes no other while one is open.
pub(super) fn restrict_files(db: &Path) -> bool {
    // SQLite keeps the logs beside the file a linked database leads to.
    let real = resolved(db).unwrap_or_else(|_| db.to_path_buf());
    let logs = LOG_SUFFIXES.map(|suffix| {
        let mut log = real.clone().into_os_string();
        log.push(suffix);
        PathBuf::from(log)
    });
    let mut private = true;
    // The directories come first: a log another user makes in one until then is
    // still theirs when the logs are looked at.
    let linked = linked_dir_of(db, &real);
    // A link can lead the store out of the directory it is named in.
    if let Some(dir) = linked
        && lets_others_replace(dir, db)
    {
        private = false;
        let whose = stranger_among([owner_of(dir)], db)
            .map(|owner| format!(", and {}", belongs_to(dir, &owner)))
            .unwrap_or_default();
        expose(
            dir,
            format!(
                "Other users may be able to read {} and put files of their own in it, so cfgd \
                 records no hash of a secret there: {} is a link to {} in it{whose}",
                dir.posix(),
                db.posix(),
                named(&real)
            ),
        );
    }
    let logs_beside_it = if linked.is_some() { &[][..] } else { &logs };
    if let Some((dir, reason)) = open_dir_of(db, logs_beside_it) {
        let result = if lets_others_replace(dir, db) || is_distrusted(dir) {
            private = false;
            " and put files of their own in it, so cfgd records no hash of a secret there"
        } else {
            ""
        };
        expose(
            dir,
            format!(
                "Other users may be able to read {}{result}: {reason}",
                dir.posix()
            ),
        );
    }
    private &= !db.parent().is_some_and(is_distrusted);
    // Every file is tried: one that refuses leaves none of the others readable.
    let failure = logs
        .iter()
        .map(|log| restrict_file(log, Some(&real)))
        .fold(restrict_file(db, None).err(), |first, next| {
            first.or(next.err())
        });
    if let Some(reason) = failure {
        private = false;
        expose(
            db,
            format!(
                "Other users may be able to read {}, so cfgd records no hash of a secret there: \
                 {reason}",
                db.posix()
            ),
        );
    }
    private
}

/// The directory of `real`, the file the store at `db` leads to, when it is
/// another one than `db`'s.
fn linked_dir_of<'a>(db: &Path, real: &'a Path) -> Option<&'a Path> {
    let dir = real.parent()?;
    let named = match db.parent()? {
        here if here.as_os_str().is_empty() => Path::new("."),
        named => named,
    };
    resolved(named)
        .map_or(true, |named| named != dir)
        .then_some(dir)
}

/// The file `path` leads to, spelled as the by-name Windows calls take it.
fn resolved(path: &Path) -> std::io::Result<PathBuf> {
    let real = std::fs::canonicalize(path)?;
    Ok(crate::strip_verbatim_path(&real).into_owned())
}

/// `path`'s file name, for a warning, or all of it when it ends in none.
fn named(path: &Path) -> std::path::Display<'_> {
    Path::new(path.file_name().unwrap_or(path.as_os_str())).display() // native-ok: a file name in a warning
}

/// Take every other user's access to the file or directory `path` away, or say
/// why it is left. A missing file has none, and is restricted once SQLite makes it.
///
/// `store` is the database file `path` is a log of. An elevated run's log
/// belongs to the Administrators group on Windows, and the database's owner has
/// to read it as well. A log someone else made is refused whatever its
/// permissions: they can read all that is written to it.
///
/// Nothing here opens the file: closing a descriptor of its own on a SQLite
/// file would drop the locks this process holds on it.
#[cfg(unix)]
pub(super) fn restrict_file(path: &Path, store: Option<&Path>) -> std::result::Result<(), String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    const OTHERS: u32 = 0o077;
    let name = named(path);
    let failed = |e: &dyn std::fmt::Display| format!("{name}: {e}");
    let found = match std::fs::symlink_metadata(path) {
        Ok(found) => found,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(failed(&e)),
    };
    if let Some(reason) = store.and_then(|store| foreign_log(path, store)) {
        return Err(reason);
    }
    if found.is_symlink() {
        return match std::fs::metadata(path) {
            Ok(target) if target.mode() & OTHERS == 0 => Ok(()),
            _ => Err(format!("{name} is a symbolic link")),
        };
    }
    let mode = found.mode() & 0o7777;
    if mode & OTHERS == 0 {
        return Ok(());
    }
    if !is_this_user(&found.uid()) {
        return Err(belongs_to(path, &found.uid()));
    }
    // A directory has one link for each directory in it.
    if !found.is_dir() && found.nlink() > 1 {
        return Err(format!("{name} is a hard link to a file with another name"));
    }
    crate::set_mode_nofollow_unopened(path, mode & !OTHERS).map_err(|e| failed(&e))?;
    let left = std::fs::symlink_metadata(path).map_err(|e| failed(&e))?;
    match left.permissions().mode() & OTHERS {
        0 => Ok(()),
        _ => Err(format!("{name} keeps its mode on this filesystem")),
    }
}

/// The Windows arm: access lists take the place of modes, and the file keeps
/// its own list, so opening its directory to more users never opens the file.
#[cfg(windows)]
pub(super) fn restrict_file(path: &Path, store: Option<&Path>) -> std::result::Result<(), String> {
    use std::io::ErrorKind;
    let name = named(path);
    let gone = |e: &std::io::Error| e.kind() == ErrorKind::NotFound;
    // Another process closing the store deletes its logs at any moment.
    let failed = |e: std::io::Error| match std::fs::symlink_metadata(path) {
        Err(now) if gone(&now) => Ok(()),
        _ => Err(format!("{name}: {e}")),
    };
    let found = match std::fs::symlink_metadata(path) {
        Ok(found) => found,
        Err(e) if gone(&e) => return Ok(()),
        Err(e) => return failed(e),
    };
    if let Some(reason) = store.and_then(|store| foreign_log(path, store)) {
        return Err(reason);
    }
    if found.is_symlink() {
        let target = resolved(path).and_then(|real| crate::file_access(&real));
        return match target {
            Ok(access) if access.keeps_others_out(&access.owner) => Ok(()),
            Ok(access) if path.is_dir() && is_private_dir(&access.allowed, &access.owner) => Ok(()),
            _ => Err(format!("{name} is a symbolic link")),
        };
    }
    let access = match crate::file_access(path) {
        Ok(access) => access,
        Err(e) => return failed(e),
    };
    let owner = match store.map(crate::file_access).transpose() {
        Ok(store) => store.map_or_else(|| access.owner.clone(), |store| store.owner),
        Err(e) => return failed(e),
    };
    match access.is_settled(path, &owner) {
        // A list narrower than cfgd's is written again, because a store whose
        // list is another one is given no hash of a secret.
        Ok(true) if lets_in_exactly(&access.allowed, &owner) => return Ok(()),
        Ok(_) => {}
        Err(e) => return failed(e),
    }
    let private = access.keeps_others_out(&owner)
        || (found.is_dir() && is_private_dir(&access.allowed, &owner));
    let refused = if !is_this_user(&access.owner) {
        Some(belongs_to(path, &access.owner))
    } else if found.is_dir() {
        None
    } else {
        match crate::hard_link_count(path) {
            Ok(1) => None,
            Ok(_) => Some(format!("{name} is a hard link to a file with another name")),
            Err(e) => return failed(e),
        }
    };
    match refused {
        // The list it has keeps everyone else out, and is not this user's to
        // change.
        Some(_) if private => Ok(()),
        Some(reason) => Err(reason),
        None => crate::restrict_access(path, &access, &owner).or_else(failed),
    }
}

/// Whose the log file `path` of the store at `store` is, when it is neither the
/// store's owner's, this user's nor the system's own. A link is asked about
/// itself as well as about the file it leads to.
fn foreign_log(path: &Path, store: &Path) -> Option<String> {
    let stranger = stranger_among([own_owner_of(path), owner_of(path)], store)?;
    Some(belongs_to(path, &stranger))
}

/// The first of `owners` that is neither the owner of the store at `store`, this
/// user nor the system.
fn stranger_among<const N: usize>(owners: [Option<Owner>; N], store: &Path) -> Option<Owner> {
    let store = owner_of(store);
    owners.into_iter().flatten().find(|owner| {
        !is_this_user(owner) && !trusts_log_of(owner, store.as_ref(), &SYSTEM_ACCOUNTS)
    })
}

/// The reason for a warning about the file or directory `path`, which `owner` owns.
fn belongs_to(path: &Path, owner: &Owner) -> String {
    format!("{} belongs to {}", named(path), account_name(owner))
}

/// Whether a store `store` owns (`None` when that cannot be read) may be written
/// through a log file `log` owns, which this user does not: the store's owner
/// and the accounts in `system` read the store itself.
fn trusts_log_of<A, S>(log: &A, store: Option<&A>, system: &[S]) -> bool
where
    A: PartialEq + PartialEq<S>,
{
    store == Some(log) || system.iter().any(|account| log == account)
}

/// The accounts that can read every file here.
#[cfg(unix)]
const SYSTEM_ACCOUNTS: [Owner; 1] = [0];
#[cfg(windows)]
const SYSTEM_ACCOUNTS: [&str; 2] = [crate::SYSTEM_SID, crate::ADMINISTRATORS_SID];

/// Who owns a file: a user ID on Unix, a security identifier string on Windows.
#[cfg(unix)]
type Owner = u32;
#[cfg(windows)]
type Owner = String;

/// The owner of the file `path` leads to, or `None` when it cannot be read.
fn owner_of(path: &Path) -> Option<Owner> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).ok().map(|found| found.uid())
    }
    #[cfg(windows)]
    {
        let real = resolved(path).ok()?;
        crate::file_access(&real).ok().map(|access| access.owner)
    }
}

/// The owner of `path` itself, a link included, or `None` when it cannot be read.
fn own_owner_of(path: &Path) -> Option<Owner> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::symlink_metadata(path)
            .ok()
            .map(|found| found.uid())
    }
    #[cfg(windows)]
    {
        crate::file_access(path).ok().map(|access| access.owner)
    }
}

#[cfg(windows)]
use crate::{account_name, is_this_user};

/// Whether `allowed`, the accounts an access list lets in, are `owner`,
/// `LocalSystem` and Administrators: the list cfgd gives a store.
#[cfg(any(windows, test))]
fn lets_in_exactly(allowed: &[String], owner: &str) -> bool {
    use std::collections::BTreeSet;
    let allowed: BTreeSet<&str> = allowed.iter().map(String::as_str).collect();
    allowed == BTreeSet::from([owner, crate::SYSTEM_SID, crate::ADMINISTRATORS_SID])
}

/// Whether a process running as `user` may record the hash of a secret it wrote
/// to a file `target` owns (`None` when that cannot be read), in a store `store`
/// owns whose access list lets `allowed` in. Every account is a security
/// identifier string.
///
/// A store is told of every file its own owner writes and, whoever writes it, of
/// a file that owner owns too. A service running as `LocalSystem` and each
/// administrator's elevated run also share a store that `LocalSystem` or the
/// Administrators group owns, for the files those own. A store another user owns
/// is told of no other file: nothing says that user may read it.
#[cfg(any(windows, test))]
fn windows_shares_store(
    user: &str,
    elevated: bool,
    store: &str,
    allowed: &[String],
    target: Option<&str>,
) -> bool {
    let administers = elevated || user == crate::SYSTEM_SID;
    let machines = [crate::SYSTEM_SID, crate::ADMINISTRATORS_SID];
    let shared = |target: &str| target == user || machines.contains(&target);
    lets_in_exactly(allowed, store)
        && (user == store
            || target == Some(store)
            || (administers && machines.contains(&store) && target.is_some_and(shared)))
}

/// What `windows_shares_store` answers there, for Unix: a store another user
/// owns is told the hash of a secret in a file of that user's alone, whoever
/// runs cfgd, root included.
#[cfg(unix)]
fn unix_shares_store(user: Owner, store: Owner, target: Option<Owner>) -> bool {
    user == store || target == Some(store)
}

/// Whether this process may record in the store at `db` the hash of a secret it
/// wrote to `target`. An owner that cannot be read is nobody's.
#[cfg(unix)]
fn may_record_hash(db: &Path, target: &Path) -> bool {
    let user = nix::unistd::geteuid().as_raw();
    owner_of(db).is_some_and(|store| unix_shares_store(user, store, owner_of(target)))
}

#[cfg(windows)]
fn may_record_hash(db: &Path, target: &Path) -> bool {
    let store = resolved(db).and_then(|real| crate::file_access(&real));
    let (Ok(user), Ok(store)) = (crate::process_user(), store) else {
        return false;
    };
    windows_shares_store(
        &user,
        crate::is_root(),
        &store.owner,
        &store.allowed,
        owner_of(target).as_deref(),
    )
}

#[cfg(unix)]
fn is_this_user(uid: &Owner) -> bool {
    *uid == nix::unistd::geteuid().as_raw()
}

#[cfg(unix)]
fn account_name(uid: &Owner) -> String {
    match nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(*uid)) {
        Ok(Some(user)) => user.name,
        _ => format!("user {uid}"),
    }
}

/// `error`, or whose the store at `db` is when it could not be opened because
/// it, or the directory it is in, is another user's and this one is refused.
pub(super) fn name_the_owner(
    db: &Path,
    error: crate::errors::CfgdError,
) -> crate::errors::CfgdError {
    if let Some(owner) = owner_refusing(db, Opened::File) {
        // What this user cannot read says nothing about who else can.
        let real = resolved(db).ok();
        let dirs = [db.parent(), real.as_deref().and_then(Path::parent)];
        EXPOSED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|path, _| path != db && !dirs.contains(&Some(path.as_path())));
        return StateError::StoreOfAnotherUser {
            path: db.to_path_buf(),
            owner,
        }
        .into();
    }
    // A file in a closed directory cannot be asked whose it is. The directory
    // can, from the one above it.
    let closed = db.parent().and_then(|dir| {
        let owner = owner_refusing(dir, Opened::Directory)?;
        Some(StateError::DirectoryOfAnotherUser {
            path: dir.to_path_buf(),
            owner,
        })
    });
    closed.map_or(error, Into::into)
}

/// Whether the path [`owner_refusing`] asks about is the store or its directory.
#[derive(Clone, Copy)]
enum Opened {
    File,
    Directory,
}

/// The other user `path` belongs to, when this one cannot read the file or
/// enter the directory it is.
#[cfg(unix)]
fn owner_refusing(path: &Path, opened: Opened) -> Option<String> {
    use nix::fcntl::{AT_FDCWD, AtFlags};
    use nix::unistd::{AccessFlags, faccessat};
    let owner = owner_of(path).filter(|owner| !is_this_user(owner))?;
    let wanted = match opened {
        Opened::File => AccessFlags::R_OK,
        Opened::Directory => AccessFlags::X_OK,
    };
    faccessat(AT_FDCWD, path, wanted, AtFlags::AT_EACCESS)
        .is_err()
        .then(|| account_name(&owner))
}

#[cfg(windows)]
fn owner_refusing(path: &Path, opened: Opened) -> Option<String> {
    use std::io::ErrorKind::PermissionDenied;
    // `File::open` refuses every directory, whoever may list it.
    let tried = match opened {
        Opened::File => std::fs::File::open(path).map(drop),
        Opened::Directory => std::fs::read_dir(path).map(drop),
    };
    if !tried.is_err_and(|e| e.kind() == PermissionDenied) {
        return None;
    }
    match crate::file_access(path) {
        Ok(access) if is_this_user(&access.owner) => None,
        Ok(access) => Some(account_name(&access.owner)),
        // Windows always lets an owner read who owns the file, so being refused
        // that says the file is someone else's and hides whose.
        Err(e) if e.kind() == PermissionDenied => Some("another user or an elevated run".into()),
        Err(_) => None,
    }
}

impl StateStore {
    /// What [`Self::may_hold_hash_of_secret`] answers, with nothing remembered:
    /// for content nothing says holds a secret.
    pub(super) fn keeps_hash_of_secret(&self, target: &Path) -> bool {
        self.db_path()
            .is_none_or(|db| self.owner_only && may_record_hash(db, target))
    }

    /// Whether the hash of a secret written to `target` may be recorded here:
    /// whoever reads one can check a guess at the secret against it, so the
    /// store is readable by its owner alone, and that owner is this user or
    /// the target file's own. On Windows an elevated run and a service also
    /// share a store that `LocalSystem` or the Administrators group owns, for
    /// the files those own.
    ///
    /// A store another user owns is remembered for [`take_exposed_stores`], as
    /// one others can read was when it opened.
    pub(crate) fn may_hold_hash_of_secret(&self, target: &Path) -> bool {
        if self.keeps_hash_of_secret(target) {
            return true;
        }
        let Some(db) = self.db_path().filter(|_| self.owner_only) else {
            return false;
        };
        let name = |owner: Option<Owner>| {
            owner.map_or_else(
                || "an unknown user".to_string(),
                |owner| account_name(&owner),
            )
        };
        expose(
            db,
            format!(
                "No hash of a secret is recorded in {}: it belongs to {}, and {} belongs to {}",
                db.posix(),
                name(owner_of(db)),
                target.posix(),
                name(owner_of(target))
            ),
        );
        false
    }
}

#[cfg(test)]
mod tests {
    use crate::{ADMINISTRATORS_SID as ADMINISTRATORS, SYSTEM_SID as SYSTEM};

    const ALICE: &str = "S-1-5-21-1-2-3-1001";
    const BOB: &str = "S-1-5-21-1-2-3-1002";

    /// [`super::windows_shares_store`] for a store with the list cfgd gives it.
    fn asks(user: &str, elevated: bool, store: &str, target: &str) -> bool {
        let allowed = [store, SYSTEM, ADMINISTRATORS].map(str::to_string);
        super::windows_shares_store(user, elevated, store, &allowed, Some(target))
    }

    /// Each row is `(allowed, owner, user)`.
    #[test]
    fn a_directory_this_user_or_the_machine_owns_and_that_names_no_one_else_is_private() {
        const USERS: &str = "S-1-5-32-545";
        const CREATOR: &str = "S-1-3-0";
        let private: &[(&[&str], &str, &str)] = &[
            // What an elevated run of ALICE's left in her own folders.
            (&[ALICE, SYSTEM, ADMINISTRATORS], ADMINISTRATORS, ALICE),
            (&[ALICE], ADMINISTRATORS, ALICE),
            (&[SYSTEM, ADMINISTRATORS], ADMINISTRATORS, ALICE),
            (&[ALICE, SYSTEM, ADMINISTRATORS], ALICE, ALICE),
            (&[SYSTEM, ADMINISTRATORS], SYSTEM, ALICE),
            (&[], ADMINISTRATORS, ALICE),
        ];
        let open: &[(&[&str], &str, &str)] = &[
            // Another user's folders, asked about by ALICE.
            (&[BOB, SYSTEM, ADMINISTRATORS], ADMINISTRATORS, ALICE),
            (&[ALICE, BOB], ADMINISTRATORS, ALICE),
            // A standard user owns it, and can write any list for it.
            (&[ALICE, BOB, SYSTEM, ADMINISTRATORS], BOB, ALICE),
            (&[ALICE, SYSTEM, ADMINISTRATORS], BOB, ALICE),
            (&[ALICE, SYSTEM, ADMINISTRATORS], ALICE, SYSTEM),
            (&[ALICE, USERS], ADMINISTRATORS, ALICE),
            (&[ALICE, CREATOR], ALICE, ALICE),
            (&["S-1-1-0"], ALICE, ALICE),
            (&["an entry of type 9"], ALICE, ALICE),
        ];
        for (rows, answer) in [(private, true), (open, false)] {
            for row @ (allowed, owner, user) in rows {
                let allowed: Vec<String> = allowed.iter().map(ToString::to_string).collect();
                assert_eq!(
                    super::lets_in_nobody_else(&allowed, owner, user),
                    answer,
                    "{row:?}"
                );
            }
        }
    }

    /// Each row is `(log, store)`, the two owners. This user's own log is not
    /// asked about.
    #[test]
    fn a_log_is_trusted_when_the_stores_owner_or_the_system_made_it() {
        let windows = [SYSTEM, ADMINISTRATORS];
        for (log, store, trusted) in [
            (ALICE, Some(ALICE), true),
            (SYSTEM, Some(ALICE), true),
            (ADMINISTRATORS, Some(ALICE), true),
            (ADMINISTRATORS, None, true),
            (BOB, Some(ALICE), false),
            (BOB, Some(SYSTEM), false),
            (BOB, Some(ADMINISTRATORS), false),
            (BOB, None, false),
        ] {
            let answer = super::trusts_log_of(&log, store.as_ref(), &windows);
            assert_eq!(answer, trusted, "{log} {store:?}");
        }
        for (log, store, trusted) in [
            (1001_u32, Some(1001), true),
            (0, Some(1001), true),
            (0, None, true),
            (1002, Some(1001), false),
            (1002, Some(0), false),
            (1002, None, false),
        ] {
            let answer = super::trusts_log_of(&log, store.as_ref(), &[0]);
            assert_eq!(answer, trusted, "{log} {store:?}");
        }
    }

    /// Each row is `(user, elevated, store, target)`.
    type Row = (&'static str, bool, &'static str, &'static str);

    #[test]
    fn a_store_records_for_its_owner_for_its_owners_files_and_among_administrators() {
        let records: &[Row] = &[
            // The process owns the store, whoever owns the file.
            (ALICE, false, ALICE, ALICE),
            (ALICE, false, ALICE, BOB),
            (ALICE, false, ALICE, ADMINISTRATORS),
            (ALICE, true, ALICE, ADMINISTRATORS),
            (SYSTEM, true, SYSTEM, ALICE),
            // One user owns the store and the file, whoever runs.
            (BOB, true, ALICE, ALICE),
            (BOB, false, ALICE, ALICE),
            (SYSTEM, true, ALICE, ALICE),
            (BOB, false, ADMINISTRATORS, ADMINISTRATORS),
            // The service and each administrator share the machine's store.
            (SYSTEM, true, ADMINISTRATORS, SYSTEM),
            (SYSTEM, false, ADMINISTRATORS, SYSTEM),
            (SYSTEM, true, ADMINISTRATORS, ADMINISTRATORS),
            (BOB, true, ADMINISTRATORS, BOB),
            (BOB, true, ADMINISTRATORS, SYSTEM),
            (BOB, true, SYSTEM, BOB),
            (BOB, true, SYSTEM, ADMINISTRATORS),
        ];
        let refuses: &[Row] = &[
            // The store is one user's, the file is not theirs.
            (BOB, true, ALICE, BOB),
            (BOB, true, ALICE, SYSTEM),
            (BOB, true, ALICE, ADMINISTRATORS),
            (SYSTEM, true, ALICE, SYSTEM),
            (SYSTEM, false, ALICE, ADMINISTRATORS),
            (BOB, false, ALICE, BOB),
            // The machine's store, and a file of a user who is not running.
            (BOB, true, ADMINISTRATORS, ALICE),
            (BOB, true, SYSTEM, ALICE),
            (SYSTEM, true, ADMINISTRATORS, ALICE),
            // The machine's store, and a run that is not elevated.
            (BOB, false, ADMINISTRATORS, BOB),
            (BOB, false, SYSTEM, ADMINISTRATORS),
        ];
        for (rows, answer) in [(records, true), (refuses, false)] {
            for row @ (user, elevated, store, target) in rows {
                assert_eq!(asks(user, *elevated, store, target), answer, "{row:?}");
            }
        }
    }

    #[test]
    fn a_file_whose_owner_cannot_be_read_is_recorded_in_the_users_own_store_alone() {
        let unread = |user, store: &str| {
            let allowed = [store, SYSTEM, ADMINISTRATORS].map(str::to_string);
            super::windows_shares_store(user, true, store, &allowed, None)
        };
        assert!(unread(ALICE, ALICE));
        assert!(!unread(BOB, ALICE));
        assert!(!unread(SYSTEM, ADMINISTRATORS));
    }

    #[test]
    fn a_store_with_another_list_than_cfgds_holds_no_hash() {
        let holds = |allowed: &[&str]| {
            let allowed: Vec<String> = allowed.iter().map(|sid| sid.to_string()).collect();
            super::windows_shares_store(ALICE, true, ALICE, &allowed, Some(ALICE))
        };
        assert!(holds(&[ADMINISTRATORS, ALICE, SYSTEM, ALICE]));
        assert!(!holds(&[ALICE, SYSTEM, ADMINISTRATORS, BOB]));
        assert!(!holds(&[ALICE, SYSTEM]));
        assert!(!holds(&[]));
    }

    #[cfg(unix)]
    #[test]
    fn a_store_another_user_owns_is_told_of_that_users_files_alone() {
        const ROOT: u32 = 0;
        const ALICE: u32 = 1001;
        const BOB: u32 = 1002;
        let asks = |user, store, target| super::unix_shares_store(user, store, target);
        for target in [ROOT, BOB] {
            assert!(!asks(ROOT, ALICE, Some(target)), "{target}");
            assert!(!asks(BOB, ALICE, Some(target)), "{target}");
        }
        assert!(!asks(ROOT, ALICE, None));
        assert!(asks(ROOT, ALICE, Some(ALICE)));
        for user in [ROOT, ALICE] {
            for target in [None, Some(ROOT), Some(ALICE), Some(BOB)] {
                assert!(asks(user, user, target), "{user} {target:?}");
            }
        }
    }

    /// Every identifier in what it visits.
    #[derive(Default)]
    struct Idents {
        names: Vec<String>,
        /// Set to read only what the value of an expression is made of: the last
        /// expression of a block, and the arguments of these functions and of an
        /// enum variant or a tuple struct.
        calls: Option<&'static [&'static str]>,
    }
    impl<'ast> syn::visit::Visit<'ast> for Idents {
        fn visit_ident(&mut self, ident: &'ast proc_macro2::Ident) {
            self.names.push(ident.to_string());
        }
        fn visit_block(&mut self, block: &'ast syn::Block) {
            let read = if self.calls.is_some() {
                block.stmts.len().saturating_sub(1)
            } else {
                0
            };
            for statement in &block.stmts[read..] {
                self.visit_stmt(statement);
            }
        }
        fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
            syn::visit::visit_expr(self, &call.func);
            let called = self.names.last().cloned().unwrap_or_default();
            let read = self.calls.is_none_or(|calls| {
                calls.contains(&called.as_str()) || called.starts_with(char::is_uppercase)
            });
            if read {
                for arg in &call.args {
                    syn::visit::Visit::visit_expr(self, arg);
                }
            }
        }
    }
    fn idents(visit: impl FnOnce(&mut Idents)) -> Vec<String> {
        let mut found = Idents::default();
        visit(&mut found);
        found.names
    }

    /// What production code joins onto the state directory, by the constant it
    /// names, with each name written any other way.
    ///
    /// The directory is a value a resolver returned or one called `state_dir` or
    /// `new_state`, or a name a `let`, a pattern or a closure gave one of those.
    #[derive(Default)]
    struct StateDirJoins {
        at: String,
        function: String,
        /// The names that hold the state directory in this function.
        dirs: Vec<String>,
        named: std::collections::BTreeSet<String>,
        unnamed: Vec<String>,
    }
    impl StateDirJoins {
        const DIRS: [&'static str; 2] = ["state_dir", "new_state"];
        const RESOLVERS: [&'static str; 6] = [
            "default_state_dir",
            "default_state_dir_for",
            "resolve_state_dir",
            "run_state_dir",
            "scope_state_dir",
            "system_state_dir",
        ];
        /// Moves the files its caller lists; the caller's list is read below.
        const MOVES_EACH: &'static str = "migrate_state_file";

        /// Whether `expr` is the state directory. What a call to anything but a
        /// resolver makes of it is not, and nor is a path joined onto it.
        fn is_dir(&self, expr: &syn::Expr) -> bool {
            let mut found = Idents {
                calls: Some(&Self::RESOLVERS),
                ..Idents::default()
            };
            syn::visit::visit_expr(&mut found, expr);
            !found.names.iter().any(|name| name == "join")
                && found.names.iter().any(|name| {
                    self.dirs.contains(name)
                        || Self::DIRS.contains(&name.as_str())
                        || Self::RESOLVERS.contains(&name.as_str())
                })
        }
        fn bind(&mut self, pattern: &syn::Pat) {
            self.dirs
                .extend(idents(|found| syn::visit::visit_pat(found, pattern)));
        }
        fn record(&mut self, onto: &syn::Expr, name: &syn::Expr) {
            match name {
                syn::Expr::Path(path) if path.path.segments.last().is_some_and(is_constant) => {
                    let constant = &path.path.segments.last().unwrap().ident;
                    self.named.insert(constant.to_string());
                }
                _ if self.function == Self::MOVES_EACH => {}
                // Builds the path of the directory itself.
                _ if Self::RESOLVERS.contains(&self.function.as_str()) => {}
                other => self.unnamed.push(format!(
                    "{} in fn {}: {:?} onto {:?}",
                    self.at,
                    self.function,
                    idents(|found| syn::visit::visit_expr(found, other)),
                    idents(|found| syn::visit::visit_expr(found, onto))
                )),
            }
        }
        fn in_function(&mut self, name: &proc_macro2::Ident, visit: impl FnOnce(&mut Self)) {
            let outer = (self.function.clone(), std::mem::take(&mut self.dirs));
            self.function = name.to_string();
            visit(self);
            (self.function, self.dirs) = outer;
        }
    }
    fn is_constant(segment: &syn::PathSegment) -> bool {
        !segment
            .ident
            .to_string()
            .contains(|c: char| c.is_ascii_lowercase())
    }
    impl<'ast> syn::visit::Visit<'ast> for StateDirJoins {
        fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
            self.in_function(&item.sig.ident, |walk| {
                syn::visit::visit_item_fn(walk, item);
            });
        }
        fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
            self.in_function(&item.sig.ident, |walk| {
                syn::visit::visit_impl_item_fn(walk, item);
            });
        }
        fn visit_local(&mut self, local: &'ast syn::Local) {
            syn::visit::visit_local(self, local);
            if local
                .init
                .as_ref()
                .is_some_and(|init| self.is_dir(&init.expr))
            {
                self.bind(&local.pat);
            }
        }
        fn visit_expr_let(&mut self, expr: &'ast syn::ExprLet) {
            if self.is_dir(&expr.expr) {
                self.bind(&expr.pat);
            }
            syn::visit::visit_expr_let(self, expr);
        }
        fn visit_expr_match(&mut self, expr: &'ast syn::ExprMatch) {
            let outside = self.dirs.len();
            if self.is_dir(&expr.expr) {
                expr.arms.iter().for_each(|arm| self.bind(&arm.pat));
            }
            syn::visit::visit_expr_match(self, expr);
            self.dirs.truncate(outside);
        }
        fn visit_expr_for_loop(&mut self, expr: &'ast syn::ExprForLoop) {
            let body = idents(|found| syn::visit::visit_block(found, &expr.body));
            if let syn::Expr::Array(names) = &*expr.expr
                && body.iter().any(|name| name == Self::MOVES_EACH)
            {
                names
                    .elems
                    .iter()
                    .for_each(|name| self.record(&expr.expr, name));
            }
            syn::visit::visit_expr_for_loop(self, expr);
        }
        fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
            let outside = self.dirs.len();
            if self.is_dir(&call.receiver) {
                for closure in &call.args {
                    if let syn::Expr::Closure(closure) = closure {
                        closure.inputs.iter().for_each(|input| self.bind(input));
                    }
                }
                if call.method == "join" {
                    call.args
                        .iter()
                        .for_each(|name| self.record(&call.receiver, name));
                }
            }
            syn::visit::visit_expr_method_call(self, call);
            self.dirs.truncate(outside);
        }
        fn visit_macro(&mut self, mac: &'ast syn::Macro) {
            type Args = syn::punctuated::Punctuated<syn::Expr, syn::Token![,]>;
            if let Ok(args) = mac.parse_body_with(Args::parse_terminated) {
                for arg in &args {
                    syn::visit::Visit::visit_expr(self, arg);
                }
            }
        }
    }

    /// A name missing from the list makes a `--state-dir` directory holding it
    /// look like one somebody else keeps files in, and it is never restricted.
    #[test]
    fn whatever_cfgd_joins_onto_the_state_directory_is_a_name_on_the_list() {
        use crate::test_helpers::{WORKSPACE_CRATES, production_sources_per_root, workspace_root};
        use syn::visit::Visit;

        let mut joins = StateDirJoins::default();
        for (krate, files) in production_sources_per_root(WORKSPACE_CRATES) {
            // Builds the directories tests run against, whatever they hold.
            if krate == "cfgd-test-fixtures" {
                continue;
            }
            for (path, production) in files {
                let rel = path.strip_prefix(workspace_root()).unwrap_or(path);
                joins.at = crate::to_posix_string(rel);
                // The doc comment of an item cut for being test-only stays behind,
                // and one that documents nothing does not parse.
                let code: String = production
                    .lines()
                    .filter(|line| !line.trim_start().starts_with("///"))
                    .flat_map(|line| [line, "\n"])
                    .collect();
                let file = syn::parse_file(&code)
                    .unwrap_or_else(|e| panic!("{}: does not parse: {e}", joins.at));
                joins.visit_file(&file);
            }
        }
        let own = crate::test_helpers::walked_file_body(
            &workspace_root().join("crates/cfgd-core/src/state/owner_only.rs"),
        );
        let own = syn::parse_file(&own).unwrap();
        let listed: std::collections::BTreeSet<String> = own
            .items
            .iter()
            .find_map(|item| match item {
                syn::Item::Const(list) if list.ident == "STATE_DIR_ENTRIES" => {
                    Some(idents(|found| syn::visit::visit_expr(found, &list.expr)))
                }
                _ => None,
            })
            .expect("the list is a constant of this file")
            .into_iter()
            .filter(|name| !name.contains(|c: char| c.is_ascii_lowercase()))
            .collect();
        proc_macro2::extra::invalidate_current_thread_spans();

        assert_eq!(listed.len(), super::STATE_DIR_ENTRIES.len(), "{listed:?}");
        assert_eq!(
            joins.unnamed, [""; 0],
            "name each by a constant on the list"
        );
        // The default of `spec.compliance.export.path`, which is written whole.
        joins.named.insert("DEFAULT_COMPLIANCE_SUBDIR".to_string());
        assert_eq!(joins.named, listed);
    }
}
