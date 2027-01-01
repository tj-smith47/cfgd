use super::*;
use crate::gateway::test_state::test_db;

fn future_expiry() -> String {
    cfgd_core::unix_secs_to_iso8601(cfgd_core::unix_secs_now() + 3600)
}

fn past_expiry() -> String {
    cfgd_core::unix_secs_to_iso8601(cfgd_core::unix_secs_now().saturating_sub(3600))
}

#[tokio::test(flavor = "current_thread")]
async fn register_and_get_device() {
    let (db, _tmp) = test_db();
    let device = db
        .register_device("dev-1", "workstation-1", "linux", "x86_64", "abc123", None)
        .await
        .expect("register failed");
    assert_eq!(device.id, "dev-1");
    assert_eq!(device.hostname, "workstation-1");
    assert_eq!(device.status, DeviceStatus::Healthy);
    assert!(device.desired_config.is_none());

    let fetched = db.get_device("dev-1").await.expect("get failed");
    assert_eq!(fetched.hostname, "workstation-1");
}

#[tokio::test(flavor = "current_thread")]
async fn list_devices_empty() {
    let (db, _tmp) = test_db();
    let devices = db.list_devices().await.expect("list failed");
    assert!(devices.is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn update_checkin() {
    let (db, _tmp) = test_db();
    db.register_device("dev-1", "ws-1", "linux", "x86_64", "hash1", None)
        .await
        .expect("register failed");
    db.update_checkin("dev-1", "hash2", None)
        .await
        .expect("update failed");
    let device = db.get_device("dev-1").await.expect("get failed");
    assert_eq!(device.config_hash, "hash2");
}

#[tokio::test(flavor = "current_thread")]
async fn update_checkin_not_found() {
    let (db, _tmp) = test_db();
    let result = db.update_checkin("nonexistent", "hash", None).await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, GatewayError::NotFound(_)),
        "expected NotFound, got: {err}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn drift_events() {
    let (db, _tmp) = test_db();
    db.register_device("dev-1", "ws-1", "linux", "x86_64", "hash1", None)
        .await
        .expect("register failed");
    let event = db
        .record_drift_event("dev-1", "package vim drifted")
        .await
        .expect("record failed");
    assert_eq!(event.device_id, "dev-1");

    let device = db.get_device("dev-1").await.expect("get failed");
    assert_eq!(device.status, DeviceStatus::Drifted);

    let events = db.list_drift_events("dev-1").await.expect("list failed");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].details, "package vim drifted");
}

