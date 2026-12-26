/// Every environment variable `cfgd_bin()` points into the calling
/// test's own directory, with the path under that directory it names.
///
/// Together they cover the home, config, data, state, cache and runtime roots
/// `cfgd` resolves, and the pre-split legacy data directory its startup
/// migration reads. On Linux and macOS the binary reaches each through the
/// home and XDG variables. Windows resolves its cache and runtime roots
/// through known-folder lookups that ignore the environment, so there the
/// `CFGD_*` overrides are what steer them; its config root honors
/// `XDG_CONFIG_HOME` and its legacy data directory follows `LOCALAPPDATA`.
/// `DOCKER_CONFIG` names an empty directory, so the registry client finds no
/// Docker credential to send.
///
/// `CFGD_CONFIG_DIR` is left out: the CLI reads it as an explicit
/// `--config-dir`, which turns off what a run does only at the default config
/// directory, such as the `--from` refusal.
pub const ISOLATED_ENV: &[(&str, &str)] = &[
    ("HOME", "home"),
    ("USERPROFILE", "home"),
    ("XDG_CONFIG_HOME", "home/.config"),
    ("XDG_DATA_HOME", "home/.local/share"),
    ("XDG_STATE_HOME", "home/.local/state"),
    ("XDG_CACHE_HOME", "home/.cache"),
    ("XDG_RUNTIME_DIR", "home/.cache/cfgd-runtime-base"),
    ("LOCALAPPDATA", "home/AppData/Local"),
    (cfgd_core::CFGD_STATE_DIR_ENV, "state"),
    (cfgd_core::CFGD_CACHE_DIR_ENV, "home/.cache/cfgd"),
    (cfgd_core::CFGD_RUNTIME_DIR_ENV, "home/runtime"),
    (cfgd_core::oci::DOCKER_CONFIG_ENV, "home/.docker"),
];

/// Every value seam `cfgd_bin()` sets to a literal: the host facts a test
/// build reads from the environment in place of the machine
/// (`cfgd_core::tool_override`). A test build answers `None` for an unset
/// value seam, so without these a spawn would see a machine with no hostname
/// and no machine ID. A test about either fact sets its own value on the
/// returned command.
///
/// The release API base names a loopback port nothing listens on, so a
/// `cfgd upgrade` a test runs downloads no release over the binary under test.
pub const FIXED_ENV: &[(&str, &str)] = &[
    (cfgd_core::CFGD_HOSTNAME_ENV, "cfgd-test-host"),
    (cfgd_core::CFGD_MACHINE_ID_ENV, "cfgd-test-machine-id"),
    (cfgd_core::CFGD_GITHUB_API_BASE_ENV, "http://127.0.0.1:9"),
];

/// Every environment variable `cfgd_bin()` removes outright: the directories
/// systemd hands a unit (`ConfigurationDirectory=` and its siblings). `cfgd`
/// ranks `CONFIGURATION_DIRECTORY` above `XDG_CONFIG_HOME`, so a test run
/// from inside such a unit would otherwise reach that unit's real config.
pub const REMOVED_ENV: &[&str] = &[
    "CONFIGURATION_DIRECTORY",
    "STATE_DIRECTORY",
    "CACHE_DIRECTORY",
    "RUNTIME_DIRECTORY",
];

/// The working directory `cfgd_bin()` starts `cfgd` in, under the
/// calling test's own directory.
pub const WORKING_DIR: &str = "cwd";

/// Every session-manager seam `cfgd_bin()` points at a stand-in that exits 0
/// and prints nothing: `systemctl` (the user manager the env refresh and the
/// daemon service talk to), `launchctl`, `setx`, the `reg` read-back and
/// `sc.exe` (the Windows service the daemon installs). The
/// integration binary is built with `cfgd-core/test-helpers`, which refuses a
/// session read or write with its seam unset, and without a stand-in a child
/// would reach the developer's own login session. A test observing the call
/// sets its own stand-in on the returned command.
pub const SESSION_STAND_INS: &[&str] = &[
    cfgd_core::SYSTEMCTL_BIN_ENV,
    cfgd_core::LAUNCHCTL_BIN_ENV,
    cfgd_core::SETX_BIN_ENV,
    cfgd_core::REG_BIN_ENV,
    cfgd_core::SC_BIN_ENV,
];

/// Where the session stand-in is written, under the calling test's own
/// directory.
pub const STAND_IN_DIR: &str = "stand-ins";
