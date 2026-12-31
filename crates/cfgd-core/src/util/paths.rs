thread_local! {
    /// Where the current thread resolves the home directory from.
    ///
    /// Every home resolution on the thread reads it. It holds
    /// [`ThreadHome::Ambient`] (the process environment) unless a guard from
    /// [`with_test_home_guard`] or `with_no_test_home_guard` is live on the
    /// thread; dropping the guard restores the previous value, during a panic
    /// too.
    static TEST_HOME_OVERRIDE: std::cell::RefCell<ThreadHome> =
        const { std::cell::RefCell::new(ThreadHome::Ambient) };
}

/// What the current thread resolves the home directory from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum ThreadHome {
    /// The process environment (`HOME`, or `USERPROFILE` then `HOME` on Windows).
    #[default]
    Ambient,
    /// A test home installed by [`with_test_home_guard`].
    Home(std::path::PathBuf),
    /// No home at all, installed by [`with_no_test_home_guard`]: the thread
    /// resolves as a process with neither variable set would.
    #[cfg(any(test, feature = "test-helpers"))]
    Homeless,
}

/// The thread home a [`with_test_home_guard`] or `with_no_test_home_guard`
/// call replaced, put back when the guard drops.
///
/// The guard is not `Send`: it restores the thread it was created on, so it
/// cannot be held across an `.await` that might resume on another worker.
#[must_use = "dropping the guard immediately restores the previous override"]
pub struct TestHomeGuard {
    prev: ThreadHome,
    _thread_bound: std::marker::PhantomData<*const ()>,
}

impl Drop for TestHomeGuard {
    fn drop(&mut self) {
        let prev = std::mem::take(&mut self.prev);
        TEST_HOME_OVERRIDE.with(|o| *o.borrow_mut() = prev);
    }
}

/// Install `home` as the current thread's home and return a guard that
/// restores the prior one on drop.
pub(crate) fn enter_thread_home(home: ThreadHome) -> TestHomeGuard {
    let prev = TEST_HOME_OVERRIDE.with(|o| o.replace(home));
    TestHomeGuard {
        prev,
        _thread_bound: std::marker::PhantomData,
    }
}

/// The current thread's home source.
pub(crate) fn thread_home() -> ThreadHome {
    TEST_HOME_OVERRIDE.with(|o| o.borrow().clone())
}

/// Everything a thread resolves cfgd's directories from beyond the process
/// environment: its home and, under test, its directory-variable overlay.
/// Captured by [`thread_paths`] and re-installed on another thread by
/// [`enter_thread_paths`], so work handed to a worker resolves the paths its
/// caller would.
#[derive(Clone)]
pub(crate) struct ThreadPaths {
    home: ThreadHome,
    #[cfg(any(test, feature = "test-helpers"))]
    dir_env: DirEnvOverlay,
}

/// The guard [`enter_thread_paths`] returns; dropping it restores the
/// worker's own home and overlay.
pub(crate) struct ThreadPathsGuard {
    _home: TestHomeGuard,
    #[cfg(any(test, feature = "test-helpers"))]
    _dir_env: DirEnvRestore,
}

/// The current thread's [`ThreadPaths`], for carrying onto another thread.
pub(crate) fn thread_paths() -> ThreadPaths {
    ThreadPaths {
        home: thread_home(),
        #[cfg(any(test, feature = "test-helpers"))]
        dir_env: DIR_ENV_OVERLAY.with(|o| o.borrow().clone()),
    }
}

/// Install `paths` on the current thread until the guard drops.
pub(crate) fn enter_thread_paths(paths: ThreadPaths) -> ThreadPathsGuard {
    ThreadPathsGuard {
        _home: enter_thread_home(paths.home),
        #[cfg(any(test, feature = "test-helpers"))]
        _dir_env: DirEnvRestore(DIR_ENV_OVERLAY.with(|o| o.replace(paths.dir_env))),
    }
}

/// The variables that place a directory or file cfgd keeps its own config,
/// state, cache, runtime or data in, plus the XDG, Windows and systemd base
/// directory variables wherever cfgd reads them. Every production read of one
/// goes through [`dir_env_os`] / [`dir_env`], which consult a test's
/// [`with_test_dir_env`] overlay; a test sets or unsets one only through that
/// guard.
#[cfg(any(test, feature = "test-helpers"))]
pub const DIR_ENV_VARS: &[&str] = &[
    "XDG_CONFIG_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_RUNTIME_DIR",
    "XDG_CONFIG_DIRS",
    "APPDATA",
    "LOCALAPPDATA",
    "ProgramData",
    "CONFIGURATION_DIRECTORY",
    "STATE_DIRECTORY",
    "CACHE_DIRECTORY",
    "RUNTIME_DIRECTORY",
    crate::CFGD_CONFIG_ENV,
    crate::CFGD_CONFIG_DIR_ENV,
    crate::CFGD_STATE_DIR_ENV,
    crate::CFGD_CACHE_DIR_ENV,
    crate::CFGD_RUNTIME_DIR_ENV,
    crate::CFGD_DAEMON_IPC_PATH_ENV,
    crate::CFGD_SERVER_DB_PATH_ENV,
    "CACHE_DIR",
    "WEBHOOK_CERT_DIR",
];

/// Whether `name` is one of [`DIR_ENV_VARS`], in any letter case (Windows
/// reads `Appdata` as `APPDATA`). The run-time refusal of a process-wide write
/// asks this on every OS, so no spelling of a listed name slips past it.
#[cfg(any(test, feature = "test-helpers"))]
pub fn is_dir_env_var(name: &str) -> bool {
    DIR_ENV_VARS
        .iter()
        .any(|var| var.eq_ignore_ascii_case(name))
}

/// Whether the environment reads `a` and `b` as one variable: in any letter
/// case on Windows, byte for byte everywhere else.
#[cfg(any(test, feature = "test-helpers"))]
fn same_env_name(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// Whether `name`, spelled as the environment reads it on this OS, is one of
/// [`DIR_ENV_VARS`]: the membership the overlay answers for.
#[cfg(any(test, feature = "test-helpers"))]
fn reads_as_dir_env_var(name: &str) -> bool {
    DIR_ENV_VARS.iter().any(|var| same_env_name(var, name))
}

#[cfg(any(test, feature = "test-helpers"))]
type DirEnvOverlay = Vec<(u64, String, Option<std::ffi::OsString>)>;

#[cfg(any(test, feature = "test-helpers"))]
thread_local! {
    /// The directory variables live [`with_test_dir_env`] guards set (`Some`)
    /// or unset (`None`) on this thread, oldest first, each under its guard's
    /// id. [`dir_env_os`] answers from the newest entry naming a variable
    /// before it reads the process environment.
    static DIR_ENV_OVERLAY: std::cell::RefCell<DirEnvOverlay> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(any(test, feature = "test-helpers"))]
struct DirEnvRestore(DirEnvOverlay);

#[cfg(any(test, feature = "test-helpers"))]
impl Drop for DirEnvRestore {
    fn drop(&mut self) {
        let prev = std::mem::take(&mut self.0);
        DIR_ENV_OVERLAY.with(|o| *o.borrow_mut() = prev);
    }
}

/// The value of the directory variable `name` this thread resolves with: a
/// live [`with_test_dir_env`] guard's value under test, otherwise the process
/// environment's (`std::env::var_os`).
pub fn dir_env_os(name: &str) -> Option<std::ffi::OsString> {
    #[cfg(any(test, feature = "test-helpers"))]
    if let Some(value) = overlaid_dir_env(name) {
        return value;
    }
    std::env::var_os(name)
}

/// What a live [`with_test_dir_env`] guard on this thread says about `name`:
/// `Some(Some(value))` for a set value, `Some(None)` for a cleared one, and
/// `None` when no guard names it.
#[cfg(any(test, feature = "test-helpers"))]
fn overlaid_dir_env(name: &str) -> Option<Option<std::ffi::OsString>> {
    assert!(
        reads_as_dir_env_var(name),
        "{name} is read through dir_env but is not in DIR_ENV_VARS"
    );
    DIR_ENV_OVERLAY.with(|o| {
        o.borrow()
            .iter()
            .rev()
            .find(|(_, var, _)| same_env_name(var, name))
            .map(|(_, _, value)| value.clone())
    })
}

/// The values a test's [`with_test_dir_env`] guards give `vars` on this
/// thread: `Some(value)` to set, `None` to remove, and no entry for a name no
/// guard covers. A release build has no overlay and answers nothing.
pub(crate) fn dir_env_overlay_of(vars: &[&str]) -> Vec<(String, Option<std::ffi::OsString>)> {
    #[cfg(any(test, feature = "test-helpers"))]
    return vars
        .iter()
        .filter_map(|var| overlaid_dir_env(var).map(|value| ((*var).to_string(), value)))
        .collect();
    #[cfg(not(any(test, feature = "test-helpers")))]
    {
        let _ = vars;
        Vec::new()
    }
}

/// [`dir_env_os`] as a `String`, `None` for a value that is not Unicode, the
/// way `std::env::var(name).ok()` reads it.
pub fn dir_env(name: &str) -> Option<String> {
    dir_env_os(name)?.into_string().ok()
}

/// A [`with_test_dir_env`] override, removed when the guard drops.
///
/// The guard is not `Send`: the override belongs to the thread that created
/// it.
#[cfg(any(test, feature = "test-helpers"))]
#[must_use = "dropping the guard immediately removes the override"]
pub struct DirEnvGuard {
    id: u64,
    _thread_bound: std::marker::PhantomData<*const ()>,
}

#[cfg(any(test, feature = "test-helpers"))]
impl Drop for DirEnvGuard {
    fn drop(&mut self) {
        let id = self.id;
        DIR_ENV_OVERLAY.with(|o| o.borrow_mut().retain(|(entry, _, _)| *entry != id));
    }
}

/// Make the current thread read the directory variable `name` as `value`
/// (`None`: unset) until the guard drops, without touching the process
/// environment other threads read. Guards nest and may drop in any order; the
/// newest live one for a variable wins. Carried onto blocking and lane
/// workers like the test home.
///
/// # Panics
///
/// When `name` is not one of [`DIR_ENV_VARS`].
#[cfg(any(test, feature = "test-helpers"))]
pub fn with_test_dir_env(name: &str, value: Option<&str>) -> DirEnvGuard {
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    assert!(
        reads_as_dir_env_var(name),
        "{name} is not a directory variable (DIR_ENV_VARS); set it another way"
    );
    let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    DIR_ENV_OVERLAY.with(|o| {
        o.borrow_mut()
            .push((id, name.to_string(), value.map(std::ffi::OsString::from)))
    });
    DirEnvGuard {
        id,
        _thread_bound: std::marker::PhantomData,
    }
}

/// Install a HOME override for the current thread and return a guard that
/// restores the prior value on drop. Use in test builders that need the
/// override to outlive a single closure call.
pub fn with_test_home_guard(home: &std::path::Path) -> TestHomeGuard {
    enter_thread_home(ThreadHome::Home(home.to_path_buf()))
}

/// Give the current thread no home directory until the guard drops, as if
/// neither `HOME` nor `USERPROFILE` were set, without touching the process
/// environment other threads read.
#[cfg(any(test, feature = "test-helpers"))]
pub fn with_no_test_home_guard() -> TestHomeGuard {
    enter_thread_home(ThreadHome::Homeless)
}

/// Scope a HOME override for the duration of `f`. The prior thread home is
/// restored when `f` returns, whether normally or via panic.
pub fn with_test_home<F, R>(home: &std::path::Path, f: F) -> R
where
    F: FnOnce() -> R,
{
    let _guard = with_test_home_guard(home);
    f()
}

/// `tokio::task::spawn_blocking` that carries the test-home thread-local (and,
/// under test, the [`with_test_dir_env`] overlay) onto the blocking-pool worker.
///
/// The override lives in a thread-local, so a plain `spawn_blocking` closure
/// that resolves `~` / `$HOME` (via `home_dir_var`, `default_state_dir`, …)
/// silently falls back to the ambient `$HOME` — a real-filesystem touch under
/// parallel tests. This wrapper captures the caller's thread home (an override
/// or the homeless state) and directory-variable overlay and re-installs them
/// as the worker's first statement,
/// so blocking dispatch sites cannot forget the guard. In production the
/// thread home is always the ambient one; the wrapper costs one thread-local
/// read and is otherwise transparent.
///
/// The caller's `tracing` dispatcher rides along the same way: the closure is
/// a continuation of the caller's work, so its events belong on the caller's
/// subscriber. With no scoped subscriber the captured dispatcher IS the global
/// default and installing it changes nothing; with one (a caller tracing a
/// bounded operation), the blocking half's events land beside the async
/// half's instead of silently falling through to the global default.
///
/// Under test, a caller holding `PATH`'s exclusive spawn window (a tool shim
/// is installed) lends it to the worker the same way, because the caller is
/// parked awaiting the worker: a worker waiting on the lock its own waiter
/// owns would never run.
pub fn spawn_blocking_with_test_home<F, R>(f: F) -> tokio::task::JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let paths = thread_paths();
    let dispatcher = tracing::dispatcher::get_default(|d| d.clone());
    #[cfg(any(test, feature = "test-helpers"))]
    let window = crate::test_helpers::path_env_exclusive_guard_held();
    tokio::task::spawn_blocking(move || {
        #[cfg(any(test, feature = "test-helpers"))]
        let _window = crate::test_helpers::enter_inherited_window(window);
        let _dispatch = tracing::dispatcher::set_default(&dispatcher);
        let _guard = enter_thread_paths(paths);
        f()
    })
}

