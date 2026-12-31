/// Create a symbolic link. On Unix, uses `std::os::unix::fs::symlink`.
/// On Windows, uses `symlink_file` or `symlink_dir` based on what the target
/// resolves to from the link's own parent.
/// If symlink creation fails on Windows due to insufficient privileges,
/// returns an error with guidance to enable Developer Mode or run as admin.
pub fn create_symlink(source: &std::path::Path, target: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        create_symlink_impl(source, target)
    }
    #[cfg(windows)]
    {
        create_symlink_impl(source, target).map_err(|e| symlink_error(source, target, e))
    }
}

/// Windows' `ERROR_PRIVILEGE_NOT_HELD`: the host will not make symbolic links
/// for this user at all.
#[cfg(any(windows, test))]
const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;

/// The ONE wording for a host that refused to create a symbolic link.
///
/// A refusal reaches an operator through whatever verb was copying — a backup
/// sidecar, a restore's staging, an adopted target — so `os error 1314` is the
/// one thing it must never be: the number names neither the link nor the fix.
/// `mklink /J` needs no privilege at all and Rust reports the junction it makes
/// as a symlink, so a stock Windows box can hold links it cannot recreate, and
/// the sentence has to say what to turn on.
///
/// Compiled under `test` on every host: the mapping is pure, and pinning it
/// needs a `raw_os_error`, not a Windows kernel.
#[cfg(any(windows, test))]
pub(crate) fn symlink_error(
    dest: &std::path::Path,
    link: &std::path::Path,
    err: std::io::Error,
) -> std::io::Error {
    use super::paths::PathDisplayExt;
    if err.raw_os_error() != Some(ERROR_PRIVILEGE_NOT_HELD) {
        return err;
    }
    std::io::Error::new(
        err.kind(),
        format!(
            "symlink creation requires Developer Mode or admin privileges: {} -> {}\n\
             Enable Developer Mode: Settings > Update & Security > For developers",
            dest.posix(),
            link.posix()
        ),
    )
}

/// Where to look to decide whether a link points at a directory.
///
/// `dest` is the link's TARGET STRING, written back verbatim by every copy that
/// preserves links, so a relative one is relative to the LINK's own parent.
/// Probing the bare string asks the process CWD instead, and a directory link
/// then lands as `symlink_file` — the wrong reparse type, which Windows will
/// not traverse as a directory.
#[cfg(any(windows, test))]
pub(crate) fn symlink_dir_probe(
    dest: &std::path::Path,
    link: &std::path::Path,
) -> std::path::PathBuf {
    if dest.is_absolute() {
        return dest.to_path_buf();
    }
    link.parent()
        .map_or_else(|| dest.to_path_buf(), |parent| parent.join(dest))
}

#[cfg(unix)]
fn create_symlink_impl(source: &std::path::Path, target: &std::path::Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(source, target)
}

#[cfg(windows)]
fn create_symlink_impl(source: &std::path::Path, target: &std::path::Path) -> std::io::Result<()> {
    // A relative target is stored as given, and Windows follows no link whose
    // stored target holds a `/`, which is how a recorded target is spelled.
    // Collecting the components puts `\` between them.
    let source: std::path::PathBuf = source.components().collect();
    if symlink_dir_probe(&source, target).is_dir() {
        std::os::windows::fs::symlink_dir(source, target)
    } else {
        std::os::windows::fs::symlink_file(source, target)
    }
}

/// Get Unix permission mode bits from file metadata. Returns None on Windows.
#[cfg(unix)]
pub fn file_permissions_mode(metadata: &std::fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(metadata.permissions().mode() & 0o777)
}

#[cfg(windows)]
pub fn file_permissions_mode(_metadata: &std::fs::Metadata) -> Option<u32> {
    None
}

/// Get Unix permission mode bits INCLUDING the setuid/setgid/sticky bits.
/// Returns None on Windows.
///
/// [`file_permissions_mode`] masks to `0o777`, which is what drift comparison
/// against a declared `permissions:` wants for the common case. Two callers need
/// the full `0o7777` instead: a backup sidecar, which must reproduce the file it
/// preserves rather than a de-fanged copy of it, and the module-file convergence
/// check, which compares against a declared mode `parse_octal_mode` already
/// accepts up to `0o7777` — masked to `0o777`, a declared `4755` can never equal
/// the actual mode, so the short-circuit is disabled for the life of the file.
#[cfg(unix)]
pub fn file_permissions_mode_full(metadata: &std::fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(metadata.permissions().mode() & 0o7777)
}

#[cfg(windows)]
pub fn file_permissions_mode_full(_metadata: &std::fs::Metadata) -> Option<u32> {
    None
}

/// Parse an octal Unix permission string (e.g. "600", "0755", "0o644") into mode bits.
/// Rejects values above 0o7777 (the valid permission + special-bit range).
pub fn parse_octal_mode(s: &str) -> Result<u32, crate::errors::ConfigError> {
    let trimmed = s.trim().trim_start_matches("0o");
    let mode =
        u32::from_str_radix(trimmed, 8).map_err(|_| crate::errors::ConfigError::Invalid {
            message: format!("invalid octal permission mode '{s}'"),
        })?;
    if mode > 0o7777 {
        return Err(crate::errors::ConfigError::Invalid {
            message: format!("permission mode '{s}' exceeds 0o7777"),
        });
    }
    Ok(mode)
}

