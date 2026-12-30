use super::*;
use cfgd_core::providers::SystemConfigurator;

#[test]
fn workstation_configurator_names() {
    let cases: &[(&dyn SystemConfigurator, &str)] = &[
        (&ShellConfigurator, "shell"),
        (&MacosDefaultsConfigurator, "macosDefaults"),
        (&SystemdUnitConfigurator::default(), "systemdUnits"),
        (&LaunchAgentConfigurator, "launchAgents"),
        (&EnvironmentConfigurator::default(), "environment"),
        (&WindowsRegistryConfigurator, "windowsRegistry"),
        (&WindowsServiceConfigurator, "windowsServices"),
        (&GsettingsConfigurator, "gsettings"),
        (&KdeConfigConfigurator, "kdeConfig"),
        (&XfconfConfigurator, "xfconf"),
    ];
    for (c, expected) in cases {
        assert_eq!(c.name(), *expected, "wrong name for {expected}");
    }
}

#[test]
fn yaml_value_with_numeric_bools_conversion() {
    assert_eq!(
        yaml_value_with_numeric_bools(&serde_yaml::Value::Bool(true)),
        "1"
    );
    assert_eq!(
        yaml_value_with_numeric_bools(&serde_yaml::Value::Bool(false)),
        "0"
    );
    assert_eq!(
        yaml_value_with_numeric_bools(&serde_yaml::Value::Number(42.into())),
        "42"
    );
    assert_eq!(
        yaml_value_with_numeric_bools(&serde_yaml::Value::String("hello".into())),
        "hello"
    );
}

#[test]
fn diff_returns_empty_for_empty_inputs() {
    let cases: &[(&dyn SystemConfigurator, serde_yaml::Value)] = &[
        (
            &SystemdUnitConfigurator::default(),
            serde_yaml::Value::Sequence(Vec::new()),
        ),
        (
            &LaunchAgentConfigurator,
            serde_yaml::Value::Sequence(Vec::new()),
        ),
        (
            &EnvironmentConfigurator::default(),
            serde_yaml::Value::Mapping(serde_yaml::Mapping::new()),
        ),
        (
            &GsettingsConfigurator,
            serde_yaml::Value::Mapping(serde_yaml::Mapping::new()),
        ),
        (
            &GsettingsConfigurator,
            serde_yaml::Value::String("not a mapping".into()),
        ),
        (
            &KdeConfigConfigurator,
            serde_yaml::Value::Mapping(serde_yaml::Mapping::new()),
        ),
        (
            &KdeConfigConfigurator,
            serde_yaml::Value::String("not a mapping".into()),
        ),
        (
            &XfconfConfigurator,
            serde_yaml::Value::Mapping(serde_yaml::Mapping::new()),
        ),
        (
            &XfconfConfigurator,
            serde_yaml::Value::String("not a mapping".into()),
        ),
    ];
    for (c, input) in cases {
        let drifts = c.diff(input).unwrap();
        assert!(
            drifts.is_empty(),
            "{} should return empty for {:?}",
            c.name(),
            input
        );
    }
}

#[test]
fn diff_yaml_mapping_detects_drift() {
    let mut desired = serde_yaml::Mapping::new();
    desired.insert(
        serde_yaml::Value::String("key1".into()),
        serde_yaml::Value::String("expected".into()),
    );

    let drifts = diff_yaml_mapping(&desired, "", yaml_value_with_numeric_bools, |_| {
        "actual".to_string()
    });
    assert_eq!(drifts.len(), 1);
    assert_eq!(drifts[0].key, "key1");
    assert_eq!(drifts[0].expected, "expected");
    assert_eq!(drifts[0].actual, "actual");
}

#[test]
fn diff_yaml_mapping_no_drift_when_matching() {
    let mut desired = serde_yaml::Mapping::new();
    desired.insert(
        serde_yaml::Value::String("key1".into()),
        serde_yaml::Value::String("same".into()),
    );

    let drifts = diff_yaml_mapping(&desired, "", yaml_value_with_numeric_bools, |_| {
        "same".to_string()
    });
    assert!(drifts.is_empty());
}

#[test]
fn diff_yaml_mapping_with_prefix() {
    let mut desired = serde_yaml::Mapping::new();
    desired.insert(
        serde_yaml::Value::String("setting".into()),
        serde_yaml::Value::String("val".into()),
    );

    let drifts = diff_yaml_mapping(&desired, "sysctl", yaml_value_with_numeric_bools, |_| {
        "other".to_string()
    });
    assert_eq!(drifts[0].key, "sysctl.setting");
}

#[test]
fn diff_yaml_mapping_multiple_keys() {
    let mut desired = serde_yaml::Mapping::new();
    desired.insert(
        serde_yaml::Value::String("a".into()),
        serde_yaml::Value::String("1".into()),
    );
    desired.insert(
        serde_yaml::Value::String("b".into()),
        serde_yaml::Value::String("2".into()),
    );

    let drifts = diff_yaml_mapping(&desired, "", yaml_value_with_numeric_bools, |k| {
        if k == "a" {
            "1".to_string()
        } else {
            "wrong".to_string()
        }
    });
    // Only "b" should drift
    assert_eq!(drifts.len(), 1);
    assert_eq!(drifts[0].key, "b");
}

#[test]
fn yaml_value_with_numeric_bools_bool_converts_to_01() {
    // macos defaults uses "1"/"0" for bools, not "true"/"false"
    assert_eq!(
        yaml_value_with_numeric_bools(&serde_yaml::Value::Bool(true)),
        "1"
    );
    assert_eq!(
        yaml_value_with_numeric_bools(&serde_yaml::Value::Bool(false)),
        "0"
    );
}

#[test]
fn yaml_value_with_numeric_bools_number_and_string() {
    assert_eq!(
        yaml_value_with_numeric_bools(&serde_yaml::Value::Number(42.into())),
        "42"
    );
    assert_eq!(
        yaml_value_with_numeric_bools(&serde_yaml::Value::String("hello".into())),
        "hello"
    );
}

#[test]
fn node_yaml_value_with_numeric_bools_conversion() {
    // Strings are bare (no quotes — Command bypasses shell)
    assert_eq!(
        yaml_value_to_string(&serde_yaml::Value::String("dark".into())),
        "dark"
    );
    // Bools use true/false (not 0/1 like yaml_value_with_numeric_bools)
    assert_eq!(yaml_value_to_string(&serde_yaml::Value::Bool(true)), "true");
    assert_eq!(
        yaml_value_to_string(&serde_yaml::Value::Bool(false)),
        "false"
    );
    let n = serde_yaml::Value::Number(serde_yaml::Number::from(42));
    assert_eq!(yaml_value_to_string(&n), "42");
    let f = serde_yaml::Value::Number(serde_yaml::Number::from(1.5));
    assert_eq!(yaml_value_to_string(&f), "1.5");
}

