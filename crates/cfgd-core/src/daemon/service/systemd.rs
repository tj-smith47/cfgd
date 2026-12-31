use super::super::*;
use crate::PathDisplayExt;
use crate::output::Role;

/// Why a user-scope `systemctl` call that failed leaves the daemon stopped.
/// Both failing arms below word it once: a systemd user manager only runs
/// while the user has a session unless lingering is enabled, and nothing else
/// on the screen says so. It states THIS host's session state, so it renders
/// as a note row beside the failure.
const LINGER_SESSION_STATE: &str =
    "If you have no active login session, enable lingering: loginctl enable-linger $USER";

/// Render one `ExecStart` token so systemd passes it to the daemon verbatim.
///
/// systemd splits `ExecStart` on whitespace unless a token is quoted, so an
/// operator-chosen `--state-dir '/srv/my state'` would otherwise reach clap as
/// two arguments and the unit would die at argument validation before the
/// daemon ever started. Three separate systemd rules apply:
///
/// - `%` introduces a unit specifier (`%h`, `%i`) — doubled to pass through.
/// - `$` introduces variable expansion — doubled to pass through.
/// - whitespace, quotes, and backslashes need a double-quoted string with
///   C-style escapes.
pub(crate) fn systemd_quote(token: &str) -> String {
    let literal = token.replace('%', "%%").replace('$', "$$");
    let needs_quotes = literal.is_empty()
        || literal
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '\\'));
    if !needs_quotes {
        return literal;
    }
    let escaped = literal.replace('\\', r"\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

/// Generate systemd unit file content for the daemon service.
///
/// `dirs` carries the process-level `--state-dir` / `--runtime-dir` the install
/// was invoked with. They MUST reach the unit: the installed service is a fresh
/// process with none of the invoking shell's flags, so a daemon installed from
/// `cfgd --state-dir /srv/cfgd daemon install` would otherwise write its drift
/// events and backups under the scope default while the operator's CLI reads
/// the directory they named — and the two apply locks would stop excluding
/// each other.
// absolute-path-ok: the unit is a file systemd parses, and every path in
// it is an argv token this host resolves — a `~/` spelling there is a
// path nothing opens.
#[cfg(unix)]
pub(crate) fn generate_systemd_unit(
    binary: &Path,
    config_path: &Path,
    profile: Option<&str>,
    scope: crate::Scope,
    dirs: &DaemonDirOverrides,
) -> String {
    let mut args = vec![
        binary.display().to_string(), // native-ok: argv token for this host
        "--config".to_string(),
        config_path.display().to_string(), // native-ok: argv token for this host
    ];
    if let Some(p) = profile {
        args.push("--profile".to_string());
        args.push(p.to_string());
    }
    if scope == crate::Scope::System {
        args.push("--scope".to_string());
        args.push("system".to_string());
    }
    for (flag, dir) in super::service_dir_flags(dirs) {
        args.push(flag.to_string());
        args.push(dir.display().to_string()); // native-ok: argv token for this host
    }
    args.push("--quiet".to_string());
    args.push("daemon".to_string());
    let exec_start = args
        .iter()
        .map(|a| systemd_quote(a))
        .collect::<Vec<_>>()
        .join(" ");

    if scope == crate::Scope::System {
        format!(
            r#"[Unit]
Description=cfgd configuration daemon
After=network.target

[Service]
Type=simple
ExecStart={exec_start}
Restart=on-failure
RestartSec=10
ConfigurationDirectory=cfgd
StateDirectory=cfgd
StateDirectoryMode=0700
CacheDirectory=cfgd
RuntimeDirectory=cfgd

[Install]
WantedBy=multi-user.target"#
        )
    } else {
        user_unit_body(&exec_start)
    }
}

/// The user unit cfgd renders around an already-quoted `ExecStart` value.
#[cfg(unix)]
fn user_unit_body(exec_start: &str) -> String {
    format!(
        r#"[Unit]
Description=cfgd configuration daemon
After=network.target

[Service]
Type=simple
ExecStart={exec_start}
Restart=on-failure
RestartSec=10

[Install]
WantedBy=default.target"#
    )
}

#[cfg(unix)]
pub(crate) fn install_systemd_service(
    binary: &Path,
    config_path: &Path,
    profile: Option<&str>,
    scope: crate::Scope,
    dirs: &DaemonDirOverrides,
) -> super::ServiceResult<super::InstalledService> {
    let placement = UnitPlacement::resolve(scope)?;
    super::refuse_real_system_service_dir(&placement.dir);
    let unit_path = placement.unit_file();
    let held = placement.ask_unit_state(scope);
    let was_running = held.as_ref().is_some_and(UnitState::is_running);
    if let Err(masked) = placement.refuse_a_mask(scope, held) {
        return Err(masked.into());
    }
    if let Some(unit_dir) = unit_path.parent() {
        std::fs::create_dir_all(unit_dir).map_err(|e| DaemonError::ServiceInstallFailed {
            message: format!("create systemd unit dir: {}", e),
        })?;
    }
    let config_abs =
        std::fs::canonicalize(config_path).unwrap_or_else(|_| config_path.to_path_buf());

    let unit = generate_systemd_unit(binary, &config_abs, profile, scope, dirs);

    crate::write_recorded(&unit_path, &unit).map_err(|e| DaemonError::ServiceInstallFailed {
        message: format!("write unit file: {}", e),
    })?;

    tracing::info!("daemon: installed systemd service at {}", unit_path.posix());
    let mut notes: Vec<_> = placement.install_note().into_iter().collect();
    placement.retire_unit_off_the_manager_path(&mut notes);
    Ok(super::InstalledService {
        path: unit_path,
        manager_loads: placement.manager_loads_unit(),
        was_running,
        failed_stop: None,
        registration_unconfirmed: false,
        notes,
    })
}

/// The file name every cfgd systemd unit is installed under.
const UNIT_FILE_NAME: &str = "cfgd.service";

/// How long a systemd manager is given to answer a question cfgd asks it
/// (where it loads units, what it holds for `cfgd.service`). The answer is a
/// property read over a local socket; a manager slower than this is wedged,
/// and the verb goes on as it does for a manager that could not answer.
pub(crate) const MANAGER_QUERY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Where the systemd unit for one scope lives, as every verb touching it
/// agrees on it.
///
/// A system unit goes in `/etc/systemd/system`. A user unit goes in the
/// directory the user's systemd manager loads units from, which only the
/// manager can say: it builds its search path from its OWN environment, and a
/// shell that exports `XDG_CONFIG_HOME` (cfgd's config migration writes that
/// export into `~/.zshenv`) can disagree with a manager started without it.
/// On Linux [`UnitPlacement::resolve`] asks the manager
/// (`systemctl --user show --property=UnitPath`) and takes
/// [`persistent_user_unit_dir`] of the answer. When the answer names no
/// per-user configuration directory first, the unit goes in
/// [`home_user_unit_dir`] of it, the first of `~/.config/systemd/user` and
/// `~/.local/share/systemd/user` on the path. When the manager cannot be asked, or its path holds no
/// such directory, the unit goes to `~/.config/systemd/user`, the directory a
/// manager PAM starts without the login shell's environment loads. In every
/// one of those cases [`UnitPlacement::install_note`] says why. Off Linux
/// there is no systemd to ask and that directory is the answer with no note.
#[cfg(unix)]
pub(crate) struct UnitPlacement {
    dir: std::path::PathBuf,
    /// The user manager's whole search path when it answered; `None` for the
    /// system scope, off Linux, and for a manager that could not be asked.
    manager_path: Option<Vec<std::path::PathBuf>>,
    /// Why the unit is not where the manager named, when it is not.
    fallback: Option<Fallback>,
}

/// Why a user unit went to `~/.config/systemd/user` on Linux.
#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq)]
enum Fallback {
    /// The manager could not be asked, or could not say; the reason.
    Unasked(String),
    /// The manager answered a search path naming no per-user configuration
    /// directory at the position [`persistent_user_unit_dir`] reads. The unit
    /// went to [`home_user_unit_dir`] of the path when it names one.
    NoConfigurationDirectory,
}

/// The ` --user` a `systemctl` command a message names carries at `scope`.
#[cfg(unix)]
fn user_flag(scope: crate::Scope) -> &'static str {
    match scope {
        crate::Scope::User => " --user",
        crate::Scope::System => "",
    }
}

/// The reason line both verbs give for a manager that could not say where it
/// loads units.
#[cfg(unix)]
fn could_not_say(reason: &str) -> String {
    format!("the systemd user manager could not say where it loads units: {reason}")
}

#[cfg(unix)]
impl UnitPlacement {
    /// Settle where the unit for `scope` lives, asking the user manager for a
    /// user unit on Linux.
    pub(crate) fn resolve(scope: crate::Scope) -> Result<Self> {
        Self::resolve_within(scope, MANAGER_QUERY_TIMEOUT)
    }

    fn resolve_within(scope: crate::Scope, timeout: std::time::Duration) -> Result<Self> {
        if scope == crate::Scope::System {
            return Ok(Self {
                dir: std::path::PathBuf::from(SYSTEMD_SYSTEM_DIR),
                manager_path: None,
                fallback: None,
            });
        }
        let mut placement = Self {
            dir: crate::home_dir()?.join(SYSTEMD_USER_DIR),
            manager_path: None,
            fallback: None,
        };
        if !cfg!(target_os = "linux") {
            return Ok(placement);
        }
        match ask_manager_unit_path(crate::Scope::User, timeout) {
            Ok(answer) => {
                if let Some(dir) = persistent_user_unit_dir(&answer) {
                    placement.dir = dir.to_path_buf();
                } else {
                    let home = crate::home_dir()?;
                    if let Some(dir) = home_user_unit_dir(&answer, &home) {
                        placement.dir = dir.to_path_buf();
                    }
                    placement.fallback = Some(Fallback::NoConfigurationDirectory);
                }
                placement.manager_path = Some(answer);
            }
            Err(reason) => placement.fallback = Some(Fallback::Unasked(reason)),
        }
        Ok(placement)
    }

    /// The system-scope placement with its unit directory under `root`, so a
    /// test drives the system uninstall without reaching the host's own
    /// `/etc/systemd/system`. The directories the manager loads units from
    /// come from the `systemctl` stand-in's answer, as they do on a host.
    #[cfg(test)]
    fn system_under_root(root: &Path) -> Self {
        Self {
            dir: root.join(SYSTEMD_SYSTEM_DIR.trim_start_matches('/')),
            manager_path: None,
            fallback: None,
        }
    }

    /// The directories the manager for `scope` loads units from, in its own
    /// lookup order, or `None` when it gave no list. A user manager was asked
    /// when the placement resolved ([`UnitPlacement::resolve`]); the system
    /// manager is asked now (`systemctl show --property=UnitPath`), since it
    /// alone knows its control, transient, attached and generator directories
    /// and any search path `SYSTEMD_UNIT_PATH` replaced.
    fn unit_search_path(&self, scope: crate::Scope) -> Option<Vec<std::path::PathBuf>> {
        if scope == crate::Scope::User {
            return self.manager_path.clone();
        }
        ask_manager_unit_path(crate::Scope::System, MANAGER_QUERY_TIMEOUT)
            .inspect_err(|why| {
                tracing::debug!("daemon: the systemd manager gave no unit path: {why}");
            })
            .ok()
    }

    /// Whether a `cfgd.service` is still in some directory the manager for
    /// `scope` loads units from ([`UnitPlacement::unit_search_path`]): the
    /// unit the manager loads after its next reload, which no uninstall of
    /// cfgd's may stop. A `cfgd.service` that is a symlink resolving to
    /// `/dev/null` is a mask (`systemctl mask`), which loads no unit, and does
    /// not count. A manager that gives no list cannot say the unit is gone,
    /// so the unit counts as remaining.
    fn unit_remains_on_the_search_path(&self, scope: crate::Scope) -> bool {
        let Some(dirs) = self.unit_search_path(scope) else {
            return true;
        };
        dirs.iter().any(|dir| {
            let candidate = dir.join(UNIT_FILE_NAME);
            std::fs::symlink_metadata(&candidate).is_ok() && !is_mask(&candidate)
        })
    }

    /// The directory the unit goes in, as a display slot spells it.
    fn shown_dir(&self) -> String {
        crate::fold_home_in_text(&self.dir.display_posix())
    }

    /// The line an install reports when the manager did not place the unit:
    /// `Info` naming the directory and the reason, or `Warn` when the manager
    /// answered a path that names neither `~/.config/systemd/user` nor
    /// `~/.local/share/systemd/user`, saying that it will not load the unit
    /// and how to list the directories it does load. A unit placed there is never started (see
    /// [`UnitPlacement::manager_loads_unit`]).
    pub(crate) fn install_note(&self) -> Option<super::ServiceNote> {
        let placed = format!("Placed the user unit in {}", self.shown_dir());
        match self.fallback.as_ref()? {
            Fallback::Unasked(reason) => {
                Some(super::ServiceNote::new(Role::Info, placed).detail(could_not_say(reason)))
            }
            Fallback::NoConfigurationDirectory if self.manager_loads_from(&self.dir) => Some(
                super::ServiceNote::new(Role::Info, placed).detail(
                    "the systemd user manager's unit path names no per-user configuration directory first, and this is the first of ~/.config/systemd/user and ~/.local/share/systemd/user on it",
                ),
            ),
            Fallback::NoConfigurationDirectory => Some(
                super::ServiceNote::new(
                    Role::Warn,
                    format!("{placed}, which the systemd user manager will not load"),
                )
                .detail(
                    "its unit path names no per-user configuration directory first and names neither ~/.config/systemd/user nor ~/.local/share/systemd/user, so the daemon was not started",
                )
                .hint(
                    crate::output::HintCommands::new(
                        "List the directories the systemd user manager loads units from with:",
                        ["systemctl --user show -p UnitPath"],
                    )
                    .ungated(),
                ),
            ),
        }
    }

    /// Whether the manager loads the unit this placement names: true for the
    /// system scope, off Linux and when the user manager could not be asked
    /// (nothing says it does not), and otherwise only when the directory is
    /// on the search path the manager answered.
    pub(crate) fn manager_loads_unit(&self) -> bool {
        self.manager_path.is_none() || self.manager_loads_from(&self.dir)
    }

    /// The line an uninstall reports, only when it explains a result the
    /// reader could not otherwise account for: nothing was removed while the
    /// manager could not be asked, so the one directory looked in is named.
    /// An uninstall that removed a unit, or that the manager answered, says
    /// nothing more.
    pub(crate) fn uninstall_note(&self, removed: bool) -> Option<super::ServiceNote> {
        match self.fallback.as_ref()? {
            Fallback::Unasked(reason) if !removed => Some(
                super::ServiceNote::new(
                    Role::Info,
                    format!("Looked for the user unit only in {}", self.shown_dir()),
                )
                .detail(could_not_say(reason)),
            ),
            _ => None,
        }
    }

    /// The unit file itself.
    pub(crate) fn unit_file(&self) -> std::path::PathBuf {
        self.dir.join(UNIT_FILE_NAME)
    }

    /// Whether `path` names a `cfgd.service` cfgd writes at `scope`: this
    /// placement's unit and, for a user unit, one in either home unit
    /// directory ([`user_unit_home_dirs`]) or in the per-user configuration
    /// directory the manager's answer names ([`persistent_user_unit_dir`]),
    /// compared through [`names_the_same_unit`], since `spellings` (one file,
    /// spelled one or more ways) may go through a symlink the candidates do
    /// not, or the reverse.
    fn writes_unit_at(&self, scope: crate::Scope, spellings: &[std::path::PathBuf]) -> bool {
        let mut units = vec![self.unit_file()];
        if scope == crate::Scope::User {
            if let Some(dir) = self
                .manager_path
                .as_deref()
                .and_then(persistent_user_unit_dir)
            {
                units.push(dir.join(UNIT_FILE_NAME));
            }
            // home-optional-ok: with no home there is no home directory cfgd writes a unit to
            if let Ok(home) = crate::home_dir() {
                units.extend(
                    user_unit_home_dirs(&home)
                        .into_iter()
                        .map(|dir| dir.join(UNIT_FILE_NAME)),
                );
            }
        }
        units
            .iter()
            .any(|unit| names_the_same_unit(unit, spellings))
    }

    /// Refuse an install while `cfgd.service` is masked, before any file is
    /// written: the unit cfgd writes would replace a mask in its own place
    /// (the atomic rename takes the symlink's place), and one written to a
    /// directory the manager searches ahead of a mask elsewhere on its path
    /// (`mask --runtime`, `~/.local/share/systemd/user`) would override it.
    /// Either way a service an administrator turned off would run again.
    ///
    /// When the manager can be asked ([`UnitPlacement::ask_unit_state`]), its
    /// answer decides: `LoadState=masked` refuses. The mask file named is the
    /// `FragmentPath` the manager reports only when that is a `cfgd.service`
    /// that is a mask ([`is_mask`]); systemd 245 and older report
    /// `FragmentPath=/dev/null` for a masked unit, and a path naming any other
    /// file is no mask anyone could delete. Otherwise the mask is looked for
    /// in every directory the placement knows of
    /// ([`UnitPlacement::mask_in_a_known_dir`]), and when none holds one the
    /// refusal names no file and points at `systemctl [--user] status
    /// cfgd.service`. A mask in the placement's own file refuses whatever the
    /// manager answered. When the manager cannot be asked, the known
    /// directories are looked in instead.
    fn refuse_a_mask(
        &self,
        scope: crate::Scope,
        held: Option<UnitState>,
    ) -> std::result::Result<(), DaemonError> {
        // Outer `None`: not masked. Inner `None`: masked, no mask file located.
        let mask: Option<Option<std::path::PathBuf>> = match held {
            Some(state) if state.load_state == "masked" => Some(
                Some(state.fragment_path)
                    .filter(|path| {
                        path.file_name() == Some(std::ffi::OsStr::new(UNIT_FILE_NAME))
                            && is_mask(path)
                    })
                    .or_else(|| self.mask_in_a_known_dir(scope)),
            ),
            Some(_) => Some(self.unit_file())
                .filter(|unit| is_mask(unit))
                .map(Some),
            None => self.mask_in_a_known_dir(scope).map(Some),
        };
        match mask {
            None => Ok(()),
            Some(Some(mask)) => {
                let path = mask.display().to_string(); // native-ok: a human-facing error
                Err(DaemonError::ServiceMasked {
                    remedy: self.mask_remedy(scope, &mask, &path),
                    path: Some(path),
                })
            }
            Some(None) => {
                let user = user_flag(scope);
                Err(DaemonError::ServiceMasked {
                    path: None,
                    remedy: format!(
                        "`systemctl{user} status {UNIT_FILE_NAME}` shows where the mask is"
                    ),
                })
            }
        }
    }

    /// The first `cfgd.service` that is a mask ([`is_mask`]) in a directory
    /// this placement knows of: its own and, at user scope, every directory
    /// on the manager's search path when it answered one and both home unit
    /// directories ([`user_unit_home_dirs`]).
    fn mask_in_a_known_dir(&self, scope: crate::Scope) -> Option<std::path::PathBuf> {
        let mut dirs = vec![self.dir.clone()];
        if scope == crate::Scope::User {
            dirs.extend(self.manager_path.iter().flatten().cloned());
            // home-optional-ok: with no home there is no home directory to hold a mask
            if let Ok(home) = crate::home_dir() {
                dirs.extend(user_unit_home_dirs(&home));
            }
        }
        dirs.iter()
            .map(|dir| dir.join(UNIT_FILE_NAME))
            .find(|unit| is_mask(unit))
    }

    /// What the manager for `scope` holds for `cfgd.service`
    /// ([`systemd_unit_state_argv`]), or `None` when it cannot be asked or
    /// does not answer: no `systemctl`, a user manager that gave no unit
    /// path when the placement resolved, a host not booted with systemd at
    /// system scope, or a question that failed or timed out.
    fn ask_unit_state(&self, scope: crate::Scope) -> Option<UnitState> {
        let reachable = match scope {
            crate::Scope::User => self.manager_path.is_some(),
            crate::Scope::System => system_manager_running(),
        };
        if !reachable
            || super::manager_withheld_under_test(crate::SYSTEMCTL_BIN_ENV)
            || !crate::systemctl_available()
        {
            return None;
        }
        query_unit_state(scope)
    }

    /// The clause that says how to remove the mask at `mask` (`shown` is how
    /// the sentence spells its path). `systemctl [--user] unmask` removes a
    /// mask only from the configuration directory it acts on, and
    /// `unmask --runtime` only from the runtime directory; systemd measured
    /// leaving a mask in `~/.local/share/systemd/user` and in
    /// `$XDG_RUNTIME_DIR/systemd/user` after a plain `unmask`. A mask anywhere
    /// else is removed by deleting the file.
    fn mask_remedy(&self, scope: crate::Scope, mask: &Path, shown: &str) -> String {
        let user = user_flag(scope);
        let (config, runtime) = self.unmask_dirs(scope);
        let in_dir = |dir: Option<std::path::PathBuf>| {
            dir.zip(mask.parent())
                .is_some_and(|(dir, parent)| crate::names_the_same_path(&dir, parent))
        };
        if in_dir(config) {
            format!("`systemctl{user} unmask {UNIT_FILE_NAME}` removes it")
        } else if in_dir(runtime) {
            format!("`systemctl{user} unmask --runtime {UNIT_FILE_NAME}` removes it")
        } else {
            format!("delete {shown} to remove it")
        }
    }

    /// The configuration and runtime directories `systemctl [--user] unmask`
    /// and `unmask --runtime` act on at `scope`. At system scope those are
    /// `/etc/systemd/system` and `/run/systemd/system`. At user scope they are
    /// read off the manager's search path: [`persistent_user_unit_dir`] of it,
    /// and the `user` directory beside its `transient` one
    /// ([`user_runtime_unit_dir`]); a manager that gave no path names neither.
    fn unmask_dirs(
        &self,
        scope: crate::Scope,
    ) -> (Option<std::path::PathBuf>, Option<std::path::PathBuf>) {
        if scope == crate::Scope::System {
            return (
                Some(self.dir.clone()),
                Some(systemd_run_root().join("systemd/system")),
            );
        }
        let path = self.manager_path.as_deref();
        (
            path.and_then(persistent_user_unit_dir)
                .map(Path::to_path_buf),
            path.and_then(user_runtime_unit_dir),
        )
    }

    /// Whether the manager loads units from `dir`.
    fn manager_loads_from(&self, dir: &Path) -> bool {
        self.manager_path
            .iter()
            .flatten()
            .any(|entry| crate::names_the_same_path(entry, dir))
    }

    /// Remove a unit an earlier cfgd wrote under `~/.config/systemd/user` when
    /// the manager answered and does not load units from there, adding the
    /// lines that report it to `notes`.
    ///
    /// Earlier releases always wrote the user unit at the home location. A copy
    /// there is removed only when every one of these holds: it is not the unit
    /// this placement names, the manager's search path does not hold that
    /// directory, the file is a regular file and its bytes are exactly the unit
    /// cfgd renders for the arguments its `ExecStart=` line carries
    /// ([`is_cfgd_written_unit`]). With it goes the
    /// `default.target.wants/cfgd.service` link `enable` left beside it; a
    /// `cfgd.service.d/` drop-in directory is somebody's configuration and
    /// stays, named in the note. A mask there ([`is_mask`]) masks nothing,
    /// since the manager does not load the directory; it is left in place on
    /// an Info line saying to delete it. Any other symlink, or a file that
    /// differs from that render, is kept, named on a Warn line. Every failure
    /// is a Warn line and the verb goes on.
    pub(crate) fn retire_unit_off_the_manager_path(
        &self,
        notes: &mut Vec<super::ServiceNote>,
    ) -> bool {
        self.retire_with(notes, |path| std::fs::remove_file(path))
    }

    fn retire_with(
        &self,
        notes: &mut Vec<super::ServiceNote>,
        remove: impl Fn(&Path) -> std::io::Result<()>,
    ) -> bool {
        if self.manager_path.is_none() {
            return false;
        }
        // home-optional-ok: with no home there is no home location to hold an earlier unit
        let Ok(home) = crate::home_dir() else {
            return false;
        };
        let old_dir = home.join(SYSTEMD_USER_DIR);
        let old_unit = old_dir.join(UNIT_FILE_NAME);
        let Ok(meta) = std::fs::symlink_metadata(&old_unit) else {
            return false;
        };
        if crate::names_the_same_path(&old_unit, &self.unit_file())
            || self.manager_loads_from(&old_dir)
        {
            return false;
        }
        let shown = crate::fold_home_in_text(&old_unit.display_posix());
        if is_mask(&old_unit) {
            let remedy = self.mask_remedy(crate::Scope::User, &old_unit, &shown);
            notes.push(
                super::ServiceNote::new(Role::Info, format!("Left the mask {shown} in place"))
                    .detail(format!(
                        "the systemd user manager does not load it, so it masks nothing; {remedy}"
                    )),
            );
            return false;
        }
        let warn = |subject: String| super::ServiceNote::new(Role::Warn, subject);
        match kept_because(&old_unit, &meta) {
            Some(why @ KEPT_SYMLINK) => {
                notes.push(warn(format!("Left {shown} in place: {why}")));
                return false;
            }
            Some(why) => {
                notes.push(warn(format!(
                    "Left {shown} in place: {why}, and the systemd user manager does not load it"
                )));
                return false;
            }
            None => {}
        }
        if let Err(e) = remove(&old_unit) {
            notes.push(warn(format!(
                "Could not remove the earlier unit {shown}: {e}"
            )));
            return false;
        }
        log_unit_removed(&old_unit);
        let wants = old_dir.join("default.target.wants").join(UNIT_FILE_NAME);
        if std::fs::symlink_metadata(&wants).is_ok_and(|m| m.file_type().is_symlink())
            && let Err(e) = remove(&wants)
        {
            notes.push(warn(format!(
                "Could not remove {}: {e}",
                crate::fold_home_in_text(&wants.display_posix())
            )));
        }
        let drop_in = old_dir.join(format!("{UNIT_FILE_NAME}.d"));
        let kept = if drop_in.is_dir() {
            format!(
                "; {} was left in place",
                crate::fold_home_in_text(&drop_in.display_posix())
            )
        } else {
            String::new()
        };
        notes.push(super::ServiceNote::new(
            Role::Info,
            format!("Removed the earlier unit {shown}, which the systemd user manager does not load{kept}"),
        ));
        true
    }

