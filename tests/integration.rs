//! End-to-end engine tests against a local HTTP server.
//!
//! These are the only tests that exercise the full pipeline: JS script ->
//! engine workers -> real sockets -> metrics aggregation -> final report.
//! The server lives on an ephemeral 127.0.0.1 port, so the suite is fully
//! hermetic (no httpbin.org).

use fusillade::cli::config::Config;
use fusillade::stats::ReportStats;
use fusillade::Engine;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Minimal HTTP/1.1 server with keep-alive, one thread per connection.
struct TestServer {
    /// Base URL, e.g. "http://127.0.0.1:34567"
    base_url: String,
    /// Total requests served across all connections.
    hits: Arc<AtomicUsize>,
}

impl TestServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_for_accept = hits.clone();

        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let hits = hits_for_accept.clone();
                std::thread::spawn(move || handle_connection(stream, hits));
            }
        });

        TestServer { base_url, hits }
    }
}

fn handle_connection(mut stream: TcpStream, hits: Arc<AtomicUsize>) {
    loop {
        // Read request head byte-by-byte until the blank line.
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            match stream.read(&mut byte) {
                Ok(0) => return,
                Ok(_) => {
                    head.push(byte[0]);
                    if head.ends_with(b"\r\n\r\n") {
                        break;
                    }
                }
                Err(_) => return,
            }
        }

        let head = String::from_utf8_lossy(&head).to_string();
        let request_line = head.lines().next().unwrap_or_default().to_string();
        let content_length = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())?
            })
            .unwrap_or(0);

        let mut body = vec![0u8; content_length];
        if content_length > 0 && stream.read_exact(&mut body).is_err() {
            return;
        }

        hits.fetch_add(1, Ordering::SeqCst);

        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or("");
        let path = parts.next().unwrap_or("/");

        let redirect_to: String;
        let (status_line, response_body, extra_header): (&str, Vec<u8>, &str) = match (method, path)
        {
            // /redirect-to/<host:port> redirects to that server's /echo-headers
            ("GET", p) if p.starts_with("/redirect-to/") => {
                redirect_to = format!(
                    "Location: http://{}/echo-headers\r\n",
                    &p["/redirect-to/".len()..]
                );
                ("302 Found", Vec::new(), redirect_to.as_str())
            }
            ("GET", "/ok") => ("200 OK", b"hello world".to_vec(), ""),
            ("GET", "/status/500") => ("500 Internal Server Error", b"oops".to_vec(), ""),
            ("POST", "/echo") => ("200 OK", body.clone(), ""),
            // Echoes the raw request head so tests can assert on sent headers.
            ("GET", "/echo-headers") => ("200 OK", head.clone().into_bytes(), ""),
            ("GET", "/redirect") => ("302 Found", Vec::new(), "Location: /ok\r\n"),
            // Sets a cookie on the redirect hop itself
            ("GET", "/redirect-set-cookie") => (
                "302 Found",
                Vec::new(),
                "Set-Cookie: hop=1; Path=/\r\nLocation: /echo-headers\r\n",
            ),
            ("GET", "/redirect-loop") => ("302 Found", Vec::new(), "Location: /redirect-loop\r\n"),
            ("GET", "/set-cookie") => (
                "200 OK",
                b"cookie set".to_vec(),
                "Set-Cookie: session=abc123; Path=/\r\n",
            ),
            // /set-worker-cookie/<id> sets a cookie identifying the caller
            ("GET", p) if p.starts_with("/set-worker-cookie/") => {
                redirect_to = format!(
                    "Set-Cookie: worker={}; Path=/\r\n",
                    &p["/set-worker-cookie/".len()..]
                );
                ("200 OK", b"ok".to_vec(), redirect_to.as_str())
            }
            ("GET", "/html") => (
                "200 OK",
                b"<html><body><h1 class=\"title\">Hello <b>World</b></h1></body></html>".to_vec(),
                "",
            ),
            ("GET", "/slow") => {
                std::thread::sleep(std::time::Duration::from_secs(3));
                ("200 OK", b"finally".to_vec(), "")
            }
            _ => ("404 Not Found", b"not found".to_vec(), ""),
        };

        let header = format!(
            "HTTP/1.1 {}\r\nContent-Length: {}\r\nContent-Type: text/plain\r\n{}Connection: keep-alive\r\n\r\n",
            status_line,
            response_body.len(),
            extra_header
        );
        if stream.write_all(header.as_bytes()).is_err() || stream.write_all(&response_body).is_err()
        {
            return;
        }
    }
}

