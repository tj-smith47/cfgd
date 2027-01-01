use super::*;
use cfgd_core::output::{Doc, OwnerLabel, Role};

pub fn cmd_source_override(
    run: &RunContext<'_>,
    source_name: &str,
    action: SourceOverrideAction,
    path: &str,
    value: Option<&str>,
) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    let config_path = cli.config.clone();
    let cfg = run.config()?;

    // Verify source exists in config
    if !cfg.spec.sources.iter().any(|s| s.name == source_name) {
        // Carry the typed SourceError::NotFound so the exit-code downcast resolves
        // to ExitCode::NotFound (6), uniform with every other named-resource miss.
        return Err(crate::cli::cli_error_ctx(
            cfgd_core::errors::CfgdError::Source(cfgd_core::errors::SourceError::NotFound {
                name: source_name.to_string(),
            })
            .into(),
            source_name,
            "not_found",
            format!("Source '{}' not found", source_name),
            serde_json::json!({}),
        ));
    }

    let shown_path = cfgd_core::display_url_value(path);
    match action {
        SourceOverrideAction::Reject => {
            update_source_rejection(&config_path, source_name, path)?;
            printer.emit(
                Doc::new()
                    .status(
                        Role::Ok,
                        format!(
                            "Rejected '{}' from {}",
                            shown_path,
                            OwnerLabel::new("source", source_name).plain()
                        ),
                    )
                    .hint(super::success_next_step(super::Mutation::SourceOverridden))
                    .with_data(serde_json::json!({
                        "sourceName": source_name,
                        "path": shown_path,
                        "action": "reject",
                    })),
            );
        }
        SourceOverrideAction::Set => {
            let val = match value {
                Some(v) => v,
                None => {
                    return Err(crate::cli::cli_error(
                        source_name,
                        "missing_value",
                        "'set' action requires a value",
                        serde_json::json!({ "path": shown_path }),
                    ));
                }
            };
            update_source_override(&config_path, source_name, path, val)?;
            let shown_value = cfgd_core::display_url_value(val);
            printer.emit(
                Doc::new()
                    .status(
                        Role::Ok,
                        format!(
                            "Set override: {} = {} for {}",
                            shown_path,
                            shown_value,
                            OwnerLabel::new("source", source_name).plain()
                        ),
                    )
                    .hint(super::success_next_step(super::Mutation::SourceOverridden))
                    .with_data(serde_json::json!({
                        "sourceName": source_name,
                        "path": shown_path,
                        "value": shown_value,
                        "action": "set",
                    })),
            );
        }
    }

    Ok(())
}

/// Fold a `snake_case` token to `camelCase`. Used to map an override path's
/// leading ProfileSpec field name onto its serde wire name; a token with no
/// underscores is returned unchanged.
fn snake_to_camel(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut upper_next = false;
    for ch in s.chars() {
        if ch == '_' {
            upper_next = true;
        } else if upper_next {
            out.extend(ch.to_uppercase());
            upper_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

fn update_source_rejection(
    config_path: &Path,
    source_name: &str,
    path: &str,
) -> anyhow::Result<()> {
    with_source_config(config_path, source_name, |source| {
        let subscription = subscription_mapping_mut(source, config_path, source_name)?;
        let reject = subscription
            .entry(serde_yaml::Value::String("reject".into()))
            .or_insert(serde_yaml::Value::Null);

        set_nested_yaml_value(
            reject,
            path,
            &serde_yaml::Value::Null,
            config_path,
            &format!("{}.reject", subscription_path(source_name)),
        )?;
        Ok(())
    })
}

fn update_source_override(
    config_path: &Path,
    source_name: &str,
    path: &str,
    value: &str,
) -> anyhow::Result<()> {
    with_source_config(config_path, source_name, |source| {
        let subscription = subscription_mapping_mut(source, config_path, source_name)?;
        let overrides = subscription
            .entry(serde_yaml::Value::String("overrides".into()))
            .or_insert(serde_yaml::Value::Null);

        // The override map deserializes as a ProfileSpec, whose serde wire names
        // are camelCase (`rename_all = "camelCase"`). The dotted path's FIRST
        // segment is a ProfileSpec field, so a snake_case form must be folded to
        // camelCase (`env_scope` -> `envScope`); stored verbatim it would be
        // rejected cryptically by `deny_unknown_fields` at compose time. Deeper
        // segments are map keys (env var / alias / package names) and stay
        // verbatim — they are user data, not struct fields.
        let mut segments: Vec<String> = path.split('.').map(str::to_string).collect();
        if let Some(first) = segments.first_mut() {
            *first = snake_to_camel(first);
        }
        let normalized_path = segments.join(".");
        let first_segment = segments.first().map(String::as_str).unwrap_or("");

        // env/alias values are ALWAYS strings (ProfileSpec's EnvVar.value /
        // ShellAlias.command are `String`), so a literal like `true` or `8080`
        // must be stored verbatim — YAML-parsing it would yield a bool/number
        // that fails to deserialize at compose time. Every other field
        // (packages/system/modules) is typed, so its value IS parsed as YAML
        // (`[prettier]` → a sequence, not the literal string `"[prettier]"`),
        // falling back to a plain string for a non-YAML token.
        let parsed = if matches!(first_segment, "env" | "aliases") {
            serde_yaml::Value::String(value.to_string())
        } else {
            serde_yaml::from_str(value)
                .unwrap_or_else(|_| serde_yaml::Value::String(value.to_string()))
        };
        set_nested_yaml_value(
            overrides,
            &normalized_path,
            &parsed,
            config_path,
            &format!("{}.overrides", subscription_path(source_name)),
        )?;
        Ok(())
    })
}