/// `std::thread::spawn` that carries the caller's test home and
/// [`with_test_dir_env`] overlay onto the new thread, the plain-thread twin of
/// [`spawn_blocking_with_test_home`].
///
/// Both live in thread-locals, so a worker started with a raw
/// `std::thread::spawn` resolves every directory from the process environment:
/// the developer's real home and runtime directory.
#[cfg(any(test, feature = "test-helpers"))]
pub fn spawn_thread_with_test_home<F, R>(f: F) -> std::thread::JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let paths = thread_paths();
    std::thread::spawn(move || {
        let _guard = enter_thread_paths(paths);
        f()
    })
}

/// `fut` wrapped to poll under the caller's test home and
/// [`with_test_dir_env`] overlay, for a test handing a future to
/// `tokio::spawn`.
///
/// A spawned task is polled on whichever runtime worker picks it up, and that
/// worker's thread-locals resolve every directory from the process
/// environment; the wrapper re-installs the captured pair around each poll.
#[cfg(any(test, feature = "test-helpers"))]
pub fn carry_test_paths<F: std::future::Future>(
    fut: F,
) -> impl std::future::Future<Output = F::Output> {
    let paths = thread_paths();
    let mut fut = Box::pin(fut);
    std::future::poll_fn(move |cx| {
        let _guard = enter_thread_paths(paths.clone());
        fut.as_mut().poll(cx)
    })
}

/// The home a live [`with_test_home_guard`] installed on the current thread,
/// or `None`. `None` in the homeless state too: a homeless thread resolves
/// through the production arms, which find no home.
pub(crate) fn test_home_override() -> Option<std::path::PathBuf> {
    match thread_home() {
        ThreadHome::Home(home) => Some(home),
        ThreadHome::Ambient => None,
        #[cfg(any(test, feature = "test-helpers"))]
        ThreadHome::Homeless => None,
    }
}

/// Deployment scope selecting the family of base directories cfgd writes under.
///
/// [`Scope::User`] resolves the per-user XDG / platform-native locations (the
/// historical default). [`Scope::System`] resolves the machine-wide FHS
/// (`/etc`, `/var/lib`, `/var/cache`, `/run`) locations on Linux, `/Library`
/// locations on macOS, and `%ProgramData%` locations on Windows — cfgd runs as
/// root in this scope. The scope-aware `default_*_for(scope)` resolvers select
/// the family; the zero-argument `default_*` overloads are the `User` default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Per-user directories (XDG / `~/...` / `%APPDATA%`). The default.
    User,
    /// Machine-wide directories (FHS / `/Library` / `%ProgramData%`). cfgd runs
    /// as root.
    System,
}

impl Scope {
    /// Map a system-scope bool to a scope: `true` → [`Scope::System`], `false` →
    /// [`Scope::User`].
    pub fn from_system_flag(system: bool) -> Self {
        if system { Scope::System } else { Scope::User }
    }

    /// Whether this is the machine-wide [`Scope::System`].
    pub fn is_system(&self) -> bool {
        matches!(self, Scope::System)
    }
}

/// First `:`-separated entry of a systemd directory env var (e.g.
/// `STATE_DIRECTORY`) as a `PathBuf`, or `None` when unset or empty.
///
/// systemd sets `CONFIGURATION_DIRECTORY` / `STATE_DIRECTORY` /
/// `CACHE_DIRECTORY` / `RUNTIME_DIRECTORY` for a service process whose unit
/// declares the matching `*Directory=` setting; the value is a colon-separated
/// list and the first entry is the primary directory. These vars are only ever
/// present in a systemd-managed process, so honoring them whenever set (in any
/// scope) routes cfgd to exactly the directory systemd provisioned.
pub(crate) fn systemd_dir(name: &str) -> Option<std::path::PathBuf> {
    let raw = dir_env_os(name)?;
    if raw.is_empty() {
        return None;
    }
    // The value is a `:`-separated list; the primary directory is the first
    // non-empty entry. `OsStr` has no `split`, so route through the lossy form —
    // systemd directory paths are ordinary filesystem paths.
    let value = raw.to_string_lossy();
    value
        .split(':')
        .find(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
}

/// Default config directory.
///
/// Resolution order:
/// 1. `$XDG_CONFIG_HOME/cfgd` when `XDG_CONFIG_HOME` is set to a **non-empty,
///    absolute** path. The XDG Base Directory spec mandates that empty or
///    relative values be treated as unset (joining a relative value would yield
///    a CWD-dependent config path). Honored on every platform, so an explicit
///    `XDG_CONFIG_HOME` relocates the config dir on macOS and Windows too.
/// 2. the platform-native config location:
///    - Linux: `~/.config/cfgd`
///    - macOS: `~/Library/Application Support/cfgd` for a fresh install — the
///      same native root the state ([`crate::state::default_state_dir`]) and
///      runtime ([`default_runtime_dir`]) directories use, so all per-user cfgd
///      data shares one location. An existing `~/.config/cfgd` (from a build
///      that used it) is always preferred and read in place so an upgrade never
///      strands config; the CLI offers a one-time prompt to move it or pin
///      `XDG_CONFIG_HOME` (see `resolve_macos_config_dir` and
///      [`macos_legacy_config_migration`]).
///    - Windows: `%APPDATA%\cfgd`
///
/// The home directory is resolved from `HOME`/`USERPROFILE` only, never the
/// passwd database.
///
/// # Errors
///
/// [`ConfigError::PathHomeUnresolved`](crate::errors::ConfigError::PathHomeUnresolved)
/// when no home resolves the user-scope directory; see
/// [`default_config_dir_spelling`] for the unexpanded form a `--config`
/// default carries.
pub fn default_config_dir() -> crate::errors::Result<std::path::PathBuf> {
    default_config_dir_for(Scope::User)
}

/// Scope-aware config directory.
///
/// Precedence (highest first): systemd's `$CONFIGURATION_DIRECTORY` (set only in
/// a systemd-managed process), then the scope default. [`Scope::User`] is the
/// frozen XDG / platform-native resolution documented on [`default_config_dir`];
/// [`Scope::System`] is the absolute machine-wide config root (Linux `/etc/cfgd`,
/// macOS `/Library/Application Support/cfgd`, Windows `%ProgramData%\cfgd`) and
/// consults neither the test-home override nor XDG. Config has no
/// `CFGD_CONFIG_DIR` short-circuit here — the CLI threads that as an explicit
/// override. Pure path logic — never touches the filesystem.
///
/// # Errors
///
/// [`ConfigError::PathHomeUnresolved`](crate::errors::ConfigError::PathHomeUnresolved)
/// when the scope's directory lies under a home no variable names.
pub fn default_config_dir_for(scope: Scope) -> crate::errors::Result<std::path::PathBuf> {
    // home-refusal-ok: cfgd's own config directory, where a `~` with no home refuses the run before
    // it loads a config
    expand_tilde(&default_config_dir_spelling(scope), CONFIG_DIR_ROLE)
}

/// `scope`'s default config directory when `dir` names it (through
/// [`names_the_same_path`]), `None` otherwise.
///
/// With no home the default directory has no location, so no path names it:
/// a config the caller pointed at explicitly is not the machine's default, and
/// a comparison against the default is no reason to refuse a run that declares
/// no `~` work.
pub fn named_default_config_dir(dir: &std::path::Path, scope: Scope) -> Option<std::path::PathBuf> {
    // home-optional-ok: with no home there is no default directory for a path to name
    let default = default_config_dir_for(scope).ok()?;
    names_the_same_path(dir, &default).then_some(default)
}

/// The scope's config directory as a user would write it: the resolved path,
/// or, with no home to resolve it, the unexpanded `~` spelling. Only a
/// `--config` default carries this form; every reader and writer resolves it
/// through [`expand_tilde`], which refuses the `~`.
pub fn default_config_dir_spelling(scope: Scope) -> std::path::PathBuf {
    if let Some(dir) = systemd_dir("CONFIGURATION_DIRECTORY") {
        return dir;
    }
    if scope.is_system() {
        return system_config_dir();
    }
    // Thread-local test override always wins for the user scope. Lets tests
    // redirect config lookup to a tempdir without mutating global env state.
    if let Some(home) = test_home_override() {
        return home.join(".config").join("cfgd");
    }
    if let Some(dir) = xdg_home_cfgd("XDG_CONFIG_HOME") {
        return dir;
    }
    #[cfg(target_os = "macos")]
    {
        match home_dir_var() {
            Some(home) => resolve_macos_config_dir(std::path::Path::new(&home), |p| p.is_dir()),
            None => std::path::PathBuf::from("~/.config/cfgd"),
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        match home_dir_var() {
            Some(home) => std::path::PathBuf::from(home).join(".config").join("cfgd"),
            None => std::path::PathBuf::from("~/.config/cfgd"),
        }
    }
    #[cfg(windows)]
    {
        user_base_dirs()
            .map(|b| b.config_dir().join("cfgd"))
            .unwrap_or_else(|| {
                std::path::PathBuf::from("~")
                    .join("AppData")
                    .join("Roaming")
                    .join("cfgd")
            })
    }
}

/// The machine-wide config root: Linux `/etc/cfgd`, macOS
/// `/Library/Application Support/cfgd`, Windows `%ProgramData%\cfgd`. Absolute on
/// every platform — never consults a home directory or the test-home override.
pub(crate) fn system_config_dir() -> std::path::PathBuf {
    #[cfg(target_os = "linux")]
    {
        std::path::PathBuf::from("/etc/cfgd")
    }
    #[cfg(target_os = "macos")]
    {
        std::path::PathBuf::from("/Library/Application Support/cfgd")
    }
    #[cfg(windows)]
    {
        program_data_dir().join("cfgd")
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        std::path::PathBuf::from("/etc/cfgd")
    }
}

/// Windows `%ProgramData%` (via `ProgramData` env), with the `C:\ProgramData`
/// fallback the rest of cfgd uses. Only compiled on Windows — the only platform
/// whose system roots nest under `%ProgramData%`.
#[cfg(windows)]
pub(crate) fn program_data_dir() -> std::path::PathBuf {
    dir_env_os("ProgramData")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\ProgramData"))
}

/// `$<var>/cfgd` when the environment variable `var` (an XDG base directory
/// such as `XDG_STATE_HOME`, or Windows `LOCALAPPDATA`) holds a non-empty,
/// absolute path; `None` otherwise, because the XDG Base Directory spec treats
/// an empty or relative value as unset.
///
/// Every per-user directory cfgd resolves from such a variable reads it through
/// here, so a relative value is ignored the same way for config, state, cache,
/// data and runtime.
///
/// ```text
/// XDG_STATE_HOME=/srv/state   xdg_home_cfgd("XDG_STATE_HOME") == Some("/srv/state/cfgd")
/// XDG_STATE_HOME=state        xdg_home_cfgd("XDG_STATE_HOME") == None
/// XDG_STATE_HOME=             xdg_home_cfgd("XDG_STATE_HOME") == None
/// ```
pub fn xdg_home_cfgd(var: &str) -> Option<std::path::PathBuf> {
    let path = std::path::PathBuf::from(dir_env_os(var)?);
    (!path.as_os_str().is_empty() && path.is_absolute()).then(|| path.join("cfgd"))
}

/// `directories::BaseDirs` for this user, or `None` when [`home_dir_var`]
/// resolves no home.
///
/// With `HOME` (Unix) or `USERPROFILE` and `HOME` (Windows) unset, `directories`
/// still finds a home through the passwd database or the Windows known-folder
/// API, which config discovery and `~` expansion cannot see. Gating on
/// [`home_dir_var`] keeps every per-user directory on the same home, so a run
/// that cannot place its config cannot quietly place its state somewhere else.
#[cfg(any(
    windows,
    target_os = "macos",
    target_os = "ios",
    target_arch = "wasm32"
))]
#[allow(clippy::disallowed_methods)]
pub(crate) fn user_base_dirs() -> Option<directories::BaseDirs> {
    home_dir_var()?;
    directories::BaseDirs::new()
}

