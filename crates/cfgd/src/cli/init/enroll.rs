use std::path::Path;

use cfgd_core::PathDisplayExt;
use cfgd_core::output::{Doc, HintCommands, KvPair, Printer, Role};
use serde::Serialize;

use super::*;

/// Signing-key kind selected during enrollment. Replaces an earlier
/// `match key_type.as_str() { "ssh" | "gpg" | _ => unreachable!() }` so
/// the compiler enforces exhaustive handling.
#[derive(Copy, Clone)]
enum KeyType {
    Ssh,
    Gpg,
}

impl KeyType {
    fn as_str(self) -> &'static str {
        match self {
            KeyType::Ssh => "ssh",
            KeyType::Gpg => "gpg",
        }
    }
}

/// Structured-output payload for `cfgd enroll`. Drives `-o json|yaml|jsonpath|template`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnrollOutput {
    pub server_url: String,
    pub device_id: String,
    pub username: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
}

/// Remediation hint for an enrollment error `kind`, rendered in human mode.
/// Shared by [`build_enroll_error`] and the `signing_failed` ctx carrier so the
/// hint text stays in one place.
///
/// Every wording follows a refusal, so each is unconditional: enrollment
/// declined to run, and `spec.output.usageHints` does not decide whether the
/// reader is told the way out of it.
pub(in crate::cli) fn enroll_error_hint(kind: &str) -> Option<HintCommands> {
    match kind {
        // The failure itself is the message's to state; a hint says only what
        // the reader does about it, so neither one restates the other.
        "method_mismatch" => Some(
            HintCommands::new(
                "Re-run with a bootstrap token:",
                ["cfgd enroll --server-url <url> --token <token>"],
            )
            .ungated(),
        ),
        // Two flags, one re-run: the reader picks a key kind, not a command,
        // so the alternatives collapse into the one line they differ inside.
        "no_key" => Some(
            HintCommands::new(
                "Re-run naming a key:",
                ["cfgd enroll [--ssh-key <path> | --gpg-key <id>]"],
            )
            .ungated(),
        ),
        "signing_failed" => Some(HintCommands::unconditional(
            "Verify the signing key is accessible and the signing tool is installed.",
        )),
        _ => None,
    }
}

/// Hints for an enrollment error `kind` as a `Vec`, suitable for the
/// `cli_error*_with_hints` carriers.
pub(in crate::cli) fn enroll_error_hints(kind: &str) -> Vec<HintCommands> {
    enroll_error_hint(kind).into_iter().collect()
}

/// Build an enrollment error carrying the structured payload (`error: <kind>`,
/// `name`, plus `extras` fields) and the kind's remediation hint, routed through
/// the central sink. The single constructor for every `cmd_enroll` failure so the
/// payload shape and the per-kind hint stay in one place.
pub fn build_enroll_error(
    name: &str,
    error_kind: &'static str,
    message: impl Into<String>,
    extras: serde_json::Value,
) -> anyhow::Error {
    crate::cli::cli_error_with_hints(
        name,
        error_kind,
        message,
        extras,
        enroll_error_hints(error_kind),
    )
}

// ─────────────────────────────────────────────────────
// cfgd enroll — unified enrollment (token + key-based)
// ─────────────────────────────────────────────────────

