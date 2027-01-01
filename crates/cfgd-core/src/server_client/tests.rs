use super::*;
use crate::test_helpers::test_printer;

/// The facts of a check-in that observed nothing beyond its identity, under
/// this host's own name.
fn identity_facts(config_hash: &str) -> CheckinFacts<'static> {
    CheckinFacts {
        hostname: crate::hostname_string(),
        config_hash: config_hash.into(),
        compliance: None,
        package_versions: None,
        backup_schedule_owners: None,
    }
}

#[test]
fn server_client_strips_trailing_slash() {
    let client = ServerClient::new("http://localhost:8080/", None, "node-1");
    assert_eq!(client.base_url, "http://localhost:8080");
}

#[test]
fn from_credential() {
    let cred = DeviceCredential {
        server_url: "https://cfgd.example.com/".to_string(),
        device_id: "dev-1".to_string(),
        api_key: "cfgd_dev_abc123".to_string(),
        username: "jdoe".to_string(),
        team: Some("acme".to_string()),
        enrolled_at: "2026-03-10T12:00:00Z".to_string(),
    };
    let client = ServerClient::from_credential(&cred);
    assert_eq!(client.base_url, "https://cfgd.example.com");
    assert_eq!(client.api_key.as_deref(), Some("cfgd_dev_abc123"));
    assert_eq!(client.device_id, "dev-1");
}

#[test]
fn checkin_request_without_compliance_summary() {
    let req = CheckinRequest {
        device_id: "dev-1".into(),
        hostname: "ws-1".into(),
        os: "linux".into(),
        arch: "x86_64".into(),
        config_hash: "abc123".into(),
        compliance_summary: None,
        package_versions: None,
        backup_schedule_owners: None,
    };
    let json = serde_json::to_string(&req).unwrap();
    assert!(!json.contains("complianceSummary"));
}

/// The device's two reported maps travel as camelCase keys, and a map this
/// device did not OBSERVE is omitted entirely, so a device with nothing to say
/// sends the body every gateway that predates the fields already parses. An
/// observed map is sent whole, empty included: that is the only way the gateway
/// can tell "I hold none of these" from "I could not look".
#[test]
fn checkin_carries_the_declared_package_versions_and_backup_schedule_owners() {
    let mut server = mockito::Server::new();
    let mock = server
        .mock("POST", "/api/v1/checkin")
        .match_body(mockito::Matcher::JsonString(
            serde_json::json!({
                "deviceId": "dev-1",
                "hostname": crate::hostname_string(),
                "os": std::env::consts::OS,
                "arch": std::env::consts::ARCH,
                "configHash": "hash123",
                "packageVersions": { "brew/git": "2.45.1" },
                "backupScheduleOwners": { "dotfiles": "local" },
            })
            .to_string(),
        ))
        .with_status(200)
        .with_body(r#"{"status":"ok","configChanged":false}"#)
        .create();

    let client = ServerClient::new(&server.url(), Some("key"), "dev-1");
    let printer = test_printer();
    let facts = CheckinFacts {
        package_versions: Some(BTreeMap::from([(
            crate::state::package_resource_id("brew", "git"),
            "2.45.1".to_string(),
        )])),
        backup_schedule_owners: Some(BTreeMap::from([(
            "dotfiles".to_string(),
            crate::config::ScheduleOwner::Local.label().to_string(),
        )])),
        ..identity_facts("hash123")
    };
    client
        .checkin(facts, &printer)
        .expect("the gateway answered");
    mock.assert();

    // The unobserved case is the older device's body: neither key is written.
    let unobserved = serde_json::to_string(&CheckinRequest {
        device_id: "dev-1".into(),
        hostname: "ws-1".into(),
        os: "linux".into(),
        arch: "x86_64".into(),
        config_hash: "abc123".into(),
        compliance_summary: None,
        package_versions: None,
        backup_schedule_owners: None,
    })
    .expect("serialize");
    assert!(
        !unobserved.contains("packageVersions") && !unobserved.contains("backupScheduleOwners"),
        "an unobserved map must be omitted, not sent as {{}}: {unobserved}"
    );

    // An OBSERVED but empty map is sent, because it is what retires the last
    // key the machine reported.
    let observed_none = serde_json::to_string(&CheckinRequest {
        device_id: "dev-1".into(),
        hostname: "ws-1".into(),
        os: "linux".into(),
        arch: "x86_64".into(),
        config_hash: "abc123".into(),
        compliance_summary: None,
        package_versions: Some(BTreeMap::new()),
        backup_schedule_owners: Some(BTreeMap::new()),
    })
    .expect("serialize");
    assert!(
        observed_none.contains("\"packageVersions\":{}")
            && observed_none.contains("\"backupScheduleOwners\":{}"),
        "an observed empty map is sent whole: {observed_none}"
    );
}

/// A gateway that answers without `backupSchedules` leaves every unit on the
/// cadence its own profile declares.
#[test]
fn checkin_response_without_backup_schedules_projects_nothing() {
    let mut server = mockito::Server::new();
    let _mock = server
        .mock("POST", "/api/v1/checkin")
        .with_status(200)
        .with_body(r#"{"status":"ok","configChanged":false}"#)
        .create();

    let client = ServerClient::new(&server.url(), Some("key"), "dev-1");
    let printer = test_printer();
    let resp = client
        .checkin(identity_facts("hash"), &printer)
        .expect("the gateway answered");
    assert!(
        resp.backup_schedules.is_none(),
        "an absent projection is a gateway that said nothing, not one that said none"
    );
}

/// A projection the gateway sent reaches the caller with both operands.
#[test]
fn checkin_response_carries_the_cluster_owned_projection() {
    let mut server = mockito::Server::new();
    let _mock = server
        .mock("POST", "/api/v1/checkin")
        .with_status(200)
        .with_body(
            r#"{"status":"ok","configChanged":false,"backupSchedules":{"dotfiles":{"schedule":"0 3 * * *","retention":7}}}"#,
        )
        .create();

    let client = ServerClient::new(&server.url(), Some("key"), "dev-1");
    let printer = test_printer();
    let resp = client
        .checkin(identity_facts("hash"), &printer)
        .expect("the gateway answered");
    let projected = resp
        .backup_schedules
        .as_ref()
        .and_then(|s| s.get("dotfiles"))
        .expect("the unit the gateway scheduled");
    assert_eq!(projected.schedule, "0 3 * * *");
    assert_eq!(projected.retention, Some(7));
}

#[test]
fn credential_save_and_load() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("credential.json");

    let cred = DeviceCredential {
        server_url: "https://cfgd.example.com".to_string(),
        device_id: "test-device".to_string(),
        api_key: "cfgd_dev_test123".to_string(),
        username: "testuser".to_string(),
        team: None,
        enrolled_at: "2026-03-10T12:00:00Z".to_string(),
    };

    let json = serde_json::to_string_pretty(&cred).unwrap();
    std::fs::write(&path, &json).unwrap();

    let loaded = load_credential_from(&path).unwrap().unwrap();
    assert_eq!(loaded.device_id, "test-device");
    assert_eq!(loaded.api_key, "cfgd_dev_test123");
    assert_eq!(loaded.username, "testuser");
}

#[test]
fn credential_load_missing_returns_none() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nonexistent.json");
    let loaded = load_credential_from(&path).unwrap();
    assert!(loaded.is_none());
}