/// Set Unix permission mode bits on a file. No-op on Windows (NTFS uses inherited ACLs).
#[cfg(unix)]
pub fn set_file_permissions(path: &std::path::Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    // A caller whose declared mode belongs to the file a link points at reaches
    // the filesystem here; every other site takes the no-follow pair below. The
    // workspace chmod walk is what asks each of those callers the question.
    // follow-ok: this IS the following primitive, resolving the path its caller named.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(windows)]
pub fn set_file_permissions(_path: &std::path::Path, _mode: u32) -> std::io::Result<()> {
    tracing::debug!("set_file_permissions is a no-op on Windows (NTFS uses inherited ACLs)");
    Ok(())
}

/// Set Unix permission mode bits on a file WITHOUT following a final symlink.
///
/// Reach for this instead of [`set_file_permissions`] wherever an elevated run
/// chmods a path inside a directory an unprivileged user owns: their own home,
/// their `~/.ssh`, the directory a displaced target sat in. `std::fs::set_permissions`
/// resolves the path again and follows whatever link it finds, so between cfgd
/// writing a file and cfgd chmodding it the owner of that directory can unlink it
/// and plant a symlink at another user's private key. The mode then lands on the
/// link's target. Here the path is resolved once, `O_NOFOLLOW` refuses a symlink
/// outright (`ELOOP`), and the mode is set through that descriptor, so a swap
/// after the open cannot move it either.
///
/// A symlink at `path` is an error, never a follow. That is the point: a caller
/// whose declared mode belongs to the file a link points at names THAT file
/// (a `strategy: Symlink` entry names its source, a rollback the destination it
/// recorded) and still chmods it here, rather than letting the chmod resolve a
/// link whose owner may have re-pointed it.
///
/// No-op on Windows, like [`set_file_permissions`].
#[cfg(unix)]
pub fn set_file_permissions_nofollow(path: &std::path::Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let file = open_nofollow(path)?;
    file.set_permissions(std::fs::Permissions::from_mode(mode))
}

#[cfg(windows)]
pub fn set_file_permissions_nofollow(_path: &std::path::Path, _mode: u32) -> std::io::Result<()> {
    tracing::debug!(
        "set_file_permissions_nofollow is a no-op on Windows (NTFS uses inherited ACLs)"
    );
    Ok(())
}

/// Set the mode of the file at `path` without following a final symlink and
/// without opening the file: for a SQLite database, where closing any
/// descriptor drops every lock the process holds on that file.
///
/// # Errors
///
/// A symlink at `path`, or a platform that cannot set a mode this way.
#[cfg(unix)]
pub(crate) fn set_mode_nofollow_unopened(path: &std::path::Path, mode: u32) -> std::io::Result<()> {
    use nix::sys::stat::{FchmodatFlags, Mode, fchmodat};
    let mode = Mode::from_bits_truncate(mode as nix::libc::mode_t);
    fchmodat(
        nix::fcntl::AT_FDCWD,
        path,
        mode,
        FchmodatFlags::NoFollowSymlink,
    )?;
    // Linux refuses a symlink. FreeBSD and macOS set the link's own mode and
    // report success, with the file the caller named left as it was.
    if std::fs::symlink_metadata(path)?.is_symlink() {
        return Err(nix::errno::Errno::ELOOP.into());
    }
    Ok(())
}

/// OR `bits` onto the mode a file already carries, reading and writing it through
/// ONE [`set_file_permissions_nofollow`]-style descriptor.
///
/// The read and the write must share a descriptor: reading the mode by path and
/// setting it by path resolves twice, which is the race the no-follow open exists
/// to close. The OR is what keeps a mode its owner chose (a `0o664`
/// `/etc/environment`) rather than stamping an absolute one.
///
/// No-op on Windows, where there are no mode bits to widen.
#[cfg(unix)]
pub fn widen_file_permissions_nofollow(path: &std::path::Path, bits: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let file = open_nofollow(path)?;
    let mode = file.metadata()?.permissions().mode();
    file.set_permissions(std::fs::Permissions::from_mode(mode | bits))
}

#[cfg(windows)]
pub fn widen_file_permissions_nofollow(_path: &std::path::Path, _bits: u32) -> std::io::Result<()> {
    tracing::debug!("widen_file_permissions_nofollow is a no-op on Windows");
    Ok(())
}

/// Open `path` for reading, refusing a final symlink.
///
/// Read-only because `fchmod(2)` needs no write access, and a key file cfgd is
/// about to tighten may well be unwritable. The open still needs READ access,
/// which `chmod(2)` did not: a target, or the source a `strategy: Symlink` entry
/// names, left unreadable by its owner (`0o000`, `0o200`, `0o300`) can no longer
/// have its mode set. A linked entry's declared mode belongs to the source file,
/// so the source is the path the chmod names and the refusal reaches it on the
/// same terms as any target.
///
/// That is a narrow, loud and recoverable price for the property. The declared
/// mode is chmodded only where it differs from the file's current one (or on a
/// re-link), so a file already AT its read-less mode is never chmodded again; the
/// case that fails fails with the real `EACCES` on its own action rather than
/// silently, and `chmod +r` on the named file clears it for the next run. An
/// elevated run is unaffected, root bypassing the read check, and that is the run
/// the no-follow open exists for.
///
/// [`set_mode_nofollow_unopened`] needs no read access, but a kernel older than
/// Linux 6.6 serves it through `/proc`, which a container need not mount, so a
/// caller free to open the file does.
#[cfg(unix)]
fn open_nofollow(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    // unrecorded-write-ok: opened to read
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

/// Let nobody but its owner into the file or directory at `path`, without
/// following a final symlink: mode `0600` or `0700` on Unix, and on Windows the
/// access list `restrict_access` writes, which what is made inside a directory
/// later inherits.
///
/// # Errors
///
/// [`std::io::ErrorKind::Unsupported`] on a filesystem that keeps no
/// permissions. Any other kind for a symlink at `path` and, on Windows, for
/// another user's file: the list would shut this user out of it.
#[cfg(unix)]
pub fn restrict_to_owner(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let mode = if std::fs::symlink_metadata(path)?.is_dir() {
        0o700
    } else {
        0o600
    };
    let set = set_file_permissions_nofollow(path, mode);
    let after = std::fs::symlink_metadata(path)?;
    let may_set = super::process::is_root() || after.uid() == nix::unistd::geteuid().as_raw();
    // A link's own mode says nothing of the file it names.
    let left = if after.is_symlink() {
        0o777
    } else {
        after.mode()
    };
    kept_mode(set, left, may_set && !after.is_symlink())
}

/// The outcome of taking other users' access away with a mode, given what the
/// call answered and the mode found after it. Some filesystems refuse the change
/// to a file's own owner, and some accept it and keep nothing. Either is nothing
/// to report where the file was closed to everyone else already.
#[cfg(unix)]
fn kept_mode(set: std::io::Result<()>, after: u32, may_set: bool) -> std::io::Result<()> {
    use std::io::ErrorKind::{PermissionDenied, Unsupported};
    match set {
        _ if after & 0o077 == 0 => Ok(()),
        Ok(()) => Err(no_permissions_kept()),
        Err(e) if may_set && [PermissionDenied, Unsupported].contains(&e.kind()) => {
            Err(no_permissions_kept())
        }
        Err(e) => Err(e),
    }
}

fn no_permissions_kept() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "its filesystem keeps no file permissions",
    )
}

/// [`restrict_to_owner`] for a directory something private is made in, where a
/// filesystem that keeps no permissions is no reason to stop. What is made in it
/// goes through [`restrict_new_file`], which says that it stays readable.
///
/// # Errors
///
/// Those of [`restrict_to_owner`] except `Unsupported`.
pub fn restrict_new_dir(dir: &std::path::Path) -> std::io::Result<()> {
    match restrict_to_owner(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::Unsupported => Ok(()),
        restricted => restricted,
    }
}

/// [`restrict_to_owner`] for a new private `file` that is, or will be, saved as
/// `saved_as`. A filesystem that keeps no permissions still gets the file, with a
/// warning that names `saved_as`.
///
/// # Errors
///
/// Those of [`restrict_to_owner`] except `Unsupported`.
pub fn restrict_new_file(
    file: &std::path::Path,
    saved_as: &std::path::Path,
) -> std::io::Result<()> {
    accept_no_permissions(restrict_to_owner(file), saved_as)
}

