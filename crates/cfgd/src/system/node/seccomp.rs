use std::fs;
use std::path::Path;

use cfgd_core::PathDisplayExt;
use cfgd_core::errors::Result;
use cfgd_core::output::Role;
use cfgd_core::providers::{SystemConfigurator, SystemContext, SystemDrift};

use super::format::json_equal;

// ---------------------------------------------------------------------------
// SeccompConfigurator
// ---------------------------------------------------------------------------

/// Manages seccomp profiles for container runtimes.
///
/// Config format:
/// ```yaml
/// seccomp:
///   profilesDir: /etc/cfgd/seccomp
///   profiles:
///     - name: default-audit
///       file: default-audit.json
///       content: |
///         { "defaultAction": "SCMP_ACT_LOG" }
/// ```
pub struct SeccompConfigurator {
    /// The profile directory written when `profilesDir` is not declared.
    default_profiles_dir: std::path::PathBuf,
}

impl Default for SeccompConfigurator {
    fn default() -> Self {
        Self {
            default_profiles_dir: std::path::PathBuf::from(Self::DEFAULT_PROFILES_DIR),
        }
    }
}

impl SeccompConfigurator {
    const DEFAULT_PROFILES_DIR: &'static str = "/etc/cfgd/seccomp";

    /// The default profile directory re-rooted under `root`, so an apply
    /// writes nothing outside it.
    #[cfg(all(test, unix))]
    pub(crate) fn under_root(root: &Path) -> Self {
        Self {
            default_profiles_dir: crate::system::under_root(root, Self::DEFAULT_PROFILES_DIR),
        }
    }

    fn profiles_dir<'a>(&'a self, desired: &'a serde_yaml::Value) -> &'a Path {
        desired
            .get("profilesDir")
            .and_then(|v| v.as_str())
            .map_or(self.default_profiles_dir.as_path(), Path::new)
    }
}

// no-tool-ok: turns on the running kernel carrying seccomp, which no package supplies
impl SystemConfigurator for SeccompConfigurator {
    fn name(&self) -> &str {
        "seccomp"
    }

    fn is_available(&self) -> bool {
        Path::new("/proc/sys/kernel/seccomp").exists()
    }

    fn current_state(&self) -> Result<serde_yaml::Value> {
        Ok(serde_yaml::Value::Mapping(serde_yaml::Mapping::new()))
    }

    fn diff(&self, desired: &serde_yaml::Value) -> Result<Vec<SystemDrift>> {
        let mut drifts = Vec::new();

        let profiles_dir = self.profiles_dir(desired);

        let profiles = match desired.get("profiles").and_then(|v| v.as_sequence()) {
            Some(s) => s,
            None => return Ok(drifts),
        };

        for profile in profiles {
            let name = match profile.get("name").and_then(|v| v.as_str()) {
                Some(n) => n,
                None => continue,
            };

            let file = match profile.get("file").and_then(|v| v.as_str()) {
                Some(f) => f,
                None => continue,
            };

            let profile_path = profiles_dir.join(file);
            if cfgd_core::validate_no_traversal(std::path::Path::new(file)).is_err() {
                continue;
            }

            if !profile_path.exists() {
                drifts.push(SystemDrift {
                    key: name.to_string(),
                    expected: "present".to_string(),
                    actual: "missing".to_string(),
                });
                continue;
            }

            if let Some(desired_content) = profile.get("content").and_then(|v| v.as_str())
                && let Ok(current_content) = fs::read_to_string(&profile_path)
                && !json_equal(desired_content, &current_content)
            {
                drifts.push(SystemDrift {
                    key: format!("{}.content", name),
                    expected: "updated".to_string(),
                    actual: "outdated".to_string(),
                });
            }
        }

        Ok(drifts)
    }

    fn deployed_files(&self, desired: &serde_yaml::Value) -> Result<Vec<std::path::PathBuf>> {
        let profiles = desired.get("profiles").and_then(|v| v.as_sequence());
        let dir = self.profiles_dir(desired);
        Ok(profiles
            .into_iter()
            .flatten()
            .filter(|profile| {
                ["name", "content"]
                    .iter()
                    .all(|key| profile.get(key).is_some_and(|value| value.is_string()))
            })
            .filter_map(|profile| Some(dir.join(profile.get("file")?.as_str()?)))
            .collect())
    }

    fn apply(&self, desired: &serde_yaml::Value, cx: &SystemContext<'_>) -> Result<()> {
        let profiles_dir = self.profiles_dir(desired);

        let profiles = match desired.get("profiles").and_then(|v| v.as_sequence()) {
            Some(s) => s,
            None => return Ok(()),
        };

        fs::create_dir_all(profiles_dir)?;

        for profile in profiles {
            let name = match profile.get("name").and_then(|v| v.as_str()) {
                Some(n) => n,
                None => continue,
            };

            let file = match profile.get("file").and_then(|v| v.as_str()) {
                Some(f) => f,
                None => continue,
            };

            let content = match profile.get("content").and_then(|v| v.as_str()) {
                Some(c) => c,
                None => continue,
            };

            let profile_path = profiles_dir.join(file);
            if let Err(e) = cfgd_core::validate_no_traversal(std::path::Path::new(file)) {
                cx.report(
                    Role::Warn,
                    format!("Skipping seccomp profile {name} ({file}): {e}"),
                );
                continue;
            }
            cx.report(
                Role::Info,
                format!("Writing seccomp profile {}: {}", name, profile_path.posix()),
            );
            // user-scope-ok: read by the container runtime as root, outside any user session
            cx.write_file(&profile_path, content.as_bytes())?;
        }

        Ok(())
    }
}