/// Engine runs spawn worker threads and a may green-thread pool; serialize
/// them so parallel #[test] threads don't share schedulers mid-run.
static ENGINE_LOCK: Mutex<()> = Mutex::new(());

fn run_script(script: String, config: Config) -> ReportStats {
    run_script_timed(script, config).0
}

/// Like `run_script`, but also returns how long the engine run itself took
/// (excluding time spent waiting on ENGINE_LOCK behind other tests).
fn run_script_timed(script: String, config: Config) -> (ReportStats, std::time::Duration) {
    let _guard = ENGINE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let start = std::time::Instant::now();
    let engine = Arc::new(Engine::new().expect("engine"));
    let report = engine
        .run_load_test(
            PathBuf::from("integration_test.js"),
            script,
            config,
            true, // json_output: keep test output machine-shaped
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .expect("load test run");
    (report, start.elapsed())
}

fn iterations_config(workers: usize, iterations: u64) -> Config {
    Config {
        workers: Some(workers),
        iterations: Some(iterations),
        ..Default::default()
    }
}

#[test]
fn full_run_reports_exact_request_count_statuses_and_checks() {
    let server = TestServer::start();
    let script = format!(
        r#"
export default function () {{
    let res = http.get('{base}/ok');
    check(res, {{
        'status is 200': (r) => r.status === 200,
        'body is hello': (r) => r.body === 'hello world',
    }});
}}
"#,
        base = server.base_url
    );

    // 2 workers x 3 iterations x 1 request = exactly 6 requests
    let report = run_script(script, iterations_config(2, 3));

    assert_eq!(report.total_requests, 6);
    assert_eq!(report.status_codes.get(&200), Some(&6));
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
    assert_eq!(report.checks.get("status is 200"), Some(&(6, 6)));
    assert_eq!(report.checks.get("body is hello"), Some(&(6, 6)));
    assert_eq!(server.hits.load(Ordering::SeqCst), 6);
    assert!(report.avg_latency_ms > 0.0);
    assert!(report.total_data_received > 0);
    // Repeated requests to one host reuse the per-thread connection pool
    assert!(report.pool_hits > 0, "expected pooled connection reuse");
    assert_eq!(report.pool_hits + report.pool_misses, 6);
}

#[test]
fn failing_checks_are_counted_as_failures_not_dropped() {
    let server = TestServer::start();
    let script = format!(
        r#"
export default function () {{
    let res = http.get('{base}/ok');
    check(res, {{
        'always passes': (r) => r.status === 200,
        'always fails': () => false,
    }});
}}
"#,
        base = server.base_url
    );

    let report = run_script(script, iterations_config(1, 4));

    // Checks are stored as (total, passes)
    assert_eq!(report.checks.get("always passes"), Some(&(4, 4)));
    assert_eq!(report.checks.get("always fails"), Some(&(4, 0)));
}

#[test]
fn post_body_round_trips_through_engine_and_server() {
    let server = TestServer::start();
    let script = format!(
        r#"
export default function () {{
    let res = http.post('{base}/echo', 'ping-pong-payload', {{
        headers: {{ 'Content-Type': 'text/plain' }},
    }});
    check(res, {{
        'echo status 200': (r) => r.status === 200,
        'echo body matches': (r) => r.body === 'ping-pong-payload',
    }});
}}
"#,
        base = server.base_url
    );

    let report = run_script(script, iterations_config(1, 2));

    assert_eq!(report.checks.get("echo status 200"), Some(&(2, 2)));
    assert_eq!(report.checks.get("echo body matches"), Some(&(2, 2)));
    assert!(report.total_data_sent > 0);
}

#[test]
fn non_2xx_statuses_are_tracked_per_code() {
    let server = TestServer::start();
    let script = format!(
        r#"
export default function () {{
    http.get('{base}/status/500');
}}
"#,
        base = server.base_url
    );

    let report = run_script(script, iterations_config(1, 2));

    assert_eq!(report.total_requests, 2);
    assert_eq!(report.status_codes.get(&500), Some(&2));
}

#[test]
fn request_timeout_yields_status_zero() {
    let server = TestServer::start();
    let script = format!(
        r#"
export default function () {{
    let res = http.get('{base}/slow', {{ timeout: '300ms' }});
    check(res, {{
        'timed out with status 0': (r) => r.status === 0,
    }});
}}
"#,
        base = server.base_url
    );

    let report = run_script(script, iterations_config(1, 1));

    assert_eq!(report.checks.get("timed out with status 0"), Some(&(1, 1)));
}

#[test]
fn duration_based_run_terminates_and_generates_load() {
    let server = TestServer::start();
    let script = format!(
        r#"
export default function () {{
    http.get('{base}/ok');
}}
"#,
        base = server.base_url
    );

    let config = Config {
        workers: Some(2),
        duration: Some("1s".to_string()),
        ..Default::default()
    };
    let (report, elapsed) = run_script_timed(script, config);

    // The run must stop on its own shortly after the configured duration
    // (generous bound: engine teardown takes a few seconds).
    assert!(
        elapsed < std::time::Duration::from_secs(30),
        "duration-based run did not terminate promptly (took {elapsed:?})"
    );
    assert!(report.total_requests > 0, "no load was generated");
    assert_eq!(
        report.status_codes.get(&200),
        Some(&report.total_requests),
        "all requests should be 200s: {:?}",
        report.status_codes
    );
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
}

#[test]
fn redirects_are_followed_by_default() {
    let server = TestServer::start();
    let script = format!(
        r#"
export default function () {{
    let res = http.get('{base}/redirect');
    check(res, {{
        'lands on 200': (r) => r.status === 200,
        'final body served': (r) => r.body === 'hello world',
    }});
}}
"#,
        base = server.base_url
    );

    let report = run_script(script, iterations_config(1, 1));

    assert_eq!(report.checks.get("lands on 200"), Some(&(1, 1)));
    assert_eq!(report.checks.get("final body served"), Some(&(1, 1)));
    // Redirect + follow-up both hit the server
    assert_eq!(server.hits.load(Ordering::SeqCst), 2);
}

/// Documented wrapper APIs: http.setDefaults, object-form http.request,
/// http.batch with onProgress, request/response hooks, and pure helpers
/// (http.url, formEncode, basicAuth, bearerToken). One engine run keeps the
/// suite fast.
#[test]
fn wrapper_apis_defaults_hooks_batch_and_helpers() {
    let server = TestServer::start();
    let script = format!(
        r#"
export default function () {{
    // setDefaults applies to subsequent requests
    http.setDefaults({{ headers: {{ 'X-Api-Key': 'sekrit' }} }});
    let r1 = http.get('{base}/echo-headers');
    check(r1, {{
        'default header sent': (r) => r.body.includes('X-Api-Key: sekrit'),
    }});

    // per-request headers override defaults
    let r2 = http.get('{base}/echo-headers', {{ headers: {{ 'X-Api-Key': 'override' }} }});
    check(r2, {{
        'override header wins': (r) => r.body.includes('X-Api-Key: override'),
    }});

    // object-form http.request
    let r3 = http.request({{
        method: 'POST',
        url: '{base}/echo',
        body: 'obj-form',
        headers: {{ 'Content-Type': 'text/plain' }},
    }});
    check(r3, {{
        'object form posts body': (r) => r.body === 'obj-form',
    }});

    // batch with progress callback
    let progress = [];
    let results = http.batch([
        {{ method: 'GET', url: '{base}/ok' }},
        {{ method: 'GET', url: '{base}/ok' }},
    ], function (done, total) {{ progress.push(done + '/' + total); }});
    check(results, {{
        'batch returns both responses': (rs) =>
            rs.length === 2 && rs[0].status === 200 && rs[1].status === 200,
    }});
    check(progress.join(','), {{
        'progress callback fired per request': (p) => p === '1/2,2/2',
    }});

    // hooks: beforeRequest mutates outgoing headers, afterResponse observes status
    let seenStatus = 0;
    http.addHook('beforeRequest', (req) => {{ req.headers['X-Hooked'] = 'yes'; }});
    http.addHook('afterResponse', (res) => {{ seenStatus = res.status; }});
    let r4 = http.get('{base}/echo-headers');
    http.clearHooks();
    check(r4, {{
        'hook header sent': (r) => r.body.includes('X-Hooked: yes'),
    }});
    check(seenStatus, {{
        'afterResponse saw status': (s) => s === 200,
    }});

    // pure helpers
    check(http.url('{base}/ok', {{ a: '1', b: 'x y' }}), {{
        'url builder encodes params': (u) => u === '{base}/ok?a=1&b=x%20y',
    }});
    check(http.formEncode({{ a: '1', b: 'x y' }}), {{
        'form encode': (s) => s === 'a=1&b=x%20y',
    }});
    check(http.basicAuth('user', 'pass'), {{
        'basic auth helper': (v) => v === 'Basic dXNlcjpwYXNz',
    }});
    check(http.bearerToken('tok'), {{
        'bearer token helper': (v) => v === 'Bearer tok',
    }});
}}
"#,
        base = server.base_url
    );

    let report = run_script(script, iterations_config(1, 1));

    let expected_passing = [
        "default header sent",
        "override header wins",
        "object form posts body",
        "batch returns both responses",
        "progress callback fired per request",
        "hook header sent",
        "afterResponse saw status",
        "url builder encodes params",
        "form encode",
        "basic auth helper",
        "bearer token helper",
    ];
    for name in expected_passing {
        assert_eq!(
            report.checks.get(name),
            Some(&(1, 1)),
            "check '{name}' did not pass: {:?}",
            report.checks
        );
    }
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
}

/// Documented cookie behavior: automatic Set-Cookie capture/resend plus the
/// manual http.cookieJar() API (set/get/cookiesForUrl/delete/clear).
#[test]
fn cookie_jar_automatic_and_manual_management() {
    let server = TestServer::start();
    let script = format!(
        r#"
export default function () {{
    // Server sets a cookie; the response object exposes it
    let r1 = http.get('{base}/set-cookie');
    check(r1, {{
        'response exposes cookie': (r) =>
            r.cookies['session'] && r.cookies['session'].value === 'abc123',
    }});

    // The cookie is automatically resent on the next request
    let r2 = http.get('{base}/echo-headers');
    check(r2, {{
        'cookie auto resent': (r) => r.body.includes('session=abc123'),
    }});

    // Manual jar reads
    let jar = http.cookieJar();
    check(jar.get('{base}', 'session'), {{
        'jar.get finds cookie': (c) => c !== null && c.value === 'abc123',
    }});

    // Manual set is sent on subsequent requests
    jar.set('{base}', 'manual', 'xyz', {{ path: '/' }});
    let r3 = http.get('{base}/echo-headers');
    check(r3, {{
        'manual cookie sent': (r) => r.body.includes('manual=xyz'),
    }});
    check(jar.cookiesForUrl('{base}/'), {{
        'two cookies for url': (cs) => cs.length === 2,
    }});

    // Delete removes only the named cookie
    jar.delete('{base}', 'session');
    let r4 = http.get('{base}/echo-headers');
    check(r4, {{
        'deleted cookie not sent': (r) => !r.body.includes('session=abc123'),
        'remaining cookie still sent': (r) => r.body.includes('manual=xyz'),
    }});

    // Clear empties the jar entirely
    jar.clear();
    let r5 = http.get('{base}/echo-headers');
    check(r5, {{
        'no cookies after clear': (r) => !r.body.includes('Cookie:'),
    }});
}}
"#,
        base = server.base_url
    );

    let report = run_script(script, iterations_config(1, 1));

    let expected_passing = [
        "response exposes cookie",
        "cookie auto resent",
        "jar.get finds cookie",
        "manual cookie sent",
        "two cookies for url",
        "deleted cookie not sent",
        "remaining cookie still sent",
        "no cookies after clear",
    ];
    for name in expected_passing {
        assert_eq!(
            report.checks.get(name),
            Some(&(1, 1)),
            "check '{name}' did not pass: {:?}",
            report.checks
        );
    }
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
}

/// k6 scripts keep working: `group()` returns its callback's value, `__VU`
/// and `__ITER` are defined, and a single-stage `ramping-vus` scenario with
/// no explicit duration runs for the length of its stage.
#[test]
fn k6_style_script_runs() {
    let server = TestServer::start();
    let script = format!(
        r#"
export default function () {{
    const res = group('browse', () => http.get('{base}/ok'));
    check(res, {{ 'group returns the response': (r) => r && r.status === 200 }});
    check(__VU, {{ '__VU is a 1-based number': (v) => typeof v === 'number' && v >= 1 }});
    check(__ITER, {{ '__ITER is a number': (v) => typeof v === 'number' && v >= 0 }});
}}
"#,
        base = server.base_url
    );
    let config: Config = serde_json::from_value(serde_json::json!({
        "scenarios": {
            "ramp": { "executor": "ramping-vus", "stages": [{ "duration": "1s", "target": 2 }] }
        }
    }))
    .unwrap();

    let (report, elapsed) = run_script_timed(script, config);
    assert!(
        report.total_requests > 0,
        "single-stage ramp ran no requests"
    );
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
    assert_eq!(report.failed_iterations, 0);
    for (name, (passed, total)) in &report.checks {
        assert!(
            *total > 0 && passed == total,
            "check '{name}': {passed}/{total}"
        );
    }
    assert_eq!(report.checks.len(), 3);
    assert!(
        elapsed < std::time::Duration::from_secs(8),
        "scenario should last about as long as its stage, took {elapsed:?}"
    );
}

/// With an iteration budget the duration is only a cap: the run ends when
/// every worker has finished its iterations instead of idling until the
/// duration elapses.
#[test]
fn iterations_run_ends_when_workers_finish() {
    let server = TestServer::start();
    let script = format!(
        "export default function () {{ http.get('{base}/ok'); }}",
        base = server.base_url
    );
    let config = Config {
        workers: Some(4),
        iterations: Some(2),
        duration: Some("60s".to_string()),
        ..Default::default()
    };
    let (report, elapsed) = run_script_timed(script, config);
    assert_eq!(report.total_requests, 8);
    assert!(
        elapsed < std::time::Duration::from_secs(30),
        "run idled until the duration cap: {elapsed:?}"
    );
}

/// Workers resume from sleep() on the runtime's timer thread; unless they
/// move back to the worker pool right away, everything after the sleep is
/// serialised there and a 20 ms sleep stretched to about 100 ms.
#[test]
fn sleep_does_not_serialise_workers() {
    let server = TestServer::start();
    let script = format!(
        "export default function () {{ sleep(0.02); http.get('{base}/ok'); }}",
        base = server.base_url
    );
    // 20 iterations of a 20 ms sleep: about 2 s with engine start-up in a
    // debug build; over 40 s when wake-ups are serialised.
    let (report, elapsed) = run_script_timed(script, iterations_config(50, 20));
    assert_eq!(report.total_requests, 1000);
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "sleeping workers were serialised: {elapsed:?}"
    );
}

