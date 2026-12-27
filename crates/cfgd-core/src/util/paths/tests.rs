use super::*;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

// --- spawn_blocking_with_test_home: override round-trips onto the worker ---

#[tokio::test(flavor = "current_thread")]
async fn spawn_blocking_with_test_home_round_trips_override_into_worker() {
    let dir = tempfile::TempDir::new().unwrap();
    let expected = dir.path().to_path_buf();
    let _home = with_test_home_guard(dir.path());
    let seen = spawn_blocking_with_test_home(test_home_override)
        .await
        .unwrap();
    assert_eq!(seen, Some(expected));
    // The worker's guard is scoped to the closure; the caller's override
    // is untouched.
    assert_eq!(test_home_override().as_deref(), Some(dir.path()));
}

#[tokio::test(flavor = "current_thread")]
async fn spawn_blocking_with_test_home_is_transparent_without_override() {
    assert_eq!(test_home_override(), None);
    let seen = spawn_blocking_with_test_home(test_home_override)
        .await
        .unwrap();
    assert_eq!(seen, None);
}

// --- resolve_* override precedence (flag/env path wins) ---

#[test]
fn resolve_config_dir_returns_override_when_some() {
    let over = PathBuf::from("/explicit/config");
    assert_eq!(resolve_config_dir(Some(&over), Scope::User).unwrap(), over);
}

#[test]
fn resolve_config_dir_falls_through_to_default_when_none() {
    let dir = tempfile::tempdir().unwrap();
    let _sd = crate::with_test_dir_env("CONFIGURATION_DIRECTORY", None);
    let _home = with_test_home_guard(dir.path());
    assert_eq!(
        resolve_config_dir(None, Scope::User).unwrap(),
        default_config_dir().unwrap()
    );
}

#[test]
fn resolve_state_dir_returns_override_when_some() {
    let over = PathBuf::from("/explicit/state");
    assert_eq!(resolve_state_dir(Some(&over), Scope::User).unwrap(), over);
}

#[test]
fn resolve_state_dir_falls_through_to_default_when_none() {
    let _cfgd = crate::with_test_dir_env(crate::CFGD_STATE_DIR_ENV, Some("/from/env/state"));
    assert_eq!(
        resolve_state_dir(None, Scope::User).unwrap(),
        crate::state::default_state_dir().unwrap()
    );
}

#[test]
fn resolve_cache_dir_returns_override_when_some() {
    let over = PathBuf::from("/explicit/cache");
    assert_eq!(resolve_cache_dir(Some(&over), Scope::User).unwrap(), over);
}

#[test]
fn resolve_cache_dir_falls_through_to_default_when_none() {
    let dir = tempfile::tempdir().unwrap();
    let _sd = crate::with_test_dir_env("CACHE_DIRECTORY", None);
    let _home = with_test_home_guard(dir.path());
    assert_eq!(
        resolve_cache_dir(None, Scope::User).unwrap(),
        default_cache_dir().unwrap()
    );
}

#[test]
fn resolve_runtime_dir_returns_override_when_some() {
    let over = PathBuf::from("/explicit/runtime");
    assert_eq!(
        resolve_runtime_dir(Some(&over), Scope::User).unwrap(),
        Some(over)
    );
}

#[test]
fn resolve_runtime_dir_falls_through_to_default_when_none() {
    let dir = tempfile::tempdir().unwrap();
    let _sd = crate::with_test_dir_env("RUNTIME_DIRECTORY", None);
    let _home = with_test_home_guard(dir.path());
    let _xdg = crate::with_test_dir_env("XDG_RUNTIME_DIR", Some("/run/user/test"));
    assert_eq!(
        resolve_runtime_dir(None, Scope::User).unwrap(),
        default_runtime_dir().unwrap()
    );
}

// --- default_state_dir: CFGD_STATE_DIR short-circuit + XDG_STATE_HOME ---

#[test]
fn default_state_dir_honors_cfgd_state_dir_env() {
    let _cfgd = crate::with_test_dir_env(crate::CFGD_STATE_DIR_ENV, Some("/verbatim/state/dir"));
    assert_eq!(
        crate::state::default_state_dir().unwrap(),
        PathBuf::from("/verbatim/state/dir")
    );
}

/// The hand-written XDG arms of the state and cache roots, with a home present:
/// an absolute `XDG_*_HOME` wins over the home, and an unset, empty or relative
/// one falls back to it. The test home short-circuits ahead of these arms in
/// `default_state_dir_for` / `default_cache_dir_for`, so each arm is driven
/// through the function its resolver calls, handed the same
/// `xdg_home_cfgd(<var>)` read the resolver makes (the variable set on this
/// thread's overlay) and the home as an argument in place of `home_dir_var()`.
#[cfg(not(any(
    windows,
    target_os = "macos",
    target_os = "ios",
    target_arch = "wasm32"
)))]
#[test]
fn the_unix_state_and_cache_roots_prefer_an_absolute_xdg_home_over_the_home() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let home_str = || Some(home.to_string_lossy().into_owned());
    type Arm = fn(Option<PathBuf>, Option<String>) -> crate::errors::Result<PathBuf>;
    let cases: [(&str, Arm, PathBuf); 2] = [
        (
            "XDG_STATE_HOME",
            crate::state::user_state_dir_under,
            home.join(".local").join("state").join("cfgd"),
        ),
        (
            "XDG_CACHE_HOME",
            user_cache_dir_under,
            home.join(".cache").join("cfgd"),
        ),
    ];
    for (var, resolve, under_home) in cases {
        let xdg = dir.path().join(var.to_ascii_lowercase());
        {
            let _xdg = crate::with_test_dir_env(var, Some(xdg.to_str().unwrap()));
            assert_eq!(
                resolve(xdg_home_cfgd(var), home_str()).unwrap(),
                xdg.join("cfgd"),
                "{var} absolute"
            );
        }
        for value in [None, Some(""), Some("relative/dir")] {
            let _xdg = crate::with_test_dir_env(var, value);
            assert_eq!(
                resolve(xdg_home_cfgd(var), home_str()).unwrap(),
                under_home,
                "{var}={value:?}"
            );
        }
    }
}

/// Clears every tier above the home-derived state default, so the answer
/// comes from the home (or its absence) and `XDG_STATE_HOME` alone.
fn homeless_state_env() -> ([crate::DirEnvGuard; 2], TestHomeGuard) {
    (
        [
            crate::with_test_dir_env(crate::CFGD_STATE_DIR_ENV, None),
            crate::with_test_dir_env("STATE_DIRECTORY", None),
        ],
        with_no_test_home_guard(),
    )
}

fn is_home_unresolved(err: &crate::errors::CfgdError, want: &str) -> bool {
    matches!(
        err,
        crate::errors::CfgdError::Config(crate::errors::ConfigError::HomeDirectoryUnresolved { role })
            if *role == want
    )
}

#[test]
fn default_state_dir_without_a_home_resolves_under_an_absolute_xdg_state_home() {
    let dir = tempfile::tempdir().unwrap();
    let _env = homeless_state_env();
    let _xdg = crate::with_test_dir_env("XDG_STATE_HOME", Some(dir.path().to_str().unwrap()));
    assert_eq!(
        crate::state::default_state_dir().unwrap(),
        dir.path().join("cfgd")
    );
}

#[test]
fn default_state_dir_without_a_home_ignores_an_empty_or_relative_xdg_state_home() {
    let _env = homeless_state_env();
    for value in ["", "relative/state"] {
        let _xdg = crate::with_test_dir_env("XDG_STATE_HOME", Some(value));
        let err = crate::state::default_state_dir().unwrap_err();
        assert!(
            is_home_unresolved(&err, "state"),
            "XDG_STATE_HOME={value:?} must leave the state dir unresolved, got: {err}"
        );
    }
}

/// A lookup answering only for the named variables, as an environment holding
/// just those would.
fn env_of<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    move |var| {
        vars.iter()
            .find(|(name, _)| *name == var)
            .map(|(_, value)| (*value).to_string())
    }
}

#[test]
fn an_empty_home_variable_counts_as_no_home() {
    assert_eq!(home_from_env(env_of(&[])), None);
    assert_eq!(home_from_env(env_of(&[("HOME", "")])), None);
    assert_eq!(
        home_from_env(env_of(&[("HOME", ""), ("USERPROFILE", "")])),
        None
    );
}

#[cfg(unix)]
#[test]
fn the_home_variable_alone_names_the_home_on_unix() {
    assert_eq!(
        home_from_env(env_of(&[("HOME", "/h"), ("USERPROFILE", "/u")])),
        Some("/h".to_string())
    );
    assert_eq!(home_from_env(env_of(&[("USERPROFILE", "/u")])), None);
}

#[cfg(windows)]
#[test]
fn userprofile_leads_home_and_an_empty_one_falls_through_to_home_on_windows() {
    assert_eq!(
        home_from_env(env_of(&[("HOME", "/h"), ("USERPROFILE", "/u")])),
        Some("/u".to_string())
    );
    assert_eq!(
        home_from_env(env_of(&[("HOME", "/h"), ("USERPROFILE", "")])),
        Some("/h".to_string())
    );
}

