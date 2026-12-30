use cfgd_core::PathDisplayExt;
use cfgd_core::errors::Result;
use cfgd_core::output::Role;
use cfgd_core::reconciler::{MACOS_SYSTEM_ENV_SOURCE_LINE, host_is_macos};

use cfgd_core::providers::{SystemConfigurator, SystemContext, SystemDrift, WrittenFile};

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::{ToolBin, parse_reg_line};

/// EnvironmentConfigurator — manages system-level environment variables declaratively.
///
/// This handles `spec.system.environment` (privileged, system-wide).
/// For user-level env vars, see `spec.env` which generates `~/.cfgd.env`.
///
/// **Linux**: Writes to `/etc/environment` (PAM) and `/etc/profile.d/cfgd-env.sh` (login shells).
/// **macOS**: Writes a system LaunchDaemon `/Library/LaunchDaemons/com.cfgd.environment.plist`
///           (runs `launchctl setenv` in the system domain at boot, so ALL users' GUI apps inherit
///           it) plus `~/.config/cfgd/env.sh` (sourced by shells). Also calls `launchctl setenv`
///           for the current session. (A per-user LaunchAgent would only reach one user; system
///           scope requires a LaunchDaemon loaded by the root launchd.)
///
/// Config format:
/// ```yaml
/// system:
///   environment:
///     HTTP_PROXY: "http://proxy.corp.com:8080"
///     HTTPS_PROXY: "http://proxy.corp.com:8080"
///     NO_PROXY: "localhost,127.0.0.1,.corp.com"
///     LANG: "en_US.UTF-8"
///     JAVA_HOME: "/usr/lib/jvm/java-17"
/// ```
pub struct EnvironmentConfigurator {
    /// The PAM environment file (`/etc/environment` in production).
    etc_environment: PathBuf,
    /// The login-shell export script (`/etc/profile.d/cfgd-env.sh`).
    profile_d: PathBuf,
    /// The system LaunchDaemon directory (`/Library/LaunchDaemons`).
    launch_daemons_dir: PathBuf,
    /// The `launchctl` that unloads the LaunchDaemon and sets the session's
    /// variables on macOS.
    launchctl: ToolBin,
    /// The `setx` that persists a user variable on Windows.
    setx: ToolBin,
    /// The `reg` that reads the user variables back on Windows.
    reg: ToolBin,
}

impl Default for EnvironmentConfigurator {
    fn default() -> Self {
        Self {
            etc_environment: PathBuf::from(LINUX_ETC_ENVIRONMENT),
            profile_d: PathBuf::from(LINUX_PROFILE_D),
            launch_daemons_dir: PathBuf::from(MACOS_LAUNCHDAEMONS_DIR),
            launchctl: ToolBin::default(),
            setx: ToolBin::default(),
            reg: ToolBin::default(),
        }
    }
}

const CFGD_BLOCK_BEGIN: &str = "# BEGIN cfgd managed block";
const CFGD_BLOCK_END: &str = "# END cfgd managed block";

// Linux paths
const LINUX_ETC_ENVIRONMENT: &str = "/etc/environment";
const LINUX_PROFILE_D: &str = "/etc/profile.d/cfgd-env.sh";

// macOS paths
const MACOS_LAUNCHD_PLIST_NAME: &str = "com.cfgd.environment.plist";
// System LaunchDaemon dir (root launchd, system domain) — required for all-users env scope.
// A per-user ~/Library/LaunchAgents plist would only reach the invoking user.
const MACOS_LAUNCHDAEMONS_DIR: &str = "/Library/LaunchDaemons";

/// Whether the variables go in the Windows user registry.
fn on_windows() -> bool {
    cfg!(windows) && !host_is_macos()
}

impl EnvironmentConfigurator {
    /// Every target path re-rooted under `root`, so an apply writes nothing
    /// outside it, and every tool it spawns (`launchctl`, `setx` and the `reg`
    /// read-back) spawned by the path of the stand-in handed in for it.
    #[cfg(test)]
    pub(crate) fn under_root(
        root: &Path,
        launchctl: &cfgd_core::test_helpers::StandIn,
        setx: &cfgd_core::test_helpers::StandIn,
        reg: &cfgd_core::test_helpers::StandIn,
    ) -> Self {
        Self {
            etc_environment: super::under_root(root, LINUX_ETC_ENVIRONMENT),
            profile_d: super::under_root(root, LINUX_PROFILE_D),
            launch_daemons_dir: super::under_root(root, MACOS_LAUNCHDAEMONS_DIR),
            launchctl: ToolBin::stand_in(launchctl),
            setx: ToolBin::stand_in(setx),
            reg: ToolBin::stand_in(reg),
        }
    }