#[tokio::test(flavor = "current_thread")]
async fn drift_event_for_nonexistent_device() {
    let (db, _tmp) = test_db();
    let result = db.record_drift_event("nonexistent", "details").await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, GatewayError::NotFound(_)),
        "expected NotFound, got: {err}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn register_device_upsert() {
    let (db, _tmp) = test_db();
    db.register_device("dev-1", "ws-1", "linux", "x86_64", "hash1", None)
        .await
        .expect("first register");
    let device = db
        .register_device("dev-1", "ws-1-renamed", "linux", "x86_64", "hash2", None)
        .await
        .expect("second register");
    assert_eq!(device.hostname, "ws-1-renamed");
    assert_eq!(device.config_hash, "hash2");

    let all = db.list_devices().await.expect("list");
    assert_eq!(all.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn set_and_get_device_config() {
    let (db, _tmp) = test_db();
    db.register_device("dev-1", "ws-1", "linux", "x86_64", "hash1", None)
        .await
        .expect("register failed");

    let config = serde_json::json!({"packages": ["vim", "git"]});
    db.set_device_config("dev-1", &config)
        .await
        .expect("set config failed");

    let device = db.get_device("dev-1").await.expect("get failed");
    assert_eq!(device.desired_config, Some(config));
}

#[tokio::test(flavor = "current_thread")]
async fn push_advances_generation_even_for_identical_config() {
    let (db, _tmp) = test_db();
    let device = db
        .register_device("dev-gen", "ws-gen", "linux", "x86_64", "hash1", None)
        .await
        .expect("register failed");
    // Registration is not a push: generation starts at 0, never pushed.
    assert_eq!(device.generation, 0, "fresh device starts at generation 0");
    assert!(
        device.last_pushed_at.is_none(),
        "fresh device has no last_pushed_at"
    );

    let config = serde_json::json!({"packages": ["vim", "git"]});
    db.set_device_config("dev-gen", &config)
        .await
        .expect("first push failed");
    let after_first = db.get_device("dev-gen").await.expect("get failed");
    assert_eq!(after_first.generation, 1, "first push -> generation 1");
    let first_pushed_at = after_first
        .last_pushed_at
        .clone()
        .expect("first push sets last_pushed_at");
    let hash_after_first = after_first.config_hash.clone();

    // Re-push the IDENTICAL config: generation must still advance and the
    // push must remain observable even though the config (and thus the
    // device's config_hash) is byte-identical.
    db.set_device_config("dev-gen", &config)
        .await
        .expect("identical re-push failed");
    let after_second = db.get_device("dev-gen").await.expect("get failed");
    assert_eq!(
        after_second.generation, 2,
        "identical re-push -> generation 2 (core observability assertion)"
    );
    assert!(
        after_second.last_pushed_at.is_some(),
        "identical re-push keeps last_pushed_at set"
    );
    assert!(
        after_second.last_pushed_at.as_deref() >= Some(first_pushed_at.as_str()),
        "last_pushed_at must not regress on re-push"
    );
    assert_eq!(
        after_second.config_hash, hash_after_first,
        "config_hash must be unchanged by an identical re-push"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn generation_and_last_pushed_at_surface_on_list() {
    let (db, _tmp) = test_db();
    db.register_device("dev-list", "ws-list", "linux", "x86_64", "hash1", None)
        .await
        .expect("register failed");
    db.set_device_config("dev-list", &serde_json::json!({"a": 1}))
        .await
        .expect("push failed");

    let devices = db.list_devices().await.expect("list failed");
    let d = devices
        .iter()
        .find(|d| d.id == "dev-list")
        .expect("device present in list");
    assert_eq!(d.generation, 1);
    assert!(d.last_pushed_at.is_some());
}

#[tokio::test(flavor = "current_thread")]
async fn set_config_not_found() {
    let (db, _tmp) = test_db();
    let config = serde_json::json!({"packages": []});
    let result = db.set_device_config("nonexistent", &config).await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, GatewayError::NotFound(_)),
        "expected NotFound, got: {err}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn record_and_list_checkin_events() {
    let (db, _tmp) = test_db();
    db.register_device("dev-1", "ws-1", "linux", "x86_64", "hash1", None)
        .await
        .expect("register failed");

    let event = db
        .record_checkin("dev-1", "hash1", false)
        .await
        .expect("record checkin failed");
    assert_eq!(event.device_id, "dev-1");
    assert!(!event.config_changed);

    db.record_checkin("dev-1", "hash2", true)
        .await
        .expect("record checkin 2 failed");

    let events = db
        .list_checkin_events("dev-1")
        .await
        .expect("list checkin events failed");
    assert_eq!(events.len(), 2);
    let changed_count = events.iter().filter(|e| e.config_changed).count();
    assert_eq!(changed_count, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn list_checkin_events_nonexistent_device() {
    let (db, _tmp) = test_db();
    let result = db.list_checkin_events("nonexistent").await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, GatewayError::NotFound(_)),
        "expected NotFound, got: {err}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn fleet_events_combined() {
    let (db, _tmp) = test_db();
    db.register_device("dev-1", "ws-1", "linux", "x86_64", "hash1", None)
        .await
        .expect("register failed");

    db.record_checkin("dev-1", "hash1", false)
        .await
        .expect("checkin failed");
    db.record_drift_event(
        "dev-1",
        r#"[{"field":"net.ipv4.ip_forward","expected":"1","actual":"0"}]"#,
    )
    .await
    .expect("drift failed");
    db.record_checkin("dev-1", "hash2", true)
        .await
        .expect("checkin 2 failed");

    let events = db
        .list_fleet_events(100)
        .await
        .expect("list fleet events failed");
    assert_eq!(events.len(), 3);

    let types: Vec<&str> = events.iter().map(|e| e.event_type.as_str()).collect();
    assert!(types.contains(&"drift"));
    assert!(types.contains(&"checkin") || types.contains(&"config-changed"));
}

#[tokio::test(flavor = "current_thread")]
async fn fleet_events_empty() {
    let (db, _tmp) = test_db();
    let events = db
        .list_fleet_events(100)
        .await
        .expect("list fleet events failed");
    assert!(events.is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn force_reconcile() {
    let (db, _tmp) = test_db();
    db.register_device("dev-1", "ws-1", "linux", "x86_64", "hash1", None)
        .await
        .expect("register failed");

    db.set_force_reconcile("dev-1")
        .await
        .expect("force reconcile failed");

    let device = db.get_device("dev-1").await.expect("get failed");
    assert_eq!(device.status, DeviceStatus::PendingReconcile);
}

#[tokio::test(flavor = "current_thread")]
async fn force_reconcile_not_found() {
    let (db, _tmp) = test_db();
    let result = db.set_force_reconcile("nonexistent").await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, GatewayError::NotFound(_)),
        "expected NotFound, got: {err}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn compliance_summary_stored_on_register() {
    let (db, _tmp) = test_db();
    let summary = crate::crds::DeviceCompliance {
        compliant: 5,
        warning: 1,
        violation: 0,
        checks: vec![crate::crds::DeviceComplianceCheck {
            category: "watchPath".to_string(),
            name: "/etc/cfgd/watched".to_string(),
            status: crate::crds::DeviceComplianceStatus::Warning,
            detail: Some("path does not exist".to_string()),
        }],
    };
    let device = db
        .register_device("dev-c", "ws-c", "linux", "x86_64", "hash1", Some(&summary))
        .await
        .expect("register failed");
    assert_eq!(device.compliance_summary, Some(summary));
}

#[tokio::test(flavor = "current_thread")]
async fn compliance_summary_stored_on_checkin_update() {
    let (db, _tmp) = test_db();
    db.register_device("dev-c2", "ws-c2", "linux", "x86_64", "hash1", None)
        .await
        .expect("register failed");

    let summary = crate::crds::DeviceCompliance {
        compliant: 10,
        warning: 0,
        violation: 2,
        checks: vec![],
    };
    db.update_checkin("dev-c2", "hash2", Some(&summary))
        .await
        .expect("update failed");

    let device = db.get_device("dev-c2").await.expect("get failed");
    assert_eq!(device.config_hash, "hash2");
    assert_eq!(device.compliance_summary, Some(summary));
}

/// A check-in carrying no report keeps the one the device sent before, on the
/// update path and on a re-registration alike: a daemon restarted since its
/// last compliance tick has nothing to send, and the fleet still shows what
/// it last knew.
#[tokio::test(flavor = "current_thread")]
async fn a_checkin_without_compliance_keeps_the_last_report() {
    let (db, _tmp) = test_db();
    let summary = crate::crds::DeviceCompliance {
        compliant: 4,
        warning: 0,
        violation: 1,
        checks: vec![],
    };
    db.register_device("dev-k", "ws-k", "linux", "x86_64", "hash1", Some(&summary))
        .await
        .expect("register failed");

    db.update_checkin("dev-k", "hash2", None)
        .await
        .expect("update failed");
    let device = db.get_device("dev-k").await.expect("get failed");
    assert_eq!(device.config_hash, "hash2");
    assert_eq!(device.compliance_summary.as_ref(), Some(&summary));

    let device = db
        .register_device("dev-k", "ws-k", "linux", "x86_64", "hash3", None)
        .await
        .expect("re-register failed");
    assert_eq!(device.compliance_summary, Some(summary));
}

#[tokio::test(flavor = "current_thread")]
async fn compliance_summary_null_when_not_provided() {
    let (db, _tmp) = test_db();
    let device = db
        .register_device("dev-c3", "ws-c3", "linux", "x86_64", "hash1", None)
        .await
        .expect("register failed");
    assert!(device.compliance_summary.is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn create_and_consume_bootstrap_token() {
    let (db, _tmp) = test_db();
    let expires_at = future_expiry();

    let token = db
        .create_bootstrap_token("hash123", "jdoe", Some("acme"), &expires_at)
        .await
        .expect("create failed");
    assert_eq!(token.username, "jdoe");
    assert_eq!(token.team.as_deref(), Some("acme"));
    assert!(token.used_at.is_none());

    let consumed = db
        .validate_and_consume_bootstrap_token("hash123", "dev-1")
        .await
        .expect("validate_and_consume failed");
    assert_eq!(consumed.username, "jdoe");
    assert!(consumed.used_at.is_some());
    assert_eq!(consumed.used_by_device.as_deref(), Some("dev-1"));
}

#[tokio::test(flavor = "current_thread")]
async fn consume_expired_token_fails() {
    let (db, _tmp) = test_db();
    let expires_at = past_expiry();

    db.create_bootstrap_token("hash_expired", "jdoe", None, &expires_at)
        .await
        .expect("create failed");

    let result = db
        .validate_and_consume_bootstrap_token("hash_expired", "dev-1")
        .await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, GatewayError::InvalidRequest(_)),
        "expected InvalidRequest, got: {err}"
    );
    assert!(
        err.to_string().contains("expired"),
        "expected 'expired' in message, got: {err}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn consume_used_token_fails() {
    let (db, _tmp) = test_db();
    let expires_at = future_expiry();

    db.create_bootstrap_token("hash_used", "jdoe", None, &expires_at)
        .await
        .expect("create failed");
    db.validate_and_consume_bootstrap_token("hash_used", "dev-1")
        .await
        .expect("first consume succeeded");

    let result = db
        .validate_and_consume_bootstrap_token("hash_used", "dev-2")
        .await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, GatewayError::InvalidRequest(_)),
        "expected InvalidRequest, got: {err}"
    );
    assert!(
        err.to_string().contains("already been used"),
        "expected 'already been used' in message, got: {err}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn consume_nonexistent_token_fails() {
    let (db, _tmp) = test_db();
    let result = db
        .validate_and_consume_bootstrap_token("no_such_hash", "dev-1")
        .await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, GatewayError::Unauthorized),
        "expected Unauthorized, got: {err}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn list_bootstrap_tokens() {
    let (db, _tmp) = test_db();
    let expires_at = future_expiry();

    db.create_bootstrap_token("h1", "user1", None, &expires_at)
        .await
        .expect("create 1 failed");
    db.create_bootstrap_token("h2", "user2", Some("team"), &expires_at)
        .await
        .expect("create 2 failed");

    let tokens = db.list_bootstrap_tokens().await.expect("list failed");
    assert_eq!(tokens.len(), 2);
}

#[tokio::test(flavor = "current_thread")]
async fn delete_bootstrap_token() {
    let (db, _tmp) = test_db();
    let expires_at = future_expiry();

    let token = db
        .create_bootstrap_token("h_del", "jdoe", None, &expires_at)
        .await
        .expect("create failed");

    db.delete_bootstrap_token(&token.id)
        .await
        .expect("delete failed");

    let tokens = db.list_bootstrap_tokens().await.expect("list failed");
    assert!(tokens.is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn delete_nonexistent_token_fails() {
    let (db, _tmp) = test_db();
    let result = db.delete_bootstrap_token("no-such-id").await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, GatewayError::NotFound(_)),
        "expected NotFound, got: {err}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn create_and_validate_device_credential() {
    let (db, _tmp) = test_db();

    db.create_device_credential("dev-1", "keyhash1", "jdoe", Some("acme"))
        .await
        .expect("create failed");

    let cred = db
        .validate_device_credential("keyhash1")
        .await
        .expect("validate failed");
    assert_eq!(cred.device_id, "dev-1");
    assert_eq!(cred.username, "jdoe");
    assert_eq!(cred.team.as_deref(), Some("acme"));
    assert!(!cred.revoked);
}

#[tokio::test(flavor = "current_thread")]
async fn validate_nonexistent_credential_fails() {
    let (db, _tmp) = test_db();
    let result = db.validate_device_credential("no_such_hash").await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, GatewayError::Unauthorized),
        "expected Unauthorized, got: {err}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn revoked_credential_fails_validation() {
    let (db, _tmp) = test_db();

    db.create_device_credential("dev-1", "keyhash_rev", "jdoe", None)
        .await
        .expect("create failed");
    db.revoke_device_credential("dev-1")
        .await
        .expect("revoke failed");

    let result = db.validate_device_credential("keyhash_rev").await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, GatewayError::Unauthorized),
        "expected Unauthorized, got: {err}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn credential_upsert_on_re_enrollment() {
    let (db, _tmp) = test_db();

    db.create_device_credential("dev-1", "key_old", "jdoe", None)
        .await
        .expect("create 1 failed");
    db.create_device_credential("dev-1", "key_new", "jdoe", Some("newteam"))
        .await
        .expect("create 2 (upsert) failed");

    let result = db.validate_device_credential("key_old").await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, GatewayError::Unauthorized),
        "expected Unauthorized, got: {err}"
    );

    let cred = db
        .validate_device_credential("key_new")
        .await
        .expect("validate new failed");
    assert_eq!(cred.device_id, "dev-1");
    assert_eq!(cred.team.as_deref(), Some("newteam"));
}

