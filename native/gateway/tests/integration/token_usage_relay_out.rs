//! Pure-Rust (`--no-node`) integration coverage for lender-side ("借道出去")
//! token usage capture, `/api/token-usage/relay-out`, and share-list enrichment.
use crate::common;

use std::{
    fs,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

use axum::{
    body::Body,
    http::{header, StatusCode},
    response::Response,
    routing::post,
    Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use reqwest::{Client, Method, RequestBuilder};
use serde_json::{json, Value};

const ACCESS: &str = "token-usage-relay-out-admin";
const CLAUDE_SECRET: &str = "relay-out-claude-secret";
const CODEX_SECRET: &str = "relay-out-codex-secret";

struct Gateway {
    root: PathBuf,
    child: Child,
    client: Client,
    base: String,
}

impl Gateway {
    async fn start(seed: impl FnOnce(&Path)) -> Self {
        let root = std::env::temp_dir().join(format!(
            "multicc-token-usage-relay-out-{}",
            multicc_core::random_id::random_uuid_v4().expect("test ID"),
        ));
        let home = root.join("home");
        let data = root.join("data");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&data).unwrap();
        seed(&data);
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let log_path = root.join("gateway.log");
        let log = fs::File::create(&log_path).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_multicc-gateway"));
        cmd.args(["serve", "--cwd"])
            .arg(&root)
            .arg("--no-node")
            .env_clear()
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("MULTICC_DATA_DIR", &data)
            .env("HOST", "127.0.0.1")
            .env("PORT", port.to_string())
            .env("ACCESS_TOKEN", ACCESS)
            .env("MULTICC_LAN_DISCOVERY", "0")
            .env("MULTICC_HIBERNATION_DISABLED", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log));
        for key in ["SystemRoot", "SYSTEMROOT", "windir", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        common::configure_gateway_command(&mut cmd);
        let child = cmd.spawn().expect("spawn --no-node gateway");
        let mut gateway = Self {
            root,
            child,
            base: format!("http://127.0.0.1:{port}"),
            client: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap(),
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            if let Some(status) = gateway.child.try_wait().unwrap() {
                panic!("gateway exited early ({status})\n{}", gateway.log());
            }
            if gateway
                .request(Method::GET, "/readyz")
                .send()
                .await
                .is_ok_and(|resp| resp.status().is_success())
            {
                return gateway;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("gateway did not become ready\n{}", gateway.log());
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.base))
    }

    fn admin(&self, method: Method, path: &str) -> RequestBuilder {
        self.request(method, path)
            .header("x-access-token", ACCESS)
    }

    fn log(&self) -> String {
        fs::read_to_string(self.root.join("gateway.log")).unwrap_or_default()
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.root);
    }
}

async fn start_mock_upstream() -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = Router::new()
        .route(
            "/v1/messages",
            post(|| async {
                let sse = concat!(
                    "event: message_start\n",
                    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"claude-sonnet-4\",\"usage\":{\"input_tokens\":120,\"cache_creation_input_tokens\":30,\"cache_read_input_tokens\":500,\"output_tokens\":2}}}\n\n",
                    "event: message_delta\n",
                    "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":45}}\n\n",
                    "event: message_stop\n",
                    "data: {\"type\":\"message_stop\"}\n\n",
                );
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from(sse))
                    .unwrap()
            }),
        )
        .route(
            "/v1/messages/count_tokens",
            post(|| async {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"input_tokens":9999}"#))
                    .unwrap()
            }),
        )
        .route(
            "/responses",
            post(|| async {
                let sse = concat!(
                    "event: response.completed\n",
                    "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-5-codex\",\"usage\":{\"input_tokens\":1000,\"input_tokens_details\":{\"cached_tokens\":400},\"output_tokens\":80}}}\n\n",
                );
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from(sse))
                    .unwrap()
            }),
        );
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://{addr}"), task)
}