    /// Remove a cfgd-written `cfgd.service` from whichever of the two home
    /// unit directories ([`user_unit_home_dirs`]) is not this placement's, when
    /// the manager loads that directory, adding the lines that report it to
    /// `notes`. Answers whether one was removed.
    ///
    /// Earlier releases placed the user unit by a looser rule, so a copy can
    /// sit in the home's configuration directory while this placement names
    /// its data directory, or the reverse. Left there, the next
    /// `daemon-reload` loads it again, still enabled. It is removed only when
    /// it is a regular file holding exactly a unit cfgd renders; anything else
    /// is kept and named on a Warn line. Its enablement link dangles once it is
    /// gone, and [`UnitPlacement::remove_dangling_wants_links`] removes that.
    /// A mask there ([`is_mask`]) is an administrator's: it is left untouched,
    /// on an Info line saying so.
    pub(crate) fn retire_loaded_home_copies(&self, notes: &mut Vec<super::ServiceNote>) -> bool {
        // home-optional-ok: with no home there is no home directory to hold a copy
        let Ok(home) = crate::home_dir() else {
            return false;
        };
        let mut removed = false;
        for dir in user_unit_home_dirs(&home) {
            if crate::names_the_same_path(&dir, &self.dir) || !self.manager_loads_from(&dir) {
                continue;
            }
            let copy = dir.join(UNIT_FILE_NAME);
            let Ok(meta) = std::fs::symlink_metadata(&copy) else {
                continue;
            };
            let shown = crate::fold_home_in_text(&copy.display_posix());
            if is_mask(&copy) {
                let remedy = self.mask_remedy(crate::Scope::User, &copy, &shown);
                notes.push(mask_left_note(&shown, &remedy));
                continue;
            }
            if let Some(why) = kept_because(&copy, &meta) {
                notes.push(super::ServiceNote::new(
                    Role::Warn,
                    format!("Left {shown} in place: {why}, and the systemd user manager loads it"),
                ));
                continue;
            }
            if let Err(e) = std::fs::remove_file(&copy) {
                notes.push(super::ServiceNote::new(
                    Role::Warn,
                    format!("Could not remove the second copy {shown}: {e}"),
                ));
                continue;
            }
            log_unit_removed(&copy);
            notes.push(super::ServiceNote::new(
                Role::Info,
                format!(
                    "Removed {shown}, a second copy of the unit the systemd user manager loads"
                ),
            ));
            removed = true;
        }
        removed
    }

    /// Remove each dangling `cfgd.service` enablement link
    /// (`default.target.wants/` for a user unit, `multi-user.target.wants/` for
    /// a system unit) in the directories `systemctl enable` writes it to: this
    /// placement's directory and, for a user unit, the manager's configuration
    /// directory (the one its answer names first, else
    /// `~/.config/systemd/user`). A link whose target still exists stays, and
    /// so does one whose target cannot be looked at for any reason but its
    /// absence (a permission refused, a loop of links): only a target that is
    /// not there makes a link dangle. A wants directory, or the unit directory
    /// above it, that is itself a symlink is followed only when it resolves
    /// inside a directory cfgd writes units to (this placement's, or the
    /// manager's configuration directory), so a link planted to reach another
    /// directory is never acted on. A dangling link is cfgd's to remove only
    /// when it names a unit file cfgd writes ([`UnitPlacement::writes_unit_at`]),
    /// a relative target read against the wants directory as the kernel reads
    /// it, through any symlink on the way: one naming another
    /// file (a packaged unit, somebody's own) is kept and not counted. Answers
    /// whether one was removed.
    pub(crate) fn remove_dangling_wants_links(
        &self,
        scope: crate::Scope,
        notes: &mut Vec<super::ServiceNote>,
    ) -> bool {
        let wants = if scope == crate::Scope::System {
            "multi-user.target.wants"
        } else {
            "default.target.wants"
        };
        let mut writes = vec![self.dir.clone()];
        let mut dirs = vec![self.dir.clone()];
        if scope == crate::Scope::User {
            if let Some(dir) = self
                .manager_path
                .as_deref()
                .and_then(persistent_user_unit_dir)
            {
                writes.push(dir.to_path_buf());
                dirs.push(dir.to_path_buf());
            }
            // home-optional-ok: with no home there is no home directory to hold a link
            if let Ok(home) = crate::home_dir() {
                dirs.push(home.join(SYSTEMD_USER_DIR));
            }
        }
        let roots: Vec<std::path::PathBuf> = writes
            .iter()
            .filter_map(|dir| std::fs::canonicalize(dir).ok())
            .collect();
        let mut seen: Vec<std::path::PathBuf> = Vec::new();
        let mut removed = false;
        for dir in dirs {
            if seen
                .iter()
                .any(|done| crate::names_the_same_path(done, &dir))
            {
                continue;
            }
            let wants_dir = dir.join(wants);
            let link = wants_dir.join(UNIT_FILE_NAME);
            seen.push(dir.clone());
            if [&dir, &wants_dir]
                .iter()
                .any(|step| symlink_leads_outside(step, &roots))
            {
                continue;
            }
            let dangling = std::fs::symlink_metadata(&link)
                .is_ok_and(|m| m.file_type().is_symlink())
                && std::fs::metadata(&link)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
            if !dangling {
                continue;
            }
            let Ok(target) = std::fs::read_link(&link) else {
                continue;
            };
            if !self.writes_unit_at(scope, &link_target_spellings(&wants_dir, &target)) {
                continue;
            }
            let shown = crate::fold_home_in_text(&link.display_posix());
            match std::fs::remove_file(&link) {
                Ok(()) => {
                    notes.push(super::ServiceNote::new(
                        Role::Info,
                        format!("Removed the dangling link {shown}"),
                    ));
                    removed = true;
                }
                Err(e) => notes.push(super::ServiceNote::new(
                    Role::Warn,
                    format!("Could not remove the dangling link {shown}: {e}"),
                )),
            }
        }
        removed
    }
}

/// Whether the `cfgd.service` at `unit` is a mask: a symlink resolving to
/// `/dev/null`, as `systemctl mask` writes it, or an empty file, which
/// systemd.unit(5) loads as masked too.
fn is_mask(unit: &Path) -> bool {
    let link = std::fs::symlink_metadata(unit).is_ok_and(|m| m.file_type().is_symlink());
    (link && std::fs::canonicalize(unit).is_ok_and(|real| real == Path::new("/dev/null")))
        || std::fs::metadata(unit).is_ok_and(|m| m.is_file() && m.len() == 0)
}

/// The line a verb reports for a mask ([`is_mask`]) it left where a unit
/// could be (`shown` is its display spelling, `remedy` the clause
/// [`UnitPlacement::mask_remedy`] words): a mask is an administrator's
/// decision, which cfgd neither writes nor removes.
fn mask_left_note(shown: &str, remedy: &str) -> super::ServiceNote {
    super::ServiceNote::new(Role::Info, format!("Left the mask {shown} in place"))
        .detail(format!("cfgd never writes a mask; {remedy}"))
}

/// The user manager's runtime unit directory as its search path spells it:
/// the `user` directory beside the `transient` one
/// (`$XDG_RUNTIME_DIR/systemd/transient` and `$XDG_RUNTIME_DIR/systemd/user`
/// in systemd.unit(5)), when the path lists it. `None` for a path naming no
/// `transient` directory, as one `SYSTEMD_UNIT_PATH` replaced may.
fn user_runtime_unit_dir(unit_path: &[std::path::PathBuf]) -> Option<std::path::PathBuf> {
    let runtime = unit_path
        .iter()
        .find(|entry| entry.file_name().is_some_and(|name| name == "transient"))?
        .parent()?
        .join("user");
    unit_path
        .iter()
        .any(|entry| crate::names_the_same_path(entry, &runtime))
        .then_some(runtime)
}

/// Whether `unit` and any of `spellings` (one file, spelled one or more
/// ways) name the same file: the same file name in the same directory, each
/// directory resolved through its symlinks. A unit that is gone still has a
/// directory that exists, and systemd reports a `FragmentPath` spelled
/// through whatever symlinks its manager saw (a home under `/home` reached as
/// `/var/home`, a temp dir under `/var` reached as `/private/var`), so the
/// files themselves cannot be compared. Only when no spelling's directory and
/// `unit`'s can both be resolved is the first spelling compared as
/// [`crate::names_the_same_path`] compares them.
fn names_the_same_unit(unit: &Path, spellings: &[std::path::PathBuf]) -> bool {
    let real_dir = |path: &Path| {
        path.parent()
            .and_then(|dir| std::fs::canonicalize(dir).ok())
    };
    let Some(unit_dir) = real_dir(unit) else {
        return spellings
            .first()
            .is_some_and(|first| crate::names_the_same_path(unit, first));
    };
    let mut resolved = false;
    for spelling in spellings {
        if let Some(dir) = real_dir(spelling) {
            resolved = true;
            if unit.file_name().is_some()
                && unit.file_name() == spelling.file_name()
                && dir == unit_dir
            {
                return true;
            }
        }
    }
    !resolved
        && spellings
            .first()
            .is_some_and(|first| crate::names_the_same_path(unit, first))
}

/// The spellings of where the link at `wants_dir/<name>` points, given its
/// `target`: joined onto the wants directory as written, then onto the wants
/// directory's real path, which is where the kernel reads a relative target
/// from. An absolute target is the one spelling both joins give.
fn link_target_spellings(wants_dir: &Path, target: &Path) -> Vec<std::path::PathBuf> {
    let mut spellings = vec![wants_dir.join(target)];
    if let Ok(real) = std::fs::canonicalize(wants_dir) {
        let joined = real.join(target);
        if joined != spellings[0] {
            spellings.push(joined);
        }
    }
    spellings
}

/// Whether `path` is a symlink that does not resolve inside one of `roots`
/// (each already resolved). A path that is no symlink, or that is missing,
/// leads nowhere; a symlink that cannot be resolved leads outside.
fn symlink_leads_outside(path: &Path, roots: &[std::path::PathBuf]) -> bool {
    if !std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return false;
    }
    match std::fs::canonicalize(path) {
        Ok(real) => !roots.iter().any(|root| real.starts_with(root)),
        Err(_) => true,
    }
}

/// Why [`kept_because`] keeps a symlink.
const KEPT_SYMLINK: &str = "it is a symlink, which cfgd never writes";

fn log_unit_removed(unit: &Path) {
    tracing::info!("daemon: removed systemd service at {}", unit.posix());
}

/// Why the `cfgd.service` at `unit` (whose own metadata is `meta`) is kept,
/// or `None` when it is a regular file holding exactly a
/// unit cfgd renders ([`is_cfgd_written_unit`]).
fn kept_because(unit: &Path, meta: &std::fs::Metadata) -> Option<&'static str> {
    if meta.file_type().is_symlink() {
        return Some(KEPT_SYMLINK);
    }
    let ours =
        meta.is_file() && std::fs::read_to_string(unit).is_ok_and(|t| is_cfgd_written_unit(&t));
    (!ours).then_some("it differs from the unit cfgd writes")
}

/// The directory the user's systemd manager loads per-user configuration units
/// from, picked out of its unit search path by position.
///
/// The manager's search path runs in lookup order (systemd.unit(5), "User Unit
/// Search Path"): the `user.control`, `transient` and `generator.early`
/// directories first, then the user's configuration directory
/// (`$XDG_CONFIG_HOME/systemd/user` in the manager's own environment, else
/// `~/.config/systemd/user`), then `$XDG_CONFIG_DIRS`, `/etc`, `/run`, the
/// generator directory and the data directories. The answer is the first entry
/// whose last component is none of `user.control`, `transient`,
/// `generator.early` and `generator`, provided it is absolute and its last two
/// components are `systemd/user`. `None` otherwise: a manager whose search path
/// `SYSTEMD_UNIT_PATH` replaced names no configuration directory at that
/// position, and [`home_user_unit_dir`] is the rule for that path.
pub(crate) fn persistent_user_unit_dir(unit_path: &[std::path::PathBuf]) -> Option<&Path> {
    const LEADING: [&str; 4] = ["user.control", "transient", "generator.early", "generator"];
    let entry = unit_path.iter().find(|entry| {
        !entry
            .file_name()
            .is_some_and(|name| LEADING.iter().any(|leading| name == *leading))
    })?;
    (entry.is_absolute() && entry.ends_with("systemd/user")).then_some(entry.as_path())
}

/// The directory a user unit goes in when the manager's search path names no
/// per-user configuration directory first: the first entry that names the same
/// directory as `<home>/.config/systemd/user` or
/// `<home>/.local/share/systemd/user` ([`user_unit_home_dirs`]), compared with
/// [`crate::names_the_same_path`].
///
/// Those two are the user manager's per-user configuration and data
/// directories as systemd.unit(5) lists them for a manager whose environment
/// sets neither `XDG_CONFIG_HOME` nor `XDG_DATA_HOME`. Every other entry is
/// shared by every user (`/etc`, `/usr`, `/run`, `$XDG_CONFIG_DIRS`,
/// `$XDG_DATA_DIRS`), cleared at logout (`$XDG_RUNTIME_DIR`), the manager's own
/// (`user.control`, `transient`, the generator directories), or, under the
/// home, somebody else's: a flatpak export or a read-only nix profile can end
/// in `systemd/user` too. The manager's own `XDG_CONFIG_HOME` or
/// `XDG_DATA_HOME` spelling cannot be read off this answer: a search path
/// `SYSTEMD_UNIT_PATH` replaced lists whatever directories it was given, in
/// that order, so no position in it names either one. `None` when the path
/// lists neither directory.
pub(crate) fn home_user_unit_dir<'a>(
    unit_path: &'a [std::path::PathBuf],
    home: &Path,
) -> Option<&'a Path> {
    let candidates = user_unit_home_dirs(home);
    unit_path
        .iter()
        .find(|entry| {
            candidates
                .iter()
                .any(|dir| crate::names_the_same_path(entry, dir))
        })
        .map(std::path::PathBuf::as_path)
}

/// The user manager's per-user configuration and data unit directories under
/// `home`, for a manager whose environment sets neither `XDG_CONFIG_HOME` nor
/// `XDG_DATA_HOME`: `<home>/.config/systemd/user`, then
/// `<home>/.local/share/systemd/user`.
pub(crate) fn user_unit_home_dirs(home: &Path) -> [std::path::PathBuf; 2] {
    [
        home.join(SYSTEMD_USER_DIR),
        home.join(SYSTEMD_USER_DATA_DIR),
    ]
}

/// The user manager's per-user data unit directory, relative to the home.
const SYSTEMD_USER_DATA_DIR: &str = ".local/share/systemd/user";

/// Split the manager's `UnitPath=<entries>` answer into its entries, or `None`
/// when the answer is not in the form `systemctl show` writes.
///
/// `systemctl show` joins a list property with single spaces. From systemd 246
/// on it writes an entry holding a space, a control character or a shell
/// metacharacter inside double quotes, with `\"`, `\\`, `` \` `` and `\$`
/// escaped by a backslash and control characters as C escapes (`\t`, `\n`,
/// `\001`); every other entry is written as it is (`bus_print_property`
/// passes each entry through `shell_maybe_quote` since systemd commit
/// 241c4b6adae3, "systemctl: show Environment entries with whitespace", first
/// released in v246). systemd 245 and older quote nothing: an entry holding a
/// space or a newline is printed as the literal `[unprintable]`, which this
/// parser returns as an
/// entry and [`read_unit_path_answer`] reads as an answer the manager could not
/// give. The property is read with its name because `--value`, which drops it,
/// arrived in systemd 230, and an older `systemctl` refuses the flag.
pub(crate) fn parse_unit_path(answer: &[u8]) -> Option<Vec<std::path::PathBuf>> {
    use std::os::unix::ffi::OsStringExt;
    let value = answer
        .split(|b| *b == b'\n')
        .find_map(|line| line.strip_prefix(b"UnitPath="))
        .unwrap_or_default();
    Some(
        split_show_list(value)?
            .into_iter()
            .map(|entry| std::path::PathBuf::from(std::ffi::OsString::from_vec(entry)))
            .collect(),
    )
}

/// The entries of one `systemctl show` list value, unquoted.
fn split_show_list(value: &[u8]) -> Option<Vec<Vec<u8>>> {
    let mut entries = Vec::new();
    let mut rest = value;
    loop {
        while let [b' ', tail @ ..] = rest {
            rest = tail;
        }
        let Some((&first, tail)) = rest.split_first() else {
            return Some(entries);
        };
        if first != b'"' {
            let end = rest.iter().position(|b| *b == b' ').unwrap_or(rest.len());
            entries.push(rest[..end].to_vec());
            rest = &rest[end..];
            continue;
        }
        let mut entry = Vec::new();
        let mut at = tail;
        loop {
            match at {
                [] => return None,
                [b'"', after @ ..] => {
                    if !matches!(after, [] | [b' ', ..]) {
                        return None;
                    }
                    rest = after;
                    break;
                }
                [b'\\', escaped @ ..] => {
                    let (byte, after) = unescape(escaped)?;
                    entry.push(byte);
                    at = after;
                }
                [byte, after @ ..] => {
                    entry.push(*byte);
                    at = after;
                }
            }
        }
        entries.push(entry);
    }
}

/// One escape after a backslash inside a quoted `systemctl show` entry, and
/// what follows it.
fn unescape(escaped: &[u8]) -> Option<(u8, &[u8])> {
    let (&first, after) = escaped.split_first()?;
    let byte = match first {
        b'a' => 0x07,
        b'b' => 0x08,
        b'f' => 0x0c,
        b'n' => b'\n',
        b'r' => b'\r',
        b't' => b'\t',
        b'v' => 0x0b,
        b'0'..=b'7' => {
            let digits = escaped.get(..3)?;
            if !digits.iter().all(|d| (b'0'..=b'7').contains(d)) {
                return None;
            }
            let value = digits
                .iter()
                .fold(0u16, |acc, d| acc * 8 + u16::from(d - b'0'));
            return Some((u8::try_from(value).ok()?, &escaped[3..]));
        }
        other => other,
    };
    Some((byte, after))
}

/// What systemd 245 and older print in place of a list entry holding a space
/// or a newline.
const UNPRINTABLE_ENTRY: &str = "[unprintable]";

/// The manager's search path out of what `systemctl [--user] show
/// --property=UnitPath` printed, or why it does not say where units load from:
/// an answer [`parse_unit_path`] cannot read, an empty path, or one holding an
/// entry systemd 245 and older could not print (an entry is withheld, so no
/// position in what remains can be trusted).
pub(crate) fn read_unit_path_answer(
    stdout: &[u8],
) -> std::result::Result<Vec<std::path::PathBuf>, String> {
    let entries = parse_unit_path(stdout)
        .ok_or_else(|| "it printed a unit path cfgd cannot read".to_string())?;
    if entries.is_empty() {
        return Err("it reported an empty unit path".to_string());
    }
    if entries.iter().any(|e| e.as_os_str() == UNPRINTABLE_ENTRY) {
        return Err(format!(
            "its systemctl printed an entry of the unit path as {UNPRINTABLE_ENTRY}, as systemd 245 and older do for a directory holding a space"
        ));
    }
    Ok(entries)
}

/// The unit search path of the manager for `scope`, or why it could not be
/// read.
#[cfg(unix)]
fn ask_manager_unit_path(
    scope: crate::Scope,
    timeout: std::time::Duration,
) -> std::result::Result<Vec<std::path::PathBuf>, String> {
    refuse_unseamed_manager_query();
    if !crate::systemctl_available() {
        return Err("systemctl not found".to_string());
    }
    let mut cmd = crate::systemctl_cmd();
    if scope == crate::Scope::System {
        cmd.args(["show", "--property=UnitPath"]);
        return unit_path_from(&mut cmd, timeout);
    }
    cmd.args(["--user", "show", "--property=UnitPath"]);
    match user_bus_runtime_dir() {
        RuntimeDirPlan::AlreadySet => {
            // home-env-ok: the user bus systemctl --user inherits
            crate::pass_dir_env_overlay(&mut cmd, &["XDG_RUNTIME_DIR"]);
        }
        RuntimeDirPlan::Derived(dir) => {
            // home-env-ok: the user bus handed to systemctl --user, derived as systemd does
            cmd.env("XDG_RUNTIME_DIR", dir);
        }
        RuntimeDirPlan::Missing => return Err("no user session bus".to_string()),
    }
    unit_path_from(&mut cmd, timeout)
}

/// Run the built `UnitPath` question and read its answer.
#[cfg(unix)]
fn unit_path_from(
    cmd: &mut std::process::Command,
    timeout: std::time::Duration,
) -> std::result::Result<Vec<std::path::PathBuf>, String> {
    let output = crate::command_output_with_timeout(cmd, timeout)
        .map_err(|e| crate::output::collapse_to_subject_line(&e))?;
    if !output.status.success() {
        return Err(crate::output::collapse_to_subject_line(
            crate::stderr_lossy_trimmed(&output),
        ));
    }
    read_unit_path_answer(&output.stdout)
}

/// Under `cargo test`, asking a real systemd manager is a bug, so it aborts the
/// test: the manager is not a path, so no test home contains it, and only a
/// `systemctl` stand-in keeps the question inside the test.
#[cfg(any(test, feature = "test-helpers"))]
fn refuse_unseamed_manager_query() {
    // A sibling test pins this seam under the PATH lock; the read waits it out.
    let _seam_guard = crate::test_helpers::path_env_read_guard();
    assert!(
        crate::tool_override(crate::SYSTEMCTL_BIN_ENV).is_some(),
        "{} must point at a stand-in before a test asks a systemd manager where it loads units",
        crate::SYSTEMCTL_BIN_ENV
    );
}

#[cfg(not(any(test, feature = "test-helpers")))]
fn refuse_unseamed_manager_query() {}

/// Whether `text` is, byte for byte, a user unit cfgd rendered.
///
/// The `ExecStart=` line is read back into its arguments, which must be the
/// ones cfgd writes in the order it writes them: the binary, `--config`, an
/// optional `--profile`, the optional `--state-dir` / `--runtime-dir` /
/// `--cache-dir`, then `--quiet` (absent from the units of releases before it
/// existed) and `daemon`. The whole file must then equal the user unit cfgd
/// renders around that same line, trailing whitespace aside. A unit somebody
/// edited, beyond the arguments cfgd itself writes, is not one cfgd wrote.
pub(crate) fn is_cfgd_written_unit(text: &str) -> bool {
    let Some(exec_start) = text.lines().find_map(|l| l.strip_prefix("ExecStart=")) else {
        return false;
    };
    let Some(args) = split_exec_start(exec_start) else {
        return false;
    };
    rendered_arguments(&args) && user_unit_body(exec_start) == text.trim_end()
}

/// The arguments of an `ExecStart=` value as [`systemd_quote`] writes them:
/// space-separated tokens, a token holding a space, quote or backslash inside
/// double quotes with `\"` and `\\` escaped.
fn split_exec_start(value: &str) -> Option<Vec<String>> {
    let entries = split_show_list(value.as_bytes())?;
    entries
        .into_iter()
        .map(|e| String::from_utf8(e).ok())
        .collect()
}

/// Whether `args` is an argument list cfgd writes into a user unit.
fn rendered_arguments(args: &[String]) -> bool {
    let mut rest = match args {
        [_binary, flag, _config, rest @ ..] if flag == "--config" => rest,
        _ => return false,
    };
    if let [flag, _, tail @ ..] = rest
        && flag == "--profile"
    {
        rest = tail;
    }
    for dir_flag in ["--state-dir", "--runtime-dir", "--cache-dir"] {
        if let [flag, _, tail @ ..] = rest
            && flag == dir_flag
        {
            rest = tail;
        }
    }
    matches!(rest, [quiet, daemon] if quiet == "--quiet" && daemon == "daemon")
        || matches!(rest, [daemon] if daemon == "daemon")
}

/// Build the `systemctl` argv vectors that reload the unit cache and
/// enable and start the service. `enable --now` starts a stopped service and
/// leaves a running one on the unit it loaded, so a service that was running
/// when the install rewrote its unit (`restart`) is enabled and then
/// restarted. Split out so the command construction is testable without a
/// running systemd bus.
#[cfg(unix)]
pub(crate) fn systemd_start_argv(scope: crate::Scope, restart: bool) -> Vec<Vec<&'static str>> {
    let calls: &[&[&'static str]] = if restart {
        &[
            &["daemon-reload"],
            &["enable", "cfgd.service"],
            &["restart", "cfgd.service"],
        ]
    } else {
        &[&["daemon-reload"], &["enable", "--now", "cfgd.service"]]
    };
    calls
        .iter()
        .map(|call| {
            let user: &[&'static str] = if scope == crate::Scope::User {
                &["--user"]
            } else {
                &[]
            };
            user.iter().chain(call.iter()).copied().collect()
        })
        .collect()
}

/// How `start_systemd_service` should source `XDG_RUNTIME_DIR` for the
/// `systemctl --user` calls. A headless bootstrap (ssh non-login shell, CI,
/// provisioning script) typically has no `XDG_RUNTIME_DIR`, so `systemctl --user`
/// cannot find the user bus; resolving the dir up front lets the caller either
/// self-set it or warn clearly instead of surfacing the cryptic bus error.
#[cfg(unix)]
#[derive(Debug)]
enum RuntimeDirPlan {
    /// `XDG_RUNTIME_DIR` is already set to an existing directory; it is handed
    /// on to `systemctl` as read.
    AlreadySet,
    /// `XDG_RUNTIME_DIR` was absent/invalid but `/run/user/<uid>` exists — set it.
    Derived(std::path::PathBuf),
    /// No usable runtime dir exists; no user session bus is available.
    Missing,
}

/// Decide how to source `XDG_RUNTIME_DIR` for `systemctl --user`. Pure so the
/// decision is unit-testable without touching the real `/run/user` or env:
/// a non-empty `xdg` pointing at an existing dir wins; otherwise the
/// `/run/user/<uid>` `fallback` is used when it exists; otherwise nothing.
#[cfg(unix)]
fn resolve_runtime_dir(xdg: Option<&str>, fallback: &std::path::Path) -> RuntimeDirPlan {
    if let Some(dir) = xdg
        && !dir.is_empty()
        && std::path::Path::new(dir).is_dir()
    {
        return RuntimeDirPlan::AlreadySet;
    }
    if fallback.is_dir() {
        return RuntimeDirPlan::Derived(fallback.to_path_buf());
    }
    RuntimeDirPlan::Missing
}

/// How this process reaches the user bus `systemctl --user` talks to.
#[cfg(unix)]
fn user_bus_runtime_dir() -> RuntimeDirPlan {
    let fallback = user_runtime_root().join(nix::unistd::geteuid().as_raw().to_string());
    // home-env-ok: the user bus systemctl --user reaches, set or derived as systemd does
    let read = crate::dir_env("XDG_RUNTIME_DIR");
    resolve_runtime_dir(read.as_deref(), &fallback)
}

