//! Pure-Rust (`--no-node`) integration coverage for
//! `GET/HEAD/OPTIONS /api/token-usage/by-role`.
use crate::common;

use std::{
    fs,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

use reqwest::{Client, Method, Response};
use serde_json::{json, Value};

const ACCESS: &str = "token-usage-by-role-no-node";

struct Gateway {
    root: PathBuf,
    child: Child,
    client: Client,
    base: String,
}

impl Gateway {
    async fn start(seed: impl FnOnce(&Path)) -> Self {
        let root = std::env::temp_dir().join(format!(
            "multicc-token-usage-by-role-{}",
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
}

impl Drop for Gateway {
    fn drop(&mut self) {
        common::terminate_gateway_child(&mut self.child);
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn assert_weak_etag(response: &Response) {
    let etag = response
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(etag.starts_with("W/\""), "expected weak etag, got {etag:?}");
}

#[tokio::test]
async fn ledger_absent_and_seeded_and_empty_session_queries() {
    let gateway = Gateway::start(|data| {
        fs::write(
            data.join("token_by_role.json"),
            r#"{"byRole":{"main":{"inputTokens":10}},"updatedAt":"2026-01-01T00:00:00Z"}"#,
        )
        .unwrap();
    })
    .await;

    for url in [
        "/api/token-usage/by-role",
        "/api/token-usage/by-role?session=",
        "/api/Token-Usage/By-Role/",
    ] {
        let resp = gateway.send(Method::GET, url).await;
        assert_eq!(resp.status(), 200, "{url}");
        assert_weak_etag(&resp);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["byRole"]["main"]["inputTokens"], 10);
        assert_eq!(body["updatedAt"], "2026-01-01T00:00:00Z");
    }

    // Missing session and qs array/object session shapes return the empty snapshot.
    for url in [
        "/api/token-usage/by-role?session=absent",
        "/api/token-usage/by-role?session=a&session=b",
        "/api/token-usage/by-role?session[x]=1",
    ] {
        let resp = gateway.send(Method::GET, url).await;
        assert_eq!(resp.status(), 200, "{url}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(
            body,
            json!({ "main": null, "sub": null, "subByProvider": [] })
        );
    }
}

#[tokio::test]
async fn corrupt_ledger_returns_public_500_error() {
    let gateway = Gateway::start(|data| {
        fs::write(data.join("token_by_role.json"), "not-json").unwrap();
    })
    .await;

    let resp = gateway.send(Method::GET, "/api/token-usage/by-role").await;
    assert_eq!(resp.status(), 500);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(
        body,
        json!({ "error": "Token usage is temporarily unavailable" })
    );
}

#[tokio::test]
async fn options_head_and_unmatched_routes_follow_contract() {
    let gateway = Gateway::start(|_| {}).await;

    let opts = gateway
        .send(Method::OPTIONS, "/api/token-usage/by-role")
        .await;
    assert_eq!(opts.status(), 200);
    assert_eq!(
        opts.headers().get("allow").and_then(|v| v.to_str().ok()),
        Some("GET,HEAD")
    );

    let get = gateway.send(Method::GET, "/api/token-usage/by-role").await;
    assert_eq!(get.status(), 200);
    let get_etag = get.headers().get("etag").cloned();
    let get_len = get.bytes().await.unwrap().len();

    let head = gateway.send(Method::HEAD, "/api/token-usage/by-role").await;
    assert_eq!(head.status(), 200);
    assert_eq!(head.headers().get("etag").cloned(), get_etag);
    assert_eq!(
        head.headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<usize>().ok()),
        Some(get_len)
    );
    assert!(head.bytes().await.unwrap().is_empty());

    // Unmatched method / sibling path returns 404 in pure-Rust mode.
    let post = gateway.send(Method::POST, "/api/token-usage/by-role").await;
    assert_eq!(post.status(), 404);
    let sibling = gateway
        .send(Method::GET, "/api/token-usage/by-role/extra")
        .await;
    assert_eq!(sibling.status(), 404);
}
