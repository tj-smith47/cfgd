use secrecy::ExposeSecret;

use crate::errors::Result;
use crate::expand_tilde;
use crate::providers::SecretAction;

/// The plaintext a `Resolve`/`ResolveEnv` action delivers: the resolved value
/// itself, or `spec.secrets[].template` rendered around it. The two arms share
/// this so a file target and an env export of one entry can never disagree
/// about what its template produced.
fn templated_secret(template: Option<&str>, value: &str) -> String {
    match template {
        Some(t) => crate::providers::render_secret_template(t, value),
        None => value.to_string(),
    }
}

/// The ids of the `secret` rows an apply records for one declared secret.
pub struct SecretRowIds {
    file: Option<String>,
    /// How the id of its exported variables opens; the names follow.
    envs: Option<String>,
}

impl SecretRowIds {
    /// # Errors
    ///
    /// A `~` target names a home that does not resolve.
    pub fn of(secret: &crate::config::SecretSpec) -> Result<Self> {
        let target = match &secret.target {
            Some(target) => Some(crate::to_posix_string(expand_tilde(
                target,
                crate::SECRET_TARGET_ROLE,
            )?)),
            None => None,
        };
        Ok(
            match crate::providers::parse_secret_reference(&secret.source) {
                Some((provider, reference)) => Self {
                    file: target.map(|target| format!("{provider}:{target}")),
                    envs: Some(format!("{provider}:{reference}:[")),
                },
                None => Self {
                    file: target,
                    envs: None,
                },
            },
        )
    }

    /// The file the row `id` was recorded for, the inverse of the id
    /// [`Self::of`] gives a target. Only a provider's own name is taken off, so a
    /// target that holds a `:` is read back whole. The id of exported variables
    /// answers with their reference, which names no file.
    pub fn target_in(id: &str) -> &str {
        match id.split_once(':') {
            Some((provider, target)) if crate::providers::is_secret_provider(provider) => target,
            _ => id,
        }
    }

    /// Whether the row `id` was recorded for this secret.
    pub fn names(&self, id: &str) -> bool {
        self.file.as_deref() == Some(id)
            || (self.envs.as_deref()).is_some_and(|envs| id.starts_with(envs))
    }
}

/// The file the action that settled as `description` wrote a secret to. `None`
/// for a secret exported to variables alone and one that was skipped.
pub(super) fn written_target(description: &str) -> Option<&str> {
    match description.strip_prefix("secret:decrypt:") {
        Some(target) => Some(target),
        None => {
            let (_provider, target) = description
                .strip_prefix("secret:resolve:")?
                .split_once(':')?;
            Some(target)
        }
    }
}

impl<'a> super::Reconciler<'a> {
    /// Record the secret file just written at `target`.
    ///
    /// Whoever can read the hash can check a guess at the secret against it, so
    /// it is recorded only in a store no other user can read.
    fn record_secret_file(&self, target: &std::path::Path, hash: &str) -> Result<()> {
        let hash = self.state.may_hold_hash_of_secret(target).then_some(hash);
        self.state.record_written_file(target, hash, Some(true))
    }

    pub(crate) fn apply_secret_action(
        &self,
        action: &SecretAction,
        config_dir: &std::path::Path,
        secret_env_collector: &mut Vec<(String, String)>,
    ) -> Result<String> {
        match action {
            SecretAction::Decrypt { source, target, .. } => {
                let backend = self
                    .registry
                    .secret_backend
                    .as_ref()
                    .ok_or(crate::errors::SecretError::SopsNotFound)?;

                let source_path =
                    crate::resolve_relative_path(source, config_dir).map_err(|_| {
                        crate::errors::SecretError::DecryptionFailed {
                            path: config_dir.join(source),
                            message: "source path contains traversal".to_string(),
                        }
                    })?;

                // Keyed on the RESOLVED path: two declarations naming one file
                // by different relative spellings are one decryption.
                let decrypted = self.secrets.resolve_with(
                    backend.name(),
                    &crate::to_posix_string(&source_path),
                    || backend.decrypt_file(&source_path),
                )?;

                let target_path = expand_tilde(target, crate::SECRET_TARGET_ROLE)?;
                let hash =
                    crate::atomic_write_secret(&target_path, decrypted.expose_secret().as_bytes())?;
                self.record_secret_file(&target_path, &hash)?;

                // Resource-id key, not display: `to_posix_string` folds on every
                // host (unlike `posix()`, a no-op on unix) so a Windows-written
                // key matches the POSIX one every other code path derives.
                Ok(format!(
                    "secret:decrypt:{}",
                    crate::to_posix_string(&target_path)
                ))
            }
            SecretAction::Resolve {
                provider,
                reference,
                target,
                template,
                ..
            } => {
                let value = self.resolve_provider_secret(provider, reference)?;
                let rendered = templated_secret(template.as_deref(), value.expose_secret());

                let target_path = expand_tilde(target, crate::SECRET_TARGET_ROLE)?;
                let hash = crate::atomic_write_secret(&target_path, rendered.as_bytes())?;
                self.record_secret_file(&target_path, &hash)?;

                Ok(format!(
                    "secret:resolve:{}:{}",
                    provider,
                    crate::to_posix_string(&target_path)
                ))
            }
            SecretAction::ResolveEnv {
                provider,
                reference,
                envs,
                template,
                ..
            } => {
                let value = self.resolve_provider_secret(provider, reference)?;

                // Each secret source resolves to exactly ONE value.
                // All env names in `envs` receive the same resolved value.
                // Expose the secret at the boundary where the plaintext is needed for env
                // injection.
                let plaintext = templated_secret(template.as_deref(), value.expose_secret());
                for env_name in envs {
                    secret_env_collector.push((env_name.clone(), plaintext.clone()));
                }

                Ok(format!(
                    "secret:resolve-env:{}:{}:[{}]",
                    provider,
                    reference,
                    envs.join(",")
                ))
            }
            SecretAction::Skip { source, .. } => Ok(format!("secret:skip:{}", source)),
        }
    }

    /// The value `provider` holds for `reference`, resolved at most once per run.
    ///
    /// Shared by the `Resolve` and `ResolveEnv` arms above, which are the SAME
    /// declared reference seen from its two occurrences — the file it lands in
    /// and the variables it exports. Resolving them independently spawned the
    /// provider CLI twice for one value.
    fn resolve_provider_secret(
        &self,
        provider: &str,
        reference: &str,
    ) -> Result<std::sync::Arc<secrecy::SecretString>> {
        let secret_provider = self
            .registry
            .secret_providers
            .iter()
            .find(|p| p.name() == provider)
            .ok_or_else(|| crate::errors::SecretError::ProviderNotAvailable {
                provider: provider.to_string(),
                hint: format!("no provider '{}' registered", provider),
            })?;

        self.secrets
            .resolve_with(provider, reference, || secret_provider.resolve(reference))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secrets_target_is_read_back_out_of_its_row_id() {
        let home = tempfile::tempdir().unwrap();
        let _home = crate::with_test_home_guard(home.path());
        let absolute = crate::to_posix_string(home.path().join("token"));
        for source in ["token.enc.yaml", "op://Vault/Item/Field", "vault://a/b#c"] {
            for target in [&absolute, "C:/Users/me/token", "token", "a:b", "dir/a:b"] {
                let spec: crate::config::SecretSpec =
                    serde_json::from_value(serde_json::json!({"source": source, "target": target}))
                        .unwrap();
                let id = SecretRowIds::of(&spec).unwrap().file.unwrap();
                assert_eq!(SecretRowIds::target_in(&id), target, "{source}: {id}");
            }
        }
    }
}