/// The directory systemd-logind creates each user's runtime directory under.
/// Under test a thread can name another one
/// ([`crate::test_helpers::with_user_runtime_root`]), since the host's
/// `/run/user` says whether the host's own session bus exists.
#[cfg(unix)]
fn user_runtime_root() -> std::path::PathBuf {
    #[cfg(any(test, feature = "test-helpers"))]
    if let Some(root) = crate::test_helpers::user_runtime_root_override() {
        return root;
    }
    std::path::PathBuf::from("/run/user")
}

/// Enable and start the just-installed systemd service so the daemon runs
/// immediately rather than only after the next login/boot. Best-effort: when the
/// user has no session systemd (no lingering, no active login session) the
/// enable-now cannot take effect, so the failure is a warning plus an
/// actionable hint in the notes and the calling init flow goes on. A
/// system-scope start on a host not booted with systemd
/// ([`system_manager_running`]) runs no `systemctl` and says so, naming the
/// `systemctl enable` that starts the unit on a later boot under systemd.
///
/// `started` is true when the service was enabled and started, false when it
/// was installed but could not be started now (the caller reports the real
/// state instead of over-claiming `started`). A reinstall over a running
/// service (`restart`) that fails before the restart has stopped it
/// ([`restart_left_the_service_running`]) reports `running_previous`, with
/// the commands that restart it onto the new unit.
#[cfg(unix)]
pub(crate) fn start_systemd_service(scope: crate::Scope, restart: bool) -> super::StartedService {
    let not_started = |notes| super::StartedService {
        started: false,
        refused: false,
        running_previous: false,
        notes,
    };
    if super::manager_withheld_under_test(crate::SYSTEMCTL_BIN_ENV) {
        return not_started(Vec::new());
    }
    if !crate::systemctl_available() {
        let hint_cmd = if scope == crate::Scope::System {
            "systemctl enable --now cfgd.service"
        } else {
            "systemctl --user enable --now cfgd.service"
        };
        return not_started(vec![
            // name-row-ok: the init system's own tool name, which is lowercase
            super::ServiceNote::new(Role::Warn, "systemctl not found")
                .detail(super::INSTALLED_NOT_STARTED)
                .hint(crate::output::HintCommands::unconditional(format!(
                    "Start it later with `{hint_cmd}`"
                ))),
        ]);
    }

    if scope == crate::Scope::System && !system_manager_running() {
        // `systemctl enable` without `--now` writes its links with no manager
        // running, which is what a later boot under systemd starts from.
        return not_started(vec![
            super::ServiceNote::new(Role::Warn, "This host was not booted with systemd")
                .detail(super::INSTALLED_NOT_STARTED)
                .hint(crate::output::HintCommands::unconditional(
                    "Enable it for the next boot under systemd with `systemctl enable cfgd.service`",
                )),
        ]);
    }

    let mut notes = Vec::new();
    // XDG_RUNTIME_DIR resolution is only needed for user-scope systemctl --user.
    let runtime_dir = if scope == crate::Scope::User {
        match user_bus_runtime_dir() {
            // The child inherits it; only a test's overlay needs handing on.
            RuntimeDirPlan::AlreadySet => None,
            RuntimeDirPlan::Derived(dir) => {
                notes.push(
                    super::ServiceNote::new(Role::Info, "XDG_RUNTIME_DIR unset").detail(format!(
                        "using {} for the user service bus",
                        crate::fold_home_in_text(&dir.display_posix())
                    )),
                );
                Some(dir)
            }
            RuntimeDirPlan::Missing => {
                notes.push(
                    super::ServiceNote::new(
                        Role::Warn,
                        "No user session bus (XDG_RUNTIME_DIR unset and /run/user/<uid> absent)",
                    )
                    .detail(super::INSTALLED_NOT_STARTED)
                    .hint(
                        crate::output::HintCommands::new(
                            "Enable lingering so the user service can run without an active login:",
                            ["loginctl enable-linger $USER", "cfgd daemon install"],
                        )
                        .ungated(),
                    ),
                );
                return not_started(notes);
            }
        }
    } else {
        None
    };

    for args in systemd_start_argv(scope, restart) {
        let mut cmd = crate::systemctl_cmd();
        cmd.args(&args);
        match &runtime_dir {
            Some(dir) => {
                // home-env-ok: the user bus handed to systemctl --user, derived above
                cmd.env("XDG_RUNTIME_DIR", dir);
            }
            // home-env-ok: the user bus systemctl --user inherits
            None => crate::pass_dir_env_overlay(&mut cmd, &["XDG_RUNTIME_DIR"]),
        }
        if let Some(failure) = systemctl_failure(&args, &mut cmd) {
            if restart && restart_left_the_service_running(scope, &args) {
                notes.push(super::ServiceNote::new(Role::Warn, failure));
                notes.push(running_previous_note(scope, &args));
                return super::StartedService {
                    started: false,
                    refused: false,
                    running_previous: true,
                    notes,
                };
            }
            if scope == crate::Scope::User {
                notes.push(super::ServiceNote::new(Role::Warn, failure));
                notes.push(super::ServiceNote::new(Role::Warn, LINGER_SESSION_STATE).remedy());
            } else {
                // Running the failed command again would fail the same way,
                // so the remedy is where systemd says why.
                notes.push(
                    super::ServiceNote::new(Role::Warn, failure).hint(
                        crate::output::HintCommands::new(
                            "Find out why with:",
                            [
                                "systemctl status cfgd.service",
                                "journalctl -u cfgd.service",
                            ],
                        )
                        .ungated(),
                    ),
                );
            }
            return not_started(notes);
        }
    }

    notes.push(super::ServiceNote::new(Role::Ok, "Daemon service started"));
    super::StartedService {
        started: true,
        refused: false,
        running_previous: false,
        notes,
    }
}

/// Whether the service the manager was running when a reinstall rewrote its
/// unit still runs after `systemctl <failed>` failed on the way to restarting
/// it. A `daemon-reload` or `enable` that failed came before the restart, so
/// nothing touched the running service. A `restart` that failed may have
/// stopped it and then failed to start the new unit, so the manager is asked:
/// `ActiveState=active` is the old process, since a stopped service whose
/// start failed reads `failed`, `inactive` or `activating` (an auto-restart).
#[cfg(unix)]
fn restart_left_the_service_running(scope: crate::Scope, failed: &[&str]) -> bool {
    !failed.contains(&"restart")
        || query_unit_state(scope).is_some_and(|state| state.active_state == "active")
}

/// The line a systemd reinstall reports when the manager still runs the
/// service it had before the install, after `systemctl <failed>` failed on
/// the way to restarting it. Its hint names, in order, the step that failed
/// and every reinstall step after it ([`systemd_start_argv`]), which is what
/// puts the service on the new unit once the failure above is dealt with: a
/// failed `enable` leaves the unit unenabled for boot, so it is named again.
#[cfg(unix)]
fn running_previous_note(scope: crate::Scope, failed: &[&str]) -> super::ServiceNote {
    let steps = systemd_start_argv(scope, true);
    let from = steps
        .iter()
        .position(|step| step.as_slice() == failed)
        .unwrap_or_default();
    let remaining: Vec<String> = steps[from..]
        .iter()
        .map(|step| {
            std::iter::once("systemctl")
                .chain(step.iter().copied())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    super::ServiceNote::new(
        Role::Warn,
        format!("{UNIT_FILE_NAME} is still running its previous definition"),
    )
    .hint(
        crate::output::HintCommands::new(
            "Restart it onto the new unit once the failure above is fixed:",
            remaining,
        )
        .ungated(),
    )
}

/// Run one `systemctl` invocation, answering the line that reports its
/// failure, or `None` when it succeeded.
#[cfg(unix)]
fn systemctl_failure(args: &[&str], cmd: &mut std::process::Command) -> Option<String> {
    let why = match crate::command_output_with_timeout(cmd, crate::COMMAND_TIMEOUT) {
        Ok(output) if output.status.success() => return None,
        Ok(output) => crate::stderr_lossy_trimmed(&output),
        Err(e) => e.to_string(),
    };
    Some(systemctl_failure_line(args, &why))
}

/// The line reporting that `systemctl <args>` failed with `why`.
#[cfg(unix)]
fn systemctl_failure_line(args: &[&str], why: &str) -> String {
    // name-row-ok: the init system's own tool name, which is lowercase
    format!(
        "systemctl {} failed: {}",
        args.join(" "),
        crate::output::collapse_to_subject_line(why)
    )
}

/// Hand a `systemctl --user` invocation the user bus this process reaches, as
/// [`user_bus_runtime_dir`] settles it: a derived `XDG_RUNTIME_DIR` is set on
/// the child, and an inherited one reaches it as read (a test's overlay
/// included).
#[cfg(unix)]
fn hand_user_bus(cmd: &mut std::process::Command) {
    match user_bus_runtime_dir() {
        RuntimeDirPlan::Derived(dir) => {
            // home-env-ok: the user bus handed to systemctl --user, derived as systemd does
            cmd.env("XDG_RUNTIME_DIR", dir);
        }
        RuntimeDirPlan::AlreadySet | RuntimeDirPlan::Missing => {
            // home-env-ok: the user bus systemctl --user inherits
            crate::pass_dir_env_overlay(cmd, &["XDG_RUNTIME_DIR"]);
        }
    }
}

/// The exit status `systemctl stop` gives for a unit the manager has not
/// loaded: the manager answers `BUS_ERROR_NO_SUCH_UNIT` ("Unit cfgd.service
/// not loaded."), which `systemctl` translates to LSB's "program is not
/// installed".
#[cfg(unix)]
const SYSTEMCTL_EXIT_NOT_LOADED: i32 = 5;

/// Whether a failed `systemctl` stop answered that the manager has no such
/// unit loaded: [`SYSTEMCTL_EXIT_NOT_LOADED`], or the manager's own
/// `Unit cfgd.service not loaded.` naming this unit. A loaded unit whose stop
/// fails answers neither: systemctl exits 1 for a failed job, and its message
/// names the job or the bus, never this unit as not loaded.
#[cfg(unix)]
fn systemctl_found_nothing(output: &std::process::Output, why: &str) -> bool {
    output.status.code() == Some(SYSTEMCTL_EXIT_NOT_LOADED)
        || why.contains(&format!("Unit {UNIT_FILE_NAME} not loaded"))
}

/// Build the `systemctl` argv that stops `cfgd.service` by name, for a unit
/// whose file is gone.
#[cfg(unix)]
pub(crate) fn systemd_orphan_stop_argv(scope: crate::Scope) -> Vec<&'static str> {
    if scope == crate::Scope::System {
        vec!["stop", UNIT_FILE_NAME]
    } else {
        vec!["--user", "stop", UNIT_FILE_NAME]
    }
}

/// Build the `systemctl` argv that asks the manager what it holds for
/// `cfgd.service`: whether it loaded the unit, whether it runs, and the file
/// it loaded the unit from.
#[cfg(unix)]
pub(crate) fn systemd_unit_state_argv(scope: crate::Scope) -> Vec<&'static str> {
    let query = [
        "show",
        "-p",
        "LoadState,ActiveState,FragmentPath",
        UNIT_FILE_NAME,
    ];
    if scope == crate::Scope::System {
        query.to_vec()
    } else {
        std::iter::once("--user").chain(query).collect()
    }
}

/// What the manager answered for `cfgd.service`: the three properties
/// [`systemd_unit_state_argv`] asks for, as `systemctl show` prints them.
#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnitState {
    /// `loaded`, `not-found`, `masked`, `error`, ...
    pub(crate) load_state: String,
    /// `active`, `activating`, `reloading`, `inactive`, `failed`, ...
    pub(crate) active_state: String,
    /// The unit file the manager loaded the unit from; empty when it loaded
    /// it from none.
    pub(crate) fragment_path: std::path::PathBuf,
}

impl UnitState {
    /// Whether the manager is running the service, or starting or reloading
    /// it: a process a rewritten unit reaches only through a restart.
    pub(crate) fn is_running(&self) -> bool {
        matches!(
            self.active_state.as_str(),
            "active" | "activating" | "reloading"
        )
    }
}

/// Read `systemctl show`'s `Key=Value` lines into a [`UnitState`], or `None`
/// when one of the three properties is missing. `FragmentPath` is a string
/// property, which `systemctl show` prints as it is, spaces included.
#[cfg(unix)]
pub(crate) fn parse_unit_state(stdout: &[u8]) -> Option<UnitState> {
    use std::os::unix::ffi::OsStrExt;
    let value = |key: &[u8]| {
        stdout
            .split(|b| *b == b'\n')
            .find_map(|line| line.strip_prefix(key))
    };
    let text = |key: &[u8]| value(key).map(|v| String::from_utf8_lossy(v).trim().to_string());
    Some(UnitState {
        load_state: text(b"LoadState=")?,
        active_state: text(b"ActiveState=")?,
        fragment_path: std::path::PathBuf::from(std::ffi::OsStr::from_bytes(value(
            b"FragmentPath=",
        )?)),
    })
}

/// Run `systemctl <args>` for `scope`, handing a user-scope call the user
/// bus ([`hand_user_bus`]).
#[cfg(unix)]
fn run_systemctl(
    scope: crate::Scope,
    args: &[&str],
    timeout: std::time::Duration,
) -> std::io::Result<std::process::Output> {
    let mut cmd = crate::systemctl_cmd();
    cmd.args(args);
    if scope == crate::Scope::User {
        hand_user_bus(&mut cmd);
    }
    crate::command_output_with_timeout(&mut cmd, timeout)
}

/// Ask the manager for `scope` what it holds for `cfgd.service`
/// ([`systemd_unit_state_argv`]), within [`MANAGER_QUERY_TIMEOUT`]. A
/// question that fails, times out or prints an answer [`parse_unit_state`]
/// cannot read is `None`, logged at debug.
#[cfg(unix)]
fn query_unit_state(scope: crate::Scope) -> Option<UnitState> {
    let query = systemd_unit_state_argv(scope);
    match run_systemctl(scope, &query, MANAGER_QUERY_TIMEOUT) {
        Ok(output) if output.status.success() => parse_unit_state(&output.stdout),
        Ok(output) => {
            tracing::debug!(
                "daemon: systemctl {} failed: {}",
                query.join(" "),
                crate::stderr_lossy_trimmed(&output)
            );
            None
        }
        Err(e) => {
            tracing::debug!("daemon: systemctl {} failed: {e}", query.join(" "));
            None
        }
    }
}

/// What an uninstall that found no unit file does about the `cfgd.service`
/// the manager answered for.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OrphanVerdict {
    /// The manager runs a unit it loaded from a file cfgd writes, and that
    /// file is gone: stop it by name.
    Stop,
    /// The same unit, not running: nothing to stop, and the reload after the
    /// uninstall lets the manager forget it.
    Forget,
    /// Not cfgd's to touch: the manager has no such unit loaded, loaded it
    /// from no file, or from a file that still exists (the package's
    /// `/usr/lib/systemd/system/cfgd.service`) or that cfgd never writes.
    Leave,
}

/// Decide what to do about the unit `state` describes. `ours` says whether a
/// path is one cfgd writes the unit to; `gone` whether that unit is gone for
/// good: nothing is at the path now, and no `cfgd.service` remains anywhere
/// else the manager loads units from, which would be the unit it runs after
/// its next reload (a packaged unit after `systemctl edit --full` copied it to
/// `/etc/systemd/system` and that copy was deleted).
///
/// An empty `FragmentPath` on a loaded service is a unit systemd built from
/// no unit file, such as a transient unit `systemd-run --unit cfgd` created:
/// cfgd never makes one, so it is left alone.
#[cfg(unix)]
pub(crate) fn orphan_verdict(
    state: &UnitState,
    ours: impl Fn(&Path) -> bool,
    gone: impl Fn(&Path) -> bool,
) -> OrphanVerdict {
    let fragment = state.fragment_path.as_path();
    if state.load_state != "loaded"
        || fragment.as_os_str().is_empty()
        || !ours(fragment)
        || !gone(fragment)
    {
        return OrphanVerdict::Leave;
    }
    if matches!(
        state.active_state.as_str(),
        "active" | "activating" | "reloading"
    ) {
        OrphanVerdict::Stop
    } else {
        OrphanVerdict::Forget
    }
}

/// What [`settle_orphaned_systemd_service`] did.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct OrphanOutcome {
    /// The service was running and the stop by name succeeded.
    stopped: bool,
    /// The manager still holds a unit whose file cfgd wrote and is gone, so
    /// a reload has something to drop.
    stale: bool,
}

/// Stop the `cfgd.service` the manager still runs after its unit file was
/// deleted by hand, adding the line that reports it to `notes`.
///
/// A manager keeps a unit it loaded until the next `daemon-reload`, so the
/// daemon goes on running with no file on disk. The manager is asked first
/// ([`systemd_unit_state_argv`]), and [`orphan_verdict`] decides from its
/// answer: only a running unit loaded from a file cfgd writes, now gone, with
/// no other `cfgd.service` left on the search path the manager answers
/// ([`UnitPlacement::unit_remains_on_the_search_path`]), is stopped. A
/// manager that gives no search path leaves the unit running. A packaged
/// unit, which cfgd neither installed nor can remove, is never touched, and
/// neither is the copy of one that a deleted `systemctl edit --full` override
/// leaves the manager running. A manager that cannot answer leaves nothing to
/// act on, so the question failing adds no line. A stop the manager answers with
/// [`SYSTEMCTL_EXIT_NOT_LOADED`] means the unit went away in between and adds
/// no line; any other stop failure is a Warn line.
#[cfg(unix)]
fn settle_orphaned_systemd_service(
    placement: &UnitPlacement,
    scope: crate::Scope,
    notes: &mut Vec<super::ServiceNote>,
) -> OrphanOutcome {
    let Some(state) = query_unit_state(scope) else {
        return OrphanOutcome::default();
    };
    let gone = |path: &Path| {
        std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            && !placement.unit_remains_on_the_search_path(scope)
    };
    let ours = |path: &Path| placement.writes_unit_at(scope, &[path.to_path_buf()]);
    let stop = match orphan_verdict(&state, ours, gone) {
        OrphanVerdict::Leave => return OrphanOutcome::default(),
        OrphanVerdict::Forget => {
            return OrphanOutcome {
                stopped: false,
                stale: true,
            };
        }
        OrphanVerdict::Stop => systemd_orphan_stop_argv(scope),
    };
    let outcome = |stopped| OrphanOutcome {
        stopped,
        stale: true,
    };
    let output = match run_systemctl(scope, &stop, crate::COMMAND_TIMEOUT) {
        Ok(output) => output,
        Err(e) => {
            notes.push(super::ServiceNote::new(
                Role::Warn,
                systemctl_failure_line(&stop, &e.to_string()),
            ));
            return outcome(false);
        }
    };
    if output.status.success() {
        let manager = if scope == crate::Scope::System {
            "systemd"
        } else {
            "the systemd user manager"
        };
        notes.push(super::ServiceNote::new(
            Role::Info,
            format!("Stopped {UNIT_FILE_NAME}, which {manager} still had loaded"),
        ));
        return outcome(true);
    }
    let why = crate::stderr_lossy_trimmed(&output);
    if !systemctl_found_nothing(&output, &why) {
        notes.push(super::ServiceNote::new(
            Role::Warn,
            systemctl_failure_line(&stop, &why),
        ));
    }
    outcome(false)
}

/// Build the `systemctl` argv vectors that uninstall mirrors against
/// install: stop+disable the unit, then (after the file is gone) reload the unit
/// cache. Returned together so command construction is testable without a
/// running systemd bus; the caller invokes them at the correct points
/// around the file removal (disable BEFORE the rm, daemon-reload AFTER).
#[cfg(unix)]
pub(crate) fn systemd_stop_argv(scope: crate::Scope) -> [Vec<&'static str>; 2] {
    if scope == crate::Scope::System {
        [
            vec!["disable", "--now", "cfgd.service"],
            vec!["daemon-reload"],
        ]
    } else {
        [
            vec!["--user", "disable", "--now", "cfgd.service"],
            vec!["--user", "daemon-reload"],
        ]
    }
}

/// Stop and disable the running systemd unit so `uninstall` leaves no
/// orphan daemon process behind — the inverse of `start_systemd_service`.
/// Best-effort: a missing `systemctl` or a session with no user systemd is a
/// warning plus an actionable hint in `notes` and the uninstall goes on, and
/// so is a `disable --now` that fails for any reason but the manager having
/// no such unit loaded, which counts as stopped with no line. A unit that is
/// loaded but not running stops without error. Must run while the unit file
/// still exists (before removal). Answers whether the service is stopped; a
/// test build with no `systemctl` stand-in spawns nothing and answers that it
/// is.
#[cfg(unix)]
pub(crate) fn stop_systemd_service(
    scope: crate::Scope,
    notes: &mut Vec<super::ServiceNote>,
) -> bool {
    if super::manager_withheld_under_test(crate::SYSTEMCTL_BIN_ENV) {
        return true;
    }
    if !crate::systemctl_available() {
        let hint_cmd = if scope == crate::Scope::System {
            "systemctl disable --now cfgd.service"
        } else {
            "systemctl --user disable --now cfgd.service"
        };
        notes.push(
            // name-row-ok: the init system's own tool name, which is lowercase
            super::ServiceNote::new(Role::Warn, "systemctl not found")
                .detail("unit file removed but daemon may still be running")
                .hint(crate::output::HintCommands::unconditional(format!(
                    "Stop it manually with `{hint_cmd}`"
                ))),
        );
        return false;
    }

    let [disable, _reload] = systemd_stop_argv(scope);
    let mut cmd = crate::systemctl_cmd();
    cmd.args(&disable);
    if scope == crate::Scope::User {
        hand_user_bus(&mut cmd);
    }
    let why = match crate::command_output_with_timeout(&mut cmd, crate::COMMAND_TIMEOUT) {
        Ok(output) if output.status.success() => return true,
        Ok(output) => {
            let why = crate::stderr_lossy_trimmed(&output);
            if systemctl_found_nothing(&output, &why) {
                return true;
            }
            why
        }
        Err(e) => e.to_string(),
    };
    notes.push(super::ServiceNote::new(
        Role::Warn,
        systemctl_failure_line(&disable, &why),
    ));
    false
}

/// Stop the service and remove its unit, answering whether there was a
/// service to remove ([`super::UninstalledService::removed`]).
///
/// The `disable --now`, and the reload after the removal, run only when the
/// placement's unit exists and the manager loads its directory: with nothing
/// installed, or only a copy the manager never loaded, there is no enabled
/// service for `systemctl` to disable. A mask in the unit's place
/// ([`is_mask`]) is an administrator's: it is neither disabled nor removed,
/// counts as no removal, and is named on an Info line. When the unit file is gone while the
/// manager answers (the system manager on a host booted with systemd, or a
/// user manager that said where it loads units), the file may have been
/// deleted by hand while the daemon runs from the unit the manager loaded;
/// [`settle_orphaned_systemd_service`] asks the manager and stops it by name
/// only when the unit it holds came from a file cfgd writes. Every
/// cfgd-written copy the manager loads from the other home unit directory
/// ([`UnitPlacement::retire_loaded_home_copies`]) is removed before that
/// question, so a copy the uninstall deletes does not count as a unit that
/// remains; a kept copy (edited, or a symlink) still counts. Then every
/// dangling enablement link ([`UnitPlacement::remove_dangling_wants_links`])
/// is removed, and the manager reloads once anything it knew of went away. On a
/// host not booted with systemd ([`system_manager_running`]) a system-scope
/// uninstall removes the unit file and a dangling `multi-user.target.wants`
/// link, and runs no `systemctl` at all: there is no manager for it to reach.
#[cfg(unix)]
pub(crate) fn uninstall_systemd_service(
    scope: crate::Scope,
) -> super::ServiceResult<super::UninstalledService> {
    uninstall_systemd_unit(UnitPlacement::resolve(scope)?, scope)
}

/// [`uninstall_systemd_service`] for the unit `placement` names.
#[cfg(unix)]
fn uninstall_systemd_unit(
    placement: UnitPlacement,
    scope: crate::Scope,
) -> super::ServiceResult<super::UninstalledService> {
    super::refuse_real_system_service_dir(&placement.dir);
    let unit_path = placement.unit_file();
    let mut notes = Vec::new();

    let manager_up = scope == crate::Scope::User || system_manager_running();
    let masked = is_mask(&unit_path);
    let present = !masked && std::fs::symlink_metadata(&unit_path).is_ok();
    let loaded = present && manager_up && placement.manager_loads_unit();
    let can_spawn = manager_up
        && !super::manager_withheld_under_test(crate::SYSTEMCTL_BIN_ENV)
        && crate::systemctl_available();
    let manager_answered = scope == crate::Scope::System || placement.manager_path.is_some();
    if masked {
        let shown = crate::fold_home_in_text(&unit_path.display_posix());
        let remedy = placement.mask_remedy(scope, &unit_path, &shown);
        notes.push(mask_left_note(&shown, &remedy));
    }
    // Stop BEFORE removing any unit file so systemd can act on a unit it
    // still knows about; otherwise the running daemon is orphaned.
    let stopped = loaded && stop_systemd_service(scope, &mut notes);
    // The copies go before the orphan question, which must not count one the
    // uninstall deletes, but their lines read after what was stopped.
    let mut copy_notes = Vec::new();
    let copies = placement.retire_loaded_home_copies(&mut copy_notes);
    let orphan = if !present && !masked && manager_answered && can_spawn {
        settle_orphaned_systemd_service(&placement, scope, &mut notes)
    } else {
        OrphanOutcome::default()
    };
    notes.extend(copy_notes);

    if present {
        if let Err(e) = std::fs::remove_file(&unit_path) {
            return Err(crate::errors::ServiceVerbError::with_notes(
                DaemonError::ServiceError {
                    message: format!("remove unit file: {e}"),
                },
                notes,
            ));
        }
        log_unit_removed(&unit_path);
    }
    let retired = placement.retire_unit_off_the_manager_path(&mut notes);
    let links = placement.remove_dangling_wants_links(scope, &mut notes);
    let removed = present || retired || copies || orphan.stopped || links;

    // Reload AFTER removal so systemd drops the deleted units from its view.
    if can_spawn && (loaded || orphan.stale || copies || links) {
        let [_disable, reload] = systemd_stop_argv(scope);
        let mut cmd = crate::systemctl_cmd();
        cmd.args(&reload);
        if scope == crate::Scope::User {
            hand_user_bus(&mut cmd);
        }
        if let Some(failure) = systemctl_failure(&reload, &mut cmd) {
            notes.push(super::ServiceNote::new(Role::Warn, failure));
        }
    }
    notes.extend(placement.uninstall_note(removed));

    Ok(super::UninstalledService {
        removed,
        stopped,
        stopped_by_name: orphan.stopped,
        notes,
    })
}