/// Each worker has its own cookie jar. Workers are green threads sharing
/// carrier threads; a jar stored per OS thread leaked cookies between
/// workers whenever one yielded (sleep) between setting and using a cookie.
#[test]
fn cookie_jars_are_isolated_between_workers() {
    let server = TestServer::start();
    let script = format!(
        r#"
export default function () {{
    const me = String(__WORKER_ID);
    http.get('{base}/set-worker-cookie/' + me);
    sleep(0.005); // yield the carrier thread to other workers
    const r = http.get('{base}/echo-headers');
    check(r, {{
        'only own cookie sent': (res) => res.body.includes('worker=' + me + '\r\n')
            || res.body.includes('worker=' + me + ';'),
    }});
}}
"#,
        base = server.base_url
    );

    // More workers than carrier threads (capped at 128), so workers share carriers.
    let workers = 160;
    let iterations = 2;
    let report = run_script(script, iterations_config(workers, iterations));

    let total = (workers as u64 * iterations) as usize;
    assert_eq!(
        report.checks.get("only own cookie sent"),
        Some(&(total, total)),
        "cookies leaked between workers: {:?}",
        report.checks
    );
}

/// http.file() markers expand into multipart file parts, via FormData and
/// as a bare body.
#[test]
fn http_file_builds_multipart_uploads() {
    // open() resolves relative paths against the process cwd
    let fixture = "itest_upload_fixture.txt";
    std::fs::write(fixture, "file-payload-123").expect("write fixture");

    let server = TestServer::start();
    let script = format!(
        r#"
export default function () {{
    const fd = new FormData();
    fd.append('field1', 'plain-value');
    fd.append('upload', http.file('{fixture}', 'data.txt', 'text/plain'));
    let res = http.post('{base}/echo', fd.body(), {{
        headers: {{ 'Content-Type': fd.contentType() }},
    }});
    check(res, {{
        'multipart has plain field': (r) =>
            r.body.includes('name="field1"') && r.body.includes('plain-value'),
        'multipart has file part': (r) =>
            r.body.includes('filename="data.txt"') &&
            r.body.includes('Content-Type: text/plain') &&
            r.body.includes('file-payload-123'),
    }});

    // A bare http.file() body is wrapped into multipart automatically
    let res2 = http.post('{base}/echo', http.file('{fixture}'));
    check(res2, {{
        'bare marker auto multipart': (r) =>
            r.body.includes('filename="{fixture}"') &&
            r.body.includes('file-payload-123'),
    }});
}}
"#,
        fixture = fixture,
        base = server.base_url
    );

    let report = run_script(script, iterations_config(1, 1));
    let _ = std::fs::remove_file(fixture);

    for name in [
        "multipart has plain field",
        "multipart has file part",
        "bare marker auto multipart",
    ] {
        assert_eq!(
            report.checks.get(name),
            Some(&(1, 1)),
            "check '{name}' did not pass: {:?}",
            report.checks
        );
    }
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
}

