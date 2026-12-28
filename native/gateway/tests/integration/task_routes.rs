//! Pure-Rust (`--no-node`) integration coverage for task-board, planning,
//! search, retention, mark-achieved, task-graph, and attribution routes.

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

const ACCESS: &str = "task-routes-no-node";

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
    fs::write(repo.join("README.md"), "task routes test\n").unwrap();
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
            "multicc-task-routes-{}",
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
async fn task_routes_planning_lifecycle_retention_graph_and_delete() {
    let gateway = Gateway::start().await;
    let repo = gateway.root.join("repo");
    init_git_repo(&repo);

    let dir = gateway
        .post_json(
            "/api/directories",
            &json!({ "name": "Board Repo", "path": repo.to_string_lossy() }),
        )
        .await;
    assert_eq!(dir.status(), 200);
    let dir_id = dir.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Create planning task.
    let created = gateway
        .post_json(
            "/api/task-board/tasks",
            &json!({
                "dirId": dir_id,
                "title": "Build Native Search",
                "workflowStage": "ready",
            }),
        )
        .await;
    let created_status = created.status();
    let created_text = created.text().await.unwrap();
    assert_eq!(created_status, 200, "{created_text}");
    let created_json: Value = serde_json::from_str(&created_text).unwrap();
    assert_eq!(created_json["ok"], true);
    let task_id = created_json["task"]["id"].as_str().unwrap().to_owned();

    // Rename & move planning task.
    let renamed = gateway
        .post_json(
            &format!("/api/task-board/tasks/{task_id}/title"),
            &json!({ "title": "Native Search v2" }),
        )
        .await;
    assert_eq!(renamed.status(), 200);
    let renamed_json: Value = renamed.json().await.unwrap();
    assert_eq!(renamed_json["task"]["title"], "Native Search v2");

    let moved = gateway
        .post_json(
            &format!("/api/task-board/tasks/{task_id}/move"),
            &json!({
                "workflowStage": "doing",
                "expectedRevision": renamed_json["revision"],
            }),
        )
        .await;
    let moved_status = moved.status();
    let moved_text = moved.text().await.unwrap();
    assert_eq!(moved_status, 200, "{moved_text}");

    // Status update: invalid status rejected (400).
    let bad_status = gateway
        .post_json(
            &format!("/api/task-board/tasks/{task_id}/status"),
            &json!({ "status": "bogus_status" }),
        )
        .await;
    assert_eq!(bad_status.status(), 400);

    // Board search finds the renamed task.
    let search = gateway
        .send(Method::GET, "/api/task-board/search?q=Native")
        .await;
    assert_eq!(search.status(), 200);
    let search_json: Value = search.json().await.unwrap();
    assert!(search_json["results"].is_array());

    // Retention preview, task graph, and attribution mode.
    let retention = gateway
        .send(
            Method::GET,
            &format!("/api/task-board/directories/{dir_id}/retention"),
        )
        .await;
    assert_eq!(retention.status(), 200);

    let graph = gateway.send(Method::GET, "/api/task-graph").await;
    assert_eq!(graph.status(), 200);
    assert!(graph.json::<Value>().await.unwrap()["meta"]["durationMs"].is_number());

    let attr = gateway
        .send(Method::GET, "/api/settings/task-attribution")
        .await;
    assert_eq!(attr.status(), 200);
    assert!(attr.json::<Value>().await.unwrap()["mode"].is_string());

    // Delete planning task.
    let del = gateway
        .send(Method::DELETE, &format!("/api/task-board/tasks/{task_id}"))
        .await;
    assert_eq!(del.status(), 200);
}

#[tokio::test]
async fn task_routes_search_validation_mark_achieved_options_and_head() {
    let gateway = Gateway::start().await;

    // Empty search returns 200 empty results; overly long query returns 400.
    let empty_board = gateway.send(Method::GET, "/api/task-board/search").await;
    assert_eq!(empty_board.status(), 200);
    assert_eq!(
        empty_board.json::<Value>().await.unwrap()["results"],
        json!([])
    );

    let long_q = "a".repeat(300);
    let too_long = gateway
        .send(Method::GET, &format!("/api/task-board/search?q={long_q}"))
        .await;
    assert_eq!(too_long.status(), 400);

    let empty_msg = gateway.send(Method::GET, "/api/search/messages").await;
    assert_eq!(empty_msg.status(), 200);
    assert_eq!(
        empty_msg.json::<Value>().await.unwrap()["results"],
        json!([])
    );

    let too_long_msg = gateway
        .send(Method::GET, &format!("/api/search/messages?q={long_q}"))
        .await;
    assert_eq!(too_long_msg.status(), 400);

    // Mark achieved requires taskId.
    let no_task = gateway
        .post_json("/api/air/tasks/mark-achieved", &json!({}))
        .await;
    assert_eq!(no_task.status(), 400);

    // OPTIONS Allow lists and HEAD parity.
    for (path, expected_allow) in [
        ("/api/task-board/tasks", "POST"),
        ("/api/task-board/search", "GET,HEAD"),
        ("/api/search/messages", "GET,HEAD"),
        ("/api/task-graph", "GET,HEAD"),
        ("/api/settings/task-attribution", "POST,GET,HEAD"),
        ("/api/air/tasks/mark-achieved", "POST,GET,HEAD"),
    ] {
        let opt = gateway.send(Method::OPTIONS, path).await;
        assert_eq!(opt.status(), 200, "OPTIONS {path}");
        assert_eq!(
            opt.headers().get("allow").and_then(|v| v.to_str().ok()),
            Some(expected_allow),
            "OPTIONS {path}"
        );
    }

    let head = gateway
        .send(Method::HEAD, "/api/settings/task-attribution")
        .await;
    assert_eq!(head.status(), 200);
    assert_eq!(head.bytes().await.unwrap().len(), 0);
}
