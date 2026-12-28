//! Pure-Rust (`--no-node`) integration coverage for model catalog routes:
//!   GET/HEAD/OPTIONS /api/{opencode,qoder,grok,commandcode,codebuddy,agy}/models
//!   GET/HEAD/OPTIONS /api/providers/:id/models
//!   GET/HEAD/OPTIONS /api/codex/models
//!   POST/OPTIONS     /api/codex/models/sync
use crate::common;

use std::{
    fs,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

use reqwest::{Client, Method, Response};
use serde_json::json;

const ACCESS: &str = "model-catalogs-no-node";

struct Gateway {
    root: PathBuf,
    child: Child,
    client: Client,
    base: String,
}

impl Gateway {
    async fn start(seed: impl FnOnce(&Path)) -> Self {
        let root = std::env::temp_dir().join(format!(
            "multicc-model-catalogs-{}",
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

#[tokio::test]
async fn provider_and_codex_model_catalog_native_contracts() {
    let gateway = Gateway::start(|data| {
        let providers = json!({
            "version": 1,
            "providers": [
                {
                    "id": "claude-demo",
                    "appType": "claude",
                    "name": "Claude Demo",
                    "model": "claude-sonnet-4",
                    "baseUrl": "http://127.0.0.1:9"
                }
            ]
        });
        fs::write(
            data.join("providers.json"),
            serde_json::to_string_pretty(&providers).unwrap(),
        )
        .unwrap();
    })
    .await;

    // Missing provider returns 404 + Cache-Control: no-store.
    let missing_provider = gateway
        .send(Method::GET, "/api/providers/missing-id/models")
        .await;
    assert_eq!(missing_provider.status(), 404);
    assert_eq!(
        missing_provider
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );

    // Codex models rejects unknown provider (404) and non-Codex provider (400).
    let codex_missing = gateway
        .send(Method::GET, "/api/codex/models?providerId=missing-codex")
        .await;
    assert_eq!(codex_missing.status(), 404);
    assert_eq!(
        codex_missing
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );

    let codex_wrong_type = gateway
        .send(Method::GET, "/api/codex/models?providerId=claude-demo")
        .await;
    assert_eq!(codex_wrong_type.status(), 400);

    // POST /api/codex/models/sync reads providerId from JSON body.
    let sync_wrong = gateway
        .request(Method::POST, "/api/codex/models/sync")
        .json(&json!({ "providerId": "claude-demo" }))
        .send()
        .await
        .unwrap();
    assert_eq!(sync_wrong.status(), 400);

    // HEAD matches GET status and has empty body.
    let head = gateway
        .send(Method::HEAD, "/api/providers/missing-id/models")
        .await;
    assert_eq!(head.status(), 404);
    assert!(head.bytes().await.unwrap().is_empty());
}

#[tokio::test]
async fn options_allow_lists_and_unmatched_routes() {
    let gateway = Gateway::start(|_| {}).await;

    for (path, allow) in [
        ("/api/opencode/models", "GET,HEAD"),
        ("/api/qoder/models", "GET,HEAD"),
        ("/api/grok/models", "GET,HEAD"),
        ("/api/commandcode/models", "GET,HEAD"),
        ("/api/codebuddy/models", "GET,HEAD"),
        ("/api/agy/models", "GET,HEAD"),
        ("/api/codex/models", "GET,HEAD"),
        ("/api/codex/models/sync", "POST"),
    ] {
        let opts = gateway.send(Method::OPTIONS, path).await;
        assert_eq!(opts.status(), 200, "{path}");
        assert_eq!(
            opts.headers().get("allow").and_then(|v| v.to_str().ok()),
            Some(allow),
            "{path}"
        );
    }

    // `/api/providers/:id/models` shares its three-segment shape with
    // `PATCH|DELETE /api/providers/:appType/:id`.
    let prov_opts = gateway
        .send(Method::OPTIONS, "/api/providers/demo/models")
        .await;
    assert_eq!(prov_opts.status(), 200);
    let allow = prov_opts
        .headers()
        .get("allow")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(
        allow.contains("GET") && allow.contains("HEAD"),
        "allow={allow}"
    );

    assert_eq!(
        gateway
            .send(Method::POST, "/api/codex/models")
            .await
            .status(),
        404
    );
}
