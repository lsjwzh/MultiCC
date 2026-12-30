//! Pure-Rust (`--no-node`) integration coverage for session lifecycle routes:
//!   POST/OPTIONS        /api/directories/:id/sessions
//!   PUT/OPTIONS         /api/directories/:id/role-workers/:presetId
//!   PATCH/DELETE        /api/sessions/:id
//!   GET/POST            /api/sessions/:id/notes
//!   GET/HEAD            /api/sessions/:id/liveness
//!   POST                /api/sessions/:id/fork
//!   GET                 /api/sessions/:id/bundle
//!   POST                /api/sessions/import
//!   GET/PUT/DELETE/POST /api/sessions/:id/memory{,/action}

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

const ACCESS: &str = "session-routes-no-node";

#[cfg(windows)]
#[test]
fn windows_terminal_batch_runs_with_inherited_cwd_and_preserves_exit_code() {
    let dir = std::env::temp_dir().join(format!(
        "multicc batch {}",
        multicc_core::random_id::random_uuid_v4().unwrap()
    ));
    fs::create_dir(&dir).unwrap();
    let script = dir.join("fake cli.CMD");
    fs::write(&script, b"@echo off\r\nif not \"%~1\"==\"one & two\" exit /b 9\r\necho ok>ran.txt\r\nexit /b 17\r\n").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_multicc-gateway"))
        .arg(multicc_gateway::cli_bin::TERMINAL_BATCH_COMMAND)
        .arg(&script)
        .arg("one & two")
        .current_dir(&dir)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(17), "{result:?}");
    assert_eq!(
        fs::read_to_string(dir.join("ran.txt")).unwrap().trim(),
        "ok"
    );
    fs::remove_dir_all(dir).unwrap();
}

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
    fs::write(repo.join("README.md"), "hello\n").unwrap();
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
            "multicc-session-routes-{}",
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
async fn standalone_role_workers_and_session_bundle_import_and_crud_work_without_node() {
    let gateway = Gateway::start().await;
    let repo = gateway.root.join("repo");
    init_git_repo(&repo);

    // 1. PUT /api/directories/:id/role-workers/:presetId returns 410 (retired).
    let rw = gateway
        .send_json(
            Method::PUT,
            "/api/directories/d1/role-workers/preset-1",
            &json!({}),
        )
        .await;
    assert_eq!(rw.status(), 410);
    assert_eq!(
        rw.json::<Value>().await.unwrap()["code"],
        json!("role_sessions_retired")
    );

    // 2. Register directory and create a chat session.
    let dir = gateway
        .send_json(
            Method::POST,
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
        .send_json(
            Method::POST,
            &format!("/api/directories/{dir_id}/sessions"),
            &json!({ "kind": "chat", "cli": "claude", "label": "Bundle Source" }),
        )
        .await;
    assert_eq!(sess.status(), 200);
    let session_id = sess.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 3. Patch label, query liveness, post/get notes.
    let patched = gateway
        .send_json(
            Method::PATCH,
            &format!("/api/sessions/{session_id}"),
            &json!({ "label": "Updated Source" }),
        )
        .await;
    assert_eq!(patched.status(), 200);

    let live = gateway
        .send(Method::GET, &format!("/api/sessions/{session_id}/liveness"))
        .await;
    assert_eq!(live.status(), 200);

    let note = gateway
        .send_json(
            Method::POST,
            &format!("/api/sessions/{session_id}/notes"),
            &json!({ "toSessionId": session_id, "body": "checkpoint note" }),
        )
        .await;
    let note_status = note.status();
    let note_text = note.text().await.unwrap();
    assert_eq!(note_status, 200, "{note_text}");
    let notes = gateway
        .send(Method::GET, &format!("/api/sessions/{session_id}/notes"))
        .await;
    assert_eq!(notes.status(), 200);
    assert!(notes.text().await.unwrap().contains("checkpoint note"));

    // 4. Export bundle: short passphrase rejected (400), valid passphrase encrypted (200).
    let short = gateway
        .send(
            Method::GET,
            &format!("/api/sessions/{session_id}/bundle?passphrase=123"),
        )
        .await;
    assert_eq!(short.status(), 400);

    let exp = gateway
        .send(
            Method::GET,
            &format!("/api/sessions/{session_id}/bundle?passphrase=super-secret-pass"),
        )
        .await;
    assert_eq!(exp.status(), 200);
    let bundle: Value = exp.json().await.unwrap();
    assert_eq!(bundle["format"], json!("multicc-session-bundle"));
    assert!(bundle["salt"].is_string());
    assert!(bundle["iv"].is_string());
    assert!(bundle["ct"].is_string());
    assert!(bundle["tag"].is_string());

    // 5. Import bundle with wrong passphrase fails with 400.
    let wrong = gateway
        .send_json(
            Method::POST,
            "/api/sessions/import",
            &json!({
                "salt": bundle["salt"],
                "iv": bundle["iv"],
                "ct": bundle["ct"],
                "tag": bundle["tag"],
                "passphrase": "wrong-password",
                "dirId": dir_id,
            }),
        )
        .await;
    assert_eq!(wrong.status(), 400);

    // 6. Import bundle with correct passphrase creates imported session (200).
    let imp = gateway
        .send_json(
            Method::POST,
            "/api/sessions/import",
            &json!({
                "salt": bundle["salt"],
                "iv": bundle["iv"],
                "ct": bundle["ct"],
                "tag": bundle["tag"],
                "passphrase": "super-secret-pass",
                "dirId": dir_id,
            }),
        )
        .await;
    assert_eq!(imp.status(), 200);
    let imported: Value = imp.json().await.unwrap();
    assert_eq!(imported["ok"], json!(true));
    assert_eq!(imported["mode"], json!("create"));
    let imported_id = imported["sessionId"].as_str().unwrap().to_owned();
    assert!(!imported_id.is_empty());

    // 7. Fork and delete sessions.
    let forked = gateway
        .send_json(
            Method::POST,
            &format!("/api/sessions/{session_id}/fork"),
            &json!({ "label": "Forked Session" }),
        )
        .await;
    assert_eq!(forked.status(), 200);
    let forked_body: Value = forked.json().await.unwrap();
    let forked_id = forked_body["id"].as_str().unwrap().to_owned();
    assert_eq!(forked_body["sessionId"], json!(forked_id));
    let forked_task_id = forked_body["taskId"].as_str().unwrap().to_owned();
    assert!(!forked_task_id.is_empty());
    assert_eq!(
        forked_body["session"]["taskBoundTaskId"],
        json!(forked_task_id)
    );
    assert!(forked_body["replayedMessages"].is_u64());

    // Records that went through a deferred config change store `claudeWorkflow: null`;
    // using such a session as the fork configuration must not 400 with "invalid claudeWorkflow".
    let nulled = gateway
        .send_json(
            Method::POST,
            &format!("/api/directories/{dir_id}/sessions"),
            &json!({ "kind": "chat", "cli": "claude", "label": "Null Flags",
                     "claudeWorkflow": null, "preferSubtasks": null }),
        )
        .await;
    let nulled_status = nulled.status();
    let nulled_body: Value = nulled.json().await.unwrap();
    assert_eq!(nulled_status, 200, "{nulled_body}");
    let nulled_id = nulled_body["id"].as_str().unwrap().to_owned();
    let null_fork = gateway
        .send_json(
            Method::POST,
            &format!("/api/sessions/{session_id}/fork"),
            &json!({ "configurationSessionId": nulled_id }),
        )
        .await;
    let null_fork_status = null_fork.status();
    let null_fork_body: Value = null_fork.json().await.unwrap();
    assert_eq!(null_fork_status, 200, "{null_fork_body}");
    let null_fork_id = null_fork_body["id"].as_str().unwrap().to_owned();
    let null_fork_task_id = null_fork_body["taskId"].as_str().unwrap().to_owned();
    assert_eq!(null_fork_body["sessionId"], json!(null_fork_id));

    // Forked chat sessions are adopted into task_board.json immediately and appear in /api/air
    // without waiting for a server restart.
    let air = gateway.send(Method::GET, "/api/air").await;
    assert_eq!(air.status(), 200);
    let air_body: Value = air.json().await.unwrap();
    let air_tasks = air_body["tasks"].as_array().expect("air tasks array");
    assert!(
        air_tasks.iter().any(|t| t["id"] == forked_task_id),
        "forked task {forked_task_id} missing from /api/air: {air_tasks:?}"
    );
    assert!(
        air_tasks.iter().any(|t| t["id"] == null_fork_task_id),
        "null-config forked task {null_fork_task_id} missing from /api/air: {air_tasks:?}"
    );

    // Task deletion must distinguish a historical citation from shared ownership.
    let created = gateway
        .send_json(
            Method::POST,
            "/api/air/tasks",
            &json!({"dirId":dir_id,"title":"Cited task","clientMsgId":"citation-1"}),
        )
        .await;
    assert_eq!(created.status(), 200);
    let cited: Value = created.json().await.unwrap();
    let task_path = format!(
        "/api/task-board/tasks/{}",
        cited["taskId"].as_str().unwrap()
    );

    // A historical link protects an otherwise unbound session until explicit force.
    let path = gateway.root.join("data/task_board.json");
    let mut board = multicc_core::task_domain::repository::read_board_snapshot(&path).unwrap();
    board["tasks"][&forked_task_id]["refs"] = json!([
        {"sessionId": imported_id}, {"sessionId": cited["sessionId"]}
    ]);
    multicc_core::task_domain::repository::save_board(&path, &mut board, None, false).unwrap();
    let blocked = gateway
        .send(Method::DELETE, &format!("/api/sessions/{imported_id}"))
        .await;
    assert_eq!(blocked.status(), 409);
    assert_eq!(
        blocked.json::<Value>().await.unwrap()["code"],
        "TASK_HISTORY_REFERENCED"
    );

    let blocked_task = gateway.send(Method::DELETE, &task_path).await;
    assert_eq!(blocked_task.status(), 409);
    assert_eq!(
        blocked_task.json::<Value>().await.unwrap()["error"],
        "TASK_HISTORY_REFERENCED"
    );
    let removed = gateway
        .send_json(Method::DELETE, &task_path, &json!({"force":true}))
        .await;
    assert_eq!(removed.status(), 200, "{}", removed.text().await.unwrap());
    let del = gateway
        .send(
            Method::DELETE,
            &format!("/api/sessions/{imported_id}?force=1"),
        )
        .await;
    let del_status = del.status();
    let del_text = del.text().await.unwrap();
    assert_eq!(
        del_status, 200,
        "DELETE /api/sessions/{imported_id}?force=1 -> {del_text}"
    );

    // Bound sessions require explicit force. The directory cascade can also
    // remove remaining referenced sessions without deleting the project.
    for sid in [&session_id, &forked_id, &null_fork_id] {
        let blocked = gateway
            .send(Method::DELETE, &format!("/api/sessions/{sid}"))
            .await;
        assert_eq!(blocked.status(), 400);
        assert_eq!(
            blocked.json::<Value>().await.unwrap()["code"],
            "task_bound_session"
        );
    }
    let forced = gateway
        .send(
            Method::DELETE,
            &format!("/api/sessions/{forked_id}?force=1"),
        )
        .await;
    assert_eq!(forced.status(), 200, "{}", forced.text().await.unwrap());
    let cascade = gateway
        .send(
            Method::DELETE,
            &format!("/api/directories/{dir_id}?force=1"),
        )
        .await;
    assert_eq!(cascade.status(), 200, "{}", cascade.text().await.unwrap());
    for sid in [session_id, forked_id, null_fork_id] {
        assert_eq!(
            gateway
                .send(Method::GET, &format!("/api/sessions/{sid}"))
                .await
                .status(),
            404
        );
    }
}

#[tokio::test]
async fn session_routes_validation_options_and_head() {
    let gateway = Gateway::start().await;

    // Unknown session memory lookup returns 404.
    let missing_mem = gateway
        .send(Method::GET, "/api/sessions/nonexistent-sess/memory")
        .await;
    assert_eq!(missing_mem.status(), 404);

    // Malformed percent-escape returns 400.
    let bad = gateway.send(Method::DELETE, "/api/sessions/%E0%A4%A").await;
    assert_eq!(bad.status(), 400);

    // OPTIONS Allow lists.
    for (path, expected_allow) in [
        ("/api/sessions/s1/memory", "GET,HEAD,PUT,DELETE"),
        ("/api/sessions/s1/notes", "POST,GET,HEAD"),
        ("/api/sessions/s1/liveness", "GET,HEAD"),
        ("/api/sessions/s1/fork", "POST"),
        ("/api/sessions/import", "GET,HEAD,PATCH,POST,DELETE"),
    ] {
        let opt = gateway.send(Method::OPTIONS, path).await;
        assert_eq!(opt.status(), 200, "OPTIONS {path}");
        assert_eq!(
            opt.headers().get("allow").and_then(|v| v.to_str().ok()),
            Some(expected_allow),
            "OPTIONS {path}"
        );
    }
}