/// Run the unified enrollment flow. All emits route through `printer`,
/// including the internal `ServerClient::enroll` / `request_challenge` /
/// `submit_verification` calls.
pub(crate) fn cmd_enroll(
    printer: &Printer,
    server_url: &str,
    token: Option<&str>,
    ssh_key: Option<&str>,
    gpg_key: Option<&str>,
    username: Option<&str>,
) -> anyhow::Result<()> {
    let username = match username {
        Some(u) => u.to_string(),
        None => std::env::var("USER").unwrap_or_else(|_| "unknown".to_string()),
    };
    let device_id = default_device_id();

    printer.kv("Server", cfgd_core::display_url(server_url));
    printer.kv("Device ID", &device_id);

    let client = cfgd_core::server_client::ServerClient::new(server_url, None, &device_id);

    // Token-based enrollment (direct exchange)
    if let Some(token) = token {
        printer.heading("Token Enrollment");
        printer.status_simple(
            Role::Info,
            "Exchanging bootstrap token for device credential",
        );

        let resp = client.enroll(token, printer)?;

        return finish_enrollment(printer, server_url, &device_id, resp);
    }

    // Key-based enrollment (challenge-response)
    printer.heading("Key-Based Enrollment");
    printer.kv("Username", &username);

    // Check server enrollment method
    let info = client.enroll_info()?;

    if info.method == "token" {
        return Err(build_enroll_error(
            server_url,
            "method_mismatch",
            "This server uses bootstrap token enrollment, not key-based enrollment",
            serde_json::json!({
                "serverUrl": cfgd_core::display_url(server_url),
                "serverMethod": info.method,
            }),
        ));
    }

    // Determine signing method
    let (key_type, key_ref) = if let Some(gpg_id) = gpg_key {
        (KeyType::Gpg, gpg_id.to_string())
    } else if let Some(ssh_path) = ssh_key {
        (KeyType::Ssh, ssh_path.to_string())
    } else {
        match detect_ssh_key(printer)? {
            Some(path) => (KeyType::Ssh, path),
            None => {
                return Err(build_enroll_error(
                    &device_id,
                    "no_key",
                    "no signing key found — checked the SSH agent, ~/.ssh/id_ed25519, \
                     ~/.ssh/id_rsa, ~/.ssh/id_ecdsa",
                    serde_json::json!({
                        "checked": [
                            "ssh-agent",
                            "~/.ssh/id_ed25519",
                            "~/.ssh/id_rsa",
                            "~/.ssh/id_ecdsa",
                        ],
                    }),
                ));
            }
        }
    };

    printer.kv_rows([KvPair::annotated(
        "Signing with",
        key_type.as_str().to_uppercase(),
        &key_ref,
    )]);

    // Challenge-response
    let challenge = client.request_challenge(&username, printer)?;

    let signature = match key_type {
        KeyType::Ssh => sign_with_ssh(&challenge.nonce, &key_ref),
        KeyType::Gpg => sign_with_gpg(&challenge.nonce, &key_ref),
    }
    .map_err(|e| {
        let message = e.to_string();
        crate::cli::cli_error_ctx_with_hints(
            e,
            &key_ref,
            "signing_failed",
            cfgd_core::output::collapse_to_subject_line(&message),
            serde_json::json!({
                "keyType": key_type.as_str(),
                "keyRef": key_ref,
                "challengeId": challenge.challenge_id,
                "message": message,
            }),
            enroll_error_hints("signing_failed"),
        )
    })?;

    // The challenge's identity and expiry are what the signing step PRODUCED
    // a signature over, so they ride on its row rather than sitting as kv rows
    // between the challenge request's verdict and this one.
    printer.status(Role::Ok, "Signed challenge").detail(format!(
        "challenge {}, expires {}",
        challenge.challenge_id, challenge.expires_at
    ));

    let resp = client.submit_verification(
        &challenge.challenge_id,
        &signature,
        key_type.as_str(),
        printer,
    )?;

    finish_enrollment(printer, server_url, &device_id, resp)
}