    /// Extract desired env vars from the YAML config value.
    fn desired_vars(desired: &serde_yaml::Value) -> BTreeMap<String, String> {
        let mut vars = BTreeMap::new();
        let mapping = match desired.as_mapping() {
            Some(m) => m,
            None => return vars,
        };

        for (key, value) in mapping {
            let key_str = match key.as_str() {
                Some(k) => k,
                None => continue,
            };
            let val_str = match value {
                serde_yaml::Value::String(s) => s.clone(),
                serde_yaml::Value::Number(n) => n.to_string(),
                serde_yaml::Value::Bool(b) => b.to_string(),
                _ => continue,
            };
            vars.insert(key_str.to_string(), val_str);
        }

        vars
    }

    /// Parse a KEY=VALUE or KEY="VALUE" file (e.g., /etc/environment).
    fn parse_env_file(path: impl AsRef<Path>) -> BTreeMap<String, String> {
        let mut vars = BTreeMap::new();
        let Ok(bytes) = std::fs::read(path) else {
            return vars;
        };

        for line in String::from_utf8_lossy(&bytes).lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((key, value)) = line.split_once('=') {
                let key = key.trim();
                let value = Self::pam_unquoted(value.trim());
                vars.insert(key.to_string(), value.to_string());
            }
        }

