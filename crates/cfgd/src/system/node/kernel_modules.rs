use std::fs;
use std::path::Path;
use std::process::Command;

use cfgd_core::errors::{CfgdError, Result};
use cfgd_core::output::Role;
use cfgd_core::providers::{SystemConfigurator, SystemContext, SystemDrift};

use super::super::ToolBin;

// ---------------------------------------------------------------------------
// KernelModuleConfigurator
// ---------------------------------------------------------------------------

/// Manages kernel module loading.
///
/// Config format:
/// ```yaml
/// kernel-modules:
///   - br_netfilter
///   - overlay
///   - ip_vs
/// ```
pub struct KernelModuleConfigurator {
    /// Where the boot-time module list is written (`/etc/modules-load.d`).
    conf_dir: std::path::PathBuf,
    /// The `modprobe` that loads a module.
    modprobe: ToolBin,
    /// The `lsmod` asked when `/proc/modules` cannot be read.
    lsmod: ToolBin,
}

/// The drop-in directory `systemd-modules-load` reads at boot.
const MODULES_LOAD_DIR: &str = "/etc/modules-load.d";
const CONF_FILE: &str = "cfgd.conf";

/// Test seam for the `modprobe` binary.
pub const MODPROBE_BIN_ENV: &str = "CFGD_MODPROBE_BIN";

/// Test seam for the `lsmod` binary.
pub const LSMOD_BIN_ENV: &str = "CFGD_LSMOD_BIN";

impl Default for KernelModuleConfigurator {
    fn default() -> Self {
        Self {
            conf_dir: std::path::PathBuf::from(MODULES_LOAD_DIR),
            modprobe: ToolBin::default(),
            lsmod: ToolBin::default(),
        }
    }
}

impl KernelModuleConfigurator {
    /// The drop-in directory re-rooted under `root` and both tools replaced by
    /// the test's stand-ins, so an apply persists nothing outside `root` and
    /// loads nothing into the running kernel.
    #[cfg(all(test, unix))]
    pub(crate) fn under_root(
        root: &Path,
        modprobe: &cfgd_core::test_helpers::StandIn,
        lsmod: &cfgd_core::test_helpers::StandIn,
    ) -> Self {
        Self {
            conf_dir: crate::system::under_root(root, MODULES_LOAD_DIR),
            modprobe: ToolBin::stand_in(modprobe),
            lsmod: ToolBin::stand_in(lsmod),
        }
    }

    fn lsmod_cmd(&self) -> Command {
        self.lsmod
            .command(|| cfgd_core::tool_cmd(LSMOD_BIN_ENV, "lsmod"))
    }

    fn is_module_loaded(&self, module: &str) -> bool {
        let proc_modules = Path::new("/proc/modules");
        if proc_modules.exists()
            && let Ok(content) = fs::read_to_string(proc_modules)
        {
            return content.lines().any(|line| {
                line.split_whitespace()
                    .next()
                    .is_some_and(|name| name == module)
            });
        }

        cfgd_core::command_output(&mut self.lsmod_cmd())
            .ok()
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .any(|line| line.split_whitespace().next().is_some_and(|n| n == module))
            })
            .unwrap_or(false)
    }

    fn load_module(&self, module: &str) -> Result<()> {
        let mut cmd = self
            .modprobe
            .command(|| cfgd_core::tool_cmd(MODPROBE_BIN_ENV, "modprobe"));
        cmd.arg(module);
        let output = cfgd_core::command_output(&mut cmd).map_err(CfgdError::Io)?;

        if !output.status.success() {
            return Err(CfgdError::Io(std::io::Error::other(format!(
                "modprobe {} failed: {}",
                module,
                cfgd_core::stderr_lossy_trimmed(&output)
            ))));
        }
        Ok(())
    }

    pub(super) fn persist_modules_to(
        conf_dir: &Path,
        desired_modules: &[&str],
    ) -> Result<Option<String>> {
        if !conf_dir.exists() {
            fs::create_dir_all(conf_dir)?;
        }
        let conf_path = conf_dir.join(CONF_FILE);

        if desired_modules.is_empty() {
            let _ = fs::remove_file(&conf_path);
            return Ok(None);
        }

        let mut content = String::from("# Managed by cfgd — do not edit manually\n");
        for m in desired_modules {
            content.push_str(m);
            content.push('\n');
        }

        // unrecorded-write-ok: the hash is returned, for `apply` to record
        // user-scope-ok: read by kmod as root at boot, outside any user session
        let hash = cfgd_core::atomic_write_str(&conf_path, &content)?;
        Ok(Some(hash))
    }
}

// no-tool-ok: turns on the running kernel exposing its module list, which no package supplies
impl SystemConfigurator for KernelModuleConfigurator {
    fn name(&self) -> &str {
        "kernelModules"
    }

    fn is_available(&self) -> bool {
        Path::new("/proc/modules").exists()
            || cfgd_core::command_status(
                self.lsmod_cmd()
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null()),
            )
            .map(|s| s.success())
            .unwrap_or(false)
    }

    fn current_state(&self) -> Result<serde_yaml::Value> {
        Ok(serde_yaml::Value::Sequence(Vec::new()))
    }

    fn diff(&self, desired: &serde_yaml::Value) -> Result<Vec<SystemDrift>> {
        let mut drifts = Vec::new();

        let modules = match desired.as_sequence() {
            Some(s) => s,
            None => return Ok(drifts),
        };

        for module_val in modules {
            let module = match module_val.as_str() {
                Some(m) => m,
                None => continue,
            };

            if !self.is_module_loaded(module) {
                drifts.push(SystemDrift {
                    key: module.to_string(),
                    expected: "loaded".to_string(),
                    actual: "not loaded".to_string(),
                });
            }
        }

        Ok(drifts)
    }

    fn deployed_files(&self, desired: &serde_yaml::Value) -> Result<Vec<std::path::PathBuf>> {
        let declared = desired
            .as_sequence()
            .is_some_and(|modules| modules.iter().any(|module| module.is_string()));
        Ok(declared
            .then(|| self.conf_dir.join(CONF_FILE))
            .into_iter()
            .collect())
    }

    fn apply(&self, desired: &serde_yaml::Value, cx: &SystemContext<'_>) -> Result<()> {
        let modules = match desired.as_sequence() {
            Some(s) => s,
            None => return Ok(()),
        };

        let mut desired_names: Vec<&str> = Vec::new();

        for module_val in modules {
            let module = match module_val.as_str() {
                Some(m) => m,
                None => continue,
            };

            desired_names.push(module);

            if self.is_module_loaded(module) {
                continue;
            }

            cx.report(Role::Info, format!("modprobe {}", module));
            self.load_module(module)?;
        }

        match Self::persist_modules_to(&self.conf_dir, &desired_names) {
            Ok(Some(hash)) => cx.wrote(&self.conf_dir.join(CONF_FILE), hash),
            Ok(None) => {}
            Err(e) => cx.report(
                Role::Warn,
                format!("Failed to persist modules: {} (runtime loaded)", e),
            ),
        }

        Ok(())
    }
}
