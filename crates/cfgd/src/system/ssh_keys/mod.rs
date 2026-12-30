use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use cfgd_core::PathDisplayExt;
use cfgd_core::errors::{CfgdError, Result};
use cfgd_core::output::Role;
use cfgd_core::providers::{SystemConfigurator, SystemContext, SystemDrift};

// ---------------------------------------------------------------------------
// Config types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshKeySpec {
    pub name: String,
    #[serde(rename = "type", default = "default_key_type")]
    pub key_type: String,
    pub bits: Option<u32>,
    pub path: Option<String>,
    pub comment: Option<String>,
    pub passphrase: Option<String>,
    #[serde(default = "default_permissions")]
    pub permissions: String,
}

fn default_key_type() -> String {
    "ed25519".to_string()
}

fn default_permissions() -> String {
    "600".to_string()
}

impl SshKeySpec {
    /// Resolve the effective private key path (expands tilde, applies type default).
    fn resolved_path(&self) -> Result<PathBuf> {
        let declared = match (&self.path, self.key_type.as_str()) {
            (Some(p), _) => p.as_str(),
            (None, "rsa") => "~/.ssh/id_rsa",
            (None, _) => "~/.ssh/id_ed25519",
        };
        cfgd_core::expand_tilde(Path::new(declared), "SSH key path")
    }

    /// Parse the `permissions` string (octal like "600") into a u32 mode.
    fn permissions_mode(&self) -> Result<u32> {
        cfgd_core::parse_octal_mode(&self.permissions).map_err(|_| {
            CfgdError::Config(cfgd_core::errors::ConfigError::Invalid {
                message: format!(
                    "invalid permissions '{}' for SSH key '{}': must be an octal string like '600'",
                    self.permissions, self.name
                ),
            })
        })
    }
}

// ---------------------------------------------------------------------------
// SshKeysConfigurator
// ---------------------------------------------------------------------------

pub struct SshKeysConfigurator;

impl SshKeysConfigurator {
    /// Deserialize the desired value into a list of `SshKeySpec`.
    fn parse_desired(desired: &serde_yaml::Value) -> Result<Vec<SshKeySpec>> {
        let seq = match desired.as_sequence() {
            Some(s) => s,
            None => return Ok(Vec::new()),
        };
        let mut specs = Vec::with_capacity(seq.len());
        for item in seq {
            let spec: SshKeySpec = serde_yaml::from_value(item.clone()).map_err(|e| {
                CfgdError::Config(cfgd_core::errors::ConfigError::Invalid {
                    message: format!("invalid sshKeys entry: {}", e),
                })
            })?;
            // Validate key type — only ed25519 and rsa are supported
            match spec.key_type.as_str() {
                "ed25519" | "rsa" => {}
                other => {
                    return Err(CfgdError::Config(cfgd_core::errors::ConfigError::Invalid {
                        message: format!(
                            "unsupported key type '{}' for SSH key '{}': only 'ed25519' and 'rsa' are supported",
                            other, spec.name
                        ),
                    }));
                }
            }
            specs.push(spec);
        }
        Ok(specs)
    }

    /// Detect the key type of an existing key by reading the public key header.
    ///
    /// Reads `<path>.pub` rather than the private key to avoid any passphrase prompt.
    fn detect_key_type(private_path: &Path) -> Option<String> {
        let pub_path = {
            let mut p = private_path.to_path_buf();
            let ext = p
                .extension()
                .map(|e| format!("{}.pub", e.to_string_lossy()))
                .unwrap_or_else(|| "pub".to_string());
            p.set_extension(ext);
            p
        };
        let content = fs::read_to_string(&pub_path).ok()?;
        let first_word = content.split_whitespace().next()?;
        // Map OpenSSH public key type header to our config key type name
        let key_type = match first_word {
            "ssh-rsa" => "rsa",
            "ssh-ed25519" => "ed25519",
            "ecdsa-sha2-nistp256" | "ecdsa-sha2-nistp384" | "ecdsa-sha2-nistp521" => "ecdsa",
            other => other,
        };
        Some(key_type.to_string())
    }

    /// Read current Unix permissions of a file as an octal string (e.g. "600").
    fn current_perms_str(path: &Path) -> Option<String> {
        let meta = fs::metadata(path).ok()?;
        let mode = cfgd_core::file_permissions_mode(&meta)?;
        Some(format!("{:o}", mode))
    }

    /// Ensure the SSH directory (parent of `path`) exists, open to its owner only.
    fn ensure_ssh_dir(path: &Path, cx: &SystemContext<'_>) -> Result<()> {
        let dir = match path.parent() {
            Some(d) => d,
            None => return Ok(()),
        };
        if !dir.exists() {
            cx.report(
                Role::Info,
                format!("Creating SSH directory: {}", dir.posix()),
            );
            fs::create_dir_all(dir)?;
            // No-follow: this runs under the invoking user's HOME, which an
            // elevated run does not own, so a swap between the create and the
            // chmod would point 0700 at a directory root needs readable.
            cfgd_core::restrict_new_dir(dir)?;
        }
        Ok(())
    }