fn decode_share_credential(share_resp: &Value) -> String {
    let encoded = share_resp["code"]
        .as_str()
        .unwrap()
        .strip_prefix("mcrelay1.")
        .unwrap();
    let payload: Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(encoded).unwrap()).unwrap();
    payload["authToken"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn relay_out_empty_options_head_and_auth() {
    let gw = Gateway::start(|_| {}).await;

    let denied = gw
        .request(Method::GET, "/api/token-usage/relay-out")
        .header("x-forwarded-for", "203.0.113.1")
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    let opts = gw
        .admin(Method::OPTIONS, "/api/token-usage/relay-out")
        .send()
        .await
        .unwrap();
    assert!(opts.status().is_success());
    assert_eq!(
        opts.headers()
            .get("allow")
            .and_then(|v| v.to_str().ok()),
        Some("GET,HEAD")
    );

    let head = gw
        .admin(Method::HEAD, "/api/token-usage/relay-out")
        .send()
        .await
        .unwrap();
    assert_eq!(head.status(), StatusCode::OK);

    let resp = gw
        .admin(Method::GET, "/api/token-usage/relay-out")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["windows"]["all"]["byShare"], json!([]));
    assert_eq!(body["windows"]["all"]["totals"]["requests"], 0);
}

#[tokio::test]
async fn relay_out_corrupt_ledger_returns_500() {
    let gw = Gateway::start(|data| {
        fs::write(data.join("provider-relay-usage.json"), "{broken").unwrap();
    })
    .await;
    let resp = gw
        .admin(Method::GET, "/api/token-usage/relay-out")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "Token usage is temporarily unavailable");
}