/// Resolve the macOS config directory.
///
/// The native macOS location for a fresh install is
/// `~/Library/Application Support/cfgd` — the same root as state and runtime, so
/// all per-user cfgd data shares one place. An existing `~/.config/cfgd` is
/// always preferred (read in place) so an upgrade from a build that used
/// `~/.config` never strands a user's config; the CLI separately offers a
/// one-time prompt to move it or pin `XDG_CONFIG_HOME` (see
/// [`macos_legacy_config_migration`]). Discovery itself is read-only — it never
/// moves files.
///
/// `exists` is injected (rather than calling [`std::path::Path::is_dir`]
/// directly) so the resolution order is unit-testable on every platform, not
/// only macOS.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn resolve_macos_config_dir(
    home: &std::path::Path,
    exists: impl Fn(&std::path::Path) -> bool,
) -> std::path::PathBuf {
    let dotconfig = home.join(".config").join("cfgd");
    if exists(&dotconfig) {
        return dotconfig;
    }
    home.join("Library")
        .join("Application Support")
        .join("cfgd")
}

/// When a legacy `~/.config/cfgd` config dir exists on macOS while the native
/// `~/Library/Application Support/cfgd` location does not, return the
/// `(legacy, native)` pair so the CLI can offer a one-time migration. Returns
/// `None` when there is nothing to migrate (no legacy dir, or the native
/// location already exists).
///
/// Compiled on every platform so the CLI migration entry point type-checks in
/// CI; callers gate the *behavior* to macOS (the native `~/Library` layout is
/// meaningless elsewhere).
pub fn macos_legacy_config_migration(
    home: &std::path::Path,
) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let legacy = home.join(".config").join("cfgd");
    let native = home
        .join("Library")
        .join("Application Support")
        .join("cfgd");
    if legacy.is_dir() && !native.exists() {
        Some((legacy, native))
    } else {
        None
    }
}

/// Move a directory tree from `src` to `dst`, creating `dst`'s parent first.
///
/// Refuses when `dst` already exists (so a racing creation during a caller's
/// interactive pause can't be clobbered). Tries an atomic `rename` (the
/// same-filesystem fast path) and falls back to a symlink-preserving recursive
/// copy + remove when the paths live on different filesystems (`rename` then
/// fails with `EXDEV`). On a partial copy the destination is rolled back so a
/// failed move never strands two divergent copies.
pub fn move_dir(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    if dst.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("destination already exists: {}", dst.posix()),
        ));
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // unrecorded-write-ok: a move; the caller knows whose directory it is
    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        // EXDEV (errno 18 on Linux/macOS): cross-filesystem rename is rejected;
        // fall back to copy-then-remove. Other errors (permissions, missing
        // source) surface unchanged.
        Err(e) if e.raw_os_error() == Some(18) => {
            if let Err(copy_err) = copy_tree_preserving_symlinks(src, dst) {
                let _ = std::fs::remove_dir_all(dst);
                return Err(copy_err);
            }
            if let Err(rm_err) = std::fs::remove_dir_all(src) {
                let _ = std::fs::remove_dir_all(dst);
                return Err(rm_err);
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Recreate `link` — a symlink inside a tree being copied — at `at`.
///
/// The ONE recreate both preserving copies take, and the ONE wording of a host
/// that will not make links: the refusal names the link inside the SOURCE tree,
/// the entry an operator can see and act on, rather than the counterpart under a
/// copy cfgd named. Degrading to a skip would drop the link silently, which is
/// exactly the neither-generation loss a preserving copy exists to prevent;
/// [`crate::create_symlink`] words the privilege fix already.
fn recreate_link(link: &std::path::Path, at: &std::path::Path) -> std::io::Result<()> {
    let dest = std::fs::read_link(link)?;
    super::fs_perms::create_symlink(&dest, at)
        .map_err(|e| std::io::Error::new(e.kind(), format!("{}: {e}", link.posix())))
}

/// Recursively copy a directory tree, recreating symlinks as symlinks (unlike
/// [`copy_dir_recursive`], which skips them). Used only by [`move_dir`]'s
/// cross-filesystem fallback, where the whole tree is owned by the mover and
/// dropping symlinked entries would silently lose data.
fn copy_tree_preserving_symlinks(
    src: &std::path::Path,
    dst: &std::path::Path,
) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let to = dst.join(entry.file_name());
        if file_type.is_symlink() {
            recreate_link(&entry.path(), &to)?;
        } else if file_type.is_dir() {
            copy_tree_preserving_symlinks(&entry.path(), &to)?;
        } else {
            // unrecorded-write-ok: a copy of a tree for a caller that knows whose it is
            std::fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

/// Move a single file from `src` to `dst`, creating `dst`'s parent first.
///
/// The single-file sibling of [`move_dir`]. Refuses when `dst` already exists
/// (so a prior migration is never clobbered). Tries an atomic `rename` (the
/// same-filesystem fast path) and falls back to copy + remove when the paths
/// live on different filesystems (`rename` then fails with `EXDEV`). On a failed
/// copy or a failed source-removal the destination is rolled back so a degraded
/// move never strands two divergent copies.
pub fn move_file(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    if dst.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("destination already exists: {}", dst.posix()),
        ));
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // unrecorded-write-ok: a move; the caller knows whose file it is
    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        // EXDEV (errno 18 on Linux/macOS): cross-filesystem rename is rejected;
        // fall back to copy-then-remove. Other errors surface unchanged.
        Err(e) if e.raw_os_error() == Some(18) => {
            // unrecorded-write-ok: the same move, across filesystems
            if let Err(copy_err) = std::fs::copy(src, dst) {
                let _ = std::fs::remove_file(dst);
                return Err(copy_err);
            }
            if let Err(rm_err) = std::fs::remove_file(src) {
                let _ = std::fs::remove_file(dst);
                return Err(rm_err);
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// The pre-split default data directory (`<data_local>/cfgd`) — the single
/// location that held both the state DB and the `sources/` cache before they
/// moved to independent state and cache roots.
///
/// Defined here so the startup migration and its tests share one definition.
/// This is the legacy *default* only: it never honors the `CFGD_STATE_DIR` or
/// `CFGD_CACHE_DIR` overrides. Pure path logic; touches no filesystem.
///
/// Resolved from environment variables:
/// - macOS: `~/Library/Application Support/cfgd`
/// - Windows: `%LOCALAPPDATA%\cfgd` when that is an absolute path, else
///   `%USERPROFILE%\AppData\Local\cfgd`
/// - elsewhere: `$XDG_DATA_HOME/cfgd` when that is an absolute path, else
///   `~/.local/share/cfgd`
///
/// The home is `HOME`, or `USERPROFILE` first on Windows: the same one every
/// other user-scope directory derives from.
///
/// Honors the [`TestHomeGuard`] thread-local override (test builds resolve a
/// Linux-shaped `~/.local/share/cfgd` under the override home) so tests never
/// read the real data dir. Returns `None` when no home directory is resolvable.
pub fn legacy_data_dir() -> Option<std::path::PathBuf> {
    if let Some(home) = test_home_override() {
        return Some(home.join(".local").join("share").join("cfgd"));
    }
    legacy_data_dir_under(home_dir_var())
}

/// [`legacy_data_dir`] past the test override, resolved against `home`.
fn legacy_data_dir_under(home: Option<String>) -> Option<std::path::PathBuf> {
    // `%LOCALAPPDATA%` is the environment's copy of the known folder earlier
    // Windows builds wrote to, so a relocated folder is still found.
    #[cfg(windows)]
    const DATA_VAR: &str = "LOCALAPPDATA";
    #[cfg(not(any(target_os = "macos", windows)))]
    const DATA_VAR: &str = "XDG_DATA_HOME";
    #[cfg(not(target_os = "macos"))]
    if let Some(data) = xdg_home_cfgd(DATA_VAR) {
        return Some(data);
    }
    let home = std::path::PathBuf::from(home?);
    #[cfg(target_os = "macos")]
    let data = home.join("Library").join("Application Support");
    #[cfg(windows)]
    let data = home.join("AppData").join("Local");
    #[cfg(not(any(target_os = "macos", windows)))]
    let data = home.join(".local").join("share");
    Some(data.join("cfgd"))
}

/// Per-user runtime directory for short-lived sockets and pid files.
///
/// Resolution order:
/// - Linux: `$XDG_RUNTIME_DIR/cfgd` when that is an absolute path, else
///   `$HOME/.cache/cfgd/runtime`.
///   The base `$XDG_RUNTIME_DIR` is owner-private by spec; the cache fallback
///   nests under a `runtime/` subdir of the cache root so the socket/lock never
///   land directly in the cache root (where module/source caches live).
/// - macOS: `$HOME/Library/Application Support/cfgd/runtime`. There is no
///   per-user `tmpfs` on macOS, and `$TMPDIR` is per-user but still
///   world-traversable when the umask leaks; Application Support is the
///   conventional per-user location for app state. The `runtime/` subdir
///   de-collides the socket/lock from the config root, which on macOS shares
///   the same Application Support parent.
/// - Windows: `%LOCALAPPDATA%\cfgd` via `directories::BaseDirs`. (Daemons on
///   Windows use named pipes, which are kernel objects — this path is
///   provided for parity and is unused by the daemon socket flow.)
///
/// `CFGD_RUNTIME_DIR` short-circuits all resolution when set, so the env form
/// works at every call site (including non-CLI ones and the daemon).
///
/// Honors the [`TestHomeGuard`] thread-local override on every platform so
/// tests can redirect the runtime dir without mutating process-global env
/// state. Returns `Ok(None)` only when no home directory can be resolved at
/// all, and an error when `CFGD_RUNTIME_DIR` leads with a `~` that no home
/// directory resolves ([`expand_tilde`]).
pub fn default_runtime_dir() -> crate::errors::Result<Option<std::path::PathBuf>> {
    default_runtime_dir_for(Scope::User)
}

/// Scope-aware runtime directory.
///
/// Precedence (highest first): `CFGD_RUNTIME_DIR` (a leading `~` expanded), systemd's
/// `$RUNTIME_DIRECTORY`, then the scope default. [`Scope::User`] is the frozen
/// resolution documented on [`default_runtime_dir`]. [`Scope::System`] is the
/// absolute machine-wide runtime root (Linux `/run/cfgd`, macOS
/// `/Library/Application Support/cfgd/runtime`, Windows `%ProgramData%\cfgd\runtime`)
/// and is therefore always `Some` — it needs no home directory. Pure path logic.
pub fn default_runtime_dir_for(scope: Scope) -> crate::errors::Result<Option<std::path::PathBuf>> {
    if let Some(dir) = dir_env(crate::CFGD_RUNTIME_DIR_ENV) {
        // home-refusal-ok: cfgd's own runtime directory, which the daemon, its clients and `cfgd
        // paths` resolve; no apply or plan reads it
        return expand_tilde(std::path::Path::new(&dir), "runtime directory").map(Some);
    }
    Ok(default_runtime_dir_unexpanded(scope))
}

/// [`default_runtime_dir_for`] past the `CFGD_RUNTIME_DIR` short-circuit.
fn default_runtime_dir_unexpanded(scope: Scope) -> Option<std::path::PathBuf> {
    if let Some(dir) = systemd_dir("RUNTIME_DIRECTORY") {
        return Some(dir);
    }
    if scope.is_system() {
        return Some(system_runtime_dir());
    }
    #[cfg(target_os = "linux")]
    {
        // XDG_RUNTIME_DIR is a per-user tmpfs (typically 0700) on systemd
        // systems — prefer it. Test override of HOME does not shadow it
        // because tests that need a deterministic socket path point
        // XDG_RUNTIME_DIR at a tempdir directly.
        if let Some(dir) = xdg_home_cfgd("XDG_RUNTIME_DIR") {
            return Some(dir);
        }
        let home = home_dir_var()?;
        Some(
            std::path::PathBuf::from(home)
                .join(".cache")
                .join("cfgd")
                .join("runtime"),
        )
    }
    #[cfg(target_os = "macos")]
    {
        let home = home_dir_var()?;
        Some(
            std::path::PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("cfgd")
                .join("runtime"),
        )
    }
    #[cfg(windows)]
    {
        if let Some(home) = test_home_override() {
            return Some(home.join("AppData").join("Local").join("cfgd"));
        }
        user_base_dirs().map(|b| b.data_local_dir().join("cfgd"))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let home = home_dir_var()?;
        Some(
            std::path::PathBuf::from(home)
                .join(".cache")
                .join("cfgd")
                .join("runtime"),
        )
    }
}

/// The single per-user cache root for cfgd. Both the source cache
/// ([`ResolvedDirs::sources_dir`]) and the module cache
/// ([`ResolvedDirs::module_cache_dir`]) nest under this one root.
///
/// Resolution: the platform-native cache location with a `cfgd` segment:
/// - Linux: `$XDG_CACHE_HOME/cfgd` (default `~/.cache/cfgd`)
/// - macOS: `~/Library/Caches/cfgd`
/// - Windows: `%LOCALAPPDATA%\cfgd`
///
/// `CFGD_CACHE_DIR` short-circuits all resolution when set, so the env form
/// works at every call site (including non-CLI ones and the daemon).
///
/// With no home directory (`HOME` unset, or both `USERPROFILE` and `HOME` on
/// Windows), an absolute `$XDG_CACHE_HOME` places the root at
/// `$XDG_CACHE_HOME/cfgd` on every platform, the same fallback the state
/// directory takes; with neither, resolution errors.
///
/// Honors the [`TestHomeGuard`] thread-local override (test builds resolve a
/// Linux-shaped `~/.cache/cfgd` under the override home) so tests never write
/// to the real cache.
pub fn default_cache_dir() -> crate::errors::Result<std::path::PathBuf> {
    default_cache_dir_for(Scope::User)
}

/// Scope-aware cache directory.
///
/// Precedence (highest first): `CFGD_CACHE_DIR` (a leading `~` expanded), systemd's
/// `$CACHE_DIRECTORY`, then the scope default. [`Scope::User`] is the frozen
/// resolution documented on [`default_cache_dir`]. [`Scope::System`] is the
/// absolute machine-wide cache root (Linux `/var/cache/cfgd`, macOS
/// `/Library/Caches/cfgd`, Windows `%ProgramData%\cfgd\cache`) and consults no
/// home directory. Pure path logic — never touches the filesystem.
pub fn default_cache_dir_for(scope: Scope) -> crate::errors::Result<std::path::PathBuf> {
    if let Some(dir) = dir_env(crate::CFGD_CACHE_DIR_ENV) {
        // home-refusal-ok: cfgd's own cache directory, where a `~` with no home refuses the run
        // before it opens a store or plans
        return expand_tilde(std::path::Path::new(&dir), "cache directory");
    }
    if let Some(dir) = systemd_dir("CACHE_DIRECTORY") {
        return Ok(dir);
    }
    if scope.is_system() {
        return Ok(system_cache_dir());
    }
    if let Some(home) = test_home_override() {
        return Ok(home.join(".cache").join("cfgd"));
    }
    #[cfg(not(any(
        windows,
        target_os = "macos",
        target_os = "ios",
        target_arch = "wasm32"
    )))]
    {
        user_cache_dir_under(xdg_home_cfgd("XDG_CACHE_HOME"), home_dir_var())
    }
    #[cfg(any(
        windows,
        target_os = "macos",
        target_os = "ios",
        target_arch = "wasm32"
    ))]
    match user_base_dirs() {
        Some(base) => Ok(base.cache_dir().join("cfgd")),
        // With no home, an absolute `XDG_CACHE_HOME` is the one placement
        // the environment still gives, on every platform.
        None => xdg_home_cfgd("XDG_CACHE_HOME")
            .ok_or(crate::errors::ConfigError::HomeDirectoryUnresolved { role: "cache" }.into()),
    }
}

