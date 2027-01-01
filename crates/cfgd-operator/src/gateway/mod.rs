pub mod api;
pub mod db;
pub mod errors;
pub mod fleet;
pub mod rate_limit;
pub mod web;

#[cfg(test)]
pub(crate) mod test_state;

use std::net::SocketAddr;

use axum::extract::DefaultBodyLimit;
use axum::http::{HeaderValue, Method};
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::trace::TraceLayer;

use crate::gateway::api::AppState;
use crate::gateway::db::ServerDb;
use crate::metrics::Metrics;

// 1 MiB request body cap for gateway endpoints. JSON request bodies
// (enroll / checkin / config) are well under this; anything larger is
// almost certainly a DoS attempt.
const GATEWAY_MAX_BODY_BYTES: usize = 1024 * 1024;

fn build_cors_layer() -> CorsLayer {
    let raw = std::env::var(cfgd_core::CFGD_GATEWAY_ALLOWED_ORIGINS_ENV).unwrap_or_default();
    let trimmed = raw.trim();

    let base = CorsLayer::new()
        .allow_methods([Method::GET, Method::POST, Method::PUT, Method::DELETE])
        .allow_headers([
            axum::http::header::AUTHORIZATION,
            axum::http::header::CONTENT_TYPE,
        ]);

    if trimmed.is_empty() {
        tracing::info!(
            env = cfgd_core::CFGD_GATEWAY_ALLOWED_ORIGINS_ENV,
            "gateway CORS: no cross-origin browsers allowed (set env to a comma-separated origin list to enable)"
        );
        return base.allow_origin(AllowOrigin::list(std::iter::empty::<HeaderValue>()));
    }

    if trimmed == "*" {
        tracing::warn!(
            env = cfgd_core::CFGD_GATEWAY_ALLOWED_ORIGINS_ENV,
            "gateway CORS: wildcard origin — allowing any browser origin. Restrict in production by setting explicit origins."
        );
        return base.allow_origin(AllowOrigin::any());
    }

    let parsed: Vec<HeaderValue> = trimmed
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|s| match HeaderValue::from_str(s) {
            Ok(v) => Some(v),
            Err(e) => {
                tracing::warn!(origin = %s, error = %e, "gateway CORS: dropping invalid origin");
                None
            }
        })
        .collect();

    if parsed.is_empty() {
        tracing::warn!(
            env = cfgd_core::CFGD_GATEWAY_ALLOWED_ORIGINS_ENV,
            raw = %trimmed,
            "gateway CORS: no valid origins parsed from env; denying cross-origin"
        );
        return base.allow_origin(AllowOrigin::list(std::iter::empty::<HeaderValue>()));
    }

    tracing::info!(
        env = cfgd_core::CFGD_GATEWAY_ALLOWED_ORIGINS_ENV,
        count = parsed.len(),
        "gateway CORS: allowing explicit origins"
    );
    base.allow_origin(AllowOrigin::list(parsed))
}

/// Configuration for the device gateway HTTP server.
pub struct GatewayConfig {
    pub port: u16,
    pub db_path: String,
    pub kube_client: Option<kube::Client>,
    pub backup_policies: crate::controllers::BackupPolicyCache,
    pub retention_days: u32,
    pub metrics: Option<Metrics>,
}

