// Registry authentication: Docker config.json, env vars, credential helpers,
// bearer token exchange, and base64 encoding for HTTP Basic auth.

use std::collections::HashMap;

use serde::Deserialize;

use crate::errors::OciError;

/// Credentials for authenticating to an OCI registry.
#[derive(Debug, Clone)]
pub struct RegistryAuth {
    pub username: String,
    pub password: String,
}

/// Docker config.json structure (subset).
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DockerConfig {
    #[serde(default)]
    pub(super) auths: HashMap<String, DockerAuthEntry>,
    #[serde(default)]
    pub(super) cred_helpers: HashMap<String, String>,
    /// The helper holding every login `cred_helpers` names no other one for.
    #[serde(default)]
    creds_store: Option<String>,
}

/// The username a credential helper answers with when the secret is an identity
/// token, which the registry's token endpoint redeems.
const IDENTITY_TOKEN_USERNAME: &str = "<token>";

/// The address `docker login` stores a Docker Hub login under.
const DOCKER_HUB_SERVER: &str = "https://index.docker.io/v1/";

#[derive(Debug, Default, Deserialize)]
pub(super) struct DockerAuthEntry {
    pub(super) auth: Option<String>,
    #[serde(default, rename = "identitytoken")]
    identity_token: Option<String>,
}

impl DockerAuthEntry {
    /// The login the entry holds. An empty token or password is none, so the
    /// search goes on to the credential helpers.
    fn credentials(&self) -> Option<RegistryAuth> {
        let token = self.identity_token.as_ref().filter(|t| !t.is_empty());
        match token {
            Some(token) => Some(RegistryAuth {
                username: IDENTITY_TOKEN_USERNAME.to_string(),
                password: token.clone(),
            }),
            None => decode_docker_auth(self.auth.as_ref()?).filter(|a| !a.password.is_empty()),
        }
    }
}

impl RegistryAuth {
    /// Resolve credentials for the given registry hostname.
    ///
    /// Tries, in order:
    /// 1. `REGISTRY_USERNAME` / `REGISTRY_PASSWORD` environment variables
    /// 2. Docker config.json (`~/.docker/config.json`) — base64 auth field
    /// 3. Docker credential helpers (`docker-credential-<helper>`): the one
    ///    `credHelpers` names for the registry, else the `credsStore` one
    pub fn resolve(registry: &str) -> Option<Self> {
        // 1. Environment variables
        if let (Ok(user), Ok(pass)) = (
            std::env::var(super::REGISTRY_USERNAME_ENV),
            std::env::var(super::REGISTRY_PASSWORD_ENV),
        ) && !user.is_empty()
            && !pass.is_empty()
        {
            return Some(RegistryAuth {
                username: user,
                password: pass,
            });
        }

        // 2. Docker config.json
        // home-optional-ok: with no home there is no per-user Docker config to
        // read, and the lookup moves on to anonymous access.
        if let Ok(config_path) = docker_config_path()
            && let Ok(contents) = std::fs::read_to_string(&config_path)
            && let Ok(config) = serde_json::from_str::<DockerConfig>(&contents)
        {
            // Try direct auth entry
            if let Some(auth) = resolve_from_docker_auths(&config.auths, registry) {
                return Some(auth);
            }

            // Try credential helper
            let hub = is_docker_hub(registry).then_some(DOCKER_HUB_SERVER);
            for server in hub.into_iter().chain([registry]) {
                if let Some(helper) = config
                    .cred_helpers
                    .get(server)
                    .or(config.creds_store.as_ref())
                    .filter(|helper| !helper.is_empty())
                    && let Some(auth) = resolve_from_credential_helper(helper, server)
                {
                    return Some(auth);
                }
            }
        }

        None
    }

    /// The HTTP Basic auth header value, or `None` for an identity token,
    /// which only the token endpoint accepts.
    pub(super) fn basic_auth_header(&self) -> Option<String> {
        (!self.is_identity_token()).then(|| {
            format!(
                "Basic {}",
                base64_encode(format!("{}:{}", self.username, self.password).as_bytes())
            )
        })
    }

    fn is_identity_token(&self) -> bool {
        self.username == IDENTITY_TOKEN_USERNAME
    }
}

fn is_docker_hub(registry: &str) -> bool {
    matches!(registry, "docker.io" | "index.docker.io")
}