/// Shared enrollment completion: save credential, handle desired config, emit
/// the final buffered Doc carrying the structured payload.
fn finish_enrollment(
    printer: &Printer,
    server_url: &str,
    device_id: &str,
    resp: cfgd_core::server_client::EnrollResponse,
) -> anyhow::Result<()> {
    // The team and device id are what the enrollment PRODUCED, so they are
    // this row's detail; as kv rows they split this verdict from the
    // credential save's.
    let produced = match resp.team {
        Some(ref team) => format!("team {team}, device {}", resp.device_id),
        None => format!("device {}", resp.device_id),
    };
    printer
        .status(Role::Ok, format!("Enrolled as user '{}'", resp.username))
        .detail(produced);

    let credential = build_device_credential(server_url, device_id, &resp);

    match cfgd_core::server_client::save_credential(&credential) {
        Ok(path) => {
            printer.status_simple(
                Role::Ok,
                format!(
                    "Saved credential to {}",
                    cfgd_core::fold_home_in_text(&path.display_posix())
                ),
            );
        }
        Err(e) => {
            printer.status_simple(
                Role::Fail,
                format!(
                    "Failed to save credential: {}",
                    cfgd_core::output::collapse_to_subject_line(&e),
                ),
            );
            printer.status_simple(
                Role::Warn,
                "The issued API key was not kept. Fix the cause above, then run `cfgd enroll` again; \
                 a bootstrap token works once, so ask for a new one",
            );
        }
    }

    if let Some(ref desired) = resp.desired_config {
        match cfgd_core::state::save_pending_server_config(desired) {
            Ok(path) => {
                printer
                    .status(Role::Info, "Server pushed desired config")
                    .detail(format!(
                        "saved to {}",
                        cfgd_core::fold_home_in_text(&path.display_posix())
                    ));
                printer.hint(MSG_RUN_APPLY);
            }
            Err(e) => {
                tracing::warn!(error = %e, "Failed to save pending server config");
            }
        }
    }

    let output = EnrollOutput {
        server_url: cfgd_core::display_url(server_url),
        device_id: device_id.to_string(),
        username: resp.username.clone(),
        team: resp.team.clone(),
    };
    printer.emit(build_enroll_final_doc(&output));

    Ok(())
}

/// Build the final enrollment `Doc` — a "Next Steps" section over the typed
/// `EnrollOutput` payload. Pure builder so snapshot tests can drive it
/// without standing up a mock server.
pub fn build_enroll_final_doc(output: &EnrollOutput) -> Doc {
    Doc::new()
        .section("Next Steps", |s| {
            s.command_list(next_steps_lines().to_vec())
        })
        .with_data(output)
}

/// Construct the persisted `DeviceCredential` from an `EnrollResponse`.
///
/// The credential structure is what cfgd writes to disk via
/// `save_credential` — its fields define the on-disk credential schema. The
/// `enrolled_at` timestamp is filled in here so every credential carries
/// a UTC ISO-8601 issue time the operator can correlate with server logs.
pub(super) fn build_device_credential(
    server_url: &str,
    device_id: &str,
    resp: &cfgd_core::server_client::EnrollResponse,
) -> cfgd_core::server_client::DeviceCredential {
    cfgd_core::server_client::DeviceCredential {
        server_url: server_url.to_string(),
        device_id: device_id.to_string(),
        api_key: resp.api_key.clone(),
        username: resp.username.clone(),
        team: resp.team.clone(),
        enrolled_at: cfgd_core::utc_now_iso8601(),
    }
}

/// The next-steps banner printed after a successful enrollment.
///
/// Pinned as a pure helper so the line set is testable and stable — the
/// CLI's "what do I do next?" affordance must not silently drop or reorder
/// these as the codebase evolves; doing so degrades the first-run UX.
/// `(command, description)` pairs, rendered as a `command_list` — the
/// section's own alignment, not a hand-padded column of trailing spaces
/// baked into the command string.
pub(super) fn next_steps_lines() -> &'static [(&'static str, &'static str)] {
    &[
        ("cfgd checkin --server-url <url>", "report status to server"),
        ("cfgd plan", "preview configuration"),
        ("cfgd apply", "apply configuration"),
        ("cfgd daemon install", "start background sync"),
    ]
}

// ─────────────────────────────────────────────────────
// SSH/GPG signing helpers
// ─────────────────────────────────────────────────────

