use std::fs;
use std::path::Path;

use cfgd_core::PathDisplayExt;
use cfgd_core::errors::{CfgdError, Result};
use cfgd_core::output::Role;
use cfgd_core::providers::{SystemConfigurator, SystemContext, SystemDrift};

use super::super::{diff_yaml_mapping, yaml_value_to_string};
use super::format::{find_toml_value, set_toml_value};

// ---------------------------------------------------------------------------
// ContainerdConfigurator
// ---------------------------------------------------------------------------

/// Manages containerd configuration.
///
/// Config format:
/// ```yaml
/// containerd:
///   configPath: /etc/containerd/config.toml
///   settings:
///     SystemdCgroup: true
///     sandbox_image: "registry.k8s.io/pause:3.9"
/// ```
pub struct ContainerdConfigurator {
    /// The config file written when `configPath` is not declared.
    default_config_path: std::path::PathBuf,
    /// The `systemctl` the restart goes through.
    systemctl: crate::system::ToolBin,
}

impl Default for ContainerdConfigurator {
    fn default() -> Self {
        Self {
            default_config_path: std::path::PathBuf::from(Self::DEFAULT_CONFIG_PATH),
            systemctl: crate::system::ToolBin::default(),
        }
    }
}

impl ContainerdConfigurator {
    /// The default config path re-rooted under `root` and `systemctl`
    /// replaced by the test's stand-in, so an apply writes nothing outside
    /// `root` and restarts no host service.
    #[cfg(all(test, unix))]
    pub(crate) fn under_root(
        root: &std::path::Path,
        systemctl: &cfgd_core::test_helpers::StandIn,
    ) -> Self {
        Self {
            default_config_path: crate::system::under_root(root, Self::DEFAULT_CONFIG_PATH),
            systemctl: crate::system::ToolBin::stand_in(systemctl),
        }
    }

    pub(super) const DEFAULT_CONFIG_PATH: &'static str = "/etc/containerd/config.toml";

    pub(super) fn read_current_config(path: &Path) -> Result<toml::Table> {
        if !path.exists() {
            return Ok(toml::Table::new());
        }
        let content = fs::read_to_string(path)?;
        content.parse::<toml::Table>().map_err(|e| {
            CfgdError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("failed to parse containerd config {}: {}", path.posix(), e),
            ))
        })
    }

    fn restart_containerd(&self) -> Result<()> {
        let mut cmd = self.systemctl.command(cfgd_core::systemctl_cmd);
        cmd.args(["restart", "containerd"]);
        let output = cfgd_core::command_output_with_timeout(&mut cmd, cfgd_core::COMMAND_TIMEOUT)
            .map_err(CfgdError::Io)?;

        if !output.status.success() {
            return Err(CfgdError::Io(std::io::Error::other(format!(
                "systemctl restart containerd failed: {}",
                cfgd_core::stderr_lossy_trimmed(&output)
            ))));
        }
        Ok(())
    }
}

// long-line-ok: a hatch is read off its own line, so it cannot wrap
// no-tool-ok: containerd comes from the node's own provisioning, and no package cfgd can install puts a container runtime on a machine that has none
impl SystemConfigurator for ContainerdConfigurator {
    fn name(&self) -> &str {
        "containerd"
    }

    fn is_available(&self) -> bool {
        cfgd_core::command_available("containerd")
    }

    fn current_state(&self) -> Result<serde_yaml::Value> {
        Ok(serde_yaml::Value::Mapping(serde_yaml::Mapping::new()))
    }

    fn diff(&self, desired: &serde_yaml::Value) -> Result<Vec<SystemDrift>> {
        let config_path = super::config_path(desired, &self.default_config_path);
        let current = Self::read_current_config(&config_path)?;

        let settings = match desired.get("settings").and_then(|v| v.as_mapping()) {
            Some(m) => m,
            None => return Ok(Vec::new()),
        };

        Ok(diff_yaml_mapping(
            settings,
            "",
            yaml_value_to_string,
            |key_str| find_toml_value(&current, key_str).unwrap_or_else(|| "<not set>".to_string()),
        ))
    }

    fn deployed_files(&self, desired: &serde_yaml::Value) -> Result<Vec<std::path::PathBuf>> {
        let settings = desired.get("settings").and_then(|v| v.as_mapping());
        Ok(settings
            .filter(|settings| !settings.is_empty())
            .map(|_| super::config_path(desired, &self.default_config_path))
            .into_iter()
            .collect())
    }

    fn apply(&self, desired: &serde_yaml::Value, cx: &SystemContext<'_>) -> Result<()> {
        let config_path = super::config_path(desired, &self.default_config_path);

        let settings = match desired.get("settings").and_then(|v| v.as_mapping()) {
            Some(m) => m,
            None => return Ok(()),
        };

        if settings.is_empty() {
            return Ok(());
        }

        let mut current = Self::read_current_config(&config_path)?;

        for (key, desired_val) in settings {
            let key_str = match key.as_str() {
                Some(k) => k,
                None => continue,
            };
            let desired_str = yaml_value_to_string(desired_val);

            cx.report(
                Role::Info,
                format!("containerd: setting {} = {}", key_str, desired_str),
            );
            set_toml_value(&mut current, key_str, desired_val);
        }

        cfgd_core::ensure_parent_dir(&config_path)?;

        let content = toml::to_string_pretty(&current).map_err(|e| {
            CfgdError::Io(std::io::Error::other(format!(
                "failed to serialize containerd config: {}",
                e
            )))
        })?;

        // Validate serialized TOML can be re-parsed before writing. The output
        // is a document (top-level key/value pairs), so it must round-trip
        // through `toml::Table`; `toml::Value`'s parser rejects a document body.
        if let Err(e) = content.parse::<toml::Table>() {
            return Err(CfgdError::Io(std::io::Error::other(format!(
                "containerd config validation failed — aborting write: {}",
                e
            ))));
        }

        // Backup existing config before overwriting
        let backup = cfgd_core::capture_file_state(&config_path).map_err(CfgdError::Io)?;

        // user-scope-ok: read by the containerd daemon as root, outside any user session
        cx.write_file(&config_path, content.as_bytes())?;

        cx.report(Role::Info, "Restarting containerd");
        if let Err(e) = self.restart_containerd() {
            // Restart failed — attempt rollback
            if let Some(ref state) = backup
                && !state.is_symlink
                && !state.oversized
            {
                cx.report(
                    Role::Warn,
                    "containerd restart failed — restoring previous config",
                );
                // user-scope-ok: the rollback of that same root-read file
                if let Err(re) = cx.restore_file(&config_path, &state.content) {
                    cx.report(
                        Role::Warn,
                        format!(
                            "rollback: failed to restore config: {}",
                            cfgd_core::output::collapse_to_subject_line(&re)
                        ),
                    );
                } else if let Err(re) = self.restart_containerd() {
                    cx.report(
                        Role::Warn,
                        format!(
                            "rollback: containerd restart also failed: {}",
                            cfgd_core::output::collapse_to_subject_line(&re)
                        ),
                    );
                }
            }
            return Err(e);
        }

        Ok(())
    }
}