#[tokio::test(flavor = "current_thread")]
async fn revoke_nonexistent_credential_fails() {
    let (db, _tmp) = test_db();
    let result = db.revoke_device_credential("no-such-device").await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, GatewayError::NotFound(_)),
        "expected NotFound, got: {err}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn add_and_list_user_public_keys() {
    let (db, _tmp) = test_db();

    let key = db
        .add_user_public_key(
            "jdoe",
            "ssh",
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIG... jdoe@work",
            "SHA256:abc123def456",
            Some("work laptop"),
        )
        .await
        .expect("add key failed");
    assert_eq!(key.username, "jdoe");
    assert_eq!(key.key_type, "ssh");
    assert_eq!(key.label.as_deref(), Some("work laptop"));

    db.add_user_public_key(
        "jdoe",
        "gpg",
        "-----BEGIN PGP PUBLIC KEY BLOCK-----\n...\n-----END PGP PUBLIC KEY BLOCK-----",
        "ABCD1234EFGH5678",
        None,
    )
    .await
    .expect("add gpg key failed");

    let keys = db.list_user_public_keys("jdoe").await.expect("list failed");
    assert_eq!(keys.len(), 2);
}

#[tokio::test(flavor = "current_thread")]
async fn list_user_public_keys_empty() {
    let (db, _tmp) = test_db();
    let keys = db
        .list_user_public_keys("nobody")
        .await
        .expect("list failed");
    assert!(keys.is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn delete_user_public_key() {
    let (db, _tmp) = test_db();

    let key = db
        .add_user_public_key("jdoe", "ssh", "ssh-ed25519 AAAA...", "SHA256:xyz", None)
        .await
        .expect("add failed");

    db.delete_user_public_key(&key.id)
        .await
        .expect("delete failed");

    let keys = db.list_user_public_keys("jdoe").await.expect("list failed");
    assert!(keys.is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn delete_nonexistent_public_key_fails() {
    let (db, _tmp) = test_db();
    let result = db.delete_user_public_key("no-such-id").await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, GatewayError::NotFound(_)),
        "expected NotFound, got: {err}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn create_and_consume_enrollment_challenge() {
    let (db, _tmp) = test_db();

    let challenge = db
        .create_enrollment_challenge(
            "jdoe",
            "dev-1",
            "macbook",
            ("macos", "aarch64"),
            "random-nonce-abc",
            300,
        )
        .await
        .expect("create challenge failed");
    assert_eq!(challenge.username, "jdoe");
    assert_eq!(challenge.nonce, "random-nonce-abc");

    let consumed = db
        .consume_enrollment_challenge(&challenge.id)
        .await
        .expect("consume failed");
    assert_eq!(consumed.username, "jdoe");
    assert_eq!(consumed.device_id, "dev-1");
}

#[tokio::test(flavor = "current_thread")]
async fn consume_challenge_twice_fails() {
    let (db, _tmp) = test_db();

    let challenge = db
        .create_enrollment_challenge(
            "jdoe",
            "dev-1",
            "macbook",
            ("macos", "aarch64"),
            "nonce1",
            300,
        )
        .await
        .expect("create failed");

    db.consume_enrollment_challenge(&challenge.id)
        .await
        .expect("first consume ok");

    let result = db.consume_enrollment_challenge(&challenge.id).await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, GatewayError::InvalidRequest(_)),
        "expected InvalidRequest, got: {err}"
    );
    assert!(
        err.to_string().contains("already been used"),
        "expected 'already been used' in message, got: {err}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn consume_expired_challenge_fails() {
    let (db, _tmp) = test_db();

    // Insert a challenge with an already-past expires_at via the writer tx.
    let id = uuid::Uuid::new_v4().to_string();
    let past = past_expiry();
    let id_c = id.clone();
    let past_c = past.clone();
    db.with_write_tx(move |tx| {
            tx.execute(
                "INSERT INTO enrollment_challenges (id, username, device_id, hostname, os, arch, nonce, created_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![&id_c, "jdoe", "dev-1", "macbook", "macos", "aarch64", "nonce2", &past_c, &past_c],
            )?;
            Ok(())
        })
        .await
        .expect("insert failed");

    let result = db.consume_enrollment_challenge(&id).await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, GatewayError::InvalidRequest(_)),
        "expected InvalidRequest, got: {err}"
    );
    assert!(
        err.to_string().contains("expired"),
        "expected 'expired' in message, got: {err}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn consume_nonexistent_challenge_fails() {
    let (db, _tmp) = test_db();
    let result = db.consume_enrollment_challenge("no-such-id").await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, GatewayError::NotFound(_)),
        "expected NotFound, got: {err}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn schema_version_is_set() {
    let (db, _tmp) = test_db();
    assert_eq!(db.schema_version_blocking(), MIGRATIONS.len());
}