/// Warn about a file left readable because its filesystem keeps no permissions,
/// and pass every other failure on.
pub(crate) fn accept_no_permissions(
    restricted: std::io::Result<()>,
    saved_as: &std::path::Path,
) -> std::io::Result<()> {
    match restricted {
        Err(e) if e.kind() == std::io::ErrorKind::Unsupported => {
            warn_left_readable(saved_as, &e);
            Ok(())
        }
        restricted => restricted,
    }
}

/// Say that other users can read the file saved as `saved_as`, and why.
pub(crate) fn warn_left_readable(saved_as: &std::path::Path, why: &std::io::Error) {
    use super::paths::PathDisplayExt;
    tracing::warn!(
        "Other users of this machine can read {} there: {why}",
        saved_as.posix()
    );
}

#[cfg(windows)]
pub fn restrict_to_owner(path: &std::path::Path) -> std::io::Result<()> {
    restrict_by_list(path).map_err(|e| match keeps_access_lists(path) {
        Ok(false) => no_permissions_kept(),
        _ => e,
    })
}

/// Whether the volume `path` is on stores access lists. FAT and exFAT store none.
#[cfg(windows)]
fn keeps_access_lists(path: &std::path::Path) -> std::io::Result<bool> {
    use windows_sys::Win32::Storage::FileSystem::{GetVolumeInformationW, GetVolumePathNameW};
    // `FILE_PERSISTENT_ACLS` of winnt.h.
    const PERSISTENT_ACLS: u32 = 0x8;
    let name = wide_path(path)?;
    // A volume can be mounted at a directory, so its root is as long as `path`
    // at most. The call makes a relative path absolute first.
    let mut root = vec![0u16; name.len() + 32_768];
    // SAFETY: `name` is NUL-terminated, and `root` is writable for the length in
    // UTF-16 units given.
    if unsafe { GetVolumePathNameW(name.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut flags = 0;
    // SAFETY: the call above succeeded, so `root` is NUL-terminated. `flags` is a
    // valid out pointer, and every other output is optional and not asked for.
    let read = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut flags,
            std::ptr::null_mut(),
            0,
        )
    };
    if read == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(flags & PERSISTENT_ACLS != 0)
}

#[cfg(windows)]
fn restrict_by_list(path: &std::path::Path) -> std::io::Result<()> {
    use super::paths::PathDisplayExt;
    if std::fs::symlink_metadata(path)?.is_symlink() {
        return Err(std::io::Error::other(format!(
            "{} is a symbolic link",
            path.posix()
        )));
    }
    let access = file_access(path)?;
    if access.is_settled(path, &access.owner)? {
        return Ok(());
    }
    if !is_this_user(&access.owner) && !super::process::is_root() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "{} belongs to {}",
                path.posix(),
                account_name(&access.owner)
            ),
        ));
    }
    restrict_access(path, &access, &access.owner)
}

/// The security identifiers of `LocalSystem` and of the Administrators group.
/// Both read every file on the machine whatever its access list says, as root
/// does on Unix.
#[cfg(any(windows, test))]
pub(crate) const SYSTEM_SID: &str = "S-1-5-18";
#[cfg(any(windows, test))]
pub(crate) const ADMINISTRATORS_SID: &str = "S-1-5-32-544";

/// Who owns a file on Windows and who its access list lets in, each as a
/// security identifier string (`S-1-5-...`).
#[cfg(windows)]
#[derive(Debug)]
pub(crate) struct FileAccess {
    pub(crate) owner: String,
    /// Everyone an entry allows anything, inherited entries included.
    pub(crate) allowed: Vec<String>,
    /// Those of `allowed` that can remove or rename what is in the directory, by
    /// the rule of [`lets_replace`].
    pub(crate) replacers: Vec<String>,
    /// Whether the list is the file's own, so that a change to the directory's
    /// list leaves it alone.
    pub(crate) protected: bool,
}

#[cfg(windows)]
impl FileAccess {
    /// Whether every entry allowing access is for `owner`, `LocalSystem` or
    /// Administrators.
    pub(crate) fn keeps_others_out(&self, owner: &str) -> bool {
        self.allowed
            .iter()
            .all(|sid| [owner, SYSTEM_SID, ADMINISTRATORS_SID].contains(&sid.as_str()))
    }

    /// Whether [`restrict_access`] would leave the file, which is at `path` and
    /// kept private for `owner`, as it is.
    pub(crate) fn is_settled(&self, path: &std::path::Path, owner: &str) -> std::io::Result<bool> {
        Ok(self.protected && self.keeps_others_out(owner) && self.heir(path, owner)?.is_none())
    }

    /// The user the file at `path` is handed to when it is made private for
    /// `owner`, by the rule of [`takes_over`].
    fn heir(&self, path: &std::path::Path, owner: &str) -> std::io::Result<Option<String>> {
        use super::paths::{resolve_existing_ancestor, system_config_dir};
        let user = process_user()?;
        let shared = [system_config_dir(), crate::state::system_state_dir()]
            .map(|dir| resolve_existing_ancestor(&dir));
        let takes = takes_over(
            &resolve_existing_ancestor(path),
            &shared,
            &self.owner,
            owner,
            &user,
            super::process::is_root(),
        );
        Ok(takes.then_some(user))
    }
}

/// Whether a process running as `user` becomes the owner of the file at `path`,
/// which `found` owns, when it makes the file private for `kept_for`. Accounts
/// are security identifier strings, and `path` and `shared`, the directories the
/// service keeps its config and state in, are resolved through their links.
///
/// Windows gives what an elevated process makes to the Administrators group.
/// Private to that group, a file would shut the same user out of every run that
/// is not elevated, wherever it is. In the `shared` directories the group stays
/// the owner, because every other administrator uses those files too.
/// `LocalSystem` is let in either way and takes nothing over.
#[cfg(any(windows, test))]
fn takes_over(
    path: &std::path::Path,
    shared: &[std::path::PathBuf],
    found: &str,
    kept_for: &str,
    user: &str,
    elevated: bool,
) -> bool {
    elevated
        && !shared.iter().any(|dir| path.starts_with(dir))
        && found == ADMINISTRATORS_SID
        && user != SYSTEM_SID
        && [ADMINISTRATORS_SID, user].contains(&kept_for)
}

/// Whether an entry allowing the rights `mask` on a directory, with the flags
/// `flags`, lets whoever it names remove or rename the directory or a file in
/// it, or take the right to. An entry only for what is made inside the directory
/// allows nothing on the directory itself.
#[cfg(any(windows, test))]
fn lets_replace(mask: u32, flags: u8) -> bool {
    const INHERIT_ONLY: u8 = 0x08;
    const DELETE_CHILD: u32 = 0x40;
    const DELETE: u32 = 0x1_0000;
    const WRITE_LIST: u32 = 0x4_0000;
    const WRITE_OWNER: u32 = 0x8_0000;
    const GENERIC_ALL: u32 = 0x1000_0000;
    let replaces = DELETE_CHILD | DELETE | WRITE_LIST | WRITE_OWNER | GENERIC_ALL;
    flags & INHERIT_ONLY == 0 && mask & replaces != 0
}