/// The per-user cache root past every override: `xdg` (what [`xdg_home_cfgd`]
/// read from `XDG_CACHE_HOME`), else `<home>/.cache/cfgd`.
///
/// `directories` reads `XDG_CACHE_HOME` straight off the process environment
/// on these platforms, so the resolution is spelled out here over
/// [`dir_env_os`].
#[cfg(not(any(
    windows,
    target_os = "macos",
    target_os = "ios",
    target_arch = "wasm32"
)))]
pub(crate) fn user_cache_dir_under(
    xdg: Option<std::path::PathBuf>,
    home: Option<String>,
) -> crate::errors::Result<std::path::PathBuf> {
    xdg.or_else(|| home.map(|home| std::path::PathBuf::from(home).join(".cache").join("cfgd")))
        .ok_or(crate::errors::ConfigError::HomeDirectoryUnresolved { role: "cache" }.into())
}

/// The machine-wide runtime root: Linux `/run/cfgd`, macOS
/// `/Library/Application Support/cfgd/runtime`, Windows `%ProgramData%\cfgd\runtime`.
/// Absolute on every platform — never consults a home directory.
fn system_runtime_dir() -> std::path::PathBuf {
    #[cfg(target_os = "linux")]
    {
        std::path::PathBuf::from("/run/cfgd")
    }
    #[cfg(target_os = "macos")]
    {
        std::path::PathBuf::from("/Library/Application Support/cfgd/runtime")
    }
    #[cfg(windows)]
    {
        program_data_dir().join("cfgd").join("runtime")
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        std::path::PathBuf::from("/run/cfgd")
    }
}

/// The machine-wide cache root: Linux `/var/cache/cfgd`, macOS
/// `/Library/Caches/cfgd`, Windows `%ProgramData%\cfgd\cache`. Absolute on every
/// platform — never consults a home directory.
fn system_cache_dir() -> std::path::PathBuf {
    #[cfg(target_os = "linux")]
    {
        std::path::PathBuf::from("/var/cache/cfgd")
    }
    #[cfg(target_os = "macos")]
    {
        std::path::PathBuf::from("/Library/Caches/cfgd")
    }
    #[cfg(windows)]
    {
        program_data_dir().join("cfgd").join("cache")
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        std::path::PathBuf::from("/var/cache/cfgd")
    }
}

/// Resolve the config directory, applying an explicit override when present.
///
/// `over` is the highest-precedence source (a `--config-dir` flag or its env
/// var, resolved by the CLI layer). When `None`, falls through to
/// [`default_config_dir_for`] for the given [`Scope`] (systemd + scope default).
/// Pure path logic — never touches the filesystem or prints.
///
/// A leading `~` in `over` expands to the home directory, and with no home
/// directory to resolve it the override is refused
/// ([`ConfigError::PathHomeUnresolved`](crate::errors::ConfigError::PathHomeUnresolved)).
pub fn resolve_config_dir(
    over: Option<&std::path::Path>,
    scope: Scope,
) -> crate::errors::Result<std::path::PathBuf> {
    match over {
        // home-refusal-ok: as in `default_config_dir_for`
        Some(p) => expand_tilde(p, CONFIG_DIR_ROLE),
        None => default_config_dir_for(scope),
    }
}

/// Resolve the state directory, applying an explicit override when present.
///
/// When `None`, falls through to [`crate::state::default_state_dir_for`] for the
/// given [`Scope`] (which honors the `CFGD_STATE_DIR` short-circuit, systemd's
/// `$STATE_DIRECTORY`, and the scope default). Surfaces the same
/// [`crate::errors::ConfigError`] when no home can be resolved.
///
/// A leading `~` in `over` expands to the home directory, and with no home
/// directory to resolve it the override is refused ([`expand_tilde`]).
pub fn resolve_state_dir(
    over: Option<&std::path::Path>,
    scope: Scope,
) -> crate::errors::Result<std::path::PathBuf> {
    match over {
        // home-refusal-ok: cfgd's own state directory, where a `~` with no home refuses the run
        // before it opens a store or plans
        Some(p) => expand_tilde(p, "state directory"),
        None => crate::state::default_state_dir_for(scope),
    }
}

/// Resolve the cache directory, applying an explicit override when present.
///
/// When `None`, falls through to [`default_cache_dir_for`] for the given
/// [`Scope`] (the single cache root shared by the source and module caches).
///
/// A leading `~` in `over` expands to the home directory, and with no home
/// directory to resolve it the override is refused ([`expand_tilde`]).
pub fn resolve_cache_dir(
    over: Option<&std::path::Path>,
    scope: Scope,
) -> crate::errors::Result<std::path::PathBuf> {
    match over {
        // home-refusal-ok: cfgd's own cache directory, where a `~` with no home refuses the run
        // before it opens a store or plans
        Some(p) => expand_tilde(p, "cache directory"),
        None => default_cache_dir_for(scope),
    }
}

/// The module cache root under a resolved cache dir: `<cache>/modules`.
///
/// The ONE composition of [`resolve_cache_dir`] plus `MODULE_CACHE_SEGMENT`;
/// every caller resolving a module cache root from an override and a scope
/// reaches this instead of re-joining the segment by hand, or a re-rooted
/// cache dir (`--cache-dir`) and the module cache it should carry drift apart.
pub fn module_cache_root(
    cache_over: Option<&std::path::Path>,
    scope: Scope,
) -> crate::errors::Result<std::path::PathBuf> {
    Ok(resolve_cache_dir(cache_over, scope)?.join(MODULE_CACHE_SEGMENT))
}

/// Resolve the runtime directory, applying an explicit override when present.
///
/// When `None`, falls through to [`default_runtime_dir_for`] for the given
/// [`Scope`]. `Ok(None)` only in [`Scope::User`] when no home can be resolved
/// (e.g. `HOME` unset on Unix); [`Scope::System`] is always `Some`.
///
/// A leading `~` in `over` expands to the home directory, and with no home
/// directory to resolve it the override is refused ([`expand_tilde`]).
pub fn resolve_runtime_dir(
    over: Option<&std::path::Path>,
    scope: Scope,
) -> crate::errors::Result<Option<std::path::PathBuf>> {
    match over {
        // home-refusal-ok: cfgd's own runtime directory, which the daemon, its clients and `cfgd
        // paths` resolve; no apply or plan reads it
        Some(p) => expand_tilde(p, "runtime directory").map(Some),
        None => default_runtime_dir_for(scope),
    }
}

/// The four resolved base directories cfgd writes under, each XDG-correct with
/// a uniform `flag > env > XDG > platform-native` override precedence.
///
/// The cache root is unified: both the source cache and module cache nest under
/// [`ResolvedDirs::cache`] (via [`ResolvedDirs::sources_dir`] /
/// [`ResolvedDirs::module_cache_dir`]) rather than each resolving an
/// independent root. `runtime` is `Option` because a home directory is required
/// to resolve it and the daemon socket/lock path may be unavailable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDirs {
    /// Config root (YAML config, profiles). XDG_CONFIG_HOME / `~/.config/cfgd`.
    pub config: std::path::PathBuf,
    /// State root (SQLite state DB, backups). XDG_STATE_HOME / `~/.local/state/cfgd`.
    pub state: std::path::PathBuf,
    /// Unified cache root (sources + modules). XDG_CACHE_HOME / `~/.cache/cfgd`.
    pub cache: std::path::PathBuf,
    /// Runtime root (socket, pid/lock files). `None` when no home is resolvable.
    pub runtime: Option<std::path::PathBuf>,
}

