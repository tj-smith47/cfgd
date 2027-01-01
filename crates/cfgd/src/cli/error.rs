//! CLI-boundary structured-error carrier.
//!
//! `render_cli_error` in `main.rs` is the sole error sink: it renders exactly
//! one human `✗` line in human mode and exactly one structured payload under
//! `-o json|yaml|...`. CLI handlers attach a [`CliErrorMeta`] to the error they
//! return so that sink can reproduce the rich structured shape (`error_kind`,
//! `name`, `extras`) that used to be emitted at each call site — without the
//! call site emitting anything itself.

use cfgd_core::output::HintCommands;

/// Structured metadata attached to a CLI error so the central renderer
/// (`render_cli_error` in `main.rs`) can emit exactly one consistent payload
/// under `-o json|yaml|...` and exactly one human `✗` line — never both,
/// never neither.
///
/// `hints` are remediation lines rendered in human mode only (matching the `.hint(...)` calls the
/// old call sites attached to their error `Doc`); they never appear in the structured payload.
/// Every one of them follows a refusal, so [`render_cli_error`] renders them unconditionally:
/// `usageHints` decides tutorials; the way out of a command that declined to run always renders. A
/// hint whose payload is a colon-introduced command carries it as [`HintCommands::commands`],
/// outside the sentence, and renders as the same `$` block every other surface's hints do.
#[derive(Debug, Clone)]
pub struct CliErrorMeta {
    pub error_kind: String,
    pub name: String,
    pub message: String,
    pub extras: serde_json::Value,
    pub hints: Vec<HintCommands>,
    /// Verbatim, copy-pasteable lines (e.g. a YAML snippet) replayed AFTER the
    /// hints in human mode only. Rendered as a tight code block — no `→` glyph,
    /// no blank lines between rows — so a multi-line remediation snippet stays
    /// readable and pasteable. Empty for the common case.
    pub code_block: Vec<String>,
}

impl std::fmt::Display for CliErrorMeta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliErrorMeta {}

/// A command that already reported its outcome and only needs the process to
/// end with `code`: its rows and its payload are out, so [`crate::cli::finish_run`]
/// renders nothing for it and exits with the code. A verb returns it, and does
/// not end the process itself, so every exit passes the recording of the run's
/// held migration answer first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReportedExit(pub i32);

impl std::fmt::Display for ReportedExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the command reported its outcome and exits with code {}",
            self.0
        )
    }
}

impl std::error::Error for ReportedExit {}

/// The `Err` a command returns once it has reported a failed outcome itself.
pub fn reported_exit(code: impl Into<i32>) -> anyhow::Error {
    ReportedExit(code.into()).into()
}

fn meta(
    name: impl Into<String>,
    error_kind: impl Into<String>,
    message: impl Into<String>,
    extras: serde_json::Value,
    hints: Vec<HintCommands>,
) -> CliErrorMeta {
    meta_full(name, error_kind, message, extras, hints, Vec::new())
}

fn meta_full(
    name: impl Into<String>,
    error_kind: impl Into<String>,
    message: impl Into<String>,
    extras: serde_json::Value,
    hints: Vec<HintCommands>,
    code_block: Vec<String>,
) -> CliErrorMeta {
    CliErrorMeta {
        error_kind: error_kind.into(),
        name: name.into(),
        message: message.into(),
        extras,
        hints,
        code_block,
    }
}

/// Build a CLI error with NO underlying typed error (the carrier IS the root).
/// Use where the old site returned a fresh `anyhow::bail!`/`anyhow!(...)` string
/// (exit code resolves to the generic Error code, same as before).
pub fn cli_error(
    name: impl Into<String>,
    error_kind: impl Into<String>,
    message: impl Into<String>,
    extras: serde_json::Value,
) -> anyhow::Error {
    anyhow::Error::new(meta(name, error_kind, message, extras, Vec::new()))
}