#[test]
fn a_homeless_thread_reads_no_home_whatever_the_environment_holds() {
    let dir = tempfile::tempdir().unwrap();
    let _home = with_test_home_guard(dir.path());
    {
        let _homeless = with_no_test_home_guard();
        assert_eq!(home_dir_var(), None);
        assert!(test_home_override().is_none());
    }
    assert_eq!(test_home_override().as_deref(), Some(dir.path()));
}

#[tokio::test(flavor = "current_thread")]
async fn spawn_blocking_with_test_home_carries_the_homeless_state_into_worker() {
    let _homeless = with_no_test_home_guard();
    let seen = spawn_blocking_with_test_home(home_dir_var).await.unwrap();
    assert_eq!(seen, None);
}

// --- default_cache_dir: single root, tail = cfgd ---

#[test]
fn default_cache_dir_tail_is_cfgd() {
    let dir = tempfile::tempdir().unwrap();
    let _cfgd = crate::with_test_dir_env(crate::CFGD_CACHE_DIR_ENV, None);
    let _sd = crate::with_test_dir_env("CACHE_DIRECTORY", None);
    let _home = with_test_home_guard(dir.path());
    let cache = default_cache_dir().unwrap();
    assert!(
        cache.ends_with("cfgd"),
        "tail must be cfgd, got: {}",
        cache.display()
    );
    assert!(
        cache.starts_with(dir.path()),
        "must be under test home, got: {}",
        cache.display()
    );
}

#[test]
fn default_cache_dir_honors_cfgd_cache_dir_env() {
    let _cfgd = crate::with_test_dir_env(crate::CFGD_CACHE_DIR_ENV, Some("/verbatim/cache/dir"));
    assert_eq!(
        default_cache_dir().unwrap(),
        PathBuf::from("/verbatim/cache/dir")
    );
}

fn homeless_cache_env() -> ([crate::DirEnvGuard; 2], TestHomeGuard) {
    (
        [
            crate::with_test_dir_env(crate::CFGD_CACHE_DIR_ENV, None),
            crate::with_test_dir_env("CACHE_DIRECTORY", None),
        ],
        with_no_test_home_guard(),
    )
}

/// `directories` would find a home through the passwd database (or the
/// Windows known-folder API) here; the cache follows `home_dir_var` instead,
/// as the state directory does.
#[test]
fn default_cache_dir_without_a_home_or_xdg_cache_home_is_unresolved() {
    let _env = homeless_cache_env();
    for value in [None, Some(""), Some("relative/cache")] {
        let _xdg = match value {
            Some(v) => crate::with_test_dir_env("XDG_CACHE_HOME", Some(v)),
            None => crate::with_test_dir_env("XDG_CACHE_HOME", None),
        };
        let err = default_cache_dir().unwrap_err();
        assert!(
            is_home_unresolved(&err, "cache"),
            "XDG_CACHE_HOME={value:?} must leave the cache dir unresolved, got: {err}"
        );
    }
}

#[test]
fn default_cache_dir_without_a_home_resolves_under_an_absolute_xdg_cache_home() {
    let dir = tempfile::tempdir().unwrap();
    let _env = homeless_cache_env();
    let _xdg = crate::with_test_dir_env("XDG_CACHE_HOME", Some(dir.path().to_str().unwrap()));
    assert_eq!(default_cache_dir().unwrap(), dir.path().join("cfgd"));
}

/// The home is native and what follows `~` is as typed; the expanded path is
/// spelled with the separator of the OS throughout, a closing one kept.
#[test]
fn an_expanded_tilde_path_is_spelled_with_one_separator() {
    let home = tempfile::tempdir().unwrap();
    let _home = with_test_home_guard(home.path());
    let native = home.path().join("a").join("b");
    let closed = native.join("");
    for (typed, spelled) in [("~/a/b", &native), ("~/a/b/", &closed)] {
        let expanded = expand_tilde(std::path::Path::new(typed), "test").unwrap();
        assert_eq!(expanded.as_os_str(), spelled.as_os_str(), "{typed}");
    }
}

/// With no home the default config directory is refused on every platform, while
/// the spelling a `--config` default shows keeps the `~`.
#[test]
fn default_config_dir_without_a_home_is_refused() {
    let _cfg = crate::with_test_dir_env("CONFIGURATION_DIRECTORY", None);
    let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
    let _home = with_no_test_home_guard();
    match default_config_dir() {
        Err(crate::errors::CfgdError::Config(crate::errors::ConfigError::PathHomeUnresolved {
            role: "config directory",
            path,
        })) => {
            assert!(path.starts_with("~"), "got: {}", path.display());
        }
        other => panic!("expected PathHomeUnresolved, got {other:?}"),
    }
    assert!(default_config_dir_spelling(Scope::User).starts_with("~"));
}

#[test]
fn default_runtime_dir_without_a_home_is_none() {
    let _rt = crate::with_test_dir_env(crate::CFGD_RUNTIME_DIR_ENV, None);
    let _sd = crate::with_test_dir_env("RUNTIME_DIRECTORY", None);
    let _xdg = crate::with_test_dir_env("XDG_RUNTIME_DIR", None);
    let _home = with_no_test_home_guard();
    assert_eq!(default_runtime_dir().unwrap(), None);
}

#[cfg(target_os = "linux")]
#[test]
fn default_runtime_dir_ignores_a_relative_xdg_runtime_dir() {
    let dir = tempfile::tempdir().unwrap();
    let _rt = crate::with_test_dir_env(crate::CFGD_RUNTIME_DIR_ENV, None);
    let _sd = crate::with_test_dir_env("RUNTIME_DIRECTORY", None);
    let _xdg = crate::with_test_dir_env("XDG_RUNTIME_DIR", Some("relative/run"));
    let _home = with_test_home_guard(dir.path());
    assert_eq!(
        default_runtime_dir().unwrap(),
        Some(dir.path().join(".cache").join("cfgd").join("runtime"))
    );
}

// --- ResolvedDirs: unified cache root + sub-paths ---

#[test]
fn resolved_dirs_sources_and_modules_share_one_cache_root() {
    let dir = tempfile::tempdir().unwrap();
    let _home = with_test_home_guard(dir.path());
    let _cfgd = crate::with_test_dir_env(crate::CFGD_STATE_DIR_ENV, None);
    let _cache = crate::with_test_dir_env(crate::CFGD_CACHE_DIR_ENV, None);
    let _config_sd = crate::with_test_dir_env("CONFIGURATION_DIRECTORY", None);
    let _state_sd = crate::with_test_dir_env("STATE_DIRECTORY", None);
    let _cache_sd = crate::with_test_dir_env("CACHE_DIRECTORY", None);
    let _runtime_sd = crate::with_test_dir_env("RUNTIME_DIRECTORY", None);
    let dirs = ResolvedDirs::resolve(None, None, None, None, Scope::User).unwrap();
    assert!(dirs.sources_dir().ends_with("sources"));
    assert!(dirs.module_cache_dir().ends_with("modules"));
    assert_eq!(dirs.sources_dir().parent(), Some(dirs.cache.as_path()));
    assert_eq!(dirs.module_cache_dir().parent(), Some(dirs.cache.as_path()));
    assert!(dirs.cache.ends_with("cfgd"));
}

#[test]
fn resolved_dirs_resolve_threads_overrides() {
    let cfg = Path::new("/o/config");
    let state = Path::new("/o/state");
    let cache = Path::new("/o/cache");
    let runtime = Path::new("/o/runtime");
    let dirs = ResolvedDirs::resolve(
        Some(cfg),
        Some(state),
        Some(cache),
        Some(runtime),
        Scope::User,
    )
    .unwrap();
    assert_eq!(dirs.config, cfg);
    assert_eq!(dirs.state, state);
    assert_eq!(dirs.cache, cache);
    assert_eq!(dirs.runtime.as_deref(), Some(runtime));
    assert_eq!(dirs.sources_dir(), cache.join("sources"));
    assert_eq!(dirs.module_cache_dir(), cache.join("modules"));
}

// --- default_runtime_dir: CFGD_RUNTIME_DIR short-circuit ---

#[test]
fn default_runtime_dir_honors_cfgd_runtime_dir_env() {
    let _cfgd =
        crate::with_test_dir_env(crate::CFGD_RUNTIME_DIR_ENV, Some("/verbatim/runtime/dir"));
    assert_eq!(
        default_runtime_dir().unwrap(),
        Some(PathBuf::from("/verbatim/runtime/dir"))
    );
}

// --- default_runtime_dir: XDG_RUNTIME_DIR vs cache/runtime fallback ---

#[cfg(target_os = "linux")]
#[test]
fn default_runtime_dir_uses_xdg_runtime_dir_when_set() {
    let _cfgd = crate::with_test_dir_env(crate::CFGD_RUNTIME_DIR_ENV, None);
    let _sd = crate::with_test_dir_env("RUNTIME_DIRECTORY", None);
    let _xdg = crate::with_test_dir_env("XDG_RUNTIME_DIR", Some("/run/user/4242"));
    let runtime = default_runtime_dir()
        .unwrap()
        .expect("runtime dir resolves with XDG set");
    assert_eq!(runtime, PathBuf::from("/run/user/4242").join("cfgd"));
}

