//! Pure-Rust (`--no-node`) integration coverage for `GET/HEAD/OPTIONS /api/subagent-defaults`
//! and `POST/OPTIONS /api/subagent-defaults/sync`.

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

const ACCESS: &str = "subagent-defaults-no-node";

struct Gateway {
    root: PathBuf,
    child: Child,
    client: Client,
    base: String,
}

impl Gateway {
    async fn start(seed: impl FnOnce(&Path, &Path)) -> Self {
        let root = std::env::temp_dir().join(format!(
            "multicc-subagent-defaults-{}",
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
async fn subagent_defaults_get_dry_run_sync_and_clear() {
    let gateway = Gateway::start(|_, _| {}).await;

    let initial = gateway.send(Method::GET, "/api/subagent-defaults").await;
    assert_eq!(initial.status(), 200);
    assert_eq!(
        initial.json::<Value>().await.unwrap(),
        json!({ "ok": true, "defaults": { "claude": null, "codex": null } })
    );

    // Dry run plans without persisting.
    let dry = gateway
        .post_json(
            "/api/subagent-defaults/sync",
            &json!({
                "cli": "claude",
                "dryRun": true,
                "subagent": { "providerId": "claude-official", "model": "claude-haiku-4-5" }
            }),
        )
        .await;
    assert_eq!(dry.status(), 200);
    let dry_body: Value = dry.json().await.unwrap();
    assert_eq!(dry_body["ok"], true);
    assert_eq!(dry_body["dryRun"], true);
    assert_eq!(dry_body["family"], "claude");
    assert_eq!(
        gateway
            .send(Method::GET, "/api/subagent-defaults")
            .await
            .json::<Value>()
            .await
            .unwrap()["defaults"]["claude"],
        Value::Null
    );

    // Apply persists the default.
    let synced = gateway
        .post_json(
            "/api/subagent-defaults/sync",
            &json!({
                "cli": "claude",
                "subagent": { "providerId": "claude-official", "model": "claude-haiku-4-5" }
            }),
        )
        .await;
    assert_eq!(synced.status(), 200);
    let body: Value = synced.json().await.unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["family"], "claude");
    assert_eq!(
        body["defaults"]["claude"],
        json!({ "providerId": "claude-official", "model": "claude-haiku-4-5" })
    );

    let after = gateway.send(Method::GET, "/api/subagent-defaults").await;
    assert_eq!(after.status(), 200);
    assert_eq!(
        after.json::<Value>().await.unwrap()["defaults"]["claude"],
        json!({ "providerId": "claude-official", "model": "claude-haiku-4-5" })
    );

    // Clearing the default sets it back to null.
    let cleared = gateway
        .post_json(
            "/api/subagent-defaults/sync",
            &json!({ "cli": "claude", "subagent": null }),
        )
        .await;
    assert_eq!(cleared.status(), 200);
    assert_eq!(
        cleared.json::<Value>().await.unwrap()["defaults"]["claude"],
        Value::Null
    );
}

#[tokio::test]
async fn subagent_defaults_malformed_stored_values_and_validation_and_options_head() {
    let gateway = Gateway::start(|_, data| {
        fs::write(
            data.join("provider-defaults.json"),
            json!({
                "subagent": {
                    "claude": "not-an-object",
                    "codex": { "providerId": "", "model": "gpt-5" }
                }
            })
            .to_string(),
        )
        .unwrap();
    })
    .await;

    let stored = gateway.send(Method::GET, "/api/subagent-defaults").await;
    assert_eq!(stored.status(), 200);
    assert_eq!(
        stored.json::<Value>().await.unwrap(),
        json!({ "ok": true, "defaults": { "claude": null, "codex": null } })
    );

    // Invalid CLI and unknown provider return 400.
    let bad_cli = gateway
        .post_json("/api/subagent-defaults/sync", &json!({ "cli": "opencode" }))
        .await;
    assert_eq!(bad_cli.status(), 400);

    let missing_provider = gateway
        .post_json(
            "/api/subagent-defaults/sync",
            &json!({
                "cli": "claude",
                "subagent": { "providerId": "nonexistent-provider", "model": "claude-haiku-4-5" }
            }),
        )
        .await;
    assert_eq!(missing_provider.status(), 400);

    // OPTIONS Allow lists.
    let opt_get = gateway
        .send(Method::OPTIONS, "/api/subagent-defaults")
        .await;
    assert_eq!(opt_get.status(), 200);
    assert_eq!(
        opt_get.headers().get("allow").and_then(|v| v.to_str().ok()),
        Some("GET,HEAD")
    );
    let opt_sync = gateway
        .send(Method::OPTIONS, "/api/subagent-defaults/sync")
        .await;
    assert_eq!(opt_sync.status(), 200);
    assert_eq!(
        opt_sync
            .headers()
            .get("allow")
            .and_then(|v| v.to_str().ok()),
        Some("POST")
    );

    // HEAD matches GET with empty body.
    let head = gateway.send(Method::HEAD, "/api/subagent-defaults").await;
    assert_eq!(head.status(), 200);
    assert_eq!(
        head.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("application/json; charset=utf-8")
    );
    assert_eq!(head.bytes().await.unwrap().len(), 0);
}
