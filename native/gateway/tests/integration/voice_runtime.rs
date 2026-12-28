//! Pure-Rust (`--no-node`) integration coverage for global voice-gateway &
//! voice-runtime control-plane routes:
//!   GET|HEAD|PUT|DELETE|OPTIONS /api[/v1]/voice-gateway
//!   GET|HEAD|OPTIONS            /api[/v1]/voice-gateway/runtime
//!   POST|OPTIONS                /api[/v1]/voice-gateway/restart
//!   POST|OPTIONS                /api[/v1]/voice-gateway/launch
//!   GET|HEAD|OPTIONS            /api[/v1]/voice-gateway/launch/:launchId
//!   GET|HEAD|OPTIONS            /api[/v1]/voice-runtime
//!   POST|OPTIONS                /api[/v1]/voice-runtime/install
//!   GET|HEAD|OPTIONS            /api[/v1]/directories/:id/voice-gateway/runtime
//!   POST|OPTIONS                /api[/v1]/directories/:id/voice-gateway/restart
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

const ACCESS: &str = "voice-runtime-no-node";

struct Gateway {
    root: PathBuf,
    child: Child,
    client: Client,
    base: String,
}

impl Gateway {
    async fn start() -> Self {
        let root = std::env::temp_dir().join(format!(
            "multicc-voice-runtime-{}",
            multicc_core::random_id::random_uuid_v4().expect("test ID"),
        ));
        let home = root.join("home");
        let data = root.join("data");
        let runtime_dir = root.join("voice-runtime");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&runtime_dir).unwrap();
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
            .env("MULTICC_VOICE_RUNTIME_DIR", &runtime_dir)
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

#[tokio::test]
async fn global_voice_gateway_lifecycle_runtime_and_fleet_projection() {
    let gateway = Gateway::start().await;

    // GET /api/voice-gateway returns control-plane envelope with no-store.
    let get = gateway.send(Method::GET, "/api/voice-gateway").await;
    assert_eq!(get.status(), 200);
    assert_eq!(
        get.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let get_json: Value = get.json().await.unwrap();
    assert_eq!(get_json["ok"], true);
    assert!(get_json["baseUrl"].is_string());

    // Invalid autoInstall is rejected before touching state.
    let bad = gateway
        .request(Method::PUT, "/api/v1/voice-gateway")
        .json(&json!({ "autoInstall": "nope" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
    assert_eq!(
        bad.json::<Value>().await.unwrap()["code"],
        "voice_gateway_auto_install_invalid"
    );

    // PUT creates (201), second PUT updates (200).
    let created = gateway
        .request(Method::PUT, "/api/voice-gateway")
        .json(&json!({ "autoInstall": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let created_json: Value = created.json().await.unwrap();
    assert_eq!(created_json["ok"], true);
    assert_eq!(created_json["created"], true);

    let updated = gateway
        .request(Method::PUT, "/api/v1/voice-gateway")
        .json(&json!({ "autoInstall": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(updated.status(), 200);
    let updated_json: Value = updated.json().await.unwrap();
    assert_eq!(updated_json["created"], false);
    assert_eq!(updated_json["apiVersion"], "v1");
    assert!(updated_json["requestId"].is_string());

    // Global runtime & restart strip any internal `url` field and set Cache-Control: no-store.
    for (method, path) in [
        (Method::GET, "/api/voice-gateway/runtime"),
        (Method::POST, "/api/voice-gateway/restart"),
    ] {
        let resp = gateway.send(method.clone(), path).await;
        assert_eq!(resp.status(), 200, "{method} {path}");
        assert_eq!(
            resp.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store"),
            "{method} {path}"
        );
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true, "{method} {path}: {body}");
        assert!(body["runtime"].is_object());
        assert!(body["runtime"].get("url").is_none());
    }

    // Legacy Fleet runtime & restart project the global gateway status.
    for (method, path) in [
        (Method::GET, "/api/directories/dir-1/voice-gateway/runtime"),
        (Method::POST, "/api/directories/dir-1/voice-gateway/restart"),
    ] {
        let resp = gateway.send(method.clone(), path).await;
        assert_eq!(resp.status(), 200, "{method} {path}");
        assert_eq!(
            resp.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store"),
            "{method} {path}"
        );
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true, "{method} {path}: {body}");
        assert_eq!(body["runtime"]["projectedFrom"], "global");
        assert_eq!(body["runtime"]["requestedDirectoryId"], "dir-1");
    }

    // Voice runtime status returns { ok: true, runtime }.
    let rt = gateway.send(Method::GET, "/api/voice-runtime").await;
    assert_eq!(rt.status(), 200);
    let rt_json: Value = rt.json().await.unwrap();
    assert_eq!(rt_json["ok"], true);
    assert!(rt_json["runtime"].is_object());

    // Unknown launchId returns 404; malformed escape returns 400.
    assert_eq!(
        gateway
            .send(Method::GET, "/api/voice-gateway/launch/unknown-launch")
            .await
            .status(),
        404
    );
    assert_eq!(
        gateway
            .send(Method::GET, "/api/voice-gateway/launch/%E0%A4%A")
            .await
            .status(),
        400
    );
    assert_eq!(
        gateway
            .send(
                Method::GET,
                "/api/directories/%E0%A4%A/voice-gateway/runtime"
            )
            .await
            .status(),
        400
    );

    // DELETE removes global gateway without setting Cache-Control: no-store.
    let removed = gateway.send(Method::DELETE, "/api/voice-gateway").await;
    assert_eq!(removed.status(), 200);
    assert!(removed.headers().get("cache-control").is_none());
    assert_eq!(
        removed.json::<Value>().await.unwrap(),
        json!({ "ok": true, "removed": true })
    );
}

#[tokio::test]
async fn voice_runtime_options_head_and_claim_boundaries() {
    let gateway = Gateway::start().await;

    for (path, allow) in [
        ("/api/voice-gateway", "GET,HEAD,PUT,DELETE"),
        ("/api/v1/voice-gateway", "GET,HEAD,PUT,DELETE"),
        ("/api/voice-gateway/runtime", "GET,HEAD"),
        ("/api/voice-gateway/restart", "POST"),
        ("/api/voice-gateway/launch", "POST"),
        ("/api/voice-gateway/launch/abc-1", "GET,HEAD"),
        ("/api/voice-runtime", "GET,HEAD"),
        ("/api/voice-runtime/install", "POST"),
        ("/api/directories/dir-1/voice-gateway/runtime", "GET,HEAD"),
        ("/api/directories/dir-1/voice-gateway/restart", "POST"),
    ] {
        let opts = gateway.send(Method::OPTIONS, path).await;
        assert_eq!(opts.status(), 200, "{path}");
        assert_eq!(
            opts.headers().get("allow").and_then(|v| v.to_str().ok()),
            Some(allow),
            "{path}"
        );
    }

    let head = gateway.send(Method::HEAD, "/api/voice-runtime").await;
    assert_eq!(head.status(), 200);
    assert!(head.bytes().await.unwrap().is_empty());

    assert_eq!(
        gateway
            .send(Method::POST, "/api/voice-gateway")
            .await
            .status(),
        404
    );
}