impl ResolvedDirs {
    /// Resolve all four roots, threading each override through its per-role
    /// resolver. `scope` selects the user vs. machine-wide default family for any
    /// root whose override is `None`. Pure path logic — creates no directories.
    pub fn resolve(
        config_over: Option<&std::path::Path>,
        state_over: Option<&std::path::Path>,
        cache_over: Option<&std::path::Path>,
        runtime_over: Option<&std::path::Path>,
        scope: Scope,
    ) -> crate::errors::Result<Self> {
        Ok(Self {
            config: resolve_config_dir(config_over, scope)?,
            state: resolve_state_dir(state_over, scope)?,
            cache: resolve_cache_dir(cache_over, scope)?,
            runtime: resolve_runtime_dir(runtime_over, scope)?,
        })
    }

    /// The source cache directory: `<cache>/sources`.
    pub fn sources_dir(&self) -> std::path::PathBuf {
        self.cache.join("sources")
    }

    /// The module cache directory: `<cache>/modules`.
    pub fn module_cache_dir(&self) -> std::path::PathBuf {
        self.cache.join(MODULE_CACHE_SEGMENT)
    }
}

/// The segment the module cache hangs off any cache root by.
///
/// Named once because two resolvers reach the same directory —
/// [`ResolvedDirs::module_cache_dir`] from an already-resolved root and
/// [`crate::modules::default_module_cache_dir`] from the per-user one — and a
/// caller of either must land where the other writes.
pub(crate) const MODULE_CACHE_SEGMENT: &str = "modules";

/// Fold every absolute path under the home directory in `text` to its `~/`
/// spelling — the DISPLAY inverse of [`expand_tilde`], for a subject a person
/// reads (`write ~/.cfgd.env`, `deploy ~/.config/nvim/init.lua`).
///
/// Display-only, exactly as `short_commit` is: a resource id, a stored
/// description and every `-o json` field keep the absolute path, so nothing
/// structured moves. One report used to spell one file two ways — the row
/// absolute, the `source ~/.cfgd.env` hint beside it folded — and the absolute
/// form is what pushed a two-target deploy row past the room its own elision
/// respects. Folded on the POSIX spelling, so a Windows home folds too.
///
/// A home reached through a link, or by a Windows short name, has a second
/// spelling that every resolved path carries, and that one folds as well.
///
/// `text` must spell its paths with `/` as well: a native Windows render
/// (`Path::display`, `to_string_lossy`) never contains the folded home, so it
/// passes through unfolded. Render a path with `to_posix_string` or
/// `display_posix` before handing it here.
pub fn fold_home_in_text(text: &str) -> String {
    let Some(home) = home_dir_var() else {
        return text.to_string();
    };
    if !text.contains('/') {
        return text.to_string();
    }
    let resolved = resolve_existing_ancestor(std::path::Path::new(&home));
    fold_home_spellings(text, [to_posix_string(&home), to_posix_string(resolved)])
}

/// Fold each of `homes`, the spellings of one home directory, to `~`.
///
/// The longer goes first: on macOS `/var/…` is the end of `/private/var/…`.
fn fold_home_spellings(text: &str, mut homes: [String; 2]) -> String {
    homes.sort_unstable_by_key(|home| std::cmp::Reverse(home.len()));
    let mut folded = text.to_string();
    for home in &homes {
        let home = home.trim_end_matches('/');
        if home.is_empty() {
            continue;
        }
        let mut out = String::with_capacity(folded.len());
        let mut copied = 0;
        for (at, found) in folded.match_indices(&format!("{home}/")) {
            // `/mnt/root/x` is not under `/root`.
            let mid_path = folded[..at]
                .ends_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '~'));
            if !mid_path {
                out.push_str(&folded[copied..at]);
                out.push_str("~/");
                copied = at + found.len();
            }
        }
        out.push_str(&folded[copied..]);
        folded = out;
    }
    folded
}

/// The `role` the config directory names in [`expand_tilde`]'s refusal.
const CONFIG_DIR_ROLE: &str = "config directory";

/// The `role` a declared file target names in [`expand_tilde`]'s refusal.
pub const FILE_TARGET_ROLE: &str = "file target";

/// The `role` a declared secret target names in [`expand_tilde`]'s refusal.
pub const SECRET_TARGET_ROLE: &str = "secret target";

/// The refusal a path resolution such as [`expand_tilde`] returned, or `None`
/// when it resolved or failed for another reason: the shape a "would this
/// refuse for want of a home" question asks of the resolution it shares with
/// the code that later uses the path.
pub fn home_refusal_of<T>(
    resolved: crate::errors::Result<T>,
) -> Option<crate::errors::ConfigError> {
    match resolved {
        Err(crate::errors::CfgdError::Config(e)) if e.is_unresolved_home() => Some(e),
        _ => None,
    }
}

/// The `role` a lifecycle script's `workdir:` names in [`expand_tilde`]'s refusal.
pub const SCRIPT_WORKDIR_ROLE: &str = "script workdir";

/// The `role` a script's `creates:` guard names in [`expand_tilde`]'s refusal.
pub const CREATES_GUARD_ROLE: &str = "creates guard";

/// Expand a leading `~` (`~`, `~/...`, `~\...`) to the user's home directory;
/// any other path comes back as written.
///
/// `role` names what the path is for (`state directory`, `file target`), and
/// the refusal names it.
///
/// # Errors
///
/// [`ConfigError::PathHomeUnresolved`](crate::errors::ConfigError::PathHomeUnresolved)
/// when the path leads with `~` and no home directory resolves it. Kept as
/// written it would name a directory called `~` under the working directory,
/// so there is no lossy form of this function.
pub fn expand_tilde(
    path: &std::path::Path,
    role: &'static str,
) -> crate::errors::Result<std::path::PathBuf> {
    let bytes = path.as_os_str().as_encoded_bytes();
    if !matches!(bytes, [b'~'] | [b'~', b'/' | b'\\', ..]) {
        return Ok(path.to_path_buf());
    }
    let path_str = path.display().to_string();
    match home_dir_var() {
        Some(home) => {
            let expanded = std::path::PathBuf::from(path_str.replacen('~', &home, 1));
            if !cfg!(windows) {
                return Ok(expanded);
            }
            // The home is native and the rest is as the user typed it, so the
            // whole path is put together again with one separator.
            let mut native: std::path::PathBuf = expanded.components().collect();
            if path_str.ends_with(['/', '\\']) {
                native.push("");
            }
            Ok(native)
        }
        None => Err(crate::errors::ConfigError::PathHomeUnresolved {
            role,
            path: path.to_path_buf(),
        }
        .into()),
    }
}

/// Expand `~`/`~/` segments in a colon-separated environment value to the user's
/// home directory.
///
/// Declared `spec.env` values are written into managed shell files inside double
/// quotes (and injected directly into child process environments), where the
/// shell performs no tilde expansion — a literal `~/.local/bin` would stay broken.
/// This expands a leading `~`, and any `~` following a `:` (PATH-style, matching
/// the unquoted shell-assignment semantics a user expects), while leaving every
/// other segment byte-for-byte unchanged. `$VAR` references are NOT touched: in a
/// double-quoted bash/zsh value the shell still expands those at source time, and
/// pre-expanding `…:$PATH` would freeze a stale PATH into the file.
///
/// # Errors
///
/// [`ConfigError::PathHomeUnresolved`](crate::errors::ConfigError::PathHomeUnresolved)
/// for a `~` segment no home directory resolves.
pub fn expand_env_value_tilde(value: &str) -> crate::errors::Result<String> {
    value
        .split(':')
        .map(|seg| {
            // Only a tilde segment is rewritten; the expanded home is folded to
            // forward slashes so managed shell files never carry a host-native
            // `\` on Windows. Every other segment stays byte-for-byte (a literal
            // value like `C:\tools` is the user's, not ours to normalize).
            if seg == "~" || seg.starts_with("~/") || seg.starts_with("~\\") {
                expand_tilde(std::path::Path::new(seg), "env value").map(to_posix_string)
            } else {
                Ok(seg.to_string())
            }
        })
        .collect::<crate::errors::Result<Vec<_>>>()
        .map(|segs| segs.join(":"))
}

/// The character separating entries inside a `PATH` value on this host.
///
/// `std` exposes no constant for it (`env::split_paths` hides the split), and a
/// generated env file's `PATH` line is folded in one place and rendered in
/// another — two spellings of this character would concatenate two lists into
/// one unusable entry.
pub const PATH_LIST_SEPARATOR: char = if cfg!(windows) { ';' } else { ':' };

/// Whether a declared `PATH` segment references the `PATH` the shell already
/// has, in any dialect's spelling. A declaration is authored once and rendered
/// into every dialect, so `$PATH` in a value that ends up in a PowerShell file
/// has to become `$env:PATH` there rather than a literal nobody set.
pub fn is_inherited_path_ref(segment: &str) -> bool {
    matches!(
        segment.trim().to_ascii_uppercase().as_str(),
        "$PATH" | "${PATH}" | "$ENV:PATH" | "%PATH%"
    )
}

/// Fold one PATH entry to the single form two spellings of the same directory
/// compare equal in: `$HOME` / `${HOME}` / `~` resolved to `home`, separators
/// folded to `/`, and any trailing `/` dropped. With no home (`None`) the three
/// spellings fold onto the one token `~`, which still makes them compare equal.
///
/// Comparison only — never render the result. A generated env file is written
/// by two producers (cfgd's own bootstrapped-manager line and whatever the
/// merged `PATH` env var declares), and without one key they publish the same
/// directory twice under two spellings.
pub fn normalize_path_entry(entry: &str, home: Option<&std::path::Path>) -> String {
    let home = home.map_or_else(|| "~".to_string(), to_posix_string);
    let home = home.trim_end_matches('/');
    let entry = posixify_text(entry.trim());
    // A prefix match must end at a segment boundary, or `$HOMEBREW_PREFIX`
    // resolves as `$HOME` followed by a `BREW_PREFIX` remainder.
    let expanded = ["${HOME}", "$HOME", "~"]
        .iter()
        .find_map(|token| {
            let rest = entry.strip_prefix(token)?;
            (rest.is_empty() || rest.starts_with('/')).then(|| format!("{home}{rest}"))
        })
        .unwrap_or_else(|| entry.into_owned());
    fold_path_case(expanded.trim_end_matches('/').to_string())
}

/// Whether this system's filesystems open one file for two spellings of its path
/// that differ only in case, as they do by default on macOS and Windows.
pub const PATHS_IGNORE_CASE: bool = cfg!(any(windows, target_os = "macos"));

/// Fold a normalized `PATH` entry to the case two spellings of the same
/// directory compare equal in: identity on every host but Windows, where
/// `fold_path_case_windows` runs.
// A plain code span, not a link — the function is compiled out under a
// normal, non-Windows doc build.
fn fold_path_case(s: String) -> String {
    #[cfg(windows)]
    {
        fold_path_case_windows(s)
    }
    #[cfg(not(windows))]
    {
        s
    }
}

/// The WINDOWS arm of [`fold_path_case`], split out and compiled under test on
/// every host (not just Windows) so a test can assert `C:\Tools` and
/// `c:\tools` fold to the same string — Windows paths are case-insensitive,
/// so two spellings of one directory that reach `normalize_path_entry`
/// differing only in case must compare equal or a `PATH` fold reads the same
/// directory as two.
#[cfg(any(windows, test))]
fn fold_path_case_windows(s: String) -> String {
    s.to_ascii_lowercase()
}

/// The environment variables `home_dir_var` reads the home directory from,
/// as an unset-home message names them.
#[cfg(not(windows))]
pub const HOME_ENV_VARS: &str = "HOME";
/// The environment variables `home_dir_var` reads the home directory from,
/// as an unset-home message names them.
#[cfg(windows)]
pub const HOME_ENV_VARS: &str = "USERPROFILE and HOME";

/// The variable an unset-home message tells the reader to set: the one
/// `home_dir_var` reads first.
#[cfg(not(windows))]
pub const HOME_ENV_VAR: &str = "HOME";
/// The variable an unset-home message tells the reader to set: the one
/// `home_dir_var` reads first.
#[cfg(windows)]
pub const HOME_ENV_VAR: &str = "USERPROFILE";