#[test]
fn diff_yaml_mapping_empty_desired_produces_no_drifts() {
    let desired = serde_yaml::Mapping::new();
    let drifts = diff_yaml_mapping(&desired, "", yaml_value_to_string, |_| {
        "anything".to_string()
    });
    assert!(drifts.is_empty());
}

#[test]
fn diff_yaml_mapping_key_missing_from_actual() {
    // When get_actual returns "" for a key that desired has a value for,
    // it should be reported as drift.
    let mut desired = serde_yaml::Mapping::new();
    desired.insert(
        serde_yaml::Value::String("new_key".into()),
        serde_yaml::Value::String("desired_value".into()),
    );

    let drifts = diff_yaml_mapping(&desired, "", yaml_value_to_string, |_| String::new());
    assert_eq!(drifts.len(), 1);
    assert_eq!(drifts[0].key, "new_key");
    assert_eq!(drifts[0].expected, "desired_value");
    assert_eq!(drifts[0].actual, "");
}

#[test]
fn diff_yaml_mapping_null_value_in_desired() {
    let mut desired = serde_yaml::Mapping::new();
    desired.insert(
        serde_yaml::Value::String("null_key".into()),
        serde_yaml::Value::Null,
    );

    // yaml_value_to_string formats Null via Debug
    let drifts = diff_yaml_mapping(&desired, "", yaml_value_to_string, |_| String::new());
    assert_eq!(drifts.len(), 1);
    assert_eq!(drifts[0].key, "null_key");
    // The Null value is formatted via the Debug fallback
    assert!(!drifts[0].expected.is_empty());
}

#[test]
fn diff_yaml_mapping_non_string_keys_are_skipped() {
    let mut desired = serde_yaml::Mapping::new();
    // Insert a numeric key — should be skipped
    desired.insert(
        serde_yaml::Value::Number(42.into()),
        serde_yaml::Value::String("value".into()),
    );
    // Insert a valid string key
    desired.insert(
        serde_yaml::Value::String("valid".into()),
        serde_yaml::Value::String("expected".into()),
    );

    let drifts = diff_yaml_mapping(&desired, "", yaml_value_to_string, |_| {
        "different".to_string()
    });
    // Only the string key should produce drift; numeric key is skipped
    assert_eq!(drifts.len(), 1);
    assert_eq!(drifts[0].key, "valid");
}

#[test]
fn diff_yaml_mapping_empty_prefix_no_dot() {
    let mut desired = serde_yaml::Mapping::new();
    desired.insert(
        serde_yaml::Value::String("key".into()),
        serde_yaml::Value::String("a".into()),
    );

    let drifts = diff_yaml_mapping(&desired, "", yaml_value_to_string, |_| "b".to_string());
    assert_eq!(drifts[0].key, "key"); // No leading dot
}

#[test]
fn diff_yaml_mapping_all_values_match() {
    let mut desired = serde_yaml::Mapping::new();
    desired.insert(
        serde_yaml::Value::String("x".into()),
        serde_yaml::Value::String("1".into()),
    );
    desired.insert(
        serde_yaml::Value::String("y".into()),
        serde_yaml::Value::String("2".into()),
    );

    let drifts = diff_yaml_mapping(&desired, "ns", yaml_value_to_string, |k| {
        match k {
            "x" => "1",
            "y" => "2",
            _ => "",
        }
        .to_string()
    });
    assert!(drifts.is_empty());
}

#[test]
fn diff_yaml_mapping_bool_value_via_yaml_value_to_string() {
    let mut desired = serde_yaml::Mapping::new();
    desired.insert(
        serde_yaml::Value::String("flag".into()),
        serde_yaml::Value::Bool(true),
    );

    // yaml_value_to_string converts bools to "true"/"false"
    let drifts = diff_yaml_mapping(&desired, "", yaml_value_to_string, |_| "false".to_string());
    assert_eq!(drifts.len(), 1);
    assert_eq!(drifts[0].expected, "true");
    assert_eq!(drifts[0].actual, "false");
}

#[test]
fn diff_yaml_mapping_bool_value_via_numeric_bools() {
    let mut desired = serde_yaml::Mapping::new();
    desired.insert(
        serde_yaml::Value::String("flag".into()),
        serde_yaml::Value::Bool(true),
    );

    // yaml_value_with_numeric_bools converts true→"1", false→"0"
    let drifts = diff_yaml_mapping(&desired, "", yaml_value_with_numeric_bools, |_| {
        "0".to_string()
    });
    assert_eq!(drifts.len(), 1);
    assert_eq!(drifts[0].expected, "1");
    assert_eq!(drifts[0].actual, "0");
}

#[test]
fn diff_nested_mapping_non_mapping_desired_returns_empty() {
    let desired = serde_yaml::Value::String("not a mapping".into());
    let drifts = diff_nested_mapping(&desired, |_, _| String::new()).unwrap();
    assert!(drifts.is_empty());
}

#[test]
fn diff_nested_mapping_null_desired_returns_empty() {
    let desired = serde_yaml::Value::Null;
    let drifts = diff_nested_mapping(&desired, |_, _| String::new()).unwrap();
    assert!(drifts.is_empty());
}

#[test]
fn diff_nested_mapping_empty_outer_mapping() {
    let desired = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    let drifts = diff_nested_mapping(&desired, |_, _| String::new()).unwrap();
    assert!(drifts.is_empty());
}

#[test]
fn diff_nested_mapping_inner_not_mapping_is_skipped() {
    // Outer key is valid, but inner value is a string instead of a mapping
    let mut outer = serde_yaml::Mapping::new();
    outer.insert(
        serde_yaml::Value::String("schema".into()),
        serde_yaml::Value::String("not a mapping".into()),
    );
    let desired = serde_yaml::Value::Mapping(outer);

    let drifts = diff_nested_mapping(&desired, |_, _| String::new()).unwrap();
    assert!(drifts.is_empty());
}

#[test]
fn diff_nested_mapping_non_string_outer_key_is_skipped() {
    let mut outer = serde_yaml::Mapping::new();
    let mut inner = serde_yaml::Mapping::new();
    inner.insert(
        serde_yaml::Value::String("key".into()),
        serde_yaml::Value::String("val".into()),
    );
    // Numeric outer key — should be skipped
    outer.insert(
        serde_yaml::Value::Number(99.into()),
        serde_yaml::Value::Mapping(inner),
    );
    let desired = serde_yaml::Value::Mapping(outer);

    let drifts = diff_nested_mapping(&desired, |_, _| String::new()).unwrap();
    assert!(drifts.is_empty());
}

