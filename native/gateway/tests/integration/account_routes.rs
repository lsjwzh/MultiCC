//! Pure-Rust (`--no-node`) integration coverage for the account / credential routes:
//!
//!   GET/HEAD/POST         /api/claude/accounts
//!   POST/GET/HEAD/DELETE  /api/claude/accounts/:id/{activate,login-status,login-callback,relogin,quota}
//!   GET/HEAD/POST         /api/codex/accounts
//!   POST/GET/HEAD/DELETE  /api/codex/accounts/:id/{activate,login-status,login-callback,relogin}
//!   GET/HEAD/PUT/POST     /api/zcode/auth{,/sync,/check,/login}
//!   GET/HEAD/PUT/POST     /api/kimi/auth{,/check,/login}
//!   GET/HEAD/POST         /api/cli-accounts/:cli
//!   PATCH/DELETE          /api/cli-accounts/:cli/:id
//!   GET/HEAD/POST         /api/{claude,codex}/oauth/{status,login}
//!   GET/HEAD/POST         /api/commandcode/auth/{status,login}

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

const ACCESS: &str = "account-routes-no-node";

struct Gateway {
    root: PathBuf,
    child: Child,
    client: Client,
    base: String,
}

impl Gateway {
    async fn start() -> Self {
        let root = std::env::temp_dir().join(format!(
            "multicc-account-routes-{}",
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

    async fn send_json(&self, method: Method, path: &str, body: &Value) -> Response {
        self.request(method, path).json(body).send().await.unwrap()
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        common::terminate_gateway_child(&mut self.child);
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[tokio::test]
async fn cli_key_accounts_crud_and_secret_redaction() {
    let gateway = Gateway::start().await;

    let initial = gateway
        .send(Method::GET, "/api/cli-accounts/opencode")
        .await;
    assert_eq!(initial.status(), 200);
    let initial_body: Value = initial.json().await.unwrap();
    assert_eq!(initial_body["ok"], true);
    assert_eq!(initial_body["accounts"], json!([]));

    // Unsupported CLI is rejected with 404.
    let bad_cli = gateway.send(Method::GET, "/api/cli-accounts/unknown").await;
    assert_eq!(bad_cli.status(), 404);

    // Invalid API key is rejected.
    let bad_key = gateway
        .send_json(
            Method::POST,
            "/api/cli-accounts/opencode",
            &json!({ "label": "Too Short", "apiKey": "short" }),
        )
        .await;
    assert_eq!(bad_key.status(), 400);

    // Create returns 201 and never echoes the raw API key.
    let raw_key = "sk-opencode-super-secret-9876";
    let created = gateway
        .send_json(
            Method::POST,
            "/api/cli-accounts/opencode",
            &json!({ "label": "Primary", "apiKey": raw_key }),
        )
        .await;
    assert_eq!(created.status(), 201);
    let created_text = created.text().await.unwrap();
    assert!(!created_text.contains(raw_key), "{created_text}");
    let created_json: Value = serde_json::from_str(&created_text).unwrap();
    assert_eq!(created_json["ok"], true);
    let id = created_json["account"]["id"].as_str().unwrap().to_owned();
    assert_eq!(created_json["account"]["label"], "Primary");
    assert_eq!(created_json["account"]["keyHint"], "…9876");

    // Patch updates label without leaking secrets.
    let patched = gateway
        .send_json(
            Method::PATCH,
            &format!("/api/cli-accounts/opencode/{id}"),
            &json!({ "label": "Renamed" }),
        )
        .await;
    assert_eq!(patched.status(), 200);
    let patched_json: Value = patched.json().await.unwrap();
    assert_eq!(patched_json["account"]["label"], "Renamed");

    // Delete removes the account.
    let deleted = gateway
        .send(Method::DELETE, &format!("/api/cli-accounts/opencode/{id}"))
        .await;
    assert_eq!(deleted.status(), 200);
    assert_eq!(deleted.json::<Value>().await.unwrap()["ok"], true);

    let after = gateway
        .send(Method::GET, "/api/cli-accounts/opencode")
        .await;
    assert_eq!(after.json::<Value>().await.unwrap()["accounts"], json!([]));
}

#[tokio::test]
async fn official_accounts_oauth_and_cli_auth_status_routes() {
    let gateway = Gateway::start().await;

    for path in [
        "/api/claude/accounts",
        "/api/codex/accounts",
        "/api/claude/oauth/status",
        "/api/codex/oauth/status",
        "/api/commandcode/auth/status",
        "/api/zcode/auth",
        "/api/kimi/auth",
    ] {
        let resp = gateway.send(Method::GET, path).await;
        assert_eq!(resp.status(), 200, "GET {path}");
        let body: Value = resp.json().await.unwrap();
        assert!(body.is_object(), "GET {path} -> {body}");
    }

    // Malformed percent-encoding in :id yields 400.
    let bad_param = gateway
        .send(Method::DELETE, "/api/claude/accounts/%E0%A4%A")
        .await;
    assert_eq!(bad_param.status(), 400);

    // Built-in global account cannot be deleted (409); invalid id is 400; missing quota is 404.
    let del_global = gateway
        .send(Method::DELETE, "/api/claude/accounts/global")
        .await;
    assert_eq!(del_global.status(), 409);

    let del_invalid = gateway
        .send(Method::DELETE, "/api/claude/accounts/not-hex-id")
        .await;
    assert_eq!(del_invalid.status(), 400);

    let missing_quota = gateway
        .send(Method::GET, "/api/claude/accounts/0000000000000000/quota")
        .await;
    assert_eq!(missing_quota.status(), 404);

    // OPTIONS Allow lists and HEAD parity.
    for (path, expected_allow) in [
        ("/api/claude/accounts", "GET,HEAD,POST"),
        ("/api/codex/accounts", "GET,HEAD,POST"),
        ("/api/zcode/auth", "GET,HEAD,PUT"),
        ("/api/kimi/auth", "GET,HEAD,PUT"),
        ("/api/cli-accounts/opencode", "GET,HEAD,POST"),
        ("/api/cli-accounts/opencode/id-1", "PATCH,DELETE"),
        ("/api/claude/oauth/status", "GET,HEAD"),
        ("/api/codex/oauth/status", "GET,HEAD"),
        ("/api/commandcode/auth/status", "GET,HEAD"),
    ] {
        let opt = gateway.send(Method::OPTIONS, path).await;
        assert_eq!(opt.status(), 200, "OPTIONS {path}");
        assert_eq!(
            opt.headers().get("allow").and_then(|v| v.to_str().ok()),
            Some(expected_allow),
            "OPTIONS {path}"
        );
    }

    let head = gateway.send(Method::HEAD, "/api/claude/oauth/status").await;
    assert_eq!(head.status(), 200);
    assert_eq!(head.bytes().await.unwrap().len(), 0);
}