/// Memory a Win32 call allocated and left to this process to free.
#[cfg(windows)]
struct LocalMemory(*mut core::ffi::c_void);

#[cfg(windows)]
impl Drop for LocalMemory {
    fn drop(&mut self) {
        // SAFETY: the pointer is null, which `LocalFree` ignores, or came from a
        // call documented to allocate with `LocalAlloc`, and this is its one owner.
        unsafe { windows_sys::Win32::Foundation::LocalFree(self.0) };
    }
}

/// `path` as the NUL-terminated string the by-name security calls take, with
/// `\` between its components.
#[cfg(windows)]
fn wide_path(path: &std::path::Path) -> std::io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    let path: std::path::PathBuf = path.components().collect();
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    wide.push(0);
    Ok(wide)
}

/// The result of a security call that returns its error code.
#[cfg(windows)]
fn win32_result(code: u32) -> std::io::Result<()> {
    match code {
        0 => Ok(()),
        code => Err(std::io::Error::from_raw_os_error(code as i32)),
    }
}

/// The string form of `sid`.
///
/// # Safety
///
/// `sid` points to a valid security identifier.
#[cfg(windows)]
unsafe fn sid_text(sid: windows_sys::Win32::Security::PSID) -> std::io::Result<String> {
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    let mut text = std::ptr::null_mut();
    // SAFETY: the caller vouches for `sid`, and `text` is a valid out pointer.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let _text = LocalMemory(text.cast());
    // SAFETY: the call succeeded, so `text` is a NUL-terminated string that
    // stays allocated until `_text` drops at the end of this function.
    unsafe {
        let len = (0..).take_while(|&at| *text.add(at) != 0).count();
        Ok(String::from_utf16_lossy(std::slice::from_raw_parts(
            text, len,
        )))
    }
}

/// The owner and access list of `path`, with the memory both point into.
#[cfg(windows)]
struct RawAccess {
    owner: windows_sys::Win32::Security::PSID,
    /// Null when the file has no list, which lets everyone in.
    list: *mut windows_sys::Win32::Security::ACL,
    protected: bool,
    _descriptor: LocalMemory,
}

#[cfg(windows)]
fn raw_access(path: &std::path::Path) -> std::io::Result<RawAccess> {
    use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GetSecurityDescriptorControl, OWNER_SECURITY_INFORMATION,
        SE_DACL_PROTECTED,
    };
    let name = wide_path(path)?;
    let mut owner = std::ptr::null_mut();
    let mut list = std::ptr::null_mut();
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: `name` is NUL-terminated and outlives the call, the three out
    // pointers are valid, and the group and audit list are not asked for.
    let code = unsafe {
        GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            &mut list,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    let memory = LocalMemory(descriptor);
    win32_result(code)?;
    let (mut control, mut revision) = (0, 0);
    // SAFETY: the call above succeeded, so `descriptor` is a valid security
    // descriptor `memory` keeps allocated, and both out pointers are valid.
    if unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(RawAccess {
        owner,
        list,
        protected: control & SE_DACL_PROTECTED != 0,
        _descriptor: memory,
    })
}

