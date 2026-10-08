//! End-to-end tests of the `fusillade` binary: distributed mode (a real
//! controller and worker, a test dispatched over the HTTP API, metrics flowing
//! back) and CLI exit codes.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_fusillade");
const TOKEN: &str = "test-cluster-token";

/// Kills the child process when dropped so failed tests don't leak servers.
struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn(args: &[&str]) -> Proc {
    Proc(
        Command::new(BIN)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn fusillade"),
    )
}

/// A port `p` where both `p` and `p + 1` are free (controller uses `p + 1` for gRPC).
fn free_port_pair() -> u16 {
    loop {
        let a = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = a.local_addr().unwrap().port();
        if port < u16::MAX && TcpListener::bind(("127.0.0.1", port + 1)).is_ok() {
            return port;
        }
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Tiny HTTP target that answers every request with 200.
fn start_target() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut buf = [0u8; 4096];
                while let Ok(n) = stream.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                }
            });
        }
    });
    url
}

fn wait_until(what: &str, timeout: Duration, mut cond: impl FnMut() -> bool) {
    let start = Instant::now();
    while !cond() {
        assert!(start.elapsed() < timeout, "timed out waiting for {}", what);
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn client() -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

#[test]
fn controller_dispatches_to_worker_and_receives_metrics() {
    let port = free_port_pair();
    let api = format!("http://127.0.0.1:{}", port);
    // Listen on the wildcard address like real deployments do; the worker must
    // still find the controller for metrics.
    let _controller = spawn(&[
        "controller",
        "--listen",
        &format!("0.0.0.0:{}", port),
        "--cluster-token",
        TOKEN,
    ]);
    let http = client();
    wait_until("controller", Duration::from_secs(10), || {
        http.get(format!("{}/api/workers", api)).send().is_ok()
    });

    let _worker = spawn(&[
        "worker",
        "--connect",
        &format!("127.0.0.1:{}", port + 1),
        "--cluster-token",
        TOKEN,
    ]);
    wait_until("worker registration", Duration::from_secs(10), || {
        http.get(format!("{}/api/workers", api))
            .send()
            .and_then(|r| r.json::<serde_json::Value>())
            .map(|v| v["workers"].as_array().is_some_and(|w| w.len() == 1))
            .unwrap_or(false)
    });

    let workers: serde_json::Value = http
        .get(format!("{}/api/workers", api))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_ne!(
        workers["workers"][0]["address"], "unknown",
        "worker should register with its hostname"
    );

    let target = start_target();
    let body = serde_json::json!({
        "script_content": format!(
            "export default function() {{ http.get('{}'); }}",
            target
        ),
        "config": { "workers": 2, "duration": "2s" }
    });

    // Without the token, dispatch is refused.
    let resp = http
        .post(format!("{}/api/dispatch", api))
        .json(&body)
        .send()
        .unwrap();
    assert_eq!(resp.status(), 401);

    let resp: serde_json::Value = http
        .post(format!("{}/api/dispatch", api))
        .bearer_auth(TOKEN)
        .json(&body)
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(resp["workers_dispatched"], 1, "dispatch response: {}", resp);

    wait_until("metrics at controller", Duration::from_secs(20), || {
        http.get(format!("{}/api/stats", api))
            .send()
            .and_then(|r| r.json::<serde_json::Value>())
            .map(|v| v["total_requests"].as_u64().unwrap_or(0) > 0)
            .unwrap_or(false)
    });
}

#[test]
fn controller_metrics_endpoint_requires_token() {
    let port = free_port_pair();
    let api = format!("http://127.0.0.1:{}", port);
    let _controller = spawn(&[
        "controller",
        "--listen",
        &format!("127.0.0.1:{}", port),
        "--cluster-token",
        TOKEN,
    ]);
    let http = client();
    wait_until("controller", Duration::from_secs(10), || {
        http.get(format!("{}/api/stats", api)).send().is_ok()
    });

    let batch = serde_json::json!({ "worker_id": 0, "metrics": [] });
    let resp = http
        .post(format!("{}/metrics", api))
        .json(&batch)
        .send()
        .unwrap();
    assert_eq!(resp.status(), 401);

    let resp = http
        .post(format!("{}/metrics", api))
        .bearer_auth(TOKEN)
        .json(&batch)
        .send()
        .unwrap();
    assert_eq!(resp.status(), 200);
}

#[test]
fn standalone_worker_start_requires_token() {
    let port = free_port();
    let addr = format!("127.0.0.1:{}", port);
    let _worker = spawn(&["worker", "--listen", &addr, "--cluster-token", TOKEN]);
    let http = client();
    let base = format!("http://{}", addr);
    wait_until("worker", Duration::from_secs(10), || {
        http.get(format!("{}/status", base)).send().is_ok()
    });

    let body = serde_json::json!({
        "script_content": "export default function() {}",
        "script_name": "t.js",
        "config": { "iterations": 1 },
        "controller_metrics_url": null,
        "assets": null
    });
    let resp = http
        .post(format!("{}/start", base))
        .json(&body)
        .send()
        .unwrap();
    assert_eq!(resp.status(), 401);

    let resp = http
        .post(format!("{}/start", base))
        .bearer_auth(TOKEN)
        .json(&body)
        .send()
        .unwrap();
    assert_eq!(resp.status(), 200);
}

/// `fusillade exec` must exit non-zero when the snippet throws (CI relies on it).
#[test]
fn exec_exit_code_reflects_script_errors() {
    let ok = Command::new(BIN).args(["exec", "1 + 1"]).output().unwrap();
    assert!(ok.status.success());

    let bad = Command::new(BIN)
        .args(["exec", "throw new Error('exec failed')"])
        .output()
        .unwrap();
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("exec failed"));
}

#[test]
fn controller_rejects_listen_port_without_room_for_grpc() {
    let out = Command::new(BIN)
        .args(["controller", "--listen", "127.0.0.1:65535"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("below 65535"));
}