#[tokio::test(flavor = "current_thread")]
async fn migration_upgrades_v1_database() {
    // Simulate a schema at version 1: create tables without desired_config.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("upgrade-test.db");
    let path_str = path.to_str().unwrap();

    {
        let conn = Connection::open(path_str).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")
            .unwrap();
        conn.execute_batch(
            "CREATE TABLE devices (
                    id TEXT PRIMARY KEY,
                    hostname TEXT NOT NULL,
                    os TEXT NOT NULL,
                    arch TEXT NOT NULL,
                    last_checkin TEXT NOT NULL,
                    config_hash TEXT NOT NULL,
                    status TEXT NOT NULL
                );
                CREATE TABLE drift_events (
                    id TEXT PRIMARY KEY,
                    device_id TEXT NOT NULL,
                    timestamp TEXT NOT NULL,
                    details TEXT NOT NULL,
                    FOREIGN KEY (device_id) REFERENCES devices(id)
                );
                CREATE TABLE schema_version (version INTEGER NOT NULL);
                INSERT INTO schema_version (version) VALUES (1);",
        )
        .unwrap();
        conn.execute(
                "INSERT INTO devices (id, hostname, os, arch, last_checkin, config_hash, status) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params!["dev-1", "host-1", "linux", "amd64", "2026-01-01T00:00:00Z", "abc", "healthy"],
            ).unwrap();
    }

    let db = ServerDb::open(path_str).unwrap();
    assert_eq!(db.schema_version_blocking(), MIGRATIONS.len());

    let device = db.get_device("dev-1").await.unwrap();
    assert_eq!(device.hostname, "host-1");
    assert!(device.desired_config.is_none());
}

// --- Pool transaction guarantees ---

/// Enrollment is wrapped in `with_write_tx`; any step failing inside the
/// closure must roll back the whole transaction, including the bootstrap
/// token's used_at flag. Regression guard: the pre-pool-refactor enroll
/// handler hand-rolled BEGIN IMMEDIATE/COMMIT/ROLLBACK and was easy to
/// get wrong.
#[tokio::test(flavor = "current_thread")]
async fn enroll_transaction_rolls_back_on_credential_failure() {
    let (db, _tmp) = test_db();

    let expires_at = future_expiry();
    let token = db
        .create_bootstrap_token("token-hash-xyz", "alice", None, &expires_at)
        .await
        .expect("create bootstrap token");

    // Pre-seed a credential holding api_key_hash = "collide" so the
    // credential insert inside the tx fails on UNIQUE(api_key_hash).
    db.register_device("dev-existing", "h", "linux", "x86_64", "x", None)
        .await
        .expect("register existing device");
    db.create_device_credential("dev-existing", "collide", "alice", None)
        .await
        .expect("seed credential");

    let res = db
        .with_write_tx(move |tx| {
            validate_and_consume_bootstrap_token_tx(tx, "token-hash-xyz", "dev-new")?;
            register_device_tx(tx, "dev-new", "h", "linux", "x86_64", "x", None)?;
            // UNIQUE(api_key_hash) on "collide" is already taken → error.
            create_device_credential_tx(tx, "dev-new", "collide", "alice", None)?;
            Ok(())
        })
        .await;
    assert!(res.is_err(), "expected tx failure");

    // Bootstrap token must still be unconsumed.
    let tokens = db.list_bootstrap_tokens().await.expect("list tokens");
    let t = tokens
        .iter()
        .find(|t| t.id == token.id)
        .expect("token still exists");
    assert!(
        t.used_at.is_none(),
        "token should NOT be consumed after tx rollback"
    );
    assert!(t.used_by_device.is_none());

    // The new device must not exist.
    let err = db
        .get_device("dev-new")
        .await
        .expect_err("dev-new should not exist after rollback");
    assert!(matches!(err, GatewayError::NotFound(_)));
}

/// Checkin was non-transactional pre-refactor (get/update/record_checkin
/// ran on a shared mutex but as three separate ops). Regression guard:
/// in the new handler, a failure in record_checkin must roll back the
/// preceding update_checkin so the device's config_hash stays consistent.
#[tokio::test(flavor = "current_thread")]
async fn checkin_is_atomic_across_get_update_record() {
    let (db, _tmp) = test_db();
    db.register_device("d", "h", "linux", "x86_64", "hash-1", None)
        .await
        .expect("register");

    let res = db
        .with_write_tx(move |tx| {
            update_checkin_tx(tx, "d", "hash-2", None)?;
            // FK violation: device_id must exist in devices.
            record_checkin_tx(tx, "nonexistent-device", "hash-2", true)?;
            Ok(())
        })
        .await;
    assert!(res.is_err(), "expected tx failure on FK");

    let d = db.get_device("d").await.expect("get device");
    assert_eq!(
        d.config_hash, "hash-1",
        "update_checkin must have rolled back"
    );
}