#[test]
fn diff_nested_mapping_detects_drift_with_prefix() {
    let mut inner = serde_yaml::Mapping::new();
    inner.insert(
        serde_yaml::Value::String("color-scheme".into()),
        serde_yaml::Value::String("prefer-dark".into()),
    );
    let mut outer = serde_yaml::Mapping::new();
    outer.insert(
        serde_yaml::Value::String("org.gnome.desktop.interface".into()),
        serde_yaml::Value::Mapping(inner),
    );
    let desired = serde_yaml::Value::Mapping(outer);

    let drifts = diff_nested_mapping(&desired, |_schema, _key| "prefer-light".to_string()).unwrap();
    assert_eq!(drifts.len(), 1);
    assert_eq!(drifts[0].key, "org.gnome.desktop.interface.color-scheme");
    assert_eq!(drifts[0].expected, "prefer-dark");
    assert_eq!(drifts[0].actual, "prefer-light");
}

#[test]
fn diff_nested_mapping_no_drift_when_matching() {
    let mut inner = serde_yaml::Mapping::new();
    inner.insert(
        serde_yaml::Value::String("key1".into()),
        serde_yaml::Value::String("val1".into()),
    );
    let mut outer = serde_yaml::Mapping::new();
    outer.insert(
        serde_yaml::Value::String("prefix".into()),
        serde_yaml::Value::Mapping(inner),
    );
    let desired = serde_yaml::Value::Mapping(outer);

    let drifts = diff_nested_mapping(&desired, |_prefix, _key| "val1".to_string()).unwrap();
    assert!(drifts.is_empty());
}

#[test]
fn diff_nested_mapping_multiple_schemas_and_keys() {
    let yaml: serde_yaml::Value = serde_yaml::from_str(
        r#"
org.gnome.desktop.interface:
  color-scheme: prefer-dark
  font-name: "Cantarell 11"
org.gnome.desktop.wm.preferences:
  button-layout: close,minimize,maximize
"#,
    )
    .unwrap();

    let drifts = diff_nested_mapping(&yaml, |schema, key| {
        // Return matching value for one key, mismatched for the rest
        if schema == "org.gnome.desktop.interface" && key == "font-name" {
            "Cantarell 11".to_string()
        } else {
            "wrong".to_string()
        }
    })
    .unwrap();

    // font-name matches, so only color-scheme and button-layout should drift
    assert_eq!(drifts.len(), 2);
    let keys: Vec<&str> = drifts.iter().map(|d| d.key.as_str()).collect();
    assert!(keys.contains(&"org.gnome.desktop.interface.color-scheme"));
    assert!(keys.contains(&"org.gnome.desktop.wm.preferences.button-layout"));
}

#[test]
fn diff_nested_mapping_passes_outer_key_to_get_actual() {
    // Verify that the get_actual closure receives the correct (prefix, key) arguments
    let mut inner = serde_yaml::Mapping::new();
    inner.insert(
        serde_yaml::Value::String("prop".into()),
        serde_yaml::Value::String("desired".into()),
    );
    let mut outer = serde_yaml::Mapping::new();
    outer.insert(
        serde_yaml::Value::String("channel".into()),
        serde_yaml::Value::Mapping(inner),
    );
    let desired = serde_yaml::Value::Mapping(outer);

    let drifts = diff_nested_mapping(&desired, |prefix, key| {
        // Echo back the arguments so they can be verified as correct
        format!("{}:{}", prefix, key)
    })
    .unwrap();

    assert_eq!(drifts.len(), 1);
    assert_eq!(drifts[0].actual, "channel:prop");
}

#[test]
fn parse_reg_line_typical_entry() {
    let line = "    MyValue    REG_SZ    hello world"; // space-run-ok: a fixture reproducing `reg query`'s column-aligned output.
    let result = parse_reg_line(line);
    assert_eq!(result, Some(("MyValue", "REG_SZ", "hello world")));
}

#[test]
fn parse_reg_line_empty_string() {
    assert_eq!(parse_reg_line(""), None);
}

#[test]
fn parse_reg_line_whitespace_only() {
    assert_eq!(parse_reg_line("   "), None);
}

#[test]
fn parse_reg_line_hkey_header_line() {
    assert_eq!(parse_reg_line("HKEY_CURRENT_USER\\Software\\Test"), None);
}

#[test]
fn parse_reg_line_dword_value() {
    let line = "    Timeout    REG_DWORD    0xff"; // space-run-ok: a fixture reproducing `reg query`'s column-aligned output.
    let result = parse_reg_line(line);
    assert_eq!(result, Some(("Timeout", "REG_DWORD", "0xff")));
}

#[test]
fn parse_reg_line_fewer_than_three_parts() {
    // A line without proper 4-space separators
    let line = "just some text";
    assert_eq!(parse_reg_line(line), None);
}

#[test]
fn yaml_value_to_string_null() {
    let result = yaml_value_to_string(&serde_yaml::Value::Null);
    // Null goes through the Debug fallback
    assert!(!result.is_empty());
}

#[test]
fn yaml_value_to_string_sequence() {
    let seq = serde_yaml::Value::Sequence(vec![
        serde_yaml::Value::String("a".into()),
        serde_yaml::Value::String("b".into()),
    ]);
    let result = yaml_value_to_string(&seq);
    // Sequences go through the Debug fallback
    assert!(result.contains("a"));
    assert!(result.contains("b"));
}

#[test]
fn yaml_value_with_numeric_bools_null_uses_debug() {
    let result = yaml_value_with_numeric_bools(&serde_yaml::Value::Null);
    // Null goes through the Debug fallback
    assert!(!result.is_empty());
}

#[test]
fn yaml_value_with_numeric_bools_sequence_uses_debug() {
    let seq = serde_yaml::Value::Sequence(vec![]);
    let result = yaml_value_with_numeric_bools(&seq);
    assert!(!result.is_empty());
}

#[test]
fn parse_reg_line_hkey_local_machine() {
    assert_eq!(parse_reg_line("HKEY_LOCAL_MACHINE\\Software\\Test"), None);
}

#[test]
fn parse_reg_line_with_spaces_in_value() {
    let line = "    MyPath    REG_SZ    C:\\Program Files\\App"; // space-run-ok: a fixture reproducing `reg query`'s column-aligned output.
    let result = parse_reg_line(line);
    assert_eq!(result, Some(("MyPath", "REG_SZ", "C:\\Program Files\\App")));
}

#[test]
fn diff_yaml_mapping_float_value() {
    let mut desired = serde_yaml::Mapping::new();
    desired.insert(
        serde_yaml::Value::String("opacity".into()),
        serde_yaml::Value::Number(serde_yaml::Number::from(0.85_f64)),
    );

    let drifts = diff_yaml_mapping(&desired, "", yaml_value_to_string, |_| "1.0".to_string());
    assert_eq!(drifts.len(), 1);
    assert!(drifts[0].expected.starts_with("0.85"));
    assert_eq!(drifts[0].actual, "1.0");
}

