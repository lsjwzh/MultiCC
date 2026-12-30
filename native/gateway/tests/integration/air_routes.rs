//! Pure-Rust (`--no-node`) integration coverage for the Air task-board routes:
//!   GET/HEAD/OPTIONS  /api/air, /api/air/sync, /api/air/page, /api/air/resolve
//!   POST/OPTIONS      /api/air/tasks, /api/air/tasks/archive-inactive, /api/air/worktrees/reclaim
//!   GET/HEAD/OPTIONS  /api/air/tasks/:id, /api/air/tasks/:id/open
//!   GET/POST/OPTIONS  /api/air/topics, /api/air/pins{,/toggle}, /api/air/todos{,/toggle,/ignore}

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

const ACCESS: &str = "air-routes-no-node";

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
    fs::write(repo.join("README.md"), "air test\n").unwrap();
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
            "multicc-air-routes-{}",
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
async fn air_snapshot_etag_sync_page_pins_todos_and_task_lifecycle() {
    let gateway = Gateway::start().await;
    let repo = gateway.root.join("repo");
    init_git_repo(&repo);

    let dir = gateway
        .post_json(
            "/api/directories",
            &json!({ "name": "Air Repo", "path": repo.to_string_lossy() }),
        )
        .await;
    assert_eq!(dir.status(), 200);
    let dir_id = dir.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Snapshot returns ETag and honors If-None-Match with 304.
    let snap = gateway.send(Method::GET, "/api/air").await;
    assert_eq!(snap.status(), 200);
    let etag = snap
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .expect("ETag header")
        .to_owned();
    let not_modified = gateway
        .request(Method::GET, "/api/air")
        .header("if-none-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(not_modified.status(), 304);

    // Sync & Page endpoints answer natively.
    assert_eq!(
        gateway.send(Method::GET, "/api/air/sync").await.status(),
        200
    );
    assert_eq!(
        gateway
            .send(Method::GET, "/api/air/page?limit=20&page=1")
            .await
            .status(),
        200
    );

    // Create a task via Air and open/resolve it.
    let created = gateway
        .post_json(
            "/api/air/tasks",
            &json!({
                "dirId": dir_id,
                "title": "Air Native Task",
                "clientMsgId": "air-native-msg-1",
                "cli": "claude",
            }),
        )
        .await;
    let created_status = created.status();
    let created_text = created.text().await.unwrap();
    assert_eq!(created_status, 200, "{created_text}");
    let created_json: Value = serde_json::from_str(&created_text).unwrap();
    let task_id = created_json["task"]["id"]
        .as_str()
        .or_else(|| created_json["taskId"].as_str())
        .expect("task id")
        .to_owned();

    let opened = gateway
        .send(Method::GET, &format!("/api/air/tasks/{task_id}/open"))
        .await;
    assert_eq!(opened.status(), 200);

    let detail = gateway
        .send(Method::GET, &format!("/api/air/tasks/{task_id}"))
        .await;
    assert_eq!(detail.status(), 200);

    let resolved = gateway
        .send(Method::GET, &format!("/api/air/resolve?task={task_id}"))
        .await;
    assert_eq!(resolved.status(), 200);

    // Pins and todos validation & round-trip.
    let bad_pins = gateway
        .post_json("/api/air/pins", &json!({ "taskIds": "not-an-array" }))
        .await;
    assert_eq!(bad_pins.status(), 400);

    let set_pins = gateway
        .post_json("/api/air/pins", &json!({ "taskIds": [task_id] }))
        .await;
    assert_eq!(set_pins.status(), 200);
    let get_pins = gateway.send(Method::GET, "/api/air/pins").await;
    assert_eq!(get_pins.status(), 200);
    assert_eq!(
        get_pins.json::<Value>().await.unwrap()["taskIds"],
        json!([task_id])
    );

    let bad_todos = gateway
        .post_json("/api/air/todos", &json!({ "taskIds": 123 }))
        .await;
    assert_eq!(bad_todos.status(), 400);

    let set_todos = gateway
        .post_json("/api/air/todos", &json!({ "taskIds": [task_id] }))
        .await;
    assert_eq!(set_todos.status(), 200);
    let get_todos = gateway.send(Method::GET, "/api/air/todos").await;
    assert_eq!(get_todos.status(), 200);
    assert_eq!(
        get_todos.json::<Value>().await.unwrap()["taskIds"],
        json!([task_id])
    );
}

#[tokio::test]
async fn air_routes_options_and_head() {
    let gateway = Gateway::start().await;

    for (path, expected_allow) in [
        ("/api/air", "GET,HEAD"),
        ("/api/air/sync", "GET,HEAD"),
        ("/api/air/page", "GET,HEAD"),
        ("/api/air/topics", "GET,HEAD,POST"),
        ("/api/air/resolve", "GET,HEAD"),
        ("/api/air/tasks", "POST"),
        ("/api/air/pins", "GET,HEAD,POST"),
        ("/api/air/todos", "GET,HEAD,POST"),
    ] {
        let opt = gateway.send(Method::OPTIONS, path).await;
        assert_eq!(opt.status(), 200, "OPTIONS {path}");
        assert_eq!(
            opt.headers().get("allow").and_then(|v| v.to_str().ok()),
            Some(expected_allow),
            "OPTIONS {path}"
        );
    }

    let head = gateway.send(Method::HEAD, "/api/air/sync").await;
    assert_eq!(head.status(), 200);
    assert_eq!(head.bytes().await.unwrap().len(), 0);
}

#[tokio::test]
async fn air_new_task_defaults_to_smart_routing_then_follows_last_runtime() {
    let gateway = Gateway::start().await;
    let repo = gateway.root.join("repo-smart-default");
    init_git_repo(&repo);

    let dir = gateway
        .post_json(
            "/api/directories",
            &json!({ "name": "Smart Default Repo", "path": repo.to_string_lossy() }),
        )
        .await;
    assert_eq!(dir.status(), 200);
    let dir_id = dir.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 1. Fresh workspace with no prior chat tasks: GET /api/air returns official:global-smart.
    let initial_snap = gateway
        .send(Method::GET, "/api/air")
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        initial_snap["lastRuntime"]["providerSelection"]["mode"],
        "auto"
    );
    assert_eq!(
        initial_snap["lastRuntime"]["providerSelection"]["presetId"],
        "official:global-smart"
    );
    assert_eq!(
        initial_snap["lastRuntime"]["providerSelection"]["routing"]["provider"],
        "smart"
    );

    // 2. Creating a task without explicit provider/providerSelection defaults to official:global-smart.
    let first = gateway
        .post_json(
            "/api/air/tasks",
            &json!({
                "dirId": dir_id,
                "title": "First Smart Task",
                "clientMsgId": "smart-default-1",
                "cli": "claude",
            }),
        )
        .await;
    assert_eq!(first.status(), 200);
    let first_id = first.json::<Value>().await.unwrap()["taskId"]
        .as_str()
        .unwrap()
        .to_owned();
    let first_detail = gateway
        .send(Method::GET, &format!("/api/air/tasks/{first_id}"))
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        first_detail["configuration"]["providerSelection"]["presetId"],
        "official:global-smart"
    );

    // 3. A subsequent task with an explicit route becomes lastRuntime for future tasks.
    let second = gateway
        .post_json(
            "/api/air/tasks",
            &json!({
                "dirId": dir_id,
                "title": "Explicit Route Task",
                "clientMsgId": "smart-default-2",
                "cli": "codex",
                "provider": "codex-official",
                "model": "gpt-5.4",
            }),
        )
        .await;
    assert_eq!(second.status(), 200);

    let after_snap = gateway
        .send(Method::GET, "/api/air")
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(after_snap["lastRuntime"]["cli"], "codex");
    assert_eq!(after_snap["lastRuntime"]["provider"], "codex-official");
    assert_eq!(after_snap["lastRuntime"]["model"], "gpt-5.4");
    assert!(after_snap["lastRuntime"]["providerSelection"].is_null());
}

