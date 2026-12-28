//! Pure-Rust (`--no-node`) integration coverage for terminal turn-ledger routes:
//!   GET/HEAD/OPTIONS      /api/sessions/:id/turn-ledger
//!   GET/HEAD/POST/OPTIONS /api/sessions/:id/turn-hooks/codex-trust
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

const ACCESS: &str = "turn-ledger-no-node";

struct Gateway {
    root: PathBuf,
    child: Child,
    client: Client,
    base: String,
}

impl Gateway {
    async fn start() -> Self {
        let root = std::env::temp_dir().join(format!(
            "multicc-turn-ledger-{}",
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
async fn ledger_and_codex_trust_native_contracts() {
    let gateway = Gateway::start().await;

    // Unlaunched session answers the shadow envelope with null launch & snapshot.
    let resp = gateway
        .send(Method::GET, "/api/sessions/sess-1/turn-ledger")
        .await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(
        body,
        json!({ "shadow": true, "launch": null, "snapshot": null })
    );

    // Unlaunched or invalid session ID refuses codex-trust with 409.
    for (method, path) in [
        (Method::GET, "/api/sessions/sess-1/turn-hooks/codex-trust"),
        (Method::POST, "/api/sessions/sess-1/turn-hooks/codex-trust"),
        (Method::GET, "/api/sessions/bad%20id/turn-hooks/codex-trust"),
    ] {
        let resp = gateway.send(method.clone(), path).await;
        assert_eq!(resp.status(), 409, "{method} {path}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body, json!({ "error": "not a launched codex terminal" }));
    }
}

#[tokio::test]
async fn options_head_and_auth_gate_contracts() {
    let gateway = Gateway::start().await;

    let ledger_opts = gateway
        .send(Method::OPTIONS, "/api/sessions/s1/turn-ledger")
        .await;
    assert_eq!(ledger_opts.status(), 200);
    assert_eq!(
        ledger_opts
            .headers()
            .get("allow")
            .and_then(|v| v.to_str().ok()),
        Some("GET,HEAD")
    );

    let trust_opts = gateway
        .send(Method::OPTIONS, "/api/sessions/s1/turn-hooks/codex-trust")
        .await;
    assert_eq!(trust_opts.status(), 200);
    assert_eq!(
        trust_opts
            .headers()
            .get("allow")
            .and_then(|v| v.to_str().ok()),
        Some("GET,HEAD,POST")
    );

    let head = gateway
        .send(Method::HEAD, "/api/sessions/s1/turn-ledger")
        .await;
    assert_eq!(head.status(), 200);
    assert!(head.bytes().await.unwrap().is_empty());

    // Unregistered verb and unknown hook path return 404.
    assert_eq!(
        gateway
            .send(Method::POST, "/api/sessions/s1/turn-ledger")
            .await
            .status(),
        404
    );
    assert_eq!(
        gateway
            .send(Method::GET, "/api/sessions/s1/turn-hooks/other")
            .await
            .status(),
        404
    );

    // External host without token is refused.
    let unauth = gateway
        .client
        .get(format!("{}/api/sessions/s1/turn-ledger", gateway.base))
        .header("Host", "remote.example")
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), 403);
}