#[cfg(target_os = "linux")]
#[test]
fn default_runtime_dir_falls_back_to_cache_runtime_subdir_on_linux() {
    let dir = tempfile::tempdir().unwrap();
    let _cfgd = crate::with_test_dir_env(crate::CFGD_RUNTIME_DIR_ENV, None);
    let _sd = crate::with_test_dir_env("RUNTIME_DIRECTORY", None);
    let _xdg = crate::with_test_dir_env("XDG_RUNTIME_DIR", None);
    let _home = with_test_home_guard(dir.path());
    let runtime = default_runtime_dir()
        .unwrap()
        .expect("runtime dir resolves without XDG");
    assert!(
        runtime.ends_with("cfgd/runtime"),
        "fallback must nest under cfgd/runtime, got: {}",
        runtime.display()
    );
}

// --- move_file ---

#[test]
fn move_file_relocates_and_removes_source() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("a.txt");
    let dst = dir.path().join("sub").join("b.txt");
    std::fs::write(&src, b"payload").unwrap();
    move_file(&src, &dst).unwrap();
    assert!(!src.exists(), "source must be gone after move");
    assert_eq!(std::fs::read(&dst).unwrap(), b"payload");
}

#[test]
fn move_file_refuses_when_destination_exists() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("a.txt");
    let dst = dir.path().join("b.txt");
    std::fs::write(&src, b"new").unwrap();
    std::fs::write(&dst, b"old").unwrap();
    let err = move_file(&src, &dst).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    // Neither file disturbed.
    assert_eq!(std::fs::read(&src).unwrap(), b"new");
    assert_eq!(std::fs::read(&dst).unwrap(), b"old");
}

// --- legacy_data_dir ---

#[test]
#[serial_test::serial]
fn legacy_data_dir_resolves_under_test_home() {
    let dir = tempfile::tempdir().unwrap();
    let _home = with_test_home_guard(dir.path());
    let legacy = legacy_data_dir().expect("legacy data dir resolves under test home");
    assert!(
        legacy.ends_with(".local/share/cfgd"),
        "legacy data dir must end with .local/share/cfgd, got: {}",
        legacy.display()
    );
}

// The binary spawned by a test sees no thread-local override, so the arms
// below are what isolate it: each resolves from the home it is handed.

#[test]
fn legacy_data_dir_is_unresolved_without_a_home_variable() {
    let _home = with_no_test_home_guard();
    let _xdg = crate::with_test_dir_env("XDG_DATA_HOME", None);
    let _local = crate::with_test_dir_env("LOCALAPPDATA", None);
    assert_eq!(legacy_data_dir(), None);
}

#[cfg(not(any(target_os = "macos", windows)))]
#[test]
fn legacy_data_dir_prefers_an_absolute_xdg_data_home() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home").to_string_lossy().into_owned();
    let _xdg = crate::with_test_dir_env(
        "XDG_DATA_HOME",
        Some(dir.path().join("data").to_str().unwrap()),
    );
    assert_eq!(
        legacy_data_dir_under(Some(home)),
        Some(dir.path().join("data").join("cfgd"))
    );
}

#[cfg(not(any(target_os = "macos", windows)))]
#[test]
fn legacy_data_dir_falls_back_to_home_when_xdg_data_home_is_unset_or_relative() {
    let dir = tempfile::tempdir().unwrap();
    let home = || Some(dir.path().to_string_lossy().into_owned());
    let expected = Some(dir.path().join(".local").join("share").join("cfgd"));
    {
        let _xdg = crate::with_test_dir_env("XDG_DATA_HOME", None);
        assert_eq!(legacy_data_dir_under(home()), expected);
    }
    let _xdg = crate::with_test_dir_env("XDG_DATA_HOME", Some("relative/data"));
    assert_eq!(legacy_data_dir_under(home()), expected);
}

#[cfg(target_os = "macos")]
#[test]
fn legacy_data_dir_resolves_under_home_application_support() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_string_lossy().into_owned();
    let _xdg = crate::with_test_dir_env(
        "XDG_DATA_HOME",
        Some(dir.path().join("data").to_str().unwrap()),
    );
    assert_eq!(
        legacy_data_dir_under(Some(home)),
        Some(
            dir.path()
                .join("Library")
                .join("Application Support")
                .join("cfgd")
        )
    );
}

#[cfg(windows)]
#[test]
fn legacy_data_dir_prefers_an_absolute_localappdata() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home").to_string_lossy().into_owned();
    let _local = crate::with_test_dir_env(
        "LOCALAPPDATA",
        Some(dir.path().join("local").to_str().unwrap()),
    );
    assert_eq!(
        legacy_data_dir_under(Some(home)),
        Some(dir.path().join("local").join("cfgd"))
    );
}

#[cfg(windows)]
#[test]
fn legacy_data_dir_falls_back_to_userprofile_appdata_local_without_localappdata() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_string_lossy().into_owned();
    let _local = crate::with_test_dir_env("LOCALAPPDATA", None);
    let _xdg = crate::with_test_dir_env(
        "XDG_DATA_HOME",
        Some(dir.path().join("data").to_str().unwrap()),
    );
    assert_eq!(
        legacy_data_dir_under(Some(home)),
        Some(dir.path().join("AppData").join("Local").join("cfgd"))
    );
}

// --- Scope mapping ---

#[test]
fn scope_from_system_flag_maps_both_directions() {
    assert_eq!(Scope::from_system_flag(true), Scope::System);
    assert_eq!(Scope::from_system_flag(false), Scope::User);
    assert!(Scope::System.is_system());
    assert!(!Scope::User.is_system());
}

// --- systemd_dir helper ---

#[test]
fn systemd_dir_takes_first_colon_entry() {
    let _v = crate::with_test_dir_env("STATE_DIRECTORY", Some("/var/lib/cfgd:/extra/two"));
    assert_eq!(
        systemd_dir("STATE_DIRECTORY"),
        Some(PathBuf::from("/var/lib/cfgd"))
    );
}

#[test]
fn systemd_dir_skips_leading_empty_entry() {
    let _v = crate::with_test_dir_env("STATE_DIRECTORY", Some(":/second/entry"));
    assert_eq!(
        systemd_dir("STATE_DIRECTORY"),
        Some(PathBuf::from("/second/entry"))
    );
}

#[test]
fn systemd_dir_none_when_unset_or_empty() {
    let _unset = crate::with_test_dir_env("STATE_DIRECTORY", None);
    assert_eq!(systemd_dir("STATE_DIRECTORY"), None);
    let _empty = crate::with_test_dir_env("STATE_DIRECTORY", Some(""));
    assert_eq!(systemd_dir("STATE_DIRECTORY"), None);
}

// --- CONFIG: precedence matrix ---

#[test]
fn config_systemd_dir_wins_over_system_scope() {
    let _sd = crate::with_test_dir_env("CONFIGURATION_DIRECTORY", Some("/run/systemd/cfgd-config"));
    assert_eq!(
        default_config_dir_for(Scope::System).unwrap(),
        PathBuf::from("/run/systemd/cfgd-config")
    );
}

#[test]
#[cfg(target_os = "linux")]
fn config_system_scope_is_etc_on_linux() {
    let _sd = crate::with_test_dir_env("CONFIGURATION_DIRECTORY", None);
    assert_eq!(
        default_config_dir_for(Scope::System).unwrap(),
        PathBuf::from("/etc/cfgd")
    );
}

#[test]
#[cfg(target_os = "macos")]
fn config_system_scope_is_library_on_macos() {
    let _sd = crate::with_test_dir_env("CONFIGURATION_DIRECTORY", None);
    assert_eq!(
        default_config_dir_for(Scope::System).unwrap(),
        PathBuf::from("/Library/Application Support/cfgd")
    );
}

#[test]
#[cfg(windows)]
fn config_system_scope_under_program_data_on_windows() {
    let _sd = crate::with_test_dir_env("CONFIGURATION_DIRECTORY", None);
    let resolved = default_config_dir_for(Scope::System).unwrap();
    assert!(
        resolved.ends_with("cfgd"),
        "tail must be cfgd, got: {}",
        resolved.display()
    );
    assert_eq!(resolved, program_data_dir().join("cfgd"));
}

#[test]
fn config_user_scope_matches_zero_arg_default() {
    let dir = tempfile::tempdir().unwrap();
    let _sd = crate::with_test_dir_env("CONFIGURATION_DIRECTORY", None);
    let _home = with_test_home_guard(dir.path());
    assert_eq!(
        default_config_dir_for(Scope::User).unwrap(),
        default_config_dir().unwrap()
    );
    assert!(
        default_config_dir_for(Scope::User)
            .unwrap()
            .starts_with(dir.path())
    );
}

// --- STATE: precedence matrix ---