#[test]
fn diff_nested_mapping_multiple_inner_keys_partial_match() {
    let yaml: serde_yaml::Value = serde_yaml::from_str(
        r#"
schema1:
  key-a: val-a
  key-b: val-b
  key-c: val-c
"#,
    )
    .unwrap();

    let drifts = diff_nested_mapping(&yaml, |_schema, key| {
        match key {
            "key-a" => "val-a", // matches
            "key-b" => "wrong", // drift
            "key-c" => "val-c", // matches
            _ => "",
        }
        .to_string()
    })
    .unwrap();

    assert_eq!(drifts.len(), 1);
    assert_eq!(drifts[0].key, "schema1.key-b");
    assert_eq!(drifts[0].expected, "val-b");
    assert_eq!(drifts[0].actual, "wrong");
}

#[test]
fn yaml_value_with_numeric_bools_float() {
    let float_val = serde_yaml::Value::Number(serde_yaml::Number::from(1.234_f64));
    let result = yaml_value_with_numeric_bools(&float_val);
    assert!(result.starts_with("1.234"));
}

#[test]
fn diff_yaml_mapping_numeric_bools_true_matches_1() {
    let mut desired = serde_yaml::Mapping::new();
    desired.insert(
        serde_yaml::Value::String("toggle".into()),
        serde_yaml::Value::Bool(true),
    );
    // With yaml_value_with_numeric_bools, true becomes "1"
    let drifts = diff_yaml_mapping(&desired, "", yaml_value_with_numeric_bools, |_| {
        "1".to_string()
    });
    assert!(
        drifts.is_empty(),
        "true should match '1' with numeric bools converter"
    );
}

#[test]
fn diff_yaml_mapping_string_bools_true_does_not_match_1() {
    let mut desired = serde_yaml::Mapping::new();
    desired.insert(
        serde_yaml::Value::String("toggle".into()),
        serde_yaml::Value::Bool(true),
    );
    // With yaml_value_to_string, true becomes "true" which does not match "1"
    let drifts = diff_yaml_mapping(&desired, "", yaml_value_to_string, |_| "1".to_string());
    assert_eq!(
        drifts.len(),
        1,
        "true should NOT match '1' with yaml_value_to_string"
    );
    assert_eq!(drifts[0].expected, "true");
    assert_eq!(drifts[0].actual, "1");
}

#[test]
fn diff_yaml_mapping_all_keys_drift() {
    let mut desired = serde_yaml::Mapping::new();
    desired.insert(
        serde_yaml::Value::String("a".into()),
        serde_yaml::Value::String("x".into()),
    );
    desired.insert(
        serde_yaml::Value::String("b".into()),
        serde_yaml::Value::String("y".into()),
    );
    desired.insert(
        serde_yaml::Value::String("c".into()),
        serde_yaml::Value::String("z".into()),
    );

    let drifts = diff_yaml_mapping(&desired, "prefix", yaml_value_to_string, |_| String::new());
    assert_eq!(drifts.len(), 3);
    // All drift keys should have the prefix
    for d in &drifts {
        assert!(
            d.key.starts_with("prefix."),
            "drift key '{}' missing prefix",
            d.key
        );
    }
}

#[test]
fn diff_yaml_mapping_get_actual_receives_bare_key() {
    // Verify the get_actual closure receives the raw key, not prefixed
    let mut desired = serde_yaml::Mapping::new();
    desired.insert(
        serde_yaml::Value::String("mykey".into()),
        serde_yaml::Value::String("val".into()),
    );

    let drifts = diff_yaml_mapping(&desired, "ns", yaml_value_to_string, |k| {
        // Echo back the received key to verify it's the raw key
        assert_eq!(k, "mykey", "get_actual should receive the bare key");
        "val".to_string()
    });
    assert!(drifts.is_empty());
}

#[test]
fn diff_nested_mapping_two_schemas_all_drift() {
    let yaml: serde_yaml::Value = serde_yaml::from_str(
        r#"
schema-a:
  key1: expected1
schema-b:
  key2: expected2
"#,
    )
    .unwrap();

    let drifts = diff_nested_mapping(&yaml, |_, _| "wrong".to_string()).unwrap();
    assert_eq!(drifts.len(), 2);
    let keys: Vec<&str> = drifts.iter().map(|d| d.key.as_str()).collect();
    assert!(keys.contains(&"schema-a.key1"));
    assert!(keys.contains(&"schema-b.key2"));
}

#[test]
fn diff_nested_mapping_mixed_matching_across_schemas() {
    let yaml: serde_yaml::Value = serde_yaml::from_str(
        r#"
schemaA:
  k1: v1
  k2: v2
schemaB:
  k3: v3
"#,
    )
    .unwrap();

    let drifts = diff_nested_mapping(&yaml, |schema, key| {
        // schemaA.k1 matches, everything else drifts
        if schema == "schemaA" && key == "k1" {
            "v1".to_string()
        } else {
            "mismatch".to_string()
        }
    })
    .unwrap();

    assert_eq!(drifts.len(), 2);
    let keys: Vec<&str> = drifts.iter().map(|d| d.key.as_str()).collect();
    assert!(keys.contains(&"schemaA.k2"));
    assert!(keys.contains(&"schemaB.k3"));
}

#[test]
fn parse_reg_line_hkey_classes_root() {
    assert_eq!(
        parse_reg_line("HKEY_CLASSES_ROOT\\.txt"),
        None,
        "HKEY_CLASSES_ROOT lines should be filtered"
    );
}

#[test]
fn parse_reg_line_hkey_users() {
    assert_eq!(
        parse_reg_line("HKEY_USERS\\.DEFAULT"),
        None,
        "HKEY_USERS lines should be filtered"
    );
}

#[test]
fn parse_reg_line_expand_sz_type() {
    let line = "    Path    REG_EXPAND_SZ    %SystemRoot%\\system32"; // space-run-ok: a fixture reproducing `reg query`'s column-aligned output.
    let result = parse_reg_line(line);
    assert_eq!(
        result,
        Some(("Path", "REG_EXPAND_SZ", "%SystemRoot%\\system32"))
    );
}

#[test]
fn parse_reg_line_multi_sz_type() {
    let line = "    MultiVal    REG_MULTI_SZ    val1\\0val2"; // space-run-ok: a fixture reproducing `reg query`'s column-aligned output.
    let result = parse_reg_line(line);
    assert_eq!(result, Some(("MultiVal", "REG_MULTI_SZ", "val1\\0val2")));
}

#[test]
fn yaml_value_with_numeric_bools_mapping_uses_debug() {
    let mapping = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    let result = yaml_value_with_numeric_bools(&mapping);
    // The Debug format for an empty mapping
    assert!(!result.is_empty());
}

