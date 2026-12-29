//! Keeping every other user out of the state store's files, and saying so when
//! that fails.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use super::StateStore;
use crate::PathDisplayExt;
use crate::errors::{Result, StateError};

/// The stores this process could not restrict, each with the warning about it
/// until [`take_exposed_stores`] hands that out.
static EXPOSED: Mutex<BTreeMap<PathBuf, Option<String>>> = Mutex::new(BTreeMap::new());

/// The warning about each store other users may be able to read, once per
/// store and process. A command prints them when it ends; the daemon logs them.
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
    file.write_all(bytes)?;
    Ok(file.into_temp_path())
}

/// Make the store at `db` readable by its owner alone, before SQLite opens it:
/// a missing one is created that way, and SQLite gives its log files the
/// database file's mode. Answers whether other users are known to be kept out.
///
/// A store that stays readable is remembered for [`take_exposed_stores`].
/// Windows files have no mode to restrict: the answer there is `false`, with no
/// warning.
pub(super) fn restrict(db: &Path) -> Result<bool> {
    #[cfg(unix)]
    {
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
        // SQLite keeps the logs beside the file a linked database leads to.
        let real = std::fs::canonicalize(db).unwrap_or_else(|_| db.to_path_buf());
        let logs = ["-journal", "-wal", "-shm"].map(|suffix| {
            let mut log = real.clone().into_os_string();
            log.push(suffix);
            PathBuf::from(log)
        });
        let failure = std::iter::once(db)
            .chain(logs.iter().map(PathBuf::as_path))
            .find_map(|file| restrict_file(file).err());
        let Some(reason) = failure else {
            return Ok(true);
        };
        let mut exposed = EXPOSED.lock().unwrap_or_else(PoisonError::into_inner);
        exposed.entry(db.to_path_buf()).or_insert_with(|| {
            Some(format!(
                "Other users may be able to read {}, so cfgd records no hash of a secret there: {reason}",
                db.posix()
            ))
        });
    }
    #[cfg(windows)]
    let _ = db;
    Ok(false)
}

/// Take every other user's access to `path` away, or say why it is left. A
/// missing file has none, and takes the database file's mode once SQLite makes
/// it.
///
/// Nothing here opens the file: closing a descriptor of its own on a SQLite
/// file would drop the locks this process holds on it.
#[cfg(unix)]
pub(super) fn restrict_file(path: &Path) -> std::result::Result<(), String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    const OTHERS: u32 = 0o077;
    let name = path.file_name().unwrap_or_default().display(); // native-ok: a file name in a warning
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
    if found.uid() != nix::unistd::geteuid().as_raw() {
        return Err(format!("{name} belongs to {}", user_name(found.uid())));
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

#[cfg(unix)]
fn user_name(uid: u32) -> String {
    match nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(uid)) {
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
    #[cfg(unix)]
    {
        use nix::fcntl::{AT_FDCWD, AtFlags};
        use nix::unistd::{AccessFlags, faccessat, geteuid};
        use std::os::unix::fs::MetadataExt;
        if let Ok(found) = std::fs::metadata(db)
            && found.uid() != geteuid().as_raw()
            && faccessat(AT_FDCWD, db, AccessFlags::R_OK, AtFlags::AT_EACCESS).is_err()
        {
            return StateError::StoreOfAnotherUser {
                path: db.to_path_buf(),
                owner: user_name(found.uid()),
            }
            .into();
        }
    }
    #[cfg(windows)]
    let _ = db;
    error
}

impl StateStore {
    /// Whether the hash of a secret written to `target` may be recorded here:
    /// whoever reads one can check a guess at the secret against it, so the
    /// store is readable by its owner alone, and that owner is this user or
    /// the target file's own.
    pub(crate) fn may_hold_hash_of_secret(&self, target: &Path) -> bool {
        let Some(db) = self.db_path() else {
            return true;
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let owner = |path: &Path| std::fs::metadata(path).ok().map(|found| found.uid());
            let store = owner(db);
            self.owner_only
                && store.is_some()
                && (store == Some(nix::unistd::geteuid().as_raw()) || store == owner(target))
        }
        #[cfg(windows)]
        {
            let _ = (db, target);
            self.owner_only
        }
    }
}