/// A value handed to a flag or argument that the command refuses, typed
/// `invalid_argument` with the flag as its subject and the value it was given,
/// so a script reads which input to change without parsing the sentence.
pub fn invalid_argument(flag: &str, value: &str, message: impl Into<String>) -> anyhow::Error {
    cli_error(
        flag,
        "invalid_argument",
        message,
        serde_json::json!({ "flag": flag, "value": value }),
    )
}

/// [`invalid_argument`] for a flag whose accepted values are a closed list,
/// carried as `valid` so a script offers the choices the sentence names.
pub fn invalid_argument_among<S: AsRef<str>>(
    flag: &str,
    value: &str,
    valid: &[S],
    message: impl Into<String>,
) -> anyhow::Error {
    let valid: Vec<&str> = valid.iter().map(AsRef::as_ref).collect();
    cli_error(
        flag,
        "invalid_argument",
        message,
        serde_json::json!({ "flag": flag, "value": value, "valid": valid }),
    )
}

/// Like [`cli_error`] but also carries human-mode remediation `hints` (the old
/// site attached them via `Doc::hint(...)`).
pub fn cli_error_with_hints(
    name: impl Into<String>,
    error_kind: impl Into<String>,
    message: impl Into<String>,
    extras: serde_json::Value,
    hints: Vec<HintCommands>,
) -> anyhow::Error {
    anyhow::Error::new(meta(name, error_kind, message, extras, hints))
}

/// The refusal of a request to the cluster: `what` opens the sentence, the API
/// server's own message ends it, and `-o json` carries that message as `reason`.
/// `kube::Error` prints an API refusal with its debug form behind it.
pub(in crate::cli) fn cluster_error(
    name: impl Into<String>,
    error_kind: impl Into<String>,
    what: &str,
    error: &kube::Error,
    mut extras: serde_json::Value,
) -> anyhow::Error {
    let reason = match error {
        kube::Error::Api(status) if !status.message.is_empty() => {
            cfgd_core::output::collapse_to_subject_line(&status.message)
        }
        kube::Error::Api(status) => format!("the API server answered HTTP {}", status.code),
        other => cfgd_core::output::collapse_to_subject_line(other),
    };
    let message = format!("{what}: {reason}");
    // section-write-ok: an error payload; no config document is written
    extras["reason"] = reason.into();
    cli_error(name, error_kind, message, extras)
}

/// A question `--yes` answers, reached in a run with nobody to ask: `what`
/// opens the sentence and `verb` completes the hint.
pub(in crate::cli) fn needs_confirmation(name: &str, what: &str, verb: &str) -> anyhow::Error {
    confirmation_refusal(name, what, verb, serde_json::Map::new())
}

fn confirmation_refusal(
    name: &str,
    what: &str,
    verb: &str,
    mut extras: serde_json::Map<String, serde_json::Value>,
) -> anyhow::Error {
    let hint = format!("pass --yes (or set CFGD_YES=1) to {verb} without a prompt");
    extras.insert("hint".to_string(), hint.clone().into());
    cli_error_with_hints(
        name,
        "confirmation_required",
        format!("{what} needs confirmation, and this session cannot prompt"),
        serde_json::Value::Object(extras),
        vec![hint.into()],
    )
}

/// Fail with [`needs_confirmation`] up front when a verb that writes before it
/// asks has nobody to ask, so the refused run can be repeated with `--yes`.
pub(in crate::cli) fn refuse_unattended_apply(
    printer: &cfgd_core::output::Printer,
    yes: bool,
) -> anyhow::Result<()> {
    if yes || printer.can_prompt() {
        return Ok(());
    }
    Err(needs_confirmation("apply", "The apply", "apply"))
}