#[test]
fn state_cfgd_env_wins_over_systemd_and_system_scope() {
    let _cfgd = crate::with_test_dir_env(crate::CFGD_STATE_DIR_ENV, Some("/from/cfgd/env"));
    let _sd = crate::with_test_dir_env("STATE_DIRECTORY", Some("/from/systemd"));
    assert_eq!(
        crate::state::default_state_dir_for(Scope::System).unwrap(),
        PathBuf::from("/from/cfgd/env")
    );
}

#[test]
fn state_systemd_dir_wins_over_system_scope() {
    let _cfgd = crate::with_test_dir_env(crate::CFGD_STATE_DIR_ENV, None);
    let _sd = crate::with_test_dir_env("STATE_DIRECTORY", Some("/from/systemd/state"));
    assert_eq!(
        crate::state::default_state_dir_for(Scope::System).unwrap(),
        PathBuf::from("/from/systemd/state")
    );
}

#[test]
#[cfg(target_os = "linux")]
fn state_system_scope_is_var_lib_on_linux() {
    let _cfgd = crate::with_test_dir_env(crate::CFGD_STATE_DIR_ENV, None);
    let _sd = crate::with_test_dir_env("STATE_DIRECTORY", None);
    assert_eq!(
        crate::state::default_state_dir_for(Scope::System).unwrap(),
        PathBuf::from("/var/lib/cfgd")
    );
}

#[test]
#[cfg(target_os = "macos")]
fn state_system_scope_is_library_on_macos() {
    let _cfgd = crate::with_test_dir_env(crate::CFGD_STATE_DIR_ENV, None);
    let _sd = crate::with_test_dir_env("STATE_DIRECTORY", None);
    assert_eq!(
        crate::state::default_state_dir_for(Scope::System).unwrap(),
        PathBuf::from("/Library/Application Support/cfgd/state")
    );
}

// --- CACHE: precedence matrix ---

#[test]
fn cache_cfgd_env_wins_over_systemd_and_system_scope() {
    let _cfgd = crate::with_test_dir_env(crate::CFGD_CACHE_DIR_ENV, Some("/from/cfgd/cache"));
    let _sd = crate::with_test_dir_env("CACHE_DIRECTORY", Some("/from/systemd/cache"));
    assert_eq!(
        default_cache_dir_for(Scope::System).unwrap(),
        PathBuf::from("/from/cfgd/cache")
    );
}

#[test]
fn cache_systemd_dir_wins_over_system_scope() {
    let _cfgd = crate::with_test_dir_env(crate::CFGD_CACHE_DIR_ENV, None);
    let _sd = crate::with_test_dir_env("CACHE_DIRECTORY", Some("/from/systemd/cache"));
    assert_eq!(
        default_cache_dir_for(Scope::System).unwrap(),
        PathBuf::from("/from/systemd/cache")
    );
}

#[test]
#[cfg(target_os = "linux")]
fn cache_system_scope_is_var_cache_on_linux() {
    let _cfgd = crate::with_test_dir_env(crate::CFGD_CACHE_DIR_ENV, None);
    let _sd = crate::with_test_dir_env("CACHE_DIRECTORY", None);
    assert_eq!(
        default_cache_dir_for(Scope::System).unwrap(),
        PathBuf::from("/var/cache/cfgd")
    );
}

#[test]
#[cfg(target_os = "macos")]
fn cache_system_scope_is_library_caches_on_macos() {
    let _cfgd = crate::with_test_dir_env(crate::CFGD_CACHE_DIR_ENV, None);
    let _sd = crate::with_test_dir_env("CACHE_DIRECTORY", None);
    assert_eq!(
        default_cache_dir_for(Scope::System).unwrap(),
        PathBuf::from("/Library/Caches/cfgd")
    );
}

// --- RUNTIME: precedence matrix ---

#[test]
fn runtime_cfgd_env_wins_over_systemd_and_system_scope() {
    let _cfgd = crate::with_test_dir_env(crate::CFGD_RUNTIME_DIR_ENV, Some("/from/cfgd/runtime"));
    let _sd = crate::with_test_dir_env("RUNTIME_DIRECTORY", Some("/from/systemd/runtime"));
    assert_eq!(
        default_runtime_dir_for(Scope::System).unwrap(),
        Some(PathBuf::from("/from/cfgd/runtime"))
    );
}

#[test]
fn runtime_systemd_dir_wins_over_system_scope() {
    let _cfgd = crate::with_test_dir_env(crate::CFGD_RUNTIME_DIR_ENV, None);
    let _sd = crate::with_test_dir_env("RUNTIME_DIRECTORY", Some("/from/systemd/runtime"));
    assert_eq!(
        default_runtime_dir_for(Scope::System).unwrap(),
        Some(PathBuf::from("/from/systemd/runtime"))
    );
}

#[test]
#[cfg(target_os = "linux")]
fn runtime_system_scope_is_run_cfgd_on_linux() {
    let _cfgd = crate::with_test_dir_env(crate::CFGD_RUNTIME_DIR_ENV, None);
    let _sd = crate::with_test_dir_env("RUNTIME_DIRECTORY", None);
    assert_eq!(
        default_runtime_dir_for(Scope::System).unwrap(),
        Some(PathBuf::from("/run/cfgd"))
    );
}

#[test]
#[cfg(target_os = "macos")]
fn runtime_system_scope_is_library_on_macos() {
    let _cfgd = crate::with_test_dir_env(crate::CFGD_RUNTIME_DIR_ENV, None);
    let _sd = crate::with_test_dir_env("RUNTIME_DIRECTORY", None);
    assert_eq!(
        default_runtime_dir_for(Scope::System).unwrap(),
        Some(PathBuf::from("/Library/Application Support/cfgd/runtime"))
    );
}

// --- Scope-aware resolvers honor the override before scope ---

#[test]
fn resolvers_override_wins_over_system_scope() {
    let over = PathBuf::from("/explicit/override");
    assert_eq!(
        resolve_config_dir(Some(&over), Scope::System).unwrap(),
        over
    );
    assert_eq!(resolve_state_dir(Some(&over), Scope::System).unwrap(), over);
    assert_eq!(resolve_cache_dir(Some(&over), Scope::System).unwrap(), over);
    assert_eq!(
        resolve_runtime_dir(Some(&over), Scope::System).unwrap(),
        Some(over)
    );
}

#[test]
#[cfg(target_os = "linux")]
fn resolved_dirs_system_scope_resolves_fhs_roots() {
    let _config_sd = crate::with_test_dir_env("CONFIGURATION_DIRECTORY", None);
    let _state_sd = crate::with_test_dir_env("STATE_DIRECTORY", None);
    let _cache_sd = crate::with_test_dir_env("CACHE_DIRECTORY", None);
    let _runtime_sd = crate::with_test_dir_env("RUNTIME_DIRECTORY", None);
    let _cfgd_state = crate::with_test_dir_env(crate::CFGD_STATE_DIR_ENV, None);
    let _cfgd_cache = crate::with_test_dir_env(crate::CFGD_CACHE_DIR_ENV, None);
    let _cfgd_runtime = crate::with_test_dir_env(crate::CFGD_RUNTIME_DIR_ENV, None);
    let dirs = ResolvedDirs::resolve(None, None, None, None, Scope::System).unwrap();
    assert_eq!(dirs.config, PathBuf::from("/etc/cfgd"));
    assert_eq!(dirs.state, PathBuf::from("/var/lib/cfgd"));
    assert_eq!(dirs.cache, PathBuf::from("/var/cache/cfgd"));
    assert_eq!(dirs.runtime, Some(PathBuf::from("/run/cfgd")));
}

// --- copy_tree_preserving_symlinks: symlinks survive the cross-fs move fallback ---

#[test]
#[cfg(unix)]
fn copy_tree_preserving_symlinks_recreates_symlinks_and_nested_files() {
    let root = tempfile::TempDir::new().unwrap();
    let src = root.path().join("src");
    let dst = root.path().join("dst");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("top.txt"), "top").unwrap();
    std::fs::write(src.join("sub").join("nested.txt"), "nested").unwrap();
    // A symlink pointing at a relative target must be recreated as a symlink,
    // not dereferenced into a copy (the whole point of this fallback helper).
    crate::create_symlink(Path::new("top.txt"), &src.join("link")).unwrap();

    copy_tree_preserving_symlinks(&src, &dst).unwrap();

    assert_eq!(std::fs::read_to_string(dst.join("top.txt")).unwrap(), "top");
    assert_eq!(
        std::fs::read_to_string(dst.join("sub").join("nested.txt")).unwrap(),
        "nested"
    );
    let link_meta = std::fs::symlink_metadata(dst.join("link")).unwrap();
    assert!(
        link_meta.file_type().is_symlink(),
        "symlink entry must remain a symlink after the copy"
    );
    assert_eq!(
        std::fs::read_link(dst.join("link")).unwrap(),
        Path::new("top.txt"),
        "symlink target must be preserved verbatim"
    );
}

// --- capture_file_state: oversized files skip content capture (sparse-file driven) ---

