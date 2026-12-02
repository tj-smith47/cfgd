//! The startup migration of the pre-split data directory, located from the
//! home directory alone.
//!
//! With no `XDG_DATA_HOME` the legacy directory sits under the home the
//! environment names, so a binary that could not read that home would leave a
//! state database stranded in it.

// Windows is left out: the run's new state and cache roots come from the
// known-folder API, which ignores the environment, so a run allowed to migrate
// (no `CFGD_STATE_DIR` / `CFGD_CACHE_DIR`) would move the planted database
// into the invoking user's real `%LOCALAPPDATA%`.
#![cfg(not(windows))]

mod cfgd_binary;
use cfgd_binary::cfgd_bin;

#[test]
fn startup_moves_the_legacy_state_database_found_under_the_environments_home() {
    let home = tempfile::tempdir().unwrap();
    let xdg = tempfile::tempdir().unwrap();
    #[cfg(target_os = "macos")]
    let (legacy, new_state) = {
        let data = home.path().join("Library").join("Application Support");
        (data.join("cfgd"), data.join("cfgd").join("state"))
    };
    #[cfg(not(target_os = "macos"))]
    let (legacy, new_state) = (
        home.path().join(".local").join("share").join("cfgd"),
        xdg.path().join("state").join("cfgd"),
    );
    std::fs::create_dir_all(&legacy).unwrap();
    let legacy_db = legacy.join("state.db");
    std::fs::write(&legacy_db, b"").unwrap();

    let out = cfgd_bin()
        .unwrap()
        .env("HOME", home.path())
        .env("XDG_STATE_HOME", xdg.path().join("state"))
        .env("XDG_CACHE_HOME", xdg.path().join("cache"))
        .env_remove("XDG_DATA_HOME")
        .env_remove(cfgd_core::CFGD_STATE_DIR_ENV)
        .env_remove(cfgd_core::CFGD_CACHE_DIR_ENV)
        .arg("paths")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert!(
        !legacy_db.exists() && new_state.join("state.db").is_file(),
        "the legacy state database under {} must move to {}:\nstdout: {stdout}\nstderr: {stderr}",
        legacy.display(),
        new_state.display()
    );
}