pub(super) fn docker_config_path() -> crate::errors::Result<std::path::PathBuf> {
    if let Ok(dir) = std::env::var(super::DOCKER_CONFIG_ENV) {
        return Ok(std::path::PathBuf::from(dir).join("config.json"));
    }
    // home-refusal-ok: its one caller reads no home as no Docker config and pulls anonymously
    crate::expand_tilde(
        std::path::Path::new("~/.docker/config.json"),
        "Docker config file",
    )
}

/// Try to find credentials in the Docker config auths map.
/// Keys can be full URLs like `https://ghcr.io` or just hostnames like `ghcr.io`.
pub(super) fn resolve_from_docker_auths(
    auths: &HashMap<String, DockerAuthEntry>,
    registry: &str,
) -> Option<RegistryAuth> {
    // Try exact match and common variants
    let candidates = [
        registry.to_string(),
        format!("https://{}", registry),
        format!("https://{}/v2/", registry),
        format!("https://{}/v1/", registry),
    ];

    for candidate in &candidates {
        if let Some(cred) = auths.get(candidate).and_then(DockerAuthEntry::credentials) {
            return Some(cred);
        }
    }

    // For docker.io, also check index.docker.io
    if is_docker_hub(registry) {
        let alt_candidates = [DOCKER_HUB_SERVER.to_string(), "index.docker.io".to_string()];
        for candidate in &alt_candidates {
            if let Some(cred) = auths.get(candidate).and_then(DockerAuthEntry::credentials) {
                return Some(cred);
            }
        }
    }

    None
}

/// Decode a base64 `user:password` auth string from Docker config.
pub(super) fn decode_docker_auth(auth_b64: &str) -> Option<RegistryAuth> {
    let decoded = base64_decode(auth_b64)?;
    let decoded_str = String::from_utf8(decoded).ok()?;
    let (user, pass) = decoded_str.split_once(':')?;
    if user.is_empty() {
        return None;
    }
    Some(RegistryAuth {
        username: user.to_string(),
        password: pass.to_string(),
    })
}

/// Run a Docker credential helper to get credentials.
fn resolve_from_credential_helper(helper_name: &str, registry: &str) -> Option<RegistryAuth> {
    let helper_bin = format!("docker-credential-{}", helper_name);
    // A helper backed by gpg (`docker-credential-pass`) may ask for a
    // passphrase through pinentry on the terminal.
    let output = crate::spawn_sharing_terminal(
        std::process::Command::new(&helper_bin)
            .arg("get")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null()),
    )
        .ok()
        .and_then(|(mut child, kill)| {
            use std::io::Write;
            if let Some(ref mut stdin) = child.stdin {
                stdin.write_all(registry.as_bytes()).ok();
            }
            drop(child.stdin.take()); // Close stdin so helper can proceed
            let start = std::time::Instant::now();
            let timeout = std::time::Duration::from_secs(10);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => return child.wait_with_output().ok(),
                    Ok(None) if start.elapsed() >= timeout => {
                        kill.force_kill();
                        let _ = child.wait();
                        tracing::warn!(helper = %helper_bin, "credential helper timed out after {}s", timeout.as_secs());
                        return None;
                    }
                    Ok(None) => std::thread::sleep(std::time::Duration::from_millis(50)),
                    Err(_) => return None,
                }
            }
        })?;

    if !output.status.success() {
        return None;
    }

    #[derive(Deserialize)]
    struct CredHelperOutput {
        #[serde(alias = "Username")]
        username: String,
        #[serde(alias = "Secret")]
        secret: String,
    }

    let parsed: CredHelperOutput = serde_json::from_slice(&output.stdout).ok()?;
    if parsed.username.is_empty() {
        return None;
    }
    Some(RegistryAuth {
        username: parsed.username,
        password: parsed.secret,
    })
}

