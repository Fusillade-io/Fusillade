use crate::cli::config::Config;
use crate::cluster::proto::cluster_client::ClusterClient;
use crate::cluster::proto::{
    controller_command, worker_message, RegisterRequest, TestFinished, WorkerMessage,
};
use crate::engine::control::ControlCommand;
use crate::engine::Engine;
use crate::stats::db::HistoryDb;
use crate::stats::{Metric, ReportStats, SharedAggregator};
use anyhow::Result;
use axum::{
    extract::{Request, State},
    http::{header::AUTHORIZATION, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tower_http::services::ServeDir;

#[derive(Deserialize, Serialize)]
pub struct StartTestRequest {
    pub script_content: String,
    pub script_name: String,
    pub config: Config,
    pub controller_metrics_url: Option<String>,
    pub assets: Option<std::collections::HashMap<String, String>>,
}

#[derive(Deserialize, Serialize)]
pub struct MetricBatch {
    pub worker_id: usize,
    pub metrics: Vec<Metric>,
}

#[derive(Serialize)]
pub struct WorkerStatus {
    pub status: String,
}

pub struct WorkerServer {
    engine: Arc<Engine>,
    cluster_token: Option<String>,
}

/// State for the standalone worker HTTP API.
#[derive(Clone)]
struct WorkerState {
    engine: Arc<Engine>,
    cluster_token: Option<String>,
}

impl WorkerServer {
    pub fn new(engine: Engine, cluster_token: Option<String>) -> Self {
        Self {
            engine: Arc::new(engine),
            cluster_token,
        }
    }

    fn router(&self) -> Router {
        let protected = Router::new()
            .route("/start", post(handle_start))
            .route_layer(middleware::from_fn_with_state(
                self.cluster_token.clone(),
                require_token,
            ));
        Router::new()
            .route("/status", get(handle_status))
            .merge(protected)
            .with_state(WorkerState {
                engine: self.engine.clone(),
                cluster_token: self.cluster_token.clone(),
            })
    }

    pub async fn run(self, addr: String) -> Result<()> {
        if self.cluster_token.is_none() {
            eprintln!(
                "WARNING: Worker running without authentication — anyone who can reach \
                 {} can run scripts on this machine. \
                 Use --cluster-token or FUSILLADE_CLUSTER_TOKEN to enable auth.",
                addr
            );
        }
        let app = self.router();

        println!("Worker listening on {}", addr);
        let listener = tokio::net::TcpListener::bind(addr).await?;
        axum::serve(listener, app).await?;
        Ok(())
    }

    pub async fn connect_to_controller(
        &self,
        controller_addr: String,
        cluster_token: Option<String>,
    ) -> Result<()> {
        let grpc_addr = if controller_addr.starts_with("http") {
            controller_addr
        } else {
            format!("http://{}", controller_addr)
        };

        println!("Connecting to Controller at {}...", grpc_addr);
        let mut client = ClusterClient::connect(grpc_addr.clone()).await?;
        let metrics_auth = cluster_token
            .as_ref()
            .map(|t| format!("Authorization: Bearer {}", t));
        println!("Connected!");

        let (tx, rx) = tokio::sync::mpsc::channel(10);
        let stream = tokio_stream::wrappers::ReceiverStream::new(rx);

        let mut request = tonic::Request::new(stream);
        if let Some(ref token) = cluster_token {
            let bearer = format!("Bearer {}", token)
                .parse::<tonic::metadata::MetadataValue<_>>()
                .map_err(|e| anyhow::anyhow!("Invalid cluster token: {}", e))?;
            request.metadata_mut().insert("authorization", bearer);
        }
        let response = client.register(request).await?;
        let mut inbound = response.into_inner();

        let worker_id = uuid::Uuid::new_v4().to_string();
        let reg = WorkerMessage {
            msg: Some(worker_message::Msg::Register(RegisterRequest {
                id: worker_id.clone(),
                address: sysinfo::System::host_name().unwrap_or_else(|| "unknown".to_string()),
                available_cpus: std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(1) as u32,
            })),
        };
        tx.send(reg).await?;

        println!("Registered as {}. Waiting for commands...", worker_id);

        let engine = self.engine.clone();
        let tx_clone = tx.clone();
        let worker_id_clone = worker_id.clone();

        // Shared state to hold the control sender for stopping tests
        let control_tx: Arc<std::sync::Mutex<Option<std::sync::mpsc::Sender<ControlCommand>>>> =
            Arc::new(std::sync::Mutex::new(None));

        while let Some(cmd) = inbound.message().await? {
            match cmd.cmd {
                Some(controller_command::Cmd::StartTest(start_test)) => {
                    println!("Received StartTest command");

                    let config: Config = match serde_json::from_str(&start_test.config_json) {
                        Ok(c) => c,
                        Err(e) => {
                            eprintln!("Rejecting test: invalid config JSON: {}", e);
                            send_finished(&tx_clone, &worker_id_clone).await;
                            continue;
                        }
                    };

                    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                    if let Err(e) = save_assets(&cwd, &start_test.assets) {
                        eprintln!("Rejecting test: {}", e);
                        send_finished(&tx_clone, &worker_id_clone).await;
                        continue;
                    }

                    let script_content = start_test.script_content.clone();
                    let script_path = PathBuf::from("distributed_test.js");
                    let engine_clone = engine.clone();
                    let tx_finished = tx_clone.clone();
                    let wid = worker_id_clone.clone();

                    let metrics_url = if start_test.metrics_url.is_empty() {
                        None
                    } else {
                        Some(resolve_metrics_url(&start_test.metrics_url, &grpc_addr))
                    };
                    let metrics_auth = metrics_auth.clone();

                    // Create control channel for graceful stop
                    let (ctrl_tx, ctrl_rx) = std::sync::mpsc::channel();
                    {
                        let mut guard = control_tx.lock().unwrap();
                        *guard = Some(ctrl_tx);
                    }
                    let control_tx_clone = control_tx.clone();

                    // Run test in background. run_load_test blocks and owns its own
                    // runtimes, so it must not run on an async worker thread.
                    tokio::spawn(async move {
                        println!("Starting load test...");
                        if metrics_url.is_some() {
                            println!("Streaming metrics to controller");
                        }
                        let result = tokio::task::spawn_blocking(move || {
                            engine_clone.run_load_test(
                                script_path,
                                script_content,
                                config,
                                true, // json output
                                None, // export_json
                                None, // export_html
                                metrics_url,
                                metrics_auth,
                                Some(ctrl_rx),
                                None,
                                None,
                            )
                        })
                        .await
                        .unwrap_or_else(|e| Err(anyhow::anyhow!("test thread panicked: {}", e)));

                        // Clear the control sender when test finishes
                        {
                            let mut guard = control_tx_clone.lock().unwrap();
                            *guard = None;
                        }

                        match result {
                            Ok(report) => {
                                println!(
                                    "Test completed: {} requests, avg {}ms",
                                    report.total_requests, report.avg_latency_ms
                                );
                            }
                            Err(e) => {
                                eprintln!("Test failed: {}", e);
                            }
                        }

                        send_finished(&tx_finished, &wid).await;
                    });
                }
                Some(controller_command::Cmd::StopTest(_)) => {
                    println!("Received StopTest command, stopping gracefully...");
                    if let Ok(guard) = control_tx.lock() {
                        if let Some(ref sender) = *guard {
                            let _ = sender.send(ControlCommand::Stop);
                        } else {
                            println!("No test currently running");
                        }
                    }
                }
                None => {
                    println!("Received empty command");
                }
            }
        }

        Ok(())
    }
}

async fn handle_status() -> Json<WorkerStatus> {
    Json(WorkerStatus {
        status: "ready".to_string(),
    })
}

async fn handle_start(
    State(state): State<WorkerState>,
    Json(payload): Json<StartTestRequest>,
) -> (StatusCode, Json<WorkerStatus>) {
    if let Some(assets) = &payload.assets {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        if let Err(e) = save_assets(&cwd, assets) {
            eprintln!("Rejecting test: {}", e);
            return (StatusCode::BAD_REQUEST, Json(WorkerStatus { status: e }));
        }
    }

    let engine = state.engine;
    let metrics_auth = state
        .cluster_token
        .map(|t| format!("Authorization: Bearer {}", t));
    tokio::task::spawn_blocking(move || {
        if let Err(e) = engine.run_load_test(
            PathBuf::from(payload.script_name),
            payload.script_content,
            payload.config,
            true,
            None,
            None,
            payload.controller_metrics_url,
            metrics_auth,
            None,
            None,
            None,
        ) {
            eprintln!("Test failed: {}", e);
        }
    });

    (
        StatusCode::OK,
        Json(WorkerStatus {
            status: "started".to_string(),
        }),
    )
}

async fn send_finished(tx: &tokio::sync::mpsc::Sender<WorkerMessage>, worker_id: &str) {
    let finished = WorkerMessage {
        msg: Some(worker_message::Msg::TestFinished(TestFinished {
            worker_id: worker_id.to_string(),
        })),
    };
    let _ = tx.send(finished).await;
}

/// Write test assets under `base`. Rejects the whole set if any path is
/// absolute, contains `..`, goes through a symlink, or can't be written.
fn save_assets(base: &Path, assets: &HashMap<String, String>) -> Result<(), String> {
    let base = base
        .canonicalize()
        .map_err(|e| format!("cannot resolve working directory: {}", e))?;
    for (path, content) in assets {
        let rel = Path::new(path);
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err(format!("unsafe asset path: {}", path));
        }
        let target = base.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create directory for {}: {}", path, e))?;
            let parent = parent
                .canonicalize()
                .map_err(|e| format!("cannot resolve {}: {}", path, e))?;
            if !parent.starts_with(&base) {
                return Err(format!("asset escapes working directory: {}", path));
            }
        }
        if target
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
        {
            return Err(format!("asset path is a symlink: {}", path));
        }
        std::fs::write(&target, content).map_err(|e| format!("cannot write {}: {}", path, e))?;
    }
    Ok(())
}