/// Cookies set on intermediate redirect responses are captured and sent on
/// the followed request (the documented automatic-cookie behavior).
#[test]
fn redirect_hop_cookies_are_captured_and_resent() {
    let server = TestServer::start();
    let script = format!(
        r#"
export default function () {{
    // 302 sets hop=1 and redirects to /echo-headers
    let res = http.get('{base}/redirect-set-cookie');
    check(res, {{
        'followed to 200': (r) => r.status === 200,
        'hop cookie sent on followed request': (r) => r.body.includes('hop=1'),
    }});
    check(http.cookieJar().get('{base}', 'hop'), {{
        'hop cookie stored in jar': (c) => c !== null && c.value === '1',
    }});
}}
"#,
        base = server.base_url
    );

    let report = run_script(script, iterations_config(1, 1));

    for name in [
        "followed to 200",
        "hop cookie sent on followed request",
        "hop cookie stored in jar",
    ] {
        assert_eq!(
            report.checks.get(name),
            Some(&(1, 1)),
            "check '{name}' did not pass: {:?}",
            report.checks
        );
    }
}

/// Authorization/Cookie headers set by the script are kept on same-origin
/// redirects but never sent to a different origin, on both HTTP paths.
#[test]
fn redirect_credentials_do_not_leak_cross_origin() {
    let a = TestServer::start();
    let b = TestServer::start();
    let host = |s: &TestServer| s.base_url.trim_start_matches("http://").to_string();
    let script = format!(
        r#"
const headers = {{ Authorization: 'Bearer secret-token', Cookie: 'sid=secret-cookie' }};
export default function () {{
    let same = http.get('{a}/redirect-to/{a_host}', {{ headers }});
    check(same, {{
        'same-origin redirect keeps auth': (r) => r.body.includes('secret-token'),
    }});
    let cross = http.get('{a}/redirect-to/{b_host}', {{ headers }});
    check(cross, {{
        'cross-origin redirect followed': (r) => r.status === 200,
        'cross-origin drops auth': (r) => !r.body.includes('secret-token'),
        'cross-origin drops cookie': (r) => !r.body.includes('secret-cookie'),
    }});
}}
"#,
        a = a.base_url,
        a_host = host(&a),
        b_host = host(&b),
    );

    for no_pool in [false, true] {
        let config = Config {
            no_pool: Some(no_pool),
            ..iterations_config(1, 1)
        };
        let report = run_script(script.clone(), config);
        for name in [
            "same-origin redirect keeps auth",
            "cross-origin redirect followed",
            "cross-origin drops auth",
            "cross-origin drops cookie",
        ] {
            assert_eq!(
                report.checks.get(name),
                Some(&(1, 1)),
                "no_pool={no_pool}: check '{name}' failed: {:?}",
                report.checks
            );
        }
    }
}