#[test]
fn capture_file_state_oversized_skips_content() {
    // A file larger than the 10 MiB backup cap must be recorded with oversized=true
    // and the hash of its content without the content. A sparse file (set_len)
    // exceeds the cap without writing 10 MiB, keeping the test instant and hermetic.
    let dir = tempfile::TempDir::new().unwrap();
    let big = dir.path().join("big.bin");
    let f = std::fs::File::create(&big).unwrap();
    f.set_len(11 * 1024 * 1024).unwrap();
    drop(f);

    let state = crate::capture_file_state(&big).unwrap().unwrap();
    assert!(
        state.oversized,
        "file above the cap must be flagged oversized"
    );
    assert!(
        state.content.is_empty(),
        "oversized capture must skip content"
    );
    let hash = crate::sha256_hex(&vec![0; 11 * 1024 * 1024]);
    assert_eq!(state.content_hash, hash);
    assert!(!state.is_symlink);
}

#[test]
fn capture_file_resolved_state_oversized_skips_content() {
    // The resolved-state variant applies the same cap after following symlinks.
    let dir = tempfile::TempDir::new().unwrap();
    let big = dir.path().join("big.bin");
    let f = std::fs::File::create(&big).unwrap();
    f.set_len(11 * 1024 * 1024).unwrap();
    drop(f);

    let state = crate::capture_file_resolved_state(&big).unwrap().unwrap();
    assert!(state.oversized, "resolved capture must flag oversized");
    assert!(state.content.is_empty());
    let hash = crate::sha256_hex(&vec![0; 11 * 1024 * 1024]);
    assert_eq!(state.content_hash, hash);
}

#[cfg(unix)]
#[test]
fn copy_dir_mode_failure_never_fails_the_copy() {
    // The real trigger is a filesystem with no mode bits (vfat, CIFS, some FUSE
    // mounts), which no in-process test can mount. A missing target is the same
    // shape: the chmod errors and the caller must still see a completed copy.
    // This also pins the signature — restoring the `?` stops it compiling.
    let src = tempfile::TempDir::new().unwrap();
    super::carry_dir_mode(src.path(), &src.path().join("does-not-exist"));
}

#[test]
fn fs_key_folding_is_reversible_or_absent() {
    // The two `file_path` columns are reopened as real paths, so this key must
    // round-trip. Windows cannot spell a filename containing a backslash, which
    // is exactly why folding is safe there and wrong anywhere else.
    let native = std::path::Path::new("dir").join("nested.conf");
    assert_eq!(
        crate::to_posix_fs_key(&native),
        "dir/nested.conf",
        "a native separator must reach the database as `/` on every host"
    );

    #[cfg(not(windows))]
    {
        let odd = std::path::Path::new(r"/home/me/od\d.conf");
        assert_eq!(
            crate::to_posix_fs_key(odd),
            r"/home/me/od\d.conf",
            "a POSIX filename containing a backslash names a different file once folded"
        );
        assert_eq!(
            crate::to_posix_string(odd),
            "/home/me/od/d.conf",
            "to_posix_string still folds unconditionally; it is for compare-only keys"
        );
    }
}

// --- fold_home_in_text ---

#[test]
fn both_spellings_of_a_home_fold_and_nothing_else_does() {
    let windows = [
        r"C:\Users\ADMINI~1\AppData\Local\Temp\.tmpA\home",
        r"\\?\C:\Users\Administrator\AppData\Local\Temp\.tmpA\home",
    ];
    let macos = ["/var/folders/x/home", "/private/var/folders/x/home"];
    let nested = ["/home", "/data/home/"];
    for (homes, text, folded) in [
        (
            windows,
            r"it was a link to C:\Users\Administrator\AppData\Local\Temp\.tmpA\home\dotfiles\conf",
            "it was a link to ~/dotfiles/conf",
        ),
        (
            windows,
            r"deploy C:\Users\ADMINI~1\AppData\Local\Temp\.tmpA\home\conf",
            "deploy ~/conf",
        ),
        (
            macos,
            "/private/var/folders/x/home/a: /var/folders/x/home/b",
            "~/a: ~/b",
        ),
        (nested, "/data/home/home/a, /home/b", "~/home/a, ~/b"),
        (nested, "/mnt/home/a, /homes/b", "/mnt/home/a, /homes/b"),
        (["/", ""], "/etc/hosts", "/etc/hosts"),
    ] {
        let homes = homes.map(|home| crate::to_posix_string(&*crate::strip_windows_verbatim(home)));
        assert_eq!(
            super::fold_home_spellings(&crate::to_posix_string(text), homes),
            folded,
            "{text}"
        );
    }
}

// --- absolutize_path ---

#[test]
fn absolutize_path_absolute_input_is_returned_unchanged() {
    let abs = if cfg!(windows) {
        PathBuf::from(r"C:\Users\me\cfgd.yaml")
    } else {
        PathBuf::from("/etc/cfgd/cfgd.yaml")
    };
    assert_eq!(super::absolutize_path(&abs), abs);
}

#[test]
#[serial_test::serial]
#[cfg(unix)]
fn absolutize_path_relative_input_resolves_against_cwd() {
    // `getcwd(3)` — which both `std::env::current_dir()` and
    // `absolutize_path`'s CWD join read — resolves through symlinks (macOS's
    // `/tmp` is itself `/private/tmp`), while a directory handle created
    // before the chdir keeps whatever unresolved name it was built from.
    // Chdir'ing through an *explicit* symlink reproduces that split on every
    // OS rather than only on macOS's temp layout, so this proves the fix
    // instead of merely tolerating the mac case. Unix-only because the
    // divergence under test does not exist on Windows: GetCurrentDirectory
    // keeps the symlink in the CWD, and `canonicalize` answers in `\\?\`
    // verbatim form, so neither side of this comparison has a Windows shape.
    let root = tempfile::TempDir::new().unwrap();
    let real_dir = root.path().join("real");
    std::fs::create_dir(&real_dir).unwrap();
    let link_dir = root.path().join("link");
    crate::create_symlink(&real_dir, &link_dir).unwrap();

    let original_cwd = std::env::current_dir().unwrap();
    std::env::set_current_dir(&link_dir).unwrap();
    let result = super::absolutize_path(Path::new("cfgd.yaml"));
    std::env::set_current_dir(original_cwd).unwrap();

    assert!(result.is_absolute(), "must be absolute: {result:?}");
    // Canonicalize the handle chdir'd through before deriving the
    // expectation, so both sides of the comparison sit on the same
    // (resolved) side of the symlink `getcwd(3)` already walked past.
    let expected_dir = link_dir.canonicalize().unwrap();
    assert_eq!(result, expected_dir.join("cfgd.yaml"));
}

#[test]
#[serial_test::serial]
#[cfg(unix)]
fn absolutize_path_does_not_relocate_through_a_symlinked_directory() {
    // Pins M1: a symlinked config dir (the dotfiles-repo pattern
    // `atomic_write_resolved` exists to support) must keep the path the user
    // named, not jump to the real target `realpath(3)` would resolve to.
    // Unix-only for the same reason as the test above: the expectation's
    // canonicalized-CWD shape only exists where `getcwd(3)` resolves links.
    let root = tempfile::TempDir::new().unwrap();
    let real_target = root.path().join("dotfiles");
    std::fs::create_dir(&real_target).unwrap();
    let link = root.path().join("linked-config");
    crate::create_symlink(&real_target, &link).unwrap();

    let original_cwd = std::env::current_dir().unwrap();
    std::env::set_current_dir(root.path()).unwrap();
    let result = super::absolutize_path(Path::new("linked-config/cfgd.yaml"));
    std::env::set_current_dir(original_cwd).unwrap();

    // `getcwd(3)` resolves `root.path()` itself if it sits behind a symlink
    // (macOS's `/tmp` -> `/private/tmp`); canonicalize it before deriving the
    // expectation so the comparison sits on the same side of *that* symlink.
    // The `linked-config` segment must stay UNresolved — canonicalizing it
    // too would silently pass the M1 pin below by relocating to
    // `real_target` on both sides of the assertion.
    let expected_root = root.path().canonicalize().unwrap();
    assert_eq!(result, expected_root.join("linked-config/cfgd.yaml"));
    assert!(
        !result.starts_with(&real_target),
        "must not relocate to the symlink target: {result:?}"
    );
}

#[test]
fn absolutize_path_normalizes_a_single_dot_component() {
    let dir = tempfile::TempDir::new().unwrap();
    let input = dir.path().join(".").join("cfgd.yaml");
    let result = super::absolutize_path(&input);
    assert_eq!(result, dir.path().join("cfgd.yaml"));
}

#[test]
#[cfg(not(windows))]
fn absolutize_path_leaves_dotdot_literal_on_non_windows() {
    // `..` collapsing lexically would silently disagree with a real symlink
    // earlier in the path (M1's exact concern) — `std::path::absolute`
    // deliberately leaves it alone on non-Windows rather than guessing.
    let dir = tempfile::TempDir::new().unwrap();
    let input = dir.path().join("a").join("b").join("..").join("cfgd.yaml");
    let result = super::absolutize_path(&input);
    assert_eq!(
        result,
        dir.path().join("a").join("b").join("..").join("cfgd.yaml")
    );
}