/// Attempt to get a bearer token for the given registry+repository scope.
/// Registries return a 401 with a Www-Authenticate header pointing to a token endpoint.
///
/// `registry` names the request the challenge answered, in every error. A
/// token endpoint that answers with an HTTP error status is
/// [`OciError::AuthFailed`]; one that cannot be reached at all is
/// [`OciError::RequestFailed`].
pub(super) fn get_bearer_token(
    agent: &ureq::Agent,
    www_authenticate: &str,
    auth: Option<&RegistryAuth>,
    registry: &str,
) -> Result<String, OciError> {
    // Parse: Bearer realm="...",service="...",scope="..."
    let realm = extract_auth_param(www_authenticate, "realm");
    let service = extract_auth_param(www_authenticate, "service");
    let scope = extract_auth_param(www_authenticate, "scope");

    let realm = realm.ok_or_else(|| OciError::AuthFailed {
        registry: registry.to_string(),
        message: format!("missing realm in Www-Authenticate header: {www_authenticate}"),
    })?;

    let answer = if let Some(cred) = auth.filter(|cred| cred.is_identity_token()) {
        agent.post(realm).send_form([
            ("grant_type", "refresh_token"),
            ("client_id", "cfgd"),
            ("refresh_token", cred.password.as_str()),
            ("service", service.unwrap_or_default()),
            ("scope", scope.unwrap_or_default()),
        ])
    } else {
        let mut url = realm.to_string();
        let mut params = Vec::new();
        if let Some(svc) = service {
            params.push(format!("service={}", svc));
        }
        if let Some(sc) = scope {
            params.push(format!("scope={}", sc));
        }
        if !params.is_empty() {
            url = format!("{}?{}", url, params.join("&"));
        }

        let mut req = agent.get(&url);
        if let Some(basic) = auth.and_then(RegistryAuth::basic_auth_header) {
            req = req.header("Authorization", &basic);
        }
        req.call()
    };

    let mut resp = answer.map_err(|e| match e {
        ureq::Error::StatusCode(_) => OciError::AuthFailed {
            registry: registry.to_string(),
            message: format!("token request failed: {e}"),
        },
        e => OciError::RequestFailed {
            message: format!("token request for {registry} failed: {e}"),
        },
    })?;

    #[derive(Deserialize)]
    struct TokenResponse {
        token: Option<String>,
        access_token: Option<String>,
    }

    let body_str = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| OciError::RequestFailed {
            message: format!("cannot read the token response for {registry}: {e}"),
        })?;
    let body: TokenResponse =
        serde_json::from_str(&body_str).map_err(|e| OciError::AuthFailed {
            registry: registry.to_string(),
            message: format!("invalid token response JSON: {e}"),
        })?;

    body.token
        .or(body.access_token)
        .ok_or_else(|| OciError::AuthFailed {
            registry: registry.to_string(),
            message: "no token in response".to_string(),
        })
}

pub(super) fn extract_auth_param<'a>(header: &'a str, param: &str) -> Option<&'a str> {
    let search = format!("{param}=\"");
    let start = header.find(&search)?;
    let value_start = start + search.len();
    let end = header[value_start..].find('"')?;
    Some(&header[value_start..value_start + end])
}

// ---------------------------------------------------------------------------
// Base64 helpers (no external dependency needed for this)
// ---------------------------------------------------------------------------

pub(super) fn base64_encode(data: &[u8]) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = String::new();
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;

        result.push(CHARS[((triple >> 18) & 0x3F) as usize] as char);
        result.push(CHARS[((triple >> 12) & 0x3F) as usize] as char);

        if chunk.len() > 1 {
            result.push(CHARS[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            result.push('=');
        }

        if chunk.len() > 2 {
            result.push(CHARS[(triple & 0x3F) as usize] as char);
        } else {
            result.push('=');
        }
    }
    result
}

pub(super) fn base64_decode(input: &str) -> Option<Vec<u8>> {
    fn char_val(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            b'=' => Some(0),
            _ => None,
        }
    }

    let input = input.trim();
    if input.is_empty() {
        return Some(Vec::new());
    }

    let bytes = input.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }

    let mut result = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let a = char_val(chunk[0])?;
        let b = char_val(chunk[1])?;
        let c = char_val(chunk[2])?;
        let d = char_val(chunk[3])?;

        let triple = ((a as u32) << 18) | ((b as u32) << 12) | ((c as u32) << 6) | (d as u32);

        result.push(((triple >> 16) & 0xFF) as u8);
        if chunk[2] != b'=' {
            result.push(((triple >> 8) & 0xFF) as u8);
        }
        if chunk[3] != b'=' {
            result.push((triple & 0xFF) as u8);
        }
    }

    Some(result)
}

#[cfg(test)]
mod tests;
