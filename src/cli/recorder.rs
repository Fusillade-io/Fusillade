use anyhow::Result;
use axum::{
    body::Body,
    extract::{Request, State},
    http::StatusCode,
    response::Response,
    routing::any,
    Router,
};
use reqwest::Client;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

pub(crate) struct RecordedRequest {
    method: String,
    url: String,
    headers: std::collections::HashMap<String, String>,
    body: Option<String>,
}

#[derive(Clone)]
struct RecorderState {
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    client: Client,
}

/// Headers that describe a single connection and must not be forwarded by a proxy.
const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authorization",
    "proxy-authenticate",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "host",
    "content-length",
];

fn is_hop_by_hop(name: &str) -> bool {
    HOP_BY_HOP.iter().any(|h| name.eq_ignore_ascii_case(h))
}

fn new_state() -> Result<RecorderState> {
    Ok(RecorderState {
        requests: Arc::new(Mutex::new(Vec::new())),
        client: Client::builder()
            .danger_accept_invalid_certs(true)
            .build()?,
    })
}

fn router(state: RecorderState) -> Router {
    Router::new().fallback(any(handle_proxy)).with_state(state)
}

pub async fn run_recorder(output: PathBuf, host: String, port: u16) -> Result<()> {
    let state = new_state()?;
    let app = router(state.clone());

    println!("Flow Recorder listening on http://{}:{}", host, port);
    println!("Configure your application to use this as a proxy or hit it directly.");
    println!("Press Ctrl+C to stop and save the flow.");

    let listener = TcpListener::bind((host.as_str(), port)).await?;

    let server_task = axum::serve(listener, app);

    tokio::select! {
        _ = server_task => {},
        _ = tokio::signal::ctrl_c() => {
            println!("\nStopping recorder and saving flow...");
        }
    }

    let requests = state
        .requests
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    save_flow(&output, &requests)?;
    println!("Flow saved to {:?}", output);
    let secrets = sensitive_header_names(&requests);
    if !secrets.is_empty() {
        eprintln!(
            "WARNING: the saved script contains credential headers ({}). \
             Review it before sharing or committing.",
            secrets.join(", ")
        );
    }

    Ok(())
}

async fn handle_proxy(State(state): State<RecorderState>, req: Request) -> Response {
    let method = req.method().clone();
    let url_str = req.uri().to_string();

    let mut captured_body = None;
    let (parts, body) = req.into_parts();

    let mut headers = std::collections::HashMap::new();
    for (name, value) in &parts.headers {
        match value.to_str() {
            Ok(v) => {
                headers.insert(name.to_string(), v.to_string());
            }
            Err(_) => {
                eprintln!(
                    "[Recorder] Warning: non-UTF-8 header value for '{}', skipping",
                    name
                );
            }
        }
    }

    let body_bytes = axum::body::to_bytes(body, 10 * 1024 * 1024)
        .await
        .unwrap_or_default();
    if !body_bytes.is_empty() {
        captured_body = Some(String::from_utf8_lossy(&body_bytes).to_string());
    }

    {
        let mut reqs = state
            .requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        reqs.push(RecordedRequest {
            method: method.to_string(),
            url: url_str.clone(),
            headers,
            body: captured_body,
        });
    }

    let target_url = if url_str.starts_with("http") {
        url_str
    } else {
        return Response::builder()
            .status(StatusCode::BAD_REQUEST)
            .body(Body::from(
                "Recorder requires absolute URLs (configure as Forward Proxy)",
            ))
            .unwrap();
    };

    let mut builder = state.client.request(method, &target_url);
    for (k, v) in &parts.headers {
        if !is_hop_by_hop(k.as_str()) {
            builder = builder.header(k, v);
        }
    }
    // Forward the original bytes; the lossy string is only for the recording.
    if !body_bytes.is_empty() {
        builder = builder.body(body_bytes);
    }

    match builder.send().await {
        Ok(resp) => {
            let status = resp.status();
            let mut res_builder = Response::builder().status(status);
            for (k, v) in resp.headers() {
                if !is_hop_by_hop(k.as_str()) {
                    res_builder = res_builder.header(k, v);
                }
            }
            let bytes = resp.bytes().await.unwrap_or_default();
            res_builder.body(Body::from(bytes)).unwrap()
        }
        Err(e) => Response::builder()
            .status(StatusCode::BAD_GATEWAY)
            .body(Body::from(format!("Proxy Error: {}", e)))
            .unwrap(),
    }
}