/// Resolve the user's home directory, consulting the test override first.
/// Unix production path: checks HOME.
/// Windows production path: checks USERPROFILE first, then HOME (for WSL/Git Bash contexts).
pub(crate) fn home_dir_var() -> Option<String> {
    match thread_home() {
        ThreadHome::Home(home) => Some(home.to_string_lossy().into_owned()),
        #[cfg(any(test, feature = "test-helpers"))]
        ThreadHome::Homeless => None,
        ThreadHome::Ambient => home_from_env(|var| std::env::var(var).ok()),
    }
}

/// The home directory the environment `lookup` reads names: `HOME`, or
/// `USERPROFILE` then `HOME` on Windows, an empty value counting as unset.
fn home_from_env(lookup: impl Fn(&str) -> Option<String>) -> Option<String> {
    // An empty value is unset: `~/x` would otherwise expand to the root `/x`.
    let set = |var: &str| lookup(var).filter(|v| !v.is_empty());
    #[cfg(unix)]
    {
        set("HOME")
    }
    #[cfg(windows)]
    {
        set("USERPROFILE").or_else(|| set("HOME"))
    }
}

/// The invoking user's home directory.
///
/// The one home every per-user path derives from: `HOME` (`USERPROFILE`, then
/// `HOME`, on Windows), an empty value counting as unset, and the test-home
/// override under test.
///
/// # Errors
///
/// [`ConfigError::HomeUnset`](crate::errors::ConfigError::HomeUnset) when no
/// home is set. A caller refuses with it, or skips the work that needed a home
/// (`.ok()`); it never substitutes `/tmp`, the working directory or a relative
/// path, each of which puts the user's files somewhere they do not look.
pub fn home_dir() -> crate::errors::Result<std::path::PathBuf> {
    home_dir_var()
        .map(std::path::PathBuf::from)
        .ok_or_else(|| crate::errors::ConfigError::HomeUnset.into())
}

/// Resolve `path` to an absolute path without requiring it to exist and
/// without resolving symlinks.
///
/// A CLI entry point (`--config`) is legitimately relative *and*
/// not-yet-created — a fresh machine before `cfgd init`, or a `--config-dir`
/// naming a directory with no file inside it yet — so this must not require
/// the path to exist. `Path::canonicalize` (`realpath(3)`) was tried here
/// first, but it also resolves symlinks: a symlinked `~/.config/cfgd/cfgd.yaml`
/// pointing into a dotfiles repo — the pattern `atomic_write_resolved` exists
/// to support — would relocate `config_dir` to the dotfiles directory, and
/// every derivation from it (`profiles_dir`, a script hook's `script_dir`)
/// would relocate with it, breaking a setup that worked before the path was
/// absolutized. `std::path::absolute` is purely lexical — CWD-join plus `.`
/// component removal, no filesystem access. `..` is left as a literal
/// component on non-Windows (collapsing it lexically would silently disagree
/// with a real symlink earlier in the path — the exact ambiguity this
/// function exists to avoid); Windows's `GetFullPathNameW` does normalize it.
/// Either way this satisfies "absolute regardless of invocation form"
/// without the relocation risk of following a real symlink.
///
/// On Windows this may still carry the `\\?\` verbatim marker; stripped here
/// so the returned value matches the plain form every other absolute path in
/// cfgd uses.
pub fn absolutize_path(path: &std::path::Path) -> std::path::PathBuf {
    match std::path::absolute(path) {
        Ok(absolute) => strip_verbatim_path(&absolute).into_owned(),
        Err(_) => path.to_path_buf(),
    }
}

/// Fold `.` and `..` out of a path WITHOUT touching the filesystem.
///
/// For COMPARISON only, and never rendered: the result is a path that may not
/// exist under that spelling (`a/b/../c` folds to `a/c` whatever `b` is), so
/// it answers "do these two strings name the same place" and nothing else.
/// Every human slot keeps the path as the caller wrote it.
///
/// [`absolutize_path`] deliberately leaves `..` a literal component, because
/// collapsing it can disagree with a real symlink earlier in the path. That is
/// the right default for a path cfgd is about to READ; it is not enough for a
/// refusal, where the question is whether a spelling reaches a directory cfgd
/// must not write into. `is_same_inode` answers that for two paths that both
/// stat, and a `..` walking back through a component that does not exist stats
/// nothing at all — so `<default>/absent/../cfgd.yaml` named the default
/// config directory and every check said it did not.
///
/// A `..` with no normal component before it is KEPT, never dropped — after a
/// root, after a Windows prefix, and at the head of a relative path alike.
/// There is nothing to pop, and inventing a pop would equate two paths that
/// name different places: `/a/../../b` folds to `/../b`, not to `/b`, because a
/// comparison fold that claimed those were one would answer the refusal it
/// exists for with a lie on any path crossing a mount point.
pub fn lexically_normalized(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::Component;
    let mut out = std::path::PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir
                if matches!(out.components().next_back(), Some(Component::Normal(_))) =>
            {
                out.pop();
            }
            other => out.push(other),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// The entry already standing where `path` would go, comparing its file name
/// with case ignored on every system: a repository written on one disk is
/// checked out on another that may keep only one of two such names. A dangling
/// link counts as an entry.
pub fn taken_in_any_case(path: &std::path::Path) -> Option<std::path::PathBuf> {
    if path.symlink_metadata().is_ok() {
        return Some(path.to_path_buf());
    }
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    std::fs::read_dir(path.parent()?)
        .ok()?
        .flatten()
        .find(|entry| entry.file_name().to_string_lossy().to_lowercase() == name)
        .map(|entry| entry.path())
}

/// Whether two spellings name one file or directory.
///
/// Two answers, in this order, because neither alone is enough. The lexical
/// fold ([`absolutize_path`] then [`lexically_normalized`]) equates a relative
/// spelling, a `.` component and a `..` walking back through a component that
/// does not exist. That last one stats nothing, so no inode question can be
/// asked about it at all. [`is_same_inode`](crate::is_same_inode) then
/// catches what the fold cannot: two genuinely different spellings of one
/// path, reached through a symlink.
///
/// COMPARISON only. Both halves discard the spelling the caller wrote, so a
/// slot rendering a path still renders the caller's own.
pub fn names_the_same_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    // The fold compares `OsString`s, so on Windows two spellings differing
    // only in the drive letter's case (`c:\cfgd` against `C:\cfgd`) or in an
    // 8.3 short name are not equal to it, and the file-index answer is the
    // only one that settles them.
    lexically_normalized(&absolutize_path(a)) == lexically_normalized(&absolutize_path(b))
        || crate::is_same_inode(a, b)
}

/// Resolve a relative path against a base directory with traversal validation.
/// Absolute paths are returned as-is. Relative paths are validated with
/// `validate_no_traversal` and then joined to `base`.
///
/// The *input* is validated rather than the joined result: `base` is trusted
/// config-owned state, and joining first hides a `.`-only input behind the
/// base's own components.
pub fn resolve_relative_path(
    path: &std::path::Path,
    base: &std::path::Path,
) -> std::result::Result<std::path::PathBuf, String> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        validate_no_traversal(path)?;
        Ok(base.join(path))
    }
}

/// Whether a file is a Tera template (has the `.tera` extension), which a
/// profile file deploys rendered whatever strategy it asks for.
pub fn is_tera_template(path: &std::path::Path) -> bool {
    path.extension().and_then(|e| e.to_str()) == Some("tera")
}

/// The ONE resolution of a `spec.files[].source` into the file the planner
/// will actually read, and the reason the plan action and every surface that
/// DESCRIBES that action name the same bytes.
///
/// `resolve_relative_path` validates the input; a resolved path that EXISTS is
/// then checked for containment in `config_dir`, because a symlink inside the
/// config directory can point anywhere and only canonicalization sees it.
/// Refused resolutions answer `None` — a caller that must say why maps it onto
/// its own error type (the file manager renders `PathTraversal`).
///
/// It lives here rather than in the file manager because `cfgd decide` renders
/// what a withheld `files.*` decision would put on the machine, and that row
/// has to read the same file the action would write. Two copies of the rule
/// meant a source-delivered or symlinked path could be described by one and
/// refused by the other. **Every managed file's source is resolved against the
/// LOCAL config directory, whatever source delivered the entry** — nothing in
/// composition rebases a source-delivered `source:` onto its own checkout — so
/// there is exactly one rule here rather than a per-origin split.
pub fn resolve_managed_file_source(
    source: &str,
    config_dir: &std::path::Path,
) -> Option<std::path::PathBuf> {
    if source.is_empty() {
        return None;
    }
    let resolved = resolve_relative_path(&std::path::PathBuf::from(source), config_dir).ok()?;
    if resolved.exists() && validate_path_within(&resolved, config_dir).is_err() {
        return None;
    }
    // A saved plan replays these bytes without reading them again, so every
    // resolved source is an input of the derivation, a directory's whole tree
    // included.
    crate::record_config_input_tree(&resolved);
    Some(resolved)
}

/// Validate that a resolved path does not escape a root directory.
///
/// Canonicalizes both paths and checks containment. Returns the canonicalized
/// path on success.
pub fn validate_path_within(
    path: &std::path::Path,
    root: &std::path::Path,
) -> std::result::Result<std::path::PathBuf, std::io::Error> {
    let canonical_root = root.canonicalize()?;
    let canonical_path = path.canonicalize()?;
    if !canonical_path.starts_with(&canonical_root) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "path {} escapes root {}",
                canonical_path.posix(),
                canonical_root.posix()
            ),
        ));
    }
    Ok(canonical_path)
}

/// Validate that a path neither traverses upward nor collapses onto the
/// directory it would be resolved against (pre-canonicalization check).
///
/// Catches traversal attempts even when intermediate directories don't exist
/// yet, which `canonicalize()` cannot handle. A leading `./` is ordinary user
/// syntax and stays legal, but a path built only from `.` segments names
/// whatever it is joined onto rather than anything inside it — the same class of
/// mistake as `..`, and the one that turns "write this file" into "operate on
/// the whole root".
pub fn validate_no_traversal(path: &std::path::Path) -> std::result::Result<(), String> {
    let mut named_something = false;
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                return Err("path traversal — it contains '..'".to_string());
            }
            std::path::Component::Normal(_) => named_something = true,
            _ => {}
        }
    }
    if !named_something {
        return Err("it names no file or directory of its own".to_string());
    }
    Ok(())
}

/// [`validate_no_traversal`], except that a pure self-reference (`.`, `./`) is
/// accepted instead of rejected.
///
/// For call sites where "this directory itself" is a documented, legitimate
/// answer — a module file whose `source: .` deploys the module's own tree, a
/// git `subdir: "."` that is the repository root — while `..` traversal stays
/// forbidden.
pub fn validate_no_traversal_allowing_self(
    path: &std::path::Path,
) -> std::result::Result<(), String> {
    if is_self_reference(path) {
        return Ok(());
    }
    validate_no_traversal(path)
}

/// True when `path` is non-empty but built only from `.` segments (`.`, `./`,
/// `./.`), so joining it onto a directory names that directory itself.
///
/// [`validate_no_traversal`] rejects that shape, correctly, for a value that is
/// supposed to name something *inside* a root. A few call sites mean it
/// literally — a module file whose `source: .` deploys the module's own tree, a
/// git `subdir: "."` that is the repository root — and check this first.
pub fn is_self_reference(path: &std::path::Path) -> bool {
    let mut components = path.components().peekable();
    components.peek().is_some()
        && components.all(|component| matches!(component, std::path::Component::CurDir))
}

/// Validate that `raw` is a plain relative name: at least one segment, every
/// segment an ordinary name.
///
/// Stricter than [`validate_no_traversal`], and for a different job — this is
/// for strings that *name something being created*, where `.` is not
/// path-writing convenience but a lie about what is named.
///
/// Lives in `cfgd-schema` because the backup unit-name grammar is shared with
/// the cluster-side `BackupPolicy`, which cannot reach into this crate;
/// re-exported here so every caller keeps `cfgd_core::validate_plain_name`.
pub use cfgd_schema::validate_plain_name;