#[test]
fn yaml_value_with_numeric_bools_empty_string() {
    assert_eq!(
        yaml_value_with_numeric_bools(&serde_yaml::Value::String(String::new())),
        ""
    );
}

#[test]
fn yaml_value_with_numeric_bools_negative_number() {
    let n = serde_yaml::Value::Number(serde_yaml::Number::from(-5));
    assert_eq!(yaml_value_with_numeric_bools(&n), "-5");
}

#[test]
fn yaml_value_to_string_mapping_uses_debug() {
    let mut m = serde_yaml::Mapping::new();
    m.insert(
        serde_yaml::Value::String("k".into()),
        serde_yaml::Value::String("v".into()),
    );
    let result = yaml_value_to_string(&serde_yaml::Value::Mapping(m));
    // Debug format includes the key and value
    assert!(result.contains("k"));
    assert!(result.contains("v"));
}

#[test]
fn yaml_value_to_string_empty_string() {
    assert_eq!(
        yaml_value_to_string(&serde_yaml::Value::String(String::new())),
        ""
    );
}

#[test]
fn yaml_value_to_string_negative_number() {
    let n = serde_yaml::Value::Number(serde_yaml::Number::from(-42));
    assert_eq!(yaml_value_to_string(&n), "-42");
}

#[test]
fn yaml_value_to_string_float() {
    let f = serde_yaml::Value::Number(serde_yaml::Number::from(1.23_f64));
    let result = yaml_value_to_string(&f);
    assert!(result.starts_with("1.23"));
}

#[test]
fn read_command_output_successful_command() {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    let output = read_command_output(Command::new("echo").arg("hello"));
    assert_eq!(output, "hello");
}

#[test]
fn read_command_output_trims_trailing_newline() {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    // echo outputs "hello\n" but read_command_output should trim it
    let output = read_command_output(Command::new("echo").arg("  spaced  "));
    assert_eq!(output, "spaced");
}

#[test]
fn read_command_output_failed_command_returns_empty() {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    let output = read_command_output(&mut Command::new("false"));
    assert_eq!(output, "");
}

#[test]
fn read_command_output_nonexistent_command_returns_empty() {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    let output = read_command_output(&mut Command::new("cfgd_nonexistent_cmd_12345"));
    assert_eq!(output, "");
}

#[test]
#[cfg(not(windows))] // printf with embedded \n is unreliable on Windows
fn read_command_output_multiline_output() {
    let _path = cfgd_core::test_helpers::path_env_read_guard();
    // printf produces multiline output without trailing newline issues
    let output = read_command_output(Command::new("printf").arg("line1\nline2"));
    assert_eq!(output, "line1\nline2");
}

/// Every file a privileged configurator writes is classified by ONE question:
/// does a non-root reader have to open it?
///
/// The walk derives the population from the producers rather than a hand list,
/// so a writer added to this module cannot escape the question: each
/// `atomic_write*` call, and each write through `SystemContext`, under
/// `crates/cfgd/src/system/` either reaches [`super::widen_world_readable`]
/// inside its own function or carries a `// user-scope-ok: <why>` line saying
/// whose file it is. A widen spelled at a
/// call site instead of through the helper is the other half: a second literal
/// mode is how `/etc/environment` came to have its administrator's mode
/// clobbered while `/etc/profile.d/cfgd-env.sh` kept 0600.
///
/// Test modules are not in the population: a fixture writing into a tempdir
/// answers to nobody's login shell, and neither is a COMMENT line: a doc
/// sentence naming a writer is documentation, not a call site, and one reported
/// as an offender or counted toward the floor is a walk lying in both
/// directions. The floor is a minimum set at what this module holds, so a writer
/// cannot be removed silently; a count above it passes.
#[test]
fn every_privileged_writer_says_whether_a_non_root_reader_opens_its_file() {
    let system_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/system");
    let mut offenders: Vec<String> = Vec::new();
    let mut writers = 0usize;
    let mut files = 0usize;
    for path in cfgd_core::test_helpers::rust_sources_under(&system_dir) {
        if cfgd_core::test_helpers::is_test_source(&path) {
            continue;
        }
        let body = cfgd_core::test_helpers::production_slice_of(&path);
        files += 1;
        let rel = path
            .strip_prefix(&system_dir)
            .unwrap_or(&path)
            .to_path_buf();
        let rel = cfgd_core::to_posix_string(&rel);
        // A backup ahead of an apply skips a file cfgd left as it is only where
        // the configurator names it. The gpg parameter file is gone by the end
        // of the run.
        let writes = [
            "cfgd_core::atomic_write",
            "cx.write_file(",
            "cx.edit_file(",
            "cx.remember(",
            "cx.wrote(",
        ]
        .iter()
        .any(|write| body.contains(write));
        if writes && rel != "gpg_keys/mod.rs" && !body.contains("fn deployed_files(") {
            offenders.push(format!(
                "{rel}: writes a file and has no `deployed_files` that names it"
            ));
        }
        let lines: Vec<&str> = body.lines().collect();
        // A marker vouches for a write only from inside the same function, so
        // the window is bounded by the function definitions around it: a widen
        // in the next function over is not this writer's answer.
        let fn_starts: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| {
                let t = l.trim_start();
                t.starts_with("fn ") || t.contains(" fn ")
            })
            .map(|(i, _)| i)
            .collect();
        for (idx, line) in lines.iter().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            let where_ = format!("{rel}:{}", idx + 1);
            // A literal mode passed to the permission setter is the widen the
            // helper owns; a tightening mode (ssh keys) or a declared one (a
            // certificate's `permissions:`) is a different decision.
            if line.contains("set_file_permissions(") && line.contains("0o644") {
                offenders.push(format!(
                    "{where_}: spells its own 0o644 — call \
                     `widen_world_readable(path)`, the ONE widen for this class"
                ));
            }
            if ![
                "cfgd_core::atomic_write(",
                "cfgd_core::atomic_write_str(",
                "cx.write_file(",
                "cx.edit_file(",
            ]
            .iter()
            .any(|write| line.contains(write))
            {
                continue;
            }
            writers += 1;
            // The two halves are scoped differently on purpose. A hatch is a
            // claim about ONE file, so it must sit directly above its own write
            // or a function holding two writes would answer for both with one
            // line. A widen is a statement the function makes, and
            // `systemd_unit.rs` makes it eight lines below its write inside an
            // `else if let Err(e)` chain, so that half is read per function.
            let hatched = lines[idx.saturating_sub(2)..idx]
                .iter()
                .any(|l| cfgd_core::test_helpers::carries_hatch(l, "user-scope-ok:"));
            let lo = fn_starts
                .iter()
                .rev()
                .find(|s| **s <= idx)
                .copied()
                .unwrap_or(0);
            let hi = fn_starts
                .iter()
                .find(|s| **s > idx)
                .copied()
                .unwrap_or(lines.len());
            if hatched || lines[lo..hi].join("\n").contains("widen_world_readable(") {
                continue;
            }
            offenders.push(format!(
                "{where_}: says nothing about who reads this file — widen it \
                 through `widen_world_readable(path)` if a non-root reader must \
                 open it, else mark it `// user-scope-ok: <why>`"
            ));
        }
    }
    assert!(
        files >= 23 && writers >= 16,
        "the walk read {files} files and {writers} writers, too few to be the population"
    );
    assert!(
        offenders.is_empty(),
        "every privileged writer states who reads its file:\n{}",
        offenders.join("\n")
    );
}