/// Documented redirect options: followRedirects: false surfaces the 3xx, and
/// maxRedirects caps the number of hops (returning the last 3xx).
#[test]
fn redirect_options_follow_and_max_are_honored() {
    let server = TestServer::start();
    let script = format!(
        r#"
export default function () {{
    let no_follow = http.get('{base}/redirect', {{ followRedirects: false }});
    check(no_follow, {{
        'no-follow sees the 302': (r) => r.status === 302,
    }});

    let limited = http.get('{base}/redirect-loop', {{ maxRedirects: 2 }});
    check(limited, {{
        'loop stops at limit with 302': (r) => r.status === 302,
    }});
}}
"#,
        base = server.base_url
    );

    let report = run_script(script, iterations_config(1, 1));

    assert_eq!(report.checks.get("no-follow sees the 302"), Some(&(1, 1)));
    assert_eq!(
        report.checks.get("loop stops at limit with 302"),
        Some(&(1, 1))
    );
    // 1 (no-follow) + 3 (initial + 2 followed hops) = 4 server hits
    assert_eq!(server.hits.load(Ordering::SeqCst), 4);
}

/// Documented per-request retry options plus the matchesSchema/html
/// response helpers.
#[test]
fn retry_options_and_response_helpers() {
    let server = TestServer::start();
    let script = format!(
        r#"
export default function () {{
    // retryOn predicate retries 5xx responses with a custom delay
    let attempts_seen = http.get('{base}/status/500', {{
        retry: 2,
        retryOn: (r) => r.status === 500,
        retryDelayFn: () => 1,
    }});
    check(attempts_seen, {{
        'final response is still 500': (r) => r.status === 500,
    }});

    // matchesSchema validates JSON body types
    let res = http.post('{base}/echo', JSON.stringify({{
        name: 'fusillade', count: 3, ok: true, items: [1], meta: {{}}
    }}), {{ headers: {{ 'Content-Type': 'application/json' }} }});
    check(res, {{
        'schema matches': (r) => r.matchesSchema({{
            name: 'string', count: 'number', ok: 'boolean', items: 'array', meta: 'object'
        }}),
        'schema mismatch detected': (r) => !r.matchesSchema({{ name: 'number' }}),
        'missing key detected': (r) => !r.matchesSchema({{ nope: 'string' }}),
    }});

    // html() returns the inner text of the first CSS-selector match
    let page = http.get('{base}/html');
    check(page, {{
        'html selector text': (r) => r.html('h1.title') === 'Hello World',
        'html no match is empty': (r) => r.html('.missing') === '',
    }});
}}
"#,
        base = server.base_url
    );

    let report = run_script(script, iterations_config(1, 1));

    for name in [
        "final response is still 500",
        "schema matches",
        "schema mismatch detected",
        "missing key detected",
        "html selector text",
        "html no match is empty",
    ] {
        assert_eq!(
            report.checks.get(name),
            Some(&(1, 1)),
            "check '{name}' did not pass: {:?}",
            report.checks
        );
    }
    // retry: 1 initial + 2 retries on /status/500, then /echo and /html
    assert_eq!(server.hits.load(Ordering::SeqCst), 5);
}

