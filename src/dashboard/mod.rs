//! Live browser dashboard for `fusillade run --dashboard`.
//!
//! Serves a single self-contained page plus two JSON endpoints:
//! - `GET /api/stats`: a snapshot of the run (merged aggregator report,
//!   elapsed time, worker counts, pause state), polled by the page.
//! - `POST /api/control`: pause, resume, stop or change the worker count.
//!
//! The server binds to localhost by default. Because any web page the user
//! has open can send requests to localhost, every API request must carry a
//! random per-run token (embedded in the served page, which other origins
//! cannot read) and a Host header naming the dashboard itself, which
//! blocks DNS-rebinding attacks.

use crate::engine::control::{ControlCommand, ControlState};
use crate::stats::{ReportStats, ShardedAggregator};
use axum::{
    extract::{Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Default address: k6's dashboard uses 5665, so pick a different port to
/// allow both to run side by side.
pub const DEFAULT_ADDR: &str = "127.0.0.1:5680";

const PAGE: &str = include_str!("dashboard.html");
const TOKEN_HEADER: &str = "x-fusillade-token";

#[derive(Clone)]
struct DashboardState {
    aggregator: Arc<ShardedAggregator>,
    control_state: Arc<ControlState>,
    control_tx: Arc<Mutex<Sender<ControlCommand>>>,
    started: Instant,
    total_duration: Option<Duration>,
    script_name: String,
    token: Arc<str>,
    allowed_hosts: Arc<Vec<String>>,
    finished: Arc<std::sync::atomic::AtomicBool>,
}

/// Handle to the running dashboard.
pub struct Dashboard {
    pub addr: SocketAddr,
    finished: Arc<std::sync::atomic::AtomicBool>,
}

impl Dashboard {
    /// Mark the run as finished so the page shows the final state.
    pub fn mark_finished(&self) {
        self.finished
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

#[derive(Serialize)]
struct Snapshot {
    script: String,
    elapsed_secs: f64,
    total_secs: Option<f64>,
    paused: bool,
    stopped: bool,
    finished: bool,
    workers_active: usize,
    workers_target: usize,
    report: ReportStats,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
enum ControlRequest {
    Pause,
    Resume,
    Stop,
    Ramp { workers: usize },
}

/// Hosts the page may be addressed by. For a loopback bind these are the
/// loopback names with the port; for any other bind the configured
/// address is also accepted.
fn allowed_hosts(addr: &SocketAddr) -> Vec<String> {
    let port = addr.port();
    let mut hosts = vec![
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
    ];
    if !addr.ip().is_loopback() && !addr.ip().is_unspecified() {
        hosts.push(addr.to_string());
    }
    hosts
}

fn host_allowed(headers: &HeaderMap, allowed: &[String], any_host: bool) -> bool {
    if any_host {
        return true;
    }
    headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .is_some_and(|h| allowed.iter().any(|a| a.eq_ignore_ascii_case(h)))
}

/// Constant-time comparison so the token cannot be guessed byte by byte.
fn token_matches(given: &str, expected: &str) -> bool {
    let (a, b) = (given.as_bytes(), expected.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn guard(State(state): State<DashboardState>, req: Request, next: Next) -> Response {
    // Unspecified binds (0.0.0.0) are reached under any name; the token
    // still protects the API.
    let any_host = state.allowed_hosts.is_empty();
    if !host_allowed(req.headers(), &state.allowed_hosts, any_host) {
        return (StatusCode::FORBIDDEN, "unexpected Host header").into_response();
    }
    if req.uri().path().starts_with("/api/") {
        let ok = req
            .headers()
            .get(TOKEN_HEADER)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|t| token_matches(t, &state.token));
        if !ok {
            return (StatusCode::UNAUTHORIZED, "missing or wrong dashboard token").into_response();
        }
    }
    next.run(req).await
}

async fn page(State(state): State<DashboardState>) -> impl IntoResponse {
    let html = PAGE.replace("__FUSILLADE_TOKEN__", &state.token);
    (
        [
            (header::CACHE_CONTROL, "no-store"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; img-src 'self' data:; frame-ancestors 'none'",
            ),
            (header::X_FRAME_OPTIONS, "DENY"),
        ],
        Html(html),
    )
}

async fn stats(State(state): State<DashboardState>) -> Json<Snapshot> {
    let aggregator = state.aggregator.clone();
    // Merging walks every shard; keep it off the async worker.
    let report = tokio::task::spawn_blocking(move || aggregator.merge().to_report())
        .await
        .unwrap_or_default();
    let cs = &state.control_state;
    Json(Snapshot {
        script: state.script_name.clone(),
        elapsed_secs: state
            .started
            .elapsed()
            .saturating_sub(cs.total_paused())
            .as_secs_f64(),
        total_secs: state.total_duration.map(|d| d.as_secs_f64()),
        paused: cs.is_paused(),
        stopped: cs.is_stopped(),
        finished: state.finished.load(std::sync::atomic::Ordering::SeqCst),
        workers_active: cs.active_workers(),
        workers_target: cs.get_target_workers(),
        report,
    })
}

async fn control(
    State(state): State<DashboardState>,
    Json(req): Json<ControlRequest>,
) -> Result<StatusCode, (StatusCode, &'static str)> {
    let cmd = match req {
        ControlRequest::Pause => ControlCommand::Pause,
        ControlRequest::Resume => ControlCommand::Resume,
        ControlRequest::Stop => ControlCommand::Stop,
        ControlRequest::Ramp { workers: 0 } => {
            return Err((StatusCode::BAD_REQUEST, "workers must be at least 1"))
        }
        ControlRequest::Ramp { workers } => ControlCommand::Ramp(workers),
    };
    let tx = state.control_tx.lock().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "control channel unavailable",
        )
    })?;
    tx.send(cmd)
        .map_err(|_| (StatusCode::GONE, "the test has finished"))?;
    Ok(StatusCode::NO_CONTENT)
}

fn router(state: DashboardState) -> Router {
    Router::new()
        .route("/", get(page))
        .route("/api/stats", get(stats))
        .route("/api/control", post(control))
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}

fn random_token() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Start the dashboard on its own thread and runtime. Returns once the
/// listener is bound, so a bad address fails before the test starts.
pub fn spawn(
    addr: &str,
    script_name: String,
    aggregator: Arc<ShardedAggregator>,
    control_state: Arc<ControlState>,
    control_tx: Sender<ControlCommand>,
    total_duration: Option<Duration>,
) -> anyhow::Result<Dashboard> {
    let addr: SocketAddr = addr
        .parse()
        .map_err(|e| anyhow::anyhow!("invalid --dashboard-addr '{addr}': {e}"))?;
    let std_listener = std::net::TcpListener::bind(addr)
        .map_err(|e| anyhow::anyhow!("could not start dashboard on {addr}: {e}"))?;
    std_listener.set_nonblocking(true)?;
    let bound = std_listener.local_addr()?;

    let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let state = DashboardState {
        aggregator,
        control_state,
        control_tx: Arc::new(Mutex::new(control_tx)),
        started: Instant::now(),
        total_duration,
        script_name,
        token: random_token().into(),
        allowed_hosts: Arc::new(if bound.ip().is_unspecified() {
            Vec::new()
        } else {
            allowed_hosts(&bound)
        }),
        finished: finished.clone(),
    };

    std::thread::Builder::new()
        .name("fusillade-dashboard".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    eprintln!("Dashboard runtime failed to start: {e}");
                    return;
                }
            };
            rt.block_on(async move {
                let listener = match tokio::net::TcpListener::from_std(std_listener) {
                    Ok(l) => l,
                    Err(e) => {
                        eprintln!("Dashboard listener failed: {e}");
                        return;
                    }
                };
                if let Err(e) = axum::serve(listener, router(state)).await {
                    eprintln!("Dashboard server error: {e}");
                }
            });
        })?;

    Ok(Dashboard {
        addr: bound,
        finished,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use tower::ServiceExt;

    fn test_state() -> (DashboardState, std::sync::mpsc::Receiver<ControlCommand>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let addr: SocketAddr = DEFAULT_ADDR.parse().unwrap();
        (
            DashboardState {
                aggregator: Arc::new(ShardedAggregator::new(4)),
                control_state: Arc::new(ControlState::new(3)),
                control_tx: Arc::new(Mutex::new(tx)),
                started: Instant::now(),
                total_duration: Some(Duration::from_secs(30)),
                script_name: "test.js".into(),
                token: "secret".into(),
                allowed_hosts: Arc::new(allowed_hosts(&addr)),
                finished: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            },
            rx,
        )
    }

    fn req(method: &str, path: &str, host: &str, token: Option<&str>, body: &str) -> Request {
        let mut b = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, host)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(t) = token {
            b = b.header(TOKEN_HEADER, t);
        }
        b.body(Body::from(body.to_string())).unwrap()
    }

    #[tokio::test]
    async fn page_embeds_token() {
        let (state, _rx) = test_state();
        let res = router(state)
            .oneshot(req("GET", "/", "127.0.0.1:5680", None, ""))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let html = String::from_utf8(body.to_vec()).unwrap();
        assert!(html.contains("\"secret\""));
        assert!(!html.contains("__FUSILLADE_TOKEN__"));
    }

    #[tokio::test]
    async fn api_requires_token() {
        let (state, _rx) = test_state();
        let app = router(state);
        let res = app
            .clone()
            .oneshot(req("GET", "/api/stats", "localhost:5680", None, ""))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        let res = app
            .oneshot(req(
                "GET",
                "/api/stats",
                "localhost:5680",
                Some("wrong!"),
                "",
            ))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn rejects_foreign_host_header() {
        let (state, _rx) = test_state();
        let res = router(state)
            .oneshot(req(
                "GET",
                "/api/stats",
                "evil.example:5680",
                Some("secret"),
                "",
            ))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn stats_snapshot_has_workers() {
        let (state, _rx) = test_state();
        state.control_state.set_active_workers(3);
        let res = router(state)
            .oneshot(req(
                "GET",
                "/api/stats",
                "127.0.0.1:5680",
                Some("secret"),
                "",
            ))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["workers_active"], 3);
        assert_eq!(v["script"], "test.js");
        assert_eq!(v["report"]["total_requests"], 0);
    }

    #[tokio::test]
    async fn control_sends_commands() {
        let (state, rx) = test_state();
        let app = router(state);
        for (body, expect) in [
            (r#"{"action":"pause"}"#, "Pause"),
            (r#"{"action":"resume"}"#, "Resume"),
            (r#"{"action":"ramp","workers":7}"#, "Ramp(7)"),
            (r#"{"action":"stop"}"#, "Stop"),
        ] {
            let res = app
                .clone()
                .oneshot(req(
                    "POST",
                    "/api/control",
                    "127.0.0.1:5680",
                    Some("secret"),
                    body,
                ))
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::NO_CONTENT, "{body}");
            assert_eq!(format!("{:?}", rx.try_recv().unwrap()), expect);
        }
        let res = app
            .oneshot(req(
                "POST",
                "/api/control",
                "127.0.0.1:5680",
                Some("secret"),
                r#"{"action":"ramp","workers":0}"#,
            ))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn token_compare() {
        assert!(token_matches("abc", "abc"));
        assert!(!token_matches("abd", "abc"));
        assert!(!token_matches("ab", "abc"));
    }
}