        vars
    }

    /// The value `pam_env(8)` reads out of an `/etc/environment` assignment: one
    /// quote off each end of a value that opens on one, everything else as it is.
    fn pam_unquoted(value: &str) -> &str {
        match value.strip_prefix(['"', '\'']) {
            Some(rest) => rest.strip_suffix(['"', '\'']).unwrap_or(rest),
            None => value,
        }
    }

    /// Whether `/etc/environment` can hold `value`. `pam_env(8)` ends a value at
    /// the first `#` or newline whatever quotes surround it, and has no escape.
    fn pam_can_hold(value: &str) -> bool {
        !value.contains(['#', '\n', '\0'])
    }

    /// The value a shell reads from the start of `text`, which holds the rest of
    /// the file: a quoted one to its closing quote, over as many lines as it
    /// takes, and any other to the end of the line. The inverse of
    /// [`cfgd_core::shell_escape_value`]. Also answers how much of `text` it read.
    fn shell_value(text: &str) -> (String, usize) {
        const ESCAPED_QUOTE: &str = "'\\''";
        let body = text.get(1..).unwrap_or_default();
        if text.starts_with('\'') {
            let mut from = 0;
            while let Some(quote) = body[from..].find('\'').map(|at| from + at) {
                if body[quote..].starts_with(ESCAPED_QUOTE) {
                    from = quote + ESCAPED_QUOTE.len();
                    continue;
                }
                return (body[..quote].replace(ESCAPED_QUOTE, "'"), quote + 2);
            }
        } else if text.starts_with('"') {
            let mut escaped = false;
            let close = body.find(|c| {
                let closes = c == '"' && !escaped;
                escaped = c == '\\' && !escaped;
                closes
            });
            if let Some(quote) = close {
                return (body[..quote].to_string(), quote + 2);
            }
        }
        let line = text.lines().next().unwrap_or_default();
        (line.trim().to_string(), line.len())
    }

    /// Parse a shell script of `export KEY="VALUE"` statements.
    fn parse_export_file(path: impl AsRef<Path>) -> BTreeMap<String, String> {
        let mut vars = BTreeMap::new();
        let content = match std::fs::read_to_string(path) {
            Ok(c) => c,
            Err(_) => return vars,
        };

        let mut rest = content.as_str();
        while !rest.is_empty() {
            let line = rest.lines().next().unwrap_or_default();
            if let Some((key, value)) = line.split_once('=')
                && let Some(key) = key.trim_start().strip_prefix("export ")
            {
                let start = line.len() - value.trim_start().len();
                let (value, read) = Self::shell_value(&rest[start..]);
                vars.insert(key.trim().to_string(), value);
                rest = &rest[start + read..];
            }
            rest = rest.split_once('\n').map_or("", |(_, next)| next);
        }

        vars
    }

    // --- Linux ---

    fn linux_current_vars(&self) -> BTreeMap<String, String> {
        let mut vars = Self::parse_env_file(&self.etc_environment);
        vars.extend(Self::parse_export_file(&self.profile_d));
        vars
    }

    fn write_etc_environment_to(
        path: &std::path::Path,
        managed: &BTreeMap<String, String>,
    ) -> Result<WrittenFile> {
        // The rest of the file is written back, so one that cannot be read is
        // left as it is.
        let existing_content = match std::fs::read(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(cfgd_core::errors::CfgdError::Io(e));
            }
            read => read.unwrap_or_default(),
        };
        let mut output = Vec::new();
        let mut in_cfgd_block = false;

        for bytes in existing_content.split_inclusive(|byte| *byte == b'\n') {
            let line = String::from_utf8_lossy(bytes);
            if line.contains(CFGD_BLOCK_BEGIN) {
                in_cfgd_block = true;
                continue;
            }
            if in_cfgd_block {
                if line.contains(CFGD_BLOCK_END) {
                    in_cfgd_block = false;
                    continue;
                }
                continue;
            }
            // Also filter out individual managed keys that might exist outside the block
            let is_managed_key = line
                .split_once('=')
                .map(|(k, _)| managed.contains_key(k.trim()))
                .unwrap_or(false);
            if !is_managed_key {
                output.extend_from_slice(bytes);
            }
        }
        if output.last().is_some_and(|byte| *byte != b'\n') {
            output.push(b'\n');
        }

        if !managed.is_empty() {
            output.extend_from_slice(format!("{CFGD_BLOCK_BEGIN}\n").as_bytes());
            for (key, value) in managed.iter().filter(|(_, v)| Self::pam_can_hold(v)) {
                // Quoted with no escape inside: `pam_env(8)` takes the quote off
                // each end and keeps every other quote and backslash.
                output.extend_from_slice(format!("{key}=\"{value}\"\n").as_bytes());
            }
            output.extend_from_slice(format!("{CFGD_BLOCK_END}\n").as_bytes());
        }

        let hash =
            cfgd_core::atomic_write(path, &output).map_err(cfgd_core::errors::CfgdError::Io)?;
        super::widen_world_readable(path).map_err(cfgd_core::errors::CfgdError::Io)?;
        Ok(WrittenFile::edited(path, &existing_content, hash))
    }

    /// What to say of a system file that could not be written.
    fn update_failure(path: &Path, e: &cfgd_core::errors::CfgdError) -> String {
        let denied = matches!(e, cfgd_core::errors::CfgdError::Io(io)
            if io.kind() == std::io::ErrorKind::PermissionDenied);
        let hint = if denied { " (may need root)" } else { "" };
        // absolute-path-ok: a file under /etc, which no home holds
        format!("Failed to update {}{hint}: {e}", path.posix())
    }

    fn write_profile_d_to(
        path: &std::path::Path,
        managed: &BTreeMap<String, String>,
    ) -> Result<Option<String>> {
        if let Some(parent) = path.parent()
            && !parent.exists()
        {
            std::fs::create_dir_all(parent).map_err(cfgd_core::errors::CfgdError::Io)?;
        }

        if managed.is_empty() {
            let _ = std::fs::remove_file(path);
            return Ok(None);
        }

        let mut content = String::from("#!/bin/sh\n# Managed by cfgd — do not edit manually\n\n");
        for (key, value) in managed {
            content.push_str(&format!(
                "export {}={}\n",
                key,
                cfgd_core::shell_escape_value(value)
            ));
        }

        // unrecorded-write-ok: the hash is returned, for `apply` to record
        let hash = cfgd_core::atomic_write_str(path, &content)
            .map_err(cfgd_core::errors::CfgdError::Io)?;
        super::widen_world_readable(path).map_err(cfgd_core::errors::CfgdError::Io)?;
        Ok(Some(hash))
    }

    // --- macOS ---

    fn macos_env_sh_path() -> Result<std::path::PathBuf> {
        Ok(cfgd_core::default_config_dir()?.join("env.sh"))
    }

    fn macos_plist_path(&self) -> PathBuf {
        self.launch_daemons_dir.join(MACOS_LAUNCHD_PLIST_NAME)
    }

    fn macos_current_vars() -> Result<BTreeMap<String, String>> {
        let env_sh = Self::macos_env_sh_path()?;
        Ok(Self::parse_export_file(&env_sh))
    }

    /// Load `~/.config/cfgd/env.sh` from the user's interactive rc, through the
    /// env engine's own source-line writer.
    ///
    /// cfgd writes the file, so cfgd writes the line that loads it: an
    /// instruction to paste one by hand leaves the machine unconverged until
    /// somebody does, and the engine's merge is what keeps a second run from
    /// appending a duplicate.
    fn macos_inject_rc_source_line(cx: &SystemContext<'_>) -> Result<()> {
        let home = cfgd_core::home_dir()?;
        let rc = cfgd_core::reconciler::interactive_rc_path(&home);
        match cfgd_core::reconciler::inject_rc_source_line(&rc, MACOS_SYSTEM_ENV_SOURCE_LINE) {
            Ok(Some(written)) => {
                cx.remember(written);
                cx.report(Role::Info, format!("Updated {}", rc.posix()));
            }
            Ok(None) => {}
            Err(e) => cx.report(
                Role::Warn,
                format!(
                    "Failed to write {}: {}",
                    rc.posix(),
                    cfgd_core::output::collapse_to_subject_line(&e)
                ),
            ),
        }
        Ok(())
    }

    /// Write `~/.config/cfgd/env.sh` — users source this from their shell rc.
    fn macos_write_env_sh(managed: &BTreeMap<String, String>) -> Result<Option<String>> {
        let env_sh = Self::macos_env_sh_path()?;
        if let Some(parent) = env_sh.parent() {
            std::fs::create_dir_all(parent).map_err(cfgd_core::errors::CfgdError::Io)?;
        }

        if managed.is_empty() {
            let _ = std::fs::remove_file(&env_sh);
            return Ok(None);
        }

        let mut content = String::from(
            "#!/bin/sh\n# Managed by cfgd — do not edit manually\n# Source this from your shell rc: . ~/.config/cfgd/env.sh\n\n",
        );
        for (key, value) in managed {
            content.push_str(&format!(
                "export {}={}\n",
                key,
                cfgd_core::shell_escape_value(value)
            ));
        }

        // unrecorded-write-ok: the hash is returned, for `apply` to record
        let hash = cfgd_core::atomic_write_str(&env_sh, &content)
            .map_err(cfgd_core::errors::CfgdError::Io)?;
        // This configurator runs privileged, and `default_config_dir()` resolves
        // from the running process's HOME: under `sudo -E cfgd apply` the file
        // lands root-owned in the invoking user's home, whose rc line then gets
        // EACCES on its own `. ~/.config/cfgd/env.sh`.
        super::widen_world_readable(&env_sh).map_err(cfgd_core::errors::CfgdError::Io)?;
        Ok(Some(hash))
    }

    /// Write the system LaunchDaemon plist that publishes env vars system-wide via
    /// `launchctl setenv` at load (root launchd, system domain).
    fn write_launchd_plist_to(
        &self,
        plist_path: &Path,
        managed: &BTreeMap<String, String>,
    ) -> Result<Option<String>> {
        if let Some(parent) = plist_path.parent() {
            std::fs::create_dir_all(parent).map_err(cfgd_core::errors::CfgdError::Io)?;
        }

        if managed.is_empty() {
            // Unload (best-effort) then remove. `launchctl unload` no-ops/fails harmlessly on a
            // path that was never loaded or off-macOS; log and proceed to removal.
            let mut unload = self.launchctl.command(cfgd_core::launchctl_job_cmd);
            unload.args(["unload", &plist_path.to_string_lossy()]);
            if let Err(e) = cfgd_core::command_output(&mut unload) {
                tracing::debug!("launchctl unload (cleanup): {e}");
            }
            let _ = std::fs::remove_file(plist_path);
            return Ok(None);
        }

        // Shares the launchd plist generator with the user-scope `spec.env` path — they differ
        // only by Label (system: com.cfgd.environment) and install domain (LaunchDaemon vs Agent).
        let plist = cfgd_core::reconciler::launchd_env_plist("com.cfgd.environment", managed);

        // unrecorded-write-ok: the hash is returned, for `apply` to record
        let hash = cfgd_core::atomic_write_str(plist_path, &plist)
            .map_err(cfgd_core::errors::CfgdError::Io)?;
        // launchd loads a system daemon only if its plist is owned by root and
        // readable; the write lands 0600.
        super::widen_world_readable(plist_path).map_err(cfgd_core::errors::CfgdError::Io)?;
        Ok(Some(hash))
    }

    /// Set env vars in the current launchd session immediately, via the shared
    /// live-session layer (also used by the user-scope `spec.env` path).
    fn macos_launchctl_setenv(&self, managed: &BTreeMap<String, String>, cx: &SystemContext<'_>) {
        for (key, value) in managed {
            let set = cfgd_core::launchctl_setenv_with(
                self.launchctl.command(cfgd_core::launchctl_cmd),
                key,
                value,
            );
            if let Some(failure) = set.failure() {
                cx.report(Role::Warn, failure);
            }
        }
    }

    // --- Windows ---

    /// Parse the output of `reg query HKCU\Environment` into a map of variable
    /// names to values. Handles both `REG_SZ` and `REG_EXPAND_SZ` value types.
    fn parse_reg_query_output(stdout: &str) -> BTreeMap<String, String> {
        stdout
            .lines()
            .filter_map(|line| {
                let (name, _reg_type, value) = parse_reg_line(line)?;
                Some((name.to_string(), value.to_string()))
            })
            .collect()
    }

    /// Read current user environment variables from the Windows registry.
    /// On non-Windows platforms, returns empty map.
    fn windows_current_vars(&self) -> BTreeMap<String, String> {
        if !cfg!(windows) {
            return BTreeMap::new();
        }
        let output = match cfgd_core::command_output(
            self.reg
                .command(cfgd_core::reg_cmd)
                .args(["query", r"HKCU\Environment"]),
        ) {
            Ok(o) if o.status.success() => o,
            _ => return BTreeMap::new(),
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        Self::parse_reg_query_output(&stdout)
    }

    /// Set a user environment variable via `setx` (persists to registry), via
    /// the shared live-session layer.
    fn windows_set_var(&self, name: &str, value: &str, cx: &SystemContext<'_>) {
        let set = cfgd_core::windows_setx_with(self.setx.command(cfgd_core::setx_cmd), name, value);
        if let Some(failure) = set.failure() {
            cx.report(Role::Warn, failure);
        }
    }
}

