//! No-Node integration fixture for the real stdio and internal HTTP transports.
//! The fixture owner uses the existing TaskStore and Orchestration Store to
//! prove canonical task creation and durable dispatch admission. Its worker is
//! deliberately never launched, so this proves an admission, not completion.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use app::express::RequestCtx;
use axum::{
    extract::{ConnectInfo, Request, State},
    http::StatusCode,
    Router,
};
use multicc_core::{
    orchestration_retention::RetentionPolicy, orchestration_store::Store, task_store::TaskStore,
};
use multicc_gateway::app;
use multicc_gateway::router_mcp::{CAPABILITY_HEADER, COMMAND, TOOL_PATH};
use multicc_gateway::router_tools::{
    dispatch_owned_by, Call, CallFuture, Dispatch, Error, Owner, Progress, RouterTools, Target,
    Turn,
};
use serde_json::{json, Value};
use std::net::SocketAddr;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    process::{Child, ChildStdin, ChildStdout, Command},
};

struct FixtureRoot(PathBuf);

impl FixtureRoot {
    fn create() -> Self {
        let mut random = [0; 16];
        getrandom::fill(&mut random).unwrap();
        let path = std::env::temp_dir().join(format!(
            "multicc-router-fixture-{:032x}",
            u128::from_ne_bytes(random)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for FixtureRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct StoreOwner(PathBuf);

impl Owner for StoreOwner {
    fn call(&self, turn: Arc<Turn>, call: Call, _progress: Progress) -> CallFuture<'_> {
        let root = self.0.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || match call {
                Call::Dispatch(dispatch) => admit(&root, &turn, dispatch),
                Call::DispatchStatus { operation_id: Some(operation_id), .. } => {
                    let operation = record(&mut store(&root)?, "operations", &operation_id)?;
                    if !dispatch_owned_by(&turn, &operation) {
                        return Err(Error::new(StatusCode::NOT_FOUND, "dispatch_not_found", "dispatch not found for this session"));
                    }
                    Ok(json!({"ok": true, "dispatch": {"operation_id": operation_id, "status": operation["status"]}}))
                }
                Call::DispatchReceipt(receipt) => {
                    let operation = record(&mut store(&root)?, "operations", &receipt.operation_id)?;
                    // The fixture executes only the negative receipt assertion.
                    let _ = receipt.authorize(&turn, &operation)?;
                    panic!("fixture unexpectedly attempted terminal settlement");
                }
                _ => panic!("unexpected fixture call"),
            }).await.expect("fixture store thread")
        })
    }
}

fn db_error(_: impl std::fmt::Display) -> Error {
    Error::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "fixture_store_error",
        "fixture database error",
    )
}

fn store(root: &Path) -> Result<Store, Error> {
    Store::open(
        root.join("orchestration.sqlite").to_str().unwrap(),
        None,
        0,
        RetentionPolicy::default(),
    )
    .map_err(db_error)
}

fn record(store: &mut Store, collection: &str, key: &str) -> Result<Value, Error> {
    let row = store
        .request(
            "materialize",
            &json!({"collection": collection, "key": key}),
        )
        .map_err(db_error)?;
    match row["valueJson"].as_str() {
        Some(raw) => serde_json::from_str(raw).map_err(db_error),
        None => Ok(Value::Null),
    }
}

fn admit(root: &Path, turn: &Turn, dispatch: Dispatch) -> Result<Value, Error> {
    let Target::NewTask(target) = &dispatch.target else {
        panic!("expected a new task")
    };
    let mut tasks =
        TaskStore::open(root.join("task-shells.sqlite").to_str().unwrap()).map_err(db_error)?;
    let directory = json!({"id": "directory-fixture"});
    let identity = dispatch.identity(turn, &target.to_string());
    let client_id = dispatch.creation_client_id(turn, &identity);
    let (receipt, task) = tasks
        .reserve_schedule_task(
            &directory["id"],
            &client_id,
            target["title"].as_str().unwrap(),
            "claude",
        )
        .map_err(db_error)?;
    let worker = task["sessionId"].as_str().unwrap();
    tasks
        .complete_schedule_task(
            &receipt,
            &json!({"id": worker, "kind": "chat", "dirId": directory["id"]}),
            &directory,
        )
        .map_err(db_error)?;
    let op = dispatch
        .local_receipt_id(turn, worker, &identity)
        .expect("async mode");
    let spec = json!({
        "targetId": worker, "chatId": worker, "taskId": task["id"], "taskSource": "task-shell",
        "resultMode": dispatch.mode.as_str(), "replyTo": turn.session_id,
        "oneWay": false, "message": dispatch.local_message(turn, "Dispatcher", Some(&op)),
    });
    let mut store = store(root)?;
    let revision =
        store.request("info", &Value::Null).map_err(db_error)?["state"]["revision"].clone();
    let result = store.request("operationAdmit", &json!({
        "id": op, "idValueJson": json!(op).to_string(), "kind": "dispatch",
        "ownerValueJson": json!(turn.session_id).to_string(), "resultValueJson": json!(turn.session_id).to_string(),
        "specJson": spec.to_string(), "idempotencyKey": identity, "expectedRevision": revision,
    })).map_err(db_error)?;
    let raw = result["resultJson"]
        .as_str()
        .ok_or_else(|| db_error("admission did not persist"))?;
    let result: Value = serde_json::from_str(raw).map_err(db_error)?;
    Ok(
        json!({"ok": true, "admitted": true, "mode": dispatch.mode.as_str(), "operation_id": result["id"],
            "task_id": task["id"], "execution_session_id": worker, "duplicate": result["idempotent"],
            "status": result["status"], "creation_receipt": receipt,
        }),
    )
}