#[tokio::test]
async fn relay_out_captures_proxy_usage_skips_count_tokens_and_local_codex() {
    let (mock_base, _mock_task) = start_mock_upstream().await;
    let gw = Gateway::start(|data| {
        fs::write(
            data.join("providers.json"),
            r#"{"providers":[],"version":1}"#,
        )
        .unwrap();
    })
    .await;

    // 1. Create Claude provider + share
    let claude_provider: Value = gw
        .admin(Method::POST, "/api/providers")
        .json(&json!({
            "appType": "claude",
            "name": "Lender Claude",
            "model": "claude-sonnet-4",
            "baseUrl": mock_base,
            "authToken": "upstream-claude-key",
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let claude_id = claude_provider["id"].as_str().unwrap();

    let claude_share: Value = gw
        .admin(
            Method::POST,
            &format!("/api/providers/claude/{claude_id}/relay-share"),
        )
        .json(&json!({
            "publicBaseUrl": "http://relay.example",
            "token": CLAUDE_SECRET,
            "label": "Alice Claude",
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let claude_share_id = claude_share["share"]["id"].as_str().unwrap().to_owned();
    let claude_cred = decode_share_credential(&claude_share);

    // 2. Create Codex provider + share
    let codex_provider: Value = gw
        .admin(Method::POST, "/api/providers")
        .json(&json!({
            "appType": "codex",
            "name": "Lender Codex",
            "model": "gpt-5-codex",
            "baseUrl": mock_base,
            "authToken": "upstream-codex-key",
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let codex_id = codex_provider["id"].as_str().unwrap();

    let codex_share: Value = gw
        .admin(
            Method::POST,
            &format!("/api/providers/codex/{codex_id}/relay-share"),
        )
        .json(&json!({
            "publicBaseUrl": "http://relay.example",
            "token": CODEX_SECRET,
            "label": "Bob Codex",
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let codex_share_id = codex_share["share"]["id"].as_str().unwrap().to_owned();
    let codex_cred = decode_share_credential(&codex_share);

    // 3. Borrowed Claude SSE request -> MUST count
    let r = gw
        .request(
            Method::POST,
            &format!("/claude-proxy/{claude_id}/remote/v1/messages"),
        )
        .bearer_auth(&claude_cred)
        .json(&json!({"model": "claude-sonnet-4", "messages": [{"role":"user","content":"hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let body_text = r.text().await.unwrap();
    assert!(body_text.contains("message_stop"));

    // 4. Borrowed count_tokens request -> MUST NOT count
    let ct = gw
        .request(
            Method::POST,
            &format!("/claude-proxy/{claude_id}/remote/v1/messages/count_tokens"),
        )
        .bearer_auth(&claude_cred)
        .json(&json!({"model": "claude-sonnet-4", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(ct.status(), StatusCode::OK);
    let _ = ct.text().await.unwrap();

    // 5. Borrowed Codex Responses SSE request -> MUST count (fresh 600, cached 400, output 80)
    let cx = gw
        .request(Method::POST, &format!("/codex-proxy/{codex_id}/responses"))
        .bearer_auth(&codex_cred)
        .json(&json!({"model": "gpt-5-codex", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(cx.status(), StatusCode::OK);
    assert!(cx.text().await.unwrap().contains("response.completed"));

    // 6. Local Codex request WITHOUT mcr1. -> MUST NOT count as lent out
    let local = gw
        .admin(Method::POST, &format!("/codex-proxy/{codex_id}/responses"))
        .json(&json!({"model": "gpt-5-codex", "input": "local"}))
        .send()
        .await
        .unwrap();
    assert_eq!(local.status(), StatusCode::OK);
    let _ = local.text().await.unwrap();

    // 7. Poll /api/token-usage/relay-out until both spawn_blocking writes flush
    let mut summary = Value::Null;
    for _ in 0..80 {
        summary = gw
            .admin(Method::GET, "/api/token-usage/relay-out")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if summary["windows"]["all"]["totals"]["requests"].as_u64() == Some(2) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let totals = &summary["windows"]["all"]["totals"];
    assert_eq!(totals["requests"], 2, "summary={summary}");
    assert_eq!(totals["inputTokens"], 720);
    assert_eq!(totals["outputTokens"], 125);
    assert_eq!(totals["cacheWrite"], 30);
    assert_eq!(totals["cacheRead"], 900);

    let by_share = summary["windows"]["all"]["byShare"].as_array().unwrap();
    let cs = by_share.iter().find(|s| s["shareId"] == claude_share_id).unwrap();
    assert_eq!(cs["label"], "Alice Claude");
    assert_eq!(cs["inputTokens"], 120);
    assert_eq!(cs["outputTokens"], 45);
    assert_eq!(cs["cacheWrite"], 30);
    assert_eq!(cs["cacheRead"], 500);
    assert_eq!(cs["byModel"]["claude-sonnet-4"]["requests"], 1);

    let xs = by_share.iter().find(|s| s["shareId"] == codex_share_id).unwrap();
    assert_eq!(xs["label"], "Bob Codex");
    assert_eq!(xs["inputTokens"], 600);
    assert_eq!(xs["cacheRead"], 400);
    assert_eq!(xs["outputTokens"], 80);
    assert_eq!(xs["requests"], 1);

    // 8. Share list enrichment
    let list: Value = gw
        .admin(Method::GET, "/api/provider-relay-shares")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let shares = list["shares"].as_array().unwrap();
    let claude_row = shares.iter().find(|s| s["id"] == claude_share_id).unwrap();
    assert_eq!(claude_row["totalTokens"], 695);
    assert_eq!(claude_row["freshTokens"], 165);
    assert_eq!(claude_row["todayTokens"], 695);
    assert_eq!(claude_row["todayFreshTokens"], 165);

    let codex_row = shares.iter().find(|s| s["id"] == codex_share_id).unwrap();
    assert_eq!(codex_row["totalTokens"], 1080);
    assert_eq!(codex_row["freshTokens"], 680);
    assert_eq!(codex_row["todayTokens"], 1080);
    assert_eq!(codex_row["todayFreshTokens"], 680);
}