/// Who owns the file `path` names and who its access list lets in.
///
/// Asked by name, so nothing here opens a handle a caller could later close
/// over another one's locks.
#[cfg(windows)]
pub(crate) fn file_access(path: &std::path::Path) -> std::io::Result<FileAccess> {
    use windows_sys::Win32::Security::{ACCESS_ALLOWED_ACE, ACE_HEADER, GetAce};
    const EVERYONE_SID: &str = "S-1-1-0";
    const ALLOWED: u8 = 0;
    const DENIED: u8 = 1;
    let raw = raw_access(path)?;
    if raw.owner.is_null() {
        return Err(std::io::Error::other("the file has no owner"));
    }
    // SAFETY: the owner is not null and points into the descriptor `raw` holds.
    let owner = unsafe { sid_text(raw.owner) }?;
    let (mut allowed, mut replacers) = (Vec::new(), Vec::new());
    if raw.list.is_null() {
        allowed.push(EVERYONE_SID.to_string());
        replacers.push(EVERYONE_SID.to_string());
    } else {
        // SAFETY: a list that is not null is a valid `ACL` inside the
        // descriptor `raw` holds.
        let entries = unsafe { (*raw.list).AceCount };
        for at in 0..u32::from(entries) {
            let mut entry = std::ptr::null_mut();
            // SAFETY: `raw.list` is valid as above, `at` is below its count and
            // `entry` is a valid out pointer.
            if unsafe { GetAce(raw.list, at, &mut entry) } == 0 {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: `GetAce` succeeded, so `entry` points to an entry inside
            // the list, and every kind of entry starts with this header.
            match unsafe { (*entry.cast::<ACE_HEADER>()).AceType } {
                DENIED => {}
                ALLOWED => {
                    // SAFETY: an entry of this type is an `ACCESS_ALLOWED_ACE`
                    // whose identifier starts at `SidStart`, inside the list.
                    let sid = unsafe {
                        sid_text((&raw mut (*entry.cast::<ACCESS_ALLOWED_ACE>()).SidStart).cast())
                    }?;
                    // SAFETY: the entry is an `ACCESS_ALLOWED_ACE` as above, which
                    // holds its rights and starts with its header.
                    let (mask, flags) = unsafe {
                        let entry = entry.cast::<ACCESS_ALLOWED_ACE>();
                        ((*entry).Mask, (*entry).Header.AceFlags)
                    };
                    if lets_replace(mask, flags) {
                        replacers.push(sid.clone());
                    }
                    allowed.push(sid);
                }
                // One of the conditional or object kinds, whose layouts differ:
                // whoever it lets in counts as someone else.
                kind => {
                    allowed.push(format!("an entry of type {kind}"));
                    replacers.push(format!("an entry of type {kind}"));
                }
            }
        }
    }
    Ok(FileAccess {
        owner,
        allowed,
        replacers,
        protected: raw.protected,
    })
}

/// Give the file or directory at `path` an access list of its own that lets in
/// `owner`, `LocalSystem` and Administrators, the accounts Windows OpenSSH
/// accepts on a private key, and check that it did. A file `found` in the hands
/// of the Administrators group is this user's own from then on when it is in
/// this user's profile ([`takes_over`]). `path` is no symlink.
#[cfg(windows)]
pub(crate) fn restrict_access(
    path: &std::path::Path,
    found: &FileAccess,
    owner: &str,
) -> std::io::Result<()> {
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{GetSecurityDescriptorDacl, GetSecurityDescriptorOwner};
    let heir = found.heir(path, owner)?;
    let owner = heir.as_deref().unwrap_or(owner);
    let inherited_by = if std::fs::symlink_metadata(path)?.is_dir() {
        "OICI"
    } else {
        ""
    };
    let entries: String = [owner, SYSTEM_SID, ADMINISTRATORS_SID]
        .map(|sid| format!("(A;{inherited_by};FA;;;{sid})"))
        .concat();
    let text: Vec<u16> = format!("O:{owner}D:P{entries}")
        .encode_utf16()
        .chain([0])
        .collect();
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: `text` is NUL-terminated and outlives the call, `descriptor` is a
    // valid out pointer, and the size out pointer is optional.
    let converted = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    };
    if converted == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let _descriptor = LocalMemory(descriptor);
    let (mut present, mut defaulted) = (0, 0);
    let mut list = std::ptr::null_mut();
    // SAFETY: the conversion succeeded, so `descriptor` is a valid descriptor
    // that `_descriptor` keeps allocated, and the three out pointers are valid.
    let read =
        unsafe { GetSecurityDescriptorDacl(descriptor, &mut present, &mut list, &mut defaulted) };
    if read == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // A null list would let everyone in.
    if present == 0 || list.is_null() {
        return Err(std::io::Error::other("no access list was made"));
    }
    let mut new_owner = std::ptr::null_mut();
    if heir.is_some() {
        // SAFETY: `descriptor` is valid as above, and both out pointers are.
        let read =
            unsafe { GetSecurityDescriptorOwner(descriptor, &mut new_owner, &mut defaulted) };
        if read == 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    // SAFETY: `list` is a valid `ACL`, and `new_owner` null or a valid
    // identifier, inside the descriptor `_descriptor` keeps allocated past this
    // call.
    unsafe { set_own_access_list(path, list, true, new_owner) }?;
    let left = file_access(path)?;
    if !left.protected || !left.keeps_others_out(owner) {
        return Err(std::io::Error::other(
            "the filesystem keeps its own access list",
        ));
    }
    Ok(())
}

/// Give the file at `path` the access list `list`. With `protected` it stops
/// inheriting its directory's; without, Windows adds the directory's entries to
/// those in `list`. A null `owner` leaves the owner as it is.
///
/// # Safety
///
/// `list` points to a valid `ACL`, and `owner` is null or points to a valid
/// security identifier.
#[cfg(windows)]
unsafe fn set_own_access_list(
    path: &std::path::Path,
    list: *const windows_sys::Win32::Security::ACL,
    protected: bool,
    owner: windows_sys::Win32::Security::PSID,
) -> std::io::Result<()> {
    use windows_sys::Win32::Security::Authorization::{SE_FILE_OBJECT, SetNamedSecurityInfoW};
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
        UNPROTECTED_DACL_SECURITY_INFORMATION,
    };
    let name = wide_path(path)?;
    let mut set = DACL_SECURITY_INFORMATION
        | if protected {
            PROTECTED_DACL_SECURITY_INFORMATION
        } else {
            UNPROTECTED_DACL_SECURITY_INFORMATION
        };
    if !owner.is_null() {
        set |= OWNER_SECURITY_INFORMATION;
    }
    // SAFETY: `name` is NUL-terminated and outlives the call, the caller vouches
    // for `list` and `owner`, a null `owner` is not asked to be set, and neither
    // are the group and the audit list.
    win32_result(unsafe {
        SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            set,
            owner,
            std::ptr::null_mut(),
            list,
            std::ptr::null(),
        )
    })
}

/// The flag Windows puts on an entry a file took from its directory.
#[cfg(any(windows, test))]
const INHERITED_ENTRY: u8 = 0x10;

/// The entries a copy of an access list leaves out, last first so that deleting
/// one moves no other still to go, or `None` when the list needs no copying.
/// `flags` holds each entry's.
///
/// The copy stands in the same directory, so it inherits the same entries. A
/// list that is `protected` inherits none and is copied whole.
#[cfg(any(windows, test))]
fn left_out_of_a_copy(protected: bool, flags: &[u8]) -> Option<Vec<u32>> {
    if protected {
        return Some(Vec::new());
    }
    let mut inherited: Vec<u32> = (0..)
        .zip(flags)
        .filter(|(_, flags)| **flags & INHERITED_ENTRY != 0)
        .map(|(at, _)| at)
        .collect();
    inherited.reverse();
    (inherited.len() < flags.len()).then_some(inherited)
}