// no-tool-ok: writes the env and rc files itself, so it drives no binary
impl SystemConfigurator for EnvironmentConfigurator {
    fn name(&self) -> &str {
        "environment"
    }

    fn is_available(&self) -> bool {
        cfg!(unix) || cfg!(windows)
    }

    fn current_state(&self) -> Result<serde_yaml::Value> {
        let vars = if on_windows() {
            self.windows_current_vars()
        } else if host_is_macos() {
            Self::macos_current_vars()?
        } else {
            self.linux_current_vars()
        };
        let mut mapping = serde_yaml::Mapping::new();
        for (key, value) in vars {
            mapping.insert(
                serde_yaml::Value::String(key),
                serde_yaml::Value::String(value),
            );
        }
        Ok(serde_yaml::Value::Mapping(mapping))
    }

    fn diff(&self, desired: &serde_yaml::Value) -> Result<Vec<SystemDrift>> {
        let desired_vars = Self::desired_vars(desired);
        let current_vars = if on_windows() {
            self.windows_current_vars()
        } else if host_is_macos() {
            Self::macos_current_vars()?
        } else {
            self.linux_current_vars()
        };
        let mut drifts = Vec::new();

        for (key, desired_value) in &desired_vars {
            match current_vars.get(key) {
                Some(current_value) if current_value == desired_value => {}
                Some(current_value) => {
                    drifts.push(SystemDrift {
                        key: key.clone(),
                        expected: desired_value.clone(),
                        actual: current_value.clone(),
                    });
                }
                None => {
                    drifts.push(SystemDrift {
                        key: key.clone(),
                        expected: desired_value.clone(),
                        actual: String::new(),
                    });
                }
            }
        }

        if host_is_macos() && !desired_vars.is_empty() {
            let rc = cfgd_core::reconciler::interactive_rc_path(&cfgd_core::home_dir()?);
            // One it cannot read is the write's to report, as a missing variable is.
            let loaded = std::fs::read(&rc).is_ok_and(|held| {
                String::from_utf8_lossy(&held)
                    .lines()
                    .any(|line| line == MACOS_SYSTEM_ENV_SOURCE_LINE)
            });
            if !loaded {
                drifts.push(SystemDrift {
                    key: cfgd_core::to_posix_string(&rc),
                    expected: "source line present".to_string(),
                    actual: "source line missing".to_string(),
                });
            }
        }

        Ok(drifts)
    }

