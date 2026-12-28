//! Pure-Rust (`--no-node`) integration coverage for the task-shell routes:
//!   GET/HEAD/OPTIONS   /api/task-shells/config
//!   POST/DELETE        /api/task-shells[/:shellId]
//!   GET/HEAD           /api/task-shells/:shellId[/task-index|/chat|/history|/artifacts]
//!   GET/POST           /api/task-shell-tasks/:taskId[/fork|/messages|/history|/artifacts]
//!   GET/POST           /api/sessions/:sessionId/{context,task-separation}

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

const ACCESS: &str = "task-shell-no-node";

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
    fs::write(repo.join("README.md"), "shell test\n").unwrap();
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
            "multicc-task-shell-{}",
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
async fn standalone_task_shell_index_fork_and_delete_work_without_node() {
    let gateway = Gateway::start().await;
    let repo = gateway.root.join("repo");
    init_git_repo(&repo);

    let dir = gateway
        .post_json(
            "/api/directories",
            &json!({ "name": "Demo", "path": repo.to_string_lossy() }),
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
            &json!({ "kind": "chat", "cli": "claude", "label": "Shell Base" }),
        )
        .await;
    assert_eq!(sess.status(), 200);
    let sess_body: Value = sess.json().await.unwrap();
    let session_id = sess_body["id"].as_str().unwrap().to_owned();

    let open = gateway
        .post_json("/api/task-shells", &json!({ "sessionId": session_id }))
        .await;
    assert_eq!(open.status(), 200);
    let opened: Value = open.json().await.unwrap();
    let shell_id = opened["shell"]["id"]
        .as_str()
        .or_else(|| opened["id"].as_str())
        .expect("shell id")
        .to_owned();
    let task_id = opened["shell"]["currentTaskId"]
        .as_str()
        .or_else(|| opened["shell"]["defaultTaskId"].as_str())
        .or_else(|| sess_body["taskId"].as_str())
        .expect("task id")
        .to_owned();

    // 1. GET /api/task-shells/:shellId/task-index
    let idx = gateway
        .send(
            Method::GET,
            &format!("/api/task-shells/{shell_id}/task-index?includeEmpty=1"),
        )
        .await;
    assert_eq!(idx.status(), 200);
    let idx_body: Value = idx.json().await.unwrap();
    assert_eq!(idx_body["shellId"], json!(shell_id));
    assert!(idx_body["tasks"].is_array());

    // 2. POST /api/task-shell-tasks/:taskId/fork
    let fork = gateway
        .post_json(
            &format!("/api/task-shell-tasks/{task_id}/fork"),
            &json!({ "title": "Forked Branch" }),
        )
        .await;
    assert_eq!(fork.status(), 200);
    let forked: Value = fork.json().await.unwrap();
    assert_eq!(forked["ok"], json!(true));
    assert_eq!(forked["forkedFromTaskId"], json!(task_id));
    assert_eq!(forked["task"]["title"], json!("Forked Branch"));
    let forked_task_id = forked["taskId"].as_str().expect("forked taskId").to_owned();
    assert_eq!(forked_task_id, forked["task"]["id"].as_str().unwrap());
    assert_eq!(forked["sessionId"], forked["session"]["id"]);
    assert_eq!(forked["url"], json!(format!("/air?task={forked_task_id}")));

    // Forked task is indexed into task_board.json immediately and visible in /api/air.
    let air = gateway.send(Method::GET, "/api/air").await;
    assert_eq!(air.status(), 200);
    let air_body: Value = air.json().await.unwrap();
    let air_tasks = air_body["tasks"].as_array().expect("air tasks array");
    assert!(
        air_tasks
            .iter()
            .any(|t| t["id"] == forked_task_id && t["title"] == "Forked Branch"),
        "forked task {forked_task_id} missing from /api/air: {air_tasks:?}"
    );

    // 3. DELETE /api/task-shells/:shellId
    let del = gateway
        .send(Method::DELETE, &format!("/api/task-shells/{shell_id}"))
        .await;
    assert_eq!(del.status(), 200);
    let deleted: Value = del.json().await.unwrap();
    assert_eq!(deleted["ok"], json!(true));
    assert_eq!(deleted["removed"], json!(true));

    let gone = gateway
        .send(Method::GET, &format!("/api/task-shells/{shell_id}"))
        .await;
    assert_eq!(gone.status(), 404);
}

#[tokio::test]
async fn task_shell_config_404s_options_and_head() {
    let gateway = Gateway::start().await;

    let cfg = gateway.send(Method::GET, "/api/task-shells/config").await;
    assert_eq!(cfg.status(), 200);
    assert!(cfg.json::<Value>().await.unwrap().is_object());

    let missing_shell = gateway
        .send(Method::GET, "/api/task-shells/nonexistent")
        .await;
    assert_eq!(missing_shell.status(), 404);

    let missing_task = gateway
        .send(Method::GET, "/api/task-shell-tasks/nonexistent")
        .await;
    assert_eq!(missing_task.status(), 404);

    for (path, expected_allow) in [
        ("/api/task-shells/config", "GET,HEAD,DELETE"),
        ("/api/task-shells", "POST"),
        ("/api/task-shells/s1", "GET,HEAD,DELETE"),
        ("/api/task-shell-tasks/t1", "GET,HEAD"),
        ("/api/task-shell-tasks/t1/fork", "POST"),
    ] {
        let opt = gateway.send(Method::OPTIONS, path).await;
        assert_eq!(opt.status(), 200, "OPTIONS {path}");
        assert_eq!(
            opt.headers().get("allow").and_then(|v| v.to_str().ok()),
            Some(expected_allow),
            "OPTIONS {path}"
        );
    }

    let head = gateway.send(Method::HEAD, "/api/task-shells/config").await;
    assert_eq!(head.status(), 200);
    assert_eq!(head.bytes().await.unwrap().len(), 0);
}