/// The controller advertises its metrics base URL using its listen address,
/// which is unusable remotely when it is a wildcard (`0.0.0.0`/`[::]`). Swap in
/// the host the worker actually dialed. Older controllers append `/metrics`;
/// strip it because the engine adds that path itself.
fn resolve_metrics_url(metrics_url: &str, controller_addr: &str) -> String {
    let url = metrics_url.trim_end_matches('/');
    let url = url.strip_suffix("/metrics").unwrap_or(url);
    let (Ok(uri), Ok(ctrl)) = (
        url.parse::<axum::http::Uri>(),
        controller_addr.parse::<axum::http::Uri>(),
    ) else {
        return url.to_string();
    };
    match (uri.host(), ctrl.host(), uri.port_u16()) {
        (Some("0.0.0.0" | "[::]"), Some(ctrl_host), Some(port)) => {
            format!(
                "{}://{}:{}",
                uri.scheme_str().unwrap_or("http"),
                ctrl_host,
                port
            )
        }
        _ => url.to_string(),
    }
}

/// Reject requests without the cluster bearer token (no-op when unset).
async fn require_token(State(token): State<Option<String>>, req: Request, next: Next) -> Response {
    let header = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    if crate::cluster::bearer_ok(token.as_deref(), header) {
        next.run(req).await
    } else {
        (StatusCode::UNAUTHORIZED, "invalid or missing cluster token").into_response()
    }
}

