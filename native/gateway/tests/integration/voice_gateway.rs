//! Pure-Rust (`--no-node`) integration coverage for voice-gateway directory routes:
//!   GET/HEAD/OPTIONS         /api[/v1]/voice-gateways
//!   GET/HEAD/PUT/DEL/OPTIONS /api[/v1]/directories/:id/voice-gateway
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

const ACCESS: &str = "voice-gateway-no-node";

struct Gateway {
    root: PathBuf,
    child: Child,
    client: Client,
    base: String,
}

impl Gateway {
    async fn start(seed: impl FnOnce(&Path, &Path)) -> Self {
        let root = std::env::temp_dir().join(format!(
            "multicc-voice-gateway-{}",
            multicc_core::random_id::random_uuid_v4().expect("test ID"),
        ));
        let home = root.join("home");
        let data = root.join("data");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&data).unwrap();
        seed(&root, &data);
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
async fn voice_gateway_crud_legacy_and_v1_envelopes() {
    let gateway = Gateway::start(|root, data| {
        let dir = root.join("workspace-1");
        fs::create_dir_all(&dir).unwrap();
        let dirs = json!([
            {
                "id": "dir-1",
                "name": "Workspace 1",
                "path": dir
            }
        ]);
        fs::write(
            data.join("directories.json"),
            serde_json::to_string_pretty(&dirs).unwrap(),
        )
        .unwrap();
        let sessions = json!([
            {
                "id": "cmd-1",
                "type": "commander",
                "dirId": "dir-1",
                "worktreePath": dir
            }
        ]);
        fs::write(
            data.join("sessions.json"),
            serde_json::to_string_pretty(&sessions).unwrap(),
        )
        .unwrap();
    })
    .await;

    // Initial list is empty with Cache-Control: no-store for both legacy and v1.
    let list = gateway.send(Method::GET, "/api/voice-gateways").await;
    assert_eq!(list.status(), 200);
    assert_eq!(
        list.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        list.json::<Value>().await.unwrap(),
        json!({ "ok": true, "gateways": [] })
    );

    let list_v1 = gateway.send(Method::GET, "/api/v1/voice-gateways").await;
    assert_eq!(list_v1.status(), 200);
    let list_v1_json: Value = list_v1.json().await.unwrap();
    assert_eq!(list_v1_json["ok"], true);
    assert_eq!(list_v1_json["gateways"], json!([]));
    assert_eq!(list_v1_json["apiVersion"], "v1");
    assert!(list_v1_json["requestId"].is_string());

    // Invalid autoInstall is rejected before touching state in both legacy and v1.
    let bad_legacy = gateway
        .request(Method::PUT, "/api/directories/dir-1/voice-gateway")
        .json(&json!({ "autoInstall": "yes" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_legacy.status(), 400);
    let bad_v1 = gateway
        .request(Method::PUT, "/api/v1/directories/dir-1/voice-gateway")
        .json(&json!({ "autoInstall": "yes" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_v1.status(), 400);
    assert_eq!(
        bad_v1.json::<Value>().await.unwrap()["code"],
        "voice_gateway_auto_install_invalid"
    );

    // Missing directory returns 404; malformed percent escape returns 400.
    assert_eq!(
        gateway
            .send(Method::GET, "/api/directories/missing/voice-gateway")
            .await
            .status(),
        404
    );
    assert_eq!(
        gateway
            .send(Method::GET, "/api/directories/%E0%A4%A/voice-gateway")
            .await
            .status(),
        400
    );

    // PUT creates (201), second PUT updates (200), GET inspects, list includes it.
    let created = gateway
        .request(Method::PUT, "/api/directories/dir-1/voice-gateway")
        .json(&json!({ "name": "Voice Alpha" }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    assert_eq!(
        created
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let created_json: Value = created.json().await.unwrap();
    assert_eq!(created_json["ok"], true);
    assert_eq!(created_json["created"], true);
    assert!(created_json["gateway"]["acp"].is_object());

    let updated = gateway
        .request(Method::PUT, "/api/v1/directories/dir-1/voice-gateway")
        .json(&json!({ "name": "Voice Beta" }))
        .send()
        .await
        .unwrap();
    assert_eq!(updated.status(), 200);
    let updated_json: Value = updated.json().await.unwrap();
    assert_eq!(updated_json["created"], false);
    assert!(updated_json["gateway"].get("acp").is_none());
    assert_eq!(updated_json["apiVersion"], "v1");
    assert!(updated_json["requestId"].is_string());

    let inspected = gateway
        .send(Method::GET, "/api/directories/dir-1/voice-gateway")
        .await;
    assert_eq!(inspected.status(), 200);
    let inspected_json: Value = inspected.json().await.unwrap();
    assert_eq!(inspected_json["ok"], true);
    assert_eq!(inspected_json["gateway"]["directoryId"], "dir-1");

    // DELETE removes it and omits Cache-Control: no-store.
    let deleted = gateway
        .send(Method::DELETE, "/api/directories/dir-1/voice-gateway")
        .await;
    assert_eq!(deleted.status(), 200);
    assert!(deleted.headers().get("cache-control").is_none());
    let deleted_json: Value = deleted.json().await.unwrap();
    assert_eq!(deleted_json["ok"], true);
    assert_eq!(deleted_json["directoryId"], "dir-1");

    assert_eq!(
        gateway
            .send(Method::DELETE, "/api/directories/dir-1/voice-gateway")
            .await
            .status(),
        404
    );
}

#[tokio::test]
async fn voice_gateway_options_head_and_claim_boundaries() {
    let gateway = Gateway::start(|_, _| {}).await;

    for (path, allow) in [
        ("/api/voice-gateways", "GET,HEAD"),
        ("/api/v1/voice-gateways", "GET,HEAD"),
        (
            "/api/directories/dir-1/voice-gateway",
            "GET,HEAD,PUT,DELETE",
        ),
        (
            "/api/v1/directories/dir-1/voice-gateway",
            "GET,HEAD,PUT,DELETE",
        ),
    ] {
        let opts = gateway.send(Method::OPTIONS, path).await;
        assert_eq!(opts.status(), 200, "{path}");
        assert_eq!(
            opts.headers().get("allow").and_then(|v| v.to_str().ok()),
            Some(allow),
            "{path}"
        );
    }

    let head = gateway.send(Method::HEAD, "/api/voice-gateways").await;
    assert_eq!(head.status(), 200);
    assert!(head.bytes().await.unwrap().is_empty());

    assert_eq!(
        gateway
            .send(Method::POST, "/api/voice-gateways")
            .await
            .status(),
        404
    );
}