// --- strip_windows_verbatim: absolutize_path's own doc-comment claim ---

#[test]
fn strip_windows_verbatim_removes_the_prefix() {
    assert_eq!(
        super::strip_windows_verbatim(r"\\?\C:\Users\me\cfgd.yaml"),
        r"C:\Users\me\cfgd.yaml"
    );
}

#[test]
fn strip_windows_verbatim_turns_a_verbatim_share_into_a_share_path() {
    assert_eq!(
        super::strip_windows_verbatim(r"\\?\UNC\srv\share\cfgd.yaml"),
        r"\\srv\share\cfgd.yaml"
    );
    assert_eq!(
        crate::to_posix_string(std::path::Path::new(
            super::strip_windows_verbatim(r"\\?\UNC\srv\share\cfgd.yaml").as_ref()
        )),
        "//srv/share/cfgd.yaml"
    );
}

#[test]
fn strip_verbatim_path_gives_one_spelling_of_a_path() {
    for (path, plain) in [
        (r"\\?\C:\Users\me", r"C:\Users\me"),
        (r"\\?\UNC\srv\share", r"\\srv\share"),
        ("/etc/cfgd", "/etc/cfgd"),
    ] {
        assert_eq!(
            super::strip_verbatim_path(std::path::Path::new(path)),
            std::path::Path::new(plain)
        );
    }
}

#[cfg(windows)]
#[test]
fn strip_windows_verbatim_removes_the_prefix_from_a_folded_path() {
    assert_eq!(
        super::strip_windows_verbatim("//?/C:/Users/me/cfgd.yaml"),
        "C:/Users/me/cfgd.yaml"
    );
    assert_eq!(
        super::strip_windows_verbatim("//?/UNC/srv/share/cfgd.yaml"),
        "//srv/share/cfgd.yaml"
    );
}

/// Off Windows `//?/x` is an absolute path through a directory named `?`,
/// so neither folded form is taken for a verbatim prefix.
#[cfg(not(windows))]
#[test]
fn strip_windows_verbatim_leaves_a_slash_spelled_prefix_alone_off_windows() {
    for path in ["//?/x", "//?/C:/Users/me/cfgd.yaml", "//?/UNC/srv/share"] {
        assert_eq!(super::strip_windows_verbatim(path), path);
    }
}

#[test]
fn strip_windows_verbatim_is_a_noop_without_the_prefix() {
    assert_eq!(
        super::strip_windows_verbatim("/etc/cfgd/cfgd.yaml"),
        "/etc/cfgd/cfgd.yaml"
    );
}

/// A run's wall-clock total keeps its word through the normalizer, so a
/// golden pins that the closing line says `wall` and a row does not.
#[test]
fn normalize_snapshot_durations_keeps_the_wall_clock_word() {
    assert_eq!(
        super::normalize_snapshot_durations(
            "✓ brew install jq (35.9s)\n✓ Apply complete — 21 actions succeeded (278.2s wall)\n"
        ),
        "✓ brew install jq (XXs)\n✓ Apply complete — 21 actions succeeded (XXs wall)\n"
    );
    assert_eq!(
        super::normalize_snapshot_durations("— Backup did not run — 3 not attempted (<0.1s wall)"),
        "— Backup did not run — 3 not attempted (XXs wall)"
    );
    assert_eq!(
        super::normalize_snapshot_durations("(1.0s wal)"),
        "(1.0s wal)",
        "a near miss is not a duration"
    );
}

/// Windows paths are case-insensitive, so two spellings of one directory
/// differing only in case must fold to the same `PATH` entry on Windows —
/// asserted through [`super::fold_path_case_windows`] directly, which is
/// compiled on every host under test, so the claim is checked without a
/// Windows runner.
#[test]
fn fold_path_case_windows_folds_two_spellings_of_one_directory_to_one() {
    assert_eq!(
        super::fold_path_case_windows(r"C:\Tools".to_string()),
        super::fold_path_case_windows(r"c:\tools".to_string()),
        "Windows paths are case-insensitive: two spellings of one directory must compare equal"
    );
}

/// On every OTHER host a `PATH` entry's case is significant (POSIX
/// filesystems are case-sensitive by default), so [`super::normalize_path_entry`]
/// must leave case alone there — the Windows fold is the exception, not the
/// rule.
#[test]
#[cfg(not(windows))]
fn normalize_path_entry_leaves_case_alone_off_windows() {
    let home = std::path::Path::new("/home/u");
    assert_eq!(
        super::normalize_path_entry("/opt/Tools", Some(home)),
        "/opt/Tools"
    );
}

/// A symlink standing where a copy put a directory keeps its target's mode.
///
/// [`super::carry_dir_mode`] is the one chmod in this file, and it runs at the
/// end of a recursive copy, against a path whose parent an unprivileged user may
/// own. A path-based chmod there hands `src`'s mode to whatever the link
/// resolves to, which under `sudo cfgd apply` is any directory on the machine;
/// the no-follow chmod refuses the link instead and the best-effort contract
/// keeps the copy green, so this asserts the VICTIM rather than a return value.
#[test]
#[cfg(unix)]
fn carry_dir_mode_refuses_a_symlink_instead_of_chmodding_what_it_points_at() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().expect("tempdir");
    let src = tmp.path().join("src");
    std::fs::create_dir(&src).expect("create src");
    crate::set_file_permissions(&src, 0o777).expect("chmod src");

    let victim = tmp.path().join("victim");
    std::fs::create_dir(&victim).expect("create victim");
    crate::set_file_permissions(&victim, 0o700).expect("chmod victim");

    let dst = tmp.path().join("dst");
    std::os::unix::fs::symlink(&victim, &dst).expect("symlink");

    super::carry_dir_mode(&src, &dst);

    let mode = std::fs::metadata(&victim)
        .expect("stat victim")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        mode, 0o700,
        "the directory the planted link points at must keep its own mode"
    );
}

// --- lexically_normalized: the fold, and the `..` it refuses to invent ---

/// Every shape [`lexically_normalized`] folds, compared through
/// [`crate::to_posix_string`] so one table holds on both separators.
///
/// The last three rows are the ones that decide whether the fold can be
/// trusted for a refusal: `..` pops a normal component and nothing else, so
/// after a root or a Windows prefix it stays, and `/a/../../b` stays a
/// different path from `/b`. A `//` root and a drive prefix are each read by
/// one platform's parser alone, so each is asserted where that parser runs.
#[test]
fn lexically_normalized_keeps_every_dotdot_it_has_nothing_to_pop() {
    let mut rows: Vec<(&str, &str)> = vec![
        ("a/./b", "a/b"),
        ("a/b/../c", "a/c"),
        ("../x", "../x"),
        ("a/..", "."),
        ("/a/../../b", "/../b"),
    ];
    #[cfg(unix)]
    rows.push(("//a", "/a"));
    #[cfg(windows)]
    rows.extend([(r"C:\a\..\b", "C:/b"), (r"C:\..\b", "C:/../b")]);

    // Every row is judged before anything fails, so a change to the fold names
    // each shape it moved rather than only the first one in the table.
    let moved: Vec<String> = rows
        .iter()
        .filter_map(|(input, want)| {
            let got = crate::to_posix_string(lexically_normalized(Path::new(input)));
            (got != *want).then(|| format!("`{input}` folded to `{got}`, not `{want}`"))
        })
        .collect();
    assert!(
        moved.is_empty(),
        "the lexical fold pops a normal component and nothing else: {}",
        moved.join("; ")
    );
}

// --- names_the_same_path: the two answers, and what each one alone misses ---

/// Every shape [`names_the_same_path`] has to settle, over one temp tree.
///
/// The two halves are asserted where each is the ONLY one that can answer:
/// the walk-back goes through a component that does not exist, so no inode
/// question can be asked about it at all, and the symlink is two genuinely
/// different paths the fold cannot equate. The negatives matter as much: a
/// side that is absent answers `false`: no panic, and a missing file is no
/// match.
#[test]
fn names_the_same_path_answers_both_spellings_and_neither_stranger() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    let file = root.join("cfgd.yaml");
    std::fs::write(&file, "spec: {}\n").unwrap();
    let other = root.join("other.yaml");
    std::fs::write(&other, "spec: {}\n").unwrap();

    // One file, two spellings the fold settles on its own.
    assert!(names_the_same_path(
        &file,
        &root.join(".").join("cfgd.yaml")
    ));
    // A walk-back through a component that is not there: nothing to stat, so
    // the lexical fold is the only half that can answer.
    assert!(!root.join("absent").exists());
    assert!(names_the_same_path(
        &file,
        &root.join("absent").join("..").join("cfgd.yaml")
    ));
    // Relative spellings of one path resolve against the same working
    // directory, so they fold together whatever that directory is.
    assert!(names_the_same_path(
        Path::new("a/b/cfgd.yaml"),
        Path::new("./a/b/../b/cfgd.yaml")
    ));

    // Two files, each spelled once.
    assert!(!names_the_same_path(&file, &other));
    // A side that is not there is not a match, and asking costs no panic.
    assert!(!names_the_same_path(&file, &root.join("gone.yaml")));
    assert!(!names_the_same_path(
        &root.join("gone.yaml"),
        &root.join("also-gone.yaml")
    ));
}

