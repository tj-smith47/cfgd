//! The one constructor every real-binary test in this crate spawns `cfgd`
//! through.

use std::process::Command;

use assert_cmd::cargo::{CargoError, CommandCargoExt};

pub mod isolated_env;
use isolated_env::{
    FIXED_ENV, ISOLATED_ENV, REMOVED_ENV, SESSION_STAND_INS, STAND_IN_DIR, WORKING_DIR,
};

pub mod search_path;

thread_local! {
    // libtest runs every test on a thread of its own, so this is one scratch
    // tree per test: shared by each invocation the test makes, and deleted
    // when the test's thread exits.
    static ROOT: (tempfile::TempDir, std::path::PathBuf) = {
        let root = tempfile::tempdir().expect("create the calling test's directory");
        for (_, path) in ISOLATED_ENV {
            std::fs::create_dir_all(root.path().join(path))
                .expect("create the calling test's isolated directories");
        }
        std::fs::create_dir_all(root.path().join(WORKING_DIR))
            .expect("create the calling test's working directory");
        let stand_ins = root.path().join(STAND_IN_DIR);
        std::fs::create_dir_all(&stand_ins).expect("create the stand-in directory");
        let stand_in = cfgd_core::test_helpers::write_tool_shim(
            &stand_ins,
            "session-manager",
            &[cfgd_core::test_helpers::ShimArm::always("", "", 0)],
        );
        (root, stand_in)
    };
}

/// The binary under test. Assert on it through `assert_cmd::prelude`'s
/// `.assert()`, or spawn it and hold the child.
///
/// The startup update check is opted out: a fixture spawning the real binary
/// reaches GitHub over the network on every human-channel run otherwise, which
/// is no part of what any of these pins claims.
///
/// Every `CFGD_*` variable the test process inherited is removed, and so is
/// every variable in `REMOVED_ENV` and every variable a registry request
/// reads (`cfgd_core::oci::registry_request_env()`), so an exported registry
/// credential, proxy or Docker config never reaches a request a pin judges;
/// then every
/// variable in `ISOLATED_ENV` and the working directory point into the
/// calling test's own directory. Every test process in a run shares one
/// `HOME` and starts in the crate's checkout, so a `cfgd` left to resolve its
/// defaults opens the same `state.db` as every test running beside it, reads
/// the developer's own config, and resolves project scope to the checkout; a
/// developer's exported `CFGD_*` would reach every spawn the same way. A
/// variable, `--state-dir` or working directory the test sets itself after
/// this still wins.
///
/// Every value seam in `FIXED_ENV` (the hostname and machine ID a test build
/// reads in place of the host's) is set to its literal.
///
/// Every session-manager seam in `SESSION_STAND_INS` points at a stand-in that
/// exits 0, so no child reaches the developer's login session; a test that
/// observes the call sets its own stand-in.
///
/// `PATH` holds [`search_path::SYSTEM_TOOLS`] alone, and every seam in `MANAGER_SEAMS`
/// names a file no host has, because Homebrew, Go and pipx are also looked for
/// in fixed install directories. A tool the test did not plant is therefore
/// "not found", and no install, bootstrap or `sudo` reaches the machine running
/// the tests. A test plants a manager through its seam, and any other tool
/// through its seam or [`search_path::holding`].
#[allow(deprecated)] // assert_cmd 2.x cargo_bin deprecation; upgrade path is assert_cmd 3.x
pub fn cfgd_bin() -> Result<Command, CargoError> {
    let mut cmd = Command::cargo_bin("cfgd")?;
    // Windows reads environment names case-insensitively, so `cfgd_yes`
    // there is `CFGD_YES`.
    for (var, _) in std::env::vars_os() {
        if var
            .as_encoded_bytes()
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"CFGD_"))
        {
            cmd.env_remove(var);
        }
    }
    for var in REMOVED_ENV {
        cmd.env_remove(var);
    }
    for var in cfgd_core::oci::registry_request_env() {
        cmd.env_remove(var);
    }
    cmd.env(cfgd_core::CFGD_NO_UPDATE_CHECK_ENV, "1");
    for (var, value) in FIXED_ENV {
        cmd.env(var, value);
    }
    for seam in cfgd_core::test_helpers::MANAGER_SEAMS {
        cmd.env(seam, cfgd_core::test_helpers::ABSENT_SEAM_PATH);
    }
    ROOT.with(|(root, stand_in)| {
        for (var, path) in ISOLATED_ENV {
            cmd.env(var, root.path().join(path));
        }
        cmd.current_dir(root.path().join(WORKING_DIR));
        for var in SESSION_STAND_INS {
            cmd.env(var, stand_in);
        }
    });
    cmd.env(search_path::VARIABLE, search_path::holding(&[]));
    Ok(cmd)
}
