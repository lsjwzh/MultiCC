use super::*;

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_turn_end_and_manual_reclassify_resolve_interact_and_achieved_goal_states() {
    use axum::{routing::post, Json, Router};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    // Mock Aux HTTP server:
    //   1st call (turn-end): returns `interact`
    //   2nd call (manual reclassify ?force=true): returns `achieved`
    let aux_calls = Arc::new(AtomicUsize::new(0));
    let aux_calls_handler = aux_calls.clone();
    let aux_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let aux_origin = format!("http://{}", aux_listener.local_addr().unwrap());
    let aux_app = Router::new().route(
        "/v1/messages",
        post(move || {
            let calls = aux_calls_handler.clone();
            async move {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                let text = if n == 0 {
                    r#"{"goal":"恢复会话需要交互判定","phase":"verifying","goalState":"interact"}"#
                } else {
                    r#"{"goal":"恢复会话需要交互判定","phase":"done","goalState":"achieved"}"#
                };
                Json(serde_json::json!({
                    "content": [{ "type": "text", "text": text }]
                }))
            }
        }),
    );
    let aux_server = tokio::spawn(async move {
        let _ = axum::serve(aux_listener, aux_app).await;
    });

    let mut gateway = Gateway::start_native();
    fs::write(
        gateway.state.join("providers.json"),
        serde_json::json!([
            {
                "id": "aux-classifier",
                "name": "Aux Classifier",
                "appType": "claude",
                "settingsConfig": {
                    "env": {
                        "ANTHROPIC_BASE_URL": aux_origin,
                        "ANTHROPIC_AUTH_TOKEN": "sk-aux-classify",
                        "ANTHROPIC_MODEL": "claude-haiku-aux-classify"
                    }
                }
            }
        ])
        .to_string(),
    )
    .unwrap();
    fs::write(
        gateway.state.join("aux-config.json"),
        serde_json::json!({
            "protocol": "anthropic",
            "providerId": "aux-classifier",
            "model": "claude-haiku-aux-classify"
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        gateway.state.join("task_board.json"),
        serde_json::json!({
            "schemaVersion": 2,
            "revision": 1,
            "tasks": {
                "tsk_bound": {
                    "id": "tsk_bound",
                    "dirId": "fixture-dir",
                    "chatSessionId": "bound",
                    "ownerShellId": "shell-bound",
                    "title": "初始任务标题",
                    "status": "active",
                    "origin": "session",
                    "runState": "idle"
                }
            },
            "modules": {}
        })
        .to_string(),
    )
    .unwrap();
    gateway.restart_native();

    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut socket, "session_queue").await;

    // 1. Complete a turn and wait for async Aux classification to broadcast `goalState: "interact"`.
    send_text(
        &mut socket,
        r#"{"type":"user_message","taskShell":true,"clientMsgId":"classify-turn-1","text":"classify-long-reply 请帮我排查为什么现在的会话判定没有区分需要交互和达成目标"}"#,
    )
    .await;
    let mut saw_interact = false;
    for _ in 0..50 {
        let frame: Value =
            match tokio::time::timeout(std::time::Duration::from_secs(10), next(&mut socket)).await
            {
                Ok(Message::Text(raw)) => serde_json::from_str(&raw).unwrap(),
                Ok(_) => continue,
                Err(_) => break,
            };
        if frame["type"] == "task_state"
            && frame["classifyState"] == "D"
            && frame["goalState"] == "interact"
        {
            assert_eq!(frame["goal"], "恢复会话需要交互判定");
            assert_eq!(frame["phase"], "verifying");
            saw_interact = true;
            break;
        }
    }
    assert!(
        saw_interact,
        "expected async task_state broadcast with goalState=interact after turn end"
    );

    // Verify persisted session taskState, Air sync, aux-runs, and derived events.
    let saved: Value =
        serde_json::from_str(&fs::read_to_string(gateway.state.join("sessions.json")).unwrap())
            .unwrap();
    let bound = saved["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "bound")
        .unwrap();
    assert_eq!(bound["taskState"]["classifyState"], "D");
    assert_eq!(bound["taskState"]["goal"], "恢复会话需要交互判定");
    assert_eq!(bound["taskState"]["phase"], "verifying");
    assert_eq!(bound["taskState"]["goalState"], "interact");
    assert!(bound["taskState"]["auxRunId"].is_string());

    let (air_status, air_body) =
        native_shell_request(&gateway, "GET", "/api/air/sync", Value::Null);
    assert_eq!(air_status, 200, "air sync: {air_body}");
    let air_task = air_body["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "tsk_bound")
        .expect("tsk_bound in /api/air/sync");
    assert_eq!(air_task["goalState"], "interact");

    let (runs_status, runs_body) =
        native_shell_request(&gateway, "GET", "/api/sessions/bound/aux-runs", Value::Null);
    assert_eq!(runs_status, 200, "aux-runs: {runs_body}");
    let run = runs_body["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["kind"] == "intent_classify")
        .expect("intent_classify run recorded in aux-runs");
    assert_eq!(run["model"], "claude-haiku-aux-classify");
    assert_eq!(run["parsed"]["goalState"], "interact");

    let (ev_status, ev_body) =
        native_shell_request(&gateway, "GET", "/api/events/recent?limit=30", Value::Null);
    assert_eq!(ev_status, 200, "events: {ev_body}");
    let events = ev_body["events"].as_array().unwrap();
    assert!(
        events
            .iter()
            .any(|e| e["type"] == "task.needs_interaction" && e["sessionId"] == "bound"),
        "expected task.needs_interaction event: {events:#?}"
    );

    // 2. Trigger manual reclassify (?force=true) in pure-Rust mode and verify transition to `achieved`.
    let (re_status, re_body) = native_shell_request(
        &gateway,
        "POST",
        "/api/sessions/bound/reclassify?force=true",
        Value::Null,
    );
    assert_eq!(re_status, 200, "manual reclassify: {re_body}");
    assert_eq!(re_body["ok"], true);

    let mut saw_achieved = false;
    for _ in 0..30 {
        let frame: Value =
            match tokio::time::timeout(std::time::Duration::from_secs(10), next(&mut socket)).await
            {
                Ok(Message::Text(raw)) => serde_json::from_str(&raw).unwrap(),
                Ok(_) => continue,
                Err(_) => break,
            };
        if frame["type"] == "task_state"
            && frame["classifyState"] == "D"
            && frame["goalState"] == "achieved"
        {
            assert_eq!(frame["phase"], "done");
            saw_achieved = true;
            break;
        }
    }
    assert!(
        saw_achieved,
        "expected async task_state broadcast with goalState=achieved after manual reclassify"
    );

    let (ev2_status, ev2_body) =
        native_shell_request(&gateway, "GET", "/api/events/recent?limit=30", Value::Null);
    assert_eq!(ev2_status, 200);
    let events2 = ev2_body["events"].as_array().unwrap();
    assert!(
        events2
            .iter()
            .any(|e| e["type"] == "task.achieved" && e["sessionId"] == "bound"),
        "expected task.achieved event: {events2:#?}"
    );

    let (air2_status, air2_body) =
        native_shell_request(&gateway, "GET", "/api/air/sync", Value::Null);
    assert_eq!(air2_status, 200, "air sync 2: {air2_body}");
    let air_task2 = air2_body["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "tsk_bound")
        .expect("tsk_bound in /api/air/sync after achieved");
    assert_eq!(air_task2["goalState"], "achieved");

    aux_server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unverified_stop_preserves_fencing_then_self_heals_after_descendant_releases_guard() {
    use std::os::unix::fs::PermissionsExt;
    let mut gateway = Gateway::start_native();
    gateway.stop_native();
    // Custom codex fixture: on "leak-guard", spawn a detached process in a new
    // session (setsid) that inherits the non-CLOEXEC ChatWriter flock FD for 4.5s
    // (> 3s STOP_PROOF_GRACE), then exit so the session enters unverified_stop
    // and must keep fencing until the descendant exits, then self-heal.
    let fixture = NATIVE_CODEX.replace(
        r#"*'"text":"fail"'*|*'\n\nfail"'*)"#,
        r#"*'leak-guard'*)
                    /usr/bin/python3 -c 'import os, time
r, w = os.pipe()
if os.fork() == 0:
    os.close(r)
    os.setsid()
    os.write(w, b"1")
    os.close(w)
    time.sleep(4.5)
    os._exit(0)
os.close(w)
os.read(r, 1)
os.close(r)' </dev/null >/dev/null 2>&1
                    printf '%s\n' '{"method":"turn/completed","params":{"threadId":"codex-fixture-thread","turn":{"id":"turn-fixture","status":"failed","error":{"message":"fixture leaked guard descendant"}}}}'
                    continue ;;
                *'"text":"fail"'*|*'\n\nfail"'*)"#,
    );
    let binary = gateway.dir.join("codex-fixture");
    fs::write(&binary, fixture).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    add_native_record(
        &gateway,
        serde_json::json!({
            "id": "codex-unverified-heal",
            "kind": "chat",
            "type": "gateway",
            "cwd": gateway.dir.join("work"),
            "cli": "codex"
        }),
    );
    gateway.restart_native();

    let path = "/ws/chat?session=codex-unverified-heal";
    let mut socket = gateway.connect_with(path, &[]).await;
    for frame in [
        "system",
        "background_tasks",
        "unattended_state",
        "session_queue",
    ] {
        native_frame(&mut socket, frame).await;
    }

    // 1. Trigger a turn whose detached descendant outlives the 3s stop_proof grace.
    send_text(
        &mut socket,
        r#"{"type":"user_message","text":"leak-guard"}"#,
    )
    .await;
    let err = until(&mut socket, "error").await;
    assert_eq!(
        err["code"], "writer_stop_unverified",
        "expected writer_stop_unverified while detached descendant holds guard: {err}"
    );

    // 2. While the detached descendant STILL holds the flock, a new message
    // MUST be refused with session_busy (fencing invariant preserved).
    send_text(&mut socket, r#"{"type":"user_message","text":"too-early"}"#).await;
    let busy = until(&mut socket, "error").await;
    assert_eq!(
        busy["code"], "session_busy",
        "expected session_busy while guard is still held: {busy}"
    );

    // 3. Wait for the detached descendant to exit (~1.5s remaining) and for the
    // background reconciler to prove exit, emit the preserved provider error,
    // and emit stream_end without restarting the gateway.
    let healed_err = until(&mut socket, "error").await;
    assert_eq!(
        healed_err["code"], "chat_provider_error",
        "expected preserved turn error when reconciler finalizes turn: {healed_err}"
    );
    let end = until(&mut socket, "stream_end").await;
    assert_eq!(end["type"], "stream_end");

    // 4. Verify sessions.json is no longer stuck in running and a new turn succeeds.
    let saved: Value =
        serde_json::from_str(&fs::read_to_string(gateway.state.join("sessions.json")).unwrap())
            .unwrap();
    let rec = saved["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "codex-unverified-heal")
        .unwrap();
    assert_ne!(
        rec["taskState"]["runState"], "running",
        "session should not remain running after self-heal: {rec}"
    );

    native_codex_turn(
        &mut socket,
        "after-heal",
        "沿用上下文",
        "codex-official",
        "_default_",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn task_shell_unverified_stop_self_heals_and_drains_queued_followup() {
    use std::os::unix::fs::PermissionsExt;
    let mut gateway = Gateway::start_native();
    gateway.stop_native();
    let fixture = NATIVE_CODEX.replace(
        r#"*'"text":"fail"'*|*'\n\nfail"'*)"#,
        r#"*'leak-guard'*)
                    /usr/bin/python3 -c 'import os, time
r, w = os.pipe()
if os.fork() == 0:
    os.close(r)
    os.setsid()
    os.write(w, b"1")
    os.close(w)
    time.sleep(4.5)
    os._exit(0)
os.close(w)
os.read(r, 1)
os.close(r)' </dev/null >/dev/null 2>&1
                    printf '%s\n' '{"method":"turn/completed","params":{"threadId":"codex-fixture-thread","turn":{"id":"turn-fixture","status":"failed","error":{"message":"fixture shell leaked guard descendant"}}}}'
                    continue ;;
                *'"text":"fail"'*|*'\n\nfail"'*)"#,
    );
    let binary = gateway.dir.join("codex-fixture");
    fs::write(&binary, fixture).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    mutate_native_records(&gateway, |sessions| {
        let bound = sessions
            .iter_mut()
            .find(|row| row["id"] == "bound")
            .unwrap();
        bound["cli"] = Value::from("codex");
    });
    gateway.restart_native();

    let path = "/ws/chat?session=bound&shell=shell-bound";
    let mut socket = gateway.connect_with(path, &[]).await;
    until(&mut socket, "session_queue").await;

    // 1. Trigger a task-shell turn whose detached descendant outlives the 3s grace.
    send_text(
        &mut socket,
        r#"{"type":"user_message","taskShell":true,"clientMsgId":"shell-leak-1","text":"leak-guard"}"#,
    )
    .await;
    let routed = until(&mut socket, "task_shell_routed").await;
    assert_eq!(routed["decision"], "continue");

    let unverified = until(&mut socket, "error").await;
    assert_eq!(
        unverified["code"], "writer_stop_unverified",
        "expected writer_stop_unverified: {unverified}"
    );
    let completion_err = until(&mut socket, "error").await;
    assert_eq!(
        completion_err["code"], "chat_completion_failed",
        "expected chat_completion_failed: {completion_err}"
    );

    // 2. While the descendant still holds the flock, insert a follow-up message
    // via task shell; it should queue cleanly instead of deadlocking forever.
    send_text(
        &mut socket,
        r#"{"type":"user_message","taskShell":true,"clientMsgId":"shell-leak-2","text":"after-shell-heal"}"#,
    )
    .await;
    let queued = until(&mut socket, "task_shell_routed").await;
    assert_eq!(queued["decision"], "queued");

    // 3. Once the detached descendant exits, the reconciler must finalize the
    // first turn (emitting stream_end), release the workspace lease, complete
    // the first delivery, and automatically wake the shell worker to run the
    // queued follow-up turn.
    until(&mut socket, "stream_end").await;

    let mut saw_followup_result = false;
    let mut seen_types = Vec::new();
    for _ in 0..40 {
        let frame: Value =
            match tokio::time::timeout(Duration::from_secs(15), next(&mut socket)).await {
                Ok(Message::Text(raw)) => serde_json::from_str(&raw).unwrap(),
                Ok(_) => continue,
                Err(_) => break,
            };
        seen_types.push(frame["type"].as_str().unwrap_or("?").to_owned());
        if frame["type"] == "assistant"
            && frame["message"]["content"][0]["text"]
                .as_str()
                .is_some_and(|t| t.contains("沿用上下文"))
        {
            saw_followup_result = true;
        }
        if saw_followup_result && frame["type"] == "stream_end" {
            break;
        }
    }
    assert!(
        saw_followup_result,
        "expected queued follow-up turn to drain and complete after self-heal; seen={seen_types:?}\nlog:\n{}",
        gateway.log()
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_turn_classify_rewrites_pending_title_assigns_module_syncs_sqlite_and_protects_manual_title(
) {
    use axum::{routing::post, Json, Router};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    let intent_calls = Arc::new(AtomicUsize::new(0));
    let tag_calls = Arc::new(AtomicUsize::new(0));
    let topic_calls = Arc::new(AtomicUsize::new(0));
    let topic_calls_h = topic_calls.clone();
    let intent_calls_h = intent_calls.clone();
    let tag_calls_h = tag_calls.clone();
    let aux_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let aux_origin = format!("http://{}", aux_listener.local_addr().unwrap());
    let aux_app = Router::new().route(
        "/v1/messages",
        post(move |Json(payload): Json<Value>| {
            let topic_calls = topic_calls_h.clone();
            let intent_calls = intent_calls_h.clone();
            let tag_calls = tag_calls_h.clone();
            async move {
                let system = payload["system"].as_str().unwrap_or("");
                let text = if system.contains("任务归档器") {
                    tag_calls.fetch_add(1, Ordering::SeqCst);
                    r#"{"tasks":[{"id":"tsk_bound","title":"重构订单导出接口","module":"服务端","areas":["native/gateway/src/app"]}]}"#
                } else if system.contains("会话任务目标与达成度判定器") {
                    let n = intent_calls.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        assert!(system.contains("订单管理") && system.contains("\"topic\""));
                        r#"{"goal":"重构订单导出接口","phase":"done","goalState":"achieved","topic":"订单管理"}"#
                    } else {
                        r#"{"goal":"试图覆盖的新目标","phase":"done","goalState":"achieved","topic":"意外改组"}"#
                    }
                } else {
                    // The same Aux endpoint also serves independent memory jobs.
                    if system.contains("任务板主题整理助手") {
                        topic_calls.fetch_add(1, Ordering::SeqCst);
                    }
                    "{}"
                };
                Json(serde_json::json!({
                    "content": [{ "type": "text", "text": text }]
                }))
            }
        }),
    );
    let aux_server = tokio::spawn(async move {
        let _ = axum::serve(aux_listener, aux_app).await;
    });

    let mut gateway = Gateway::start_native();
    mutate_native_records(&gateway, |sessions| {
        let bound = sessions
            .iter_mut()
            .find(|row| row["id"] == "bound")
            .unwrap();
        bound["label"] = Value::from("待命名任务");
    });
    {
        let ledger = gateway.state.join("task-shells.sqlite");
        let mut tasks =
            multicc_core::task_store::TaskStore::open(ledger.to_str().unwrap()).unwrap();
        tasks.update_task_title("tsk_bound", "待命名任务").unwrap();
    }
    fs::write(
        gateway.state.join("directories.json"),
        serde_json::json!([
            {
                "id": "fixture-dir",
                "name": "fixture-dir",
                "path": gateway.dir.join("work")
            }
        ])
        .to_string(),
    )
    .unwrap();
    fs::write(
        gateway.state.join("providers.json"),
        serde_json::json!([
            {
                "id": "aux-classifier",
                "name": "Aux Classifier",
                "appType": "claude",
                "settingsConfig": {
                    "env": {
                        "ANTHROPIC_BASE_URL": aux_origin,
                        "ANTHROPIC_AUTH_TOKEN": "sk-aux-classify",
                        "ANTHROPIC_MODEL": "claude-haiku-aux-classify"
                    }
                }
            }
        ])
        .to_string(),
    )
    .unwrap();
    fs::write(
        gateway.state.join("aux-config.json"),
        serde_json::json!({
            "protocol": "anthropic",
            "providerId": "aux-classifier",
            "model": "claude-haiku-aux-classify"
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        gateway.state.join("task_board.json"),
        serde_json::json!({
            "schemaVersion": 2,
            "revision": 1,
            "tasks": {
                "prior_order": {"id":"prior_order","title":"订单查询","dirId":"other-dir","status":"active","aiTopic":"订单管理","updatedAt":1},
                "tsk_bound": {
                    "id": "tsk_bound",
                    "dirId": "fixture-dir",
                    "chatSessionId": "bound",
                    "ownerShellId": "shell-bound",
                    "title": "待命名任务",
                    "status": "active",
                    "origin": "session",
                    "runState": "idle"
                }
            },
            "modules": {}
        })
        .to_string(),
    )
    .unwrap();
    gateway.restart_native();

    let mut ws_workspace = gateway
        .connect_with("/ws/workspace?dirId=fixture-dir", &[])
        .await;
    let ws_snap = match next_data(&mut ws_workspace).await {
        Message::Text(raw) => serde_json::from_str::<Value>(&raw).unwrap(),
        other => panic!("expected workspace snapshot, got {other:?}"),
    };
    assert_eq!(ws_snap["type"], "snapshot", "workspace snap: {ws_snap}");

    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut socket, "session_queue").await;

    // 1. Complete a turn on a task titled "待命名任务".
    send_text(
        &mut socket,
        r#"{"type":"user_message","taskShell":true,"clientMsgId":"title-rewrite-1","text":"classify-long-reply 请帮我重构订单导出接口并补充流式导出测试"}"#,
    )
    .await;

    let mut saw_session_updated = false;
    let mut saw_task_state = false;
    for _ in 0..60 {
        let frame: Value =
            match tokio::time::timeout(std::time::Duration::from_secs(10), next(&mut socket)).await
            {
                Ok(Message::Text(raw)) => serde_json::from_str(&raw).unwrap(),
                Ok(_) => continue,
                Err(_) => break,
            };
        if frame["type"] == "session_updated"
            && frame["sessionId"] == "bound"
            && frame["label"] == "重构订单导出接口"
        {
            saw_session_updated = true;
        }
        if frame["type"] == "task_state"
            && frame["classifyState"] == "D"
            && frame["goalState"] == "achieved"
            && frame["goal"] == "重构订单导出接口"
        {
            saw_task_state = true;
            break;
        }
    }
    assert!(
        saw_session_updated,
        "expected session_updated WS frame with rewritten label"
    );
    assert!(
        saw_task_state,
        "expected task_state WS frame with classified goal"
    );

    // Verify workspace_stream received `{type:"summary", sessionId, summary, ts}`.
    let mut saw_ws_summary = false;
    for _ in 0..20 {
        match tokio::time::timeout(Duration::from_secs(3), next_data(&mut ws_workspace)).await {
            Ok(Message::Text(raw)) => {
                let frame: Value = serde_json::from_str(&raw).unwrap();
                if frame["type"] == "event"
                    && frame["event"]["type"] == "summary"
                    && frame["event"]["sessionId"] == "bound"
                    && frame["event"]["summary"] == "重构订单导出接口"
                    && frame["event"]["ts"].as_f64().is_some_and(|n| n > 0.0)
                {
                    saw_ws_summary = true;
                    break;
                }
            }
            _ => break,
        }
    }
    assert!(
        saw_ws_summary,
        "expected workspace_stream summary event after turn_classify commit"
    );

    // Verify sessions.json summary, lastSummary, lastSummaryAt, and label.
    let saved: Value =
        serde_json::from_str(&fs::read_to_string(gateway.state.join("sessions.json")).unwrap())
            .unwrap();
    let bound = saved["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "bound")
        .unwrap();
    assert_eq!(bound["label"], "重构订单导出接口");
    assert_eq!(bound["summary"], "重构订单导出接口");
    assert_eq!(bound["taskState"]["lastSummary"], "重构订单导出接口");
    assert!(bound["taskState"]["lastSummaryAt"]
        .as_f64()
        .is_some_and(|n| n > 0.0));

    // Verify task-shells.sqlite title sync.
    {
        let ledger = gateway.state.join("task-shells.sqlite");
        let mut tasks =
            multicc_core::task_store::TaskStore::open(ledger.to_str().unwrap()).unwrap();
        let row: Value = serde_json::from_str(
            &tasks
                .run(r#"{"op":"get","kind":"task","id":"tsk_bound"}"#)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(row["title"], "重构订单导出接口");
    }

    // Verify Air sync reflects the new title immediately.
    let (air_status, air_body) =
        native_shell_request(&gateway, "GET", "/api/air/sync", Value::Null);
    assert_eq!(air_status, 200, "air sync: {air_body}");
    let air_task = air_body["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "tsk_bound")
        .expect("tsk_bound in /api/air/sync");
    assert_eq!(air_task["title"], "重构订单导出接口");
    assert_eq!(air_task["aiTopic"], "订单管理");
    assert_eq!(air_task["goalState"], "achieved");

    // Wait for best-effort task_board_classify (`task_tag`) to assign moduleId & areas.
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut board = Value::Null;
    while Instant::now() < deadline {
        board = serde_json::from_str(
            &fs::read_to_string(gateway.state.join("task_board.json")).unwrap(),
        )
        .unwrap();
        if board["tasks"]["tsk_bound"]["moduleId"]
            .as_str()
            .is_some_and(|m| !m.is_empty())
            && board["tasks"]["tsk_bound"]["moduleAssignment"].is_null()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(board["tasks"]["tsk_bound"]["title"], "重构订单导出接口");
    assert_eq!(board["tasks"]["tsk_bound"]["aiTopic"], "订单管理");
    let (status, topics) =
        native_shell_request(&gateway, "POST", "/api/air/topics", serde_json::json!({}));
    assert_eq!(status, 200, "{topics}");
    assert_eq!(topics["remaining"], 0);
    assert_eq!(topics["groups"][0]["name"], "订单管理");
    assert_eq!(topics["groups"][0]["ids"].as_array().unwrap().len(), 2);
    assert_eq!(intent_calls.load(Ordering::SeqCst), 1);
    assert_eq!(topic_calls.load(Ordering::SeqCst), 0);
    let mod_id = board["tasks"]["tsk_bound"]["moduleId"]
        .as_str()
        .expect("moduleId assigned by task_board_classify");
    assert_eq!(board["modules"][mod_id]["name"], "服务端");
    assert_eq!(board["modules"][mod_id]["source"], "ai");
    assert!(
        board["tasks"]["tsk_bound"]["areas"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == "native/gateway/src/app")),
        "expected areas populated: {}",
        board["tasks"]["tsk_bound"]
    );
    assert!(
        board["tasks"]["tsk_bound"]["refs"]
            .as_array()
            .is_some_and(|refs| refs.iter().any(|r| r["sessionId"] == "bound")),
        "expected refs recorded: {}",
        board["tasks"]["tsk_bound"]
    );
    assert!(
        tag_calls.load(Ordering::SeqCst) >= 1,
        "expected task_tag Aux job to run"
    );

    // 2. Manually rename task -> sets titleSource: "manual" and syncs task-shells.sqlite + session.label + Air.
    let (ren_status, ren_body) = native_shell_request(
        &gateway,
        "POST",
        "/api/task-board/tasks/tsk_bound/title",
        serde_json::json!({ "title": "手工锁定标题" }),
    );
    assert_eq!(ren_status, 200, "manual rename: {ren_body}");
    {
        let ledger = gateway.state.join("task-shells.sqlite");
        let mut tasks =
            multicc_core::task_store::TaskStore::open(ledger.to_str().unwrap()).unwrap();
        let row: Value = serde_json::from_str(
            &tasks
                .run(r#"{"op":"get","kind":"task","id":"tsk_bound"}"#)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            row["title"], "手工锁定标题",
            "manual rename must sync task-shells.sqlite"
        );
    }

    // 3. Reclassify with a different Aux goal -> manual title must NOT be overwritten.
    let (re_status, re_body) = native_shell_request(
        &gateway,
        "POST",
        "/api/sessions/bound/reclassify?force=true",
        Value::Null,
    );
    assert_eq!(re_status, 200, "reclassify: {re_body}");

    let mut saw_second_goal = false;
    for _ in 0..40 {
        let frame: Value =
            match tokio::time::timeout(std::time::Duration::from_secs(10), next(&mut socket)).await
            {
                Ok(Message::Text(raw)) => serde_json::from_str(&raw).unwrap(),
                Ok(_) => continue,
                Err(_) => break,
            };
        if frame["type"] == "task_state" && frame["goal"] == "试图覆盖的新目标" {
            saw_second_goal = true;
            break;
        }
    }
    assert!(
        saw_second_goal,
        "expected task_state broadcast for second classify"
    );

    let board_after: Value =
        serde_json::from_str(&fs::read_to_string(gateway.state.join("task_board.json")).unwrap())
            .unwrap();
    assert_eq!(board_after["tasks"]["tsk_bound"]["title"], "手工锁定标题");
    assert_eq!(board_after["tasks"]["tsk_bound"]["titleSource"], "manual");

    {
        let ledger = gateway.state.join("task-shells.sqlite");
        let mut tasks =
            multicc_core::task_store::TaskStore::open(ledger.to_str().unwrap()).unwrap();
        let row: Value = serde_json::from_str(
            &tasks
                .run(r#"{"op":"get","kind":"task","id":"tsk_bound"}"#)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(row["title"], "手工锁定标题");
    }

    let saved_after: Value =
        serde_json::from_str(&fs::read_to_string(gateway.state.join("sessions.json")).unwrap())
            .unwrap();
    let bound_after = saved_after["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "bound")
        .unwrap();
    assert_eq!(bound_after["label"], "手工锁定标题");
    assert_eq!(bound_after["summary"], "试图覆盖的新目标");
    assert_eq!(bound_after["taskState"]["lastSummary"], "试图覆盖的新目标");

    let (air2_status, air2_body) =
        native_shell_request(&gateway, "GET", "/api/air/sync", Value::Null);
    assert_eq!(air2_status, 200, "air sync 2: {air2_body}");
    let air_task2 = air2_body["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "tsk_bound")
        .expect("tsk_bound in /api/air/sync after manual protect");
    assert_eq!(air_task2["title"], "手工锁定标题");
    assert_eq!(air_task2["aiTopic"], "订单管理");

    aux_server.abort();
}

#[cfg(unix)]
fn write_fake_opencode_acp_script(fake_bin_dir: &Path) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::create_dir_all(fake_bin_dir).unwrap();
    let script = r#"#!/bin/sh
selected="opencode-go/kimi-k2.5"
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}\n' "$id"
      ;;
    *'"method":"session/new"'*|*'"method":"session/load"'*|*'"method":"session/resume"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"ses_oc_cap_1","models":{"currentModelId":"opencode-go/kimi-k2.5","availableModels":[{"modelId":"opencode-go/kimi-k2.5"},{"modelId":"opencode/big-pickle"}]}}}\n' "$id"
      ;;
    *'"method":"session/set_model"'*)
      case "$line" in
        *'"opencode/big-pickle"'*) selected="opencode/big-pickle" ;;
        *'"opencode-go/kimi-k2.5"'*) selected="opencode-go/kimi-k2.5" ;;
      esac
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id"
      ;;
    *'"method":"session/prompt"'*)
      if [ "$selected" = "opencode-go/kimi-k2.5" ]; then
        log_dir="$HOME/.local/share/opencode/log"
        mkdir -p "$log_dir"
        ts=$(date -u +"%Y-%m-%dT%H:%M:%S.000Z")
        printf 'timestamp=%s level=ERROR run=run_cap_1 session.id=ses_oc_cap_1 message="stream error" error.error="AI_APICallError: Upstream request failed: [prefill_cap_refused] the cell is at capacity; retry shortly (after 5 s)"\n' "$ts" >> "$log_dir/opencode.log"
        sleep 30
        exit 0
      else
        printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ses_oc_cap_1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"recovered on backup opencode line"}}}}\n'
        printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$id"
      fi
      ;;
  esac
done
"#;
    let path = fake_bin_dir.join("opencode");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opencode_log_watchdog_capacity_error_triggers_same_cli_failover() {
    let mut gateway = Gateway::start_native();
    let fake_bin_dir = gateway.state.join("fake-opencode-same-cli-bin");
    write_fake_opencode_acp_script(&fake_bin_dir);
    let path_env = format!("{}:/usr/bin:/bin", fake_bin_dir.display());

    gateway.stop_native();
    mutate_native_records(&gateway, |rows| {
        let bound = rows.iter_mut().find(|row| row["id"] == "bound").unwrap();
        bound["cli"] = Value::from("opencode");
        bound["cliSessionId"] = Value::Null;
        bound["provider"] = Value::Null;
        bound["model"] = Value::Null;
        bound["providerSelection"] = serde_json::json!({
            "version": 1,
            "mode": "auto",
            "maxAttempts": 3,
            "candidates": [
                {
                    "providerId": "opencode-native:opencode-go",
                    "model": "opencode-go/kimi-k2.5",
                    "cli": "opencode",
                    "priority": 1,
                    "enabled": true
                },
                {
                    "providerId": "opencode-native:opencode",
                    "model": "opencode/big-pickle",
                    "cli": "opencode",
                    "priority": 2,
                    "enabled": true
                }
            ]
        });
    });
    gateway.restart_native_with_env(
        &path_env,
        &[
            ("MULTICC_OPENCODE_LOG_MIN_SILENCE_MS", "200"),
            ("MULTICC_OPENCODE_LOG_POLL_MS", "100"),
        ],
    );

    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut socket, "session_queue").await;
    send_text(
        &mut socket,
        r#"{"type":"user_message","taskShell":true,"clientMsgId":"oc-cap-same-1","text":"trigger opencode capacity failover"}"#,
    )
    .await;

    let mut saw_switched = false;
    let mut saw_backup_result = false;
    let mut saw_text = false;
    for _ in 0..80 {
        let raw = match next(&mut socket).await {
            Message::Text(text) => text,
            _ => continue,
        };
        let frame: Value = serde_json::from_str(&raw).unwrap();
        if frame["type"] == "provider_route_event" && frame["routePhase"] == "switched" {
            assert_eq!(frame["cli"], "opencode");
            assert_eq!(frame["providerId"], "opencode-native:opencode");
            assert_eq!(frame["attemptNo"], 2);
            assert_eq!(frame["reasonCode"], "failover_provider_transient");
            saw_switched = true;
        }
        if frame
            .to_string()
            .contains("recovered on backup opencode line")
        {
            saw_text = true;
        }
        if frame["type"] == "result" && frame["is_error"] != Value::Bool(true) {
            assert_eq!(frame["providerId"], "opencode-native:opencode");
            saw_backup_result = true;
        }
        if frame["type"] == "stream_end" {
            break;
        }
    }
    assert!(
        saw_switched,
        "expected same-CLI OpenCode failover switch event on capacity log stall; gateway log:\n{}",
        gateway.log()
    );
    assert!(
        saw_backup_result && saw_text,
        "expected succeeded result on backup OpenCode line; gateway log:\n{}",
        gateway.log()
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opencode_log_watchdog_capacity_error_triggers_cross_cli_failover_to_claude() {
    let mut gateway = Gateway::start_native();
    let fake_bin_dir = gateway.state.join("fake-opencode-cross-cli-bin");
    write_fake_opencode_acp_script(&fake_bin_dir);
    let path_env = format!("{}:/usr/bin:/bin", fake_bin_dir.display());

    gateway.stop_native();
    mutate_native_records(&gateway, |rows| {
        let bound = rows.iter_mut().find(|row| row["id"] == "bound").unwrap();
        bound["cli"] = Value::from("opencode");
        bound["cliSessionId"] = Value::Null;
        bound["provider"] = Value::Null;
        bound["model"] = Value::Null;
        bound["providerSelection"] = serde_json::json!({
            "version": 1,
            "mode": "auto",
            "cliSwitch": "failover",
            "maxAttempts": 3,
            "candidates": [
                {
                    "providerId": "opencode-native:opencode-go",
                    "model": "opencode-go/kimi-k2.5",
                    "cli": "opencode",
                    "priority": 1,
                    "enabled": true
                },
                {
                    "providerId": "good-prov",
                    "model": "good-model",
                    "cli": "claude",
                    "priority": 2,
                    "enabled": true
                }
            ]
        });
    });
    fs::write(
        gateway.state.join("providers.json"),
        serde_json::json!([
            {
                "id": "good-prov",
                "name": "Good Claude Backup",
                "appType": "claude",
                "settingsConfig": {
                    "env": {
                        "ANTHROPIC_BASE_URL": "http://127.0.0.1:1/good",
                        "ANTHROPIC_AUTH_TOKEN": "sk-good",
                        "ANTHROPIC_MODEL": "good-model"
                    }
                }
            }
        ])
        .to_string(),
    )
    .unwrap();
    gateway.restart_native_with_env(
        &path_env,
        &[
            ("MULTICC_OPENCODE_LOG_MIN_SILENCE_MS", "200"),
            ("MULTICC_OPENCODE_LOG_POLL_MS", "100"),
        ],
    );

    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut socket, "session_queue").await;
    send_text(
        &mut socket,
        r#"{"type":"user_message","taskShell":true,"clientMsgId":"oc-cap-cross-1","text":"trigger opencode cross-cli failover"}"#,
    )
    .await;

    let mut saw_cli_switched = false;
    let mut saw_switched_route = false;
    let mut saw_claude_result = false;
    for _ in 0..80 {
        let raw = match next(&mut socket).await {
            Message::Text(text) => text,
            _ => continue,
        };
        let frame: Value = serde_json::from_str(&raw).unwrap();
        if frame["type"] == "cli_switched" {
            assert_eq!(frame["cli"], "claude");
            saw_cli_switched = true;
        }
        if frame["type"] == "provider_route_event" && frame["routePhase"] == "switched" {
            assert_eq!(frame["cli"], "claude");
            assert_eq!(frame["providerId"], "good-prov");
            assert_eq!(frame["attemptNo"], 2);
            assert_eq!(frame["reasonCode"], "failover_provider_transient");
            saw_switched_route = true;
        }
        if frame["type"] == "result" && frame["is_error"] != Value::Bool(true) {
            assert_eq!(frame["cli"], "claude");
            assert_eq!(frame["providerId"], "good-prov");
            saw_claude_result = true;
        }
        if frame["type"] == "stream_end" {
            break;
        }
    }
    assert!(
        saw_cli_switched,
        "expected cli_switched frame to claude; gateway log:\n{}",
        gateway.log()
    );
    assert!(
        saw_switched_route,
        "expected cross-CLI failover route event to good-prov; gateway log:\n{}",
        gateway.log()
    );
    assert!(
        saw_claude_result,
        "expected succeeded result on Claude backup after OpenCode capacity stall; gateway log:\n{}",
        gateway.log()
    );

    let saved: Value =
        serde_json::from_str(&fs::read_to_string(gateway.state.join("sessions.json")).unwrap())
            .unwrap();
    let bound = saved["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "bound")
        .unwrap();
    assert_eq!(bound["cli"], "claude");
    assert_eq!(bound["providerSelection"]["mode"], "auto");
}

#[cfg(unix)]
fn write_fake_codebuddy_script(fake_bin_dir: &Path, emit_real_prefix: bool) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::create_dir_all(fake_bin_dir).unwrap();
    let real_prefix = if emit_real_prefix {
        r#"printf '{"type":"assistant","uuid":"cb-real-1","_messageId":"llm-real-1","session_id":"01a25007-761d-76d6-9098-0c1dfa8b7b07","message":{"id":"llm-real-1","role":"assistant","model":"deepseek-v4.1-flash","content":[{"type":"text","text":"先检查一下定时任务配置。"}],"usage":{"input_tokens":12,"output_tokens":8}}}\n'"#
    } else {
        ""
    };
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  printf 'codebuddy 2.0.0\n'
  exit 0
fi
printf '{{"type":"system","subtype":"init","session_id":"01a25007-761d-76d6-9098-0c1dfa8b7b07"}}\n'
{real_prefix}
printf '{{"type":"assistant","uuid":"01a25026-5b59-78ac-8023-a5e1601bd6c9","session_id":"01a25007-761d-76d6-9098-0c1dfa8b7b07","message":{{"id":"01a25026-5b59-78ac-8023-a5e1601bd6c9","role":"assistant","model":"deepseek-v4.1-flash","content":[{{"type":"text","text":"429 额度已用尽，请访问以下链接，购买加量包以获取更多额度：https://www.codebuddy.cn/profile/usage  (01a250265a2b7a0f9da50f59327d1335/01a25007-761d-76d6-9098-0c1dfa8b7b07)"}}],"usage":{{"input_tokens":0,"output_tokens":0}}}}}}\n'
printf '{{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["429 额度已用尽，请访问以下链接，购买加量包以获取更多额度：https://www.codebuddy.cn/profile/usage  (01a250265a2b7a0f9da50f59327d1335/01a25007-761d-76d6-9098-0c1dfa8b7b07)"],"errors_info":[{{"code":14018,"status":429,"details":"429 额度已用尽，请访问以下链接，购买加量包以获取更多额度：https://www.codebuddy.cn/profile/usage  (01a250265a2b7a0f9da50f59327d1335/01a25007-761d-76d6-9098-0c1dfa8b7b07)"}}]}}\n'
exit 1
"#
    );
    let path = fake_bin_dir.join("codebuddy");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codebuddy_synthetic_429_assistant_frame_triggers_cross_cli_failover_to_claude() {
    let mut gateway = Gateway::start_native();
    let fake_bin_dir = gateway.state.join("fake-codebuddy-failover-bin");
    write_fake_codebuddy_script(&fake_bin_dir, false);
    let path_env = format!("{}:/usr/bin:/bin", fake_bin_dir.display());
    let codebuddy_bin = fake_bin_dir.join("codebuddy").display().to_string();

    gateway.stop_native();
    mutate_native_records(&gateway, |rows| {
        let bound = rows.iter_mut().find(|row| row["id"] == "bound").unwrap();
        bound["cli"] = Value::from("codebuddy");
        bound["cliSessionId"] = Value::Null;
        bound["provider"] = Value::Null;
        bound["model"] = Value::from("deepseek-v4.1-flash");
        bound["providerSelection"] = serde_json::json!({
            "version": 1,
            "mode": "auto",
            "cliSwitch": "failover",
            "maxAttempts": 3,
            "candidates": [
                {
                    "providerId": "codebuddy-native:codebuddy",
                    "model": "deepseek-v4.1-flash",
                    "cli": "codebuddy",
                    "priority": 1,
                    "enabled": true
                },
                {
                    "providerId": "good-prov",
                    "model": "good-model",
                    "cli": "claude",
                    "priority": 2,
                    "enabled": true
                }
            ]
        });
    });
    fs::write(
        gateway.state.join("providers.json"),
        serde_json::json!([
            {
                "id": "good-prov",
                "name": "Good Claude Backup",
                "appType": "claude",
                "settingsConfig": {
                    "env": {
                        "ANTHROPIC_BASE_URL": "http://127.0.0.1:1/good",
                        "ANTHROPIC_AUTH_TOKEN": "sk-good",
                        "ANTHROPIC_MODEL": "good-model"
                    }
                }
            }
        ])
        .to_string(),
    )
    .unwrap();
    gateway.restart_native_with_env(&path_env, &[("CODEBUDDY_CMD", codebuddy_bin.as_str())]);

    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut socket, "session_queue").await;
    send_text(
        &mut socket,
        r#"{"type":"user_message","taskShell":true,"clientMsgId":"cb-429-failover-1","text":"电脑清理改成 每3小时一次吧"}"#,
    )
    .await;

    let mut saw_cli_switched = false;
    let mut saw_switched_route = false;
    let mut saw_claude_result = false;
    for _ in 0..80 {
        let raw = match next(&mut socket).await {
            Message::Text(text) => text,
            _ => continue,
        };
        let frame: Value = serde_json::from_str(&raw).unwrap();
        if frame["type"] == "assistant" {
            let text = frame["message"]["content"]
                .as_array()
                .map(|blocks| {
                    blocks
                        .iter()
                        .filter_map(|b| b["text"].as_str())
                        .collect::<String>()
                })
                .unwrap_or_default();
            if text.contains("429 额度已用尽") {
                assert_eq!(
                    frame["attemptNo"], 1,
                    "echoed 429 frame must remain scoped to failed attempt 1"
                );
                assert!(
                    !saw_switched_route,
                    "echoed 429 frame must not arrive after routePhase=switched"
                );
            }
        }
        if frame["type"] == "cli_switched" {
            assert_eq!(frame["cli"], "claude");
            saw_cli_switched = true;
        }
        if frame["type"] == "provider_route_event" && frame["routePhase"] == "switched" {
            assert_eq!(frame["cli"], "claude");
            assert_eq!(frame["providerId"], "good-prov");
            assert_eq!(frame["attemptNo"], 2);
            assert_eq!(frame["reasonCode"], "failover_billing_quota");
            saw_switched_route = true;
        }
        if frame["type"] == "result" && frame["is_error"] != Value::Bool(true) {
            assert_eq!(frame["cli"], "claude");
            assert_eq!(frame["providerId"], "good-prov");
            saw_claude_result = true;
        }
        if frame["type"] == "stream_end" {
            break;
        }
    }
    assert!(
        saw_cli_switched,
        "expected cli_switched frame to claude; gateway log:\n{}",
        gateway.log()
    );
    assert!(
        saw_switched_route,
        "expected cross-CLI failover route event to good-prov; gateway log:\n{}",
        gateway.log()
    );
    assert!(
        saw_claude_result,
        "expected succeeded result on Claude backup after WorkBuddy 429; gateway log:\n{}",
        gateway.log()
    );

    let saved: Value =
        serde_json::from_str(&fs::read_to_string(gateway.state.join("sessions.json")).unwrap())
            .unwrap();
    let bound = saved["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "bound")
        .unwrap();
    assert_eq!(bound["cli"], "claude");

    let history = fs::read_to_string(gateway.state.join("chat_history/bound.json")).unwrap();
    assert!(
        !history.contains("429 额度已用尽"),
        "chat history must not persist WorkBuddy 429 error echo as an assistant message:\n{history}"
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codebuddy_real_partial_output_before_429_continues_via_mid_turn_handoff() {
    let mut gateway = Gateway::start_native();
    let fake_bin_dir = gateway.state.join("fake-codebuddy-partial-bin");
    write_fake_codebuddy_script(&fake_bin_dir, true);
    let path_env = format!("{}:/usr/bin:/bin", fake_bin_dir.display());
    let codebuddy_bin = fake_bin_dir.join("codebuddy").display().to_string();

    gateway.stop_native();
    mutate_native_records(&gateway, |rows| {
        let bound = rows.iter_mut().find(|row| row["id"] == "bound").unwrap();
        bound["cli"] = Value::from("codebuddy");
        bound["cliSessionId"] = Value::Null;
        bound["provider"] = Value::Null;
        bound["model"] = Value::from("deepseek-v4.1-flash");
        bound["providerSelection"] = serde_json::json!({
            "version": 1,
            "mode": "auto",
            "cliSwitch": "failover",
            "maxAttempts": 3,
            "candidates": [
                {
                    "providerId": "codebuddy-native:codebuddy",
                    "model": "deepseek-v4.1-flash",
                    "cli": "codebuddy",
                    "priority": 1,
                    "enabled": true
                },
                {
                    "providerId": "good-prov",
                    "model": "good-model",
                    "cli": "claude",
                    "priority": 2,
                    "enabled": true
                }
            ]
        });
    });
    fs::write(
        gateway.state.join("providers.json"),
        serde_json::json!([
            {
                "id": "good-prov",
                "name": "Good Claude Backup",
                "appType": "claude",
                "settingsConfig": {
                    "env": {
                        "ANTHROPIC_BASE_URL": "http://127.0.0.1:1/good",
                        "ANTHROPIC_AUTH_TOKEN": "sk-good",
                        "ANTHROPIC_MODEL": "good-model"
                    }
                }
            }
        ])
        .to_string(),
    )
    .unwrap();
    gateway.restart_native_with_env(&path_env, &[("CODEBUDDY_CMD", codebuddy_bin.as_str())]);

    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut socket, "session_queue").await;
    send_text(
        &mut socket,
        r#"{"type":"user_message","taskShell":true,"clientMsgId":"cb-429-partial-1","text":"电脑清理改成 每3小时一次吧"}"#,
    )
    .await;

    // 真实前缀输出后的 429 不再以 unsafe_replay_boundary 终止本轮，而是走「轮中续接交接」
    // （mid-turn continuation handoff，见 turn_execute.rs Recovery B 与
    // auto_provider_policy::mid_turn_continuation_safety_of）：保留已发出的可见输出、绝不重放
    // 原始 prompt，在明确的上游故障（此处 billing_quota/429）上无缝切到健康线路续跑。续接路径
    // 的 reasonCode 前缀 mid_turn_continuation_ 与重放失败切换的 failover_ 前缀互斥，据此判定
    // 走的是保留 replay fence 的续接、而非重放原始 prompt。
    const REAL_PREFIX: &str = "先检查一下定时任务配置。";
    let mut saw_switched_route = false;
    let mut saw_mid_turn_reason = false;
    let mut saw_unsafe_replay = false;
    let mut saw_real_prefix = false;
    for _ in 0..60 {
        let raw = match next(&mut socket).await {
            Message::Text(text) => text,
            _ => continue,
        };
        let frame: Value = serde_json::from_str(&raw).unwrap();
        if frame["type"] == "assistant" {
            let text = frame["message"]["content"]
                .as_array()
                .map(|blocks| {
                    blocks
                        .iter()
                        .filter_map(|b| b["text"].as_str())
                        .collect::<String>()
                })
                .unwrap_or_default();
            if text.contains(REAL_PREFIX) {
                saw_real_prefix = true;
            }
        }
        if frame["type"] == "provider_route_event" && frame["routePhase"] == "switched" {
            saw_switched_route = true;
            if frame["reasonCode"]
                .as_str()
                .is_some_and(|code| code.starts_with("mid_turn_continuation"))
            {
                saw_mid_turn_reason = true;
            }
        }
        if frame["type"] == "api_error_policy" && frame["reason"] == "unsafe_replay_boundary" {
            saw_unsafe_replay = true;
        }
        if frame["type"] == "stream_end" {
            break;
        }
    }
    assert!(
        saw_real_prefix,
        "real partial output must be emitted before the 429; gateway log:\n{}",
        gateway.log()
    );
    assert!(
        saw_switched_route && saw_mid_turn_reason,
        "429 after real partial output must continue via mid-turn handoff (reasonCode mid_turn_continuation_*), not replay the original prompt; gateway log:\n{}",
        gateway.log()
    );
    assert!(
        !saw_unsafe_replay,
        "mid-turn continuation must not emit the legacy unsafe_replay_boundary terminate; gateway log:\n{}",
        gateway.log()
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codebuddy_fixed_mode_429_echo_emits_none_replay_fence_without_persisting_error_bubble() {
    let mut gateway = Gateway::start_native();
    let fake_bin_dir = gateway.state.join("fake-codebuddy-fixed-bin");
    write_fake_codebuddy_script(&fake_bin_dir, false);
    let path_env = format!("{}:/usr/bin:/bin", fake_bin_dir.display());
    let codebuddy_bin = fake_bin_dir.join("codebuddy").display().to_string();

    gateway.stop_native();
    mutate_native_records(&gateway, |rows| {
        let bound = rows.iter_mut().find(|row| row["id"] == "bound").unwrap();
        bound["cli"] = Value::from("codebuddy");
        bound["cliSessionId"] = Value::Null;
        bound["provider"] = Value::Null;
        bound["model"] = Value::from("deepseek-v4.1-flash");
        bound["providerSelection"] = Value::Null;
    });
    gateway.restart_native_with_env(&path_env, &[("CODEBUDDY_CMD", codebuddy_bin.as_str())]);

    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut socket, "session_queue").await;
    send_text(
        &mut socket,
        r#"{"type":"user_message","taskShell":true,"clientMsgId":"cb-429-fixed-1","text":"电脑清理改成 每3小时一次吧"}"#,
    )
    .await;

    let mut saw_error_result_none_fence = false;
    let mut saw_failed_route_none_fence = false;
    let mut saw_billing_policy = false;
    for _ in 0..60 {
        let raw = match next(&mut socket).await {
            Message::Text(text) => text,
            _ => continue,
        };
        let frame: Value = serde_json::from_str(&raw).unwrap();
        if frame["type"] == "result" && frame["is_error"] == Value::Bool(true) {
            assert_eq!(frame["replayFence"], "none");
            saw_error_result_none_fence = true;
        }
        if frame["type"] == "provider_route_event" && frame["routePhase"] == "failed" {
            assert_eq!(frame["replayFence"], "none");
            saw_failed_route_none_fence = true;
        }
        if frame["type"] == "api_error_policy" {
            assert_eq!(frame["category"], "billing_quota");
            assert_ne!(frame["reason"], "unsafe_replay_boundary");
            saw_billing_policy = true;
        }
        if frame["type"] == "stream_end" {
            break;
        }
    }
    assert!(
        saw_error_result_none_fence,
        "expected error result with replayFence=none"
    );
    assert!(
        saw_failed_route_none_fence,
        "expected failed provider_route_event with replayFence=none"
    );
    assert!(
        saw_billing_policy,
        "expected billing_quota api_error_policy without unsafe_replay_boundary"
    );

    let history = fs::read_to_string(gateway.state.join("chat_history/bound.json")).unwrap();
    assert!(
        !history.contains("429 额度已用尽"),
        "chat history must not persist pure echoed error as partial assistant message:\n{history}"
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_result_only_reply_publishes_assistant_snapshot_before_chat_msg_meta() {
    use std::os::unix::fs::PermissionsExt;

    let mut gateway = Gateway::start_native();
    let fake_bin_dir = gateway.state.join("fake-codebuddy-result-only-bin");
    std::fs::create_dir_all(&fake_bin_dir).unwrap();
    let fake_codebuddy = fake_bin_dir.join("codebuddy");
    std::fs::write(
        &fake_codebuddy,
        "#!/bin/sh\n\
         printf '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"仅在 result 中返回的最终回复\",\"usage\":{\"input_tokens\":10,\"output_tokens\":20}}\\n'\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake_codebuddy, std::fs::Permissions::from_mode(0o755)).unwrap();

    let path_env = format!("{}:/usr/bin:/bin", fake_bin_dir.display());
    let codebuddy_bin = fake_codebuddy.display().to_string();

    gateway.stop_native();
    mutate_native_records(&gateway, |rows| {
        let bound = rows.iter_mut().find(|row| row["id"] == "bound").unwrap();
        bound["cli"] = Value::from("codebuddy");
        bound["cliSessionId"] = Value::Null;
        bound["provider"] = Value::Null;
        bound["model"] = Value::from("deepseek-v4.1-flash");
        bound["providerSelection"] = Value::Null;
    });
    gateway.restart_native_with_env(&path_env, &[("CODEBUDDY_CMD", codebuddy_bin.as_str())]);

    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut socket, "session_queue").await;
    send_text(
        &mut socket,
        r#"{"type":"user_message","taskShell":true,"clientMsgId":"cb-result-only-1","text":"请直接回答"}"#,
    )
    .await;

    let mut events = Vec::new();
    for _ in 0..60 {
        let raw = match next(&mut socket).await {
            Message::Text(text) => text,
            _ => continue,
        };
        let frame: Value = serde_json::from_str(&raw).unwrap();
        let kind = frame["type"].as_str().unwrap_or("").to_owned();
        events.push(frame);
        if kind == "stream_end" {
            break;
        }
    }

    let assistant_idx = events.iter().position(|f| {
        f["type"] == "assistant"
            && f["message"]["textSnapshot"] == Value::Bool(true)
            && f["message"]["content"]
                .as_array()
                .and_then(|arr| arr.first())
                .and_then(|b| b["text"].as_str())
                == Some("仅在 result 中返回的最终回复")
    });
    let meta_idx = events
        .iter()
        .position(|f| f["type"] == "chat_msg_meta" && f["role"] == "assistant");
    let result_idx = events.iter().position(|f| f["type"] == "result");

    assert!(
        assistant_idx.is_some(),
        "expected rescued assistant snapshot frame over ws; events={events:#?}"
    );
    assert!(
        meta_idx.is_some() && result_idx.is_some(),
        "expected assistant chat_msg_meta and result frames; events={events:#?}"
    );
    assert!(
        assistant_idx.unwrap() < meta_idx.unwrap() && meta_idx.unwrap() < result_idx.unwrap(),
        "expected assistant snapshot -> chat_msg_meta -> result order; assistant={assistant_idx:?}, meta={meta_idx:?}, result={result_idx:?}"
    );

    let history = fs::read_to_string(gateway.state.join("chat_history/bound.json")).unwrap();
    assert!(
        history.contains("仅在 result 中返回的最终回复"),
        "expected rescued reply persisted to chat history:\n{history}"
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scoped_shell_reconnect_preserves_full_inflight_stream_past_replay_capacity() {
    use std::os::unix::fs::PermissionsExt;

    let mut gateway = Gateway::start_native();
    let fake_bin_dir = gateway.state.join("fake-agy-long-stream-bin");
    std::fs::create_dir_all(&fake_bin_dir).unwrap();
    let fake_agy = fake_bin_dir.join("agy");
    std::fs::write(
        &fake_agy,
        "#!/bin/sh\n\
         for arg in \"$@\"; do\n\
           if [ \"$arg\" = \"--help\" ]; then\n\
             echo 'usage: agy --input-format stream-json --output-format stream-json'\n\
             exit 0\n\
           fi\n\
         done\n\
         IFS= read -r _line\n\
         printf '{\"event\":\"init\",\"conversation_id\":\"conv-long-stream\"}\\n'\n\
         printf '{\"event\":\"step_update\",\"step_update\":{\"step_index\":1,\"step_type\":\"agent_response\",\"state\":\"RUNNING\",\"text_delta\":\"HEAD_MARKER-\"}}\\n'\n\
         i=1\n\
         while [ \"$i\" -le 518 ]; do\n\
           printf '{\"event\":\"step_update\",\"step_update\":{\"step_index\":1,\"step_type\":\"agent_response\",\"state\":\"RUNNING\",\"text_delta\":\"c%03d-\"}}\\n' \"$i\"\n\
           i=$((i + 1))\n\
         done\n\
         printf '{\"event\":\"step_update\",\"step_update\":{\"step_index\":1,\"step_type\":\"agent_response\",\"state\":\"RUNNING\",\"text_delta\":\"TAIL_MARKER\"}}\\n'\n\
         sleep 30\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake_agy, std::fs::Permissions::from_mode(0o755)).unwrap();

    let path_env = format!("{}:/usr/bin:/bin", fake_bin_dir.display());
    let agy_bin = fake_agy.display().to_string();

    gateway.stop_native();
    mutate_native_records(&gateway, |rows| {
        let bound = rows.iter_mut().find(|row| row["id"] == "bound").unwrap();
        bound["cli"] = Value::from("agy");
        bound["cliSessionId"] = Value::Null;
        bound["provider"] = Value::Null;
        bound["model"] = Value::Null;
        bound["providerSelection"] = Value::Null;
    });
    gateway.restart_native_with_env(&path_env, &[("MULTICC_AGY_BIN", agy_bin.as_str())]);

    let mut primary = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut primary, "session_queue").await;
    send_text(
        &mut primary,
        r#"{"type":"user_message","taskShell":true,"clientMsgId":"long-stream-1","text":"请输出长内容"}"#,
    )
    .await;

    // Wait until all 520 text_delta frames (> REPLAY_CAPACITY=500) have reached the primary socket.
    loop {
        let Message::Text(raw) = next_data(&mut primary).await else {
            continue;
        };
        let frame: Value = serde_json::from_str(&raw).unwrap();
        if frame["type"] == "stream_event"
            && frame["event"]["delta"]["text"].as_str() == Some("TAIL_MARKER")
        {
            break;
        }
    }

    // 1) An unscoped client connects mid-turn (which also triggers ClearBuffer on ChatHub).
    let mut unscoped = gateway.connect_with("/ws/chat?session=bound", &[]).await;
    let unscoped_init = native_frame(&mut unscoped, "system").await;
    assert_eq!(unscoped_init["is_streaming"], true);
    let unscoped_history = native_frame(&mut unscoped, "chat_history").await;
    let unscoped_tail = unscoped_history["messages"]
        .as_array()
        .unwrap()
        .last()
        .expect("unscoped streaming tail");
    assert_eq!(unscoped_tail["role"], "assistant");
    assert_eq!(unscoped_tail["streaming"], true);
    let unscoped_text = unscoped_tail["content"].as_str().unwrap();
    assert!(unscoped_text.starts_with("HEAD_MARKER-c001-"));
    assert!(unscoped_text.ends_with("-c518-TAIL_MARKER"));
    drop(unscoped);

    // 2) A scoped /air Task Shell client reconnects mid-turn after >500 deltas AND ClearBuffer.
    let mut scoped = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    let scoped_init = native_frame(&mut scoped, "system").await;
    assert_eq!(scoped_init["is_streaming"], true);
    let scoped_history = native_frame(&mut scoped, "chat_history").await;
    let scoped_tail = scoped_history["messages"]
        .as_array()
        .unwrap()
        .last()
        .expect("scoped streaming tail");
    assert_eq!(scoped_tail["role"], "assistant");
    assert_eq!(scoped_tail["streaming"], true);
    assert_eq!(scoped_tail["sourceSessionId"], "bound");
    let scoped_text = scoped_tail["content"].as_str().unwrap();
    assert!(
        scoped_text.starts_with("HEAD_MARKER-c001-"),
        "scoped reconnect must not chop prefix past REPLAY_CAPACITY: {}",
        &scoped_text[..scoped_text.len().min(120)]
    );
    assert!(scoped_text.ends_with("-c518-TAIL_MARKER"));
    assert_eq!(scoped_text, unscoped_text);

    // Must not emit duplicate buffered stream_event frames after the authoritative streaming tail.
    native_frame(&mut scoped, "background_tasks").await;
    native_frame(&mut scoped, "unattended_state").await;
    native_frame(&mut scoped, "session_queue").await;

    // Cleanly cancel the sleeping fixture turn.
    let turn_id = scoped_init["turnId"].as_str().expect("scoped init turnId");
    send_text(
        &mut primary,
        &serde_json::json!({"type":"cancel","taskShell":true,"clientMsgId":"cancel-long-stream","turnId":turn_id}).to_string(),
    )
    .await;
    until(&mut primary, "stream_end").await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fifo_continuation_broadcasts_claimed_started_and_user_meta_before_stream_start() {
    let gateway = Gateway::start_native();
    let path = "/ws/chat?session=bound&shell=shell-bound";
    let mut socket = gateway.connect_with(path, &[]).await;
    until(&mut socket, "session_queue").await;

    // 1) Start Turn 1 (`hold` stays running until cancelled).
    send_text(
        &mut socket,
        r#"{"type":"user_message","taskShell":true,"clientMsgId":"fifo-turn-1","text":"hold"}"#,
    )
    .await;
    let routed1 = until(&mut socket, "task_shell_routed").await;
    assert_eq!(routed1["decision"], "continue");
    let turn1 = until(&mut socket, "stream_start").await["turnId"].clone();
    until(&mut socket, "stream_event").await;

    // 2) Queue Turn 2 into FIFO while Turn 1 is active (on Claude!).
    send_text(
        &mut socket,
        r#"{"type":"user_message","taskShell":true,"clientMsgId":"fifo-turn-2","text":"second"}"#,
    )
    .await;
    let routed2 = until(&mut socket, "task_shell_routed").await;
    assert_eq!(routed2["decision"], "queued");
    let receipt2 = routed2["receiptId"].as_str().unwrap().to_owned();
    let queued_evt = until(&mut socket, "session_queue").await;
    assert_eq!(queued_evt["event"], "queued");
    assert_eq!(queued_evt["queued"], Value::Bool(true));
    let entry2 = queued_evt["entryId"].as_str().unwrap().to_owned();

    // 3) Cancel Turn 1 so the scheduler auto-drains Turn 2 from FIFO.
    let cancel = serde_json::json!({
        "type": "cancel",
        "taskShell": true,
        "clientMsgId": "fifo-cancel-1",
        "turnId": turn1,
    })
    .to_string();
    send_text(&mut socket, &cancel).await;
    assert_eq!(
        until(&mut socket, "task_shell_routed").await["decision"],
        "cancel"
    );

    // Collect every frame until Turn 2's `stream_start` and verify the full
    // authoritative FIFO continuation sequence (`claimed` -> `started` -> `chat_msg_meta`).
    let mut saw_claimed = false;
    let mut saw_started = false;
    let mut saw_user_meta = false;
    for _ in 0..80 {
        let Message::Text(raw) = next_data(&mut socket).await else {
            continue;
        };
        let frame: Value = serde_json::from_str(&raw).unwrap();
        match frame["type"].as_str().unwrap_or("") {
            "session_queue" if frame["event"] == "claimed" => {
                assert_eq!(frame["entryId"], entry2);
                assert_eq!(frame["clientMsgId"], receipt2);
                assert_eq!(frame["message"], "second");
                saw_claimed = true;
            }
            "session_queue" if frame["event"] == "started" => {
                assert_eq!(frame["entryId"], entry2);
                assert_eq!(frame["clientMsgId"], receipt2);
                assert_eq!(frame["message"], "second");
                assert_eq!(frame["items"].as_array().unwrap().len(), 0);
                saw_started = true;
            }
            "chat_msg_meta" if frame["role"] == "user" && frame["clientMsgId"] == receipt2 => {
                assert_eq!(frame["message"]["content"], "second");
                assert_eq!(frame["message"]["clientMsgId"], receipt2);
                saw_user_meta = true;
            }
            "stream_start" if frame["turnId"] != turn1 => {
                break;
            }
            _ => {}
        }
    }
    assert!(
        saw_claimed,
        "expected session_queue event=claimed for FIFO continuation"
    );
    assert!(
        saw_started,
        "expected session_queue event=started for FIFO continuation"
    );
    assert!(
        saw_user_meta,
        "expected user chat_msg_meta for FIFO continuation"
    );

    until(&mut socket, "stream_end").await;
}