#[tokio::test]
async fn air_topics_use_aux_once_without_changing_the_board() {
    let gateway = Gateway::start().await;
    let data = gateway.root.join("data");
    let board_path = data.join("task_board.json");
    let board = json!({"schemaVersion":2,"modules":{},"tasks":{
        "left":{"id":"left","dirId":"one","title":"搜索框","status":"active","updatedAt":2,
               "refs":[{"excerpt":"任务筛选 token=hidden_test_value"}]},
        "right":{"id":"right","dirId":"two","title":"对话列表","status":"active","updatedAt":1}
    }});
    fs::write(&board_path, board.to_string()).unwrap();
    let path = "/api/air/topics";
    let first = gateway
        .send(Method::GET, path)
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(first["state"], "disabled", "{first}");
    assert_eq!(first["remaining"], 2);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let route = axum::Router::new().route(
        "/v1/messages",
        axum::routing::post(|axum::Json(body): axum::Json<Value>| async move {
            let input = body["messages"][0]["content"].as_str().unwrap();
            assert!(input.contains("任务筛选") && input.contains("对话列表"));
            assert!(!input.contains("hidden_test_value"));
            axum::Json(
                json!({"content":[{"type":"text","text":r#"{"topics":["产品体验","产品体验"]}"#}]}),
            )
        }),
    );
    let provider = tokio::spawn(async move { axum::serve(listener, route).await.unwrap() });
    fs::write(data.join("providers.json"), json!([{
        "id":"local-topics","name":"Topics test","appType":"claude","settingsConfig":{"env":{
            "ANTHROPIC_BASE_URL":origin, "ANTHROPIC_AUTH_TOKEN":"test-only","ANTHROPIC_MODEL":"test-model"
        }}
    }]).to_string()).unwrap();
    fs::write(
        data.join("aux-config.json"),
        json!({"protocol":"anthropic","providerId":"local-topics","model":"test-model"})
            .to_string(),
    )
    .unwrap();

    let result = gateway
        .post_json(path, &json!({}))
        .await
        .json::<Value>()
        .await
        .unwrap();
    provider.abort();
    assert_eq!(result["state"], "ready", "{result} {}", gateway.log());
    assert_eq!(
        result["groups"],
        json!([{"name":"产品体验","ids":["left","right"]}])
    );
    assert!(!result.to_string().contains("任务筛选"));
    let cached = gateway
        .post_json(path, &json!({}))
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(cached, result);
    assert_eq!(fs::read_to_string(board_path).unwrap(), board.to_string());
}

#[tokio::test]
async fn air_groups_persist_and_reject_stale_writers() {
    let g = Gateway::start().await;
    let path = "/api/air/groups";
    let initial = g
        .send(Method::GET, path)
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(initial["revision"], 0);
    let first = json!({"revision":0,"folders":[{"id":"folder:a","name":"One","ids":["a"]}]});
    assert_eq!(g.post_json(path, &first).await.status(), 200);
    assert_eq!(g.post_json(path, &first).await.status(), 409);
    let migration = json!({"revision":1,"import":true,"folders":[
        {"id":"folder:b","name":"one","ids":["b"]},
        {"id":"folder:c","name":"Two","ids":["a","c"]}
    ]});
    assert_eq!(g.post_json(path, &migration).await.status(), 200);
    let saved = g
        .send(Method::GET, path)
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(saved["revision"], 2);
    assert_eq!(
        saved["folders"],
        json!([
            {"id":"folder:a","name":"One","ids":["a","b"]},
            {"id":"folder:c","name":"Two","ids":["c"]}
        ])
    );
    let mut invalid = saved.clone();
    invalid["folders"][1]["ids"] = json!(["a"]);
    assert_eq!(g.post_json(path, &invalid).await.status(), 400);
    let file = g.root.join("data/air-task-groups.json");
    let disk: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(disk["folders"], saved["folders"]);
    fs::write(&file, "bad").unwrap();
    assert_eq!(g.post_json(path, &saved).await.status(), 500);
    assert_eq!(fs::read_to_string(file).unwrap(), "bad");
}

#[tokio::test]
async fn air_groups_delete_requires_confirmed_snapshot_and_respects_manual_overrides() {
    let g = Gateway::start().await;
    let path = "/api/air/groups/delete";
    let file = g.root.join("data/task_board.json");
    let board = json!({"schemaVersion":2,"modules":{},"tasks":{
        "a":{"id":"a","dirId":"one","title":"A","aiTopic":"UI","status":"active"},
        "b":{"id":"b","dirId":"two","title":"B","aiTopic":"ui","status":"active"},
        "c":{"id":"c","dirId":"one","title":"C","aiTopic":"UI","status":"active"},
        "d":{"id":"d","dirId":"one","title":"D","aiTopic":"UI","status":"archived"}
    }});
    fs::write(&file, board.to_string()).unwrap();
    let folders = json!([{"id":"folder:1","name":"Personal","ids":["c"]}]);
    assert_eq!(
        g.post_json("/api/air/groups", &json!({"revision":0,"folders":folders}))
            .await
            .status(),
        200
    );
    // Legacy clients cannot bypass confirmation with a whole-list save.
    assert_eq!(
        g.post_json("/api/air/groups", &json!({"revision":1,"folders":[]}))
            .await
            .status(),
        400
    );
    let mut req = json!({"revision":1,"groupId":"topic:ui","taskIds":["b","a"]});
    assert_eq!(g.post_json(path, &req).await.status(), 400);
    req["confirmed"] = json!(true);
    for (key, value) in [
        ("groupId", json!("topic:")),
        ("groupId", json!("dir:one")),
        ("groupId", json!("all")),
        ("revision", json!(0)),
        ("taskIds", json!(["a"])),
        ("taskIds", json!(["a", "c"])),
        ("taskIds", json!(["b", "b"])),
        ("taskIds", json!(["a", "b", "d"])),
    ] {
        let mut wrong = req.clone();
        wrong[key] = value;
        assert_eq!(g.post_json(path, &wrong).await.status(), 409, "{wrong}");
    }
    assert_eq!(fs::read_to_string(&file).unwrap(), board.to_string());
    let result = g.post_json(path, &req).await.json::<Value>().await.unwrap();
    assert_eq!(result["skipped"], json!([]), "{result} {}", g.log());
    assert_eq!(result["deleted"].as_array().unwrap().len(), 2);
    assert_eq!(result["folders"], folders);
    assert_eq!(g.post_json(path, &req).await.status(), 409);
    let disk: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert!(disk["tasks"]["a"].is_null() && disk["tasks"]["b"].is_null());
    assert_eq!(disk["tasks"]["c"]["id"], "c");
    assert_eq!(disk["tasks"]["d"]["id"], "d");
    req["groupId"] = json!("folder:1");
    req["taskIds"] = json!(["c"]);
    let result = g.post_json(path, &req).await.json::<Value>().await.unwrap();
    assert_eq!(result["folders"], json!([]), "{result}");
    assert_eq!(result["deleted"], json!(["c"]));
    assert_eq!(result["revision"], 2);
    assert_eq!(g.post_json(path, &req).await.status(), 409);
    let empty = json!({"revision":2,"folders":[{"id":"folder:2","name":"Empty","ids":[]}]});
    assert_eq!(g.post_json("/api/air/groups", &empty).await.status(), 200);
    let empty_req = json!({"revision":3,"groupId":"folder:2","taskIds":[],"confirmed":true});
    let result = g
        .post_json(path, &empty_req)
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(result["folders"], json!([]));
    assert_eq!(result["deleted"], json!([]));
}

#[tokio::test]
async fn air_groups_delete_keeps_protected_tasks_and_never_follows_merges_outside_group() {
    let g = Gateway::start().await;
    let file = g.root.join("data/task_board.json");
    let board = json!({"schemaVersion":2,"modules":{},"tasks":{
        "safe":{"id":"safe","title":"Safe","status":"active"},
        "old":{"id":"old","title":"Old","mergedInto":"outside"},
        "outside":{"id":"outside","title":"Other","status":"active"},
        "unsafe":{"id":"unsafe","title":"Unknown workspace","worktreePath":"/not-a-worktree","status":"active"}
    }});
    fs::write(&file, board.to_string()).unwrap();
    let ids = json!(["old", "safe", "unsafe", "gone"]);
    let folders = json!([{"id":"folder:1","name":"Personal","ids":ids}]);
    assert_eq!(
        g.post_json("/api/air/groups", &json!({"revision":0,"folders":folders}))
            .await
            .status(),
        200
    );
    let req =
        json!({"revision":1,"groupId":"folder:1","taskIds":ids,"confirmed":true,"force":true});
    let result = g
        .post_json("/api/air/groups/delete", &req)
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        result["folders"][0]["ids"],
        json!(["old", "unsafe"]),
        "{result} {}",
        g.log()
    );
    assert_eq!(result["skipped"][0]["reason"], "task_group_lineage");
    assert_eq!(
        result["skipped"][1]["reason"],
        "task_workspace_unverifiable"
    );
    let disk: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(disk["tasks"]["outside"]["id"], "outside");
    assert!(disk["tasks"]["safe"].is_null());
    assert_eq!(disk["tasks"]["unsafe"]["id"], "unsafe");
}