pub(super) fn detect_ssh_key(printer: &Printer) -> cfgd_core::errors::Result<Option<String>> {
    // home-refusal-ok: `enroll` alone reads it; no apply or plan path reaches it
    let ssh_dir = cfgd_core::expand_tilde(Path::new("~/.ssh"), "SSH key directory")?;

    // Try SSH agent first — when the agent has identities loaded, prefer
    // disk keys (matching agent semantics is impractical without the
    // agent socket, but the disk keys are what `ssh-keygen -Y sign` uses).
    if cfgd_core::command_available("ssh-add")
        && let Ok(output) = cfgd_core::command_output_with_timeout(
            std::process::Command::new("ssh-add").arg("-l"),
            std::time::Duration::from_secs(5),
        )
        && output.status.success()
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        if let Some(line) = stdout.lines().next()
            && !line.contains("no identities")
            && let Some(key) = first_existing_ssh_key(&ssh_dir)
        {
            printer.status_simple(
                Role::Info,
                format!(
                    "Using SSH key from agent: {}",
                    cfgd_core::fold_home_in_text(&key.display_posix())
                ),
            );
            return Ok(Some(key.to_string_lossy().to_string()));
        }
    }

    // Fall back to on-disk keys
    if let Some(key) = first_existing_ssh_key(&ssh_dir) {
        printer
            .status(Role::Info, "Using SSH key")
            .qualifier(cfgd_core::fold_home_in_text(&key.display_posix()));
        return Ok(Some(key.to_string_lossy().to_string()));
    }

    Ok(None)
}

/// Scan `ssh_dir` for the first available key in priority order
/// (`id_ed25519` → `id_rsa` → `id_ecdsa`), preferring `<key>.pub` over the
/// private key in each round. Pure helper — split out so the priority
/// ordering and pub-vs-private fallback are testable against a tempdir.
pub(super) fn first_existing_ssh_key(ssh_dir: &Path) -> Option<std::path::PathBuf> {
    for key_name in &["id_ed25519", "id_rsa", "id_ecdsa"] {
        let pub_path = ssh_dir.join(format!("{key_name}.pub"));
        if pub_path.exists() {
            return Some(pub_path);
        }
        let key_path = ssh_dir.join(key_name);
        if key_path.exists() {
            return Some(key_path);
        }
    }
    None
}

/// A signing tool enrollment needs is not on this machine.
fn signing_tool_missing(tool: &str, message: impl Into<String>) -> anyhow::Error {
    crate::cli::cli_error(tool, "tool_missing", message, serde_json::json!({}))
}

/// The signing tool ran and produced no signature over the challenge.
fn signing_refused(key_ref: &str, message: impl Into<String>) -> anyhow::Error {
    crate::cli::cli_error(key_ref, "signing_failed", message, serde_json::json!({}))
}

/// The signing tool reported success but its signature file cannot be read.
fn signature_unreadable(sig_path: &Path, message: String) -> anyhow::Error {
    crate::cli::cli_error(
        cfgd_core::to_posix_string(sig_path),
        "read_failed",
        message,
        serde_json::json!({}),
    )
}

pub(super) fn sign_with_ssh(nonce: &str, key_path: &str) -> anyhow::Result<String> {
    if !cfgd_core::command_available_with_seam(cfgd_core::CFGD_SSH_KEYGEN_BIN_ENV, "ssh-keygen") {
        return Err(signing_tool_missing(
            "ssh-keygen",
            "ssh-keygen not found — is OpenSSH installed?",
        ));
    }

    let tmp_dir = tempfile::tempdir()?;
    let data_path = tmp_dir.path().join("challenge.txt");
    let sig_path = tmp_dir.path().join("challenge.txt.sig");

    // unrecorded-write-ok: a temporary challenge file for ssh-keygen
    std::fs::write(&data_path, nonce)?;

    // `ssh-keygen -Y sign` prompts for the key passphrase when the private key
    // is encrypted or missing, and can block on the agent socket. In a headless
    // enrollment (no tty, or a wedged agent) that prompt never returns, hanging
    // the enroll flow — on Unix ssh-keygen reads the passphrase from stdin, so
    // close it (EOF → non-zero exit); on Windows it reads the console directly,
    // which stdin can't defeat, so the timeout is the real backstop there.
    // `CFGD_SSH_KEYGEN_BIN` is the test seam that routes this at a shim.
    let mut cmd = cfgd_core::tool_cmd(cfgd_core::CFGD_SSH_KEYGEN_BIN_ENV, "ssh-keygen");
    cmd.args([
        "-Y",
        "sign",
        "-f",
        key_path,
        "-n",
        "cfgd-enroll",
        data_path.to_str().unwrap_or("challenge.txt"),
    ])
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null());

    let outcome =
        cfgd_core::command_output_with_timeout_outcome(&mut cmd, cfgd_core::COMMAND_TIMEOUT)
            .map_err(|e| {
                signing_tool_missing(
                    "ssh-keygen",
                    format!("ssh-keygen not found: {e} — is OpenSSH installed?"),
                )
            })?;

    if outcome.timed_out {
        return Err(signing_refused(
            key_path,
            format!(
                "ssh-keygen -Y sign timed out after {}s — the SSH key may be prompting for a passphrase or the agent is unresponsive",
                cfgd_core::COMMAND_TIMEOUT.as_secs()
            ),
        ));
    }

    if !outcome.output.status.success() {
        return Err(signing_refused(
            key_path,
            "ssh-keygen -Y sign failed — check that your SSH key is accessible",
        ));
    }

    let signature = std::fs::read_to_string(&sig_path).map_err(|e| {
        signature_unreadable(&sig_path, format!("failed to read SSH signature: {e}"))
    })?;

    Ok(signature)
}