fn js_str(s: &str) -> String {
    serde_json::Value::from(s).to_string()
}

const SENSITIVE: &[&str] = &["authorization", "cookie", "x-api-key"];

/// Credential-bearing header names present in the recording (sorted, unique).
fn sensitive_header_names(requests: &[RecordedRequest]) -> Vec<String> {
    let mut names: Vec<String> = requests
        .iter()
        .flat_map(|r| r.headers.keys())
        .map(|k| k.to_ascii_lowercase())
        .filter(|k| SENSITIVE.contains(&k.as_str()))
        .collect();
    names.sort();
    names.dedup();
    names
}

pub(crate) fn save_flow(output: &PathBuf, requests: &[RecordedRequest]) -> Result<()> {
    let mut js = String::new();
    // Fusillade provides http, check, sleep as globals

    js.push_str("export const options = {\n");
    js.push_str("    workers: 1,\n");
    js.push_str("    duration: '10s',\n");
    js.push_str("};\n\n");
    js.push_str("export default function() {\n");

    for req in requests {
        js.push_str("    http.request({\n");
        // JSON strings are valid JS literals, so this escapes quotes,
        // backslashes and newlines in every recorded value.
        js.push_str(&format!("        method: {},\n", js_str(&req.method)));
        js.push_str(&format!("        url: {},\n", js_str(&req.url)));
        if let Some(body) = &req.body {
            js.push_str(&format!("        body: {},\n", js_str(body)));
        }
        let mut headers: Vec<_> = req
            .headers
            .iter()
            .filter(|(k, _)| !is_hop_by_hop(k))
            .collect();
        headers.sort();
        if !headers.is_empty() {
            js.push_str("        headers: {\n");
            for (k, v) in headers {
                js.push_str(&format!("            {}: {},\n", js_str(k), js_str(v)));
            }
            js.push_str("        },\n");
        }
        js.push_str("    });\n");
        js.push_str("    sleep(1);\n\n");
    }

    js.push_str("}\n");

    std::fs::write(output, js)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::NamedTempFile;

    fn make_request(method: &str, url: &str) -> RecordedRequest {
        RecordedRequest {
            method: method.to_string(),
            url: url.to_string(),
            headers: std::collections::HashMap::new(),
            body: None,
        }
    }

    #[test]
    fn test_save_flow_basic() {
        let tmp = NamedTempFile::new().unwrap();
        let requests = vec![make_request("GET", "https://api.example.com/users")];
        save_flow(&tmp.path().to_path_buf(), &requests).unwrap();

        let content = std::fs::read_to_string(tmp.path()).unwrap();
        assert!(content.contains("export const options"));
        assert!(content.contains("export default function()"));
        assert!(content.contains(r#"method: "GET""#));
        assert!(content.contains(r#"url: "https://api.example.com/users""#));
    }

    #[test]
    fn test_save_flow_multiple_requests() {
        let tmp = NamedTempFile::new().unwrap();
        let requests = vec![
            make_request("GET", "https://api.example.com/users"),
            make_request("POST", "https://api.example.com/users"),
        ];
        save_flow(&tmp.path().to_path_buf(), &requests).unwrap();

        let content = std::fs::read_to_string(tmp.path()).unwrap();
        assert_eq!(content.matches("http.request(").count(), 2);
        assert!(content.contains("sleep(1)"));
    }

    #[test]
    fn test_save_flow_post_with_body() {
        let tmp = NamedTempFile::new().unwrap();
        let requests = vec![RecordedRequest {
            method: "POST".to_string(),
            url: "https://api.example.com/users".to_string(),
            headers: std::collections::HashMap::new(),
            body: Some(r#"{"name":"test"}"#.to_string()),
        }];
        save_flow(&tmp.path().to_path_buf(), &requests).unwrap();

        let content = std::fs::read_to_string(tmp.path()).unwrap();
        assert!(content.contains("body:"));
        assert!(content.contains("name"));
    }

    #[test]
    fn test_save_flow_custom_headers() {
        let tmp = NamedTempFile::new().unwrap();
        let mut headers = std::collections::HashMap::new();
        headers.insert("authorization".to_string(), "Bearer token123".to_string());
        headers.insert("x-custom".to_string(), "value".to_string());

        let requests = vec![RecordedRequest {
            method: "GET".to_string(),
            url: "https://api.example.com/data".to_string(),
            headers,
            body: None,
        }];
        save_flow(&tmp.path().to_path_buf(), &requests).unwrap();

        let content = std::fs::read_to_string(tmp.path()).unwrap();
        assert!(content.contains("authorization"));
        assert!(content.contains("Bearer token123"));
    }

    #[test]
    fn test_save_flow_empty() {
        let tmp = NamedTempFile::new().unwrap();
        save_flow(&tmp.path().to_path_buf(), &[]).unwrap();

        let content = std::fs::read_to_string(tmp.path()).unwrap();
        assert!(content.contains("export default function()"));
        assert!(!content.contains("http.request("));
    }

    #[test]
    fn test_save_flow_escapes_special_chars() {
        let tmp = NamedTempFile::new().unwrap();
        let mut headers = std::collections::HashMap::new();
        headers.insert("x-test".to_string(), "it's a \"test\"".to_string());

        let requests = vec![RecordedRequest {
            method: "GET".to_string(),
            url: "https://api.example.com".to_string(),
            headers,
            body: None,
        }];
        save_flow(&tmp.path().to_path_buf(), &requests).unwrap();

        let content = std::fs::read_to_string(tmp.path()).unwrap();
        assert!(
            content.contains(r#""x-test": "it's a \"test\"""#),
            "{}",
            content
        );
    }

    #[test]
    fn test_save_flow_escapes_url_and_header_names() {
        let tmp = NamedTempFile::new().unwrap();
        let mut headers = std::collections::HashMap::new();
        headers.insert("x-'evil".to_string(), "a\nb".to_string());
        headers.insert("Connection".to_string(), "keep-alive".to_string());
        let requests = vec![RecordedRequest {
            method: "GET".to_string(),
            url: "https://x.com/?q=');process.exit();('".to_string(),
            headers,
            body: None,
        }];
        save_flow(&tmp.path().to_path_buf(), &requests).unwrap();

        let content = std::fs::read_to_string(tmp.path()).unwrap();
        assert!(content.contains(r#"url: "https://x.com/?q=');process.exit();('","#));
        assert!(content.contains(r#""x-'evil": "a\nb""#), "{}", content);
        assert!(!content.contains("Connection"), "hop-by-hop header kept");
    }

    #[test]
    fn test_sensitive_header_names() {
        let mut a = make_request("GET", "https://a");
        a.headers.insert("Authorization".into(), "x".into());
        a.headers.insert("Accept".into(), "x".into());
        let mut b = make_request("GET", "https://b");
        b.headers.insert("cookie".into(), "x".into());
        b.headers.insert("authorization".into(), "y".into());
        assert_eq!(
            sensitive_header_names(&[a, b]),
            vec!["authorization".to_string(), "cookie".to_string()]
        );
        assert!(sensitive_header_names(&[make_request("GET", "https://c")]).is_empty());
    }

    /// Binary bodies must reach the upstream byte-for-byte, and proxy-only
    /// headers must not be forwarded.
    #[tokio::test]
    async fn test_proxy_forwards_binary_body_and_filters_hop_headers() {
        use axum::http::HeaderMap;

        async fn echo(headers: HeaderMap, body: axum::body::Bytes) -> Response {
            Response::builder()
                .header(
                    "x-saw-proxy-auth",
                    headers.contains_key("proxy-authorization").to_string(),
                )
                .header("x-saw-custom", headers.contains_key("x-custom").to_string())
                .body(Body::from(body))
                .unwrap()
        }
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_url = format!("http://{}/upload", upstream.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(upstream, Router::new().fallback(any(echo)))
                .await
                .unwrap()
        });

        let state = new_state().unwrap();
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
        let app = router(state.clone());
        tokio::spawn(async move { axum::serve(proxy, app).await.unwrap() });

        let client = Client::builder()
            .proxy(reqwest::Proxy::http(&proxy_url).unwrap())
            .build()
            .unwrap();
        let payload: Vec<u8> = (0..=255u8).cycle().take(4096).collect();
        let resp = client
            .post(&upstream_url)
            .header("proxy-authorization", "Basic c2VjcmV0")
            .header("x-custom", "1")
            .body(payload.clone())
            .send()
            .await
            .unwrap();

        assert_eq!(resp.status(), 200);
        assert_eq!(resp.headers()["x-saw-proxy-auth"], "false");
        assert_eq!(resp.headers()["x-saw-custom"], "true");
        assert_eq!(resp.bytes().await.unwrap().as_ref(), payload.as_slice());

        let recorded = state.requests.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].method, "POST");
        assert_eq!(recorded[0].url, upstream_url);
    }
}
