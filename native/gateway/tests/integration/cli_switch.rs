//! Pure-Rust (`--no-node`) integration coverage for
//! `POST/OPTIONS /api/sessions/:id/switch-cli`.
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

const ACCESS: &str = "cli-switch-no-node";

struct Gateway {
    root: PathBuf,
    child: Child,
    client: Client,
    base: String,
}

impl Gateway {
    async fn start(seed: impl FnOnce(&Path)) -> Self {
        let root = std::env::temp_dir().join(format!(
            "multicc-cli-switch-{}",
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
async fn switch_cli_enforces_gates_internal_slot_guard_and_noop() {
    let gateway = Gateway::start(|data| {
        let dir = data.parent().unwrap().join("ws");
        fs::create_dir_all(&dir).unwrap();
        let sessions = json!([
            {
                "id": "chat-1",
                "directoryId": "dir-1",
                "worktreePath": dir,
                "kind": "chat",
                "cli": "claude",
                "name": "Chat"
            },
            {
                "id": "term-1",
                "directoryId": "dir-1",
                "worktreePath": dir,
                "kind": "terminal",
                "cli": "claude",
                "name": "Terminal"
            },
            {
                "id": "slot-1",
                "directoryId": "dir-1",
                "worktreePath": dir,
                "kind": "chat",
                "cli": "claude",
                "taskExecutionSlot": true,
                "name": "Internal Slot"
            }
        ]);
        fs::write(
            data.join("sessions.json"),
            serde_json::to_string_pretty(&sessions).unwrap(),
        )
        .unwrap();
    })
    .await;

    // Internal execution slot is invisible for both POST and OPTIONS.
    let slot_post = gateway
        .post_json(
            "/api/sessions/slot-1/switch-cli",
            &json!({ "cli": "codex" }),
        )
        .await;
    assert_eq!(slot_post.status(), 404);
    let slot_opts = gateway
        .request(Method::OPTIONS, "/api/sessions/slot-1/switch-cli")
        .send()
        .await
        .unwrap();
    assert_eq!(slot_opts.status(), 404);

    // Missing session -> 404.
    let missing = gateway
        .post_json(
            "/api/sessions/absent/switch-cli",
            &json!({ "cli": "codex" }),
        )
        .await;
    assert_eq!(missing.status(), 404);

    // Non-chat session -> 400.
    let non_chat = gateway
        .post_json(
            "/api/sessions/term-1/switch-cli",
            &json!({ "cli": "codex" }),
        )
        .await;
    assert_eq!(non_chat.status(), 400);

    // Unsupported CLI -> 400.
    let bad_cli = gateway
        .post_json("/api/sessions/chat-1/switch-cli", &json!({ "cli": "nope" }))
        .await;
    assert_eq!(bad_cli.status(), 400);

    // Same CLI -> 200 noop (also tests case-insensitive route matching).
    let noop = gateway
        .post_json(
            "/api/Sessions/chat-1/Switch-Cli/",
            &json!({ "cli": "claude" }),
        )
        .await;
    assert_eq!(noop.status(), 200);
    let noop_json: Value = noop.json().await.unwrap();
    assert_eq!(noop_json["ok"], true);
    assert_eq!(noop_json["changed"], false);
    assert_eq!(noop_json["cli"], "claude");

    // Malformed percent-encoded param -> 400.
    let bad_param = gateway
        .post_json(
            "/api/sessions/%E0%A4%A/switch-cli",
            &json!({ "cli": "codex" }),
        )
        .await;
    assert_eq!(bad_param.status(), 400);

    // Malformed JSON body -> 400.
    let bad_json = gateway
        .request(Method::POST, "/api/sessions/chat-1/switch-cli")
        .header("content-type", "application/json")
        .body("{not-json")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_json.status(), 400);

    // OPTIONS returns Allow: POST; GET returns 404.
    let opts = gateway
        .request(Method::OPTIONS, "/api/sessions/chat-1/switch-cli")
        .send()
        .await
        .unwrap();
    assert_eq!(opts.status(), 200);
    assert_eq!(
        opts.headers().get("allow").and_then(|v| v.to_str().ok()),
        Some("POST")
    );
    let get = gateway
        .request(Method::GET, "/api/sessions/chat-1/switch-cli")
        .send()
        .await
        .unwrap();
    assert_eq!(get.status(), 404);
}
