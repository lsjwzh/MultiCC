//! Pure-Rust (`--no-node`) integration coverage for read-only host routes:
//!   GET/HEAD/OPTIONS /api/push/vapid-key
//!   GET/HEAD/OPTIONS /api/push/health
//!   GET/HEAD/OPTIONS /api/settings/notify
//!   GET/HEAD/OPTIONS /api/settings/tunnel
//!   GET/HEAD/OPTIONS /api/tunnel/funnel
//!   GET/HEAD/OPTIONS /api/tunnel/ipv6
//!   GET/HEAD/OPTIONS /api/tunnel/sakurafrp
//!   GET/HEAD/OPTIONS /api/settings/access-token
//!   GET/HEAD/OPTIONS /api/settings/power
//!   GET/HEAD/OPTIONS /api/host/battery
use crate::common;

use std::{
    fs,
    net::TcpListener,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};

use reqwest::{Client, Method, Response};
use serde_json::Value;

const ACCESS: &str = "host-read-secret-9876";

struct Gateway {
    root: PathBuf,
    child: Child,
    client: Client,
    base: String,
}

impl Gateway {
    async fn start() -> Self {
        let root = std::env::temp_dir().join(format!(
            "multicc-host-read-{}",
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
async fn host_read_routes_answer_natively_and_preserve_masking_and_locality() {
    let gateway = Gateway::start().await;

    // Access token masks all but last 4 chars and tracks request locality.
    let token_local: Value = gateway
        .send(Method::GET, "/api/settings/access-token")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(token_local["hasToken"], true);
    assert_eq!(token_local["masked"], "****9876");
    assert_eq!(token_local["canEdit"], true);

    let token_proxied: Value = gateway
        .request(Method::GET, "/api/settings/access-token")
        .header("x-forwarded-for", "203.0.113.10")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(token_proxied["masked"], "****9876");
    assert_eq!(token_proxied["canEdit"], false);

    // Power settings reflect request locality on macOS (`unlockPassword.canEdit`)
    // and return `{ available: false, enabled: false }` on non-macOS hosts.
    let power_local: Value = gateway
        .send(Method::GET, "/api/settings/power")
        .await
        .json()
        .await
        .unwrap();
    assert!(power_local["available"].is_boolean());
    assert!(power_local["enabled"].is_boolean());

    let power_remote: Value = gateway
        .request(Method::GET, "/api/settings/power")
        .header("x-forwarded-for", "203.0.113.10")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    if power_local["available"] == true {
        assert_eq!(power_local["unlockPassword"]["canEdit"], true);
        assert_eq!(power_remote["unlockPassword"]["canEdit"], false);
    }

    // Push, notify, tunnel, and battery routes all answer 200 JSON natively.
    let vapid = gateway.send(Method::GET, "/api/push/vapid-key").await;
    assert_eq!(vapid.status(), 200);
    let vapid_json: Value = vapid.json().await.unwrap();
    assert!(vapid_json["publicKey"].is_string());

    let health = gateway.send(Method::GET, "/api/push/health").await;
    assert_eq!(health.status(), 200);
    let health_json: Value = health.json().await.unwrap();
    assert!(health_json["subscriptions"].is_array());

    for path in [
        "/api/settings/notify",
        "/api/settings/tunnel",
        "/api/tunnel/funnel",
        "/api/tunnel/ipv6",
        "/api/tunnel/sakurafrp",
        "/api/host/battery",
    ] {
        let resp = gateway.send(Method::GET, path).await;
        assert_eq!(resp.status(), 200, "{path}");
        let body: Value = resp.json().await.unwrap();
        assert!(body.is_object(), "{path}: {body}");
    }
}

#[tokio::test]
async fn options_head_case_matching_and_auth_gate() {
    let gateway = Gateway::start().await;

    for (path, allow) in [
        ("/api/push/vapid-key", "GET,HEAD"),
        ("/api/push/health", "GET,HEAD"),
        ("/api/tunnel/ipv6", "GET,HEAD"),
        ("/api/tunnel/sakurafrp", "GET,HEAD"),
        ("/api/host/battery", "GET,HEAD"),
        ("/api/settings/notify", "GET,HEAD,POST"),
        ("/api/settings/tunnel", "GET,HEAD,POST"),
        ("/api/tunnel/funnel", "GET,HEAD,POST"),
        ("/api/settings/access-token", "GET,HEAD,POST"),
        ("/api/settings/power", "GET,HEAD,POST"),
    ] {
        let opts = gateway.send(Method::OPTIONS, path).await;
        assert_eq!(opts.status(), 200, "{path}");
        assert_eq!(
            opts.headers().get("allow").and_then(|v| v.to_str().ok()),
            Some(allow),
            "{path}"
        );
    }

    // Case-insensitive + single trailing slash matching.
    let mixed = gateway
        .send(Method::GET, "/api/Settings/Access-Token/")
        .await;
    assert_eq!(mixed.status(), 200);

    let head = gateway.send(Method::HEAD, "/api/settings/notify").await;
    assert_eq!(head.status(), 200);
    assert!(head.bytes().await.unwrap().is_empty());

    // External host without token is refused by auth gate.
    let unauth = gateway
        .client
        .get(format!("{}/api/settings/access-token", gateway.base))
        .header("Host", "remote.example")
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), 403);
}