/// The flags of each entry of `list`.
///
/// # Safety
///
/// `list` points to a valid `ACL`.
#[cfg(windows)]
unsafe fn entry_flags(list: *const windows_sys::Win32::Security::ACL) -> std::io::Result<Vec<u8>> {
    use windows_sys::Win32::Security::{ACE_HEADER, GetAce};
    // SAFETY: the caller vouches for `list`.
    let entries = unsafe { (*list).AceCount };
    (0..u32::from(entries))
        .map(|at| {
            let mut entry = std::ptr::null_mut();
            // SAFETY: `list` is valid as above, `at` is below its count and
            // `entry` is a valid out pointer.
            if unsafe { GetAce(list, at, &mut entry) } == 0 {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: `GetAce` succeeded, so `entry` points to an entry inside
            // the list, and every kind of entry starts with this header.
            Ok(unsafe { (*entry.cast::<ACE_HEADER>()).AceFlags })
        })
        .collect()
}

/// Give `to`, which stands beside `from`, the entries of `from`'s access list
/// that its directory did not give it.
#[cfg(windows)]
pub(crate) fn copy_own_access_list(
    from: &std::path::Path,
    to: &std::path::Path,
) -> std::io::Result<()> {
    use windows_sys::Win32::Security::DeleteAce;
    let raw = raw_access(from)?;
    if raw.list.is_null() {
        return Ok(());
    }
    // SAFETY: a list that is not null is a valid `ACL` inside the descriptor
    // `raw` holds past this call.
    let flags = unsafe { entry_flags(raw.list) }?;
    let Some(left_out) = left_out_of_a_copy(raw.protected, &flags) else {
        return Ok(());
    };
    for at in left_out {
        // SAFETY: `raw.list` is valid as above and in memory only `raw` holds,
        // and `at` is below its count, because the entries go last first.
        if unsafe { DeleteAce(raw.list, at) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    // SAFETY: deleting entries leaves `raw.list` the valid `ACL` it was.
    unsafe { set_own_access_list(to, raw.list, raw.protected, std::ptr::null_mut()) }
}

/// Whether the account `sid` is the one this process runs as. Windows gives
/// what an elevated process makes to the Administrators group, so that group
/// is this user too, while this process is elevated.
#[cfg(windows)]
pub(crate) fn is_this_user(sid: &str) -> bool {
    (sid == ADMINISTRATORS_SID && super::process::is_root())
        || process_user().is_ok_and(|user| user == sid)
}

#[cfg(windows)]
pub(crate) fn process_user() -> std::io::Result<String> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut token = std::ptr::null_mut();
    // SAFETY: the pseudo-handle of this process is always valid, and `token` is
    // a valid out pointer.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so `token` is an open handle nothing else owns.
    let token = unsafe { OwnedHandle::from_raw_handle(token.cast()) };
    // A `TOKEN_USER` and the longest identifier (68 bytes) take 84 bytes. `u64`
    // aligns the pointer the struct starts with.
    let mut user = [0u64; 32];
    let mut needed = 0;
    // SAFETY: the handle is open for the whole call, and the buffer is writable
    // for the size in bytes it is declared to hold.
    let read = unsafe {
        GetTokenInformation(
            token.as_raw_handle().cast(),
            TokenUser,
            user.as_mut_ptr().cast(),
            std::mem::size_of_val(&user) as u32,
            &mut needed,
        )
    };
    if read == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so the aligned buffer starts with a
    // `TOKEN_USER` whose identifier lies further on in the same buffer.
    unsafe { sid_text((*user.as_ptr().cast::<TOKEN_USER>()).User.Sid) }
}

/// The account `sid` belongs to as Windows shows it (`DOMAIN\name`), or `sid`
/// itself for one this machine cannot look up.
#[cfg(windows)]
pub(crate) fn account_name(sid: &str) -> String {
    use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;
    use windows_sys::Win32::Security::LookupAccountSidW;
    let text: Vec<u16> = sid.encode_utf16().chain([0]).collect();
    let mut raw = std::ptr::null_mut();
    // SAFETY: `text` is NUL-terminated and outlives the call, and `raw` is a
    // valid out pointer.
    if unsafe { ConvertStringSidToSidW(text.as_ptr(), &mut raw) } == 0 {
        return sid.to_string();
    }
    let _raw = LocalMemory(raw);
    let (mut name, mut domain) = ([0u16; 257], [0u16; 257]);
    let (mut name_len, mut domain_len) = (name.len() as u32, domain.len() as u32);
    let mut kind = 0;
    // SAFETY: `raw` is a valid identifier `_raw` keeps allocated, both buffers
    // are writable for the lengths passed, and a null system name asks this
    // machine.
    let found = unsafe {
        LookupAccountSidW(
            std::ptr::null(),
            raw,
            name.as_mut_ptr(),
            &mut name_len,
            domain.as_mut_ptr(),
            &mut domain_len,
            &mut kind,
        )
    };
    if found == 0 {
        return sid.to_string();
    }
    // On success each length leaves the terminating NUL out.
    let text = |buffer: &[u16], len: u32| {
        String::from_utf16_lossy(buffer.get(..len as usize).unwrap_or_default())
    };
    match (text(&domain, domain_len), text(&name, name_len)) {
        (domain, name) if domain.is_empty() => name,
        (domain, name) => format!(r"{domain}\{name}"),
    }
}

/// Check if a file is executable.
/// Unix: checks the executable bit in mode.
/// Windows: checks file extension against known executable types.
#[cfg(unix)]
pub fn is_executable(_path: &std::path::Path, metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(windows)]
pub fn is_executable(path: &std::path::Path, _metadata: &std::fs::Metadata) -> bool {
    const EXECUTABLE_EXTENSIONS: &[&str] = &["exe", "cmd", "bat", "ps1", "com"];
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| EXECUTABLE_EXTENSIONS.contains(&e.to_lowercase().as_str()))
        .unwrap_or(false)
}

/// A file's identity on its filesystem: inode + device on Unix, file index +
/// volume serial on Windows.
///
/// Two paths yielding the same identity name one file — that is
/// [`is_same_inode`], which is built from this. The OTHER question it answers is
/// the one a long-lived handle has to ask: does this path STILL name the file I
/// opened? After a rename there is no second path left to compare, so a holder
/// captures the identity at open and re-derives it from the path later. A daemon
/// holding a SQLite connection while a CLI run migrates the database out from
/// under it would otherwise write into an orphaned inode with no error and no
/// log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileIdentity {
    device: u64,
    file: u64,
}

/// The identity of the file `path` names right now, or `None` when the question
/// could not be answered — the file is gone, or the probe itself failed.
///
/// Reach for [`try_file_identity`] where the difference matters: a caller acting
/// on "this is no longer the file that was opened" must not act the same way on
/// "the question could not be asked".
pub fn file_identity(path: &std::path::Path) -> Option<FileIdentity> {
    try_file_identity(path).ok()
}

/// The identity of the file `path` names right now, reporting WHY when it cannot
/// be determined.
///
/// [`std::io::ErrorKind::NotFound`] is the answer "nothing is there", which is
/// the only one that means the path stopped naming what it used to. Every other
/// error (a directory that lost `+x`, a sharing violation from a third party on
/// Windows) means the probe failed, and a caller comparing against a captured
/// identity should hold what it has rather than act on a question it could not
/// ask.
#[cfg(unix)]
pub fn try_file_identity(path: &std::path::Path) -> std::io::Result<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path)?;
    Ok(FileIdentity {
        device: meta.dev(),
        file: meta.ino(),
    })
}

/// Check if two paths refer to the same file (same inode on Unix, same file index on Windows).
pub fn is_same_inode(a: &std::path::Path, b: &std::path::Path) -> bool {
    match (file_identity(a), file_identity(b)) {
        (Some(ia), Some(ib)) => ia == ib,
        _ => false,
    }
}

/// The Windows arm of [`try_file_identity`]. The probe is an open rather than a
/// stat, so it can also fail with a sharing violation.
///
/// Opened with no access rights and `FILE_FLAG_BACKUP_SEMANTICS`, which is what
/// lets a DIRECTORY handle be obtained at all: a plain `File::open` fails with
/// "access is denied" on one, so `is_same_inode` answered `false` for two
/// spellings of the same directory on Windows and every refusal built on it
/// silently stopped refusing there. Zero access is enough — the file index and
/// volume serial come from the handle's metadata, not from its contents — and
/// it is also what lets the probe answer for a file another process holds
/// exclusively.
#[cfg(windows)]
pub fn try_file_identity(path: &std::path::Path) -> std::io::Result<FileIdentity> {
    let info = handle_information(path)?;
    Ok(FileIdentity {
        device: u64::from(info.dwVolumeSerialNumber),
        file: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    })
}

/// How many names the file at `path` has.
#[cfg(windows)]
pub(crate) fn hard_link_count(path: &std::path::Path) -> std::io::Result<u32> {
    handle_information(path).map(|info| info.nNumberOfLinks)
}