pub(super) fn sign_with_gpg(nonce: &str, gpg_key_id: &str) -> anyhow::Result<String> {
    if !cfgd_core::command_available_with_seam(crate::system::gpg_keys::GPG_BIN_ENV, "gpg") {
        return Err(signing_tool_missing(
            "gpg",
            "gpg not found — is GnuPG installed?",
        ));
    }

    let tmp_dir = tempfile::tempdir()?;
    let data_path = tmp_dir.path().join("challenge.txt");
    let sig_path = tmp_dir.path().join("challenge.txt.asc");

    // unrecorded-write-ok: a temporary challenge file for gpg
    std::fs::write(&data_path, nonce)?;

    // Sign with the user's own GnuPG keyring (default GNUPGHOME, or ~/.gnupg) — that
    // is where the requested secret key actually lives. --homedir must NOT redirect
    // to a private dir: a fresh homedir holds no secret key, so signing always failed
    // with "no secret key". gpg reuses the user's running gpg-agent for any passphrase
    // pinentry, and that agent is deliberately left running afterward — it belongs to
    // the user's session, not to this process.
    // `--batch` makes gpg fail rather than prompt on its own stdin, but a
    // misconfigured gpg-agent/pinentry can still block. Close stdin and bound
    // the call with a timeout so enrollment can never hang on signing.
    // `CFGD_GPG_BIN` is the test seam that routes this at a shim.
    let mut cmd = cfgd_core::tool_cmd(crate::system::gpg_keys::GPG_BIN_ENV, "gpg");
    cmd.args([
        "--batch",
        "--yes",
        "--detach-sign",
        "--armor",
        "-u",
        gpg_key_id,
        "-o",
        sig_path.to_str().unwrap_or("challenge.txt.asc"),
        data_path.to_str().unwrap_or("challenge.txt"),
    ])
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null());

    let outcome =
        cfgd_core::command_output_with_timeout_outcome(&mut cmd, cfgd_core::COMMAND_TIMEOUT)
            .map_err(|e| {
                signing_tool_missing("gpg", format!("gpg not found: {e} — is GPG installed?"))
            })?;

    if outcome.timed_out {
        return Err(signing_refused(
            gpg_key_id,
            format!(
                "gpg --detach-sign timed out after {}s — the gpg-agent may be unresponsive",
                cfgd_core::COMMAND_TIMEOUT.as_secs()
            ),
        ));
    }

    let sign_output = outcome.output;
    if !sign_output.status.success() {
        // Surface gpg's own stderr — it carries the actionable reason ("No secret key",
        // "no passphrase supplied in batch mode", …) that the user needs.
        return Err(signing_refused(
            gpg_key_id,
            format!(
                "gpg --detach-sign failed for secret key '{}': {}",
                gpg_key_id,
                cfgd_core::stderr_lossy_trimmed(&sign_output)
            ),
        ));
    }

    let signature = std::fs::read_to_string(&sig_path).map_err(|e| {
        signature_unreadable(&sig_path, format!("failed to read GPG signature: {e}"))
    })?;

    Ok(signature)
}