/// Whether systemd is this host's init system: `/run/systemd/system` is a
/// directory, the test `sd_booted(3)` makes and the package's postinstall
/// script repeats with `[ -d ]`, so a symlink to a directory counts. A host
/// with `systemctl` installed but not booted with systemd (a container, a
/// chroot, WSL1) has no system manager to ask: every system-scope `systemctl`
/// call there fails with "System has not been booted with systemd as init
/// system".
#[cfg(unix)]
fn system_manager_running() -> bool {
    std::fs::metadata(systemd_run_root().join("systemd/system")).is_ok_and(|m| m.is_dir())
}

/// The directory systemd marks its boot under, `/run` on a host. Under test a
/// thread can name another one ([`crate::test_helpers::with_systemd_run_root`]),
/// since whether the host itself was booted with systemd is no fact a test
/// should depend on.
#[cfg(unix)]
fn systemd_run_root() -> std::path::PathBuf {
    #[cfg(any(test, feature = "test-helpers"))]
    if let Some(root) = crate::test_helpers::systemd_run_root_override() {
        return root;
    }
    std::path::PathBuf::from("/run")
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use crate::daemon::ServiceNote;
    use std::path::PathBuf;
    use tempfile::TempDir;

    /// The deb/rpm/apk packages ship `packaging/systemd/cfgd.service`, which must
    /// stay byte-identical to what `generate_systemd_unit` emits for a system-scope
    /// `/usr/bin/cfgd` install. If the generator gains a directive or changes the
    /// ExecStart shape, this fails until the packaged unit is regenerated — the
    /// packaged service and `cfgd daemon install` can never silently drift apart.
    #[test]
    fn packaged_systemd_unit_matches_generator() {
        let generated = generate_systemd_unit(
            &PathBuf::from("/usr/bin/cfgd"),
            &PathBuf::from("/etc/cfgd/config.yaml"),
            None,
            crate::Scope::System,
            &DaemonDirOverrides::default(),
        );
        let packaged_path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packaging/systemd/cfgd.service");
        let packaged = std::fs::read_to_string(&packaged_path)
            .unwrap_or_else(|e| panic!("read {}: {e}", packaged_path.display()));
        assert_eq!(
            packaged.trim_end(),
            generated.trim_end(),
            "packaging/systemd/cfgd.service drifted from generate_systemd_unit(System, &DaemonDirOverrides::default()); regenerate it"
        );
    }

    #[test]
    #[serial_test::serial]
    fn install_then_uninstall_systemd_service_writes_and_removes_unit() {
        let home_dir = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home_dir.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let _manager = SystemdUserManagerShim::loading_from_the_home(home_dir.path());

        let config = home_dir.path().join("cfgd.yaml");
        std::fs::write(&config, "apiVersion: cfgd.io/v1alpha1\n").expect("write config");

        install_systemd_service(
            &PathBuf::from("/usr/local/bin/cfgd"),
            &config,
            Some("ws"),
            crate::Scope::User,
            &DaemonDirOverrides::default(),
        )
        .expect("install");

        let unit_path = home_dir.path().join(SYSTEMD_USER_DIR).join("cfgd.service");
        let unit = std::fs::read_to_string(&unit_path).expect("read unit");
        assert!(unit.contains("ExecStart=/usr/local/bin/cfgd"));
        assert!(unit.contains("--profile ws"));

        assert!(
            uninstall_systemd_service(crate::Scope::User)
                .expect("uninstall")
                .removed,
            "the first uninstall removed the unit"
        );
        assert!(!unit_path.exists());

        assert!(
            !uninstall_systemd_service(crate::Scope::User)
                .expect("idempotent uninstall")
                .removed,
            "a second uninstall finds nothing to remove"
        );
    }

    #[test]
    fn generate_systemd_unit_includes_binary_config_and_quiet_daemon_flags() {
        let unit = generate_systemd_unit(
            &PathBuf::from("/usr/local/bin/cfgd"),
            &PathBuf::from("/etc/cfgd/config.yaml"),
            None,
            crate::Scope::User,
            &DaemonDirOverrides::default(),
        );
        assert!(unit.contains("Description=cfgd configuration daemon"));
        assert!(unit.contains("After=network.target"));
        assert!(unit.contains(
            "ExecStart=/usr/local/bin/cfgd --config /etc/cfgd/config.yaml --quiet daemon"
        ));
        assert!(unit.contains("Restart=on-failure"));
        assert!(unit.contains("WantedBy=default.target"));
        assert!(!unit.contains("--profile"));
    }

    #[test]
    fn systemd_quote_leaves_an_ordinary_token_untouched() {
        // The packaging golden and every default install depend on this: a
        // plain path must render byte-identically to the unquoted form.
        for tok in [
            "/usr/local/bin/cfgd",
            "--config",
            "daemon",
            "/etc/cfgd/config.yaml",
        ] {
            assert_eq!(systemd_quote(tok), tok);
        }
    }

    #[test]
    fn systemd_quote_wraps_a_token_systemd_would_split() {
        assert_eq!(systemd_quote("/srv/my state"), "\"/srv/my state\"");
        assert_eq!(systemd_quote(""), "\"\"");
        assert_eq!(systemd_quote("a\tb"), "\"a\tb\"");
    }

    #[test]
    fn systemd_quote_escapes_what_systemd_reads_as_syntax() {
        // Inside a double-quoted ExecStart token systemd applies C-style
        // escapes, so `\` and `"` have to be escaped or the token ends early.
        assert_eq!(systemd_quote(r#"a"b"#), r#""a\"b""#);
        assert_eq!(systemd_quote(r"a\b"), r#""a\\b""#);
        // `%` is a unit specifier and `$` a variable expansion, both expanded
        // whether or not the token is quoted — doubling is the only escape.
        assert_eq!(systemd_quote("/srv/100%cfgd"), "/srv/100%%cfgd");
        assert_eq!(systemd_quote("/srv/$HOME"), "/srv/$$HOME");
    }

    #[test]
    fn generate_systemd_unit_quotes_a_state_dir_containing_a_space() {
        // `cfgd --state-dir '/srv/my state' daemon install` previously wrote an
        // ExecStart systemd split into two arguments; the service then died at
        // clap validation before the daemon ever ran.
        let unit = generate_systemd_unit(
            &PathBuf::from("/usr/local/bin/cfgd"),
            &PathBuf::from("/etc/cfgd/config.yaml"),
            None,
            crate::Scope::User,
            &DaemonDirOverrides {
                state_dir: Some(PathBuf::from("/srv/my state")),
                runtime_dir: Some(PathBuf::from("/run/my cfgd")),
                cache_dir: None,
            },
        );
        assert!(
            unit.contains(
                "ExecStart=/usr/local/bin/cfgd --config /etc/cfgd/config.yaml \
                 --state-dir \"/srv/my state\" --runtime-dir \"/run/my cfgd\" --quiet daemon"
            ),
            "got: {unit}"
        );
    }

    #[test]
    fn resolve_runtime_dir_already_set_when_xdg_dir_exists() {
        let xdg = TempDir::new().expect("tempdir");
        let fallback = PathBuf::from("/nonexistent/run/user/0");
        assert!(matches!(
            resolve_runtime_dir(Some(&xdg.path().display().to_string()), &fallback),
            RuntimeDirPlan::AlreadySet
        ));
    }

    #[test]
    fn resolve_runtime_dir_derives_when_xdg_empty() {
        let fallback = TempDir::new().expect("tempdir");
        match resolve_runtime_dir(Some(""), fallback.path()) {
            RuntimeDirPlan::Derived(dir) => assert_eq!(dir, fallback.path()),
            other => panic!("expected Derived, got {other:?}"),
        }
    }

    #[test]
    fn resolve_runtime_dir_derives_when_xdg_points_at_missing_dir() {
        let fallback = TempDir::new().expect("tempdir");
        match resolve_runtime_dir(Some("/nonexistent/xdg/abc"), fallback.path()) {
            RuntimeDirPlan::Derived(dir) => assert_eq!(dir, fallback.path()),
            other => panic!("expected Derived, got {other:?}"),
        }
    }

    #[test]
    fn resolve_runtime_dir_derives_when_xdg_none_and_fallback_exists() {
        let fallback = TempDir::new().expect("tempdir");
        match resolve_runtime_dir(None, fallback.path()) {
            RuntimeDirPlan::Derived(dir) => assert_eq!(dir, fallback.path()),
            other => panic!("expected Derived, got {other:?}"),
        }
    }

    #[test]
    fn resolve_runtime_dir_missing_when_xdg_none_and_fallback_absent() {
        let fallback = PathBuf::from("/nonexistent/run/user/4242");
        assert!(matches!(
            resolve_runtime_dir(None, &fallback),
            RuntimeDirPlan::Missing
        ));
    }

    #[test]
    fn resolve_runtime_dir_prefers_xdg_over_fallback_when_both_exist() {
        let xdg = TempDir::new().expect("tempdir");
        let fallback = TempDir::new().expect("tempdir");
        assert!(matches!(
            resolve_runtime_dir(Some(&xdg.path().display().to_string()), fallback.path()),
            RuntimeDirPlan::AlreadySet
        ));
    }

    #[test]
    fn systemd_start_argv_reloads_then_enables_now() {
        assert_eq!(
            systemd_start_argv(crate::Scope::User, false),
            [
                vec!["--user", "daemon-reload"],
                vec!["--user", "enable", "--now", "cfgd.service"]
            ]
        );
    }

    /// A service that was running when the install rewrote its unit is
    /// restarted so it runs the new unit; `enable --now` would leave it on
    /// the old one.
    #[test]
    fn systemd_start_argv_restarts_a_service_that_was_running() {
        assert_eq!(
            systemd_start_argv(crate::Scope::User, true),
            [
                vec!["--user", "daemon-reload"],
                vec!["--user", "enable", "cfgd.service"],
                vec!["--user", "restart", "cfgd.service"]
            ]
        );
        assert_eq!(
            systemd_start_argv(crate::Scope::System, true),
            [
                vec!["daemon-reload"],
                vec!["enable", "cfgd.service"],
                vec!["restart", "cfgd.service"]
            ]
        );
    }

    #[test]
    fn systemd_stop_argv_disables_now_then_reloads() {
        let [disable, reload] = systemd_stop_argv(crate::Scope::User);
        assert_eq!(disable, ["--user", "disable", "--now", "cfgd.service"]);
        assert_eq!(reload, ["--user", "daemon-reload"]);
    }

    #[test]
    fn generate_systemd_unit_emits_profile_args_when_set() {
        let unit = generate_systemd_unit(
            &PathBuf::from("/cfgd"),
            &PathBuf::from("/c.yaml"),
            Some("workstation"),
            crate::Scope::User,
            &DaemonDirOverrides::default(),
        );
        assert!(
            unit.contains("ExecStart=/cfgd --config /c.yaml --profile workstation --quiet daemon")
        );
    }

    #[test]
    fn generate_systemd_unit_system_scope_adds_scope_flag_and_resource_dirs() {
        let unit = generate_systemd_unit(
            &PathBuf::from("/usr/local/bin/cfgd"),
            &PathBuf::from("/etc/cfgd/config.yaml"),
            None,
            crate::Scope::System,
            &DaemonDirOverrides::default(),
        );
        assert!(unit.contains(
            "ExecStart=/usr/local/bin/cfgd --config /etc/cfgd/config.yaml --scope system --quiet daemon"
        ));
        assert!(unit.contains("ConfigurationDirectory=cfgd"));
        assert!(unit.contains("StateDirectory=cfgd"));
        assert!(unit.contains("StateDirectoryMode=0700"));
        assert!(unit.contains("CacheDirectory=cfgd"));
        assert!(unit.contains("RuntimeDirectory=cfgd"));
        assert!(unit.contains("WantedBy=multi-user.target"));
        assert!(!unit.contains("WantedBy=default.target"));
    }

    #[test]
    fn systemd_start_argv_system_scope_omits_user_flag() {
        assert_eq!(
            systemd_start_argv(crate::Scope::System, false),
            [
                vec!["daemon-reload"],
                vec!["enable", "--now", "cfgd.service"]
            ]
        );
    }

    #[test]
    fn systemd_stop_argv_system_scope_omits_user_flag() {
        let [disable, reload] = systemd_stop_argv(crate::Scope::System);
        assert_eq!(disable, ["disable", "--now", "cfgd.service"]);
        assert_eq!(reload, ["daemon-reload"]);
    }

    #[test]
    #[serial_test::serial]
    fn install_systemd_service_canonicalizes_relative_config_path_in_unit() {
        let home_dir = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home_dir.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let _manager = SystemdUserManagerShim::loading_from_the_home(home_dir.path());

        // A bare relative filename must land in the unit as an absolute path so
        // the daemon resolves the same config regardless of its launch CWD.
        let config = home_dir.path().join("relcfg.yaml");
        std::fs::write(&config, "apiVersion: cfgd.io/v1alpha1\n").expect("write config");
        let canon = std::fs::canonicalize(&config).expect("canonicalize config");

        install_systemd_service(
            &PathBuf::from("/usr/local/bin/cfgd"),
            &config,
            None,
            crate::Scope::User,
            &DaemonDirOverrides::default(),
        )
        .expect("install");

        let unit_path = home_dir.path().join(SYSTEMD_USER_DIR).join("cfgd.service");
        let unit = std::fs::read_to_string(&unit_path).expect("read unit");
        assert!(
            unit.contains(&format!(
                "ExecStart=/usr/local/bin/cfgd --config {} --quiet daemon",
                canon.display()
            )),
            "ExecStart must carry the canonicalized config path: {unit}"
        );
    }

    /// What `notes` read as on a terminal, each line under the one before.
    fn rendered(notes: &[crate::daemon::ServiceNote]) -> String {
        let (printer, buf) = Printer::for_test_at(crate::output::Verbosity::Normal);
        printer.emit(
            notes
                .iter()
                .fold(crate::output::Doc::new(), |doc, note| note.render(doc)),
        );
        drop(printer);
        crate::test_helpers::captured_text(&buf)
    }

    /// `systemctl` seamed to a path that names no file, which
    /// `systemctl_available()` reads as missing: the not-found branch, with
    /// nothing a spawn could reach.
    fn missing_systemctl() -> (
        crate::test_helpers::EnvVarGuard,
        crate::test_helpers::ExclusiveEnvGuard,
    ) {
        // Taken first and returned last, so the seam is restored while every
        // other thread's spawn is still held out.
        let spawn_excl = crate::test_helpers::path_env_mutation_guard();
        let seam =
            crate::test_helpers::EnvVarGuard::set(crate::SYSTEMCTL_BIN_ENV, "/no/such/systemctl");
        (seam, spawn_excl)
    }

    #[test]
    #[serial_test::serial]
    fn start_systemd_service_user_scope_warns_and_hints_when_systemctl_missing() {
        let _missing = missing_systemctl();

        let start = start_systemd_service(crate::Scope::User, false);
        assert!(!start.started, "missing systemctl cannot start the service");

        let out = rendered(&start.notes);
        assert!(
            out.contains("systemctl not found — daemon installed but not started"),
            "expected not-found warning: {out}"
        );
        assert!(
            out.contains("Start it later with `systemctl --user enable --now cfgd.service`"),
            "user-scope hint must carry the --user form: {out}"
        );
    }

    #[test]
    #[serial_test::serial]
    fn start_systemd_service_system_scope_hint_omits_user_flag_when_systemctl_missing() {
        let run = TempDir::new().expect("tempdir");
        std::fs::create_dir_all(run.path().join("systemd/system")).unwrap();
        let _booted = crate::test_helpers::with_systemd_run_root(run.path());
        let _missing = missing_systemctl();

        let start = start_systemd_service(crate::Scope::System, false);
        assert!(!start.started);

        let out = rendered(&start.notes);
        assert!(
            out.contains("Start it later with `systemctl enable --now cfgd.service`"),
            "system-scope hint must be the bare (no --user) form: {out}"
        );
        assert!(
            !out.contains("--user"),
            "system-scope hint must not contain --user: {out}"
        );
    }

    /// With no `systemctl` stand-in set, a test's start and stop spawn
    /// nothing and say nothing. A `systemctl` placed first on the PATH would
    /// be what an unseamed spawn reached, so its empty log is the proof.
    #[test]
    #[serial_test::serial]
    fn start_and_stop_spawn_nothing_with_no_systemctl_stand_in() {
        let home_dir = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home_dir.path());
        let (_bin, _path, log) =
            crate::test_helpers::install_named_path_shim_logged("systemctl", 0, "", "");

        let start = start_systemd_service(crate::Scope::User, false);
        let mut notes = Vec::new();
        stop_systemd_service(crate::Scope::User, &mut notes);

        assert!(!start.started && start.notes.is_empty(), "{start:?}");
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(log.invocation_count(), 0, "{}", log.argv_log());
    }

    /// The home directory and the manager the uninstall tests below share.
    #[cfg(target_os = "linux")]
    fn uninstall_fixture(home: &Path, fail_on: &str, stderr: &str) -> SystemdUserManagerShim {
        SystemdUserManagerShim::answering_and_failing(
            &format!(
                "{} /etc/systemd/user",
                home.join(SYSTEMD_USER_DIR).display()
            ),
            fail_on,
            stderr,
        )
    }

    /// With nothing installed, an uninstall asks the manager where it loads
    /// units, then what it holds for `cfgd.service` in case its file was
    /// deleted by hand; the manager answers that it has no such unit, as a
    /// real one does, so nothing was there: no line, no stop, no `disable`,
    /// no reload.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_with_nothing_installed_stops_nothing_and_says_nothing() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let manager = uninstall_fixture(home.path(), "disable", "Unit cfgd.service not loaded.");

        let uninstalled = uninstall_systemd_service(crate::Scope::User).expect("uninstall");

        assert!(!uninstalled.removed && !uninstalled.stopped);
        assert!(uninstalled.notes.is_empty(), "{:?}", uninstalled.notes);
        assert_eq!(
            manager.argv_log().trim(),
            "--user show --property=UnitPath\n--user show -p LoadState,ActiveState,FragmentPath cfgd.service",
            "the unit path question and the unit state question reach systemctl, nothing more"
        );
    }

    /// A unit file deleted by hand while the manager still has the unit
    /// loaded: the uninstall stops it by name, removes the enablement link
    /// the deleted file left dangling, reloads, and reports both as a
    /// removal; nothing was disabled through a unit file.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_stops_a_service_whose_unit_file_was_deleted_by_hand() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let (unit, wants) = plant_home_unit(home.path(), EARLIER_UNIT);
        std::fs::remove_file(&unit).unwrap();
        let manager = SystemdUserManagerShim::still_running_the_unit(
            &format!(
                "{} /etc/systemd/user",
                home.path().join(SYSTEMD_USER_DIR).display()
            ),
            &unit,
        );

        let uninstalled = uninstall_systemd_service(crate::Scope::User).expect("uninstall");

        assert!(uninstalled.removed && !uninstalled.stopped);
        assert!(
            std::fs::symlink_metadata(&wants).is_err(),
            "the dangling link is gone"
        );
        assert_eq!(
            rendered(&uninstalled.notes).trim(),
            "◉ Stopped cfgd.service, which the systemd user manager still had loaded\n\
             ◉ Removed the dangling link ~/.config/systemd/user/default.target.wants/cfgd.service"
        );
        assert_eq!(
            manager.argv_log().trim(),
            "--user show --property=UnitPath\n\
             --user show -p LoadState,ActiveState,FragmentPath cfgd.service\n\
             --user stop cfgd.service\n\
             --user daemon-reload"
        );
    }

    /// A dangling enablement link with nothing loaded: the stop finds no unit,
    /// the link is removed, the manager reloads, and that is the removal.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_removes_a_dangling_link_the_manager_no_longer_loads() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let (unit, wants) = plant_home_unit(home.path(), EARLIER_UNIT);
        std::fs::remove_file(&unit).unwrap();
        let manager = uninstall_fixture(home.path(), "disable", "unused");

        let uninstalled = uninstall_systemd_service(crate::Scope::User).expect("uninstall");

        assert!(uninstalled.removed && !uninstalled.stopped);
        assert!(std::fs::symlink_metadata(&wants).is_err());
        assert_eq!(
            rendered(&uninstalled.notes).trim(),
            "◉ Removed the dangling link ~/.config/systemd/user/default.target.wants/cfgd.service"
        );
        assert!(
            manager.argv_log().ends_with("--user daemon-reload\n"),
            "{}",
            manager.argv_log()
        );
    }

    /// A stop by name the manager refuses for a reason other than "not
    /// loaded" is a Warn line naming the command, and nothing counts as
    /// removed.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_stop_by_name_that_fails_otherwise_is_a_warning() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let _manager = SystemdUserManagerShim::holding_the_unit(
            &home_unit_path(home.path()),
            "active",
            &home.path().join(SYSTEMD_USER_DIR).join(UNIT_FILE_NAME),
            Some(("stop", "Failed to stop cfgd.service: Access denied")),
        );

        let uninstalled = uninstall_systemd_service(crate::Scope::User).expect("uninstall");

        assert!(!uninstalled.removed);
        assert_eq!(
            rendered(&uninstalled.notes).trim(),
            "⚠ systemctl --user stop cfgd.service failed: Failed to stop cfgd.service: Access denied"
        );
    }

    /// A placement unit deleted by hand while the manager runs it, with a
    /// byte-identical cfgd copy in the other home unit directory the manager
    /// also loads: the uninstall removes that copy before it asks whether a
    /// unit remains, so the copy it deletes does not keep the running service
    /// alive with no unit file anywhere.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_retires_the_second_home_copy_before_judging_a_hand_deleted_unit() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let (unit, _wants) = plant_home_unit(home.path(), EARLIER_UNIT);
        std::fs::remove_file(&unit).unwrap();
        let data = home.path().join(SYSTEMD_USER_DATA_DIR);
        std::fs::create_dir_all(&data).unwrap();
        let copy = data.join(UNIT_FILE_NAME);
        std::fs::write(&copy, EARLIER_UNIT).unwrap();
        let manager = SystemdUserManagerShim::still_running_the_unit(
            &format!(
                "{} /etc/systemd/user {}",
                home_unit_dir(home.path()),
                data.display()
            ),
            &unit,
        );

        let uninstalled = uninstall_systemd_service(crate::Scope::User).expect("uninstall");

        assert!(uninstalled.removed, "{:?}", uninstalled.notes);
        assert!(
            std::fs::symlink_metadata(&copy).is_err(),
            "the copy is gone"
        );
        assert!(
            manager.argv_log().contains("--user stop cfgd.service\n"),
            "{}",
            manager.argv_log()
        );
    }

    /// A `cfgd.service` that is a symlink to `/dev/null` is a mask, which
    /// loads no unit, so it does not count as a unit that remains: a running
    /// unit whose cfgd-written file was deleted by hand is still stopped.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_masked_unit_on_the_search_path_does_not_keep_a_hand_deleted_unit_running() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let (unit, _wants) = plant_home_unit(home.path(), EARLIER_UNIT);
        std::fs::remove_file(&unit).unwrap();
        let masks = home.path().join("masks/systemd/user");
        std::fs::create_dir_all(&masks).unwrap();
        std::os::unix::fs::symlink("/dev/null", masks.join(UNIT_FILE_NAME)).unwrap();
        let manager = SystemdUserManagerShim::still_running_the_unit(
            &format!("{} {}", home_unit_dir(home.path()), masks.display()),
            &unit,
        );

        let uninstalled = uninstall_systemd_service(crate::Scope::User).expect("uninstall");

        assert!(uninstalled.removed, "{:?}", uninstalled.notes);
        assert!(
            manager.argv_log().contains("--user stop cfgd.service\n"),
            "{}",
            manager.argv_log()
        );
    }

    /// The home's own configuration unit directory, as a unit path entry.
    #[cfg(target_os = "linux")]
    fn home_unit_dir(home: &Path) -> String {
        home.join(SYSTEMD_USER_DIR).display().to_string()
    }

    /// A relative link target is read against the wants directory as the
    /// kernel resolves it: through a wants directory that is a symlink to a
    /// deeper directory inside the unit directory, `..` climbs from where the
    /// symlink leads. A target that lands on a unit cfgd writes is removed;
    /// one the plain join would have read as cfgd's, but which lands
    /// elsewhere, is kept.
    #[test]
    #[serial_test::serial]
    fn a_relative_link_target_is_read_through_a_symlinked_wants_directory() {
        let home = TempDir::new().expect("tempdir");
        let home_path = home.path().to_path_buf();
        let _home_g = crate::with_test_home_guard(&home_path);
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let unit_dir = home_path.join(SYSTEMD_USER_DIR);
        let placement = UnitPlacement {
            dir: unit_dir.clone(),
            manager_path: None,
            fallback: None,
        };
        let wants = unit_dir.join("default.target.wants");
        for (deeper, target, removed) in [
            ("a/b", "../../cfgd.service", true),
            ("deep/inner", "../cfgd.service", false),
        ] {
            let real = unit_dir.join(deeper);
            std::fs::create_dir_all(&real).unwrap();
            if std::fs::symlink_metadata(&wants).is_ok() {
                std::fs::remove_file(&wants).unwrap();
            }
            std::os::unix::fs::symlink(&real, &wants).unwrap();
            let link = real.join(UNIT_FILE_NAME);
            std::os::unix::fs::symlink(target, &link).unwrap();
            let mut notes = Vec::new();
            assert_eq!(
                placement.remove_dangling_wants_links(crate::Scope::User, &mut notes),
                removed,
                "{deeper} -> {target}: {notes:?}"
            );
            assert_eq!(
                std::fs::symlink_metadata(&link).is_err(),
                removed,
                "{deeper} -> {target}"
            );
        }
    }

    /// The unit path a manager answers when it loads per-user units from the
    /// home's own configuration directory.
    #[cfg(target_os = "linux")]
    fn home_unit_path(home: &Path) -> String {
        format!(
            "{} /etc/systemd/user",
            home.join(SYSTEMD_USER_DIR).display()
        )
    }

    /// What one uninstall with no unit file reports while the manager holds
    /// a `cfgd.service` in `active_state` loaded from `fragment`: the notes
    /// as rendered, `removed`, and the `systemctl` invocations.
    #[cfg(target_os = "linux")]
    fn uninstall_with_the_manager_holding(
        home: &Path,
        active_state: &str,
        fragment: &Path,
    ) -> (String, bool, String) {
        let manager = SystemdUserManagerShim::holding_the_unit(
            &home_unit_path(home),
            active_state,
            fragment,
            None,
        );
        let uninstalled = uninstall_systemd_service(crate::Scope::User).expect("uninstall");
        (
            rendered(&uninstalled.notes).trim().to_string(),
            uninstalled.removed,
            manager.argv_log(),
        )
    }

    /// The deb and rpm install their unit at
    /// `/usr/lib/systemd/system/cfgd.service` and enable it. A manager running
    /// that unit is never stopped by an uninstall that found no unit of its
    /// own, whether the packaged file is there or not, and nothing is
    /// reported or counted. A unit loaded from a file that still exists
    /// anywhere is left alone the same way.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_leaves_a_packaged_unit_running() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let elsewhere = home.path().join("vendor/cfgd.service");
        std::fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
        std::fs::write(&elsewhere, "[Unit]\n").unwrap();
        for fragment in [
            Path::new("/usr/lib/systemd/system/cfgd.service"),
            elsewhere.as_path(),
        ] {
            let (notes, removed, argv) =
                uninstall_with_the_manager_holding(home.path(), "active", fragment);
            assert_eq!((notes.as_str(), removed), ("", false), "{fragment:?}");
            assert!(!argv.contains(" stop "), "{fragment:?}: {argv}");
            assert!(!argv.contains("daemon-reload"), "{fragment:?}: {argv}");
        }
    }

    /// A unit cfgd wrote and someone deleted by hand, which the manager still
    /// holds but no longer runs: nothing is stopped, no line says so, and
    /// nothing counts as removed; the reload lets the manager forget it.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_stops_nothing_for_a_deleted_unit_that_is_not_running() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let deleted = home.path().join(SYSTEMD_USER_DIR).join(UNIT_FILE_NAME);
        for state in ["inactive", "failed", "deactivating"] {
            let (notes, removed, argv) =
                uninstall_with_the_manager_holding(home.path(), state, &deleted);
            assert_eq!((notes.as_str(), removed), ("", false), "{state}");
            assert!(!argv.contains(" stop "), "{state}: {argv}");
            assert!(argv.ends_with("--user daemon-reload\n"), "{state}: {argv}");
        }
    }

    /// A manager that cannot say what it holds for `cfgd.service` leaves
    /// nothing to act on: no stop, no line, nothing removed.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_whose_unit_state_question_fails_stops_nothing_and_says_nothing() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let manager = SystemdUserManagerShim::answering_and_failing(
            &home_unit_path(home.path()),
            "LoadState",
            "Failed to connect to bus: No such file or directory",
        );

        let uninstalled = uninstall_systemd_service(crate::Scope::User).expect("uninstall");

        assert!(!uninstalled.removed && uninstalled.notes.is_empty());
        assert!(
            !manager.argv_log().contains(" stop "),
            "{}",
            manager.argv_log()
        );
    }

    /// Every combination of what the manager answers for `cfgd.service` and
    /// what the action is.
    #[test]
    fn the_orphan_verdict_stops_only_a_running_unit_loaded_from_a_gone_file_cfgd_writes() {
        let state = |load: &str, active: &str, fragment: &str| UnitState {
            load_state: load.to_string(),
            active_state: active.to_string(),
            fragment_path: PathBuf::from(fragment),
        };
        let ours = |p: &Path| p == Path::new("/h/.config/systemd/user/cfgd.service");
        let gone = |p: &Path| p != Path::new("/h/.config/systemd/user/cfgd.service.present");
        let cfgd = "/h/.config/systemd/user/cfgd.service";
        for (load, active, fragment, want) in [
            ("loaded", "active", cfgd, OrphanVerdict::Stop),
            ("loaded", "activating", cfgd, OrphanVerdict::Stop),
            ("loaded", "reloading", cfgd, OrphanVerdict::Stop),
            ("loaded", "inactive", cfgd, OrphanVerdict::Forget),
            ("loaded", "failed", cfgd, OrphanVerdict::Forget),
            ("loaded", "deactivating", cfgd, OrphanVerdict::Forget),
            ("not-found", "inactive", "", OrphanVerdict::Leave),
            ("not-found", "active", cfgd, OrphanVerdict::Leave),
            ("masked", "inactive", cfgd, OrphanVerdict::Leave),
            ("loaded", "active", "", OrphanVerdict::Leave),
            (
                "loaded",
                "active",
                "/usr/lib/systemd/system/cfgd.service",
                OrphanVerdict::Leave,
            ),
        ] {
            assert_eq!(
                orphan_verdict(&state(load, active, fragment), ours, gone),
                want,
                "{load} {active} {fragment:?}"
            );
        }
        let present = |_: &Path| false;
        assert_eq!(
            orphan_verdict(&state("loaded", "active", cfgd), ours, present),
            OrphanVerdict::Leave,
            "a unit file that still exists is not an orphan"
        );
        let anything = |_: &Path| true;
        assert_eq!(
            orphan_verdict(&state("loaded", "active", ""), anything, anything),
            OrphanVerdict::Leave,
            "a unit loaded from no file is left alone whatever the predicates say of the empty path"
        );
    }

    /// The paths cfgd writes a unit to, and none other: at user scope the
    /// placement's unit, the per-user configuration directory the manager's
    /// answer names (here its own `XDG_CONFIG_HOME` directory, which is not
    /// the placement's) and both home unit directories; at system scope only
    /// `/etc/systemd/system/cfgd.service`.
    #[test]
    #[serial_test::serial]
    fn a_unit_cfgd_writes_is_one_of_the_paths_its_scope_places_it_at() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let xdg = home.path().join("xdg/systemd/user");
        let placed = home.path().join("placed/systemd/user");
        let user = UnitPlacement {
            dir: placed.clone(),
            manager_path: Some(vec![xdg.clone(), PathBuf::from("/etc/systemd/user")]),
            fallback: None,
        };
        for accepted in [
            placed.join(UNIT_FILE_NAME),
            xdg.join(UNIT_FILE_NAME),
            home.path().join(SYSTEMD_USER_DIR).join(UNIT_FILE_NAME),
            home.path()
                .join(".local/share/systemd/user")
                .join(UNIT_FILE_NAME),
        ] {
            assert!(
                user.writes_unit_at(crate::Scope::User, std::slice::from_ref(&accepted)),
                "{accepted:?}"
            );
        }
        for refused in [
            "/usr/lib/systemd/user/cfgd.service",
            "/etc/systemd/user/cfgd.service",
        ] {
            assert!(
                !user.writes_unit_at(crate::Scope::User, &[PathBuf::from(refused)]),
                "{refused}"
            );
        }
        let system = UnitPlacement::resolve(crate::Scope::System).expect("system placement");
        assert!(system.writes_unit_at(
            crate::Scope::System,
            &[PathBuf::from("/etc/systemd/system/cfgd.service")]
        ));
        for refused in [
            PathBuf::from("/usr/lib/systemd/system/cfgd.service"),
            PathBuf::from("/lib/systemd/system/cfgd.service"),
            PathBuf::from("/run/systemd/system/cfgd.service"),
            home.path().join(SYSTEMD_USER_DIR).join(UNIT_FILE_NAME),
        ] {
            assert!(
                !system.writes_unit_at(crate::Scope::System, std::slice::from_ref(&refused)),
                "{refused:?}"
            );
        }
    }

    /// A dangling enablement link is removed only when it names a unit file
    /// cfgd writes: one naming the packaged user unit stays and counts as no
    /// removal, and a relative one naming the home unit is read against its
    /// wants directory and removed.
    #[test]
    #[serial_test::serial]
    fn a_dangling_link_to_a_unit_cfgd_never_writes_is_kept() {
        let packaged = Path::new("/usr/lib/systemd/user/cfgd.service");
        assert!(
            std::fs::symlink_metadata(packaged).is_err(),
            "this host holds {packaged:?}, so a link to it does not dangle here"
        );
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let unit_dir = home.path().join(SYSTEMD_USER_DIR);
        let wants = unit_dir.join("default.target.wants");
        std::fs::create_dir_all(&wants).unwrap();
        let link = wants.join(UNIT_FILE_NAME);
        std::os::unix::fs::symlink(packaged, &link).unwrap();
        let placement = UnitPlacement {
            dir: unit_dir,
            manager_path: None,
            fallback: None,
        };
        let mut notes = Vec::new();
        assert!(!placement.remove_dangling_wants_links(crate::Scope::User, &mut notes));
        assert!(
            std::fs::symlink_metadata(&link).is_ok() && notes.is_empty(),
            "{notes:?}"
        );

        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(Path::new("../cfgd.service"), &link).unwrap();
        assert!(placement.remove_dangling_wants_links(crate::Scope::User, &mut notes));
        assert!(std::fs::symlink_metadata(&link).is_err(), "{notes:?}");
    }

    /// A home reached through a symlink (`/home` -> `/var/home` on Fedora
    /// Silverblue, a macOS temp dir under `/var` -> `/private/var`): a
    /// relative `../cfgd.service` link is read through the resolved wants
    /// directory and still names the unit cfgd writes, so it is removed, while
    /// an absolute link to the packaged user unit is kept.
    #[test]
    #[serial_test::serial]
    fn a_dangling_link_is_judged_through_a_home_reached_by_a_symlink() {
        let packaged = Path::new("/usr/lib/systemd/user/cfgd.service");
        assert!(
            std::fs::symlink_metadata(packaged).is_err(),
            "this host holds {packaged:?}, so a link to it does not dangle here"
        );
        let root = TempDir::new().expect("tempdir");
        let real = root.path().join("real");
        let home = root.path().join("link");
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, &home).unwrap();
        let _home_g = crate::with_test_home_guard(&home);
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let unit_dir = home.join(SYSTEMD_USER_DIR);
        let wants = unit_dir.join("default.target.wants");
        std::fs::create_dir_all(&wants).unwrap();
        let placement = UnitPlacement {
            dir: unit_dir,
            manager_path: None,
            fallback: None,
        };
        let link = wants.join(UNIT_FILE_NAME);
        for (target, removed) in [(packaged, false), (Path::new("../cfgd.service"), true)] {
            if std::fs::symlink_metadata(&link).is_ok() {
                std::fs::remove_file(&link).unwrap();
            }
            std::os::unix::fs::symlink(target, &link).unwrap();
            let mut notes = Vec::new();
            assert_eq!(
                placement.remove_dangling_wants_links(crate::Scope::User, &mut notes),
                removed,
                "{target:?}: {notes:?}"
            );
            assert_eq!(
                std::fs::symlink_metadata(&link).is_err(),
                removed,
                "{target:?}"
            );
        }
    }

    /// systemd reports a unit's `FragmentPath` spelled through the symlinks
    /// its manager saw, which need not be the ones the placement was built
    /// through: a gone unit spelled through the real path of a home the
    /// placement reaches through a symlink is still the unit cfgd wrote, so a
    /// running one is stopped.
    #[test]
    #[serial_test::serial]
    fn a_fragment_path_spelled_through_the_real_home_is_the_unit_cfgd_wrote() {
        let root = TempDir::new().expect("tempdir");
        let real = root.path().join("real");
        let home = root.path().join("link");
        std::fs::create_dir_all(real.join(SYSTEMD_USER_DIR)).unwrap();
        std::os::unix::fs::symlink(&real, &home).unwrap();
        let _home_g = crate::with_test_home_guard(&home);
        let placement = UnitPlacement {
            dir: home.join(SYSTEMD_USER_DIR),
            manager_path: Some(vec![home.join(SYSTEMD_USER_DIR)]),
            fallback: None,
        };
        let fragment = real.join(SYSTEMD_USER_DIR).join(UNIT_FILE_NAME);
        assert!(placement.writes_unit_at(crate::Scope::User, std::slice::from_ref(&fragment)));
        let state = UnitState {
            load_state: "loaded".into(),
            active_state: "active".into(),
            fragment_path: fragment,
        };
        assert_eq!(
            orphan_verdict(
                &state,
                |path| placement.writes_unit_at(crate::Scope::User, &[path.to_path_buf()]),
                |_| true
            ),
            OrphanVerdict::Stop
        );
        let elsewhere = real.join("other/systemd/user").join(UNIT_FILE_NAME);
        std::fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
        assert!(!placement.writes_unit_at(crate::Scope::User, &[elsewhere]));
    }

    /// The same through a whole uninstall: the manager answers its unit path
    /// through the symlinked home and reports the deleted unit's
    /// `FragmentPath` through the real one, and the running unit is stopped.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_stops_a_hand_deleted_unit_the_manager_names_through_the_real_home() {
        let root = TempDir::new().expect("tempdir");
        let real = root.path().join("real");
        let home = root.path().join("link");
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, &home).unwrap();
        let _home_g = crate::with_test_home_guard(&home);
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let (unit, _wants) = plant_home_unit(&home, EARLIER_UNIT);
        std::fs::remove_file(&unit).unwrap();
        let manager = SystemdUserManagerShim::still_running_the_unit(
            &home_unit_path(&home),
            &real.join(SYSTEMD_USER_DIR).join(UNIT_FILE_NAME),
        );

        let uninstalled = uninstall_systemd_service(crate::Scope::User).expect("uninstall");

        assert!(uninstalled.removed, "{:?}", uninstalled.notes);
        assert!(
            manager.argv_log().contains("--user stop cfgd.service\n"),
            "{}",
            manager.argv_log()
        );
    }

    /// Plant each shape of mask systemd reads at `unit`: a symlink to
    /// `/dev/null`, as `systemctl mask` writes it, and an empty file.
    fn plant_mask(unit: &Path, empty_file: bool) {
        std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
        if empty_file {
            std::fs::write(unit, "").unwrap();
        } else {
            std::os::unix::fs::symlink("/dev/null", unit).unwrap();
        }
    }

    /// A symlink to `/dev/null`, a chain of symlinks ending there, and an
    /// empty file are masks; a unit with content, a symlink to it, and
    /// nothing at all are not.
    #[test]
    fn a_mask_is_a_link_to_dev_null_or_an_empty_file() {
        let dir = TempDir::new().expect("tempdir");
        for (name, empty_file) in [("link.service", false), ("empty.service", true)] {
            plant_mask(&dir.path().join(name), empty_file);
            assert!(is_mask(&dir.path().join(name)), "{name}");
        }
        let chain = dir.path().join("chain.service");
        std::os::unix::fs::symlink(dir.path().join("link.service"), &chain).unwrap();
        let longer = dir.path().join("longer.service");
        std::os::unix::fs::symlink(&chain, &longer).unwrap();
        for through_links in [&chain, &longer] {
            assert!(is_mask(through_links), "{through_links:?}");
        }
        let unit = dir.path().join("unit.service");
        std::fs::write(&unit, EARLIER_UNIT).unwrap();
        let to_unit = dir.path().join("to-unit.service");
        std::os::unix::fs::symlink(&unit, &to_unit).unwrap();
        for not_a_mask in [unit, to_unit, dir.path().join("absent.service")] {
            assert!(!is_mask(&not_a_mask), "{not_a_mask:?}");
        }
    }

    /// A mask in the user unit's own place is an administrator's: the
    /// uninstall leaves it, disables and stops nothing, reports no removal
    /// and names it on one Info line, for both shapes of mask.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_leaves_a_mask_in_the_user_units_place() {
        for empty_file in [false, true] {
            let home = TempDir::new().expect("tempdir");
            let _home_g = crate::with_test_home_guard(home.path());
            let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
            let mask = home.path().join(SYSTEMD_USER_DIR).join(UNIT_FILE_NAME);
            plant_mask(&mask, empty_file);
            let manager = uninstall_fixture(home.path(), "disable", "unused");

            let uninstalled = uninstall_systemd_service(crate::Scope::User).expect("uninstall");

            assert!(
                !uninstalled.removed && !uninstalled.stopped,
                "{:?}",
                uninstalled.notes
            );
            assert!(is_mask(&mask), "the mask is still there");
            assert_eq!(
                rendered(&uninstalled.notes).trim(),
                "◉ Left the mask ~/.config/systemd/user/cfgd.service in place — cfgd never writes a mask; `systemctl --user unmask cfgd.service` removes it"
            );
            assert_eq!(
                manager.argv_log().trim(),
                "--user show --property=UnitPath",
                "nothing is disabled, stopped or reloaded"
            );
        }
    }

    /// The same at system scope, through a placement rooted under a temp dir:
    /// the mask in `/etc/systemd/system` stays, no `systemctl` verb runs, and
    /// the line names the system-scope unmask.
    #[test]
    #[serial_test::serial]
    fn a_system_uninstall_leaves_a_mask_in_the_units_place() {
        for empty_file in [false, true] {
            let root = TempDir::new().expect("tempdir");
            let (placement, _booted) = rooted_system_placement(root.path(), true);
            let mask = placement.unit_file();
            plant_mask(&mask, empty_file);
            let manager = system_manager_holding(root.path(), "inactive", &mask);

            let uninstalled =
                uninstall_systemd_unit(placement, crate::Scope::System).expect("uninstall");

            assert!(
                !uninstalled.removed && !uninstalled.stopped,
                "{:?}",
                uninstalled.notes
            );
            assert!(is_mask(&mask), "the mask is still there");
            let notes = rendered(&uninstalled.notes);
            assert!(
                notes.trim().starts_with("◉ Left the mask ")
                    && notes.contains("`systemctl unmask cfgd.service` removes it")
                    && uninstalled.notes.len() == 1,
                "{notes}"
            );
            assert_eq!(manager.argv_log().trim(), "", "no systemctl verb runs");
        }
    }

    /// An install whose unit would go where a mask is refuses with the typed
    /// error naming the mask and the unmask command, and leaves the mask: a
    /// write would replace it and so unmask the service.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn an_install_refuses_to_replace_a_mask_in_the_units_place() {
        for empty_file in [false, true] {
            let home = TempDir::new().expect("tempdir");
            let _home_g = crate::with_test_home_guard(home.path());
            let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
            let unit_dir = home.path().join(SYSTEMD_USER_DIR);
            let mask = unit_dir.join(UNIT_FILE_NAME);
            plant_mask(&mask, empty_file);
            let _manager = manager_answering(&[&unit_dir, Path::new("/etc/systemd/user")]);
            let config = home.path().join("cfgd.yaml");
            std::fs::write(&config, "apiVersion: cfgd.io/v1alpha1\n").unwrap();

            let err = install_systemd_service(
                &PathBuf::from("/usr/local/bin/cfgd"),
                &config,
                None,
                crate::Scope::User,
                &DaemonDirOverrides::default(),
            )
            .expect_err("a mask refuses the install");

            assert!(
                matches!(
                    *err.error,
                    crate::errors::CfgdError::Daemon(DaemonError::ServiceMasked { ref path, ref remedy })
                        if path.as_deref().map(Path::new) == Some(mask.as_path()) && remedy == "`systemctl --user unmask cfgd.service` removes it"
                ),
                "{err}"
            );
            assert!(
                err.to_string()
                    .contains("`systemctl --user unmask cfgd.service`"),
                "{err}"
            );
            assert!(is_mask(&mask), "the mask is still there");
        }
    }

    /// A mask in the other home unit directory the manager loads is left
    /// untouched by the uninstall, on a line that names it as a mask and does
    /// not say the manager loads it.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_mask_in_the_second_home_directory_is_left_and_not_called_loaded() {
        for empty_file in [false, true] {
            let home = TempDir::new().expect("tempdir");
            let _home_g = crate::with_test_home_guard(home.path());
            let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
            let data = home.path().join(SYSTEMD_USER_DATA_DIR);
            let mask = data.join(UNIT_FILE_NAME);
            plant_mask(&mask, empty_file);
            let _manager = SystemdUserManagerShim::answering(&format!(
                "{} /etc/systemd/user {}",
                home_unit_dir(home.path()),
                data.display()
            ));

            let uninstalled = uninstall_systemd_service(crate::Scope::User).expect("uninstall");

            assert!(is_mask(&mask), "the mask is still there");
            let notes = rendered(&uninstalled.notes);
            assert_eq!(
                notes.trim(),
                "◉ Left the mask ~/.local/share/systemd/user/cfgd.service in place — cfgd never writes a mask; delete ~/.local/share/systemd/user/cfgd.service to remove it"
            );
            assert!(!uninstalled.removed, "{notes}");
        }
    }

    /// An install for `home` at user scope, writing nothing it was not asked
    /// to, answering what [`install_systemd_service`] answered.
    #[cfg(target_os = "linux")]
    fn install_for(home: &Path) -> super::super::ServiceResult<super::super::InstalledService> {
        let config = home.join("cfgd.yaml");
        std::fs::write(&config, "apiVersion: cfgd.io/v1alpha1\n").unwrap();
        install_systemd_service(
            &PathBuf::from("/usr/local/bin/cfgd"),
            &config,
            None,
            crate::Scope::User,
            &DaemonDirOverrides::default(),
        )
    }

    /// The path and remedy a refused install names.
    #[cfg(target_os = "linux")]
    fn masked(err: &crate::errors::ServiceVerbError) -> (Option<PathBuf>, String) {
        match &*err.error {
            crate::errors::CfgdError::Daemon(DaemonError::ServiceMasked { path, remedy }) => {
                (path.as_ref().map(PathBuf::from), remedy.clone())
            }
            other => panic!("not a mask refusal: {other}"),
        }
    }

    /// A mask in the second home directory the manager loads, which the unit
    /// cfgd writes to the configuration directory would override: the
    /// manager reports `LoadState=masked`, the install refuses naming that
    /// mask and saying to delete it (a plain `unmask` leaves it), and writes
    /// nothing.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn an_install_refuses_a_mask_the_manager_reads_in_the_second_home_directory() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let data = home.path().join(SYSTEMD_USER_DATA_DIR);
        let mask = data.join(UNIT_FILE_NAME);
        plant_mask(&mask, false);
        let manager = SystemdUserManagerShim::masking_the_unit(
            &format!(
                "{} /etc/systemd/user {}",
                home_unit_dir(home.path()),
                data.display()
            ),
            &mask,
        );

        let err = install_for(home.path()).expect_err("the mask refuses the install");

        assert_eq!(
            masked(&err),
            (
                Some(mask.clone()),
                format!("delete {} to remove it", mask.display())
            )
        );
        assert!(
            !home
                .path()
                .join(SYSTEMD_USER_DIR)
                .join(UNIT_FILE_NAME)
                .exists(),
            "no unit was written"
        );
        assert_eq!(
            manager.argv_log(),
            "--user show --property=UnitPath\n--user show -p LoadState,ActiveState,FragmentPath cfgd.service\n"
        );
    }

    /// systemd 245 and older answer `FragmentPath=/dev/null` for a masked
    /// unit (the `Loaded: masked (/dev/null; bad)` line), and an empty
    /// `FragmentPath` names nothing. Neither is a `cfgd.service` anyone could
    /// delete, so the refusal names the mask the install finds in a directory
    /// it knows of, here the second home unit directory.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_masked_answer_naming_no_mask_file_refuses_through_the_mask_in_a_known_directory() {
        for fragment in ["/dev/null", ""] {
            let home = TempDir::new().expect("tempdir");
            let _home_g = crate::with_test_home_guard(home.path());
            let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
            let data = home.path().join(SYSTEMD_USER_DATA_DIR);
            let mask = data.join(UNIT_FILE_NAME);
            plant_mask(&mask, false);
            let _manager = SystemdUserManagerShim::masking_the_unit(
                &format!("{} {}", home_unit_dir(home.path()), data.display()),
                Path::new(fragment),
            );

            let err = install_for(home.path()).expect_err("the mask refuses the install");

            assert_eq!(
                masked(&err),
                (
                    Some(mask.clone()),
                    format!("delete {} to remove it", mask.display())
                ),
                "FragmentPath={fragment}"
            );
            assert!(is_mask(&mask), "the mask is still there");
        }
    }

    /// A masked answer whose mask cannot be located (`FragmentPath=/dev/null`
    /// with no mask in any directory the install knows of, or a
    /// `FragmentPath` naming some other file) refuses without naming a file
    /// to delete, and points at `systemctl --user status cfgd.service`.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_masked_answer_with_no_mask_file_to_be_found_names_no_file_to_delete() {
        let other = TempDir::new().expect("tempdir");
        let foreign = other.path().join("something-else.service");
        std::fs::write(&foreign, "").unwrap();
        for fragment in [Path::new("/dev/null"), Path::new(""), foreign.as_path()] {
            let home = TempDir::new().expect("tempdir");
            let _home_g = crate::with_test_home_guard(home.path());
            let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
            let _manager =
                SystemdUserManagerShim::masking_the_unit(&home_unit_dir(home.path()), fragment);

            let err = install_for(home.path()).expect_err("the masked answer refuses");

            assert_eq!(
                masked(&err),
                (
                    None,
                    "`systemctl --user status cfgd.service` shows where the mask is".to_string()
                ),
                "FragmentPath={}",
                fragment.display()
            );
            assert_eq!(
                err.error.to_string(),
                "daemon error: cfgd.service is masked, so no unit was written; \
                 `systemctl --user status cfgd.service` shows where the mask is",
            );
            assert!(
                !home
                    .path()
                    .join(SYSTEMD_USER_DIR)
                    .join(UNIT_FILE_NAME)
                    .exists(),
                "no unit was written"
            );
        }
        assert!(foreign.exists(), "the foreign file is untouched");
    }

    /// A manager that cannot be asked: the install looks in every directory
    /// it knows of, the placement's own and both home unit directories, and
    /// refuses a mask in any of them. With no answer naming the
    /// configuration directory `unmask` acts on, the remedy is deleting the
    /// file. Only the unit-path question runs.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn an_install_the_manager_cannot_answer_refuses_a_mask_in_a_directory_it_knows() {
        for dir in [SYSTEMD_USER_DIR, SYSTEMD_USER_DATA_DIR] {
            let home = TempDir::new().expect("tempdir");
            let _home_g = crate::with_test_home_guard(home.path());
            let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
            let mask = home.path().join(dir).join(UNIT_FILE_NAME);
            plant_mask(&mask, true);
            let manager = SystemdUserManagerShim::answering_and_failing(
                "unused",
                "UnitPath",
                "Failed to connect to bus: No medium found",
            );

            let err = install_for(home.path()).expect_err("the mask refuses the install");

            assert_eq!(
                masked(&err),
                (
                    Some(mask.clone()),
                    format!("delete {} to remove it", mask.display())
                ),
                "{dir}"
            );
            assert!(is_mask(&mask), "{dir}: the mask is still there");
            assert_eq!(
                manager.argv_log(),
                "--user show --property=UnitPath\n",
                "{dir}"
            );
        }
    }

    /// With no mask anywhere the install writes the unit as before, asking
    /// the manager two questions: where it loads units, and what it holds
    /// for `cfgd.service`.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn an_install_with_no_mask_asks_the_manager_once_more_and_writes_the_unit() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let manager = SystemdUserManagerShim::loading_from_the_home(home.path());

        let installed = install_for(home.path()).expect("install");

        assert_eq!(
            installed.path,
            home.path().join(SYSTEMD_USER_DIR).join(UNIT_FILE_NAME)
        );
        assert!(installed.path.is_file());
        assert_eq!(
            manager.argv_log(),
            "--user show --property=UnitPath\n--user show -p LoadState,ActiveState,FragmentPath cfgd.service\n"
        );
    }

    /// A reinstall over a unit the manager is running rewrites the unit and
    /// restarts the service onto it: `enable --now` would leave the running
    /// daemon on the unit it loaded. A first install keeps `enable --now`.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_reinstall_over_a_running_unit_restarts_the_service_onto_the_new_unit() {
        let home = TempDir::new().expect("tempdir");
        let runtime = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let _runtime = crate::with_test_dir_env(
            "XDG_RUNTIME_DIR",
            Some(&runtime.path().display().to_string()),
        );
        let unit = home.path().join(SYSTEMD_USER_DIR).join(UNIT_FILE_NAME);
        let manager = SystemdUserManagerShim::still_running_the_unit(
            &format!(
                "{} /etc/systemd/user",
                home.path().join(SYSTEMD_USER_DIR).display()
            ),
            &unit,
        );

        let installed = install_for(home.path()).expect("install");
        let start =
            super::super::start_daemon_service(crate::Scope::User, &installed).expect("start");

        assert!(
            installed.was_running,
            "the manager answered the service active"
        );
        assert!(start.started);
        assert_eq!(
            start.notes,
            [ServiceNote::new(Role::Ok, "Daemon service started")]
        );
        assert_eq!(
            manager.argv_log(),
            "--user show --property=UnitPath\n\
             --user show -p LoadState,ActiveState,FragmentPath cfgd.service\n\
             --user daemon-reload\n\
             --user enable cfgd.service\n\
             --user restart cfgd.service\n"
        );
    }

    /// A reinstall over a running unit whose restart fails, for each way it
    /// can fail: a `daemon-reload` or an `enable` that fails before the
    /// restart leaves the old service running untouched; a `restart` that
    /// fails while the manager still answers `ActiveState=active` never
    /// stopped it; one after which the manager answers `activating` (an
    /// auto-restart of a service whose new start failed) is no longer the old
    /// process. The first three report `running_previous`, naming the step
    /// that failed and every step after it, in order; the last reports the
    /// failure and the lingering remedy.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_reinstall_whose_restart_fails_says_whether_the_previous_service_still_runs() {
        for (active_state, failing, previous, remaining) in [
            (
                "active",
                "daemon-reload",
                true,
                &[
                    "systemctl --user daemon-reload",
                    "systemctl --user enable cfgd.service",
                    "systemctl --user restart cfgd.service",
                ][..],
            ),
            (
                "active",
                "enable",
                true,
                &[
                    "systemctl --user enable cfgd.service",
                    "systemctl --user restart cfgd.service",
                ][..],
            ),
            (
                "active",
                "restart",
                true,
                &["systemctl --user restart cfgd.service"][..],
            ),
            ("activating", "restart", false, &[][..]),
        ] {
            let home = TempDir::new().expect("tempdir");
            let runtime = TempDir::new().expect("tempdir");
            let _home_g = crate::with_test_home_guard(home.path());
            let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
            let _runtime = crate::with_test_dir_env(
                "XDG_RUNTIME_DIR",
                Some(&runtime.path().display().to_string()),
            );
            let unit = home.path().join(SYSTEMD_USER_DIR).join(UNIT_FILE_NAME);
            let manager = SystemdUserManagerShim::holding_the_unit(
                &format!(
                    "{} /etc/systemd/user",
                    home.path().join(SYSTEMD_USER_DIR).display()
                ),
                active_state,
                &unit,
                Some((failing, "Access denied")),
            );

            let installed = install_for(home.path()).expect("install");
            let start =
                super::super::start_daemon_service(crate::Scope::User, &installed).expect("start");

            let case = format!("{active_state} {failing}");
            assert!(installed.was_running, "{case}");
            assert!(!start.started && !start.refused, "{case}");
            assert_eq!(start.running_previous, previous, "{case}");
            let failed_args = match failing {
                "daemon-reload" => "daemon-reload",
                "enable" => "enable cfgd.service",
                _ => "restart cfgd.service",
            };
            let failure = ServiceNote::new(
                Role::Warn,
                format!("systemctl --user {failed_args} failed: Access denied"),
            );
            let expected = if previous {
                let mut failed_argv = vec!["--user"];
                failed_argv.extend(failed_args.split(' '));
                let note = running_previous_note(crate::Scope::User, &failed_argv);
                assert_eq!(
                    note.hint.as_ref().expect("hint").commands,
                    remaining,
                    "{case}"
                );
                vec![failure, note]
            } else {
                vec![
                    failure,
                    ServiceNote::new(Role::Warn, LINGER_SESSION_STATE).remedy(),
                ]
            };
            assert_eq!(start.notes, expected, "{case}");
            let log = manager.argv_log();
            assert_eq!(
                log.matches("LoadState").count(),
                if failing == "restart" { 2 } else { 1 },
                "only a failed restart asks the manager again: {log}"
            );
        }
        let note =
            running_previous_note(crate::Scope::User, &["--user", "restart", "cfgd.service"]);
        assert_eq!(
            note.subject,
            "cfgd.service is still running its previous definition"
        );
        assert_eq!(
            running_previous_note(crate::Scope::System, &["enable", "cfgd.service"])
                .hint
                .expect("hint")
                .commands,
            [
                "systemctl enable cfgd.service",
                "systemctl restart cfgd.service"
            ]
        );
    }

    /// `systemctl mask --runtime` at system scope, in `/run/systemd/system`,
    /// which a unit in `/etc/systemd/system` would override: the system
    /// manager reports it masked, and the refusal names the runtime mask and
    /// `systemctl unmask --runtime cfgd.service`.
    #[test]
    #[serial_test::serial]
    fn a_system_install_refuses_a_runtime_mask() {
        let root = TempDir::new().expect("tempdir");
        let (placement, _booted) = rooted_system_placement(root.path(), true);
        let mask = root.path().join("run/systemd/system").join(UNIT_FILE_NAME);
        plant_mask(&mask, false);
        let manager =
            SystemdUserManagerShim::masking_the_unit(&rooted_system_unit_path(root.path()), &mask);

        let refused = placement.refuse_a_mask(
            crate::Scope::System,
            placement.ask_unit_state(crate::Scope::System),
        );

        assert!(
            matches!(
                refused,
                Err(DaemonError::ServiceMasked { ref path, ref remedy })
                    if path.as_deref().map(Path::new) == Some(mask.as_path())
                        && remedy == "`systemctl unmask --runtime cfgd.service` removes it"
            ),
            "{refused:?}"
        );
        assert_eq!(
            manager.argv_log(),
            "show -p LoadState,ActiveState,FragmentPath cfgd.service\n"
        );
    }

    /// The three remedies, by the directory a mask is in: `unmask` for the
    /// configuration directory it acts on, `unmask --runtime` for the runtime
    /// directory, deleting the file anywhere else. Read off a systemd 259
    /// user manager's real search path, and off the system directories.
    #[test]
    fn a_mask_is_removed_by_unmask_only_in_the_directory_it_acts_on() {
        let path = fixture("unit_path_systemd259.txt");
        let user = UnitPlacement {
            dir: PathBuf::from("/root/.config/systemd/user"),
            manager_path: Some(path),
            fallback: None,
        };
        for (dir, remedy) in [
            (
                "/root/.config/systemd/user",
                "`systemctl --user unmask cfgd.service` removes it",
            ),
            (
                "/run/user/0/systemd/user",
                "`systemctl --user unmask --runtime cfgd.service` removes it",
            ),
            (
                "/root/.local/share/systemd/user",
                "delete MASK to remove it",
            ),
            ("/etc/systemd/user", "delete MASK to remove it"),
        ] {
            let mask = Path::new(dir).join(UNIT_FILE_NAME);
            assert_eq!(
                user.mask_remedy(crate::Scope::User, &mask, "MASK"),
                remedy,
                "{dir}"
            );
        }
        let unanswered = UnitPlacement {
            manager_path: None,
            ..user
        };
        assert_eq!(
            unanswered.mask_remedy(
                crate::Scope::User,
                &Path::new("/root/.config/systemd/user").join(UNIT_FILE_NAME),
                "MASK"
            ),
            "delete MASK to remove it",
            "with no answer, no directory is known to be the one unmask acts on"
        );

        let root = TempDir::new().expect("tempdir");
        let (system, _run) = rooted_system_placement(root.path(), true);
        for (dir, remedy) in [
            (
                "etc/systemd/system",
                "`systemctl unmask cfgd.service` removes it",
            ),
            (
                "run/systemd/system",
                "`systemctl unmask --runtime cfgd.service` removes it",
            ),
            ("usr/lib/systemd/system", "delete MASK to remove it"),
        ] {
            let mask = root.path().join(dir).join(UNIT_FILE_NAME);
            assert_eq!(
                system.mask_remedy(crate::Scope::System, &mask, "MASK"),
                remedy,
                "{dir}"
            );
        }
    }

    /// A mask an earlier release's home directory holds, which the manager
    /// does not load, masks nothing: it is left in place on the same kind of
    /// Info line as any other mask, saying to delete it, and is not called a
    /// stray symlink or a differing file.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_mask_in_an_earlier_home_directory_the_manager_does_not_load_is_left_on_an_info_line() {
        for empty_file in [false, true] {
            let home = TempDir::new().expect("tempdir");
            let _home_g = crate::with_test_home_guard(home.path());
            let mask = home.path().join(SYSTEMD_USER_DIR).join(UNIT_FILE_NAME);
            plant_mask(&mask, empty_file);
            let xdg = home.path().join("xdg/systemd/user");
            let placement = UnitPlacement {
                dir: xdg.clone(),
                manager_path: Some(vec![xdg, PathBuf::from("/etc/systemd/user")]),
                fallback: None,
            };
            let mut notes = Vec::new();

            assert!(!placement.retire_with(&mut notes, |_| panic!("nothing is removed")));

            assert!(is_mask(&mask));
            assert_eq!(
                rendered(&notes).trim(),
                "◉ Left the mask ~/.config/systemd/user/cfgd.service in place — the systemd user manager does not load it, so it masks nothing; delete ~/.config/systemd/user/cfgd.service to remove it"
            );
        }
    }

    /// A dangling link's target is read from the wants directory's real
    /// path: through a wants directory that is a symlink staying inside the
    /// unit directory, a `..` chain that lands on the unit is removed even
    /// where the plain join folds to somewhere else, and one whose directory
    /// does not exist is kept.
    #[test]
    #[serial_test::serial]
    fn a_link_target_is_read_from_the_real_path_of_its_wants_directory() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let unit_dir = home.path().join(SYSTEMD_USER_DIR);
        let placement = UnitPlacement {
            dir: unit_dir.clone(),
            manager_path: None,
            fallback: None,
        };
        let wants = unit_dir.join("default.target.wants");
        for (real, target, removed) in [
            ("links/wants", "../../cfgd.service", true),
            ("x/y/z", "../../../cfgd.service", true),
            ("links/wants", "../gone/cfgd.service", false),
        ] {
            let real = unit_dir.join(real);
            std::fs::create_dir_all(&real).unwrap();
            if std::fs::symlink_metadata(&wants).is_ok() {
                std::fs::remove_file(&wants).unwrap();
            }
            std::os::unix::fs::symlink(&real, &wants).unwrap();
            let spellings = link_target_spellings(&wants, Path::new(target));
            assert_eq!(
                spellings,
                vec![
                    wants.join(target),
                    std::fs::canonicalize(&real).unwrap().join(target)
                ]
            );
            let link = real.join(UNIT_FILE_NAME);
            std::os::unix::fs::symlink(target, &link).unwrap();
            let mut notes = Vec::new();
            assert_eq!(
                placement.remove_dangling_wants_links(crate::Scope::User, &mut notes),
                removed,
                "{target}: {notes:?}"
            );
            assert_eq!(
                std::fs::symlink_metadata(&link).is_err(),
                removed,
                "{target}"
            );
            if !removed {
                std::fs::remove_file(&link).unwrap();
            }
        }
    }

    /// A hand-deleted unit stopped by name and a cfgd-written second copy
    /// removed: the copy goes first, so it does not count as a unit that
    /// remains, but the line saying what was stopped reads first.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_reports_what_it_stopped_before_what_became_of_a_second_copy() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let (unit, _wants) = plant_home_unit(home.path(), EARLIER_UNIT);
        std::fs::remove_file(&unit).unwrap();
        let data = home.path().join(SYSTEMD_USER_DATA_DIR);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join(UNIT_FILE_NAME), EARLIER_UNIT).unwrap();
        let _manager = SystemdUserManagerShim::still_running_the_unit(
            &format!(
                "{} /etc/systemd/user {}",
                home_unit_dir(home.path()),
                data.display()
            ),
            &unit,
        );

        let uninstalled = uninstall_systemd_service(crate::Scope::User).expect("uninstall");

        assert_eq!(
            rendered(&uninstalled.notes).trim(),
            "◉ Stopped cfgd.service, which the systemd user manager still had loaded\n\
             ◉ Removed ~/.local/share/systemd/user/cfgd.service, a second copy of the unit the systemd user manager loads\n\
             ◉ Removed the dangling link ~/.config/systemd/user/default.target.wants/cfgd.service"
        );
    }

    /// A system placement rooted under `root`, with `root/run` as the systemd
    /// run root, booted with systemd when `booted`, and the guard naming it.
    fn rooted_system_placement(
        root: &Path,
        booted: bool,
    ) -> (UnitPlacement, crate::test_helpers::SystemdRunRootGuard) {
        let placement = UnitPlacement::system_under_root(root);
        std::fs::create_dir_all(placement.dir.join("multi-user.target.wants")).unwrap();
        std::fs::create_dir_all(root.join("run")).unwrap();
        if booted {
            std::fs::create_dir_all(root.join("run/systemd/system")).unwrap();
        }
        let guard = crate::test_helpers::with_systemd_run_root(&root.join("run"));
        (placement, guard)
    }

    /// The unit path a systemd 259 system manager answers, every entry under
    /// `root` (`systemctl show --property=UnitPath` on Ubuntu).
    fn rooted_system_unit_path(root: &Path) -> String {
        [
            "etc/systemd/system.control",
            "run/systemd/system.control",
            "run/systemd/transient",
            "run/systemd/generator.early",
            "etc/systemd/system",
            "etc/systemd/system.attached",
            "run/systemd/system",
            "run/systemd/system.attached",
            "run/systemd/generator",
            "usr/local/lib/systemd/system",
            "usr/lib/systemd/system",
            "run/systemd/generator.late",
        ]
        .iter()
        .map(|dir| root.join(dir).display().to_string())
        .collect::<Vec<_>>()
        .join(" ")
    }

    /// A system manager whose unit path is every system directory under
    /// `root`, holding a loaded `cfgd.service` in `active_state` from
    /// `fragment`. The user-manager stand-in's arms answer a system manager's
    /// questions as well.
    fn system_manager_holding(
        root: &Path,
        active_state: &str,
        fragment: &Path,
    ) -> SystemdUserManagerShim {
        SystemdUserManagerShim::holding_the_unit(
            &rooted_system_unit_path(root),
            active_state,
            fragment,
            None,
        )
    }

    /// A system unit cfgd wrote and someone deleted by hand while systemd
    /// still runs it: the uninstall stops it by name, removes the dangling
    /// `multi-user.target.wants` link, and reloads.
    #[test]
    #[serial_test::serial]
    fn a_system_uninstall_stops_a_service_whose_unit_file_was_deleted_by_hand() {
        let root = TempDir::new().expect("tempdir");
        let (placement, _booted) = rooted_system_placement(root.path(), true);
        let unit = placement.unit_file();
        let link = placement
            .dir
            .join("multi-user.target.wants")
            .join(UNIT_FILE_NAME);
        std::os::unix::fs::symlink(&unit, &link).unwrap();
        let manager = system_manager_holding(root.path(), "active", &unit);

        let uninstalled =
            uninstall_systemd_unit(placement, crate::Scope::System).expect("uninstall");

        assert!(uninstalled.removed && !uninstalled.stopped);
        assert!(std::fs::symlink_metadata(&link).is_err());
        let out = rendered(&uninstalled.notes);
        assert!(
            out.contains("◉ Stopped cfgd.service, which systemd still had loaded"),
            "{out}"
        );
        assert!(out.contains("◉ Removed the dangling link "), "{out}");
        assert_eq!(
            manager.argv_log().trim(),
            "show -p LoadState,ActiveState,FragmentPath cfgd.service\n\
             show --property=UnitPath\n\
             stop cfgd.service\n\
             daemon-reload"
        );
    }

    /// A system manager that gives no unit path cannot say no other
    /// `cfgd.service` remains for its next reload, so a deleted unit cfgd
    /// wrote is left running: no stop, no line, nothing removed.
    #[test]
    #[serial_test::serial]
    fn a_system_manager_that_gives_no_unit_path_leaves_the_unit_running() {
        let root = TempDir::new().expect("tempdir");
        let (placement, _booted) = rooted_system_placement(root.path(), true);
        let manager = SystemdUserManagerShim::holding_the_unit(
            &rooted_system_unit_path(root.path()),
            "active",
            &placement.unit_file(),
            Some((
                "UnitPath",
                "Failed to connect to bus: No such file or directory",
            )),
        );

        let uninstalled =
            uninstall_systemd_unit(placement, crate::Scope::System).expect("uninstall");

        assert!(
            !uninstalled.removed && uninstalled.notes.is_empty(),
            "{:?}",
            uninstalled.notes
        );
        assert_eq!(
            manager.argv_log().trim(),
            "show -p LoadState,ActiveState,FragmentPath cfgd.service\n\
             show --property=UnitPath"
        );
    }

    /// A unit the system manager loads from a directory only it can name (a
    /// runtime `system.control` copy `systemctl set-property --runtime`
    /// writes) remains after cfgd's own file is deleted, so the uninstall
    /// stops nothing.
    #[test]
    #[serial_test::serial]
    fn a_unit_left_in_a_directory_only_the_system_manager_names_is_not_stopped() {
        let root = TempDir::new().expect("tempdir");
        let (placement, _booted) = rooted_system_placement(root.path(), true);
        let control = root.path().join("run/systemd/system.control");
        std::fs::create_dir_all(&control).unwrap();
        std::fs::write(control.join(UNIT_FILE_NAME), "[Unit]\n").unwrap();
        let manager = system_manager_holding(root.path(), "active", &placement.unit_file());

        let uninstalled =
            uninstall_systemd_unit(placement, crate::Scope::System).expect("uninstall");

        assert!(!uninstalled.removed, "{:?}", uninstalled.notes);
        assert!(
            !manager.argv_log().contains("stop"),
            "{}",
            manager.argv_log()
        );
    }

    /// The deb and rpm install and enable `/usr/lib/systemd/system/cfgd.service`.
    /// A system uninstall finding no unit of cfgd's own never stops the
    /// packaged unit systemd runs, says nothing, and counts nothing removed.
    #[test]
    #[serial_test::serial]
    fn a_system_uninstall_leaves_a_packaged_unit_running() {
        let root = TempDir::new().expect("tempdir");
        let (placement, _booted) = rooted_system_placement(root.path(), true);
        let packaged = root
            .path()
            .join("usr/lib/systemd/system")
            .join(UNIT_FILE_NAME);
        std::fs::create_dir_all(packaged.parent().unwrap()).unwrap();
        std::fs::write(&packaged, "[Unit]\n").unwrap();
        let manager = system_manager_holding(root.path(), "active", &packaged);

        let uninstalled =
            uninstall_systemd_unit(placement, crate::Scope::System).expect("uninstall");

        assert!(
            !uninstalled.removed && uninstalled.notes.is_empty(),
            "{:?}",
            uninstalled.notes
        );
        assert_eq!(
            manager.argv_log().trim(),
            "show -p LoadState,ActiveState,FragmentPath cfgd.service"
        );
    }

    /// `systemctl edit --full cfgd.service` copies the packaged unit to
    /// `/etc/systemd/system/cfgd.service`, where systemd then loads it from.
    /// With that copy deleted and the packaged unit still installed, the unit
    /// systemd runs is no orphan: the next reload loads the packaged file, so
    /// the uninstall stops nothing and removes nothing.
    #[test]
    #[serial_test::serial]
    fn a_deleted_edit_full_copy_of_the_packaged_unit_is_not_stopped() {
        let root = TempDir::new().expect("tempdir");
        let (placement, _booted) = rooted_system_placement(root.path(), true);
        let packaged = root
            .path()
            .join("usr/lib/systemd/system")
            .join(UNIT_FILE_NAME);
        std::fs::create_dir_all(packaged.parent().unwrap()).unwrap();
        std::fs::write(&packaged, "[Unit]\n").unwrap();
        let manager = system_manager_holding(root.path(), "active", &placement.unit_file());

        let uninstalled =
            uninstall_systemd_unit(placement, crate::Scope::System).expect("uninstall");

        assert!(
            !uninstalled.removed && uninstalled.notes.is_empty(),
            "{:?}",
            uninstalled.notes
        );
        let argv = manager.argv_log();
        assert!(!argv.contains("stop"), "{argv}");
        assert!(!argv.contains("daemon-reload"), "{argv}");
    }

    /// On a host not booted with systemd, a system uninstall removes the unit
    /// file and the `multi-user.target.wants` link that dangles once it is
    /// gone, and spawns no `systemctl` even with one standing in.
    #[test]
    #[serial_test::serial]
    fn a_system_uninstall_on_a_host_not_booted_with_systemd_runs_no_systemctl() {
        let root = TempDir::new().expect("tempdir");
        let (placement, _not_booted) = rooted_system_placement(root.path(), false);
        let unit = placement.unit_file();
        std::fs::write(&unit, "[Unit]\n").unwrap();
        let link = placement
            .dir
            .join("multi-user.target.wants")
            .join(UNIT_FILE_NAME);
        std::os::unix::fs::symlink(&unit, &link).unwrap();
        let systemctl = crate::test_helpers::ToolShim::install(crate::SYSTEMCTL_BIN_ENV, 0, "", "");

        let uninstalled =
            uninstall_systemd_unit(placement, crate::Scope::System).expect("uninstall");

        assert!(uninstalled.removed && !uninstalled.stopped);
        assert!(std::fs::symlink_metadata(&unit).is_err());
        assert!(std::fs::symlink_metadata(&link).is_err());
        assert_eq!(systemctl.invocation_count(), 0, "{}", systemctl.argv_log());
    }

    /// Under test a system uninstall through the production placement stops
    /// before it removes anything, since that placement names the host's own
    /// `/etc/systemd/system`.
    #[test]
    #[should_panic(expected = "a test reached a system-scope daemon service install or uninstall")]
    fn a_system_uninstall_through_the_host_placement_is_refused_under_test() {
        let run_root = TempDir::new().expect("tempdir");
        let _booted = crate::test_helpers::with_systemd_run_root(run_root.path());
        assert!(
            std::fs::symlink_metadata("/etc/systemd/system/cfgd.service").is_err(),
            "this host has a system cfgd unit, which a broken refusal would remove"
        );
        let _ = uninstall_systemd_service(crate::Scope::System);
    }

    /// `systemctl show` prints `Key=Value` lines in any order; a string
    /// property keeps its spaces, an empty one is empty, and an answer
    /// missing a property is none.
    #[test]
    fn the_unit_state_answer_reads_its_three_properties() {
        assert_eq!(
            parse_unit_state(
                b"FragmentPath=/home/a b/.config/systemd/user/cfgd.service\nLoadState=loaded\nActiveState=active\n"
            ),
            Some(UnitState {
                load_state: "loaded".into(),
                active_state: "active".into(),
                fragment_path: PathBuf::from("/home/a b/.config/systemd/user/cfgd.service"),
            })
        );
        assert_eq!(
            parse_unit_state(b"LoadState=not-found\nActiveState=inactive\nFragmentPath=\n")
                .map(|s| s.fragment_path),
            Some(PathBuf::new())
        );
        assert_eq!(
            parse_unit_state(b"LoadState=loaded\nActiveState=active\n"),
            None
        );
        assert_eq!(parse_unit_state(b""), None);
        assert_eq!(
            systemd_unit_state_argv(crate::Scope::User),
            [
                "--user",
                "show",
                "-p",
                "LoadState,ActiveState,FragmentPath",
                "cfgd.service"
            ]
        );
        assert_eq!(
            systemd_unit_state_argv(crate::Scope::System),
            [
                "show",
                "-p",
                "LoadState,ActiveState,FragmentPath",
                "cfgd.service"
            ]
        );
    }

    /// systemd is the init system only where `/run/systemd/system` is a
    /// directory, or a symlink to one as `[ -d ]` reads it: a file there, a
    /// dangling symlink, or nothing, is a host booted without it.
    #[test]
    fn the_system_manager_runs_only_where_its_boot_directory_is() {
        let root = TempDir::new().expect("tempdir");
        let _run = crate::test_helpers::with_systemd_run_root(root.path());
        assert!(!system_manager_running());
        std::fs::create_dir_all(root.path().join("systemd")).unwrap();
        std::fs::write(root.path().join("systemd/system"), "").unwrap();
        assert!(!system_manager_running());
        std::fs::remove_file(root.path().join("systemd/system")).unwrap();
        let real = root.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(root.path().join("gone"), root.path().join("systemd/system"))
            .unwrap();
        assert!(!system_manager_running());
        std::fs::remove_file(root.path().join("systemd/system")).unwrap();
        std::os::unix::fs::symlink(&real, root.path().join("systemd/system")).unwrap();
        assert!(system_manager_running());
        std::fs::remove_file(root.path().join("systemd/system")).unwrap();
        std::fs::create_dir(root.path().join("systemd/system")).unwrap();
        assert!(system_manager_running());
    }

    /// A system-scope start on a host not booted with systemd runs no
    /// `systemctl`: one Warn line says so, names the `systemctl enable` a
    /// later boot under systemd starts the unit from, and marks the line as
    /// naming what to run.
    #[test]
    #[serial_test::serial]
    fn a_system_scope_start_on_a_host_not_booted_with_systemd_spawns_nothing() {
        let root = TempDir::new().expect("tempdir");
        let _run = crate::test_helpers::with_systemd_run_root(root.path());
        let systemctl = crate::test_helpers::ToolShim::install(crate::SYSTEMCTL_BIN_ENV, 0, "", "");

        let start = start_systemd_service(crate::Scope::System, false);

        assert!(!start.started);
        assert!(start.notes.iter().all(|n| n.remedy), "{:?}", start.notes);
        assert_eq!(
            rendered(&start.notes).trim(),
            "⚠ This host was not booted with systemd — daemon installed but not started\n\n\
             → Enable it for the next boot under systemd with `systemctl enable cfgd.service`"
        );
        assert_eq!(systemctl.argv_log(), "");
    }

    /// A link whose target cannot be looked at for any reason but its absence
    /// is no dangling link: a link that loops back on itself stays.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_link_that_loops_is_not_dangling() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let wants = home
            .path()
            .join(SYSTEMD_USER_DIR)
            .join("default.target.wants");
        std::fs::create_dir_all(&wants).unwrap();
        let link = wants.join(UNIT_FILE_NAME);
        std::os::unix::fs::symlink(&link, &link).unwrap();
        let placement = UnitPlacement {
            dir: home.path().join(SYSTEMD_USER_DIR),
            manager_path: None,
            fallback: None,
        };
        let mut notes = Vec::new();
        assert!(!placement.remove_dangling_wants_links(crate::Scope::User, &mut notes));
        assert!(std::fs::symlink_metadata(&link).is_ok() && notes.is_empty());
    }

    /// A wants directory that is itself a symlink is followed only into a
    /// directory cfgd writes units to: one reaching another directory keeps
    /// its dangling link, one resolving inside the placement's directory has
    /// it removed.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_symlinked_wants_directory_is_followed_only_into_a_directory_cfgd_writes() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let unit_dir = home.path().join(SYSTEMD_USER_DIR);
        std::fs::create_dir_all(&unit_dir).unwrap();
        let placement = UnitPlacement {
            dir: unit_dir.clone(),
            manager_path: None,
            fallback: None,
        };
        let outside = home.path().join("elsewhere/default.target.wants");
        let inside = unit_dir.join("kept-wants");
        for (target, removed) in [(&outside, false), (&inside, true)] {
            std::fs::create_dir_all(target).unwrap();
            let link = target.join(UNIT_FILE_NAME);
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(unit_dir.join(UNIT_FILE_NAME), &link).unwrap();
            let wants = unit_dir.join("default.target.wants");
            let _ = std::fs::remove_file(&wants);
            std::os::unix::fs::symlink(target, &wants).unwrap();

            let mut notes = Vec::new();
            assert_eq!(
                placement.remove_dangling_wants_links(crate::Scope::User, &mut notes),
                removed,
                "{target:?}: {notes:?}"
            );
            assert_eq!(
                std::fs::symlink_metadata(&link).is_err(),
                removed,
                "{target:?}"
            );
        }
    }

    /// A dangling link the manager cannot be asked about is removed too: the
    /// unit it named is gone whatever the manager would say. A link whose
    /// target exists is somebody's and stays.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn only_a_dangling_link_is_removed() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let (_unit, wants) = plant_home_unit(home.path(), "[Unit]\n");
        let placement = UnitPlacement {
            dir: home.path().join(".local/share/systemd/user"),
            manager_path: None,
            fallback: None,
        };
        let mut notes = Vec::new();
        assert!(!placement.remove_dangling_wants_links(crate::Scope::User, &mut notes));
        assert!(std::fs::symlink_metadata(&wants).is_ok() && notes.is_empty());
    }

    /// An earlier unit at the home location that the manager never loaded is
    /// removed with no stop and no reload, through a stand-in whose stop
    /// would fail.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_finding_only_a_copy_the_manager_never_loaded_runs_no_stop() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let (unit, _wants) = plant_home_unit(home.path(), EARLIER_UNIT);
        let manager = SystemdUserManagerShim::answering_and_failing(
            &format!(
                "{} /etc/systemd/user",
                home.path().join("manager-config/systemd/user").display()
            ),
            "disable",
            "Unit cfgd.service not loaded.",
        );

        let uninstalled = uninstall_systemd_service(crate::Scope::User).expect("uninstall");

        assert!(uninstalled.removed && !uninstalled.stopped);
        assert!(!unit.exists());
        assert_eq!(
            rendered(&uninstalled.notes).trim(),
            "◉ Removed the earlier unit ~/.config/systemd/user/cfgd.service, which the systemd user manager does not load"
        );
        assert!(
            !manager.argv_log().contains("disable"),
            "{}",
            manager.argv_log()
        );
        assert!(
            !manager.argv_log().contains("daemon-reload"),
            "{}",
            manager.argv_log()
        );
    }

    /// A stop that failed does not block the removal, and the service is
    /// not reported stopped: the unit is gone, but the daemon it ran may
    /// still be running.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_whose_stop_fails_removes_the_unit_and_reports_no_stop() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let unit = home.path().join(SYSTEMD_USER_DIR).join(UNIT_FILE_NAME);
        std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
        std::fs::write(&unit, "[Unit]\n").unwrap();
        let _manager = uninstall_fixture(home.path(), "disable", "Access denied");

        let uninstalled = uninstall_systemd_service(crate::Scope::User).expect("uninstall");

        assert!(uninstalled.removed && !uninstalled.stopped && !uninstalled.stopped_by_name);
        assert!(!unit.exists());
        assert_eq!(
            uninstalled.notes.first(),
            Some(&ServiceNote::new(
                Role::Warn,
                "systemctl --user disable --now cfgd.service failed: Access denied"
            ))
        );
    }

    /// A `disable --now` answering that the manager has no such unit loaded
    /// stopped nothing because nothing ran: the unit is removed and the
    /// service is reported stopped, with no warning.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_whose_stop_finds_the_unit_not_loaded_is_stopped_with_no_warning() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let unit = home.path().join(SYSTEMD_USER_DIR).join(UNIT_FILE_NAME);
        std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
        std::fs::write(&unit, "[Unit]\n").unwrap();
        let _manager = uninstall_fixture(home.path(), "disable", "Unit cfgd.service not loaded.");

        let uninstalled = uninstall_systemd_service(crate::Scope::User).expect("uninstall");

        assert!(uninstalled.removed && uninstalled.stopped);
        assert!(!unit.exists());
        assert!(
            uninstalled.notes.iter().all(|n| n.role != Role::Warn),
            "{:?}",
            uninstalled.notes
        );
    }

    /// The exit-status half of reading a stop as "not loaded": a `disable
    /// --now` exiting 5 (`systemctl`'s translation of the manager's no-such-
    /// unit answer) counts as stopped with no warning whatever it printed,
    /// while exit 1 naming some other unit as not loaded is a failed stop.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_stop_exiting_5_is_not_loaded_and_another_units_not_loaded_text_is_a_failure() {
        for (exit_code, stderr, stopped) in [
            (5, "Failed to disable unit: Access denied", true),
            (1, "Unit dbus.socket not loaded.", false),
        ] {
            let home = TempDir::new().expect("tempdir");
            let _home_g = crate::with_test_home_guard(home.path());
            let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
            let unit = home.path().join(SYSTEMD_USER_DIR).join(UNIT_FILE_NAME);
            std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
            std::fs::write(&unit, "[Unit]\n").unwrap();
            let _manager = SystemdUserManagerShim::answering_and_exiting(
                &format!(
                    "{} /etc/systemd/user",
                    home.path().join(SYSTEMD_USER_DIR).display()
                ),
                "disable",
                exit_code,
                stderr,
            );

            let uninstalled = uninstall_systemd_service(crate::Scope::User).expect("uninstall");

            assert!(uninstalled.removed, "{stderr}");
            assert_eq!(uninstalled.stopped, stopped, "{stderr}");
            assert_eq!(
                uninstalled.notes.iter().any(|n| n.role == Role::Warn),
                !stopped,
                "{stderr}: {:?}",
                uninstalled.notes
            );
        }
    }

    /// A stop that failed before the unit could not be removed comes back on
    /// the error beside the failure. A directory in the unit's place is what
    /// even root cannot remove as a file.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_removal_that_fails_after_a_failed_stop_carries_the_stop_warning() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        std::fs::create_dir_all(home.path().join(SYSTEMD_USER_DIR).join(UNIT_FILE_NAME)).unwrap();
        let manager = uninstall_fixture(home.path(), "disable", "Access denied");

        let failed = uninstall_systemd_service(crate::Scope::User).expect_err("removal fails");

        assert_eq!(
            failed.notes,
            [ServiceNote::new(
                Role::Warn,
                "systemctl --user disable --now cfgd.service failed: Access denied"
            )]
        );
        assert!(
            failed.error.to_string().contains("remove unit file"),
            "{}",
            failed.error
        );
        assert!(
            manager
                .argv_log()
                .contains("--user disable --now cfgd.service")
        );
        assert!(
            !manager.argv_log().contains("daemon-reload"),
            "{}",
            manager.argv_log()
        );
    }

    /// A start through a stand-in drives the real spawn: a failing enable is a
    /// Warn naming the command and its error, then the lingering remedy.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_start_through_a_failing_stand_in_reports_the_enable_and_the_lingering_remedy() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _manager = uninstall_fixture(
            home.path(),
            "enable",
            "Failed to connect to bus: No medium found",
        );

        let start = start_systemd_service(crate::Scope::User, false);

        assert!(!start.started);
        assert_eq!(
            start.notes,
            [
                ServiceNote::new(
                    Role::Warn,
                    "systemctl --user enable --now cfgd.service failed: Failed to connect to bus: No medium found"
                ),
                ServiceNote::new(Role::Warn, LINGER_SESSION_STATE).remedy(),
            ]
        );
    }

    /// A system-scope start whose enable fails names the failure and, as its
    /// remedy, where systemd says why: never the command that just failed.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_system_scope_start_failure_names_where_to_find_out_why() {
        let run = TempDir::new().expect("tempdir");
        std::fs::create_dir_all(run.path().join("systemd/system")).unwrap();
        let _booted = crate::test_helpers::with_systemd_run_root(run.path());
        let _systemctl = crate::test_helpers::ToolShim::install_failing_on(
            crate::SYSTEMCTL_BIN_ENV,
            "enable",
            "Failed to enable unit: Unit file cfgd.service does not exist.",
        );

        let start = start_systemd_service(crate::Scope::System, false);

        assert!(!start.started);
        assert_eq!(start.notes.len(), 1, "{:?}", start.notes);
        let note = &start.notes[0];
        assert!(note.remedy);
        assert_eq!(
            note.hint.as_ref().expect("hint").commands,
            [
                "systemctl status cfgd.service",
                "journalctl -u cfgd.service"
            ]
        );
    }

    /// Every way a start can leave the daemon down carries a line naming what
    /// to run next ([`super::super::ServiceNote::remedy`]), at both scopes, so
    /// the caller's closing line never repeats a command a line above reported
    /// failing. The arms are: no `systemctl`, no user session bus, a failed
    /// `daemon-reload`, a failed `enable --now`.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn every_start_that_leaves_the_daemon_down_names_a_remedy() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let run = TempDir::new().expect("tempdir");
        std::fs::create_dir_all(run.path().join("systemd/system")).unwrap();
        let _booted = crate::test_helpers::with_systemd_run_root(run.path());
        let check = |arm: &str, start: super::super::StartedService| {
            assert!(!start.started, "{arm}");
            assert!(
                start.notes.iter().any(|n| n.remedy),
                "{arm}: {:?}",
                start.notes
            );
        };
        for scope in [crate::Scope::User, crate::Scope::System] {
            {
                let _missing = missing_systemctl();
                check("no systemctl", start_systemd_service(scope, false));
            }
            for verb in ["daemon-reload", "enable"] {
                let _manager = uninstall_fixture(home.path(), verb, "Failed");
                check(verb, start_systemd_service(scope, false));
            }
        }
        let _shim = crate::test_helpers::ToolShim::install(crate::SYSTEMCTL_BIN_ENV, 0, "", "");
        let _runtime = crate::with_test_dir_env("XDG_RUNTIME_DIR", None);
        let _root = crate::test_helpers::with_user_runtime_root(home.path());
        check(
            "no session bus",
            start_systemd_service(crate::Scope::User, false),
        );
    }

    /// With no runtime directory for this user, a start names the missing
    /// session bus and the lingering remedy, and runs no `systemctl`.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_start_with_no_user_session_bus_names_the_lingering_remedy() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let shim = crate::test_helpers::ToolShim::install(crate::SYSTEMCTL_BIN_ENV, 0, "", "");
        let _runtime = crate::with_test_dir_env("XDG_RUNTIME_DIR", None);
        let _root = crate::test_helpers::with_user_runtime_root(home.path());

        let start = start_systemd_service(crate::Scope::User, false);

        assert!(!start.started);
        let out = rendered(&start.notes);
        assert!(out.contains("No user session bus"), "{out}");
        assert!(out.contains("$ loginctl enable-linger $USER"), "{out}");
        assert!(start.notes.iter().all(|n| n.remedy || n.role != Role::Warn));
        assert_eq!(shim.invocation_count(), 0, "{}", shim.argv_log());
    }

    #[test]
    #[serial_test::serial]
    fn stop_systemd_service_user_scope_warns_and_hints_when_systemctl_missing() {
        // No test-home override (so the early-return is not taken) plus a
        // seam naming no file drives the systemctl-not-found branch.
        let _missing = missing_systemctl();

        let mut notes = Vec::new();
        stop_systemd_service(crate::Scope::User, &mut notes);

        let out = rendered(&notes);
        assert!(
            out.contains("systemctl not found — unit file removed but daemon may still be running"),
            "expected not-found warning: {out}"
        );
        assert!(
            out.contains("Stop it manually with `systemctl --user disable --now cfgd.service`"),
            "user-scope hint must carry the --user form: {out}"
        );
    }

    #[test]
    #[serial_test::serial]
    fn stop_systemd_service_system_scope_hint_omits_user_flag_when_systemctl_missing() {
        let _missing = missing_systemctl();

        let mut notes = Vec::new();
        stop_systemd_service(crate::Scope::System, &mut notes);

        let out = rendered(&notes);
        assert!(
            out.contains("Stop it manually with `systemctl disable --now cfgd.service`"),
            "system-scope hint must be the bare (no --user) form: {out}"
        );
        assert!(
            !out.contains("--user"),
            "system-scope hint must not contain --user: {out}"
        );
    }

    /// The installed unit is a fresh process: whatever `--state-dir` /
    /// `--runtime-dir` the install ran under has to be baked into ExecStart, or
    /// the daemon and the operator's CLI resolve different directories and
    /// their apply locks stop excluding each other.
    #[test]
    fn the_unit_carries_the_state_and_runtime_dir_flags() {
        let dirs = DaemonDirOverrides {
            state_dir: Some(PathBuf::from("/srv/cfgd/state")),
            runtime_dir: Some(PathBuf::from("/srv/cfgd/run")),
            ..Default::default()
        };
        let unit = generate_systemd_unit(
            Path::new("/usr/local/bin/cfgd"),
            Path::new("/etc/cfgd/cfgd.yaml"),
            Some("node"),
            crate::Scope::System,
            &dirs,
        );
        assert!(
            unit.contains("--state-dir /srv/cfgd/state"),
            "unit dropped --state-dir: {unit}"
        );
        assert!(
            unit.contains("--runtime-dir /srv/cfgd/run"),
            "unit dropped --runtime-dir: {unit}"
        );
        // The flags are global (pre-subcommand) on the real CLI, so they must
        // land before `daemon`.
        let exec = unit
            .lines()
            .find(|l| l.starts_with("ExecStart="))
            .expect("ExecStart line");
        assert!(
            exec.ends_with("--quiet daemon"),
            "the subcommand must stay last: {exec}"
        );
    }

    #[test]
    fn the_unit_omits_the_dir_flags_that_were_not_set() {
        let dirs = DaemonDirOverrides {
            state_dir: Some(PathBuf::from("/srv/cfgd/state")),
            runtime_dir: None,
            ..Default::default()
        };
        let unit = generate_systemd_unit(
            Path::new("/usr/local/bin/cfgd"),
            Path::new("/etc/cfgd/cfgd.yaml"),
            None,
            crate::Scope::User,
            &dirs,
        );
        assert!(unit.contains("--state-dir /srv/cfgd/state"));
        assert!(
            !unit.contains("--runtime-dir"),
            "an unset dir must fall through to the env/scope default, not be pinned: {unit}"
        );
    }

    #[test]
    fn an_install_without_dir_overrides_bakes_no_dir_flags() {
        let unit = generate_systemd_unit(
            Path::new("/usr/local/bin/cfgd"),
            Path::new("/etc/cfgd/cfgd.yaml"),
            None,
            crate::Scope::User,
            &DaemonDirOverrides::default(),
        );
        assert!(!unit.contains("--state-dir"));
        assert!(!unit.contains("--runtime-dir"));
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn the_installed_unit_file_carries_the_dir_flags() {
        let home_dir = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home_dir.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let _manager = SystemdUserManagerShim::loading_from_the_home(home_dir.path());
        let config = home_dir.path().join("cfgd.yaml");
        std::fs::write(&config, "apiVersion: cfgd.io/v1alpha1\n").expect("write config");
        let state = home_dir.path().join("state");
        let runtime = home_dir.path().join("run");

        install_systemd_service(
            &PathBuf::from("/usr/local/bin/cfgd"),
            &config,
            None,
            crate::Scope::User,
            &DaemonDirOverrides {
                state_dir: Some(state.clone()),
                runtime_dir: Some(runtime.clone()),
                ..Default::default()
            },
        )
        .expect("install");

        let unit =
            std::fs::read_to_string(home_dir.path().join(SYSTEMD_USER_DIR).join("cfgd.service"))
                .expect("read unit");
        assert!(unit.contains(&format!("--state-dir {}", state.display())));
        assert!(unit.contains(&format!("--runtime-dir {}", runtime.display())));
    }

    use crate::test_helpers::SystemdUserManagerShim;

    #[cfg(target_os = "linux")]
    fn install_user_unit(config_dir: &Path) -> super::super::InstalledService {
        let config = config_dir.join("cfgd.yaml");
        std::fs::write(&config, "apiVersion: cfgd.io/v1alpha1\n").expect("write config");
        install_systemd_service(
            &PathBuf::from("/usr/local/bin/cfgd"),
            &config,
            None,
            crate::Scope::User,
            &DaemonDirOverrides::default(),
        )
        .expect("install")
    }

    /// A unit an earlier cfgd rendered, in the shape the first release wrote.
    const EARLIER_UNIT: &str = "[Unit]\nDescription=cfgd configuration daemon\nAfter=network.target\n\n[Service]\nType=simple\nExecStart=/usr/local/bin/cfgd --config /home/u/.config/cfgd/cfgd.yaml daemon\nRestart=on-failure\nRestartSec=10\n\n[Install]\nWantedBy=default.target";

    /// Plant `body` as the unit at the home location, with the
    /// `default.target.wants` link `systemctl enable` leaves beside it.
    #[cfg(target_os = "linux")]
    fn plant_home_unit(home: &Path, body: &str) -> (PathBuf, PathBuf) {
        let dir = home.join(SYSTEMD_USER_DIR);
        let unit = dir.join(UNIT_FILE_NAME);
        std::fs::create_dir_all(dir.join("default.target.wants")).unwrap();
        std::fs::write(&unit, body).unwrap();
        let wants = dir.join("default.target.wants").join(UNIT_FILE_NAME);
        std::os::unix::fs::symlink(&unit, &wants).unwrap();
        (unit, wants)
    }

    /// A manager whose whole unit path is `entries`, none holding a space.
    #[cfg(target_os = "linux")]
    fn manager_answering(entries: &[&Path]) -> SystemdUserManagerShim {
        let joined: Vec<String> = entries.iter().map(|e| e.display().to_string()).collect();
        SystemdUserManagerShim::answering(&joined.join(" "))
    }

    fn fixture(name: &str) -> Vec<PathBuf> {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("src/daemon/service/testdata")
            .join(name);
        parse_unit_path(&std::fs::read(&path).expect("read fixture")).expect("parse fixture")
    }

    /// Captured from `systemctl --user show --property=UnitPath` on systemd
    /// 259 (Ubuntu), a manager started with no `XDG_CONFIG_HOME`.
    #[test]
    fn the_configuration_directory_is_picked_from_a_systemd_259_manager() {
        assert_eq!(
            persistent_user_unit_dir(&fixture("unit_path_systemd259.txt")),
            Some(Path::new("/root/.config/systemd/user"))
        );
    }

    /// The same systemd 259 lookup for a manager whose environment sets
    /// `XDG_CONFIG_HOME` (`systemd-analyze --user unit-paths`, which runs the
    /// manager's own lookup code over the caller's environment).
    #[test]
    fn the_configuration_directory_follows_the_managers_own_xdg_config_home() {
        assert_eq!(
            persistent_user_unit_dir(&fixture("unit_path_systemd259_xdg_config_home.txt")),
            Some(Path::new("/home/alice/xdgconf/systemd/user"))
        );
    }

    /// The systemd 259 capture with the home swapped for one holding a space,
    /// each such entry quoted the way `systemctl show` writes it: the entry is
    /// read whole and picked by its position.
    #[test]
    fn a_home_holding_a_space_is_read_whole_and_picked_by_position() {
        let entries = fixture("unit_path_systemd259_home_with_space.txt");
        assert_eq!(entries.len(), 16, "{entries:?}");
        assert_eq!(
            persistent_user_unit_dir(&entries),
            Some(Path::new("/home/a b/.config/systemd/user"))
        );
    }

    /// `SYSTEMD_UNIT_PATH` replaced the manager's search path (captured with
    /// `SYSTEMD_UNIT_PATH=/opt/units:/srv/cfg/systemd/user systemd-analyze
    /// --user unit-paths`): the first entry is no configuration directory, so
    /// nothing is picked, and the later `systemd/user` entry is not taken.
    #[test]
    fn a_replaced_search_path_names_no_configuration_directory() {
        assert_eq!(
            persistent_user_unit_dir(&fixture("unit_path_systemd_unit_path_replaced.txt")),
            None
        );
    }

    /// Each answer names no configuration directory at the position the rule
    /// reads, for the reason in its comment.
    #[test]
    fn a_unit_path_naming_no_per_user_configuration_directory_answers_nothing() {
        for answer in [
            // The first entry past the leading ones is not a `systemd/user` directory.
            "UnitPath=/run/user/1/systemd/transient /srv/units /home/u/.config/systemd/user",
            // Nothing follows the leading directories.
            "UnitPath=/home/u/.config/systemd/user.control /run/user/1/systemd/generator",
            // The entry at that position is relative.
            "UnitPath=home/u/.config/systemd/user /etc/systemd/user",
            // Its last two components are not `systemd/user`.
            "UnitPath=/home/u/.config/systemd-user /home/u/.config/systemd/user",
            "UnitPath=",
            "",
        ] {
            let entries = parse_unit_path(answer.as_bytes()).expect("parse");
            assert_eq!(persistent_user_unit_dir(&entries), None, "{answer:?}");
        }
    }

    /// A test build refuses to write or remove a unit in either host system
    /// directory, so a system-scope install or uninstall a test reaches
    /// aborts before it touches the host; any other directory passes.
    #[test]
    fn the_host_system_service_directories_are_refused_under_test() {
        for real in [SYSTEMD_SYSTEM_DIR, LAUNCHD_DAEMONS_DIR] {
            let refused = std::panic::catch_unwind(|| {
                super::super::refuse_real_system_service_dir(Path::new(real))
            });
            assert!(refused.is_err(), "{real}");
        }
        let home = TempDir::new().expect("tempdir");
        super::super::refuse_real_system_service_dir(&home.path().join(SYSTEMD_USER_DIR));
    }

    /// Of the entries under the home, only the manager's per-user
    /// configuration and data directories qualify: a flatpak export and a
    /// nix profile end in `systemd/user` too and are passed over, and a
    /// spelling walking through `.` still names the same directory.
    #[test]
    fn only_the_home_configuration_and_data_directories_are_ever_picked() {
        let home = Path::new("/home/u");
        let path = |entries: &[&str]| entries.iter().map(PathBuf::from).collect::<Vec<_>>();
        let passed_over = path(&[
            "/home/u/.local/share/flatpak/exports/share/systemd/user",
            "/home/u/.nix-profile/share/systemd/user",
            "/home/u/.config/other/systemd/user",
        ]);
        assert_eq!(home_user_unit_dir(&passed_over, home), None);
        for (entries, picked) in [
            (
                path(&[
                    "/home/u/.nix-profile/share/systemd/user",
                    "/home/u/.local/share/systemd/user",
                ]),
                "/home/u/.local/share/systemd/user",
            ),
            (
                path(&["/opt/units", "/home/u/./.config/systemd/user"]),
                "/home/u/./.config/systemd/user",
            ),
        ] {
            assert_eq!(home_user_unit_dir(&entries, home), Some(Path::new(picked)));
        }
    }

    /// Built from the systemd 259 capture with a home holding a space, in the
    /// form a systemd 245 `systemctl` prints it: each entry holding a space is
    /// the literal `[unprintable]`. That answer does not say where units load
    /// from, and an answer holding no such entry still does.
    #[test]
    fn an_answer_holding_an_unprintable_entry_is_one_the_manager_could_not_give() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("src/daemon/service/testdata/unit_path_systemd245_home_with_space.txt");
        let printed = std::fs::read(&path).expect("read fixture");
        let why = read_unit_path_answer(&printed).expect_err("an unprintable entry");
        assert!(why.contains("[unprintable]"), "{why}");
        assert!(why.contains("systemd 245 and older"), "{why}");
        assert_eq!(
            read_unit_path_answer(b"UnitPath=/home/u/.config/systemd/user /etc/systemd/user\n"),
            Ok(vec![
                PathBuf::from("/home/u/.config/systemd/user"),
                PathBuf::from("/etc/systemd/user")
            ])
        );
        assert!(read_unit_path_answer(b"UnitPath=\n").is_err());
        assert!(read_unit_path_answer(b"UnitPath=\"/open\n").is_err());
    }

    /// Every escape `systemctl show` writes inside a quoted list entry, as a
    /// systemd 259 `systemctl` printed them for a manager answering these
    /// entries: a space, `"`, `\`, `$`, a backtick, a single quote, and the
    /// control characters it writes as C escapes.
    #[test]
    fn every_escape_systemctl_show_writes_is_read_back() {
        let printed = br#"UnitPath="/home/a b/.config/systemd/user.control" "/x/q\"uote" "/x/back\\slash" "/x/sing'le" "/x/tab\there" "/x/dollar\$x" /plain/systemd/user "/x/nl\nline" "/x/back\`tick" "/x/c\001trl" "/x/del\177" "/x/\aa" "/x/\bb" "/x/\ff" "/x/\vv" "/x/cr\rret""#;
        let entries = parse_unit_path(printed).expect("parse");
        let want: Vec<PathBuf> = [
            "/home/a b/.config/systemd/user.control",
            "/x/q\"uote",
            "/x/back\\slash",
            "/x/sing'le",
            "/x/tab\there",
            "/x/dollar$x",
            "/plain/systemd/user",
            "/x/nl\nline",
            "/x/back`tick",
            "/x/c\x01trl",
            "/x/del\x7f",
            "/x/\x07a",
            "/x/\x08b",
            "/x/\x0cf",
            "/x/\x0bv",
            "/x/cr\rret",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(entries, want);
        for broken in [
            &b"UnitPath=\"/unterminated"[..],
            b"UnitPath=\"/a\"b",
            b"UnitPath=\"/trailing\\",
            b"UnitPath=\"/short\\01x\"",
        ] {
            assert_eq!(parse_unit_path(broken), None, "{broken:?}");
        }
    }

    #[test]
    fn every_unit_cfgd_has_rendered_is_recognised_and_a_foreign_one_is_not() {
        for (profile, dirs) in [
            (None, DaemonDirOverrides::default()),
            (
                Some("ws"),
                DaemonDirOverrides {
                    state_dir: Some(PathBuf::from("/srv/my state")),
                    runtime_dir: None,
                    cache_dir: Some(PathBuf::from("/srv/cache")),
                },
            ),
        ] {
            let current = generate_systemd_unit(
                Path::new("/usr/local/bin/cfgd"),
                Path::new("/home/u/.config/cfgd/cfgd.yaml"),
                profile,
                crate::Scope::User,
                &dirs,
            );
            assert!(is_cfgd_written_unit(&current), "{current}");
            assert!(is_cfgd_written_unit(&format!("{current}\n")));
        }
        assert!(is_cfgd_written_unit(EARLIER_UNIT));
        for foreign in [
            "[Unit]\nDescription=my own cfgd wrapper\n[Service]\nExecStart=/usr/local/bin/cfgd daemon\n",
            "[Unit]\nDescription=cfgd configuration daemon\n[Service]\nExecStart=/opt/wrap.sh\n",
            "",
        ] {
            assert!(!is_cfgd_written_unit(foreign), "{foreign:?}");
        }
    }

    /// A unit cfgd rendered and somebody then edited is not one cfgd wrote,
    /// whether the edit is a directive or an argument cfgd never writes.
    #[test]
    fn a_user_edited_unit_is_not_one_cfgd_wrote() {
        for edited in [
            EARLIER_UNIT.replace("RestartSec=10", "RestartSec=10\nEnvironment=RUST_LOG=debug"),
            EARLIER_UNIT.replace("Restart=on-failure", "Restart=always"),
            EARLIER_UNIT.replace(" daemon\n", " --verbose daemon\n"),
            EARLIER_UNIT.replace("[Install]\nWantedBy=default.target", ""),
        ] {
            assert!(!is_cfgd_written_unit(&edited), "{edited}");
        }
    }

    /// The process exports an `XDG_CONFIG_HOME` the manager was started
    /// without: the unit goes where the manager looks, nothing is written
    /// under the exported directory, and the home copy the manager loads is
    /// the unit itself and is kept.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn the_unit_lands_where_the_manager_looks_when_the_process_environment_disagrees() {
        let home = TempDir::new().expect("tempdir");
        let exported = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env(
            "XDG_CONFIG_HOME",
            Some(&crate::to_posix_string(exported.path())),
        );
        let _manager = SystemdUserManagerShim::loading_from_the_home(home.path());
        let (unit, wants) = plant_home_unit(home.path(), EARLIER_UNIT);

        let installed = install_user_unit(home.path());

        assert_eq!(installed.path, unit);
        assert_eq!(installed.notes, [], "the manager answered");
        assert!(
            std::fs::read_to_string(&unit)
                .unwrap()
                .contains("--quiet daemon"),
            "the unit the manager loads is rewritten in place"
        );
        assert!(
            std::fs::symlink_metadata(&wants).is_ok(),
            "its enable link stays"
        );
        assert!(
            !exported.path().join("systemd").exists(),
            "nothing is written under the exported XDG_CONFIG_HOME"
        );
    }

    /// A manager running with its own `XDG_CONFIG_HOME` loads units from
    /// there, so the home copy an earlier release wrote is off its path and is
    /// removed with its enable link, while a drop-in directory beside it stays
    /// and is named.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_cfgd_written_home_copy_off_the_managers_path_is_removed_with_its_wants_link() {
        let home = TempDir::new().expect("tempdir");
        let manager_config = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let loads_from = manager_config.path().join("systemd/user");
        let _manager = manager_answering(&[
            &loads_from,
            Path::new("/etc/systemd/user"),
            Path::new("/usr/lib/systemd/user"),
        ]);
        let (old_unit, wants) = plant_home_unit(home.path(), EARLIER_UNIT);
        let drop_in = home.path().join(SYSTEMD_USER_DIR).join("cfgd.service.d");
        std::fs::create_dir_all(&drop_in).unwrap();

        let installed = install_user_unit(home.path());

        assert!(loads_from.join(UNIT_FILE_NAME).is_file());
        assert!(
            !old_unit.exists(),
            "the copy the manager does not load is removed"
        );
        assert!(
            std::fs::symlink_metadata(&wants).is_err(),
            "its enable link goes with it"
        );
        assert!(drop_in.is_dir(), "a drop-in directory is left in place");
        assert_eq!(
            installed.notes,
            [ServiceNote::new(
                Role::Info,
                "Removed the earlier unit ~/.config/systemd/user/cfgd.service, which the systemd user manager does not load; ~/.config/systemd/user/cfgd.service.d was left in place"
            )],
            "one line names the removal and the drop-in it left"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_home_copy_on_the_managers_path_is_kept_by_install_and_removed_by_uninstall() {
        let home = TempDir::new().expect("tempdir");
        let manager_config = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let loads_from = manager_config.path().join("systemd/user");
        let home_dir = home.path().join(SYSTEMD_USER_DIR);
        let _manager = manager_answering(&[&loads_from, &home_dir, Path::new("/etc/systemd/user")]);
        let (old_unit, wants) = plant_home_unit(home.path(), EARLIER_UNIT);

        let installed = install_user_unit(home.path());
        assert!(loads_from.join(UNIT_FILE_NAME).is_file());
        assert!(
            old_unit.is_file(),
            "a directory the manager searches keeps its unit"
        );
        assert_eq!(installed.notes, []);

        let uninstalled = uninstall_systemd_service(crate::Scope::User).expect("uninstall");
        assert!(
            !old_unit.exists() && std::fs::symlink_metadata(&wants).is_err(),
            "a reload would load the copy again, enabled, so the uninstall removes it and its link"
        );
        assert!(uninstalled.removed);
        assert_eq!(
            rendered(&uninstalled.notes).trim(),
            "◉ Removed ~/.config/systemd/user/cfgd.service, a second copy of the unit the systemd user manager loads\n\
             ◉ Removed the dangling link ~/.config/systemd/user/default.target.wants/cfgd.service"
        );
    }

    /// A second copy the manager loads that cfgd did not write stays, named
    /// on a Warn line.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_foreign_second_copy_the_manager_loads_is_kept_and_named() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let data_dir = home.path().join(".local/share/systemd/user");
        let config_dir = home.path().join(SYSTEMD_USER_DIR);
        let _manager = manager_answering(&[Path::new("/opt/units"), &data_dir, &config_dir]);
        let (copy, _wants) = plant_home_unit(home.path(), "[Unit]\nDescription=mine\n");

        let uninstalled = uninstall_systemd_service(crate::Scope::User).expect("uninstall");

        assert!(copy.is_file());
        assert_eq!(
            rendered(&uninstalled.notes).trim(),
            "⚠ Left ~/.config/systemd/user/cfgd.service in place: it differs from the unit cfgd writes, and the systemd user manager loads it"
        );
    }

    /// A file at the home location that cfgd did not render, foreign or a
    /// cfgd unit somebody edited, is kept when the manager does not load it,
    /// and one Warn line names it.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_foreign_or_user_edited_home_copy_off_the_managers_path_is_kept_and_named() {
        let edited = EARLIER_UNIT.replace("RestartSec=10", "RestartSec=10\nNice=5");
        for body in [
            "[Unit]\nDescription=my own daemon\n[Service]\nExecStart=/opt/mine\n",
            edited.as_str(),
        ] {
            let home = TempDir::new().expect("tempdir");
            let manager_config = TempDir::new().expect("tempdir");
            let _home_g = crate::with_test_home_guard(home.path());
            let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
            let _manager = manager_answering(&[&manager_config.path().join("systemd/user")]);
            let (old_unit, wants) = plant_home_unit(home.path(), body);

            let installed = install_user_unit(home.path());

            assert_eq!(std::fs::read_to_string(&old_unit).unwrap(), body);
            assert!(std::fs::symlink_metadata(&wants).is_ok());
            assert_eq!(
                installed.notes,
                [ServiceNote::new(
                    Role::Warn,
                    "Left ~/.config/systemd/user/cfgd.service in place: it differs from the unit cfgd writes, and the systemd user manager does not load it"
                )],
                "one line names the kept copy"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_symlinked_home_copy_is_kept_and_named() {
        let home = TempDir::new().expect("tempdir");
        let manager_config = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let _manager = manager_answering(&[&manager_config.path().join("systemd/user")]);
        let target = home.path().join("dotfiles-cfgd.service");
        std::fs::write(&target, EARLIER_UNIT).unwrap();
        let old_unit = home.path().join(SYSTEMD_USER_DIR).join(UNIT_FILE_NAME);
        std::fs::create_dir_all(old_unit.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, &old_unit).unwrap();

        let installed = install_user_unit(home.path());

        assert!(
            std::fs::symlink_metadata(&old_unit)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(target.is_file());
        assert_eq!(
            installed.notes,
            [ServiceNote::new(
                Role::Warn,
                "Left ~/.config/systemd/user/cfgd.service in place: it is a symlink, which cfgd never writes"
            )],
            "the note names the link it left"
        );
    }

    /// `~/.config` is a symlink, and the manager names the directory by its
    /// resolved spelling: the home location and the unit just written are one
    /// file, and install never deletes it.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_symlinked_config_directory_does_not_make_install_delete_the_unit_it_wrote() {
        let home = TempDir::new().expect("tempdir");
        let real_config = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        std::os::unix::fs::symlink(real_config.path(), home.path().join(".config")).unwrap();
        let loads_from = real_config.path().join("systemd/user");
        let _manager = manager_answering(&[&loads_from, Path::new("/etc/systemd/user")]);

        let installed = install_user_unit(home.path());

        assert!(loads_from.join(UNIT_FILE_NAME).is_file());
        assert!(
            home.path()
                .join(SYSTEMD_USER_DIR)
                .join(UNIT_FILE_NAME)
                .is_file(),
            "the home spelling of the same unit survives"
        );
        assert_eq!(installed.notes, []);
    }

    /// The manager cannot be asked: the unit goes to `~/.config/systemd/user`
    /// whatever `XDG_CONFIG_HOME` this process exports, and the install
    /// reports one Info line naming that directory and the reason.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_manager_that_cannot_be_asked_places_the_unit_in_the_home_directory_and_says_why() {
        let home = TempDir::new().expect("tempdir");
        let exported = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env(
            "XDG_CONFIG_HOME",
            Some(&crate::to_posix_string(exported.path())),
        );
        let _missing = missing_systemctl();

        let installed = install_user_unit(home.path());

        let chosen = home.path().join(SYSTEMD_USER_DIR).join(UNIT_FILE_NAME);
        assert_eq!(installed.path, chosen);
        assert!(chosen.is_file());
        assert!(!exported.path().join("systemd").exists());
        assert_eq!(
            installed.notes,
            [
                ServiceNote::new(Role::Info, "Placed the user unit in ~/.config/systemd/user")
                    .detail(
                        "the systemd user manager could not say where it loads units: systemctl not found"
                    )
            ]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_manager_that_refuses_the_question_places_the_unit_in_the_home_directory_too() {
        let home = TempDir::new().expect("tempdir");
        let runtime = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let _run = crate::with_test_dir_env(
            "XDG_RUNTIME_DIR",
            Some(&crate::to_posix_string(runtime.path())),
        );
        let _shim = crate::test_helpers::ToolShim::install(
            crate::SYSTEMCTL_BIN_ENV,
            1,
            "",
            "Failed to connect to bus: No medium found",
        );

        let installed = install_user_unit(home.path());

        assert!(
            home.path()
                .join(SYSTEMD_USER_DIR)
                .join(UNIT_FILE_NAME)
                .is_file()
        );
        let [note] = installed.notes.as_slice() else {
            panic!("one placement note: {:?}", installed.notes);
        };
        assert_eq!(note.role, Role::Info);
        assert!(
            note.detail
                .as_deref()
                .unwrap_or_default()
                .contains("No medium found"),
            "{note:?}"
        );
    }

    /// The manager answers a search path with no configuration directory at
    /// the position the rule reads. The unit goes to the first of the home's
    /// configuration directory and data directory on the path, under an Info
    /// line; with neither on it, it goes to the home configuration directory under a Warn
    /// saying the manager will not load it, the install reports that the
    /// manager does not load it, and the start starts nothing.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn an_answer_naming_no_configuration_directory_places_the_unit_under_the_home_or_warns() {
        let loaded = "the systemd user manager's unit path names no per-user configuration directory first, and this is the first of ~/.config/systemd/user and ~/.local/share/systemd/user on it";
        for (later, placed) in [
            (Some(SYSTEMD_USER_DIR), SYSTEMD_USER_DIR),
            (
                Some(".local/share/systemd/user"),
                ".local/share/systemd/user",
            ),
            (None, SYSTEMD_USER_DIR),
        ] {
            let home = TempDir::new().expect("tempdir");
            let _home_g = crate::with_test_home_guard(home.path());
            let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
            let mut entries = vec![
                PathBuf::from("/opt/units"),
                PathBuf::from("/srv/cfg/systemd/user"),
            ];
            entries.extend(later.map(|dir| home.path().join(dir)));
            let entries: Vec<&Path> = entries.iter().map(PathBuf::as_path).collect();
            let _manager = manager_answering(&entries);

            let installed = install_user_unit(home.path());

            assert_eq!(
                installed.path,
                home.path().join(placed).join(UNIT_FILE_NAME),
                "{later:?}"
            );
            let shown = format!("~/{placed}");
            let want = if later.is_some() {
                ServiceNote::new(Role::Info, format!("Placed the user unit in {shown}"))
                    .detail(loaded)
            } else {
                ServiceNote::new(
                    Role::Warn,
                    format!("Placed the user unit in {shown}, which the systemd user manager will not load"),
                )
                .detail("its unit path names no per-user configuration directory first and names neither ~/.config/systemd/user nor ~/.local/share/systemd/user, so the daemon was not started")
                .hint(
                    crate::output::HintCommands::new(
                        "List the directories the systemd user manager loads units from with:",
                        ["systemctl --user show -p UnitPath"],
                    )
                    .ungated(),
                )
            };
            assert_eq!(installed.notes, [want], "{later:?}");
            assert_eq!(installed.manager_loads, later.is_some(), "{later:?}");
            let start = super::super::start_daemon_service(crate::Scope::User, &installed)
                .expect("a start never fails on Linux");
            assert_eq!(start.started, later.is_some(), "{later:?}");
            if later.is_none() {
                assert!(start.notes.is_empty(), "{:?}", start.notes);
            }
        }
    }

    /// The Warn placement line renders with the one command that lists the
    /// manager's unit path on a `$` line under it, and nothing more.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn the_warn_placement_line_names_how_to_list_the_managers_unit_path() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let _manager = manager_answering(&[Path::new("/opt/units")]);

        let out = rendered(&install_user_unit(home.path()).notes);

        let warn = out
            .lines()
            .position(|l| l.contains("which the systemd user manager will not load"))
            .unwrap_or_else(|| panic!("a Warn placement line: {out}"));
        let rest: Vec<&str> = out.lines().skip(warn + 1).collect();
        let commands: Vec<&str> = rest
            .iter()
            .filter_map(|l| l.trim_start().strip_prefix("$ "))
            .collect();
        assert_eq!(commands, ["systemctl --user show -p UnitPath"], "{out}");
        assert!(
            !out.contains('`'),
            "no command outside the `$` block: {out}"
        );
    }

    /// A unit placed in the data directory because the configuration directory
    /// is off the manager's path is found there by the uninstall and by a
    /// reinstall, through the same placement.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_unit_placed_under_the_data_directory_is_found_by_reinstall_and_uninstall() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let data = home.path().join(".local/share/systemd/user");
        let _manager = manager_answering(&[Path::new("/opt/units"), &data]);

        let first = install_user_unit(home.path());
        let second = install_user_unit(home.path());
        assert_eq!(first.path, data.join(UNIT_FILE_NAME));
        assert_eq!(second.path, first.path);

        let uninstalled = uninstall_systemd_service(crate::Scope::User).expect("uninstall");
        assert!(uninstalled.removed && uninstalled.stopped);
        assert!(!first.path.exists());
    }

    /// systemd 245 and older print `[unprintable]` for an entry holding a
    /// space: the manager could not say, so the unit goes to the home
    /// directory under one Info line and no Warn.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn an_unprintable_entry_from_an_older_systemctl_is_an_answer_the_manager_could_not_give() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let answer = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("src/daemon/service/testdata/unit_path_systemd245_home_with_space.txt"),
        )
        .expect("read fixture");
        let _manager = SystemdUserManagerShim::answering(
            answer
                .trim_end()
                .strip_prefix("UnitPath=")
                .expect("fixture form"),
        );

        let installed = install_user_unit(home.path());

        assert_eq!(
            installed.path,
            home.path().join(SYSTEMD_USER_DIR).join(UNIT_FILE_NAME)
        );
        let [note] = installed.notes.as_slice() else {
            panic!("one placement note: {:?}", installed.notes);
        };
        assert_eq!(note.role, Role::Info, "{note:?}");
        assert_eq!(
            note.subject,
            "Placed the user unit in ~/.config/systemd/user"
        );
        assert!(
            note.detail
                .as_deref()
                .unwrap_or_default()
                .contains("[unprintable]"),
            "{note:?}"
        );
    }

    /// A manager that never answers is given up on once the query's timeout
    /// runs out, and the unit falls back to the home directory.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_manager_that_hangs_is_given_up_on_and_the_unit_falls_back_to_the_home_directory() {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(MANAGER_QUERY_TIMEOUT, std::time::Duration::from_secs(10));
        let home = TempDir::new().expect("tempdir");
        let runtime = TempDir::new().expect("tempdir");
        let bin = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _run = crate::with_test_dir_env(
            "XDG_RUNTIME_DIR",
            Some(&crate::to_posix_string(runtime.path())),
        );
        let hanging = bin.path().join("systemctl");
        std::fs::write(&hanging, "#!/bin/sh\nexec sleep 60\n").unwrap();
        std::fs::set_permissions(&hanging, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Taken first and dropped last, so the seam is restored while every
        // other thread's spawn is still held out.
        let _spawn_excl = crate::test_helpers::path_env_mutation_guard();
        let _seam = crate::test_helpers::EnvVarGuard::set(
            crate::SYSTEMCTL_BIN_ENV,
            &hanging.display().to_string(),
        );

        let started = std::time::Instant::now();
        let placement = UnitPlacement::resolve_within(
            crate::Scope::User,
            std::time::Duration::from_millis(300),
        )
        .expect("resolve");

        assert!(
            started.elapsed() < std::time::Duration::from_secs(30),
            "the hanging manager was given up on"
        );
        assert_eq!(
            placement.unit_file(),
            home.path().join(SYSTEMD_USER_DIR).join(UNIT_FILE_NAME)
        );
        let note = placement.install_note().expect("a placement note");
        assert_eq!(note.role, Role::Info);
        assert!(
            note.detail
                .as_deref()
                .unwrap_or_default()
                .contains("could not say where it loads units"),
            "{note:?}"
        );
    }

    /// A stale copy whose removal fails is a Warn line naming it, the unit the
    /// install wrote stays, and so does the copy and its enable link.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn a_stale_copy_that_cannot_be_removed_warns_and_the_install_goes_on() {
        let home = TempDir::new().expect("tempdir");
        let manager_config = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let loads_from = manager_config.path().join("systemd/user");
        let _manager = manager_answering(&[&loads_from]);
        let (old_unit, wants) = plant_home_unit(home.path(), EARLIER_UNIT);
        let placement = UnitPlacement::resolve(crate::Scope::User).expect("resolve");
        std::fs::create_dir_all(&loads_from).unwrap();
        std::fs::write(placement.unit_file(), "written by the install").unwrap();

        let mut notes = Vec::new();
        let removed = placement.retire_with(&mut notes, |_| {
            Err(std::io::Error::from_raw_os_error(nix::libc::EBUSY))
        });

        assert!(!removed);
        assert!(placement.unit_file().is_file(), "the install's unit stays");
        assert!(old_unit.is_file(), "the copy stays");
        assert!(std::fs::symlink_metadata(&wants).is_ok());
        let [note] = notes.as_slice() else {
            panic!("one line: {notes:?}");
        };
        assert_eq!(note.role, Role::Warn);
        assert!(
            note.subject.starts_with(
                "Could not remove the earlier unit ~/.config/systemd/user/cfgd.service: "
            ),
            "the failure is a Warn line naming the copy: {note:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_removes_a_cfgd_written_home_copy_off_the_managers_path() {
        let home = TempDir::new().expect("tempdir");
        let manager_config = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let _manager = manager_answering(&[&manager_config.path().join("systemd/user")]);
        let (old_unit, wants) = plant_home_unit(home.path(), EARLIER_UNIT);

        let uninstalled = uninstall_systemd_service(crate::Scope::User).expect("uninstall");

        assert!(
            uninstalled.removed,
            "the earlier copy counts as the service it removed"
        );
        assert!(!old_unit.exists());
        assert!(std::fs::symlink_metadata(&wants).is_err());
        assert_eq!(
            uninstalled.notes,
            [ServiceNote::new(
                Role::Info,
                "Removed the earlier unit ~/.config/systemd/user/cfgd.service, which the systemd user manager does not load"
            )]
        );
    }

    /// With `systemctl` missing, uninstall removes the unit cfgd wrote in the
    /// home directory with the link the stop could not remove, saying that the
    /// stop could not run; run again, it
    /// finds nothing, stops nothing, and names the one directory it looked in
    /// and why.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_with_the_manager_unreachable_names_where_it_looked_only_when_it_finds_nothing()
    {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        let (old_unit, _wants) = plant_home_unit(home.path(), EARLIER_UNIT);
        let _missing = missing_systemctl();

        let first = uninstall_systemd_service(crate::Scope::User).expect("uninstall");

        assert!(first.removed);
        assert!(!old_unit.exists());
        assert_eq!(
            first
                .notes
                .iter()
                .map(|n| n.subject.as_str())
                .collect::<Vec<_>>(),
            [
                "systemctl not found",
                "Removed the dangling link ~/.config/systemd/user/default.target.wants/cfgd.service"
            ],
            "the removal itself needs no explanation; the link it left dangling is named as it goes"
        );

        let second = uninstall_systemd_service(crate::Scope::User).expect("second uninstall");
        assert!(!second.removed, "nothing was left to remove");
        assert_eq!(
            second.notes,
            [ServiceNote::new(
                Role::Info,
                "Looked for the user unit only in ~/.config/systemd/user"
            )
            .detail(
                "the systemd user manager could not say where it loads units: systemctl not found"
            )]
        );
    }

    /// An uninstall that finds nothing where the manager said it loads units
    /// from has nothing to explain.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial]
    fn an_uninstall_finding_nothing_where_the_manager_answered_reports_nothing_more() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let _xdg = crate::with_test_dir_env("XDG_CONFIG_HOME", None);
        for unit_path in [
            vec![home.path().join(SYSTEMD_USER_DIR)],
            vec![PathBuf::from("/opt/units")],
        ] {
            let entries: Vec<&Path> = unit_path.iter().map(PathBuf::as_path).collect();
            let _manager = manager_answering(&entries);

            let uninstalled = uninstall_systemd_service(crate::Scope::User).expect("uninstall");

            assert!(!uninstalled.removed);
            assert_eq!(uninstalled.notes, [], "{unit_path:?}");
        }
    }

    /// Off Linux there is no systemd user manager to ask: the unit goes to
    /// `~/.config/systemd/user` and neither verb reports a placement line.
    #[cfg(not(target_os = "linux"))]
    #[test]
    fn off_linux_the_unit_goes_to_the_home_directory_with_no_note() {
        let home = TempDir::new().expect("tempdir");
        let _home_g = crate::with_test_home_guard(home.path());
        let placement = UnitPlacement::resolve(crate::Scope::User).expect("resolve");
        assert_eq!(
            placement.unit_file(),
            home.path().join(SYSTEMD_USER_DIR).join(UNIT_FILE_NAME)
        );
        assert_eq!(placement.install_note(), None);
        assert_eq!(placement.uninstall_note(false), None);
        assert!(placement.manager_path.is_none());
    }

    #[test]
    #[serial_test::serial]
    #[should_panic(expected = "CFGD_SYSTEMCTL_BIN")]
    fn asking_the_real_user_manager_is_refused_under_test() {
        let _unset = crate::test_helpers::EnvVarGuard::unset(crate::SYSTEMCTL_BIN_ENV);
        let _ = ask_manager_unit_path(crate::Scope::User, MANAGER_QUERY_TIMEOUT);
    }

    #[test]
    #[serial_test::serial]
    #[should_panic(expected = "CFGD_SYSTEMCTL_BIN")]
    fn asking_the_real_system_manager_is_refused_under_test() {
        let _unset = crate::test_helpers::EnvVarGuard::unset(crate::SYSTEMCTL_BIN_ENV);
        let _ = ask_manager_unit_path(crate::Scope::System, MANAGER_QUERY_TIMEOUT);
    }
}