#[cfg(windows)]
fn handle_information(
    path: &std::path::Path,
) -> std::io::Result<windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
    use windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandle;

    // unrecorded-write-ok: opened to ask about the file
    let file = std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    // SAFETY: `BY_HANDLE_FILE_INFORMATION` is a plain-old-data struct of
    // integer fields; the all-zero bit pattern is a valid initial value
    // that `GetFileInformationByHandle` overwrites before it is read.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `file.as_raw_handle()` returns a valid, open Win32 file
    // handle owned by `file`, which outlives the call. `&mut info`
    // points to sufficient, aligned, writable memory for the out
    // parameter. No aliasing: `info` is stack-local.
    let ret = unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) };
    if ret == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::{parse_octal_mode, try_file_identity};

    #[test]
    fn a_copy_of_an_access_list_keeps_the_entries_a_file_was_given_itself() {
        use super::{INHERITED_ENTRY, left_out_of_a_copy};
        const GIVEN: u8 = 0;
        // What a directory passes on to what is made in it carries more flags.
        const INHERITED: u8 = INHERITED_ENTRY | 0x03;
        let inheriting = |flags: &[u8]| left_out_of_a_copy(false, flags);

        assert_eq!(inheriting(&[INHERITED, INHERITED]), None);
        assert_eq!(inheriting(&[]), None);
        assert_eq!(inheriting(&[GIVEN]), Some(vec![]));
        assert_eq!(
            inheriting(&[GIVEN, INHERITED, GIVEN, INHERITED]),
            Some(vec![3, 1])
        );
        // One of its own, an empty one included, is copied as it is.
        assert_eq!(left_out_of_a_copy(true, &[]), Some(vec![]));
        assert_eq!(left_out_of_a_copy(true, &[GIVEN]), Some(vec![]));
    }

    #[cfg(windows)]
    #[test]
    fn a_copy_beside_a_file_that_inherits_shuts_out_who_that_file_does() {
        const GUESTS: &str = "*S-1-5-32-546:(R)";
        let dir = tempfile::tempdir().unwrap();
        let (original, copy) = (dir.path().join("original"), dir.path().join("copy"));
        std::fs::write(&original, b"x").unwrap();
        std::fs::write(&copy, b"").unwrap();
        let icacls = |args: &[&std::ffi::OsStr]| {
            let _path = crate::test_helpers::path_env_read_guard();
            let out = std::process::Command::new("icacls.exe")
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        };
        icacls(&[original.as_os_str(), "/deny".as_ref(), GUESTS.as_ref()]);
        let flags_of = |path: &std::path::Path| {
            let raw = super::raw_access(path).unwrap();
            assert!(!raw.list.is_null() && !raw.protected, "{path:?}");
            // SAFETY: the list is not null and is inside the descriptor `raw`
            // holds past this call.
            unsafe { super::entry_flags(raw.list) }.unwrap()
        };
        let given = flags_of(&original);
        assert!(given.iter().any(|f| f & super::INHERITED_ENTRY == 0));
        assert_ne!(flags_of(&copy), given);

        super::copy_own_access_list(&original, &copy).unwrap();

        assert_eq!(flags_of(&copy), given);
        // The entry it gained lets nobody in, so it is the denial.
        let allowed = |path| super::file_access(path).unwrap().allowed;
        assert_eq!(allowed(&copy), allowed(&original));
    }

    /// A FAT volume takes a new mode and keeps none of it, other filesystems
    /// refuse the change to the file's own owner.
    #[cfg(unix)]
    #[test]
    fn a_mode_the_filesystem_does_not_keep_is_told_from_a_refusal() {
        use std::io::ErrorKind::{NotFound, PermissionDenied, Unsupported};
        let kind =
            |set, after, may_set| super::kept_mode(set, after, may_set).map_err(|e| e.kind());
        assert_eq!(kind(Ok(()), 0o100600, true), Ok(()));
        assert_eq!(kind(Ok(()), 0o100755, true), Err(Unsupported));
        let refused = || Err(PermissionDenied.into());
        assert_eq!(kind(refused(), 0o100755, true), Err(Unsupported));
        // A FAT volume mounted with `umask=077` is private as it is.
        for may_set in [true, false] {
            assert_eq!(kind(refused(), 0o100700, may_set), Ok(()));
        }
        assert_eq!(kind(refused(), 0o100644, false), Err(PermissionDenied));
        assert_eq!(kind(Err(NotFound.into()), 0o100644, true), Err(NotFound));
    }

    #[test]
    fn an_elevated_user_takes_over_the_groups_files_outside_the_services_directories() {
        use super::{ADMINISTRATORS_SID as ADMINISTRATORS, SYSTEM_SID as SYSTEM};
        const ALICE: &str = "S-1-5-21-1-2-3-1001";
        const BOB: &str = "S-1-5-21-1-2-3-1002";
        const STORE: &str = "C:/Users/alice/AppData/Local/cfgd/state.db";
        let shared = ["C:/ProgramData/cfgd", "C:/ProgramData/cfgd/state"].map(Into::into);
        let takes = |path: &str, found, kept_for, user, elevated| {
            super::takes_over(path.as_ref(), &shared, found, kept_for, user, elevated)
        };
        let of_the_group = |path| takes(path, ADMINISTRATORS, ADMINISTRATORS, ALICE, true);

        for handed_over in [
            STORE,
            "D:/cfgd/state.db",
            "D:/service/token",
            "C:/ProgramData/app/token",
            "C:/ProgramData/cfgd2/state.db",
        ] {
            assert!(of_the_group(handed_over), "{handed_over}");
        }
        // A log file beside a store already taken over.
        assert!(takes(STORE, ADMINISTRATORS, ALICE, ALICE, true));

        for the_services in [
            "C:/ProgramData/cfgd/state/state.db",
            "C:/ProgramData/cfgd/cfgd.yaml",
        ] {
            assert!(!of_the_group(the_services), "{the_services}");
        }

        let taken = |found, kept_for, user, elevated| takes(STORE, found, kept_for, user, elevated);
        assert!(!taken(ADMINISTRATORS, ADMINISTRATORS, ALICE, false));
        assert!(!taken(ADMINISTRATORS, BOB, ALICE, true), "kept for BOB");
        assert!(!taken(ADMINISTRATORS, ADMINISTRATORS, SYSTEM, true));
        for found in [ALICE, BOB, SYSTEM] {
            assert!(!taken(found, found, ALICE, true), "{found}");
        }
    }

    #[test]
    fn only_rights_that_hold_on_the_directory_itself_let_its_files_be_replaced() {
        const READ_AND_EXECUTE: u32 = 0x12_00A9;
        const MODIFY: u32 = 0x13_01BF;
        const FULL: u32 = 0x1F_01FF;
        // Add a file, add a directory, and nothing that removes one.
        const ADD: u32 = 0x12_01BF;
        const INHERITED: u8 = 0x10;
        const INHERIT_ONLY: u8 = 0x0B;
        for (mask, flags, answer) in [
            (READ_AND_EXECUTE, 0, false),
            (ADD, 0, false),
            (MODIFY, 0, true),
            (MODIFY, INHERITED, true),
            (FULL, 0, true),
            (FULL, INHERIT_ONLY, false),
            (0x1000_0000, 0, true),
            (0x1000_0000, INHERIT_ONLY, false),
        ] {
            assert_eq!(
                super::lets_replace(mask, flags),
                answer,
                "{mask:x} {flags:x}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_volume_of_a_temp_dir_keeps_access_lists() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(super::keeps_access_lists(tmp.path()).unwrap());
    }

    #[test]
    fn a_missing_path_is_reported_as_not_found() {
        // The one error kind that means "the path stopped naming what it used
        // to". A caller comparing against a captured identity acts on this and
        // on nothing else.
        let tmp = tempfile::tempdir().unwrap();
        let err = try_file_identity(&tmp.path().join("absent")).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    }

    // Unix-only: Windows maps a path through a regular file to
    // ERROR_PATH_NOT_FOUND, the same `ErrorKind::NotFound` a genuinely
    // missing parent directory gives, so the distinction this test pins is
    // not expressible there for this shape.
    #[cfg(unix)]
    #[test]
    fn a_probe_that_could_not_run_is_not_reported_as_not_found() {
        // Walking THROUGH a regular file is a probe failure, not an absence.
        // Reading it as absence is what would close a working connection over a
        // question that was never answered.
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("regular");
        std::fs::write(&file, b"x").unwrap();
        let err = try_file_identity(&file.join("under-a-file")).unwrap_err();
        assert_ne!(err.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn an_existing_file_reports_one_stable_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("regular");
        std::fs::write(&file, b"x").unwrap();
        let first = try_file_identity(&file).unwrap();
        assert_eq!(first, try_file_identity(&file).unwrap());

        // Replacing the file at the same path is a different identity, which is
        // the whole of what a holder is asking about. The replacement is
        // RENAMED over the path, which is what the production case does (a
        // state-directory migration) and what keeps the claim true on every
        // filesystem: unlink-then-create hands the same inode straight back on
        // ext4, so the simulation, not the product, would be what failed.
        let replacement = tmp.path().join("replacement");
        std::fs::write(&replacement, b"y").unwrap();
        std::fs::rename(&replacement, &file).unwrap();
        assert_ne!(first, try_file_identity(&file).unwrap());
    }

    #[test]
    fn a_directory_restricted_to_its_owner_is_private_and_still_its_owners() {
        use crate::test_helpers::{let_every_user_read, only_its_owner_reads};
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("kept");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("before"), b"x").unwrap();
        let_every_user_read(&dir);
        assert!(!only_its_owner_reads(&dir));

        super::restrict_to_owner(&dir).unwrap();
        super::restrict_to_owner(&dir).unwrap();

        assert!(only_its_owner_reads(&dir));
        std::fs::write(dir.join("after"), b"y").unwrap();
        for (name, held) in [("before", b"x"), ("after", b"y")] {
            let file = dir.join(name);
            assert_eq!(&std::fs::read(&file).unwrap(), held);
            // A file here inherits the directory's list and has none of its own.
            #[cfg(windows)]
            {
                let access = super::file_access(&file).unwrap();
                let owner = super::file_access(&dir).unwrap().owner;
                assert!(access.keeps_others_out(&owner), "{access:?}");
            }
        }
    }

    #[test]
    fn parse_octal_mode_plain() {
        assert_eq!(parse_octal_mode("755").unwrap(), 0o755);
        assert_eq!(parse_octal_mode("600").unwrap(), 0o600);
    }

    #[test]
    fn parse_octal_mode_prefix_forms() {
        assert_eq!(parse_octal_mode("0o644").unwrap(), 0o644);
        assert_eq!(parse_octal_mode("0644").unwrap(), 0o644);
    }

    #[test]
    fn parse_octal_mode_trims_whitespace() {
        assert_eq!(parse_octal_mode("  640  ").unwrap(), 0o640);
    }

    #[test]
    fn parse_octal_mode_invalid_radix_errs() {
        assert!(parse_octal_mode("9zz").is_err());
    }

    #[test]
    fn parse_octal_mode_overflow_errs() {
        // "10000" parses as 0o10000 which exceeds 0o7777.
        assert!(parse_octal_mode("10000").is_err());
    }

    /// Every no-follow chmod refuses a symlink, and the file it points at keeps
    /// its mode.
    ///
    /// `O_NOFOLLOW` is the whole of the defence, and it lives in this crate: a
    /// caller's own pin stays green while the flag is gone, because the chmod it
    /// asserts still succeeds on the regular file it planted. What breaks without
    /// the flag is the link case, so the link case is pinned beside the flag.
    #[cfg(unix)]
    #[test]
    fn a_symlink_is_refused_by_every_nofollow_chmod_and_keeps_its_targets_mode() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let secret = tmp.path().join("id_ed25519");
        std::fs::write(&secret, b"private").unwrap();
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = tmp.path().join("declared");
        std::os::unix::fs::symlink(&secret, &link).unwrap();

        let declared = super::set_file_permissions_nofollow(&link, 0o644);
        assert!(
            declared.is_err(),
            "a declared mode must refuse a symlink, got {declared:?}"
        );
        let widened = super::widen_file_permissions_nofollow(&link, 0o044);
        assert!(
            widened.is_err(),
            "a widen must refuse a symlink, got {widened:?}"
        );
        let unopened = super::set_mode_nofollow_unopened(&link, 0o644);
        assert!(
            unopened.is_err(),
            "a mode set without an open must refuse a symlink, got {unopened:?}"
        );
        let mode = std::fs::metadata(&secret).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "the file the link points at must keep its mode"
        );
    }

    /// A target its owner left unreadable is answered, never silently skipped.
    ///
    /// The no-follow pair opens the file before it chmods the descriptor, so it
    /// needs READ access where `chmod(2)` needed none. A caller that cannot open
    /// the target gets the error, and the mode it asked for is not reported as
    /// applied.
    #[cfg(unix)]
    #[test]
    fn a_target_left_unreadable_is_answered_rather_than_silently_skipped() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let key = tmp.path().join("id_ed25519");
        std::fs::write(&key, b"private").unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o000)).unwrap();

        let declared = super::set_file_permissions_nofollow(&key, 0o600);
        let mode = std::fs::metadata(&key).unwrap().permissions().mode() & 0o777;
        if crate::is_root() {
            // An elevated run's open bypasses the mode bits, so the chmod lands.
            assert!(
                declared.is_ok(),
                "root must still set the mode, got {declared:?}"
            );
            assert_eq!(mode, 0o600);
        } else {
            assert!(
                declared.is_err(),
                "an unopenable target must refuse, got {declared:?}"
            );
            assert_eq!(mode, 0o000, "a refused chmod moves nothing");
        }
    }
}