    /// Generate an SSH key pair using `ssh-keygen`.
    fn generate_key(spec: &SshKeySpec, path: &Path, cx: &SystemContext<'_>) -> Result<()> {
        cx.report(
            Role::Info,
            format!(
                "Generating {} SSH key '{}' at {}",
                spec.key_type,
                spec.name,
                path.posix()
            ),
        );

        let mut cmd = cfgd_core::tool_cmd(cfgd_core::CFGD_SSH_KEYGEN_BIN_ENV, "ssh-keygen");
        cmd.arg("-t").arg(&spec.key_type);
        cmd.arg("-f").arg(path);

        // RSA bits
        if spec.key_type == "rsa" {
            if let Some(bits) = spec.bits {
                cmd.arg("-b").arg(bits.to_string());
            } else {
                cmd.arg("-b").arg("4096");
            }
        }

        // Comment
        if let Some(ref comment) = spec.comment {
            cmd.arg("-C").arg(comment);
        }

        // Passphrase: always generates without a passphrase. The `passphrase`
        // field is reserved for future secret-provider URI resolution.
        cmd.arg("-N").arg("");

        let output = cfgd_core::command_output(&mut cmd).map_err(CfgdError::Io)?;

        if !output.status.success() {
            return Err(CfgdError::Io(std::io::Error::other(format!(
                "ssh-keygen failed for key '{}': {}",
                spec.name,
                cfgd_core::stderr_lossy_trimmed(&output)
            ))));
        }

        Ok(())
    }

    /// Apply correct permissions to a private key file.
    fn apply_permissions(spec: &SshKeySpec, path: &Path, cx: &SystemContext<'_>) -> Result<()> {
        let mode = spec.permissions_mode()?;
        cx.report(
            Role::Info,
            format!(
                "Setting permissions {} on {}",
                spec.permissions,
                path.posix()
            ),
        );
        // No-follow: the declared mode can be as wide as 0644, and the key path
        // sits in a directory the invoking user owns, so following a symlink
        // planted there would hand that mode to any file on the machine.
        cfgd_core::set_file_permissions_nofollow(path, mode)?;
        // Windows has no modes, and a key made in a directory other users can
        // read takes that directory's access list.
        #[cfg(windows)]
        if mode & 0o077 == 0 {
            cfgd_core::restrict_new_file(path, path)?;
        }
        Ok(())
    }
}

impl SystemConfigurator for SshKeysConfigurator {
    fn name(&self) -> &str {
        "sshKeys"
    }

    fn is_available(&self) -> bool {
        cfgd_core::command_available_with_seam(cfgd_core::CFGD_SSH_KEYGEN_BIN_ENV, "ssh-keygen")
    }

    fn required_tool(&self) -> Option<&'static str> {
        Some("ssh-keygen")
    }

    fn home_refusal(&self, desired: &serde_yaml::Value) -> Option<cfgd_core::errors::ConfigError> {
        // A malformed entry is the diff's to report.
        Self::parse_desired(desired)
            .ok()?
            .iter()
            .find_map(|spec| cfgd_core::home_refusal_of(spec.resolved_path()))
    }

    fn current_state(&self) -> Result<serde_yaml::Value> {
        // Return empty sequence — state is computed on demand during diff
        Ok(serde_yaml::Value::Sequence(Vec::new()))
    }

    fn diff(&self, desired: &serde_yaml::Value) -> Result<Vec<SystemDrift>> {
        let specs = Self::parse_desired(desired)?;
        let mut drifts = Vec::new();

        for spec in &specs {
            let path = spec.resolved_path()?;
            // The reconciler composes `system:<configurator>.<key>` around this
            // key, so naming the configurator here would double it into the
            // persisted resource id and every rendered line.
            let key_id = spec.name.as_str();

            if !path.exists() {
                drifts.push(SystemDrift {
                    key: format!("{}.exists", key_id),
                    expected: "present".to_string(),
                    actual: "missing".to_string(),
                });
                // No further checks possible without the key
                continue;
            }

            // Check key type via public key file
            if let Some(actual_type) = Self::detect_key_type(&path)
                && actual_type != spec.key_type
            {
                drifts.push(SystemDrift {
                    key: format!("{}.type", key_id),
                    expected: spec.key_type.clone(),
                    actual: actual_type,
                });
            }

            // Check permissions (Unix only; Windows always matches)
            if let Some(actual_perms) = Self::current_perms_str(&path)
                && actual_perms != spec.permissions
            {
                drifts.push(SystemDrift {
                    key: format!("{}.permissions", key_id),
                    expected: spec.permissions.clone(),
                    actual: actual_perms,
                });
            }
        }

        Ok(drifts)
    }

    fn apply(&self, desired: &serde_yaml::Value, cx: &SystemContext<'_>) -> Result<()> {
        let specs = Self::parse_desired(desired)?;

        for spec in &specs {
            let path = spec.resolved_path()?;

            // Warn about unsupported passphrase field
            if spec.passphrase.is_some() {
                cx.report(
                    Role::Warn,
                    format!(
                        "SSH key '{}': passphrase field is not yet supported; key will be generated without passphrase",
                        spec.name
                    ),
                );
            }

            // Ensure parent directory exists with mode 700
            Self::ensure_ssh_dir(&path, cx)?;

            if !path.exists() {
                // Generate new key
                Self::generate_key(spec, &path, cx)?;
                // ssh-keygen already sets 600 on the private key, but enforce our config
                Self::apply_permissions(spec, &path, cx)?;
            } else {
                // Key exists — only fix permissions if wrong
                let needs_perms_fix = Self::current_perms_str(&path)
                    .map(|p| p != spec.permissions)
                    .unwrap_or(false);

                if needs_perms_fix {
                    Self::apply_permissions(spec, &path, cx)?;
                }

                // Type mismatch is drift but an existing key is NOT regenerated
                // to avoid destroying data. Warn the user instead.
                if let Some(actual_type) = Self::detect_key_type(&path)
                    && actual_type != spec.key_type
                {
                    cx.report(
                        Role::Warn,
                        format!(
                            "SSH key '{}' at {} is type '{}' but '{}' is desired; \
                             cfgd will not overwrite an existing key — remove it manually to regenerate",
                            spec.name,
                            path.posix(),
                            actual_type,
                            spec.key_type
                        ),
                    );
                }
            }
        }

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[cfg(unix)]
mod tests;
