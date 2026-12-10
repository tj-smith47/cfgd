//! Machine identity: a salted fingerprint of the operating system's machine ID,
//! and the host's short name.
//!
//! The raw machine ID never leaves this module: callers get only the
//! fingerprint, which cannot be turned back into the ID it came from.

use crate::{CFGD_HOSTNAME_ENV, CFGD_MACHINE_ID_ENV, hostname_string, sha256_hex, tool_override};

/// Prefix hashed ahead of the machine ID. A new value would rebind every
/// machine, so it changes only with the binding format.
const FINGERPRINT_SALT: &[u8] = b"cfgd-host-binding-v1\0";

/// Hex characters kept from the SHA-256 digest.
const FINGERPRINT_LEN: usize = 32;

/// This machine's fingerprint: 32 lowercase hex characters derived from the
/// operating system's machine ID, or `None` when the OS reports none.
///
/// The ID is read from `/etc/machine-id` (then `/var/lib/dbus/machine-id`) on
/// Linux, the hardware UUID (`gethostuuid`) on macOS, the registry's
/// `MachineGuid` on Windows and `kern.hostuuid` on FreeBSD. It is trimmed and
/// ASCII-lowercased before hashing, so the same ID always gives the same
/// fingerprint.
///
/// A test build reads the `CFGD_MACHINE_ID` seam instead and answers `None`
/// when it is unset, so no test sees the real machine's ID.
pub fn machine_fingerprint() -> Option<String> {
    let raw = if cfg!(any(test, feature = "test-helpers")) {
        tool_override(CFGD_MACHINE_ID_ENV)?
    } else {
        os_machine_id()?
    };
    fingerprint_of(&raw)
}

/// The first label of the system hostname, ASCII-lowercased (`Laptop.local`
/// gives `laptop`), or `None` when the hostname is empty or unknown.
///
/// A test build reads the `CFGD_HOSTNAME` seam instead and answers `None`
/// when it is unset.
pub fn short_hostname() -> Option<String> {
    let name = if cfg!(any(test, feature = "test-helpers")) {
        tool_override(CFGD_HOSTNAME_ENV)?
    } else {
        hostname_string()
    };
    first_label(&name)
}

fn fingerprint_of(raw: &str) -> Option<String> {
    let id = raw.trim().to_ascii_lowercase();
    // An unset hardware UUID reads back as all zeros, which every such
    // machine shares.
    if id.bytes().all(|b| b == b'0' || b == b'-') {
        return None;
    }
    let mut data = Vec::with_capacity(FINGERPRINT_SALT.len() + id.len());
    data.extend_from_slice(FINGERPRINT_SALT);
    data.extend_from_slice(id.as_bytes());
    let mut hex = sha256_hex(&data);
    hex.truncate(FINGERPRINT_LEN);
    Some(hex)
}

fn first_label(name: &str) -> Option<String> {
    let label = name.trim().split('.').next().unwrap_or_default();
    if label.is_empty() || label.eq_ignore_ascii_case("unknown") {
        return None;
    }
    Some(label.to_ascii_lowercase())
}

/// The machine ID a systemd or D-Bus `machine-id` file holds, or `None` when
/// the file is missing, empty or still `uninitialized` (first boot).
#[cfg(any(target_os = "linux", test))]
fn read_machine_id_file(path: &std::path::Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let id = raw.trim();
    if id.is_empty() || id == "uninitialized" {
        return None;
    }
    Some(id.to_owned())
}

/// The ID in the first of `paths` that holds one, in order.
#[cfg(any(target_os = "linux", test))]
fn first_machine_id(paths: &[&std::path::Path]) -> Option<String> {
    paths.iter().find_map(|path| read_machine_id_file(path))
}

#[cfg(target_os = "linux")]
fn os_machine_id() -> Option<String> {
    first_machine_id(&[
        std::path::Path::new("/etc/machine-id"),
        std::path::Path::new("/var/lib/dbus/machine-id"),
    ])
}

#[cfg(target_os = "macos")]
fn os_machine_id() -> Option<String> {
    use std::fmt::Write;

    let mut uuid = [0u8; 16];
    let wait = libc::timespec {
        tv_sec: 5,
        tv_nsec: 0,
    };
    // SAFETY: `uuid` is 16 writable bytes, the size of the `uuid_t` the call
    // fills, and `wait` is a valid timespec; both outlive the call.
    let rc = unsafe { libc::gethostuuid(uuid.as_mut_ptr(), &wait) };
    if rc != 0 {
        return None;
    }
    let mut id = String::with_capacity(36);
    for (at, byte) in uuid.iter().enumerate() {
        if matches!(at, 4 | 6 | 8 | 10) {
            id.push('-');
        }
        let _ = write!(id, "{byte:02x}");
    }
    Some(id)
}

#[cfg(windows)]
fn os_machine_id() -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Registry::{
        HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY, RegGetValueW,
    };

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }
    let key = wide(r"SOFTWARE\Microsoft\Cryptography");
    let value = wide("MachineGuid");
    // A GUID string is 36 characters; a longer value fails with
    // ERROR_MORE_DATA and reads as no ID.
    let mut buf = [0u16; 64];
    let mut bytes = std::mem::size_of_val(&buf) as u32;
    // SAFETY: `key` and `value` are NUL-terminated UTF-16 strings, `buf` is
    // writable for the `bytes` it is declared to hold, and a null type
    // pointer is permitted; all outlive the call. RRF_SUBKEY_WOW6464KEY reads
    // the 64-bit view, where the value lives, from a 32-bit process too.
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if rc != 0 {
        return None;
    }
    let written = &buf[..(bytes as usize / 2).min(buf.len())];
    let end = written
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(written.len());
    String::from_utf16(&written[..end]).ok()
}