/// Total bytes of every regular file under `path`, or `path`'s own length when
/// it is a file.
///
/// Symlinks are skipped rather than followed, matching [`copy_dir_recursive`]:
/// a link back into an ancestor would otherwise recurse forever, and a link out
/// of the tree would bill bytes the tree does not own.
pub fn dir_size(path: &std::path::Path) -> std::result::Result<u64, std::io::Error> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_dir() {
        return Ok(meta.len());
    }
    let mut total = 0u64;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_symlink() {
            continue;
        }
        total = total.saturating_add(dir_size(&entry.path())?);
    }
    Ok(total)
}

/// Recursively copy a directory from source to target.
///
/// Skips symlinks to prevent symlink-following attacks and infinite loops. Use
/// [`copy_dir_recursive_preserving_symlinks`] where the copy must be able to
/// put the tree back exactly as it was.
/// `fs::copy` already carries file modes across; each directory's mode is
/// applied too (Unix), so a `0700` tree does not land as a `0755` copy that
/// exposes what the original protected. Windows has no mode bits, so the copy
/// inherits the destination's inherited ACL there.
///
/// Skipping symlinks on the READ side and creating the destination itself make
/// this correct ONLY where cfgd owns the destination. Writing into live user
/// data — a restore overlay — needs a walker that stats each DESTINATION entry
/// unfollowed, or a symlink already standing there redirects the write.
pub fn copy_dir_recursive(
    src: &std::path::Path,
    dst: &std::path::Path,
) -> std::result::Result<(), std::io::Error> {
    copy_dir_tree(src, dst, SymlinkPolicy::Skip)
}

/// The same copy, with every symlink RECREATED at its counterpart name instead
/// of skipped — its target string written back verbatim, relative or absolute,
/// and never followed.
///
/// For a copy that is a REVERSIBILITY guarantee rather than a snapshot: the
/// sidecar [`crate::reconciler::backup_file`] leaves beside a directory it
/// displaces, and the staging `backup restore` and `backup rollback` publish
/// from. A link the operator made inside a directory source is part of what
/// that copy promises to put back, and one it drops is one the overlay can
/// never replace — an overlay adds and replaces but never deletes, so the
/// source lands as neither generation. Recreating a link is not following one:
/// nothing is read or written through it, so the traversal stays inside the
/// source exactly as the skip did.
///
/// A snapshot keeps the skip on purpose — see [`copy_dir_recursive`].
pub fn copy_dir_recursive_preserving_symlinks(
    src: &std::path::Path,
    dst: &std::path::Path,
) -> std::result::Result<(), std::io::Error> {
    copy_dir_tree(src, dst, SymlinkPolicy::Recreate)
}

/// What a tree copy does with a symlink it meets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SymlinkPolicy {
    Skip,
    Recreate,
}

fn copy_dir_tree(
    src: &std::path::Path,
    dst: &std::path::Path,
    links: SymlinkPolicy,
) -> std::result::Result<(), std::io::Error> {
    std::fs::create_dir_all(dst)?;
    // Resolved once, up front: a lexically disjoint `dst` can still land inside
    // `src` through a symlinked ancestor, and the walk would then find its own
    // output and descend into it forever.
    let dst_root = dst.canonicalize().unwrap_or_else(|_| dst.to_path_buf());
    copy_dir_into(src, dst, &dst_root, links)
}

fn copy_dir_into(
    src: &std::path::Path,
    dst: &std::path::Path,
    dst_root: &std::path::Path,
    links: SymlinkPolicy,
) -> std::result::Result<(), std::io::Error> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let dst_path = dst.join(entry.file_name());
        if file_type.is_symlink() {
            if links == SymlinkPolicy::Recreate {
                recreate_link(&entry.path(), &dst_path)?;
            }
            continue;
        }
        if file_type.is_dir() {
            let entry_path = entry.path();
            if entry_path
                .canonicalize()
                .is_ok_and(|real| real.starts_with(dst_root))
            {
                continue;
            }
            copy_dir_into(&entry_path, &dst_path, dst_root, links)?;
        } else {
            // unrecorded-write-ok: a copy of a tree for a caller that knows whose it is
            std::fs::copy(entry.path(), &dst_path)?;
        }
    }
    carry_dir_mode(src, dst);
    Ok(())
}

/// Apply `src`'s directory mode to `dst`, best-effort. No-op on Windows.
///
/// A filesystem with no mode bits (vfat, CIFS, some FUSE mounts) rejects the
/// `chmod`; losing the mode there is not a reason to fail a copy that otherwise
/// succeeded, since the target could not have honoured the mode anyway.
///
/// Apply it *after* populating `dst`: a restrictive source mode (`0500`,
/// `0300`) set on the way in blocks writing the very children being copied.
///
/// `dst` is chmodded through [`crate::set_file_permissions_nofollow`], so a
/// symlink standing where the copy put a directory is refused rather than
/// handed `src`'s mode: an elevated copy into a tree an unprivileged user owns
/// would otherwise let them aim it at a directory of their choosing. The read
/// of `src` still resolves, because a misread mode grants nothing.
#[cfg(unix)]
pub fn carry_dir_mode(src: &std::path::Path, dst: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let applied = std::fs::metadata(src)
        .and_then(|meta| crate::set_file_permissions_nofollow(dst, meta.permissions().mode()));
    if let Err(e) = applied {
        tracing::warn!(
            src = %src.posix(),
            dst = %dst.posix(),
            error = %e,
            "could not carry the source directory mode across; the copy keeps the default mode",
        );
    }
}

#[cfg(not(unix))]
pub fn carry_dir_mode(_src: &std::path::Path, _dst: &std::path::Path) {}

/// Always-fold POSIX form of a path. Use anywhere a path crosses into JSON,
/// YAML, SQLite, gateway API, OCI annotations, `file://` URLs, or snapshot
/// goldens. Backslash is treated as a separator; legitimate backslash-in-
/// filename on POSIX is sacrificed for cross-OS state portability (see the
/// path-handling consolidation spec for the fold-policy rationale).
pub fn to_posix_string(path: impl AsRef<std::path::Path>) -> String {
    path.as_ref().to_string_lossy().replace('\\', "/")
}

/// Lossless POSIX form for a persisted string that is ALSO reopened as a
/// filesystem path — `file_backups.file_path` and
/// `module_file_manifest.file_path`, whose rows a rollback feeds straight back
/// to `Path::new` to restore or delete a real file.
///
/// Folds on Windows only, where `\` cannot occur inside a filename and the
/// substitution is therefore reversible. On POSIX a backslash is an ordinary
/// filename character, so [`to_posix_string`]'s unconditional fold would turn
/// `/home/u/od\d.conf` into a key naming a different file — and a restore
/// keyed on it would write backup content over, or delete, that other file.
///
/// Prefer [`to_posix_string`] for every key that is only ever compared, never
/// reopened; the sacrifice it documents is safe only there.
pub fn to_posix_fs_key(path: impl AsRef<std::path::Path>) -> String {
    #[cfg(windows)]
    {
        to_posix_string(path)
    }
    #[cfg(not(windows))]
    {
        path.as_ref().to_string_lossy().into_owned()
    }
}

/// `serialize_with` for a path a plan file carries and a replay reopens:
/// written with `/` on Windows, exactly as it stands on POSIX.
///
/// The [`to_posix_fs_key`] rule applied to serde: `\` cannot occur in a
/// Windows filename, so the fold is lossless there, and a backslash is an
/// ordinary POSIX filename character, so nothing is folded on POSIX. A path
/// that is not valid UTF-8 is refused with serde's own error, as the derived
/// impl refuses it.
pub fn serialize_fs_path<S: serde::Serializer>(
    path: &std::path::Path,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let text = path
        .to_str()
        .ok_or_else(|| serde::ser::Error::custom("path contains invalid UTF-8 characters"))?;
    let text = if cfg!(windows) {
        posixify_text(text)
    } else {
        std::borrow::Cow::Borrowed(text)
    };
    serializer.serialize_str(&text)
}

/// [`serialize_fs_path`] for an optional path.
pub fn serialize_opt_fs_path<S: serde::Serializer>(
    path: &Option<std::path::PathBuf>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match path {
        Some(path) => serializer.serialize_some(&FsPath(path)),
        None => serializer.serialize_none(),
    }
}

/// A borrowed path serialized through [`serialize_fs_path`], so the optional
/// form wraps the same fold.
struct FsPath<'a>(&'a std::path::Path);

impl serde::Serialize for FsPath<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_fs_path(self.0, serializer)
    }
}