/// Fail up front when a command is about to ask for values and has nobody to
/// ask. `what` names what is missing, `arguments` the arguments that supply it,
/// spelled the way the command's `--help` prints them.
pub(in crate::cli) fn refuse_unattended_value(
    printer: &cfgd_core::output::Printer,
    name: &str,
    what: &str,
    arguments: &str,
) -> anyhow::Result<()> {
    if printer.can_prompt() {
        return Ok(());
    }
    let hint = format!("pass {arguments}");
    Err(cli_error_with_hints(
        name,
        "missing_argument",
        format!("{what} was not given, and this session cannot prompt"),
        serde_json::json!({ "hint": hint }),
        vec![hint.into()],
    ))
}

/// [`refuse_unattended_value`] for a value picked from a list: the refusal names
/// what is `offered`, which the reader would have seen in the question.
pub(in crate::cli) fn refuse_unattended_choice(
    printer: &cfgd_core::output::Printer,
    name: &str,
    what: &str,
    argument: &str,
    offered: &[String],
) -> anyhow::Result<()> {
    if printer.can_prompt() {
        return Ok(());
    }
    let hint = format!("pass {argument}");
    Err(cli_error_with_hints(
        name,
        "missing_argument",
        format!(
            "{what} was not given, and this session cannot prompt; choose from: {}",
            offered.join(", ")
        ),
        serde_json::json!({ "hint": hint, "available": offered }),
        vec![hint.into()],
    ))
}

/// Ask whether to open `path` in the editor again after an edit left it
/// invalid. Nobody to ask is an error: the file stays as the editor saved it.
pub(in crate::cli) fn reopen_or_refuse(
    printer: &cfgd_core::output::Printer,
    name: &str,
    path: &std::path::Path,
) -> anyhow::Result<bool> {
    match printer.prompt_confirm("Re-open in editor to fix?") {
        Err(_) if !printer.can_prompt() => Err(cli_error(
            name,
            "edit_failed",
            format!(
                "{} was saved with errors, and this session cannot prompt to re-open it",
                cfgd_core::PathDisplayExt::posix(&path)
            ),
            serde_json::json!({ "path": cfgd_core::to_posix_string(path) }),
        )),
        answer => Ok(answer?),
    }
}

/// Ask `question`, and fail with [`needs_confirmation`] when there is nobody to
/// ask. A person's answer comes back as given.
pub(in crate::cli) fn confirm_or_refuse(
    printer: &cfgd_core::output::Printer,
    question: &str,
    name: &str,
    what: &str,
    verb: &str,
) -> anyhow::Result<bool> {
    confirm_or_refuse_with(printer, question, name, what, verb, serde_json::Map::new())
}

/// [`confirm_or_refuse`] whose refusal carries `extras` in its JSON fields.
pub(in crate::cli) fn confirm_or_refuse_with(
    printer: &cfgd_core::output::Printer,
    question: &str,
    name: &str,
    what: &str,
    verb: &str,
    extras: serde_json::Map<String, serde_json::Value>,
) -> anyhow::Result<bool> {
    match printer.prompt_confirm(question) {
        Err(_) if !printer.can_prompt() => Err(confirmation_refusal(name, what, verb, extras)),
        answer => Ok(answer?),
    }
}

/// Attach structured metadata ON TOP of an existing error via `.context(...)`,
/// preserving the underlying error in the chain so `main.rs`'s exit-code
/// downcast to `CfgdError` still resolves (e.g. parse failures → exit 4).
pub fn cli_error_ctx(
    source: anyhow::Error,
    name: impl Into<String>,
    error_kind: impl Into<String>,
    message: impl Into<String>,
    extras: serde_json::Value,
) -> anyhow::Error {
    source.context(meta(name, error_kind, message, extras, Vec::new()))
}

/// The error an apply ended on after it had taken its backups. The payload keeps
/// the shape a plain propagated error renders and adds `backups`, one entry per
/// unit as a successful apply reports them; a run that took none adds nothing.
pub fn apply_failed(
    error: cfgd_core::errors::CfgdError,
    specs: &[cfgd_core::config::BackupSpec],
    reports: &[cfgd_core::backup::BackupRunReport],
) -> anyhow::Error {
    if reports.is_empty() {
        return error.into();
    }
    let kind = error.kind();
    let message = cfgd_core::output::collapse_to_subject_line(&error);
    let extras = serde_json::json!({
        "message": message,
        "backups": super::output_types::BackupRunOutput::from_reports(specs, reports),
    });
    cli_error_ctx(error.into(), "", kind, message, extras)
}