    fn deployed_files(&self, desired: &serde_yaml::Value) -> Result<Vec<PathBuf>> {
        if on_windows() || Self::desired_vars(desired).is_empty() {
            return Ok(Vec::new());
        }
        if host_is_macos() {
            return Ok(vec![
                Self::macos_env_sh_path()?,
                cfgd_core::reconciler::interactive_rc_path(&cfgd_core::home_dir()?),
                self.macos_plist_path(),
            ]);
        }
        Ok(vec![self.etc_environment.clone(), self.profile_d.clone()])
    }

    fn environment_files(&self, desired: &serde_yaml::Value) -> Result<Vec<PathBuf>> {
        self.deployed_files(desired)
    }

    // Windows keeps the variables in the registry, and a Mac gets them in its
    // live session as well.
    fn changes_environment_files_alone(&self) -> bool {
        !on_windows() && !host_is_macos()
    }

    fn apply(&self, desired: &serde_yaml::Value, cx: &SystemContext<'_>) -> Result<()> {
        let managed = Self::desired_vars(desired);
        if managed.is_empty() {
            return Ok(());
        }

        let plural = if managed.len() == 1 { "" } else { "s" };
        cx.report(
            Role::Info,
            format!("Managing {} environment variable{plural}", managed.len()),
        );

        if on_windows() {
            for (key, value) in &managed {
                self.windows_set_var(key, value, cx);
            }
            cx.report(
                Role::Info,
                format!(
                    "Set {} user environment variable{plural} via setx",
                    managed.len()
                ),
            );
        } else if host_is_macos() {
            // macOS: ~/.config/cfgd/env.sh for shells
            match Self::macos_write_env_sh(&managed) {
                Ok(hash) => {
                    let env_sh = Self::macos_env_sh_path()?;
                    if let Some(hash) = hash {
                        cx.wrote(&env_sh, hash);
                    }
                    cx.report(Role::Info, format!("Updated {}", env_sh.posix()));
                    Self::macos_inject_rc_source_line(cx)?;
                }
                Err(e) => {
                    cx.report(
                        Role::Warn,
                        format!(
                            "Failed to write env.sh: {}",
                            cfgd_core::output::collapse_to_subject_line(&e)
                        ),
                    );
                }
            }

            // macOS: launchd plist for GUI apps
            match self.write_launchd_plist_to(&self.macos_plist_path(), &managed) {
                Ok(hash) => {
                    let plist = self.macos_plist_path();
                    if let Some(hash) = hash {
                        cx.wrote(&plist, hash);
                    }
                    cx.report(Role::Info, format!("Updated {}", plist.posix()));
                }
                Err(e) => {
                    cx.report(
                        Role::Warn,
                        format!(
                            "Failed to write launchd plist: {}",
                            cfgd_core::output::collapse_to_subject_line(&e)
                        ),
                    );
                }
            }

            // macOS: set vars in current session immediately
            self.macos_launchctl_setenv(&managed, cx);
        } else {
            // Linux: /etc/environment
            for (key, _) in managed.iter().filter(|(_, v)| !Self::pam_can_hold(v)) {
                cx.report(
                    Role::Warn,
                    format!(
                        "{key} left out of {}: its value holds a # or a newline, where that file's \
                         values end",
                        self.etc_environment.posix()
                    ),
                );
            }
            match Self::write_etc_environment_to(&self.etc_environment, &managed) {
                Ok(written) => {
                    cx.remember(written);
                    cx.report(
                        Role::Info,
                        format!("Updated {}", self.etc_environment.posix()),
                    );
                }
                Err(e) => {
                    cx.report(Role::Warn, Self::update_failure(&self.etc_environment, &e));
                }
            }

            // Linux: /etc/profile.d/cfgd-env.sh
            match Self::write_profile_d_to(&self.profile_d, &managed) {
                Ok(hash) => {
                    if let Some(hash) = hash {
                        cx.wrote(&self.profile_d, hash);
                    }
                    cx.report(Role::Info, format!("Updated {}", self.profile_d.posix()));
                }
                Err(e) => {
                    cx.report(Role::Warn, Self::update_failure(&self.profile_d, &e));
                }
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests;