/// Strip a leading Windows extended-length verbatim prefix from a path
/// string, returning the rest unchanged; a verbatim share path
/// (`\\?\UNC\server\share\...`) becomes the share path `\\server\share\...`.
///
/// `std::fs::canonicalize` on Windows returns verbatim paths
/// (`\\?\C:\Users\...`); the prefix is correct for the Win32 API but leaks an
/// implementation detail into anything a user reads or that another
/// non-verbatim path (e.g. one derived from `std::env::current_dir`) must
/// compare against. Fold it away wherever a canonicalized path becomes
/// user-visible or comparable. On Windows either separator is accepted, so a
/// path already folded to `/` (`//?/C:/Users/...`) loses its prefix too; on
/// any other host `//?/x` is an ordinary absolute path (`//` then a directory
/// named `?`) and is returned unchanged. No-op on non-verbatim inputs.
pub fn strip_windows_verbatim(s: &str) -> std::borrow::Cow<'_, str> {
    let forms: &[(&str, &str, &str)] = if cfg!(windows) {
        &[(r"\\?\UNC\", r"\\", r"\\?\"), ("//?/UNC/", "//", "//?/")]
    } else {
        &[(r"\\?\UNC\", r"\\", r"\\?\")]
    };
    for (verbatim_share, share, _) in forms {
        if let Some(rest) = s.strip_prefix(verbatim_share) {
            return std::borrow::Cow::Owned(format!("{share}{rest}"));
        }
    }
    for (_, _, verbatim) in forms {
        if let Some(rest) = s.strip_prefix(verbatim) {
            return std::borrow::Cow::Borrowed(rest);
        }
    }
    std::borrow::Cow::Borrowed(s)
}

/// [`strip_windows_verbatim`] for a path: `path` without the `\\?\` prefix
/// `canonicalize` gives it on Windows. A path that is not UTF-8 is returned
/// unchanged.
///
/// `starts_with` and `strip_prefix` call the two spellings of one directory
/// unrelated, so a canonicalized path goes through this before either.
pub fn strip_verbatim_path(path: &std::path::Path) -> std::borrow::Cow<'_, std::path::Path> {
    use std::borrow::Cow;
    match path.to_str().map(strip_windows_verbatim) {
        Some(Cow::Owned(plain)) => Cow::Owned(plain.into()),
        Some(Cow::Borrowed(plain)) => Cow::Borrowed(std::path::Path::new(plain)),
        None => Cow::Borrowed(path),
    }
}

/// `path` with its deepest existing ancestor resolved through symlinks and
/// the components below it appended as written, folded to `/`.
///
/// For a path that may not exist yet: once it does, resolving it whole gives
/// the same answer, so a key or a containment check made before the file is
/// written still holds after. A path that exists resolves whole. A `..` in
/// the existing part is applied after the symlinks before it resolve, as the
/// kernel applies it; one in the missing tail folds lexically, since nothing
/// there can be a link yet. A relative path none of whose components exists
/// comes back folded and unresolved.
pub fn resolve_existing_ancestor(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::Component;
    let components: Vec<Component> = path.components().collect();
    for existing in (1..=components.len()).rev() {
        let prefix: std::path::PathBuf = components[..existing].iter().collect();
        let Ok(real) = prefix.canonicalize() else {
            continue;
        };
        let mut resolved =
            std::path::PathBuf::from(strip_windows_verbatim(&to_posix_string(real)).into_owned());
        for component in &components[existing..] {
            match component {
                Component::ParentDir => {
                    resolved.pop();
                }
                Component::Normal(name) => resolved.push(name),
                _ => {}
            }
        }
        return std::path::PathBuf::from(to_posix_string(resolved));
    }
    std::path::PathBuf::from(to_posix_string(path))
}

/// Fold `\` → `/` in free-form text that may contain native-separator paths.
/// `Cow` so the unix path stays borrowed; only Windows captures pay for the
/// allocation.
pub fn posixify_text(s: &str) -> std::borrow::Cow<'_, str> {
    if s.contains('\\') {
        std::borrow::Cow::Owned(s.replace('\\', "/"))
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

/// Build a `file://` URL that round-trips through `url::Url::parse` on both
/// unix (`file:///home/foo`) and Windows (`file:///C:/Users/foo`). Replaces
/// every hand-rolled `format!("file://{}", path.display())` callsite that
/// silently emits backslashes and a missing third slash on Windows.
pub fn to_file_url(path: impl AsRef<std::path::Path>) -> String {
    let s = to_posix_string(path);
    if s.starts_with('/') {
        format!("file://{s}")
    } else {
        format!("file:///{s}")
    }
}

/// CRLF → LF, for paired use with [`posixify_text`] in snapshot normalization.
/// `Cow` so unix captures stay borrowed.
pub fn normalize_line_endings(s: &str) -> std::borrow::Cow<'_, str> {
    if s.contains("\r\n") {
        std::borrow::Cow::Owned(s.replace("\r\n", "\n"))
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

/// Replace the exact running cfgd version literal with a stable `<VERSION>`
/// placeholder so version-bearing snapshot goldens survive release bumps
/// without per-bump edits.
///
/// `cfgd_version` is the *binary crate's* `env!("CARGO_PKG_VERSION")`, passed
/// by the caller. cfgd-core's own crate version is NOT a valid substitute:
/// crates version independently (per-crate tags/bumps), so the two drift the
/// moment one releases without the other — see the same rule on
/// `config::modeline`.
///
/// Only the *exact* running version is substituted — a genuinely wrong
/// version (e.g. a stale `0.3.0` leaking into output) still fails to match
/// `<VERSION>` and surfaces as a snapshot mismatch, so real version bugs are
/// not masked. Fixture version strings (package versions, pinned tags, mocked
/// release numbers) are left untouched because they never equal the running
/// crate version.
pub fn normalize_cfgd_version<'a>(s: &'a str, cfgd_version: &str) -> std::borrow::Cow<'a, str> {
    if !cfgd_version.is_empty() && s.contains(cfgd_version) {
        std::borrow::Cow::Owned(s.replace(cfgd_version, "<VERSION>"))
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

/// Replace every ` (N.Ns)` duration suffix with a stable ` (XXs)` placeholder,
/// so a golden that captures a run's elapsed time is host-stable.
///
/// The renderer formats durations as `{:.1}s`, so the span is always digits,
/// one dot, exactly one digit, `s`, `)`. Anything else in parentheses — a
/// package version, an exit code, a byte size — is left alone.
///
/// ` (<0.1s)` — the renderer's below-the-resolution floor — is the same slot
/// and normalizes to the same placeholder: whether a given action lands under
/// the floor is a property of the host, not of the render being pinned.
pub fn normalize_snapshot_durations(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < chars.len() {
        match duration_span(&chars[i..]) {
            Some((len, wall)) => {
                out.push_str(if wall { " (XXs wall)" } else { " (XXs)" });
                i += len;
            }
            None => {
                out.push(chars[i]);
                i += 1;
            }
        }
    }
    out
}

/// Length in chars of a ` (N.Ns)` or ` (<0.1s)` suffix opening at `window`, if
/// there is one, and whether it is the wall-clock form (` (N.Ns wall)`) — a
/// golden keeps the word, so the vocabulary of a run's total stays pinned.
fn duration_span(window: &[char]) -> Option<(usize, bool)> {
    if window.len() < 7 || window[0] != ' ' || window[1] != '(' {
        return None;
    }
    // The floor spelling differs from a measurement only by its leading `<`,
    // and the digits behind it parse exactly as any other duration's do.
    let mut i = if window.get(2) == Some(&'<') { 3 } else { 2 };
    let digits_at = i;
    while window.get(i).is_some_and(char::is_ascii_digit) {
        i += 1;
    }
    if i == digits_at {
        return None;
    }
    if window.get(i) != Some(&'.') || !window.get(i + 1).is_some_and(char::is_ascii_digit) {
        return None;
    }
    if window.get(i + 2) != Some(&'s') {
        return None;
    }
    let wall = [' ', 'w', 'a', 'l', 'l']
        .iter()
        .enumerate()
        .all(|(k, c)| window.get(i + 3 + k) == Some(c));
    let close = if wall { i + 8 } else { i + 3 };
    if window.get(close) != Some(&')') {
        return None;
    }
    Some((close + 1, wall))
}

/// Composite normalizer for snapshot tests: CRLF→LF, fold `\`→`/`, then
/// substitute each `(path, placeholder)` pair. Substitutions are applied
/// longest-first to handle nested temp paths correctly (e.g. when
/// `<BARE>/inner` and `<BARE_ROOT>` both match, longest wins). Each path is
/// posixified before substitution so the captured text and the substitution
/// keys share the same separator convention. A `file://` URL of a path reads
/// `file://<LABEL>` on every OS.
///
/// A pair's left side is any text span both folds render identically — a path
/// is the common case, not the contract — so the posixify and the `~/` fold
/// run over it unconditionally rather than being gated on it looking like a
/// path: a caller substituting a rendered line already holding `/` gets the
/// same bytes back, and a gate would only decide, per input, which of two
/// spellings the key had to be written in.
pub fn normalize_for_snapshot(captured: &str, paths: &[(&std::path::Path, &str)]) -> String {
    let lf = normalize_line_endings(captured);
    let posix = posixify_text(&lf);
    let os = label_foreign_error_text(&posix);
    // Each path in BOTH spellings a report can render it in: the absolute one,
    // and the `~/`-folded one every display slot goes through. A temp directory
    // lives under the home directory on Windows, so the fold rewrote the very
    // prefix the substitution was looking for and three goldens diverged there
    // alone.
    //
    // Both spellings land on the same label, so a golden cannot say which one
    // a slot rendered: that claim belongs to
    // `no_report_slot_spells_the_home_directory_absolutely`, which reads the
    // display slots unnormalized.
    let mut subs: Vec<(String, &str)> = Vec::with_capacity(paths.len() * 2);
    for (path, label) in paths {
        let posix_path = to_posix_string(path);
        let folded = fold_home_in_text(&posix_path);
        if folded != posix_path {
            subs.push((folded, *label));
        }
        subs.push((posix_path, *label));
    }
    subs.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
    let mut out = os.into_owned();
    for (p, label) in subs {
        if p.is_empty() {
            continue;
        }
        // `to_file_url` puts a third slash before a path that starts with none, as
        // a Windows path does, and one golden stands for both spellings.
        if !p.starts_with('/') {
            out = out.replace(&format!("file:///{p}"), &format!("file://{label}"));
        }
        out = out.replace(&p, label);
    }
    out
}

/// Replace error text cfgd did not word with a label, in captured snapshot output.
///
/// Linux emits `... File exists (os error 17)` for `ErrorKind::AlreadyExists`;
/// Windows emits `... Cannot create a file when that file already exists.
/// (os error 183)` for the same kind. Both fold to a stable `<os error>`
/// placeholder so a single golden file works on both.
///
/// Also collapses libgit2's `<prose>; class=Os (N)` form to
/// `<os error>; class=Os (N)` — Linux libgit2 emits
/// `... No such file or directory; class=Os (2)`, Windows libgit2 emits
/// `... The system cannot find the file specified. — ; class=Os (2)`.
/// Different prose, same logical error; fold to the common prefix shape
/// so the golden is OS-independent.
///
/// What the git CLI wrote after `; git CLI exit code N: ` becomes
/// `<git stderr>`, to the end of the line: its wording follows the git version
/// and the locale, and Git for Windows spells paths its own way.
///
/// Use after path normalization in [`normalize_for_snapshot`]-style
/// pipelines for tests that touch the filesystem or git.
pub fn label_foreign_error_text(s: &str) -> std::borrow::Cow<'_, str> {
    const STD_MARKER: &str = "(os error ";
    const GIT_MARKER: &str = "; class=Os (";
    const CLI_MARKER: &str = "; git CLI exit code ";
    let markers = [STD_MARKER, GIT_MARKER, CLI_MARKER];
    if !markers.iter().any(|marker| s.contains(marker)) {
        return std::borrow::Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    loop {
        // Pick whichever marker appears next in `rest` — process each in turn.
        let next = markers
            .iter()
            .filter_map(|marker| rest.find(marker).map(|idx| (idx, *marker)))
            .min();
        let Some((idx, marker)) = next else {
            out.push_str(rest);
            break;
        };
        let after_open = &rest[idx + marker.len()..];
        let digits_end = after_open
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(after_open.len());
        let close = if marker == CLI_MARKER { ": " } else { ")" };
        let is_well_formed = digits_end > 0 && after_open[digits_end..].starts_with(close);
        if !is_well_formed {
            // Not a real marker — emit one byte and continue scanning.
            let safe_end = idx + 1;
            out.push_str(&rest[..safe_end]);
            rest = &rest[safe_end..];
            continue;
        }
        if marker == CLI_MARKER {
            let said = &after_open[digits_end + close.len()..];
            out.push_str(&rest[..rest.len() - said.len()]);
            out.push_str("<git stderr>");
            rest = said.find('\n').map_or("", |end| &said[end..]);
            continue;
        }
        // Walk back from `idx` to the last "<sep>: " — that's the boundary
        // between the error prefix (e.g. "io error on <PATH>: ") and the
        // OS-native prose being collapsed.
        let prefix = &rest[..idx];
        let cut = prefix.rfind(": ").map(|p| p + 2).unwrap_or(idx);
        out.push_str(&prefix[..cut]);
        out.push_str("<os error>");
        if marker == GIT_MARKER {
            // Preserve the `; class=Os (N)` tail so consumers that grep
            // for the libgit2 marker still see it.
            out.push_str(GIT_MARKER);
            out.push_str(&after_open[..digits_end + 1]);
        }
        rest = &after_open[digits_end + 1..];
    }
    std::borrow::Cow::Owned(out)
}

/// Display-only extension for human-facing path output. On Windows, folds
/// `\` → `/` so a status subject or error message shows POSIX-form paths
/// consistently across runners. On Unix, passes through unchanged — a
/// legitimate `\` in a Unix filename survives byte-for-byte.
///
/// `display_posix()` is the eager form (returns `String`).
/// `posix()` is the lazy form — returns `impl Display` so it composes with
/// `format!`/`write!`/`println!` without an intermediate allocation.
///
/// Use in:
/// - Printer status subjects (`status[_simple]`, kv values, error messages)
/// - `tracing::info!`/`warn!`/`error!` event fields where the path is the
///   human-visible value
///
/// Do NOT use in:
/// - JSON / YAML / SQLite / OCI / gateway boundaries — use
///   [`to_posix_string`] instead (always folds, not Windows-only)
/// - Debug-only `tracing::debug!`/`trace!` event fields — keep native so
///   debug tooling sees what's on disk
pub trait PathDisplayExt {
    /// Eager: returns a `String` with `\` folded to `/` on Windows, native on Unix.
    fn display_posix(&self) -> String;
    /// Lazy: returns a `Display` adapter suitable for `format!` / `write!`.
    fn posix(&self) -> PathPosix<'_>;
}

impl<P: AsRef<std::path::Path>> PathDisplayExt for P {
    fn display_posix(&self) -> String {
        #[cfg(windows)]
        {
            to_posix_string(self.as_ref())
        }
        #[cfg(not(windows))]
        {
            self.as_ref().display().to_string()
        }
    }

    fn posix(&self) -> PathPosix<'_> {
        PathPosix(self.as_ref())
    }
}

/// `Display` adapter returned by [`PathDisplayExt::posix`]. On Windows,
/// renders the path with `\` → `/` substitution; on Unix it's
/// indistinguishable from `Path::display()`.
pub struct PathPosix<'a>(&'a std::path::Path);

impl std::fmt::Display for PathPosix<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        #[cfg(windows)]
        {
            let s = self.0.to_string_lossy();
            for ch in s.chars() {
                let mapped = if ch == '\\' { '/' } else { ch };
                std::fmt::Write::write_char(f, mapped)?;
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            std::fmt::Display::fmt(&self.0.display(), f)
        }
    }
}

#[cfg(test)]
mod tests;