/// Every scenario executor runs its own exported function and reports
/// `<scenario>::iteration` metrics; iteration-bounded executors run exactly
/// the configured number of iterations.
#[test]
fn scenario_executors_run_their_functions() {
    let server = TestServer::start();
    let script = format!(
        r#"
export function sharedFn() {{ http.get('{base}/ok'); }}
export function perWorkerFn() {{ http.get('{base}/ok'); }}
export function arrivalFn() {{ http.get('{base}/ok'); }}
export function rampFn() {{ http.get('{base}/ok'); }}
export default function () {{ throw new Error('default must not run'); }}
"#,
        base = server.base_url
    );
    let config: Config = serde_json::from_value(serde_json::json!({
        "scenarios": {
            "shared": { "executor": "shared-iterations", "workers": 3, "iterations": 10, "exec": "sharedFn" },
            "perworker": { "executor": "per-worker-iterations", "workers": 2, "iterations": 3, "exec": "perWorkerFn" },
            "arrival": { "executor": "constant-arrival-rate", "rate": 20, "time_unit": "1s", "duration": "1s", "workers": 2, "exec": "arrivalFn" },
            "ramp": { "executor": "ramping-workers", "schedule": [{ "duration": "2s", "target": 2 }], "exec": "rampFn" }
        }
    }))
    .unwrap();

    let report = run_script(script, config);
    let count = |name: &str| {
        report
            .grouped_requests
            .get(name)
            .map(|r| r.total_requests)
            .unwrap_or(0)
    };

    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
    assert_eq!(count("shared::iteration"), 10, "shared-iterations total");
    assert_eq!(count("perworker::iteration"), 6, "2 workers x 3 iterations");
    let arrivals = count("arrival::iteration");
    assert!(
        (10..=25).contains(&arrivals),
        "~20/s for 1s, got {arrivals}"
    );
    assert!(count("ramp::iteration") > 0, "ramping workers ran");
    assert_eq!(
        count("shared::iteration_total"),
        count("shared::iteration"),
        "both timing metrics per iteration"
    );
}
