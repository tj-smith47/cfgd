//! The `PATH` a test hands what it spawns.

use std::path::{Path, PathBuf};

/// The variable [`holding`] answers a value for.
pub const VARIABLE: &str = "PATH";

/// The only host programs on that `PATH`: the shells a script step names,
/// `git`, and what the scripts under test call. No package manager,
/// downloader, `sudo` or secret-provider tool belongs here: with one
/// reachable, a test missing its stand-in installs real software on the
/// machine running it.
pub const SYSTEM_TOOLS: &[&str] = &[
    "awk", "basename", "bash", "cat", "chmod", "chown", "cmp", "cp", "cut", "date", "dirname",
    "env", "false", "find", "git", "grep", "head", "id", "ln", "ls", "mkdir", "mktemp", "mv",
    "printf", "pwd", "readlink", "rm", "rmdir", "sed", "sh", "sleep", "sort", "stat", "tail",
    "test", "touch", "tr", "true", "uname", "wc",
];

thread_local! {
    // One directory per test, deleted when the test's thread exits.
    static TOOLS: (tempfile::TempDir, Vec<PathBuf>) = {
        let root = tempfile::tempdir().expect("create the calling test's tool directory");
        let dirs = system_tool_dirs(root.path());
        (root, dirs)
    };
}

/// `dir`, filled with a link to each of [`SYSTEM_TOOLS`] this host has.
#[cfg(unix)]
fn system_tool_dirs(dir: &Path) -> Vec<PathBuf> {
    for tool in SYSTEM_TOOLS {
        if let Some(host) = cfgd_core::command_path(tool) {
            std::os::unix::fs::symlink(host, dir.join(tool)).expect("link a system tool");
        }
    }
    vec![dir.to_path_buf()]
}

/// The host's own directories holding `cmd.exe` and the [`SYSTEM_TOOLS`]: a
/// Windows program loads its libraries from the directory it is started from,
/// and creating a link takes a privilege. `powershell.exe`, which the
/// Chocolatey and Scoop installers run through, is in neither.
#[cfg(windows)]
fn system_tool_dirs(_dir: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for tool in ["cmd"].iter().chain(SYSTEM_TOOLS) {
        if let Some(parent) = cfgd_core::command_path(tool)
            .as_deref()
            .and_then(Path::parent)
            && !dirs.iter().any(|dir| dir == parent)
        {
            dirs.push(parent.to_path_buf());
        }
    }
    dirs
}

/// The `PATH` that finds the tools planted in `planted`, then
/// [`SYSTEM_TOOLS`], and nothing else this host has.
pub fn holding(planted: &[&Path]) -> std::ffi::OsString {
    TOOLS.with(|(_, tools)| {
        std::env::join_paths(
            planted
                .iter()
                .copied()
                .chain(tools.iter().map(PathBuf::as_path)),
        )
        .expect("compose the child's PATH")
    })
}