/// Start the device gateway HTTP server, calling `on_listening` once its
/// listener is bound. Returns when the server shuts down or encounters a
/// fatal error.
pub async fn start_gateway(
    config: GatewayConfig,
    on_listening: impl FnOnce(),
) -> Result<(), Box<dyn std::error::Error>> {
    // The task polling this also renews the leader lease, and an upgrade may rewrite
    // the whole database here.
    let db_path = config.db_path.clone();
    let db = cfgd_core::spawn_blocking_with_test_home(move || ServerDb::open(&db_path))
        .await?
        .map_err(|e| -> Box<dyn std::error::Error> { Box::new(e) })?
        .with_metrics(config.metrics.clone());

    if std::env::var(cfgd_core::CFGD_API_KEY_ENV).is_ok() {
        tracing::info!("device gateway: API key authentication enabled");
    } else {
        tracing::warn!(
            "CFGD_API_KEY is not set — admin API access is disabled. Set CFGD_API_KEY to enable admin operations."
        );
    }

    db.cleanup_old_events(config.retention_days)
        .await
        .map_err(|e| -> Box<dyn std::error::Error> { Box::new(e) })?;

    let (event_tx, _) = tokio::sync::broadcast::channel(256);
    let enrollment_method = api::EnrollmentMethod::from_env();
    tracing::info!(method = ?enrollment_method, "device gateway: enrollment method configured");

    let state = AppState {
        db,
        kube_client: config.kube_client,
        backup_policies: config.backup_policies,
        event_tx,
        enrollment_method,
        metrics: config.metrics,
        web_sessions: api::WebSessions::new(),
    };

    // Periodic event cleanup — runs daily to prevent unbounded DB growth
    let cleanup_db = state.db.clone();
    let retention_days = config.retention_days;
    let cleanup_handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(86400));
        interval.tick().await; // skip immediate first tick (cleanup already ran above)
        loop {
            interval.tick().await;
            match cleanup_db.cleanup_old_events(retention_days).await {
                Ok(count) if count > 0 => {
                    tracing::info!(deleted = count, "periodic event cleanup completed");
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "periodic event cleanup failed"),
            }
        }
    });

    // 1-Hz sampler: publish reader pool in-use gauge while the gateway is running.
    let sampler_handle = state.metrics.clone().map(|metrics| {
        let pool = state.db.readers_handle();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(1));
            loop {
                interval.tick().await;
                let st = pool.state();
                let in_use = st.connections.saturating_sub(st.idle_connections);
                metrics
                    .db_pool_in_use
                    .get_or_create(&crate::metrics::DbPoolLabels {
                        role: "reader".to_string(),
                    })
                    .set(in_use as i64);
            }
        })
    });

    let app = api::router(state.clone())
        .merge(web::router(state.clone()))
        .layer(DefaultBodyLimit::max(GATEWAY_MAX_BODY_BYTES))
        .layer(TraceLayer::new_for_http())
        .layer(build_cors_layer())
        .with_state(state);

    let addr = SocketAddr::from(([0, 0, 0, 0], config.port));
    tracing::info!(%addr, db_path = %config.db_path, "device gateway starting");

    let listener = tokio::net::TcpListener::bind(addr).await?;
    on_listening();
    // `into_make_service_with_connect_info` populates `ConnectInfo<SocketAddr>`
    // on every request — required by the per-IP rate limiter on
    // `/api/v1/enroll/*`. Without this, the limiter middleware would fall
    // open (no peer IP to key on) in production.
    let result = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await;

    // Abort background tasks on server exit
    cleanup_handle.abort();
    if let Some(h) = sampler_handle {
        h.abort();
    }

    result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    //! Branch coverage for `build_cors_layer`. Each test drives a preflight
    //! OPTIONS request through a tiny Router with the CORS layer applied and
    //! asserts the resulting `access-control-allow-origin` header. The header
    //! is present only when the requesting origin is allowed by the layer —
    //! absence is the deny-cross-origin signal.
    use super::build_cors_layer;
    use axum::Router;
    use axum::body::Body;
    use axum::http::{Method, Request, header};
    use axum::routing::get;
    use cfgd_core::test_helpers::EnvVarGuard;
    use serial_test::serial;
    use tower::ServiceExt;

    const TEST_ORIGIN: &str = "https://allowed.example";

    fn preflight(origin: &str) -> Request<Body> {
        Request::builder()
            .method(Method::OPTIONS)
            .uri("/health")
            .header(header::ORIGIN, origin)
            .header("access-control-request-method", "GET")
            .body(Body::empty())
            .expect("build preflight")
    }

    async fn allow_origin_header_for(origin: &str) -> Option<String> {
        let app = Router::new()
            .route("/health", get(|| async { "ok" }))
            .layer(build_cors_layer());
        let response = app.oneshot(preflight(origin)).await.expect("oneshot");
        response
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .map(|v| v.to_str().expect("ascii header").to_owned())
    }

    #[tokio::test(flavor = "current_thread")]
    #[serial]
    async fn build_cors_layer_with_unset_env_denies_cross_origin() {
        let _g = EnvVarGuard::unset(cfgd_core::CFGD_GATEWAY_ALLOWED_ORIGINS_ENV);
        assert!(allow_origin_header_for(TEST_ORIGIN).await.is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    #[serial]
    async fn build_cors_layer_with_empty_string_env_denies_cross_origin() {
        let _g = EnvVarGuard::set(cfgd_core::CFGD_GATEWAY_ALLOWED_ORIGINS_ENV, "");
        assert!(allow_origin_header_for(TEST_ORIGIN).await.is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    #[serial]
    async fn build_cors_layer_with_whitespace_only_env_denies_cross_origin() {
        // Trips `trimmed.is_empty()` on a non-empty raw — distinct branch
        // from the unset/empty case at the `unwrap_or_default` boundary.
        let _g = EnvVarGuard::set(cfgd_core::CFGD_GATEWAY_ALLOWED_ORIGINS_ENV, "   ");
        assert!(allow_origin_header_for(TEST_ORIGIN).await.is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    #[serial]
    async fn build_cors_layer_with_wildcard_allows_any_origin() {
        let _g = EnvVarGuard::set(cfgd_core::CFGD_GATEWAY_ALLOWED_ORIGINS_ENV, "*");
        // `AllowOrigin::any()` echoes back `*` regardless of the requesting
        // origin — this is the documented permissive-mode behaviour.
        assert_eq!(
            allow_origin_header_for("https://anything.example").await,
            Some("*".to_owned())
        );
    }

    #[tokio::test(flavor = "current_thread")]
    #[serial]
    async fn build_cors_layer_with_explicit_origins_allows_listed_origin() {
        let _g = EnvVarGuard::set(
            cfgd_core::CFGD_GATEWAY_ALLOWED_ORIGINS_ENV,
            "https://allowed.example, https://also.example",
        );
        // `AllowOrigin::list` echoes the matching origin (not `*`); proves
        // the str::trim per-entry path is parsing the second entry too.
        assert_eq!(
            allow_origin_header_for("https://allowed.example").await,
            Some("https://allowed.example".to_owned())
        );
        assert_eq!(
            allow_origin_header_for("https://also.example").await,
            Some("https://also.example".to_owned())
        );
    }

    #[tokio::test(flavor = "current_thread")]
    #[serial]
    async fn build_cors_layer_with_explicit_origins_denies_unlisted_origin() {
        let _g = EnvVarGuard::set(
            cfgd_core::CFGD_GATEWAY_ALLOWED_ORIGINS_ENV,
            "https://allowed.example",
        );
        // Same layer as above; an origin not on the list yields no header.
        assert!(
            allow_origin_header_for("https://stranger.example")
                .await
                .is_none()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    #[serial]
    async fn build_cors_layer_drops_invalid_entries_but_keeps_valid_ones() {
        // `\x7f` (DEL) is outside HeaderValue's visible-ASCII range, so
        // `HeaderValue::from_str` returns Err and the invalid entry is
        // dropped via the `filter_map` warn arm. The remaining valid
        // entry continues to be allowed.
        let _g = EnvVarGuard::set(
            cfgd_core::CFGD_GATEWAY_ALLOWED_ORIGINS_ENV,
            "\x7fbad,https://allowed.example",
        );
        assert_eq!(
            allow_origin_header_for("https://allowed.example").await,
            Some("https://allowed.example".to_owned())
        );
    }

    #[tokio::test(flavor = "current_thread")]
    #[serial]
    async fn build_cors_layer_when_all_entries_invalid_denies_cross_origin() {
        // Every entry fails `HeaderValue::from_str`, so `parsed.is_empty()`
        // fires and the `no valid origins` branch returns the empty-list
        // layer (distinct from the trimmed-empty branch at the top).
        // `\x01` (SOH) and `\x7f` (DEL) are both control chars outside the
        // visible-ASCII range, so each entry fails `HeaderValue::from_str`.
        // `\x00` is avoided because `std::env::set_var` rejects nul bytes.
        let _g = EnvVarGuard::set(
            cfgd_core::CFGD_GATEWAY_ALLOWED_ORIGINS_ENV,
            "\x7fbad,\x01more",
        );
        assert!(allow_origin_header_for(TEST_ORIGIN).await.is_none());
    }
}

#[cfg(test)]
mod tests_start_gateway {
    //! Covers the `start_gateway()` setup path. The function never returns
    //! naturally — `axum::serve` blocks on its accept loop — so each test
    //! wraps the call in `tokio::time::timeout`. The setup code
    //! (db open, cleanup, channel, AppState, router build, listener bind)
    //! is executed before the timeout fires; the future is then dropped,
    //! tearing down the spawned background tasks with it.
    use super::{GatewayConfig, start_gateway};
    use cfgd_core::test_helpers::EnvVarGuard;
    use prometheus_client::registry::Registry;
    use serial_test::serial;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    fn temp_db_path(tmp: &tempfile::TempDir) -> String {
        tmp.path().join("gateway.db").to_string_lossy().into_owned()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial]
    async fn start_gateway_with_invalid_db_path_returns_err() {
        let _g_origins = EnvVarGuard::unset(cfgd_core::CFGD_GATEWAY_ALLOWED_ORIGINS_ENV);
        let _g_api = EnvVarGuard::unset(cfgd_core::CFGD_API_KEY_ENV);
        let _g_method = EnvVarGuard::unset(cfgd_core::CFGD_ENROLLMENT_METHOD_ENV);

        let config = GatewayConfig {
            port: 0,
            db_path: "/proc/cfgd-this-path-cannot-exist/gateway.db".to_string(),
            kube_client: None,
            backup_policies: Default::default(),
            retention_days: 1,
            metrics: None,
        };

        let listening = AtomicBool::new(false);
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            start_gateway(config, || listening.store(true, Ordering::SeqCst)),
        )
        .await;
        let inner = result.expect("start_gateway returned before timeout");
        assert!(inner.is_err(), "expected ServerDb::open to fail");
        assert!(
            !listening.load(Ordering::SeqCst),
            "a gateway whose database never opened must not report a bound listener"
        );
    }

    /// The lease is renewed on the task that starts the gateway, so an open that
    /// waits must leave that task free. Here it waits for a lock that only the same
    /// thread can release.
    #[tokio::test]
    #[serial]
    async fn opening_the_database_leaves_the_calling_task_free() {
        let _g_origins = EnvVarGuard::unset(cfgd_core::CFGD_GATEWAY_ALLOWED_ORIGINS_ENV);
        let _g_api = EnvVarGuard::unset(cfgd_core::CFGD_API_KEY_ENV);
        let _g_method = EnvVarGuard::unset(cfgd_core::CFGD_ENROLLMENT_METHOD_ENV);
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = temp_db_path(&tmp);
        drop(super::ServerDb::open(&db_path).expect("create"));
        let holder = rusqlite::Connection::open(&db_path).expect("open holder");
        holder.execute_batch("BEGIN IMMEDIATE").expect("lock");

        let config = GatewayConfig {
            port: 0,
            db_path,
            kube_client: None,
            backup_policies: Default::default(),
            retention_days: 1,
            metrics: None,
        };
        let (listening, listened) = tokio::sync::oneshot::channel();
        let release = async {
            holder.execute_batch("ROLLBACK").expect("release");
            listened.await
        };
        tokio::select! {
            biased;
            ended = start_gateway(config, || listening.send(()).expect("receiver")) => {
                panic!("the gateway ended before it listened: {:?}", ended.err());
            }
            listened = release => listened.expect("sender"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial]
    async fn start_gateway_setup_runs_without_metrics_until_serve_loop_blocks() {
        let _g_origins = EnvVarGuard::unset(cfgd_core::CFGD_GATEWAY_ALLOWED_ORIGINS_ENV);
        let _g_api = EnvVarGuard::unset(cfgd_core::CFGD_API_KEY_ENV);
        let _g_method = EnvVarGuard::unset(cfgd_core::CFGD_ENROLLMENT_METHOD_ENV);

        let tmp = tempfile::tempdir().expect("tempdir");
        let config = GatewayConfig {
            port: 0,
            db_path: temp_db_path(&tmp),
            kube_client: None,
            backup_policies: Default::default(),
            retention_days: 1,
            metrics: None,
        };

        let listening = AtomicBool::new(false);
        let result = tokio::time::timeout(
            Duration::from_millis(300),
            start_gateway(config, || listening.store(true, Ordering::SeqCst)),
        )
        .await;
        assert!(
            result.is_err(),
            "start_gateway should block in serve loop, got {result:?}"
        );
        assert!(
            listening.load(Ordering::SeqCst),
            "a gateway blocked in its accept loop must have reported its bound listener"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial]
    async fn start_gateway_setup_runs_with_metrics_and_api_key_branch() {
        let _g_origins = EnvVarGuard::set(cfgd_core::CFGD_GATEWAY_ALLOWED_ORIGINS_ENV, "*");
        let _g_api = EnvVarGuard::set(cfgd_core::CFGD_API_KEY_ENV, "test-key");
        let _g_method = EnvVarGuard::unset(cfgd_core::CFGD_ENROLLMENT_METHOD_ENV);

        let tmp = tempfile::tempdir().expect("tempdir");
        let mut registry = Registry::default();
        let metrics = crate::metrics::Metrics::new(&mut registry);

        let config = GatewayConfig {
            port: 0,
            db_path: temp_db_path(&tmp),
            kube_client: None,
            backup_policies: Default::default(),
            retention_days: 7,
            metrics: Some(metrics),
        };

        let result =
            tokio::time::timeout(Duration::from_millis(300), start_gateway(config, || {})).await;
        assert!(
            result.is_err(),
            "start_gateway should block in serve loop, got {result:?}"
        );
    }
}