/// The half the fold cannot answer: one file reached through a symlinked
/// directory is two paths that share no components, so only the inode answer
/// equates them. Unix alone, because a Windows host refuses the link itself
/// without Developer Mode.
#[test]
#[cfg(unix)]
fn names_the_same_path_reads_through_a_symlink_the_fold_cannot_fold() {
    let dir = tempfile::TempDir::new().unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let file = real.join("cfgd.yaml");
    std::fs::write(&file, "spec: {}\n").unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let through_link = link.join("cfgd.yaml");
    assert_ne!(
        lexically_normalized(&through_link),
        lexically_normalized(&file),
        "the fold sees two different paths, which is what makes this the inode arm's case"
    );
    assert!(names_the_same_path(&through_link, &file));
}

/// Runs `resolve` with a home set and with none, and asserts the first names
/// `tilde-dir` under that home and the second refuses `~/tilde-dir` with
/// `PathHomeUnresolved`: used as written it would name `./~/tilde-dir`.
fn assert_expands_a_leading_tilde(
    site: &str,
    resolve: impl Fn() -> crate::errors::Result<PathBuf>,
) {
    let dir = tempfile::tempdir().unwrap();
    {
        let _home = with_test_home_guard(dir.path());
        assert_eq!(
            to_posix_string(resolve().unwrap_or_else(|e| panic!("{site}: {e}"))),
            to_posix_string(dir.path().join("tilde-dir")),
            "{site}: a home is set"
        );
    }
    let _home = with_no_test_home_guard();
    match resolve() {
        Err(crate::errors::CfgdError::Config(crate::errors::ConfigError::PathHomeUnresolved {
            path,
            ..
        })) => assert_eq!(to_posix_string(path), TILDE_DIR, "{site}: names the path"),
        other => panic!("{site}: no home is set, expected PathHomeUnresolved, got {other:?}"),
    }
}

const TILDE_DIR: &str = "~/tilde-dir";

#[test]
#[serial_test::serial]
fn resolve_config_dir_expands_a_leading_tilde() {
    assert_expands_a_leading_tilde("resolve_config_dir", || {
        resolve_config_dir(Some(Path::new(TILDE_DIR)), Scope::User)
    });
}

#[test]
#[serial_test::serial]
fn resolve_state_dir_expands_a_leading_tilde() {
    assert_expands_a_leading_tilde("resolve_state_dir", || {
        resolve_state_dir(Some(Path::new(TILDE_DIR)), Scope::User)
    });
}

#[test]
#[serial_test::serial]
fn resolve_cache_dir_expands_a_leading_tilde() {
    assert_expands_a_leading_tilde("resolve_cache_dir", || {
        resolve_cache_dir(Some(Path::new(TILDE_DIR)), Scope::User)
    });
}

#[test]
#[serial_test::serial]
fn resolve_runtime_dir_expands_a_leading_tilde() {
    assert_expands_a_leading_tilde("resolve_runtime_dir", || {
        resolve_runtime_dir(Some(Path::new(TILDE_DIR)), Scope::User).map(Option::unwrap)
    });
}

#[test]
fn the_state_dir_env_expands_a_leading_tilde() {
    let _env = crate::with_test_dir_env(crate::CFGD_STATE_DIR_ENV, Some(TILDE_DIR));
    assert_expands_a_leading_tilde(crate::CFGD_STATE_DIR_ENV, || {
        crate::state::default_state_dir_for(Scope::User)
    });
}

#[test]
fn the_cache_dir_env_expands_a_leading_tilde() {
    let _env = crate::with_test_dir_env(crate::CFGD_CACHE_DIR_ENV, Some(TILDE_DIR));
    assert_expands_a_leading_tilde(crate::CFGD_CACHE_DIR_ENV, || {
        default_cache_dir_for(Scope::User)
    });
}

#[test]
fn the_runtime_dir_env_expands_a_leading_tilde() {
    let _env = crate::with_test_dir_env(crate::CFGD_RUNTIME_DIR_ENV, Some(TILDE_DIR));
    assert_expands_a_leading_tilde(crate::CFGD_RUNTIME_DIR_ENV, || {
        default_runtime_dir_for(Scope::User).map(Option::unwrap)
    });
}

#[test]
fn the_daemon_ipc_path_env_expands_a_leading_tilde() {
    let _env = crate::with_test_dir_env(crate::CFGD_DAEMON_IPC_PATH_ENV, Some(TILDE_DIR));
    assert_expands_a_leading_tilde(crate::CFGD_DAEMON_IPC_PATH_ENV, || {
        crate::daemon::resolve_default_ipc_path(None, Scope::User)
    });
}

/// Every per-user directory derives from the one home [`home_dir_var`]
/// resolves, or from an absolute XDG variable read through [`xdg_home_cfgd`].
///
/// The walk flags every string literal naming a home variable (`"HOME"`,
/// `"USERPROFILE"`, `"XDG_<X>_HOME"`, `"XDG_RUNTIME_DIR"`) in production code
/// outside the resolver: `util/paths.rs` and the state directory's own
/// resolution. A raw read of one skips the empty-value rule, the Windows
/// `USERPROFILE` order or the XDG absolute-path rule, which is how an empty
/// `HOME` once named a path relative to the working directory. A literal that
/// mirrors another program's own lookup (KConfig's, systemd's user bus) or is
/// text written for a shell to read carries `// home-env-ok: <why>` on its line
/// or the line above. Calls that find a home with no variable at all
/// (`std::env::home_dir`, `BaseDirs::new` and its siblings) are clippy's
/// `disallowed-methods` in `clippy.toml`, and the walk holds that lint's one
/// allow on `user_base_dirs`.
#[test]
fn every_per_user_directory_derives_from_the_one_home() {
    use crate::test_helpers::{
        blank_non_code, carries_hatch, line_gates_of, production_slice_of, rust_sources_under,
        walked_file_body, workspace_root,
    };

    const RESOLVER_FILE: &str = "crates/cfgd-core/src/util/paths.rs";
    const STATE_FILE: &str = "crates/cfgd-core/src/state/mod.rs";
    const STATE_RESOLVER: &str = "pub fn default_state_dir_for(";
    let is_home_var = |name: &str| {
        name == "HOME"
            || name == "USERPROFILE"
            || name == "XDG_RUNTIME_DIR"
            || name
                .strip_prefix("XDG_")
                .and_then(|rest| rest.strip_suffix("_HOME"))
                .is_some_and(|mid| !mid.is_empty() && mid.bytes().all(|b| b.is_ascii_uppercase()))
    };
    // Every whole string literal on a production line whose text names a
    // home variable. The code view keeps a literal's quotes at their raw byte
    // offsets and blanks its body, so a quote pair there with only blanks
    // between is one literal, and a quote inside a comment is no quote at all.
    let home_literals = |raw: &str, code: &str| -> Vec<String> {
        assert_eq!(
            raw.len(),
            code.len(),
            "the code view no longer indexes the raw line: {raw:?}"
        );
        let quotes: Vec<usize> = code.match_indices('"').map(|(i, _)| i).collect();
        quotes
            .as_chunks::<2>()
            .0
            .iter()
            .filter(|[open, close]| code[open + 1..*close].trim().is_empty())
            .map(|[open, close]| &raw[open + 1..*close])
            .filter(|name| is_home_var(name))
            .map(str::to_string)
            .collect()
    };

    let workspace = workspace_root();
    let crates_dir = workspace.join("crates");
    let mut roots: Vec<PathBuf> = std::fs::read_dir(&crates_dir)
        .unwrap_or_else(|e| panic!("{}: {e}", crates_dir.display()))
        .map(|entry| entry.unwrap().path().join("src"))
        .filter(|src| src.is_dir())
        .collect();
    roots.sort();
    assert!(
        roots.len() >= 7,
        "the walk must cover every crate, found {roots:?}"
    );

    let mut offenders: Vec<String> = Vec::new();
    let mut resolver_names: BTreeSet<String> = BTreeSet::new();
    let mut state_names: BTreeSet<String> = BTreeSet::new();
    let mut allows: Vec<String> = Vec::new();
    for root in roots {
        for path in rust_sources_under(&root) {
            let relative = crate::to_posix_string(path.strip_prefix(&workspace).unwrap_or(&path));
            // A file of tests alone has no production view.
            if production_slice_of(&path).is_empty() {
                continue;
            }
            // The production views drop the gated lines, which would shift every
            // later line onto another line's gate, so the walk reads the file
            // line for line beside its gates and `n + 1` is its line number.
            // unfloored-slice-ok: gated lines are skipped by their gate below.
            let body = walked_file_body(&path);
            let code = blank_non_code(&body);
            let gates = line_gates_of(&path);
            let raw_rows: Vec<&str> = body.lines().collect();
            let code_rows: Vec<&str> = code.lines().collect();
            assert!(
                raw_rows.len() == code_rows.len() && raw_rows.len() == gates.len(),
                "{relative}: the views no longer index the file's lines \
                 ({} raw, {} code, {} gates)",
                raw_rows.len(),
                code_rows.len(),
                gates.len()
            );
            let state_span = (relative == STATE_FILE).then(|| {
                let opens = code_rows
                    .iter()
                    .position(|l| l.starts_with(STATE_RESOLVER))
                    .unwrap_or_else(|| panic!("{STATE_FILE}: no `{STATE_RESOLVER}`"));
                let closes = opens
                    + code_rows[opens..]
                        .iter()
                        .position(|l| *l == "}")
                        .unwrap_or_else(|| panic!("{STATE_FILE}: `{STATE_RESOLVER}` never closes"));
                opens..=closes
            });
            for (n, (raw, code)) in raw_rows.iter().zip(&code_rows).enumerate() {
                if gates[n].is_some() {
                    continue;
                }
                if code.contains("allow(clippy::disallowed_methods)") {
                    allows.push(format!("{relative}:{}", n + 1));
                }
                for name in home_literals(raw, code) {
                    if relative == RESOLVER_FILE {
                        resolver_names.insert(name);
                        continue;
                    }
                    if state_span.as_ref().is_some_and(|span| span.contains(&n)) {
                        state_names.insert(name);
                        continue;
                    }
                    let hatched = carries_hatch(raw, "home-env-ok:")
                        || n.checked_sub(1)
                            .is_some_and(|p| carries_hatch(raw_rows[p], "home-env-ok:"));
                    if !hatched {
                        offenders.push(format!("{relative}:{}: \"{name}\": {}", n + 1, raw.trim()));
                    }
                }
            }
        }
    }

    for name in ["HOME", "USERPROFILE", "XDG_CONFIG_HOME", "XDG_CACHE_HOME"] {
        assert!(
            resolver_names.contains(name),
            "the walk no longer sees `\"{name}\"` in {RESOLVER_FILE}, so it proves nothing: \
             {resolver_names:?}"
        );
    }
    assert!(
        state_names.contains("XDG_STATE_HOME"),
        "the walk no longer sees `XDG_STATE_HOME` in `{STATE_RESOLVER}`"
    );
    assert!(
        offenders.is_empty(),
        "home variables named outside the resolver: {offenders:#?}"
    );

    assert_eq!(
        allows.len(),
        1,
        "`disallowed_methods` allowed outside `user_base_dirs`: {allows:?}"
    );
    // unfloored-slice-ok: the allow's line number above counts the whole file.
    let resolver = blank_non_code(&walked_file_body(&workspace.join(RESOLVER_FILE)));
    let rows: Vec<&str> = resolver.lines().collect();
    let at = allows[0]
        .strip_prefix(&format!("{RESOLVER_FILE}:"))
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or_else(|| panic!("the one allow sits outside {RESOLVER_FILE}: {allows:?}"));
    assert!(
        rows.get(at)
            .is_some_and(|l| l.starts_with("pub(crate) fn user_base_dirs(")),
        "the one `disallowed_methods` allow is not on `user_base_dirs`: {allows:?}"
    );
}

