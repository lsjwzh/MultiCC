//! Pure-Rust (`--no-node`) integration coverage for the quota & pricing routes:
//!
//!   GET/HEAD/OPTIONS  /api/pricing/{status,lookup,search}
//!   POST/OPTIONS      /api/pricing/refresh
//!   GET/HEAD/OPTIONS  /api/{opencode,qoder,codex,ark,kimi,claude,aliyun}/quota
//!   GET/HEAD/OPTIONS  /api/qoder/quota/cookies
//!   GET/HEAD/OPTIONS  /api/quota/bars/{idle,state}
//!   POST/OPTIONS      /api/quota/bars/refresh

use crate::common;

use std::{
    fs,
    net::TcpListener,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};

use reqwest::{Client, Method, Response};
use serde_json::{json, Value};

const ACCESS: &str = "quota-routes-no-node";

struct Gateway {
    root: PathBuf,
    child: Child,
    client: Client,
    base: String,
}

impl Gateway {
    async fn start() -> Self {
        let root = std::env::temp_dir().join(format!(
            "multicc-quota-routes-{}",
            multicc_core::random_id::random_uuid_v4().expect("test ID"),
        ));
        let home = root.join("home");
        let data = root.join("data");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&data).unwrap();
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let log = fs::File::create(root.join("gateway.log")).unwrap();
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
                .timeout(Duration::from_secs(10))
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
                .is_ok_and(|r| r.status().is_success())
            {
                return gateway;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("gateway did not become ready\n{}", gateway.log());
    }

    fn log(&self) -> String {
        fs::read_to_string(self.root.join("gateway.log")).unwrap_or_default()
    }

    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.base))
            .header("x-access-token", ACCESS)
    }

    async fn send(&self, method: Method, path: &str) -> Response {
        self.request(method, path).send().await.unwrap()
    }

    async fn post_json(&self, path: &str, body: &Value) -> Response {
        self.request(Method::POST, path)
            .json(body)
            .send()
            .await
            .unwrap()
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        common::terminate_gateway_child(&mut self.child);
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[tokio::test]
async fn pricing_status_lookup_search_and_validation() {
    let gateway = Gateway::start().await;

    let status = gateway.send(Method::GET, "/api/pricing/status").await;
    assert_eq!(status.status(), 200);
    let status_json: Value = status.json().await.unwrap();
    assert!(status_json.is_object(), "{status_json}");

    // Lookup without models returns 400.
    let bad_lookup = gateway.send(Method::GET, "/api/pricing/lookup").await;
    assert_eq!(bad_lookup.status(), 400);

    let lookup = gateway
        .send(Method::GET, "/api/pricing/lookup?models=claude-sonnet-4-5")
        .await;
    assert_eq!(lookup.status(), 200);
    let lookup_json: Value = lookup.json().await.unwrap();
    assert!(lookup_json.get("prices").is_some(), "{lookup_json}");
    assert!(lookup_json.get("status").is_some(), "{lookup_json}");

    let search = gateway
        .send(Method::GET, "/api/pricing/search?q=claude&limit=5")
        .await;
    assert_eq!(search.status(), 200);
    let search_json: Value = search.json().await.unwrap();
    assert_eq!(search_json["query"], "claude");
    assert!(search_json["results"].is_array(), "{search_json}");
}

#[tokio::test]
async fn quota_bars_cookies_options_and_head_contracts() {
    let gateway = Gateway::start().await;

    let idle = gateway.send(Method::GET, "/api/quota/bars/idle").await;
    assert_eq!(idle.status(), 200);
    assert!(idle.json::<Value>().await.unwrap().is_object());

    let state = gateway
        .send(Method::GET, "/api/quota/bars/state?kind=codex")
        .await;
    assert_eq!(state.status(), 200);
    assert!(state.json::<Value>().await.unwrap().is_object());

    // Invalid bar kind is rejected with 400.
    let bad_kind = gateway
        .post_json("/api/quota/bars/refresh", &json!({ "kind": "invalid-bar" }))
        .await;
    assert_eq!(bad_kind.status(), 400);
    let bad_kind_json: Value = bad_kind.json().await.unwrap();
    assert_eq!(bad_kind_json["status"], "unavailable");

    // Empty qoder cookie store returns 404.
    let cookies = gateway.send(Method::GET, "/api/qoder/quota/cookies").await;
    assert_eq!(cookies.status(), 404);
    assert_eq!(
        cookies.json::<Value>().await.unwrap(),
        json!({ "ok": false, "error": "no saved cookies" })
    );

    // Local vendor quota reads answer natively (never 503 rust_backend_unavailable).
    for path in ["/api/codex/quota", "/api/claude/quota", "/api/ark/quota"] {
        let resp = gateway.send(Method::GET, path).await;
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap();
        assert!(
            !text.contains("rust_backend_unavailable"),
            "GET {path} ({status}) fell back to unavailable: {text}"
        );
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert!(parsed.is_object(), "GET {path} -> {parsed}");
    }

    // OPTIONS Allow lists.
    for (path, expected_allow) in [
        ("/api/pricing/status", "GET,HEAD"),
        ("/api/pricing/lookup", "GET,HEAD"),
        ("/api/pricing/refresh", "POST"),
        ("/api/pricing/search", "GET,HEAD"),
        ("/api/qoder/quota/cookies", "GET,HEAD"),
        ("/api/quota/bars/idle", "GET,HEAD"),
        ("/api/quota/bars/state", "GET,HEAD"),
        ("/api/quota/bars/refresh", "POST"),
    ] {
        let opt = gateway.send(Method::OPTIONS, path).await;
        assert_eq!(opt.status(), 200, "OPTIONS {path}");
        assert_eq!(
            opt.headers().get("allow").and_then(|v| v.to_str().ok()),
            Some(expected_allow),
            "OPTIONS {path}"
        );
    }

    // HEAD matches GET with empty body.
    for path in ["/api/pricing/status", "/api/quota/bars/idle"] {
        let head = gateway.send(Method::HEAD, path).await;
        assert_eq!(head.status(), 200, "HEAD {path}");
        assert_eq!(head.bytes().await.unwrap().len(), 0, "HEAD {path}");
    }
}