async fn internal(
    State((router, local)): State<(Arc<RouterTools>, SocketAddr)>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
) -> axum::response::Response {
    let (parts, body) = request.into_parts();
    let context = RequestCtx::new(&parts);
    if !multicc_gateway::router_tools::claim(&context.method, &context.path) {
        return axum::response::IntoResponse::into_response(StatusCode::NOT_FOUND);
    }
    router.handle(&context, body, peer, local).await
}

fn turn(session_id: &str, turn_id: &str) -> Turn {
    Turn {
        session_id: session_id.into(),
        turn_id: turn_id.into(),
        origin_dispatch_id: String::new(),
        task_id: String::new(),
        request_id: "fixture-request".into(),
        user_text: String::new(),
        task_start: false,
        image_bridge: false,
        desktop_access: false,
    }
}

struct StdioMcp {
    child: Child,
    input: ChildStdin,
    lines: tokio::io::Lines<BufReader<ChildStdout>>,
}

impl StdioMcp {
    fn start(endpoint: SocketAddr, token: &str) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_multicc-gateway"));
        command.arg(COMMAND).env_clear();
        // Without SystemRoot, Winsock fails before the capability reaches the router.
        #[cfg(windows)]
        for key in ["SystemRoot", "windir"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        let mut child = command
            .env("MULTICC_BASE_URL", format!("http://{endpoint}"))
            .env("MULTICC_ROUTER_CAPABILITY", token)
            .env("MULTICC_IMAGE_BRIDGE", "0")
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        Self {
            child,
            input,
            lines,
        }
    }