/// The calls that find a home with no variable at all stay banned by clippy,
/// so `user_base_dirs` stays their one caller.
#[test]
fn clippy_bans_every_home_finder_the_resolver_does_not_gate() {
    let path = crate::test_helpers::workspace_root().join("clippy.toml");
    let clippy =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    for call in [
        "std::env::home_dir",
        "directories::BaseDirs::new",
        "directories::UserDirs::new",
        "directories::ProjectDirs::from",
    ] {
        assert!(
            clippy.contains(&format!("path = \"{call}\"")),
            "clippy.toml no longer bans `{call}`"
        );
    }
}

// --- with_test_dir_env: the per-thread directory-variable overlay ---

#[test]
fn a_dir_env_guard_overrides_the_variable_for_its_thread_until_it_drops() {
    let ambient = std::env::var_os("XDG_DATA_HOME");
    {
        let _g = with_test_dir_env("XDG_DATA_HOME", Some("/overlay/data"));
        assert_eq!(dir_env("XDG_DATA_HOME").as_deref(), Some("/overlay/data"));
        // thread-env-ok: the subject; an uncarried thread reads the process environment
        let other = std::thread::spawn(|| dir_env_os("XDG_DATA_HOME"))
            .join()
            .unwrap();
        assert_eq!(
            other, ambient,
            "another thread reads the process environment"
        );
    }
    assert_eq!(dir_env_os("XDG_DATA_HOME"), ambient);
}

#[test]
fn a_dir_env_guard_with_none_reads_as_unset() {
    let _set = with_test_dir_env("XDG_CONFIG_DIRS", Some("/etc/xdg"));
    let _unset = with_test_dir_env("XDG_CONFIG_DIRS", None);
    assert_eq!(dir_env_os("XDG_CONFIG_DIRS"), None);
}

#[test]
fn nested_dir_env_guards_dropped_out_of_order_leave_the_newest_live_one() {
    let outer = with_test_dir_env("XDG_STATE_HOME", Some("/outer"));
    let inner = with_test_dir_env("XDG_STATE_HOME", Some("/inner"));
    assert_eq!(dir_env("XDG_STATE_HOME").as_deref(), Some("/inner"));
    drop(outer);
    assert_eq!(
        dir_env("XDG_STATE_HOME").as_deref(),
        Some("/inner"),
        "dropping the older guard leaves the newer one in force"
    );
    let ambient = std::env::var_os("XDG_STATE_HOME");
    drop(inner);
    assert_eq!(dir_env_os("XDG_STATE_HOME"), ambient);
}

#[test]
#[should_panic(expected = "is not a directory variable")]
fn a_dir_env_guard_refuses_a_name_outside_the_population() {
    let _g = with_test_dir_env("EDITOR", Some("vi"));
}

#[test]
fn every_directory_variable_name_is_refused_in_any_letter_case() {
    for name in DIR_ENV_VARS {
        assert!(is_dir_env_var(name));
        assert!(is_dir_env_var(&name.to_ascii_lowercase()));
    }
    assert!(!is_dir_env_var("PATH"));
}

#[cfg(windows)]
#[test]
fn the_overlay_answers_a_directory_variable_in_any_letter_case_on_windows() {
    let _g = with_test_dir_env("xdg_state_home", Some("/folded"));
    assert_eq!(dir_env("XDG_STATE_HOME").as_deref(), Some("/folded"));
    assert_eq!(dir_env("Xdg_State_Home").as_deref(), Some("/folded"));
}

#[cfg(not(windows))]
#[test]
fn the_overlay_matches_a_directory_variable_name_byte_for_byte_off_windows() {
    let _g = with_test_dir_env("XDG_STATE_HOME", Some("/exact"));
    assert_eq!(dir_env("XDG_STATE_HOME").as_deref(), Some("/exact"));
    let refused = std::panic::catch_unwind(|| with_test_dir_env("xdg_state_home", Some("/lower")));
    assert!(
        refused.is_err(),
        "a lowercase spelling names a different variable here, which is not a directory variable"
    );
    let unread = std::panic::catch_unwind(|| dir_env_os("xdg_state_home"));
    assert!(
        unread.is_err(),
        "nothing in production reads the lowercase spelling"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn spawn_blocking_with_test_home_carries_the_dir_env_overlay_into_worker() {
    let _g = with_test_dir_env("CACHE_DIRECTORY", Some("/overlay/cache"));
    let seen = spawn_blocking_with_test_home(|| dir_env("CACHE_DIRECTORY"))
        .await
        .unwrap();
    assert_eq!(seen.as_deref(), Some("/overlay/cache"));
}

#[test]
fn spawn_thread_with_test_home_carries_the_home_and_overlay_onto_the_thread() {
    let home = tempfile::tempdir().unwrap();
    let _home = with_test_home_guard(home.path());
    let _g = with_test_dir_env("RUNTIME_DIRECTORY", Some("/overlay/run"));
    let (seen_home, seen_dir) =
        spawn_thread_with_test_home(|| (test_home_override(), dir_env("RUNTIME_DIRECTORY")))
            .join()
            .unwrap();
    assert_eq!(seen_home.as_deref(), Some(home.path()));
    assert_eq!(seen_dir.as_deref(), Some("/overlay/run"));
}

#[test]
fn entered_thread_paths_carry_the_dir_env_overlay_onto_a_scoped_worker() {
    let _g = with_test_dir_env("RUNTIME_DIRECTORY", Some("/overlay/run"));
    let paths = thread_paths();
    let seen = std::thread::scope(|scope| {
        scope
            .spawn(move || {
                let _entered = enter_thread_paths(paths);
                dir_env("RUNTIME_DIRECTORY")
            })
            .join()
            .unwrap()
    });
    assert_eq!(seen.as_deref(), Some("/overlay/run"));
}
