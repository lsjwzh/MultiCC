//! Pure-Rust (`--no-node`) integration coverage for session-admin routes:
//!   GET/HEAD/OPTIONS /api/sessions, /api/sessions/:id
//!   GET/HEAD/OPTIONS /api/v1/sessions, /api/v1/sessions/:id
//!   GET/HEAD/OPTIONS /api/directories/:id/sessions, /api/v1/directories/:id/workspace
//!   POST/GET/OPTIONS /api/debug/classify{,/test-cases}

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

const ACCESS: &str = "session-admin-no-node";

fn init_git_repo(repo: &Path) {
    fs::create_dir_all(repo).unwrap();
    let run_git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(repo)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("git command");
        assert!(status.success(), "git {args:?} failed");
    };
    run_git(&["init", "-b", "main"]);
    fs::write(repo.join("README.md"), "admin test\n").unwrap();
    run_git(&["add", "README.md"]);
    run_git(&["commit", "-m", "init"]);
}

struct Gateway {
    root: PathBuf,
    child: Child,
    client: Client,
    base: String,
}

impl Gateway {
    async fn start() -> Self {
        let root = std::env::temp_dir().join(format!(
            "multicc-session-admin-{}",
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
            .env(
                "PATH",
                std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
            )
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
        for key in [
            "TMPDIR",
            "SystemRoot",
            "SYSTEMROOT",
            "windir",
            "TEMP",
            "TMP",
        ] {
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
                .timeout(Duration::from_secs(10))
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
async fn session_admin_lists_details_v1_workspace_and_directory_projections() {
    let gateway = Gateway::start().await;
    let repo = gateway.root.join("repo");
    init_git_repo(&repo);

    let dir = gateway
        .post_json(
            "/api/directories",
            &json!({ "name": "Workspace", "path": repo.to_string_lossy() }),
        )
        .await;
    assert_eq!(dir.status(), 200);
    let dir_id = dir.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let sess = gateway
        .post_json(
            &format!("/api/directories/{dir_id}/sessions"),
            &json!({ "kind": "chat", "cli": "claude", "label": "Admin Target" }),
        )
        .await;
    assert_eq!(sess.status(), 200);
    let sid = sess.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Legacy list returns an array; v1 list envelope includes requestId.
    let list = gateway.send(Method::GET, "/api/sessions").await;
    assert_eq!(list.status(), 200);
    let list_json: Value = list.json().await.unwrap();
    assert!(list_json.is_array(), "{list_json}");

    let v1_list = gateway.send(Method::GET, "/api/v1/sessions").await;
    assert_eq!(v1_list.status(), 200);
    let v1_json: Value = v1_list.json().await.unwrap();
    assert!(v1_json["requestId"].is_string());
    assert!(v1_json["sessions"].is_array());

    // Legacy detail & v1 detail.
    let detail = gateway
        .send(Method::GET, &format!("/api/sessions/{sid}"))
        .await;
    assert_eq!(detail.status(), 200);
    assert_eq!(detail.json::<Value>().await.unwrap()["id"], sid);

    let v1_detail = gateway
        .send(Method::GET, &format!("/api/v1/sessions/{sid}"))
        .await;
    assert_eq!(v1_detail.status(), 200);
    assert_eq!(
        v1_detail.json::<Value>().await.unwrap()["session"]["id"],
        sid
    );

    // Directory session list & v1 workspace.
    let dir_sessions = gateway
        .send(Method::GET, &format!("/api/directories/{dir_id}/sessions"))
        .await;
    assert_eq!(dir_sessions.status(), 200);
    let dir_sessions_json: Value = dir_sessions.json().await.unwrap();
    assert!(
        dir_sessions_json["sessions"].is_array() || dir_sessions_json.is_array(),
        "{dir_sessions_json}"
    );

    let workspace = gateway
        .send(
            Method::GET,
            &format!("/api/v1/directories/{dir_id}/workspace"),
        )
        .await;
    assert_eq!(workspace.status(), 200);
    let ws_json: Value = workspace.json().await.unwrap();
    assert_eq!(ws_json["workspace"]["directory"]["id"], dir_id);
}

#[tokio::test]
async fn session_admin_404s_validation_debug_classify_options_and_head() {
    let gateway = Gateway::start().await;

    // Missing sessions answer distinct legacy and v1 404 envelopes.
    let missing = gateway
        .send(Method::GET, "/api/sessions/nonexistent-id")
        .await;
    assert_eq!(missing.status(), 404);
    assert!(missing.json::<Value>().await.unwrap()["error"]
        .as_str()
        .unwrap()
        .eq_ignore_ascii_case("session not found"));

    let missing_v1 = gateway
        .send(Method::GET, "/api/v1/sessions/nonexistent-id")
        .await;
    assert_eq!(missing_v1.status(), 404);
    let missing_v1_json: Value = missing_v1.json().await.unwrap();
    assert_eq!(missing_v1_json["code"], "session_not_found");

    // Malformed percent-escape returns 400.
    let bad_param = gateway.send(Method::GET, "/api/sessions/%E0%A4%A").await;
    assert_eq!(bad_param.status(), 400);

    // Debug classify on missing session returns 404, and test-cases list answers 200.
    let missing_classify = gateway
        .post_json("/api/debug/classify/nonexistent-id", &json!({}))
        .await;
    assert_eq!(missing_classify.status(), 404);

    let cases = gateway
        .send(Method::GET, "/api/debug/classify-test-cases")
        .await;
    assert_eq!(cases.status(), 200);

    // OPTIONS Allow lists and HEAD parity.
    for (path, expected_allow) in [
        ("/api/sessions", "GET,HEAD"),
        ("/api/v1/sessions", "GET,HEAD"),
        ("/api/v1/sessions/s1", "GET,HEAD"),
        ("/api/debug/classify/s1", "POST"),
        ("/api/debug/classify-test-cases", "GET,HEAD"),
    ] {
        let opt = gateway.send(Method::OPTIONS, path).await;
        assert_eq!(opt.status(), 200, "OPTIONS {path}");
        assert_eq!(
            opt.headers().get("allow").and_then(|v| v.to_str().ok()),
            Some(expected_allow),
            "OPTIONS {path}"
        );
    }

    let head = gateway.send(Method::HEAD, "/api/sessions").await;
    assert_eq!(head.status(), 200);
    assert_eq!(head.bytes().await.unwrap().len(), 0);
}
