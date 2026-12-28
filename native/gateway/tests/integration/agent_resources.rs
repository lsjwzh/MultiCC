//! Pure-Rust (`--no-node`) integration coverage for agent resource routes:
//!   GET/HEAD/OPTIONS /api/agent-resources/skills
//!   GET/HEAD/OPTIONS /api/agent-presets
//!   GET/HEAD/OPTIONS /api/agent-presets/:id
//!   GET/HEAD/OPTIONS /api/agent-resources/claude-sessions
//!   DELETE/OPTIONS   /api/agent-resources/claude-sessions/:project/:id
//!   DELETE/OPTIONS   /api/agent-resources/claude-sessions?olderThanDays=N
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

const ACCESS: &str = "agent-resources-no-node";

struct Gateway {
    root: PathBuf,
    child: Child,
    client: Client,
    base: String,
}

impl Gateway {
    async fn start(seed: impl FnOnce(&Path, &Path, &Path)) -> Self {
        let root = std::env::temp_dir().join(format!(
            "multicc-agent-resources-{}",
            multicc_core::random_id::random_uuid_v4().expect("test ID"),
        ));
        let home = root.join("home");
        let data = root.join("data");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(root.join("public")).unwrap();
        fs::create_dir_all(root.join("skills")).unwrap();
        seed(&root, &home, &data);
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
async fn skills_presets_and_claude_sessions_respond_natively() {
    let gateway = Gateway::start(|root, home, _data| {
        let presets = json!({
            "source": "builtin",
            "version": "1",
            "generatedAt": "2026-01-01T00:00:00Z",
            "categories": ["dev"],
            "featured": ["Preset One"],
            "presets": [
                {
                    "id": "Preset One",
                    "name": "Preset One",
                    "prompt": "Secret prompt body",
                    "defaultCli": "claude"
                }
            ]
        });
        fs::write(
            root.join("public/agent-presets.json"),
            serde_json::to_string_pretty(&presets).unwrap(),
        )
        .unwrap();

        let claude_proj = home.join(".claude/projects/demo-proj");
        fs::create_dir_all(&claude_proj).unwrap();
        fs::write(
            claude_proj.join("11111111-2222-4333-8444-555555555555.jsonl"),
            "{\"type\":\"user\",\"message\":{\"content\":\"hi\"}}\n",
        )
        .unwrap();
    })
    .await;

    // Skills route returns { skills, counts: { claude, codex } }.
    let skills_resp = gateway
        .send(Method::GET, "/api/agent-resources/skills")
        .await;
    assert_eq!(skills_resp.status(), 200);
    let skills_json: Value = skills_resp.json().await.unwrap();
    assert!(skills_json["skills"].is_array());
    assert!(skills_json["counts"]["claude"].is_number());
    assert!(skills_json["counts"]["codex"].is_number());

    // Presets list omits prompt; single preset lookup decodes URI and includes prompt.
    let list_resp = gateway.send(Method::GET, "/api/agent-presets").await;
    assert_eq!(list_resp.status(), 200);
    let list_json: Value = list_resp.json().await.unwrap();
    assert_eq!(list_json["source"], "builtin");
    assert_eq!(list_json["presets"][0]["id"], "Preset One");
    assert!(list_json["presets"][0].get("prompt").is_none());

    let one_resp = gateway
        .send(Method::GET, "/api/agent-presets/Preset%20One")
        .await;
    assert_eq!(one_resp.status(), 200);
    let one_json: Value = one_resp.json().await.unwrap();
    assert_eq!(one_json["id"], "Preset One");
    assert_eq!(one_json["prompt"], "Secret prompt body");

    let missing = gateway
        .send(Method::GET, "/api/agent-presets/missing")
        .await;
    assert_eq!(missing.status(), 404);
    assert_eq!(
        missing.json::<Value>().await.unwrap(),
        json!({ "error": "not found" })
    );

    // Claude sessions listing and single delete.
    let hist = gateway
        .send(Method::GET, "/api/agent-resources/claude-sessions")
        .await;
    assert_eq!(hist.status(), 200);
    let hist_json: Value = hist.json().await.unwrap();
    assert_eq!(hist_json["count"], 1);
    assert_eq!(hist_json["protectedCount"], 0);

    let del = gateway
        .send(
            Method::DELETE,
            "/api/agent-resources/claude-sessions/demo-proj/11111111-2222-4333-8444-555555555555",
        )
        .await;
    assert_eq!(del.status(), 200);
    assert_eq!(del.json::<Value>().await.unwrap()["ok"], true);

    let del_missing = gateway
        .send(
            Method::DELETE,
            "/api/agent-resources/claude-sessions/demo-proj/11111111-2222-4333-8444-555555555555",
        )
        .await;
    assert_eq!(del_missing.status(), 404);

    // Purge validates olderThanDays >= 1.
    let bad_purge = gateway
        .send(
            Method::DELETE,
            "/api/agent-resources/claude-sessions?olderThanDays=0",
        )
        .await;
    assert_eq!(bad_purge.status(), 400);
    assert_eq!(
        bad_purge.json::<Value>().await.unwrap(),
        json!({ "error": "olderThanDays must be at least 1" })
    );

    let ok_purge = gateway
        .send(
            Method::DELETE,
            "/api/agent-resources/claude-sessions?olderThanDays=30",
        )
        .await;
    assert_eq!(ok_purge.status(), 200);
    let purge_json: Value = ok_purge.json().await.unwrap();
    assert_eq!(purge_json["ok"], true);
    assert_eq!(purge_json["deleted"], 0);
}

#[tokio::test]
async fn presets_missing_file_returns_500_and_options_head_contracts() {
    let gateway = Gateway::start(|_, _, _| {}).await;

    let broken = gateway.send(Method::GET, "/api/agent-presets").await;
    assert_eq!(broken.status(), 500);
    assert_eq!(
        broken.json::<Value>().await.unwrap(),
        json!({ "error": "agent presets unavailable" })
    );

    for (path, allow) in [
        ("/api/agent-resources/skills", "GET,HEAD"),
        ("/api/agent-presets", "GET,HEAD"),
        ("/api/agent-presets/any", "GET,HEAD"),
        ("/api/agent-resources/claude-sessions", "GET,HEAD,DELETE"),
        ("/api/agent-resources/claude-sessions/p/id", "DELETE"),
    ] {
        let opts = gateway.send(Method::OPTIONS, path).await;
        assert_eq!(opts.status(), 200, "{path}");
        assert_eq!(
            opts.headers().get("allow").and_then(|v| v.to_str().ok()),
            Some(allow),
            "{path}"
        );
    }

    let head = gateway
        .send(Method::HEAD, "/api/agent-resources/skills")
        .await;
    assert_eq!(head.status(), 200);
    assert!(head.bytes().await.unwrap().is_empty());
}