/// Like [`cli_error_ctx`] but also carries human-mode remediation `hints`.
pub fn cli_error_ctx_with_hints(
    source: anyhow::Error,
    name: impl Into<String>,
    error_kind: impl Into<String>,
    message: impl Into<String>,
    extras: serde_json::Value,
    hints: Vec<HintCommands>,
) -> anyhow::Error {
    source.context(meta(name, error_kind, message, extras, hints))
}

/// Like [`cli_error_ctx_with_hints`] but also carries a tight `code_block` of
/// verbatim lines (e.g. a YAML snippet) replayed after the hints in human mode.
/// The block renders without per-line glyphs or inter-row blanks so it stays
/// copy-pasteable; the typed `source` error is preserved for exit-code downcast.
pub fn cli_error_ctx_with_hints_and_block(
    source: anyhow::Error,
    name: impl Into<String>,
    error_kind: impl Into<String>,
    message: impl Into<String>,
    extras: serde_json::Value,
    hints: Vec<HintCommands>,
    code_block: Vec<String>,
) -> anyhow::Error {
    source.context(meta_full(
        name, error_kind, message, extras, hints, code_block,
    ))
}

/// Emit the idempotent no-op success Doc for a `--ignore-not-found` removal of a
/// resource that does not exist. The caller has already established that the
/// named resource is absent AND the flag is set; this renders one success line
/// and the command exits 0.
///
/// Output shape is identical across every destructive verb — only `kind`
/// (`"module"` / `"registry"` / `"source"` / `"profile"`) and `name` differ:
/// - Human: `✓ {kind} '{name}' not found; nothing to remove (--ignore-not-found)`
/// - Structured: `{"name": ..., "kind": ..., "removed": false, "reason": "not_found"}`
pub fn emit_not_found_ignored(
    printer: &cfgd_core::output::Printer,
    kind: &str,
    name: &str,
) -> anyhow::Result<()> {
    use cfgd_core::output::{Doc, Role};
    printer.emit(
        Doc::new()
            .status(
                Role::Ok,
                format!("{kind} '{name}' not found; nothing to remove (--ignore-not-found)"),
            )
            .with_data(serde_json::json!({
                "name": name,
                "kind": kind,
                "removed": false,
                "reason": "not_found",
            })),
    );
    Ok(())
}

/// Map an [`anyhow::Error`] to an exit code by downcasting through the `CfgdError`
/// boundary. The downcast walks the whole error chain, so a `CfgdError` buried
/// under a [`CliErrorMeta`] context layer (attached by [`cli_error_ctx`]) still
/// resolves — that is how the typed exit code survives the metadata wrap. Returns
/// [`cfgd_core::exit::ExitCode::Error`] for errors that did not originate in cfgd's
/// typed domain (e.g. a bare `anyhow::anyhow!(...)` at a CLI callsite).
pub fn exit_code_for_anyhow(err: &anyhow::Error) -> cfgd_core::exit::ExitCode {
    err.downcast_ref::<cfgd_core::errors::CfgdError>()
        .map(cfgd_core::exit::exit_code_for_error)
        .unwrap_or(cfgd_core::exit::ExitCode::Error)
}