/// A symlink at the path is refused, and the file it points at keeps its mode.
///
/// This is the privilege boundary the widen crosses: `macos_write_env_sh` runs
/// elevated inside a directory the invoking user owns, so the window between the
/// write and the widen belongs to that user.
#[test]
#[cfg(unix)]
fn the_widen_refuses_a_symlink_instead_of_chmodding_what_it_points_at() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let secret = dir.path().join("id_ed25519");
    std::fs::write(&secret, "private").expect("write");
    cfgd_core::set_file_permissions(&secret, 0o600).expect("chmod");
    let link = dir.path().join("env.sh");
    std::os::unix::fs::symlink(&secret, &link).expect("symlink");

    let widened = super::widen_world_readable(&link);
    assert!(
        widened.is_err(),
        "the widen must refuse a symlink, got {widened:?}"
    );
    let declared = cfgd_core::set_file_permissions_nofollow(&link, 0o644);
    assert!(
        declared.is_err(),
        "a declared mode must refuse a symlink, got {declared:?}"
    );
    let mode = std::fs::metadata(&secret)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        mode, 0o600,
        "the file the link points at must keep its mode"
    );
}

/// Each configurator that expands a `~` path answers the home question from
/// the resolution its `diff` uses: a declared `~` path refuses naming its own
/// role, and an absolute one asks for no home.
#[test]
fn every_configurator_reading_a_home_path_refuses_it_with_no_home() {
    let _home = cfgd_core::with_no_test_home_guard();
    let _xdg = cfgd_core::with_test_dir_env("XDG_CONFIG_HOME", Some(""));
    let yaml = |text: &str| serde_yaml::from_str::<serde_yaml::Value>(text).unwrap();
    let role_of = |c: &dyn SystemConfigurator, desired: &str| match c.home_refusal(&yaml(desired)) {
        Some(cfgd_core::errors::ConfigError::PathHomeUnresolved { role, .. }) => Some(role),
        _ => None,
    };
    let cases: &[(&dyn SystemConfigurator, &str, Option<&str>, &str)] = &[
        (
            &SshKeysConfigurator,
            "- name: k",
            Some("SSH key path"),
            "- name: k\n  path: /srv/k",
        ),
        (
            &SystemdUnitConfigurator::default(),
            "- name: x.service\n  unitFile: ~/x.service",
            Some("systemd unit file"),
            "- name: x.service\n  unitFile: /srv/x.service",
        ),
        (
            &KdeConfigConfigurator,
            "kdeglobals:\n  General:\n    Name: v",
            Some("KDE config file"),
            "/srv/kdeglobals:\n  General:\n    Name: v",
        ),
        (
            &LaunchAgentConfigurator,
            "- name: com.example.agent\n  program: /bin/true",
            Some("launch agent plist"),
            "[]",
        ),
    ];
    for (configurator, homeward, role, settled) in cases {
        assert_eq!(
            role_of(*configurator, homeward),
            *role,
            "{} over {homeward:?}",
            configurator.name()
        );
        assert_eq!(
            role_of(*configurator, settled),
            None,
            "{} over {settled:?}",
            configurator.name()
        );
    }
}

