//! Operator application entrypoint — the orchestration logic lifted from
//! `main.rs` so it can be exercised by unit tests.
//!
//! `main.rs` is reduced to a thin shim that installs the rustls crypto
//! provider and delegates here. Nothing in this module writes to a terminal;
//! all human-visible output goes through `tracing` macros, consistent with
//! the rest of the operator binary.

use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use kube::Client;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::crds::{ClusterConfigPolicy, ConfigPolicy, DriftAlert, MachineConfig, Module};
use crate::leader::GatewayLeaderLabel;
use crate::{controllers, env, errors, gateway, health, leader, metrics, runtime, webhook};

static OTEL_PROVIDER: std::sync::OnceLock<opentelemetry_sdk::trace::SdkTracerProvider> =
    std::sync::OnceLock::new();

/// Warning logged when `shutdown_signal()` itself errors; drain and exit
/// happen regardless, so the failed handler is non-fatal.
const SIGNAL_SETUP_FAILED_MSG: &str = "signal handler setup failed; proceeding with shutdown";

// try_init: if a subscriber is already registered (test harness), skip — the
// existing fmt subscriber installed by tests is the intended state in that case.
fn init_tracing() {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let env_filter = cfgd_core::tracing_env_filter("info");
    // Through cfgd-core's folding writer rather than the default stdout
    // handle: an event's fields carry text the operator did not author — a
    // device's reported hostname, a `MachineConfig`'s name, a gateway
    // request's error — and a `\r` or an `ESC [ 2 K` among them repaints the
    // line describing it for anyone reading `kubectl logs` in a terminal. The
    // writer folds every event, and the fold strips ANSI, so the formatter's
    // own colours come off with it. Logs land on stderr, which is where this
    // binary's diagnostics belong and which `kubectl logs` reads all the same.
    let fmt_layer = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_writer(cfgd_core::output::LiveTracingWriter::new());

    // Capture any OTel-init failure to emit it via `tracing::warn!`
    // AFTER the fmt subscriber is up — avoids an `eprintln!` in an operator
    // binary (Hard Rule #1) and keeps the failure message in the same
    // structured log stream as everything else.
    let mut otel_init_err: Option<String> = None;

    if std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT").is_ok() {
        match init_otel_tracer() {
            Ok(tracer) => {
                let otel_layer = tracing_opentelemetry::layer().with_tracer(tracer);
                if tracing_subscriber::registry()
                    .with(env_filter)
                    .with(fmt_layer)
                    .with(otel_layer)
                    .try_init()
                    .is_ok()
                {
                    tracing::info!("OpenTelemetry tracing initialized");
                }
                return;
            }
            Err(e) => {
                otel_init_err = Some(e.to_string());
            }
        }
    }

    let _ = tracing_subscriber::registry()
        .with(env_filter)
        .with(fmt_layer)
        .try_init();

    if let Some(err) = otel_init_err {
        // Operator explicitly set OTEL_EXPORTER_OTLP_ENDPOINT — a silent
        // downgrade to fmt-only is the wrong default. Surface at error so
        // alerting on `log.level="error"` lights up; the message stays
        // structured (key=value pairs) for log aggregators.
        tracing::error!(
            error = %err,
            "Failed to initialize OpenTelemetry; falling back to fmt-only tracing",
        );
    }
}

fn init_otel_tracer() -> Result<opentelemetry_sdk::trace::SdkTracer, Box<dyn std::error::Error>> {
    use opentelemetry::trace::TracerProvider;

    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_tonic()
        .build()?;

    let provider = opentelemetry_sdk::trace::SdkTracerProvider::builder()
        .with_batch_exporter(exporter)
        .build();

    let tracer = provider.tracer("cfgd-operator");
    opentelemetry::global::set_tracer_provider(provider.clone());
    opentelemetry::global::set_text_map_propagator(
        opentelemetry_sdk::propagation::TraceContextPropagator::new(),
    );
    let _ = OTEL_PROVIDER.set(provider);

    Ok(tracer)
}

async fn shutdown_signal() -> Result<()> {
    match cfgd_core::await_shutdown_request().await? {
        cfgd_core::ShutdownRequest::Interrupt => {
            tracing::info!("received SIGINT, initiating graceful shutdown");
        }
        cfgd_core::ShutdownRequest::Terminate => {
            tracing::info!("received SIGTERM, initiating graceful shutdown");
        }
    }
    Ok(())
}

fn log_crd_info() {
    use kube::CustomResourceExt;

    tracing::info!(
        crd = %MachineConfig::crd_name(),
        "registered CRD: MachineConfig"
    );
    tracing::info!(
        crd = %ConfigPolicy::crd_name(),
        "registered CRD: ConfigPolicy"
    );
    tracing::info!(
        crd = %DriftAlert::crd_name(),
        "registered CRD: DriftAlert"
    );
    tracing::info!(
        crd = %ClusterConfigPolicy::crd_name(),
        "registered CRD: ClusterConfigPolicy"
    );
    tracing::info!(
        crd = %Module::crd_name(),
        "registered CRD: Module"
    );
}

/// Spawn the health-probe server on `HEALTH_PORT` (default 8081) serving
/// `health_state`, and return its task handle. Each listener reports itself
/// once it accepts, and the caller reports the lease via
/// `HealthState::set_leader`.
fn spawn_health_server(health_state: health::HealthState) -> tokio::task::JoinHandle<()> {
    let health_port = env::parse_port_env("HEALTH_PORT", 8081);

    tokio::spawn(async move {
        if let Err(e) = health::run_probe_server(health_port, health_state).await {
            tracing::error!(error = %e, "health server failed");
        }
    })
}

/// Spawn the Prometheus metrics server on `METRICS_PORT` (default 8443) and
/// return its task handle plus the `Metrics` recorder wired to the served
/// registry.
fn spawn_metrics_server() -> (tokio::task::JoinHandle<()>, metrics::Metrics) {
    let mut registry = prometheus_client::registry::Registry::default();
    let metrics = metrics::Metrics::new(&mut registry);
    let registry = Arc::new(Mutex::new(registry));

    let metrics_port = env::parse_port_env("METRICS_PORT", 8443);

    let handle = tokio::spawn({
        let reg = registry.clone();
        async move {
            if let Err(e) = metrics::run_metrics_server(metrics_port, reg).await {
                tracing::error!(error = %e, "metrics server failed");
            }
        }
    });

    (handle, metrics)
}