/// The SOLE CLI error sink. Renders exactly one failure representation and returns
/// the exit code. CLI handlers never emit their own error output — they return an
/// error (optionally carrying [`CliErrorMeta`] for a rich structured payload), and
/// this function renders it once: in human mode exactly one `✗` line (plus any
/// hints), in structured mode (`-o json|yaml|...`) exactly one payload, ALWAYS —
/// never silent, even for a plain `?`-propagated error (a fallback payload is
/// synthesized). Shared by the normal CLI dispatch (`main.rs`) and the kubectl
/// plugin entry (`plugin::plugin_main`) so there is one sink, not two.
pub fn render_cli_error(
    printer: &cfgd_core::output::Printer,
    err: &anyhow::Error,
) -> cfgd_core::exit::ExitCode {
    let doc = match err.downcast_ref::<CliErrorMeta>() {
        Some(m) => {
            // The handler attached a structured payload; reproduce its exact shape.
            // `with_data` (inside error_doc) replaces Doc-derived JSON in structured
            // mode, so the hints below render in human mode only — never in the payload.
            let mut extras = m.extras.clone();
            cfgd_core::strip_json_urls(&mut extras);
            let mut doc = cfgd_core::output::error_doc(
                &cfgd_core::display_url_value(&m.name),
                &m.error_kind,
                cfgd_core::output::collapse_to_subject_line(&m.message),
                extras,
            );
            for hint in &m.hints {
                // A hint on a refusal IS its remediation, so `usageHints` does
                // not decide it: a reader who turned tutorials off still has to
                // be told the way out of a command that declined to run.
                doc = doc.hint(hint.clone().ungated());
            }
            // The code block renders after the hints in human mode as a tight,
            // copy-pasteable snippet. `with_data` keeps it out of the structured
            // payload, same as the hints above.
            if !m.code_block.is_empty() {
                doc = doc.code_block(m.code_block.clone());
            }
            doc
        }
        None => {
            // A plain `?`-propagated error with no attached meta. Synthesize a payload
            // so structured consumers are never left silent on failure. `downcast_ref`
            // walks the same causal chain `exit_code_for_anyhow` already does, so a
            // typed CfgdError anywhere in the chain (the common case — most `?`-only
            // sites propagate one) names its own domain instead of the tautological
            // literal "error"; a genuinely opaque `anyhow!(...)` with no CfgdError in
            // its chain falls back to "internal".
            let message = cfgd_core::output::collapse_to_subject_line(err);
            let kind = err
                .downcast_ref::<cfgd_core::errors::CfgdError>()
                .map(cfgd_core::errors::CfgdError::kind)
                .unwrap_or("internal");
            cfgd_core::output::error_doc(
                "",
                kind,
                message.clone(),
                serde_json::json!({ "message": message }),
            )
        }
    };
    printer.emit(doc);
    let code = exit_code_for_anyhow(err);
    // The hint goes to the same stream (stderr) as the error above.
    // A refusal for an unset home names the variable to set; a new config would
    // meet the same refusal.
    if code == cfgd_core::exit::ExitCode::NoConfig && !super::run_context::is_unresolved_home(err) {
        printer.hint(HintCommands::unconditional(
            "Run `cfgd init` to create a config, or pass --config <path>",
        ));
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_error_round_trips_meta_via_downcast() {
        let err = cli_error(
            "mymod",
            "already_exists",
            "Module 'mymod' already exists",
            serde_json::json!({ "path": "/tmp/mymod" }),
        );
        let meta = err
            .downcast_ref::<CliErrorMeta>()
            .expect("CliErrorMeta resolves from the carrier");
        assert_eq!(meta.error_kind, "already_exists");
        assert_eq!(meta.name, "mymod");
        assert_eq!(meta.message, "Module 'mymod' already exists");
        assert_eq!(meta.extras, serde_json::json!({ "path": "/tmp/mymod" }));
        assert!(
            meta.hints.is_empty(),
            "no-hint constructor leaves hints empty"
        );
    }

    #[test]
    fn cli_error_with_hints_round_trips_hints_via_downcast() {
        let err = cli_error_with_hints(
            "nope",
            "not_found",
            "Module 'nope' not found",
            serde_json::json!({ "available": ["a", "b"] }),
            vec!["Available modules: a, b".into()],
        );
        let meta = err
            .downcast_ref::<CliErrorMeta>()
            .expect("CliErrorMeta resolves from the carrier");
        assert_eq!(meta.error_kind, "not_found");
        assert_eq!(
            meta.hints,
            vec![cfgd_core::output::HintCommands::from(
                "Available modules: a, b"
            )]
        );
    }

    #[test]
    fn cli_error_ctx_preserves_both_meta_and_underlying_cfgd_error() {
        // The exit-code-survival guarantee: wrapping a typed CfgdError with
        // CliErrorMeta must leave BOTH downcastable, because main.rs derives
        // the human/structured payload from CliErrorMeta but the exit code
        // from the inner CfgdError (here ConfigInvalid = 4).
        let inner = cfgd_core::errors::CfgdError::Config(cfgd_core::errors::ConfigError::Invalid {
            message: "bad config".to_string(),
        });
        let expected_code = cfgd_core::exit::exit_code_for_error(&inner);
        let err = cli_error_ctx(
            inner.into(),
            "myconfig",
            "parse_failed",
            "config parse failed",
            serde_json::json!({ "path": "/tmp/cfgd.yaml" }),
        );

        let meta = err
            .downcast_ref::<CliErrorMeta>()
            .expect("CliErrorMeta resolves from the context layer");
        assert_eq!(meta.error_kind, "parse_failed");
        assert_eq!(meta.name, "myconfig");

        let cfgd_err = err
            .downcast_ref::<cfgd_core::errors::CfgdError>()
            .expect("inner CfgdError still resolves through the chain");
        assert_eq!(
            cfgd_core::exit::exit_code_for_error(cfgd_err),
            expected_code,
            "exit code must survive the context wrap"
        );
        assert_eq!(expected_code, cfgd_core::exit::ExitCode::ConfigInvalid);
    }

    #[test]
    fn render_cli_error_hints_cfgd_init_on_missing_config() {
        // A NoConfig failure must point the user at `cfgd init`, not just print "not found".
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let err: anyhow::Error =
            cfgd_core::errors::CfgdError::Config(cfgd_core::errors::ConfigError::NotFound {
                path: "/home/u/.config/cfgd/cfgd.yaml".into(),
            })
            .into();
        let code = render_cli_error(&printer, &err);
        printer.flush();
        assert_eq!(code, cfgd_core::exit::ExitCode::NoConfig);
        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            out.contains("cfgd init"),
            "expected remediation naming `cfgd init`, got: {out:?}"
        );
    }

    /// Every remediation a refusal carries survives `usageHints: false`: the
    /// two shapes are the attached `CliErrorMeta::hints` and the `cfgd init`
    /// line `render_cli_error` adds for a `NoConfig` exit.
    #[test]
    fn a_refusals_remediation_renders_with_usage_hints_off() {
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let printer = printer.with_hints_enabled(false);
        let err = cli_error_with_hints(
            "acme",
            "not_found",
            "source not found: acme",
            serde_json::json!({}),
            vec![HintCommands::from("Add it with `cfgd source add`")],
        );
        render_cli_error(&printer, &err);
        let err: anyhow::Error =
            cfgd_core::errors::CfgdError::Config(cfgd_core::errors::ConfigError::NotFound {
                path: "/home/u/.config/cfgd/cfgd.yaml".into(),
            })
            .into();
        render_cli_error(&printer, &err);
        printer.flush();
        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            out.contains("cfgd source add"),
            "an attached remediation must survive hints-off, got: {out:?}"
        );
        assert!(
            out.contains("cfgd init"),
            "the NoConfig remediation must survive hints-off, got: {out:?}"
        );
    }

    #[test]
    fn render_cli_error_names_a_real_kind_for_a_bare_propagated_cfgd_error() {
        // A plain `?`-propagated CfgdError (no CliErrorMeta attached, the
        // common case for most call sites) must report its own domain, not
        // the tautological literal "error" the untyped fallback used to emit.
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json);
        let err: anyhow::Error =
            cfgd_core::errors::CfgdError::Source(cfgd_core::errors::SourceError::NotFound {
                name: "acme".into(),
            })
            .into();
        render_cli_error(&printer, &err);
        printer.flush();
        let raw = cfgd_core::test_helpers::captured_text(&buf);
        let json: serde_json::Value = serde_json::from_str(&raw).expect("json payload must parse");
        assert_eq!(
            json["error"], "source",
            "kind must name the CfgdError variant"
        );
        assert!(
            json.get("name").is_none(),
            "an unnamed failure must omit the name field entirely: {json:?}"
        );
    }

    #[test]
    fn render_cli_error_falls_back_to_internal_for_a_genuinely_opaque_error() {
        // No CfgdError anywhere in the chain — the one case with no real
        // domain to report.
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json);
        let err = anyhow::anyhow!("a raw opaque failure with no typed source");
        render_cli_error(&printer, &err);
        printer.flush();
        let raw = cfgd_core::test_helpers::captured_text(&buf);
        let json: serde_json::Value = serde_json::from_str(&raw).expect("json payload must parse");
        assert_eq!(json["error"], "internal");
        assert!(json.get("name").is_none());
    }

    #[test]
    fn render_cli_error_keeps_the_name_when_a_handler_supplied_one() {
        // A handler-supplied name (via CliErrorMeta) is real data, not the
        // absence this fix targets, and must still round-trip.
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json);
        let err = cli_error(
            "mymod",
            "already_exists",
            "Module 'mymod' already exists",
            serde_json::json!({}),
        );
        render_cli_error(&printer, &err);
        printer.flush();
        let raw = cfgd_core::test_helpers::captured_text(&buf);
        let json: serde_json::Value = serde_json::from_str(&raw).expect("json payload must parse");
        assert_eq!(json["error"], "already_exists");
        assert_eq!(json["name"], "mymod");
    }

    #[test]
    fn exit_code_for_anyhow_falls_back_to_error_for_opaque_anyhow_errors() {
        // anyhow::anyhow! produces an error that doesn't downcast to
        // CfgdError; the helper must return ExitCode::Error.
        let err = anyhow::anyhow!("an opaque CLI-boundary error");
        let code = exit_code_for_anyhow(&err);
        assert_eq!(code, cfgd_core::exit::ExitCode::Error);
    }

    #[test]
    fn exit_code_for_anyhow_propagates_cfgd_error_exit_code_through_downcast() {
        // Errors that downcast to CfgdError should be routed through
        // exit_code_for_error so the typed-domain semantics are preserved.
        let cfgd_err =
            cfgd_core::errors::CfgdError::Config(cfgd_core::errors::ConfigError::Invalid {
                message: "invalid config".to_string(),
            });
        let expected = cfgd_core::exit::exit_code_for_error(&cfgd_err);
        let anyhow_err: anyhow::Error = cfgd_err.into();
        let actual = exit_code_for_anyhow(&anyhow_err);
        assert_eq!(actual, expected);
    }

    #[test]
    fn render_cli_error_human_emits_exactly_one_fail_line() {
        // The double-print bug: a handler that emitted its own ✗ AND the central
        // sink rendering a second one. The sink is now the SOLE emitter — exactly
        // one ✗ line, never two.
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let err = cli_error(
            "mymod",
            "already_exists",
            "Module 'mymod' already exists",
            serde_json::json!({ "path": "/tmp/mymod" }),
        );
        render_cli_error(&printer, &err);
        printer.flush();
        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert_eq!(
            out.matches('✗').count(),
            1,
            "expected exactly one ✗ line, got: {out:?}"
        );
        assert!(
            out.contains("already exists"),
            "fail line text, got: {out:?}"
        );
    }

    #[test]
    fn render_cli_error_human_renders_attached_hints() {
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_at(cfgd_core::output::Verbosity::Normal);
        let err = cli_error_with_hints(
            "nope",
            "not_found",
            "Module 'nope' not found",
            serde_json::json!({ "available": ["a", "b"] }),
            vec!["Available modules: a, b".into()],
        );
        render_cli_error(&printer, &err);
        printer.flush();
        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert_eq!(out.matches('✗').count(), 1, "one ✗ line, got: {out:?}");
        assert!(
            out.contains("Available modules: a, b"),
            "hint must render in human mode, got: {out:?}"
        );
    }

    #[test]
    fn render_cli_error_structured_emits_one_payload_no_human_line() {
        // Structured mode: exactly one JSON object, the rich payload, and NO stray
        // human ✗ line beside it. Parsing the whole buffer as a single JSON value
        // fails if a second object was concatenated — that is the "exactly one" check.
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json);
        let err = cli_error_with_hints(
            "mymod",
            "already_exists",
            "Module 'mymod' already exists",
            serde_json::json!({ "path": "/tmp/mymod" }),
            vec!["a hint".into()],
        );
        render_cli_error(&printer, &err);
        printer.flush();
        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            !out.contains('✗'),
            "no human ✗ line in structured mode: {out:?}"
        );
        let v: serde_json::Value =
            serde_json::from_str(out.trim()).expect("buffer is exactly one JSON value");
        assert_eq!(v["error"], "already_exists");
        assert_eq!(v["name"], "mymod");
        assert_eq!(v["path"], "/tmp/mymod");
        assert!(v.get("hint").is_none(), "hints stay human-only: {v}");
        assert!(v.get("a hint").is_none(), "hints not in payload: {v}");
    }

    #[test]
    fn render_cli_error_drops_the_credentials_of_every_url_in_the_payload() {
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json);
        let err = cli_error(
            "https://u:s3cr3t@a.test/x.git",
            "load_failed",
            "cannot fetch https://u:s3cr3t@a.test/x.git",
            serde_json::json!({ "origins": ["https://u:s3cr3t@b.test"] }),
        );
        render_cli_error(&printer, &err);
        printer.flush();
        let v: serde_json::Value =
            serde_json::from_str(cfgd_core::test_helpers::captured_text(&buf).trim()).unwrap();
        assert_eq!(v["name"], "https://a.test/x.git");
        assert_eq!(v["origins"], serde_json::json!(["https://b.test"]));
    }

    #[test]
    fn render_cli_error_structured_synthesizes_payload_for_propagated_error() {
        // A plain `?`-propagated error with no attached meta must NEVER be silent
        // in structured mode — the sink synthesizes a fallback payload carrying
        // the message.
        let (printer, buf) =
            cfgd_core::output::Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json);
        let err = anyhow::anyhow!("some opaque failure");
        render_cli_error(&printer, &err);
        printer.flush();
        let out = cfgd_core::test_helpers::captured_text(&buf);
        assert!(
            !out.trim().is_empty(),
            "structured failure must not be silent"
        );
        let v: serde_json::Value =
            serde_json::from_str(out.trim()).expect("buffer is exactly one JSON value");
        assert_eq!(v["error"], "internal");
        assert_eq!(v["message"], "some opaque failure");
    }

    #[test]
    fn render_cli_error_preserves_exit_code_through_cli_error_ctx() {
        // cli_error_ctx wraps a typed CfgdError; the human/structured payload comes
        // from the CliErrorMeta but the exit code must still resolve from the inner
        // CfgdError walked out of the chain.
        let (printer, _buf) =
            cfgd_core::output::Printer::for_test_with_format(cfgd_core::output::OutputFormat::Json);
        let inner = cfgd_core::errors::CfgdError::Config(cfgd_core::errors::ConfigError::Invalid {
            message: "bad config".to_string(),
        });
        let expected = cfgd_core::exit::exit_code_for_error(&inner);
        let err = cli_error_ctx(
            inner.into(),
            "myconfig",
            "parse_failed",
            "config parse failed",
            serde_json::json!({}),
        );
        let code = render_cli_error(&printer, &err);
        assert_eq!(code, expected);
        assert_eq!(code, cfgd_core::exit::ExitCode::ConfigInvalid);
    }
}