/// No test applies a configurator that writes absolute system paths through
/// the constructor production uses, no test hands a rooted configurator an
/// absolute system path to write through, and no test drives the daemon
/// service at system scope. The suite runs as root on some hosts, where such
/// an apply rewrites the host's own `/etc/environment`, unit directory or
/// drop-in files instead of failing on a permission error.
///
/// A production file under `system/` that spells an absolute system location
/// (`/etc/`, `/usr/`, `/var/`, `/Library/`, `/run/`, `/opt/`) declares an
/// `under_root` constructor, which re-roots every target the configurator
/// writes and takes a stand-in for every tool it spawns, or carries
/// `// system-path-ok: <why>` on the line or the one above for a location it
/// only reads. The types owning an `under_root` are the rooted population.
///
/// A function in a test region of any crate APPLIES when it calls `.apply(`
/// or a test-region helper that does, and BUILDS a rooted type for this host
/// when it spells `Ty::default()`, `<Ty as Default>::default()`,
/// `unwrap_or_else(Ty::default)`, `Default::default()` on a line naming
/// `Ty`, or calls a test-region helper whose body builds one (folded to a
/// fixed point, so a fixture handing the build through another helper still
/// counts). A function that does both fails. A function that applies also
/// fails on a `configPath`, `profilesDir` or `caCertDir` it sets to an
/// absolute string literal, since a temp dir is never spelled as one.
///
/// Every test-region call of a daemon service verb (install, uninstall,
/// start, stop, through the dispatcher or a platform's own function) whose
/// arguments name `Scope::System`, or name a variable while the function
/// binds `Scope::System`, fails, except a start or stop whose function seams
/// `systemctl` first (`missing_systemctl()` or a `SYSTEMCTL_BIN_ENV` shim):
/// install and uninstall write and remove the host's own unit file whatever
/// `systemctl` answers. A system-scope `uninstall_systemd_unit` call in a
/// function that builds its placement through `UnitPlacement::system_under_root`
/// (itself or through a test-region helper) removes nothing of the host's and
/// passes; every other writer verb in that function is still judged.
///
/// Every system-scope start or uninstall (`start_systemd_service`,
/// `uninstall_systemd_service`, `uninstall_systemd_unit`, and the
/// `install`/`start`/`uninstall_daemon_service` dispatchers) also names the
/// run root that says whether the host was booted with systemd
/// (`with_systemd_run_root`, itself or through a helper): without one the
/// test's answer depends on how the machine running it booted. A
/// `#[should_panic]` test proving the host refusal itself is exempt from the
/// writes-the-host question for a writer verb alone: the `systemctl` seam and
/// run-root questions still apply to it. The walk counts the system-scope
/// service calls it judged and fails below the count the workspace holds.
#[test]
fn no_test_applies_a_system_path_configurator_built_for_this_host() {
    use cfgd_core::test_helpers::{
        blank_non_code, carries_hatch, code_line, code_span, declaration_end, declared_fn_name,
        impl_owner, production_slice_of, rust_sources_under, test_region_of, walked_file_body,
        workspace_root,
    };
    // Split so these lines are not the spellings they look for.
    const ABSOLUTE: &[&str] = &[
        concat!("\"/", "etc/"),
        concat!("\"/", "usr/"),
        concat!("\"/", "var/"),
        concat!("\"/", "Library/"),
        concat!("\"/", "run/"),
        concat!("\"/", "opt/"),
    ];
    const HATCH: &str = concat!("system-path", "-ok:");
    // Each verb is matched at an identifier boundary, so `install_daemon_service(`
    // does not also read `uninstall_daemon_service(`.
    const SERVICE_WRITERS: &[&str] = &[
        concat!("install_daemon", "_service("),
        concat!("install_systemd", "_service("),
        concat!("install_launchd", "_service("),
        concat!("uninstall_daemon", "_service("),
        concat!("uninstall_systemd", "_service("),
        concat!("uninstall_launchd", "_service("),
        concat!("uninstall_systemd", "_unit("),
    ];
    const SERVICE_TOGGLES: &[&str] = &[
        concat!("start_daemon", "_service("),
        concat!("start_systemd", "_service("),
        concat!("start_launchd", "_service("),
        concat!("stop", "_service("),
        concat!("stop_systemd", "_service("),
        concat!("stop_launchd", "_service("),
    ];
    const SYSTEMCTL_SEAMED: &[&str] = &[concat!("missing_", "systemctl()"), "SYSTEMCTL_BIN_ENV"];
    const BOOT_READERS: &[&str] = &[
        concat!("start_systemd", "_service("),
        concat!("uninstall_systemd", "_service("),
        concat!("uninstall_systemd", "_unit("),
        concat!("install_daemon", "_service("),
        concat!("start_daemon", "_service("),
        concat!("uninstall_daemon", "_service("),
    ];
    const SYSTEM_SCOPE: &str = concat!("Scope::", "System");
    const PATH_KEYS: &[&str] = &["configPath", "profilesDir", "caCertDir"];
    let crates_dir = workspace_root().join("crates");
    let system = crates_dir.join("cfgd/src/system");
    let mut offenders: Vec<String> = Vec::new();
    let mut rooted: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for path in rust_sources_under(&system) {
        // unfloored-slice-ok: `under_root` is test-only, so its impl is read off the whole file
        let whole = walked_file_body(&path);
        let whole_code: Vec<String> = whole.lines().map(code_line).collect();
        let owners: Vec<String> = (0..whole_code.len())
            .filter(|&i| declared_fn_name(&whole_code[i]).as_deref() == Some("under_root"))
            .filter_map(|i| impl_owner(&whole_code, i))
            .collect();
        let slice = production_slice_of(&path);
        let raw: Vec<&str> = slice.lines().collect();
        let rel = cfgd_core::to_posix_string(path.strip_prefix(&crates_dir).unwrap_or(&path));
        for (i, line) in raw.iter().enumerate() {
            let spelled = ABSOLUTE.iter().any(|p| code_span(line).contains(p));
            let hatched = raw[i.saturating_sub(1)..=i]
                .iter()
                .any(|l| carries_hatch(l, HATCH));
            if spelled && owners.is_empty() && !hatched {
                offenders.push(format!(
                    "crates/{rel}:{}: an absolute system path in a file with no \
                     `under_root` constructor: {}",
                    i + 1,
                    line.trim()
                ));
            }
        }
        rooted.extend(owners);
    }

    let mut regions: Vec<(String, Vec<String>, Vec<String>)> = Vec::new();
    let mut trees: Vec<std::path::PathBuf> = std::fs::read_dir(&crates_dir)
        .expect("read crates/")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.join("Cargo.toml").is_file())
        .flat_map(|root| [root.join("src"), root.join("tests")])
        .filter(|tree| tree.is_dir())
        .collect();
    trees.sort();
    for tree in &trees {
        for path in rust_sources_under(tree) {
            let region = test_region_of(&path);
            if region.trim().is_empty() {
                continue;
            }
            let raw: Vec<String> = region.lines().map(str::to_string).collect();
            let code: Vec<String> = blank_non_code(&region)
                .lines()
                .map(str::to_string)
                .collect();
            let rel = cfgd_core::to_posix_string(path.strip_prefix(&crates_dir).unwrap_or(&path));
            regions.push((rel, raw, code));
        }
    }

    // Every declaration in every test region, once: whether it is a test, its
    // span and its body with literals and comments blanked.
    struct Decl {
        region: usize,
        start: usize,
        name: String,
        is_test: bool,
        proves_a_panic: bool,
        body: String,
    }
    let mut decls: Vec<Decl> = Vec::new();
    for (region, (_, _, code)) in regions.iter().enumerate() {
        for start in 0..code.len() {
            let Some(name) = declared_fn_name(&code[start]) else {
                continue;
            };
            let attrs = &code[start.saturating_sub(4)..start];
            let is_test = attrs
                .iter()
                .any(|l| l.contains("#[test]") || l.contains("::test"));
            let proves_a_panic = attrs.iter().any(|l| l.contains("#[should_panic"));
            let end = declaration_end(code, start);
            decls.push(Decl {
                region,
                start,
                name,
                is_test,
                proves_a_panic,
                body: code[start..=end].join("\n"),
            });
        }
    }
    // A name counts only where it is not the tail of a longer identifier.
    let starts_a_name = |body: &str, at: usize, needle: &str| {
        needle.starts_with('.')
            || !body[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    let calls = |body: &str, needle: &str| {
        body.match_indices(needle)
            .any(|(at, _)| starts_a_name(body, at, needle))
    };
    // Every spelling that builds `ty` the way production does, with the byte
    // offset of each in `body`.
    let host_builds = |body: &str, ty: &str| -> Vec<usize> {
        let mut at: Vec<usize> = Vec::new();
        for form in [
            format!("{ty}::default()"),
            format!("<{ty} as Default>::default()"),
            format!("unwrap_or_else({ty}::default)"),
        ] {
            at.extend(
                body.match_indices(&form)
                    .filter(|(i, _)| {
                        !body[..*i]
                            .chars()
                            .next_back()
                            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
                    })
                    .map(|(i, _)| i),
            );
        }
        let mut offset = 0usize;
        for line in body.split_inclusive('\n') {
            if line.contains("Default::default()")
                && !line.contains(&format!("{ty}::default()"))
                && !line.contains(&format!("<{ty} as Default>"))
                && line.match_indices(ty).any(|(i, _)| {
                    !line[i + ty.len()..]
                        .starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                })
            {
                at.push(offset + line.find("Default::default()").unwrap_or(0));
            }
            offset += line.len();
        }
        at.sort_unstable();
        at.dedup();
        at
    };

    // Helpers that apply, and helpers that hand back a host-built rooted
    // configurator, each folded to a fixed point through the helpers they call.
    let mut applying: Vec<String> = vec![".apply(".to_string()];
    let mut building: Vec<String> = Vec::new();
    loop {
        let mut grew = false;
        for d in decls.iter().filter(|d| !d.is_test) {
            let needle = format!("{}(", d.name);
            let in_system = std::path::Path::new(&format!("crates/{}", regions[d.region].0))
                .starts_with("crates/cfgd/src/system");
            let body_after_sig = d.body.split_once('\n').map_or("", |(_, rest)| rest);
            if !applying.contains(&needle)
                && in_system
                && applying.iter().any(|n| calls(body_after_sig, n))
            {
                applying.push(needle.clone());
                grew = true;
            }
            if !building.contains(&needle)
                && (rooted
                    .iter()
                    .any(|ty| !host_builds(body_after_sig, ty).is_empty())
                    || building.iter().any(|n| calls(body_after_sig, n)))
            {
                building.push(needle);
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }

    // Test-region helpers that name a run root, and ones that build a rooted
    // system placement, each folded through the helpers they call.
    let folded = |seed: &str| -> Vec<String> {
        let mut found: Vec<String> = vec![seed.to_string()];
        loop {
            let mut grew = false;
            for d in decls.iter().filter(|d| !d.is_test) {
                let needle = format!("{}(", d.name);
                let after_sig = d.body.split_once('\n').map_or("", |(_, rest)| rest);
                if !found.contains(&needle) && found.iter().any(|n| calls(after_sig, n)) {
                    found.push(needle);
                    grew = true;
                }
            }
            if !grew {
                break found;
            }
        }
    };
    let run_rooting = folded(concat!("with_systemd", "_run_root("));
    let system_rooting = folded(concat!("system_under", "_root("));

    let mut judged = 0usize;
    let mut service_judged = 0usize;
    for d in &decls {
        let (rel, raw, _) = &regions[d.region];
        let body = &d.body;
        let line_of = |at: usize| d.start + body[..at].matches('\n').count();
        let hatched = |line: usize| {
            raw[line.saturating_sub(1)..=line]
                .iter()
                .any(|l| carries_hatch(l, HATCH))
        };
        let body_after_sig = body.split_once('\n').map_or("", |(_, rest)| rest);
        let applies = applying.iter().any(|n| calls(body_after_sig, n));
        let mut builds: Vec<(usize, String)> = Vec::new();
        for ty in &rooted {
            for at in host_builds(body, ty) {
                builds.push((at, format!("`{ty}` built for this host")));
            }
        }
        for helper in &building {
            if format!("{}(", d.name) == *helper {
                continue;
            }
            for (at, _) in body.match_indices(helper.as_str()) {
                if starts_a_name(body, at, helper) {
                    builds.push((
                        at,
                        format!("`{helper}..)` hands back a configurator built for this host"),
                    ));
                }
            }
        }
        for (at, what) in &builds {
            judged += 1;
            let line = line_of(*at);
            if applies && !hatched(line) {
                offenders.push(format!(
                    "crates/{rel}:{}: {what} in a function that applies; build it with \
                     `<Type>::under_root(<temp dir>, <stand-ins>)`",
                    line + 1
                ));
            }
        }
        if applies {
            let end = d.start + body.matches('\n').count();
            for line in d.start..=end.min(raw.len() - 1) {
                for key in PATH_KEYS {
                    if !raw[line].contains(key) {
                        continue;
                    }
                    let window = raw[line..=(line + 2).min(raw.len() - 1)].join(" ");
                    let tail = &window[window.find(key).unwrap_or(0) + key.len()..];
                    let absolute = tail
                        .trim_start_matches(['"', ' ', ':', ',', '.', ')', '('])
                        .trim_start_matches("into()")
                        .trim_start_matches(['"', ' ', ':', ',', ')', '('])
                        .trim_start_matches("serde_yaml::Value::String(")
                        .trim_start_matches('"')
                        .starts_with('/');
                    if absolute && !hatched(line) {
                        offenders.push(format!(
                            "crates/{rel}:{}: `{key}` set to an absolute path in a function that \
                             applies; point it under a temp dir",
                            line + 1
                        ));
                    }
                }
            }
        }
        let binds_system = body.contains(SYSTEM_SCOPE);
        let seamed = SYSTEMCTL_SEAMED.iter().any(|n| body.contains(n));
        let names_a_run_root = run_rooting.iter().any(|n| calls(body_after_sig, n));
        let rooted_placement = system_rooting.iter().any(|n| calls(body_after_sig, n));
        let rooted_uninstall = concat!("uninstall_systemd", "_unit(");
        for (verbs, refused_even_seamed) in [(SERVICE_WRITERS, true), (SERVICE_TOGGLES, false)] {
            for verb in verbs {
                for (at, _) in body.match_indices(verb) {
                    if !starts_a_name(body, at, verb) {
                        continue;
                    }
                    let call = &body[at + verb.len()..];
                    let close = call.find(");").unwrap_or(call.len());
                    let args = &call[..close];
                    let system = args.contains(SYSTEM_SCOPE)
                        || (binds_system && !args.contains("Scope::User"));
                    if !system {
                        continue;
                    }
                    service_judged += 1;
                    // A test proving the host refusal panics before it writes, so
                    // only the writes-the-host question is answered for it; the
                    // seam and run-root questions still apply.
                    let writes_the_host = refused_even_seamed
                        && !d.proves_a_panic
                        && !(rooted_placement && *verb == rooted_uninstall);
                    if writes_the_host || (!refused_even_seamed && !seamed) {
                        offenders.push(format!(
                            "crates/{rel}:{}: a system-scope `{verb}..)` reaches the host's own \
                             service manager",
                            line_of(at) + 1
                        ));
                    }
                    if BOOT_READERS.contains(verb) && !names_a_run_root {
                        offenders.push(format!(
                            "crates/{rel}:{}: a system-scope `{verb}..)` names no systemd run \
                             root; take `with_systemd_run_root(<temp dir>)` first",
                            line_of(at) + 1
                        ));
                    }
                }
            }
        }
    }
    offenders.sort();
    offenders.dedup();
    assert!(
        offenders.is_empty(),
        "a test reaches a real system path; root the configurator under a temp dir:\n{}",
        offenders.join("\n")
    );
    assert!(
        rooted.len() >= 8 && applying.len() >= 2 && judged >= 95 && service_judged >= 16,
        "the walk found {} rooted configurators, {} applying calls, judged {judged} \
         constructions and {service_judged} system-scope service calls; it has stopped \
         seeing them",
        rooted.len(),
        applying.len()
    );
}
