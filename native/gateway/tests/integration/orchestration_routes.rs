//! Pure-Rust (`--no-node`) integration coverage for orchestration & unattended routes:
//!   GET/HEAD/POST     /api/aux/{status,health,history,config,enqueue,cancel}
//!   GET/HEAD/POST     /api/settings/goal, /api/goal/precheck
//!   GET/HEAD/POST     /api/sessions/:id/{unattended,aux-runs,scheduled-messages,tasks,dispatches,queue,waits,wait,detached}
//!   GET/HEAD          /api/v1/sessions/:id/waits
//!   POST              /api/wait/:id/resolve, /api/wait/:id/cancel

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

const ACCESS: &str = "orchestration-routes-no-node";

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
    fs::write(repo.join("README.md"), "orch test\n").unwrap();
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
            "multicc-orch-routes-{}",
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
async fn orchestration_aux_goal_session_waits_queue_and_callback_validation() {
    let gateway = Gateway::start().await;
    let repo = gateway.root.join("repo");
    init_git_repo(&repo);

    // Aux and goal global endpoints answer natively.
    for path in [
        "/api/aux/status",
        "/api/aux/health",
        "/api/aux/history",
        "/api/aux/config",
        "/api/settings/goal",
    ] {
        let resp = gateway.send(Method::GET, path).await;
        assert_eq!(resp.status(), 200, "GET {path}");
        let body: Value = resp.json().await.unwrap();
        assert!(body.is_object() || body.is_array(), "GET {path} -> {body}");
    }

    // Create directory and session.
    let dir = gateway
        .post_json(
            "/api/directories",
            &json!({ "name": "Orch Repo", "path": repo.to_string_lossy() }),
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
            &json!({ "kind": "chat", "cli": "claude", "label": "Orch Session" }),
        )
        .await;
    assert_eq!(sess.status(), 200);
    let sid = sess.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Session-scoped orchestration reads work natively.
    for suffix in [
        "unattended",
        "aux-runs",
        "scheduled-messages",
        "tasks",
        "dispatches",
        "queue",
        "waits",
        "detached",
    ] {
        let path = format!("/api/sessions/{sid}/{suffix}");
        let resp = gateway.send(Method::GET, &path).await;
        assert_eq!(resp.status(), 200, "GET {path}");
    }

    let v1_waits = gateway
        .send(Method::GET, &format!("/api/v1/sessions/{sid}/waits"))
        .await;
    assert_eq!(v1_waits.status(), 200);

    // Register a callback wait with valid callbackBaseUrl, verify rewrite, then cancel.
    let bad_origin = gateway
        .post_json(
            &format!("/api/sessions/{sid}/wait"),
            &json!({
                "mode": "callback",
                "callbackBaseUrl": "javascript:alert(1)",
            }),
        )
        .await;
    assert_eq!(bad_origin.status(), 400);

    let wait = gateway
        .post_json(
            &format!("/api/sessions/{sid}/wait"),
            &json!({
                "mode": "callback",
                "callbackBaseUrl": "https://hooks.example.com/",
                "reason": "test wait",
            }),
        )
        .await;
    let wait_status = wait.status();
    let wait_text = wait.text().await.unwrap();
    assert_eq!(wait_status, 200, "{wait_text}");
    let wait_json: Value = serde_json::from_str(&wait_text).unwrap();
    let wait_id = wait_json["wait"]["id"]
        .as_str()
        .or_else(|| wait_json["id"].as_str())
        .expect("wait id")
        .to_owned();
    assert!(wait_json["callbackUrl"]
        .as_str()
        .is_some_and(|u| u.starts_with("https://hooks.example.com/api/wait/")));

    let cancel = gateway
        .send(Method::DELETE, &format!("/api/wait/{wait_id}"))
        .await;
    assert_eq!(cancel.status(), 200);

    // User-input dismiss validates requestId.
    let bad_dismiss = gateway
        .post_json(
            &format!("/api/sessions/{sid}/user-input/dismiss"),
            &json!({}),
        )
        .await;
    assert_eq!(bad_dismiss.status(), 400);
    assert_eq!(
        bad_dismiss.json::<Value>().await.unwrap()["error"],
        "request_id_required"
    );
}

#[tokio::test]
async fn orchestration_validation_options_and_head() {
    let gateway = Gateway::start().await;

    // Missing session on orchestration route returns 404.
    let missing = gateway
        .send(Method::GET, "/api/sessions/no-such-session/waits")
        .await;
    assert_eq!(missing.status(), 404);

    // Malformed percent-escape returns 400.
    let bad = gateway
        .send(Method::GET, "/api/sessions/%E0%A4%A/waits")
        .await;
    assert_eq!(bad.status(), 400);

    // OPTIONS Allow lists.
    for (path, expected_allow) in [
        ("/api/aux/status", "GET,HEAD"),
        ("/api/aux/config", "GET,HEAD,POST"),
        ("/api/settings/goal", "GET,HEAD,POST"),
        ("/api/sessions/s1/unattended", "GET,HEAD,POST"),
        ("/api/sessions/s1/waits", "GET,HEAD"),
        ("/api/v1/sessions/s1/waits", "GET,HEAD"),
        ("/api/sessions/s1/wait", "POST"),
    ] {
        let opt = gateway.send(Method::OPTIONS, path).await;
        assert_eq!(opt.status(), 200, "OPTIONS {path}");
        assert_eq!(
            opt.headers().get("allow").and_then(|v| v.to_str().ok()),
            Some(expected_allow),
            "OPTIONS {path}"
        );
    }

    let head = gateway.send(Method::HEAD, "/api/aux/status").await;
    assert_eq!(head.status(), 200);
    assert_eq!(head.bytes().await.unwrap().len(), 0);
}