/// With the split-pool model, readers holding OPEN read transactions must not
/// serialize a concurrent writer. Pre-refactor, every call serialized on a
/// single `tokio::sync::Mutex<ServerDb>`, so a held reader stalled every write.
///
/// No clocks: readers park INSIDE `with_read_tx` on a condvar after signalling
/// entry, so when the write is issued they verifiably hold live read
/// transactions. Under the old shared-mutex shape the write can never complete
/// while they are parked; the timeout is a deadlock escape, never a timing
/// assertion — the assertion is on the write's result.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_readers_do_not_block_writer() {
    let (db, _tmp) = test_db();
    db.register_device("d0", "h", "linux", "x86_64", "x", None)
        .await
        .expect("seed");

    let (entered_tx, mut entered_rx) = tokio::sync::mpsc::unbounded_channel();
    #[allow(clippy::type_complexity)]
    let release: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)> =
        Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));

    // Releases the parked readers on EVERY exit path, including a panic in any
    // assertion below: the readers park on blocking-pool threads, and dropping
    // the test runtime waits for those threads, so an unreleased panic path
    // turns a red test into a harness hang.
    struct ReleaseOnDrop(Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let (lock, cvar) = &*self.0;
            if let Ok(mut go) = lock.lock() {
                *go = true;
            }
            cvar.notify_all();
        }
    }
    let release_guard = ReleaseOnDrop(release.clone());

    let mut reader_handles = Vec::new();
    for _ in 0..4 {
        let db_c = db.clone();
        let entered = entered_tx.clone();
        let release = release.clone();
        reader_handles.push(tokio::spawn(async move {
            db_c.with_read_tx(move |tx| {
                let count: i64 =
                    tx.query_row("SELECT count(*) FROM devices", [], |row| row.get(0))?;
                let _ = entered.send(());
                let (lock, cvar) = &*release;
                let mut go = lock.lock().expect("release lock");
                while !*go {
                    go = cvar.wait(go).expect("release wait");
                }
                Ok(count)
            })
            .await
        }));
    }

    // All four readers are inside open read transactions before the write.
    // The timeout is a deadlock escape, not a timing assertion: if readers
    // serialize on a shared connection, the parked first reader blocks the
    // other three from ever entering, and without the escape this wait hangs
    // the harness instead of failing.
    for _ in 0..4 {
        tokio::time::timeout(std::time::Duration::from_secs(30), entered_rx.recv())
            .await
            .expect("a reader never entered its read transaction — readers are serializing on a shared connection")
            .expect("reader entered");
    }

    let write = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        db.register_device("contended", "h", "linux", "x86_64", "x", None),
    )
    .await;
    let write_ok = write.is_ok();

    drop(release_guard);
    for h in reader_handles {
        let count = h
            .await
            .expect("reader join")
            .expect("read tx while writer ran");
        assert!(count >= 1, "reader saw the seeded device");
    }

    assert!(
        write_ok,
        "writer deadlocked behind held read transactions — readers are blocking the writer"
    );
    write
        .expect("checked above")
        .expect("contended write succeeds");
    let d = db.get_device("contended").await.expect("get contended");
    assert_eq!(d.id, "contended");
}

/// `writer_wait_seconds` histogram must record observations when the
/// writer mutex is contended. Guards against metric wiring regressions
/// that would silently break operator observability of pool pressure.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writer_contention_metric_observes() {
    use prometheus_client::registry::Registry;

    let mut reg = Registry::default();
    let metrics = crate::metrics::Metrics::new(&mut reg);

    let (db, _tmp) = test_db();
    let db = db.with_metrics(Some(metrics));

    // Four concurrent writers forces the writer mutex to queue at least
    // three of them.
    let mut handles = Vec::new();
    for i in 0..4 {
        let db_c = db.clone();
        handles.push(tokio::spawn(async move {
            db_c.register_device(&format!("c{i}"), "h", "linux", "x86_64", "x", None)
                .await
        }));
    }
    for h in handles {
        h.await.expect("join").expect("write");
    }

    let mut out = String::new();
    prometheus_client::encoding::text::encode(&mut out, &reg).expect("encode");
    // _count line format: `cfgd_operator_gateway_db_writer_wait_seconds_count N`.
    let count_line = out
        .lines()
        .find(|l| l.starts_with("cfgd_operator_gateway_db_writer_wait_seconds_count"))
        .expect("writer_wait_seconds_count present");
    let count: u64 = count_line
        .split_whitespace()
        .last()
        .and_then(|n| n.parse().ok())
        .expect("parse count");
    assert!(count >= 4, "expected ≥4 observations, got {count}:\n{out}");
}

/// When the reader pool is saturated, `pool.get()` must time out and
/// surface as `GatewayError::PoolExhausted` (not a silent hang, not 500).
/// This is the HTTP 503 load-shedding path.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pool_timeout_surfaces_as_pool_exhausted() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("pool.db");
    let db = ServerDb::open_with_config(
        path.to_str().expect("utf8"),
        1,
        std::time::Duration::from_millis(50),
    )
    .expect("open");
    db.register_device("d", "h", "linux", "x86_64", "x", None)
        .await
        .expect("register");

    // Hold the single reader in a blocking sleep inside a read tx.
    let (acquired_tx, acquired_rx) = tokio::sync::oneshot::channel();
    let db_hold = db.clone();
    let hold = tokio::spawn(async move {
        db_hold
            .with_read_tx(move |_tx| {
                let _ = acquired_tx.send(());
                // long-line-ok: a hatch is read off its own line, so it cannot wrap
                // sleep-ok: deliberately holds the reader past the pool's timeout to exercise the PoolExhausted path — the hold duration is the subject under test
                std::thread::sleep(std::time::Duration::from_millis(400));
                Ok(())
            })
            .await
    });

    // Wait for the holder to actually acquire the reader connection before
    // racing the second reader against it — no fixed-duration guess.
    acquired_rx
        .await
        .expect("holder signals after acquiring the reader");

    // Second reader must time out on pool acquisition.
    let r = db.get_device("d").await;
    match r {
        Err(GatewayError::PoolExhausted(_)) => {}
        other => panic!("expected PoolExhausted, got {other:?}"),
    }

    hold.await.expect("hold join").expect("hold inner");
}

// ---- migration: duplicate-column swallow is bootstrap-load-bearing ----
//
// The migration runner swallows "duplicate column name" errors because the
// initial CREATE TABLE batch declares `devices.desired_config`, which the
// first ALTER TABLE migration also adds. A fresh bootstrap therefore always
// trips the duplicate-column error on that ALTER and must continue past it;
// removing the swallow breaks every fresh install. These tests pin that
// contract so future refactors don't reintroduce the silent-failure bug under
// a different name, and pin the log-level split: a fresh-bootstrap dup is
// expected (DEBUG, no noise) while a dup against an already-existing schema is
// genuine drift (WARN).

