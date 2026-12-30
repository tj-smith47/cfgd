use std::fs;
use std::path::Path;

use cfgd_core::PathDisplayExt;
use cfgd_core::errors::{CfgdError, Result};
use cfgd_core::output::Role;
use cfgd_core::providers::{SystemConfigurator, SystemContext, SystemDrift};

use super::super::{diff_yaml_mapping, yaml_value_to_string};

// ---------------------------------------------------------------------------
// KubeletConfigurator
// ---------------------------------------------------------------------------

/// Manages kubelet configuration.
///
/// Config format:
/// ```yaml
/// kubelet:
///   configPath: /var/lib/kubelet/config.yaml
///   settings:
///     maxPods: 110
///     cgroupDriver: systemd
/// ```
pub struct KubeletConfigurator {
    /// The config file written when `configPath` is not declared.
    default_config_path: std::path::PathBuf,
    /// The `systemctl` the restart goes through.
    systemctl: crate::system::ToolBin,
}

impl Default for KubeletConfigurator {
    fn default() -> Self {
        Self {
            default_config_path: std::path::PathBuf::from(Self::DEFAULT_CONFIG_PATH),
            systemctl: crate::system::ToolBin::default(),
        }
    }
}

impl KubeletConfigurator {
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

    pub(super) const DEFAULT_CONFIG_PATH: &'static str = "/var/lib/kubelet/config.yaml";

    pub(super) fn read_current_config(path: &Path) -> Result<serde_yaml::Value> {
        if !path.exists() {
            return Ok(serde_yaml::Value::Mapping(serde_yaml::Mapping::new()));
        }
        let content = fs::read_to_string(path)?;
        serde_yaml::from_str(&content).map_err(|e| {
            CfgdError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("failed to parse kubelet config {}: {}", path.posix(), e),
            ))
        })
    }

    fn restart_kubelet(&self) -> Result<()> {
        let mut cmd = self.systemctl.command(cfgd_core::systemctl_cmd);
        cmd.args(["restart", "kubelet"]);
        let output = cfgd_core::command_output_with_timeout(&mut cmd, cfgd_core::COMMAND_TIMEOUT)
            .map_err(CfgdError::Io)?;

        if !output.status.success() {
            return Err(CfgdError::Io(std::io::Error::other(format!(
                "systemctl restart kubelet failed: {}",
                cfgd_core::stderr_lossy_trimmed(&output)
            ))));
        }
        Ok(())
    }
}

// long-line-ok: a hatch is read off its own line, so it cannot wrap
// no-tool-ok: kubelet comes from the node's own cluster provisioning, outside every package manager cfgd drives
impl SystemConfigurator for KubeletConfigurator {
    fn name(&self) -> &str {
        "kubelet"
    }

    fn is_available(&self) -> bool {
        cfgd_core::command_available("kubelet")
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
            |key_str| {
                current
                    .get(key_str)
                    .map(yaml_value_to_string)
                    .unwrap_or_else(|| "<not set>".to_string())
            },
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
        if !current.is_mapping() {
            current = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
        }
        let Some(current_map) = current.as_mapping_mut() else {
            // Unreachable: current was just set to Mapping above. If this somehow
            // triggers, it's an internal logic error — surface it as an error.
            return Err(CfgdError::Io(std::io::Error::other(
                "kubelet config: value is not a mapping after explicit set",
            )));
        };

        for (key, desired_val) in settings {
            let key_str = match key.as_str() {
                Some(k) => k,
                None => continue,
            };
            cx.report(
                Role::Info,
                format!(
                    "kubelet: setting {} = {}",
                    key_str,
                    yaml_value_to_string(desired_val)
                ),
            );
            current_map.insert(
                serde_yaml::Value::String(key_str.to_string()),
                desired_val.clone(),
            );
        }

        if let Some(parent) = config_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let content = serde_yaml::to_string(&current).map_err(|e| {
            CfgdError::Io(std::io::Error::other(format!(
                "failed to serialize kubelet config: {}",
                e
            )))
        })?;

        // Validate serialized YAML can be re-parsed before writing
        if let Err(e) = serde_yaml::from_str::<serde_yaml::Value>(&content) {
            return Err(CfgdError::Io(std::io::Error::other(format!(
                "kubelet config validation failed — aborting write: {}",
                e
            ))));
        }

        // Backup existing config before overwriting
        let backup = cfgd_core::capture_file_state(&config_path).map_err(CfgdError::Io)?;

        // user-scope-ok: read by kubelet as root, outside any user session
        cx.write_file(&config_path, content.as_bytes())?;

        cx.report(Role::Info, "Restarting kubelet");
        if let Err(e) = self.restart_kubelet() {
            if let Some(ref state) = backup
                && !state.is_symlink
                && !state.oversized
            {
                cx.report(
                    Role::Warn,
                    "kubelet restart failed — restoring previous config",
                );
                // user-scope-ok: the rollback of that same root-read file
                if let Err(re) = cx.restore_file(&config_path, &state.content) {
                    emit_warn_with_error(cx, "rollback: failed to restore config", &re);
                } else if let Err(re) = self.restart_kubelet() {
                    emit_warn_with_error(cx, "rollback: kubelet restart also failed", &re);
                }
            }
            return Err(e);
        }

        Ok(())
    }
}

/// Report a `Role::Warn` note whose subject collapses a multi-line error into
/// a single line via `cfgd_core::output::collapse_to_subject_line`.
///
/// Systemctl errors are routinely multi-line (e.g. `"Transport endpoint is not
/// connected\nSee system logs and 'systemctl status kubelet.service' for
/// details."`). Pumping the raw `Display` into a status subject trips
/// `Renderer::write_line`'s debug-assert against embedded newlines.
pub(super) fn emit_warn_with_error(
    cx: &SystemContext<'_>,
    prefix: &str,
    err: &impl std::fmt::Display,
) {
    cx.report(
        Role::Warn,
        format!(
            "{}: {}",
            prefix,
            cfgd_core::output::collapse_to_subject_line(err)
        ),
    );
}