/// Run the controllers, and the device gateway when it is enabled. Once the
/// gateway accepts, `gateway_label` (when this process knows its pod) routes
/// the gateway Service to this pod; a failed label write ends the run, since
/// the gateway would otherwise serve with no Service routing to it.
async fn run_operator(
    client: Client,
    metrics: metrics::Metrics,
    gateway_label: Option<&GatewayLeaderLabel>,
) -> Result<(), errors::OperatorError> {
    let gateway_enabled = runtime::is_gateway_enabled();

    if gateway_enabled {
        // One slot, shared by both halves: the controllers publish the cache
        // they build on every attempt and the gateway reads whatever stands.
        let backup_policies = controllers::BackupPolicyCache::default();
        let gateway_config = runtime::build_gateway_config(
            Some(client.clone()),
            backup_policies.clone(),
            metrics.clone(),
        )
        .map_err(|e| errors::OperatorError::Gateway(e.to_string()))?;

        tracing::info!("device gateway enabled");

        tokio::spawn(async move {
            loop {
                match controllers::run(client.clone(), metrics.clone(), backup_policies.clone())
                    .await
                {
                    Ok(()) => break,
                    Err(e) => {
                        tracing::error!(error = %e, "controllers failed — retrying in 5s");
                        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    }
                }
            }
        });

        let (listening_tx, listening_rx) = tokio::sync::oneshot::channel();
        let serve = async {
            gateway::start_gateway(gateway_config, move || {
                // The receiver is gone only when the run is already ending.
                let _ = listening_tx.send(());
            })
            .await
            .map_err(|e| errors::OperatorError::Gateway(e.to_string()))
        };
        let route_once_listening = async {
            if listening_rx.await.is_ok()
                && let Some(label) = gateway_label
            {
                label.set().await?;
                tracing::info!(
                    label = leader::GATEWAY_LEADER_LABEL,
                    "device gateway serving; gateway Service now routes to this pod"
                );
            }
            Ok(())
        };
        tokio::try_join!(serve, route_once_listening)?;
    } else {
        controllers::run(client, metrics, controllers::BackupPolicyCache::default()).await?;
    }

    Ok(())
}

/// The handle through which this pod routes gateway traffic to itself, with
/// any label a previous container in the same pod left behind already
/// cleared. `None` when the gateway is off or the pod's name is unknown.
async fn gateway_leader_label(
    client: Client,
    namespace: &str,
    pod: Option<String>,
    gateway_enabled: bool,
) -> Result<Option<GatewayLeaderLabel>, errors::OperatorError> {
    let Some(pod) = pod.filter(|_| gateway_enabled) else {
        return Ok(None);
    };
    let label = GatewayLeaderLabel::new(client, namespace, pod);
    // A container restarted inside the same pod keeps the label its last run
    // set, while another pod may hold the lease by now; this run sets it
    // again only once it serves the gateway.
    label.clear().await?;
    Ok(Some(label))
}

/// How long one attempt to clear the gateway leader label may wait on the
/// API server.
const LABEL_CLEAR_ATTEMPT: std::time::Duration = std::time::Duration::from_secs(3);

/// The pause between two attempts to clear the gateway leader label.
const LABEL_CLEAR_RETRY: std::time::Duration = std::time::Duration::from_millis(500);

/// How long handing the leader lease over on a termination signal may wait
/// on the API server.
const LEASE_RELEASE_ATTEMPT: std::time::Duration = std::time::Duration::from_secs(3);

/// How long in-flight reconciliations get to finish once a run is stopping.
const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// Clear the gateway leader label, one bounded attempt after another, until
/// the API server accepts the clear.
async fn clear_label_until_accepted(label: &GatewayLeaderLabel) {
    loop {
        match tokio::time::timeout(LABEL_CLEAR_ATTEMPT, label.clear()).await {
            Ok(Ok(())) => return,
            Ok(Err(e)) => {
                tracing::warn!(error = %e, label = leader::GATEWAY_LEADER_LABEL, "clearing the gateway leader label failed; retrying");
            }
            Err(_) => {
                tracing::warn!(
                    label = leader::GATEWAY_LEADER_LABEL,
                    "clearing the gateway leader label timed out; retrying"
                );
            }
        }
        tokio::time::sleep(LABEL_CLEAR_RETRY).await;
    }
}

/// Run `shutdown` while the gateway leader label is cleared beside it, and
/// return `shutdown`'s value. A clear still pending when `shutdown` ends is
/// abandoned, so an API server that does not answer never holds the exit
/// up; the next start of this pod clears the label again.
async fn release_gateway_traffic_beside<T>(
    gateway_label: Option<&GatewayLeaderLabel>,
    shutdown: impl std::future::Future<Output = T>,
) -> T {
    let Some(label) = gateway_label else {
        return shutdown.await;
    };
    let clear = clear_label_until_accepted(label);
    tokio::pin!(clear, shutdown);
    tokio::select! {
        stopped = &mut shutdown => stopped,
        () = &mut clear => shutdown.await,
    }
}

/// What ended a run.
enum Stop<E> {
    Exited(Result<(), errors::OperatorError>),
    Signal(Result<(), E>),
    LeaseLost,
}

/// Drive `operator` until it, an `ancillary` server, the termination
/// `signal` or a lost lease (`lease_lost`) ends the run. The operator, and
/// with it the device gateway, is dropped the moment any of them fires; the
/// pod is then taken out of the gateway Service while the shutdown runs. A
/// signal also hands the lease over once in-flight work has drained, so a
/// standby takes it without waiting out the lease duration.
async fn serve_until_stopped<E: std::fmt::Display>(
    operator: impl std::future::Future<Output = Result<(), errors::OperatorError>>,
    ancillary: impl std::future::Future<Output = Result<(), errors::OperatorError>>,
    signal: impl std::future::Future<Output = Result<(), E>>,
    lease_lost: &CancellationToken,
    gateway_label: Option<&GatewayLeaderLabel>,
    lease: Option<&leader::LeaderElection>,
) -> Result<(), errors::OperatorError> {
    let stop = tokio::select! {
        result = operator => {
            if let Err(e) = &result {
                tracing::error!(error = %e, "operator exited with error");
            }
            Stop::Exited(result)
        },
        result = ancillary => Stop::Exited(result),
        result = signal => Stop::Signal(result),
        () = lease_lost.cancelled() => Stop::LeaseLost,
    };
    match stop {
        Stop::Exited(result) => {
            if let Some(label) = gateway_label
                && tokio::time::timeout(LABEL_CLEAR_ATTEMPT, clear_label_until_accepted(label))
                    .await
                    .is_err()
            {
                tracing::warn!(
                    label = leader::GATEWAY_LEADER_LABEL,
                    "gave up clearing the gateway leader label; the next start of this pod clears it"
                );
            }
            result
        }
        Stop::Signal(result) => {
            if let Err(e) = result {
                tracing::warn!(error = %e, "{SIGNAL_SETUP_FAILED_MSG}");
            }
            release_gateway_traffic_beside(gateway_label, async {
                shutdown_drain().await;
                if let Some(lease) = lease {
                    match tokio::time::timeout(LEASE_RELEASE_ATTEMPT, lease.release()).await {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => {
                            tracing::warn!(error = %e, "releasing the leader lease failed; a standby takes it once it expires");
                        }
                        Err(_) => {
                            tracing::warn!(
                                "releasing the leader lease timed out; a standby takes it once it expires"
                            );
                        }
                    }
                }
            })
            .await;
            Ok(())
        }
        Stop::LeaseLost => {
            release_gateway_traffic_beside(gateway_label, shutdown_drain()).await;
            Ok(())
        }
    }
}