// WARN-capturing subscriber so the fresh-bootstrap log-level contract is
// asserted directly (the user-facing symptom is spurious WARN noise).
#[derive(Clone)]
struct CaptureWriter(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
impl std::io::Write for CaptureWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("lock").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CaptureWriter {
    type Writer = CaptureWriter;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

// Thread-local subscriber: only events emitted on THIS thread inside `f` are
// captured. Sound because `ServerDb::open` runs migrations inline (no
// `spawn_blocking`), so the migration logs fire on the calling thread. Do not
// convert callers to `#[tokio::test]` or wrap the open in `spawn_blocking` —
// that would hop the work off-thread and silently drop the captured logs.
fn capture_warn_logs<F: FnOnce()>(f: F) -> String {
    cfgd_core::test_helpers::install_tracing_journal();
    let buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let writer = CaptureWriter(buf.clone());
    let subscriber = tracing_subscriber::fmt()
        // long-line-ok: a hatch is read off its own line, so it cannot wrap
        // unfolded-writer-ok: a test capture read back as a String that nobody watches
        .with_writer(writer)
        .with_max_level(tracing::Level::WARN) // WARN+ only; DEBUG is filtered out
        .finish();
    tracing::subscriber::with_default(subscriber, f);
    // long-line-ok: a hatch is read off its own line, so it cannot wrap
    // raw-capture-ok: this buf is a tracing-log Arc<Mutex<Vec<u8>>>, and captured_text type-checks only against a Printer::for_test* capture
    let bytes = buf.lock().expect("lock").clone();
    String::from_utf8(bytes).expect("utf8 logs")
}

#[test]
fn fresh_bootstrap_migration_emits_no_warn() {
    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    let path = tmp.path().to_str().expect("path").to_string();

    let logs = capture_warn_logs(|| {
        let _db = super::ServerDb::open(&path).expect("clean bootstrap open");
    });
    assert!(
        !logs.contains("ALTER TABLE"),
        "fresh bootstrap must not WARN about expected duplicate columns; captured: {logs:?}"
    );
}

#[test]
fn existing_schema_dup_emits_warn() {
    // Bootstrap cleanly so the devices table + both ALTER columns exist, then
    // rewind schema_version to 1 to simulate a pre-tracking upgrade whose
    // version row understates the real schema. Re-opening replays the ALTER
    // against an already-existing schema — genuine drift, which must WARN.
    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    let path = tmp.path().to_str().expect("path").to_string();

    let _db = super::ServerDb::open(&path).expect("clean open");
    drop(_db);

    {
        let conn = Connection::open(&path).expect("rusqlite open");
        conn.execute("UPDATE schema_version SET version = 1", [])
            .expect("rewind version");
    }

    let logs = capture_warn_logs(|| {
        let _db2 = super::ServerDb::open(&path).expect("replay open must succeed");
    });
    assert!(
        logs.contains("WARN") && logs.contains("ALTER TABLE") && logs.contains("drift"),
        "existing-schema dup must WARN about schema drift; captured: {logs:?}"
    );
}

#[test]
fn table_exists_helper() {
    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    let conn = Connection::open(tmp.path()).expect("open");
    assert!(
        !super::table_exists(&conn, "devices").expect("probe missing table"),
        "table_exists must be false before the table is created"
    );
    conn.execute_batch("CREATE TABLE devices (id TEXT);")
        .expect("create devices");
    assert!(
        super::table_exists(&conn, "devices").expect("probe existing table"),
        "table_exists must be true after the table is created"
    );
}

#[tokio::test]
async fn migration_bootstrap_swallows_duplicate_column_on_fresh_db() {
    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    let path = tmp.path().to_str().expect("path").to_string();

    // A fresh open against a brand-new tempfile drives the initial CREATE
    // batch (which already declares `devices.desired_config`), then the ALTER
    // migrations. The `desired_config` ALTER hits a duplicate column against
    // the freshly-created table; the swallow must let it pass so schema_version
    // reaches the max and the DB is usable.
    let db = super::ServerDb::open(&path).expect("clean bootstrap open");
    db.register_device("d1", "h", "linux", "x86_64", "x", None)
        .await
        .expect("registration must work post-bootstrap");
}

#[tokio::test]
async fn migration_replay_idempotent_after_rewind() {
    use rusqlite::Connection;

    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    let path = tmp.path().to_str().expect("path").to_string();

    // 1. Bootstrap cleanly.
    let _db = super::ServerDb::open(&path).expect("clean open");
    drop(_db);

    // 2. Force schema_version + on-disk schema out of sync by rewinding
    //    schema_version. This models an upgrade path that mutated schema
    //    without bumping the version row. The runner must still complete via the swallow
    //    rather than crash — the alternative (loud failure) is functionally
    //    equivalent to the bootstrap case and would brick affected
    //    deployments.
    {
        let conn = Connection::open(&path).expect("rusqlite open");
        conn.execute("UPDATE schema_version SET version = 1", [])
            .expect("rewind version");
    }

    // 3. Re-open: replays Migrations 1+2, both of which hit duplicate column
    //    but get swallowed. The DB stays usable.
    let db2 = super::ServerDb::open(&path).expect("replay open must succeed");
    db2.register_device("d2", "h2", "linux", "x86_64", "x", None)
        .await
        .expect("registration must work post-replay");
}

#[tokio::test(flavor = "current_thread")]
async fn readers_handle_returns_clone_of_pool() {
    let (db, _tmp) = test_db();
    let h1 = db.readers_handle();
    let h2 = db.readers_handle();
    assert!(Arc::strong_count(&h1) >= 3);
    let _conn = h2.get().expect("get reader connection from cloned handle");
}

#[tokio::test(flavor = "current_thread")]
async fn with_metrics_attaches_metrics_field() {
    use prometheus_client::registry::Registry;
    let mut reg = Registry::default();
    let metrics = crate::metrics::Metrics::new(&mut reg);
    let (db, _tmp) = test_db();
    let db = db.with_metrics(Some(metrics));
    assert!(db.metrics.is_some());
    db.register_device("dm", "h", "linux", "x86_64", "x", None)
        .await
        .expect("register with metrics");
    let device = db.get_device("dm").await.expect("get with metrics");
    assert_eq!(device.id, "dm");
}

#[tokio::test(flavor = "current_thread")]
#[serial_test::serial]
async fn reader_pool_size_from_env_parses_valid_value() {
    let _g = cfgd_core::test_helpers::EnvVarGuard::set(
        cfgd_core::CFGD_GATEWAY_DB_READ_POOL_SIZE_ENV,
        "4",
    );
    assert_eq!(super::reader_pool_size_from_env(), 4);
}

#[tokio::test(flavor = "current_thread")]
#[serial_test::serial]
async fn reader_pool_size_from_env_rejects_zero_falls_back_to_default() {
    let _g = cfgd_core::test_helpers::EnvVarGuard::set(
        cfgd_core::CFGD_GATEWAY_DB_READ_POOL_SIZE_ENV,
        "0",
    );
    assert_eq!(super::reader_pool_size_from_env(), DEFAULT_READER_POOL_SIZE);
}

#[tokio::test(flavor = "current_thread")]
#[serial_test::serial]
async fn reader_pool_size_from_env_rejects_non_numeric_falls_back_to_default() {
    let _g = cfgd_core::test_helpers::EnvVarGuard::set(
        cfgd_core::CFGD_GATEWAY_DB_READ_POOL_SIZE_ENV,
        "abc",
    );
    assert_eq!(super::reader_pool_size_from_env(), DEFAULT_READER_POOL_SIZE);
}

#[tokio::test(flavor = "current_thread")]
#[serial_test::serial]
async fn reader_pool_size_from_env_uses_default_when_unset() {
    let _g =
        cfgd_core::test_helpers::EnvVarGuard::unset(cfgd_core::CFGD_GATEWAY_DB_READ_POOL_SIZE_ENV);
    assert_eq!(super::reader_pool_size_from_env(), DEFAULT_READER_POOL_SIZE);
}

#[tokio::test(flavor = "current_thread")]
async fn schema_version_inner_returns_zero_when_table_missing() {
    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    let conn = Connection::open(tmp.path()).expect("open");
    let v = super::schema_version_inner(&conn).expect("ok on missing table");
    assert_eq!(v, 0);
}

#[tokio::test(flavor = "current_thread")]
async fn schema_version_inner_returns_zero_when_no_rows() {
    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    let conn = Connection::open(tmp.path()).expect("open");
    conn.execute_batch("CREATE TABLE schema_version (version INTEGER NOT NULL);")
        .expect("create empty version table");
    let v = super::schema_version_inner(&conn).expect("ok on no rows");
    assert_eq!(v, 0);
}

#[tokio::test(flavor = "current_thread")]
async fn schema_version_blocking_matches_migrations_len_for_fresh_db() {
    let (db, _tmp) = test_db();
    assert_eq!(db.schema_version_blocking(), MIGRATIONS.len());
}

#[tokio::test(flavor = "current_thread")]
async fn server_db_open_with_config_explicit_sizes_succeeds() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("explicit.db");
    let db = ServerDb::open_with_config(
        path.to_str().expect("utf8"),
        2,
        std::time::Duration::from_millis(500),
    )
    .expect("open with explicit config");
    db.register_device("dx", "h", "linux", "x86_64", "x", None)
        .await
        .expect("register");
}

#[tokio::test(flavor = "current_thread")]
async fn server_db_open_with_config_pool_size_one_no_min_idle() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("one.db");
    let db = ServerDb::open_with_config(
        path.to_str().expect("utf8"),
        1,
        std::time::Duration::from_millis(500),
    )
    .expect("open with pool size 1");
    db.register_device("d1p1", "h", "linux", "x86_64", "x", None)
        .await
        .expect("register pool=1");
}