#[test]
fn load_credential_from_malformed_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad-credential.json");
    std::fs::write(&path, "{ this is not valid json!!!").unwrap();

    let result = load_credential_from(&path);
    assert!(result.is_err());
    let err_msg = format!("{}", result.unwrap_err());
    assert!(
        err_msg.contains("invalid device credential file"),
        "unexpected error message: {}",
        err_msg
    );
}

#[test]
fn credential_file_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cred.json");

    let cred = DeviceCredential {
        server_url: "https://example.com".into(),
        device_id: "d1".into(),
        api_key: "key".into(),
        username: "user".into(),
        team: Some("acme".into()),
        enrolled_at: "2026-01-01T00:00:00Z".into(),
    };

    let json = serde_json::to_string_pretty(&cred).unwrap();
    std::fs::write(&path, &json).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    }
}

// --- mockito-based HTTP integration tests ---

#[test]
fn checkin_sends_correct_payload_and_parses_response() {
    let mut server = mockito::Server::new();
    let mock = server
        .mock("POST", "/api/v1/checkin")
        .match_header("content-type", "application/json")
        .match_header("authorization", "Bearer test-key")
        .with_status(200)
        .with_body(r#"{"status":"ok","configChanged":false}"#)
        .create();

    let client = ServerClient::new(&server.url(), Some("test-key"), "dev-1");
    let printer = test_printer();
    let result = client.checkin(identity_facts("hash123"), &printer);

    assert!(result.is_ok());
    let resp = result.unwrap();
    assert_eq!(resp.status, "ok");
    assert!(!resp.config_changed);
    mock.assert();
}

/// The body a real `cfgd checkin` sent for a machine with one missing managed
/// file and one missing watched path, copied from the request the listener
/// captured. Only the host fields are filled per machine.
const CAPTURED_CHECKIN_BODY: &str = r#"{"deviceId":"dev-1","hostname":{HOSTNAME},"os":"{OS}","arch":"{ARCH}","configHash":"ca3d163bab055381827226140568f3bef7eaac187cebd76878e0b63e9e442356","complianceSummary":{"compliant":0,"warning":1,"violation":1,"checks":[{"category":"file","name":"/root/.cache/cfgd-debug/checkin-payload/run/tmppu95r0vq/.zshrc","status":"Violation","detail":"managed file missing"},{"category":"watchPath","name":"/root/.cache/cfgd-debug/checkin-payload/run/tmppu95r0vq/watched","status":"Warning","detail":"path does not exist"}]},"packageVersions":{},"backupScheduleOwners":{}}"#;

/// The check-in carries every check that did not pass, violations first, as
/// the bytes a real check-in sent. The snapshot lists the warning first, so
/// the order on the wire is the report's own.
#[test]
fn checkin_sends_the_non_compliant_checks_as_a_real_checkin_did() {
    use crate::compliance::{ComplianceCheck, MachineInfo, compute_summary};

    let home = "/root/.cache/cfgd-debug/checkin-payload/run/tmppu95r0vq";
    let checks = vec![
        ComplianceCheck {
            category: "watchPath".into(),
            path: Some(format!("{home}/watched")),
            status: ComplianceStatus::Warning,
            detail: Some("path does not exist".into()),
            ..Default::default()
        },
        ComplianceCheck {
            category: "file".into(),
            target: Some(format!("{home}/.zshrc")),
            status: ComplianceStatus::Violation,
            detail: Some("managed file missing".into()),
            ..Default::default()
        },
    ];
    let snapshot = ComplianceSnapshot {
        timestamp: "2026-09-25T00:00:00Z".into(),
        machine: MachineInfo {
            hostname: "ws-1".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
        },
        profile: "default".into(),
        sources: vec![],
        summary: compute_summary(&checks),
        checks,
    };
    let expected = CAPTURED_CHECKIN_BODY
        .replace(
            "{HOSTNAME}",
            &serde_json::to_string(&crate::hostname_string()).unwrap(),
        )
        .replace("{OS}", std::env::consts::OS)
        .replace("{ARCH}", std::env::consts::ARCH);

    let mut server = mockito::Server::new();
    let mock = server
        .mock("POST", "/api/v1/checkin")
        .match_body(mockito::Matcher::Exact(expected))
        .with_status(200)
        .with_body(r#"{"status":"ok","configChanged":false}"#)
        .create();
    let client = ServerClient::new(&server.url(), Some("key"), "dev-1");
    client
        .checkin(
            CheckinFacts {
                compliance: Some(CheckinCompliance::from_snapshot(&snapshot)),
                package_versions: Some(BTreeMap::new()),
                backup_schedule_owners: Some(BTreeMap::new()),
                ..identity_facts("ca3d163bab055381827226140568f3bef7eaac187cebd76878e0b63e9e442356")
            },
            &test_printer(),
        )
        .expect("the gateway answered");
    mock.assert();
}

/// A machine whose checks all pass sends the counts alone, and a failing check
/// with no detail sends no `detail` key: both are the shape a gateway that
/// predates the list already parses.
#[test]
fn a_checkin_omits_an_empty_check_list_and_an_absent_detail() {
    use crate::compliance::{ComplianceCheck, MachineInfo, compute_summary};

    let snapshot = |checks: Vec<ComplianceCheck>| ComplianceSnapshot {
        timestamp: "2026-09-25T00:00:00Z".into(),
        machine: MachineInfo {
            hostname: "ws-1".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
        },
        profile: "default".into(),
        sources: vec![],
        summary: compute_summary(&checks),
        checks,
    };
    let passing = snapshot(vec![ComplianceCheck {
        category: "file".into(),
        target: Some("/home/u/.zshrc".into()),
        status: ComplianceStatus::Compliant,
        ..Default::default()
    }]);
    assert_eq!(
        serde_json::to_string(&CheckinCompliance::from_snapshot(&passing)).unwrap(),
        r#"{"compliant":1,"warning":0,"violation":0}"#
    );
    let undetailed = snapshot(vec![ComplianceCheck {
        category: "package".into(),
        name: Some("jq".into()),
        status: ComplianceStatus::Violation,
        ..Default::default()
    }]);
    assert_eq!(
        serde_json::to_string(&CheckinCompliance::from_snapshot(&undetailed)).unwrap(),
        r#"{"compliant":0,"warning":0,"violation":1,"checks":[{"category":"package","name":"jq","status":"Violation"}]}"#
    );
}

/// A machine failing more checks than a status can list sends the first of
/// them, violations ahead of warnings, and counts every one.
#[test]
fn a_checkin_lists_at_most_the_capped_checks_and_counts_them_all() {
    use crate::compliance::{ComplianceCheck, MachineInfo, compute_summary};

    let cap = cfgd_schema::MAX_REPORTED_CHECKS;
    let check = |i: usize, status| ComplianceCheck {
        category: "file".into(),
        target: Some(format!("/f{i}")),
        status,
        ..Default::default()
    };
    let checks: Vec<ComplianceCheck> = (0..cap)
        .map(|i| check(i, ComplianceStatus::Warning))
        .chain((0..2).map(|i| check(cap + i, ComplianceStatus::Violation)))
        .collect();
    let snapshot = ComplianceSnapshot {
        timestamp: "2026-09-25T00:00:00Z".into(),
        machine: MachineInfo {
            hostname: "ws-1".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
        },
        profile: "default".into(),
        sources: vec![],
        summary: compute_summary(&checks),
        checks,
    };

    let report = CheckinCompliance::from_snapshot(&snapshot);
    assert_eq!(report.checks.len(), cap);
    assert_eq!((report.warning, report.violation), (cap, 2));
    assert!(
        report.checks[..2]
            .iter()
            .all(|c| c.status == ComplianceStatus::Violation),
        "the violations are listed ahead of the warnings the cap cuts"
    );
}

#[test]
fn report_drift_sends_drift_details() {
    let mut server = mockito::Server::new();
    let mock = server
        .mock("POST", "/api/v1/devices/dev-1/drift")
        .match_header("authorization", "Bearer key-1")
        .with_status(200)
        .with_body("{}")
        .create();

    let client = ServerClient::new(&server.url(), Some("key-1"), "dev-1");
    let printer = test_printer();
    let drift = SystemDrift {
        key: "some.key".into(),
        expected: "foo".into(),
        actual: "bar".into(),
    };
    let result = client.report_drift(&[("sysctl", &drift)], &printer);
    assert!(result.is_ok());
    mock.assert();
}

/// Two configurators declaring the same key reach the fleet as two rows.
///
/// The DriftAlert CRD merges `driftDetails` by `field`
/// (`x-kubernetes-list-map-keys: [field]`), so a payload naming both rows
/// `default.exists` loses one of them server-side and the fleet reads a device
/// as half as drifted as it is. The configurator each drift came from is the
/// only thing that tells them apart, so it survives the walk and qualifies the
/// wire field through `reconciler::system_resource_key`.
#[test]
fn two_configurators_sharing_a_key_reach_the_fleet_as_two_rows() {
    use crate::compliance::{SystemDiff, SystemDiffOutcome, system_drifts};

    let shared_key = |expected: &str, actual: &str| SystemDrift {
        key: "default.exists".into(),
        expected: expected.into(),
        actual: actual.into(),
    };
    let diffs = [
        SystemDiff {
            configurator: "sshKeys".into(),
            outcome: SystemDiffOutcome::Drifts(vec![shared_key("present", "missing")]),
            modules: Default::default(),
        },
        SystemDiff {
            configurator: "certificates".into(),
            outcome: SystemDiffOutcome::Drifts(vec![shared_key("trusted", "absent")]),
            modules: Default::default(),
        },
    ];
    let rows = system_drifts(&diffs);

    let mut server = mockito::Server::new();
    let mock = server
        .mock("POST", "/api/v1/devices/dev-1/drift")
        .match_body(mockito::Matcher::JsonString(
            serde_json::json!({
                "details": [
                    {
                        "field": "sshKeys.default.exists",
                        "expected": "present",
                        "actual": "missing",
                    },
                    {
                        "field": "certificates.default.exists",
                        "expected": "trusted",
                        "actual": "absent",
                    },
                ]
            })
            .to_string(),
        ))
        .with_status(200)
        .with_body("{}")
        .create();

    let client = ServerClient::new(&server.url(), Some("key"), "dev-1");
    let result = client.report_drift(&rows, &test_printer());
    mock.assert();
    result.unwrap();
}

#[test]
fn enroll_sends_bootstrap_token() {
    let mut server = mockito::Server::new();
    let mock = server
        .mock("POST", "/api/v1/enroll")
        .with_status(200)
        .with_body(
            r#"{"status":"enrolled","deviceId":"new-dev","apiKey":"new-key","username":"user1"}"#,
        )
        .create();

    let client = ServerClient::new(&server.url(), None, "dev-1");
    let printer = test_printer();
    let result = client.enroll("bootstrap-token-123", &printer);
    assert!(result.is_ok());
    let resp = result.unwrap();
    assert_eq!(resp.device_id, "new-dev");
    assert_eq!(resp.api_key, "new-key");
    assert_eq!(resp.username, "user1");
    mock.assert();
}

#[test]
fn request_challenge_sends_username() {
    let mut server = mockito::Server::new();
    let mock = server
        .mock("POST", "/api/v1/enroll/challenge")
        .with_status(200)
        .with_body(
            r#"{"challengeId":"ch-1","nonce":"sign-this","expiresAt":"2026-01-01T00:00:00Z"}"#,
        )
        .create();

    let client = ServerClient::new(&server.url(), None, "dev-1");
    let printer = test_printer();
    let result = client.request_challenge("testuser", &printer);
    assert!(result.is_ok());
    let resp = result.unwrap();
    assert_eq!(resp.challenge_id, "ch-1");
    assert_eq!(resp.nonce, "sign-this");
    mock.assert();
}

#[test]
fn submit_verification_returns_enroll_response() {
    let mut server = mockito::Server::new();
    let mock = server
            .mock("POST", "/api/v1/enroll/verify")
            .with_status(200)
            .with_body(
                r#"{"status":"verified","deviceId":"verified-dev","apiKey":"verified-key","username":"user1"}"#,
            )
            .create();

    let client = ServerClient::new(&server.url(), None, "dev-1");
    let printer = test_printer();
    let result = client.submit_verification("ch-1", "sig-data", "ssh-ed25519", &printer);
    assert!(result.is_ok());
    let resp = result.unwrap();
    assert_eq!(resp.device_id, "verified-dev");
    assert_eq!(resp.api_key, "verified-key");
    mock.assert();
}

#[test]
fn enroll_info_returns_enrollment_details() {
    let mut server = mockito::Server::new();
    let mock = server
        .mock("GET", "/api/v1/enroll/info")
        .with_status(200)
        .with_body(r#"{"method":"key"}"#)
        .create();

    let client = ServerClient::new(&server.url(), None, "dev-1");
    let result = client.enroll_info();
    assert!(result.is_ok());
    let resp = result.unwrap();
    assert_eq!(resp.method, "key");
    mock.assert();
}

#[test]
fn checkin_server_error_returns_error() {
    let mut server = mockito::Server::new();
    let mock = server
        .mock("POST", "/api/v1/checkin")
        .with_status(500)
        .with_body("internal error")
        .expect_at_least(2)
        .create();

    let client = ServerClient::new(&server.url(), Some("key"), "dev-1");
    let printer = test_printer();
    let result = client.checkin(identity_facts("hash"), &printer);
    assert!(result.is_err());
    mock.assert();
}

#[test]
fn checkin_client_error_does_not_retry() {
    let mut server = mockito::Server::new();
    let mock = server
        .mock("POST", "/api/v1/checkin")
        .with_status(401)
        .with_body("unauthorized")
        .expect(1)
        .create();

    let client = ServerClient::new(&server.url(), Some("bad-key"), "dev-1");
    let printer = test_printer();
    let result = client.checkin(identity_facts("hash"), &printer);
    assert!(result.is_err());
    mock.assert();
}

#[test]
fn report_drift_empty_drifts_is_noop() {
    // With no mock server set up, an empty drifts list should return Ok(())
    // immediately without making any HTTP request
    let client = ServerClient::new("http://127.0.0.1:1", None, "dev-1");
    let printer = test_printer();
    let result = client.report_drift(&[], &printer);
    assert!(result.is_ok(), "empty drifts should short-circuit to Ok");
}

#[test]
fn report_drift_multiple_drifts() {
    let mut server = mockito::Server::new();
    let mock = server
        .mock("POST", "/api/v1/devices/dev-1/drift")
        .with_status(200)
        .with_body("{}")
        .create();

    let client = ServerClient::new(&server.url(), Some("key"), "dev-1");
    let printer = test_printer();
    let drifts = [
        SystemDrift {
            key: "net.ipv4.ip_forward".into(),
            expected: "1".into(),
            actual: "0".into(),
        },
        SystemDrift {
            key: "vm.swappiness".into(),
            expected: "10".into(),
            actual: "60".into(),
        },
    ];
    let rows: Vec<(&str, &SystemDrift)> = drifts.iter().map(|d| ("sysctl", d)).collect();
    let result = client.report_drift(&rows, &printer);
    assert!(result.is_ok());
    mock.assert();
}

#[test]
fn enroll_info_connection_refused() {
    // Connect to a port that isn't listening
    let client = ServerClient::new("http://127.0.0.1:1", None, "dev-1");
    let result = client.enroll_info();
    assert!(result.is_err());
    let err_msg = format!("{}", result.unwrap_err());
    assert!(
        err_msg.contains("failed to query enrollment info"),
        "unexpected error: {}",
        err_msg
    );
}

#[test]
fn enroll_info_invalid_json_response() {
    let mut server = mockito::Server::new();
    let mock = server
        .mock("GET", "/api/v1/enroll/info")
        .with_status(200)
        .with_body("not valid json")
        .create();

    let client = ServerClient::new(&server.url(), None, "dev-1");
    let result = client.enroll_info();
    assert!(result.is_err());
    let err_msg = format!("{}", result.unwrap_err());
    assert!(
        err_msg.contains("invalid enrollment info response"),
        "unexpected error: {}",
        err_msg
    );
    mock.assert();
}

#[test]
fn checkin_invalid_json_response() {
    let mut server = mockito::Server::new();
    let mock = server
        .mock("POST", "/api/v1/checkin")
        .with_status(200)
        .with_body("not json at all")
        .create();

    let client = ServerClient::new(&server.url(), Some("key"), "dev-1");
    let printer = test_printer();
    let result = client.checkin(identity_facts("hash"), &printer);
    assert!(result.is_err());
    let err_msg = format!("{}", result.unwrap_err());
    assert!(
        err_msg.contains("invalid checkin response"),
        "unexpected error: {}",
        err_msg
    );
    mock.assert();
}

#[test]
fn enroll_invalid_json_response() {
    let mut server = mockito::Server::new();
    let mock = server
        .mock("POST", "/api/v1/enroll")
        .with_status(200)
        .with_body("bad json")
        .create();

    let client = ServerClient::new(&server.url(), None, "dev-1");
    let printer = test_printer();
    let result = client.enroll("token", &printer);
    assert!(result.is_err());
    let err_msg = format!("{}", result.unwrap_err());
    assert!(
        err_msg.contains("invalid enrollment response"),
        "unexpected error: {}",
        err_msg
    );
    mock.assert();
}

#[test]
fn request_challenge_invalid_json_response() {
    let mut server = mockito::Server::new();
    let mock = server
        .mock("POST", "/api/v1/enroll/challenge")
        .with_status(200)
        .with_body("bad json")
        .create();

    let client = ServerClient::new(&server.url(), None, "dev-1");
    let printer = test_printer();
    let result = client.request_challenge("user", &printer);
    assert!(result.is_err());
    let err_msg = format!("{}", result.unwrap_err());
    assert!(
        err_msg.contains("invalid challenge response"),
        "unexpected error: {}",
        err_msg
    );
    mock.assert();
}

#[test]
fn submit_verification_invalid_json_response() {
    let mut server = mockito::Server::new();
    let mock = server
        .mock("POST", "/api/v1/enroll/verify")
        .with_status(200)
        .with_body("not json")
        .create();

    let client = ServerClient::new(&server.url(), None, "dev-1");
    let printer = test_printer();
    let result = client.submit_verification("ch-1", "sig", "ssh-ed25519", &printer);
    assert!(result.is_err());
    let err_msg = format!("{}", result.unwrap_err());
    assert!(
        err_msg.contains("invalid verification response"),
        "unexpected error: {}",
        err_msg
    );
    mock.assert();
}

#[test]
fn report_drift_connection_refused() {
    let client = ServerClient::new("http://127.0.0.1:1", Some("key"), "dev-1");
    let printer = test_printer();
    let drift = SystemDrift {
        key: "test.key".into(),
        expected: "a".into(),
        actual: "b".into(),
    };
    let result = client.report_drift(&[("sysctl", &drift)], &printer);
    assert!(result.is_err());
    let err_msg = format!("{}", result.unwrap_err());
    assert!(
        err_msg.contains("drift report failed"),
        "unexpected error: {}",
        err_msg
    );
}

#[test]
fn enroll_connection_refused() {
    let client = ServerClient::new("http://127.0.0.1:1", None, "dev-1");
    let printer = test_printer();
    let result = client.enroll("bootstrap-token", &printer);
    assert!(result.is_err());
    let err_msg = format!("{}", result.unwrap_err());
    assert!(
        err_msg.contains("enrollment failed"),
        "unexpected error: {err_msg}"
    );
}

#[test]
fn request_challenge_connection_refused() {
    let client = ServerClient::new("http://127.0.0.1:1", None, "dev-1");
    let printer = test_printer();
    let result = client.request_challenge("alice", &printer);
    assert!(result.is_err());
    let err_msg = format!("{}", result.unwrap_err());
    assert!(
        err_msg.contains("challenge request failed"),
        "unexpected error: {err_msg}"
    );
}

#[test]
fn checkin_connection_refused() {
    let client = ServerClient::new("http://127.0.0.1:1", Some("key"), "dev-1");
    let printer = test_printer();
    let result = client.checkin(identity_facts("hash"), &printer);
    assert!(result.is_err());
    let err_msg = format!("{}", result.unwrap_err());
    assert!(
        err_msg.contains("checkin failed"),
        "unexpected error: {err_msg}"
    );
}

#[test]
fn submit_verification_connection_refused() {
    // Drives the post_with_retry failure → map_err arm in submit_verification.
    let client = ServerClient::new("http://127.0.0.1:1", None, "dev-1");
    let printer = test_printer();
    let result = client.submit_verification("ch-1", "sig", "ssh-ed25519", &printer);
    assert!(result.is_err());
    let err_msg = format!("{}", result.unwrap_err());
    assert!(
        err_msg.contains("enrollment verification failed"),
        "unexpected error: {err_msg}"
    );
}

#[test]
fn enroll_returns_err_on_500_response() {
    let mut server = mockito::Server::new();
    let _mock = server
        .mock("POST", "/api/v1/enroll")
        .with_status(500)
        .with_body(r#"{"error":"server-error"}"#)
        .expect_at_least(1)
        .create();
    let client = ServerClient::new(&server.url(), None, "dev-1");
    let printer = test_printer();
    let result = client.enroll("token", &printer);
    assert!(result.is_err());
}

#[test]
fn request_challenge_returns_err_on_500_response() {
    let mut server = mockito::Server::new();
    let _mock = server
        .mock("POST", "/api/v1/enroll/challenge")
        .with_status(500)
        .with_body("internal-error")
        .expect_at_least(1)
        .create();
    let client = ServerClient::new(&server.url(), None, "dev-1");
    let printer = test_printer();
    let result = client.request_challenge("alice", &printer);
    assert!(result.is_err());
}

#[test]
fn checkin_with_desired_config_in_response() {
    let mut server = mockito::Server::new();
    let mock = server
        .mock("POST", "/api/v1/checkin")
        .with_status(200)
        .with_body(r#"{"status":"ok","configChanged":true,"desiredConfig":{"packages":["git"]}}"#)
        .create();

    let client = ServerClient::new(&server.url(), Some("key"), "dev-1");
    let printer = test_printer();
    let result = client.checkin(identity_facts("hash"), &printer).unwrap();
    assert!(result.config_changed);
    assert!(result.desired_config.is_some());
    mock.assert();
}

#[test]
fn credential_team_field_optional() {
    let cred = DeviceCredential {
        server_url: "https://example.com".into(),
        device_id: "d1".into(),
        api_key: "key".into(),
        username: "user".into(),
        team: None,
        enrolled_at: "2026-01-01T00:00:00Z".into(),
    };
    let json = serde_json::to_string(&cred).unwrap();
    let loaded: DeviceCredential = serde_json::from_str(&json).unwrap();
    assert!(loaded.team.is_none());
}

#[test]
fn credential_round_trip_with_team() {
    let cred = DeviceCredential {
        server_url: "https://example.com".into(),
        device_id: "d1".into(),
        api_key: "key".into(),
        username: "user".into(),
        team: Some("engineering".into()),
        enrolled_at: "2026-04-01T00:00:00Z".into(),
    };
    let json = serde_json::to_string_pretty(&cred).unwrap();
    let loaded: DeviceCredential = serde_json::from_str(&json).unwrap();
    assert_eq!(loaded.team.as_deref(), Some("engineering"));
    assert_eq!(loaded.enrolled_at, "2026-04-01T00:00:00Z");
}

#[test]
fn server_client_new_without_api_key() {
    let client = ServerClient::new("http://localhost:8080", None, "node-1");
    assert!(client.api_key.is_none());
    assert_eq!(client.device_id, "node-1");
}

#[test]
fn server_client_new_with_api_key() {
    let client = ServerClient::new("http://localhost:8080", Some("secret"), "node-2");
    assert_eq!(client.api_key.as_deref(), Some("secret"));
    assert_eq!(client.device_id, "node-2");
}

#[test]
fn enroll_response_optional_fields() {
    let json = r#"{"status":"enrolled","deviceId":"dev-1","apiKey":"key-1","username":"user1","team":"ops","desiredConfig":{"foo":"bar"}}"#;
    let resp: EnrollResponse = serde_json::from_str(json).unwrap();
    assert_eq!(resp.team.as_deref(), Some("ops"));
    assert!(resp.desired_config.is_some());
}

#[test]
fn enroll_response_minimal() {
    let json = r#"{"status":"enrolled","deviceId":"dev-1","apiKey":"key-1","username":"user1"}"#;
    let resp: EnrollResponse = serde_json::from_str(json).unwrap();
    assert!(resp.team.is_none());
    assert!(resp.desired_config.is_none());
}

#[test]
fn checkin_no_api_key_omits_auth_header() {
    let mut server = mockito::Server::new();
    let mock = server
        .mock("POST", "/api/v1/checkin")
        .match_header("authorization", mockito::Matcher::Missing)
        .with_status(200)
        .with_body(r#"{"status":"ok","configChanged":false}"#)
        .create();

    let client = ServerClient::new(&server.url(), None, "dev-1");
    let printer = test_printer();
    let result = client.checkin(identity_facts("hash"), &printer);
    assert!(result.is_ok());
    mock.assert();
}

#[test]
fn is_loopback_host_ipv6_bracketed() {
    assert!(is_loopback_host("[::1]:8080/api"));
    assert!(is_loopback_host("[::1]/path"));
    assert!(!is_loopback_host("[fe80::1]:8080"));
}

#[test]
fn is_loopback_host_reads_the_host_after_the_userinfo() {
    for remote in [
        "127.0.0.1@host",
        "localhost:pw@host/x",
        "u:p@host?@127.0.0.1",
        "127.example.test",
    ] {
        assert!(!is_loopback_host(remote), "{remote}");
    }
    for local in [
        "u:p@localhost/x",
        "u:p@127.0.0.1:3000",
        "u:p@[::1]:8080/x@y",
        "localhost:3000/a@b",
    ] {
        assert!(is_loopback_host(local), "{local}");
    }
}

#[test]
fn is_loopback_host_127_subnet() {
    assert!(is_loopback_host("127.0.0.1:3000"));
    assert!(is_loopback_host("127.99.0.1:3000"));
    assert!(!is_loopback_host("128.0.0.1:3000"));
}

#[test]
fn plaintext_http_non_loopback_does_not_panic() {
    let _client = ServerClient::new("http://remote.example.com:8080", Some("key"), "dev-1");
}

#[test]
fn save_credential_writes_file_with_restricted_perms() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("device-credential.json");

    let cred = DeviceCredential {
        server_url: "https://example.com".into(),
        device_id: "d1".into(),
        api_key: "secret-key".into(),
        username: "user".into(),
        team: None,
        enrolled_at: "2026-01-01T00:00:00Z".into(),
    };

    let json = serde_json::to_string_pretty(&cred).unwrap();
    std::fs::create_dir_all(dir.path()).unwrap();
    crate::atomic_write_private(&path, json.as_bytes()).unwrap();
    assert!(crate::test_helpers::only_its_owner_reads(&path));

    let loaded: DeviceCredential =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(loaded.api_key, "secret-key");
}

#[test]
fn save_credential_real_path_roundtrips_through_state_dir() {
    // Exercises the production `save_credential` + `load_credential` +
    // `credential_path` functions by redirecting the state dir to a temp dir via
    // CFGD_STATE_DIR (no real HOME or state dir touched). `#[serial]` because
    // the env var is process-global.

    let dir = tempfile::tempdir().unwrap();
    let _guard = crate::with_test_dir_env(
        crate::CFGD_STATE_DIR_ENV,
        Some(dir.path().to_str().unwrap()),
    );

    let cred = DeviceCredential {
        server_url: "https://cfgd.example.com".into(),
        device_id: "real-dev".into(),
        api_key: "cfgd_dev_realkey".into(),
        username: "realuser".into(),
        team: Some("platform".into()),
        enrolled_at: "2026-06-13T00:00:00Z".into(),
    };

    let written = save_credential(&cred).expect("save_credential must succeed");
    assert_eq!(written, dir.path().join(DEVICE_CREDENTIAL_FILENAME));
    assert!(written.exists(), "credential file must exist on disk");

    assert!(crate::test_helpers::only_its_owner_reads(&written));

    let loaded = load_credential()
        .expect("load_credential must succeed")
        .expect("a credential must be present after save");
    assert_eq!(loaded.device_id, "real-dev");
    assert_eq!(loaded.api_key, "cfgd_dev_realkey");
    assert_eq!(loaded.username, "realuser");
    assert_eq!(loaded.team.as_deref(), Some("platform"));
    assert_eq!(loaded.enrolled_at, "2026-06-13T00:00:00Z");
}

#[test]
fn load_credential_returns_none_when_absent_in_state_dir() {
    // Real `load_credential` path with an empty state dir → Ok(None).

    let dir = tempfile::tempdir().unwrap();
    let _guard = crate::with_test_dir_env(
        crate::CFGD_STATE_DIR_ENV,
        Some(dir.path().to_str().unwrap()),
    );

    let loaded = load_credential().expect("load_credential must not error on empty dir");
    assert!(loaded.is_none(), "no credential should be present");
}

// ===========================================================================
// Streaming → buffered Doc bridge snapshots for server_client
// ===========================================================================
//
// `ServerClient::{checkin,report_drift}` emit a single streaming `status_simple`
// line on the supplied `&output::Printer`. Callers (e.g. `cli::checkin`)
// then emit a buffered `Doc` on the same printer. The renderer must produce
// exactly one blank line between the last streaming line and the buffered
// Doc's first visible line. These snapshots lock the human shape of that
// seam for the two server_client surfaces.

#[cfg(unix)]
mod bridge {
    use super::*;
    use crate::output::test_capture::{assert_snapshot_at, strip_ansi};
    use crate::output::{Doc, Printer, Role};

    fn snapshot_dir() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/server_client/snapshots")
    }

    fn assert_snapshot(name: &str, actual: &str) {
        assert_snapshot_at(&snapshot_dir(), name, actual);
    }

    /// Payload shape for buffered summary Docs in the snapshots — kept local
    /// because cfgd-core can't depend on `cfgd`'s `cli::checkin::CheckinOutput`.
    /// `with_data` doesn't contribute to the human render the snapshot locks.
    #[derive(serde::Serialize)]
    struct CheckinSummary {
        server_status: String,
        config_changed: bool,
    }

    #[derive(serde::Serialize)]
    struct DriftSummary {
        drift_count: usize,
    }

    #[test]
    fn snapshot_checkin_clean() {
        let mut server = mockito::Server::new();
        let _m = server
            .mock("POST", "/api/v1/checkin")
            .with_status(200)
            .with_body(r#"{"status":"ok","configChanged":false}"#)
            .create();

        let client = ServerClient::new(&server.url(), Some("key"), "dev-1");
        let (printer, cap) = Printer::for_test_doc();
        let resp = client.checkin(identity_facts("hash123"), &printer).unwrap();

        let summary = CheckinSummary {
            server_status: resp.status.clone(),
            config_changed: resp.config_changed,
        };
        let doc = Doc::new()
            .status(Role::Ok, format!("server status: {}", resp.status))
            .with_data(&summary);
        printer.emit(doc);
        drop(printer);

        let captured = strip_ansi(&cap.human());

        // Bridge invariant: exactly one blank line at the streaming → buffered seam.
        assert!(
            captured.contains("\n\n"),
            "checkin_clean missing blank line at seam:\n{captured}"
        );
        assert!(
            !captured.contains("\n\n\n"),
            "checkin_clean has duplicate blank line:\n{captured}"
        );

        assert_snapshot("checkin_clean.txt", &captured);
    }

    #[test]
    fn snapshot_drift_report() {
        let mut server = mockito::Server::new();
        let _m = server
            .mock("POST", "/api/v1/devices/dev-1/drift")
            .with_status(200)
            .with_body("{}")
            .create();

        let client = ServerClient::new(&server.url(), Some("key"), "dev-1");
        let drifts = [
            SystemDrift {
                key: "net.ipv4.ip_forward".into(),
                expected: "1".into(),
                actual: "0".into(),
            },
            SystemDrift {
                key: "vm.swappiness".into(),
                expected: "10".into(),
                actual: "60".into(),
            },
        ];

        let rows: Vec<(&str, &SystemDrift)> = drifts.iter().map(|d| ("sysctl", d)).collect();
        let (printer, cap) = Printer::for_test_doc();
        client.report_drift(&rows, &printer).unwrap();

        let summary = DriftSummary {
            drift_count: drifts.len(),
        };
        let doc = Doc::new()
            .status(
                Role::Warn,
                format!("Reported {} drifted system settings", drifts.len()),
            )
            .with_data(&summary);
        printer.emit(doc);
        drop(printer);

        let captured = strip_ansi(&cap.human());

        // Bridge invariant: exactly one blank line at the streaming → buffered seam.
        assert!(
            captured.contains("\n\n"),
            "drift_report missing blank line at seam:\n{captured}"
        );
        assert!(
            !captured.contains("\n\n\n"),
            "drift_report has duplicate blank line:\n{captured}"
        );

        assert_snapshot("drift_report.txt", &captured);
    }
}

/// A gateway rationing its enrollment routes answers 429, which means "later",
/// not "never" — a device sharing an egress address with its fleet must be able
/// to wait the quota out instead of failing enrollment outright. It also says
/// WHEN, and the server knows when its own next token lands, so the advised wait
/// is what the device sleeps rather than a ladder guessed on the client.
#[test]
#[serial_test::serial(rate_limited_backoff)]
fn enroll_honours_the_wait_a_rate_limited_gateway_advised() {
    // Pinned two orders of magnitude below the advised second, so the floor
    // asserted at the end can only be met by reading the header.
    let _ladder =
        crate::test_helpers::RateLimitedBackoffGuard::pinned(std::time::Duration::from_millis(10));

    let mut server = mockito::Server::new();
    let limited = server
        .mock("POST", "/api/v1/enroll")
        .with_status(429)
        .with_header("Retry-After", "1")
        .with_body(r#"{"error":"too many requests; slow down","retry_after_secs":1}"#)
        .expect(1)
        .create();
    let admitted = server
        .mock("POST", "/api/v1/enroll")
        .with_status(200)
        .with_body(
            r#"{"status":"enrolled","deviceId":"new-dev","apiKey":"new-key","username":"user1"}"#,
        )
        .expect(1)
        .create();

    let client = ServerClient::new(&server.url(), None, "dev-1");
    let printer = test_printer();
    let started = std::time::Instant::now();
    let result = client.enroll("bootstrap-token-429", &printer);
    let elapsed = started.elapsed();

    assert!(result.is_ok(), "429 must be retried, got {:?}", result);
    assert!(
        elapsed >= std::time::Duration::from_secs(1),
        "the gateway advised a 1s wait; the client slept {elapsed:?}"
    );
    limited.assert();
    admitted.assert();
}

/// A 429 that advises no wait still moves the client onto the rationed ladder:
/// the transient half-second one would exhaust all three attempts before the
/// quota that refused them has handed back a single token.
#[test]
#[serial_test::serial(rate_limited_backoff)]
fn enroll_waits_on_the_rationed_ladder_when_a_429_advises_nothing() {
    let _ladder =
        crate::test_helpers::RateLimitedBackoffGuard::pinned(std::time::Duration::from_millis(10));

    let mut server = mockito::Server::new();
    let limited = server
        .mock("POST", "/api/v1/enroll")
        .with_status(429)
        .with_body("rate limited")
        .expect(1)
        .create();
    let admitted = server
        .mock("POST", "/api/v1/enroll")
        .with_status(200)
        .with_body(
            r#"{"status":"enrolled","deviceId":"new-dev","apiKey":"new-key","username":"user1"}"#,
        )
        .expect(1)
        .create();

    let client = ServerClient::new(&server.url(), None, "dev-1");
    let printer = test_printer();
    let started = std::time::Instant::now();
    let result = client.enroll("bootstrap-token-429", &printer);
    let elapsed = started.elapsed();

    assert!(result.is_ok(), "429 must be retried, got {:?}", result);
    assert!(
        elapsed < crate::retry::BackoffConfig::DEFAULT_TRANSIENT.initial_backoff,
        "a 429 slept the transient ladder ({elapsed:?}), not the pinned rationed one"
    );
    limited.assert();
    admitted.assert();
}

/// The next step an exhausted ladder closes on describes its LAST refusal: a 429
/// the server errors out of is a server problem, and pointing the reader at the
/// enrollment quota sends them after a limit no longer refusing them.
#[test]
#[serial_test::serial(rate_limited_backoff)]
fn the_rate_limit_next_step_follows_the_refusal_the_ladder_ended_on() {
    let _ladder =
        crate::test_helpers::RateLimitedBackoffGuard::pinned(std::time::Duration::from_millis(10));

    let mut rationing = mockito::Server::new();
    let quota = rationing
        .mock("POST", "/api/v1/enroll")
        .with_status(429)
        .with_body("rate limited")
        .expect(3)
        .create();
    let printer = test_printer();
    let rationed = ServerClient::new(&rationing.url(), None, "dev-1")
        .enroll("bootstrap-token-429", &printer)
        .expect_err("three 429s exhaust the ladder");
    quota.assert();
    assert_eq!(
        rationed.to_string(),
        "io error: device gateway enrollment failed: failed after 3 attempts: rate limited \
         (HTTP 429); \
         the gateway limits enrollment attempts per source address, so retry in a minute or \
         enrol from another address"
    );

    let mut erroring = mockito::Server::new();
    let limited = erroring
        .mock("POST", "/api/v1/enroll")
        .with_status(429)
        .with_body("rate limited")
        .expect(1)
        .create();
    let broken = erroring
        .mock("POST", "/api/v1/enroll")
        .with_status(500)
        .with_body("boom")
        .expect(2)
        .create();
    let server_error = ServerClient::new(&erroring.url(), None, "dev-1")
        .enroll("bootstrap-token-429", &printer)
        .expect_err("a 429 then two 500s exhausts the ladder");
    limited.assert();
    broken.assert();
    assert_eq!(
        server_error.to_string(),
        "io error: device gateway enrollment failed: failed after 3 attempts: server error \
         (HTTP 500)"
    );
}

/// Every form the wait can arrive in, and every form that leaves the client on
/// its own ladder instead.
#[test]
fn an_advised_wait_reads_the_seconds_form_from_the_header_or_the_body() {
    use std::time::Duration;

    assert_eq!(advised_wait(Some("7"), ""), Some(Duration::from_secs(7)));
    assert_eq!(advised_wait(Some(" 7 "), ""), Some(Duration::from_secs(7)));
    assert_eq!(
        advised_wait(
            None,
            r#"{"error":"too many requests","retry_after_secs":9}"#
        ),
        Some(Duration::from_secs(9))
    );
    assert_eq!(advised_wait(Some("99999"), ""), Some(ADVISED_WAIT_CEILING));
    // The header's other legal form is an HTTP-date, and a device's clock is
    // exactly what cannot be trusted to subtract one from.
    assert_eq!(
        advised_wait(Some("Wed, 21 Oct 2015 07:28:00 GMT"), ""),
        None
    );
    assert_eq!(advised_wait(Some("-5"), ""), None);
    assert_eq!(advised_wait(None, "not json"), None);
    assert_eq!(advised_wait(None, ""), None);
}

/// A status code alone says nothing about which field the gateway rejected.
#[test]
fn a_refusal_carries_the_gateways_own_words() {
    assert_eq!(
        refusal_detail(r#"{"error":"unauthorized"}"#),
        "unauthorized"
    );
    assert_eq!(refusal_detail("  plain text  "), "plain text");
    assert_eq!(refusal_detail(""), "");
    assert_eq!(refusal_detail(&"x".repeat(500)).chars().count(), 200);
}

/// The check-in hash digests the effective system map: stable for one desired
/// state, moved by a system setting whether the profile or a module declares
/// it, and left alone by a package change, which the gateway learns from
/// `packageVersions`.
#[test]
fn the_checkin_hash_follows_the_effective_system_map() {
    use crate::config::{CargoSpec, MergedProfile, PackagesSpec};

    let sysctl = |value: &str| {
        crate::config::SystemSettings::from([(
            "sysctl".to_string(),
            serde_yaml::from_str(&format!("net.ipv4.ip_forward: \"{value}\"")).expect("yaml"),
        )])
    };
    let base = MergedProfile {
        system: sysctl("0"),
        ..Default::default()
    };
    let hash = checkin_config_hash(&base, &[]).expect("hash");
    assert_eq!(hash, checkin_config_hash(&base, &[]).expect("hash"));
    assert_eq!(hash.len(), 64);

    let changed = MergedProfile {
        system: sysctl("1"),
        ..Default::default()
    };
    assert_ne!(
        hash,
        checkin_config_hash(&changed, &[]).expect("hash"),
        "a profile's system setting moves the hash"
    );

    let mut module = crate::test_helpers::make_resolved_module("net");
    module.system = sysctl("1");
    assert_ne!(
        hash,
        checkin_config_hash(&base, std::slice::from_ref(&module)).expect("hash"),
        "a module's system setting moves the hash"
    );

    let with_package = MergedProfile {
        packages: PackagesSpec {
            cargo: Some(CargoSpec {
                file: None,
                packages: vec!["bat".into()],
            }),
            ..Default::default()
        },
        ..base.clone()
    };
    assert_eq!(
        hash,
        checkin_config_hash(&with_package, &[]).expect("hash"),
        "a package change moves packageVersions and leaves the hash alone"
    );
}