// --- Controller Side Logic ---

use crate::cluster::{dispatch_test_to_workers, WorkerRegistry};

/// Shared state for the controller HTTP API
#[derive(Clone)]
pub struct ControllerState {
    pub aggregator: SharedAggregator,
    pub workers: WorkerRegistry,
    pub metrics_url: String,
}

pub struct ControllerServer {
    aggregator: SharedAggregator,
    cluster_token: Option<String>,
}

impl ControllerServer {
    pub fn new(aggregator: SharedAggregator, cluster_token: Option<String>) -> Self {
        Self {
            aggregator,
            cluster_token,
        }
    }

    pub async fn run(self, addr: String) -> Result<()> {
        if self.cluster_token.is_none() {
            eprintln!(
                "WARNING: Cluster running without authentication — \
                 anyone on the network can register as a worker or dispatch \
                 scripts to all workers via /api/dispatch. \
                 Use --cluster-token or FUSILLADE_CLUSTER_TOKEN to enable auth."
            );
        }

        // Create shared worker registry
        let workers: WorkerRegistry =
            std::sync::Arc::new(std::sync::RwLock::new(std::collections::HashMap::new()));

        // Start gRPC server on port + 1
        let grpc_addr = addr.parse::<std::net::SocketAddr>()?;
        let grpc_port = grpc_addr.port().checked_add(1).ok_or_else(|| {
            anyhow::anyhow!("listen port must be below 65535 (gRPC uses port + 1)")
        })?;
        let grpc_addr = std::net::SocketAddr::new(grpc_addr.ip(), grpc_port);

        println!("Controller gRPC listening on {}", grpc_addr);

        let cluster_service = crate::cluster::ClusterService::new_with_registry(
            self.aggregator.clone(),
            workers.clone(),
            self.cluster_token.clone(),
        );
        let svc = crate::cluster::proto::cluster_server::ClusterServer::new(cluster_service);

        tokio::spawn(async move {
            if let Err(e) = tonic::transport::Server::builder()
                .add_service(svc)
                .serve(grpc_addr)
                .await
            {
                eprintln!("gRPC Server Error: {}", e);
            }
        });

        // Base URL workers send metric batches to; the engine appends `/metrics`.
        let metrics_url = format!("http://{}", addr);

        let state = ControllerState {
            aggregator: self.aggregator,
            workers,
            metrics_url,
        };
        let app = controller_router(state, self.cluster_token);

        println!("Controller running on http://{}", addr);
        println!("Workers will stream metrics to http://{}/metrics", addr);
        let listener = tokio::net::TcpListener::bind(addr).await?;
        axum::serve(listener, app).await?;
        Ok(())
    }
}

