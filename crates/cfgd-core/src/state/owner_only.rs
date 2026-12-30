//! Keeping every other user out of the state store's files, and saying so when
//! that fails.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use super::StateStore;
use crate::PathDisplayExt;
use crate::errors::{Result, StateError};

/// The stores this process keeps no hash of a secret in, each with the warning
/// about it until [`take_exposed_stores`] hands that out.
static EXPOSED: Mutex<BTreeMap<PathBuf, Option<String>>> = Mutex::new(BTreeMap::new());

/// Remember `warning` about the store at `db`, unless one is known already.
fn expose(db: &Path, warning: String) {
    let mut exposed = EXPOSED.lock().unwrap_or_else(PoisonError::into_inner);
    exposed.entry(db.to_path_buf()).or_insert(Some(warning));
}

/// The warning about each store other users may be able to read, or whose owner
/// may not be told a secret's hash, once per store and process. A command prints
/// them when it ends; the daemon logs them.
pub fn take_exposed_stores() -> Vec<String> {
    let mut exposed = EXPOSED.lock().unwrap_or_else(PoisonError::into_inner);
    exposed.values_mut().filter_map(Option::take).collect()
}

/// Whether a state store stands at `db`. A path that cannot be looked at is an
/// error: the store behind it may hold what the caller would report missing.
///
/// # Errors
///
/// [`StateError::FilesystemIo`] when a directory on the way refuses this user.
pub fn store_exists(db: &Path) -> Result<bool> {
    match db.try_exists() {
        Err(e) if e.kind() != std::io::ErrorKind::NotADirectory => Err(StateError::FilesystemIo {
            path: db.to_path_buf(),
            source: e,
        }
        .into()),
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

/// Create the store at `db` readable by its owner alone when there is none, and
/// restrict the one there is, before SQLite opens it. Answers whether other
/// users are known to be kept out.
///
/// A store that stays readable is remembered for [`take_exposed_stores`].
pub(super) fn restrict(db: &Path) -> Result<bool> {
    use std::io::ErrorKind;
    let missing = std::fs::symlink_metadata(db).is_err_and(|e| e.kind() == ErrorKind::NotFound);
    if missing {
        // Another process creating the same store may be the one that names it.
        let created = private_file(db, b"").and_then(|file| {
            match file.persist_noclobber(db).map_err(|e| e.error) {
                Err(e) if e.kind() != ErrorKind::AlreadyExists => Err(e),
                _ => Ok(()),
            }
        });
        created.map_err(|source| StateError::FilesystemIo {
            path: db.to_path_buf(),
            source,
        })?;
    }
    Ok(restrict_files(db))
}

/// Restrict the store at `db` and the log files beside it, and answer whether
/// other users are known to be kept out of them all.
///
/// SQLite gives a log file the database file's mode on Unix. On Windows it takes
/// the directory's access list, so an open calls this again once SQLite has made
/// the logs: they then stay until the last connection to the store closes, and
/// SQLite makes no other while one is open.
pub(super) fn restrict_files(db: &Path) -> bool {
    // SQLite keeps the logs beside the file a linked database leads to.
    let real = resolved(db).unwrap_or_else(|_| db.to_path_buf());
    let logs = ["-journal", "-wal", "-shm"].map(|suffix| {
        let mut log = real.clone().into_os_string();
        log.push(suffix);
        PathBuf::from(log)
    });
    let failure = restrict_file(db, None).err().or_else(|| {
        logs.iter()
            .find_map(|log| restrict_file(log, Some(&real)).err())
    });
    let Some(reason) = failure else {
        return true;
    };
    expose(
        db,
        format!(
            "Other users may be able to read {}, so cfgd records no hash of a secret there: {reason}",
            db.posix()
        ),
    );
    false
}

/// The file `path` leads to, spelled as the by-name Windows calls take it.
fn resolved(path: &Path) -> std::io::Result<PathBuf> {
    let real = std::fs::canonicalize(path)?;
    Ok(crate::strip_verbatim_path(&real).into_owned())
}

/// `path`'s file name, for a warning.
fn named(path: &Path) -> std::path::Display<'_> {
    Path::new(path.file_name().unwrap_or_default()).display() // native-ok: a file name in a warning
}

/// Take every other user's access to `path` away, or say why it is left. A
/// missing file has none, and is restricted once SQLite makes it.
///
/// `store` is the database file `path` is a log of. An elevated run's log
/// belongs to the Administrators group on Windows, and the database's owner has
/// to read it as well.
///
/// Nothing here opens the file: closing a descriptor of its own on a SQLite
/// file would drop the locks this process holds on it.
#[cfg(unix)]
pub(super) fn restrict_file(path: &Path, _store: Option<&Path>) -> std::result::Result<(), String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    const OTHERS: u32 = 0o077;
    let name = named(path);
    let failed = |e: &dyn std::fmt::Display| format!("{name}: {e}");
    let found = match std::fs::symlink_metadata(path) {
        Ok(found) => found,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(failed(&e)),
    };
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
        return Err(format!("{name} belongs to {}", account_name(&found.uid())));
    }
    if found.nlink() > 1 {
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
    if found.is_symlink() {
        let target = resolved(path).and_then(|real| crate::file_access(&real));
        return match target {
            Ok(access) if access.keeps_others_out(&access.owner) => Ok(()),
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
    match access.is_settled(&owner) {
        Ok(true) => return Ok(()),
        Ok(false) => {}
        Err(e) => return failed(e),
    }
    let private = access.keeps_others_out(&owner);
    let refused = if !is_this_user(&access.owner) {
        Some(format!("{name} belongs to {}", account_name(&access.owner)))
    } else {
        match crate::hard_link_count(path) {
            Ok(1) => None,
            Ok(_) => Some(format!("{name} is a hard link to a file with another name")),
            Err(e) => return failed(e),
        }
    };
    match refused {
        // Its directory's list keeps everyone else out, and this list is not
        // this user's to change.
        Some(_) if private => Ok(()),
        Some(reason) => Err(reason),
        None => crate::restrict_access(path, &access, &owner).or_else(failed),
    }
}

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

#[cfg(windows)]
use crate::{account_name, is_this_user};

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

/// `error`, or whose store `db` is when it could not be opened because it is
/// another user's and this one cannot read it.
pub(super) fn name_the_owner(
    db: &Path,
    error: crate::errors::CfgdError,
) -> crate::errors::CfgdError {
    match unreadable_and_owned_by(db) {
        Some(owner) => StateError::StoreOfAnotherUser {
            path: db.to_path_buf(),
            owner,
        }
        .into(),
        None => error,
    }
}

/// The other user `db` belongs to, when this one cannot read it.
#[cfg(unix)]
fn unreadable_and_owned_by(db: &Path) -> Option<String> {
    use nix::fcntl::{AT_FDCWD, AtFlags};
    use nix::unistd::{AccessFlags, faccessat};
    let owner = owner_of(db).filter(|owner| !is_this_user(owner))?;
    faccessat(AT_FDCWD, db, AccessFlags::R_OK, AtFlags::AT_EACCESS)
        .is_err()
        .then(|| account_name(&owner))
}

#[cfg(windows)]
fn unreadable_and_owned_by(db: &Path) -> Option<String> {
    use std::io::ErrorKind::PermissionDenied;
    if !std::fs::File::open(db).is_err_and(|e| e.kind() == PermissionDenied) {
        return None;
    }
    let owner = match crate::file_access(db) {
        Ok(access) if is_this_user(&access.owner) => return None,
        Ok(access) => account_name(&access.owner),
        // Windows always lets an owner read who owns the file, so being refused
        // that says the file is someone else's and hides whose.
        Err(e) if e.kind() == PermissionDenied => "another user or an elevated run".to_string(),
        Err(_) => return None,
    };
    // What this user cannot read says nothing about who else can.
    let mut exposed = EXPOSED.lock().unwrap_or_else(PoisonError::into_inner);
    exposed.remove(db);
    Some(owner)
}

impl StateStore {
    /// Whether the hash of a secret written to `target` may be recorded here:
    /// whoever reads one can check a guess at the secret against it, so the
    /// store is readable by its owner alone, and that owner is this user or
    /// the target file's own.
    ///
    /// A store another user owns is remembered for [`take_exposed_stores`], as
    /// one others can read was when it opened.
    pub(crate) fn may_hold_hash_of_secret(&self, target: &Path) -> bool {
        let Some(db) = self.db_path() else {
            return true;
        };
        if !self.owner_only {
            return false;
        }
        let (store, file) = (owner_of(db), owner_of(target));
        if store
            .as_ref()
            .is_some_and(|owner| is_this_user(owner) || file.as_ref() == Some(owner))
        {
            return true;
        }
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
                name(store),
                target.posix(),
                name(file)
            ),
        );
        false
    }
}