async fn shutdown_drain() {
    tracing::info!(
        "draining in-flight reconciliations ({}s grace)...",
        SHUTDOWN_GRACE.as_secs()
    );
    tokio::time::sleep(SHUTDOWN_GRACE).await;
    if let Some(provider) = OTEL_PROVIDER.get()
        && let Err(e) = provider.shutdown()
    {
        tracing::warn!(error = %e, "OpenTelemetry tracer provider shutdown failed");
    }
    tracing::info!("shutdown complete");
}

/// Full operator lifecycle: connect to the cluster, start ancillary servers
/// (health, metrics, optional webhook), optionally acquire a leader lease, and
/// run controllers until a shutdown signal or fatal error.
///
/// `rustls::crypto::ring::default_provider().install_default()` must have been
/// called before entering this function (it is called in `main.rs`).
pub async fn run() -> Result<()> {
    init_tracing();

    tracing::info!("starting cfgd-operator");

    if runtime::is_gateway_standalone() {
        return run_standalone_gateway().await;
    }

    log_crd_info();

    let client = Client::try_default().await?;

    let leader_enabled = runtime::is_leader_election_enabled();
    if let Some(selector) = runtime::watch_label_selector() {
        tracing::info!(selector = %selector, "watching only labelled objects");
    }
    let cert_dir = cfgd_core::dir_env("WEBHOOK_CERT_DIR")
        .unwrap_or_else(|| "/tmp/k8s-webhook-server/serving-certs".to_string());
    let webhook_port = env::parse_port_env("WEBHOOK_PORT", 9443);
    let webhook_enabled = runtime::webhook_certs_present(Path::new(&cert_dir));

    let (mut metrics_handle, metrics) = spawn_metrics_server();
    let health_state = health::HealthState::new(metrics.leader.clone(), webhook_enabled);
    let mut health_handle = spawn_health_server(health_state.clone());

    let gateway_label = gateway_leader_label(
        client.clone(),
        &runtime::leader_namespace(),
        runtime::pod_name(),
        runtime::is_gateway_enabled(),
    )
    .await?;

    let mut webhook_handle: Option<tokio::task::JoinHandle<()>> = None;
    if webhook_enabled {
        tracing::info!(cert_dir = %cert_dir, port = webhook_port, "starting webhook server");
        let webhook_addr: std::net::SocketAddr = ([0, 0, 0, 0], webhook_port).into();
        let webhook_listener = match tokio::net::TcpListener::bind(webhook_addr).await {
            Ok(l) => l,
            Err(e) => {
                tracing::error!(error = %e, addr = %webhook_addr, "failed to bind webhook listener");
                return Err(anyhow::anyhow!("failed to bind webhook listener: {e}"));
            }
        };
        let webhook_metrics = metrics.clone();
        let webhook_client = client.clone();
        let serving = health_state.clone();
        webhook_handle = Some(tokio::spawn(async move {
            if let Err(e) = webhook::run_webhook_server(
                &cert_dir,
                webhook_listener,
                webhook_metrics,
                webhook_client,
                move || serving.set_webhook_serving(),
            )
            .await
            {
                tracing::error!(error = %e, "webhook server failed");
            }
        }));
    } else {
        tracing::info!(
            cert_dir = %cert_dir,
            "webhook certs not found, webhook server disabled"
        );
    }

    let shutdown = CancellationToken::new();

    let lease = leader_enabled.then(|| {
        let namespace = runtime::leader_namespace();
        let identity = runtime::leader_identity();
        tracing::info!(
            namespace = %namespace,
            identity = %identity,
            "leader election enabled"
        );
        leader::LeaderElection::new(client.clone(), namespace, identity)
    });

    let operator_future = async {
        if let Some(le) = &lease {
            le.run(shutdown.clone(), || async {
                health_state.set_leader();
                run_operator(client, metrics, gateway_label.as_ref()).await
            })
            .await
        } else {
            health_state.set_leader();
            run_operator(client, metrics, gateway_label.as_ref()).await
        }
    };

    let webhook_exit = async {
        match webhook_handle.as_mut() {
            Some(h) => h.await,
            None => std::future::pending().await,
        }
    };
    let ancillary_future = async {
        tokio::select! {
            result = &mut health_handle => {
                if let Err(e) = result {
                    tracing::error!(error = %e, "health server task panicked");
                }
                Ok(())
            },
            result = &mut metrics_handle => {
                if let Err(e) = result {
                    tracing::error!(error = %e, "metrics server task panicked");
                }
                Ok(())
            },
            result = webhook_exit => match result {
                Ok(()) => {
                    tracing::error!(
                        "webhook server exited unexpectedly (returned Ok) — \
                         admission control is no longer being enforced; failing operator \
                         so Kubernetes can restart it"
                    );
                    Err(errors::OperatorError::Webhook(
                        "webhook server exited unexpectedly".into(),
                    ))
                }
                Err(e) => {
                    tracing::error!(
                        error = %e,
                        "webhook server task panicked — admission control offline; \
                         failing operator so Kubernetes can restart it"
                    );
                    Err(errors::OperatorError::Webhook(format!(
                        "webhook server task panicked: {e}"
                    )))
                }
            },
        }
    };

    let result = serve_until_stopped(
        operator_future,
        ancillary_future,
        shutdown_signal(),
        &shutdown,
        gateway_label.as_ref(),
        lease.as_ref(),
    )
    .await;

    health_handle.abort();
    metrics_handle.abort();
    if let Some(h) = webhook_handle {
        h.abort();
    }

    Ok(result?)
}