    async fn rpc(&mut self, id: u32, method: &str, params: Value) -> Value {
        let line = format!(
            "{}\n",
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
        );
        self.input.write_all(line.as_bytes()).await.unwrap();
        let reply = tokio::time::timeout(Duration::from_secs(20), self.lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let value: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(value["id"], id);
        value["result"].clone()
    }

    async fn call(&mut self, id: u32, name: &str, arguments: Value) -> Value {
        let result = self
            .rpc(
                id,
                "tools/call",
                json!({"name": name, "arguments": arguments}),
            )
            .await;
        assert_eq!(
            serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap(),
            result["structuredContent"]
        );
        result
    }

    async fn stop(mut self) {
        drop(self.input);
        assert!(
            tokio::time::timeout(Duration::from_secs(5), self.child.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
    }
}

#[tokio::test]
async fn stdio_loopback_persists_task_and_dispatch_and_rejects_unauthorized_requests() {
    let root = FixtureRoot::create();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Arc::new(RouterTools::new(address, Arc::new(StoreOwner(root.0.clone()))).unwrap());
    let app = Router::new()
        .fallback(internal)
        .with_state((router.clone(), address));
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap()
    });
    let lease = router.issue(turn("dispatcher", "turn-1")).unwrap();
    let token = lease.process_env()[4].1;
    let mut mcp = StdioMcp::start(address, token);
    let hello = mcp
        .rpc(1, "initialize", json!({"protocolVersion": "2024-11-05"}))
        .await;
    assert_eq!(hello["protocolVersion"], "2024-11-05");
    assert_eq!(hello["serverInfo"]["name"], "multicc-router");
    let tools = mcp.rpc(2, "tools/list", json!({})).await;
    assert!(tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .all(|tool| tool["name"] != "generate_image" && tool["name"] != "request_user_input"));

    let request = json!({"new_task": {"title": "Fixture dispatch"}, "mode": "async", "message": "A local fixture message", "idempotency_key": "fixture-1"});
    let mut forged = StdioMcp::start(address, &"f".repeat(43));
    let refused = forged.call(3, "dispatch_master", request.clone()).await;
    assert_eq!(refused["isError"], true);
    assert_eq!(refused["structuredContent"]["code"], "invalid_capability");
    forged.stop().await;
    assert!(!root.0.join("orchestration.sqlite").exists());

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let route = format!("http://{address}{TOOL_PATH}dispatch_master");
    let response = client.post(route.as_str()).body("{}").send().await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = client
        .post(route.as_str())
        .header(CAPABILITY_HEADER, token)
        .header("host", "127.0.0.1:1")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let (parts, body) = axum::http::Request::builder()
        .method("POST")
        .uri(format!("{TOOL_PATH}dispatch_master"))
        .header("host", address.to_string())
        .header(CAPABILITY_HEADER, token)
        .body(axum::body::Body::from("{}"))
        .unwrap()
        .into_parts();
    let wrong_listener = SocketAddr::from(([127, 0, 0, 1], 0));
    assert_eq!(
        router
            .handle(&RequestCtx::new(&parts), body, address, wrong_listener)
            .await
            .status(),
        StatusCode::FORBIDDEN,
    );
    let response = client
        .post(route.as_str())
        .header(CAPABILITY_HEADER, token)
        .header("x-forwarded-for", "192.0.2.1")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(!root.0.join("orchestration.sqlite").exists());

    let admitted = mcp.call(4, "dispatch_master", request.clone()).await;
    assert_eq!(admitted["isError"], false);
    let result = &admitted["structuredContent"];
    assert_eq!(result["status"], "admitted");
    assert_eq!(result["duplicate"], false);
    let retry = mcp.call(5, "dispatch_master", request).await;
    assert_eq!(retry["structuredContent"]["duplicate"], true);
    for field in [
        "operation_id",
        "task_id",
        "execution_session_id",
        "creation_receipt",
    ] {
        assert_eq!(retry["structuredContent"][field], result[field]);
    }
    let operation_id = result["operation_id"].as_str().unwrap();
    let mut reopened = store(&root.0).unwrap_or_else(|_| panic!("open orchestration store"));
    let op = record(&mut reopened, "operations", operation_id)
        .unwrap_or_else(|_| panic!("read operation"));
    assert_eq!(op["spec"]["taskId"], result["task_id"]);
    assert_eq!(op["spec"]["chatId"], result["execution_session_id"]);
    let outbox = record(
        &mut reopened,
        "outbox",
        op["requestOutboxId"].as_str().unwrap(),
    )
    .unwrap_or_else(|_| panic!("read outbox"));
    assert_eq!(outbox["payload"]["type"], "dispatch.request");
    assert_eq!(outbox["payload"]["operationId"], operation_id);
    assert_eq!(outbox["payload"]["taskId"], result["task_id"]);
    assert!(outbox["payload"]["message"]
        .as_str()
        .unwrap()
        .contains(operation_id));
    let tasks = TaskStore::open(root.0.join("task-shells.sqlite").to_str().unwrap()).unwrap();
    let summary = tasks
        .schedule_summary(result["task_id"].as_str().unwrap(), &json!({}), &[])
        .unwrap();
    assert_eq!(summary["title"], "Fixture dispatch");

    let status = mcp
        .call(6, "dispatch_status", json!({"operation_id": operation_id}))
        .await;
    assert_eq!(
        status["structuredContent"]["dispatch"]["status"],
        "admitted"
    );
    let other_lease = router.issue(turn("unrelated", "other-turn")).unwrap();
    let mut unrelated = StdioMcp::start(address, other_lease.process_env()[4].1);
    let hidden = unrelated
        .call(1, "dispatch_status", json!({"operation_id": operation_id}))
        .await;
    assert_eq!(hidden["structuredContent"]["code"], "dispatch_not_found");
    unrelated.stop().await;
    let wrong_worker = mcp
        .call(
            7,
            "dispatch_slave",
            json!({"operation_id": operation_id, "result": "not the worker"}),
        )
        .await;
    assert_eq!(
        wrong_worker["structuredContent"]["code"],
        "dispatch_not_addressed_to_caller"
    );
    drop(lease);
    let stale = mcp
        .call(8, "dispatch_status", json!({"operation_id": operation_id}))
        .await;
    assert_eq!(stale["structuredContent"]["code"], "invalid_capability");
    mcp.stop().await;
    server.abort();
    let _ = server.await;
}