#[tokio::test(flavor = "current_thread")]
async fn server_db_open_fails_for_invalid_path() {
    let res = ServerDb::open("/this/path/does/not/exist/db.sqlite");
    assert!(res.is_err(), "expected open to fail for invalid path");
}

/// A stored column that no longer parses reads as absent, and says which
/// device and column it was, so a device showing "not reported" after a
/// gateway upgrade is explained in the log.
#[test]
fn an_unreadable_stored_column_reads_as_absent_and_warns() {
    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    let path = tmp.path().to_str().expect("path").to_string();
    drop(super::ServerDb::open(&path).expect("open"));
    let conn = Connection::open(&path).expect("rusqlite open");
    conn.execute(
        "INSERT INTO devices (id, hostname, os, arch, last_checkin, config_hash, status, desired_config, compliance_summary)
         VALUES ('dev-u', 'ws-u', 'linux', 'x86_64', 't', 'h', 'healthy', 'not json', '{\"legacy\": true}')",
        [],
    )
    .expect("insert legacy row");

    let mut device = None;
    let logs = capture_warn_logs(|| {
        device = Some(super::devices::get_device_tx(&conn, "dev-u").expect("row still reads"));
    });
    let device = device.expect("read ran");
    assert!(device.desired_config.is_none());
    assert!(device.compliance_summary.is_none());
    for column in ["desired_config", "compliance_summary"] {
        assert!(
            logs.lines()
                .any(|l| l.contains("WARN") && l.contains("dev-u") && l.contains(column)),
            "no warning names {column}: {logs:?}"
        );
    }
}

/// How many bytes of an old credential a file holds.
fn credentials_in(file: &str) -> usize {
    let bytes = std::fs::read(file).unwrap_or_default();
    bytes.windows(6).filter(|w| w == b"s3cr3t").count()
}

/// A database as an older gateway left it: 400 devices, half their reports
/// replaced, and 267 of 400 events kept, with the old bytes in the file and its log.
fn an_older_database(path: &str) {
    drop(ServerDb::open(path).unwrap());
    // Checkpoints nothing when dropped, so the log keeps what it wrote.
    let old = Connection::open(path).unwrap();
    old.set_db_config(
        rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
        true,
    )
    .unwrap();
    old.execute_batch("PRAGMA secure_delete=OFF; PRAGMA wal_autocheckpoint=50;")
        .unwrap();
    let report = |n: usize| {
        let pad = "x".repeat(n * 37 % 6000);
        format!(r#"[{{"field":"a","expected":"https://u:s3cr3t{n}@h.test/x","actual":"{pad}"}}]"#)
    };
    for n in 0..400 {
        old.execute(
            "INSERT INTO devices (id, hostname, os, arch, last_checkin, config_hash, status, compliance_summary)
             VALUES (?1, 'h', 'linux', 'amd64', '2026-01-01T00:00:00Z', 'x', 'healthy', ?2)",
            params![format!("d{n}"), report(n)],
        )
        .unwrap();
        old.execute(
            "INSERT INTO drift_events (id, device_id, timestamp, details)
             VALUES (?1, ?2, '2026-01-01T00:00:00Z', ?3)",
            params![format!("e{n}"), format!("d{n}"), report(n)],
        )
        .unwrap();
    }
    old.execute_batch(
        "UPDATE devices SET compliance_summary = NULL WHERE rowid % 2 = 0;
         DELETE FROM drift_events WHERE rowid % 3 = 0;
         UPDATE schema_version SET version = 5;",
    )
    .unwrap();
    drop(old);
    assert!(credentials_in(path) > 400 && credentials_in(&format!("{path}-wal")) > 0);
}

fn rows_of(path: &str, query: &str) -> i64 {
    let conn = Connection::open(path).unwrap();
    conn.query_row(query, [], |row| row.get(0)).unwrap()
}

const CLEANED_EVENTS: &str = "SELECT count(*) FROM drift_events WHERE details LIKE '%//h.test/x%'";

/// An older gateway replaced a device's report at every check-in and deleted old
/// events, and left the bytes of both in the file. The file and its write-ahead
/// log hold none of them once this one has opened it.
#[test]
fn an_upgraded_database_file_holds_no_bytes_of_an_old_credential() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("gateway.db");
    let path = path.to_str().unwrap();
    an_older_database(path);

    let db = ServerDb::open(path).unwrap();

    let log = format!("{path}-wal");
    assert_eq!((credentials_in(path), credentials_in(&log)), (0, 0));
    assert_eq!(rows_of(path, "SELECT count(*) FROM devices"), 400);
    assert_eq!(rows_of(path, CLEANED_EVENTS), 267);
    let temp_store: i64 = acquire_writer(&db.writer, &db.metrics)
        .query_row("PRAGMA temp_store", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        temp_store, 2,
        "the writer keeps its temporary tables in memory"
    );
}