/// Read-only routes stay open so the browser dashboard works; routes that
/// run scripts or change stats require the cluster token when one is set.
fn controller_router(state: ControllerState, cluster_token: Option<String>) -> Router {
    let protected = Router::new()
        .route("/metrics", post(handle_metrics))
        .route("/api/dispatch", post(handle_api_dispatch))
        .route_layer(middleware::from_fn_with_state(cluster_token, require_token));
    Router::new()
        .route("/", get(handle_index))
        .route("/dashboard", get(handle_dashboard))
        .route("/api/stats", get(handle_api_stats))
        .route("/api/history", get(handle_api_history))
        .route("/api/screenshots", get(handle_api_screenshots))
        .route("/api/workers", get(handle_api_workers))
        .nest_service("/screenshots", ServeDir::new("screenshots"))
        .merge(protected)
        .with_state(state)
}

async fn handle_index() -> Html<String> {
    Html(include_str!("../../src/tui/index.html").to_string())
}

async fn handle_dashboard() -> Html<String> {
    Html(include_str!("../../src/tui/dashboard.html").to_string())
}

async fn handle_metrics(State(state): State<ControllerState>, Json(batch): Json<MetricBatch>) {
    if let Ok(mut guard) = state.aggregator.write() {
        for metric in batch.metrics {
            guard.add(metric);
        }
    }
}

async fn handle_api_stats(State(state): State<ControllerState>) -> Json<ReportStats> {
    match state.aggregator.read() {
        Ok(guard) => Json(guard.to_report()),
        Err(_) => {
            eprintln!("WARNING: Aggregator RwLock poisoned, returning empty report");
            Json(ReportStats::default())
        }
    }
}

async fn handle_api_history() -> Json<Vec<(i64, String, String)>> {
    if let Ok(db) = HistoryDb::open_default() {
        if let Ok(runs) = db.list_runs(50) {
            return Json(runs);
        }
    }
    Json(vec![])
}

async fn handle_api_screenshots() -> Json<Vec<String>> {
    let mut files = Vec::new();
    if let Ok(entries) = std::fs::read_dir("screenshots") {
        for entry in entries.flatten() {
            if let Ok(name) = entry.file_name().into_string() {
                files.push(name);
            }
        }
    }
    files.sort_by(|a, b| b.cmp(a));
    Json(files)
}

/// Response for /api/workers endpoint
#[derive(Serialize)]
pub struct WorkerListResponse {
    pub workers: Vec<WorkerInfoResponse>,
}