#[cfg(target_os = "freebsd")]
fn os_machine_id() -> Option<String> {
    let mut buf = [0u8; 64];
    let mut len = buf.len();
    // SAFETY: the name is a NUL-terminated C string, `buf` is writable for
    // the `len` bytes it is declared to hold, and a null new value with
    // length 0 reads without writing; all outlive the call.
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.hostuuid".as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    let written = &buf[..len.min(buf.len())];
    let end = written
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(written.len());
    std::str::from_utf8(&written[..end]).ok().map(str::to_owned)
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "freebsd",
    windows
)))]
fn os_machine_id() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::EnvVarGuard;
    use serial_test::serial;
    use std::io::Write;

    #[test]
    fn fingerprint_is_the_salted_sha256_prefix_of_the_normalized_id() {
        // printf 'cfgd-host-binding-v1\0%s' 0123456789abcdef0123456789abcdef | sha256sum
        let expected = "78c4734842fca8c8babb2ab4087ca5d3";
        assert_eq!(
            fingerprint_of("0123456789abcdef0123456789abcdef").as_deref(),
            Some(expected)
        );
        assert_eq!(
            fingerprint_of("  0123456789ABCDEF0123456789ABCDEF\n").as_deref(),
            Some(expected),
            "surrounding whitespace and case do not change the fingerprint"
        );
    }

    #[test]
    fn fingerprint_refuses_an_empty_or_all_zero_id() {
        assert_eq!(fingerprint_of(""), None);
        assert_eq!(fingerprint_of(" \n"), None);
        assert_eq!(fingerprint_of("00000000-0000-0000-0000-000000000000"), None);
    }

    #[test]
    fn machine_id_file_yields_its_trimmed_id() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("machine-id");
        std::fs::write(&path, "0123456789abcdef0123456789abcdef\n").expect("write");
        assert_eq!(
            read_machine_id_file(&path).as_deref(),
            Some("0123456789abcdef0123456789abcdef")
        );
    }

    #[test]
    fn machine_id_file_that_is_missing_empty_or_uninitialized_yields_none() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("machine-id");
        assert_eq!(read_machine_id_file(&path), None, "missing");
        for content in ["", "\n", "uninitialized\n"] {
            std::fs::write(&path, content).expect("write");
            assert_eq!(read_machine_id_file(&path), None, "{content:?}");
        }
    }

    #[test]
    fn first_machine_id_takes_the_first_file_holding_an_id() {
        let dir = tempfile::tempdir().expect("tempdir");
        let etc = dir.path().join("etc-machine-id");
        let dbus = dir.path().join("dbus-machine-id");
        let paths = [etc.as_path(), dbus.as_path()];
        assert_eq!(first_machine_id(&paths), None, "both missing");

        std::fs::write(&dbus, "dbus-id\n").expect("write");
        std::fs::write(&etc, "uninitialized\n").expect("write");
        assert_eq!(
            first_machine_id(&paths).as_deref(),
            Some("dbus-id"),
            "an uninitialized first file falls back to the second"
        );

        std::fs::write(&etc, "etc-id\n").expect("write");
        assert_eq!(
            first_machine_id(&paths).as_deref(),
            Some("etc-id"),
            "first wins"
        );
    }

    #[test]
    fn first_label_is_the_lowercased_name_before_the_first_dot() {
        assert_eq!(first_label("Laptop.local").as_deref(), Some("laptop"));
        assert_eq!(first_label("WORKSTATION").as_deref(), Some("workstation"));
        assert_eq!(
            first_label("db-1.corp.example.com").as_deref(),
            Some("db-1")
        );
    }

    #[test]
    fn first_label_of_an_empty_or_unknown_hostname_is_none() {
        for name in ["", "  ", ".local", "unknown", "Unknown"] {
            assert_eq!(first_label(name), None, "{name:?}");
        }
    }

    #[test]
    #[serial]
    fn a_test_build_reads_only_the_seams() {
        let _host = EnvVarGuard::unset(CFGD_HOSTNAME_ENV);
        let _id = EnvVarGuard::unset(CFGD_MACHINE_ID_ENV);
        assert_eq!(short_hostname(), None, "unset seam never falls back");
        assert_eq!(machine_fingerprint(), None, "unset seam never falls back");

        let _host = EnvVarGuard::set(CFGD_HOSTNAME_ENV, "Build-Box.example.com");
        let _id = EnvVarGuard::set(CFGD_MACHINE_ID_ENV, "0123456789abcdef0123456789abcdef");
        assert_eq!(short_hostname().as_deref(), Some("build-box"));
        assert_eq!(
            machine_fingerprint().as_deref(),
            Some("78c4734842fca8c8babb2ab4087ca5d3")
        );
    }

    #[test]
    #[cfg_attr(
        target_os = "linux",
        ignore = "a Linux container may carry no machine-id file; run with --ignored on a host"
    )]
    fn the_real_machine_id_gives_a_stable_fingerprint() {
        let first = os_machine_id().and_then(|raw| fingerprint_of(&raw));
        let second = os_machine_id().and_then(|raw| fingerprint_of(&raw));
        let fingerprint = first.expect("this host reports a machine ID");
        // Written past libtest's capture so a run on each OS shows the value.
        let _ = writeln!(std::io::stderr(), "machine fingerprint: {fingerprint}");
        assert_eq!(fingerprint.len(), FINGERPRINT_LEN);
        assert!(
            fingerprint
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "{fingerprint}"
        );
        assert_eq!(second.as_deref(), Some(fingerprint.as_str()));
    }
}