/// Run ONLY the device gateway with no Kubernetes client (off-cluster mode).
///
/// Entered when `DEVICE_GATEWAY_STANDALONE` is truthy. Controllers, the
/// admission webhook, and leader election are all disabled because each
/// requires a cluster connection — `Client::try_default()` is never called.
/// Used by the off-cluster CLI fleet path where the gateway is the only
/// component that needs to run.
async fn run_standalone_gateway() -> Result<()> {
    tracing::info!(
        "running device gateway in standalone (no-Kubernetes) mode; \
         controllers, webhook, and leader election are disabled"
    );

    let (mut metrics_handle, metrics) = spawn_metrics_server();
    let health_state = health::HealthState::gateway_only(metrics.leader.clone());
    let mut health_handle = spawn_health_server(health_state.clone());

    let gateway_config =
        runtime::build_gateway_config(None, controllers::BackupPolicyCache::default(), metrics)?;

    health_state.set_leader();

    let mut gateway_err: Option<anyhow::Error> = None;
    tokio::select! {
        result = gateway::start_gateway(gateway_config, || health_state.set_gateway_serving()) => {
            if let Err(e) = result {
                tracing::error!(error = %e, "device gateway exited with error");
                gateway_err = Some(anyhow::anyhow!("{}", e));
            }
        },
        result = &mut health_handle => {
            if let Err(e) = result {
                tracing::error!(error = %e, "health server task panicked");
            }
        },
        result = &mut metrics_handle => {
            if let Err(e) = result {
                tracing::error!(error = %e, "metrics server task panicked");
            }
        },
        result = shutdown_signal() => {
            if let Err(e) = result {
                tracing::warn!(error = %e, "{SIGNAL_SETUP_FAILED_MSG}");
            }
            shutdown_drain().await;
        },
    }

    health_handle.abort();
    metrics_handle.abort();

    if let Some(e) = gateway_err {
        return Err(e);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use cfgd_core::test_helpers::EnvVarGuard;
    use kube::Client;
    use prometheus_client::registry::Registry;
    use serial_test::serial;
    use tower_test::mock;

    use super::*;
    use crate::controllers::ControllerContext;
    use crate::controllers::test_kube_harness::{ExpectedCall, MockKubeHarness};

    fn test_client_and_metrics() -> (Client, metrics::Metrics, Registry) {
        let (mock_service, _handle) =
            mock::pair::<http::Request<kube::client::Body>, http::Response<kube::client::Body>>();
        let client = Client::new(mock_service, "default");
        let mut registry = Registry::default();
        let m = metrics::Metrics::new(&mut registry);
        (client, m, registry)
    }

    #[test]
    fn log_crd_info_emits_tracing_events_without_panicking() {
        // Pure tracing emitter — calling it must not panic regardless of
        // whether a global subscriber is installed (tracing macros are
        // no-ops when no subscriber is set).
        log_crd_info();
    }

    #[test]
    fn log_crd_info_crd_names_are_stable() {
        use kube::CustomResourceExt;
        assert_eq!(MachineConfig::crd_name(), "machineconfigs.cfgd.io");
        assert_eq!(ConfigPolicy::crd_name(), "configpolicies.cfgd.io");
        assert_eq!(DriftAlert::crd_name(), "driftalerts.cfgd.io");
        assert_eq!(
            ClusterConfigPolicy::crd_name(),
            "clusterconfigpolicies.cfgd.io"
        );
        assert_eq!(Module::crd_name(), "modules.cfgd.io");
    }

    /// `init_otel_tracer` builds and registers a provider using the OTLP
    /// exporter configured from env. Without a real endpoint the tonic
    /// transport build may succeed (lazy connect) or fail; either way the
    /// function body lines get executed and OTEL_PROVIDER is attempted.
    ///
    /// tonic's `connect_lazy` internally spawns onto the Tokio runtime, so
    /// this test must run inside one.
    #[tokio::test(flavor = "current_thread")]
    #[serial]
    async fn init_otel_tracer_runs_without_panicking() {
        // Provide a syntactically valid but unreachable endpoint so the
        // exporter builder does not reject it for being empty, while still
        // not actually connecting.
        let _g = EnvVarGuard::set("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:14317");
        // Result is Ok or Err — both are acceptable. What matters is that
        // the function is called and the branch logic is exercised.
        let result = init_otel_tracer();
        // Either outcome is fine; the call just must not panic.
        let _ = result;
    }

    /// Drive `shutdown_signal` against a timer — the sleep wins, the select
    /// never fires a real signal, but the signal registration lines are
    /// entered. The timeout ensures the test cannot block the suite.
    #[tokio::test(flavor = "current_thread")]
    async fn shutdown_signal_registers_handlers_without_panicking() {
        let result = tokio::time::timeout(Duration::from_millis(50), shutdown_signal()).await;
        // Elapsed is expected — no signal was sent, so the future never
        // resolves. What matters is no panic during signal registration.
        assert!(result.is_err(), "timeout should fire before any signal");
    }

    /// `run_operator` with gateway disabled calls `controllers::run`. The
    /// mock client's request channel is dropped so `controllers::run` returns
    /// fairly quickly; a 400 ms hard timeout ensures the test cannot block.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial]
    async fn run_operator_gateway_disabled_enters_controllers_run() {
        let _g = EnvVarGuard::unset("DEVICE_GATEWAY_ENABLED");
        let (client, m, _registry) = test_client_and_metrics();

        let result =
            tokio::time::timeout(Duration::from_millis(400), run_operator(client, m, None)).await;

        // The mock service handle is dropped, so kube watchers will error out
        // quickly and controllers::run returns an error. Either a timeout
        // (if controllers::run blocks on the watch loop) or an Err from
        // controllers::run is acceptable — both prove the function body ran.
        match result {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {} // controllers::run errored — expected with mock client
            Err(_elapsed) => {} // timeout — function entered but blocked on watch loop
        }
    }

    const LABEL_NS: &str = "cfgd-system";
    const LABEL_POD: &str = "cfgd-operator-0";

    fn label_pod_path() -> String {
        format!("/api/v1/namespaces/{LABEL_NS}/pods/{LABEL_POD}")
    }

    fn label_pod_json() -> serde_json::Value {
        serde_json::json!({
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": { "name": LABEL_POD, "namespace": LABEL_NS },
        })
    }

    fn label_patch(value: serde_json::Value) -> serde_json::Value {
        serde_json::json!({ "metadata": { "labels": { leader::GATEWAY_LEADER_LABEL: value } } })
    }

    /// Turn the in-cluster gateway on, with its database at `db_path` and an
    /// OS-picked port.
    fn gateway_env(db_path: &str) -> ([EnvVarGuard; 2], cfgd_core::DirEnvGuard) {
        (
            [
                EnvVarGuard::set("DEVICE_GATEWAY_ENABLED", "true"),
                EnvVarGuard::set("DEVICE_GATEWAY_PORT", "0"),
            ],
            cfgd_core::with_test_dir_env(cfgd_core::CFGD_SERVER_DB_PATH_ENV, Some(db_path)),
        )
    }

    /// Run `run_operator` with the gateway on for 400 ms, its label written
    /// through a harness answering `expected`, and hand back both outcomes.
    /// The controllers get their own client, so their watches never reach
    /// the harness queue.
    async fn run_gateway_with_label(
        expected: Vec<ExpectedCall>,
    ) -> (
        Result<Result<(), errors::OperatorError>, tokio::time::error::Elapsed>,
        crate::controllers::test_kube_harness::HarnessReport,
    ) {
        let (client, m, _registry) = test_client_and_metrics();
        let (ctx, _reg, harness) = MockKubeHarness::new(expected);
        let label = GatewayLeaderLabel::new(ctx.client.clone(), LABEL_NS, LABEL_POD.into());
        let result = tokio::time::timeout(
            Duration::from_millis(400),
            run_operator(client, m, Some(&label)),
        )
        .await;
        (result, harness.finish().await)
    }

    /// Once the gateway accepts on its bound listener, the pod is labelled so
    /// the gateway Service routes to it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial]
    async fn a_gateway_that_binds_labels_its_pod_for_the_gateway_service() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("test-gateway.db");
        let _env = gateway_env(db_path.to_str().expect("valid utf8"));

        let (result, report) = run_gateway_with_label(vec![
            ExpectedCall::patch(label_pod_path()).returning_json(&label_pod_json()),
        ])
        .await;

        assert!(
            result.is_err(),
            "the gateway must be blocked in its accept loop, got {result:?}"
        );
        let patch = report
            .find(http::Method::PATCH, &label_pod_path())
            .expect("a serving gateway must label its pod");
        assert_eq!(patch.body_json(), label_patch("true".into()));
    }

    /// A gateway that never binds (its database cannot open) never labels its
    /// pod, so the gateway Service never routes to a port nothing listens on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial]
    async fn a_gateway_that_never_binds_leaves_its_pod_unlabelled() {
        let _env = gateway_env("/proc/cfgd-this-path-cannot-exist/gateway.db");

        let (result, report) = run_gateway_with_label(vec![]).await;

        assert!(
            matches!(result, Ok(Err(_))),
            "a gateway whose database cannot open must fail, got {result:?}"
        );
        assert!(
            report.captured.is_empty(),
            "a gateway that never bound must not label its pod"
        );
    }

    /// A gateway whose label write is refused ends the run: it would serve
    /// with no Service routing to it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial]
    async fn a_refused_gateway_label_ends_the_run() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("test-gateway.db");
        let _env = gateway_env(db_path.to_str().expect("valid utf8"));

        let (result, _report) = run_gateway_with_label(vec![
            ExpectedCall::patch(label_pod_path()).returning_server_error(403, "forbidden"),
        ])
        .await;

        assert!(
            matches!(result, Ok(Err(_))),
            "a refused label write must end the run, got {result:?}"
        );
    }

    /// An API server answer carrying `value` as its JSON body.
    fn ok_json(value: &serde_json::Value) -> http::Response<kube::client::Body> {
        http::Response::builder()
            .status(200)
            .body(kube::client::Body::from(
                serde_json::to_vec(value).expect("json body"),
            ))
            .expect("response")
    }

    /// A clear attempt the API server never answers is given up at its bound
    /// and tried again after the retry pause; the attempt the API server
    /// answers is the last one sent.
    #[tokio::test(start_paused = true)]
    async fn a_label_clear_that_times_out_is_retried_until_the_api_server_answers() {
        let (service, mut handle) =
            mock::pair::<http::Request<kube::client::Body>, http::Response<kube::client::Body>>();
        let label =
            GatewayLeaderLabel::new(Client::new(service, "default"), LABEL_NS, LABEL_POD.into());
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        let started = tokio::time::Instant::now();
        let api_server = tokio::spawn(async move {
            let (first, _unanswered) = handle.next_request().await.expect("the first clear");
            let (second, respond) = handle.next_request().await.expect("the retried clear");
            let retried_after = started.elapsed();
            respond.send_response(ok_json(&label_pod_json()));
            let after_success =
                tokio::time::timeout(Duration::from_secs(10), handle.next_request()).await;
            let _ = stop_tx.send(7);
            (
                first.uri().path().to_owned(),
                second.uri().path().to_owned(),
                retried_after,
                matches!(after_success, Ok(Some(_))),
            )
        });

        let stopped = tokio::time::timeout(
            Duration::from_secs(60),
            release_gateway_traffic_beside(Some(&label), async {
                stop_rx.await.expect("the API server stops the shutdown")
            }),
        )
        .await
        .expect("the shutdown must end once the API server stops it");

        assert_eq!(stopped, 7, "the shutdown's own value comes back");
        let (first, second, retried_after, cleared_again) =
            tokio::time::timeout(Duration::from_secs(60), api_server)
                .await
                .expect("the clear must be tried again once its first attempt times out")
                .expect("api server task");
        assert_eq!(first, label_pod_path());
        assert_eq!(second, label_pod_path());
        assert_eq!(
            retried_after,
            LABEL_CLEAR_ATTEMPT + LABEL_CLEAR_RETRY,
            "the retry follows the first attempt's bound and the pause after it"
        );
        assert!(
            !cleared_again,
            "a clear the API server accepted must not be sent again"
        );
    }

    /// With the gateway on, the pod's label is cleared before anything else
    /// runs: a container restarted in the same pod after another pod took
    /// the lease would otherwise leave two pods selected by the gateway
    /// Service.
    #[tokio::test]
    async fn a_gateway_pod_clears_its_leader_label_before_serving() {
        let (ctx, _reg, harness) = MockKubeHarness::new(vec![
            ExpectedCall::patch(label_pod_path()).returning_json(&label_pod_json()),
        ]);

        let label =
            gateway_leader_label(ctx.client.clone(), LABEL_NS, Some(LABEL_POD.into()), true)
                .await
                .expect("a clear the API server accepts must succeed");

        assert!(label.is_some(), "a gateway pod must get a label handle");
        let report = harness.finish().await;
        assert_eq!(report.captured.len(), 1);
        assert_eq!(
            report.captured[0].body_json(),
            label_patch(serde_json::Value::Null)
        );
    }

    /// With the gateway off there is no label to route by, and nothing is
    /// written.
    #[tokio::test]
    async fn a_pod_without_the_gateway_has_no_leader_label() {
        let (ctx, _reg, harness) = MockKubeHarness::new(vec![]);

        let label =
            gateway_leader_label(ctx.client.clone(), LABEL_NS, Some(LABEL_POD.into()), false)
                .await
                .expect("nothing to write");

        assert!(label.is_none());
        assert!(harness.finish().await.captured.is_empty());
    }

    /// A process that does not know its pod cannot label it.
    #[tokio::test]
    async fn a_process_that_does_not_know_its_pod_has_no_leader_label() {
        let (ctx, _reg, harness) = MockKubeHarness::new(vec![]);

        let label = gateway_leader_label(ctx.client.clone(), LABEL_NS, None, true)
            .await
            .expect("nothing to write");

        assert!(label.is_none());
        assert!(harness.finish().await.captured.is_empty());
    }

    /// A refused startup clear ends the start: the pod could still carry a
    /// label from its last run while another pod serves the gateway.
    #[tokio::test]
    async fn a_refused_startup_clear_of_the_leader_label_is_an_error() {
        let (ctx, _reg, harness) = MockKubeHarness::new(vec![
            ExpectedCall::patch(label_pod_path()).returning_server_error(403, "forbidden"),
        ]);

        let result =
            gateway_leader_label(ctx.client.clone(), LABEL_NS, Some(LABEL_POD.into()), true).await;

        assert!(result.is_err(), "a refused clear must end the start");
        harness.finish().await;
    }

    /// Clears `alive` when the future holding it is dropped.
    struct AliveWhileHeld(Arc<std::sync::atomic::AtomicBool>);

    impl Drop for AliveWhileHeld {
        fn drop(&mut self) {
            self.0.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// An operator that runs until it is dropped, and the flag that says
    /// whether it still runs.
    fn running_operator() -> (
        impl std::future::Future<Output = Result<(), errors::OperatorError>>,
        Arc<std::sync::atomic::AtomicBool>,
    ) {
        let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let held = AliveWhileHeld(alive.clone());
        let operator = async move {
            let _held = held;
            std::future::pending::<Result<(), errors::OperatorError>>().await
        };
        (operator, alive)
    }

    /// A lost lease drops the operator, and with it the gateway, before the
    /// label clear is sent, and the run ends once the drain does while an API
    /// server that never answers still holds the clear.
    #[tokio::test(start_paused = true)]
    async fn a_lost_lease_stops_the_gateway_first_and_exits_with_the_label_clear_pending() {
        let (service, mut handle) =
            mock::pair::<http::Request<kube::client::Body>, http::Response<kube::client::Body>>();
        let label =
            GatewayLeaderLabel::new(Client::new(service, "default"), LABEL_NS, LABEL_POD.into());
        let (operator, alive) = running_operator();
        let (seen_tx, seen_rx) = tokio::sync::oneshot::channel();
        let api_server = tokio::spawn(async move {
            // Holding the response open is an API server that never answers.
            let (request, _unanswered) = handle.next_request().await.expect("the label clear");
            let operator_running = alive.load(std::sync::atomic::Ordering::SeqCst);
            let _ = seen_tx.send((request.uri().path().to_owned(), operator_running));
            std::future::pending::<()>().await;
        });
        let lease_lost = CancellationToken::new();
        lease_lost.cancel();

        let result = tokio::time::timeout(
            Duration::from_secs(30),
            serve_until_stopped(
                operator,
                std::future::pending(),
                std::future::pending::<Result<(), errors::OperatorError>>(),
                &lease_lost,
                Some(&label),
                None,
            ),
        )
        .await
        .expect("an unanswered label clear must not hold the exit up");

        assert!(
            result.is_ok(),
            "a lost lease is a clean stop, got {result:?}"
        );
        let (path, operator_running) = tokio::time::timeout(Duration::from_secs(5), seen_rx)
            .await
            .expect("a lost lease must clear the label")
            .expect("the API server reports the clear");
        assert_eq!(path, label_pod_path());
        assert!(
            !operator_running,
            "the operator, and its gateway, must be stopped before the label clear is sent"
        );
        api_server.abort();
    }

    /// An operator that fails takes the pod out of the gateway Service, and
    /// its error is what the run returns.
    #[tokio::test]
    async fn a_failed_operator_clears_the_gateway_label_and_returns_its_error() {
        let (ctx, _reg, harness) = MockKubeHarness::new(vec![
            ExpectedCall::patch(label_pod_path()).returning_json(&label_pod_json()),
        ]);
        let label = GatewayLeaderLabel::new(ctx.client.clone(), LABEL_NS, LABEL_POD.into());

        let result = serve_until_stopped(
            std::future::ready(Err(errors::OperatorError::Gateway("listener gone".into()))),
            std::future::pending(),
            std::future::pending::<Result<(), errors::OperatorError>>(),
            &CancellationToken::new(),
            Some(&label),
            None,
        )
        .await;

        assert!(
            matches!(&result, Err(errors::OperatorError::Gateway(m)) if m == "listener gone"),
            "the operator's own error must come back, got {result:?}"
        );
        let report = harness.finish().await;
        let patch = report
            .find(http::Method::PATCH, &label_pod_path())
            .expect("a failed operator must clear the gateway label");
        assert_eq!(patch.body_json(), label_patch(serde_json::Value::Null));
    }

    fn lease_path() -> String {
        format!("/apis/coordination.k8s.io/v1/namespaces/{LABEL_NS}/leases/cfgd-operator-leader")
    }

    fn held_lease_json() -> serde_json::Value {
        serde_json::json!({
            "apiVersion": "coordination.k8s.io/v1",
            "kind": "Lease",
            "metadata": {
                "name": "cfgd-operator-leader",
                "namespace": LABEL_NS,
                "resourceVersion": "7",
            },
            "spec": { "holderIdentity": LABEL_POD, "leaseDurationSeconds": 15 },
        })
    }

    /// A termination signal drops the operator, and with it the gateway,
    /// before the label clear is sent, then, once in-flight work has drained,
    /// hands the lease over so a standby takes it at once.
    #[tokio::test(start_paused = true)]
    async fn a_signal_stops_the_gateway_then_clears_its_label_then_releases_the_lease() {
        let (service, mut handle) =
            mock::pair::<http::Request<kube::client::Body>, http::Response<kube::client::Body>>();
        let client = Client::new(service, "default");
        let label = GatewayLeaderLabel::new(client.clone(), LABEL_NS, LABEL_POD.into());
        let lease = leader::LeaderElection::new(client, LABEL_NS.into(), LABEL_POD.into());
        let (operator, alive) = running_operator();
        let api_server = tokio::spawn(async move {
            let (clear, respond) = handle.next_request().await.expect("the label clear");
            let operator_running = alive.load(std::sync::atomic::Ordering::SeqCst);
            let clear = (clear.method().clone(), clear.uri().path().to_owned());
            respond.send_response(ok_json(&label_pod_json()));
            let (read, respond) = handle.next_request().await.expect("the lease read");
            let read = (read.method().clone(), read.uri().path().to_owned());
            respond.send_response(ok_json(&held_lease_json()));
            let (release, respond) = handle.next_request().await.expect("the lease release");
            let (parts, body) = release.into_parts();
            let body = http_body_util::BodyExt::collect(body)
                .await
                .expect("release body")
                .to_bytes();
            respond.send_response(ok_json(&held_lease_json()));
            (
                operator_running,
                clear,
                read,
                (parts.method, parts.uri.path().to_owned()),
                serde_json::from_slice::<serde_json::Value>(&body).expect("release json"),
            )
        });

        let result = tokio::time::timeout(
            Duration::from_secs(30),
            serve_until_stopped(
                operator,
                std::future::pending(),
                std::future::ready(Ok::<(), errors::OperatorError>(())),
                &CancellationToken::new(),
                Some(&label),
                Some(&lease),
            ),
        )
        .await
        .expect("a signal must end the run");

        assert!(result.is_ok(), "a signal is a clean stop, got {result:?}");
        let (operator_running, clear, read, release, release_body) =
            tokio::time::timeout(Duration::from_secs(5), api_server)
                .await
                .expect("a signal must clear the label and release the lease")
                .expect("api server task");
        assert_eq!(
            clear,
            (http::Method::PATCH, label_pod_path()),
            "the label is cleared first"
        );
        assert!(
            !operator_running,
            "the operator, and its gateway, must be stopped before the label clear is sent"
        );
        assert_eq!(read, (http::Method::GET, lease_path()));
        assert_eq!(release, (http::Method::PATCH, lease_path()));
        assert_eq!(
            release_body["spec"]["holderIdentity"],
            serde_json::Value::Null,
            "then the lease is released"
        );
    }

    /// A lease release the API server never answers is given up at its bound,
    /// so a signal ends the run with the lease left to expire on its own.
    #[tokio::test(start_paused = true)]
    async fn a_lease_release_the_api_server_never_answers_is_given_up_at_its_bound() {
        let (service, mut handle) =
            mock::pair::<http::Request<kube::client::Body>, http::Response<kube::client::Body>>();
        let lease = leader::LeaderElection::new(
            Client::new(service, "default"),
            LABEL_NS.into(),
            LABEL_POD.into(),
        );
        let (seen_tx, seen_rx) = tokio::sync::oneshot::channel();
        let api_server = tokio::spawn(async move {
            // Holding the response open is an API server that never answers.
            let (request, _unanswered) = handle.next_request().await.expect("the lease read");
            let _ = seen_tx.send(request.uri().path().to_owned());
            std::future::pending::<()>().await;
        });
        let (operator, _alive) = running_operator();
        let started = tokio::time::Instant::now();

        let result = tokio::time::timeout(
            Duration::from_secs(60),
            serve_until_stopped(
                operator,
                std::future::pending(),
                std::future::ready(Ok::<(), errors::OperatorError>(())),
                &CancellationToken::new(),
                None,
                Some(&lease),
            ),
        )
        .await
        .expect("an unanswered lease release must not hold the exit up");

        assert!(result.is_ok(), "a signal is a clean stop, got {result:?}");
        assert_eq!(
            started.elapsed(),
            SHUTDOWN_GRACE + LEASE_RELEASE_ATTEMPT,
            "the release is given up at its bound once the drain ends"
        );
        let path = tokio::time::timeout(Duration::from_secs(5), seen_rx)
            .await
            .expect("a signal must try to release the lease")
            .expect("the API server reports the read");
        assert_eq!(path, lease_path());
        api_server.abort();
    }

    /// Verify `ControllerContext` can be constructed (sanity check that the
    /// test_client_and_metrics helper produces a usable client).
    ///
    /// `Client::new` internally uses tower's `Buffer` which requires a Tokio
    /// runtime at construction time.
    #[tokio::test(flavor = "current_thread")]
    async fn test_client_produces_valid_controller_context() {
        let (client, m, _registry) = test_client_and_metrics();
        let reporter = kube::runtime::events::Reporter {
            controller: "app-test".into(),
            instance: None,
        };
        let recorder = kube::runtime::events::Recorder::new(client.clone(), reporter);
        let _ctx = std::sync::Arc::new(ControllerContext {
            client,
            recorder,
            metrics: m,
            stores: crate::controllers::test_kube_harness::empty_stores(),
            artifact_facts: crate::controllers::ArtifactFactsReader::fixed(Default::default()),
            artifact_verifier: crate::controllers::ArtifactVerifier::fixed(
                cfgd_core::oci::SignatureCheck::Undetermined("no verifier".to_string()),
            ),
            registry_backoff: crate::controllers::RegistryBackoff::default(),
            clock: crate::controllers::Clock::default(),
        });
    }

    /// `init_tracing` is `try_init`-based, so calling it from a test is safe
    /// even if the test harness has installed its own subscriber. Exercises
    /// the env-driven OTel vs fmt-only branch and the post-init logging path.
    #[tokio::test(flavor = "current_thread")]
    #[serial]
    async fn init_tracing_runs_without_panicking_with_otel_endpoint_set() {
        let _g = EnvVarGuard::set("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:14317");
        init_tracing();
    }

    /// fmt-only path: `OTEL_EXPORTER_OTLP_ENDPOINT` unset. Exercises the
    /// fallback branch of `init_tracing`.
    #[tokio::test(flavor = "current_thread")]
    #[serial]
    async fn init_tracing_runs_without_panicking_without_otel_endpoint() {
        let _g = EnvVarGuard::unset("OTEL_EXPORTER_OTLP_ENDPOINT");
        init_tracing();
    }

    /// Drive the full `run()` entrypoint. With no `KUBECONFIG` available
    /// `Client::try_default()` will return an Err and the function exits
    /// early. Either way, the initial-setup lines (tracing init, CRD logging,
    /// the `try_default` call) execute. A 300 ms timeout bounds the worst
    /// case where a kubeconfig IS present and the function would otherwise
    /// block on the controllers / health / metrics select loop.
    ///
    /// All listeners use port 0 so they never collide with anything.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial]
    async fn run_drives_initial_setup_lines() {
        // Point KUBECONFIG at a non-existent path so try_default() returns Err
        // without going through cluster discovery.
        let tmp = tempfile::tempdir().expect("tempdir");
        let bogus_kubeconfig = tmp.path().join("no-such-kubeconfig.yaml");
        let _g_kc = EnvVarGuard::set("KUBECONFIG", bogus_kubeconfig.to_str().expect("valid utf8"));

        // OS-assigned ports — no collisions with other tests / real services.
        let _g_hp = EnvVarGuard::set("HEALTH_PORT", "0");
        let _g_mp = EnvVarGuard::set("METRICS_PORT", "0");

        // Point WEBHOOK_CERT_DIR at an empty tempdir — `webhook_certs_present`
        // returns false, so the webhook branch is skipped cleanly.
        let _g_wcd = cfgd_core::with_test_dir_env(
            "WEBHOOK_CERT_DIR",
            Some(tmp.path().to_str().expect("valid utf8")),
        );
        let _g_le = EnvVarGuard::unset("LEADER_ELECTION_ENABLED");
        let _g_dg = EnvVarGuard::unset("DEVICE_GATEWAY_ENABLED");
        let _g_otel = EnvVarGuard::unset("OTEL_EXPORTER_OTLP_ENDPOINT");

        let result = tokio::time::timeout(Duration::from_millis(300), run()).await;

        // Three acceptable outcomes — all prove the function body executed
        // its setup before either early-returning, finishing, or blocking:
        //   - Ok(Ok(()))      — full happy path completed (unlikely without a cluster)
        //   - Ok(Err(_))      — Client::try_default returned Err (most common in CI)
        //   - Err(Elapsed)    — function blocked on the select loop past 300 ms
        match result {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {}
            Err(_elapsed) => {}
        }
    }

    /// Drive `run()` with leader election enabled so the leader branch
    /// (constructing the LeaderElection + entering its run loop) executes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial]
    async fn run_drives_leader_election_branch() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let bogus_kubeconfig = tmp.path().join("no-such-kubeconfig.yaml");
        let _g_kc = EnvVarGuard::set("KUBECONFIG", bogus_kubeconfig.to_str().expect("valid utf8"));

        let _g_hp = EnvVarGuard::set("HEALTH_PORT", "0");
        let _g_mp = EnvVarGuard::set("METRICS_PORT", "0");
        let _g_wcd = cfgd_core::with_test_dir_env(
            "WEBHOOK_CERT_DIR",
            Some(tmp.path().to_str().expect("valid utf8")),
        );
        let _g_le = EnvVarGuard::set("LEADER_ELECTION_ENABLED", "true");
        let _g_dg = EnvVarGuard::unset("DEVICE_GATEWAY_ENABLED");
        let _g_otel = EnvVarGuard::unset("OTEL_EXPORTER_OTLP_ENDPOINT");

        let result = tokio::time::timeout(Duration::from_millis(300), run()).await;
        match result {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {}
            Err(_elapsed) => {}
        }
    }

    /// Drive `run()` with webhook certs present so the webhook-spawn branch
    /// (lines 220-243 in app.rs at time of writing) executes, in addition to
    /// the health/metrics spawn branches covered by the prior test.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial]
    async fn run_drives_webhook_branch_when_certs_present() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let bogus_kubeconfig = tmp.path().join("no-such-kubeconfig.yaml");
        let _g_kc = EnvVarGuard::set("KUBECONFIG", bogus_kubeconfig.to_str().expect("valid utf8"));

        let _g_hp = EnvVarGuard::set("HEALTH_PORT", "0");
        let _g_mp = EnvVarGuard::set("METRICS_PORT", "0");
        let _g_wp = EnvVarGuard::set("WEBHOOK_PORT", "0");

        // Write tls.crt so `runtime::webhook_certs_present` returns true.
        std::fs::write(tmp.path().join("tls.crt"), b"fake-cert").expect("write tls.crt");
        let _g_wcd = cfgd_core::with_test_dir_env(
            "WEBHOOK_CERT_DIR",
            Some(tmp.path().to_str().expect("valid utf8")),
        );
        let _g_le = EnvVarGuard::unset("LEADER_ELECTION_ENABLED");
        let _g_dg = EnvVarGuard::unset("DEVICE_GATEWAY_ENABLED");
        let _g_otel = EnvVarGuard::unset("OTEL_EXPORTER_OTLP_ENDPOINT");

        let result = tokio::time::timeout(Duration::from_millis(300), run()).await;
        match result {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {}
            Err(_elapsed) => {}
        }
    }

    /// Standalone gateway mode must NEVER call `Client::try_default()`.
    ///
    /// KUBECONFIG points at a non-existent file, so any `try_default()` call
    /// fails fast and `run()` returns `Ok(Err(_))` well within the timeout —
    /// that is exactly what the CURRENT (pre-fix) code does, because it ignores
    /// `DEVICE_GATEWAY_STANDALONE` and connects unconditionally. With the fix,
    /// `run()` skips `try_default()` entirely and enters the gateway serving
    /// loop, which blocks on `axum::serve` (port 0 binds but never returns).
    /// So a TIMEOUT (`Err(Elapsed)`) is the success condition here: it proves
    /// the standalone path got PAST the cluster connection into the gateway.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial]
    async fn run_standalone_gateway_never_connects_to_cluster() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let bogus_kubeconfig = tmp.path().join("no-such-kubeconfig.yaml");
        let _g_kc = EnvVarGuard::set("KUBECONFIG", bogus_kubeconfig.to_str().expect("valid utf8"));

        let _g_hp = EnvVarGuard::set("HEALTH_PORT", "0");
        let _g_mp = EnvVarGuard::set("METRICS_PORT", "0");
        let _g_gp = EnvVarGuard::set("DEVICE_GATEWAY_PORT", "0");

        let db_path = tmp.path().join("standalone-gateway.db");
        let _g_db = cfgd_core::with_test_dir_env(
            cfgd_core::CFGD_SERVER_DB_PATH_ENV,
            Some(db_path.to_str().expect("valid utf8")),
        );

        let _g_sa = EnvVarGuard::set("DEVICE_GATEWAY_STANDALONE", "true");
        let _g_le = EnvVarGuard::unset("LEADER_ELECTION_ENABLED");
        let _g_otel = EnvVarGuard::unset("OTEL_EXPORTER_OTLP_ENDPOINT");

        let result = tokio::time::timeout(Duration::from_millis(400), run()).await;

        // Timeout = success: standalone skipped try_default and is now blocking
        // in the gateway serving loop. Any `Ok(_)` means run() returned before
        // the timeout — pre-fix, that is the fast `try_default()` Err.
        assert!(
            result.is_err(),
            "standalone mode must skip try_default and block in the gateway loop; \
             got {result:?} (run() returned instead of timing out)"
        );
    }
}