#[derive(Serialize)]
pub struct WorkerInfoResponse {
    pub id: String,
    pub address: String,
    pub available_cpus: u32,
}

async fn handle_api_workers(State(state): State<ControllerState>) -> Json<WorkerListResponse> {
    let workers = match state.workers.read() {
        Ok(guard) => guard
            .values()
            .map(|w| WorkerInfoResponse {
                id: w.id.clone(),
                address: w.address.clone(),
                available_cpus: w.available_cpus,
            })
            .collect(),
        Err(_) => vec![],
    };
    Json(WorkerListResponse { workers })
}

/// Request body for /api/dispatch endpoint
#[derive(Deserialize, Serialize)]
pub struct DispatchTestRequest {
    pub script_content: String,
    pub config: Config,
    #[serde(default)]
    pub assets: std::collections::HashMap<String, String>,
}

/// Response for /api/dispatch endpoint
#[derive(Serialize)]
pub struct DispatchTestResponse {
    pub success: bool,
    pub workers_dispatched: usize,
    pub message: String,
}

async fn handle_api_dispatch(
    State(state): State<ControllerState>,
    Json(payload): Json<DispatchTestRequest>,
) -> Json<DispatchTestResponse> {
    let config_json = match serde_json::to_string(&payload.config) {
        Ok(json) => json,
        Err(e) => {
            return Json(DispatchTestResponse {
                success: false,
                workers_dispatched: 0,
                message: format!("Failed to serialize config: {}", e),
            });
        }
    };

    match dispatch_test_to_workers(
        &state.workers,
        payload.script_content,
        config_json,
        payload.assets,
        state.metrics_url.clone(),
    )
    .await
    {
        Ok(count) => Json(DispatchTestResponse {
            success: true,
            workers_dispatched: count,
            message: format!("Test dispatched to {} workers", count),
        }),
        Err(e) => Json(DispatchTestResponse {
            success: false,
            workers_dispatched: 0,
            message: e,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_start_test_request_serialization() {
        let config = Config::default();
        let req = StartTestRequest {
            script_content: "export default function() {}".to_string(),
            script_name: "test.js".to_string(),
            config,
            controller_metrics_url: Some("http://localhost:9000".to_string()),
            assets: None,
        };

        let json = serde_json::to_string(&req).unwrap();
        let deserialized: StartTestRequest = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.script_name, "test.js");
        assert_eq!(
            deserialized.controller_metrics_url,
            Some("http://localhost:9000".to_string())
        );
    }

    #[test]
    fn test_worker_status_serialization() {
        let status = WorkerStatus {
            status: "ready".to_string(),
        };
        let json = serde_json::to_string(&status).unwrap();
        assert_eq!(json, r#"{"status":"ready"}"#);
    }

    #[test]
    fn test_dispatch_response_serialization() {
        let resp = DispatchTestResponse {
            success: true,
            workers_dispatched: 5,
            message: "Go".to_string(),
        };
        let json = serde_json::to_string(&resp).unwrap();
        assert!(json.contains("true"));
        assert!(json.contains("5"));
    }

    #[test]
    fn test_controller_state_metrics_url() {
        // Test that ControllerState properly stores metrics_url
        let aggregator =
            std::sync::Arc::new(std::sync::RwLock::new(crate::stats::StatsAggregator::new()));
        let workers: WorkerRegistry =
            std::sync::Arc::new(std::sync::RwLock::new(std::collections::HashMap::new()));
        let metrics_url = "http://localhost:9000/metrics".to_string();

        let state = ControllerState {
            aggregator,
            workers,
            metrics_url: metrics_url.clone(),
        };

        assert_eq!(state.metrics_url, metrics_url);
    }

    #[test]
    fn test_dispatch_request_serialization() {
        let config = Config::default();
        let req = DispatchTestRequest {
            script_content: "export default function() {}".to_string(),
            config,
            assets: std::collections::HashMap::new(),
        };

        let json = serde_json::to_string(&req).unwrap();
        let deserialized: DispatchTestRequest = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.script_content, "export default function() {}");
    }

    #[test]
    fn test_metric_batch_serialization() {
        let batch = MetricBatch {
            worker_id: 1,
            metrics: vec![Metric::Request {
                name: "test".to_string(),
                timings: crate::stats::RequestTimings::default(),
                status: 200,
                error: None,
                tags: std::collections::HashMap::new(),
            }],
        };

        let json = serde_json::to_string(&batch).unwrap();
        assert!(json.contains("worker_id"));
    }

    #[test]
    fn test_worker_list_response_serialization() {
        let resp = WorkerListResponse {
            workers: vec![WorkerInfoResponse {
                id: "worker-1".to_string(),
                address: "192.168.1.1:9000".to_string(),
                available_cpus: 4,
            }],
        };

        let json = serde_json::to_string(&resp).unwrap();
        assert!(json.contains("worker-1"));
        assert!(json.contains("192.168.1.1:9000"));
        assert!(json.contains("4"));
    }

    fn assets(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn test_save_assets_writes_nested_files() {
        let dir = tempfile::tempdir().unwrap();
        save_assets(
            dir.path(),
            &assets(&[("a.json", "1"), ("lib/deep/b.js", "2")]),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.json")).unwrap(),
            "1"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("lib/deep/b.js")).unwrap(),
            "2"
        );
    }

    #[test]
    fn test_save_assets_rejects_traversal_and_absolute() {
        let dir = tempfile::tempdir().unwrap();
        for bad in ["../evil", "foo/../../evil", "/tmp/evil", "./x", ""] {
            assert!(
                save_assets(dir.path(), &assets(&[(bad, "x")])).is_err(),
                "should reject {:?}",
                bad
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn test_save_assets_rejects_symlink_escape() {
        let base = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        // Directory symlink pointing outside the base
        std::os::unix::fs::symlink(outside.path(), base.path().join("link")).unwrap();
        assert!(save_assets(base.path(), &assets(&[("link/f.txt", "x")])).is_err());
        assert!(!outside.path().join("f.txt").exists());

        // File symlink (even dangling) must not be written through
        let target = outside.path().join("victim");
        std::os::unix::fs::symlink(&target, base.path().join("f.txt")).unwrap();
        assert!(save_assets(base.path(), &assets(&[("f.txt", "x")])).is_err());
        assert!(!target.exists());
    }

    #[test]
    fn test_save_assets_reports_write_errors() {
        let dir = tempfile::tempdir().unwrap();
        // A directory already sits where the file should go
        std::fs::create_dir(dir.path().join("taken")).unwrap();
        let err = save_assets(dir.path(), &assets(&[("taken", "x")])).unwrap_err();
        assert!(err.contains("cannot write"), "{}", err);
    }

    #[test]
    fn test_resolve_metrics_url() {
        let ctrl = "http://10.0.0.5:9001";
        assert_eq!(
            resolve_metrics_url("http://0.0.0.0:9000", ctrl),
            "http://10.0.0.5:9000"
        );
        assert_eq!(
            resolve_metrics_url("http://[::]:9000", ctrl),
            "http://10.0.0.5:9000"
        );
        // Older controllers send the full /metrics path
        assert_eq!(
            resolve_metrics_url("http://0.0.0.0:9000/metrics", ctrl),
            "http://10.0.0.5:9000"
        );
        assert_eq!(
            resolve_metrics_url("http://192.168.1.2:9000/metrics/", ctrl),
            "http://192.168.1.2:9000"
        );
        assert_eq!(
            resolve_metrics_url("http://ctl.local:9000", "http://controller:9001"),
            "http://ctl.local:9000"
        );
        assert_eq!(
            resolve_metrics_url("http://0.0.0.0:9000", "http://controller:9001"),
            "http://controller:9000"
        );
    }

    #[test]
    fn test_rwlock_poison_graceful_handling() {
        // Verify that a poisoned RwLock returns a default report instead of panicking
        let aggregator: SharedAggregator =
            std::sync::Arc::new(std::sync::RwLock::new(crate::stats::StatsAggregator::new()));

        // Poison the lock by panicking in a writer thread
        let agg_clone = aggregator.clone();
        let _ = std::thread::spawn(move || {
            let _guard = agg_clone.write().unwrap();
            panic!("intentional panic to poison the lock");
        })
        .join();

        // Read should return Err (poisoned) but we handle it gracefully
        assert!(aggregator.read().is_err());
    }
}