/// Another process writing while the file is rewritten waits for the lock, and
/// every insert it was told had succeeded is there afterwards.
#[test]
fn an_upgrade_keeps_what_another_connection_writes_during_it() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("gateway.db");
    let path = path.to_str().unwrap();
    an_older_database(path);
    let other = Connection::open(path).unwrap();
    other.busy_timeout(Duration::from_secs(60)).unwrap();
    other.execute_batch("PRAGMA synchronous=OFF").unwrap();
    let (done, written) = (AtomicBool::new(false), AtomicUsize::new(0));

    std::thread::scope(|scope| {
        let (done, written) = (&done, &written);
        scope.spawn(move || {
            while !done.load(Ordering::SeqCst) {
                other
                    .execute(
                        "INSERT INTO checkin_events (id, device_id, timestamp, config_hash)
                         VALUES (hex(randomblob(16)), 'd0', '2026-01-01T00:00:00Z', 'x')",
                        [],
                    )
                    .unwrap();
                written.fetch_add(1, Ordering::SeqCst);
                // sleep-ok: leaves the lock free between inserts, so the upgrade gets its turn
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        let opened: Vec<_> = (0..10)
            .map(|_| {
                let opened = ServerDb::open(path).map(drop);
                Connection::open(path)
                    .and_then(|conn| {
                        conn.busy_timeout(Duration::from_secs(60))?;
                        conn.execute("UPDATE schema_version SET version = 5", [])
                    })
                    .unwrap();
                opened
            })
            .collect();
        // Before any assertion, which would leave the writer running.
        done.store(true, Ordering::SeqCst);
        for opened in opened {
            opened.unwrap();
        }
    });

    assert_eq!(
        rows_of(path, "SELECT count(*) FROM checkin_events"),
        written.load(Ordering::SeqCst) as i64
    );
    assert!(written.load(Ordering::SeqCst) > 0);
    assert_eq!(rows_of(path, CLEANED_EVENTS), 267);
    let log = format!("{path}-wal");
    assert_eq!((credentials_in(path), credentials_in(&log)), (0, 0));
}

/// A log that is in use, or that the disk has no room to move, is left for the
/// next start, and this one goes on.
#[test]
fn a_log_that_is_not_emptied_warns_and_the_database_opens() {
    const WARNING: &str = "the write-ahead log was not emptied";
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("gateway.db");
    let path = path.to_str().unwrap();
    an_older_database(path);
    let reader = Connection::open(path).unwrap();
    reader
        .execute_batch("BEGIN; SELECT count(*) FROM devices;")
        .unwrap();

    let mut db = None;
    let logs = capture_warn_logs(|| db = Some(ServerDb::open(path)));
    drop(db.take().unwrap().unwrap());
    assert!(logs.contains(WARNING), "{logs}");
    assert_eq!(rows_of(path, CLEANED_EVENTS), 267);

    drop(reader);
    let logs = capture_warn_logs(|| db = Some(ServerDb::open(path)));
    let db = db.unwrap().unwrap();
    assert!(!logs.contains(WARNING), "{logs}");
    let log = format!("{path}-wal");
    assert_eq!((credentials_in(path), credentials_in(&log)), (0, 0));

    // A checkpoint inside a transaction is an error and not a busy answer.
    let conn = acquire_writer(&db.writer, &db.metrics);
    conn.execute_batch("BEGIN IMMEDIATE; DELETE FROM drift_events;")
        .unwrap();
    let logs = capture_warn_logs(|| super::empty_log(&conn));
    assert!(logs.contains(WARNING) && logs.contains("locked"), "{logs}");
}

/// A report an older gateway stored whole loses its URL credentials when this
/// one opens the file.
#[tokio::test]
async fn opening_an_older_database_removes_the_credentials_of_stored_reports() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("gateway.db");
    let path = path.to_str().unwrap();
    let field = |userinfo: &str| format!("git.url.https://{userinfo}h.test/.insteadOf");
    drop(ServerDb::open(path).unwrap());
    let conn = Connection::open(path).unwrap();
    let details = serde_json::json!([
        { "field": field("a:s3cr3t@"), "expected": "https://u:my s3cr3t@h.test/x", "actual": "" },
        { "field": field("b:s3cr3t@"), "expected": "1", "actual": "2" },
    ]);
    let report = serde_json::json!({
        "compliant": 0, "warning": 0, "violation": 1,
        "checks": [{
            "category": "system", "name": field("a:s3cr3t@"), "status": "Violation",
            "detail": "expected https://u:s3cr3t@h.test/x",
        }],
    });
    conn.execute(
        "INSERT INTO devices (id, hostname, os, arch, last_checkin, config_hash, status, compliance_summary)
         VALUES ('d', 'h', 'linux', 'amd64', '2026-01-01T00:00:00Z', 'x', 'healthy', ?1)",
        params![report.to_string()],
    )
    .unwrap();
    for (id, stored) in [
        ("json", details.to_string()),
        ("text", "https://u:s3cr3t@h.test/x".into()),
    ] {
        conn.execute(
            "INSERT INTO drift_events (id, device_id, timestamp, details)
             VALUES (?1, 'd', '2026-01-01T00:00:00Z', ?2)",
            params![id, stored],
        )
        .unwrap();
    }
    conn.execute("UPDATE schema_version SET version = 5", [])
        .unwrap();
    drop(conn);

    drop(ServerDb::open(path).unwrap());

    let conn = Connection::open(path).unwrap();
    let read = |sql: &str| {
        conn.query_row(sql, [], |row| row.get::<_, String>(0))
            .unwrap()
    };
    let json = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
    assert_eq!(
        json(&read("SELECT details FROM drift_events WHERE id = 'json'")),
        serde_json::json!([
            { "field": field(""), "expected": "https://h.test/x", "actual": "" },
            { "field": format!("{} (2)", field("")), "expected": "1", "actual": "2" },
        ])
    );
    assert_eq!(
        read("SELECT details FROM drift_events WHERE id = 'text'"),
        "https://h.test/x"
    );
    let check = &json(&read("SELECT compliance_summary FROM devices"))["checks"][0];
    assert_eq!(check["name"], field(""));
    assert_eq!(check["detail"], "expected https://h.test/x");
}
